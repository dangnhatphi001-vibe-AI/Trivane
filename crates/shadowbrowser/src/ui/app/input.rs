//! Navigation commands and input forwarding from the tab viewports.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::mem::ManuallyDrop;

use gtk::atk::prelude::*;
use gtk::prelude::*;
use gtk::{gdk, glib};

/// Accessible name for glyph-only buttons (▲/▼/✕): without it a screen
/// reader announces the glyph, not the action. Tooltip stays for mouse.
fn set_a11y_name(widget: &impl IsA<gtk::Widget>, name: &str) {
    if let Some(acc) = widget.accessible() {
        acc.set_name(name);
    }
}

use shadow_core::engine::{EngineKind, EnginePreference};
use shadow_core::scroll::{normalize as normalize_scroll, ScrollKind};
use shadow_core::shortcuts::{FocusContext, Modifiers, Shortcut, ShortcutAction, ShortcutRegistry};
use shadow_core::storage::HOST_ENGINE_RULE_SETTING_PREFIX;
use shadow_core::tab::{ClosedTab, SessionSnapshot, TabId, TabManager};
use shadow_core::url::host_of;

use webkit2gtk::WebViewExt;

use super::{with_app, Action, App, TabMode};
use crate::ui::servo_worker::ServoCmd;
use crate::ui::truncate_chars;
use crate::ui::viewport::KeyInput;

/// WebDriver key value for a named non-printable key.
fn servo_special_key(name: &str) -> Option<&'static str> {
    Some(match name {
        "Enter" => "\u{E007}",
        "Backspace" => "\u{E003}",
        "Tab" => "\u{E004}",
        "Escape" => "\u{E00C}",
        "Space" => " ",
        "PageUp" => "\u{E00E}",
        "PageDown" => "\u{E00F}",
        "End" => "\u{E010}",
        "Home" => "\u{E011}",
        "ArrowLeft" => "\u{E012}",
        "ArrowUp" => "\u{E013}",
        "ArrowRight" => "\u{E014}",
        "ArrowDown" => "\u{E015}",
        "Delete" => "\u{E017}",
        _ => return None,
    })
}

/// CEF helper key names accepted by `KeyCodeForName`.
fn cef_key_supported(key: &str) -> bool {
    matches!(
        key,
        "Enter"
            | "Backspace"
            | "Tab"
            | "Escape"
            | "Space"
            | "PageUp"
            | "PageDown"
            | "End"
            | "Home"
            | "ArrowLeft"
            | "ArrowUp"
            | "ArrowRight"
            | "ArrowDown"
            | "Delete"
    ) || (key.len() == 1
        && key
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric()))
}

/// CEF keyboard modifier bitmask (shift=2, control=4, alt=8).
fn cef_modifiers(ctrl: bool, alt: bool, shift: bool) -> u32 {
    (if shift { 2 } else { 0 }) | (if ctrl { 4 } else { 0 }) | (if alt { 8 } else { 0 })
}

/// Tab after/before `active` in strip order, wrapping around
/// (Ctrl+Tab / Ctrl+Shift+Tab). `None` only when there are no tabs; an
/// `active` id missing from the strip restarts from the first/last tab.
fn cycle_tab_id(ids: &[TabId], active: TabId, forward: bool) -> Option<TabId> {
    if ids.is_empty() {
        return None;
    }
    let Some(pos) = ids.iter().position(|id| *id == active) else {
        return Some(if forward { ids[0] } else { ids[ids.len() - 1] });
    };
    let next = if forward {
        (pos + 1) % ids.len()
    } else {
        (pos + ids.len() - 1) % ids.len()
    };
    Some(ids[next])
}

/// Tab for Ctrl+1..=Ctrl+9: 1..=8 select that position, 9 selects the
/// *last* tab (Chrome semantics). Out-of-range positions are `None`
/// (the caller still treats the key as handled, like Chrome).
fn select_tab_id(ids: &[TabId], n: u8) -> Option<TabId> {
    match n {
        1..=8 => ids.get((n - 1) as usize).copied(),
        9 => ids.last().copied(),
        _ => None,
    }
}

/// Pop the newest entry off the core closed-tab stack (LIFO), dropping
/// entries whose URL is not safe to reopen and trying the next one —
/// the same contract as `TabManager::reopen_closed_tab`. That method
/// also inserts the restored `TabState`, but building its `TabUi` is
/// private to `tabs.rs`; `open_new_tab` is the public path that creates
/// state + UI + engine together, so the entry is consumed here through
/// the stack's public API (clear + re-push the survivors, order and
/// metadata preserved) and reopened through `open_new_tab` instead.
/// Re-pushing also drops any older unsafe entry, which could never be
/// reopened anyway.
fn take_newest_closed_tab(tabs: &mut TabManager) -> Option<ClosedTab> {
    loop {
        let entry = tabs.peek_closed_tab()?.clone();
        let survivors: Vec<ClosedTab> = tabs.closed_tabs()[..tabs.closed_tab_count() - 1].to_vec();
        tabs.clear_closed_tabs();
        for survivor in survivors {
            tabs.push_closed_tab(survivor);
        }
        if SessionSnapshot::is_restorable_url(&entry.url) {
            return Some(entry);
        }
    }
}

/// What has keyboard focus, as far as the capture-phase dispatch in
/// `palette_ui.rs` cares. Derived in `App::dispatch_global_shortcut`
/// from the address entry / the window's focus widget.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CaptureFocus {
    /// The omnibox entry: its own handler owns Escape (dismiss +
    /// restore the current URL) and Alt/Ctrl+Enter (open in new tab).
    AddressBar,
    /// Another text entry in the main window (home search, …):
    /// browser chords still fire like Chrome, but Escape belongs to
    /// the entry/popover, not to StopLoading.
    TextEntry,
    /// Page viewport (Servo/CEF/WebKit), tab strip, toolbar, internal
    /// page — everything else.
    Other,
}

/// Browser action the capture-phase window controller should claim for
/// this key press, if any. This is the single lookup behind the one
/// dispatch that now serves every focus and every engine (UX audit
/// P0): before it, Ctrl+J / Ctrl+Alt+S/V died while a Servo/CEF page
/// had focus (window bubble handler unreachable), F11 was bound but
/// unimplemented in `viewport_shortcut`, and Ctrl+D / Esc / Alt+Home
/// died while chrome/omnibox had focus (registry only consulted by
/// the page handlers).
///
/// `None` = do not claim; the key propagates untouched to the focused
/// widget/page. That covers plain typing, text-editing chords
/// (Ctrl+A/C/V/X/Z, Ctrl+Left, … — never intercepted, even if a future
/// remap binds them), the omnibox-owned Escape/Alt+Enter, and Ctrl+K
/// (absent from the registry on purpose: the palette chords are
/// claimed by name in `palette_ui.rs` because plain vs. command mode
/// is a property of the chord, not of `ShortcutAction::CommandPalette`).
fn capture_shortcut_action(
    focus: CaptureFocus,
    name: &str,
    modifiers: Modifiers,
) -> Option<ShortcutAction> {
    let shortcut = Shortcut::from_gdk_name(name, modifiers)?;
    if shortcut.is_text_editing() {
        return None;
    }
    let context = match focus {
        CaptureFocus::AddressBar => FocusContext::AddressBar,
        // Global bindings only: a text entry must not inherit the
        // address-bar-scoped Escape/Alt+Enter meanings.
        CaptureFocus::TextEntry => FocusContext::Chrome,
        CaptureFocus::Other => FocusContext::Page,
    };
    static REGISTRY: std::sync::OnceLock<ShortcutRegistry> = std::sync::OnceLock::new();
    let action = REGISTRY
        .get_or_init(ShortcutRegistry::chrome_defaults)
        .lookup(context, shortcut)?;
    match action {
        // Omnibox-owned: claiming these here would break suggestion
        // dismissal / Alt+Enter-opens-new-tab in `on_omnibox_key`.
        ShortcutAction::AddressRestore | ShortcutAction::AddressOpenNewTab => None,
        // Escape in a text entry closes/clears locally; only page and
        // chrome focus turn it into StopLoading.
        ShortcutAction::StopLoading if focus == CaptureFocus::TextEntry => None,
        _ => Some(action),
    }
}

// ------------------------------------------------------------ find & zoom

/// Chrome's zoom ladder; Ctrl++ / Ctrl+- walk it, Ctrl+0 returns to 1.0.
const ZOOM_STEPS: &[f64] = &[
    0.25, 0.33, 0.5, 0.67, 0.75, 0.8, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0, 4.0, 5.0,
];

/// Next ladder step strictly above (`dir > 0`) or below (`dir < 0`)
/// `current`, clamped at both ends. A non-ladder current value (e.g. set
/// by the page) snaps to the nearest step in the requested direction.
fn zoom_step(current: f64, dir: i32) -> f64 {
    if dir > 0 {
        ZOOM_STEPS
            .iter()
            .copied()
            .find(|s| *s > current + 0.001)
            .unwrap_or(*ZOOM_STEPS.last().unwrap())
    } else if dir < 0 {
        ZOOM_STEPS
            .iter()
            .rev()
            .copied()
            .find(|s| *s < current - 0.001)
            .unwrap_or(ZOOM_STEPS[0])
    } else {
        1.0
    }
}

fn zoom_percent(level: f64) -> i64 {
    (level * 100.0).round() as i64
}

/// The minimal find bar: a small non-modal utility window owned here
/// (not in `App`, whose layout lives in `mod.rs`). One instance is
/// reused for every tab; `tab_id` says which tab it currently searches.
struct FindBar {
    window: gtk::Window,
    entry: gtk::Entry,
    status: gtk::Label,
    tab_id: TabId,
}

thread_local! {
    /// `ManuallyDrop`: the bar lives for the whole process; dropping GTK
    /// widgets from a thread-local destructor after the main loop has
    /// torn down is not safe.
    static FIND_BAR: RefCell<Option<ManuallyDrop<FindBar>>> = const { RefCell::new(None) };
    /// Last query per tab, so Ctrl+G / reopening the bar can continue.
    static FIND_QUERY: RefCell<HashMap<TabId, String>> = RefCell::new(HashMap::new());
    /// Zoom per tab. WebKit keeps its own level on the WebView, but a
    /// fallback creates a fresh WebView and CEF's CSS zoom dies on
    /// navigation, so the level is remembered here and re-applied by
    /// `webkit_engine::start_webkit` / the CEF load-end handler.
    /// Entries for closed tabs are left behind (one f64 per tab ever
    /// zoomed; tab ids are not reused within a session).
    static ZOOM_LEVELS: RefCell<HashMap<TabId, f64>> = RefCell::new(HashMap::new());
    /// Suppresses the entry `changed` search while the bar is being
    /// prefilled programmatically on open.
    static FIND_SUPPRESS: Cell<bool> = const { Cell::new(false) };
}

/// Remembered zoom for `tab_id` (1.0 when never zoomed).
pub(super) fn stored_zoom_level(tab_id: TabId) -> f64 {
    ZOOM_LEVELS.with(|z| z.borrow().get(&tab_id).copied().unwrap_or(1.0))
}

fn store_zoom_level(tab_id: TabId, level: f64) {
    ZOOM_LEVELS.with(|z| {
        z.borrow_mut().insert(tab_id, level);
    });
}

fn stored_find_query(tab_id: TabId) -> Option<String> {
    FIND_QUERY.with(|q| q.borrow().get(&tab_id).cloned())
}

fn find_bar_tab() -> Option<TabId> {
    FIND_BAR.with(|b| b.borrow().as_ref().map(|bar| bar.tab_id))
}

// ------------------------------------------------- engine fallback offer

/// Per-host engine rule keys are
/// `HOST_ENGINE_RULE_SETTING_PREFIX` + `<host>` -> `servo` | `webkit` |
/// `chromium` (`EngineKind::as_str`), stored through the generic
/// settings KV, so no schema change is needed. The prefix constant
/// lives in shadow-core: this module is the writer (fallback offer),
/// the settings dialog enumerates the same prefix with
/// `Storage::list_settings_prefix` and deletes with
/// `Storage::delete_setting`, and neither side duplicates the literal.
/// The reader for navigation planning lives in
/// `App::host_engine_rule` below; `tabs::navigate_tab` is the
/// connection point that must consult it (when the tab preference is
/// `Auto`) for the rule to steer *future* tabs/sessions — until then
/// accepting the offer also pins the current tab's preference, which
/// `navigate_tab` already honours.
pub(super) fn host_engine_rule_key(host: &str) -> String {
    format!(
        "{HOST_ENGINE_RULE_SETTING_PREFIX}{}",
        host.trim().trim_end_matches('.').to_ascii_lowercase()
    )
}

/// Toast text for one fallback step: which host, which engine failed,
/// why (truncated), and what happens next. Pure so it is unit-testable
/// without GTK.
fn fallback_toast_text(
    host: Option<&str>,
    failed: EngineKind,
    reason: &str,
    next: Option<EngineKind>,
    rule_already_set: bool,
) -> String {
    let where_ = host.map(|h| format!("{h}: ")).unwrap_or_default();
    let reason = truncate_chars(reason.trim(), 110);
    let reason = if reason.is_empty() {
        "không rõ lý do".to_string()
    } else {
        reason
    };
    match next {
        Some(next) if rule_already_set => format!(
            "{where_}{} lỗi ({reason}) — chuyển sang {} (đã có rule ưu tiên nhân này cho host)",
            failed.short_name(),
            next.short_name()
        ),
        Some(next) => format!(
            "{where_}{} lỗi ({reason}) — tự chuyển sang {}",
            failed.short_name(),
            next.short_name()
        ),
        None => format!(
            "{where_}{} lỗi ({reason}) — hết nhân dự phòng, không mở được trang",
            failed.short_name()
        ),
    }
}

/// The fallback action bar: a small non-modal utility window owned
/// here (like `FindBar`), because the shared toast in `mod.rs` is a
/// pass-through `Label` with no button API. One instance is reused;
/// `offer` is the `(tab, host, engine)` the "luôn ưu tiên" button
/// would save, and `seq` identifies the offer so the auto-hide timer
/// of a superseded offer cannot hide a newer one.
struct FallbackBar {
    window: gtk::Window,
    label: gtk::Label,
    btn_always: gtk::Button,
    offer: Option<(TabId, String, EngineKind)>,
    seq: u64,
}

thread_local! {
    /// `ManuallyDrop` for the same reason as `FIND_BAR`: GTK widgets
    /// must not be dropped from a thread-local destructor.
    static FALLBACK_BAR: RefCell<Option<ManuallyDrop<FallbackBar>>> =
        const { RefCell::new(None) };
    static FALLBACK_SEQ: Cell<u64> = const { Cell::new(0) };
}

/// How long the fallback action bar stays up waiting for a click.
const FALLBACK_BAR_SECS: u64 = 15;

impl App {
    /// Persisted per-host engine rule, if the user accepted one for
    /// `host`. A legacy empty-string tombstone (written by builds
    /// without `delete_setting`) parses to `None`, i.e. no rule.
    /// Connection point: `tabs::navigate_tab` should use this
    /// as the preference when the tab preference is `Auto`.
    pub(super) fn host_engine_rule(&self, host: &str) -> Option<EngineKind> {
        self.storage
            .get_setting(&host_engine_rule_key(host))
            .ok()
            .flatten()
            .and_then(|v| EngineKind::parse(&v))
    }

    /// Announce one engine fallback step: a toast naming the host,
    /// the failed engine, the reason and the engine taking over
    /// (`next == None` = chain exhausted), plus — for the active tab,
    /// when a host is known and no identical rule exists yet — the
    /// action bar with a "Luôn ưu tiên <engine> cho <host>" button.
    /// Callers in `servo_cef` invoke this *after*
    /// `handle_engine_failure`, so this toast replaces the shorter
    /// one `tabs::advance_fallback` already showed.
    pub(super) fn toast_engine_fallback(
        &mut self,
        tab_id: TabId,
        failed: EngineKind,
        reason: &str,
        next: Option<EngineKind>,
    ) {
        let host = self
            .tab_uis
            .get(&tab_id)
            .and_then(|t| host_of(&t.url).or_else(|| host_of(&t.loaded_url)));
        let rule_already_set = match (host.as_deref(), next) {
            (Some(h), Some(engine)) => self.host_engine_rule(h) == Some(engine),
            _ => false,
        };
        self.toast(fallback_toast_text(
            host.as_deref(),
            failed,
            reason,
            next,
            rule_already_set,
        ));
        let offer = match (host, next) {
            (Some(host), Some(engine))
                if !rule_already_set
                    && self.tabs.active_id() == Some(tab_id)
                    // Extensions force Chromium in `plan_url`; a rule
                    // preferring another engine could never apply.
                    && !(self.settings.extensions_enabled
                        && engine != EngineKind::Chromium) =>
            {
                Some((tab_id, host, engine))
            }
            _ => None,
        };
        match offer {
            Some(offer) => self.show_fallback_bar(offer, failed, reason),
            // No offer (background tab, no host, rule exists, chain
            // exhausted): a bar left over from an earlier fallback of
            // this same tab would now point at a stale engine.
            None => self.hide_fallback_bar_for(tab_id),
        }
    }

    /// Deferred variant for synchronous start failures
    /// (`start_servo`/`start_cef` returning `Err`): at that point
    /// `advance_fallback` has not started the next candidate yet and
    /// will toast over anything shown immediately, so re-check on the
    /// next idle tick that the tab really landed on `expected_next`
    /// (or on the failure page when it is `None`) before announcing.
    /// If the next engine already failed again in the meantime, that
    /// failure's own announcement wins and this one stays silent.
    pub(super) fn toast_engine_fallback_deferred(
        &mut self,
        tab_id: TabId,
        failed: EngineKind,
        reason: String,
        expected_next: Option<EngineKind>,
    ) {
        let weak = self.me.clone();
        glib::idle_add_local_once(move || {
            with_app(&weak, |app| {
                let landed = app
                    .tab_uis
                    .get(&tab_id)
                    .is_some_and(|t| match expected_next {
                        Some(engine) => {
                            t.active_engine == Some(engine)
                                && matches!(
                                    t.mode,
                                    TabMode::Loading
                                        | TabMode::WebKit
                                        | TabMode::Servo
                                        | TabMode::Cef
                                )
                        }
                        None => t.mode == TabMode::Failed,
                    });
                if landed {
                    app.toast_engine_fallback(tab_id, failed, &reason, expected_next);
                }
            });
        });
    }

    fn show_fallback_bar(
        &mut self,
        offer: (TabId, String, EngineKind),
        failed: EngineKind,
        reason: &str,
    ) {
        let exists = FALLBACK_BAR.with(|b| b.borrow().is_some());
        if !exists {
            let bar = self.build_fallback_bar();
            FALLBACK_BAR.with(|b| *b.borrow_mut() = Some(ManuallyDrop::new(bar)));
        }
        let seq = FALLBACK_SEQ.with(|s| {
            let next = s.get().wrapping_add(1);
            s.set(next);
            next
        });
        let (tab_id, host, engine) = &offer;
        let _ = tab_id;
        FALLBACK_BAR.with(|b| {
            if let Some(bar) = b.borrow_mut().as_mut() {
                bar.offer = Some(offer.clone());
                bar.seq = seq;
                bar.label.set_text(&format!(
                    "{} lỗi ({}). Đang mở {host} bằng {}.",
                    failed.short_name(),
                    truncate_chars(reason.trim(), 90),
                    engine.short_name()
                ));
                bar.btn_always
                    .set_label(&format!("Luôn ưu tiên {} cho {host}", engine.short_name()));
                if let Some(parent) = &self.window {
                    bar.window.set_transient_for(Some(parent));
                }
                // Deliberately no `present()`/focus grab: the user may
                // already be typing in the page that just fell back.
                bar.window.show_all();
            }
        });
        let weak = self.me.clone();
        glib::timeout_add_seconds_local_once(FALLBACK_BAR_SECS as u32, move || {
            let current =
                FALLBACK_BAR.with(|b| b.borrow().as_ref().is_some_and(|bar| bar.seq == seq));
            if current {
                with_app(&weak, |app| app.hide_fallback_bar());
            }
        });
    }

    fn build_fallback_bar(&mut self) -> FallbackBar {
        let window = gtk::Window::new(gtk::WindowType::Toplevel);
        window.set_title("Chuyển nhân dự phòng");
        window.set_resizable(false);
        window.set_type_hint(gdk::WindowTypeHint::Utility);
        window.set_skip_taskbar_hint(true);
        window.set_destroy_with_parent(true);
        if let Some(parent) = &self.window {
            window.set_transient_for(Some(parent));
        }
        window.connect_delete_event(|win, _| {
            win.hide();
            glib::Propagation::Stop
        });

        let label = gtk::Label::new(None);
        label.set_line_wrap(true);
        label.set_max_width_chars(80);
        let btn_always = gtk::Button::with_label("Luôn ưu tiên nhân này cho host");
        btn_always.set_tooltip_text(Some(
            "Nhớ lựa chọn này: lần sau trang này mở bằng nhân này trước (lỗi thì vẫn tự chuyển nhân dự phòng)",
        ));
        let btn_close = gtk::Button::with_label("✕");
        btn_close.set_tooltip_text(Some("Đóng, không nhớ lựa chọn này"));
        set_a11y_name(&btn_close, "Đóng, không nhớ lựa chọn này");

        let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        row.set_margin_start(8);
        row.set_margin_end(8);
        row.set_margin_top(8);
        row.set_margin_bottom(8);
        row.pack_start(&label, true, true, 0);
        row.pack_start(&btn_always, false, false, 0);
        row.pack_start(&btn_close, false, false, 0);
        window.add(&row);

        {
            let weak = self.me.clone();
            btn_always.connect_clicked(move |_| {
                with_app(&weak, |app| app.apply_fallback_host_rule());
            });
        }
        {
            let weak = self.me.clone();
            btn_close.connect_clicked(move |_| {
                with_app(&weak, |app| app.hide_fallback_bar());
            });
        }

        FallbackBar {
            window,
            label,
            btn_always,
            offer: None,
            seq: 0,
        }
    }

    fn hide_fallback_bar(&mut self) {
        FALLBACK_BAR.with(|b| {
            if let Some(bar) = b.borrow_mut().as_mut() {
                bar.offer = None;
                bar.window.hide();
            }
        });
    }

    fn hide_fallback_bar_for(&mut self, tab_id: TabId) {
        let stale = FALLBACK_BAR.with(|b| {
            b.borrow()
                .as_ref()
                .is_some_and(|bar| bar.offer.as_ref().is_some_and(|(id, _, _)| *id == tab_id))
        });
        if stale {
            self.hide_fallback_bar();
        }
    }

    /// "Luôn ưu tiên …" button: persist the rule in the settings KV
    /// and pin the current tab's preference to that engine (no reload
    /// — the tab is already rendering with it), so the rule takes
    /// effect immediately in this tab and is stored for the
    /// `navigate_tab` connection point to apply to future tabs.
    fn apply_fallback_host_rule(&mut self) {
        let offer = FALLBACK_BAR.with(|b| b.borrow_mut().as_mut().and_then(|bar| bar.offer.take()));
        let Some((tab_id, host, engine)) = offer else {
            self.hide_fallback_bar();
            return;
        };
        self.hide_fallback_bar();
        match self
            .storage
            .set_setting(&host_engine_rule_key(&host), engine.as_str())
        {
            Ok(()) => {
                if let Some(tab) = self.tab_uis.get_mut(&tab_id) {
                    tab.preference = EnginePreference::from_engine(Some(engine));
                }
                if self.tabs.active_id() == Some(tab_id) {
                    self.sync_chrome();
                }
                self.toast(format!(
                    "Đã lưu rule: {host} luôn ưu tiên {} (vẫn dự phòng nhân khác nếu lỗi)",
                    engine.short_name()
                ));
            }
            Err(e) => {
                self.toast(format!("Không lưu được rule cho {host}: {e}"));
            }
        }
    }
}

impl App {
    // ------------------------------------------------------------ navigation

    pub(super) fn go_back(&mut self) {
        let Some(id) = self.tabs.active_id() else {
            return;
        };
        // Engine-internal history first; when the current engine
        // view has none (fresh view after an engine switch, sleep
        // or restart), the shell history stack takes over so Back
        // keeps working across engines.
        let (mode, engine, servo_tx, cef_uid, engine_back) = {
            let Some(tab) = self.tab_uis.get(&id) else {
                return;
            };
            (
                tab.mode,
                tab.active_engine,
                tab.servo_tx.clone(),
                tab.cef_id,
                tab.engine_back || tab.servo_back,
            )
        };
        let mut handled = false;
        match mode {
            TabMode::WebKit if engine_back => {
                if let Some(view) = self.tab_uis.get(&id).and_then(|t| t.webview.clone()) {
                    view.go_back();
                    handled = true;
                }
            }
            TabMode::Servo => {
                if engine == Some(EngineKind::Servo) && engine_back {
                    if let Some(tx) = servo_tx {
                        handled = tx.send(ServoCmd::Back).is_ok();
                    }
                }
            }
            TabMode::Cef => {
                if engine == Some(EngineKind::Chromium) && self.cef_ready && engine_back {
                    if let (Some(uid), Some(cef)) = (cef_uid, &self.cef) {
                        handled = cef.back(uid).is_ok();
                    }
                }
            }
            _ => {}
        }
        if !handled {
            self.shell_history_go(id, false);
        }
    }

    pub(super) fn go_forward(&mut self) {
        let Some(id) = self.tabs.active_id() else {
            return;
        };
        let (mode, engine, servo_tx, cef_uid, engine_forward) = {
            let Some(tab) = self.tab_uis.get(&id) else {
                return;
            };
            (
                tab.mode,
                tab.active_engine,
                tab.servo_tx.clone(),
                tab.cef_id,
                tab.engine_forward || tab.servo_forward,
            )
        };
        let mut handled = false;
        match mode {
            TabMode::WebKit if engine_forward => {
                if let Some(view) = self.tab_uis.get(&id).and_then(|t| t.webview.clone()) {
                    view.go_forward();
                    handled = true;
                }
            }
            TabMode::Servo => {
                if engine == Some(EngineKind::Servo) && engine_forward {
                    if let Some(tx) = servo_tx {
                        handled = tx.send(ServoCmd::Forward).is_ok();
                    }
                }
            }
            TabMode::Cef => {
                if engine == Some(EngineKind::Chromium) && self.cef_ready && engine_forward {
                    if let (Some(uid), Some(cef)) = (cef_uid, &self.cef) {
                        handled = cef.forward(uid).is_ok();
                    }
                }
            }
            _ => {}
        }
        if !handled {
            self.shell_history_go(id, true);
        }
    }

    pub(super) fn reload_active(&mut self) {
        let Some(id) = self.tabs.active_id() else {
            return;
        };
        let Some((mode, engine, url, servo_tx, cef_uid)) = self.tab_uis.get(&id).map(|t| {
            (
                t.mode,
                t.active_engine,
                t.url.clone(),
                t.servo_tx.clone(),
                t.cef_id,
            )
        }) else {
            return;
        };
        let timeout = self.settings.load_timeout_secs;
        match mode {
            TabMode::Failed => self.retry_tab(id),
            TabMode::Internal => {
                if url != "about:blank" && shadow_core::url::is_internal_url(&url) {
                    self.refresh_home_pages();
                }
            }
            TabMode::Asleep => {
                self.wake_tab(id);
            }
            TabMode::Loading => {}
            TabMode::WebKit => {
                if let Some(view) = self.tab_uis.get(&id).and_then(|t| t.webview.clone()) {
                    view.reload();
                }
                if let Some(tab) = self.tab_uis.get_mut(&id) {
                    tab.loading = true;
                    tab.load_deadline = Some(
                        std::time::Instant::now() + std::time::Duration::from_secs(timeout + 4),
                    );
                }
                self.refresh_tab_chrome(id);
                self.sync_chrome();
            }
            TabMode::Servo => {
                if engine == Some(EngineKind::Servo) {
                    if let Some(tx) = servo_tx {
                        let _ = tx.send(ServoCmd::Reload);
                    }
                }
            }
            TabMode::Cef => {
                if engine == Some(EngineKind::Chromium) && self.cef_ready {
                    if let (Some(uid), Some(cef)) = (cef_uid, &self.cef) {
                        if cef.reload(uid).is_ok() {
                            if let Some(tab) = self.tab_uis.get_mut(&id) {
                                tab.loading = true;
                                tab.load_deadline = Some(
                                    std::time::Instant::now()
                                        + std::time::Duration::from_secs(timeout + 12),
                                );
                            }
                            self.refresh_tab_chrome(id);
                            self.sync_chrome();
                        }
                    }
                }
            }
        }
    }

    pub(super) fn stop_active(&mut self) {
        let Some(id) = self.tabs.active_id() else {
            return;
        };
        let Some((mode, engine, url, title, can_back, can_forward, servo_tx, cef_uid)) =
            self.tab_uis.get(&id).map(|t| {
                (
                    t.mode,
                    t.active_engine,
                    t.url.clone(),
                    t.title.clone(),
                    t.can_back,
                    t.can_forward,
                    t.servo_tx.clone(),
                    t.cef_id,
                )
            })
        else {
            return;
        };
        let _ = (can_back, can_forward);
        let clean_title = if title == "Đang tải…" {
            String::new()
        } else {
            title.clone()
        };
        match (mode, engine) {
            (TabMode::WebKit, _) | (TabMode::Loading, Some(EngineKind::WebKit)) => {
                let view = self.tab_uis.get(&id).and_then(|t| t.webview.clone());
                if let Some(view) = view {
                    view.stop_loading();
                }
                let seq = self.tab_uis.get(&id).map(|t| t.seq).unwrap_or(0);
                if mode == TabMode::Loading {
                    // Stopping the very first load ends it on the current URL.
                    self.on_engine_loaded(id, seq, EngineKind::WebKit, &url, &clean_title);
                } else {
                    if let Some(tab) = self.tab_uis.get_mut(&id) {
                        tab.loading = false;
                        tab.load_deadline = None;
                    }
                    self.refresh_tab_chrome(id);
                    self.sync_chrome();
                }
            }
            (TabMode::Loading, Some(EngineKind::Chromium))
            | (TabMode::Cef, Some(EngineKind::Chromium)) => {
                if self.cef_ready {
                    if let (Some(uid), Some(cef)) = (cef_uid, &self.cef) {
                        let _ = cef.stop(uid);
                    }
                }
                let seq = self.tab_uis.get(&id).map(|t| t.seq).unwrap_or(0);
                if mode == TabMode::Loading {
                    // Stopping the very first load should end the load, not
                    // leave the tab spinning until the watchdog fires.
                    self.on_engine_loaded(id, seq, EngineKind::Chromium, &url, &clean_title);
                } else {
                    if let Some(tab) = self.tab_uis.get_mut(&id) {
                        tab.loading = false;
                        tab.load_deadline = None;
                    }
                    self.refresh_tab_chrome(id);
                    self.sync_chrome();
                }
            }
            (TabMode::Loading, Some(EngineKind::Servo))
            | (TabMode::Servo, Some(EngineKind::Servo)) => {
                let _ = servo_tx;
                // Servo's WebDriver worker does not expose mid-load cancel;
                // the load completes or times out through the watchdog.
                self.toast("Servo chưa hỗ trợ dừng tải giữa chừng");
            }
            _ => {}
        }
    }

    // -------------------------------------------------------- content resize

    pub(super) fn on_content_resized(&mut self, width: u32, height: u32) {
        if width < 60 || height < 60 {
            return;
        }
        let (lw, lh) = self.last_content_size;
        if lw == width && lh == height {
            return;
        }
        if (width as i64 - lw as i64).abs() < 4 && (height as i64 - lh as i64).abs() < 4 {
            return;
        }
        self.last_content_size = (width, height);

        let mut servo_targets: Vec<std::sync::mpsc::Sender<ServoCmd>> = Vec::new();
        let mut cef_targets: Vec<u64> = Vec::new();
        for tab in self.tab_uis.values() {
            match (tab.active_engine, tab.mode) {
                (Some(EngineKind::Servo), TabMode::Loading | TabMode::Servo) => {
                    if let Some(tx) = &tab.servo_tx {
                        servo_targets.push(tx.clone());
                    }
                }
                (Some(EngineKind::Chromium), TabMode::Loading | TabMode::Cef) => {
                    if let Some(uid) = tab.cef_id {
                        cef_targets.push(uid);
                    }
                }
                _ => {}
            }
        }
        for tx in servo_targets {
            let _ = tx.send(ServoCmd::Resize { width, height });
        }
        if self.cef_ready {
            if let Some(cef) = &self.cef {
                for uid in cef_targets {
                    let _ = cef.resize(uid, width, height);
                }
            }
        } else {
            for p in &mut self.cef_pending {
                p.width = width;
                p.height = height;
            }
        }
    }

    // ----------------------------------------------------- viewport callbacks

    pub(crate) fn viewport_click(&mut self, tab_id: TabId, x: i32, y: i32, button: u8) {
        let Some((engine, servo_tx, cef_uid, area)) = self.tab_uis.get(&tab_id).map(|t| {
            (
                t.active_engine,
                t.servo_tx.clone(),
                t.cef_id,
                t.viewport.as_ref().map(|vp| vp.area.clone()),
            )
        }) else {
            return;
        };
        // A click inside the page must take keyboard focus away from the
        // address entry so following keystrokes reach the page (the
        // DrawingArea handler also grabs; doing it here too covers clicks
        // forwarded while the widget was still being mapped).
        if let Some(area) = area {
            area.grab_focus();
        }
        match engine {
            Some(EngineKind::Servo) => {
                if let Some(tx) = servo_tx {
                    let _ = tx.send(ServoCmd::Click { x, y, button });
                }
            }
            Some(EngineKind::Chromium) => {
                if self.cef_ready {
                    if let (Some(uid), Some(cef)) = (cef_uid, &self.cef) {
                        let _ = cef.focus(uid, true);
                        let _ = cef.mouse(uid, "click", x, y, button, 0);
                    }
                }
            }
            _ => {}
        }
    }

    pub(crate) fn viewport_move(&mut self, tab_id: TabId, x: i32, y: i32) {
        let Some((engine, servo_tx, cef_uid)) = self
            .tab_uis
            .get(&tab_id)
            .map(|t| (t.active_engine, t.servo_tx.clone(), t.cef_id))
        else {
            return;
        };
        match engine {
            Some(EngineKind::Servo) => {
                if let Some(tx) = servo_tx {
                    let _ = tx.send(ServoCmd::Move { x, y });
                }
            }
            Some(EngineKind::Chromium) => {
                if self.cef_ready {
                    if let (Some(uid), Some(cef)) = (cef_uid, &self.cef) {
                        let _ = cef.mouse(uid, "move", x, y, 0, 0);
                    }
                }
            }
            _ => {}
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn viewport_scroll(
        &mut self,
        tab_id: TabId,
        x: i32,
        y: i32,
        kind: ScrollKind,
        notch_x: f64,
        notch_y: f64,
        raw_dx: f64,
        raw_dy: f64,
        modifiers: u32,
    ) {
        let Some((engine, servo_tx, cef_uid)) = self
            .tab_uis
            .get(&tab_id)
            .map(|t| (t.active_engine, t.servo_tx.clone(), t.cef_id))
        else {
            return;
        };
        // Chrome-parity distance (120px/notch at 100%) scaled by the
        // user's scroll-speed setting. GNOME has no mouse scroll
        // speed to inherit — pointer speed does not affect the wheel
        // and natural-scroll is already in the event sign.
        let (mut dx, mut dy) = normalize_scroll(
            kind,
            notch_x,
            notch_y,
            raw_dx,
            raw_dy,
            self.settings.scroll_speed_percent,
        );
        match engine {
            Some(EngineKind::Servo) => {
                // Shift+wheel = horizontal (Chromium does this itself
                // from the modifier; Servo gets a script scroll).
                if modifiers & 2 != 0 && dx == 0.0 {
                    dx = dy;
                    dy = 0.0;
                }
                if dx != 0.0 || dy != 0.0 {
                    if let Some(tx) = servo_tx {
                        let _ = tx.send(ServoCmd::Scroll { dx, dy, x, y });
                    }
                }
            }
            Some(EngineKind::Chromium) => {
                if self.cef_ready {
                    if let (Some(uid), Some(cef)) = (cef_uid, &self.cef) {
                        // CEF deltas/ticks are positive scrolling up;
                        // DOM/normalised deltas are positive down.
                        let ticks_x = if kind == ScrollKind::Discrete {
                            -notch_x
                        } else {
                            -dx / shadow_core::scroll::WHEEL_NOTCH_PX
                        };
                        let ticks_y = if kind == ScrollKind::Discrete {
                            -notch_y
                        } else {
                            -dy / shadow_core::scroll::WHEEL_NOTCH_PX
                        };
                        let _ = cef.wheel(
                            uid,
                            x,
                            y,
                            -dx,
                            -dy,
                            ticks_x,
                            ticks_y,
                            kind.is_precise(),
                            kind == ScrollKind::Stop,
                            modifiers,
                        );
                    }
                }
            }
            _ => {}
        }
    }

    /// Raw touch contact from the viewport. CEF gets it verbatim so
    /// Chromium's gesture recognizer produces touch scroll/momentum/
    /// pinch; Servo has no touch injection path yet (WebDriver
    /// actions could carry it later), so it is dropped there rather
    /// than faked as mouse drags.
    pub(crate) fn viewport_touch(&mut self, tab_id: TabId, phase: &str, id: i32, x: f64, y: f64) {
        let Some((engine, cef_uid)) = self
            .tab_uis
            .get(&tab_id)
            .map(|t| (t.active_engine, t.cef_id))
        else {
            return;
        };
        if engine == Some(EngineKind::Chromium) && self.cef_ready {
            if let (Some(uid), Some(cef)) = (cef_uid, &self.cef) {
                if phase == "pressed" {
                    let _ = cef.focus(uid, true);
                }
                let _ = cef.touch(uid, phase, id, x, y);
            }
        }
    }

    pub(crate) fn viewport_key(&mut self, tab_id: TabId, input: KeyInput) {
        let Some((engine, servo_tx, cef_uid)) = self
            .tab_uis
            .get(&tab_id)
            .map(|t| (t.active_engine, t.servo_tx.clone(), t.cef_id))
        else {
            return;
        };
        match engine {
            Some(EngineKind::Servo) => {
                let Some(tx) = servo_tx else { return };
                match input {
                    KeyInput::Text(text) => {
                        if !text.is_empty() {
                            let _ = tx.send(ServoCmd::Text(text));
                        }
                    }
                    KeyInput::Special(name) => {
                        if let Some(key) = servo_special_key(&name) {
                            let _ = tx.send(ServoCmd::Key(key.to_string()));
                        }
                    }
                    KeyInput::Combo {
                        key,
                        ctrl,
                        alt,
                        shift,
                    } => {
                        let mapped = if let Some(k) = servo_special_key(&key) {
                            // Printable single space is not a valid combo key.
                            if k == " " {
                                "Space".to_string()
                            } else {
                                k.to_string()
                            }
                        } else {
                            key
                        };
                        let _ = tx.send(ServoCmd::KeyCombo {
                            key: mapped,
                            ctrl,
                            alt,
                            shift,
                        });
                    }
                }
            }
            Some(EngineKind::Chromium) => {
                if !self.cef_ready {
                    return;
                }
                let (Some(uid), Some(cef)) = (cef_uid, &self.cef) else {
                    return;
                };
                match input {
                    KeyInput::Text(text) => {
                        if !text.is_empty() {
                            let _ = cef.text(uid, &text);
                        }
                    }
                    KeyInput::Special(name) => {
                        if cef_key_supported(&name) {
                            let _ = cef.key(uid, &name, 0);
                        }
                    }
                    KeyInput::Combo {
                        key,
                        ctrl,
                        alt,
                        shift,
                    } => {
                        if cef_key_supported(&key) {
                            let mods = cef_modifiers(ctrl, alt, shift);
                            let _ = cef.key(uid, &key, mods);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    // ---------------------------------------------------------- find & zoom

    /// Dispatch FindInPage/FindNext/FindPrev/ZoomIn/ZoomOut/ZoomReset
    /// for `tab_id`. Always returns `true`: even when the engine cannot
    /// do it (Servo, internal page) the key is handled with a toast
    /// instead of being forwarded to a page that would ignore it.
    pub(super) fn dispatch_find_zoom(&mut self, tab_id: TabId, action: ShortcutAction) -> bool {
        use ShortcutAction as S;
        match action {
            S::FindInPage => self.open_find_bar(tab_id),
            S::FindNext | S::FindPrev => {
                let backwards = action == S::FindPrev;
                match stored_find_query(tab_id) {
                    Some(query) if !query.is_empty() => {
                        self.run_find(tab_id, &query, backwards, false);
                    }
                    // Nothing searched yet: Ctrl+G opens the bar, like
                    // Chrome, instead of doing nothing.
                    _ => self.open_find_bar(tab_id),
                }
            }
            S::ZoomIn => self.apply_zoom(tab_id, 1),
            S::ZoomOut => self.apply_zoom(tab_id, -1),
            S::ZoomReset => self.apply_zoom(tab_id, 0),
            _ => return false,
        }
        true
    }

    /// Show (creating on first use) the find bar bound to `tab_id`,
    /// prefilled with that tab's last query, selected for retyping.
    pub(super) fn open_find_bar(&mut self, tab_id: TabId) {
        // Servo/internal tabs get the honest toast up front instead of
        // a bar whose searches would all fail.
        if !self.find_supported(tab_id) {
            self.toast_find_unsupported(tab_id);
            return;
        }
        let exists = FIND_BAR.with(|b| b.borrow().is_some());
        if !exists {
            let bar = self.build_find_bar(tab_id);
            FIND_BAR.with(|b| *b.borrow_mut() = Some(ManuallyDrop::new(bar)));
        }
        let query = stored_find_query(tab_id).unwrap_or_default();
        FIND_SUPPRESS.with(|s| s.set(true));
        FIND_BAR.with(|b| {
            if let Some(bar) = b.borrow_mut().as_mut() {
                bar.tab_id = tab_id;
                if bar.entry.text().as_str() != query {
                    bar.entry.set_text(&query);
                }
                bar.status.set_text("");
                if let Some(parent) = &self.window {
                    bar.window.set_transient_for(Some(parent));
                }
                bar.window.show_all();
                bar.window.present();
                bar.entry.grab_focus();
                bar.entry.select_region(0, -1);
            }
        });
        FIND_SUPPRESS.with(|s| s.set(false));
    }

    fn build_find_bar(&mut self, tab_id: TabId) -> FindBar {
        let window = gtk::Window::new(gtk::WindowType::Toplevel);
        window.set_title("Tìm trong trang");
        window.set_resizable(false);
        window.set_type_hint(gdk::WindowTypeHint::Utility);
        window.set_skip_taskbar_hint(true);
        window.set_destroy_with_parent(true);
        if let Some(parent) = &self.window {
            window.set_transient_for(Some(parent));
        }
        // The bar is reused; the close button hides instead of destroying.
        window.connect_delete_event(|win, _| {
            win.hide();
            glib::Propagation::Stop
        });

        let entry = gtk::Entry::new();
        entry.set_placeholder_text(Some("Tìm trong trang…"));
        entry.set_tooltip_text(Some(
            "Tìm trong trang (Ctrl+F) — Enter: kết quả tiếp, Shift+Enter: kết quả trước, Esc: đóng",
        ));
        set_a11y_name(&entry, "Tìm trong trang");
        entry.set_width_chars(28);
        let status = gtk::Label::new(None);
        let btn_prev = gtk::Button::with_label("▲");
        btn_prev.set_tooltip_text(Some("Kết quả trước (Shift+Enter hoặc Ctrl+Shift+G)"));
        let btn_next = gtk::Button::with_label("▼");
        btn_next.set_tooltip_text(Some("Kết quả tiếp theo (Enter hoặc Ctrl+G)"));
        let btn_close = gtk::Button::with_label("✕");
        btn_close.set_tooltip_text(Some("Đóng (Esc)"));
        set_a11y_name(&btn_prev, "Kết quả trước");
        set_a11y_name(&btn_next, "Kết quả tiếp theo");
        set_a11y_name(&btn_close, "Đóng thanh tìm kiếm");

        let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        row.set_margin_start(8);
        row.set_margin_end(8);
        row.set_margin_top(8);
        row.set_margin_bottom(8);
        row.pack_start(&entry, true, true, 0);
        row.pack_start(&status, false, false, 0);
        row.pack_start(&btn_prev, false, false, 0);
        row.pack_start(&btn_next, false, false, 0);
        row.pack_start(&btn_close, false, false, 0);
        window.add(&row);

        // Callbacks act on whichever tab the bar is currently bound to.
        {
            let weak = self.me.clone();
            entry.connect_changed(move |entry| {
                if FIND_SUPPRESS.with(|s| s.get()) {
                    return;
                }
                let query = entry.text().to_string();
                if let Some(tab_id) = find_bar_tab() {
                    with_app(&weak, |app| app.find_bar_typed(tab_id, &query));
                }
            });
        }
        {
            let weak = self.me.clone();
            entry.connect_activate(move |_| {
                if let Some(tab_id) = find_bar_tab() {
                    with_app(&weak, |app| app.find_bar_step(tab_id, false));
                }
            });
        }
        {
            let weak = self.me.clone();
            entry.connect_key_press_event(move |_, ev| {
                let name = ev
                    .keyval()
                    .name()
                    .map(|n| n.to_string())
                    .unwrap_or_default();
                let shift = ev.state().contains(gdk::ModifierType::SHIFT_MASK);
                match name.as_str() {
                    "Escape" => {
                        with_app(&weak, |app| app.close_find_bar());
                        glib::Propagation::Stop
                    }
                    "Return" | "KP_Enter" if shift => {
                        if let Some(tab_id) = find_bar_tab() {
                            with_app(&weak, |app| app.find_bar_step(tab_id, true));
                        }
                        glib::Propagation::Stop
                    }
                    _ => glib::Propagation::Proceed,
                }
            });
        }
        {
            let weak = self.me.clone();
            btn_next.connect_clicked(move |_| {
                if let Some(tab_id) = find_bar_tab() {
                    with_app(&weak, |app| app.find_bar_step(tab_id, false));
                }
            });
        }
        {
            let weak = self.me.clone();
            btn_prev.connect_clicked(move |_| {
                if let Some(tab_id) = find_bar_tab() {
                    with_app(&weak, |app| app.find_bar_step(tab_id, true));
                }
            });
        }
        {
            let weak = self.me.clone();
            btn_close.connect_clicked(move |_| {
                with_app(&weak, |app| app.close_find_bar());
            });
        }

        FindBar {
            window,
            entry,
            status,
            tab_id,
        }
    }

    /// Hide the find bar, clear the highlight and give the keyboard
    /// back to the page. Also called from the WebKit key handler when
    /// Esc is pressed in the page while the bar is open.
    pub(super) fn close_find_bar(&mut self) {
        let Some(tab_id) = find_bar_tab() else { return };
        FIND_BAR.with(|b| {
            if let Some(bar) = b.borrow().as_ref() {
                bar.window.hide();
            }
        });
        self.clear_find(tab_id);
        if !self.focus_webkit_tab(tab_id) {
            self.focus_viewport_tab(tab_id);
        }
    }

    pub(super) fn find_bar_open_for(&self, tab_id: TabId) -> bool {
        find_bar_tab() == Some(tab_id)
            && FIND_BAR.with(|b| {
                b.borrow()
                    .as_ref()
                    .is_some_and(|bar| bar.window.is_visible())
            })
    }

    /// Status line inside the find bar (match count / not found),
    /// reported asynchronously by the WebKit find controller signals
    /// and the CEF `eval_result` handler. Ignored when the bar has
    /// moved on to another tab.
    pub(super) fn set_find_status(&mut self, tab_id: TabId, text: &str) {
        if find_bar_tab() != Some(tab_id) {
            return;
        }
        FIND_BAR.with(|b| {
            if let Some(bar) = b.borrow().as_ref() {
                bar.status.set_text(text);
            }
        });
    }

    /// Live search as the user types: a fresh search for the new text,
    /// or clear the highlight when the entry is emptied.
    fn find_bar_typed(&mut self, tab_id: TabId, query: &str) {
        if query.is_empty() {
            FIND_QUERY.with(|q| {
                q.borrow_mut().remove(&tab_id);
            });
            self.clear_find(tab_id);
            self.set_find_status(tab_id, "");
            return;
        }
        self.run_find(tab_id, query, false, true);
    }

    /// Enter / ▲ / ▼: step to the next/previous match of the entry's
    /// current text. If the text changed since the last search (e.g.
    /// the bar was prefilled), this is a fresh search instead.
    fn find_bar_step(&mut self, tab_id: TabId, backwards: bool) {
        let query = FIND_BAR.with(|b| {
            b.borrow()
                .as_ref()
                .map(|bar| bar.entry.text().to_string())
                .unwrap_or_default()
        });
        if query.is_empty() {
            return;
        }
        let fresh = stored_find_query(tab_id).as_deref() != Some(query.as_str());
        self.run_find(tab_id, &query, backwards, fresh);
    }

    /// True when `tab_id`'s current engine can search/highlight.
    /// Servo cannot: its worker exposes no JS-eval command
    /// (`ServoCmd` has no such variant), so there is no way to run
    /// `window.find` or a highlight script in the page.
    fn find_supported(&self, tab_id: TabId) -> bool {
        self.tab_uis.get(&tab_id).is_some_and(|t| {
            matches!(
                (t.mode, t.active_engine),
                (TabMode::WebKit, Some(EngineKind::WebKit))
                    | (TabMode::Loading, Some(EngineKind::WebKit))
                    | (TabMode::Cef, Some(EngineKind::Chromium))
                    | (TabMode::Loading, Some(EngineKind::Chromium))
                    | (TabMode::Servo, Some(EngineKind::Servo))
                    | (TabMode::Loading, Some(EngineKind::Servo))
            )
        })
    }

    fn toast_find_unsupported(&mut self, tab_id: TabId) {
        let servo = self.tab_uis.get(&tab_id).is_some_and(|t| {
            t.active_engine == Some(EngineKind::Servo)
                && matches!(t.mode, TabMode::Servo | TabMode::Loading)
        });
        if servo {
            self.toast("Servo chưa hỗ trợ tìm trong trang (worker không có lệnh chạy JS)");
        } else {
            self.toast("Trang này không hỗ trợ tìm trong trang");
        }
    }

    /// Run one find step on the tab's engine. `fresh` starts a new
    /// search for `query`; otherwise it steps from the current match.
    fn run_find(&mut self, tab_id: TabId, query: &str, backwards: bool, fresh: bool) {
        FIND_QUERY.with(|q| {
            q.borrow_mut().insert(tab_id, query.to_string());
        });
        let Some((mode, engine)) = self.tab_uis.get(&tab_id).map(|t| (t.mode, t.active_engine))
        else {
            return;
        };
        let done = match (mode, engine) {
            (TabMode::WebKit, Some(EngineKind::WebKit))
            | (TabMode::Loading, Some(EngineKind::WebKit)) => {
                self.webkit_find(tab_id, query, backwards, fresh)
            }
            (TabMode::Cef, Some(EngineKind::Chromium))
            | (TabMode::Loading, Some(EngineKind::Chromium)) => {
                self.cef_find(tab_id, query, backwards)
            }
            (TabMode::Servo, Some(EngineKind::Servo))
            | (TabMode::Loading, Some(EngineKind::Servo)) => {
                self.servo_find(tab_id, query, backwards, fresh)
            }
            _ => false,
        };
        if !done {
            self.toast_find_unsupported(tab_id);
        }
    }

    fn clear_find(&mut self, tab_id: TabId) {
        let Some((mode, engine)) = self.tab_uis.get(&tab_id).map(|t| (t.mode, t.active_engine))
        else {
            return;
        };
        match (mode, engine) {
            (TabMode::WebKit, Some(EngineKind::WebKit))
            | (TabMode::Loading, Some(EngineKind::WebKit)) => self.webkit_find_clear(tab_id),
            (TabMode::Cef, Some(EngineKind::Chromium))
            | (TabMode::Loading, Some(EngineKind::Chromium)) => self.cef_find_clear(tab_id),
            (TabMode::Servo, Some(EngineKind::Servo))
            | (TabMode::Loading, Some(EngineKind::Servo)) => self.servo_find_clear(tab_id),
            _ => {}
        }
    }

    /// Active tab's real zoom percent for the ⋮ menu row: the
    /// WebView's own level on WebKit tabs, the remembered level
    /// elsewhere (CEF CSS zoom / Servo), 100 when never zoomed.
    pub(super) fn active_zoom_percent(&self) -> i64 {
        let Some(tab_id) = self.tabs.active_id() else {
            return 100;
        };
        let level = match self.tab_uis.get(&tab_id).map(|t| (t.mode, t.active_engine)) {
            Some((TabMode::WebKit, Some(EngineKind::WebKit)))
            | Some((TabMode::Loading, Some(EngineKind::WebKit))) => self
                .webkit_zoom_level(tab_id)
                .unwrap_or_else(|| stored_zoom_level(tab_id)),
            _ => stored_zoom_level(tab_id),
        };
        zoom_percent(level)
    }

    /// Zoom the tab one ladder step (`dir` +1/-1) or back to 100% (0).
    /// WebKit uses the real `WebView` zoom level; CEF has no zoom
    /// command in the helper protocol, so it gets CSS `zoom` via eval
    /// (layout zoom, re-applied after each load). Servo has neither a
    /// zoom nor a JS-eval command, so it only gets the toast.
    pub(super) fn apply_zoom(&mut self, tab_id: TabId, dir: i32) {
        let Some((mode, engine)) = self.tab_uis.get(&tab_id).map(|t| (t.mode, t.active_engine))
        else {
            return;
        };
        let current = match (mode, engine) {
            (TabMode::WebKit, Some(EngineKind::WebKit))
            | (TabMode::Loading, Some(EngineKind::WebKit)) => self
                .webkit_zoom_level(tab_id)
                .unwrap_or_else(|| stored_zoom_level(tab_id)),
            _ => stored_zoom_level(tab_id),
        };
        let level = zoom_step(current, dir);
        let done = match (mode, engine) {
            (TabMode::WebKit, Some(EngineKind::WebKit))
            | (TabMode::Loading, Some(EngineKind::WebKit)) => self.webkit_set_zoom(tab_id, level),
            (TabMode::Cef, Some(EngineKind::Chromium))
            | (TabMode::Loading, Some(EngineKind::Chromium)) => self.cef_set_zoom(tab_id, level),
            (TabMode::Servo, Some(EngineKind::Servo))
            | (TabMode::Loading, Some(EngineKind::Servo)) => self.servo_set_zoom(tab_id, level),
            _ => {
                self.toast("Trang này không hỗ trợ phóng trang");
                return;
            }
        };
        if done {
            store_zoom_level(tab_id, level);
            self.toast(format!("Phóng trang {}%", zoom_percent(level)));
        }
    }

    /// Ctrl+Shift+T: reopen the most recently closed tab from the core
    /// closed-tab stack (LIFO, populated by `TabManager::close` on every
    /// `close_tab`). The tab comes back active at its original index
    /// with its pinned flag and title; the page itself reloads from the
    /// URL (only metadata is kept on the stack). An empty stack is a
    /// toast, never a new tab — callers claim the chord either way so
    /// the Shift-ignoring window handler cannot turn it into Ctrl+T.
    pub(super) fn reopen_closed_tab(&mut self) {
        if self.shutting_down {
            return;
        }
        let Some(entry) = take_newest_closed_tab(&mut self.tabs) else {
            self.toast("Không có tab vừa đóng nào để mở lại");
            return;
        };
        // Foreground open: dissolves any split, registers the workspace
        // tab, navigates and persists — same path as Ctrl+T, except the
        // URL/title/pin/index come from the closed entry.
        self.open_new_tab(entry.url.clone(), true);
        let Some(id) = self.tabs.active_id() else {
            return;
        };
        if entry.pinned {
            self.tabs.set_pinned(id, true);
        }
        self.tabs.move_tab(id, entry.index);
        let title = entry.title.trim();
        if !title.is_empty() && title != "Đang tải…" {
            self.tabs.update_meta(id, None, Some(title));
            if let Some(ui) = self.tab_uis.get_mut(&id) {
                ui.title = title.to_string();
            }
            self.refresh_tab_chrome(id);
        }
        self.save_session();
        self.sync_chrome();
        self.sync_tab_layout();
        self.focus_page_of(id);
        let shown = if title.is_empty() || title == "Đang tải…" {
            entry.url.as_str()
        } else {
            title
        };
        self.toast(format!("Đã mở lại tab: {}", truncate_chars(shown, 60)));
    }

    /// The one shortcut dispatch for every focus and every engine.
    /// Called from the capture-phase window controller in
    /// `palette_ui.rs`, which sees the key before the focused widget —
    /// address entry, Servo/CEF viewport (whose bubble handler stops
    /// propagation) and WebKit view alike — so a claimed chord fires
    /// exactly once and the page/chrome handlers below only remain as
    /// fallback for when `App` cannot be borrowed during signal
    /// re-entry. The palette chords (Ctrl+K, Ctrl+Shift+P/T) are
    /// claimed by the controller itself before this is called, and it
    /// does not call this at all while the palette is open, so palette
    /// typing/selection keys are never stolen.
    ///
    /// Returns `true` when the key was claimed. `false` (unbound,
    /// text-editing, omnibox-owned, or bound-but-unimplemented like
    /// Ctrl+P/U) lets it propagate untouched to the focused
    /// widget/page — e.g. Ctrl+U keeps deleting the omnibox line and
    /// Ctrl+P still reaches WebKit's native print.
    pub(super) fn dispatch_global_shortcut(&mut self, name: &str, modifiers: Modifiers) -> bool {
        let focus = if self.addr.has_focus() {
            CaptureFocus::AddressBar
        } else if self
            .window
            .as_ref()
            .and_then(|w| w.focused_widget())
            .is_some_and(|w| w.is::<gtk::Entry>() || w.is::<gtk::TextView>())
        {
            CaptureFocus::TextEntry
        } else {
            CaptureFocus::Other
        };
        // Esc cancels an in-flight tab drag before anything else
        // (find bar / fullscreen / stop-loading), Chrome-style.
        if name.eq_ignore_ascii_case("escape") && self.cancel_tab_drag() {
            return true;
        }
        // Ctrl+Shift+PageUp/Down moves the active tab (keyboard
        // reorder, same FLIP slide as a mouse drop).
        if modifiers == Modifiers::CTRL_SHIFT
            && (name.eq_ignore_ascii_case("page_up")
                || name.eq_ignore_ascii_case("pageup")
                || name.eq_ignore_ascii_case("prior"))
        {
            return self.move_active_tab_by(-1);
        }
        if modifiers == Modifiers::CTRL_SHIFT
            && (name.eq_ignore_ascii_case("page_down")
                || name.eq_ignore_ascii_case("pagedown")
                || name.eq_ignore_ascii_case("next"))
        {
            return self.move_active_tab_by(1);
        }
        let Some(action) = capture_shortcut_action(focus, name, modifiers) else {
            return false;
        };
        // Bound but unimplemented, yet must not propagate: the window
        // bubble fallback matches Ctrl+W without checking Shift, so a
        // propagated Ctrl+Shift+W would close the tab instead of the
        // (single) window. Claim it as a no-op, like the WebKit
        // handler already did. Other unimplemented chords (Ctrl+N/P/U,
        // F6, Alt+F…) have no such fallback arm and propagate below.
        if action == ShortcutAction::CloseWindow {
            return true;
        }
        let tab_id = self.tabs.active_id().unwrap_or(0);
        // Escape precedence on the page/chrome, Chrome-style: close an
        // open find bar first (the WebKit handler used to own this;
        // capture now sees the key before it), then leave fullscreen,
        // only then stop loading.
        if action == ShortcutAction::StopLoading {
            if self.find_bar_open_for(tab_id) {
                self.close_find_bar();
                return true;
            }
            if self.html_fullscreen {
                self.set_html_fullscreen(false);
                return true;
            }
        }
        self.viewport_shortcut(tab_id, action)
    }

    /// Perform a browser shortcut action. Primary caller is now
    /// `dispatch_global_shortcut` (capture phase, active tab); the
    /// Servo/CEF viewport and WebKit key handlers still call it as
    /// fallback with the focused tab when capture could not borrow
    /// `App`.
    ///
    /// Returns `true` when the key was handled (including deliberate
    /// no-ops like Ctrl+5 with fewer tabs) and must not reach the page.
    /// `false` means the registry binds the key but the app has no
    /// implementation yet — the caller then lets it propagate/forward
    /// to the page instead of swallowing it. Only actions with an
    /// existing `App` method / `Action` variant are wired here; the
    /// rest are listed explicitly so the missing connection points
    /// stay visible.
    pub(crate) fn viewport_shortcut(&mut self, tab_id: TabId, action: ShortcutAction) -> bool {
        use ShortcutAction as S;
        match action {
            S::NewTab => self.perform(Action::NewTab),
            S::NewPrivateWindow => self.perform(Action::NewPrivateWindow),
            // Close the tab whose viewport had focus, not just the active
            // one (they are the same in normal flow).
            S::CloseTab => self.perform(Action::CloseTab(tab_id)),
            S::NextTab | S::PrevTab => {
                let ids: Vec<TabId> = self.tabs.tabs().iter().map(|t| t.id).collect();
                let base = self.tabs.active_id().unwrap_or(tab_id);
                if let Some(id) = cycle_tab_id(&ids, base, action == S::NextTab) {
                    self.select_tab(id);
                }
            }
            S::SelectTab(n) => {
                let ids: Vec<TabId> = self.tabs.tabs().iter().map(|t| t.id).collect();
                if let Some(id) = select_tab_id(&ids, n) {
                    self.select_tab(id);
                }
            }
            S::FocusAddress => self.focus_address(),
            S::Reload => self.perform(Action::Reload),
            // No bypass-cache path in `reload_active` yet (any engine);
            // a plain reload is closer than forwarding Ctrl+Shift+R to
            // the page, where it does nothing.
            S::HardReload => self.reload_active(),
            S::StopLoading => self.perform(Action::Stop),
            S::Back => self.perform(Action::Back),
            S::Forward => self.perform(Action::Forward),
            S::Home => self.perform(Action::OpenUrl {
                url: "shadow://home".to_string(),
                new_tab: false,
            }),
            S::ToggleBookmark => self.perform(Action::ToggleBookmark),
            S::ShowHistory => self.perform(Action::ShowHistory),
            S::ShowDownloads => self.perform(Action::ShowDownloads),
            S::ShowBookmarks => self.perform(Action::ShowBookmarks),
            S::ShowSettings => self.perform(Action::ShowSettings),
            S::ToggleSplit => self.perform(Action::ToggleSplit),
            S::ToggleVerticalTabs => self.perform(Action::ToggleVerticalTabs),
            S::FocusSplitPrimary => self.perform(Action::FocusSplitPane { primary: true }),
            S::FocusSplitSecondary => self.perform(Action::FocusSplitPane { primary: false }),
            // F11: same toggle the window handler always had, now
            // reachable from Servo/CEF pages too (it used to return
            // `false` here and the key was forwarded into the page —
            // dead exactly on CEF/YouTube tabs).
            S::Fullscreen => {
                let on = !self.html_fullscreen;
                self.set_html_fullscreen(on);
            }
            // Normally unreachable from the viewport: the palette's
            // capture-phase window controller claims Ctrl+Shift+P first.
            // Wired anyway so dispatch stays correct if that changes.
            S::CommandPalette => self.toggle_palette(true),
            // Find bar + per-engine zoom (WebKit FindController/zoom
            // level, CEF window.find/CSS zoom via eval; Servo reports
            // unsupported). See `dispatch_find_zoom`.
            S::FindInPage | S::FindNext | S::FindPrev | S::ZoomIn | S::ZoomOut | S::ZoomReset => {
                return self.dispatch_find_zoom(tab_id, action);
            }
            // Ctrl+Shift+T: core closed-tab stack (see
            // `reopen_closed_tab`). Normally claimed earlier by the
            // capture-phase window controller, which also covers the
            // address bar/internal pages; wired here too so page-focus
            // dispatch stays correct on its own.
            S::ReopenClosedTab => self.reopen_closed_tab(),
            // Ctrl+P / Ctrl+Shift+Del: same paths as the ⋮ menu
            // rows (WebKit print dialog / confirm-then-clear).
            S::Print => self.perform(Action::PrintPage),
            S::ClearBrowsingData => self.perform(Action::ClearBrowsingData),
            // Ctrl+N: single-window app. Claim the chord for the
            // honest toast (menu row promises the same), instead
            // of forwarding it into the page.
            S::NewWindow => {
                self.toast("«Cửa sổ mới» chưa hỗ trợ trong Trivane");
            }
            // --- bound in the registry, not implemented yet ---
            // CloseWindow: claimed as a no-op in dispatch (above).
            // FocusNextPane/FocusPrevPane: needs the F6 focus cycle.
            // ViewSource/OpenMenu: no UI entry point to call yet;
            // propagate (Ctrl+U keeps its omnibox meaning).
            // AddressOpenNewTab/AddressRestore: address-bar scope, the
            // capture lookup filters them out; listed for exhaustiveness.
            S::CloseWindow
            | S::FocusNextPane
            | S::FocusPrevPane
            | S::ViewSource
            | S::OpenMenu
            | S::AddressOpenNewTab
            | S::AddressRestore => return false,
        }
        true
    }

    pub(crate) fn viewport_focus(&mut self, tab_id: TabId, focused: bool) {
        let Some((engine, cef_uid)) = self
            .tab_uis
            .get(&tab_id)
            .map(|t| (t.active_engine, t.cef_id))
        else {
            return;
        };
        if engine == Some(EngineKind::Chromium) && self.cef_ready {
            if let (Some(uid), Some(cef)) = (cef_uid, &self.cef) {
                let _ = cef.focus(uid, focused);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        capture_shortcut_action, cycle_tab_id, fallback_toast_text, host_engine_rule_key,
        select_tab_id, take_newest_closed_tab, zoom_percent, zoom_step, CaptureFocus,
        HOST_ENGINE_RULE_SETTING_PREFIX,
    };
    use shadow_core::engine::EngineKind;
    use shadow_core::shortcuts::{Modifiers, ShortcutAction as S};
    use shadow_core::tab::{SleepPolicy, TabManager};

    #[test]
    fn cycle_tab_wraps_both_ways() {
        let ids = [10, 20, 30];
        assert_eq!(cycle_tab_id(&ids, 10, true), Some(20));
        assert_eq!(cycle_tab_id(&ids, 30, true), Some(10));
        assert_eq!(cycle_tab_id(&ids, 30, false), Some(20));
        assert_eq!(cycle_tab_id(&ids, 10, false), Some(30));
        // Single tab cycles onto itself; no tabs / unknown active are safe.
        assert_eq!(cycle_tab_id(&[7], 7, true), Some(7));
        assert_eq!(cycle_tab_id(&[], 7, true), None);
        assert_eq!(cycle_tab_id(&ids, 99, true), Some(10));
        assert_eq!(cycle_tab_id(&ids, 99, false), Some(30));
    }

    #[test]
    fn select_tab_uses_chrome_numbering() {
        let ids = [10, 20, 30];
        assert_eq!(select_tab_id(&ids, 1), Some(10));
        assert_eq!(select_tab_id(&ids, 3), Some(30));
        // Ctrl+9 is the last tab, not the ninth; Ctrl+8 with 3 tabs is a
        // handled no-op (None here, `true` from the dispatcher).
        assert_eq!(select_tab_id(&ids, 9), Some(30));
        assert_eq!(select_tab_id(&ids, 8), None);
        assert_eq!(select_tab_id(&ids, 0), None);
        assert_eq!(select_tab_id(&[], 9), None);
    }

    #[test]
    fn zoom_walks_the_chrome_ladder_and_clamps() {
        assert_eq!(zoom_step(1.0, 1), 1.1);
        assert_eq!(zoom_step(1.1, 1), 1.25);
        assert_eq!(zoom_step(1.0, -1), 0.9);
        assert_eq!(zoom_step(0.9, -1), 0.8);
        // Reset always lands on 100%, whatever the current level.
        assert_eq!(zoom_step(2.5, 0), 1.0);
        assert_eq!(zoom_step(0.5, 0), 1.0);
        // Ends of the ladder clamp instead of wrapping or overshooting.
        assert_eq!(zoom_step(5.0, 1), 5.0);
        assert_eq!(zoom_step(0.25, -1), 0.25);
        // A non-ladder level (page-set) snaps to the next step that way.
        assert_eq!(zoom_step(1.15, 1), 1.25);
        assert_eq!(zoom_step(1.15, -1), 1.1);
        assert_eq!(zoom_percent(1.25), 125);
        assert_eq!(zoom_percent(0.67), 67);
    }

    #[test]
    fn fallback_toast_names_host_reason_and_next_engine() {
        let text = fallback_toast_text(
            Some("example.com"),
            EngineKind::Servo,
            "quá 20 giây chưa tải xong",
            Some(EngineKind::WebKit),
            false,
        );
        assert_eq!(
            text,
            "example.com: Servo lỗi (quá 20 giây chưa tải xong) — tự chuyển sang WebKitGTK"
        );
        // Chain exhausted and unknown host/reason stay explicit.
        let text = fallback_toast_text(None, EngineKind::Chromium, "  ", None, false);
        assert_eq!(
            text,
            "Chromium lỗi (không rõ lý do) — hết nhân dự phòng, không mở được trang"
        );
        // An existing rule is reported instead of offering to save it again.
        let text = fallback_toast_text(
            Some("example.com"),
            EngineKind::WebKit,
            "renderer kết thúc",
            Some(EngineKind::Chromium),
            true,
        );
        assert!(
            text.contains("đã có rule ưu tiên nhân này cho host"),
            "{text}"
        );
    }

    #[test]
    fn take_newest_closed_tab_is_lifo_and_keeps_survivors() {
        let mut m = TabManager::new(SleepPolicy::default());
        let a = m.open("https://a.example/", "A", 1, true);
        let b = m.open("https://b.example/", "B", 2, false);
        let c = m.open("https://c.example/", "C", 3, false);
        m.set_pinned(b, true);
        m.close(a, 10);
        m.close(b, 11);
        m.close(c, 12);
        // Newest first, with the metadata reopen restores.
        let entry = take_newest_closed_tab(&mut m).unwrap();
        assert_eq!(entry.url, "https://c.example/");
        assert_eq!(entry.index, 0);
        let entry = take_newest_closed_tab(&mut m).unwrap();
        assert_eq!(entry.url, "https://b.example/");
        assert!(entry.pinned);
        // The oldest survivor is still there after two pops.
        assert_eq!(m.closed_tab_count(), 1);
        let entry = take_newest_closed_tab(&mut m).unwrap();
        assert_eq!(entry.url, "https://a.example/");
        assert!(entry.was_active);
        assert_eq!(take_newest_closed_tab(&mut m), None);
    }

    #[test]
    fn capture_dispatch_claims_p0_chords_in_every_focus() {
        use CaptureFocus::*;
        let ctrl = Modifiers::CTRL;
        let ctrl_alt = Modifiers::CTRL_ALT;
        // The P0 set (UX audit mục 1) must resolve identically from
        // page/chrome, omnibox and other text entries — that is the
        // whole point of the single capture dispatch.
        for focus in [Other, AddressBar, TextEntry] {
            assert_eq!(
                capture_shortcut_action(focus, "j", ctrl),
                Some(S::ShowDownloads),
                "{focus:?}"
            );
            assert_eq!(
                capture_shortcut_action(focus, "F11", Modifiers::NONE),
                Some(S::Fullscreen),
                "{focus:?}"
            );
            assert_eq!(
                capture_shortcut_action(focus, "s", ctrl_alt),
                Some(S::ToggleSplit),
                "{focus:?}"
            );
            assert_eq!(
                capture_shortcut_action(focus, "v", ctrl_alt),
                Some(S::ToggleVerticalTabs),
                "{focus:?}"
            );
            assert_eq!(
                capture_shortcut_action(focus, "Left", ctrl_alt),
                Some(S::FocusSplitPrimary),
                "{focus:?}"
            );
            assert_eq!(
                capture_shortcut_action(focus, "Right", ctrl_alt),
                Some(S::FocusSplitSecondary),
                "{focus:?}"
            );
            assert_eq!(
                capture_shortcut_action(focus, "d", ctrl),
                Some(S::ToggleBookmark),
                "{focus:?}"
            );
            assert_eq!(
                capture_shortcut_action(focus, "Home", Modifiers::ALT),
                Some(S::Home),
                "{focus:?}"
            );
            // Established chords keep working everywhere (no regression
            // on the ones that already worked per-focus).
            assert_eq!(capture_shortcut_action(focus, "t", ctrl), Some(S::NewTab));
            assert_eq!(
                capture_shortcut_action(focus, "l", ctrl),
                Some(S::FocusAddress)
            );
            assert_eq!(capture_shortcut_action(focus, "w", ctrl), Some(S::CloseTab));
            assert_eq!(
                capture_shortcut_action(focus, "f", ctrl),
                Some(S::FindInPage)
            );
            assert_eq!(
                capture_shortcut_action(focus, "comma", ctrl),
                Some(S::ShowSettings)
            );
        }
        // Alt+Left is Back, Ctrl+Alt+Left is the split pane — the
        // modifier set is exact, not "contains".
        assert_eq!(
            capture_shortcut_action(Other, "Left", Modifiers::ALT),
            Some(S::Back)
        );
        // Find/zoom spellings (was `address_find_zoom_action`): Ctrl+=,
        // Ctrl++ and keypad + all zoom in; same for minus/underscore.
        assert_eq!(
            capture_shortcut_action(AddressBar, "g", ctrl),
            Some(S::FindNext)
        );
        assert_eq!(
            capture_shortcut_action(AddressBar, "G", Modifiers::CTRL_SHIFT),
            Some(S::FindPrev)
        );
        assert_eq!(
            capture_shortcut_action(AddressBar, "plus", Modifiers::CTRL_SHIFT),
            Some(S::ZoomIn)
        );
        assert_eq!(
            capture_shortcut_action(AddressBar, "equal", ctrl),
            Some(S::ZoomIn)
        );
        assert_eq!(
            capture_shortcut_action(AddressBar, "KP_Add", ctrl),
            Some(S::ZoomIn)
        );
        assert_eq!(
            capture_shortcut_action(AddressBar, "underscore", Modifiers::CTRL_SHIFT),
            Some(S::ZoomOut)
        );
        assert_eq!(
            capture_shortcut_action(AddressBar, "KP_0", ctrl),
            Some(S::ZoomReset)
        );
        // Ctrl+Tab / Ctrl+Shift+Tab cycle from any focus.
        assert_eq!(
            capture_shortcut_action(AddressBar, "Tab", ctrl),
            Some(S::NextTab)
        );
        assert_eq!(
            capture_shortcut_action(Other, "ISO_Left_Tab", Modifiers::CTRL_SHIFT),
            Some(S::PrevTab)
        );
    }

    #[test]
    fn capture_dispatch_never_steals_typing_or_omnibox_keys() {
        use CaptureFocus::*;
        let ctrl = Modifiers::CTRL;
        for focus in [Other, AddressBar, TextEntry] {
            // Plain typing / navigation / activation keys propagate.
            for name in ["a", "1", "space", "Return", "Tab", "Left", "Down"] {
                assert_eq!(
                    capture_shortcut_action(focus, name, Modifiers::NONE),
                    None,
                    "{focus:?} {name}"
                );
            }
            // Text-editing chords propagate (select/copy/paste/cut/
            // undo, word-wise caret) — omnibox and page inputs keep
            // working exactly as before.
            for name in ["a", "c", "v", "x", "z", "y"] {
                assert_eq!(capture_shortcut_action(focus, name, ctrl), None, "{name}");
            }
            assert_eq!(capture_shortcut_action(focus, "Left", ctrl), None);
            assert_eq!(capture_shortcut_action(focus, "BackSpace", ctrl), None);
            // Ctrl+K is claimed by name in palette_ui.rs, not here.
            assert_eq!(capture_shortcut_action(focus, "k", ctrl), None);
            // Super/Meta combos belong to the window manager.
            assert_eq!(
                capture_shortcut_action(focus, "t", Modifiers::new(true, false, false, true)),
                None
            );
        }
        // Escape: StopLoading only outside text entries; the omnibox
        // handler owns dismiss/restore, other entries own theirs.
        assert_eq!(
            capture_shortcut_action(Other, "Escape", Modifiers::NONE),
            Some(S::StopLoading)
        );
        assert_eq!(
            capture_shortcut_action(AddressBar, "Escape", Modifiers::NONE),
            None
        );
        assert_eq!(
            capture_shortcut_action(TextEntry, "Escape", Modifiers::NONE),
            None
        );
        // Alt+Enter in the omnibox opens a new tab via on_omnibox_key;
        // capture must not claim it (nor anywhere else).
        assert_eq!(
            capture_shortcut_action(AddressBar, "Return", Modifiers::ALT),
            None
        );
        assert_eq!(
            capture_shortcut_action(Other, "Return", Modifiers::ALT),
            None
        );
        // Bound-but-unimplemented chords still resolve to an action
        // here; `viewport_shortcut` returning false is what lets them
        // propagate (Ctrl+U in the omnibox, Ctrl+P to WebKit print).
        assert_eq!(
            capture_shortcut_action(AddressBar, "u", ctrl),
            Some(S::ViewSource)
        );
        assert_eq!(capture_shortcut_action(Other, "p", ctrl), Some(S::Print));
    }

    #[test]
    fn host_engine_rule_key_normalizes_host() {
        assert_eq!(
            host_engine_rule_key("Example.COM."),
            "host_engine_rule:example.com"
        );
        assert_eq!(
            host_engine_rule_key("  sub.example.com "),
            "host_engine_rule:sub.example.com"
        );
        assert_eq!(
            host_engine_rule_key("example.com"),
            format!("{HOST_ENGINE_RULE_SETTING_PREFIX}example.com")
        );
    }
}
