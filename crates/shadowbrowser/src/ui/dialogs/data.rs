//! History / bookmarks / password panels.
//!
//! History and bookmarks are Chrome-style pages (`chrome://history`,
//! `chrome://bookmarks`) presented as large modal panels: a left nav rail
//! (day buckets for history, folders for bookmarks), a pill search in the
//! header and grouped cards in the main column — history grouped by local
//! calendar day, bookmarks grouped by folder. Search is diacritic-
//! insensitive via shadow-core (`search_history` / `search_bookmarks`), so
//! "dau trang" finds "Dấu trang". Rows open in the current tab, ↗ opens a
//! new tab, ⧉ copies the link and ✕ deletes the entry (history deletion
//! goes through `storage.delete_history_entry`, bookmarks through
//! `App::delete_bookmark`).
//!
//! Passwords keep their exact previous behaviour, including the clipboard
//! auto-clear expiry below (audit F1) — do not refactor that section
//! without re-checking the generation/fingerprint rules.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gtk::prelude::*;
use gtk::{gdk, glib, pango, Align};

use shadow_core::crypto::{ClipboardSecretFingerprint, PASSWORD_CLIPBOARD_TTL_SECS};
use shadow_core::library::{
    duplicate_bookmark_urls, folder_segments, group_bookmarks_by_folder, group_history_by_day,
    local_day_index, search_bookmarks, search_history, HistoryBucket,
};
use shadow_core::storage::{Bookmark, HistoryEntry, PasswordRecord};

use super::super::app::{send, with_app, Action, App};
use super::{
    dialog_body, dialog_sub, dialog_title, make_dialog, muted, row_box, scrolled_list,
    styled_button,
};
use crate::ui::{display_url, fmt_time, truncate_chars};

/// Panel-local CSS (unique `sbdata-` prefix, installed only while the modal
/// is open, removed on close) layered over the app stylesheet's dark
/// Chrome theme — same pattern as the settings dialog.
const LOCAL_CSS: &str = r#"
.sbdata-dialog { background-color: #0d1017; color: #e8eaed; }
.sbdata-scroll, .sbdata-scroll viewport { background: transparent; border: none; }
.sbdata-head-icon {
  background-color: rgba(138,180,248,0.16); color: #a8c7fa;
  font-size: 20px; font-weight: 700; border-radius: 999px;
  min-width: 44px; min-height: 44px;
}
.sbdata-search { padding: 10px 18px; border-radius: 999px; font-size: 14px; }
.sbdata-nav { padding: 4px 2px; }
.sbdata-nav-btn {
  background: transparent; background-image: none; border: none; box-shadow: none;
  color: #c4c9d1; font-weight: 600; border-radius: 999px; padding: 8px 14px;
  transition: background-color 50ms ease-out, color 50ms ease-out;
}
.sbdata-nav-btn:hover { background-color: rgba(255,255,255,0.07); color: #ffffff; }
.sbdata-nav-btn:active { background-color: rgba(255,255,255,0.13); transition-duration: 0ms; }
.sbdata-nav-btn.sbdata-active { background-color: rgba(138,180,248,0.16); color: #a8c7fa; }
.sbdata-nav-btn:disabled { color: #5f6879; background-color: transparent; }
.sbdata-nav-count { color: #7f91b7; font-size: 11px; font-weight: 700; }
.sbdata-card { padding: 8px 10px 6px 10px; border-radius: 20px; }
.sbdata-group-head { padding: 8px 10px 6px 10px; }
.sbdata-group-title { color: #e6edff; font-weight: 800; font-size: 14px; }
.sbdata-group-sub { color: #7f91b7; font-size: 12px; }
.sbdata-sep { background-color: rgba(255,255,255,0.06); min-height: 1px; margin: 0 10px; }
.sbdata-row { padding: 8px 10px; border-radius: 14px; }
.sbdata-avatar {
  color: #ffffff; font-size: 15px; font-weight: 800; border-radius: 999px;
  min-width: 36px; min-height: 36px;
}
.sbdata-avatar.c0 { background-color: #3f6fe0; }
.sbdata-avatar.c1 { background-color: #188038; }
.sbdata-avatar.c2 { background-color: #b3261e; }
.sbdata-avatar.c3 { background-color: #9334e6; }
.sbdata-avatar.c4 { background-color: #e8710a; }
.sbdata-avatar.c5 { background-color: #007b83; }
.sbdata-avatar.c6 { background-color: #c2185b; }
.sbdata-avatar.c7 { background-color: #5f6368; }
.sbdata-meta { color: #9fb0d4; font-size: 12px; font-weight: 600; }
.sbdata-meta-sub { color: #7f91b7; font-size: 11px; }
.sbdata-icon {
  background: transparent; background-image: none; border: none; box-shadow: none;
  color: #9aa3b5; font-size: 15px; border-radius: 999px;
  min-width: 34px; min-height: 34px; padding: 2px;
  transition: background-color 45ms ease-out, color 45ms ease-out;
}
.sbdata-icon:hover { background-color: rgba(255,255,255,0.09); color: #ffffff; }
.sbdata-icon:active { background-color: rgba(255,255,255,0.16); transition-duration: 0ms; }
.sbdata-icon.sbdata-danger:hover { background-color: rgba(179,38,30,0.25); color: #ffb0b0; }
.sbdata-empty { padding: 48px 24px; }
.sbdata-empty-glyph { color: #3c4a6b; font-size: 52px; font-weight: 800; }
.sbdata-empty-title { color: #e6edff; font-size: 16px; font-weight: 700; }
.sbdata-footer { padding: 4px 2px 0 2px; }
"#;

/// Install [`LOCAL_CSS`] for the lifetime of one modal; the caller removes
/// the returned provider after `dialog.run()`.
fn install_local_css() -> Option<(gdk::Screen, gtk::CssProvider)> {
    let screen = gdk::Screen::default()?;
    let provider = gtk::CssProvider::new();
    let _ = provider.load_from_data(LOCAL_CSS.as_bytes());
    gtk::StyleContext::add_provider_for_screen(
        &screen,
        &provider,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 1,
    );
    Some((screen, provider))
}

fn remove_local_css(installed: Option<(gdk::Screen, gtk::CssProvider)>) {
    if let Some((screen, provider)) = installed {
        gtk::StyleContext::remove_provider_for_screen(&screen, &provider);
    }
}

/// Accessible name + description for screen readers, tooltip for sighted
/// users — same wording, so both describe the control identically.
fn a11y(widget: &impl IsA<gtk::Widget>, name: &str, description: &str) {
    widget.set_tooltip_text(Some(description));
    if let Some(acc) = widget.accessible() {
        gtk::atk::prelude::AtkObjectExt::set_name(&acc, name);
        gtk::atk::prelude::AtkObjectExt::set_description(&acc, description);
    }
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Viewer's UTC offset in minutes from the local timezone (Vietnam: 420).
fn tz_offset_minutes() -> i32 {
    unsafe {
        let t = now_unix() as libc::time_t;
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&t, &mut tm).is_null() {
            return 0;
        }
        (tm.tm_gmtoff / 60) as i32
    }
}

/// Local calendar fields `(weekday 0=Sun, day, month, year)` for a timestamp.
fn local_date(ts: i64) -> Option<(i32, i32, i32, i32)> {
    if ts <= 0 {
        return None;
    }
    unsafe {
        let t = ts as libc::time_t;
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&t, &mut tm).is_null() {
            return None;
        }
        Some((tm.tm_wday, tm.tm_mday, tm.tm_mon + 1, tm.tm_year + 1900))
    }
}

fn weekday_vi(wday: i32) -> &'static str {
    match wday {
        0 => "Chủ Nhật",
        1 => "Thứ Hai",
        2 => "Thứ Ba",
        3 => "Thứ Tư",
        4 => "Thứ Năm",
        5 => "Thứ Sáu",
        _ => "Thứ Bảy",
    }
}

/// `HH:MM` part of [`fmt_time`]'s `YYYY-MM-DD HH:MM`.
fn time_of_day(ts: i64) -> String {
    let full = fmt_time(ts);
    full.rsplit(' ').next().unwrap_or(&full).to_string()
}

/// `DD/MM/YYYY` for a timestamp, `—` when unknown.
fn date_vi(ts: i64) -> String {
    match local_date(ts) {
        Some((_, d, m, y)) => format!("{d:02}/{m:02}/{y}"),
        None => "—".to_string(),
    }
}

/// Lowercase host of a URL (`""` for internal pages / unparseable input).
fn host_of(url: &str) -> String {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url);
    let host = rest
        .split(['/', '?', '#', ':'])
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    host.strip_prefix("www.").unwrap_or(&host).to_string()
}

/// Letter avatar like Chrome's fallback favicon: host initial (title
/// initial for internal pages) on a host-stable colour.
fn avatar(url: &str, title: &str) -> gtk::Label {
    let host = host_of(url);
    let seed = if host.is_empty() { title } else { &host };
    let initial = seed
        .chars()
        .find(|c| c.is_alphanumeric())
        .map(|c| c.to_uppercase().collect::<String>())
        .unwrap_or_else(|| "•".to_string());
    let hue = seed.bytes().fold(0usize, |acc, b| acc + b as usize) % 8;
    let lbl = gtk::Label::new(Some(&initial));
    lbl.style_context().add_class("sbdata-avatar");
    lbl.style_context().add_class(&format!("c{hue}"));
    lbl.set_valign(Align::Center);
    lbl.set_halign(Align::Center);
    lbl
}

/// Source chip text; local entries need no badge.
fn source_note(source: &str) -> Option<String> {
    match source.trim() {
        "" | "local" | "shadow" | "shadowbrowser" => None,
        "chrome" => Some("từ Chrome".to_string()),
        other => Some(format!("nguồn {other}")),
    }
}

fn entry_title(title: &str, url: &str) -> String {
    if title.trim().is_empty() {
        display_url(url)
    } else {
        truncate_chars(title, 110)
    }
}

/// Small round glyph button (↗ / ⧉ / ✕) with tooltip + accessible name.
fn icon_button(glyph: &str, name: &str, description: &str, danger: bool) -> gtk::Button {
    let btn = gtk::Button::with_label(glyph);
    btn.style_context().add_class("sbdata-icon");
    if danger {
        btn.style_context().add_class("sbdata-danger");
    }
    btn.set_valign(Align::Center);
    btn.set_can_focus(true);
    a11y(&btn, name, description);
    btn
}

/// Header shared by both panels: glyph badge + title/sub on the left,
/// pill search (with clear icon) on the right. Returns the search entry.
fn panel_header(
    body: &gtk::Box,
    glyph: &str,
    title: &str,
    sub: &str,
    search_placeholder: &str,
    search_a11y: &str,
) -> gtk::Entry {
    let header = gtk::Box::new(gtk::Orientation::Horizontal, 14);
    let badge = gtk::Label::new(Some(glyph));
    badge.style_context().add_class("sbdata-head-icon");
    badge.set_valign(Align::Center);
    header.pack_start(&badge, false, false, 0);
    let titles = gtk::Box::new(gtk::Orientation::Vertical, 2);
    titles.set_valign(Align::Center);
    titles.set_hexpand(true);
    titles.pack_start(&dialog_title(title), false, false, 0);
    titles.pack_start(&dialog_sub(sub), false, false, 0);
    header.pack_start(&titles, true, true, 0);

    let search = gtk::Entry::new();
    search.set_placeholder_text(Some(search_placeholder));
    search.set_primary_icon_name(Some("system-search-symbolic"));
    search.set_secondary_icon_name(Some("edit-clear-symbolic"));
    search.set_secondary_icon_activatable(true);
    search.set_size_request(360, -1);
    search.set_valign(Align::Center);
    search.style_context().add_class("addr-entry");
    search.style_context().add_class("sbdata-search");
    a11y(&search, search_a11y, search_placeholder);
    search.connect_icon_press(|entry, pos, _| {
        if pos == gtk::EntryIconPosition::Secondary {
            entry.set_text("");
            entry.grab_focus();
        }
    });
    header.pack_end(&search, false, false, 0);
    body.pack_start(&header, false, false, 0);
    search
}

/// Left nav rail + main grouped list, Chrome-page style.
/// Returns `(nav_box, list_box)`; the caller renders into both.
fn panel_columns(body: &gtk::Box) -> (gtk::Box, gtk::Box) {
    let columns = gtk::Box::new(gtk::Orientation::Horizontal, 16);
    columns.set_vexpand(true);

    let nav_scroll = gtk::ScrolledWindow::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
    nav_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    nav_scroll.set_size_request(216, -1);
    // Nav labels use hexpand for their count; without this the rail
    // itself would claim half the panel width.
    nav_scroll.set_hexpand(false);
    nav_scroll.style_context().add_class("sbdata-scroll");
    let nav = gtk::Box::new(gtk::Orientation::Vertical, 2);
    nav.set_hexpand(false);
    nav.style_context().add_class("sbdata-nav");
    nav_scroll.add(&nav);
    columns.pack_start(&nav_scroll, false, false, 0);

    let (scroll, list) = scrolled_list();
    scroll.style_context().add_class("sbdata-scroll");
    scroll.set_hexpand(true);
    list.set_hexpand(true);
    list.set_spacing(14);
    columns.pack_start(&scroll, true, true, 0);

    body.pack_start(&columns, true, true, 0);
    (nav, list)
}

/// One nav-rail entry: glyph + label (indented by `depth`) + count.
fn nav_button(glyph: &str, label: &str, count: usize, depth: usize, active: bool) -> gtk::Button {
    let btn = gtk::Button::new();
    btn.style_context().add_class("sbdata-nav-btn");
    if active {
        btn.style_context().add_class("sbdata-active");
    }
    btn.set_can_focus(true);
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    if depth > 0 {
        row.set_margin_start((depth as i32) * 16);
    }
    let text = gtk::Label::new(Some(&format!("{glyph}  {label}")));
    text.set_xalign(0.0);
    text.set_ellipsize(pango::EllipsizeMode::End);
    text.set_hexpand(true);
    row.pack_start(&text, true, true, 0);
    let count_lbl = gtk::Label::new(Some(&count.to_string()));
    count_lbl.style_context().add_class("sbdata-nav-count");
    row.pack_end(&count_lbl, false, false, 0);
    btn.add(&row);
    btn
}

/// Centred empty state. `clear_search` adds a "Xoá tìm kiếm" button wired
/// to the given entry (search-no-results case).
fn empty_state(glyph: &str, title: &str, sub: &str, clear_search: Option<&gtk::Entry>) -> gtk::Box {
    let col = gtk::Box::new(gtk::Orientation::Vertical, 6);
    col.style_context().add_class("sbdata-empty");
    col.set_halign(Align::Center);
    let g = gtk::Label::new(Some(glyph));
    g.style_context().add_class("sbdata-empty-glyph");
    g.set_halign(Align::Center);
    col.pack_start(&g, false, false, 0);
    let t = gtk::Label::new(Some(title));
    t.style_context().add_class("sbdata-empty-title");
    t.set_halign(Align::Center);
    col.pack_start(&t, false, false, 0);
    let s = muted(sub);
    s.set_halign(Align::Center);
    s.set_xalign(0.5);
    col.pack_start(&s, false, false, 0);
    if let Some(entry) = clear_search {
        let btn = gtk::Button::with_label("Xoá tìm kiếm");
        btn.style_context().add_class("btn-ghost");
        btn.set_halign(Align::Center);
        btn.set_margin_top(8);
        let entry = entry.clone();
        btn.connect_clicked(move |_| {
            entry.set_text("");
            entry.grab_focus();
        });
        col.pack_start(&btn, false, false, 0);
    }
    col
}

/// Group card: header (title + sub + count pill) over its rows.
fn group_card(title: &str, sub: &str, count: usize) -> gtk::Box {
    let card = gtk::Box::new(gtk::Orientation::Vertical, 2);
    card.style_context().add_class("card");
    card.style_context().add_class("sbdata-card");
    let head = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    head.style_context().add_class("sbdata-group-head");
    let t = gtk::Label::new(Some(title));
    t.style_context().add_class("sbdata-group-title");
    t.set_xalign(0.0);
    t.set_ellipsize(pango::EllipsizeMode::End);
    head.pack_start(&t, false, false, 0);
    if !sub.is_empty() {
        let s = gtk::Label::new(Some(sub));
        s.style_context().add_class("sbdata-group-sub");
        s.set_xalign(0.0);
        s.set_ellipsize(pango::EllipsizeMode::End);
        s.set_valign(Align::Center);
        head.pack_start(&s, false, false, 0);
    }
    let pill = gtk::Label::new(Some(&format!("{count} mục")));
    pill.style_context().add_class("pill");
    pill.style_context().add_class("soft");
    pill.set_valign(Align::Center);
    head.pack_end(&pill, false, false, 0);
    card.pack_start(&head, false, false, 0);
    card
}

fn row_separator(card: &gtk::Box) {
    let sep = gtk::Separator::new(gtk::Orientation::Horizontal);
    sep.style_context().add_class("sbdata-sep");
    card.pack_start(&sep, false, false, 0);
}

/// Footer: status text left, keyboard hint right.
fn panel_footer(body: &gtk::Box, hint: &str) -> gtk::Label {
    let footer = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    footer.style_context().add_class("sbdata-footer");
    let status = muted("");
    status.set_hexpand(true);
    status.set_valign(Align::Center);
    footer.pack_start(&status, true, true, 0);
    let hint_lbl = muted(hint);
    hint_lbl.set_valign(Align::Center);
    footer.pack_end(&hint_lbl, false, false, 0);
    body.pack_start(&footer, false, false, 0);
    status
}

/// Ctrl+F focuses the search entry from anywhere in the panel.
fn wire_ctrl_f(dialog: &gtk::Dialog, search: &gtk::Entry) {
    let search = search.clone();
    dialog.connect_key_press_event(move |_, event| {
        let ctrl = event.state().contains(gdk::ModifierType::CONTROL_MASK);
        let key = event.keyval();
        if ctrl && (key == gdk::keys::constants::f || key == gdk::keys::constants::F) {
            search.grab_focus();
            search.select_region(0, -1);
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    });
}

fn style_close_button(dialog: &gtk::Dialog) {
    if let Some(btn) = dialog.widget_for_response(gtk::ResponseType::Close) {
        btn.style_context().add_class("btn-ghost");
        a11y(&btn, "Đóng", "Đóng panel và quay lại trang đang duyệt");
    }
}

/// Open `url` (current or new tab) and close the panel.
fn open_and_close(weak: &Weak<RefCell<App>>, dialog: &gtk::Dialog, url: String, new_tab: bool) {
    dialog.close();
    send(weak, Action::OpenUrl { url, new_tab });
}

fn copy_link(weak: &Weak<RefCell<App>>, url: &str) {
    let clipboard = gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD);
    clipboard.set_text(url);
    clipboard.store();
    with_app(weak, |app| app.toast("Đã chép liên kết"));
}

// ------------------------------------------------------------------ history

struct HistoryState {
    items: Vec<HistoryEntry>,
    query: String,
    /// `None` = all buckets (nav "Tất cả").
    bucket: Option<HistoryBucket>,
}

struct HistoryCtx {
    weak: Weak<RefCell<App>>,
    dialog: gtk::Dialog,
    search: gtk::Entry,
    nav: gtk::Box,
    list: gtk::Box,
    status: gtk::Label,
    clear_btn: gtk::Button,
    /// Two-step confirm for "Xoá toàn bộ" (armed on first click).
    clear_armed: Cell<bool>,
    state: RefCell<HistoryState>,
}

/// Entries passing the current search + bucket filter, in display order
/// (ranked when searching, newest first otherwise).
fn visible_history(state: &HistoryState) -> Vec<HistoryEntry> {
    let now = now_unix();
    let tz = tz_offset_minutes();
    search_history(&state.items, &state.query, 0)
        .into_iter()
        .filter(|e| match state.bucket {
            None => true,
            Some(bucket) => HistoryBucket::of(e.visited_at, now, tz) == bucket,
        })
        .cloned()
        .collect()
}

fn history_row(ctx: &Rc<HistoryCtx>, entry: &HistoryEntry) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);

    let open = gtk::Button::new();
    open.style_context().add_class("link-row");
    open.style_context().add_class("sbdata-row");
    open.set_can_focus(true);
    open.set_hexpand(true);
    let inner = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    inner.pack_start(&avatar(&entry.url, &entry.title), false, false, 0);
    let col = gtk::Box::new(gtk::Orientation::Vertical, 2);
    col.set_hexpand(true);
    col.set_valign(Align::Center);
    let title = gtk::Label::new(Some(&entry_title(&entry.title, &entry.url)));
    title.style_context().add_class("row-title");
    title.set_xalign(0.0);
    title.set_ellipsize(pango::EllipsizeMode::End);
    title.set_max_width_chars(72);
    title.set_hexpand(true);
    col.pack_start(&title, false, false, 0);
    let mut sub = display_url(&entry.url);
    if let Some(note) = source_note(&entry.source) {
        sub = format!("{sub} · {note}");
    }
    let sub_lbl = gtk::Label::new(Some(&sub));
    sub_lbl.style_context().add_class("row-sub");
    sub_lbl.set_xalign(0.0);
    sub_lbl.set_ellipsize(pango::EllipsizeMode::Middle);
    sub_lbl.set_max_width_chars(84);
    sub_lbl.set_hexpand(true);
    col.pack_start(&sub_lbl, false, false, 0);
    inner.pack_start(&col, true, true, 0);
    open.add(&inner);
    a11y(
        &open,
        &format!("Mở {}", entry_title(&entry.title, &entry.url)),
        &format!("Mở {} trong tab hiện tại", entry.url),
    );
    {
        let ctx = ctx.clone();
        let url = entry.url.clone();
        open.connect_clicked(move |_| open_and_close(&ctx.weak, &ctx.dialog, url.clone(), false));
    }
    row.pack_start(&open, true, true, 0);

    let meta = gtk::Box::new(gtk::Orientation::Vertical, 1);
    meta.set_valign(Align::Center);
    meta.set_size_request(86, -1);
    let time = gtk::Label::new(Some(&time_of_day(entry.visited_at)));
    time.style_context().add_class("sbdata-meta");
    time.set_xalign(1.0);
    meta.pack_start(&time, false, false, 0);
    if entry.visit_count > 1 {
        let visits = gtk::Label::new(Some(&format!("{} lần", entry.visit_count)));
        visits.style_context().add_class("sbdata-meta-sub");
        visits.set_xalign(1.0);
        meta.pack_start(&visits, false, false, 0);
    }
    row.pack_start(&meta, false, false, 0);

    let new_tab = icon_button("↗", "Mở trong tab mới", "Mở mục này trong tab mới", false);
    {
        let ctx = ctx.clone();
        let url = entry.url.clone();
        new_tab.connect_clicked(move |_| open_and_close(&ctx.weak, &ctx.dialog, url.clone(), true));
    }
    row.pack_start(&new_tab, false, false, 0);

    let copy = icon_button("⧉", "Chép liên kết", "Chép địa chỉ của mục này", false);
    {
        let ctx = ctx.clone();
        let url = entry.url.clone();
        copy.connect_clicked(move |_| {
            copy_link(&ctx.weak, &url);
            ctx.status.set_text("Đã chép liên kết vào clipboard.");
        });
    }
    row.pack_start(&copy, false, false, 0);

    let del = icon_button(
        "✕",
        "Xoá khỏi lịch sử",
        "Xoá mục này khỏi lịch sử duyệt web",
        true,
    );
    {
        let ctx = ctx.clone();
        let id = entry.id;
        del.connect_clicked(move |_| {
            with_app(&ctx.weak, |app| {
                // No App wrapper exists for single-entry deletion and
                // `refresh_home_pages` is private to `ui::app`, so go
                // through storage directly (home tiles refresh on the
                // next navigation / clear, like a stale favicon would).
                let _ = app.storage.delete_history_entry(id);
                app.toast("Đã xoá khỏi lịch sử");
            });
            ctx.state.borrow_mut().items.retain(|e| e.id != id);
            render_history(&ctx, Some("Đã xoá 1 mục khỏi lịch sử.".to_string()));
        });
    }
    row.pack_start(&del, false, false, 0);
    row
}

fn render_history(ctx: &Rc<HistoryCtx>, flash: Option<String>) {
    // Snapshot everything the widgets need, then drop the borrow: row
    // closures mutate state on click and must never run under it.
    let (total, query, bucket, visible, bucket_counts) = {
        let state = ctx.state.borrow();
        let now = now_unix();
        let tz = tz_offset_minutes();
        let mut counts = [0usize; 5];
        for entry in &state.items {
            let b = HistoryBucket::of(entry.visited_at, now, tz);
            if let Some(idx) = HistoryBucket::ALL.iter().position(|x| *x == b) {
                counts[idx] += 1;
            }
        }
        (
            state.items.len(),
            state.query.clone(),
            state.bucket,
            visible_history(&state),
            counts,
        )
    };

    // ---- nav rail ----
    for child in ctx.nav.children() {
        ctx.nav.remove(&child);
    }
    let all_btn = nav_button("◷", "Tất cả", total, 0, bucket.is_none());
    {
        let ctx = ctx.clone();
        all_btn.connect_clicked(move |_| {
            ctx.state.borrow_mut().bucket = None;
            render_history(&ctx, None);
        });
    }
    ctx.nav.pack_start(&all_btn, false, false, 0);
    for (idx, b) in HistoryBucket::ALL.iter().enumerate() {
        let btn = nav_button("·", b.label(), bucket_counts[idx], 0, bucket == Some(*b));
        btn.set_sensitive(bucket_counts[idx] > 0);
        let ctx2 = ctx.clone();
        let b = *b;
        btn.connect_clicked(move |_| {
            ctx2.state.borrow_mut().bucket = Some(b);
            render_history(&ctx2, None);
        });
        ctx.nav.pack_start(&btn, false, false, 0);
    }
    ctx.nav.show_all();

    // ---- grouped list ----
    for child in ctx.list.children() {
        ctx.list.remove(&child);
    }
    if total == 0 {
        ctx.list.pack_start(
            &empty_state(
                "◷",
                "Chưa có lịch sử duyệt web",
                "Trang bạn đã xem sẽ hiện ở đây, nhóm theo ngày. Bạn cũng có thể nhập lịch sử từ Chrome.",
                None,
            ),
            false,
            false,
            0,
        );
    } else if visible.is_empty() {
        let (title, sub) = if query.trim().is_empty() {
            (
                "Không có mục nào trong khoảng này".to_string(),
                "Thử chọn khoảng thời gian khác ở cột bên trái.".to_string(),
            )
        } else {
            (
                format!("Không tìm thấy “{}”", truncate_chars(query.trim(), 40)),
                "Thử từ khoá khác — tìm kiếm không cần gõ dấu.".to_string(),
            )
        };
        ctx.list.pack_start(
            &empty_state("⌕", &title, &sub, Some(&ctx.search)),
            false,
            false,
            0,
        );
    } else {
        let now = now_unix();
        let tz = tz_offset_minutes();
        for group in group_history_by_day(&visible, tz) {
            let bucket = HistoryBucket::of(group.day_start, now, tz);
            let days_ago = local_day_index(now, tz) - local_day_index(group.day_start, tz);
            let (title, sub) = match local_date(group.day_start) {
                Some((wday, d, m, y)) => {
                    let date = format!("{}, {d:02}/{m:02}/{y}", weekday_vi(wday));
                    match bucket {
                        HistoryBucket::Today => ("Hôm nay".to_string(), date),
                        HistoryBucket::Yesterday => ("Hôm qua".to_string(), date),
                        _ if days_ago > 1 => (date, format!("{days_ago} ngày trước")),
                        _ => (date, String::new()),
                    }
                }
                None => ("Không rõ ngày".to_string(), String::new()),
            };
            let card = group_card(&title, &sub, group.entries.len());
            for (i, entry) in group.entries.iter().enumerate() {
                if i > 0 {
                    row_separator(&card);
                }
                card.pack_start(&history_row(ctx, entry), false, false, 0);
            }
            ctx.list.pack_start(&card, false, false, 0);
        }
    }
    ctx.list.show_all();

    ctx.clear_btn.set_sensitive(total > 0);
    if total == 0 {
        ctx.clear_armed.set(false);
        ctx.clear_btn.set_label("Xoá toàn bộ lịch sử");
    }
    let status = flash.unwrap_or_else(|| {
        if query.trim().is_empty() {
            format!("Đang hiện {} / {total} mục lịch sử.", visible.len())
        } else {
            format!(
                "Tìm thấy {} / {total} mục cho “{}”.",
                visible.len(),
                truncate_chars(query.trim(), 40)
            )
        }
    });
    ctx.status.set_text(&status);
}

pub fn show_history(weak: &Weak<RefCell<App>>, parent: &gtk::Window, items: Vec<HistoryEntry>) {
    let dialog = make_dialog(
        parent,
        "Lịch sử duyệt web",
        980,
        700,
        &[("Đóng", gtk::ResponseType::Close)],
    );
    dialog.style_context().add_class("sbdata-dialog");
    style_close_button(&dialog);
    let installed_css = install_local_css();

    let body = dialog_body(&dialog);
    let search = panel_header(
        &body,
        "◷",
        "Lịch sử duyệt web",
        "Nhóm theo ngày · bấm một mục để mở, ↗ mở tab mới, ✕ xoá mục",
        "Tìm trong lịch sử",
        "Tìm trong lịch sử (gõ không dấu cũng được)",
    );
    let (nav, list) = panel_columns(&body);

    // Footer: clear-all (two-step confirm) left, status + hint right.
    let footer = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    footer.style_context().add_class("sbdata-footer");
    let clear_btn = gtk::Button::with_label("Xoá toàn bộ lịch sử");
    clear_btn.style_context().add_class("btn-ghost");
    clear_btn.style_context().add_class("btn-danger");
    clear_btn.set_valign(Align::Center);
    a11y(
        &clear_btn,
        "Xoá toàn bộ lịch sử",
        "Xoá mọi mục lịch sử duyệt web; bấm hai lần để xác nhận",
    );
    footer.pack_start(&clear_btn, false, false, 0);
    let status = muted("");
    status.set_hexpand(true);
    status.set_valign(Align::Center);
    footer.pack_start(&status, true, true, 0);
    let hint = muted("Enter mở mục đầu · Ctrl+F tìm");
    hint.set_valign(Align::Center);
    footer.pack_end(&hint, false, false, 0);
    body.pack_start(&footer, false, false, 0);

    let ctx = Rc::new(HistoryCtx {
        weak: weak.clone(),
        dialog: dialog.clone(),
        search: search.clone(),
        nav,
        list,
        status,
        clear_btn: clear_btn.clone(),
        clear_armed: Cell::new(false),
        state: RefCell::new(HistoryState {
            items,
            query: String::new(),
            bucket: None,
        }),
    });

    {
        let ctx = ctx.clone();
        search.connect_changed(move |entry| {
            ctx.state.borrow_mut().query = entry.text().to_string();
            render_history(&ctx, None);
        });
    }
    {
        let ctx = ctx.clone();
        search.connect_activate(move |_| {
            let first = visible_history(&ctx.state.borrow())
                .into_iter()
                .next()
                .map(|e| e.url);
            if let Some(url) = first {
                open_and_close(&ctx.weak, &ctx.dialog, url, false);
            }
        });
    }
    {
        let ctx = ctx.clone();
        clear_btn.connect_clicked(move |btn| {
            if !ctx.clear_armed.get() {
                ctx.clear_armed.set(true);
                btn.set_label("Chắc chắn xoá hết? Bấm lần nữa");
                ctx.status
                    .set_text("Bấm lần nữa để xoá toàn bộ lịch sử — không khôi phục được.");
                let ctx = ctx.clone();
                let btn = btn.clone();
                glib::timeout_add_seconds_local_once(4, move || {
                    if ctx.clear_armed.get() {
                        ctx.clear_armed.set(false);
                        btn.set_label("Xoá toàn bộ lịch sử");
                    }
                });
                return;
            }
            ctx.clear_armed.set(false);
            btn.set_label("Xoá toàn bộ lịch sử");
            with_app(&ctx.weak, |app| {
                app.clear_history();
                app.toast("Đã xoá toàn bộ lịch sử");
            });
            ctx.state.borrow_mut().items.clear();
            render_history(&ctx, Some("Đã xoá toàn bộ lịch sử duyệt web.".to_string()));
        });
    }
    wire_ctrl_f(&dialog, &search);

    render_history(&ctx, None);
    body.show_all();
    search.grab_focus();

    dialog.run();
    dialog.close();
    remove_local_css(installed_css);
}

// ---------------------------------------------------------------- bookmarks

struct BookmarkState {
    items: Vec<Bookmark>,
    query: String,
    /// `None` = all folders; `Some("")` = unfiled (no folder).
    folder: Option<String>,
}

struct BookmarkCtx {
    weak: Weak<RefCell<App>>,
    dialog: gtk::Dialog,
    search: gtk::Entry,
    nav: gtk::Box,
    list: gtk::Box,
    status: gtk::Label,
    state: RefCell<BookmarkState>,
}

/// Bookmarks passing the current search + folder filter, in display order
/// (ranked when searching, newest first otherwise).
fn visible_bookmarks(state: &BookmarkState) -> Vec<Bookmark> {
    search_bookmarks(&state.items, &state.query, 0)
        .into_iter()
        .filter(|b| match &state.folder {
            None => true,
            Some(folder) => shadow_core::library::normalize_folder_path(&b.folder) == *folder,
        })
        .cloned()
        .collect()
}

fn bookmark_row(ctx: &Rc<BookmarkCtx>, bm: &Bookmark) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);

    let open = gtk::Button::new();
    open.style_context().add_class("link-row");
    open.style_context().add_class("sbdata-row");
    open.set_can_focus(true);
    open.set_hexpand(true);
    let inner = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    inner.pack_start(&avatar(&bm.url, &bm.title), false, false, 0);
    let col = gtk::Box::new(gtk::Orientation::Vertical, 2);
    col.set_hexpand(true);
    col.set_valign(Align::Center);
    let title = gtk::Label::new(Some(&format!("★ {}", entry_title(&bm.title, &bm.url))));
    title.style_context().add_class("row-title");
    title.set_xalign(0.0);
    title.set_ellipsize(pango::EllipsizeMode::End);
    title.set_max_width_chars(72);
    title.set_hexpand(true);
    col.pack_start(&title, false, false, 0);
    let mut sub = display_url(&bm.url);
    if let Some(note) = source_note(&bm.source) {
        sub = format!("{sub} · {note}");
    }
    let sub_lbl = gtk::Label::new(Some(&sub));
    sub_lbl.style_context().add_class("row-sub");
    sub_lbl.set_xalign(0.0);
    sub_lbl.set_ellipsize(pango::EllipsizeMode::Middle);
    sub_lbl.set_max_width_chars(84);
    sub_lbl.set_hexpand(true);
    col.pack_start(&sub_lbl, false, false, 0);
    inner.pack_start(&col, true, true, 0);
    open.add(&inner);
    a11y(
        &open,
        &format!("Mở dấu trang {}", entry_title(&bm.title, &bm.url)),
        &format!("Mở {} trong tab hiện tại", bm.url),
    );
    {
        let ctx = ctx.clone();
        let url = bm.url.clone();
        open.connect_clicked(move |_| open_and_close(&ctx.weak, &ctx.dialog, url.clone(), false));
    }
    row.pack_start(&open, true, true, 0);

    let meta = gtk::Box::new(gtk::Orientation::Vertical, 1);
    meta.set_valign(Align::Center);
    meta.set_size_request(86, -1);
    let added = gtk::Label::new(Some(&date_vi(bm.added_at)));
    added.style_context().add_class("sbdata-meta");
    added.set_xalign(1.0);
    meta.pack_start(&added, false, false, 0);
    let added_sub = gtk::Label::new(Some("đã thêm"));
    added_sub.style_context().add_class("sbdata-meta-sub");
    added_sub.set_xalign(1.0);
    meta.pack_start(&added_sub, false, false, 0);
    row.pack_start(&meta, false, false, 0);

    let new_tab = icon_button(
        "↗",
        "Mở trong tab mới",
        "Mở dấu trang này trong tab mới",
        false,
    );
    {
        let ctx = ctx.clone();
        let url = bm.url.clone();
        new_tab.connect_clicked(move |_| open_and_close(&ctx.weak, &ctx.dialog, url.clone(), true));
    }
    row.pack_start(&new_tab, false, false, 0);

    let copy = icon_button(
        "⧉",
        "Chép liên kết",
        "Chép địa chỉ của dấu trang này",
        false,
    );
    {
        let ctx = ctx.clone();
        let url = bm.url.clone();
        copy.connect_clicked(move |_| {
            copy_link(&ctx.weak, &url);
            ctx.status.set_text("Đã chép liên kết vào clipboard.");
        });
    }
    row.pack_start(&copy, false, false, 0);

    let del = icon_button("✕", "Bỏ dấu trang", "Xoá dấu trang này", true);
    {
        let ctx = ctx.clone();
        let id = bm.id;
        del.connect_clicked(move |_| {
            with_app(&ctx.weak, |app| {
                app.delete_bookmark(id);
                app.toast("Đã bỏ dấu trang");
            });
            ctx.state.borrow_mut().items.retain(|b| b.id != id);
            render_bookmarks(&ctx, Some("Đã bỏ 1 dấu trang.".to_string()));
        });
    }
    row.pack_start(&del, false, false, 0);
    row
}

fn render_bookmarks(ctx: &Rc<BookmarkCtx>, flash: Option<String>) {
    let (total, query, folder, visible, folder_groups, duplicates) = {
        let state = ctx.state.borrow();
        let groups: Vec<(String, usize)> = group_bookmarks_by_folder(&state.items)
            .into_iter()
            .map(|g| (g.folder, g.bookmarks.len()))
            .collect();
        (
            state.items.len(),
            state.query.clone(),
            state.folder.clone(),
            visible_bookmarks(&state),
            groups,
            duplicate_bookmark_urls(&state.items).len(),
        )
    };

    // ---- nav rail: all + folder tree (indented by depth) ----
    for child in ctx.nav.children() {
        ctx.nav.remove(&child);
    }
    let all_btn = nav_button("★", "Tất cả dấu trang", total, 0, folder.is_none());
    {
        let ctx = ctx.clone();
        all_btn.connect_clicked(move |_| {
            ctx.state.borrow_mut().folder = None;
            render_bookmarks(&ctx, None);
        });
    }
    ctx.nav.pack_start(&all_btn, false, false, 0);
    for (path, count) in &folder_groups {
        let segments = folder_segments(path);
        let (label, depth) = if segments.is_empty() {
            ("Chưa vào thư mục".to_string(), 0)
        } else {
            (
                segments.last().cloned().unwrap_or_default(),
                segments.len() - 1,
            )
        };
        let btn = nav_button(
            "▸",
            &label,
            *count,
            depth,
            folder.as_deref() == Some(path.as_str()),
        );
        if !path.is_empty() {
            btn.set_tooltip_text(Some(path));
        }
        let ctx2 = ctx.clone();
        let path = path.clone();
        btn.connect_clicked(move |_| {
            ctx2.state.borrow_mut().folder = Some(path.clone());
            render_bookmarks(&ctx2, None);
        });
        ctx.nav.pack_start(&btn, false, false, 0);
    }
    ctx.nav.show_all();

    // ---- grouped list ----
    for child in ctx.list.children() {
        ctx.list.remove(&child);
    }
    if total == 0 {
        ctx.list.pack_start(
            &empty_state(
                "★",
                "Chưa có dấu trang nào",
                "Bấm ngôi sao trên thanh địa chỉ để lưu trang, hoặc nhập dấu trang từ Chrome.",
                None,
            ),
            false,
            false,
            0,
        );
    } else if visible.is_empty() {
        let (title, sub) = if query.trim().is_empty() {
            (
                "Thư mục này trống".to_string(),
                "Thử chọn thư mục khác ở cột bên trái.".to_string(),
            )
        } else {
            (
                format!("Không tìm thấy “{}”", truncate_chars(query.trim(), 40)),
                "Thử từ khoá khác — tìm kiếm không cần gõ dấu, tìm cả trong tên thư mục."
                    .to_string(),
            )
        };
        ctx.list.pack_start(
            &empty_state("⌕", &title, &sub, Some(&ctx.search)),
            false,
            false,
            0,
        );
    } else {
        for group in group_bookmarks_by_folder(&visible) {
            let segments = folder_segments(&group.folder);
            let (title, sub) = if segments.is_empty() {
                ("Chưa vào thư mục".to_string(), String::new())
            } else {
                (
                    segments.last().cloned().unwrap_or_default(),
                    segments.join(" › "),
                )
            };
            // When the header already shows the full path as its title
            // (single segment), the sub would just repeat it.
            let sub = if sub == title { String::new() } else { sub };
            let card = group_card(&title, &sub, group.bookmarks.len());
            for (i, bm) in group.bookmarks.iter().enumerate() {
                if i > 0 {
                    row_separator(&card);
                }
                card.pack_start(&bookmark_row(ctx, bm), false, false, 0);
            }
            ctx.list.pack_start(&card, false, false, 0);
        }
    }
    ctx.list.show_all();

    let status = flash.unwrap_or_else(|| {
        let mut text = if query.trim().is_empty() {
            format!("Đang hiện {} / {total} dấu trang.", visible.len())
        } else {
            format!(
                "Tìm thấy {} / {total} dấu trang cho “{}”.",
                visible.len(),
                truncate_chars(query.trim(), 40)
            )
        };
        if duplicates > 0 {
            text.push_str(&format!(" Có {duplicates} địa chỉ bị dấu trùng."));
        }
        text
    });
    ctx.status.set_text(&status);
}

pub fn show_bookmarks(weak: &Weak<RefCell<App>>, parent: &gtk::Window, items: Vec<Bookmark>) {
    let dialog = make_dialog(
        parent,
        "Dấu trang",
        980,
        680,
        &[("Đóng", gtk::ResponseType::Close)],
    );
    dialog.style_context().add_class("sbdata-dialog");
    style_close_button(&dialog);
    let installed_css = install_local_css();

    let body = dialog_body(&dialog);
    let search = panel_header(
        &body,
        "★",
        "Dấu trang",
        "Nhóm theo thư mục · bấm một mục để mở, ↗ mở tab mới, ✕ bỏ dấu",
        "Tìm dấu trang, thư mục hoặc địa chỉ",
        "Tìm dấu trang (gõ không dấu cũng được)",
    );
    let (nav, list) = panel_columns(&body);
    let status = panel_footer(&body, "Enter mở mục đầu · Ctrl+F tìm");

    let ctx = Rc::new(BookmarkCtx {
        weak: weak.clone(),
        dialog: dialog.clone(),
        search: search.clone(),
        nav,
        list,
        status,
        state: RefCell::new(BookmarkState {
            items,
            query: String::new(),
            folder: None,
        }),
    });

    {
        let ctx = ctx.clone();
        search.connect_changed(move |entry| {
            ctx.state.borrow_mut().query = entry.text().to_string();
            render_bookmarks(&ctx, None);
        });
    }
    {
        let ctx = ctx.clone();
        search.connect_activate(move |_| {
            let first = visible_bookmarks(&ctx.state.borrow())
                .into_iter()
                .next()
                .map(|b| b.url);
            if let Some(url) = first {
                open_and_close(&ctx.weak, &ctx.dialog, url, false);
            }
        });
    }
    wire_ctrl_f(&dialog, &search);

    render_bookmarks(&ctx, None);
    body.show_all();
    search.grab_focus();

    dialog.run();
    dialog.close();
    remove_local_css(installed_css);
}

// ---------------------------------------------------------------- passwords

thread_local! {
    /// Bumped on every password copy. An expiry timer from an older copy
    /// must not clear (or even read) the clipboard once a newer password
    /// has been copied — the newer copy owns the next expiry.
    static PASSWORD_COPY_GENERATION: Cell<u64> = const { Cell::new(0) };
}

fn password_copy_generation() -> u64 {
    PASSWORD_COPY_GENERATION.with(|g| g.get())
}

/// Arm the auto-clear for a password that `copy_password_clipboard` has
/// just put on the clipboard (audit F1).
///
/// The dialog never receives the plaintext from the app, so the value is
/// read back once, asynchronously, and immediately reduced to a salted
/// fingerprint — dialog code retains no plaintext beyond that callback.
/// After [`PASSWORD_CLIPBOARD_TTL_SECS`] the
/// clipboard is read again and cleared only if it still holds exactly
/// the copied value; anything the user copied since is left untouched.
/// The timer lives on the GTK main context, so it still fires after this
/// dialog closes (but not after the app itself exits).
fn arm_password_clipboard_expiry() {
    let generation = PASSWORD_COPY_GENERATION.with(|g| {
        let next = g.get().wrapping_add(1);
        g.set(next);
        next
    });
    fingerprint_copied_password(generation, 0);
}

fn fingerprint_copied_password(generation: u64, attempt: u32) {
    let clipboard = gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD);
    clipboard.request_text(move |_, text| {
        if password_copy_generation() != generation {
            return;
        }
        match text {
            // Empty password: nothing secret is on the clipboard.
            Some("") => {}
            Some(secret) => {
                let fingerprint = ClipboardSecretFingerprint::new(secret);
                glib::timeout_add_seconds_local_once(PASSWORD_CLIPBOARD_TTL_SECS, move || {
                    if password_copy_generation() != generation {
                        return;
                    }
                    let clipboard = gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD);
                    clipboard.request_text(move |clipboard, current| {
                        if password_copy_generation() != generation {
                            return;
                        }
                        if fingerprint.should_clear(current) {
                            clipboard.set_text("");
                        }
                    });
                });
            }
            // Clipboard owner did not answer yet (e.g. a clipboard
            // manager is taking over). Retry briefly; if it never
            // answers we cannot verify the value, so we must not clear
            // blindly and risk wiping something the user copied.
            None if attempt < 3 => {
                glib::timeout_add_local_once(Duration::from_millis(250), move || {
                    if password_copy_generation() == generation {
                        fingerprint_copied_password(generation, attempt + 1);
                    }
                });
            }
            None => {}
        }
    });
}

pub fn show_passwords(weak: &Weak<RefCell<App>>, parent: &gtk::Window, items: Vec<PasswordRecord>) {
    let dialog = make_dialog(
        parent,
        "Mật khẩu đã lưu",
        860,
        600,
        &[("Đóng", gtk::ResponseType::Close)],
    );
    let body = dialog_body(&dialog);
    body.pack_start(
        &dialog_title("Mật khẩu đã lưu (chỉ hiện thông tin)"),
        false,
        false,
        0,
    );
    body.pack_start(
        &dialog_sub(&format!(
            "Mật khẩu được mã hoá trong kho và không hiển thị trên màn hình. Khoá kho nằm trong \
             thư mục dữ liệu của bạn (tệp quyền 0600, cạnh cơ sở dữ liệu): ai đọc được cả thư mục \
             đó thì giải mã được kho. Nút Chép đưa mật khẩu vào clipboard — mọi ứng dụng trong \
             phiên đăng nhập đều đọc được clipboard — và Trivane tự xoá sau \
             {PASSWORD_CLIPBOARD_TTL_SECS} giây nếu clipboard vẫn là mật khẩu đó (bạn chép nội \
             dung khác thì không xoá; đóng Trivane trước khi hết giờ thì hẹn xoá không \
             chạy). Lịch sử clipboard của hệ thống, nếu đang bật, có thể vẫn giữ bản sao."
        )),
        false,
        false,
        0,
    );

    let status = muted("");
    body.pack_start(&status, false, false, 0);

    let (scroll, list) = scrolled_list();
    if items.is_empty() {
        let empty = muted(
            "Chưa có mật khẩu nào. Dùng Nhập từ Chrome (chỉ khi bạn đồng ý) để nhập mật khẩu đã lưu.",
        );
        empty.set_margin_top(24);
        list.pack_start(&empty, false, false, 0);
    }
    for rec in items {
        let row = row_box();
        let col = gtk::Box::new(gtk::Orientation::Vertical, 2);
        col.set_hexpand(true);
        let origin = gtk::Label::new(Some(&truncate_chars(&rec.origin_url, 100)));
        origin.style_context().add_class("row-title");
        origin.set_xalign(0.0);
        origin.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        let user = if rec.username.trim().is_empty() {
            "(không có tên đăng nhập)".to_string()
        } else {
            rec.username.clone()
        };
        let sub = format!(
            "{} · •••••••• · cập nhật {} · nguồn {}",
            user,
            fmt_time(rec.updated_at),
            rec.source
        );
        let sub_lbl = gtk::Label::new(Some(&sub));
        sub_lbl.style_context().add_class("row-sub");
        sub_lbl.set_xalign(0.0);
        sub_lbl.set_ellipsize(gtk::pango::EllipsizeMode::End);
        col.pack_start(&origin, false, false, 0);
        col.pack_start(&sub_lbl, false, false, 0);
        row.pack_start(&col, true, true, 0);

        let copy = styled_button("Chép", "btn-ghost");
        copy.set_valign(Align::Center);
        copy.set_tooltip_text(Some(&format!(
            "Giải mã và chép mật khẩu vào clipboard; tự xoá sau {PASSWORD_CLIPBOARD_TTL_SECS} \
             giây nếu clipboard vẫn là mật khẩu đó"
        )));
        {
            let w = weak.clone();
            let status_c = status.clone();
            let id = rec.id;
            copy.connect_clicked(move |_| {
                let outcome = with_app(&w, |app| app.copy_password_clipboard(id));
                match outcome {
                    Some(Ok(())) => {
                        arm_password_clipboard_expiry();
                        status_c.set_text(&format!(
                            "Đã chép mật khẩu vào clipboard (không hiển thị ở đây); tự xoá sau \
                             {PASSWORD_CLIPBOARD_TTL_SECS} giây nếu clipboard vẫn là mật khẩu đó."
                        ));
                    }
                    Some(Err(e)) => {
                        status_c.set_text(&format!("Không chép được mật khẩu: {e}"));
                    }
                    None => status_c.set_text("Không chép được mật khẩu lúc này."),
                }
            });
        }
        let del = styled_button("Xoá", "btn-ghost");
        del.set_valign(Align::Center);
        {
            let w = weak.clone();
            let list_c = list.clone();
            let row_c = row.clone();
            let id = rec.id;
            del.connect_clicked(move |_| {
                with_app(&w, |app| {
                    app.delete_password(id);
                    app.toast("Đã xoá mật khẩu khỏi kho");
                });
                list_c.remove(&row_c);
            });
        }
        row.pack_end(&del, false, false, 0);
        row.pack_end(&copy, false, false, 0);
        list.pack_start(&row, false, false, 0);
    }
    list.show_all();
    body.pack_start(&scroll, true, true, 0);
    body.show_all();

    dialog.run();
    dialog.close();
}
