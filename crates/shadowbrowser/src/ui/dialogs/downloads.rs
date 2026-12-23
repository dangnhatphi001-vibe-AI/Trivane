//! Downloads panel (Chrome-like), backed by `storage` + `library`.
//!
//! There is no engine download-event stream yet, so this panel shows
//! exactly what storage recorded — state, byte counts, timestamps — and
//! never invents progress. While the panel is open it re-reads storage
//! once a second; speed/ETA for an `active` row are measured from the
//! byte-count changes between those reads via
//! [`shadow_core::library::SpeedTracker`], and stay blank ("đang đo tốc
//! độ…") until two usable samples exist. If a future engine adapter
//! starts writing progress into storage, this panel picks it up with no
//! changes; if it later emits live events, only the polling source here
//! needs to be swapped.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::time::{SystemTime, UNIX_EPOCH};

use gtk::prelude::*;
use gtk::{glib, Align};

use shadow_core::library::{
    format_bytes, format_eta, format_speed, DownloadCounts, DownloadItem, DownloadState,
    SpeedTracker,
};
use shadow_core::palette::fold_for_search;
use shadow_core::storage::unix_now;

use super::super::app::{with_app, App};
use super::{
    dialog_body, dialog_sub, dialog_title, make_dialog, muted, row_box, scrolled_list,
    styled_button,
};
use crate::ui::{display_url, fmt_time, truncate_chars};

/// How often the open panel re-reads storage. One second matches the
/// app's own tick and keeps the speed samples meaningful.
const POLL_SECS: u32 = 1;

/// Dialog-local CSS (unique `sbdl-` prefix, installed only while the modal
/// is open): the app stylesheet's `window` rule does not reach the dialog
/// node under every GTK theme, which would leave near-white title text on
/// a white background.
const LOCAL_CSS: &str = r#"
.sbdl-dialog { background-color: #0d1017; color: #e8eaed; }
.sbdl-dialog .dialog-action-area { background-color: #0d1017; }
"#;

struct Panel {
    weak: Weak<RefCell<App>>,
    dialog: gtk::Dialog,
    list: gtk::Box,
    summary: gtk::Label,
    status: gtk::Label,
    clear_btn: gtk::Button,
    search: gtk::Entry,
    /// Per-download speed estimators, fed only by the polling reads.
    trackers: RefCell<HashMap<u64, SpeedTracker>>,
    /// Last measured speed per download (`None` = not measurable yet).
    speeds: RefCell<HashMap<u64, Option<f64>>>,
    /// Signature of what is currently rendered; polling re-renders only
    /// when storage (or a measured speed) actually changed, so the list
    /// does not flicker or steal clicks every second.
    last_sig: RefCell<String>,
    alive: Cell<bool>,
}

pub fn show_downloads(weak: &Weak<RefCell<App>>, parent: &gtk::Window) {
    let dialog = make_dialog(
        parent,
        "Tải xuống",
        860,
        640,
        &[("Đóng", gtk::ResponseType::Close)],
    );
    dialog.style_context().add_class("sbdl-dialog");
    if let Some(btn) = dialog.widget_for_response(gtk::ResponseType::Close) {
        btn.style_context().add_class("btn-ghost");
    }
    let provider = gtk::CssProvider::new();
    let _ = provider.load_from_data(LOCAL_CSS.as_bytes());
    let screen = gtk::gdk::Screen::default();
    if let Some(screen) = &screen {
        gtk::StyleContext::add_provider_for_screen(
            screen,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 1,
        );
    }
    let body = dialog_body(&dialog);
    body.pack_start(&dialog_title("Tải xuống"), false, false, 0);
    body.pack_start(
        &dialog_sub(
            "Tải đa luồng segment song song (mặc định 4 luồng, tự thích ứng theo tốc độ/lỗi), \
             ghi file .part và chỉ đổi tên thành file hoàn chỉnh sau khi verify checksum. \
             ĐÃ VERIFY NGUỒN = khớp checksum chính thức cạnh file; CHỈ TÍNH LOCAL = mới có \
             SHA-256 trên máy này, chưa đối chiếu nguồn.",
        ),
        false,
        false,
        0,
    );

    // Add-by-URL: paste a direct link, the manager fetches it with
    // parallel segments + checksum verification.
    let url_entry = gtk::Entry::new();
    url_entry.style_context().add_class("entry");
    url_entry.set_placeholder_text(Some("Dán link tải trực tiếp (https://…) rồi bấm Tải đa luồng"));
    url_entry.set_hexpand(true);
    let add_btn = styled_button("Tải đa luồng", "btn-primary");
    let add_row = row_box();
    add_row.pack_start(&url_entry, true, true, 0);
    add_row.pack_end(&add_btn, false, false, 0);
    body.pack_start(&add_row, false, false, 0);

    let search = gtk::Entry::new();
    search.style_context().add_class("entry");
    search.set_placeholder_text(Some("Tìm theo tên tệp hoặc địa chỉ…"));
    search.set_hexpand(true);
    let clear_btn = styled_button("Xoá mục đã xong", "btn-ghost");
    clear_btn.set_tooltip_text(Some(
        "Xoá các bản ghi hoàn tất/đã hủy khỏi danh sách (tệp trên đĩa không bị xoá; \
         mục thất bại được giữ lại để thử lại)",
    ));
    let toolbar = row_box();
    toolbar.pack_start(&search, true, true, 0);
    toolbar.pack_end(&clear_btn, false, false, 0);
    body.pack_start(&toolbar, false, false, 0);

    let summary = muted("");
    body.pack_start(&summary, false, false, 0);

    let (scroll, list) = scrolled_list();
    scroll.set_min_content_height(400);
    body.pack_start(&scroll, true, true, 0);

    let status = muted("");
    body.pack_start(&status, false, false, 0);
    body.show_all();

    let panel = Rc::new(Panel {
        weak: weak.clone(),
        dialog: dialog.clone(),
        list,
        summary,
        status,
        clear_btn,
        search,
        trackers: RefCell::new(HashMap::new()),
        speeds: RefCell::new(HashMap::new()),
        last_sig: RefCell::new(String::new()),
        alive: Cell::new(true),
    });

    {
        let p = panel.clone();
        panel
            .search
            .connect_changed(move |_| render(&p, true, false));
    }
    {
        let p = panel.clone();
        panel.clear_btn.connect_clicked(move |_| {
            let outcome = with_app(&p.weak, |app| app.storage.clear_finished_downloads());
            match outcome {
                Some(Ok(0)) => p
                    .status
                    .set_text("Không có mục hoàn tất/đã hủy nào để xoá."),
                Some(Ok(n)) => p.status.set_text(&format!(
                    "Đã xoá {n} bản ghi hoàn tất/đã hủy khỏi danh sách (tệp trên đĩa không bị xoá)."
                )),
                Some(Err(e)) => p
                    .status
                    .set_text(&format!("Không xoá được các mục đã xong: {e}")),
                None => p.status.set_text("Không xoá được lúc này."),
            }
            render(&p, true, false);
        });
    }

    {
        let p = panel.clone();
        let url_entry = url_entry.clone();
        add_btn.connect_clicked(move |_| {
            let url = url_entry.text().trim().to_string();
            if !(url.starts_with("http://") || url.starts_with("https://")) {
                p.status.set_text("Link không hợp lệ: cần bắt đầu bằng http:// hoặc https://");
                return;
            }
            let started = with_app(&p.weak, |app| {
                crate::downloads_manager::start_download(
                    app.paths.db_path(),
                    &app.settings.clone(),
                    crate::downloads_manager::StartDownload {
                        url: url.clone(),
                        filename: None,
                        headers: Vec::new(),
                        existing_id: None,
                    },
                )
            });
            match started {
                Some(Ok(_)) => {
                    url_entry.set_text("");
                    p.status.set_text(
                        "Đã xếp hàng tải đa luồng (mặc định 4 luồng, tự thích ứng) —                          file chỉ hoàn tất sau khi verify checksum.",
                    );
                }
                Some(Err(e)) => p.status.set_text(&format!("Không bắt đầu tải được: {e}")),
                None => p.status.set_text("Không bắt đầu tải được lúc này."),
            }
            render(&p, true, false);
        });
    }

    render(&panel, true, true);
    {
        let p = panel.clone();
        glib::timeout_add_seconds_local(POLL_SECS, move || {
            if !p.alive.get() {
                return glib::ControlFlow::Break;
            }
            render(&p, false, true);
            glib::ControlFlow::Continue
        });
    }

    dialog.run();
    panel.alive.set(false);
    if let Some(screen) = &screen {
        gtk::StyleContext::remove_provider_for_screen(screen, &provider);
    }
    dialog.close();
}

/// Read the newest-first download list from storage. `None` when the app
/// is gone or already borrowed; the inner result is the storage result.
fn fetch(panel: &Panel) -> Option<Result<Vec<DownloadItem>, String>> {
    with_app(&panel.weak, |app| {
        app.storage
            .list_downloads(0, None)
            .map_err(|e| e.to_string())
    })
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Feed the speed trackers from a fresh storage snapshot. Only `active`
/// rows can have a speed; anything else drops its tracker so a stale
/// speed never outlives the transfer it described.
fn observe_speeds(panel: &Panel, items: &[DownloadItem]) {
    let at = now_ms();
    let mut trackers = panel.trackers.borrow_mut();
    let mut speeds = panel.speeds.borrow_mut();
    trackers.retain(|id, _| {
        items
            .iter()
            .any(|i| i.id == *id && i.state == DownloadState::Active)
    });
    speeds.retain(|id, _| trackers.contains_key(id));
    for item in items.iter().filter(|i| i.state == DownloadState::Active) {
        let tracker = trackers.entry(item.id).or_default();
        let speed = tracker.observe(item.received_bytes, at);
        speeds.insert(item.id, speed);
    }
}

fn signature(items: &[DownloadItem], speeds: &HashMap<u64, Option<f64>>, query: &str) -> String {
    let mut sig = String::with_capacity(items.len() * 48 + query.len());
    sig.push_str(query);
    for item in items {
        // Speed is bucketed to whole KB/s: sub-KB jitter must not force a
        // re-render, a real change must.
        let speed_bucket = speeds
            .get(&item.id)
            .copied()
            .flatten()
            .map(|bps| (bps / 1024.0) as i64)
            .unwrap_or(-1);
        sig.push_str(&format!(
            "|{}:{}:{}:{:?}:{}:{:?}:{:?}:{}",
            item.id,
            item.state.as_str(),
            item.received_bytes,
            item.total_bytes,
            item.updated_at,
            item.error,
            item.save_path,
            speed_bucket,
        ));
    }
    sig
}

fn render(panel: &Rc<Panel>, force: bool, observe: bool) {
    let items = match fetch(panel) {
        Some(Ok(items)) => items,
        Some(Err(e)) => {
            panel
                .status
                .set_text(&format!("Không đọc được danh sách tải xuống: {e}"));
            return;
        }
        None => return,
    };
    if observe {
        observe_speeds(panel, &items);
    }
    let query = panel.search.text().to_string();
    let sig = signature(&items, &panel.speeds.borrow(), &query);
    if !force && *panel.last_sig.borrow() == sig {
        return;
    }
    *panel.last_sig.borrow_mut() = sig;

    let counts = counts_of(&items);
    panel.summary.set_text(&summary_line(&items, &counts));
    panel
        .clear_btn
        .set_sensitive(counts.completed + counts.cancelled > 0);

    for child in panel.list.children() {
        panel.list.remove(&child);
    }

    let folded_query = fold_for_search(query.trim());
    let visible: Vec<&DownloadItem> = items
        .iter()
        .filter(|item| {
            folded_query.is_empty()
                || fold_for_search(&item.filename).contains(&folded_query)
                || fold_for_search(&item.url).contains(&folded_query)
        })
        .collect();

    if visible.is_empty() {
        let empty = muted(if items.is_empty() {
            "Chưa có lượt tải xuống nào được ghi lại."
        } else {
            "Không có mục nào khớp từ khoá tìm kiếm."
        });
        empty.set_margin_top(24);
        panel.list.pack_start(&empty, false, false, 0);
    }

    let now = unix_now();
    let mut current_day = String::new();
    for item in visible {
        let day = day_label(item.started_at, now);
        if day != current_day {
            current_day = day.clone();
            let header = gtk::Label::new(Some(&day));
            header.style_context().add_class("section-title");
            header.set_xalign(0.0);
            header.set_margin_top(10);
            header.set_margin_bottom(2);
            panel.list.pack_start(&header, false, false, 0);
        }
        let speed = panel.speeds.borrow().get(&item.id).copied().flatten();
        panel
            .list
            .pack_start(&download_row(panel, item, speed), false, false, 0);
    }
    panel.list.show_all();
}

fn counts_of(items: &[DownloadItem]) -> DownloadCounts {
    let mut counts = DownloadCounts::default();
    for item in items {
        match item.state {
            DownloadState::Queued => counts.queued += 1,
            DownloadState::Active => counts.active += 1,
            DownloadState::Paused => counts.paused += 1,
            DownloadState::Completed => counts.completed += 1,
            DownloadState::Failed => counts.failed += 1,
            DownloadState::Cancelled => counts.cancelled += 1,
        }
    }
    counts
}

fn summary_line(items: &[DownloadItem], counts: &DownloadCounts) -> String {
    if items.is_empty() {
        return "Chưa có bản ghi tải xuống nào.".to_string();
    }
    let mut parts = vec![format!("{} mục", items.len())];
    for (n, label) in [
        (counts.active, "đang tải"),
        (counts.queued, "đang chờ"),
        (counts.paused, "tạm dừng"),
        (counts.completed, "hoàn tất"),
        (counts.failed, "thất bại"),
        (counts.cancelled, "đã hủy"),
    ] {
        if n > 0 {
            parts.push(format!("{n} {label}"));
        }
    }
    // Aggregate progress over the rows whose total is known, like
    // Chrome's toolbar badge; omitted entirely when nothing is measurable.
    let (mut received, mut total) = (0u128, 0u128);
    for item in items.iter().filter(|i| i.state == DownloadState::Active) {
        if let Some(t) = item.total_bytes.filter(|t| *t > 0) {
            received += item.received_bytes.min(t) as u128;
            total += t as u128;
        }
    }
    if total > 0 {
        let pct = (received as f64 / total as f64 * 100.0).floor() as u64;
        parts.push(format!("tiến độ đang tải {pct}%"));
    }
    parts.join(" · ")
}

/// Chrome-style day grouping header for a start timestamp.
fn day_label(started_at: i64, now: i64) -> String {
    if started_at <= 0 {
        return "Không rõ ngày".to_string();
    }
    let day = fmt_time(started_at);
    let day = day.get(..10).unwrap_or(&day);
    if day == fmt_time(now).get(..10).unwrap_or("") {
        "Hôm nay".to_string()
    } else if day == fmt_time(now - 86_400).get(..10).unwrap_or("") {
        "Hôm qua".to_string()
    } else {
        day.to_string()
    }
}

/// One-line status for a row, from recorded bytes only. `speed_bps` is
/// the measured speed for an active row (`None` until measurable).
fn status_line(item: &DownloadItem, speed_bps: Option<f64>) -> String {
    let received = format_bytes(item.received_bytes);
    let of_total = match item.total_bytes {
        Some(total) => format!("{received} / {}", format_bytes(total)),
        None => format!("đã nhận {received}"),
    };
    match item.state {
        DownloadState::Active => {
            let mut line = match item.progress_percent() {
                Some(pct) => format!("Đang tải · {pct}% · {of_total}"),
                None => format!("Đang tải · {of_total} · chưa rõ tổng dung lượng"),
            };
            match speed_bps {
                // Measured zero: storage recorded no new bytes between
                // reads. Say so instead of a fake-looking "0 B/s".
                Some(bps) if bps <= 0.0 => line.push_str(" · chưa nhận thêm byte nào"),
                Some(bps) => {
                    line.push_str(&format!(" · {}", format_speed(Some(bps))));
                    if let Some(eta) = item.eta_seconds(Some(bps)) {
                        line.push_str(&format!(" · còn khoảng {}", format_eta(Some(eta))));
                    }
                }
                None => line.push_str(" · đang đo tốc độ…"),
            }
            line
        }
        DownloadState::Queued => format!("Đang chờ · {of_total}"),
        DownloadState::Paused => match item.progress_percent() {
            Some(pct) => format!("Tạm dừng · {pct}% · {of_total}"),
            None => format!("Tạm dừng · {of_total}"),
        },
        DownloadState::Completed => {
            let size = format_bytes(item.total_bytes.unwrap_or(item.received_bytes));
            match item.completed_at {
                Some(at) => format!("Hoàn tất · {size} · {}", fmt_time(at)),
                None => format!("Hoàn tất · {size}"),
            }
        }
        DownloadState::Failed => {
            let mut line = format!("Thất bại · {of_total}");
            if let Some(error) = item.error.as_deref().filter(|e| !e.trim().is_empty()) {
                line.push_str(&format!(" · {error}"));
            }
            line
        }
        DownloadState::Cancelled => format!("Đã hủy · {of_total}"),
    }
}

/// Folder that "Mở thư mục" may open for a stored save path, or `None`
/// when opening would be guesswork: the path must be absolute (as the
/// engine adapter records it), and its folder must still exist. The
/// canonicalised directory is handed to the desktop via a `file://`
/// URI — never through a shell — so a crafted filename cannot smuggle
/// a command.
fn folder_to_open(save_path: Option<&str>) -> Option<PathBuf> {
    let path = Path::new(save_path?);
    if !path.is_absolute() {
        return None;
    }
    let dir = if path.is_dir() {
        path.to_path_buf()
    } else {
        path.parent()?.to_path_buf()
    };
    let canonical = dir.canonicalize().ok()?;
    canonical.is_dir().then_some(canonical)
}

/// Whether the downloaded file itself is still where storage says it is.
fn saved_file_exists(save_path: Option<&str>) -> bool {
    match save_path {
        Some(path) => {
            let path = Path::new(path);
            path.is_absolute() && path.is_file()
        }
        None => false,
    }
}

fn extension_badge(filename: &str) -> String {
    match filename.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() && ext.len() <= 5 => {
            ext.to_uppercase()
        }
        _ => "FILE".to_string(),
    }
}

fn download_row(panel: &Rc<Panel>, item: &DownloadItem, speed_bps: Option<f64>) -> gtk::Box {
    let row = row_box();
    row.set_spacing(10);

    let icon = gtk::Label::new(Some(&extension_badge(&item.filename)));
    icon.style_context().add_class("row-icon");
    icon.set_valign(Align::Center);
    icon.set_width_chars(5);
    row.pack_start(&icon, false, false, 0);

    let col = gtk::Box::new(gtk::Orientation::Vertical, 2);
    col.set_hexpand(true);

    let title_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let title = gtk::Label::new(Some(&truncate_chars(&item.filename, 90)));
    title.style_context().add_class("row-title");
    title.set_xalign(0.0);
    title.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    title.set_hexpand(true);
    title.set_tooltip_text(Some(&item.filename));
    title_row.pack_start(&title, true, true, 0);
    let pill = gtk::Label::new(Some(item.state.label()));
    pill.style_context().add_class("pill");
    pill.style_context().add_class(match item.state {
        DownloadState::Completed => "ok",
        DownloadState::Failed | DownloadState::Cancelled => "missing",
        DownloadState::Active => "weight",
        DownloadState::Queued | DownloadState::Paused => "soft",
    });
    pill.set_valign(Align::Center);
    title_row.pack_end(&pill, false, false, 0);
    col.pack_start(&title_row, false, false, 0);

    let status = gtk::Label::new(Some(&status_line(item, speed_bps)));
    status.style_context().add_class("row-sub");
    status.style_context().add_class(match item.state {
        DownloadState::Completed => "ok-text",
        DownloadState::Failed => "danger-text",
        DownloadState::Paused | DownloadState::Cancelled => "warn-text",
        _ => "row-sub",
    });
    status.set_xalign(0.0);
    status.set_ellipsize(gtk::pango::EllipsizeMode::End);
    col.pack_start(&status, false, false, 0);

    // Progress bar for anything not finished: determinate when the total
    // is recorded, empty (with the status line explaining why) when not.
    if item.state != DownloadState::Completed {
        let bar = gtk::ProgressBar::new();
        bar.style_context().add_class("loading-bar");
        bar.set_fraction(item.progress_fraction().unwrap_or(0.0));
        bar.set_hexpand(true);
        col.pack_start(&bar, false, false, 0);
    }

    let mut meta = format!("{} · {}", display_url(&item.url), fmt_time(item.started_at));
    if item.updated_at > item.started_at {
        meta.push_str(&format!(" · cập nhật {}", fmt_time(item.updated_at)));
    }
    if let Some(mime) = item.mime_type.as_deref().filter(|m| !m.trim().is_empty()) {
        meta.push_str(&format!(" · {mime}"));
    }
    let meta_lbl = gtk::Label::new(Some(&meta));
    meta_lbl.style_context().add_class("row-sub");
    meta_lbl.set_xalign(0.0);
    meta_lbl.set_ellipsize(gtk::pango::EllipsizeMode::End);
    meta_lbl.set_tooltip_text(Some(&item.url));
    col.pack_start(&meta_lbl, false, false, 0);

    // Honest on-disk state for finished rows: a record whose file is
    // gone (or was never recorded) must not look openable.
    if item.state == DownloadState::Completed {
        let note = if saved_file_exists(item.save_path.as_deref()) {
            item.save_path.clone()
        } else if item.save_path.is_some() {
            Some("Không tìm thấy tệp tại đường dẫn đã lưu.".to_string())
        } else {
            Some("Bản ghi chưa có đường dẫn lưu tệp.".to_string())
        };
        if let Some(note) = note {
            let note_lbl = gtk::Label::new(Some(&truncate_chars(&note, 110)));
            note_lbl.style_context().add_class("row-sub");
            if !saved_file_exists(item.save_path.as_deref()) {
                note_lbl.style_context().add_class("warn-text");
            }
            note_lbl.set_xalign(0.0);
            note_lbl.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
            note_lbl.set_tooltip_text(Some(&note));
            col.pack_start(&note_lbl, false, false, 0);
        }
    }
    if item.state == DownloadState::Completed {
        if let Some(sha) = &item.sha256 {
            let verified = item.verify_status.as_deref() == Some("source_verified");
            let badge = if verified {
                format!("✓ ĐÃ VERIFY NGUỒN · SHA-256 {sha}")
            } else {
                format!("SHA-256 (CHỈ TÍNH LOCAL, chưa đối chiếu nguồn) {sha}")
            };
            let badge_lbl = gtk::Label::new(Some(&truncate_chars(&badge, 110)));
            badge_lbl.style_context().add_class("row-sub");
            badge_lbl.style_context().add_class(if verified { "ok-text" } else { "warn-text" });
            badge_lbl.set_xalign(0.0);
            badge_lbl.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
            badge_lbl.set_tooltip_text(Some(&badge));
            badge_lbl.set_selectable(true);
            col.pack_start(&badge_lbl, false, false, 0);
            if !verified && shadow_core::download::is_sensitive_filename(&item.filename) {
                let warn = gtk::Label::new(Some(
                    "⚠ File ISO/kernel/firmware CHƯA verify checksum nguồn — đừng nạp/flash/boot                      cho tới khi đối chiếu checksum chính thức.",
                ));
                warn.style_context().add_class("row-sub");
                warn.style_context().add_class("danger-text");
                warn.set_xalign(0.0);
                warn.set_line_wrap(true);
                col.pack_start(&warn, false, false, 0);
            }
        }
    }
    row.pack_start(&col, true, true, 0);

    // Transfer controls wired to the download manager.
    let id = item.id;
    let mk_btn = |label: &str| {
        let btn = styled_button(label, "btn-ghost");
        btn.set_valign(Align::Center);
        btn
    };
    match item.state {
        DownloadState::Active | DownloadState::Queued => {
            let pause_btn = mk_btn("Tạm dừng");
            {
                let p = panel.clone();
                pause_btn.connect_clicked(move |_| {
                    if crate::downloads_manager::pause_download(id) {
                        p.status.set_text("Đang tạm dừng… phần đã tải được giữ để tiếp tục.");
                    } else {
                        p.status.set_text("Lượt tải này không do trình quản lý điều khiển (engine cũ).");
                    }
                });
            }
            row.pack_end(&pause_btn, false, false, 0);
            let cancel_btn = mk_btn("Hủy");
            {
                let p = panel.clone();
                cancel_btn.connect_clicked(move |_| {
                    if crate::downloads_manager::cancel_download(id) {
                        p.status.set_text("Đang hủy… phần đã tải được giữ để thử lại.");
                    } else {
                        p.status.set_text("Lượt tải này không do trình quản lý điều khiển (engine cũ).");
                    }
                });
            }
            row.pack_end(&cancel_btn, false, false, 0);
        }
        DownloadState::Paused | DownloadState::Failed | DownloadState::Cancelled => {
            let label = if item.state == DownloadState::Paused {
                "Tiếp tục"
            } else {
                "Thử lại"
            };
            let resume_btn = mk_btn(label);
            {
                let p = panel.clone();
                let url = item.url.clone();
                let filename = item.filename.clone();
                resume_btn.connect_clicked(move |_| {
                    let started = with_app(&p.weak, |app| {
                        crate::downloads_manager::start_download(
                            app.paths.db_path(),
                            &app.settings.clone(),
                            crate::downloads_manager::StartDownload {
                                url: url.clone(),
                                filename: Some(filename.clone()),
                                headers: Vec::new(),
                                existing_id: Some(id),
                            },
                        )
                    });
                    match started {
                        Some(Ok(_)) => p.status.set_text("Đã xếp hàng tải tiếp (resume từ phần đã verify)."),
                        Some(Err(e)) => p.status.set_text(&format!("Không tải tiếp được: {e}")),
                        None => p.status.set_text("Không tải tiếp được lúc này."),
                    }
                    render(&p, true, false);
                });
            }
            row.pack_end(&resume_btn, false, false, 0);
        }
        DownloadState::Completed => {}
    }

    let folder = folder_to_open(item.save_path.as_deref());
    let open_btn = styled_button("Mở thư mục", "btn-ghost");
    open_btn.set_valign(Align::Center);
    match &folder {
        Some(dir) => {
            open_btn.set_tooltip_text(Some(&format!("Mở {}", dir.display())));
            let p = panel.clone();
            let dir = dir.clone();
            open_btn.connect_clicked(move |_| open_folder(&p, &dir));
        }
        None => {
            open_btn.set_sensitive(false);
            open_btn.set_tooltip_text(Some(
                "Chưa có thư mục lưu hợp lệ trong bản ghi, hoặc thư mục không còn tồn tại",
            ));
        }
    }
    row.pack_end(&open_btn, false, false, 0);

    let remove_btn = styled_button("Xoá bản ghi", "btn-ghost");
    remove_btn.set_valign(Align::Center);
    remove_btn.set_tooltip_text(Some(
        "Chỉ xoá bản ghi khỏi danh sách, không xoá tệp trên đĩa",
    ));
    {
        let p = panel.clone();
        let id = item.id;
        let filename = item.filename.clone();
        remove_btn.connect_clicked(move |_| {
            let outcome = with_app(&p.weak, |app| app.storage.delete_download(id));
            match outcome {
                Some(Ok(true)) => p.status.set_text(&format!(
                    "Đã xoá bản ghi “{filename}” (tệp trên đĩa không bị xoá)."
                )),
                Some(Ok(false)) => p.status.set_text("Bản ghi không còn tồn tại."),
                Some(Err(e)) => p.status.set_text(&format!("Không xoá được bản ghi: {e}")),
                None => p.status.set_text("Không xoá được lúc này."),
            }
            render(&p, true, false);
        });
    }
    row.pack_end(&remove_btn, false, false, 0);

    row
}

fn open_folder(panel: &Panel, dir: &Path) {
    let uri = match glib::filename_to_uri(dir, None) {
        Ok(uri) => uri,
        Err(e) => {
            panel
                .status
                .set_text(&format!("Không tạo được địa chỉ thư mục: {e}"));
            return;
        }
    };
    let window = panel.dialog.clone().upcast::<gtk::Window>();
    match gtk::show_uri_on_window(Some(&window), &uri, gtk::current_event_time()) {
        Ok(()) => panel
            .status
            .set_text(&format!("Đã mở thư mục {}.", dir.display())),
        Err(e) => panel
            .status
            .set_text(&format!("Không mở được thư mục {}: {e}", dir.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(state: DownloadState, total: Option<u64>, received: u64) -> DownloadItem {
        let mut item = DownloadItem::new(1, "https://x.example/f.zip", "f.zip", total, 100);
        item.received_bytes = received;
        item.state = state;
        item
    }

    #[test]
    fn status_line_never_invents_speed_or_total() {
        let active = item(
            DownloadState::Active,
            Some(20 * 1024 * 1024),
            9 * 1024 * 1024,
        );
        let line = status_line(&active, None);
        assert!(line.contains("45%"), "{line}");
        assert!(line.contains("đang đo tốc độ"), "{line}");
        assert!(!line.contains("/s"), "no fake speed: {line}");

        let line = status_line(&active, Some(0.0));
        assert!(line.contains("chưa nhận thêm byte"), "{line}");
        assert!(!line.contains("0 B/s"), "{line}");

        let line = status_line(&active, Some(1.5 * 1024.0 * 1024.0));
        assert!(line.contains("1.5 MB/s"), "{line}");
        assert!(line.contains("còn khoảng"), "{line}");

        let unknown = item(DownloadState::Active, None, 1024);
        let line = status_line(&unknown, Some(1024.0));
        assert!(line.contains("chưa rõ tổng dung lượng"), "{line}");
        assert!(!line.contains('%'), "no fake percent: {line}");
    }

    #[test]
    fn status_line_terminal_states() {
        let mut done = item(DownloadState::Completed, Some(2048), 2048);
        done.completed_at = Some(1_700_000_000);
        assert!(status_line(&done, None).starts_with("Hoàn tất · 2 KB · "));

        let mut failed = item(DownloadState::Failed, Some(2048), 512);
        failed.error = Some("mất mạng".to_string());
        assert_eq!(
            status_line(&failed, None),
            "Thất bại · 512 B / 2 KB · mất mạng"
        );
    }

    #[test]
    fn folder_to_open_requires_absolute_existing_dir() {
        assert_eq!(folder_to_open(None), None);
        assert_eq!(folder_to_open(Some("relative/file.zip")), None);
        assert_eq!(folder_to_open(Some("/definitely/not/here/file.zip")), None);

        let dir = std::env::temp_dir().join(format!("sb-dl-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("f.zip");
        std::fs::write(&file, b"x").unwrap();
        assert_eq!(
            folder_to_open(file.to_str()),
            Some(dir.canonicalize().unwrap())
        );
        assert!(saved_file_exists(file.to_str()));
        assert!(!saved_file_exists(dir.join("gone.zip").to_str()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn day_label_groups_today_and_yesterday() {
        let now = 1_700_000_000;
        assert_eq!(day_label(now, now), "Hôm nay");
        assert_eq!(day_label(now - 86_400, now), "Hôm qua");
        assert_eq!(day_label(0, now), "Không rõ ngày");
        assert_eq!(day_label(now - 30 * 86_400, now).len(), 10);
    }
}
