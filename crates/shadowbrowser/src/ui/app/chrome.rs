//! Window chrome: address bar, toolbar buttons, tab badges and status bar.
//!
//! Also owns the tab context menu (right-click / middle-click on a tab) and
//! the vertical-tabs sidebar renderer. The sidebar is *prepared* here: it
//! renders `shadow_core::workspace::SidebarRow`s into any container the
//! caller hands it, so wiring it up later only needs a sidebar box plus a
//! `Workspace` field in `mod.rs` — no change to this file. Until then
//! [`App::render_flat_sidebar`] can drive the same renderer from the flat
//! `TabManager` order (pinned tabs first), which is exactly the projection
//! a one-space workspace produces.

use gtk::atk;
use gtk::atk::prelude::*;
use gtk::gdk;
use gtk::glib::translate::IntoGlib;
use gtk::glib::Cast;
use gtk::pango;
use gtk::prelude::*;
use webkit2gtk::WebViewExt;

use shadow_core::engine::{EngineKind, EnginePreference};
use shadow_core::omnibox::{address_bar_text, is_home_url, OMNIBOX_PLACEHOLDER};
use shadow_core::palette::format_ram;
use shadow_core::perf::{
    parse_proc_status, CHROMIUM_PRIOR_BYTES, SERVO_PRIOR_BYTES, WEBKIT_PRIOR_BYTES,
};
use shadow_core::tab::TabId;
use shadow_core::url::{is_web_url, strip_url_userinfo};
use shadow_core::workspace::{
    GroupColor, GroupId, PinKind, SidebarMode, SidebarPrefs, SidebarRow, SpaceId, Workspace,
    MAX_ESSENTIALS, MAX_KEEP_AWAKE, MAX_SPACES,
};

use super::tabs::{animate_popover_in, motion_enabled};
use super::{
    set_button_icon, set_button_icon_tinted, with_app, App, PaintedTabSig, TabMode, TabUi,
};
use crate::ui::{display_url, truncate_chars};

const BADGE_CLASSES: [&str; 6] = ["internal", "servo", "webkit", "cef", "asleep", "error"];
/// Marker class: context-menu handlers already attached to this widget.
/// (Tab widgets are built in `tabs.rs`; chrome attaches lazily on first
/// paint so no other file has to know about the menu.)
const CTX_READY_CLASS: &str = "sb-ctx-ready";
/// Marker class: last `Busy` state notified for a tab (bookkeeping only,
/// no CSS). Lets `paint_tab` notify ATK only on a real loading change.
const A11Y_BUSY_CLASS: &str = "sb-a11y-busy";

/// Ghi accessible name/description/role, chỉ ghi khi thật sự đổi để
/// paint_tab/sync_chrome (gọi rất thường) không spam sự kiện ATK.
/// Trả về true nếu có gì đó đã đổi — caller dùng làm tín hiệu đổi trạng
/// thái cho `set_a11y_state` (vd description của nút toggle mã hoá
/// pressed/unpressed).
fn set_a11y(
    widget: &impl IsA<gtk::Widget>,
    name: &str,
    description: Option<&str>,
    role: Option<atk::Role>,
) -> bool {
    let Some(acc) = widget.accessible() else {
        return false;
    };
    let mut changed = false;
    if acc.name().as_deref() != Some(name) {
        acc.set_name(name);
        changed = true;
    }
    if let Some(desc) = description {
        if acc.description().as_deref() != Some(desc) {
            acc.set_description(desc);
            changed = true;
        }
    }
    if let Some(role) = role {
        if acc.role() != role {
            acc.set_role(role);
            changed = true;
        }
    }
    changed
}

/// Báo state ATK (Selected/Pressed/Busy). Chỉ gọi khi giá trị đổi —
/// caller tự so với trạng thái trước (class "active", glyph, description).
///
/// `atk::State` của bindings là `u64` thô (AtkState), còn giá trị thật
/// truyền xuống `atk_object_notify_state_change` là hằng enum
/// AtkStateType (ATK_STATE_SELECTED=21, …) — đúng cách GTK C gọi hàm này.
fn set_a11y_state(widget: &impl IsA<gtk::Widget>, state: atk::StateType, on: bool) {
    if let Some(acc) = widget.accessible() {
        acc.notify_state_change(state.into_glib() as atk::State, on);
    }
}

/// Nút con của tab_root theo style class ("tab-main" / "tab-close").
/// TabUi không giữ handle hai nút này; class là hợp đồng với tabs.rs.
fn tab_child_button(tab: &TabUi, class: &str) -> Option<gtk::Button> {
    tab.tab_root
        .children()
        .into_iter()
        .find(|w| w.style_context().has_class(class))
        .and_downcast::<gtk::Button>()
}

/// Accessible name của một tab: tiêu đề + URL + hậu tố trạng thái,
/// không glyph trang trí (📌/◫/badge) — screen reader đọc glyph thành
/// tên ký tự Unicode vô nghĩa. Hàm thuần để test được định dạng.
fn tab_a11y_name(
    title: &str,
    url: &str,
    mode: TabMode,
    is_active: bool,
    pinned: bool,
    in_split: bool,
) -> String {
    let title = if title.trim().is_empty() {
        if mode == TabMode::Asleep {
            "Tab đang ngủ".to_string()
        } else {
            "Tab mới".to_string()
        }
    } else {
        truncate_chars(title, 80)
    };
    let url = if url.trim().is_empty() {
        "about:blank"
    } else {
        url
    };
    let mut name = format!("{title} — {}", display_url(url));
    if is_active {
        name.push_str(", đang chọn");
    }
    match mode {
        TabMode::Asleep => name.push_str(", đang ngủ để tiết kiệm RAM"),
        TabMode::Failed => name.push_str(", lỗi tải trang"),
        TabMode::Loading => name.push_str(", đang tải"),
        _ => {}
    }
    if pinned {
        name.push_str(", đã ghim");
    }
    if in_split {
        name.push_str(", trong chia đôi màn hình");
    }
    name
}

fn badge_for(mode: TabMode, engine: Option<EngineKind>) -> (&'static str, &'static str) {
    match mode {
        TabMode::Internal => ("⌂", "internal"),
        TabMode::Loading => (
            "…",
            match engine {
                Some(EngineKind::Servo) => "servo",
                Some(EngineKind::WebKit) => "webkit",
                Some(EngineKind::Chromium) => "cef",
                None => "internal",
            },
        ),
        TabMode::WebKit => ("W", "webkit"),
        TabMode::Servo => ("S", "servo"),
        TabMode::Cef => ("C", "cef"),
        TabMode::Asleep => ("z", "asleep"),
        TabMode::Failed => ("!", "error"),
    }
}

/// Where a tab RAM figure came from. Estimates must never read as
/// measurements (see `shadow_core::perf::RamSource`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RamKind {
    /// No renderer exists (asleep / internal / failed): really ~0.
    Zero,
    /// Read from `/proc/<servo_pid>/status` (RSS).
    MeasuredRss,
    /// Cold-start engine prior from `shadow_core::perf`.
    Estimate,
    Unknown,
}

/// Fallback RAM figure for one tab, used only when the perf sampler has
/// no fresh number for it (no snapshot yet, snapshot stale, or the tab is
/// not in the snapshot — e.g. Failed / Loading before an engine is
/// chosen). The real per-tab number comes from `App::perf`
/// (`PerfUiCache::tab_note`, sampled in `tick()`; see
/// `docs/PERF-SAMPLER.md` §8.2). Painting must never sample: it only
/// reads the cache or this labelled prior.
///
/// Only Servo tabs have a per-tab PID in the UI (`TabUi::servo_pid`), so
/// only they get a measured number here. WebKitGTK renderers and the
/// shared CEF helper show the core's engine prior, labelled as an
/// estimate.
fn ram_estimate(
    mode: TabMode,
    engine: Option<EngineKind>,
    servo_pid: Option<u32>,
) -> (Option<u64>, RamKind) {
    match mode {
        TabMode::Asleep | TabMode::Internal | TabMode::Failed => (Some(0), RamKind::Zero),
        _ => match engine {
            Some(EngineKind::Servo) => {
                if let Some(rss) = servo_pid.and_then(servo_rss_bytes) {
                    (Some(rss), RamKind::MeasuredRss)
                } else {
                    (Some(SERVO_PRIOR_BYTES), RamKind::Estimate)
                }
            }
            Some(EngineKind::WebKit) => (Some(WEBKIT_PRIOR_BYTES), RamKind::Estimate),
            Some(EngineKind::Chromium) => (Some(CHROMIUM_PRIOR_BYTES), RamKind::Estimate),
            None => (None, RamKind::Unknown),
        },
    }
}

fn servo_rss_bytes(pid: u32) -> Option<u64> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    parse_proc_status(&text).rss_bytes
}

fn ram_note(mode: TabMode, engine: Option<EngineKind>, servo_pid: Option<u32>) -> String {
    let (bytes, kind) = ram_estimate(mode, engine, servo_pid);
    match (bytes, kind) {
        (_, RamKind::Zero) => match mode {
            TabMode::Asleep => "RAM: 0 (đang ngủ, không renderer)".to_string(),
            TabMode::Failed => "RAM: 0 (không renderer)".to_string(),
            _ => "RAM: 0 renderer (trang nội bộ)".to_string(),
        },
        (Some(b), RamKind::MeasuredRss) => {
            format!(
                "RAM: {} (RSS đo từ tiến trình Servo)",
                format_ram(Some(b)).unwrap_or_default()
            )
        }
        (Some(b), RamKind::Estimate) => {
            let shared = if engine == Some(EngineKind::Chromium) {
                "; CEF dùng chung một tiến trình"
            } else {
                ""
            };
            format!(
                "RAM: ~{} (ước lượng theo nhân, chưa đo riêng tab{shared})",
                format_ram(Some(b)).unwrap_or_default()
            )
        }
        _ => "RAM: chưa rõ (chưa chọn nhân)".to_string(),
    }
}

fn engine_note(mode: TabMode, engine: Option<EngineKind>) -> String {
    match (mode, engine) {
        (TabMode::Asleep, _) => "Nhân: không (tab đang ngủ)".to_string(),
        (TabMode::Internal, _) => "Nhân: nội bộ (không renderer)".to_string(),
        (TabMode::Failed, _) => "Nhân: mọi nhân khả dụng đều thất bại".to_string(),
        (_, Some(e)) => format!("Nhân: {} · {}", e.display_name(), e.tagline()),
        (TabMode::Loading, None) => "Nhân: đang chọn…".to_string(),
        (_, None) => "Nhân: chưa dùng".to_string(),
    }
}

/// Multi-line tab tooltip: title / URL / engine / RAM / pin state.
/// `ram` is the finished RAM line (sampler note verbatim, or the labelled
/// fallback from [`ram_note`]) — the tooltip never re-derives a figure.
fn tab_tooltip(
    title: &str,
    url: &str,
    mode: TabMode,
    engine: Option<EngineKind>,
    ram: &str,
    pinned: bool,
    in_split: bool,
) -> String {
    let title = if title.trim().is_empty() {
        "Tab mới".to_string()
    } else {
        truncate_chars(title, 80)
    };
    let url = if url.trim().is_empty() {
        "about:blank"
    } else {
        url
    };
    let mut lines = vec![
        title,
        display_url(url),
        engine_note(mode, engine),
        ram.to_string(),
    ];
    if pinned {
        lines.push("📌 Đã ghim (không tự ngủ, đóng tab khác vẫn giữ)".to_string());
    }
    if in_split {
        lines.push("◫ Đang chia đôi màn hình (split) — Ctrl+Alt+S để đóng".to_string());
    }
    lines.push("Chuột phải: menu tab · Click giữa: đóng tab".to_string());
    lines.join("\n")
}

/// The form of a tab URL that may go on the clipboard. Userinfo is
/// stripped: the clipboard is readable by every app in the session
/// and `clipboard.store()` hands it to the clipboard manager, which
/// may persist it — an embedded `user:pass@` must not ride along.
/// Trimming first stops padding from defeating the strip.
fn clipboard_url(url: &str) -> String {
    strip_url_userinfo(url.trim())
}

/// Which tabs a bulk-close would remove. Pinned tabs always survive
/// (Chrome's rule), including pinned tabs to the right of the target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CloseScope {
    Others,
    Right,
}

fn close_victims(order: &[(TabId, bool)], target: TabId, scope: CloseScope) -> Vec<TabId> {
    let Some(pos) = order.iter().position(|(id, _)| *id == target) else {
        return Vec::new();
    };
    order
        .iter()
        .enumerate()
        .filter(|(i, (id, pinned))| {
            !pinned
                && *id != target
                && match scope {
                    CloseScope::Others => true,
                    CloseScope::Right => *i > pos,
                }
        })
        .map(|(_, (id, _))| *id)
        .collect()
}

/// One-space workspace projection of the flat tab list, for rendering the
/// sidebar before `App` owns a real `Workspace`. Order is preserved;
/// pinned tabs land in the workspace "Đã ghim" section.
fn workspace_from_tabs(order: &[(TabId, bool)]) -> Workspace {
    let mut ws = Workspace::new();
    for (id, pinned) in order {
        if ws.register_tab(*id, None, 0).is_ok() && *pinned {
            let _ = ws.set_pin(*id, PinKind::Pinned);
        }
    }
    ws
}

/// Sidebar rows equal as *rendered*: `is_active` (paint_tab owns
/// the active class) and group `has_active` (not rendered) are
/// ignored, so a plain tab switch does not rebuild the sidebar.
fn sidebar_rows_render_equal(a: &[SidebarRow], b: &[SidebarRow]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(x, y)| match (x, y) {
            (
                SidebarRow::Section {
                    kind: k1,
                    count: c1,
                },
                SidebarRow::Section {
                    kind: k2,
                    count: c2,
                },
            ) => k1 == k2 && c1 == c2,
            (
                SidebarRow::GroupHeader {
                    group_id: g1,
                    name: n1,
                    color: col1,
                    collapsed: col1d,
                    tab_count: t1,
                    ..
                },
                SidebarRow::GroupHeader {
                    group_id: g2,
                    name: n2,
                    color: col2,
                    collapsed: col2d,
                    tab_count: t2,
                    ..
                },
            ) => g1 == g2 && n1 == n2 && col1 == col2 && col1d == col2d && t1 == t2,
            (SidebarRow::Tab(r1), SidebarRow::Tab(r2)) => {
                r1.tab_id == r2.tab_id
                    && r1.space_id == r2.space_id
                    && r1.group_id == r2.group_id
                    && r1.group_color == r2.group_color
                    && r1.pin == r2.pin
                    && r1.keep_awake == r2.keep_awake
                    && r1.split_role == r2.split_role
                    && r1.indent == r2.indent
            }
            _ => false,
        })
}

/// Paint one tab pill/row: active + pinned classes, engine badge, title,
/// and the RAM/engine tooltip (on both the row and the badge itself).
fn paint_tab(
    tab: &mut TabUi,
    is_active: bool,
    pinned: bool,
    in_split: bool,
    ram: &str,
    workspace_note: &str,
) {
    // Whole-paint skip: `sync_chrome` runs this for every tab on
    // every 1s tick (plus every navigation event), and each setter
    // below queues style recalc / relayout / redraw for the strip
    // even when nothing changed. The viewport loading sync stays
    // outside the skip (a viewport can be attached between paints;
    // `set_loading` itself is guarded against redundant redraws).
    if tab.painted.as_ref().is_some_and(|sig| {
        sig.is_active == is_active
            && sig.pinned == pinned
            && sig.in_split == in_split
            && sig.mode == tab.mode
            && sig.active_engine == tab.active_engine
            && sig.loading == tab.loading
            && sig.title == tab.title
            && sig.url == tab.url
            && sig.ram == ram
            && sig.workspace_note == workspace_note
    }) {
        if let Some(vp) = &tab.viewport {
            vp.set_loading(tab.loading);
        }
        return;
    }
    tab.painted = Some(PaintedTabSig {
        is_active,
        pinned,
        in_split,
        mode: tab.mode,
        active_engine: tab.active_engine,
        loading: tab.loading,
        title: tab.title.clone(),
        url: tab.url.clone(),
        ram: ram.to_string(),
        workspace_note: workspace_note.to_string(),
    });

    let root_ctx = tab.tab_root.style_context();
    // Previous Selected state, before the class is overwritten below:
    // ATK is only notified on a real change.
    let was_active = root_ctx.has_class("active");
    for (class, on) in [
        ("active", is_active),
        ("pinned", pinned),
        ("split", in_split),
    ] {
        if on && !root_ctx.has_class(class) {
            root_ctx.add_class(class);
        } else if !on && root_ctx.has_class(class) {
            root_ctx.remove_class(class);
        }
    }

    let (badge, class) = badge_for(tab.mode, tab.active_engine);
    if tab.tab_badge.text() != badge {
        tab.tab_badge.set_text(badge);
    }
    let ctx = tab.tab_badge.style_context();
    if !ctx.has_class(class) {
        for c in BADGE_CLASSES {
            ctx.remove_class(c);
        }
        ctx.add_class(class);
    }
    let badge_tip = format!("{}\n{}", engine_note(tab.mode, tab.active_engine), ram);
    if tab.tab_badge.tooltip_text().as_deref() != Some(badge_tip.as_str()) {
        tab.tab_badge.set_tooltip_text(Some(&badge_tip));
    }

    let base_title = if tab.mode == TabMode::Asleep && tab.title.trim().is_empty() {
        "Tab đang ngủ".to_string()
    } else if tab.title.trim().is_empty() {
        "Tab mới".to_string()
    } else {
        truncate_chars(&tab.title, 28)
    };
    let shown_title = match (in_split, pinned) {
        (true, true) => format!("◫ 📌 {base_title}"),
        (true, false) => format!("◫ {base_title}"),
        (false, true) => format!("📌 {base_title}"),
        (false, false) => base_title,
    };
    if tab.tab_title.text() != shown_title.as_str() {
        tab.tab_title.set_text(&shown_title);
    }
    let mut tooltip = tab_tooltip(
        &tab.title,
        &tab.url,
        tab.mode,
        tab.active_engine,
        ram,
        pinned,
        in_split,
    );
    if !workspace_note.is_empty() {
        tooltip.push('\n');
        tooltip.push_str(workspace_note);
    }
    if tab.tab_root.tooltip_text().as_deref() != Some(tooltip.as_str()) {
        tab.tab_root.set_tooltip_text(Some(&tooltip));
    }

    // ---- accessibility (ATK) + roving focus ----
    // Badge/title are decorative for ATK: engine + title already live in
    // the tab button's name/description, so blank names stop Orca reading
    // the glyph ("W", "📌 …") separately. (If a label's empty name still
    // falls back to its text on some ATK, the fallback plan is a spoken
    // badge name — see docs/ACCESSIBILITY-ATK-IMPLEMENTATION.md §3.1.)
    set_a11y(&tab.tab_badge, "", None, None);
    set_a11y(&tab.tab_title, "", None, None);
    if let Some(main_btn) = tab_child_button(tab, "tab-main") {
        set_a11y(
            &main_btn,
            &tab_a11y_name(&tab.title, &tab.url, tab.mode, is_active, pinned, in_split),
            Some(&tooltip),
            Some(atk::Role::PageTab),
        );
        if was_active != is_active {
            set_a11y_state(&main_btn, atk::StateType::Selected, is_active);
        }
        let was_busy = root_ctx.has_class(A11Y_BUSY_CLASS);
        if was_busy != tab.loading {
            if tab.loading {
                root_ctx.add_class(A11Y_BUSY_CLASS);
            } else {
                root_ctx.remove_class(A11Y_BUSY_CLASS);
            }
            set_a11y_state(&main_btn, atk::StateType::Busy, tab.loading);
        }
        // Roving focus: only the active tab is in the Tab order. This
        // overrides tabs.rs's set_can_focus(false) at runtime until that
        // file gets its own patch (see the focus-order comment on
        // sync_chrome).
        if main_btn.can_focus() != is_active {
            main_btn.set_can_focus(is_active);
        }
    }
    if let Some(close_btn) = tab_child_button(tab, "tab-close") {
        let close_name = if tab.title.trim().is_empty() {
            "Đóng tab mới".to_string()
        } else {
            format!("Đóng tab {}", truncate_chars(&tab.title, 28))
        };
        set_a11y(&close_btn, &close_name, None, Some(atk::Role::PushButton));
        // Never in the Tab order, but named for ATK tree navigation.
        if close_btn.can_focus() {
            close_btn.set_can_focus(false);
        }
    }

    if let Some(vp) = &tab.viewport {
        vp.set_loading(tab.loading);
    }
}

/// Attach right-click (context menu) + middle-click (close) handlers to a
/// tab row and its buttons, once. Idempotent via [`CTX_READY_CLASS`], so
/// it is safe to call on every paint.
fn ensure_tab_context_menu(tab: &TabUi, weak: &std::rc::Weak<std::cell::RefCell<App>>) {
    // Fast path: tab_root's children (main + close buttons) are
    // fixed at build time and marked together with the root on the
    // first call, so a marked root means everything is attached.
    // Without this, every paint allocated a widget Vec + children
    // list per tab just to rediscover that.
    if tab.tab_root.style_context().has_class(CTX_READY_CLASS) {
        return;
    }
    let mut widgets: Vec<gtk::Widget> = vec![tab.tab_root.clone().upcast()];
    widgets.extend(tab.tab_root.children());
    for widget in widgets {
        if widget.style_context().has_class(CTX_READY_CLASS) {
            continue;
        }
        widget.style_context().add_class(CTX_READY_CLASS);
        widget.add_events(gdk::EventMask::BUTTON_PRESS_MASK);
        let weak = weak.clone();
        let id = tab.id;
        widget.connect_button_press_event(move |_, event| match event.button() {
            3 => {
                let event = event.clone();
                with_app(&weak, |app| app.show_tab_context_menu(id, &event));
                glib::Propagation::Stop
            }
            2 => {
                with_app(&weak, |app| app.close_tab(id));
                glib::Propagation::Stop
            }
            _ => glib::Propagation::Proceed,
        });
    }
}

/// One tab-context-menu item. `a11y_name`/`a11y_desc` override the label
/// for ATK when the label carries decorative glyphs (📌/◫/✓) or hides
/// state in a mark; plain-text labels are already good accessible names.
fn add_menu_item(
    menu: &gtk::Menu,
    weak: &std::rc::Weak<std::cell::RefCell<App>>,
    label: String,
    sensitive: bool,
    a11y_name: Option<&str>,
    a11y_desc: Option<&str>,
    f: Box<dyn Fn(&mut App)>,
) {
    let item = gtk::MenuItem::with_label(&label);
    item.set_sensitive(sensitive);
    if let Some(name) = a11y_name {
        set_a11y(&item, name, a11y_desc, None);
    } else if let Some(desc) = a11y_desc {
        set_a11y(&item, &label, Some(desc), None);
    }
    let weak = weak.clone();
    item.connect_activate(move |_| {
        with_app(&weak, |app| f(app));
    });
    menu.append(&item);
}

/// Append a labelled submenu to `menu`, returning it for items.
/// Submenus share the tab-menu styling class.
fn add_submenu(menu: &gtk::Menu, label: &str) -> gtk::Menu {
    let item = gtk::MenuItem::with_label(label);
    let submenu = gtk::Menu::new();
    submenu.style_context().add_class("tab-context-menu");
    item.set_submenu(Some(&submenu));
    menu.append(&item);
    submenu
}

/// Show a freshly built context menu at the pointer and destroy it on
/// hide so repeated right-clicks do not accumulate hidden menus.
fn popup_menu(menu: &gtk::Menu, event: &gdk::EventButton, motion: bool) {
    menu.connect_hide(|m| {
        // SAFETY: menu is already hidden; no other Rust reference is
        // used after this callback (items only hold Weak<App>).
        unsafe { m.destroy() }
    });
    menu.show_all();
    menu.popup_at_pointer(Some(&**event));
    // Motion (70 ms fade-in, opacity only — see tabs::animate_popover_in).
    animate_popover_in(menu.upcast_ref(), motion);
}

type ColorApply = std::rc::Rc<dyn Fn(&mut App, GroupColor)>;
type TextApply = Box<dyn FnOnce(&mut App, String)>;

/// Colour picker submenu shared by space/group menus: 9 colours with
/// a coloured dot, tick on the current one.
fn add_color_submenu(
    menu: &gtk::Menu,
    weak: &std::rc::Weak<std::cell::RefCell<App>>,
    current: GroupColor,
    apply: ColorApply,
) {
    let submenu = add_submenu(menu, "Màu");
    for color in GroupColor::all() {
        let mark = if color == current { "✓ " } else { "   " };
        let item = gtk::MenuItem::new();
        let label = gtk::Label::new(None);
        label.set_markup(&format!(
            "{mark}<span foreground=\"{}\">●</span> {}",
            color.hex(),
            color.label()
        ));
        label.set_xalign(0.0);
        item.add(&label);
        set_a11y(
            &item,
            &format!("Màu {}", color.label()),
            (color == current).then_some("Đang dùng"),
            None,
        );
        let weak = weak.clone();
        let apply = apply.clone();
        item.connect_activate(move |_| {
            with_app(&weak, |app| apply(app, color));
        });
        submenu.append(&item);
    }
}

/// One-line text prompt (space/group name, space icon) shared by all
/// workspace menus. Non-blocking: the dialog answers through
/// `with_app`, so it never runs a nested main loop while `App` is
/// borrowed by the menu handler that opened it. Empty text is fine —
/// core `clean_name` falls back to a default name.
fn prompt_text(
    weak: &std::rc::Weak<std::cell::RefCell<App>>,
    parent: Option<&gtk::Window>,
    title: &str,
    initial: &str,
    hint: &str,
    apply: TextApply,
) {
    let dialog = gtk::Dialog::with_buttons(
        Some(title),
        parent,
        gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
        &[
            ("Huỷ", gtk::ResponseType::Cancel),
            ("OK", gtk::ResponseType::Accept),
        ],
    );
    dialog.set_default_size(340, -1);
    dialog.set_default_response(gtk::ResponseType::Accept);
    let body = dialog.content_area();
    body.set_spacing(6);
    body.set_margin_start(14);
    body.set_margin_end(14);
    body.set_margin_top(10);
    body.set_margin_bottom(6);
    let hint_label = gtk::Label::new(Some(hint));
    hint_label.set_xalign(0.0);
    hint_label.set_line_wrap(true);
    body.pack_start(&hint_label, false, false, 0);
    let entry = gtk::Entry::new();
    entry.set_text(initial);
    entry.set_activates_default(true);
    body.pack_start(&entry, false, false, 0);
    let apply = std::cell::RefCell::new(Some(apply));
    let weak = weak.clone();
    let entry_for_response = entry.clone();
    dialog.connect_response(move |dialog, response| {
        if response == gtk::ResponseType::Accept {
            if let Some(apply) = apply.borrow_mut().take() {
                let text = entry_for_response.text().to_string();
                with_app(&weak, |app| apply(app, text));
            }
        }
        // SAFETY: response already delivered; nothing else holds the
        // dialog (the entry clone dies with this closure).
        unsafe { dialog.destroy() }
    });
    dialog.show_all();
    entry.grab_focus();
    entry.select_region(0, -1);
}

impl App {
    pub(super) fn focus_address(&mut self) {
        // Ctrl+L / Alt+D is deliberate engagement: arm the omnibox
        // focus-open before grabbing focus (startup focus is not
        // armed and must not pop suggestions — see OmniboxUi).
        self.omnibox.focus_open_armed = true;
        self.addr.set_placeholder_text(Some(OMNIBOX_PLACEHOLDER));
        self.addr.grab_focus();
        // Chrome behaviour: home starts empty (placeholder showing,
        // ready to type a search); any real URL is selected whole so
        // the first keystroke replaces it.
        if is_home_url(&self.addr.text()) {
            self.addr.set_text("");
        } else {
            self.addr.select_region(0, -1);
        }
    }

    /// Finished RAM line for one tab: the perf sampler's note verbatim
    /// when a fresh snapshot covers the tab, else the labelled prior
    /// fallback. Read-only — sampling happens in `tick()` only
    /// (`docs/PERF-SAMPLER.md` §8).
    fn tab_ram_note(&self, tab: &TabUi) -> String {
        self.perf
            .tab_note(tab.id, std::time::Instant::now())
            .unwrap_or_else(|| ram_note(tab.mode, tab.active_engine, tab.servo_pid))
    }

    /// RAM lines for every tab, computed before any mutable tab
    /// borrow so reading `self.perf` never overlaps it. Aligned
    /// `(id, ram, workspace_note)` rows in one Vec: this runs on
    /// every tick, and two HashMaps per sync were pure allocation
    /// churn for a lookup the aligned order makes unnecessary.
    fn tab_paint_notes(&self) -> Vec<(TabId, String, String)> {
        let now = std::time::Instant::now();
        self.tab_uis
            .values()
            .map(|t| {
                let ram = self
                    .perf
                    .tab_note(t.id, now)
                    .unwrap_or_else(|| ram_note(t.mode, t.active_engine, t.servo_pid));
                (t.id, ram, self.workspace_note(t.id))
            })
            .collect()
    }

    /// Tooltip line naming the workspace placement (Essential /
    /// keep-awake / group / non-active space) so horizontal tabs
    /// still expose it (wiring doc §7). Empty when unremarkable.
    fn workspace_note(&self, id: TabId) -> String {
        let Some(p) = self.workspace.placement(id) else {
            return String::new();
        };
        let mut parts: Vec<String> = Vec::new();
        if p.pin == PinKind::Essential {
            parts.push("Ghim mọi space (Essential)".into());
        }
        if p.keep_awake {
            parts.push("Giữ luôn thức (không tự ngủ)".into());
        }
        if let Some(g) = p.group_id.and_then(|gid| self.workspace.group(gid)) {
            parts.push(format!("Nhóm: {}", g.name));
        }
        if p.space_id != self.workspace.active_space_id() {
            if let Some(s) = self.workspace.space(p.space_id) {
                parts.push(format!("Space: {}", s.name));
            }
        }
        parts.join(" · ")
    }

    fn update_tab_visuals(&mut self) {
        let notes = self.tab_paint_notes();
        let active = self.tabs.active_id();
        let split = self.visible_split();
        let weak = self.me.clone();
        // Roving-focus rescue: remember if keyboard focus was on a tab
        // button before repainting (paint_tab drops can_focus from the
        // previously active tab). Only then may focus be handed to the
        // new active tab — never steal it from the address bar / page.
        // Found by walking the focused widget's parent chain once,
        // not by scanning every tab's children.
        let focused_tab = self
            .window
            .as_ref()
            .and_then(|w| w.focused_widget())
            .and_then(|focused| {
                let mut ancestors: Vec<usize> = Vec::new();
                let mut cur = Some(focused);
                while let Some(widget) = cur {
                    ancestors.push(widget.as_ptr() as usize);
                    cur = widget.parent();
                }
                self.tab_uis
                    .iter()
                    .find(|(_, tab)| ancestors.contains(&(tab.tab_root.as_ptr() as usize)))
                    .map(|(id, _)| *id)
            });
        for (id, ram, ws_note) in &notes {
            let pinned = self.tabs.get(*id).is_some_and(|t| t.pinned);
            let Some(tab) = self.tab_uis.get_mut(id) else {
                continue;
            };
            ensure_tab_context_menu(tab, &weak);
            paint_tab(
                tab,
                active == Some(*id),
                pinned,
                split.is_some_and(|pair| pair.contains(*id)),
                ram,
                ws_note,
            );
        }
        if let (Some(old), Some(active_id)) = (focused_tab, active) {
            if old != active_id {
                // Grab only when focus is gone or still stranded on the
                // now-inactive tab; if it already moved to the
                // page/address bar, leave it there.
                let stranded = self
                    .tab_uis
                    .get(&old)
                    .and_then(|t| tab_child_button(t, "tab-main"))
                    .is_some_and(|b| b.has_focus());
                if let Some(tab) = self.tab_uis.get(&active_id) {
                    let focus_gone = tab
                        .tab_root
                        .toplevel()
                        .and_downcast::<gtk::Window>()
                        .and_then(|w| w.focused_widget())
                        .is_none();
                    if stranded || focus_gone {
                        if let Some(main_btn) = tab_child_button(tab, "tab-main") {
                            main_btn.grab_focus();
                        }
                    }
                }
            }
        }
    }

    /// Refresh just one tab's badge/title (cheap path used by engine events).
    pub(super) fn refresh_tab_chrome(&mut self, tab_id: TabId) {
        let active = self.tabs.active_id();
        let pinned = self.tabs.get(tab_id).is_some_and(|t| t.pinned);
        let in_split = self
            .visible_split()
            .is_some_and(|pair| pair.contains(tab_id));
        let weak = self.me.clone();
        // RAM line first: reading `self.perf` must not overlap the
        // mutable tab borrow below.
        let Some(ram) = self.tab_uis.get(&tab_id).map(|t| self.tab_ram_note(t)) else {
            return;
        };
        let ws_note = self.workspace_note(tab_id);
        let Some(tab) = self.tab_uis.get_mut(&tab_id) else {
            return;
        };
        ensure_tab_context_menu(tab, &weak);
        paint_tab(
            tab,
            active == Some(tab_id),
            pinned,
            in_split,
            &ram,
            &ws_note,
        );
    }

    /// Pane headers + headerbar toggle mirror the visible split:
    /// focused pane marked ●, the other ○; titles follow live updates
    /// because `sync_chrome` calls this on every chrome refresh.
    pub(super) fn sync_split_chrome(&mut self) {
        let Some(pair) = self.visible_split() else {
            self.btn_split_toggle.style_context().remove_class("active");
            self.btn_split_toggle
                .set_tooltip_text(Some("Chia đôi màn hình (Ctrl+Alt+S)"));
            if set_a11y(
                &self.btn_split_toggle,
                "Chia đôi màn hình (Ctrl+Alt+S)",
                Some("Chia đôi màn hình (Ctrl+Alt+S)"),
                Some(atk::Role::ToggleButton),
            ) {
                set_a11y_state(&self.btn_split_toggle, atk::StateType::Pressed, false);
            }
            return;
        };
        self.btn_split_toggle.style_context().add_class("active");
        self.btn_split_toggle.set_tooltip_text(Some(
            "Đang chia đôi màn hình — bấm để đóng, giữ cả hai tab (Ctrl+Alt+S)",
        ));
        if set_a11y(
            &self.btn_split_toggle,
            "Chia đôi màn hình (Ctrl+Alt+S)",
            Some("Đang chia đôi màn hình — bấm để đóng, giữ cả hai tab (Ctrl+Alt+S)"),
            Some(atk::Role::ToggleButton),
        ) {
            set_a11y_state(&self.btn_split_toggle, atk::StateType::Pressed, true);
        }
        let active = self.tabs.active_id();
        for (btn, id, side) in [
            (&self.split_primary_btn, pair.primary, "Trái"),
            (&self.split_secondary_btn, pair.secondary, "Phải"),
        ] {
            let title = self
                .tab_uis
                .get(&id)
                .map(|t| {
                    if t.title.trim().is_empty() {
                        "Tab mới".to_string()
                    } else {
                        truncate_chars(&t.title, 42)
                    }
                })
                .unwrap_or_else(|| "Tab mới".to_string());
            let mark = if active == Some(id) { "●" } else { "○" };
            let label = format!("{mark} ◫ {side} · {title}");
            if btn.label().as_deref() != Some(label.as_str()) {
                btn.set_label(&label);
            }
            // Accessible name without the ●/○/◫ glyphs; visible label
            // above keeps them for sighted users.
            let pane_name = format!(
                "Nửa {} màn hình: {title}{}",
                side.to_lowercase(),
                if active == Some(id) {
                    ", đang focus"
                } else {
                    ""
                }
            );
            set_a11y(btn, &pane_name, None, Some(atk::Role::PushButton));
            btn.set_can_focus(true);
            if active == Some(id) {
                btn.style_context().add_class("active");
            } else {
                btn.style_context().remove_class("active");
            }
        }
    }

    // ------------------------------------------------------ tab context menu

    fn tab_order_pinned(&self) -> Vec<(TabId, bool)> {
        self.tabs.tabs().iter().map(|t| (t.id, t.pinned)).collect()
    }

    /// Right-click menu for one tab. Built fresh on every popup so pin
    /// state, engine preference and bulk-close counts are never stale.
    fn show_tab_context_menu(&mut self, id: TabId, event: &gdk::EventButton) {
        let Some(tab) = self.tab_uis.get(&id) else {
            return;
        };
        let pinned = self.tabs.get(id).is_some_and(|t| t.pinned);
        let preference = tab.preference;
        let url = if is_web_url(&tab.loaded_url) {
            tab.loaded_url.clone()
        } else {
            tab.url.clone()
        };
        let header_title = truncate_chars(
            if tab.title.trim().is_empty() {
                "Tab mới"
            } else {
                &tab.title
            },
            40,
        );
        let header_ram = self.tab_ram_note(tab);
        let header = format!(
            "{}{header_title} — {header_ram}",
            if pinned { "📌 " } else { "" }
        );
        // Accessible name: same text without the 📌 glyph.
        let header_a11y = format!("{header_title} — {header_ram}");
        let order = self.tab_order_pinned();
        let others = close_victims(&order, id, CloseScope::Others).len();
        let right = close_victims(&order, id, CloseScope::Right).len();
        let engine_ready = [
            (EnginePreference::Auto, true),
            (
                EnginePreference::Servo,
                self.engine_available(EngineKind::Servo),
            ),
            (
                EnginePreference::WebKit,
                self.engine_available(EngineKind::WebKit),
            ),
            (
                EnginePreference::Chromium,
                self.engine_available(EngineKind::Chromium),
            ),
        ];
        // Workspace placement snapshot for the pin/group/space block.
        // The menu is built fresh per popup, so this cannot go stale.
        let placement = self.workspace.placement(id).cloned();
        let pin_kind = placement.as_ref().map(|p| p.pin).unwrap_or_default();
        let keep_awake = placement.as_ref().is_some_and(|p| p.keep_awake);
        let home_space = placement
            .as_ref()
            .map(|p| p.space_id)
            .unwrap_or_else(|| self.workspace.active_space_id());
        let current_group = placement.as_ref().and_then(|p| p.group_id);
        let essentials_full =
            pin_kind != PinKind::Essential && self.workspace.essentials().len() >= MAX_ESSENTIALS;
        let keep_awake_full = !keep_awake && self.workspace.keep_awake_count() >= MAX_KEEP_AWAKE;
        let spaces: Vec<(SpaceId, String, GroupColor)> = self
            .workspace
            .spaces()
            .iter()
            .map(|s| (s.id, s.name.clone(), s.color))
            .collect();
        let home_groups: Vec<(GroupId, String, GroupColor)> = self
            .workspace
            .groups_in_space(home_space)
            .iter()
            .map(|g| (g.id, g.name.clone(), g.color))
            .collect();
        let weak = self.me.clone();

        let menu = gtk::Menu::new();
        menu.style_context().add_class("tab-context-menu");

        let add = |menu: &gtk::Menu, label: String, sensitive: bool, f: Box<dyn Fn(&mut App)>| {
            add_menu_item(menu, &weak, label, sensitive, None, None, f);
        };
        let add_named = |menu: &gtk::Menu,
                         label: String,
                         sensitive: bool,
                         a11y_name: &str,
                         a11y_desc: Option<&str>,
                         f: Box<dyn Fn(&mut App)>| {
            add_menu_item(menu, &weak, label, sensitive, Some(a11y_name), a11y_desc, f);
        };

        add_named(&menu, header, false, &header_a11y, None, Box::new(|_| {}));
        menu.append(&gtk::SeparatorMenuItem::new());
        add(
            &menu,
            "Nhân bản tab".into(),
            !url.trim().is_empty(),
            Box::new(move |app| {
                app.duplicate_tab(id);
            }),
        );
        // Pin: three explicit states with a tick on the current one
        // (wiring doc §7) — never two independent toggles. Essential
        // is disabled at the cap instead of failing after the click.
        let pin_menu = add_submenu(&menu, "Ghim");
        for (kind, label, sensitive) in [
            (PinKind::None, "Không ghim".to_string(), true),
            (PinKind::Pinned, "Ghim trong space này".to_string(), true),
            (
                PinKind::Essential,
                if essentials_full {
                    format!("Ghim mọi space (Essential, tối đa {MAX_ESSENTIALS})")
                } else {
                    "Ghim mọi space (Essential)".to_string()
                },
                !essentials_full,
            ),
        ] {
            let mark = if kind == pin_kind { "✓ " } else { "   " };
            add_named(
                &pin_menu,
                format!("{mark}{label}"),
                sensitive && kind != pin_kind,
                &label,
                (kind == pin_kind).then_some("Đang dùng"),
                Box::new(move |app| app.set_pin_kind(id, kind)),
            );
        }
        add(
            &menu,
            if keep_awake {
                "✓ Giữ tab luôn thức (không tự ngủ)".into()
            } else if keep_awake_full {
                format!("Giữ tab luôn thức (không tự ngủ, tối đa {MAX_KEEP_AWAKE})")
            } else {
                "Giữ tab luôn thức (không tự ngủ)".into()
            },
            !keep_awake_full,
            Box::new(move |app| app.toggle_keep_awake_ui(id)),
        );
        // Group submenu: pinned/essential tabs cannot group (core
        // rule) — say so in place instead of letting the click fail.
        let group_menu = add_submenu(&menu, "Nhóm");
        if pin_kind.is_pinned() {
            add(
                &group_menu,
                "Tab đang ghim không vào nhóm được".into(),
                false,
                Box::new(|_| {}),
            );
        } else {
            add(
                &group_menu,
                "Nhóm mới với tab này…".into(),
                true,
                Box::new(move |app| app.prompt_new_group(id)),
            );
            if !home_groups.is_empty() {
                group_menu.append(&gtk::SeparatorMenuItem::new());
            }
            for (gid, name, color) in &home_groups {
                let gid = *gid;
                let mark = if current_group == Some(gid) {
                    "✓ "
                } else {
                    "   "
                };
                let item = gtk::MenuItem::new();
                let label = gtk::Label::new(None);
                label.set_markup(&format!(
                    "{mark}<span foreground=\"{}\">●</span> {}",
                    color.hex(),
                    gtk::glib::markup_escape_text(name)
                ));
                label.set_xalign(0.0);
                item.add(&label);
                item.set_sensitive(current_group != Some(gid));
                set_a11y(
                    &item,
                    &format!("Vào nhóm {name}"),
                    (current_group == Some(gid)).then_some("Đang ở nhóm này"),
                    None,
                );
                let weak_item = weak.clone();
                item.connect_activate(move |_| {
                    with_app(&weak_item, |app| app.assign_group_ui(id, Some(gid)));
                });
                group_menu.append(&item);
            }
            if current_group.is_some() {
                group_menu.append(&gtk::SeparatorMenuItem::new());
                add(
                    &group_menu,
                    "Rời nhóm".into(),
                    true,
                    Box::new(move |app| app.assign_group_ui(id, None)),
                );
            }
        }
        // Move-to-space submenu; the home space is ticked (for an
        // Essential this is its home — it renders in every space).
        if spaces.len() > 1 {
            let space_menu = add_submenu(&menu, "Chuyển sang space");
            for (sid, name, color) in &spaces {
                let sid = *sid;
                let is_home = sid == home_space;
                let mark = if is_home { "✓ " } else { "   " };
                let suffix = if is_home && pin_kind == PinKind::Essential {
                    " (home)"
                } else {
                    ""
                };
                let item = gtk::MenuItem::new();
                let label = gtk::Label::new(None);
                label.set_markup(&format!(
                    "{mark}<span foreground=\"{}\">●</span> {}{suffix}",
                    color.hex(),
                    gtk::glib::markup_escape_text(name)
                ));
                label.set_xalign(0.0);
                item.add(&label);
                item.set_sensitive(!is_home);
                set_a11y(
                    &item,
                    &format!("Chuyển sang space {name}"),
                    is_home.then_some("Space hiện tại"),
                    None,
                );
                let weak_item = weak.clone();
                item.connect_activate(move |_| {
                    with_app(&weak_item, |app| app.move_tab_to_space_ui(id, sid));
                });
                space_menu.append(&item);
            }
        }
        add(
            &menu,
            "Sao chép URL".into(),
            !url.trim().is_empty(),
            Box::new(move |app| app.copy_tab_url(id)),
        );
        // Split entries: pair this tab with the active one, or focus /
        // dissolve when this tab already is a pane.
        match self.visible_split() {
            Some(pair) if pair.contains(id) => {
                add_named(
                    &menu,
                    "◫ Tập trung nửa màn hình này".into(),
                    true,
                    "Tập trung nửa màn hình này",
                    None,
                    Box::new(move |app| app.select_tab(id)),
                );
                add_named(
                    &menu,
                    "◫ Đóng chia đôi (giữ cả hai tab)".into(),
                    true,
                    "Đóng chia đôi (giữ cả hai tab)",
                    None,
                    Box::new(move |app| {
                        app.close_split_ui(true);
                    }),
                );
            }
            Some(_) => {
                add_named(
                    &menu,
                    "◫ Đang chia đôi rồi (đóng trước, Ctrl+Alt+S)".into(),
                    false,
                    "Đang chia đôi rồi (đóng trước, Ctrl+Alt+S)",
                    None,
                    Box::new(|_| {}),
                );
            }
            None => {
                add_named(
                    &menu,
                    "◫ Chia đôi với tab đang mở (Ctrl+Alt+S)".into(),
                    true,
                    "Chia đôi với tab đang mở (Ctrl+Alt+S)",
                    None,
                    Box::new(move |app| app.split_with_tab(id)),
                );
            }
        }
        menu.append(&gtk::SeparatorMenuItem::new());

        // Engine switch submenu: applies to *this* tab, active or not.
        let engine_item = gtk::MenuItem::with_label("Đổi nhân trình duyệt cho tab này");
        let submenu = gtk::Menu::new();
        submenu.style_context().add_class("tab-context-menu");
        for (pref, ready) in engine_ready {
            let mark = if pref == preference { "✓ " } else { "   " };
            let suffix = if ready { "" } else { " (chưa sẵn sàng)" };
            // The ✓ mark is visual only: name spells out the action and
            // the description carries "Đang dùng" for the current pref.
            let engine_a11y = format!(
                "Đổi nhân sang {}{suffix}",
                crate::ui::home::pref_label(pref)
            );
            add_named(
                &submenu,
                format!("{mark}{}{suffix}", crate::ui::home::pref_label(pref)),
                ready && pref != preference,
                &engine_a11y,
                (pref == preference).then_some("Đang dùng"),
                Box::new(move |app| app.set_tab_preference(id, pref)),
            );
        }
        engine_item.set_submenu(Some(&submenu));
        menu.append(&engine_item);
        menu.append(&gtk::SeparatorMenuItem::new());

        add(
            &menu,
            format!("Đóng tab khác ({others}, giữ tab ghim)"),
            others > 0,
            Box::new(move |app| app.close_tabs_scope(id, CloseScope::Others)),
        );
        add(
            &menu,
            format!("Đóng tab bên phải ({right}, giữ tab ghim)"),
            right > 0,
            Box::new(move |app| app.close_tabs_scope(id, CloseScope::Right)),
        );
        add(
            &menu,
            "Đóng tab".into(),
            true,
            Box::new(move |app| app.close_tab(id)),
        );

        // GTK's grab keeps the popped-up menu alive; destroy it on hide
        // so repeated right-clicks do not accumulate hidden menus.
        menu.connect_hide(|m| {
            // SAFETY: menu is already hidden; no other Rust reference is
            // used after this callback (items only hold Weak<App>).
            unsafe { m.destroy() }
        });
        menu.show_all();
        menu.popup_at_pointer(Some(&**event));
        // Motion (70 ms fade-in, opacity only).
        animate_popover_in(menu.upcast_ref(), motion_enabled(&self.storage));
    }

    fn duplicate_tab(&mut self, id: TabId) {
        let Some(url) = self.tab_uis.get(&id).map(|t| {
            if is_web_url(&t.loaded_url) {
                t.loaded_url.clone()
            } else {
                t.url.clone()
            }
        }) else {
            return;
        };
        if url.trim().is_empty() {
            return;
        }
        // Preference travels with the duplicate, like Chrome.
        let preference = self.tab_uis.get(&id).map(|t| t.preference);
        self.open_new_tab(url, true);
        if let (Some(pref), Some(new_id)) = (preference, self.tabs.active_id()) {
            if let Some(tab) = self.tab_uis.get_mut(&new_id) {
                tab.preference = pref;
            }
        }
        self.sync_chrome();
    }

    /// Pin-button semantics (Pinned ⇄ None, Essential → None) through
    /// the single pin writer in tabs.rs (wiring doc §3).
    #[allow(dead_code)]
    fn toggle_pin_tab(&mut self, id: TabId) {
        let pinned = self.tabs.get(id).is_some_and(|t| t.pinned);
        self.set_pin_kind(
            id,
            if pinned {
                PinKind::None
            } else {
                PinKind::Pinned
            },
        );
    }

    // ------------------------------------------- workspace menus/actions

    /// Assign/remove group membership from the tab menu.
    pub(super) fn assign_group_ui(&mut self, id: TabId, group: Option<GroupId>) {
        match self.workspace.assign_tab_to_group(id, group) {
            Ok(_) => {
                self.workspace_commit();
                match group.and_then(|gid| self.workspace.group(gid)) {
                    Some(g) => {
                        let name = g.name.clone();
                        self.toast(format!("Đã vào nhóm “{name}”"));
                    }
                    None => self.toast("Đã rời nhóm"),
                }
            }
            Err(e) => self.toast(format!("{e}")),
        }
    }

    /// "Nhóm mới với tab này…" — name prompt, then the atomic core
    /// create-with-tabs in the tab's home space.
    pub(super) fn prompt_new_group(&mut self, id: TabId) {
        let Some(home) = self.workspace.placement(id).map(|p| p.space_id) else {
            return;
        };
        let weak = self.me.clone();
        prompt_text(
            &weak,
            self.window.as_ref(),
            "Nhóm mới",
            "",
            "Tên nhóm (để trống thì lấy tên mặc định):",
            Box::new(move |app, name| {
                match app
                    .workspace
                    .create_group_with_tabs(home, &name, None, &[id])
                {
                    Ok(gid) => {
                        app.workspace_commit();
                        if let Some(g) = app.workspace.group(gid) {
                            let gname = g.name.clone();
                            app.toast(format!("Đã tạo nhóm “{gname}”"));
                        }
                    }
                    Err(e) => app.toast(format!("{e}")),
                }
            }),
        );
    }

    /// "+" on the space switcher: name prompt → create → switch.
    fn prompt_new_space(&mut self) {
        if self.workspace.spaces().len() >= MAX_SPACES {
            self.toast(format!("Tối đa {MAX_SPACES} space"));
            return;
        }
        let weak = self.me.clone();
        prompt_text(
            &weak,
            self.window.as_ref(),
            "Space mới",
            "",
            "Tên space (để trống thì lấy tên mặc định):",
            Box::new(
                move |app, name| match app.workspace.create_space(&name, None) {
                    Ok(sid) => app.switch_space(sid),
                    Err(e) => app.toast(format!("{e}")),
                },
            ),
        );
    }

    /// Right-click menu on a space switcher dot.
    fn show_space_context_menu(&mut self, sid: SpaceId, event: &gdk::EventButton) {
        let Some(space) = self.workspace.space(sid).cloned() else {
            return;
        };
        let weak = self.me.clone();
        let menu = gtk::Menu::new();
        menu.style_context().add_class("tab-context-menu");
        let add = |label: String, sensitive: bool, f: Box<dyn Fn(&mut App)>| {
            add_menu_item(&menu, &weak, label, sensitive, None, None, f);
        };
        add(format!("Space: {}", space.name), false, Box::new(|_| {}));
        menu.append(&gtk::SeparatorMenuItem::new());
        if self.workspace.active_space_id() != sid {
            add(
                "Chuyển sang space này".into(),
                true,
                Box::new(move |app| app.switch_space(sid)),
            );
        }
        let (name, icon) = (space.name.clone(), space.icon.clone());
        add(
            "Đổi tên…".into(),
            true,
            Box::new(move |app| {
                let weak = app.me.clone();
                let initial = name.clone();
                prompt_text(
                    &weak,
                    app.window.as_ref(),
                    "Đổi tên space",
                    &initial,
                    "Tên space:",
                    Box::new(
                        move |app, text| match app.workspace.rename_space(sid, &text) {
                            Ok(()) => app.workspace_commit(),
                            Err(e) => app.toast(format!("{e}")),
                        },
                    ),
                );
            }),
        );
        add_color_submenu(
            &menu,
            &weak,
            space.color,
            std::rc::Rc::new(move |app: &mut App, color| {
                match app.workspace.set_space_color(sid, color) {
                    Ok(()) => app.workspace_commit(),
                    Err(e) => app.toast(format!("{e}")),
                }
            }),
        );
        add(
            "Icon…".into(),
            true,
            Box::new(move |app| {
                let weak = app.me.clone();
                let initial = icon.clone();
                prompt_text(
                    &weak,
                    app.window.as_ref(),
                    "Icon space",
                    &initial,
                    "Icon ngắn (tối đa 4 ký tự, để trống để bỏ):",
                    Box::new(
                        move |app, text| match app.workspace.set_space_icon(sid, &text) {
                            Ok(()) => app.workspace_commit(),
                            Err(e) => app.toast(format!("{e}")),
                        },
                    ),
                );
            }),
        );
        if let Some(active) = self.tabs.active_id() {
            let already_home = self.workspace.placement(active).map(|p| p.space_id) == Some(sid);
            add(
                "Chuyển tab đang mở vào đây".into(),
                !already_home,
                Box::new(move |app| app.move_tab_to_space_ui(active, sid)),
            );
        }
        menu.append(&gtk::SeparatorMenuItem::new());
        add(
            "Xoá space (giữ mọi tab)".into(),
            self.workspace.spaces().len() > 1,
            Box::new(move |app| {
                let name = app
                    .workspace
                    .space(sid)
                    .map(|s| s.name.clone())
                    .unwrap_or_default();
                match app.workspace.delete_space(sid) {
                    Ok(outcome) => {
                        let fallback = app
                            .workspace
                            .space(outcome.fallback_space)
                            .map(|s| s.name.clone())
                            .unwrap_or_default();
                        let moved = outcome.moved_tabs.len();
                        app.workspace_commit();
                        app.toast(format!(
                            "Đã xoá space “{name}”, {moved} tab chuyển sang “{fallback}”"
                        ));
                    }
                    Err(e) => app.toast(format!("{e}")),
                }
            }),
        );
        popup_menu(&menu, event, motion_enabled(&self.storage));
    }

    /// Right-click menu on a group header.
    fn show_group_context_menu(&mut self, gid: GroupId, event: &gdk::EventButton) {
        let Some(group) = self.workspace.group(gid).cloned() else {
            return;
        };
        let members = self.workspace.tabs_in_group(gid);
        let weak = self.me.clone();
        let menu = gtk::Menu::new();
        menu.style_context().add_class("tab-context-menu");
        let add = |label: String, sensitive: bool, f: Box<dyn Fn(&mut App)>| {
            add_menu_item(&menu, &weak, label, sensitive, None, None, f);
        };
        add(
            format!("Nhóm: {} ({} tab)", group.name, members.len()),
            false,
            Box::new(|_| {}),
        );
        menu.append(&gtk::SeparatorMenuItem::new());
        add(
            if group.collapsed {
                "Mở rộng nhóm".into()
            } else {
                "Thu gọn nhóm".into()
            },
            true,
            Box::new(move |app| app.toggle_group_collapsed_ui(gid)),
        );
        let name = group.name.clone();
        add(
            "Đổi tên…".into(),
            true,
            Box::new(move |app| {
                let weak = app.me.clone();
                let initial = name.clone();
                prompt_text(
                    &weak,
                    app.window.as_ref(),
                    "Đổi tên nhóm",
                    &initial,
                    "Tên nhóm:",
                    Box::new(
                        move |app, text| match app.workspace.rename_group(gid, &text) {
                            Ok(()) => app.workspace_commit(),
                            Err(e) => app.toast(format!("{e}")),
                        },
                    ),
                );
            }),
        );
        add_color_submenu(
            &menu,
            &weak,
            group.color,
            std::rc::Rc::new(move |app: &mut App, color| {
                match app.workspace.set_group_color(gid, color) {
                    Ok(()) => app.workspace_commit(),
                    Err(e) => app.toast(format!("{e}")),
                }
            }),
        );
        if let Some(active) = self.tabs.active_id() {
            let placement = self.workspace.placement(active);
            let can_add = placement.is_some_and(|p| {
                p.space_id == group.space_id && !p.pin.is_pinned() && p.group_id != Some(gid)
            });
            add(
                "Thêm tab đang mở vào nhóm".into(),
                can_add,
                Box::new(move |app| app.assign_group_ui(active, Some(gid))),
            );
        }
        menu.append(&gtk::SeparatorMenuItem::new());
        add(
            "Bỏ nhóm (giữ mọi tab)".into(),
            true,
            Box::new(move |app| match app.workspace.delete_group(gid) {
                Ok(members) => {
                    app.workspace_commit();
                    app.toast(format!("Đã bỏ nhóm, {} tab ở lại", members.len()));
                }
                Err(e) => app.toast(format!("{e}")),
            }),
        );
        let close_members = members.clone();
        add(
            format!("Đóng mọi tab trong nhóm ({})", members.len()),
            !members.is_empty(),
            Box::new(move |app| {
                for tab in &close_members {
                    app.close_tab(*tab);
                }
                app.sync_chrome();
            }),
        );
        popup_menu(&menu, event, motion_enabled(&self.storage));
    }

    fn toggle_group_collapsed_ui(&mut self, gid: GroupId) {
        match self.workspace.toggle_group_collapsed(gid) {
            Ok(_) => self.workspace_commit(),
            Err(e) => self.toast(format!("{e}")),
        }
    }

    /// Space switcher row at the sidebar foot (wiring doc §5). The
    /// container is found/created inside `sidebar_panel` by class —
    /// `mod.rs` owns the panel layout and needs no new field. Dots
    /// are rebuilt on every `sync_tab_layout`; left-click switches,
    /// right-click opens the space menu, "+" creates a space. On the
    /// 56px rail the dots stack vertically and stay usable.
    pub(super) fn render_space_switcher(&mut self, rail: bool) {
        // `sync_tab_layout` calls this on every tab switch; the
        // dots only change with the space set / active space /
        // rail mode, so skip the teardown+rebuild otherwise.
        let signature = (
            rail,
            self.workspace.active_space_id(),
            self.workspace
                .spaces()
                .iter()
                .map(|s| {
                    (
                        s.id,
                        s.name.clone(),
                        s.icon.clone(),
                        s.color.hex().to_string(),
                    )
                })
                .collect::<Vec<_>>(),
        );
        if self.space_switcher_cache.as_ref() == Some(&signature)
            && self
                .sidebar_panel
                .children()
                .iter()
                .any(|c| c.style_context().has_class("space-switcher"))
        {
            return;
        }
        self.space_switcher_cache = Some(signature);
        for child in self.sidebar_panel.children() {
            if child.style_context().has_class("space-switcher") {
                self.sidebar_panel.remove(&child);
            }
        }
        let row = gtk::FlowBox::new();
        row.style_context().add_class("space-switcher");
        row.set_selection_mode(gtk::SelectionMode::None);
        row.set_homogeneous(true);
        row.set_max_children_per_line(if rail { 1 } else { 8 });
        row.set_min_children_per_line(1);
        row.set_column_spacing(2);
        row.set_row_spacing(2);
        row.set_halign(gtk::Align::Fill);
        row.set_hexpand(true);
        row.set_margin_start(if rail { 4 } else { 10 });
        row.set_margin_end(if rail { 4 } else { 10 });
        row.set_margin_top(6);
        row.set_margin_bottom(8);
        let active_space = self.workspace.active_space_id();
        let weak = self.me.clone();
        for space in self.workspace.spaces().to_vec() {
            let is_active = space.id == active_space;
            let btn = gtk::Button::new();
            btn.style_context().add_class("sidebar-add");
            btn.style_context().add_class("space-dot");
            if is_active {
                btn.style_context().add_class("active");
            }
            btn.set_can_focus(false);
            btn.set_relief(gtk::ReliefStyle::None);
            let glyph = if space.icon.trim().is_empty() {
                "●".to_string()
            } else {
                space.icon.clone()
            };
            let label = gtk::Label::new(None);
            // Active dot is larger + underlined so colour is never
            // the only signal (name is in the tooltip/a11y name).
            let glyph = gtk::glib::markup_escape_text(&glyph);
            label.set_markup(&if is_active {
                format!(
                    "<span foreground=\"{}\" size=\"large\"><u>{glyph}</u></span>",
                    space.color.hex()
                )
            } else {
                format!(
                    "<span foreground=\"{}\" size=\"medium\">{glyph}</span>",
                    space.color.hex()
                )
            });
            btn.add(&label);
            btn.set_tooltip_text(Some(&format!(
                "Space “{}”{} — nhóm tab riêng, bấm để chuyển · Chuột phải: đổi tên/màu",
                space.name,
                if is_active { " — đang mở" } else { "" }
            )));
            set_a11y(
                &btn,
                &format!("Chuyển sang space {}", space.name),
                is_active.then_some("Đang mở"),
                Some(atk::Role::ToggleButton),
            );
            let sid = space.id;
            let weak_click = weak.clone();
            btn.connect_clicked(move |_| {
                with_app(&weak_click, |app| app.switch_space(sid));
            });
            btn.add_events(gdk::EventMask::BUTTON_PRESS_MASK);
            let weak_menu = weak.clone();
            btn.connect_button_press_event(move |_, event| {
                if event.button() == 3 {
                    let event = event.clone();
                    with_app(&weak_menu, |app| app.show_space_context_menu(sid, &event));
                    glib::Propagation::Stop
                } else {
                    glib::Propagation::Proceed
                }
            });
            row.add(&btn);
        }
        let add_btn = gtk::Button::new();
        set_button_icon(&add_btn, &["list-add-symbolic"], "+", 16);
        add_btn.style_context().add_class("sidebar-add");
        add_btn.style_context().add_class("space-add");
        add_btn.set_can_focus(false);
        add_btn.set_relief(gtk::ReliefStyle::None);
        add_btn.set_sensitive(self.workspace.spaces().len() < MAX_SPACES);
        add_btn.set_tooltip_text(Some("Space mới — tạo nhóm tab riêng (vd Học / Giải trí)"));
        set_a11y(&add_btn, "Tạo space mới", None, Some(atk::Role::PushButton));
        let weak_add = weak.clone();
        add_btn.connect_clicked(move |_| {
            with_app(&weak_add, |app| app.prompt_new_space());
        });
        row.add(&add_btn);
        self.sidebar_panel.pack_end(&row, false, false, 0);
        row.show_all();
    }

    pub(super) fn copy_tab_url(&mut self, id: TabId) {
        let Some(url) = self.tab_uis.get(&id).map(|t| {
            if is_web_url(&t.loaded_url) {
                t.loaded_url.clone()
            } else {
                t.url.clone()
            }
        }) else {
            return;
        };
        if url.trim().is_empty() {
            return;
        }
        // Never put embedded credentials on the clipboard (see
        // `clipboard_url`); the tab itself keeps navigating with
        // the original URL.
        let url = clipboard_url(&url);
        let clipboard = gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD);
        clipboard.set_text(&url);
        clipboard.store();
        self.toast("Đã chép URL của tab");
    }

    /// Engine preference for a specific tab (the toolbar picker only
    /// covers the active one via `tabs::set_preference`).
    fn set_tab_preference(&mut self, id: TabId, pref: EnginePreference) {
        let Some(tab) = self.tab_uis.get_mut(&id) else {
            return;
        };
        if tab.preference == pref {
            return;
        }
        tab.preference = pref;
        let mode = tab.mode;
        let url = tab.url.clone();
        if matches!(mode, TabMode::Internal | TabMode::Asleep) {
            self.toast(format!(
                "Nhân cho tab này: {} (áp dụng khi mở trang web)",
                crate::ui::home::pref_label(pref)
            ));
            self.sync_chrome();
            return;
        }
        let url = if url.trim().is_empty() {
            "shadow://home".to_string()
        } else {
            url
        };
        self.navigate_tab(id, &url);
        self.sync_chrome();
    }

    fn close_tabs_scope(&mut self, id: TabId, scope: CloseScope) {
        let victims = close_victims(&self.tab_order_pinned(), id, scope);
        if victims.is_empty() {
            return;
        }
        // Land on the target first so closing the active tab does not
        // wake a chain of background tabs one by one.
        if self.tabs.active_id().is_some_and(|a| victims.contains(&a)) {
            self.select_tab(id);
        }
        for victim in victims {
            self.close_tab(victim);
        }
        self.sync_chrome();
    }

    // ------------------------------------------------- vertical tabs sidebar
    //
    // Điểm nối (mod.rs, khi bật vertical tabs):
    //   1. Thêm `workspace: Workspace` + `sidebar_box: gtk::Box` vào App,
    //      đặt sidebar_box (Orientation::Vertical) cạnh stack, ẩn tab_box
    //      ngang (hoặc giữ cả hai theo SidebarPrefs).
    //   2. register_tab/unregister_tab trong open_new_tab/close_tab,
    //      touch_tab trong select_tab, toggle_pinned trong toggle_pin_tab.
    //   3. Sau mỗi thay đổi tab set: `render_workspace_sidebar(&sidebar_box.clone(), &workspace.clone())`
    //      (clone vì render cần &mut App để reparent tab_root).
    //   4. CSS cho .sidebar-section/.sidebar-group/.sidebar-row trong
    //      style.rs (chưa có — hàng tab vẫn dùng style .tab hiện tại).

    /// Render workspace sidebar rows into `container`, reparenting the
    /// existing tab rows. Section/group headers are rebuilt each call;
    /// tab widgets are reused, so engine state and menu handlers survive.
    #[allow(dead_code)]
    pub(super) fn render_sidebar_rows(&mut self, container: &gtk::Box, rows: &[SidebarRow]) {
        // Fill the panel/scroll viewport width; expansion stops at the
        // panel, which pins hexpand=false (see apply_sidebar_prefs).
        container.set_halign(gtk::Align::Fill);
        container.set_hexpand(true);
        // Tab switches call this via `sync_tab_layout` with rows
        // that differ only in `is_active`/`has_active` — neither is
        // rendered here (the active class is paint_tab's job, the
        // group header ignores has_active). Rebuilding then would
        // destroy every header widget and reparent every tab row
        // for a pure selection change, so skip when the rendered
        // structure is unchanged and rows are still in place.
        let container_ptr = container.as_ptr() as usize;
        let unchanged = self
            .sidebar_rows_cache
            .as_ref()
            .is_some_and(|(ptr, cached)| {
                *ptr == container_ptr && sidebar_rows_render_equal(cached, rows)
            })
            && rows.iter().all(|row| match row {
                SidebarRow::Tab(tab_row) => self.tab_uis.get(&tab_row.tab_id).is_some_and(|tab| {
                    tab.tab_root.parent().as_ref() == Some(container.upcast_ref::<gtk::Widget>())
                }),
                _ => true,
            });
        if unchanged {
            self.update_tab_visuals();
            return;
        }
        self.sidebar_rows_cache = Some((container_ptr, rows.to_vec()));
        for child in container.children() {
            container.remove(&child);
        }
        for row in rows {
            match row {
                SidebarRow::Section { kind, count } => {
                    let label = gtk::Label::new(Some(&format!("{} · {count}", kind.label())));
                    label.style_context().add_class("sidebar-section");
                    label.set_halign(gtk::Align::Start);
                    // Headers must never widen the panel past 240px.
                    label.set_ellipsize(pango::EllipsizeMode::End);
                    label.set_max_width_chars(24);
                    label.set_width_chars(1);
                    label.set_xalign(0.0);
                    container.pack_start(&label, false, false, 0);
                }
                SidebarRow::GroupHeader {
                    group_id,
                    name,
                    color,
                    collapsed,
                    tab_count,
                    has_active,
                } => {
                    // Clickable header (wiring doc §6): left-click
                    // toggles collapse, right-click opens the group
                    // menu. Classes stay on the button so the existing
                    // .sidebar-group CSS (incl. colour bar) applies.
                    let gid = *group_id;
                    let btn = gtk::Button::new();
                    btn.style_context().add_class("sidebar-group");
                    btn.style_context().add_class(color.as_str());
                    btn.set_relief(gtk::ReliefStyle::None);
                    btn.set_can_focus(false);
                    btn.set_halign(gtk::Align::Fill);
                    btn.set_tooltip_text(Some(
                        "Nhóm tab — bấm: thu gọn/mở rộng · Chuột phải: đổi tên/màu, bỏ nhóm",
                    ));
                    let label = gtk::Label::new(None);
                    label.set_halign(gtk::Align::Start);
                    label.set_ellipsize(pango::EllipsizeMode::End);
                    label.set_max_width_chars(22);
                    label.set_width_chars(1);
                    label.set_xalign(0.0);
                    label.set_markup(&format!(
                        "{} <span foreground=\"{}\">●</span> {} ({tab_count}){}",
                        if *collapsed { "▸" } else { "▾" },
                        color.hex(),
                        gtk::glib::markup_escape_text(name),
                        if *has_active { " · đang mở" } else { "" }
                    ));
                    btn.add(&label);
                    // Accessible name in plain words: no ▸/▾/● glyphs, no
                    // group colour (colour is never the only signal; the
                    // group name carries it).
                    let group_a11y = format!(
                        "Nhóm {name}, {tab_count} tab, {}{}",
                        if *collapsed {
                            "đang thu gọn"
                        } else {
                            "đang mở rộng"
                        },
                        if *has_active {
                            ", chứa tab đang mở"
                        } else {
                            ""
                        }
                    );
                    set_a11y(&btn, &group_a11y, None, Some(atk::Role::ToggleButton));
                    let weak = self.me.clone();
                    let weak_click = weak.clone();
                    btn.connect_clicked(move |_| {
                        with_app(&weak_click, |app| app.toggle_group_collapsed_ui(gid));
                    });
                    btn.add_events(gdk::EventMask::BUTTON_PRESS_MASK);
                    btn.connect_button_press_event(move |_, event| {
                        if event.button() == 3 {
                            let event = event.clone();
                            with_app(&weak, |app| app.show_group_context_menu(gid, &event));
                            glib::Propagation::Stop
                        } else {
                            glib::Propagation::Proceed
                        }
                    });
                    container.pack_start(&btn, false, false, 0);
                }
                SidebarRow::Tab(row) => {
                    let Some(tab) = self.tab_uis.get(&row.tab_id) else {
                        continue;
                    };
                    let root = tab.tab_root.clone();
                    if let Some(parent) = root.parent() {
                        if let Ok(parent) = parent.downcast::<gtk::Container>() {
                            parent.remove(&root);
                        }
                    }
                    let ctx = root.style_context();
                    ctx.add_class("sidebar-row");
                    for (class, on) in [
                        ("essential", row.pin == PinKind::Essential),
                        ("keep-awake", row.keep_awake),
                        ("split", row.split_role.is_some()),
                    ] {
                        if on {
                            ctx.add_class(class);
                        } else {
                            ctx.remove_class(class);
                        }
                    }
                    root.set_margin_start(i32::from(row.indent) * 16);
                    root.set_halign(gtk::Align::Fill);
                    root.set_hexpand(true);
                    container.pack_start(&root, false, false, 0);
                }
            }
        }
        container.show_all();
        self.update_tab_visuals();
    }

    /// Sidebar for the workspace's active space.
    #[allow(dead_code)]
    pub(super) fn render_workspace_sidebar(
        &mut self,
        container: &gtk::Box,
        workspace: &Workspace,
    ) -> Result<(), String> {
        let rows = workspace
            .sidebar_rows(workspace.active_space_id(), self.tabs.active_id())
            .map_err(|e| e.to_string())?;
        self.render_sidebar_rows(container, &rows);
        Ok(())
    }

    /// Sidebar from the flat tab list alone (pinned first) — usable today,
    /// before `App` owns a `Workspace`.
    #[allow(dead_code)]
    pub(super) fn render_flat_sidebar(&mut self, container: &gtk::Box) {
        let workspace = workspace_from_tabs(&self.tab_order_pinned());
        let _ = self.render_workspace_sidebar(container, &workspace);
    }

    /// Apply persisted sidebar prefs (width/visibility) for a window
    /// width: 240px expanded, 56px rail, hidden per prefs.
    ///
    /// `set_size_request` alone is only a minimum. The panel also
    /// needs an explicit `hexpand=false`: tab rows inside it expand
    /// to fill the panel, and GTK propagates that flag up through
    /// every ancestor without an explicit setting, so the content
    /// row treated the panel as a second expanding child and split
    /// the page's extra space with it (~755px allocated on wide
    /// windows, rows stranded at natural width on the right).
    /// Pinning expand off + halign Start makes the allocation the
    /// size request, provided row natural widths stay under it
    /// (title/header ellipsize caps in tabs.rs / render_sidebar_rows).
    pub(super) fn apply_sidebar_prefs(
        container: &gtk::Box,
        prefs: &SidebarPrefs,
        window_width_px: u32,
    ) -> SidebarMode {
        let mode = prefs.effective_mode(window_width_px);
        container.set_hexpand(false);
        container.set_halign(gtk::Align::Start);
        container.set_visible(mode != SidebarMode::Hidden);
        container.set_size_request(prefs.sidebar_width_px(mode) as i32, -1);
        let ctx = container.style_context();
        for (class, on) in [
            ("rail", mode == SidebarMode::Rail),
            ("expanded", mode == SidebarMode::Expanded),
        ] {
            if on {
                ctx.add_class(class);
            } else {
                ctx.remove_class(class);
            }
        }
        mode
    }

    /// Status-bar RAM: the whole process tree (shell + shared engine
    /// overhead + renderers) from the perf sampler, label included in
    /// the string — no extra `~RAM` prefix. Falls back to the old sum
    /// of per-tab figures (mixed measured / estimated, hence `~`) only
    /// when there is no fresh snapshot.
    fn total_ram_note(&self) -> String {
        if let Some(note) = self.perf.total_note(std::time::Instant::now()) {
            return note;
        }
        let total: u64 = self
            .tab_uis
            .values()
            .filter_map(|t| ram_estimate(t.mode, t.active_engine, t.servo_pid).0)
            .sum();
        format!(
            "~RAM {}",
            format_ram(Some(total)).unwrap_or_else(|| "0 B".into())
        )
    }

    /// Static accessible names/roles for toolbar + headerbar toggles,
    /// plus runtime `can_focus` override (mod.rs builds these with
    /// `set_can_focus(false)`; insensitive buttons are skipped by Tab
    /// automatically). `set_a11y` no-ops when nothing changed, so this
    /// is safe on every sync. Shortcut hints mirror the tooltips and
    /// only name chords that are wired (registry + window handler);
    /// see docs/UX-FIRST-USE-AUDIT.md for the focus-dependent gaps.
    fn sync_toolbar_a11y(&mut self) {
        for (btn, name) in [
            (&self.btn_back, "Quay lại (Alt+Mũi tên trái)"),
            (&self.btn_forward, "Tiến tới (Alt+Mũi tên phải)"),
            (&self.btn_reload, "Tải lại trang (Ctrl+R)"),
            (&self.btn_stop, "Dừng tải trang (Esc)"),
        ] {
            set_a11y(btn, name, None, Some(atk::Role::PushButton));
            btn.set_can_focus(true);
        }
        set_a11y(
            &self.addr,
            "Thanh địa chỉ và tìm kiếm (Ctrl+L)",
            Some("Nhập địa chỉ hoặc từ khoá, Enter để mở, Alt+Enter mở tab mới"),
            None,
        );
        set_a11y(
            &self.engine_combo,
            "Nhân trình duyệt cho tab hiện tại",
            Some("Auto tự chọn nhân nhẹ nhất; nhân lỗi thì tự chuyển nhân dự phòng"),
            None,
        );
        self.engine_combo.set_can_focus(true);
        self.btn_split_toggle.set_can_focus(true);
        // Sidebar (vertical-tabs) toggle: description encodes the state,
        // so a description change is exactly a Pressed change.
        if set_a11y(
            &self.btn_sidebar_toggle,
            "Tab dọc (Ctrl+Alt+V)",
            Some(if self.vertical_tabs {
                "Đang bật tab dọc"
            } else {
                "Đang tắt tab dọc"
            }),
            Some(atk::Role::ToggleButton),
        ) {
            set_a11y_state(
                &self.btn_sidebar_toggle,
                atk::StateType::Pressed,
                self.vertical_tabs,
            );
        }
        self.btn_sidebar_toggle.set_can_focus(true);
        // Star name/role here; its Pressed state follows `starred` in
        // sync_chrome where the bookmark lookup already happens.
        set_a11y(
            &self.btn_star,
            "Thêm/bỏ dấu trang cho trang này (Ctrl+D)",
            None,
            Some(atk::Role::ToggleButton),
        );
        self.btn_star.set_can_focus(true);
    }

    /// Synchronize toolbar, engine picker, address entry, tab strip and status
    /// bar with the active tab and policy state.
    // Accessibility (ATK) + focus order — xem docs/ACCESSIBILITY-ATK-IMPLEMENTATION.md
    //
    // Accessible name/role/state được ghi tại đúng điểm đồng bộ chrome:
    //   paint_tab()        -> tab (PageTab + Selected/Busy), badge/title rỗng
    //                         (trang trí), nút đóng tab có name riêng;
    //   sync_chrome()      -> toolbar, addr, engine_combo, btn_star
    //                         (ToggleButton + Pressed), status bar (Statusbar);
    //   sync_split_chrome()-> split toggle (ToggleButton + Pressed), pane header;
    //   show_tab_context_menu() / render_sidebar_rows() -> name bỏ glyph trang trí.
    // Tooltip giữ cho chuột; name không chứa glyph (◀ ☆ 📌 ◫ ●) và không hứa
    // phím tắt chưa nối thật.
    //
    // Focus order kỳ vọng (Tab từ đầu cửa sổ, theo thứ tự pack ở mod.rs):
    //   headerbar (sidebar toggle -> split toggle -> tab active [roving]
    //              -> tab mới -> menu)
    //   -> toolbar (back -> forward -> reload -> stop -> home -> addr
    //               -> engine_combo -> star; nút insensitive tự bị bỏ qua)
    //   -> pane header split (nếu mở) -> trang.
    // Status bar/toast không focusable. Roving focus + bật can_focus cho
    // toolbar được ghi đè tại runtime ở đây/paint_tab vì set_can_focus(false)
    // gốc nằm ở mod.rs/tabs.rs — bỏ ghi đè khi hai file đó được patch riêng.
    // F6 nhảy vùng + focus-chain (trang ngay sau addr) thuộc patch mod.rs,
    // xem docs/ACCESSIBILITY-SHORTCUTS.md mục 4.
    pub(super) fn sync_chrome(&mut self) {
        self.update_tab_visuals();
        self.sync_split_chrome();
        self.sync_toolbar_a11y();

        let Some(id) = self.tabs.active_id() else {
            return;
        };
        let Some(tab) = self.tab_uis.get(&id) else {
            return;
        };

        // ---- toolbar sensitivity & history buttons ----
        let webkit_hist = match (&tab.webview, tab.mode) {
            (Some(view), TabMode::WebKit) => Some((view.can_go_back(), view.can_go_forward())),
            _ => None,
        };
        let back_ok = match tab.mode {
            TabMode::WebKit => webkit_hist.map(|(b, _)| b).unwrap_or(false),
            TabMode::Servo => tab.active_engine == Some(EngineKind::Servo) && tab.servo_back,
            TabMode::Cef => tab.active_engine == Some(EngineKind::Chromium) && tab.can_back,
            _ => false,
        };
        let fwd_ok = match tab.mode {
            TabMode::WebKit => webkit_hist.map(|(_, f)| f).unwrap_or(false),
            TabMode::Servo => tab.active_engine == Some(EngineKind::Servo) && tab.servo_forward,
            TabMode::Cef => tab.active_engine == Some(EngineKind::Chromium) && tab.can_forward,
            _ => false,
        };
        let reload_ok = matches!(
            tab.mode,
            TabMode::WebKit | TabMode::Servo | TabMode::Cef | TabMode::Failed | TabMode::Asleep
        );
        let stop_ok = tab.loading
            && matches!(
                tab.active_engine,
                Some(EngineKind::WebKit) | Some(EngineKind::Chromium)
            );
        // Guarded setters: sync_chrome runs every tick, and each
        // unguarded set queues style/relayout work even unchanged.
        for (btn, ok) in [
            (&self.btn_back, back_ok),
            (&self.btn_forward, fwd_ok),
            (&self.btn_reload, reload_ok),
            (&self.btn_stop, stop_ok),
        ] {
            if btn.is_sensitive() != ok {
                btn.set_sensitive(ok);
            }
        }
        // Chrome merges reload/stop into one slot: stop only while
        // loading, reload otherwise. Same 32px slot either way, so
        // the rest of the toolbar never shifts.
        if self.btn_stop.is_visible() != stop_ok {
            self.btn_stop.set_visible(stop_ok);
        }
        if self.btn_reload.is_visible() == stop_ok {
            self.btn_reload.set_visible(!stop_ok);
        }

        // ---- bookmark star ----
        let star_url = if is_web_url(&tab.loaded_url) {
            Some(tab.loaded_url.clone())
        } else if is_web_url(&tab.url) {
            Some(tab.url.clone())
        } else {
            None
        };
        let starred = star_url
            .as_deref()
            .and_then(|u| self.storage.find_bookmark_by_url(u).ok().flatten())
            .is_some();
        // Swap the star vector icon only on a real state change:
        // sync_chrome runs on every tick and reloading the pixbuf
        // each time would churn the icon theme for nothing. The
        // "starred" class below is the previous-state record.
        if self.btn_star.style_context().has_class("starred") != starred {
            if starred {
                set_button_icon_tinted(
                    &self.btn_star,
                    &["starred-symbolic"],
                    "★",
                    18,
                    (255, 209, 102),
                );
            } else {
                set_button_icon(
                    &self.btn_star,
                    &["non-starred-symbolic", "starred-symbolic"],
                    "☆",
                    18,
                );
            }
        }
        if self.btn_star.is_sensitive() != star_url.is_some() {
            self.btn_star.set_sensitive(star_url.is_some());
        }
        // Description encodes starred/unstarred, so its change is
        // exactly the Pressed change ATK needs notified.
        if set_a11y(
            &self.btn_star,
            "Thêm/bỏ dấu trang cho trang này (Ctrl+D)",
            Some(if starred {
                "Đã thêm dấu trang"
            } else {
                "Chưa thêm dấu trang"
            }),
            Some(atk::Role::ToggleButton),
        ) {
            set_a11y_state(&self.btn_star, atk::StateType::Pressed, starred);
        }
        if starred {
            self.btn_star.style_context().add_class("starred");
        } else {
            self.btn_star.style_context().remove_class("starred");
        }

        // ---- address entry (do not clobber while the user is typing) ----
        if !self.addr.has_focus() {
            let url = if tab.loading || tab.loaded_url.is_empty() {
                &tab.url
            } else {
                &tab.loaded_url
            };
            // Home shows the placeholder, never `shadow://home`
            // (PhiShadow 22/12/2026: clicking it would not select /
            // clear for searching). Other pages show the real URL.
            let shown = address_bar_text(url);
            if self.addr.text() != shown {
                self.addr.set_text(shown);
            }
            if self.addr.placeholder_text().as_deref() != Some(OMNIBOX_PLACEHOLDER) {
                self.addr.set_placeholder_text(Some(OMNIBOX_PLACEHOLDER));
            }
        }

        // ---- engine preference picker ----
        let pref_id = pref_to_id(tab.preference);
        if self.engine_combo.active_id().as_deref() != Some(pref_id) {
            self.suppress_combo = true;
            self.engine_combo.set_active_id(Some(pref_id));
            self.suppress_combo = false;
        }

        // ---- status bar ----
        let left = match tab.mode {
            TabMode::Loading => {
                let eng = tab
                    .active_engine
                    .map(|e| e.display_name())
                    .unwrap_or("nhân");
                format!("Đang tải {} … · {}", display_url(&tab.url), eng)
            }
            TabMode::Failed => "Không mở được trang — mọi nhân khả dụng đều thất bại".to_string(),
            TabMode::Asleep => "Tab đang ngủ để tiết kiệm RAM — chọn lại để đánh thức".to_string(),
            TabMode::Internal => {
                if tab.url == "about:blank" {
                    "Trang trống".to_string()
                } else {
                    "shadow://home — trang chủ nội bộ của Trivane".to_string()
                }
            }
            _ => {
                let title = if tab.title.trim().is_empty() {
                    "Không tiêu đề".to_string()
                } else {
                    truncate_chars(&tab.title, 70)
                };
                let url = if tab.loaded_url.is_empty() {
                    &tab.url
                } else {
                    &tab.loaded_url
                };
                format!("{} — {}", title, display_url(url))
            }
        };
        if self.status_left.text() != left.as_str() {
            self.status_left.set_text(&left);
        }
        // Statusbar role; the label text itself is the accessible name.
        // Never focusable — Orca reads it on ATK navigation, it does not
        // join the Tab order.
        set_a11y(&self.status_left, &left, None, Some(atk::Role::Statusbar));
        let engine_label = tab
            .active_engine
            .map(|e| e.display_name())
            .unwrap_or("chưa dùng nhân");
        let split_note = if self.visible_split().is_some() {
            " · ◫ chia đôi màn hình"
        } else {
            ""
        };
        let right = format!(
            "{} · {} nhân · {} tab ({} ngủ) · {}{}",
            engine_label,
            self.engine_count_in_use(),
            self.tabs.len(),
            self.tabs.asleep_count(),
            self.total_ram_note(),
            split_note
        );
        if self.status_right.text() != right.as_str() {
            self.status_right.set_text(&right);
        }
        set_a11y(&self.status_right, &right, None, Some(atk::Role::Statusbar));
    }

    fn engine_count_in_use(&self) -> usize {
        let mut n = 0;
        if self
            .tab_uis
            .values()
            .any(|t| t.active_engine == Some(EngineKind::Servo))
        {
            n += 1;
        }
        if self
            .tab_uis
            .values()
            .any(|t| t.active_engine == Some(EngineKind::WebKit))
        {
            n += 1;
        }
        if self.cef.is_some()
            || self
                .tab_uis
                .values()
                .any(|t| t.active_engine == Some(EngineKind::Chromium))
        {
            n += 1;
        }
        n
    }
}

fn pref_to_id(pref: EnginePreference) -> &'static str {
    match pref {
        EnginePreference::Auto => "auto",
        EnginePreference::Servo => "servo",
        EnginePreference::WebKit => "webkit",
        EnginePreference::Chromium => "chromium",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipboard_url_never_carries_userinfo() {
        assert_eq!(
            clipboard_url("https://user:pass@example.com/path?q=1#frag"),
            "https://example.com/path?q=1#frag"
        );
        assert_eq!(
            clipboard_url("  http://user@example.com:8080/  "),
            "http://example.com:8080/"
        );
        // '@' outside the authority is not userinfo; clean and
        // internal URLs pass through unchanged.
        assert_eq!(
            clipboard_url("https://example.com/@user?email=a@b.example"),
            "https://example.com/@user?email=a@b.example"
        );
        assert_eq!(clipboard_url("shadow://home"), "shadow://home");
        assert_eq!(clipboard_url("about:blank"), "about:blank");
    }

    #[test]
    fn close_others_keeps_pinned_and_target() {
        let order = vec![(1, true), (2, false), (3, false), (4, true)];
        assert_eq!(close_victims(&order, 3, CloseScope::Others), vec![2]);
        assert_eq!(close_victims(&order, 2, CloseScope::Right), vec![3]);
        assert!(close_victims(&order, 4, CloseScope::Right).is_empty());
        assert!(close_victims(&order, 99, CloseScope::Others).is_empty());
    }

    #[test]
    fn ram_note_never_fakes_a_measurement() {
        assert!(ram_note(TabMode::Asleep, Some(EngineKind::Chromium), None).contains("RAM: 0"));
        assert!(ram_note(TabMode::Internal, None, None).contains("0 renderer"));
        // No Servo PID -> labelled estimate, not a measured figure.
        let servo = ram_note(TabMode::Servo, Some(EngineKind::Servo), None);
        assert!(
            servo.contains("~48 MB") && servo.contains("ước lượng"),
            "{servo}"
        );
        let cef = ram_note(TabMode::Cef, Some(EngineKind::Chromium), None);
        assert!(
            cef.contains("~160 MB") && cef.contains("dùng chung"),
            "{cef}"
        );
        assert!(ram_note(TabMode::Loading, None, None).contains("chưa rõ"));
    }

    #[test]
    fn tooltip_carries_engine_ram_and_pin() {
        let ram = ram_note(TabMode::WebKit, Some(EngineKind::WebKit), None);
        let tip = tab_tooltip(
            "Ví dụ",
            "https://example.com/",
            TabMode::WebKit,
            Some(EngineKind::WebKit),
            &ram,
            true,
            true,
        );
        assert!(tip.contains("WebKitGTK"), "{tip}");
        assert!(tip.contains("~96 MB"), "{tip}");
        assert!(tip.contains("Đã ghim"), "{tip}");
        assert!(tip.contains("split"), "{tip}");
    }

    #[test]
    fn tooltip_renders_sampler_ram_note_verbatim() {
        // A measured sampler line must reach the tooltip untouched: no
        // added `~`, no re-labelled source (docs/PERF-SAMPLER.md §8.2).
        let measured = "RAM: 163 MB (PSS đo từ renderer Servo)";
        let tip = tab_tooltip(
            "Ví dụ",
            "https://example.com/",
            TabMode::Servo,
            Some(EngineKind::Servo),
            measured,
            false,
            false,
        );
        assert!(tip.contains(measured), "{tip}");
        assert!(!tip.contains("~163"), "{tip}");
        let pool =
            "RAM: ~210 MB (chia đều PSS pool 2 renderer Chromium (CEF) đã đo; chưa đo riêng tab)";
        let tip = tab_tooltip(
            "Ví dụ",
            "https://example.com/",
            TabMode::Cef,
            Some(EngineKind::Chromium),
            pool,
            false,
            false,
        );
        assert!(tip.contains(pool), "{tip}");
    }

    #[test]
    fn tab_a11y_name_carries_state_without_glyphs() {
        let active = tab_a11y_name(
            "Ví dụ",
            "https://example.com/",
            TabMode::WebKit,
            true,
            true,
            true,
        );
        assert_eq!(
            active,
            "Ví dụ — example.com/, đang chọn, đã ghim, trong chia đôi màn hình"
        );
        assert!(!active.contains('📌') && !active.contains('◫'), "{active}");

        let asleep = tab_a11y_name("", "", TabMode::Asleep, false, false, false);
        assert_eq!(
            asleep,
            "Tab đang ngủ — about:blank, đang ngủ để tiết kiệm RAM"
        );

        let failed = tab_a11y_name(
            "Hỏng",
            "https://x.test/",
            TabMode::Failed,
            false,
            false,
            false,
        );
        assert!(failed.ends_with(", lỗi tải trang"), "{failed}");

        let loading = tab_a11y_name("", "https://x.test/", TabMode::Loading, false, false, false);
        assert_eq!(loading, "Tab mới — x.test/, đang tải");
    }

    #[test]
    fn flat_workspace_puts_pinned_in_its_section() {
        let ws = workspace_from_tabs(&[(1, false), (2, true), (3, false)]);
        let rows = ws.sidebar_rows(ws.active_space_id(), Some(1)).unwrap();
        let tab_ids: Vec<TabId> = rows
            .iter()
            .filter_map(|r| match r {
                SidebarRow::Tab(row) => Some(row.tab_id),
                _ => None,
            })
            .collect();
        assert_eq!(tab_ids, vec![2, 1, 3]);
        assert!(matches!(rows[0], SidebarRow::Section { .. }));
    }
}
