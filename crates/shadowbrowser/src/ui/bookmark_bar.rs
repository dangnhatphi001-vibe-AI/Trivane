//! Chrome-style bookmark bar: root bookmarks + folder menus + `»` overflow.
//!
//! Data comes from storage (`Storage::list_bookmarks(None)`, newest first);
//! this module owns only the projection and the widget. It deliberately
//! does not depend on `ui::app::App`: user intent leaves through
//! [`BookmarkBarAction`] and the coordinator maps it onto `app::Action`
//! (see `docs/BOOKMARK-BAR.md` for the exact wiring).
//!
//! Projection rules ([`bar_model`], pure and unit-tested):
//!
//! - Input order is preserved. Storage has no bar-position column, so the
//!   bar shows newest first — a just-starred page is always leftmost and
//!   never starts life hidden in the overflow. Folders sit where their
//!   newest descendant first appears; the same rule applies inside menus.
//!   (The bookmarks manager keeps its alphabetical tree; the bar is a
//!   recency strip, like Chrome's left-to-right order.)
//! - A leading Chrome bar-root segment (`Bookmarks bar` / `Thanh dấu
//!   trang`, see [`BAR_ROOT_ALIASES`]) is unwrapped: Chrome import stores
//!   `folder = "Thanh dấu trang/Tài liệu"`, and the bar must show
//!   `Tài liệu` as a top-level folder, not one giant root folder. Other
//!   roots (`Other`, `Synced`, user folders) stay as folder buttons, and
//!   local stars (`folder = ""`) are root items.
//! - Only `http(s)` URLs without whitespace/control characters render;
//!   `javascript:`/`data:`/… rows (possible via a hand-edited DB) are
//!   counted in [`BarModel::skipped_unsafe`] and never become clickable.
//! - Exact-URL duplicates collapse to the first (newest) row.
//!
//! Overflow ([`overflow_split`], pure): items that do not fit the
//! allocated width move, in order, into the `»` menu at the right end;
//! the button's own width is reserved only when something actually
//! overflows (or when the render cap hid root items). Resizing wider
//! brings items back — visibility toggles only, widgets are not rebuilt.
//!
//! Visibility ownership: every widget whose visibility this module
//! toggles (root, scroll area, empty hint, item buttons, `»` button,
//! overflow-menu rows) is `no_show_all`, so an ancestor `show_all()`
//! (e.g. `window.show_all()`) can neither resurrect a hidden piece nor
//! show its internals. GTK's `show_all()` is a no-op on a `no_show_all`
//! widget itself, subtree included — so each toggled widget's internals
//! are shown (`show_all()`) *before* the flag is set, and afterwards
//! only the widget's own visibility is flipped. Item/overflow widths
//! are likewise measured while visible and cached: a hidden widget's
//! `preferred_width` is 0, and splitting on that (clamped to the
//! minimum) keeps far too many items on the bar, squeezing their
//! labels into ellipses instead of overflowing them into `»`.
//!
//! Rendering caps keep a pathological import (Chrome import allows
//! 50 000 rows) from creating tens of thousands of widgets:
//! [`MAX_ROOT_ITEMS`] bar buttons and [`MAX_MENU_ITEMS`] rows per menu;
//! the remainder stays reachable through the overflow footer's
//! "Quản lý dấu trang…" entry.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gdk, glib, pango};

use shadow_core::library::folder_segments;
use shadow_core::palette::fold_for_search;
use shadow_core::storage::{Bookmark, Storage};
use shadow_core::url::{host_of, is_web_url};

use super::{display_url, truncate_chars};

/// Gap between bar items, in px. Must match the `items_box` spacing.
pub const BAR_GAP: i32 = 2;
/// Most root buttons ever created; extra root items are counted as
/// truncated and reachable via the bookmarks manager (overflow footer).
pub const MAX_ROOT_ITEMS: usize = 160;
/// Most rows created in one folder/overflow menu.
pub const MAX_MENU_ITEMS: usize = 120;
/// Most tabs one "Mở tất cả" (open-all) action may request.
pub const MAX_OPEN_ALL: usize = 25;
/// Folder nesting kept on the bar; deeper paths flatten into the folder
/// at this depth. Bounds recursion (tree build, count, menu building,
/// drop) against a pathological folder string in a hand-edited DB —
/// Chrome import already caps at 64, menus are unusable far before that.
pub const MAX_FOLDER_DEPTH: usize = 16;
/// Hard cap for any label the model hands the widget (tooltip included).
const MAX_MODEL_LABEL_CHARS: usize = 120;
/// Label budget for a bar button (GTK ellipsises past this).
const MAX_LABEL_CHARS: usize = 24;
/// Label budget for a menu row.
const MAX_MENU_LABEL_CHARS: usize = 56;
/// Measured item widths are clamped into this range so one huge title
/// cannot claim the whole bar and one tiny title still gets a target.
const MIN_ITEM_WIDTH: i32 = 40;
const MAX_ITEM_WIDTH: i32 = 232;
/// Fallback overflow-button width if it has never been measured while
/// visible (its real width is measured at construction and cached in
/// `Inner::overflow_width`; a hidden button measures 0, and reserving
/// only this fallback under-reserves by ~12px with the app theme,
/// squeezing the last visible label instead of overflowing it).
const OVERFLOW_FALLBACK_WIDTH: i32 = 38;

/// Folder first-segments that mean "this *is* the bookmark bar" and are
/// unwrapped by [`bar_model`]. Compared diacritic-folded + lowercased, so
/// `THANH DẤU TRANG` and `thanh dau trang` match too. Chrome localises
/// this root name; the list covers the locales this project ships/tests
/// (English + Vietnamese) — add a locale here, nowhere else.
pub const BAR_ROOT_ALIASES: &[&str] = &[
    "bookmarks bar",
    "bookmark bar",
    "thanh dau trang",
    "bookmarks toolbar",
    "thanh cong cu dau trang",
];

// ===========================================================================
// Pure model
// ===========================================================================

/// One folder on the bar (or inside another folder's menu).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BarFolder {
    /// Last path segment, as shown on the button/menu row.
    pub name: String,
    /// Full normalised path *after* bar-root unwrapping (`Tài liệu/Rust`),
    /// for tooltips. Never empty for a folder.
    pub path: String,
    pub children: Vec<BarItem>,
}

impl BarFolder {
    /// Bookmarks in this folder and every subfolder.
    pub fn count(&self) -> usize {
        self.children.iter().map(BarItem::count).sum()
    }

    /// URLs depth-first in display order, capped at `limit`
    /// (`0` = no cap). This is the "Mở tất cả" payload.
    pub fn urls(&self, limit: usize) -> Vec<String> {
        let mut out = Vec::new();
        collect_urls(&self.children, limit, &mut out);
        out
    }
}

/// One bar entry: a bookmark button or a folder menu button.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BarItem {
    Bookmark(Bookmark),
    Folder(BarFolder),
}

impl BarItem {
    pub fn is_folder(&self) -> bool {
        matches!(self, BarItem::Folder(_))
    }

    /// Bookmarks under this entry (1 for a bookmark).
    pub fn count(&self) -> usize {
        match self {
            BarItem::Bookmark(_) => 1,
            BarItem::Folder(folder) => folder.count(),
        }
    }

    /// Text for the button/menu row (no icon glyph; the widget adds it).
    pub fn label(&self) -> String {
        match self {
            BarItem::Bookmark(bm) => bookmark_label(bm),
            BarItem::Folder(folder) => {
                truncate_chars(&collapse_ws(&folder.name), MAX_MODEL_LABEL_CHARS)
            }
        }
    }
}

/// Projection of the flat storage rows onto the bar.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BarModel {
    /// Root entries in display order (bookmarks and folders interleaved
    /// by first appearance in the input).
    pub items: Vec<BarItem>,
    /// Rows handed in.
    pub total: usize,
    /// Rows actually placed in the tree.
    pub shown: usize,
    /// Rows dropped because the URL is not safe to navigate to.
    pub skipped_unsafe: usize,
    /// Rows dropped as exact-URL duplicates of an earlier row.
    pub duplicates: usize,
}

impl BarModel {
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

/// True when a folder's first segment names the Chrome bookmark-bar root.
pub fn is_bar_root_alias(segment: &str) -> bool {
    let folded = fold_for_search(segment.trim());
    let folded = folded.split_whitespace().collect::<Vec<_>>().join(" ");
    BAR_ROOT_ALIASES.contains(&folded.as_str())
}

/// A bookmark URL the bar may navigate to: `http(s)` only, no embedded
/// whitespace/control characters (a stored `https://exa mple` or a
/// newline-smuggled URL must not become a click target or tooltip).
pub fn is_bar_url(url: &str) -> bool {
    let url = url.trim();
    is_web_url(url) && !url.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// Display label for a bookmark: collapsed title, else host, else the
/// scheme-stripped URL. Never empty for a bar-safe URL.
pub fn bookmark_label(bookmark: &Bookmark) -> String {
    let title = collapse_ws(&bookmark.title);
    if !title.is_empty() {
        return truncate_chars(&title, MAX_MODEL_LABEL_CHARS);
    }
    if let Some(host) = host_of(bookmark.url.trim()) {
        return truncate_chars(&host, MAX_MODEL_LABEL_CHARS);
    }
    let shown = display_url(bookmark.url.trim());
    if shown.is_empty() {
        "Dấu trang".to_string()
    } else {
        truncate_chars(&shown, MAX_MODEL_LABEL_CHARS)
    }
}

fn collapse_ws(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Project flat storage rows onto the bar tree. See the module docs for
/// the ordering / unwrapping / filtering rules.
pub fn bar_model(bookmarks: &[Bookmark]) -> BarModel {
    let mut model = BarModel {
        total: bookmarks.len(),
        ..BarModel::default()
    };
    let mut seen_urls: HashSet<&str> = HashSet::new();
    for bookmark in bookmarks {
        if !is_bar_url(&bookmark.url) {
            model.skipped_unsafe += 1;
            continue;
        }
        if !seen_urls.insert(bookmark.url.trim()) {
            model.duplicates += 1;
            continue;
        }
        let mut segments = folder_segments(&bookmark.folder);
        if segments.first().is_some_and(|s| is_bar_root_alias(s)) {
            segments.remove(0);
        }
        segments.truncate(MAX_FOLDER_DEPTH);
        insert_item(&mut model.items, &segments, "", bookmark.clone());
        model.shown += 1;
    }
    model
}

/// Insert `bookmark` under `segments`, creating folders in first-seen
/// order. `prefix` is the already-walked path (for folder tooltips).
fn insert_item(items: &mut Vec<BarItem>, segments: &[String], prefix: &str, bookmark: Bookmark) {
    let Some((head, rest)) = segments.split_first() else {
        items.push(BarItem::Bookmark(bookmark));
        return;
    };
    let path = if prefix.is_empty() {
        head.clone()
    } else {
        format!("{prefix}/{head}")
    };
    let pos = match items
        .iter()
        .position(|item| matches!(item, BarItem::Folder(folder) if folder.name == *head))
    {
        Some(pos) => pos,
        None => {
            items.push(BarItem::Folder(BarFolder {
                name: head.clone(),
                path: path.clone(),
                children: Vec::new(),
            }));
            items.len() - 1
        }
    };
    if let BarItem::Folder(folder) = &mut items[pos] {
        insert_item(&mut folder.children, rest, &path, bookmark);
    }
}

fn collect_urls(items: &[BarItem], limit: usize, out: &mut Vec<String>) {
    for item in items {
        if limit > 0 && out.len() >= limit {
            return;
        }
        match item {
            BarItem::Bookmark(bm) => out.push(bm.url.trim().to_string()),
            BarItem::Folder(folder) => collect_urls(&folder.children, limit, out),
        }
    }
}

/// How many of `total` root items get widgets, and how many are truncated
/// behind the manager entry. Pure so the cap is testable without GTK.
pub fn root_render_split(total: usize) -> (usize, usize) {
    let rendered = total.min(MAX_ROOT_ITEMS);
    (rendered, total - rendered)
}

/// Same split for one menu's rows.
pub fn menu_render_split(total: usize) -> (usize, usize) {
    let rendered = total.min(MAX_MENU_ITEMS);
    (rendered, total - rendered)
}

/// How many leading items stay on the bar; the rest go to the `»` menu.
///
/// - If everything fits `available` (gaps included) and `force_overflow`
///   is false, all items stay and no width is reserved for `»`.
/// - Otherwise the overflow button (`overflow_width` + one gap) is
///   reserved first, then the longest fitting prefix stays. An item
///   wider than the remaining budget overflows even if it is first —
///   the bar never clips a button in half.
/// - Non-positive widths/gaps are clamped to 0; `available <= 0` (not
///   allocated yet) overflows everything.
pub fn overflow_split(
    item_widths: &[i32],
    available: i32,
    gap: i32,
    overflow_width: i32,
    force_overflow: bool,
) -> usize {
    if item_widths.is_empty() || available <= 0 {
        return 0;
    }
    let gap = gap.max(0);
    let widths: Vec<i32> = item_widths.iter().map(|w| (*w).max(0)).collect();
    let total: i32 = widths.iter().sum::<i32>() + gap * (widths.len() as i32 - 1);
    if !force_overflow && total <= available {
        return widths.len();
    }
    let budget = available - overflow_width.max(0) - gap;
    if budget <= 0 {
        return 0;
    }
    let mut used = 0i32;
    let mut visible = 0usize;
    for width in widths {
        let need = width + if visible > 0 { gap } else { 0 };
        if used + need > budget {
            break;
        }
        used += need;
        visible += 1;
    }
    visible
}

/// Width the split may spend: the bar root's allocated width minus its
/// horizontal padding/border (`inset`). This is invariant whether the
/// `»` button is currently shown or not — unlike the scroll area's
/// allocation, which already excludes the button while it is visible,
/// so splitting on that and reserving the button again inside
/// [`overflow_split`] double-reserves it and overflows an item that
/// would have fit. `allocated <= 1` means "not allocated yet" and
/// yields 0, which the caller treats as "split later".
pub fn bar_content_width(allocated: i32, inset: i32) -> i32 {
    if allocated <= 1 {
        0
    } else {
        (allocated - inset.max(0)).max(0)
    }
}

/// Fresh natural width if the widget was measured while visible, else
/// the cached width from when it last was. A hidden GTK widget reports
/// a natural width of 0; trusting that (even clamped to a minimum)
/// under-measures overflowed items and the `»` button, so the split
/// keeps items that do not fit and their labels ellipsise in the
/// squeeze instead of the items moving into the overflow menu.
pub fn usable_measured_width(visible_natural: i32, cached: i32) -> i32 {
    if visible_natural > 0 {
        visible_natural
    } else {
        cached
    }
}

// ===========================================================================
// Widget
// ===========================================================================

/// User intent from the bar. The coordinator maps these onto `app::Action`:
/// `Open` → `OpenUrl { url, new_tab }`, `OpenAll` → one new tab per URL,
/// `ShowAll` → `ShowBookmarks`, `Delete` → `storage.delete_bookmark(id)`
/// + `refresh` + toast.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BookmarkBarAction {
    Open { url: String, new_tab: bool },
    OpenAll { urls: Vec<String> },
    ShowAll,
    Delete { id: i64 },
}

type ActionCallback = Rc<dyn Fn(BookmarkBarAction)>;

struct Inner {
    on_action: ActionCallback,
    root: gtk::Box,
    scroll: gtk::ScrolledWindow,
    items_box: gtk::Box,
    empty_hint: gtk::Label,
    overflow_btn: gtk::MenuButton,
    state: RefCell<State>,
    /// Last allocated bar width; `0` until first allocation.
    last_width: Cell<i32>,
    /// Coalesces size-allocate storms into one idle re-split.
    apply_pending: Cell<bool>,
    bar_visible: Cell<bool>,
    /// `»` button natural width, measured while visible (construction,
    /// then refreshed whenever a split runs with it shown). The button
    /// is hidden exactly when the split needs its width to decide
    /// whether to show it, and hidden it measures 0.
    overflow_width: Cell<i32>,
}

#[derive(Default)]
struct State {
    model: BarModel,
    /// Widgets parallel to `model.items[..rendered]`.
    item_widgets: Vec<gtk::Widget>,
    /// Natural widths parallel to `item_widgets`, measured at render
    /// while every item is visible and refreshed for visible items on
    /// each split. Overflowed items are hidden and would measure 0.
    item_widths: Vec<i32>,
    /// Overflow-menu rows parallel to `item_widgets` (visibility flipped
    /// by the split; built once per render, never rebuilt on resize).
    overflow_rows: Vec<gtk::MenuItem>,
    rendered: usize,
    truncated: usize,
    visible: usize,
}

/// The bookmark bar widget. Cheap to clone (GTK handle + `Rc`); the app
/// keeps one in a field and packs [`BookmarkBar::widget`] under the
/// toolbar.
#[derive(Clone)]
pub struct BookmarkBar {
    inner: Rc<Inner>,
}

impl BookmarkBar {
    pub fn new<F: Fn(BookmarkBarAction) + 'static>(on_action: F) -> Self {
        ensure_bar_css();

        let root = gtk::Box::new(gtk::Orientation::Horizontal, BAR_GAP);
        // `toolbar` carries the themed background/border in both colour
        // schemes; `sbb-bar` only adjusts layout (see LOCAL_CSS), so the
        // bar follows the light sheet without editing style.rs.
        root.style_context().add_class("toolbar");
        root.style_context().add_class("sbb-bar");
        root.set_hexpand(true);
        // The bar owns its visibility (empty/overflow children too), so a
        // later window.show_all() must not resurrect hidden pieces.
        root.set_no_show_all(true);

        let items_box = gtk::Box::new(gtk::Orientation::Horizontal, BAR_GAP);
        items_box.set_valign(gtk::Align::Center);
        // Never-scroll wrapper: caps the bar's natural width at the
        // allocation (like the tab strip's scroll area) so 160 buttons
        // cannot force the window wide; overflowed items are hidden by
        // the split, never scrolled to.
        let scroll = gtk::ScrolledWindow::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
        scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Never);
        scroll.set_propagate_natural_width(false);
        scroll.set_propagate_natural_height(true);
        scroll.set_min_content_width(0);
        scroll.set_shadow_type(gtk::ShadowType::None);
        scroll.style_context().add_class("sbb-scroll");
        scroll.set_hexpand(true);
        // Hidden while the empty hint shows; show_all() must not undo it.
        // Its internals (viewport + items_box) are shown explicitly here:
        // once `no_show_all` is set, no ancestor show_all() reaches them,
        // and render() only toggles the scroll area's own visibility.
        // Item buttons inside items_box are toggled individually and
        // carry their own no_show_all (see render()).
        scroll.set_no_show_all(true);
        scroll.add(&items_box);
        if let Some(viewport) = scroll.child() {
            viewport.show();
        }
        items_box.show();
        root.pack_start(&scroll, true, true, 0);

        let empty_hint = gtk::Label::new(Some(
            "Chưa có dấu trang — bấm ☆ trên thanh địa chỉ (Ctrl+D) để thêm",
        ));
        empty_hint.style_context().add_class("muted");
        empty_hint.style_context().add_class("sbb-empty");
        empty_hint.set_xalign(0.0);
        empty_hint.set_ellipsize(pango::EllipsizeMode::End);
        empty_hint.set_no_show_all(true);
        root.pack_start(&empty_hint, false, false, 0);

        let overflow_btn = gtk::MenuButton::new();
        overflow_btn.set_label("»");
        overflow_btn.style_context().add_class("tool-btn");
        overflow_btn.style_context().add_class("sbb-overflow");
        overflow_btn.set_can_focus(true);
        overflow_btn.set_valign(gtk::Align::Center);
        a11y(
            &overflow_btn,
            "Dấu trang tràn",
            "Hiện các dấu trang không vừa thanh dấu trang",
        );
        root.pack_end(&overflow_btn, false, false, 0);
        // Show internals and measure *before* no_show_all: afterwards
        // show_all() on this button is a no-op and, once hidden, its
        // preferred width reads 0 — the split would reserve only the
        // fallback and squeeze the last label instead of overflowing.
        overflow_btn.show_all();
        let overflow_width =
            usable_measured_width(overflow_btn.preferred_width().1, OVERFLOW_FALLBACK_WIDTH);
        overflow_btn.set_no_show_all(true);
        overflow_btn.hide();

        let inner = Rc::new(Inner {
            on_action: Rc::new(on_action),
            root,
            scroll,
            items_box,
            empty_hint,
            overflow_btn,
            state: RefCell::new(State::default()),
            last_width: Cell::new(0),
            apply_pending: Cell::new(false),
            bar_visible: Cell::new(true),
            overflow_width: Cell::new(overflow_width),
        });

        // Re-split on resize, deferred to idle: mutating child visibility
        // inside size-allocate would fight the allocation in progress.
        {
            let weak = Rc::downgrade(&inner);
            inner.root.connect_size_allocate(move |_root, alloc| {
                let Some(inner) = weak.upgrade() else { return };
                let width = alloc.width();
                if width <= 1 || width == inner.last_width.get() {
                    return;
                }
                inner.last_width.set(width);
                if inner.apply_pending.replace(true) {
                    return;
                }
                let weak = Rc::downgrade(&inner);
                glib::idle_add_local_once(move || {
                    if let Some(inner) = weak.upgrade() {
                        inner.apply_pending.set(false);
                        apply_overflow(&inner);
                    }
                });
            });
        }

        let bar = Self { inner };
        bar.render(BarModel::default());
        bar.inner.root.show();
        bar
    }

    /// Pack this under the toolbar (`root.pack_start(bar.widget(), …)`).
    pub fn widget(&self) -> &gtk::Box {
        &self.inner.root
    }

    /// Replace the bar contents from flat storage rows (newest first, as
    /// `list_bookmarks(None)` returns them).
    pub fn set_bookmarks(&self, bookmarks: &[Bookmark]) {
        self.render(bar_model(bookmarks));
    }

    /// Reload straight from storage. Returns how many bookmarks are on
    /// the bar (after filtering/dedupe).
    pub fn refresh(&self, storage: &Storage) -> Result<usize, String> {
        let bookmarks = storage
            .list_bookmarks(None)
            .map_err(|e| format!("không đọc được dấu trang: {e}"))?;
        let model = bar_model(&bookmarks);
        let shown = model.shown;
        self.render(model);
        Ok(shown)
    }

    /// Show/hide the whole bar (Ctrl+Shift+B / settings toggle). The
    /// choice survives `window.show_all()` via `no_show_all`.
    pub fn set_bar_visible(&self, visible: bool) {
        self.inner.bar_visible.set(visible);
        self.inner
            .root
            .set_visible(visible && !self.inner.state.borrow().model.is_empty());
        if visible {
            apply_overflow(&self.inner);
        }
    }

    pub fn is_bar_visible(&self) -> bool {
        self.inner.bar_visible.get()
    }

    pub fn is_empty(&self) -> bool {
        self.inner.state.borrow().model.is_empty()
    }

    /// Root entries currently on the bar (not in the `»` menu).
    pub fn visible_count(&self) -> usize {
        self.inner.state.borrow().visible
    }

    /// Root entries currently behind `»` (including render-cap truncations).
    pub fn overflow_count(&self) -> usize {
        let state = self.inner.state.borrow();
        state.rendered - state.visible + state.truncated
    }

    fn render(&self, model: BarModel) {
        render(&self.inner, model);
    }
}

/// Rebuild item widgets + overflow menu for `model`, then re-split at the
/// last known width (or on first allocation, via the size-allocate hook).
fn render(inner: &Rc<Inner>, model: BarModel) {
    for child in inner.items_box.children() {
        inner.items_box.remove(&child);
    }
    let (rendered, truncated) = root_render_split(model.items.len());

    let mut item_widgets = Vec::with_capacity(rendered);
    let mut item_widths = Vec::with_capacity(rendered);
    for item in &model.items[..rendered] {
        let widget = bar_item_widget(inner, item);
        // Show the icon/label box inside the button *before* setting
        // no_show_all. The old order (flag, then show()) left the
        // internals hidden forever: show_all() does not recurse into
        // a no_show_all child, and calling it on the child itself is
        // a no-op once the flag is set — a non-empty bar painted
        // blank buttons and measured them at padding width, so the
        // split kept items that never fit. After this, only the
        // button's own visibility is toggled by the split, and an
        // ancestor show_all() cannot resurrect an overflowed item.
        widget.show_all();
        widget.set_no_show_all(true);
        inner.items_box.pack_start(&widget, false, false, 0);
        // Measure now, while visible: once the split hides an item
        // into `»`, its preferred width reads 0.
        item_widths.push(
            widget
                .preferred_width()
                .1
                .clamp(MIN_ITEM_WIDTH, MAX_ITEM_WIDTH),
        );
        item_widgets.push(widget);
    }

    // Overflow menu: one row per rendered item (visibility flipped by the
    // split) + footer. Rows are built once here so resize never rebuilds.
    let overflow_menu = gtk::Menu::new();
    let mut overflow_rows = Vec::with_capacity(rendered);
    for item in &model.items[..rendered] {
        let row = menu_item_for(inner, item);
        // Same order as item buttons: internals shown first, then the
        // flag protects the row's own visibility from menu show_all()
        // on popup, so rows for items still on the bar stay hidden.
        row.show_all();
        row.set_no_show_all(true);
        row.hide();
        overflow_menu.append(&row);
        overflow_rows.push(row);
    }
    if rendered > 0 {
        let sep = gtk::SeparatorMenuItem::new();
        sep.show_all();
        overflow_menu.append(&sep);
    }
    if truncated > 0 {
        let note =
            gtk::MenuItem::with_label(&format!("… và {truncated} mục nữa (quá nhiều để hiện hết)"));
        note.set_sensitive(false);
        note.show_all();
        overflow_menu.append(&note);
    }
    {
        let manage = gtk::MenuItem::with_label("Quản lý dấu trang…");
        let on_action = inner.on_action.clone();
        manage.connect_activate(move |_| (on_action)(BookmarkBarAction::ShowAll));
        manage.show_all();
        overflow_menu.append(&manage);
    }
    inner.overflow_btn.set_popup(Some(&overflow_menu));

    let empty = model.is_empty();
    inner.empty_hint.set_visible(false);
    inner.scroll.set_visible(!empty);
    inner.root.set_visible(inner.bar_visible.get() && !empty);

    {
        let mut state = inner.state.borrow_mut();
        state.model = model;
        state.item_widgets = item_widgets;
        state.item_widths = item_widths;
        state.overflow_rows = overflow_rows;
        state.rendered = rendered;
        state.truncated = truncated;
        // Force apply_overflow to recompute even if the count coincides.
        state.visible = usize::MAX;
    }
    // Not show_all(): item internals are already shown and item
    // visibility belongs to the split — show_all() would skip the
    // no_show_all items anyway, it just must not look like the thing
    // that makes items appear.
    inner.items_box.show();
    apply_overflow(inner);
}

/// Width the split may spend, from the root allocation (see
/// [`bar_content_width`] for why not the scroll area's). Padding/border
/// come from the live style context, so a theme change is honoured
/// without hard-coding the CSS numbers here.
fn allocated_content_width(inner: &Rc<Inner>) -> i32 {
    let ctx = inner.root.style_context();
    let state = inner.root.state_flags();
    let padding = ctx.padding(state);
    let border = ctx.border(state);
    let inset = i32::from(padding.left)
        + i32::from(padding.right)
        + i32::from(border.left)
        + i32::from(border.right);
    bar_content_width(inner.root.allocated_width(), inset)
}

/// Flip item/overflow visibility for the current allocation. No-op until
/// the bar has a real width; the size-allocate hook retries then.
fn apply_overflow(inner: &Rc<Inner>) {
    let available = allocated_content_width(inner);
    if available <= 1 {
        // Not allocated yet: show everything (the scroll wrapper clips)
        // and hide `»`; first allocation re-splits before first paint
        // settles. Truncated items still need the manager entry, but it
        // appears with the first real split a frame later.
        let mut state = inner.state.borrow_mut();
        if state.visible != state.rendered {
            for widget in &state.item_widgets {
                widget.show();
            }
            for row in &state.overflow_rows {
                row.hide();
            }
            state.visible = state.rendered;
        }
        inner.overflow_btn.hide();
        return;
    }

    let (widths, rendered, truncated) = {
        let mut state = inner.state.borrow_mut();
        // Refresh widths of items still on the bar (theme/font may
        // have changed); overflowed items are hidden and measure 0,
        // so they keep the width cached while visible. Splitting on
        // the 0/clamped-minimum instead would pull too many items
        // back on resize and squeeze their labels into ellipses.
        let State {
            item_widgets,
            item_widths,
            ..
        } = &mut *state;
        for (widget, cached) in item_widgets.iter().zip(item_widths.iter_mut()) {
            if widget.is_visible() {
                *cached = usable_measured_width(widget.preferred_width().1, *cached)
                    .clamp(MIN_ITEM_WIDTH, MAX_ITEM_WIDTH);
            }
        }
        (state.item_widths.clone(), state.rendered, state.truncated)
    };
    if rendered == 0 {
        inner.overflow_btn.hide();
        inner.state.borrow_mut().visible = 0;
        return;
    }
    // Same rule for the `»` button: refresh its cached width while it
    // is shown, never trust the 0 it reports while hidden.
    if inner.overflow_btn.is_visible() {
        inner.overflow_width.set(usable_measured_width(
            inner.overflow_btn.preferred_width().1,
            inner.overflow_width.get(),
        ));
    }
    let overflow_width = inner.overflow_width.get();
    let visible = overflow_split(&widths, available, BAR_GAP, overflow_width, truncated > 0);

    let mut state = inner.state.borrow_mut();
    if state.visible == visible {
        // Count unchanged, but the button may still be out of sync:
        // the not-allocated branch above hid it while recording
        // visible == rendered, and a forced-overflow (truncated)
        // bar must show it even when every rendered item fits.
        drop(state);
        inner
            .overflow_btn
            .set_visible(visible < rendered || truncated > 0);
        return;
    }
    for (i, widget) in state.item_widgets.iter().enumerate() {
        widget.set_visible(i < visible);
    }
    for (i, row) in state.overflow_rows.iter().enumerate() {
        row.set_visible(i >= visible);
    }
    state.visible = visible;
    drop(state);
    inner
        .overflow_btn
        .set_visible(visible < rendered || truncated > 0);
}

// ------------------------------------------------------------- item widgets

fn bar_item_widget(inner: &Rc<Inner>, item: &BarItem) -> gtk::Widget {
    match item {
        BarItem::Bookmark(bm) => bookmark_button(inner, bm).upcast(),
        BarItem::Folder(folder) => folder_button(inner, folder).upcast(),
    }
}

fn item_child(icon: &str, icon_class: &str, label: &str) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let icon_lbl = gtk::Label::new(Some(icon));
    icon_lbl.style_context().add_class(icon_class);
    icon_lbl.set_valign(gtk::Align::Center);
    row.pack_start(&icon_lbl, false, false, 0);
    let text = gtk::Label::new(Some(&truncate_chars(label, MAX_LABEL_CHARS)));
    text.style_context().add_class("sbb-label");
    // Ellipsize is the pixel cap for wide-glyph titles that pass the
    // char budget (24 `W`s), bounding the button near MAX_ITEM_WIDTH.
    // It must not bite ordinary titles: the split measures the real
    // natural width (internals shown, cached while visible) and moves
    // items that do not fit into `»`, so a shown label is allocated
    // its natural width instead of being squeezed into an ellipsis.
    text.set_ellipsize(pango::EllipsizeMode::End);
    text.set_max_width_chars(MAX_LABEL_CHARS as i32);
    text.set_single_line_mode(true);
    text.set_xalign(0.0);
    text.set_valign(gtk::Align::Center);
    row.pack_start(&text, false, false, 0);
    row
}

/// Host-initial disc, same fallback-favicon idea as the bookmarks panel.
fn favicon_initial(bookmark: &Bookmark) -> String {
    let seed = host_of(bookmark.url.trim()).unwrap_or_else(|| bookmark_label(bookmark));
    seed.chars()
        .find(|c| c.is_alphanumeric())
        .map(|c| c.to_uppercase().collect())
        .unwrap_or_else(|| "★".to_string())
}

fn bookmark_button(inner: &Rc<Inner>, bm: &Bookmark) -> gtk::Button {
    let btn = gtk::Button::new();
    btn.add(&item_child(
        &favicon_initial(bm),
        "sbb-favicon",
        &bookmark_label(bm),
    ));
    btn.style_context().add_class("tool-btn");
    btn.style_context().add_class("sbb-item");
    btn.set_can_focus(true);
    btn.set_valign(gtk::Align::Center);
    a11y(
        &btn,
        &format!("Mở dấu trang {}", bookmark_label(bm)),
        &format!("Mở {} trong tab hiện tại", bm.url.trim()),
    );
    btn.set_tooltip_text(Some(&format!(
        "{}\n{}",
        bookmark_label(bm),
        display_url(bm.url.trim())
    )));

    {
        let on_action = inner.on_action.clone();
        let url = bm.url.trim().to_string();
        btn.connect_clicked(move |_| {
            (on_action)(BookmarkBarAction::Open {
                url: url.clone(),
                new_tab: false,
            })
        });
    }
    // Middle-click / Ctrl+click = new tab (Chrome), right-click = context
    // menu. Returning Stop keeps the plain `clicked` from also firing.
    {
        let inner = inner.clone();
        let bm = bm.clone();
        btn.add_events(gdk::EventMask::BUTTON_PRESS_MASK);
        btn.connect_button_press_event(move |_, event| {
            let ctrl = event.state().contains(gdk::ModifierType::CONTROL_MASK);
            match event.button() {
                2 => {
                    (inner.on_action)(BookmarkBarAction::Open {
                        url: bm.url.trim().to_string(),
                        new_tab: true,
                    });
                    glib::Propagation::Stop
                }
                1 if ctrl => {
                    (inner.on_action)(BookmarkBarAction::Open {
                        url: bm.url.trim().to_string(),
                        new_tab: true,
                    });
                    glib::Propagation::Stop
                }
                3 => {
                    show_bookmark_context_menu(&inner, &bm, event);
                    glib::Propagation::Stop
                }
                _ => glib::Propagation::Proceed,
            }
        });
    }
    btn
}

fn folder_button(inner: &Rc<Inner>, folder: &BarFolder) -> gtk::MenuButton {
    let btn = gtk::MenuButton::new();
    btn.add(&item_child("📁", "sbb-folder-icon", &folder.name));
    btn.style_context().add_class("tool-btn");
    btn.style_context().add_class("sbb-item");
    btn.set_can_focus(true);
    btn.set_valign(gtk::Align::Center);
    let count = folder.count();
    a11y(
        &btn,
        &format!("Thư mục dấu trang {}", folder.name),
        &format!("Mở thư mục {} ({count} dấu trang)", folder.path),
    );
    btn.set_tooltip_text(Some(&format!("{} — {count} dấu trang", folder.path)));
    btn.set_popup(Some(&folder_menu(inner, folder)));
    btn
}

/// Menu for one folder: open-all header (when it would open ≥2 tabs),
/// then children — bookmarks activate, subfolders recurse as submenus.
fn folder_menu(inner: &Rc<Inner>, folder: &BarFolder) -> gtk::Menu {
    let menu = gtk::Menu::new();
    let count = folder.count();
    if count >= 2 {
        let urls = folder.urls(MAX_OPEN_ALL);
        let label = if count > MAX_OPEN_ALL {
            format!("Mở tất cả ({MAX_OPEN_ALL} đầu trong {count} dấu trang)")
        } else {
            format!("Mở tất cả ({count} dấu trang)")
        };
        let open_all = gtk::MenuItem::with_label(&label);
        let on_action = inner.on_action.clone();
        open_all.connect_activate(move |_| {
            (on_action)(BookmarkBarAction::OpenAll { urls: urls.clone() })
        });
        menu.append(&open_all);
        menu.append(&gtk::SeparatorMenuItem::new());
    }
    let (rendered, truncated) = menu_render_split(folder.children.len());
    for item in &folder.children[..rendered] {
        menu.append(&menu_item_for(inner, item));
    }
    if truncated > 0 {
        menu.append(&gtk::SeparatorMenuItem::new());
        let note = gtk::MenuItem::with_label(&format!("… và {truncated} mục nữa"));
        note.set_sensitive(false);
        menu.append(&note);
        let manage = gtk::MenuItem::with_label("Quản lý dấu trang…");
        let on_action = inner.on_action.clone();
        manage.connect_activate(move |_| (on_action)(BookmarkBarAction::ShowAll));
        menu.append(&manage);
    }
    menu.show_all();
    menu
}

/// One menu row for a bar item (folder menus and the overflow menu share
/// this, so an overflowed folder keeps its submenu).
fn menu_item_for(inner: &Rc<Inner>, item: &BarItem) -> gtk::MenuItem {
    match item {
        BarItem::Bookmark(bm) => {
            let row = gtk::MenuItem::with_label(&format!(
                "★ {}",
                truncate_chars(&bookmark_label(bm), MAX_MENU_LABEL_CHARS)
            ));
            row.set_tooltip_text(Some(bm.url.trim()));
            let on_action = inner.on_action.clone();
            let url = bm.url.trim().to_string();
            row.connect_activate(move |_| {
                (on_action)(BookmarkBarAction::Open {
                    url: url.clone(),
                    new_tab: false,
                })
            });
            row
        }
        BarItem::Folder(folder) => {
            let row = gtk::MenuItem::with_label(&format!(
                "📁 {}",
                truncate_chars(&collapse_ws(&folder.name), MAX_MENU_LABEL_CHARS)
            ));
            row.set_tooltip_text(Some(&format!(
                "{} — {} dấu trang",
                folder.path,
                folder.count()
            )));
            row.set_submenu(Some(&folder_menu(inner, folder)));
            row
        }
    }
}

fn show_bookmark_context_menu(inner: &Rc<Inner>, bm: &Bookmark, event: &gdk::EventButton) {
    let menu = gtk::Menu::new();
    let add = |label: &str, action: BookmarkBarAction| {
        let row = gtk::MenuItem::with_label(label);
        let on_action = inner.on_action.clone();
        row.connect_activate(move |_| (on_action)(action.clone()));
        menu.append(&row);
    };
    add(
        "Mở",
        BookmarkBarAction::Open {
            url: bm.url.trim().to_string(),
            new_tab: false,
        },
    );
    add(
        "Mở trong tab mới",
        BookmarkBarAction::Open {
            url: bm.url.trim().to_string(),
            new_tab: true,
        },
    );
    {
        let copy = gtk::MenuItem::with_label("Chép liên kết");
        let url = bm.url.trim().to_string();
        copy.connect_activate(move |_| {
            gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD).set_text(&url);
        });
        menu.append(&copy);
    }
    menu.append(&gtk::SeparatorMenuItem::new());
    add("Bỏ dấu trang", BookmarkBarAction::Delete { id: bm.id });
    // Same lifetime pattern as the tab context menu: GTK's grab keeps the
    // popup alive; destroy on hide so menus do not accumulate.
    menu.connect_hide(|m| unsafe { m.destroy() });
    menu.show_all();
    menu.popup_at_pointer(Some(&**event));
}

/// Accessible name + description, tooltip left to the caller when it
/// wants different (shorter) hover text.
fn a11y(widget: &impl IsA<gtk::Widget>, name: &str, description: &str) {
    if let Some(acc) = widget.accessible() {
        gtk::atk::prelude::AtkObjectExt::set_name(&acc, name);
        gtk::atk::prelude::AtkObjectExt::set_description(&acc, description);
    }
}

// --------------------------------------------------------------------- CSS

/// Layout-only overrides. Colours come from the themed `toolbar` /
/// `tool-btn` / `muted` classes (dark base sheet + light override), so
/// this sheet must never set a text/background colour that would pin the
/// bar to one scheme — the favicon disc uses a translucent tint that
/// works on both. Installed once, above the base sheet, below the light
/// sheet (priority +20) and no-motion (+30).
const LOCAL_CSS: &str = r#"
.sbb-bar { padding: 2px 6px 3px 6px; min-height: 0; }
.sbb-scroll, .sbb-scroll viewport { background: transparent; border: none; }
.sbb-item { padding: 2px 8px; min-height: 20px; min-width: 0; font-size: 12px; }
.sbb-overflow { padding: 3px 8px; min-height: 26px; min-width: 32px; font-size: 15px; font-weight: 700; }
.sbb-label { font-size: 13px; }
.sbb-favicon {
  background-color: rgba(138,180,248,0.20);
  border-radius: 999px;
  min-width: 18px; min-height: 18px;
  font-size: 10px; font-weight: 800;
  padding: 1px 0;
}
.sbb-folder-icon { font-size: 13px; }
.sbb-empty { font-size: 12px; padding: 4px 2px; }
"#;

thread_local! {
    static BAR_CSS_LOADED: Cell<bool> = const { Cell::new(false) };
}

fn ensure_bar_css() {
    if BAR_CSS_LOADED.with(|c| c.replace(true)) {
        return;
    }
    let provider = gtk::CssProvider::new();
    if let Err(e) = provider.load_from_data(LOCAL_CSS.as_bytes()) {
        eprintln!("shadowbrowser: không nạp được CSS thanh dấu trang: {e}");
        return;
    }
    if let Some(screen) = gdk::Screen::default() {
        gtk::StyleContext::add_provider_for_screen(
            &screen,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 5,
        );
    }
}

// ===========================================================================
// Tests (pure logic only — no GTK, no display needed)
// ===========================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn bm(id: i64, url: &str, title: &str, folder: &str) -> Bookmark {
        Bookmark {
            id,
            url: url.to_string(),
            title: title.to_string(),
            folder: folder.to_string(),
            added_at: 1_000 - id,
            source: "local".to_string(),
        }
    }

    fn labels(items: &[BarItem]) -> Vec<String> {
        items.iter().map(BarItem::label).collect()
    }

    #[test]
    fn root_bookmarks_and_folders_keep_input_order() {
        // Storage order is newest first; the bar must not re-sort.
        let model = bar_model(&[
            bm(1, "https://z.example/", "Zebra", ""),
            bm(2, "https://a.example/", "Alpha", "Học tập"),
            bm(3, "https://m.example/", "Mid", ""),
            bm(4, "https://b.example/", "Beta", "Học tập"),
        ]);
        assert_eq!(labels(&model.items), ["Zebra", "Học tập", "Mid"]);
        assert_eq!(model.shown, 4);
        assert_eq!(model.items[1].count(), 2);
    }

    #[test]
    fn chrome_bar_root_is_unwrapped_vi_and_en() {
        let model = bar_model(&[
            bm(1, "https://a.example/", "A", "Thanh dấu trang"),
            bm(2, "https://b.example/", "B", "Thanh dấu trang/Tài liệu"),
            bm(3, "https://c.example/", "C", "Bookmarks bar/Tài liệu"),
            bm(4, "https://d.example/", "D", "Other"),
        ]);
        // A is a root bookmark, Tài liệu merges across locales, Other
        // stays a folder button.
        assert_eq!(labels(&model.items), ["A", "Tài liệu", "Other"]);
        assert_eq!(model.items[1].count(), 2);
        if let BarItem::Folder(folder) = &model.items[1] {
            assert_eq!(folder.path, "Tài liệu");
        } else {
            panic!("expected folder");
        }
    }

    #[test]
    fn alias_match_folds_case_and_diacritics_but_only_at_root() {
        assert!(is_bar_root_alias("THANH DẤU TRANG"));
        assert!(is_bar_root_alias("thanh dau trang"));
        assert!(is_bar_root_alias(" Bookmarks  Bar "));
        assert!(!is_bar_root_alias("Tài liệu"));
        // Nested alias segment is a real folder, not the bar root.
        let model = bar_model(&[bm(1, "https://a.example/", "A", "Tài liệu/Thanh dấu trang")]);
        assert_eq!(labels(&model.items), ["Tài liệu"]);
        assert_eq!(model.items[0].count(), 1);
    }

    #[test]
    fn nested_folders_build_tree_with_paths_and_counts() {
        let model = bar_model(&[
            bm(1, "https://a.example/", "A", "Học tập//Toán/"),
            bm(2, "https://b.example/", "B", "Học tập\\Văn"),
            bm(3, "https://c.example/", "C", "Học tập"),
        ]);
        assert_eq!(labels(&model.items), ["Học tập"]);
        let BarItem::Folder(root) = &model.items[0] else {
            panic!("expected folder");
        };
        assert_eq!(root.count(), 3);
        assert_eq!(labels(&root.children), ["Toán", "Văn", "C"]);
        let BarItem::Folder(toan) = &root.children[0] else {
            panic!("expected subfolder");
        };
        assert_eq!(toan.path, "Học tập/Toán");
        assert_eq!(
            root.urls(0),
            [
                "https://a.example/",
                "https://b.example/",
                "https://c.example/"
            ]
        );
        assert_eq!(root.urls(2).len(), 2, "open-all cap");
    }

    #[test]
    fn unsafe_urls_are_skipped_and_duplicates_collapse() {
        let model = bar_model(&[
            bm(1, "javascript:alert(1)", "Evil", ""),
            bm(2, "data:text/html,hi", "Data", ""),
            bm(3, "file:///etc/passwd", "File", ""),
            bm(4, "https://exa mple.com/", "Space", ""),
            bm(5, "https://ok.example/", "OK", ""),
            bm(6, "https://ok.example/", "OK again", "Folder"),
        ]);
        assert_eq!(labels(&model.items), ["OK"]);
        assert_eq!(model.total, 6);
        assert_eq!(model.shown, 1);
        assert_eq!(model.skipped_unsafe, 4);
        assert_eq!(model.duplicates, 1);
    }

    #[test]
    fn label_falls_back_to_host_then_url() {
        assert_eq!(
            bookmark_label(&bm(1, "https://www.rust-lang.org/", "  ", "")),
            "www.rust-lang.org"
        );
        assert_eq!(
            bookmark_label(&bm(2, "https://a.example/", "  Nhiều   khoảng\ntrắng ", "")),
            "Nhiều khoảng trắng"
        );
        assert!(is_bar_url("https://a.example/path?q=1"));
        assert!(!is_bar_url("https://a.example/\nhttps://evil.example/"));
        assert!(!is_bar_url("shadow://home"));
    }

    #[test]
    fn deep_paths_flatten_and_labels_are_capped() {
        let deep = (0..100)
            .map(|i| format!("f{i}"))
            .collect::<Vec<_>>()
            .join("/");
        let model = bar_model(&[bm(1, "https://a.example/", &"x".repeat(500), &deep)]);
        // Walk to the deepest folder: depth is capped, bookmark survives.
        let mut items = &model.items;
        let mut depth = 0;
        while let Some(BarItem::Folder(folder)) = items.first() {
            depth += 1;
            items = &folder.children;
        }
        assert_eq!(depth, MAX_FOLDER_DEPTH);
        assert_eq!(model.shown, 1);
        assert!(labels(items)[0].chars().count() <= MAX_MODEL_LABEL_CHARS);
    }

    #[test]
    fn empty_input_is_empty_model() {
        let model = bar_model(&[]);
        assert!(model.is_empty());
        assert_eq!(model.shown, 0);
    }

    #[test]
    fn overflow_exact_fit_keeps_everything_without_reserving() {
        // 100 + 2 + 100 = 202 exactly: no » button, no reservation.
        assert_eq!(overflow_split(&[100, 100], 202, 2, 38, false), 2);
        assert_eq!(overflow_split(&[100], 100, 2, 38, false), 1);
        assert_eq!(overflow_split(&[], 500, 2, 38, false), 0);
    }

    #[test]
    fn overflow_one_pixel_over_reserves_button_width() {
        // 203 needed, 202 available -> reserve 38 + gap: budget 162,
        // only the first 100px item stays.
        assert_eq!(overflow_split(&[100, 100], 202 - 1, 2, 38, false), 1);
        // Wide enough for both items but not items + button when forced:
        // budget = 202 - 38 - 2 = 162 -> still 1.
        assert_eq!(overflow_split(&[100, 100], 202, 2, 38, true), 1);
    }

    #[test]
    fn overflow_prefix_and_gap_accounting() {
        // Budget = 300 - 38 - 2 = 260: 80+2+80+2+80 = 244 fits, +2+80 no.
        assert_eq!(overflow_split(&[80, 80, 80, 80], 300, 2, 38, false), 3);
        // Zero gap: budget 262, three 80s = 240, four = 320.
        assert_eq!(overflow_split(&[80, 80, 80, 80], 300, 0, 38, false), 3);
        // A later narrow item never jumps ahead of a wide one:
        // total 224 > 220, budget 220 - 38 - 2 = 180 < first item 200.
        assert_eq!(overflow_split(&[200, 10, 10], 220, 2, 38, false), 0);
    }

    #[test]
    fn overflow_degenerate_widths() {
        assert_eq!(overflow_split(&[100, 100], 0, 2, 38, false), 0);
        assert_eq!(overflow_split(&[100, 100], -50, 2, 38, false), 0);
        // Overflow button alone wider than the bar: everything overflows.
        assert_eq!(overflow_split(&[50, 50], 30, 2, 38, false), 0);
        // Negative item widths clamp to 0: total 0 + 2 + 100 = 102.
        assert_eq!(overflow_split(&[-10, 100], 102, 2, 38, false), 2);
        assert_eq!(overflow_split(&[-10, 100], 100, 2, 38, false), 1);
        // Forced overflow with room to spare still reserves the button.
        assert_eq!(overflow_split(&[50], 500, 2, 38, true), 1);
    }

    #[test]
    fn content_width_is_invariant_to_overflow_button_visibility() {
        // Root 800px, padding/border inset 16: content is 784 whether
        // `»` is shown (scroll area 784 - 50 - 2 = 732) or not (784).
        // Four 240px items overflow either way; the real budget
        // 784 - 50 - 2 = 732 keeps three (240*3 + 2*2 = 724).
        // Splitting on the scroll width while shown would reserve the
        // button twice (budget 732 - 50 - 2 = 680) and overflow the
        // third item that actually fits.
        assert_eq!(bar_content_width(800, 16), 784);
        assert_eq!(overflow_split(&[240, 240, 240, 240], 784, 2, 50, false), 3);
        assert_eq!(overflow_split(&[240, 240, 240, 240], 732, 2, 50, false), 2);
        // Not allocated yet, and inset larger than the allocation.
        assert_eq!(bar_content_width(0, 16), 0);
        assert_eq!(bar_content_width(1, 0), 0);
        assert_eq!(bar_content_width(100, 160), 0);
        assert_eq!(bar_content_width(100, -5), 100);
    }

    #[test]
    fn hidden_widget_measurement_keeps_cached_width() {
        // Overflowed item / hidden `»` button report natural width 0;
        // the width measured while visible must win, or the split
        // under-reserves and labels ellipsise in the squeeze.
        assert_eq!(usable_measured_width(0, 173), 173);
        assert_eq!(usable_measured_width(0, 50), 50);
        // A fresh visible measurement (theme/font change) replaces it.
        assert_eq!(usable_measured_width(181, 173), 181);
    }

    #[test]
    fn render_caps_split() {
        assert_eq!(root_render_split(0), (0, 0));
        assert_eq!(root_render_split(MAX_ROOT_ITEMS), (MAX_ROOT_ITEMS, 0));
        assert_eq!(root_render_split(MAX_ROOT_ITEMS + 40), (MAX_ROOT_ITEMS, 40));
        assert_eq!(menu_render_split(3), (3, 0));
        assert_eq!(menu_render_split(MAX_MENU_ITEMS + 1), (MAX_MENU_ITEMS, 1));
    }
}
