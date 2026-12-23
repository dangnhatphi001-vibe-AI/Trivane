//! Servo worker and shared CEF helper adapters for [`App`].
//!
//! Servo tabs run their own headless WebDriver worker thread (see
//! `ui::servo_worker`); every Chromium tab is an off-screen browser inside one
//! shared CEF helper process. Events from both arrive on the `UiEvent` channel
//! and are applied here on the GTK main thread.

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Weak;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use gtk::gdk_pixbuf;
use gtk::glib;
use gtk::prelude::*;
use serde_json::Value;

use shadow_core::engine::EngineKind;
use shadow_core::health::FailureKind;
use shadow_core::tab::TabId;

use super::input::stored_zoom_level;
use super::{App, CefPending, TabMode, UiEvent};
use crate::engines::cef::{CefConfig, CefEngine, CefEvent};
use crate::ui::servo_worker::{spawn_servo_worker, ServoCmd, ServoEnvelope, ServoEvent};
use crate::ui::truncate_chars;
use crate::ui::viewport::Viewport;

/// `[dbg]`/eval logs carry URLs, page titles and eval results, so they stay
/// silent unless `SHADOW_DEBUG` is set to a non-empty value other than `0`.
/// Cached on first use; `dbg_log!` also skips evaluating its arguments
/// (e.g. `view.uri()`/`view.title()`) while disabled.
fn shadow_debug_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED
        .get_or_init(|| std::env::var_os("SHADOW_DEBUG").is_some_and(|v| !v.is_empty() && v != "0"))
}

macro_rules! dbg_log {
    ($($arg:tt)*) => {
        if shadow_debug_enabled() {
            eprintln!($($arg)*);
        }
    };
}

/// How long past its load deadline a Servo tab may run before the watchdog
/// gives up on it. Servo's worker enforces its own WebDriver timeouts and
/// usually reports a precise error first; this grace exists so that report
/// can win. It is granted **once** per load attempt — see
/// [`App::servo_watchdog_overdue`].
const SERVO_WATCHDOG_GRACE: Duration = Duration::from_secs(25);

/// Slack between the watchdog's fail point and the independent hard-deadline
/// timer armed in `start_servo`, so the tick watchdog (which can report the
/// grace expiry) normally fires first and the timer is only a backstop.
const SERVO_HARD_DEADLINE_SLACK: Duration = Duration::from_secs(2);

/// Extra seconds `tabs::start_engine` adds on top of the configured load
/// timeout for Servo's deadline. Only used as a fallback when a tab has no
/// deadline recorded at `start_servo` time; the normal path derives the
/// hard deadline from the recorded deadline itself.
const SERVO_DEADLINE_EXTRA_SECS: u64 = 22;

/// What the watchdog should do with an overdue Servo load.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ServoWatchdogAction {
    /// First time overdue: extend the deadline by [`SERVO_WATCHDOG_GRACE`].
    GraceOnce,
    /// Already graced once and still overdue: fail the load so the
    /// fallback chain moves on. Never extend a second time.
    Fail,
}

fn servo_watchdog_action(already_graced: bool) -> ServoWatchdogAction {
    if already_graced {
        ServoWatchdogAction::Fail
    } else {
        ServoWatchdogAction::GraceOnce
    }
}

/// Delay from `start_servo` until the hard deadline: whatever remains of
/// the recorded load deadline, plus the one grace period, plus slack.
/// Bounded by construction, unlike repeatedly pushing `load_deadline`
/// forward from the tick watchdog.
fn servo_hard_deadline_delay(remaining: Option<Duration>, timeout_secs: u64) -> Duration {
    let base = remaining
        .unwrap_or_else(|| Duration::from_secs(timeout_secs.max(1) + SERVO_DEADLINE_EXTRA_SECS));
    base + SERVO_WATCHDOG_GRACE + SERVO_HARD_DEADLINE_SLACK
}

thread_local! {
    /// `(tab, seq)` load attempts that already consumed their one watchdog
    /// grace extension. Main-thread only (all callers run on the GTK loop);
    /// entries are forgotten on load/fail/exit and pruned in
    /// `servo_watchdog_overdue`, so the set stays bounded by in-flight
    /// Servo loads. Kept here instead of on `TabUi` so the watchdog fix
    /// does not need a field in `mod.rs`.
    static SERVO_WATCHDOG_GRACED: RefCell<HashSet<(TabId, u64)>> =
        RefCell::new(HashSet::new());
}

/// Record that `(tab_id, seq)` used its grace extension. Returns `true`
/// when this call is the first (grace granted), `false` when it had
/// already been granted (watchdog must fail instead of extending again).
fn servo_watchdog_mark_graced(tab_id: TabId, seq: u64) -> bool {
    SERVO_WATCHDOG_GRACED.with(|set| set.borrow_mut().insert((tab_id, seq)))
}

fn servo_watchdog_forget(tab_id: TabId, seq: u64) {
    SERVO_WATCHDOG_GRACED.with(|set| {
        set.borrow_mut().remove(&(tab_id, seq));
    });
}

/// Arm the independent hard-deadline timer for one Servo load attempt.
/// Even if the tick watchdog in `mod.rs` keeps extending `load_deadline`,
/// this timer fires at a fixed point and fails the load, so a hung Servo
/// worker can never keep a tab in `Loading` forever. No-ops if the attempt
/// already finished (loaded, failed, superseded, tab closed).
fn schedule_servo_hard_deadline(
    weak: Weak<RefCell<App>>,
    tab_id: TabId,
    seq: u64,
    delay: Duration,
    borrow_retries: u8,
) {
    glib::timeout_add_local_once(delay, move || {
        let Some(rc) = weak.upgrade() else { return };
        match rc.try_borrow_mut() {
            Ok(mut app) => app.servo_hard_deadline_reached(tab_id, seq),
            Err(_) => {
                // App is borrowed elsewhere (e.g. a nested main loop);
                // retry briefly instead of dropping the deadline.
                if borrow_retries > 0 {
                    schedule_servo_hard_deadline(
                        weak,
                        tab_id,
                        seq,
                        Duration::from_secs(1),
                        borrow_retries - 1,
                    );
                }
            }
        };
    });
}

/// True when keyboard focus belongs in this tab's pixel viewport: the tab
/// is the active one, it has a viewport, and its mode/engine pair is a
/// Servo or CEF page — either already loaded (`Servo`/`Cef`) or still on
/// its first load (`Loading`, e.g. started in the background and selected
/// before it finished). WebKit/internal/asleep/failed tabs return `false`
/// so callers can fall through to their own focus handling.
fn viewport_focus_applies(
    mode: TabMode,
    engine: Option<EngineKind>,
    is_active: bool,
    has_viewport: bool,
) -> bool {
    is_active
        && has_viewport
        && matches!(
            (mode, engine),
            (TabMode::Servo, Some(EngineKind::Servo))
                | (TabMode::Cef, Some(EngineKind::Chromium))
                | (TabMode::Loading, Some(EngineKind::Servo))
                | (TabMode::Loading, Some(EngineKind::Chromium))
        )
}

/// Retry a viewport focus grab until the DrawingArea is actually drawable.
/// The immediate grab in `focus_viewport_tab` can be dropped because the
/// area has not been mapped/allocated yet (just added to the tab overlay,
/// or its stack page was only just made visible), which left focus in the
/// address entry. Each retry re-validates that the tab is still active,
/// still on the same load attempt and still showing the same viewport, so
/// a quick switch away — or the user clicking into the address entry in
/// the meantime — cancels the steal instead of yanking focus back.
fn schedule_viewport_focus_retry(
    weak: Weak<RefCell<App>>,
    tab_id: TabId,
    seq: u64,
    area: gtk::DrawingArea,
    addr_had_focus: bool,
    attempts_left: u8,
) {
    glib::timeout_add_local_once(Duration::from_millis(16), move || {
        let Some(rc) = weak.upgrade() else { return };
        let still_target = match rc.try_borrow() {
            Ok(app) => {
                let tab_ok = app.tab_uis.get(&tab_id).is_some_and(|t| {
                    t.seq == seq
                        && viewport_focus_applies(
                            t.mode,
                            t.active_engine,
                            app.tabs.active_id() == Some(tab_id),
                            t.viewport.is_some(),
                        )
                        && t.viewport.as_ref().is_some_and(|vp| vp.area == area)
                });
                // The user deliberately moved into the address entry after
                // the tab switch: their intent wins over the retry.
                let addr_gained_focus = app.addr.has_focus() && !addr_had_focus;
                tab_ok && !addr_gained_focus
            }
            Err(_) => {
                if attempts_left > 0 {
                    schedule_viewport_focus_retry(
                        weak,
                        tab_id,
                        seq,
                        area,
                        addr_had_focus,
                        attempts_left - 1,
                    );
                }
                return;
            }
        };
        if !still_target {
            return;
        }
        if area.is_drawable() {
            // Borrow is dropped, so the focus-in handler can reach
            // `viewport_focus` and forward the CEF focus flag.
            area.grab_focus();
        } else if attempts_left > 0 {
            schedule_viewport_focus_retry(
                weak,
                tab_id,
                seq,
                area,
                addr_had_focus,
                attempts_left - 1,
            );
        }
    });
}

/// True when an engine reports `about:blank` while the tab is still loading
/// a real web URL. Every engine starts life on about:blank; treating that
/// as the loaded page overwrites `tab.url`, clears the watchdog deadline
/// and blocks fallback, leaving a blank/black page.
/// `eval` id for find steps; the `eval_result` handler turns the
/// boolean result into the find bar's status line.
const CEF_FIND_EVAL_ID: &str = "shadow-find";

/// JS for one CEF find step. The helper protocol has no find command,
/// but `eval` runs in the page, and Chromium's `window.find` selects
/// and scrolls to the match (case-insensitive, wraps around). The
/// query is JSON-escaped so quotes/backslashes in it cannot break out
/// of the string literal.
fn cef_find_expr(query: &str, backwards: bool) -> String {
    let query = serde_json::to_string(query).unwrap_or_else(|_| "\"\"".to_string());
    format!("window.find({query}, false, {backwards}, true, false, true, false)")
}

/// JS clearing the selection `window.find` left behind.
fn cef_find_clear_expr() -> &'static str {
    "window.getSelection() && window.getSelection().removeAllRanges(); true"
}

/// JS for CEF zoom. The helper has no zoom command either, so this is
/// CSS `zoom` on the root element: real layout zoom in Chromium, but
/// it does not change the device scale factor / media queries the way
/// browser zoom does, and it resets on navigation (the load-end
/// handler re-applies the remembered level).
fn cef_zoom_expr(level: f64) -> String {
    format!("document.documentElement.style.zoom = \"{level}\"; true")
}

/// Find-bar status for a Servo find step. Unlike CEF's boolean
/// `window.find`, the Servo script counts every match, so the status
/// can show the position like WebKit's find controller does.
fn servo_find_status(found: bool, index: u32, total: u32) -> String {
    if found && total > 0 {
        format!("{index}/{total} kết quả")
    } else {
        "Không tìm thấy".to_string()
    }
}

fn is_stale_blank(tab_url: &str, mode: TabMode, reported: &str) -> bool {
    mode == TabMode::Loading
        && (reported.trim().is_empty() || reported == "about:blank")
        && shadow_core::url::is_web_url(tab_url)
}

impl App {
    /// Move keyboard focus into a Servo/CEF tab's viewport. Call this when
    /// the tab becomes the active one (tab selection, closing the previous
    /// active tab, waking, …) and when its engine starts while active.
    ///
    /// Returns `true` when the tab is a Servo/CEF page (loaded or still
    /// loading) and focus was directed at its viewport; `false` for
    /// WebKit/internal/asleep/failed/background tabs, so the caller can
    /// fall through to its own handling (e.g. grabbing the WebView).
    ///
    /// The grab is issued immediately and retried on a short timer until
    /// the area is drawable (see `schedule_viewport_focus_retry`); the CEF
    /// helper focus flag and the Servo worker active flag are also synced
    /// here so the method is sufficient on its own, without relying on the
    /// focus-in signal reaching `viewport_focus` while `App` is borrowed.
    pub(super) fn focus_viewport_tab(&mut self, tab_id: TabId) -> bool {
        let Some(tab) = self.tab_uis.get(&tab_id) else {
            return false;
        };
        if !viewport_focus_applies(
            tab.mode,
            tab.active_engine,
            self.tabs.active_id() == Some(tab_id),
            tab.viewport.is_some(),
        ) {
            return false;
        }
        let seq = tab.seq;
        let engine = tab.active_engine;
        let cef_uid = tab.cef_id;
        let servo_tx = tab.servo_tx.clone();
        let Some(area) = tab.viewport.as_ref().map(|vp| vp.area.clone()) else {
            return false;
        };
        let addr_had_focus = self.addr.has_focus();
        area.grab_focus();
        match engine {
            Some(EngineKind::Servo) => {
                if let Some(tx) = servo_tx {
                    let _ = tx.send(ServoCmd::Active(true));
                }
            }
            Some(EngineKind::Chromium) => {
                if self.cef_ready {
                    if let (Some(uid), Some(cef)) = (cef_uid, &self.cef) {
                        let _ = cef.focus(uid, true);
                    }
                }
            }
            _ => {}
        }
        schedule_viewport_focus_retry(self.me.clone(), tab_id, seq, area, addr_had_focus, 10);
        true
    }

    /// Watchdog entry point for an overdue Servo load, meant to replace the
    /// inline deadline extension in `App::tick` (`mod.rs`). Grants exactly
    /// one grace extension of [`SERVO_WATCHDOG_GRACE`] per load attempt;
    /// a second overdue report fails the load with `Timeout` so the
    /// fallback chain advances instead of extending forever.
    ///
    /// Returns `true` when the report was handled (extended or failed),
    /// `false` when the tab is no longer an overdue Servo load (already
    /// loaded, superseded, or deadline not yet reached).
    pub(super) fn servo_watchdog_overdue(&mut self, tab_id: TabId, seq: u64) -> bool {
        let now = Instant::now();
        let overdue = self.tab_uis.get(&tab_id).is_some_and(|t| {
            t.seq == seq
                && t.mode == TabMode::Loading
                && t.active_engine == Some(EngineKind::Servo)
                && t.load_deadline.is_some_and(|d| now >= d)
        });
        if !overdue {
            return false;
        }
        // Prune grace markers for attempts that are no longer loading, so
        // the set cannot grow with finished tabs.
        SERVO_WATCHDOG_GRACED.with(|set| {
            set.borrow_mut().retain(|&(id, s)| {
                (id == tab_id && s == seq)
                    || self.tab_uis.get(&id).is_some_and(|t| {
                        t.seq == s
                            && t.mode == TabMode::Loading
                            && t.active_engine == Some(EngineKind::Servo)
                    })
            });
        });
        let already_graced = !servo_watchdog_mark_graced(tab_id, seq);
        match servo_watchdog_action(already_graced) {
            ServoWatchdogAction::GraceOnce => {
                if let Some(tab) = self.tab_uis.get_mut(&tab_id) {
                    if tab.seq == seq && tab.mode == TabMode::Loading {
                        tab.load_deadline = Some(now + SERVO_WATCHDOG_GRACE);
                    }
                }
                true
            }
            ServoWatchdogAction::Fail => {
                servo_watchdog_forget(tab_id, seq);
                self.fail_engine_with_toast(
                    tab_id,
                    seq,
                    EngineKind::Servo,
                    FailureKind::Timeout,
                    format!(
                        "Servo quá {} giây chưa tải xong (đã gia hạn watchdog một lần)",
                        self.settings.load_timeout_secs
                    ),
                );
                true
            }
        }
    }

    /// Hard-deadline backstop armed by `start_servo`: fail the load if it
    /// is still the current Servo attempt, regardless of how often the
    /// tick watchdog pushed `load_deadline` forward in the meantime.
    fn servo_hard_deadline_reached(&mut self, tab_id: TabId, seq: u64) {
        let still_loading = self.tab_uis.get(&tab_id).is_some_and(|t| {
            t.seq == seq && t.mode == TabMode::Loading && t.active_engine == Some(EngineKind::Servo)
        });
        if !still_loading {
            return;
        }
        servo_watchdog_forget(tab_id, seq);
        self.fail_engine_with_toast(
            tab_id,
            seq,
            EngineKind::Servo,
            FailureKind::Timeout,
            format!(
                "Servo không phản hồi sau trần cứng ({} giây tải + {} giây gia hạn)",
                self.settings.load_timeout_secs,
                SERVO_WATCHDOG_GRACE.as_secs()
            ),
        );
    }

    /// `handle_engine_failure` plus the user-visible fallback
    /// announcement (`input::toast_engine_fallback`): after the chain
    /// advances, toast the host, the failed engine, the reason and
    /// the engine taking over — or that the chain is exhausted — and
    /// offer the per-host rule button. Stale failures (superseded
    /// attempt, wrong engine) announce nothing, mirroring the guard
    /// inside `handle_engine_failure`.
    fn fail_engine_with_toast(
        &mut self,
        tab_id: TabId,
        seq: u64,
        engine: EngineKind,
        kind: FailureKind,
        message: String,
    ) {
        let was_current = self.tab_uis.get(&tab_id).is_some_and(|t| {
            t.seq == seq
                && t.active_engine == Some(engine)
                && matches!(
                    t.mode,
                    TabMode::Loading | TabMode::WebKit | TabMode::Servo | TabMode::Cef
                )
        });
        self.handle_engine_failure(tab_id, seq, engine, kind, message.clone());
        if !was_current || self.shutting_down {
            return;
        }
        // Whatever the chain landed on: a different active engine is
        // the fallback taking over; `Failed` (no active engine) is
        // the exhausted chain. Anything else (tab closed mid-failure)
        // has nothing to announce.
        let next = self.tab_uis.get(&tab_id).and_then(|t| match t.mode {
            TabMode::Failed => Some(None),
            TabMode::Loading | TabMode::WebKit | TabMode::Servo | TabMode::Cef => {
                t.active_engine.filter(|e| *e != engine).map(Some)
            }
            _ => None,
        });
        if let Some(next) = next {
            self.toast_engine_fallback(tab_id, engine, &message, next);
        }
    }

    /// Next candidate the fallback chain will try after the engine
    /// currently being started synchronously fails, if any.
    /// `advance_fallback` already advanced `next_candidate` past the
    /// engine being started, so this is a plain peek.
    fn peek_next_candidate(&self, tab_id: TabId) -> Option<EngineKind> {
        self.tab_uis
            .get(&tab_id)
            .and_then(|t| t.candidates.get(t.next_candidate).copied())
    }

    fn cleanup_started_viewport(&mut self, tab_id: TabId) {
        if let Some(tab) = self.tab_uis.get_mut(&tab_id) {
            if let Some(vp) = tab.viewport.take() {
                tab.page.remove(vp.widget());
            }
        }
    }

    // ------------------------------------------------------------------ Servo

    pub(super) fn start_servo(
        &mut self,
        tab_id: TabId,
        seq: u64,
        url: &str,
        timeout_secs: u64,
    ) -> Result<(), (FailureKind, String)> {
        let Some(rc) = self.me.upgrade() else {
            return Err((FailureKind::Other, "ứng dụng đang đóng".to_string()));
        };
        let (width, height) = self.content_viewport_size();
        let vp = Viewport::new(
            &rc,
            tab_id,
            "Đang khởi động nhân Servo (headless WebDriver)…",
            width,
            height,
        );
        let active = self.tabs.active_id() == Some(tab_id);
        // Derive the hard deadline from the deadline `start_engine`
        // recorded for this attempt, before anything can extend it.
        let hard_deadline_delay = servo_hard_deadline_delay(
            self.tab_uis
                .get(&tab_id)
                .and_then(|t| t.load_deadline)
                .map(|d| d.saturating_duration_since(Instant::now())),
            timeout_secs,
        );
        {
            let Some(tab) = self.tab_uis.get_mut(&tab_id) else {
                return Err((FailureKind::Other, "tab đã đóng".to_string()));
            };
            tab.page.add_overlay(vp.widget());
            vp.widget().show_all();
            vp.set_loading(true);
            tab.viewport = Some(vp);
            tab.servo_tx = None;
            tab.servo_pid = None;
            tab.servo_back = false;
            tab.servo_forward = false;
        }
        // Navigation may have started from the address entry, the engine
        // picker or a fallback; in every case keyboard focus belongs in
        // the page, not the address bar. No-ops for a background tab.
        self.focus_viewport_tab(tab_id);
        let log_dir = self.paths.logs_dir();
        let _ = std::fs::create_dir_all(&log_dir);
        let servo_bin = self.engines.servo_bin.clone();
        let ui_tx = self.ui_tx.clone();
        let result = spawn_servo_worker(
            tab_id,
            seq,
            servo_bin,
            log_dir,
            width,
            height,
            url.to_string(),
            Duration::from_secs(timeout_secs.max(1)),
            active,
            move |env| {
                let _ = ui_tx.send(UiEvent::Servo(env));
            },
        );
        dbg_log!(
            "[dbg] spawn_servo_worker result={:?}",
            result.as_ref().map(|_| ()).map_err(|e| e.clone())
        );
        match result {
            Ok(()) => {
                // Fresh attempt: no grace consumed yet, and a fixed hard
                // deadline that no watchdog extension can move.
                servo_watchdog_forget(tab_id, seq);
                schedule_servo_hard_deadline(self.me.clone(), tab_id, seq, hard_deadline_delay, 5);
                Ok(())
            }
            Err(msg) => {
                self.cleanup_started_viewport(tab_id);
                let message = format!("không tạo được luồng Servo: {msg}");
                // Synchronous failure: `advance_fallback` starts the
                // next candidate after this returns and toasts over
                // anything shown now, so announce deferred.
                let next = self.peek_next_candidate(tab_id);
                self.toast_engine_fallback_deferred(
                    tab_id,
                    EngineKind::Servo,
                    message.clone(),
                    next,
                );
                Err((FailureKind::ProcessCrash, message))
            }
        }
    }

    fn forget_servo(&mut self, tab_id: TabId, seq: u64) {
        if let Some(pid) = self.servo_by_seq.remove(&(tab_id, seq)) {
            self.servo_pids.remove(&pid);
        }
    }

    pub(super) fn handle_servo_event(&mut self, env: ServoEnvelope) {
        let tab_id = env.tab_id;
        dbg_log!(
            "[dbg] servo event tab={tab_id} {:?}",
            std::mem::discriminant(&env.event)
        );
        match env.event {
            ServoEvent::Ready { seq, tx, pid } => {
                let current = self
                    .tab_uis
                    .get(&tab_id)
                    .is_some_and(|t| t.seq == seq && t.active_engine == Some(EngineKind::Servo));
                if !current {
                    let _ = tx.send(ServoCmd::Shutdown);
                    return;
                }
                // The tab may have been selected (or deselected) while the
                // worker was starting, when `set_tab_foreground` /
                // `set_tab_background` had no channel to send on yet. Sync
                // the worker's active flag with reality now, otherwise a
                // tab selected during startup never paints frames.
                let _ = tx.send(ServoCmd::Active(self.tabs.active_id() == Some(tab_id)));
                // Same startup race for size: `start_servo` captured the
                // content size before the viewport was allocated (often
                // the 1100×700 fallback), and any `on_content_resized`
                // during startup found no `servo_tx` to send on — and
                // its dedupe (`last_content_size`) means it will not
                // re-send the same size later. Without this the engine
                // could render at the fallback aspect indefinitely and
                // the viewport letterboxed every frame. The worker
                // queues this behind the initial navigation and applies
                // it before the first screenshot it serves from the
                // command loop; its aspect verification covers a rect
                // Servo drops.
                let (width, height) = self.content_viewport_size();
                let _ = tx.send(ServoCmd::Resize { width, height });
                // A zoom level remembered from another engine (or an
                // earlier Servo session on this tab) applies from the
                // start. Servo zoom is a window-rect change, so it
                // survives navigation and needs no load-end re-apply
                // the way CEF's CSS zoom does.
                let zoom = stored_zoom_level(tab_id);
                if (zoom - 1.0).abs() > f64::EPSILON {
                    let _ = tx.send(ServoCmd::Zoom { level: zoom });
                }
                if let Some(tab) = self.tab_uis.get_mut(&tab_id) {
                    tab.servo_tx = Some(tx);
                    tab.servo_pid = Some(pid);
                }
                self.servo_pids.insert(pid);
                self.servo_by_seq.insert((tab_id, seq), pid);
                // Selected while the worker was starting: the selection
                // could not focus a viewport that focus handling had not
                // reached yet. Grab now, unless the user is typing in the
                // address entry.
                if self.tabs.active_id() == Some(tab_id) && !self.addr.has_focus() {
                    self.focus_viewport_tab(tab_id);
                }
            }
            ServoEvent::Frame { seq, png } => {
                self.servo_frame(tab_id, seq, &png);
            }
            ServoEvent::Loaded {
                seq,
                url,
                title,
                can_back,
                can_forward,
            } => {
                let current = self
                    .tab_uis
                    .get(&tab_id)
                    .is_some_and(|t| t.seq == seq && t.active_engine == Some(EngineKind::Servo));
                if !current {
                    return;
                }
                let stale_blank = self
                    .tab_uis
                    .get(&tab_id)
                    .is_some_and(|t| is_stale_blank(&t.url, t.mode, &url));
                if stale_blank {
                    // Servo never left about:blank: count it as a load
                    // failure so the fallback chain tries the next engine
                    // instead of presenting a blank page as loaded.
                    self.fail_engine_with_toast(
                        tab_id,
                        seq,
                        EngineKind::Servo,
                        FailureKind::LoadError,
                        "Servo vẫn ở about:blank, không tải được trang đích".to_string(),
                    );
                    return;
                }
                servo_watchdog_forget(tab_id, seq);
                if let Some(tab) = self.tab_uis.get_mut(&tab_id) {
                    tab.servo_back = can_back;
                    tab.servo_forward = can_forward;
                    if let Some(vp) = &tab.viewport {
                        vp.set_loading(false);
                    }
                }
                // Deliberately no focus grab here: focus was directed at
                // the viewport when the load started / the tab was
                // selected, and grabbing on load completion would steal
                // the keyboard from a user already typing the next
                // address while this page finished loading.
                self.on_engine_loaded(tab_id, seq, EngineKind::Servo, &url, &title);
            }
            ServoEvent::Meta {
                seq,
                url,
                title,
                can_back,
                can_forward,
            } => {
                let state = self.tab_uis.get(&tab_id).and_then(|t| {
                    if t.seq == seq && t.active_engine == Some(EngineKind::Servo) {
                        Some(t.mode)
                    } else {
                        None
                    }
                });
                let Some(mode) = state else { return };
                if self
                    .tab_uis
                    .get(&tab_id)
                    .is_some_and(|t| is_stale_blank(&t.url, t.mode, &url))
                {
                    // Do not let the initial about:blank overwrite the
                    // target URL while the first load is still running.
                    return;
                }
                if let Some(tab) = self.tab_uis.get_mut(&tab_id) {
                    tab.servo_back = can_back;
                    tab.servo_forward = can_forward;
                }
                self.sync_back_forward(tab_id);
                if mode == TabMode::Loading {
                    // Still on the first load: update the live address/title
                    // without marking the page as loaded yet.
                    self.update_meta_live(tab_id, seq, EngineKind::Servo, Some(&url), Some(&title));
                } else {
                    // A link click or back/forward inside Servo changed the
                    // page: persist URL/title and record history if needed.
                    self.on_engine_loaded(tab_id, seq, EngineKind::Servo, &url, &title);
                }
            }
            ServoEvent::FindResult {
                seq,
                found,
                index,
                total,
            } => {
                let current = self
                    .tab_uis
                    .get(&tab_id)
                    .is_some_and(|t| t.seq == seq && t.active_engine == Some(EngineKind::Servo));
                if current {
                    self.set_find_status(tab_id, &servo_find_status(found, index, total));
                }
            }
            ServoEvent::EvalResult { seq, id, result } => {
                // Page snapshot/restore answers route to the shell;
                // anything else is logged (behind `SHADOW_DEBUG`, the
                // result may carry page data) so an eval sent through
                // `servo_eval` is never silently dropped while debugging.
                if id.starts_with("shadow-snapshot:") || id.starts_with("shadow-restore:") {
                    let text = match &result {
                        Ok(Value::String(s)) => Some(s.clone()),
                        Ok(other) => Some(other.to_string()),
                        Err(_) => None,
                    };
                    self.eval_result(tab_id, &id, text.as_deref());
                } else {
                    dbg_log!("[shadow] Servo eval '{id}' (seq {seq}): {result:?}");
                }
            }
            ServoEvent::Failed { seq, kind, message } => {
                servo_watchdog_forget(tab_id, seq);
                self.forget_servo(tab_id, seq);
                self.fail_engine_with_toast(
                    tab_id,
                    seq,
                    EngineKind::Servo,
                    kind,
                    format!("Servo: {message}"),
                );
            }
            ServoEvent::Exited { seq } => {
                servo_watchdog_forget(tab_id, seq);
                self.forget_servo(tab_id, seq);
                let still_current = self.tab_uis.get(&tab_id).is_some_and(|t| {
                    t.seq == seq
                        && t.active_engine == Some(EngineKind::Servo)
                        && matches!(t.mode, TabMode::Loading | TabMode::Servo)
                });
                if still_current {
                    self.fail_engine_with_toast(
                        tab_id,
                        seq,
                        EngineKind::Servo,
                        FailureKind::ProcessCrash,
                        "tiến trình Servo đã thoát".to_string(),
                    );
                }
            }
        }
    }

    fn servo_frame(&mut self, tab_id: TabId, seq: u64, png: &[u8]) {
        let valid = self.tab_uis.get(&tab_id).is_some_and(|t| {
            t.seq == seq && t.active_engine == Some(EngineKind::Servo) && t.viewport.is_some()
        });
        if !valid || png.is_empty() {
            return;
        }
        let loader = gdk_pixbuf::PixbufLoader::new();
        if loader.write(png).is_err() || loader.close().is_err() {
            return;
        }
        let Some(pb) = loader.pixbuf() else { return };
        let dims = (pb.width().max(1) as u32, pb.height().max(1) as u32);
        if let Some(tab) = self.tab_uis.get(&tab_id) {
            if tab.seq != seq {
                return;
            }
            if let Some(vp) = &tab.viewport {
                vp.dims.set(dims);
                vp.set_pixbuf(pb);
                vp.hide_placeholder();
                vp.set_loading(tab.loading);
            }
        }
    }

    /// One find step in the tab's Servo page. The worker runs a
    /// TreeWalker + Selection script (Servo has no `window.find`);
    /// the outcome comes back as `ServoEvent::FindResult` and lands
    /// in the find bar's status line. Returns `false` when the worker
    /// channel does not exist yet (still starting), mirroring
    /// `cef_find`. Wiring note: `input::run_find`/`find_supported`
    /// still treat Servo as unsupported — pointing those at this
    /// method (and `clear_find` at `servo_find_clear`) is the
    /// remaining step, outside this file.
    // Until input.rs points its Servo arms here (see doc above).
    #[allow(dead_code)]
    pub(super) fn servo_find(
        &mut self,
        tab_id: TabId,
        query: &str,
        backwards: bool,
        fresh: bool,
    ) -> bool {
        let Some(tx) = self.tab_uis.get(&tab_id).and_then(|t| t.servo_tx.clone()) else {
            return false;
        };
        tx.send(ServoCmd::Find {
            query: query.to_string(),
            backwards,
            fresh,
        })
        .is_ok()
    }

    /// Clear the selection a Servo find step left in the page.
    // Until input.rs points its Servo arms here (see doc above).
    #[allow(dead_code)]
    pub(super) fn servo_find_clear(&mut self, tab_id: TabId) {
        if let Some(tx) = self.tab_uis.get(&tab_id).and_then(|t| t.servo_tx.clone()) {
            let _ = tx.send(ServoCmd::FindClear);
        }
    }

    /// Zoom the tab's Servo page. CSS `zoom` does not change layout
    /// in Servo, so the worker zooms via the window rect (engine
    /// renders at content/level, viewport scales the frame up) —
    /// real layout zoom that survives navigation. Returns `false`
    /// when the worker channel does not exist yet, mirroring
    /// `cef_set_zoom`; `input::apply_zoom` still needs its Servo arm
    /// pointed here (outside this file).
    // Until input.rs points its Servo arms here (see doc above).
    #[allow(dead_code)]
    pub(super) fn servo_set_zoom(&mut self, tab_id: TabId, level: f64) -> bool {
        let Some(tx) = self.tab_uis.get(&tab_id).and_then(|t| t.servo_tx.clone()) else {
            return false;
        };
        tx.send(ServoCmd::Zoom { level }).is_ok()
    }

    /// Run JS in the tab's Servo page; the result is logged by the
    /// `EvalResult` handler. Escape hatch mirroring the CEF helper's
    /// `eval`, for callers that need page state find/zoom do not cover.
    // Until input.rs points its Servo arms here (see doc above).
    #[allow(dead_code)]
    pub(super) fn servo_eval(&mut self, tab_id: TabId, id: &str, script: &str) -> bool {
        let Some(tx) = self.tab_uis.get(&tab_id).and_then(|t| t.servo_tx.clone()) else {
            return false;
        };
        tx.send(ServoCmd::Eval {
            id: id.to_string(),
            script: script.to_string(),
        })
        .is_ok()
    }

    // -------------------------------------------------------------------- CEF

    pub(super) fn start_cef(
        &mut self,
        tab_id: TabId,
        seq: u64,
        url: &str,
    ) -> Result<(), (FailureKind, String)> {
        if let Err((kind, message)) = self.ensure_cef_helper() {
            let next = self.peek_next_candidate(tab_id);
            self.toast_engine_fallback_deferred(
                tab_id,
                EngineKind::Chromium,
                message.clone(),
                next,
            );
            return Err((kind, message));
        }
        let Some(rc) = self.me.upgrade() else {
            return Err((FailureKind::Other, "ứng dụng đang đóng".to_string()));
        };
        let (width, height) = self.content_viewport_size();
        let visible = self.tabs.active_id() == Some(tab_id);
        let cef_id = self.next_cef_id;
        self.next_cef_id = self.next_cef_id.wrapping_add(1).max(1);
        let vp = Viewport::new(
            &rc,
            tab_id,
            "Đang khởi động nhân Chromium (CEF)…",
            width,
            height,
        );
        {
            let Some(tab) = self.tab_uis.get_mut(&tab_id) else {
                return Err((FailureKind::Other, "tab đã đóng".to_string()));
            };
            tab.page.add_overlay(vp.widget());
            vp.widget().show_all();
            vp.set_loading(true);
            tab.viewport = Some(vp);
            tab.cef_id = Some(cef_id);
        }
        // Focus belongs in the page when this tab is active; no-ops for a
        // background tab. The helper-side focus flag is (re)sent after
        // `create_tab` below / in `cef_on_ready`, once the browser exists.
        self.focus_viewport_tab(tab_id);
        if self.cef_ready {
            let res = match &self.cef {
                Some(cef) => cef
                    .create_tab(cef_id, url, width, height, visible)
                    .map_err(|e| e.to_string()),
                None => Err("helper CEF chưa sẵn sàng".to_string()),
            };
            match res {
                Ok(()) => {
                    self.cef_tabs.insert(cef_id, tab_id);
                    if visible {
                        if let Some(cef) = &self.cef {
                            let _ = cef.focus(cef_id, true);
                        }
                    }
                    Ok(())
                }
                Err(e) => {
                    if let Some(tab) = self.tab_uis.get_mut(&tab_id) {
                        tab.cef_id = None;
                    }
                    self.cleanup_started_viewport(tab_id);
                    self.drop_cef_helper();
                    let message = format!("không tạo được tab CEF: {e}");
                    let next = self.peek_next_candidate(tab_id);
                    self.toast_engine_fallback_deferred(
                        tab_id,
                        EngineKind::Chromium,
                        message.clone(),
                        next,
                    );
                    Err((FailureKind::ProcessCrash, message))
                }
            }
        } else {
            self.cef_pending.push(CefPending {
                cef_id,
                tab_id,
                seq,
                url: url.to_string(),
                width,
                height,
                visible,
            });
            Ok(())
        }
    }

    fn ensure_cef_helper(&mut self) -> Result<(), (FailureKind, String)> {
        // A settings change asks for a new helper config; only rebuild when no
        // other tab currently needs the old helper.
        if self.cef_restart_pending && self.cef.is_some() && self.cef_tabs.is_empty() {
            self.drop_cef_helper();
        }
        if let Some(cef) = &self.cef {
            if cef.is_alive() {
                return Ok(());
            }
            // Dead helper: discard it and start fresh below.
            self.drop_cef_helper();
        }
        // CEF profile lives in the durable profile, not the cache:
        // cookies/logins must survive cache cleaners and a
        // symlinked ~/.cache. `ensure` migrated any legacy
        // cache-side profile here by copy.
        let cache_dir = self.paths.cef_profile_root();
        let _ = std::fs::create_dir_all(&cache_dir);
        let extensions = if self.settings.extensions_enabled {
            self.settings.extension_dirs.clone()
        } else {
            Vec::new()
        };
        let config = CefConfig::from_engine_paths(
            &self.engines,
            &cache_dir,
            self.settings.cef_renderer_limit,
            extensions,
        );
        let ui_tx = self.ui_tx.clone();
        match CefEngine::spawn(&config, move |ev| {
            let _ = ui_tx.send(UiEvent::Cef(ev));
        }) {
            Ok(engine) => {
                self.cef = Some(engine);
                self.cef_ready = false;
                self.cef_restart_pending = false;
                Ok(())
            }
            Err(e) => Err((
                FailureKind::ProcessCrash,
                format!("không khởi động được helper CEF: {e}"),
            )),
        }
    }

    fn drop_cef_helper(&mut self) {
        if let Some(mut cef) = self.cef.take() {
            cef.shutdown();
        }
        self.cef_ready = false;
        self.cef_pending.clear();
        self.cef_tabs.clear();
        self.cef_restart_pending = false;
    }

    pub(super) fn maybe_shutdown_idle_cef(&mut self) {
        let in_use = !self.cef_pending.is_empty()
            || !self.cef_tabs.is_empty()
            || self.tab_uis.values().any(|t| {
                t.active_engine == Some(EngineKind::Chromium)
                    && matches!(t.mode, TabMode::Loading | TabMode::Cef)
                    && t.cef_id.is_some()
            });
        if in_use {
            return;
        }
        if self.cef.is_some() || self.cef_ready || self.cef_restart_pending {
            self.drop_cef_helper();
        }
    }

    fn cef_tab_lookup(&self, cef_id: u64) -> Option<(TabId, u64)> {
        let tab_id = *self.cef_tabs.get(&cef_id)?;
        let tab = self.tab_uis.get(&tab_id)?;
        if tab.cef_id != Some(cef_id) {
            return None;
        }
        Some((tab_id, tab.seq))
    }

    /// One find step in the tab's CEF page via `window.find` (see
    /// `cef_find_expr`). The found/not-found result comes back as an
    /// `eval_result` with id `CEF_FIND_EVAL_ID`. Returns `false` when
    /// the helper is not ready or the tab has no CEF browser yet.
    pub(super) fn cef_find(&mut self, tab_id: TabId, query: &str, backwards: bool) -> bool {
        if !self.cef_ready {
            return false;
        }
        let (Some(uid), Some(cef)) = (self.tab_uis.get(&tab_id).and_then(|t| t.cef_id), &self.cef)
        else {
            return false;
        };
        cef.eval(uid, CEF_FIND_EVAL_ID, &cef_find_expr(query, backwards))
            .is_ok()
    }

    /// Clear the selection a CEF find step left in the page.
    pub(super) fn cef_find_clear(&mut self, tab_id: TabId) {
        if !self.cef_ready {
            return;
        }
        if let (Some(uid), Some(cef)) =
            (self.tab_uis.get(&tab_id).and_then(|t| t.cef_id), &self.cef)
        {
            let _ = cef.eval(uid, "shadow-find-clear", cef_find_clear_expr());
        }
    }

    /// Zoom the tab's CEF page via CSS `zoom` (see `cef_zoom_expr`).
    pub(super) fn cef_set_zoom(&mut self, tab_id: TabId, level: f64) -> bool {
        if !self.cef_ready {
            return false;
        }
        let (Some(uid), Some(cef)) = (self.tab_uis.get(&tab_id).and_then(|t| t.cef_id), &self.cef)
        else {
            return false;
        };
        cef.eval(uid, "shadow-zoom", &cef_zoom_expr(level)).is_ok()
    }

    pub(super) fn handle_cef_event(&mut self, event: CefEvent) {
        match event {
            CefEvent::Frame {
                tab,
                width,
                height,
                dirty,
                bgra,
            } => self.cef_frame(tab, width, height, &dirty, &bgra),
            CefEvent::Event(value) => self.cef_json_event(&value),
            CefEvent::Eof => self.handle_cef_eof("helper CEF đã thoát bất thường"),
            CefEvent::ProtocolError(msg) => {
                eprintln!("[shadow] lỗi giao thức CEF: {msg}");
            }
        }
    }

    fn cef_frame(&mut self, cef_id: u64, width: u32, height: u32, dirty: &[[u32; 4]], bgra: &[u8]) {
        if width == 0 || height == 0 {
            return;
        }
        let Some((tab_id, _seq)) = self.cef_tab_lookup(cef_id) else {
            return;
        };
        let active = self.tabs.active_id() == Some(tab_id);
        let Some(tab) = self.tab_uis.get(&tab_id) else {
            return;
        };
        if tab.cef_id != Some(cef_id) || tab.active_engine != Some(EngineKind::Chromium) {
            return;
        }
        let Some(vp) = &tab.viewport else { return };
        // Background CEF tabs only paint their first frame; active tabs
        // paint every frame the helper sends. The helper forces a
        // full-frame paint when a tab becomes visible again, so the
        // persistent buffer never shows stale background pixels.
        if !active && vp.has_frame() {
            return;
        }
        vp.apply_bgra_frame(width, height, dirty, bgra);
        vp.hide_placeholder();
    }

    fn cef_json_event(&mut self, value: &Value) {
        let kind = value.get("event").and_then(Value::as_str).unwrap_or("");
        let tab_uid = value.get("tab").and_then(Value::as_u64);
        match kind {
            "ready" => self.cef_on_ready(),
            "created" => {}
            "closed" => {
                if let Some(uid) = tab_uid {
                    self.cef_tabs.remove(&uid);
                }
            }
            "fullscreen" => {
                let on = value
                    .get("fullscreen")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                self.set_html_fullscreen(on);
            }
            "load_start" | "url" => {
                let url = value.get("url").and_then(Value::as_str).unwrap_or("");
                if let Some((tab_id, seq)) = tab_uid.and_then(|uid| self.cef_tab_lookup(uid)) {
                    let stale_blank = self
                        .tab_uis
                        .get(&tab_id)
                        .is_some_and(|t| is_stale_blank(&t.url, t.mode, url));
                    if !url.trim().is_empty() && !stale_blank {
                        self.update_meta_live(tab_id, seq, EngineKind::Chromium, Some(url), None);
                    }
                }
            }
            "title" => {
                let title = value.get("title").and_then(Value::as_str).unwrap_or("");
                if let Some((tab_id, seq)) = tab_uid.and_then(|uid| self.cef_tab_lookup(uid)) {
                    if !title.trim().is_empty() {
                        self.update_meta_live(tab_id, seq, EngineKind::Chromium, None, Some(title));
                    }
                }
            }
            "loading_state" => {
                let can_back = value
                    .get("can_back")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let can_forward = value
                    .get("can_forward")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if let Some((tab_id, seq)) = tab_uid.and_then(|uid| self.cef_tab_lookup(uid)) {
                    if let Some(tab) = self.tab_uis.get_mut(&tab_id) {
                        if tab.seq == seq {
                            tab.engine_back = can_back;
                            tab.engine_forward = can_forward;
                        }
                    }
                    self.sync_back_forward(tab_id);
                    self.refresh_tab_chrome(tab_id);
                    self.sync_chrome();
                }
            }
            "load_end" => {
                let url = value.get("url").and_then(Value::as_str).unwrap_or("");
                if let Some((tab_id, seq)) = tab_uid.and_then(|uid| self.cef_tab_lookup(uid)) {
                    if self
                        .tab_uis
                        .get(&tab_id)
                        .is_some_and(|t| is_stale_blank(&t.url, t.mode, url))
                    {
                        // Initial about:blank finished before the real
                        // navigation: keep Loading (and the watchdog) so
                        // the target load or fallback can still happen.
                        return;
                    }
                    let title = self
                        .tab_uis
                        .get(&tab_id)
                        .map(|t| {
                            if t.title == "Đang tải…" || t.seq != seq {
                                String::new()
                            } else {
                                t.title.clone()
                            }
                        })
                        .unwrap_or_default();
                    if let Some(tab) = self.tab_uis.get_mut(&tab_id) {
                        if tab.seq == seq {
                            tab.loading = false;
                            tab.load_deadline = None;
                            if let Some(vp) = &tab.viewport {
                                vp.set_loading(false);
                            }
                        }
                    }
                    self.on_engine_loaded(tab_id, seq, EngineKind::Chromium, url, &title);
                    // CSS zoom does not survive navigation; re-apply
                    // the level the user set on this tab.
                    let zoom = stored_zoom_level(tab_id);
                    if (zoom - 1.0).abs() > f64::EPSILON {
                        self.cef_set_zoom(tab_id, zoom);
                    }
                }
            }
            "load_error" => {
                let code = value.get("code").and_then(Value::as_i64).unwrap_or(0);
                if code == -3 {
                    // ERR_ABORTED: navigation was superseded or stopped.
                    return;
                }
                let error = value.get("error").and_then(Value::as_str).unwrap_or("");
                let url = value.get("url").and_then(Value::as_str).unwrap_or("");
                if let Some((tab_id, seq)) = tab_uid.and_then(|uid| self.cef_tab_lookup(uid)) {
                    self.fail_engine_with_toast(
                        tab_id,
                        seq,
                        EngineKind::Chromium,
                        FailureKind::LoadError,
                        format!("{error} (mã {code}) {url}"),
                    );
                }
            }
            "crashed" => {
                let status = value.get("status").and_then(Value::as_i64).unwrap_or(0);
                let code = value.get("code").and_then(Value::as_i64).unwrap_or(0);
                let error = value.get("error").and_then(Value::as_str).unwrap_or("");
                if let Some((tab_id, seq)) = tab_uid.and_then(|uid| self.cef_tab_lookup(uid)) {
                    self.fail_engine_with_toast(
                        tab_id,
                        seq,
                        EngineKind::Chromium,
                        FailureKind::ProcessCrash,
                        format!("renderer CEF kết thúc (status {status}, mã {code}): {error}"),
                    );
                }
            }
            "jsdialog" => {
                let message = value.get("message").and_then(Value::as_str).unwrap_or("");
                if !message.is_empty() {
                    self.toast(format!("Hộp thoại trang: {}", truncate_chars(message, 90)));
                }
            }
            "error" => {
                let error = value.get("error").and_then(Value::as_str).unwrap_or("");
                if error.contains("CreateBrowser failed") {
                    if let Some((tab_id, seq)) = tab_uid.and_then(|uid| self.cef_tab_lookup(uid)) {
                        self.fail_engine_with_toast(
                            tab_id,
                            seq,
                            EngineKind::Chromium,
                            FailureKind::ProcessCrash,
                            format!("CEF không tạo được browser: {error}"),
                        );
                    }
                } else {
                    eprintln!("[shadow] CEF báo lỗi: {error}");
                }
            }
            "fatal" => {
                let error = value.get("error").and_then(Value::as_str).unwrap_or("");
                eprintln!("[shadow] CEF fatal: {error}");
                self.handle_cef_eof("helper CEF gặp lỗi nghiêm trọng");
            }
            "eval_result" => {
                // Find steps and page snapshot/restore report back to
                // the UI; zoom/clear evals are fire-and-forget.
                // DevTools-shaped result:
                // { "result": { "result": { "type": "boolean",
                // "value": true } } }.
                let eval_id = value.get("id").and_then(Value::as_str).unwrap_or("");
                if eval_id.starts_with("shadow-snapshot:") || eval_id.starts_with("shadow-restore:")
                {
                    if let Some((tab_id, _seq)) = tab_uid.and_then(|uid| self.cef_tab_lookup(uid)) {
                        let text = value["result"]["result"]
                            .get("value")
                            .and_then(Value::as_str)
                            .map(str::to_string);
                        self.eval_result(tab_id, eval_id, text.as_deref());
                    }
                } else if eval_id == CEF_FIND_EVAL_ID {
                    if let Some((tab_id, _seq)) = tab_uid.and_then(|uid| self.cef_tab_lookup(uid)) {
                        let found = value.get("ok").and_then(Value::as_bool) == Some(true)
                            && value["result"]["result"]
                                .get("value")
                                .and_then(Value::as_bool)
                                == Some(true);
                        self.set_find_status(
                            tab_id,
                            if found {
                                "Đã tìm thấy"
                            } else {
                                "Không tìm thấy"
                            },
                        );
                    }
                }
            }
            "visibility" | "pong" | "shutdown_complete" => {}
            _ => {}
        }
    }

    fn cef_on_ready(&mut self) {
        self.cef_ready = true;
        let pending = std::mem::take(&mut self.cef_pending);
        let mut failures: Vec<(TabId, u64, String)> = Vec::new();
        let mut focus_after: Vec<u64> = Vec::new();
        for p in pending {
            let still = self.tab_uis.get(&p.tab_id).is_some_and(|t| {
                t.seq == p.seq
                    && t.cef_id == Some(p.cef_id)
                    && t.active_engine == Some(EngineKind::Chromium)
            });
            if !still {
                continue;
            }
            // `p.visible` was captured when the create was queued and is
            // only kept in sync by foreground/background transitions; the
            // tab may have been selected or deselected since. Trust the
            // current active tab for both visibility and focus, so a tab
            // selected while the helper was starting gets focus and one
            // deselected in the meantime does not steal it.
            let visible_now = self.tabs.active_id() == Some(p.tab_id);
            let res = match &self.cef {
                Some(cef) => cef
                    .create_tab(p.cef_id, &p.url, p.width, p.height, visible_now)
                    .map_err(|e| e.to_string()),
                None => Err("helper CEF chưa sẵn sàng".to_string()),
            };
            match res {
                Ok(()) => {
                    self.cef_tabs.insert(p.cef_id, p.tab_id);
                    if visible_now {
                        focus_after.push(p.cef_id);
                    }
                }
                Err(e) => failures.push((p.tab_id, p.seq, e)),
            }
        }
        if let Some(cef) = &self.cef {
            for uid in &focus_after {
                let _ = cef.focus(*uid, true);
            }
        }
        // Same startup race as Servo Ready: a tab selected while its CEF
        // create was queued still needs the GTK side of focus, unless the
        // user is typing in the address entry.
        if !self.addr.has_focus() {
            for uid in focus_after {
                if let Some(tab_id) = self.cef_tabs.get(&uid).copied() {
                    self.focus_viewport_tab(tab_id);
                }
            }
        }
        for (tab_id, seq, err) in failures {
            self.fail_engine_with_toast(
                tab_id,
                seq,
                EngineKind::Chromium,
                FailureKind::ProcessCrash,
                format!("không tạo được tab CEF: {err}"),
            );
        }
    }

    fn handle_cef_eof(&mut self, reason: &str) {
        if self.shutting_down {
            return;
        }
        self.drop_cef_helper();
        let mut targets: Vec<(TabId, u64)> = Vec::new();
        for tab in self.tab_uis.values() {
            if tab.active_engine == Some(EngineKind::Chromium)
                && matches!(tab.mode, TabMode::Loading | TabMode::Cef)
                && (tab.cef_id.is_some() || tab.loading)
            {
                targets.push((tab.id, tab.seq));
            }
        }
        // Pending tabs were already cleared by drop_cef_helper; tabs that only
        // had a pending create still have `active_engine == Chromium` and a
        // `cef_id`, so the scan above catches them too.
        targets.sort_unstable();
        targets.dedup();
        for (tab_id, seq) in targets {
            self.fail_engine_with_toast(
                tab_id,
                seq,
                EngineKind::Chromium,
                FailureKind::ProcessCrash,
                reason.to_string(),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_blank_only_while_loading_a_web_url() {
        // Initial about:blank of a web navigation: stale, must not be
        // treated as the loaded page (focus/watchdog/fallback depend on
        // the tab staying in Loading).
        assert!(is_stale_blank(
            "https://example.com/",
            TabMode::Loading,
            "about:blank"
        ));
        assert!(is_stale_blank("https://example.com/", TabMode::Loading, ""));
        // Already loaded: a later about:blank is a real navigation.
        assert!(!is_stale_blank(
            "https://example.com/",
            TabMode::Servo,
            "about:blank"
        ));
        assert!(!is_stale_blank(
            "https://example.com/",
            TabMode::Cef,
            "about:blank"
        ));
        // The target itself is blank/internal: not stale.
        assert!(!is_stale_blank(
            "about:blank",
            TabMode::Loading,
            "about:blank"
        ));
        // Real reported URL: not stale.
        assert!(!is_stale_blank(
            "https://example.com/",
            TabMode::Loading,
            "https://example.com/"
        ));
    }

    #[test]
    fn viewport_focus_applies_to_loaded_and_loading_servo_cef() {
        // Already-loaded pages selected by the user: the core v0.1.4 case.
        assert!(viewport_focus_applies(
            TabMode::Servo,
            Some(EngineKind::Servo),
            true,
            true
        ));
        assert!(viewport_focus_applies(
            TabMode::Cef,
            Some(EngineKind::Chromium),
            true,
            true
        ));
        // Selected before the first load finished.
        assert!(viewport_focus_applies(
            TabMode::Loading,
            Some(EngineKind::Servo),
            true,
            true
        ));
        assert!(viewport_focus_applies(
            TabMode::Loading,
            Some(EngineKind::Chromium),
            true,
            true
        ));
        // Background tabs never steal focus.
        assert!(!viewport_focus_applies(
            TabMode::Servo,
            Some(EngineKind::Servo),
            false,
            true
        ));
        assert!(!viewport_focus_applies(
            TabMode::Cef,
            Some(EngineKind::Chromium),
            false,
            true
        ));
        // No viewport (released / not yet installed): nothing to focus.
        assert!(!viewport_focus_applies(
            TabMode::Servo,
            Some(EngineKind::Servo),
            true,
            false
        ));
        // Other modes/engines fall through to their own focus handling.
        assert!(!viewport_focus_applies(
            TabMode::WebKit,
            Some(EngineKind::WebKit),
            true,
            true
        ));
        assert!(!viewport_focus_applies(
            TabMode::Loading,
            Some(EngineKind::WebKit),
            true,
            true
        ));
        assert!(!viewport_focus_applies(TabMode::Internal, None, true, true));
        assert!(!viewport_focus_applies(TabMode::Asleep, None, true, true));
        assert!(!viewport_focus_applies(TabMode::Failed, None, true, true));
        // Mode/engine mismatch (mid-fallback): do not focus a stale page.
        assert!(!viewport_focus_applies(
            TabMode::Servo,
            Some(EngineKind::Chromium),
            true,
            true
        ));
        assert!(!viewport_focus_applies(
            TabMode::Cef,
            Some(EngineKind::Servo),
            true,
            true
        ));
    }

    #[test]
    fn cef_find_expr_escapes_the_query() {
        assert_eq!(
            cef_find_expr("hello", false),
            "window.find(\"hello\", false, false, true, false, true, false)"
        );
        assert_eq!(
            cef_find_expr("hello", true),
            "window.find(\"hello\", false, true, true, false, true, false)"
        );
        // Quotes/backslashes/newlines in the query stay inside the
        // JSON string literal instead of breaking the script.
        let expr = cef_find_expr("a\"b\\c\nd", false);
        assert!(expr.contains(r#""a\"b\\c\nd""#), "expr: {expr}");
        assert_eq!(
            cef_zoom_expr(1.25),
            "document.documentElement.style.zoom = \"1.25\"; true"
        );
    }

    #[test]
    fn servo_find_status_shows_position() {
        assert_eq!(servo_find_status(true, 2, 3), "2/3 kết quả");
        assert_eq!(servo_find_status(true, 1, 1), "1/1 kết quả");
        assert_eq!(servo_find_status(false, 0, 0), "Không tìm thấy");
        // A script error reports found=false even if a stale total
        // came back; never show a position for a failed step.
        assert_eq!(servo_find_status(false, 0, 5), "Không tìm thấy");
    }

    #[test]
    fn servo_watchdog_graces_once_then_fails() {
        assert_eq!(servo_watchdog_action(false), ServoWatchdogAction::GraceOnce);
        assert_eq!(servo_watchdog_action(true), ServoWatchdogAction::Fail);
    }

    #[test]
    fn servo_watchdog_marker_is_per_attempt() {
        // Unique ids so parallel tests cannot collide on the thread-local.
        let (tab, seq) = (9_001, 41);
        servo_watchdog_forget(tab, seq);
        assert!(
            servo_watchdog_mark_graced(tab, seq),
            "first mark grants grace"
        );
        assert!(
            !servo_watchdog_mark_graced(tab, seq),
            "second mark must not grant another grace"
        );
        // A new attempt (next seq) gets its own single grace.
        assert!(servo_watchdog_mark_graced(tab, seq + 1));
        servo_watchdog_forget(tab, seq);
        servo_watchdog_forget(tab, seq + 1);
        assert!(
            servo_watchdog_mark_graced(tab, seq),
            "forgotten attempt resets"
        );
        servo_watchdog_forget(tab, seq);
    }

    #[test]
    fn servo_hard_deadline_is_bounded() {
        // Recorded deadline remaining + one grace + slack.
        assert_eq!(
            servo_hard_deadline_delay(Some(Duration::from_secs(42)), 20),
            Duration::from_secs(42 + 25 + 2)
        );
        // No recorded deadline: timeout + Servo extra + grace + slack.
        assert_eq!(
            servo_hard_deadline_delay(None, 20),
            Duration::from_secs(20 + 22 + 25 + 2)
        );
        // Timeout is clamped to at least one second.
        assert_eq!(
            servo_hard_deadline_delay(None, 0),
            Duration::from_secs(1 + 22 + 25 + 2)
        );
        // Even an already-expired deadline yields a finite delay.
        assert_eq!(
            servo_hard_deadline_delay(Some(Duration::ZERO), 20),
            Duration::from_secs(25 + 2)
        );
    }
}
