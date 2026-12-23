//! Internal pages rendered with native GTK widgets: the home page (compact
//! Chrome-style NTP + full dashboard), the
//! engine-failure page and the sleeping-tab notification. None of these load
//! an engine process.
//!
//! Responsive layout (vertical sidebar): the page lives in a
//! `ScrolledWindow` with horizontal policy `Never`, so GTK allocates the
//! container its *natural* width whenever that exceeds the viewport — any
//! row whose natural width is wider than the visible content area is
//! clipped on the right with no way to scroll to it. Opening the 240px
//! vertical-tabs sidebar shrinks the content area (window 560/800/1280 →
//! content ≈320/560/1040), which is exactly how the NTP used to lose its
//! right edge (search pill, chips, stats). The fix
//! is tier-based: layout is built for the *floor* width of the current
//! content-width tier (560/800/1280 breakpoints), so no row's natural
//! width can exceed the viewport anywhere inside the tier, and crossing a
//! breakpoint rebuilds the page for the new tier. Expandable dashboard
//! sections (engine grid, history/bookmarks columns, header spacer) still
//! stretch to the real allocation; only the centered rows are capped.

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::{Rc, Weak};

use gtk::prelude::*;
use gtk::{self, pango};

use shadow_core::engine::{EngineKind, EnginePreference};
use shadow_core::home_shortcuts::{self, HomeShortcut};
use shadow_core::paths::ShadowPaths;
use shadow_core::storage::{Bookmark, HistoryEntry};
use shadow_core::tab::TabId;

use super::app::{send, Action, App};
use super::{display_url, fmt_time};

pub struct EngineStatus {
    pub kind: EngineKind,
    pub available: bool,
    pub detail: String,
}

pub struct HomeData {
    pub engines: Vec<EngineStatus>,
    pub recent: Vec<HistoryEntry>,
    pub bookmarks: Vec<Bookmark>,
    pub password_count: i64,
    pub total_tabs: usize,
    pub asleep_tabs: usize,
    pub default_engine: EnginePreference,
    pub extensions_enabled: bool,
    pub sleep_secs: i64,
    pub max_awake_bg: usize,
}

// ---- Home shortcuts (Chrome NTP style, user-owned) ---------------------
// The tile row belongs to the user: it is NOT mixed with bookmarks or
// history (that made edit/delete ambiguous). Tiles come from the
// persistent profile store `home-shortcuts.json` inside the app data
// dir — `ShadowPaths::discover().root`, i.e. `$SHADOW_HOME` or
// `$XDG_DATA_HOME/shadowbrowser` or `~/.local/share/shadowbrowser`.
// Deriving the path from `ShadowPaths` (never hardcoding XDG, never
// tmp/cache) means profile migration work in shadow-core moves the
// shortcuts along with the rest of the profile automatically.
//
// All calls into `shadow_core::home_shortcuts` are isolated in this
// section. Core semantics the UI relies on: `load` of a missing/corrupt
// file yields the 6 defaults, a saved empty list stays empty, `save`
// is atomic and creates parent dirs, add/update validate + reject
// duplicate URLs with a Vietnamese error message for the dialog.

/// Hard cap on home shortcuts, enforced by the core store.
const MAX_HOME_SHORTCUTS: usize = home_shortcuts::MAX_HOME_SHORTCUTS;

fn shortcuts_path() -> PathBuf {
    ShadowPaths::discover().root.join("home-shortcuts.json")
}

fn load_shortcuts() -> Vec<HomeShortcut> {
    home_shortcuts::load(&shortcuts_path())
}

fn can_add_shortcut(count: usize) -> bool {
    count < MAX_HOME_SHORTCUTS
}

/// Load fresh from the profile, mutate, save back. Loading at mutation
/// time (not reusing the rendered list) keeps two home tabs consistent.
fn mutate_shortcuts(
    f: impl FnOnce(&mut Vec<HomeShortcut>) -> Result<(), String>,
) -> Result<(), String> {
    let path = shortcuts_path();
    let mut items = home_shortcuts::load(&path);
    f(&mut items)?;
    home_shortcuts::save(&path, &items)
        .map_err(|e| format!("Không lưu được shortcut vào hồ sơ: {e}"))
}

/// Validate dialog input. Empty name falls back to the host (Chrome
/// fills it in for you); the URL must normalize to a real address.
fn validate_shortcut_input(name: &str, url: &str) -> Result<(String, String), String> {
    let url = home_shortcuts::normalize_url(url)?;
    let name = home_shortcuts::normalize_name(name, &url)?;
    Ok((name, url))
}

fn add_shortcut(name: &str, url: &str) -> Result<(), String> {
    mutate_shortcuts(|items| home_shortcuts::add(items, name, url).map(|_| ()))
}

fn update_shortcut(id: &str, name: &str, url: &str) -> Result<(), String> {
    mutate_shortcuts(|items| home_shortcuts::update(items, id, name, url))
}

fn remove_shortcut(id: &str) -> Result<(), String> {
    // Already gone (e.g. deleted from another home tab) is success:
    // the tile disappears on refresh either way.
    mutate_shortcuts(|items| {
        let _ = home_shortcuts::remove(items, id);
        Ok(())
    })
}

/// Letter disc for a tile. There is no real-favicon pipeline in the UI
/// yet (bookmark bar/history use the same fallback), so the disc is a
/// clean initial letter that follows the name, else the host.
fn shortcut_initial(s: &HomeShortcut) -> String {
    let letter = home_shortcuts::initial_letter(&s.name, &s.url).to_string();
    if letter.trim().is_empty() {
        "•".to_string()
    } else {
        letter
    }
}

/// Dialogs/menus are separate toplevels, so the icon-theme class on
/// the main window does not cascade into them; copy it across so the
/// shortcut dialog/menu match bộ B/C instead of falling back to A.
fn copy_theme_class(from: Option<&gtk::Window>, to: &gtk::Widget) {
    if let Some(window) = from {
        for class in ["icon-theme-outline", "icon-theme-glass"] {
            if window.style_context().has_class(class) {
                to.style_context().add_class(class);
            }
        }
    }
}

fn parent_window(widget: &gtk::Widget) -> Option<gtk::Window> {
    widget
        .toplevel()
        .and_then(|top| top.downcast::<gtk::Window>().ok())
}

fn show_shortcut_error(parent: Option<&gtk::Window>, message: &str) {
    let dialog = gtk::MessageDialog::new(
        parent,
        gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
        gtk::MessageType::Error,
        gtk::ButtonsType::Ok,
        message,
    );
    dialog.connect_response(|dialog, _| {
        // SAFETY: response already delivered; nothing else holds it.
        unsafe { dialog.destroy() }
    });
    dialog.show_all();
}

/// Add (`existing: None`) / edit dialog. Enter saves, Esc cancels
/// (GTK dialog default), invalid input shows the error inline and
/// keeps the dialog open instead of silently dropping the edit.
fn open_shortcut_dialog(
    weak: &Weak<std::cell::RefCell<App>>,
    existing: Option<HomeShortcut>,
    parent: Option<gtk::Window>,
) {
    let editing = existing.is_some();
    let dialog = gtk::Dialog::with_buttons(
        Some(if editing {
            "Sửa shortcut"
        } else {
            "Thêm shortcut"
        }),
        parent.as_ref(),
        gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
        &[
            ("Hủy", gtk::ResponseType::Cancel),
            ("Lưu", gtk::ResponseType::Accept),
        ],
    );
    dialog.style_context().add_class("shortcut-dialog");
    copy_theme_class(parent.as_ref(), &dialog.clone().upcast());
    dialog.set_default_size(360, -1);
    dialog.set_default_response(gtk::ResponseType::Accept);
    if let Some(btn) = dialog.widget_for_response(gtk::ResponseType::Accept) {
        btn.style_context().add_class("btn-primary");
    }
    if let Some(btn) = dialog.widget_for_response(gtk::ResponseType::Cancel) {
        btn.style_context().add_class("btn-ghost");
    }

    let body = dialog.content_area();
    body.set_spacing(6);
    body.set_margin_start(16);
    body.set_margin_end(16);
    body.set_margin_top(12);
    body.set_margin_bottom(8);

    let name_label = lbl("Tên", "field-label");
    name_label.set_xalign(0.0);
    body.pack_start(&name_label, false, false, 0);
    let name_entry = gtk::Entry::new();
    name_entry.style_context().add_class("entry");
    name_entry.set_placeholder_text(Some("Ví dụ: Wikipedia"));
    name_entry.set_activates_default(true);
    if let Some(accessible) = name_entry.accessible() {
        accessible.set_name("Tên shortcut");
    }
    body.pack_start(&name_entry, false, false, 0);

    let url_label = lbl("Địa chỉ (URL)", "field-label");
    url_label.set_xalign(0.0);
    url_label.set_margin_top(6);
    body.pack_start(&url_label, false, false, 0);
    let url_entry = gtk::Entry::new();
    url_entry.style_context().add_class("entry");
    url_entry.set_placeholder_text(Some("Ví dụ: wikipedia.org"));
    url_entry.set_input_purpose(gtk::InputPurpose::Url);
    url_entry.set_activates_default(true);
    if let Some(accessible) = url_entry.accessible() {
        accessible.set_name("Địa chỉ shortcut");
    }
    body.pack_start(&url_entry, false, false, 0);

    let hint = lbl("Để trống tên sẽ lấy theo tên miền.", "muted");
    hint.set_xalign(0.0);
    body.pack_start(&hint, false, false, 0);

    let error = lbl("", "shortcut-error");
    error.set_xalign(0.0);
    error.set_line_wrap(true);
    error.set_no_show_all(true);
    error.set_visible(false);
    body.pack_start(&error, false, false, 0);

    if let Some(s) = &existing {
        name_entry.set_text(&s.name);
        url_entry.set_text(&s.url);
    }

    let weak = weak.clone();
    let name_for_response = name_entry.clone();
    let url_for_response = url_entry.clone();
    let error_for_response = error.clone();
    dialog.connect_response(move |dialog, response| {
        if response != gtk::ResponseType::Accept {
            // SAFETY: response already delivered; closures die with it.
            unsafe { dialog.destroy() }
            return;
        }
        let result = validate_shortcut_input(&name_for_response.text(), &url_for_response.text())
            .and_then(|(name, url)| match &existing {
                Some(s) => update_shortcut(&s.id, &name, &url),
                None => add_shortcut(&name, &url),
            });
        match result {
            Ok(()) => {
                // SAFETY: as above; refresh rebuilds the tile row.
                unsafe { dialog.destroy() }
                send(&weak, Action::RefreshHome);
            }
            Err(message) => {
                error_for_response.set_text(&message);
                error_for_response.set_visible(true);
                url_for_response.grab_focus();
                url_for_response.select_region(0, -1);
            }
        }
    });
    dialog.show_all();
    name_entry.grab_focus();
    if editing {
        name_entry.select_region(0, -1);
    }
}

/// Context menu shared by right-click, the ⋯ button and Menu/Shift+F10.
fn show_shortcut_menu(
    weak: &Weak<std::cell::RefCell<App>>,
    shortcut: HomeShortcut,
    anchor: &gtk::Widget,
    event: Option<&gtk::gdk::EventButton>,
) {
    let menu = gtk::Menu::new();
    menu.style_context().add_class("tab-context-menu");
    menu.style_context().add_class("shortcut-menu");
    copy_theme_class(parent_window(anchor).as_ref(), &menu.clone().upcast());

    let edit_item = gtk::MenuItem::with_label("Sửa shortcut");
    if let Some(accessible) = edit_item.accessible() {
        accessible.set_name(&format!("Sửa shortcut {}", shortcut.name));
    }
    {
        let weak = weak.clone();
        let shortcut = shortcut.clone();
        let anchor = anchor.clone();
        edit_item.connect_activate(move |_| {
            open_shortcut_dialog(&weak, Some(shortcut.clone()), parent_window(&anchor));
        });
    }
    menu.append(&edit_item);

    let delete_item = gtk::MenuItem::with_label("Xóa");
    if let Some(accessible) = delete_item.accessible() {
        accessible.set_name(&format!("Xóa shortcut {}", shortcut.name));
    }
    {
        let weak = weak.clone();
        let id = shortcut.id.clone();
        let anchor = anchor.clone();
        delete_item.connect_activate(move |_| match remove_shortcut(&id) {
            Ok(()) => send(&weak, Action::RefreshHome),
            Err(message) => show_shortcut_error(parent_window(&anchor).as_ref(), &message),
        });
    }
    menu.append(&delete_item);

    menu.connect_hide(|m| {
        // SAFETY: menu already hidden; items only hold Weak<App> and
        // plain data, nothing is used after this callback.
        unsafe { m.destroy() }
    });
    menu.show_all();
    match event {
        Some(event) => menu.popup_at_pointer(Some(&**event)),
        None => menu.popup_at_widget(
            anchor,
            gtk::gdk::Gravity::SouthEast,
            gtk::gdk::Gravity::NorthEast,
            None,
        ),
    }
}

#[derive(Clone, Copy)]
struct ShortcutTileSpec {
    tile_w: i32,
    /// -1 = natural height (dashboard, host sublabel included).
    tile_h: i32,
    icon: i32,
    name_chars: i32,
    show_host: bool,
}

/// Reveal the ⋯ button while the pointer or keyboard focus is anywhere
/// on the tile. A counter (not a bool) because moving tile → ⋯ fires
/// leave+enter and focus tile → ⋯ fires focus-out+focus-in.
fn wire_menu_reveal(tile: &gtk::Button, menu_btn: &gtk::Button, delete_btn: &gtk::Button) {
    let count = Rc::new(Cell::new(0i32));
    // PhiShadow 23/12/2026 could not delete a home shortcut: the only
    // affordance was a fully transparent (opacity 0) ⋯ revealed on
    // hover. Keep both corner buttons faintly visible at all times
    // and fully opaque on hover/focus, so delete is discoverable.
    let bump = |count: &Rc<Cell<i32>>, btns: &[gtk::Button], delta: i32| {
        let next = (count.get() + delta).max(0);
        count.set(next);
        for b in btns {
            b.set_opacity(if next > 0 { 1.0 } else { 0.55 });
        }
    };
    let btns = [menu_btn.clone(), delete_btn.clone()];
    for widget in [
        tile.clone().upcast::<gtk::Widget>(),
        menu_btn.clone().upcast(),
        delete_btn.clone().upcast(),
    ] {
        widget.add_events(
            gtk::gdk::EventMask::ENTER_NOTIFY_MASK | gtk::gdk::EventMask::LEAVE_NOTIFY_MASK,
        );
        let (c, m) = (count.clone(), btns.clone());
        widget.connect_enter_notify_event(move |_, _| {
            bump(&c, &m, 1);
            gtk::glib::Propagation::Proceed
        });
        let (c, m) = (count.clone(), btns.clone());
        widget.connect_leave_notify_event(move |_, _| {
            bump(&c, &m, -1);
            gtk::glib::Propagation::Proceed
        });
        let (c, m) = (count.clone(), btns.clone());
        widget.connect_focus_in_event(move |_, _| {
            bump(&c, &m, 1);
            gtk::glib::Propagation::Proceed
        });
        let (c, m) = (count.clone(), btns.clone());
        widget.connect_focus_out_event(move |_, _| {
            bump(&c, &m, -1);
            gtk::glib::Propagation::Proceed
        });
    }
}

fn shortcut_tile(
    weak: &Weak<std::cell::RefCell<App>>,
    tab_id: TabId,
    shortcut: &HomeShortcut,
    spec: ShortcutTileSpec,
) -> gtk::Widget {
    let url = shortcut.url.clone();
    let btn = action_button(weak, move || Action::NavigateTab {
        tab: tab_id,
        url: url.clone(),
    });
    btn.style_context().add_class("shortcut-tile");
    btn.set_size_request(spec.tile_w, spec.tile_h);
    // No tooltip on the tile itself (it covered neighbouring tiles);
    // the visible name plus a11y name/description carry the target.
    if let Some(accessible) = btn.accessible() {
        accessible.set_name(&format!("Mở {}", shortcut.name));
        accessible.set_description(&shortcut.url);
    }
    let inner = gtk::Box::new(gtk::Orientation::Vertical, 8);
    inner.set_halign(gtk::Align::Center);
    inner.set_valign(gtk::Align::Center);
    let icon = lbl(&shortcut_initial(shortcut), "shortcut-icon");
    icon.set_size_request(spec.icon, spec.icon);
    icon.set_xalign(0.5);
    icon.set_halign(gtk::Align::Center);
    icon.set_valign(gtk::Align::Center);
    inner.pack_start(&icon, false, false, 0);
    let name_lbl = lbl(&shortcut.name, "shortcut-name");
    name_lbl.set_xalign(0.5);
    name_lbl.set_ellipsize(pango::EllipsizeMode::End);
    name_lbl.set_max_width_chars(spec.name_chars);
    inner.pack_start(&name_lbl, false, false, 0);
    if spec.show_host {
        let host_lbl = lbl(&host_of(&shortcut.url), "shortcut-sub");
        host_lbl.set_xalign(0.5);
        host_lbl.set_ellipsize(pango::EllipsizeMode::End);
        host_lbl.set_max_width_chars(spec.name_chars + 2);
        inner.pack_start(&host_lbl, false, false, 0);
    }
    btn.add(&inner);

    // ⋯ options button, top-right corner, revealed on hover/focus.
    // Opacity (not visibility) keeps it keyboard-focusable; focus
    // reveals it via wire_menu_reveal.
    let menu_btn = gtk::Button::with_label("⋯");
    menu_btn.style_context().add_class("shortcut-menu-btn");
    menu_btn.set_halign(gtk::Align::Start);
    menu_btn.set_valign(gtk::Align::Start);
    menu_btn.set_margin_top(2);
    menu_btn.set_margin_start(2);
    menu_btn.set_opacity(0.55);
    menu_btn.set_tooltip_text(Some(&format!("Tùy chọn cho {}", shortcut.name)));
    if let Some(accessible) = menu_btn.accessible() {
        accessible.set_name(&format!("Tùy chọn cho {}", shortcut.name));
    }
    {
        let weak = weak.clone();
        let shortcut = shortcut.clone();
        menu_btn.connect_clicked(move |b| {
            show_shortcut_menu(
                &weak,
                shortcut.clone(),
                &b.clone().upcast::<gtk::Widget>(),
                None,
            );
        });
    }

    // Direct × delete button, top-right. Separate overlay button so
    // clicking it can never trigger the tile's navigate action, and
    // deletion does not depend on the GtkMenu activate path (which
    // PhiShadow found did not delete on his machine 23/12/2026).
    let delete_btn = gtk::Button::with_label("×");
    delete_btn.style_context().add_class("shortcut-menu-btn");
    delete_btn.style_context().add_class("shortcut-delete-btn");
    delete_btn.set_halign(gtk::Align::End);
    delete_btn.set_valign(gtk::Align::Start);
    delete_btn.set_margin_top(2);
    delete_btn.set_margin_end(2);
    delete_btn.set_opacity(0.55);
    delete_btn.set_tooltip_text(Some(&format!("Xóa shortcut {}", shortcut.name)));
    if let Some(accessible) = delete_btn.accessible() {
        accessible.set_name(&format!("Xóa shortcut {}", shortcut.name));
    }
    {
        let weak = weak.clone();
        let id = shortcut.id.clone();
        let anchor = delete_btn.clone();
        delete_btn.connect_clicked(move |_| match remove_shortcut(&id) {
            Ok(()) => send(&weak, Action::RefreshHome),
            Err(message) => {
                show_shortcut_error(parent_window(&anchor.clone().upcast()).as_ref(), &message)
            }
        });
    }

    // Right-click anywhere on the tile + Menu/Shift+F10 for keyboard.
    btn.add_events(gtk::gdk::EventMask::BUTTON_PRESS_MASK);
    {
        let weak = weak.clone();
        let shortcut = shortcut.clone();
        btn.connect_button_press_event(move |b, event| {
            if event.button() == 3 {
                show_shortcut_menu(
                    &weak,
                    shortcut.clone(),
                    &b.clone().upcast::<gtk::Widget>(),
                    Some(event),
                );
                gtk::glib::Propagation::Stop
            } else {
                gtk::glib::Propagation::Proceed
            }
        });
    }
    {
        let weak = weak.clone();
        let shortcut = shortcut.clone();
        btn.connect_key_press_event(move |b, event| {
            let key = event.keyval();
            let shift = event.state().contains(gtk::gdk::ModifierType::SHIFT_MASK);
            if key == gtk::gdk::keys::constants::Menu
                || (shift && key == gtk::gdk::keys::constants::F10)
            {
                show_shortcut_menu(
                    &weak,
                    shortcut.clone(),
                    &b.clone().upcast::<gtk::Widget>(),
                    None,
                );
                gtk::glib::Propagation::Stop
            } else {
                gtk::glib::Propagation::Proceed
            }
        });
    }
    wire_menu_reveal(&btn, &menu_btn, &delete_btn);

    let overlay = gtk::Overlay::new();
    overlay.add(&btn);
    overlay.add_overlay(&menu_btn);
    overlay.add_overlay(&delete_btn);
    overlay.upcast::<gtk::Widget>()
}

fn add_shortcut_tile(
    weak: &Weak<std::cell::RefCell<App>>,
    count: usize,
    spec: ShortcutTileSpec,
) -> gtk::Widget {
    let btn = gtk::Button::new();
    btn.style_context().add_class("shortcut-tile");
    btn.style_context().add_class("shortcut-add");
    btn.set_size_request(spec.tile_w, spec.tile_h);
    let full = !can_add_shortcut(count);
    btn.set_sensitive(!full);
    btn.set_tooltip_text(Some(if full {
        "Đã đủ 20 shortcut — xóa bớt một ô để thêm mới"
    } else {
        "Thêm shortcut"
    }));
    if let Some(accessible) = btn.accessible() {
        accessible.set_name(if full {
            "Thêm shortcut (đã đủ 20 shortcut)"
        } else {
            "Thêm shortcut"
        });
    }
    let inner = gtk::Box::new(gtk::Orientation::Vertical, 8);
    inner.set_halign(gtk::Align::Center);
    inner.set_valign(gtk::Align::Center);
    let icon = lbl("+", "shortcut-icon");
    icon.style_context().add_class("shortcut-add-icon");
    icon.set_size_request(spec.icon, spec.icon);
    icon.set_xalign(0.5);
    icon.set_halign(gtk::Align::Center);
    icon.set_valign(gtk::Align::Center);
    inner.pack_start(&icon, false, false, 0);
    let name_lbl = lbl("Thêm shortcut", "shortcut-name");
    name_lbl.set_xalign(0.5);
    name_lbl.set_ellipsize(pango::EllipsizeMode::End);
    name_lbl.set_max_width_chars(spec.name_chars);
    inner.pack_start(&name_lbl, false, false, 0);
    if spec.show_host {
        // Keep dashboard tiles one height: blank host line.
        let host_lbl = lbl(" ", "shortcut-sub");
        host_lbl.set_xalign(0.5);
        inner.pack_start(&host_lbl, false, false, 0);
    }
    btn.add(&inner);
    {
        let weak = weak.clone();
        btn.connect_clicked(move |b| {
            open_shortcut_dialog(&weak, None, parent_window(&b.clone().upcast()));
        });
    }
    btn.upcast::<gtk::Widget>()
}

/// The whole editable tile row (compact NTP and dashboard share the
/// same store, so the two surfaces can never drift apart). Manual
/// chunked rows keep natural width inside the tier design width:
/// 112px tiles fit 6 across at Wide, wrap below that, cap 10/row.
fn shortcut_tiles(
    weak: &Weak<std::cell::RefCell<App>>,
    tab_id: TabId,
    layout: HomeLayout,
    spec: ShortcutTileSpec,
) -> gtk::Box {
    let items = load_shortcuts();
    let mut widgets: Vec<gtk::Widget> = items
        .iter()
        .map(|s| shortcut_tile(weak, tab_id, s, spec))
        .collect();
    widgets.push(add_shortcut_tile(weak, items.len(), spec));
    let per_row = layout.per_row(spec.tile_w, 8, 10);
    chunked_rows(widgets, per_row, 8, 8, true)
}

fn lbl(text: &str, class: &str) -> gtk::Label {
    let l = gtk::Label::new(Some(text));
    l.style_context().add_class(class);
    l
}

fn wrap_label(text: &str, class: &str, max_chars: i32) -> gtk::Label {
    let l = lbl(text, class);
    l.set_line_wrap(true);
    l.set_line_wrap_mode(pango::WrapMode::WordChar);
    l.set_max_width_chars(max_chars);
    l.set_xalign(0.0);
    l
}

fn clear(container: &gtk::Box) {
    loop {
        let children = container.children();
        let Some(last) = children.last() else { break };
        container.remove(last);
    }
}

fn action_button<F: Fn() -> Action + 'static>(
    weak: &Weak<std::cell::RefCell<App>>,
    f: F,
) -> gtk::Button {
    let b = gtk::Button::new();
    let w = weak.clone();
    b.connect_clicked(move |_| {
        send(&w, f());
    });
    b
}

/// Omnibox-style input: URL-ish text navigates, anything else searches
/// with the profile search engine (`ui.search_engine`, Google default —
/// same contract as the omnibox).
fn search_url(input: &str) -> String {
    let paths = ShadowPaths::discover();
    let template = shadow_core::storage::Storage::open(&paths.root.join("shadowbrowser.db"))
        .ok()
        .and_then(|st| st.get_setting(shadow_core::url::SEARCH_ENGINE_SETTING_KEY).ok().flatten())
        .map(|id| shadow_core::url::SearchEngine::from_id(Some(&id)).template())
        .unwrap_or(shadow_core::url::DEFAULT_SEARCH_TEMPLATE);
    shadow_core::url::normalize_user_input_with_search(input, template)
}

/// Circular initial-letter icon (Chrome NTP/history style), purely visual.
fn initial_icon(text: &str, class: &str, size: i32) -> gtk::Label {
    // For bare URLs use the host's initial, not the "h" of https://.
    let text = text
        .strip_prefix("https://")
        .or_else(|| text.strip_prefix("http://"))
        .or_else(|| text.strip_prefix("shadow://"))
        .unwrap_or(text);
    let text = text.strip_prefix("www.").unwrap_or(text);
    let ch = text
        .chars()
        .find(|c| c.is_alphanumeric())
        .unwrap_or('•')
        .to_uppercase()
        .to_string();
    let icon = lbl(&ch, class);
    icon.set_size_request(size, size);
    icon.set_xalign(0.5);
    icon.set_valign(gtk::Align::Center);
    icon.set_halign(gtk::Align::Center);
    icon
}

fn state_pill(text: &str, class: &str) -> gtk::Label {
    let p = lbl(text, "pill");
    p.style_context().add_class(class);
    p.set_valign(gtk::Align::Center);
    // Ellipsize so a pill can always shrink below its natural width
    // instead of forcing its row (and the whole page) wider than the
    // viewport; callers cap the natural width via max_width_chars.
    p.set_ellipsize(pango::EllipsizeMode::End);
    p
}

/// Let a button's label ellipsize so the button can shrink below its
/// natural width in a tight row instead of clipping the page.
#[allow(dead_code)] // only caller is action_chips (not currently placed)
fn ellipsize_button(btn: &gtk::Button) {
    if let Some(child) = btn.child() {
        if let Ok(label) = child.downcast::<gtk::Label>() {
            label.set_ellipsize(pango::EllipsizeMode::End);
        }
    }
}

// ---- Home customize contract (wallpaper / shortcut visibility) --------
// The Customize panel + Settings sidebar are owned by other agents;
// this is the read side they write to. Contract, all inside the
// persistent profile dir (`ShadowPaths::discover().root`):
//
//   home-customize.json   (optional; absent = defaults below)
//     {
//       "version": 1,
//       "wallpaper": "home-wallpaper.jpg",  // file name in profile, or
//                                           // absolute path; null =
//                                           // explicitly no wallpaper;
//                                           // absent = auto-detect file
//       "show_shortcuts": true,             // false hides the tile row
//       "shortcut_mode": "mine"             // "mine" (editable store) |
//                                           // "most_visited" (history +
//                                           // bookmarks, read-only tiles)
//     }
//   home-wallpaper.{png,jpg,jpeg,webp}     (the chosen image, copied
//                                           into the profile by the
//                                           panel; mere presence is
//                                           enough when no JSON exists)
//
// `populate_home` re-reads this on every refresh, so the panel only
// has to write the file(s) and send `Action::RefreshHome`.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ShortcutMode {
    Mine,
    MostVisited,
}

#[derive(Clone, Debug)]
struct HomeCustomize {
    wallpaper: Option<PathBuf>,
    show_shortcuts: bool,
    mode: ShortcutMode,
}

const WALLPAPER_EXTS: [&str; 4] = ["png", "jpg", "jpeg", "webp"];
/// Refuse absurd wallpaper files (a copied photo is a few MB).
const MAX_WALLPAPER_BYTES: u64 = 32 * 1024 * 1024;

fn valid_wallpaper_file(path: &PathBuf) -> bool {
    let ext_ok = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| WALLPAPER_EXTS.contains(&e.to_ascii_lowercase().as_str()));
    ext_ok && std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() <= MAX_WALLPAPER_BYTES)
}

fn detect_wallpaper(profile: &std::path::Path) -> Option<PathBuf> {
    WALLPAPER_EXTS
        .iter()
        .map(|ext| profile.join(format!("home-wallpaper.{ext}")))
        .find(valid_wallpaper_file)
}

/// Pure parse of the contract file; `profile` resolves relative
/// wallpaper names. Anything malformed falls back to defaults
/// (grey background, shortcuts shown, my shortcuts).
fn parse_home_customize(json: Option<&str>, profile: &std::path::Path) -> HomeCustomize {
    let mut out = HomeCustomize {
        wallpaper: detect_wallpaper(profile),
        show_shortcuts: true,
        mode: ShortcutMode::Mine,
    };
    let Some(value) = json.and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
    else {
        return out;
    };
    if let Some(wallpaper) = value.get("wallpaper") {
        out.wallpaper = match wallpaper.as_str() {
            // Explicit null / empty / "none" = user removed the image.
            None => None,
            Some(name) if name.trim().is_empty() || name.trim() == "none" => None,
            Some(name) => {
                let path = PathBuf::from(name.trim());
                let path = if path.is_absolute() {
                    path
                } else {
                    profile.join(path)
                };
                valid_wallpaper_file(&path).then_some(path)
            }
        };
    }
    if let Some(show) = value.get("show_shortcuts").and_then(|v| v.as_bool()) {
        out.show_shortcuts = show;
    }
    if let Some(mode) = value.get("shortcut_mode").and_then(|v| v.as_str()) {
        out.mode = match mode {
            "most_visited" => ShortcutMode::MostVisited,
            _ => ShortcutMode::Mine,
        };
    }
    out
}

fn load_home_customize() -> HomeCustomize {
    let profile = ShadowPaths::discover().root;
    let raw = std::fs::read_to_string(profile.join("home-customize.json")).ok();
    parse_home_customize(raw.as_deref(), &profile)
}

/// `file://` URL for GTK CSS with percent-encoding (spaces, quotes,
/// parentheses and non-ASCII in profile paths must not break the CSS).
fn css_file_url(path: &std::path::Path) -> String {
    let mut out = String::from("file://");
    for byte in path.to_string_lossy().bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b':' | b'.' | b'-' | b'_' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

thread_local! {
    static WALLPAPER_PROVIDER: std::cell::RefCell<Option<gtk::CssProvider>> =
        const { std::cell::RefCell::new(None) };
}

/// Apply (or clear) the wallpaper layer. Priority +6 sits above the
/// home sheet (+5, grey B palette) and below the glass theme (+8),
/// so bộ C keeps its own background. A dark scrim gradient over the
/// image keeps the wordmark/labels readable on bright photos; the
/// shortcut discs are solid grey either way.
fn apply_home_wallpaper(customize: &HomeCustomize) {
    WALLPAPER_PROVIDER.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.is_none() {
            let provider = gtk::CssProvider::new();
            if let Some(screen) = gtk::gdk::Screen::default() {
                gtk::StyleContext::add_provider_for_screen(
                    &screen,
                    &provider,
                    gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 6,
                );
            }
            *slot = Some(provider);
        }
        let provider = slot.as_ref().expect("provider just created");
        let css = match &customize.wallpaper {
            Some(path) => format!(
                ".home {{ background-image: linear-gradient(rgba(32,33,36,0.38), \
                 rgba(32,33,36,0.38)), url(\"{}\"); background-size: cover; \
                 background-position: center; }}",
                css_file_url(path)
            ),
            None => String::new(),
        };
        let _ = provider.load_from_data(css.as_bytes());
    });
}

/// Read-only "most visited" tiles: bookmarks first, then recent
/// history, deduped by host, capped at 10. No ⋯/add tile — these are
/// derived, not user-owned; editing lives in "mine" mode.
fn most_visited_sites(data: &HomeData) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    let mut push = |name: &str, url: &str| {
        let host = host_of(url);
        if !host.is_empty() && !seen.contains(&host) && out.len() < 10 {
            seen.push(host.clone());
            let name = if name.trim().is_empty() {
                host
            } else {
                name.trim().to_string()
            };
            out.push((name, url.to_string()));
        }
    };
    for bm in &data.bookmarks {
        push(&bm.title, &bm.url);
    }
    for entry in &data.recent {
        push(&entry.title, &entry.url);
    }
    out
}

fn most_visited_tiles(
    weak: &Weak<std::cell::RefCell<App>>,
    tab_id: TabId,
    layout: HomeLayout,
    spec: ShortcutTileSpec,
    data: &HomeData,
) -> gtk::Box {
    let widgets: Vec<gtk::Widget> = most_visited_sites(data)
        .into_iter()
        .map(|(name, url)| {
            let btn = action_button(weak, {
                let url = url.clone();
                move || Action::NavigateTab {
                    tab: tab_id,
                    url: url.clone(),
                }
            });
            btn.style_context().add_class("shortcut-tile");
            btn.set_size_request(spec.tile_w, spec.tile_h);
            if let Some(accessible) = btn.accessible() {
                accessible.set_name(&format!("Mở {name}"));
                accessible.set_description(&url);
            }
            let inner = gtk::Box::new(gtk::Orientation::Vertical, 8);
            inner.set_halign(gtk::Align::Center);
            inner.set_valign(gtk::Align::Center);
            inner.pack_start(
                &initial_icon(&name, "shortcut-icon", spec.icon),
                false,
                false,
                0,
            );
            let name_lbl = lbl(&name, "shortcut-name");
            name_lbl.set_xalign(0.5);
            name_lbl.set_ellipsize(pango::EllipsizeMode::End);
            name_lbl.set_max_width_chars(spec.name_chars);
            inner.pack_start(&name_lbl, false, false, 0);
            if spec.show_host {
                let host_lbl = lbl(&host_of(&url), "shortcut-sub");
                host_lbl.set_xalign(0.5);
                host_lbl.set_ellipsize(pango::EllipsizeMode::End);
                host_lbl.set_max_width_chars(spec.name_chars + 2);
                inner.pack_start(&host_lbl, false, false, 0);
            }
            btn.add(&inner);
            btn.upcast::<gtk::Widget>()
        })
        .collect();
    let per_row = layout.per_row(spec.tile_w, 8, 10);
    chunked_rows(widgets, per_row, 8, 8, true)
}

/// Tile row honoring the customize contract. `None` = hidden.
/// Most-visited with no history/bookmarks yet falls back to the
/// editable row so the page is never blank.
fn home_tile_row(
    weak: &Weak<std::cell::RefCell<App>>,
    tab_id: TabId,
    layout: HomeLayout,
    spec: ShortcutTileSpec,
    data: &HomeData,
    customize: &HomeCustomize,
) -> Option<gtk::Box> {
    if !customize.show_shortcuts {
        return None;
    }
    Some(
        if customize.mode == ShortcutMode::MostVisited && !most_visited_sites(data).is_empty() {
            most_visited_tiles(weak, tab_id, layout, spec, data)
        } else {
            shortcut_tiles(weak, tab_id, layout, spec)
        },
    )
}

// ---- Responsive tiers -------------------------------------------------
// Breakpoints are on the *content* width (viewport beside the sidebar),
// not the window width: with the 240px sidebar open, windows of
// 560/800/1280px leave ≈320/560/1040px of content, landing in
// Narrow/Medium/Wide respectively; ≥1280px of content (sidebar closed on
// a big window) is Xl.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum HomeTier {
    /// Content < 560px.
    Narrow,
    /// Content 560–799px.
    Medium,
    /// Content 800–1279px.
    Wide,
    /// Content ≥ 1280px.
    Xl,
}

impl HomeTier {
    fn for_width(width: i32) -> Self {
        if width < 560 {
            HomeTier::Narrow
        } else if width < 800 {
            HomeTier::Medium
        } else if width < 1280 {
            HomeTier::Wide
        } else {
            HomeTier::Xl
        }
    }

    fn class(self) -> &'static str {
        match self {
            HomeTier::Narrow => "home-tier-narrow",
            HomeTier::Medium => "home-tier-medium",
            HomeTier::Wide => "home-tier-wide",
            HomeTier::Xl => "home-tier-xl",
        }
    }

    /// Horizontal page padding for the tier (mirrors the CSS below;
    /// Xl keeps the stylesheet's original 56px).
    fn pad(self) -> i32 {
        match self {
            HomeTier::Narrow => 16,
            HomeTier::Medium => 28,
            HomeTier::Wide => 40,
            HomeTier::Xl => 56,
        }
    }

    /// Design inner width: tier floor minus padding. Centered rows are
    /// sized for this width, never for the exact allocation, so their
    /// natural width stays within the viewport even when the window is
    /// resized down to the tier floor without a rebuild. Narrow's floor
    /// is the 320px of content a 560px window leaves beside the sidebar.
    fn design_inner(self) -> i32 {
        let floor = match self {
            HomeTier::Narrow => 320,
            HomeTier::Medium => 560,
            HomeTier::Wide => 800,
            HomeTier::Xl => 1280,
        };
        floor - 2 * self.pad()
    }
}

#[derive(Clone, Copy)]
struct HomeLayout {
    tier: HomeTier,
    /// Design inner width for centered rows (see `design_inner`).
    inner: i32,
}

impl HomeLayout {
    fn for_container(container: &gtk::Box) -> Self {
        let width = visible_width(container);
        // Before the first allocation the width is unknown; build the
        // narrow layout (smallest natural width) so the first allocation
        // reflects the real viewport, then the size-allocate watcher
        // rebuilds for the true tier. Building wide first could pin the
        // container at a natural width wider than the viewport and the
        // real width would never be observed.
        let tier = if width > 1 {
            HomeTier::for_width(width)
        } else {
            HomeTier::Narrow
        };
        HomeLayout {
            tier,
            inner: tier.design_inner(),
        }
    }

    fn search_width(self) -> i32 {
        600.min(self.inner)
    }

    /// How many `item`-wide widgets (plus `gap`) fit one design row.
    fn per_row(self, item: i32, gap: i32, cap: usize) -> usize {
        (((self.inner + gap) / (item + gap)).max(1) as usize).min(cap)
    }
}

/// Visible content width beside the sidebar. The container's own
/// allocation is *not* trustworthy: with horizontal scrolling disabled
/// GTK allocates it the natural width when that exceeds the viewport
/// (the clipping bug), so read the parent viewport's allocation, which
/// always matches what is on screen.
fn visible_width(container: &gtk::Box) -> i32 {
    if let Some(parent) = container.parent() {
        let w = parent.allocated_width();
        if w > 1 {
            return w;
        }
    }
    container.allocated_width()
}

thread_local! {
    static HOME_CSS_LOADED: Cell<bool> = const { Cell::new(false) };
    static HOME_REFRESH_PENDING: Cell<bool> = const { Cell::new(false) };
}

/// Tier padding/typography overrides. Kept in this module (loaded once,
/// above the app stylesheet's priority) so the responsive rules live
/// next to the layout code that depends on the padding values.
fn ensure_home_css() {
    if HOME_CSS_LOADED.with(|c| c.replace(true)) {
        return;
    }
    let provider = gtk::CssProvider::new();
    let _ = provider.load_from_data(
        b"\
.home.home-tier-narrow { padding: 24px 16px 32px 16px; }\n\
.home.home-tier-medium { padding: 32px 28px 40px 28px; }\n\
.home.home-tier-wide { padding: 40px 40px 44px 40px; }\n\
.error-box.home-tier-narrow { padding: 24px 16px 32px 16px; }\n\
.error-box.home-tier-medium { padding: 32px 28px 40px 28px; }\n\
.home-tier-narrow .hero-title { font-size: 32px; }\n\
.home-tier-medium .hero-title { font-size: 38px; }\n\
.home-tier-narrow .hero-kicker { font-size: 11px; letter-spacing: 1.2px; }\n\
.home-tier-narrow .card { padding: 14px; border-radius: 16px; }\n\
.home-tier-narrow .btn-ghost, .home-tier-narrow .btn-primary { padding: 7px 12px; font-size: 13px; }\n\
.home-tier-narrow .pill { padding: 3px 7px; }\n\
.home-tier-narrow .home-search { padding: 11px 18px; font-size: 15px; }\n\
/* Chrome NTP polish (compact home): quiet wordmark, grey search pill,\n\
   regular-weight shortcut labels with room to never ellipsize. */\n\
.home .ntp-wordmark { font-size: 42px; font-weight: 500; letter-spacing: -1px; }\n\
.home-tier-narrow .ntp-wordmark { font-size: 34px; }\n\
.home .shortcut-tile { padding: 14px 4px 12px 4px; border-radius: 12px; }\n\
.home .shortcut-name { font-weight: 400; font-size: 13px; }\n\
.home-tier-narrow .home-search { padding: 11px 18px; font-size: 15px; }\n\
/* Outline black-and-white (icon theme B, the default -- PhiShadow\n\
   22/12/2026): two colours plus neutral greys only. Surfaces are\n\
   defined by hairline white-alpha borders, not by coloured fills;\n\
   state is carried by fill intensity / inversion and by the label\n\
   text itself, never by hue. Scoped to .home/.error-box so the\n\
   dashboard, compact NTP, error and asleep pages all match; themes\n\
   A/C override this sheet from a higher-priority provider (see\n\
   docs/OUTLINE-BW-DESIGN.md). Palette: page #101010, card #161616,\n\
   text #e8eaed / #bdc1c6 / #9aa0a6, hairline rgba(255,255,255,0.08),\n\
   strong hairline 0.16, focus 0.50. */\n\
.home, .error-box { background-color: #2b2d30; background-image: linear-gradient(180deg, #303134 0%, #2b2d30 240px); color: #e8eaed; }\n\
.home .hero-kicker { color: #9aa0a6; }\n\
.home .hero-title, .home .ntp-wordmark { color: #f1f3f4; text-shadow: 0 1px 8px rgba(0,0,0,0.35); }\n\
.home .hero-sub { color: #bdc1c6; }\n\
.home .section-title, .home .card-title { color: #e8eaed; }\n\
.home .card-desc, .home .field-label, .error-box .field-label { color: #bdc1c6; }\n\
.home .muted, .error-box .muted { color: #9aa0a6; }\n\
.home .home-search { background-color: #3c4043; background-image: none; border: 1px solid rgba(255,255,255,0.18); color: #e8eaed; caret-color: #ffffff; min-height: 26px; padding: 13px 24px; box-shadow: none; }\n\
.home .home-search:hover { background-color: #45494e; border-color: rgba(255,255,255,0.30); box-shadow: none; }\n\
.home .home-search:focus { background-color: #35373b; border-color: rgba(255,255,255,0.50); box-shadow: 0 0 0 2px rgba(255,255,255,0.10); }\n\
.home .home-search image, .home .home-search placeholder { color: #9aa0a6; }\n\
.home .home-search selection { background-color: rgba(255,255,255,0.28); color: #ffffff; }\n\
.home .shortcut-tile { background-color: transparent; color: #e8eaed; }\n\
.home .shortcut-tile:hover { background-color: rgba(255,255,255,0.08); }\n\
.home .shortcut-tile:active { background-color: rgba(255,255,255,0.14); }\n\
.home .shortcut-tile:focus { background-color: rgba(255,255,255,0.08); box-shadow: 0 0 0 2px rgba(255,255,255,0.40); }\n\
.home .shortcut-icon { background-color: #3c4043; color: #f1f3f4; box-shadow: inset 0 0 0 1px rgba(255,255,255,0.20), 0 1px 4px rgba(0,0,0,0.30); }\n\
.home .shortcut-name { color: #e8eaed; }\n\
.home .shortcut-sub { color: #9aa0a6; }\n\
.home .card { background-color: #34363a; border: 1px solid rgba(255,255,255,0.12); box-shadow: none; }\n\
.home .card-ok { border-color: rgba(255,255,255,0.12); }\n\
.home .card-missing { border-color: rgba(255,255,255,0.30); }\n\
.home .pill { background-color: transparent; color: #bdc1c6; box-shadow: inset 0 0 0 1px rgba(255,255,255,0.14); }\n\
.home .pill.ok { background-color: transparent; color: #e8eaed; box-shadow: inset 0 0 0 1px rgba(255,255,255,0.30); }\n\
.home .pill.missing { background-color: #f1f3f4; color: #202124; box-shadow: none; }\n\
.home .pill.weight, .home .pill.soft { background-color: transparent; color: #bdc1c6; box-shadow: inset 0 0 0 1px rgba(255,255,255,0.14); }\n\
.home .tab-badge, .error-box .tab-badge { background-color: transparent; color: #bdc1c6; box-shadow: inset 0 0 0 1px rgba(255,255,255,0.16); }\n\
.home .tab-badge.servo, .home .tab-badge.webkit, .home .tab-badge.cef, .home .tab-badge.asleep, .home .tab-badge.error, .error-box .tab-badge.servo, .error-box .tab-badge.webkit, .error-box .tab-badge.cef { background-color: transparent; color: #bdc1c6; }\n\
.home .link-row:hover { background-color: rgba(255,255,255,0.08); }\n\
.home .link-row:active { background-color: rgba(255,255,255,0.14); }\n\
.home .row-icon { background-color: #3c4043; color: #e8eaed; box-shadow: inset 0 0 0 1px rgba(255,255,255,0.10); }\n\
.home .row-title { color: #e8eaed; }\n\
.home .row-sub { color: #9aa0a6; }\n\
.home .btn-primary, .error-box .btn-primary { background-color: #f1f3f4; background-image: none; border: 1px solid #f1f3f4; color: #202124; box-shadow: none; }\n\
.home .btn-primary:hover, .error-box .btn-primary:hover { background-color: #ffffff; border-color: #ffffff; box-shadow: none; }\n\
.home .btn-primary:active, .error-box .btn-primary:active { background-color: #d9d9d9; border-color: #d9d9d9; }\n\
.home .btn-primary:disabled, .error-box .btn-primary:disabled { background-color: #3c4043; border-color: #3c4043; color: #9aa0a6; }\n\
.home .btn-ghost, .error-box .btn-ghost { background-color: transparent; border: 1px solid rgba(255,255,255,0.22); color: #e8eaed; box-shadow: none; }\n\
.home .btn-ghost:hover, .error-box .btn-ghost:hover { background-color: rgba(255,255,255,0.06); border-color: rgba(255,255,255,0.38); }\n\
.home .btn-ghost:active, .error-box .btn-ghost:active { background-color: rgba(255,255,255,0.12); }\n\
.home button:focus, .error-box button:focus { box-shadow: 0 0 0 2px rgba(255,255,255,0.40); }\n\
.error-box .error-big { color: #e8eaed; }\n\
.error-box .error-title { color: #e8eaed; }\n\
.error-box .error-detail { color: #bdc1c6; }\n\
.error-box .error-code { background-color: #34363a; border: 1px solid rgba(255,255,255,0.16); color: #e0e0e0; }\n\
.error-box .list-frame { background-color: #34363a; border: 1px solid rgba(255,255,255,0.12); box-shadow: none; }\n\
/* Re-assert narrow search padding after the B block above (equal\n\
   specificity would otherwise let the wide padding win). */\n\
.home.home-tier-narrow .home-search { padding: 11px 18px; font-size: 15px; }\n\
/* Editable shortcut tiles: ... options button (opacity reveal on hover/focus), plus add tile, dialog error. */\n\
.home .shortcut-menu-btn { min-width: 26px; min-height: 26px; padding: 0; border-radius: 999px; background-color: transparent; background-image: none; border: none; box-shadow: none; color: #bdc1c6; font-size: 15px; font-weight: 700; }\n\
.home .shortcut-menu-btn:hover { background-color: rgba(255,255,255,0.14); color: #ffffff; }\n\
.home .shortcut-menu-btn:active { background-color: rgba(255,255,255,0.16); }\n\
.home .shortcut-menu-btn:focus { background-color: rgba(255,255,255,0.10); box-shadow: 0 0 0 2px rgba(255,255,255,0.40); }\n\
.home .shortcut-add .shortcut-add-icon { background-color: transparent; color: #bdc1c6; box-shadow: inset 0 0 0 1px rgba(255,255,255,0.28); font-size: 22px; font-weight: 400; }\n\
.home .shortcut-add:hover .shortcut-add-icon { color: #ffffff; box-shadow: inset 0 0 0 1px rgba(255,255,255,0.40); }\n\
.home .shortcut-add:disabled { opacity: 0.45; }\n\
.home .shortcut-add:disabled:hover { background-color: transparent; }\n\
.shortcut-dialog .shortcut-error { background-color: rgba(255,255,255,0.08); border: 1px solid rgba(255,255,255,0.30); border-radius: 10px; padding: 8px 10px; color: #e8eaed; font-size: 13px; }\n\
/* C glass home: purple/cyan (higher specificity than B block) */\n\
.icon-theme-glass .home, .icon-theme-glass .error-box { background-color: #14102a; background-image: linear-gradient(135deg, #1b1440 0%, #14102a 45%, #0d1b33 100%); color: #f2f0ff; }\n\
.icon-theme-glass .home .hero-title, .icon-theme-glass .home .ntp-wordmark { color: #ffffff; }\n\
.icon-theme-glass .home .hero-kicker { color: #a5f3fc; }\n\
.icon-theme-glass .home .hero-sub { color: #c4b5fd; }\n\
.icon-theme-glass .home .home-search { background-color: rgba(13,10,32,0.55); border: 1px solid rgba(167,139,250,0.40); color: #f2f0ff; caret-color: #67e8f9; box-shadow: 0 0 8px rgba(124,58,237,0.22); }\n\
.icon-theme-glass .home .home-search:hover { border-color: rgba(103,232,249,0.50); }\n\
.icon-theme-glass .home .home-search:focus { background-color: rgba(13,10,32,0.75); border-color: rgba(103,232,249,0.75); box-shadow: 0 0 0 2px rgba(103,232,249,0.18), 0 0 8px rgba(103,232,249,0.25); }\n\
.icon-theme-glass .home .shortcut-icon { background-color: rgba(255,255,255,0.07); color: #ffffff; box-shadow: inset 0 0 0 1px rgba(167,139,250,0.40); }\n\
.icon-theme-glass .home .shortcut-tile:hover { background-color: rgba(167,139,250,0.14); }\n\
.icon-theme-glass .home .card { background-color: rgba(255,255,255,0.05); border: 1px solid rgba(167,139,250,0.28); }\n\
.icon-theme-glass .home .btn-primary { background-color: #7c3aed; background-image: linear-gradient(135deg, #8b5cf6, #0891b2); border-color: rgba(167,139,250,0.55); color: #ffffff; }\n\
.icon-theme-glass .home .btn-primary:hover { background-image: linear-gradient(135deg, #a78bfa, #06b6d4); }\n\
.icon-theme-glass .home .shortcut-menu-btn { color: #c4b5fd; }\n\
.icon-theme-glass .home .shortcut-menu-btn:hover { background-color: rgba(167,139,250,0.20); color: #ffffff; }\n\
.icon-theme-glass .home .shortcut-add .shortcut-add-icon { color: #c4b5fd; box-shadow: inset 0 0 0 1px rgba(167,139,250,0.40); }\n",

    );
    if let Some(screen) = gtk::gdk::Screen::default() {
        gtk::StyleContext::add_provider_for_screen(
            &screen,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 5,
        );
    }
}

fn apply_tier_class(container: &gtk::Box, tier: HomeTier) {
    let ctx = container.style_context();
    for t in [
        HomeTier::Narrow,
        HomeTier::Medium,
        HomeTier::Wide,
        HomeTier::Xl,
    ] {
        ctx.remove_class(t.class());
    }
    ctx.add_class(tier.class());
}

/// Rebuild the home page when the content width crosses a tier
/// breakpoint (window resize, sidebar open/close). Wired once per tab
/// container; the refresh is deferred to idle so the widget tree is
/// never rebuilt from inside a size-allocate emission, and coalesced
/// across tabs. Within a tier no rebuild is needed: rows are sized for
/// the tier floor, so shrinking inside the tier cannot clip.
fn wire_home_responsive(weak: &Weak<std::cell::RefCell<App>>, container: &gtk::Box) {
    if container.style_context().has_class("home-responsive-wired") {
        return;
    }
    container.style_context().add_class("home-responsive-wired");
    let last_tier = Rc::new(Cell::new(HomeTier::for_width(visible_width(container))));
    let w = weak.clone();
    container.connect_size_allocate(move |c, _alloc| {
        // Only the home page is tier-built; error/asleep pages sharing
        // this container must not turn into the home page on resize.
        if !c.style_context().has_class("home") {
            return;
        }
        let width = visible_width(c);
        if width <= 1 {
            return;
        }
        let tier = HomeTier::for_width(width);
        if tier != last_tier.get() {
            last_tier.set(tier);
            if !HOME_REFRESH_PENDING.with(|p| p.replace(true)) {
                let w = w.clone();
                gtk::glib::idle_add_local_once(move || {
                    HOME_REFRESH_PENDING.with(|p| p.set(false));
                    send(&w, Action::RefreshHome);
                });
            }
        }
    });
}

/// Rows of widgets chunked `per_row` at a time. Manual rows (instead of
/// GtkFlowBox, whose natural width spans every child and was a direct
/// cause of the right-edge clipping) keep each row's natural width
/// bounded by the design inner width and center like Chrome's NTP.
fn chunked_rows(
    widgets: Vec<gtk::Widget>,
    per_row: usize,
    row_spacing: i32,
    col_spacing: i32,
    center: bool,
) -> gtk::Box {
    let outer = gtk::Box::new(gtk::Orientation::Vertical, row_spacing);
    for chunk in widgets.chunks(per_row.max(1)) {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, col_spacing);
        row.set_halign(if center {
            gtk::Align::Center
        } else {
            gtk::Align::Start
        });
        for widget in chunk {
            row.pack_start(widget, false, false, 0);
        }
        outer.pack_start(&row, false, false, 0);
    }
    outer
}

/// Current NTP search text/focus, preserved across tier rebuilds and
/// compact/dashboard toggles so resizing never eats a half-typed query.
fn capture_search(container: &gtk::Box) -> Option<(String, bool)> {
    fn find(widget: &gtk::Widget) -> Option<gtk::Entry> {
        if widget.style_context().has_class("home-search") {
            if let Ok(entry) = widget.clone().downcast::<gtk::Entry>() {
                return Some(entry);
            }
        }
        if let Ok(cont) = widget.clone().downcast::<gtk::Container>() {
            for child in cont.children() {
                if let Some(entry) = find(&child) {
                    return Some(entry);
                }
            }
        }
        None
    }
    let entry = find(&container.clone().upcast::<gtk::Widget>())?;
    let text = entry.text().to_string();
    let focused = entry.has_focus();
    if text.is_empty() && !focused {
        None
    } else {
        Some((text, focused))
    }
}

// ---- Home mode: compact Chrome-style NTP vs full dashboard ----
// Kept in-process only (no settings plumbing): survives RefreshHome and new
// tabs for the session, defaults to the compact NTP.
thread_local! {
    static COMPACT_HOME: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
}

/// Whether the home page is the compact Chrome-style NTP (default) or the
/// full dashboard. There is deliberately no on-page Gọn/Dashboard toggle
/// (it sat as a blue segmented control in the NTP corner, off-palette for
/// Chrome); the coordinator wires this to the app menu / settings instead:
/// call [`set_compact_home`] then send `Action::RefreshHome`.
#[allow(dead_code)]
pub fn compact_home() -> bool {
    COMPACT_HOME.with(|c| c.get())
}

/// Switch compact NTP <-> dashboard. See [`compact_home`]; the caller must
/// refresh the home page (`Action::RefreshHome`) for it to take effect.
#[allow(dead_code)]
pub fn set_compact_home(compact: bool) {
    COMPACT_HOME.with(|c| c.set(compact));
}

fn engine_badge(kind: EngineKind) -> gtk::Label {
    let badge = lbl(kind.short_name(), "tab-badge");
    badge.style_context().add_class(match kind {
        EngineKind::Servo => "servo",
        EngineKind::WebKit => "webkit",
        EngineKind::Chromium => "cef",
    });
    badge.set_valign(gtk::Align::Center);
    badge
}

/// Dashboard-only top strip: engine badges + readiness, left-aligned.
/// The compact NTP renders no header at all (Chrome-clean); the mode
/// switch lives behind [`set_compact_home`] for menu/settings wiring.
fn home_header(data: &HomeData, layout: HomeLayout) -> gtk::Box {
    let engine_unit = |eng: &EngineStatus, with_pill: bool| -> gtk::Widget {
        let unit = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        unit.pack_start(&engine_badge(eng.kind), false, false, 0);
        if with_pill {
            unit.pack_start(
                &state_pill(
                    if eng.available {
                        "sẵn sàng"
                    } else {
                        "chưa có"
                    },
                    if eng.available { "ok" } else { "missing" },
                ),
                false,
                false,
                0,
            );
        }
        unit.upcast::<gtk::Widget>()
    };

    match layout.tier {
        HomeTier::Narrow => {
            let units: Vec<gtk::Widget> = data
                .engines
                .iter()
                .map(|eng| engine_unit(eng, true))
                .collect();
            chunked_rows(units, 2, 6, 8, false)
        }
        HomeTier::Medium | HomeTier::Wide | HomeTier::Xl => {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            // Medium (504px design inner): badges only; the readiness
            // pills return at Wide where the row fits whole.
            let with_pill = layout.tier != HomeTier::Medium;
            for eng in &data.engines {
                row.pack_start(&engine_unit(eng, with_pill), false, false, 0);
            }
            row
        }
    }
}

fn home_search(
    weak: &Weak<std::cell::RefCell<App>>,
    tab_id: TabId,
    layout: HomeLayout,
    restore: &Option<(String, bool)>,
) -> gtk::Entry {
    let search = gtk::Entry::new();
    search.style_context().add_class("home-search");
    search.set_placeholder_text(Some("Tìm kiếm hoặc nhập địa chỉ"));
    search.set_primary_icon_name(Some("edit-find-symbolic"));
    search.set_input_purpose(gtk::InputPurpose::Url);
    // Capped by the tier design inner width: a fixed 600px request was
    // wider than the whole content area once the sidebar opened on an
    // 800px window (560px of content), clipping the pill's right end.
    search.set_size_request(layout.search_width(), -1);
    search.set_halign(gtk::Align::Center);
    if let Some((text, focused)) = restore {
        search.set_text(text);
        search.set_position(-1);
        if *focused {
            search.grab_focus();
        }
    }
    let w = weak.clone();
    search.connect_activate(move |e| {
        let text = e.text().to_string();
        if !text.trim().is_empty() {
            send(
                &w,
                Action::NavigateTab {
                    tab: tab_id,
                    url: search_url(&text),
                },
            );
        }
    });
    search
}

/// Real actions only — every chip maps to an existing App action.
/// Chunked into centered rows per tier (6 chips in one row need ~765px,
/// more than the Wide design inner width, so Wide wraps 3 + 3 and only
/// Xl gets the single row).
fn action_chips(weak: &Weak<std::cell::RefCell<App>>, layout: HomeLayout) -> gtk::Box {
    let chips: [(&str, fn() -> Action); 6] = [
        ("＋ Tab mới", || Action::NewTab),
        ("◷ Lịch sử", || Action::ShowHistory),
        ("☆ Dấu trang", || Action::ShowBookmarks),
        ("⬇ Nhập từ Chrome", || Action::ShowImport),
        ("⚙ Cài đặt", || Action::ShowSettings),
        ("✚ Chẩn đoán nhân", || Action::ShowDoctor),
    ];
    let widgets: Vec<gtk::Widget> = chips
        .into_iter()
        .map(|(label, make)| {
            let btn = action_button(weak, make);
            btn.set_label(label);
            btn.style_context().add_class("btn-ghost");
            ellipsize_button(&btn);
            btn.upcast::<gtk::Widget>()
        })
        .collect();
    let per_row = match layout.tier {
        HomeTier::Narrow => 2,
        HomeTier::Medium | HomeTier::Wide => 3,
        HomeTier::Xl => 6,
    };
    chunked_rows(widgets, per_row, 8, 8, true)
}

fn host_of(url: &str) -> String {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url);
    rest.split('/')
        .next()
        .unwrap_or(rest)
        .trim_start_matches("www.")
        .to_string()
}

fn stats_flow(data: &HomeData, center: bool, layout: HomeLayout) -> gtk::Box {
    // Chunked rows, not one long row: all six pills side by side are
    // ~970px of natural width, which alone pushed the whole page wider
    // than the viewport with the sidebar open. Pill text is capped per
    // tier (full text in the tooltip) so a row's natural width stays
    // inside the design inner width.
    let stats = [
        format!("{} tab mở", data.total_tabs),
        format!("{} tab đang ngủ", data.asleep_tabs),
        format!("Mặc định: {}", pref_label(data.default_engine)),
        format!(
            "Ngủ sau {} giây · tối đa {} tab nền thức",
            data.sleep_secs, data.max_awake_bg
        ),
        format!(
            "Extension: {}",
            if data.extensions_enabled {
                "bật (Chromium)"
            } else {
                "tắt"
            }
        ),
        format!("{} mật khẩu trong vault", data.password_count),
    ];
    let (per_row, max_chars) = match layout.tier {
        HomeTier::Narrow => (2, 17),
        HomeTier::Medium => (2, 34),
        HomeTier::Wide => (3, 34),
        HomeTier::Xl => (6, 48),
    };
    let widgets: Vec<gtk::Widget> = stats
        .into_iter()
        .map(|s| {
            let pill = state_pill(&s, "soft");
            pill.set_max_width_chars(max_chars);
            pill.set_tooltip_text(Some(&s));
            pill.upcast::<gtk::Widget>()
        })
        .collect();
    chunked_rows(widgets, per_row, 8, 8, center)
}

/// Compact Chrome-style new-tab page: wordmark, search pill, shortcut
/// tiles — nothing else on the face of the page. No header strip, no
/// Gọn/Dashboard toggle, no tagline, no sublabels and no tile tooltips
/// (the tooltip used to cover neighbouring shortcuts in screenshots);
/// the accessible name still carries the full site name.
fn populate_compact_body(
    weak: &Weak<std::cell::RefCell<App>>,
    container: &gtk::Box,
    data: &HomeData,
    tab_id: TabId,
    layout: HomeLayout,
    search_state: &Option<(String, bool)>,
    customize: &HomeCustomize,
) {
    let narrow = layout.tier == HomeTier::Narrow;
    let title = lbl("Trivane", "hero-title");
    title.style_context().add_class("ntp-wordmark");
    title.set_xalign(0.5);
    title.set_ellipsize(pango::EllipsizeMode::End);
    // Chrome NTP breathes: wordmark sits well below the toolbar, then
    // search, then one even row of shortcuts, all truly centered.
    title.set_margin_top(match layout.tier {
        HomeTier::Narrow => 20,
        HomeTier::Medium => 44,
        HomeTier::Wide | HomeTier::Xl => 68,
    });
    container.pack_start(&title, false, false, 0);

    let search = home_search(weak, tab_id, layout, search_state);
    search.set_margin_top(14);
    search.set_margin_bottom(10);
    container.pack_start(&search, false, false, 0);

    // Editable user shortcuts from the profile store (see
    // shortcut_tiles), or read-only most-visited tiles, or hidden —
    // per the customize contract. 112px Chrome NTP cells wrap inside
    // the tier design width, never clip.
    if let Some(tile_rows) = home_tile_row(
        weak,
        tab_id,
        layout,
        ShortcutTileSpec {
            tile_w: 112,
            tile_h: 104,
            icon: if narrow { 44 } else { 48 },
            name_chars: 15,
            show_host: false,
        },
        data,
        customize,
    ) {
        tile_rows.set_margin_top(6);
        container.pack_start(&tile_rows, false, false, 0);
    }
}

pub fn populate_home(
    weak: &Weak<std::cell::RefCell<App>>,
    container: &gtk::Box,
    data: &HomeData,
    tab_id: TabId,
) {
    ensure_home_css();
    let customize = load_home_customize();
    apply_home_wallpaper(&customize);
    let layout = HomeLayout::for_container(container);
    let search_state = capture_search(container);
    clear(container);
    let compact = COMPACT_HOME.with(|c| c.get());
    container.set_spacing(match (compact, layout.tier) {
        (true, _) => 12,
        (false, HomeTier::Narrow) => 14,
        (false, _) => 18,
    });
    container.set_halign(gtk::Align::Fill);
    container.style_context().remove_class("error-box");
    container.style_context().add_class("home");
    apply_tier_class(container, layout.tier);
    wire_home_responsive(weak, container);
    if !compact {
        container.pack_start(&home_header(data, layout), false, false, 0);
    }
    if compact {
        populate_compact_body(
            weak,
            container,
            data,
            tab_id,
            layout,
            &search_state,
            &customize,
        );
    } else {
        populate_dashboard_body(
            weak,
            container,
            data,
            tab_id,
            layout,
            &search_state,
            &customize,
        );
    }
    container.show_all();
}

fn populate_dashboard_body(
    weak: &Weak<std::cell::RefCell<App>>,
    container: &gtk::Box,
    data: &HomeData,
    tab_id: TabId,
    layout: HomeLayout,
    search_state: &Option<(String, bool)>,
    customize: &HomeCustomize,
) {
    let narrow = layout.tier == HomeTier::Narrow;
    // Character caps that keep every label's natural width inside its
    // tier column; without them long titles/URLs/paths inflate the
    // container's natural width past the viewport (right-edge clipping).
    let (sub_chars, note_chars) = match layout.tier {
        HomeTier::Narrow => (40, 42),
        HomeTier::Medium => (62, 64),
        HomeTier::Wide => (84, 92),
        HomeTier::Xl => (96, 100),
    };

    // ---- Hero ----
    let hero = gtk::Box::new(gtk::Orientation::Vertical, 6);

    let kicker = lbl("TRÌNH DUYỆT LAI · RUST + GTK + NHIỀU NHÂN", "hero-kicker");
    kicker.set_xalign(0.5);
    kicker.set_line_wrap(true);
    kicker.set_justify(gtk::Justification::Center);
    let title = lbl("Trivane", "hero-title");
    title.set_xalign(0.5);
    title.set_ellipsize(pango::EllipsizeMode::End);
    let sub = wrap_label(
        "Nhẹ trước, mạnh khi cần: Servo cho trang đọc, WebKitGTK cho trang thường, Chromium/CEF cho YouTube và extension Chrome. Nhân rảnh thì ngủ, nhân không dùng thì không nạp.",
        "hero-sub",
        sub_chars,
    );
    sub.set_xalign(0.5);
    sub.set_justify(gtk::Justification::Center);
    sub.set_halign(gtk::Align::Center);
    hero.pack_start(&kicker, false, false, 0);
    hero.pack_start(&title, false, false, 0);
    hero.pack_start(&sub, false, false, 0);
    hero.set_margin_bottom(6);
    container.pack_start(&hero, false, false, 0);

    // ---- Search box (Chrome NTP pill) ----
    container.pack_start(
        &home_search(weak, tab_id, layout, search_state),
        false,
        false,
        2,
    );

    // ---- Engine cards ----
    // 1 column Narrow, 2 + 1 Medium, 3 across Wide/Xl. Cards expand to
    // the real allocation; the character caps only bound natural width.
    let section = lbl("Ba nhân, một cửa sổ", "section-title");
    section.set_xalign(0.0);
    container.pack_start(&section, false, false, 0);

    let card_cols: i32 = match layout.tier {
        HomeTier::Narrow => 1,
        HomeTier::Medium => 2,
        HomeTier::Wide | HomeTier::Xl => 3,
    };
    let (name_chars, card_chars) = match layout.tier {
        HomeTier::Narrow => (24, 40),
        HomeTier::Medium => (20, 32),
        HomeTier::Wide => (18, 30),
        HomeTier::Xl => (24, 44),
    };
    let grid = gtk::Grid::new();
    grid.set_column_spacing(if narrow { 12 } else { 16 });
    grid.set_row_spacing(if narrow { 12 } else { 16 });
    grid.set_column_homogeneous(true);
    for (i, eng) in data.engines.iter().enumerate() {
        let card = gtk::Box::new(gtk::Orientation::Vertical, 6);
        card.style_context().add_class("card");
        card.style_context().add_class(if eng.available {
            "card-ok"
        } else {
            "card-missing"
        });
        card.set_hexpand(true);

        // Name + badge on top; readiness pill moves to the foot row so
        // the top row's natural width fits a Wide-tier card (~229px).
        let top = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let name = lbl(eng.kind.display_name(), "card-title");
        name.set_xalign(0.0);
        name.set_ellipsize(pango::EllipsizeMode::End);
        name.set_max_width_chars(name_chars);
        name.set_hexpand(true);
        top.pack_start(&name, true, true, 0);
        // Same engine badge as on tabs, so card ↔ tab identity matches.
        top.pack_start(&engine_badge(eng.kind), false, false, 0);
        card.pack_start(&top, false, false, 0);

        let tagline = wrap_label(eng.kind.tagline(), "card-desc", card_chars);
        card.pack_start(&tagline, false, false, 0);

        let detail = wrap_label(&eng.detail, "muted", card_chars);
        card.pack_start(&detail, false, false, 0);

        let sample = match eng.kind {
            EngineKind::Servo => "Wikipedia, docs.rs, example.*, localhost, .txt/.md/.json",
            EngineKind::WebKit => "Trang lạ mặc định; dự phòng cho trang nhẹ",
            EngineKind::Chromium => "YouTube, Google Docs/Meet, mạng xã hội, extension Chrome",
        };
        card.pack_start(&wrap_label(sample, "muted", card_chars), false, false, 0);

        let foot = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let weight = state_pill(&format!("Ưu tiên RAM #{}", eng.kind.weight()), "weight");
        weight.set_valign(gtk::Align::Center);
        foot.pack_start(&weight, false, false, 0);
        foot.pack_start(
            &state_pill(
                if eng.available {
                    "SẴN SÀNG"
                } else {
                    "CHƯA CÓ"
                },
                if eng.available { "ok" } else { "missing" },
            ),
            false,
            false,
            0,
        );
        card.pack_end(&foot, false, false, 0);

        let i = i as i32;
        grid.attach(&card, i % card_cols, i / card_cols, 1, 1);
    }
    container.pack_start(&grid, false, false, 0);

    // ---- Quick links ----
    // Same tile row as the compact NTP (one store + customize
    // contract, no hard-coded dashboard list to drift): bigger tiles
    // with the host as sublabel. Hidden when shortcuts are off.
    if customize.show_shortcuts {
        let section = lbl("Mở nhanh", "section-title");
        section.set_xalign(0.0);
        container.pack_start(&section, false, false, 0);
        if let Some(tile_rows) = home_tile_row(
            weak,
            tab_id,
            layout,
            ShortcutTileSpec {
                tile_w: if narrow { 124 } else { 148 },
                tile_h: -1,
                icon: if narrow { 44 } else { 48 },
                name_chars: if narrow { 14 } else { 20 },
                show_host: true,
            },
            data,
            customize,
        ) {
            container.pack_start(&tile_rows, false, false, 0);
        }
    }

    // ---- History + bookmarks columns ----
    // Side by side only at Wide/Xl; stacked full-width below that, where
    // two homogeneous columns would each be too narrow for title + time.
    let stacked = matches!(layout.tier, HomeTier::Narrow | HomeTier::Medium);
    let (row_title_chars, row_url_chars, empty_chars) = match layout.tier {
        HomeTier::Narrow => (24, 26, 36),
        HomeTier::Medium => (40, 44, 44),
        HomeTier::Wide => (24, 30, 32),
        HomeTier::Xl => (42, 48, 44),
    };
    let cols = gtk::Box::new(
        if stacked {
            gtk::Orientation::Vertical
        } else {
            gtk::Orientation::Horizontal
        },
        14,
    );
    cols.set_homogeneous(!stacked);

    let recent_card = gtk::Box::new(gtk::Orientation::Vertical, 4);
    recent_card.style_context().add_class("card");
    recent_card.set_hexpand(true);
    let recent_title = lbl("Lịch sử gần đây", "card-title");
    recent_title.set_xalign(0.0);
    recent_card.pack_start(&recent_title, false, false, 0);
    if data.recent.is_empty() {
        let empty = wrap_label(
            "Chưa có lịch sử. Hãy mở một trang để bắt đầu.",
            "muted",
            empty_chars,
        );
        recent_card.pack_start(&empty, false, false, 2);
    } else {
        for entry in data.recent.iter().take(6) {
            let row = action_button(weak, {
                let url = entry.url.clone();
                move || Action::NavigateTab {
                    tab: tab_id,
                    url: url.clone(),
                }
            });
            row.style_context().add_class("link-row");
            let outer = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            outer.pack_start(
                &initial_icon(
                    if entry.title.trim().is_empty() {
                        &entry.url
                    } else {
                        &entry.title
                    },
                    "row-icon",
                    30,
                ),
                false,
                false,
                0,
            );
            let inner = gtk::Box::new(gtk::Orientation::Vertical, 1);
            inner.set_hexpand(true);
            let line1 = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            let t = lbl(
                if entry.title.trim().is_empty() {
                    &entry.url
                } else {
                    &entry.title
                },
                "row-title",
            );
            t.set_ellipsize(pango::EllipsizeMode::End);
            t.set_max_width_chars(row_title_chars);
            t.set_xalign(0.0);
            t.set_hexpand(true);
            line1.pack_start(&t, true, true, 0);
            let when = lbl(&fmt_time(entry.visited_at), "muted");
            when.set_ellipsize(pango::EllipsizeMode::End);
            line1.pack_end(&when, false, false, 0);
            inner.pack_start(&line1, false, false, 0);
            let u = lbl(&display_url(&entry.url), "row-sub");
            u.set_ellipsize(pango::EllipsizeMode::Middle);
            u.set_max_width_chars(row_url_chars);
            u.set_xalign(0.0);
            inner.pack_start(&u, false, false, 0);
            outer.pack_start(&inner, true, true, 0);
            row.add(&outer);
            recent_card.pack_start(&row, false, false, 0);
        }
    }
    cols.pack_start(&recent_card, true, true, 0);

    let bm_card = gtk::Box::new(gtk::Orientation::Vertical, 4);
    bm_card.style_context().add_class("card");
    bm_card.set_hexpand(true);
    let bm_title = lbl("Dấu trang", "card-title");
    bm_title.set_xalign(0.0);
    bm_card.pack_start(&bm_title, false, false, 0);
    if data.bookmarks.is_empty() {
        bm_card.pack_start(
            &wrap_label(
                "Chưa có dấu trang. Nhấn ☆ trên thanh công cụ để lưu trang hiện tại.",
                "muted",
                empty_chars,
            ),
            false,
            false,
            2,
        );
    } else {
        for bm in data.bookmarks.iter().take(6) {
            let row = action_button(weak, {
                let url = bm.url.clone();
                move || Action::NavigateTab {
                    tab: tab_id,
                    url: url.clone(),
                }
            });
            row.style_context().add_class("link-row");
            let outer = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            outer.pack_start(
                &initial_icon(
                    if bm.title.trim().is_empty() {
                        &bm.url
                    } else {
                        &bm.title
                    },
                    "row-icon",
                    30,
                ),
                false,
                false,
                0,
            );
            let inner = gtk::Box::new(gtk::Orientation::Vertical, 1);
            inner.set_hexpand(true);
            let t = lbl(
                if bm.title.trim().is_empty() {
                    &bm.url
                } else {
                    &bm.title
                },
                "row-title",
            );
            t.set_ellipsize(pango::EllipsizeMode::End);
            t.set_max_width_chars(row_title_chars);
            t.set_xalign(0.0);
            inner.pack_start(&t, false, false, 0);
            let u = lbl(&display_url(&bm.url), "row-sub");
            u.set_ellipsize(pango::EllipsizeMode::Middle);
            u.set_max_width_chars(row_url_chars);
            u.set_xalign(0.0);
            inner.pack_start(&u, false, false, 0);
            outer.pack_start(&inner, true, true, 0);
            row.add(&outer);
            bm_card.pack_start(&row, false, false, 0);
        }
    }
    cols.pack_start(&bm_card, true, true, 0);
    container.pack_start(&cols, false, false, 0);

    // ---- Footer stats (chunked rows; see stats_flow) ----
    container.pack_start(&stats_flow(data, false, layout), false, false, 0);

    let note = wrap_label(
        "Dữ liệu Chrome chỉ được đọc khi bạn mở ☰ → Nhập từ Chrome, tích chọn từng loại dữ liệu và đồng ý. Nhân không dùng không được nạp; tab nền tự ngủ để giải phóng RAM.",
        "muted",
        note_chars,
    );
    container.pack_start(&note, false, false, 0);
}

pub fn pref_label(p: EnginePreference) -> &'static str {
    match p {
        EnginePreference::Auto => "Tự động",
        EnginePreference::Servo => "Servo",
        EnginePreference::WebKit => "WebKitGTK",
        EnginePreference::Chromium => "Chromium (CEF)",
    }
}

pub fn populate_error(
    weak: &Weak<std::cell::RefCell<App>>,
    container: &gtk::Box,
    tab_id: TabId,
    url: &str,
    tried: &[(EngineKind, String)],
    plan_reason: &str,
) {
    ensure_home_css();
    let layout = HomeLayout::for_container(container);
    let (url_chars, text_chars) = match layout.tier {
        HomeTier::Narrow => (36, 40),
        HomeTier::Medium => (56, 64),
        HomeTier::Wide | HomeTier::Xl => (80, 90),
    };
    clear(container);
    container.set_spacing(12);
    container.set_halign(gtk::Align::Center);
    container.style_context().remove_class("home");
    container.style_context().add_class("error-box");
    apply_tier_class(container, layout.tier);

    let wrap = gtk::Box::new(gtk::Orientation::Vertical, 10);
    wrap.set_halign(gtk::Align::Center);
    wrap.set_valign(gtk::Align::Center);

    let icon = lbl("⚠", "error-big");
    wrap.pack_start(&icon, false, false, 0);
    wrap.pack_start(
        &lbl("Không mở được trang này", "error-title"),
        false,
        false,
        0,
    );
    let u = wrap_label(&display_url(url), "error-detail", url_chars);
    u.set_halign(gtk::Align::Center);
    wrap.pack_start(&u, false, false, 0);

    let reason = wrap_label(
        &format!("Chiến lược chọn nhân: {plan_reason}"),
        "muted",
        text_chars,
    );
    reason.set_halign(gtk::Align::Center);
    wrap.pack_start(&reason, false, false, 0);

    if !tried.is_empty() {
        let box_ = gtk::Box::new(gtk::Orientation::Vertical, 6);
        box_.style_context().add_class("list-frame");
        box_.set_size_request(560.min(layout.inner), -1);
        let head = lbl("Các nhân đã thử", "field-label");
        head.set_xalign(0.0);
        box_.pack_start(&head, false, false, 2);
        for (engine, err) in tried {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let badge = lbl(engine.short_name(), "tab-badge");
            badge.style_context().add_class(match engine {
                EngineKind::Servo => "servo",
                EngineKind::WebKit => "webkit",
                EngineKind::Chromium => "cef",
            });
            badge.set_valign(gtk::Align::Start);
            row.pack_start(&badge, false, false, 0);
            let msg = wrap_label(err, "error-code", text_chars);
            row.pack_start(&msg, true, true, 0);
            box_.pack_start(&row, false, false, 0);
        }
        wrap.pack_start(&box_, false, false, 0);
    }

    let hint = wrap_label(
        "Bạn có thể thử lại, hoặc chọn nhân khác ở ô chọn nhân trên thanh công cụ (ví dụ Chromium (CEF) nếu máy có CEF), rồi nhấn Thử lại.",
        "muted",
        text_chars,
    );
    hint.set_halign(gtk::Align::Center);
    wrap.pack_start(&hint, false, false, 0);

    let actions = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    actions.set_halign(gtk::Align::Center);
    let retry = action_button(weak, move || Action::Retry(tab_id));
    retry.set_label("Thử lại");
    retry.style_context().add_class("btn-primary");
    let home = action_button(weak, move || Action::NavigateTab {
        tab: tab_id,
        url: "shadow://home".to_string(),
    });
    home.set_label("Về trang chủ");
    home.style_context().add_class("btn-ghost");
    actions.pack_start(&retry, false, false, 0);
    actions.pack_start(&home, false, false, 0);
    wrap.pack_start(&actions, false, false, 4);

    container.pack_start(&wrap, false, false, 0);
    container.show_all();
}

pub fn populate_asleep(
    weak: &Weak<std::cell::RefCell<App>>,
    container: &gtk::Box,
    tab_id: TabId,
    title: &str,
    url: &str,
    idle_secs: i64,
) {
    ensure_home_css();
    let layout = HomeLayout::for_container(container);
    let (name_chars, text_chars) = match layout.tier {
        HomeTier::Narrow => (32, 40),
        HomeTier::Medium => (52, 64),
        HomeTier::Wide | HomeTier::Xl => (70, 86),
    };
    clear(container);
    container.set_spacing(12);
    container.set_halign(gtk::Align::Center);
    container.style_context().remove_class("home");
    container.style_context().add_class("error-box");
    apply_tier_class(container, layout.tier);

    let wrap = gtk::Box::new(gtk::Orientation::Vertical, 10);
    wrap.set_halign(gtk::Align::Center);
    wrap.set_valign(gtk::Align::Center);

    let icon = lbl("☾", "error-big");
    wrap.pack_start(&icon, false, false, 0);
    wrap.pack_start(
        &lbl("Tab đang ngủ để tiết kiệm RAM", "error-title"),
        false,
        false,
        0,
    );
    let name = lbl(
        if title.trim().is_empty() { url } else { title },
        "field-label",
    );
    name.set_line_wrap(true);
    name.set_max_width_chars(name_chars);
    wrap.pack_start(&name, false, false, 0);
    let u = wrap_label(&display_url(url), "error-detail", text_chars);
    u.set_halign(gtk::Align::Center);
    wrap.pack_start(&u, false, false, 0);
    let explain = wrap_label(
        &format!(
            "Tab ở nền quá {idle_secs} giây nên Trivane đã đóng nhân của tab này (view/tiến trình bị huỷ) và chỉ giữ lại địa chỉ, tiêu đề. Chọn lại tab hoặc nhấn nút bên dưới để đánh thức và tải lại trang."
        ),
        "muted",
        text_chars,
    );
    explain.set_halign(gtk::Align::Center);
    wrap.pack_start(&explain, false, false, 0);

    let wake = action_button(weak, move || Action::SelectTab(tab_id));
    wake.set_label("Đánh thức tab");
    wake.style_context().add_class("btn-primary");
    wake.set_halign(gtk::Align::Center);
    wrap.pack_start(&wake, false, false, 4);

    container.pack_start(&wrap, false, false, 0);
    container.show_all();
}

pub fn populate_blank(container: &gtk::Box) {
    clear(container);
    container.set_halign(gtk::Align::Fill);
    container.style_context().remove_class("home");
    container.style_context().remove_class("error-box");
    for tier in [
        HomeTier::Narrow,
        HomeTier::Medium,
        HomeTier::Wide,
        HomeTier::Xl,
    ] {
        container.style_context().remove_class(tier.class());
    }
}

#[cfg(test)]
mod shortcut_ui_tests {
    use super::*;

    #[test]
    fn validate_accepts_bare_host_and_fills_name_from_host() {
        let (name, url) = validate_shortcut_input("", "wikipedia.org").unwrap();
        assert_eq!(url, "https://wikipedia.org/");
        assert_eq!(name, "wikipedia.org");
        let (name, url) =
            validate_shortcut_input("  Trang   của tôi ", "https://example.com/x").unwrap();
        assert_eq!(name, "Trang của tôi");
        assert_eq!(url, "https://example.com/x");
    }

    #[test]
    fn validate_rejects_bad_urls_with_a_message() {
        for url in ["", "   ", "javascript:alert(1)", "hello world"] {
            let err = validate_shortcut_input("Tên", url).unwrap_err();
            assert!(!err.trim().is_empty(), "url {url:?} needs an error message");
        }
    }

    #[test]
    fn add_tile_disables_at_the_cap() {
        assert!(can_add_shortcut(0));
        assert!(can_add_shortcut(MAX_HOME_SHORTCUTS - 1));
        assert!(!can_add_shortcut(MAX_HOME_SHORTCUTS));
        assert!(!can_add_shortcut(MAX_HOME_SHORTCUTS + 5));
        assert_eq!(MAX_HOME_SHORTCUTS, 20);
    }

    #[test]
    fn shortcuts_live_in_the_profile_data_dir() {
        // Persistent profile (ShadowPaths root), never tmp/cache:
        // coordinator/migration only has to move the profile dir.
        let path = shortcuts_path();
        assert_eq!(
            path.file_name().and_then(|n| n.to_str()),
            Some("home-shortcuts.json")
        );
        assert_eq!(path.parent(), Some(ShadowPaths::discover().root.as_path()));
    }

    #[test]
    fn initial_letter_follows_name_then_host() {
        let s = HomeShortcut {
            id: "x".to_string(),
            name: "Đà Nẵng".to_string(),
            url: "https://example.com/".to_string(),
        };
        assert_eq!(shortcut_initial(&s), "Đ");
        let s = HomeShortcut {
            name: String::new(),
            ..s
        };
        assert_eq!(shortcut_initial(&s), "E");
    }

    #[test]
    fn customize_defaults_and_contract_keys() {
        let dir =
            std::env::temp_dir().join(format!("shadow-home-customize-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // No JSON, no image: grey default, shortcuts shown, mine.
        let c = parse_home_customize(None, &dir);
        assert!(c.wallpaper.is_none() && c.show_shortcuts && c.mode == ShortcutMode::Mine);
        // Malformed JSON falls back the same way.
        let c = parse_home_customize(Some("{oops"), &dir);
        assert!(c.wallpaper.is_none() && c.show_shortcuts);

        // Image file alone (panel just copies it in) is picked up.
        std::fs::write(dir.join("home-wallpaper.jpg"), b"fake-jpeg").unwrap();
        let c = parse_home_customize(None, &dir);
        assert_eq!(c.wallpaper, Some(dir.join("home-wallpaper.jpg")));

        // Explicit null in JSON removes it again; keys parse.
        let c = parse_home_customize(
            Some(
                r#"{"version":1,"wallpaper":null,"show_shortcuts":false,"shortcut_mode":"most_visited"}"#,
            ),
            &dir,
        );
        assert!(c.wallpaper.is_none());
        assert!(!c.show_shortcuts);
        assert_eq!(c.mode, ShortcutMode::MostVisited);

        // Relative wallpaper name resolves inside the profile;
        // a non-image extension is refused.
        let c = parse_home_customize(Some(r#"{"wallpaper":"home-wallpaper.jpg"}"#), &dir);
        assert_eq!(c.wallpaper, Some(dir.join("home-wallpaper.jpg")));
        std::fs::write(dir.join("evil.sh"), b"x").unwrap();
        let c = parse_home_customize(Some(r#"{"wallpaper":"evil.sh"}"#), &dir);
        assert!(c.wallpaper.is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn css_file_url_escapes_profile_paths() {
        assert_eq!(
            css_file_url(std::path::Path::new("/home/a b/ảnh (1).jpg")),
            "file:///home/a%20b/%E1%BA%A3nh%20%281%29.jpg"
        );
    }

    #[test]
    fn most_visited_dedupes_by_host_bookmarks_first() {
        let data = HomeData {
            engines: Vec::new(),
            recent: vec![
                HistoryEntry {
                    id: 1,
                    url: "https://www.youtube.com/watch".to_string(),
                    title: "Video".to_string(),
                    visited_at: 0,
                    visit_count: 3,
                    source: String::new(),
                },
                HistoryEntry {
                    id: 2,
                    url: "https://docs.rs/".to_string(),
                    title: String::new(),
                    visited_at: 0,
                    visit_count: 1,
                    source: String::new(),
                },
            ],
            bookmarks: vec![Bookmark {
                id: 1,
                url: "https://youtube.com/".to_string(),
                title: "YouTube".to_string(),
                folder: String::new(),
                added_at: 0,
                source: String::new(),
            }],
            password_count: 0,
            total_tabs: 0,
            asleep_tabs: 0,
            default_engine: EnginePreference::Auto,
            extensions_enabled: false,
            sleep_secs: 0,
            max_awake_bg: 0,
        };
        let sites = most_visited_sites(&data);
        assert_eq!(
            sites,
            vec![
                ("YouTube".to_string(), "https://youtube.com/".to_string()),
                ("docs.rs".to_string(), "https://docs.rs/".to_string()),
            ]
        );
    }
}
