//! Settings dialog — Chrome-style two-column layout.
//!
//! Left column: category navigation (click scrolls the right column to the
//! group). Right column: grouped cards, each row is label + description on
//! the left and its control on the right, like `chrome://settings`.
//! A pill search box in the header filters rows live (diacritic-insensitive,
//! so "tab ngu" finds "Tab nền tự ngủ"); groups with no match collapse and
//! their nav entry is disabled until the query clears.
//!
//! Saving is unchanged: Cancel discards everything, Save collects every
//! field and sends one `Action::ApplySettings`. Spin ranges still match the
//! hard caps in shadow-core (sleep <= 300s, <= 4 awake background tabs,
//! <= 2 CEF renderers) so the dialog can never offer a clamped-away value.
//!
//! Two surfaces act immediately instead of waiting for Save, and say so in
//! their row text: per-host engine rules (listed/deleted straight through
//! the storage KV, see `host_rules_row`) and the extension report (a live,
//! read-only inspection of the paths currently typed in the editor).

use std::cell::RefCell;
use std::rc::{Rc, Weak};

use gtk::prelude::*;
use gtk::{pango, Align};

use shadow_core::engine::{EngineKind, EnginePreference};
use shadow_core::paths::{check_extension_dirs, ExtensionDirCheck};
use shadow_core::settings::{
    IconTheme, Settings, ThemePreference, MAX_AWAKE_BACKGROUND, MAX_CEF_RENDERER_LIMIT,
    MAX_EXTENSION_DIRS, MAX_TAB_SLEEP_SECS, MIN_TAB_SLEEP_SECS,
};
use shadow_core::storage::{Storage, HOST_ENGINE_RULE_SETTING_PREFIX};
use shadow_core::url::host_of;

use super::customize::{
    apply_visual_prefs, choose_home_background, clear_home_background, memory_saver_preset,
    profile_root, remove_home_background, UiPrefs, ACCENTS, SEARCH_ENGINES,
};
use super::{dialog_body, dialog_sub, dialog_title, make_dialog, muted};
use crate::ui::app::{send, Action, App};

/// Dialog-local CSS (unique `sbset-` prefix, installed only while the modal
/// is open) layered over the app stylesheet's dark Chrome theme.
const LOCAL_CSS: &str = r#"
.sbset-dialog { background-color: #303134; color: #e8eaed; }
.sbset-scroll, .sbset-scroll viewport { background: transparent; border: none; }
.sbset-nav {
  background: transparent; background-image: none; border: none; box-shadow: none;
  color: #c4c9d1; font-weight: 600; border-radius: 999px; padding: 9px 14px;
  transition: background-color 50ms ease-out, color 50ms ease-out;
}
.sbset-nav:hover { background-color: rgba(255,255,255,0.07); color: #ffffff; }
.sbset-nav:active { background-color: rgba(255,255,255,0.13); transition-duration: 0ms; }
.sbset-nav.sbset-active { background-color: rgba(255,255,255,0.14); color: #ffffff; }
.sbset-nav:disabled { color: #6f6f6f; background-color: transparent; }
.sbset-note { padding: 14px; border-radius: 16px; }
.sbset-group { padding: 10px 20px 8px 20px; border-radius: 20px; }
.sbset-row { padding: 12px 0; }
.sbset-sep { background-color: rgba(255,255,255,0.06); min-height: 1px; }
.sbset-unit { color: #9aa0a6; font-size: 12px; }
.sbset-combo button {
  background-color: #3c4043; border: 1px solid rgba(255,255,255,0.12);
  border-radius: 999px; padding: 7px 14px;
}
.sbset-combo button:hover { background-color: #45494e; }
.sbset-spin {
  background-color: #3c4043; background-image: none;
  border: 1px solid rgba(255,255,255,0.10); border-radius: 999px;
  color: #eef3ff; padding: 4px 6px 4px 14px; caret-color: #8ab4f8;
  transition: border-color 50ms ease-out;
}
.sbset-spin:focus { border-color: rgba(138,180,248,0.55); box-shadow: 0 0 0 2px rgba(138,180,248,0.22); }
.sbset-spin button {
  background: transparent; background-image: none; border: none; box-shadow: none;
  color: #9fb4e6; border-radius: 999px; padding: 2px 7px;
  transition: background-color 45ms ease-out, color 45ms ease-out;
}
.sbset-spin button:hover { background-color: rgba(255,255,255,0.09); color: #ffffff; }
.sbset-spin button:active { background-color: rgba(255,255,255,0.16); transition-duration: 0ms; }
.sbset-switch {
  background-color: #5f6368; background-image: none;
  border: 1px solid rgba(255,255,255,0.12); border-radius: 999px;
  min-width: 44px; min-height: 24px; padding: 2px;
  transition: background-color 60ms ease-out, border-color 60ms ease-out;
}
.sbset-switch slider {
  background-color: #9aa0a6; background-image: none; border: none;
  border-radius: 999px; min-width: 18px; min-height: 18px;
  box-shadow: 0 1px 3px rgba(0,0,0,0.45);
}
.sbset-switch:checked { background-color: #3f6fe0; border-color: #3f6fe0; }
.sbset-switch:checked slider { background-color: #ffffff; }
.sbset-empty { padding: 36px 20px; }
.sbset-ext, .sbset-ext text {
  background-color: #35363a; color: #eef3ff; caret-color: #8ab4f8;
}
/* Layout-only classes for the host-rule list and extension report.
   Colours come from themed classes (.ok-text/.warn-text/.danger-text/
   .muted/.list-frame/.btn-ghost) that already have light-sheet overrides,
   so these rows follow the theme without new colour rules here. */
.sbset-report { padding: 10px 14px; border-radius: 14px; }
.sbset-report-line { font-size: 12px; }
.sbset-rule-list { padding: 4px 14px; border-radius: 14px; }
.sbset-rule-row { padding: 7px 0; }
.sbset-rule-host { font-weight: 600; }
.sbset-small-btn { padding: 4px 12px; border-radius: 999px; }
"#;

/// Spin ranges for the resource ceilings: (min, max) per field. These must
/// match the hard caps enforced by `Settings::sanitize` in shadow-core
/// (sleep <= 300s, <= 4 awake background tabs, <= 2 CEF renderers) so the
/// dialog can never offer a value the core would silently clamp away.
fn ceiling_ranges() -> [(f64, f64); 3] {
    [
        (MIN_TAB_SLEEP_SECS as f64, MAX_TAB_SLEEP_SECS as f64),
        (0.0, MAX_AWAKE_BACKGROUND as f64),
        (1.0, MAX_CEF_RENDERER_LIMIT as f64),
    ]
}

/// Lowercase + strip Vietnamese diacritics so search matches with or
/// without dấu ("hieu nang" finds "Hiệu năng").
fn normalize(text: &str) -> String {
    text.chars()
        .flat_map(|c| c.to_lowercase())
        .map(|c| match c {
            'à' | 'á' | 'ả' | 'ã' | 'ạ' | 'ă' | 'ằ' | 'ắ' | 'ẳ' | 'ẵ' | 'ặ' | 'â' | 'ầ' | 'ấ'
            | 'ẩ' | 'ẫ' | 'ậ' => 'a',
            'è' | 'é' | 'ẻ' | 'ẽ' | 'ẹ' | 'ê' | 'ề' | 'ế' | 'ể' | 'ễ' | 'ệ' => {
                'e'
            }
            'ì' | 'í' | 'ỉ' | 'ĩ' | 'ị' => 'i',
            'ò' | 'ó' | 'ỏ' | 'õ' | 'ọ' | 'ô' | 'ồ' | 'ố' | 'ổ' | 'ỗ' | 'ộ' | 'ơ' | 'ờ' | 'ớ'
            | 'ở' | 'ỡ' | 'ợ' => 'o',
            'ù' | 'ú' | 'ủ' | 'ũ' | 'ụ' | 'ư' | 'ừ' | 'ứ' | 'ử' | 'ữ' | 'ự' => {
                'u'
            }
            'ỳ' | 'ý' | 'ỷ' | 'ỹ' | 'ỵ' => 'y',
            'đ' => 'd',
            other => other,
        })
        .collect()
}

/// Every query token must appear in the (already normalized) haystack.
fn matches(query: &str, normalized_haystack: &str) -> bool {
    normalize(query)
        .split_whitespace()
        .all(|token| normalized_haystack.contains(token))
}

// ---------------------------------------------------------- theme row

/// `(combo id, label)` per theme, in display order. Ids are
/// `ThemePreference::as_str`, so saving is a plain `parse` round-trip.
fn theme_options() -> Vec<(&'static str, String)> {
    ThemePreference::ALL
        .iter()
        .map(|t| {
            let label = match t {
                ThemePreference::System => "Theo hệ thống (System)",
                ThemePreference::Light => "Sáng (Light)",
                ThemePreference::Dark => "Tối (Dark)",
            };
            (t.as_str(), label.to_string())
        })
        .collect()
}

/// `(combo id, label)` per button/icon set, in display order (A/B/C).
/// B Outline trắng-đen is the shipped default (PhiShadow 22/12/2026).
fn icon_theme_options() -> Vec<(&'static str, String)> {
    IconTheme::ALL
        .iter()
        .map(|t| {
            let label = match t {
                IconTheme::ChromeMaterial => "A · Chrome Material (đặc, giống Chrome)",
                IconTheme::Outline => "B · Outline trắng đen (mặc định)",
                IconTheme::ShadowGlass => "C · Shadow Glass tím (kính mờ)",
            };
            (t.as_str(), label.to_string())
        })
        .collect()
}

// ----------------------------------------------------- host engine rules

/// Most rules the dialog lists at once; the rest stay reachable through
/// the manual host lookup below the list.
const MAX_LISTED_HOST_RULES: usize = 50;

fn host_rule_key(host: &str) -> String {
    format!("{HOST_ENGINE_RULE_SETTING_PREFIX}{host}")
}

/// Accept a bare host (`Example.COM.`), a host:port, or a pasted URL and
/// return the normalized host the rule key uses (trimmed, no trailing dot,
/// lowercase — same normalization as the writer in `ui::app::input`).
fn normalize_host_input(input: &str) -> Option<String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.contains("://") {
        return host_of(trimmed);
    }
    let authority = trimmed.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = match authority.rsplit_once('@') {
        Some((_, h)) => h,
        None => authority,
    };
    let host = if let Some(rest) = host_port.strip_prefix('[') {
        // IPv6 literal, keep brackets out (matches `host_of`).
        rest.split(']').next().unwrap_or("")
    } else {
        host_port.split(':').next().unwrap_or("")
    };
    let host = host.trim().trim_end_matches('.').to_ascii_lowercase();
    let plausible = !host.is_empty()
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ':'));
    plausible.then_some(host)
}

/// Turn raw `list_settings_prefix` rows into displayable rules. Rows
/// whose value does not parse as an engine are dropped — that covers
/// the empty-string tombstones older builds wrote when clearing a rule
/// (before `delete_setting` existed) as well as hand-edited garbage —
/// as are rows with an empty host or a foreign key. The host is kept
/// verbatim from the key so deleting a listed rule removes exactly
/// that row, even if a legacy/hand-edited key is not normalized.
/// Filtering happens before the cap, so tombstones never eat list slots.
fn parse_host_rules(rows: Vec<(String, String)>) -> Vec<(String, EngineKind)> {
    rows.into_iter()
        .filter_map(|(key, value)| {
            let host = key.strip_prefix(HOST_ENGINE_RULE_SETTING_PREFIX)?;
            if host.trim().is_empty() {
                return None;
            }
            let engine = EngineKind::parse(&value)?;
            Some((host.to_string(), engine))
        })
        .take(MAX_LISTED_HOST_RULES)
        .collect()
}

/// Run `f` against the app's storage with a short shared borrow. `None`
/// when the app is gone or already borrowed (a nested callback) — callers
/// surface that as "thử lại" instead of panicking inside the modal loop.
/// The borrow never spans `dialog.run()`.
fn with_storage<T>(weak: &Weak<RefCell<App>>, f: impl FnOnce(&Storage) -> T) -> Option<T> {
    let rc = weak.upgrade()?;
    let app = rc.try_borrow().ok()?;
    Some(f(&app.storage))
}

/// `Some(rule)` when storage answered (`rule` itself may be `None` = no
/// rule for this host, including a legacy empty tombstone); outer
/// `None` when storage was unreachable.
fn lookup_host_rule(weak: &Weak<RefCell<App>>, host: &str) -> Option<Option<EngineKind>> {
    with_storage(weak, |storage| {
        storage
            .get_setting(&host_rule_key(host))
            .ok()
            .flatten()
            .and_then(|v| EngineKind::parse(&v))
    })
}

/// Delete a host rule immediately — the row itself, via
/// `delete_setting`, not an empty tombstone. A row that is already
/// gone still counts as cleared (the end state is the same).
fn clear_host_rule(weak: &Weak<RefCell<App>>, host: &str) -> Result<(), String> {
    match with_storage(weak, |storage| storage.delete_setting(&host_rule_key(host))) {
        Some(Ok(_)) => Ok(()),
        Some(Err(e)) => Err(format!("Không xoá được rule của {host}: {e}")),
        None => Err("Chưa truy cập được dữ liệu lúc này — thử lại sau ít giây.".to_string()),
    }
}

/// Every stored host rule, enumerated straight from the settings KV
/// with `list_settings_prefix` — no guessing candidate hosts from
/// history, so rules for hosts long gone from history still show up.
/// `None` when storage was unreachable or the query failed, so the row
/// can say "không đọc được" instead of claiming there are no rules.
fn stored_host_rules(weak: &Weak<RefCell<App>>) -> Option<Vec<(String, EngineKind)>> {
    with_storage(weak, |storage| {
        storage
            .list_settings_prefix(HOST_ENGINE_RULE_SETTING_PREFIX)
            .ok()
            .map(parse_host_rules)
    })
    .flatten()
}

// ------------------------------------------------------ extension report

/// One extension path per line, trimmed, blanks dropped — the same parse
/// Save uses, so the report always describes what would be saved.
fn parse_extension_dirs(text: &str) -> Vec<String> {
    text.lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect()
}

/// Report line tone, mapped to themed CSS classes at render time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReportTone {
    Ok,
    Warn,
    Bad,
    Muted,
}

impl ReportTone {
    fn css_class(self) -> &'static str {
        match self {
            ReportTone::Ok => "ok-text",
            ReportTone::Warn => "warn-text",
            ReportTone::Bad => "danger-text",
            ReportTone::Muted => "muted",
        }
    }
}

/// Human report for the extension editor: header counts, one line per
/// inspected directory (valid entries included), then every warning.
/// `total` is the number of typed entries; `checks` may be shorter when
/// the editor holds more than `MAX_EXTENSION_DIRS` lines.
fn extension_report_lines(
    checks: &[ExtensionDirCheck],
    enabled: bool,
    total: usize,
) -> Vec<(String, ReportTone)> {
    if total == 0 {
        return vec![(
            "Chưa có thư mục extension nào — thêm đường dẫn ở trên để kiểm tra.".to_string(),
            ReportTone::Muted,
        )];
    }
    let valid = checks.iter().filter(|c| c.is_valid()).count();
    let rejected = checks.len() - valid;
    let mut header = format!(
        "Kiểm tra trực tiếp: {valid} hợp lệ · {rejected} bị loại (trên {total} mục đã nhập)"
    );
    if !enabled {
        header.push_str(" — extension đang tắt, đây chỉ là kiểm tra, chưa nạp gì.");
    }
    let mut lines = vec![(
        header,
        if rejected == 0 {
            ReportTone::Ok
        } else {
            ReportTone::Warn
        },
    )];
    if total > MAX_EXTENSION_DIRS {
        lines.push((
            format!(
                "Chỉ kiểm tra {MAX_EXTENSION_DIRS} mục đầu; {} mục thừa vượt trần và sẽ bị bỏ qua.",
                total - MAX_EXTENSION_DIRS
            ),
            ReportTone::Warn,
        ));
    }
    for check in checks {
        let (mark, tone) = if check.is_valid() {
            ("✓", ReportTone::Ok)
        } else {
            ("✗", ReportTone::Bad)
        };
        lines.push((format!("{mark} {}", check.summary_line()), tone));
        for warning in &check.warnings {
            lines.push((format!("⚠ {}: {warning}", check.input), ReportTone::Warn));
        }
    }
    lines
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

fn spin(min: f64, max: f64, step: f64, value: f64) -> gtk::SpinButton {
    let value = value.clamp(min, max);
    let adj = gtk::Adjustment::new(value, min, max, step, step * 5.0, 0.0);
    let btn = gtk::SpinButton::new(Some(&adj), 1.0, 0);
    btn.set_numeric(true);
    btn.set_value(value);
    btn.set_size_request(104, -1);
    btn.set_valign(Align::Center);
    btn.style_context().add_class("sbset-spin");
    btn
}

/// Spin + unit suffix, with an optional ceiling pill ("tối đa 300") so the
/// hard cap is visible before the user bumps into it.
fn spin_with_unit(spin: &gtk::SpinButton, unit: &str, cap: Option<&str>) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    row.set_valign(Align::Center);
    if let Some(cap) = cap {
        let pill = gtk::Label::new(Some(cap));
        pill.style_context().add_class("pill");
        pill.style_context().add_class("soft");
        pill.set_valign(Align::Center);
        row.pack_start(&pill, false, false, 0);
    }
    row.pack_start(spin, false, false, 0);
    let unit_lbl = gtk::Label::new(Some(unit));
    unit_lbl.style_context().add_class("sbset-unit");
    unit_lbl.set_valign(Align::Center);
    row.pack_start(&unit_lbl, false, false, 0);
    row
}

/// Label + description column (left half of a settings row). Returns the
/// title label too so the caller can bind it as the control's mnemonic.
fn text_col(title: &str, description: &str) -> (gtk::Box, gtk::Label) {
    let col = gtk::Box::new(gtk::Orientation::Vertical, 2);
    col.set_hexpand(true);
    col.set_valign(Align::Center);
    let title_lbl = gtk::Label::new(Some(title));
    title_lbl.style_context().add_class("row-title");
    title_lbl.set_xalign(0.0);
    title_lbl.set_line_wrap(true);
    title_lbl.set_line_wrap_mode(pango::WrapMode::WordChar);
    let desc_lbl = gtk::Label::new(Some(description));
    desc_lbl.style_context().add_class("row-sub");
    desc_lbl.set_xalign(0.0);
    desc_lbl.set_line_wrap(true);
    desc_lbl.set_line_wrap_mode(pango::WrapMode::WordChar);
    desc_lbl.set_max_width_chars(62);
    col.pack_start(&title_lbl, false, false, 0);
    col.pack_start(&desc_lbl, false, false, 0);
    (col, title_lbl)
}

/// One Chrome-style row: text left, control right. Returns the row and its
/// search haystack (title + description).
fn setting_row(
    title: &str,
    description: &str,
    control: &impl IsA<gtk::Widget>,
) -> (gtk::Box, String) {
    setting_row_focus(title, description, control, control)
}

/// Like `setting_row`, but label mnemonic + accessible name land on
/// `focus` (the spin inside a spin+unit wrapper, say).
fn setting_row_focus(
    title: &str,
    description: &str,
    control: &impl IsA<gtk::Widget>,
    focus: &impl IsA<gtk::Widget>,
) -> (gtk::Box, String) {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 16);
    row.style_context().add_class("sbset-row");
    let (col, title_lbl) = text_col(title, description);
    title_lbl.set_mnemonic_widget(Some(focus));
    a11y(focus, title, description);
    control.set_valign(Align::Center);
    row.pack_start(&col, true, true, 0);
    row.pack_end(control, false, false, 0);
    (row, format!("{title} {description}"))
}

/// A grouped card in the right column plus its filterable rows.
struct Group {
    card: gtk::Box,
    title: String,
    rows: Vec<(gtk::Box, String)>,
}

impl Group {
    fn new(title: &str, subtitle: &str) -> Self {
        let card = gtk::Box::new(gtk::Orientation::Vertical, 0);
        card.style_context().add_class("card");
        card.style_context().add_class("sbset-group");
        let head = gtk::Box::new(gtk::Orientation::Vertical, 2);
        head.set_margin_top(8);
        head.set_margin_bottom(4);
        let title_lbl = gtk::Label::new(Some(title));
        title_lbl.style_context().add_class("section-title");
        title_lbl.set_xalign(0.0);
        let sub_lbl = muted(subtitle);
        head.pack_start(&title_lbl, false, false, 0);
        head.pack_start(&sub_lbl, false, false, 0);
        card.pack_start(&head, false, false, 0);
        Self {
            card,
            title: title.to_string(),
            rows: Vec::new(),
        }
    }

    fn add(&mut self, row: gtk::Box, haystack: &str, keywords: &str) {
        if !self.rows.is_empty() {
            // The separator belongs to the following row for filtering:
            // keep both in one wrapper so they hide together.
            let sep = gtk::Separator::new(gtk::Orientation::Horizontal);
            sep.style_context().add_class("sbset-sep");
            let wrap = gtk::Box::new(gtk::Orientation::Vertical, 0);
            wrap.pack_start(&sep, false, false, 0);
            wrap.pack_start(&row, false, false, 0);
            self.card.pack_start(&wrap, false, false, 0);
            self.rows.push((
                wrap,
                normalize(&format!("{} {haystack} {keywords}", self.title)),
            ));
        } else {
            self.card.pack_start(&row, false, false, 0);
            self.rows.push((
                row,
                normalize(&format!("{} {haystack} {keywords}", self.title)),
            ));
        }
    }
}

/// Full-width host-rule row: every stored rule with per-rule delete,
/// plus a manual lookup for a specific host (or rules past the list
/// cap). Reads and deletes hit storage immediately (not on Save) and
/// the row text says so. Returns the row and its search haystack
/// (listed hosts included, so searching a hostname finds its rule).
fn host_rules_row(weak: &Weak<RefCell<App>>) -> (gtk::Box, String) {
    let stored = stored_host_rules(weak);
    let rules: &[(String, EngineKind)] = stored.as_deref().unwrap_or(&[]);
    let row = gtk::Box::new(gtk::Orientation::Vertical, 8);
    row.style_context().add_class("sbset-row");
    let (col, title_lbl) = text_col(
        "Rule nhân theo trang (host)",
        "Trang từng phải chuyển nhân có thể được ghim nhân ưu tiên cho lần sau. \
         Danh sách gồm mọi rule đang lưu; xoá có hiệu lực ngay, không cần bấm Lưu.",
    );
    row.pack_start(&col, false, false, 0);

    let status = muted("");
    status.set_max_width_chars(96);

    // Stored rules, one line each: host · engine pill · Xoá.
    let list = gtk::Box::new(gtk::Orientation::Vertical, 0);
    list.style_context().add_class("list-frame");
    list.style_context().add_class("sbset-rule-list");
    if rules.is_empty() {
        let none = muted(if stored.is_none() {
            "Không đọc được danh sách rule lúc này — thử đóng rồi mở lại Cài đặt."
        } else {
            "Chưa có rule nào đang lưu. Nhập host ở dưới để kiểm tra một trang cụ thể."
        });
        none.set_margin_top(6);
        none.set_margin_bottom(6);
        list.pack_start(&none, false, false, 0);
    }
    for (host, engine) in rules {
        let line = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        line.style_context().add_class("sbset-rule-row");
        let host_lbl = gtk::Label::new(Some(host));
        host_lbl.style_context().add_class("row-title");
        host_lbl.style_context().add_class("sbset-rule-host");
        host_lbl.set_xalign(0.0);
        host_lbl.set_hexpand(true);
        host_lbl.set_ellipsize(pango::EllipsizeMode::Middle);
        line.pack_start(&host_lbl, true, true, 0);
        let pill = gtk::Label::new(Some(&format!("Ưu tiên {}", engine.display_name())));
        pill.style_context().add_class("pill");
        pill.style_context().add_class("soft");
        pill.set_valign(Align::Center);
        line.pack_start(&pill, false, false, 0);
        let del = gtk::Button::with_label("Xoá");
        del.style_context().add_class("btn-ghost");
        del.style_context().add_class("btn-danger");
        del.style_context().add_class("sbset-small-btn");
        del.set_valign(Align::Center);
        a11y(
            &del,
            &format!("Xoá rule của {host}"),
            &format!(
                "Bỏ ghim nhân {} cho {host}; có hiệu lực ngay",
                engine.display_name()
            ),
        );
        {
            let weak = weak.clone();
            let host = host.clone();
            let line = line.clone();
            let status = status.clone();
            del.connect_clicked(move |_| match clear_host_rule(&weak, &host) {
                Ok(()) => {
                    line.set_visible(false);
                    status.set_text(&format!(
                        "Đã xoá rule của {host} — lần sau trang này lại chọn nhân tự động."
                    ));
                }
                Err(e) => status.set_text(&e),
            });
        }
        line.pack_end(&del, false, false, 0);
        list.pack_start(&line, false, false, 0);
    }
    row.pack_start(&list, false, false, 0);

    // Manual lookup: type a host (or paste a URL), see its rule, delete it.
    // Also reaches rules past the list cap.
    let controls = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let entry = gtk::Entry::new();
    entry.set_placeholder_text(Some("example.com hoặc https://example.com/trang"));
    entry.set_hexpand(true);
    entry.style_context().add_class("entry");
    title_lbl.set_mnemonic_widget(Some(&entry));
    a11y(
        &entry,
        "Host cần kiểm tra rule",
        "Nhập tên miền hoặc dán URL để xem nhân đang được ghim cho trang đó",
    );
    controls.pack_start(&entry, true, true, 0);
    let view_btn = gtk::Button::with_label("Xem rule");
    view_btn.style_context().add_class("btn-ghost");
    view_btn.style_context().add_class("sbset-small-btn");
    a11y(
        &view_btn,
        "Xem rule của host đã nhập",
        "Đọc rule nhân đang lưu cho host trong ô nhập",
    );
    controls.pack_start(&view_btn, false, false, 0);
    let del_btn = gtk::Button::with_label("Xoá rule");
    del_btn.style_context().add_class("btn-ghost");
    del_btn.style_context().add_class("btn-danger");
    del_btn.style_context().add_class("sbset-small-btn");
    del_btn.set_sensitive(false);
    a11y(
        &del_btn,
        "Xoá rule của host đã nhập",
        "Bỏ ghim nhân cho host đang hiển thị; có hiệu lực ngay",
    );
    controls.pack_start(&del_btn, false, false, 0);
    row.pack_start(&controls, false, false, 0);
    row.pack_start(&status, false, false, 0);

    // The host the delete button currently targets; cleared on any edit so
    // it can never delete a different host than the one on screen.
    let current: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
    let do_lookup: Rc<dyn Fn()> = {
        let weak = weak.clone();
        let entry = entry.clone();
        let status = status.clone();
        let del_btn = del_btn.clone();
        let current = current.clone();
        Rc::new(move || {
            let Some(host) = normalize_host_input(&entry.text()) else {
                *current.borrow_mut() = None;
                del_btn.set_sensitive(false);
                status.set_text("Host chưa hợp lệ — nhập dạng example.com hoặc dán URL đầy đủ.");
                return;
            };
            match lookup_host_rule(&weak, &host) {
                Some(Some(engine)) => {
                    status.set_text(&format!(
                        "{host}: đang ghim nhân {} cho mọi lần mở sau.",
                        engine.display_name()
                    ));
                    *current.borrow_mut() = Some(host);
                    del_btn.set_sensitive(true);
                }
                Some(None) => {
                    status.set_text(&format!(
                        "{host}: chưa có rule — trang này chọn nhân tự động."
                    ));
                    *current.borrow_mut() = None;
                    del_btn.set_sensitive(false);
                }
                None => {
                    status.set_text("Chưa truy cập được dữ liệu lúc này — thử lại sau ít giây.");
                    *current.borrow_mut() = None;
                    del_btn.set_sensitive(false);
                }
            }
        })
    };
    {
        let do_lookup = do_lookup.clone();
        view_btn.connect_clicked(move |_| do_lookup());
    }
    {
        let do_lookup = do_lookup.clone();
        entry.connect_activate(move |_| do_lookup());
    }
    {
        let current = current.clone();
        let del_btn = del_btn.clone();
        entry.connect_changed(move |_| {
            *current.borrow_mut() = None;
            del_btn.set_sensitive(false);
        });
    }
    {
        let weak = weak.clone();
        let status = status.clone();
        let current = current.clone();
        del_btn.connect_clicked(move |btn| {
            let Some(host) = current.borrow().clone() else {
                return;
            };
            match clear_host_rule(&weak, &host) {
                Ok(()) => {
                    status.set_text(&format!(
                        "Đã xoá rule của {host} — lần sau trang này lại chọn nhân tự động."
                    ));
                    *current.borrow_mut() = None;
                    btn.set_sensitive(false);
                }
                Err(e) => status.set_text(&e),
            }
        });
    }

    let hosts = rules
        .iter()
        .map(|(host, _)| host.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    (
        row,
        format!("Rule nhân theo trang host ghim ưu tiên xoá {hosts}"),
    )
}

/// Re-render the extension report box from the editor's current text and
/// the enable switch. Inspection only (stat + manifest parse, capped at
/// `MAX_EXTENSION_DIRS` entries) — nothing is loaded or saved here.
fn render_extension_report(
    report_box: &gtk::Box,
    ext_view: &gtk::TextView,
    ext_switch: &gtk::Switch,
) {
    for child in report_box.children() {
        report_box.remove(&child);
    }
    let text = ext_view
        .buffer()
        .and_then(|buf| buf.text(&buf.start_iter(), &buf.end_iter(), false))
        .map(|t| t.to_string())
        .unwrap_or_default();
    let dirs = parse_extension_dirs(&text);
    let checks = check_extension_dirs(dirs.iter().take(MAX_EXTENSION_DIRS).map(String::as_str));
    for (line, tone) in extension_report_lines(&checks, ext_switch.is_active(), dirs.len()) {
        let lbl = gtk::Label::new(Some(&line));
        lbl.style_context().add_class(tone.css_class());
        lbl.style_context().add_class("sbset-report-line");
        lbl.set_xalign(0.0);
        lbl.set_line_wrap(true);
        lbl.set_line_wrap_mode(pango::WrapMode::WordChar);
        lbl.set_selectable(true);
        report_box.pack_start(&lbl, false, false, 0);
    }
    report_box.show_all();
}

/// Show only rows matching `query`; collapse empty groups, disable their
/// nav entries, and reveal the empty state when nothing matches.
fn apply_filter(
    groups: &[Group],
    navs: &[gtk::Button],
    empty: &gtk::Box,
    empty_sub: &gtk::Label,
    query: &str,
) {
    let mut any_visible = false;
    for (group, nav) in groups.iter().zip(navs.iter()) {
        let mut group_visible = false;
        for (row, haystack) in &group.rows {
            let visible = matches(query, haystack);
            row.set_visible(visible);
            group_visible |= visible;
        }
        group.card.set_visible(group_visible);
        nav.set_sensitive(group_visible);
        any_visible |= group_visible;
    }
    empty.set_visible(!any_visible);
    if !any_visible {
        empty_sub.set_text(&format!(
            "Không có cài đặt nào khớp “{}”. Thử từ khoá khác, ví dụ: tab, extension, Chrome.",
            query.trim()
        ));
    }
}

fn scroll_to_group(scroll: &gtk::ScrolledWindow, content: &gtk::Box, card: &gtk::Box) {
    if let Some((_, y)) = card.translate_coordinates(content, 0, 0) {
        let adj = scroll.vadjustment();
        let max = (adj.upper() - adj.page_size()).max(adj.lower());
        adj.set_value((y as f64 - 4.0).clamp(adj.lower(), max));
    }
}

// ------------------------------------------------- chrome-settings rows

fn combo(options: &[(&str, &str)], active: &str) -> gtk::ComboBoxText {
    let combo = gtk::ComboBoxText::new();
    for (id, label) in options {
        combo.append(Some(id), label);
    }
    combo.set_active_id(Some(active));
    combo.set_size_request(292, -1);
    combo.style_context().add_class("combo");
    combo.style_context().add_class("sbset-combo");
    combo
}

fn pref_switch(active: bool) -> gtk::Switch {
    let sw = gtk::Switch::new();
    sw.set_active(active);
    sw.style_context().add_class("sbset-switch");
    sw
}

/// Row for a Chrome setting with no backend yet: clear "Chưa hỗ trợ"
/// pill instead of a fake control that silently does nothing.
fn unsupported_row(title: &str, description: &str) -> (gtk::Box, String) {
    let pill = gtk::Label::new(Some("Chưa hỗ trợ"));
    pill.style_context().add_class("pill");
    pill.style_context().add_class("soft");
    pill.set_valign(Align::Center);
    setting_row(title, description, &pill)
}

/// Row whose control is a button acting immediately (opens another
/// surface / runs a confirmed action), like Chrome's subpage rows.
fn action_row(
    title: &str,
    description: &str,
    button_label: &str,
    danger: bool,
) -> (gtk::Box, String, gtk::Button) {
    let btn = gtk::Button::with_label(button_label);
    btn.style_context().add_class("btn-ghost");
    if danger {
        btn.style_context().add_class("btn-danger");
    }
    let (row, hay) = setting_row(title, description, &btn);
    (row, hay, btn)
}

/// Yes/no confirmation for destructive immediate actions.
fn confirm(parent: &gtk::Window, title: &str, body: &str, yes_label: &str) -> bool {
    let dialog = make_dialog(
        parent,
        title,
        460,
        200,
        &[
            ("Huỷ", gtk::ResponseType::Cancel),
            (yes_label, gtk::ResponseType::Accept),
        ],
    );
    dialog.style_context().add_class("sbset-dialog");
    if let Some(btn) = dialog.widget_for_response(gtk::ResponseType::Accept) {
        btn.style_context().add_class("btn-primary");
    }
    let area = dialog_body(&dialog);
    area.pack_start(&dialog_title(title), false, false, 0);
    area.pack_start(&dialog_sub(body), false, false, 0);
    area.show_all();
    let response = dialog.run();
    dialog.close();
    response == gtk::ResponseType::Accept
}

/// Real default-browser state from `~/.config/mimeapps.list`:
/// (is_default, desktop_file_installed).
fn default_browser_state() -> (bool, bool) {
    let home = gtk::glib::home_dir();
    let installed = home
        .join(".local/share/applications/shadowbrowser.desktop")
        .is_file()
        || std::path::Path::new("/usr/share/applications/shadowbrowser.desktop").is_file();
    let mimeapps = std::fs::read_to_string(home.join(".config/mimeapps.list")).unwrap_or_default();
    let is_default = mimeapps.lines().any(|line| {
        (line.starts_with("x-scheme-handler/http=") || line.starts_with("x-scheme-handler/https="))
            && line.contains("shadowbrowser.desktop")
    });
    (is_default, installed)
}

fn set_default_browser() -> Result<(), String> {
    for mime in [
        "x-scheme-handler/http",
        "x-scheme-handler/https",
        "text/html",
    ] {
        let status = std::process::Command::new("xdg-mime")
            .args(["default", "shadowbrowser.desktop", mime])
            .status()
            .map_err(|e| format!("Không chạy được xdg-mime: {e}"))?;
        if !status.success() {
            return Err(format!("xdg-mime từ chối đặt mặc định cho {mime}."));
        }
    }
    Ok(())
}

/// Clear-browsing-data sub-dialog (Chrome's "Xoá dữ liệu duyệt web"):
/// only categories with a real backend are offered as checkboxes;
/// cookies/cache are named as not-yet-supported instead of faked.
fn clear_browsing_data(weak: &Weak<RefCell<App>>, parent: &gtk::Window) -> Option<String> {
    let dialog = make_dialog(
        parent,
        "Xoá dữ liệu duyệt web",
        520,
        380,
        &[
            ("Huỷ", gtk::ResponseType::Cancel),
            ("Xoá dữ liệu", gtk::ResponseType::Accept),
        ],
    );
    dialog.style_context().add_class("sbset-dialog");
    if let Some(btn) = dialog.widget_for_response(gtk::ResponseType::Accept) {
        btn.style_context().add_class("btn-primary");
    }
    let area = dialog_body(&dialog);
    area.pack_start(&dialog_title("Xoá dữ liệu duyệt web"), false, false, 0);
    area.pack_start(
        &dialog_sub(
            "Chọn dữ liệu cần xoá. Thao tác có hiệu lực ngay và không khôi phục được. \
             Cookie và bộ nhớ đệm của nhân trang web chưa xoá được từ đây (chưa hỗ trợ).",
        ),
        false,
        false,
        0,
    );
    let history_check = gtk::CheckButton::with_label("Lịch sử duyệt web");
    history_check.set_active(true);
    history_check.style_context().add_class("check");
    let downloads_check =
        gtk::CheckButton::with_label("Danh sách tệp đã tải xuống (không xoá file trên đĩa)");
    downloads_check.style_context().add_class("check");
    let session_check =
        gtk::CheckButton::with_label("Phiên đã lưu (tab sẽ không khôi phục lần mở sau)");
    session_check.style_context().add_class("check");
    for check in [&history_check, &downloads_check, &session_check] {
        area.pack_start(check, false, false, 0);
    }
    area.show_all();
    let response = dialog.run();
    let (do_history, do_downloads, do_session) = (
        history_check.is_active(),
        downloads_check.is_active(),
        session_check.is_active(),
    );
    dialog.close();
    if response != gtk::ResponseType::Accept || !(do_history || do_downloads || do_session) {
        return None;
    }
    let done = with_storage(weak, |storage| {
        let mut parts: Vec<&str> = Vec::new();
        if do_history && storage.clear_history().is_ok() {
            parts.push("lịch sử");
        }
        if do_downloads && storage.clear_downloads().is_ok() {
            parts.push("danh sách tải xuống");
        }
        if do_session && storage.clear_session().is_ok() {
            parts.push("phiên đã lưu");
        }
        parts
    })?;
    send(weak, Action::RefreshHome);
    Some(if done.is_empty() {
        "Không xoá được dữ liệu nào — thử lại sau ít giây.".to_string()
    } else {
        format!("Đã xoá: {}.", done.join(", "))
    })
}

pub fn show_settings(weak: &Weak<RefCell<App>>, parent: &gtk::Window, settings: &Settings) {
    let original = settings.clone();
    let dialog = make_dialog(
        parent,
        "Cài đặt Trivane",
        1060,
        720,
        &[
            ("Huỷ", gtk::ResponseType::Cancel),
            ("Lưu", gtk::ResponseType::Accept),
        ],
    );
    if let Some(btn) = dialog.widget_for_response(gtk::ResponseType::Accept) {
        btn.style_context().add_class("btn-primary");
        a11y(&btn, "Lưu cài đặt", "Lưu mọi thay đổi và đóng hộp thoại");
    }
    if let Some(btn) = dialog.widget_for_response(gtk::ResponseType::Cancel) {
        btn.style_context().add_class("btn-ghost");
        a11y(&btn, "Huỷ", "Bỏ mọi thay đổi và đóng hộp thoại");
    }
    dialog.set_default_response(gtk::ResponseType::Accept);
    dialog.style_context().add_class("sbset-dialog");

    // Local CSS only while this modal is open.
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

    // ---- header: title + pill search (chrome://settings style) ----
    let header = gtk::Box::new(gtk::Orientation::Horizontal, 16);
    let title = dialog_title("Cài đặt");
    title.set_valign(Align::Center);
    header.pack_start(&title, false, false, 0);
    let search = gtk::Entry::new();
    search.set_placeholder_text(Some("Tìm trong cài đặt"));
    search.set_primary_icon_name(Some("system-search-symbolic"));
    search.set_secondary_icon_activatable(true);
    search.set_size_request(340, -1);
    search.set_hexpand(true);
    search.set_valign(Align::Center);
    search.style_context().add_class("addr-entry");
    a11y(
        &search,
        "Tìm trong cài đặt",
        "Gõ từ khoá để lọc cài đặt, ví dụ: tab ngủ, extension, renderer (Ctrl+F)",
    );
    header.pack_end(&search, false, false, 0);
    body.pack_start(&header, false, false, 0);
    body.pack_start(
        &dialog_sub(
            "Hầu hết cài đặt có hiệu lực khi Lưu. Xoá dữ liệu, đặt lại cài đặt, ảnh nền và xoá rule host có hiệu lực ngay. \
             Mục ghi “Chưa hỗ trợ” là chưa có backend — không có nút giả.",
        ),
        false,
        false,
        0,
    );

    // ---- two columns: nav | grouped cards ----
    let columns = gtk::Box::new(gtk::Orientation::Horizontal, 18);
    columns.set_vexpand(true);

    let sidebar = gtk::Box::new(gtk::Orientation::Vertical, 4);
    sidebar.set_size_request(232, -1);
    sidebar.set_valign(Align::Fill);
    let nav_titles = [
        "Bạn và profile",
        "Tự động điền và mật khẩu",
        "Quyền riêng tư và bảo mật",
        "Hiệu suất",
        "Giao diện",
        "Công cụ tìm kiếm",
        "Trình duyệt mặc định",
        "Khi khởi động",
        "Ngôn ngữ",
        "Tệp đã tải xuống",
        "Hỗ trợ tiếp cận",
        "Hệ thống",
        "Nhân & tải trang",
        "Chromium & extension",
        "Đặt lại cài đặt",
        "Giới thiệu",
    ];
    let mut navs: Vec<gtk::Button> = Vec::new();
    for (i, label) in nav_titles.iter().enumerate() {
        let btn = gtk::Button::new();
        let btn_label = gtk::Label::new(Some(label));
        btn_label.set_xalign(0.0);
        btn.add(&btn_label);
        btn.style_context().add_class("sbset-nav");
        if i == 0 {
            btn.style_context().add_class("sbset-active");
        }
        a11y(
            &btn,
            &format!("Tới nhóm {label}"),
            &format!("Cuộn tới nhóm cài đặt {label}"),
        );
        sidebar.pack_start(&btn, false, false, 0);
        navs.push(btn);
    }
    let note = gtk::Box::new(gtk::Orientation::Vertical, 4);
    note.style_context().add_class("card");
    note.style_context().add_class("sbset-note");
    let note_title = gtk::Label::new(Some("Áp dụng khi nào?"));
    note_title.style_context().add_class("row-title");
    note_title.set_xalign(0.0);
    let note_text = muted(
        "Khi Lưu: giao diện, tìm kiếm, tab ngủ. Ngay lập tức: xoá dữ liệu, ảnh nền, đặt lại. CEF: khi helper rảnh hoặc khởi động sau.",
    );
    note_text.set_max_width_chars(26);
    note.pack_start(&note_title, false, false, 0);
    note.pack_start(&note_text, false, false, 0);
    sidebar.pack_end(&note, false, false, 0);
    let sidebar_scroll =
        gtk::ScrolledWindow::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
    sidebar_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    sidebar_scroll.set_min_content_width(232);
    sidebar_scroll.style_context().add_class("sbset-scroll");
    sidebar_scroll.add(&sidebar);
    columns.pack_start(&sidebar_scroll, false, false, 0);

    let scroll = gtk::ScrolledWindow::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
    scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroll.set_hexpand(true);
    scroll.set_vexpand(true);
    scroll.style_context().add_class("sbset-scroll");
    let content = gtk::Box::new(gtk::Orientation::Vertical, 16);
    content.set_margin_end(8);
    content.set_margin_bottom(4);
    scroll.add(&content);
    columns.pack_start(&scroll, true, true, 0);
    body.pack_start(&columns, true, true, 0);

    let [(sleep_min, sleep_max), (bg_min, bg_max), (renderer_min, renderer_max)] = ceiling_ranges();
    let mut groups: Vec<Group> = Vec::new();

    // ---- Chrome-style groups (sidebar order = nav_titles) ----
    let prefs = with_storage(weak, UiPrefs::load).unwrap_or_default();
    let status = muted("");
    status.set_max_width_chars(110);
    body.pack_start(&status, false, false, 0);
    // Immediate rows that open another surface close Settings first
    // (staged edits are discarded, like leaving chrome://settings).
    let close_and_send: Rc<dyn Fn(Action)> = {
        let dialog = dialog.clone();
        let weak = weak.clone();
        Rc::new(move |action| {
            dialog.response(gtk::ResponseType::Cancel);
            send(&weak, action);
        })
    };

    // 1. Bạn và profile
    let mut g = Group::new(
        nav_titles[0],
        "Hồ sơ cục bộ trên máy này — Trivane không có tài khoản đồng bộ đám mây.",
    );
    let (hist_count, bm_count, pw_count) = with_storage(weak, |s| {
        (
            s.history(10_000, None).map(|v| v.len()).unwrap_or(0),
            s.list_bookmarks(None).map(|v| v.len()).unwrap_or(0),
            s.password_count().unwrap_or(0),
        )
    })
    .unwrap_or((0, 0, 0));
    let (row, hay) = setting_row(
        "Hồ sơ của bạn",
        &format!(
            "Thư mục hồ sơ: {} · {hist_count} mục lịch sử · {bm_count} dấu trang · {pw_count} mật khẩu trong vault.",
            profile_root().display()
        ),
        &gtk::Label::new(Some("Cục bộ")),
    );
    g.add(row, &hay, "profile ho so tai khoan account du lieu cuc bo");
    let profile_entry = gtk::Entry::new();
    profile_entry.set_text(&original.chrome_profile);
    profile_entry.set_placeholder_text(Some("~/.config/google-chrome"));
    profile_entry.set_size_request(292, -1);
    profile_entry.style_context().add_class("entry");
    let (row, hay) = setting_row(
        "Hồ sơ Chrome mặc định",
        "Thư mục hồ sơ Chrome dùng sẵn khi mở Nhập từ Chrome.",
        &profile_entry,
    );
    g.add(row, &hay, "chrome profile ho so nhap import du lieu");
    let (row, hay, btn) = action_row(
        "Nhập dấu trang, lịch sử và mật khẩu",
        "Sao chép dữ liệu từ hồ sơ Chrome vào Trivane (chỉ đọc hồ sơ nguồn).",
        "Nhập từ Chrome…",
        false,
    );
    {
        let close_and_send = close_and_send.clone();
        btn.connect_clicked(move |_| close_and_send(Action::ShowImport));
    }
    g.add(row, &hay, "nhap import chrome dau trang lich su mat khau");
    let (row, hay) = unsupported_row(
        "Đồng bộ và tài khoản",
        "Chưa hỗ trợ: chưa có tài khoản Trivane hay đồng bộ giữa các máy.",
    );
    g.add(row, &hay, "dong bo sync tai khoan account dang nhap");
    groups.push(g);

    // 2. Tự động điền và mật khẩu
    let mut g = Group::new(
        nav_titles[1],
        "Mật khẩu nằm trong vault mã hoá của hồ sơ; tự động điền biểu mẫu chưa có backend.",
    );
    let (row, hay, btn) = action_row(
        "Trình quản lý mật khẩu",
        &format!(
            "{pw_count} mật khẩu đang lưu trong vault. Mở danh sách để xem, sao chép hoặc xoá."
        ),
        "Mở mật khẩu…",
        false,
    );
    {
        let close_and_send = close_and_send.clone();
        btn.connect_clicked(move |_| close_and_send(Action::ShowPasswords));
    }
    g.add(row, &hay, "mat khau password vault quan ly luu");
    let offer_pw_switch = pref_switch(prefs.offer_save_password);
    let (row, hay) = setting_row(
        "Đề xuất lưu mật khẩu",
        "Lưu lựa chọn vào hồ sơ; nhân trang web chưa nối tính năng hỏi lưu khi đăng nhập (chưa hỗ trợ đầy đủ).",
        &offer_pw_switch,
    );
    g.add(
        row,
        &hay,
        "de xuat luu mat khau offer save password dang nhap",
    );
    let (row, hay) = unsupported_row(
        "Tự động điền địa chỉ và thanh toán",
        "Chưa hỗ trợ: chưa có kho địa chỉ/thẻ và cơ chế điền biểu mẫu.",
    );
    g.add(row, &hay, "tu dong dien autofill dia chi thanh toan the");
    groups.push(g);

    // 3. Quyền riêng tư và bảo mật
    let mut g = Group::new(
        nav_titles[2],
        "Xoá dữ liệu duyệt web, cookie và cài đặt theo từng trang.",
    );
    let (row, hay, btn) = action_row(
        "Xoá dữ liệu duyệt web",
        "Xoá lịch sử, danh sách tải xuống hoặc phiên đã lưu. Có xác nhận, hiệu lực ngay, không chờ Lưu.",
        "Xoá dữ liệu…",
        true,
    );
    {
        let weak = weak.clone();
        let dialog = dialog.clone();
        let status = status.clone();
        btn.connect_clicked(move |_| {
            let parent: gtk::Window = dialog.clone().upcast();
            if let Some(msg) = clear_browsing_data(&weak, &parent) {
                status.set_text(&msg);
            }
        });
    }
    g.add(
        row,
        &hay,
        "xoa du lieu duyet web clear browsing data lich su cookie cache",
    );
    let cookies_switch = pref_switch(prefs.block_third_party_cookies);
    let (row, hay) = setting_row(
        "Chặn cookie bên thứ ba",
        "Lưu lựa chọn vào hồ sơ; các nhân trang web chưa đọc cài đặt này (chưa hỗ trợ đầy đủ).",
        &cookies_switch,
    );
    g.add(row, &hay, "cookie ben thu ba third party chan block");
    let (row, hay) = unsupported_row(
        "Duyệt web an toàn (Safe Browsing)",
        "Chưa hỗ trợ: chưa có danh sách trang độc hại/lừa đảo tích hợp.",
    );
    g.add(row, &hay, "safe browsing an toan lua dao doc hai bao mat");
    let (row, hay) = host_rules_row(weak);
    g.add(
        row,
        &hay,
        "cai dat trang web site settings host rule ghim nhan uu tien xoa domain",
    );
    groups.push(g);

    // 4. Hiệu suất
    let mut g = Group::new(
        nav_titles[3],
        "Tiết kiệm bộ nhớ nối thẳng vào tab ngủ thật; trần cứng giữ máy yếu không bị tab nền ăn hết tài nguyên.",
    );
    let memory_combo = combo(
        &[
            ("off", "Tắt tiết kiệm bộ nhớ"),
            (
                "moderate",
                "Trung bình — ngủ sau 300 giây, tối đa 4 tab nền thức",
            ),
            (
                "balanced",
                "Cân bằng — ngủ sau 120 giây, tối đa 2 tab nền thức",
            ),
            ("maximum", "Tối đa — ngủ sau 60 giây, tối đa 1 tab nền thức"),
        ],
        &prefs.memory_saver,
    );
    let (row, hay) = setting_row(
        "Tiết kiệm bộ nhớ",
        "Chọn mức sẽ đặt hai giới hạn tab ngủ bên dưới; áp dụng khi Lưu.",
        &memory_combo,
    );
    g.add(
        row,
        &hay,
        "tiet kiem bo nho memory saver hieu suat performance ram",
    );
    let pacing_combo = combo(
        &[
            ("free", "Tự do — theo màn hình nhanh nhất (60–1000 Hz)"),
            ("auto", "Tự động — theo màn hình chứa cửa sổ"),
            ("powersave", "Tiết kiệm pin — tối đa 60 Hz"),
        ],
        &prefs.frame_pacing,
    );
    let (row, hay) = setting_row(
        "Nhịp khung hình (frame pacing)",
        "Không khóa cứng 60/75: theo refresh rate thật của màn hình đang hiển thị, tối đa 1000 Hz khi phần cứng có. Màn 75 Hz hiển thị tối đa 75 fps. Áp dụng khi Lưu, nhân Chromium nhận ở lần khởi động nhân tiếp theo. Lưu khóa ui.frame_pacing.",
        &pacing_combo,
    );
    g.add(
        row,
        &hay,
        "frame pacing hz fps 60 75 120 240 1000 muot refresh rate nhip khung hinh",
    );
    let scroll_spin = spin(50.0, 300.0, 10.0, original.scroll_speed_percent as f64);
    let (row, hay) = setting_row_focus(
        "Tốc độ cuộn chuột",
        "100% = ngang Chrome trên Linux (120px mỗi nấc bánh xe) cho cả ba nhân Servo/WebKit/Chromium. GNOME không có cài đặt tốc độ cuộn chuột để kế thừa — tốc độ con trỏ hệ thống không ảnh hưởng bánh xe. Áp dụng khi Lưu.",
        &spin_with_unit(&scroll_spin, "%", Some("50–300")),
        &scroll_spin,
    );
    a11y(
        &scroll_spin,
        "Tốc độ cuộn chuột (phần trăm)",
        "100 phần trăm bằng Chrome, 120 pixel mỗi nấc bánh xe",
    );
    g.add(
        row,
        &hay,
        "toc do cuon chuot scroll speed wheel notch chrome 120px",
    );
    let sleep_spin = spin(sleep_min, sleep_max, 15.0, original.tab_sleep_secs as f64);
    let (row, hay) = setting_row_focus(
        "Tab nền tự ngủ sau",
        "Tab không hoạt động quá lâu sẽ ngủ để giải phóng tài nguyên. Trần cứng 300 giây.",
        &spin_with_unit(&sleep_spin, "giây", Some("tối đa 300")),
        &sleep_spin,
    );
    a11y(
        &sleep_spin,
        "Tab nền tự ngủ sau (giây)",
        "Số giây không hoạt động trước khi tab nền tự ngủ, tối đa 300",
    );
    g.add(row, &hay, "sleep ngu tab nen tiet kiem ram hieu nang");
    let bg_spin = spin(bg_min, bg_max, 1.0, original.max_awake_background as f64);
    let (row, hay) = setting_row_focus(
        "Giữ trang hoạt động (tab nền được phép thức)",
        "Số tab nền tối đa giữ thức cùng lúc; tab thừa sẽ ngủ trước. Trần cứng 4 tab.",
        &spin_with_unit(&bg_spin, "tab", Some("tối đa 4")),
        &bg_spin,
    );
    a11y(
        &bg_spin,
        "Tab nền được phép thức (tab)",
        "Số tab nền tối đa được phép thức cùng lúc, tối đa 4",
    );
    g.add(
        row,
        &hay,
        "awake background thuc tab nen gioi han giu hoat dong keep active",
    );
    {
        let sleep_spin = sleep_spin.clone();
        let bg_spin = bg_spin.clone();
        memory_combo.connect_changed(move |combo| {
            if let Some((sleep, awake)) = combo.active_id().as_deref().and_then(memory_saver_preset)
            {
                sleep_spin.set_value(sleep as f64);
                bg_spin.set_value(awake as f64);
            }
        });
    }
    let (row, hay) = unsupported_row(
        "Tải trước trang",
        "Chưa hỗ trợ: chưa có cơ chế tải trước trang dự đoán; tab chỉ tải khi mở thật.",
    );
    g.add(row, &hay, "tai truoc preload prefetch trang nhanh");
    groups.push(g);

    // 5. Giao diện
    let mut g = Group::new(
        nav_titles[4],
        "Màu của khung trình duyệt; nội dung trang web giữ nguyên theo từng trang.",
    );
    let theme_combo = gtk::ComboBoxText::new();
    for (id, label) in theme_options() {
        theme_combo.append(Some(id), &label);
    }
    theme_combo.set_active_id(Some(original.theme.as_str()));
    theme_combo.set_size_request(292, -1);
    theme_combo.style_context().add_class("combo");
    theme_combo.style_context().add_class("sbset-combo");
    let (row, hay) = setting_row(
        "Giao diện (theme)",
        "Thiết bị (System) đổi sáng/tối cùng máy; Sáng (Light) và Tối xám Chrome (Dark) ghim cố định. Áp dụng ngay khi Lưu.",
        &theme_combo,
    );
    g.add(
        row,
        &hay,
        "theme giao dien system light dark sang toi thiet bi mau sac appearance",
    );
    let accent_options: Vec<(&str, &str)> =
        ACCENTS.iter().map(|(id, label, _)| (*id, *label)).collect();
    let accent_combo = combo(&accent_options, &prefs.accent);
    let (row, hay) = setting_row(
        "Màu chủ đề",
        "Màu nhấn áp lên nút chính, thanh tải, vùng chọn và tab đang mở khi Lưu. Bảng màu trực quan nằm trong panel Tùy chỉnh.",
        &accent_combo,
    );
    g.add(row, &hay, "mau chu de accent theme color nhan tuy chinh");
    let icon_combo = gtk::ComboBoxText::new();
    for (id, label) in icon_theme_options() {
        icon_combo.append(Some(id), &label);
    }
    icon_combo.set_active_id(Some(original.icon_theme.as_str()));
    icon_combo.set_size_request(292, -1);
    icon_combo.style_context().add_class("combo");
    icon_combo.style_context().add_class("sbset-combo");
    let (row, hay) = setting_row(
        "Bộ nút bấm",
        "Ba bộ icon để chọn: A Chrome Material, B Outline trắng đen gọn nhẹ, C Shadow Glass tím. Áp dụng ngay khi Lưu, không cần khởi động lại.",
        &icon_combo,
    );
    g.add(
        row,
        &hay,
        "icon nut bam button chrome material outline trang den glass tim bo nut",
    );
    let bar_switch = pref_switch(prefs.show_bookmark_bar);
    let (row, hay) = setting_row(
        "Hiện thanh dấu trang",
        "Thanh dấu trang dưới thanh địa chỉ; tắt đi vẫn mở được dấu trang từ menu.",
        &bar_switch,
    );
    g.add(row, &hay, "thanh dau trang bookmark bar hien an");
    let shortcuts_switch = pref_switch(prefs.show_shortcuts);
    let (row, hay) = setting_row(
        "Hiện lối tắt trên trang chủ",
        "Các ô lối tắt dưới ô tìm kiếm của trang tab mới.",
        &shortcuts_switch,
    );
    g.add(row, &hay, "loi tat shortcut trang chu hien an ntp");
    let shortcuts_source_combo = combo(
        &[
            ("mine", "Lối tắt của tôi"),
            ("most_visited", "Trang truy cập nhiều nhất"),
        ],
        &prefs.shortcuts_source,
    );
    let (row, hay) = setting_row(
        "Nguồn lối tắt",
        "Lối tắt tự thêm/sửa được, hoặc các trang bạn truy cập nhiều nhất từ lịch sử.",
        &shortcuts_source_combo,
    );
    g.add(
        row,
        &hay,
        "loi tat cua toi truy cap nhieu nhat most visited shortcut",
    );
    let bg_now = prefs
        .home_background
        .clone()
        .unwrap_or_else(|| "chưa đặt".to_string());
    let (row, hay, btn) = action_row(
        "Ảnh nền trang chủ",
        &format!(
            "Hiện tại: {bg_now}. Ảnh chọn từ máy được sao chép vào hồ sơ ({}), áp dụng ngay.",
            profile_root().display()
        ),
        "Chọn ảnh…",
        false,
    );
    {
        let weak = weak.clone();
        let dialog = dialog.clone();
        let status = status.clone();
        btn.connect_clicked(move |_| {
            let parent: gtk::Window = dialog.clone().upcast();
            match choose_home_background(&weak, &parent) {
                Ok(Some(name)) => status.set_text(&format!("Đã đặt ảnh nền trang chủ: {name}.")),
                Ok(None) => {}
                Err(e) => status.set_text(&e),
            }
        });
    }
    g.add(row, &hay, "anh nen trang chu background hinh nen tuy chinh");
    let (row, hay, btn) = action_row(
        "Bỏ ảnh nền trang chủ",
        "Quay về nền xám mặc định và xoá bản sao trong hồ sơ. Hiệu lực ngay.",
        "Bỏ ảnh nền",
        false,
    );
    {
        let weak = weak.clone();
        let status = status.clone();
        btn.connect_clicked(move |_| match clear_home_background(&weak) {
            Ok(()) => status.set_text("Đã bỏ ảnh nền trang chủ."),
            Err(e) => status.set_text(&e),
        });
    }
    g.add(row, &hay, "bo anh nen xoa background trang chu");
    let motion_switch = pref_switch(prefs.reduced_motion);
    let (row, hay) = setting_row(
        "Giảm hiệu ứng chuyển cảnh",
        "Tắt chuyển cảnh tab/giao diện (60–90 ms) khi Lưu. Lưu vào hồ sơ (khóa ui.reduced_motion).",
        &motion_switch,
    );
    g.add(
        row,
        &hay,
        "giam hieu ung chuyen canh reduced motion animation tab transition",
    );
    let (row, hay, btn) = action_row(
        "Panel Tùy chỉnh",
        "Giao diện, màu chủ đề, ảnh nền và lối tắt trong một panel áp dụng ngay, kiểu Chrome.",
        "Mở Tùy chỉnh…",
        false,
    );
    {
        let close_and_send = close_and_send.clone();
        btn.connect_clicked(move |_| close_and_send(Action::ShowCustomize));
    }
    g.add(row, &hay, "tuy chinh customize panel giao dien mau nen");
    groups.push(g);

    // 6. Công cụ tìm kiếm
    let mut g = Group::new(
        nav_titles[5],
        "Công cụ dùng khi gõ từ khoá vào thanh địa chỉ. Mặc định là Google.",
    );
    let search_options: Vec<(&str, &str)> = SEARCH_ENGINES
        .iter()
        .map(|(id, label, _)| (*id, *label))
        .collect();
    let search_combo = combo(&search_options, &prefs.search_engine);
    let (row, hay) = setting_row(
        "Công cụ tìm kiếm mặc định",
        "Lưu vào hồ sơ (khóa ui.search_engine) và dùng cho gợi ý + Enter tìm kiếm trên thanh địa chỉ.",
        &search_combo,
    );
    g.add(
        row,
        &hay,
        "cong cu tim kiem search engine google duckduckgo bing mac dinh",
    );
    groups.push(g);

    // 7. Trình duyệt mặc định
    let mut g = Group::new(
        nav_titles[6],
        "Trạng thái đọc thật từ mimeapps.list của hệ thống.",
    );
    let (is_default, desktop_installed) = default_browser_state();
    let default_label = gtk::Label::new(Some(if is_default {
        "Đang là trình duyệt mặc định"
    } else if desktop_installed {
        "Chưa là trình duyệt mặc định"
    } else {
        "Chưa cài file .desktop"
    }));
    default_label.set_valign(Align::Center);
    let (row, hay) = setting_row(
        "Trình duyệt mặc định",
        if desktop_installed {
            "Link http/https từ ứng dụng khác sẽ mở bằng trình duyệt mặc định của hệ thống."
        } else {
            "Chưa hỗ trợ đặt mặc định: chưa thấy shadowbrowser.desktop trong thư mục ứng dụng — cài đặt Trivane trước."
        },
        &default_label,
    );
    g.add(row, &hay, "trinh duyet mac dinh default browser xdg mime");
    if desktop_installed && !is_default {
        let (row, hay, btn) = action_row(
            "Đặt Trivane làm mặc định",
            "Ghi vào mimeapps.list qua xdg-mime cho http, https và text/html. Hiệu lực ngay.",
            "Đặt làm mặc định",
            false,
        );
        let status = status.clone();
        let default_label = default_label.clone();
        btn.connect_clicked(move |btn| match set_default_browser() {
            Ok(()) => {
                default_label.set_text("Đang là trình duyệt mặc định");
                btn.set_sensitive(false);
                status.set_text("Đã đặt Trivane làm trình duyệt mặc định.");
            }
            Err(e) => status.set_text(&e),
        });
        g.add(row, &hay, "dat lam mac dinh default browser xdg-mime");
    }
    groups.push(g);

    // 8. Khi khởi động
    let mut g = Group::new(nav_titles[7], "Áp dụng ở lần mở Trivane tiếp theo.");
    let startup_combo = combo(
        &[
            ("restore", "Tiếp tục nơi bạn đã dừng (khôi phục phiên)"),
            ("home", "Mở trang tab mới"),
            ("page", "Mở một trang cụ thể"),
        ],
        &prefs.startup,
    );
    let (row, hay) = setting_row(
        "Khi khởi động",
        "Khôi phục phiên giữ các tab cũ (tab nền ngủ). Hai lựa chọn còn lại không khôi phục phiên cũ.",
        &startup_combo,
    );
    g.add(
        row,
        &hay,
        "khi khoi dong startup khoi phuc phien restore session tab moi",
    );
    let startup_page_entry = gtk::Entry::new();
    startup_page_entry.set_text(&prefs.startup_page);
    startup_page_entry.set_placeholder_text(Some("https://example.com"));
    startup_page_entry.set_size_request(292, -1);
    startup_page_entry.style_context().add_class("entry");
    let (row, hay) = setting_row(
        "Trang cụ thể khi khởi động",
        "Chỉ dùng khi chọn “Mở một trang cụ thể” ở trên.",
        &startup_page_entry,
    );
    g.add(row, &hay, "trang cu the khoi dong startup page url");
    groups.push(g);

    // 9. Ngôn ngữ
    let mut g = Group::new(nav_titles[8], "Ngôn ngữ giao diện của Trivane.");
    let language_combo = combo(&[("vi", "Tiếng Việt"), ("en", "English")], &prefs.language);
    let (row, hay) = setting_row(
        "Ngôn ngữ giao diện",
        "Lưu lựa chọn vào hồ sơ; giao diện hiện chỉ có tiếng Việt nên English chưa hỗ trợ đầy đủ.",
        &language_combo,
    );
    g.add(row, &hay, "ngon ngu language tieng viet english giao dien");
    groups.push(g);

    // 10. Tệp đã tải xuống
    let mut g = Group::new(
        nav_titles[9],
        "Tải đa luồng segment + verify checksum SHA-256/512 trước khi file hoàn chỉnh xuất hiện. Vị trí lưu mặc định là thư mục Downloads của hệ thống.",
    );
    let download_dir_entry = gtk::Entry::new();
    download_dir_entry.set_text(&prefs.download_dir);
    download_dir_entry.set_placeholder_text(Some("~/Downloads"));
    download_dir_entry.set_size_request(292, -1);
    download_dir_entry.style_context().add_class("entry");
    let (row, hay) = setting_row(
        "Vị trí lưu tệp đã tải xuống",
        "Thư mục đích mong muốn, lưu vào hồ sơ (khóa ui.download_dir).",
        &download_dir_entry,
    );
    g.add(row, &hay, "vi tri luu tai xuong download location thu muc");
    let download_ask_switch = pref_switch(prefs.download_ask);
    let (row, hay) = setting_row(
        "Hỏi vị trí lưu trước khi tải",
        "Lưu lựa chọn vào hồ sơ; nhân tải chưa nối hộp thoại hỏi vị trí (chưa hỗ trợ đầy đủ).",
        &download_ask_switch,
    );
    g.add(row, &hay, "hoi vi tri luu ask where download truoc khi tai");
    let download_conn_spin = spin(1.0, 16.0, 1.0, original.download_connections as f64);
    let (row, hay) = setting_row(
        "Số luồng tải song song mỗi file",
        "Mặc định 4 luồng segment; trình tải tự thích ứng tăng/giảm theo tốc độ thật, lỗi và giới hạn 429 của máy chủ. File chỉ hoàn tất sau khi verify checksum.",
        &download_conn_spin,
    );
    g.add(
        row,
        &hay,
        "so luong tai song song download connections segment da luong",
    );
    let download_max_spin = spin(1.0, 16.0, 1.0, original.download_max_connections as f64);
    let (row, hay) = setting_row(
        "Trần luồng thích ứng",
        "Số luồng tối đa trình tải được tự tăng tới khi mạng/server còn chịu tốt (mặc định 8).",
        &download_max_spin,
    );
    g.add(row, &hay, "tran luong thich ung max connections download");
    let doh_switch = pref_switch(original.doh_cloudflare);
    let (row, hay) = setting_row(
        "DNS-over-HTTPS Cloudflare 1.1.1.1 cho tải xuống",
        "Tắt mặc định. Bật = đổi DNS phân giải tên miền file tải sang Cloudflare 1.1.1.1 (DoH) thay DNS hệ thống/nhà mạng; Trivane không tự bật WARP/Argo.",
        &doh_switch,
    );
    g.add(
        row,
        &hay,
        "dns over https cloudflare 1.1.1.1 doh doi dns tai xuong",
    );
    let download_done_switch = pref_switch(prefs.download_show_done);
    let (row, hay) = setting_row(
        "Hiện khi tải xong",
        "Lưu lựa chọn vào hồ sơ; thông báo tải xong chưa nối đầy đủ (chưa hỗ trợ đầy đủ).",
        &download_done_switch,
    );
    g.add(row, &hay, "hien khi tai xong thong bao download complete");
    let (row, hay, btn) = action_row(
        "Danh sách tệp đã tải xuống",
        "Mở panel tải xuống để xem tiến trình và mở file đã tải.",
        "Mở tải xuống…",
        false,
    );
    {
        let close_and_send = close_and_send.clone();
        btn.connect_clicked(move |_| close_and_send(Action::ShowDownloads));
    }
    g.add(row, &hay, "danh sach tai xuong downloads panel file");
    groups.push(g);

    // 11. Hỗ trợ tiếp cận
    let mut g = Group::new(
        nav_titles[10],
        "Cỡ chữ và chuyển động của giao diện Trivane.",
    );
    let font_combo = combo(
        &[
            ("small", "Nhỏ"),
            ("medium", "Vừa (mặc định)"),
            ("large", "Lớn"),
        ],
        &prefs.font_size,
    );
    let (row, hay) = setting_row(
        "Cỡ chữ giao diện",
        "Áp dụng khi Lưu lên chữ mặc định của khung trình duyệt; cỡ chữ trang web do từng trang quyết định.",
        &font_combo,
    );
    g.add(
        row,
        &hay,
        "co chu font size ho tro tiep can accessibility lon nho",
    );
    let (row, hay) = unsupported_row(
        "Tương phản cao và phóng to trang mặc định",
        "Chưa hỗ trợ: chưa có theme tương phản cao riêng và mức zoom mặc định cho mọi trang.",
    );
    g.add(
        row,
        &hay,
        "tuong phan cao high contrast zoom phong to trang",
    );
    groups.push(g);

    // 12. Hệ thống
    let mut g = Group::new(
        nav_titles[11],
        "Tăng tốc đồ họa, chẩn đoán GPU và tích hợp hệ thống.",
    );
    let gpu_switch = pref_switch(prefs.hardware_acceleration);
    let (row, hay) = setting_row(
        "Tăng tốc đồ họa",
        "Dùng GPU khi có thể. Lưu vào hồ sơ (khóa gpu_acceleration_enabled), áp dụng ở lần nhân trang web khởi động tiếp theo (chắc chắn nhất: mở lại trình duyệt).",
        &gpu_switch,
    );
    g.add(
        row,
        &hay,
        "tang toc do hoa gpu hardware acceleration he thong",
    );
    let (row, hay, btn) = action_row(
        "Chẩn đoán GPU",
        "Mở trang shadow://gpu để xem trạng thái tăng tốc đồ họa của các nhân.",
        "Mở shadow://gpu",
        false,
    );
    {
        let close_and_send = close_and_send.clone();
        btn.connect_clicked(move |_| {
            close_and_send(Action::OpenUrl {
                url: "shadow://gpu".to_string(),
                new_tab: true,
            })
        });
    }
    g.add(row, &hay, "chan doan gpu shadow gpu do hoa diagnostic");
    let (row, hay, btn) = action_row(
        "Kiểm tra môi trường",
        "Chẩn đoán nhân Servo/WebKit/Chromium và thư mục dữ liệu.",
        "Mở chẩn đoán…",
        false,
    );
    {
        let close_and_send = close_and_send.clone();
        btn.connect_clicked(move |_| close_and_send(Action::ShowDoctor));
    }
    g.add(
        row,
        &hay,
        "kiem tra moi truong doctor chan doan nhan engine",
    );
    let (row, hay) = unsupported_row(
        "Chạy nền khi đóng cửa sổ",
        "Chưa hỗ trợ: đóng cửa sổ là thoát hẳn, chưa có biểu tượng khay hệ thống.",
    );
    g.add(
        row,
        &hay,
        "chay nen background tray khay he thong dong cua so",
    );
    let (row, hay) = unsupported_row(
        "Proxy",
        "Chưa hỗ trợ: Trivane dùng kết nối trực tiếp, chưa có cài đặt proxy riêng.",
    );
    g.add(row, &hay, "proxy mang network ket noi");
    groups.push(g);

    // 13. Nhân & tải trang
    let mut g = Group::new(
        nav_titles[12],
        "Trivane chọn nhân nhẹ nhất vẫn chạy được trang.",
    );
    let engine_combo = gtk::ComboBoxText::new();
    engine_combo.append(Some("auto"), "Tự động (chọn nhân theo loại trang)");
    engine_combo.append(Some("servo"), "Servo trước — nhẹ nhất");
    engine_combo.append(Some("webkit"), "WebKitGTK trước");
    engine_combo.append(Some("chromium"), "Chromium (CEF) trước");
    engine_combo.set_active_id(Some(original.default_engine.as_str()));
    engine_combo.set_size_request(292, -1);
    engine_combo.style_context().add_class("combo");
    engine_combo.style_context().add_class("sbset-combo");
    let (row, hay) = setting_row(
        "Nhân mặc định cho tab mới",
        "Nhân được thử trước; nhân lỗi hoặc tải quá lâu vẫn có nhân dự phòng.",
        &engine_combo,
    );
    g.add(
        row,
        &hay,
        "engine servo webkit chromium cef tu dong mac dinh",
    );
    let timeout_spin = spin(5.0, 180.0, 1.0, original.load_timeout_secs as f64);
    let (row, hay) = setting_row_focus(
        "Hết giờ tải trang",
        "Quá thời gian này mà trang chưa tải xong, tab tự chuyển sang nhân dự phòng.",
        &spin_with_unit(&timeout_spin, "giây", None),
        &timeout_spin,
    );
    a11y(
        &timeout_spin,
        "Hết giờ tải trang (giây)",
        "Số giây chờ tải trang trước khi tự chuyển nhân, từ 5 đến 180",
    );
    g.add(row, &hay, "timeout load tai trang chuyen nhan du phong");
    groups.push(g);

    // 14. Chromium & extension
    let mut g = Group::new(
        nav_titles[13],
        "CEF là nhân nặng nhất — trần renderer giữ RAM trong tầm kiểm soát.",
    );
    let renderer_spin = spin(
        renderer_min,
        renderer_max,
        1.0,
        original.cef_renderer_limit as f64,
    );
    let (row, hay) = setting_row_focus(
        "Giới hạn renderer Chromium",
        "Giá trị renderer-process-limit của CEF. Trần cứng 2 renderer.",
        &spin_with_unit(&renderer_spin, "renderer", Some("tối đa 2")),
        &renderer_spin,
    );
    a11y(
        &renderer_spin,
        "Giới hạn renderer Chromium",
        "Số renderer tối đa của Chromium (CEF), tối đa 2",
    );
    g.add(row, &hay, "cef chromium renderer process limit ram");
    let ext_switch = gtk::Switch::new();
    ext_switch.set_active(original.extensions_enabled);
    ext_switch.style_context().add_class("sbset-switch");
    let (row, hay) = setting_row(
        "Bật extension Chromium",
        "Extension chỉ chạy trên trang dùng Chromium (trang nặng/YouTube/mạng xã hội). Trang thường vẫn đi WebKit/Servo cho nhẹ và không có extension; chuyển nhân thủ công luôn được.",
        &ext_switch,
    );
    g.add(row, &hay, "extension tien ich chromium cef bat tat");
    let ext_row = gtk::Box::new(gtk::Orientation::Vertical, 8);
    ext_row.style_context().add_class("sbset-row");
    let (ext_col, ext_title) = text_col(
        "Thư mục extension",
        "Mỗi dòng một đường dẫn .crx hoặc thư mục extension đã giải nén.",
    );
    ext_row.pack_start(&ext_col, false, false, 0);
    let ext_scroll = gtk::ScrolledWindow::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
    ext_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    ext_scroll.set_min_content_height(86);
    ext_scroll.set_hexpand(true);
    ext_scroll.style_context().add_class("list-frame");
    let ext_view = gtk::TextView::new();
    ext_view.set_wrap_mode(gtk::WrapMode::WordChar);
    ext_view.set_monospace(true);
    ext_view.set_top_margin(6);
    ext_view.set_bottom_margin(6);
    ext_view.set_left_margin(8);
    ext_view.set_right_margin(8);
    ext_view.style_context().add_class("sbset-ext");
    if let Some(buf) = ext_view.buffer() {
        buf.set_text(&original.extension_dirs.join("\n"));
    }
    ext_title.set_mnemonic_widget(Some(&ext_view));
    a11y(
        &ext_view,
        "Thư mục extension",
        "Mỗi dòng một đường dẫn .crx hoặc thư mục extension đã giải nén",
    );
    ext_scroll.add(&ext_view);
    ext_row.pack_start(&ext_scroll, false, false, 0);
    ext_row.pack_start(
        &muted(
            "Ví dụ: /home/ban/extensions/ublock-origin (thư mục đã giải nén) hoặc /home/ban/extensions/ublock.crx.",
        ),
        false,
        false,
        0,
    );
    let report_box = gtk::Box::new(gtk::Orientation::Vertical, 3);
    report_box.style_context().add_class("list-frame");
    report_box.style_context().add_class("sbset-report");
    a11y(
        &report_box,
        "Báo cáo kiểm tra extension",
        "Kết quả kiểm tra trực tiếp các thư mục extension đã nhập: hợp lệ, bị loại và cảnh báo quyền",
    );
    ext_row.pack_start(&report_box, false, false, 0);
    render_extension_report(&report_box, &ext_view, &ext_switch);
    if let Some(buf) = ext_view.buffer() {
        let report_box = report_box.clone();
        let ext_view = ext_view.clone();
        let ext_switch = ext_switch.clone();
        buf.connect_changed(move |_| {
            render_extension_report(&report_box, &ext_view, &ext_switch);
        });
    }
    {
        let report_box = report_box.clone();
        let ext_view = ext_view.clone();
        ext_switch.connect_active_notify(move |switch| {
            render_extension_report(&report_box, &ext_view, switch);
        });
    }
    g.add(
        ext_row,
        "Thư mục extension đường dẫn crx giải nén báo cáo kiểm tra hợp lệ bị loại quyền",
        "extension dir path crx ublock thu muc report kiem tra manifest permission",
    );
    groups.push(g);

    // 15. Đặt lại cài đặt
    let mut g = Group::new(
        nav_titles[14],
        "Khôi phục cài đặt giao diện và nhân về mặc định. Dấu trang, lịch sử và mật khẩu được giữ nguyên.",
    );
    let (row, hay, btn) = action_row(
        "Đặt lại cài đặt về mặc định ban đầu",
        "Đặt lại giao diện, màu chủ đề, ảnh nền, lối tắt, công cụ tìm kiếm, tab ngủ, extension và các tuỳ chọn ui.*. Có xác nhận, hiệu lực ngay.",
        "Đặt lại cài đặt",
        true,
    );
    {
        let weak = weak.clone();
        let dialog = dialog.clone();
        btn.connect_clicked(move |_| {
            let parent: gtk::Window = dialog.clone().upcast();
            if !confirm(
                &parent,
                "Đặt lại cài đặt?",
                "Mọi cài đặt giao diện và nhân sẽ về mặc định, ảnh nền trang chủ bị bỏ. \
                 Dấu trang, lịch sử và mật khẩu không bị xoá.",
                "Đặt lại",
            ) {
                return;
            }
            let old_bg = with_storage(&weak, |storage| {
                let bg = UiPrefs::load(storage).home_background;
                UiPrefs::reset(storage);
                apply_visual_prefs(storage);
                bg
            })
            .flatten();
            remove_home_background(old_bg.as_deref());
            dialog.response(gtk::ResponseType::Cancel);
            send(&weak, Action::ApplySettings(Settings::default()));
            send(&weak, Action::RefreshChromePrefs);
        });
    }
    g.add(
        row,
        &hay,
        "dat lai cai dat reset mac dinh khoi phuc restore defaults",
    );
    groups.push(g);

    // 16. Giới thiệu
    let mut g = Group::new(nav_titles[15], "Thông tin phiên bản Trivane.");
    let (row, hay) = setting_row(
        "Trivane",
        &format!(
            "Phiên bản {}. Trình duyệt lai nhiều nhân: Servo cho trang nhẹ, WebKitGTK cho trang thường, Chromium (CEF) cho trang cần tương thích cao.",
            env!("CARGO_PKG_VERSION")
        ),
        &gtk::Label::new(Some(env!("CARGO_PKG_VERSION"))),
    );
    g.add(
        row,
        &hay,
        "gioi thieu about phien ban version trivane shadowbrowser",
    );
    let (row, hay, btn) = action_row(
        "Chẩn đoán nhân và GPU",
        "Kiểm tra môi trường các nhân, hoặc mở shadow://gpu trong tab mới.",
        "Kiểm tra môi trường…",
        false,
    );
    {
        let close_and_send = close_and_send.clone();
        btn.connect_clicked(move |_| close_and_send(Action::ShowDoctor));
    }
    g.add(row, &hay, "chan doan doctor gpu nhan engine gioi thieu");
    groups.push(g);

    for group in &groups {
        content.pack_start(&group.card, false, false, 0);
    }

    // Empty state for search with no matches.
    let empty = gtk::Box::new(gtk::Orientation::Vertical, 6);
    empty.style_context().add_class("card");
    empty.style_context().add_class("sbset-empty");
    let empty_title = gtk::Label::new(Some("Không tìm thấy cài đặt"));
    empty_title.style_context().add_class("section-title");
    empty_title.set_halign(Align::Center);
    let empty_sub = muted("");
    empty_sub.set_halign(Align::Center);
    empty_sub.set_justify(gtk::Justification::Center);
    empty.pack_start(&empty_title, false, false, 0);
    empty.pack_start(&empty_sub, false, false, 0);
    content.pack_start(&empty, false, false, 0);

    let groups = Rc::new(groups);
    let navs = Rc::new(navs);

    // Search: live filter + clear button.
    {
        let groups = groups.clone();
        let navs = navs.clone();
        let empty = empty.clone();
        let empty_sub = empty_sub.clone();
        search.connect_changed(move |entry| {
            let query = entry.text();
            entry.set_secondary_icon_name(if query.is_empty() {
                None
            } else {
                Some("edit-clear-symbolic")
            });
            apply_filter(&groups, &navs, &empty, &empty_sub, &query);
        });
    }
    search.connect_icon_press(|entry, pos, _event| {
        if pos == gtk::EntryIconPosition::Secondary {
            entry.set_text("");
            entry.grab_focus();
        }
    });

    // Nav: mark active, clear any search (so the target is visible), scroll.
    for (i, btn) in navs.iter().enumerate() {
        let groups = groups.clone();
        let navs = navs.clone();
        let scroll = scroll.clone();
        let content = content.clone();
        let search = search.clone();
        btn.connect_clicked(move |_| {
            for (j, nav) in navs.iter().enumerate() {
                if j == i {
                    nav.style_context().add_class("sbset-active");
                } else {
                    nav.style_context().remove_class("sbset-active");
                }
            }
            if !search.text().is_empty() {
                search.set_text("");
            }
            let card = groups[i].card.clone();
            let scroll = scroll.clone();
            let content = content.clone();
            gtk::glib::idle_add_local_once(move || {
                scroll_to_group(&scroll, &content, &card);
            });
        });
    }

    // Ctrl+F focuses search, like Chrome settings.
    {
        let search = search.clone();
        dialog.connect_key_press_event(move |_dialog, event| {
            let ctrl = event.state().contains(gtk::gdk::ModifierType::CONTROL_MASK);
            let name = event
                .keyval()
                .name()
                .map(|n| n.to_ascii_lowercase())
                .unwrap_or_default();
            if ctrl && name == "f" {
                search.grab_focus();
                search.select_region(0, -1);
                return gtk::glib::Propagation::Stop;
            }
            gtk::glib::Propagation::Proceed
        });
    }

    body.show_all();
    empty.set_visible(false);
    search.grab_focus();

    let response = dialog.run();
    dialog.close();
    if let Some(screen) = &screen {
        gtk::StyleContext::remove_provider_for_screen(screen, &provider);
    }
    if response != gtk::ResponseType::Accept {
        return;
    }

    let mut new_settings = original.clone();
    new_settings.theme = theme_combo
        .active_id()
        .as_deref()
        .and_then(ThemePreference::parse)
        .unwrap_or(original.theme);
    new_settings.icon_theme = icon_combo
        .active_id()
        .as_deref()
        .and_then(IconTheme::parse)
        .unwrap_or(original.icon_theme);
    new_settings.default_engine =
        EnginePreference::parse(engine_combo.active_id().as_deref().unwrap_or("auto"))
            .unwrap_or_default();
    new_settings.tab_sleep_secs = sleep_spin.value().round() as i64;
    new_settings.max_awake_background = bg_spin.value().round().max(0.0) as usize;
    new_settings.load_timeout_secs = timeout_spin.value().round().max(1.0) as u64;
    new_settings.cef_renderer_limit = renderer_spin.value().round().max(1.0) as usize;
    new_settings.extensions_enabled = ext_switch.is_active();
    new_settings.extension_dirs = ext_view
        .buffer()
        .and_then(|buf| buf.text(&buf.start_iter(), &buf.end_iter(), false))
        .map(|text| parse_extension_dirs(&text))
        .unwrap_or_default();
    new_settings.chrome_profile = profile_entry.text().trim().to_string();
    new_settings.download_connections =
        download_conn_spin.value().round().clamp(1.0, 16.0) as usize;
    new_settings.download_max_connections = download_max_spin
        .value()
        .round()
        .clamp(new_settings.download_connections as f64, 16.0)
        as usize;
    new_settings.doh_cloudflare = doh_switch.is_active();
    new_settings.scroll_speed_percent = scroll_spin.value().round().clamp(50.0, 300.0) as u32;
    let _ = pango::WrapMode::WordChar;
    // UI preferences (ui.* KV): merge staged controls over the stored
    // prefs so immediate rows (background) are never clobbered.
    let saved = with_storage(weak, |storage| {
        let mut prefs = UiPrefs::load(storage);
        prefs.accent = accent_combo
            .active_id()
            .map(|id| id.to_string())
            .unwrap_or(prefs.accent);
        prefs.show_bookmark_bar = bar_switch.is_active();
        prefs.show_shortcuts = shortcuts_switch.is_active();
        prefs.shortcuts_source = shortcuts_source_combo
            .active_id()
            .map(|id| id.to_string())
            .unwrap_or(prefs.shortcuts_source);
        prefs.search_engine = search_combo
            .active_id()
            .map(|id| id.to_string())
            .unwrap_or(prefs.search_engine);
        prefs.startup = startup_combo
            .active_id()
            .map(|id| id.to_string())
            .unwrap_or(prefs.startup);
        prefs.startup_page = startup_page_entry.text().trim().to_string();
        prefs.language = language_combo
            .active_id()
            .map(|id| id.to_string())
            .unwrap_or(prefs.language);
        prefs.download_dir = download_dir_entry.text().trim().to_string();
        prefs.download_ask = download_ask_switch.is_active();
        prefs.download_show_done = download_done_switch.is_active();
        prefs.memory_saver = memory_combo
            .active_id()
            .map(|id| id.to_string())
            .unwrap_or(prefs.memory_saver);
        prefs.font_size = font_combo
            .active_id()
            .map(|id| id.to_string())
            .unwrap_or(prefs.font_size);
        prefs.reduced_motion = motion_switch.is_active();
        prefs.frame_pacing = pacing_combo
            .active_id()
            .map(|v| v.to_string())
            .unwrap_or(prefs.frame_pacing);
        prefs.hardware_acceleration = gpu_switch.is_active();
        prefs.block_third_party_cookies = cookies_switch.is_active();
        prefs.offer_save_password = offer_pw_switch.is_active();
        let result = prefs.save(storage);
        if result.is_ok() {
            apply_visual_prefs(storage);
        }
        result
    });
    if let Some(Err(e)) = saved {
        eprintln!("shadowbrowser: {e}");
    }
    send(weak, Action::ApplySettings(new_settings));
    send(weak, Action::RefreshChromePrefs);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spin_ceilings_match_core_caps() {
        let [(sleep_min, sleep_max), (bg_min, bg_max), (renderer_min, renderer_max)] =
            ceiling_ranges();
        assert_eq!((sleep_min, sleep_max), (15.0, 300.0));
        assert_eq!((bg_min, bg_max), (0.0, 4.0));
        assert_eq!((renderer_min, renderer_max), (1.0, 2.0));
        // Defaults must be reachable inside the offered ranges.
        let d = Settings::default();
        assert!((sleep_min..=sleep_max).contains(&(d.tab_sleep_secs as f64)));
        assert!((bg_min..=bg_max).contains(&(d.max_awake_background as f64)));
        assert!((renderer_min..=renderer_max).contains(&(d.cef_renderer_limit as f64)));
    }

    #[test]
    fn search_matches_without_diacritics() {
        let hay = normalize("Hiệu năng & tab Tab nền tự ngủ sau Trần cứng 300 giây");
        assert!(matches("tab ngu", &hay));
        assert!(matches("HIỆU NĂNG", &hay));
        assert!(matches("300", &hay));
        assert!(!matches("extension", &hay));
        assert!(matches("", &hay));
        assert!(matches("  tab   nen  ", &hay));
    }

    #[test]
    fn normalize_strips_vietnamese_marks() {
        assert_eq!(normalize("Đường dẫn extension"), "duong dan extension");
        assert_eq!(normalize("Hồ sơ Chrome mặc định"), "ho so chrome mac dinh");
    }

    #[test]
    fn theme_options_cover_system_light_dark_and_roundtrip() {
        let options = theme_options();
        let ids: Vec<&str> = options.iter().map(|(id, _)| *id).collect();
        assert_eq!(ids, ["system", "light", "dark"]);
        for (id, label) in &options {
            assert!(ThemePreference::parse(id).is_some(), "{id}");
            assert!(!label.is_empty());
        }
        // The shipped default must be selectable in the combo.
        assert!(ids.contains(&Settings::default().theme.as_str()));
    }

    #[test]
    fn icon_theme_options_cover_abc_and_roundtrip() {
        let options = icon_theme_options();
        let ids: Vec<&str> = options.iter().map(|(id, _)| *id).collect();
        assert_eq!(ids, ["chrome", "outline", "glass"]);
        for (id, label) in &options {
            assert!(IconTheme::parse(id).is_some(), "{id}");
            assert!(!label.is_empty());
        }
        assert!(ids.contains(&Settings::default().icon_theme.as_str()));
        assert_eq!(Settings::default().icon_theme, IconTheme::Outline);
    }

    #[test]
    fn host_input_normalizes_bare_host_and_pasted_url() {
        assert_eq!(
            normalize_host_input("  Example.COM. ").as_deref(),
            Some("example.com")
        );
        assert_eq!(
            normalize_host_input("sub.example.com:8080/trang?x=1").as_deref(),
            Some("sub.example.com")
        );
        assert_eq!(
            normalize_host_input("https://user@WWW.Example.com./a/b").as_deref(),
            Some("www.example.com")
        );
        assert_eq!(normalize_host_input("[::1]:3000").as_deref(), Some("::1"));
        assert_eq!(normalize_host_input(""), None);
        assert_eq!(normalize_host_input("   "), None);
        assert_eq!(normalize_host_input("không phải host"), None);
        assert_eq!(host_rule_key("example.com"), "host_engine_rule:example.com");
    }

    #[test]
    fn parse_host_rules_filters_tombstones_and_garbage() {
        let row = |host: &str, value: &str| (host_rule_key(host), value.to_string());
        let rules = parse_host_rules(vec![
            row("a.example", "webkit"),
            // Legacy tombstone: older builds cleared a rule by writing "".
            row("old.example", ""),
            row("blank.example", "   "),
            row("junk.example", "gecko"),
            row("", "servo"),
            (
                "HOST_ENGINE_RULE:b.example".to_string(),
                "servo".to_string(),
            ),
            ("other_setting".to_string(), "chromium".to_string()),
            row("c.example", "chromium"),
        ]);
        assert_eq!(
            rules,
            [
                ("a.example".to_string(), EngineKind::WebKit),
                ("c.example".to_string(), EngineKind::Chromium),
            ]
        );
    }

    #[test]
    fn parse_host_rules_cap_applies_after_filtering_tombstones() {
        let mut rows: Vec<(String, String)> = (0..MAX_LISTED_HOST_RULES + 5)
            .map(|i| (host_rule_key(&format!("dead{i}.example")), String::new()))
            .collect();
        rows.extend(
            (0..MAX_LISTED_HOST_RULES + 5)
                .map(|i| (host_rule_key(&format!("h{i}.example")), "servo".to_string())),
        );
        let rules = parse_host_rules(rows);
        assert_eq!(rules.len(), MAX_LISTED_HOST_RULES);
        assert_eq!(rules[0].0, "h0.example");
    }

    #[test]
    fn extension_report_counts_and_warns() {
        // Empty editor: one muted hint, no counts.
        let lines = extension_report_lines(&[], false, 0);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].1, ReportTone::Muted);

        let ok = ExtensionDirCheck {
            input: "/ext/ok".to_string(),
            resolved: Some(std::path::PathBuf::from("/ext/ok")),
            name: Some("Blocker".to_string()),
            manifest_version: Some(3),
            broad_permissions: vec!["<all_urls>".to_string()],
            warnings: vec!["quyền rộng".to_string()],
            ..ExtensionDirCheck::default()
        };
        let bad = ExtensionDirCheck {
            input: "/ext/bad".to_string(),
            errors: vec!["thiếu manifest.json".to_string()],
            ..ExtensionDirCheck::default()
        };
        let lines = extension_report_lines(&[ok, bad], true, 2);
        assert!(
            lines[0].0.contains("1 hợp lệ · 1 bị loại"),
            "{}",
            lines[0].0
        );
        assert_eq!(lines[0].1, ReportTone::Warn);
        assert!(lines
            .iter()
            .any(|(l, t)| l.starts_with("✓") && *t == ReportTone::Ok));
        assert!(lines
            .iter()
            .any(|(l, t)| l.starts_with("✗") && *t == ReportTone::Bad));
        assert!(lines
            .iter()
            .any(|(l, t)| l.starts_with("⚠ /ext/ok") && *t == ReportTone::Warn));

        // Over-cap editor: header notes the uninspected tail.
        let lines = extension_report_lines(&[], true, MAX_EXTENSION_DIRS + 3);
        assert!(
            lines.iter().any(|(l, _)| l.contains("3 mục thừa")),
            "{lines:?}"
        );
        // Disabled switch is called out in the header.
        let lines = extension_report_lines(&[], false, 1);
        assert!(lines[0].0.contains("đang tắt"), "{}", lines[0].0);
    }

    #[test]
    fn parse_extension_dirs_trims_and_drops_blanks() {
        assert_eq!(
            parse_extension_dirs("  /a/ext \n\n/b/ext\n   \n"),
            ["/a/ext", "/b/ext"]
        );
        assert!(parse_extension_dirs("").is_empty());
    }
}
