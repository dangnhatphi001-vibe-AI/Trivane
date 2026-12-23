//! Dedicated worker thread for one Servo tab.
//!
//! The thread owns the `ServoSession` (one headless `servoshell` process in
//! its own process group). UI commands arrive over a standard channel; frames
//! and lifecycle events are posted back to the GTK main loop through a
//! `glib::Sender`. When the worker ends, dropping the session kills the whole
//! process group so an unused Servo tab holds no RAM.

use std::path::PathBuf;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use shadow_core::health::FailureKind;

use crate::engines::servo::{webdriver_key_for_char, ServoError, ServoSession};

#[derive(Debug)]
pub enum ServoCmd {
    Shot,
    Click {
        x: i32,
        y: i32,
        button: u8,
    },
    Move {
        x: i32,
        y: i32,
    },
    /// A WebDriver key value (single character or `\u{E...}` codepoint).
    Key(String),
    KeyCombo {
        key: String,
        ctrl: bool,
        alt: bool,
        shift: bool,
    },
    Text(String),
    Scroll {
        dx: f64,
        dy: f64,
        /// Pointer position for nested-scroller targeting.
        x: i32,
        y: i32,
    },
    Navigate {
        url: String,
        timeout: Duration,
    },
    Back,
    Forward,
    Reload,
    Resize {
        width: u32,
        height: u32,
    },
    /// Run JS in the page (`execute/sync`); the JSON result (or the
    /// WebDriver error) comes back as [`ServoEvent::EvalResult`] with
    /// the same `id`. This is the escape hatch the CEF adapter already
    /// had through its helper protocol.
    Eval {
        id: String,
        script: String,
    },
    /// One find-in-page step. Servo has no `window.find` (verified
    /// against the bundled servoshell: `typeof window.find` is
    /// `undefined`), so the worker runs a TreeWalker + Selection
    /// script instead — see `SERVO_FIND_SCRIPT`. `fresh` starts a new
    /// search for `query`; otherwise it steps from the current match,
    /// wrapping around. The outcome arrives as
    /// [`ServoEvent::FindResult`].
    Find {
        query: String,
        backwards: bool,
        fresh: bool,
    },
    /// Clear the selection/state a [`ServoCmd::Find`] step left behind.
    FindClear,
    /// Zoom the page to `level` (1.0 = 100%). CSS `zoom` is a no-op in
    /// Servo (the property is stored but layout does not change), so
    /// zoom is done with the window rect instead: the engine renders
    /// at `content_size / level` CSS pixels and the GTK viewport
    /// scales that frame up to the allocation, which is exactly how
    /// browser zoom behaves (smaller CSS viewport, media queries
    /// respond, click mapping already inverts the frame scale).
    /// Survives navigation, unlike a CSS property. See
    /// `effective_size` for the clamps.
    Zoom {
        level: f64,
    },
    Active(bool),
    Shutdown,
}

#[derive(Debug)]
pub enum ServoEvent {
    Ready {
        seq: u64,
        tx: mpsc::Sender<ServoCmd>,
        pid: u32,
    },
    Frame {
        seq: u64,
        png: Vec<u8>,
    },
    Loaded {
        seq: u64,
        url: String,
        title: String,
        can_back: bool,
        can_forward: bool,
    },
    Meta {
        seq: u64,
        url: String,
        title: String,
        can_back: bool,
        can_forward: bool,
    },
    /// Result of a [`ServoCmd::Eval`], echoing its `id`.
    EvalResult {
        seq: u64,
        id: String,
        result: Result<serde_json::Value, String>,
    },
    /// Result of a [`ServoCmd::Find`] step: 1-based `index` of the
    /// selected match out of `total` (both 0 when nothing matched).
    FindResult {
        seq: u64,
        found: bool,
        index: u32,
        total: u32,
    },
    Exited {
        seq: u64,
    },
    Failed {
        seq: u64,
        kind: FailureKind,
        message: String,
    },
}

#[derive(Debug)]
pub struct ServoEnvelope {
    pub tab_id: u64,
    pub event: ServoEvent,
}

fn error_kind(err: &ServoError) -> FailureKind {
    match err {
        ServoError::Timeout(_) | ServoError::Http(408, _) | ServoError::Http(504, _) => {
            FailureKind::Timeout
        }
        ServoError::Spawn(_) | ServoError::NotReady(_) | ServoError::Exited(_) => {
            FailureKind::ProcessCrash
        }
        ServoError::Io(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
            ) =>
        {
            FailureKind::Timeout
        }
        ServoError::Io(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::ConnectionReset
            ) =>
        {
            FailureKind::ProcessCrash
        }
        ServoError::Http(code, msg) => {
            // WebDriver reports script/page-load timeouts as HTTP 500 with a
            // "timeout" error code in the body.
            if *code >= 500 && msg.to_ascii_lowercase().contains("timeout") {
                FailureKind::Timeout
            } else {
                FailureKind::LoadError
            }
        }
        _ => FailureKind::LoadError,
    }
}

/// Launch a Servo worker thread. Returns an error only if the thread cannot be
/// created; engine failures are reported asynchronously through `out`.
#[allow(clippy::too_many_arguments)]
pub fn spawn_servo_worker<F>(
    tab_id: u64,
    seq: u64,
    servo_bin: PathBuf,
    log_dir: PathBuf,
    width: u32,
    height: u32,
    initial_url: String,
    load_timeout: Duration,
    active: bool,
    out: F,
) -> Result<(), String>
where
    F: Fn(ServoEnvelope) + Send + 'static,
{
    thread::Builder::new()
        .name(format!("servo-{tab_id}"))
        .spawn(move || {
            run_worker(
                tab_id,
                seq,
                servo_bin,
                log_dir,
                width,
                height,
                initial_url,
                load_timeout,
                active,
                out,
            )
        })
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[allow(clippy::too_many_arguments)]
fn run_worker<F>(
    tab_id: u64,
    seq: u64,
    servo_bin: PathBuf,
    log_dir: PathBuf,
    width: u32,
    height: u32,
    initial_url: String,
    load_timeout: Duration,
    active: bool,
    out: F,
) where
    F: Fn(ServoEnvelope),
{
    let send = |event: ServoEvent| {
        out(ServoEnvelope { tab_id, event });
    };

    let session = match ServoSession::launch(&servo_bin, &log_dir, width, height, load_timeout) {
        Ok(session) => session,
        Err(err) => {
            send(ServoEvent::Failed {
                seq,
                kind: error_kind(&err),
                message: err.to_string(),
            });
            return;
        }
    };

    let (tx, rx) = mpsc::channel::<ServoCmd>();
    send(ServoEvent::Ready {
        seq,
        tx,
        pid: session.pid(),
    });

    // Initial navigation.
    let (mut last_url, mut last_title) = match do_navigate(&session, &initial_url, load_timeout) {
        Ok(pair) => pair,
        Err((kind, message)) => {
            send(ServoEvent::Failed { seq, kind, message });
            send(ServoEvent::Exited { seq });
            return;
        }
    };
    // Approximate the in-tab history stack so back/forward buttons can be
    // enabled accurately without extra WebDriver round-trips.
    let mut hist_pos: u32 = 1;
    let mut hist_len: u32 = 1;
    send(ServoEvent::Loaded {
        seq,
        url: last_url.clone(),
        title: last_title.clone(),
        can_back: false,
        can_forward: false,
    });

    // Idle-CPU policy. A Servo screenshot is the frame pipeline (software
    // render + PNG encode; measured on PhiShadow's i3-4350 at ~50-80ms
    // for 1280x800 and ~125-140ms for 1920x1080), so the old fixed 520ms
    // periodic interval capped animation/video at ~2fps — the main
    // perceived Servo lag — while polling unconditionally would burn a
    // core on static pages and queue input behind in-flight screenshots.
    // Instead the periodic interval adapts to the measured shot cost
    // (see `adaptive_shot_base`) and:
    //  - background tabs block on the command channel (zero wakeups);
    //  - active tabs wake only at the next meta/screenshot deadline or on
    //    a command, never on a fixed tick;
    //  - screenshot and meta intervals back off (x2) while the frame /
    //    URL+title stay unchanged, and reset on any input, navigation or
    //    observed change, so typing/clicks/loads stay responsive;
    //  - identical frames are not re-sent (saves the GTK PNG decode).
    let mut active = active;
    let mut dirty = true;
    let mut force_frame = true;
    let mut hover_shot = false;
    let mut hover_due: Option<Instant> = None;
    let mut pending_move: Option<(i32, i32)> = None;
    let mut last_move_sent = Instant::now() - MOVE_MIN_GAP;
    let mut last_shot_start = Instant::now() - Duration::from_secs(10);
    // Measured screenshot cost (EMA), seeded mid-range; drives pacing.
    let mut shot_cost = Duration::from_millis(80);
    let mut shot_not_before = Instant::now();
    let mut shot_interval = SHOT_BASE;
    let mut next_shot_due = Instant::now() + SHOT_BASE;
    let mut meta_interval = META_BASE;
    let mut next_meta_due = Instant::now() + META_BASE;
    // (len, hash) of the last frame sent/seen — enough to dedupe without
    // holding (and cloning) a second copy of a ~0.5MiB PNG.
    let mut last_frame: Option<(usize, u64)> = None;
    let mut key_buf: Vec<String> = Vec::new();
    // Engine viewport size we want Servo at. The launch-time
    // `--window-size` flag or a `Resize` can be clamped/ignored by Servo,
    // so the size
    // is verified against each screenshot's aspect and re-issued a bounded
    // number of times per distinct size. Without this a single dropped
    // rect left the engine rendering at the wrong aspect indefinitely
    // (the UI dedupes resizes, so it never re-sends the same size), and
    // the viewport had to letterbox a permanently mismatched frame.
    // `content_size` is the GTK allocation in UI pixels; `desired_size`
    // is what the engine is actually asked for, i.e. the content size
    // divided by the zoom level (see `ServoCmd::Zoom`). Keeping both
    // means a Resize while zoomed — or a Zoom after a Resize — always
    // recomputes the rect from the pair, and the screenshot-aspect
    // verification below compares against the zoomed size instead of
    // fighting it back to the unzoomed one.
    let mut content_size = normalize_size(width, height);
    let mut zoom_level = 1.0f64;
    let mut desired_size = effective_size(content_size, zoom_level);
    let mut resize_pending = false;
    let mut resize_retries = MAX_RESIZE_RETRIES;

    loop {
        // Sleep until the nearest deadline; a command wakes us immediately.
        let mut cmds: Vec<ServoCmd> = Vec::new();
        if active {
            let now = Instant::now();
            let mut wake = next_shot_due.min(next_meta_due);
            if dirty || hover_shot {
                wake =
                    wake.min((last_shot_start + urgent_shot_gap(shot_cost)).max(shot_not_before));
            }
            if let Some(due) = hover_due {
                wake = wake.min(due);
            }
            if pending_move.is_some() {
                wake = wake.min(last_move_sent + MOVE_MIN_GAP);
            }
            match rx.recv_timeout(wake.saturating_duration_since(now)) {
                Ok(cmd) => cmds.push(cmd),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
        } else {
            // Background: no periodic work at all, block until a command.
            match rx.recv() {
                Ok(cmd) => cmds.push(cmd),
                Err(_) => break,
            }
        }
        while let Ok(cmd) = rx.try_recv() {
            cmds.push(cmd);
            if cmds.len() >= 256 {
                break;
            }
        }
        let cmds = merge_scrolls(cmds);
        let superseded = superseded_flags(&cmds);

        let mut stop = false;
        for (idx, cmd) in cmds.into_iter().enumerate() {
            if superseded[idx] {
                continue;
            }
            match cmd {
                ServoCmd::Shutdown => {
                    stop = true;
                    break;
                }
                ServoCmd::Active(a) => {
                    active = a;
                    if a {
                        dirty = true;
                        force_frame = true;
                        shot_interval = SHOT_BASE;
                        meta_interval = META_BASE;
                        next_shot_due = Instant::now() + SHOT_BASE;
                        next_meta_due = Instant::now() + META_BASE;
                    } else {
                        pending_move = None;
                        hover_due = None;
                        hover_shot = false;
                    }
                }
                ServoCmd::Shot => {
                    dirty = true;
                    force_frame = true;
                }
                ServoCmd::Click { x, y, button } => {
                    pending_move = None;
                    let _ = session.pointer_click(x, y, button);
                    dirty = true;
                    shot_interval = SHOT_BASE;
                    meta_interval = META_BASE;
                    next_meta_due = next_meta_due.min(Instant::now() + META_AFTER_INPUT);
                }
                ServoCmd::Move { x, y } => {
                    // Coalesced/throttled below; only the latest position
                    // matters, and hover repaint is debounced.
                    pending_move = Some((x, y));
                }
                ServoCmd::Key(value) => {
                    key_buf.push(value);
                    dirty = true;
                    shot_interval = SHOT_BASE;
                    meta_interval = META_BASE;
                    next_meta_due = next_meta_due.min(Instant::now() + META_AFTER_INPUT);
                }
                ServoCmd::KeyCombo {
                    key,
                    ctrl,
                    alt,
                    shift,
                } => {
                    flush_keys(&session, &mut key_buf);
                    let mut actions: Vec<(bool, String)> = Vec::new();
                    if ctrl {
                        actions.push((true, "\u{E009}".to_string()));
                    }
                    if alt {
                        actions.push((true, "\u{E00A}".to_string()));
                    }
                    if shift {
                        actions.push((true, "\u{E008}".to_string()));
                    }
                    actions.push((true, key.clone()));
                    actions.push((false, key));
                    if shift {
                        actions.push((false, "\u{E008}".to_string()));
                    }
                    if alt {
                        actions.push((false, "\u{E00A}".to_string()));
                    }
                    if ctrl {
                        actions.push((false, "\u{E009}".to_string()));
                    }
                    let _ = session.send_key_actions(&actions);
                    dirty = true;
                    shot_interval = SHOT_BASE;
                    meta_interval = META_BASE;
                    next_meta_due = next_meta_due.min(Instant::now() + META_AFTER_INPUT);
                }
                ServoCmd::Text(text) => {
                    for ch in text.chars() {
                        key_buf.push(webdriver_key_for_char(ch));
                    }
                    // Repaint promptly so typed characters show up in the
                    // page instead of waiting for the periodic screenshot.
                    dirty = true;
                    shot_interval = SHOT_BASE;
                    meta_interval = META_BASE;
                    next_meta_due = next_meta_due.min(Instant::now() + META_AFTER_INPUT);
                }
                ServoCmd::Scroll { dx, dy, x, y } => {
                    // Servo's WebDriver has no wheel action; scroll
                    // through script. Target the scrollable ancestor
                    // under the pointer (nested scrollers), smooth
                    // behaviour for the Chrome-like glide; fall back
                    // to the window. No DOM wheel event is produced
                    // — known Servo limit.
                    let script = "var el=document.elementFromPoint(arguments[2],arguments[3]);                        while(el&&el!==document.body){var st=getComputedStyle(el);                        if((st.overflowY==='auto'||st.overflowY==='scroll')&&el.scrollHeight>el.clientHeight)break;                        el=el.parentElement;}                        var t=(el&&el!==document.body)?el:window;                        t.scrollBy({left:arguments[0],top:arguments[1],behavior:'smooth'});                        return window.scrollY;";
                    let _ = session.execute_sync(
                        script,
                        vec![
                            serde_json::json!(dx),
                            serde_json::json!(dy),
                            serde_json::json!(x),
                            serde_json::json!(y),
                        ],
                    );
                    dirty = true;
                    shot_interval = SHOT_BASE;
                }
                ServoCmd::Navigate { url, timeout } => {
                    flush_keys(&session, &mut key_buf);
                    match do_navigate(&session, &url, timeout) {
                        Ok((new_url, new_title)) => {
                            last_url = new_url.clone();
                            last_title = new_title.clone();
                            hist_pos = hist_pos.saturating_add(1);
                            hist_len = hist_pos;
                            send(ServoEvent::Loaded {
                                seq,
                                url: new_url,
                                title: new_title,
                                can_back: hist_pos > 1,
                                can_forward: hist_pos < hist_len,
                            });
                        }
                        Err((kind, message)) => {
                            send(ServoEvent::Failed { seq, kind, message });
                        }
                    }
                    dirty = true;
                    force_frame = true;
                    shot_interval = SHOT_BASE;
                    meta_interval = META_BASE;
                    next_shot_due = Instant::now() + SHOT_BASE;
                    next_meta_due = Instant::now() + META_BASE;
                }
                ServoCmd::Back => {
                    flush_keys(&session, &mut key_buf);
                    if session.back().is_ok() {
                        if hist_pos > 1 {
                            hist_pos -= 1;
                        }
                        refresh_meta(
                            &session,
                            seq,
                            &send,
                            &mut last_url,
                            &mut last_title,
                            hist_pos > 1,
                            hist_pos < hist_len,
                        );
                        dirty = true;
                        shot_interval = SHOT_BASE;
                        meta_interval = META_BASE;
                        next_meta_due = Instant::now() + META_BASE;
                    }
                }
                ServoCmd::Forward => {
                    flush_keys(&session, &mut key_buf);
                    if session.forward().is_ok() {
                        if hist_pos < hist_len {
                            hist_pos += 1;
                        }
                        refresh_meta(
                            &session,
                            seq,
                            &send,
                            &mut last_url,
                            &mut last_title,
                            hist_pos > 1,
                            hist_pos < hist_len,
                        );
                        dirty = true;
                        shot_interval = SHOT_BASE;
                        meta_interval = META_BASE;
                        next_meta_due = Instant::now() + META_BASE;
                    }
                }
                ServoCmd::Reload => {
                    flush_keys(&session, &mut key_buf);
                    if session.reload().is_ok() {
                        refresh_meta(
                            &session,
                            seq,
                            &send,
                            &mut last_url,
                            &mut last_title,
                            hist_pos > 1,
                            hist_pos < hist_len,
                        );
                        dirty = true;
                        shot_interval = SHOT_BASE;
                        meta_interval = META_BASE;
                        next_meta_due = Instant::now() + META_BASE;
                    }
                }
                ServoCmd::Resize { width, height } => {
                    content_size = normalize_size(width, height);
                    let size = effective_size(content_size, zoom_level);
                    if size != desired_size {
                        desired_size = size;
                        resize_retries = MAX_RESIZE_RETRIES;
                    }
                    // Apply even when the size is unchanged: a repeated
                    // Resize is the UI explicitly asking again, and the
                    // previous attempt may have failed/been ignored.
                    // Failure is remembered and retried before the next
                    // screenshot instead of being silently dropped.
                    resize_pending = session.set_window_rect(size.0, size.1).is_err();
                    dirty = true;
                    force_frame = true;
                    shot_interval = SHOT_BASE;
                }
                ServoCmd::Eval { id, script } => {
                    flush_keys(&session, &mut key_buf);
                    // WebDriver script is a function body: shell snapshot
                    // scripts are IIFEs for completion-value engines and
                    // need an explicit return here or Servo yields null.
                    let script = if script.trim_start().starts_with('(') {
                        format!("return {script}")
                    } else {
                        script
                    };
                    let result = session
                        .execute_sync(&script, vec![])
                        .map_err(|err| err.to_string());
                    send(ServoEvent::EvalResult { seq, id, result });
                    dirty = true;
                    force_frame = true;
                    shot_interval = SHOT_BASE;
                }
                ServoCmd::Find {
                    query,
                    backwards,
                    fresh,
                } => {
                    flush_keys(&session, &mut key_buf);
                    // Query travels as a WebDriver argument, never
                    // interpolated into the script, so quotes or
                    // backslashes in it cannot break out.
                    let value = session.execute_sync(
                        SERVO_FIND_SCRIPT,
                        vec![
                            serde_json::json!(query),
                            serde_json::json!(backwards),
                            serde_json::json!(fresh),
                        ],
                    );
                    let (found, index, total) = match &value {
                        Ok(v) => (
                            v.get("found").and_then(|f| f.as_bool()) == Some(true),
                            v.get("index").and_then(|i| i.as_u64()).unwrap_or(0) as u32,
                            v.get("total").and_then(|t| t.as_u64()).unwrap_or(0) as u32,
                        ),
                        Err(_) => (false, 0, 0),
                    };
                    send(ServoEvent::FindResult {
                        seq,
                        found,
                        index,
                        total,
                    });
                    // The selection/scroll the script just made must
                    // show up promptly, not at the next periodic shot.
                    dirty = true;
                    force_frame = true;
                    shot_interval = SHOT_BASE;
                }
                ServoCmd::FindClear => {
                    let _ = session.execute_sync(SERVO_FIND_CLEAR_SCRIPT, vec![]);
                    dirty = true;
                    force_frame = true;
                    shot_interval = SHOT_BASE;
                }
                ServoCmd::Zoom { level } => {
                    zoom_level = normalize_zoom(level);
                    let size = effective_size(content_size, zoom_level);
                    if size != desired_size {
                        desired_size = size;
                        resize_retries = MAX_RESIZE_RETRIES;
                    }
                    // Same apply-and-remember-failure policy as Resize.
                    resize_pending = session.set_window_rect(size.0, size.1).is_err();
                    dirty = true;
                    force_frame = true;
                    shot_interval = SHOT_BASE;
                }
            }
        }
        if stop {
            break;
        }

        flush_keys(&session, &mut key_buf);

        // Flush the latest pointer position at most every MOVE_MIN_GAP;
        // motion floods would otherwise queue stale moves (and clicks
        // behind them) on slow WebDriver round-trips.
        let now = Instant::now();
        if active && pending_move.is_some() && now.duration_since(last_move_sent) >= MOVE_MIN_GAP {
            let (x, y) = pending_move.take().unwrap();
            let _ = session.pointer_move(x, y);
            last_move_sent = Instant::now();
            // Debounce hover repaint: one shot once the pointer pauses,
            // not a screenshot stream while it keeps moving.
            hover_due = Some(Instant::now() + HOVER_SHOT_DELAY);
        }
        if hover_due.is_some_and(|due| Instant::now() >= due) {
            hover_due = None;
            hover_shot = true;
        }

        // Poll URL/title so link clicks and SPA transitions update the UI.
        // Backs off while unchanged; when fully settled, piggyback on the
        // next screenshot wake instead of waking separately.
        let now = Instant::now();
        if active && now >= next_meta_due {
            if meta_interval >= META_MAX
                && next_shot_due > now
                && next_shot_due - now <= Duration::from_millis(600)
            {
                next_meta_due = next_shot_due;
            } else {
                match session.current_url() {
                    Ok(url) => {
                        let title = session.title().unwrap_or_default();
                        if url != last_url || title != last_title {
                            last_url = url.clone();
                            last_title = title.clone();
                            send(ServoEvent::Meta {
                                seq,
                                url,
                                title,
                                can_back: hist_pos > 1,
                                can_forward: hist_pos < hist_len,
                            });
                            meta_interval = META_BASE;
                            shot_interval = SHOT_BASE;
                            dirty = true;
                        } else {
                            meta_interval = backoff(meta_interval, META_MAX);
                        }
                    }
                    Err(_) => {
                        meta_interval = backoff(meta_interval, META_MAX);
                    }
                }
                next_meta_due = Instant::now() + meta_interval;
            }
        }

        let now = Instant::now();
        let periodic = now >= next_shot_due;
        // Urgent (input-driven) shots are paced from the previous shot's
        // *start*, not its completion: the old completion+50ms rule added
        // a fixed 50ms of dead time after every ~130ms screenshot, capping
        // scroll repaint well below what the pipeline can do.
        let urgent = (dirty || hover_shot)
            && now >= last_shot_start + urgent_shot_gap(shot_cost)
            && now >= shot_not_before;
        if active && (periodic || urgent) {
            let was_dirty = dirty;
            let shot_start = Instant::now();
            last_shot_start = shot_start;
            // A window-rect request that failed earlier gets its bounded
            // retry right before the shot that would show the result.
            if resize_pending && resize_retries > 0 {
                resize_retries -= 1;
                resize_pending = session
                    .set_window_rect(desired_size.0, desired_size.1)
                    .is_err();
            }
            match session.screenshot_png() {
                Ok(png) => {
                    // Verify Servo actually adopted the requested size:
                    // compare aspects (not pixels, so a DPR-scaled shot
                    // still passes). A mismatch means the rect was ignored
                    // or clamped to something else — re-issue it a bounded
                    // number of times, then accept the frame; the viewport
                    // letterboxes it undistorted either way. The frame is
                    // still sent below, so the page never blanks for this.
                    let mut retry_resize = false;
                    if resize_retries > 0 {
                        if let Some(frame_size) = png_dimensions(&png) {
                            if aspect_mismatch(desired_size, frame_size) {
                                resize_retries -= 1;
                                resize_pending = session
                                    .set_window_rect(desired_size.0, desired_size.1)
                                    .is_err();
                                retry_resize = true;
                            }
                        }
                    }
                    shot_cost = ema_shot_cost(shot_cost, shot_start.elapsed());
                    let fingerprint = (png.len(), frame_hash(&png));
                    let changed = last_frame != Some(fingerprint);
                    last_frame = Some(fingerprint);
                    if changed || force_frame {
                        // Moved, not cloned: the fingerprint above is all
                        // the dedupe state we keep.
                        send(ServoEvent::Frame { seq, png });
                    }
                    dirty = false;
                    hover_shot = false;
                    force_frame = false;
                    if changed || was_dirty {
                        // Animation / async load / fresh input: stay fast
                        // until a periodic shot proves the page static.
                        // Interval is measured from shot start so the
                        // render time itself counts toward the frame budget.
                        shot_interval = adaptive_shot_base(shot_cost);
                        next_shot_due = shot_start + shot_interval;
                    } else if periodic {
                        shot_interval = backoff(shot_interval, SHOT_MAX);
                        next_shot_due = shot_start + shot_interval;
                    } else {
                        // Hover-only shot of an unchanged frame: keep the
                        // settled periodic schedule untouched.
                        next_shot_due = next_shot_due.max(shot_start + shot_interval);
                    }
                    if retry_resize {
                        // Re-shot once Servo has had a moment to re-layout
                        // at the re-issued size; force the frame through
                        // even if it happens to be byte-identical.
                        dirty = true;
                        force_frame = true;
                        shot_not_before = Instant::now() + RESIZE_RETRY_DELAY;
                        next_shot_due = shot_not_before;
                    }
                }
                Err(_) => {
                    // Retry soon once, then back off: never spin (or keep
                    // hammering a dead session) on a failing screenshot.
                    let delay = if shot_interval <= SHOT_BASE {
                        Duration::from_millis(500)
                    } else {
                        shot_interval
                    };
                    shot_interval = backoff(shot_interval, SHOT_MAX);
                    shot_not_before = Instant::now() + delay;
                    next_shot_due = shot_not_before;
                }
            }
        }
    }

    // Graceful shutdown (DELETE session -> wait -> SIGTERM -> SIGKILL)
    // so Servo flushes cookies to the profile instead of losing the
    // login session to an immediate SIGKILL on drop.
    session.shutdown();
    send(ServoEvent::Exited { seq });
}

/// Initial/reset periodic screenshot interval; once shots are measured,
/// `adaptive_shot_base` takes over. Doubles up to `SHOT_MAX` while frames
/// stay identical, so a static page still settles to one shot per 3s.
const SHOT_BASE: Duration = Duration::from_millis(160);
const SHOT_MAX: Duration = Duration::from_millis(3_000);
/// URL/title poll interval; doubles up to `META_MAX` while unchanged.
const META_BASE: Duration = Duration::from_millis(600);
const META_MAX: Duration = Duration::from_millis(3_000);
/// Minimum gap between forwarded pointer moves.
const MOVE_MIN_GAP: Duration = Duration::from_millis(50);
/// Hover repaint delay after the pointer pauses.
const HOVER_SHOT_DELAY: Duration = Duration::from_millis(100);
/// URL/title re-check delay after a click/key (catches navigations).
const META_AFTER_INPUT: Duration = Duration::from_millis(300);
/// Bounded window-rect re-issues per distinct desired size (failed request
/// or screenshot aspect mismatch). Bounded so a Servo build that ignores
/// the rect entirely costs two extra round-trips, not a resize/shot loop;
/// the viewport letterboxes the mismatched frame undistorted regardless.
const MAX_RESIZE_RETRIES: u32 = 2;
/// Pause between re-issuing a window rect and the verification screenshot,
/// giving Servo time to re-layout at the new size.
const RESIZE_RETRY_DELAY: Duration = Duration::from_millis(300);

fn backoff(current: Duration, max: Duration) -> Duration {
    (current * 2).min(max)
}

/// Periodic interval while frames keep changing, from the measured shot
/// cost: 1.5x the cost (so screenshots use at most ~2/3 of one core),
/// clamped to [100ms, 520ms]. On the target PC that is ~105ms at
/// 1280x800 (~9fps animation) and ~195ms at 1920x1080 (~5fps), versus
/// the old fixed 520ms-from-completion (~1.5-2fps). The 520ms ceiling
/// keeps a pathological page (very slow shots) from getting *more*
/// frequent than the old behaviour.
fn adaptive_shot_base(shot_cost: Duration) -> Duration {
    (shot_cost * 3 / 2).clamp(Duration::from_millis(100), Duration::from_millis(520))
}

/// Minimum start-to-start gap for input-triggered shots: roughly one
/// shot cost, so continuous scrolling repaints as fast as the pipeline
/// allows without queueing stale frames, clamped to [33ms, 120ms] for
/// burst coalescing on fast pages / bounded latency on slow ones.
fn urgent_shot_gap(shot_cost: Duration) -> Duration {
    shot_cost.clamp(Duration::from_millis(33), Duration::from_millis(120))
}

/// EMA of measured shot durations (alpha 1/2: reacts within a couple of
/// frames to a resize or a heavier page, ignores one-off spikes).
fn ema_shot_cost(prev: Duration, sample: Duration) -> Duration {
    (prev + sample) / 2
}

/// FNV-1a over 8-byte chunks; frame dedupe fingerprint (with length).
/// A collision would only skip one repaint of a changed frame, and the
/// next periodic shot would still compare against the same fingerprint
/// of the *new* frame — acceptable for a repaint hint, and identical
/// PNG bytes (the common static case) always match exactly.
fn frame_hash(png: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut chunks = png.chunks_exact(8);
    for chunk in &mut chunks {
        hash ^= u64::from_le_bytes(chunk.try_into().expect("8-byte chunk"));
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    for &byte in chunks.remainder() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Size Servo will actually be asked for. Mirrors the clamp in
/// `ServoSession::launch` / `set_window_rect` (engines/servo.rs) so the
/// desired size, the request and the screenshot-aspect check all agree —
/// comparing against an unclamped 150px-wide request would "mismatch"
/// forever against the 200px frame Servo really renders.
fn normalize_size(width: u32, height: u32) -> (u32, u32) {
    (width.max(200), height.max(160))
}

/// Zoom levels the worker accepts. Mirrors the UI ladder in
/// `app::input` (0.25–5.0); anything outside (or non-finite) clamps
/// instead of producing a nonsensical window rect.
fn normalize_zoom(level: f64) -> f64 {
    if level.is_finite() {
        level.clamp(0.25, 5.0)
    } else {
        1.0
    }
}

/// Largest engine rect a zoom-out may request. Zooming out grows the
/// CSS viewport (content / level), and every screenshot is a software
/// render + PNG encode of that rect, so an uncapped 0.25× on a large
/// window would mean ~5000px frames. Past this box the rect scales
/// down uniformly (aspect preserved), which floors the effective
/// zoom-out instead of exploding frame cost.
const MAX_ENGINE_SIZE: (u32, u32) = (3200, 2400);

/// Engine rect for a GTK content size at a zoom level: content divided
/// by the level, capped to [`MAX_ENGINE_SIZE`], then clamped to the
/// same floor `normalize_size`/`set_window_rect` apply — so at extreme
/// zoom-in on a short window the rect stops at 200×160 and the
/// effective zoom is slightly less than requested, rather than the
/// aspect check chasing a size Servo will never render.
fn effective_size(content: (u32, u32), zoom_level: f64) -> (u32, u32) {
    let level = normalize_zoom(zoom_level);
    let mut w = content.0 as f64 / level;
    let mut h = content.1 as f64 / level;
    let cap = (MAX_ENGINE_SIZE.0 as f64 / w).min(MAX_ENGINE_SIZE.1 as f64 / h);
    if cap < 1.0 {
        w *= cap;
        h *= cap;
    }
    normalize_size(w.round() as u32, h.round() as u32)
}

/// Find-in-page for Servo, which has no `window.find`. Collects
/// case-insensitive matches per text node (a match split across nodes
/// is not found — the same limitation a plain text search has),
/// remembers them on `window.__shadowFind`, selects the current match
/// (the selection is what paints the highlight in the screenshot) and
/// scrolls it to the middle of the viewport. Arguments:
/// `(query, backwards, fresh)`; returns `{found, index, total}` with a
/// 1-based index. Verified live against the bundled servoshell:
/// fresh/next/prev/wrap and scroll-into-view all behave.
const SERVO_FIND_SCRIPT: &str = r#"
var q = arguments[0], back = arguments[1], fresh = arguments[2];
var sel = window.getSelection();
if (!q) {
  if (sel) sel.removeAllRanges();
  delete window.__shadowFind;
  return {found: false, index: 0, total: 0};
}
function collect() {
  var out = [], needle = q.toLowerCase();
  if (!document.body) return out;
  var walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT, null);
  var node;
  while ((node = walker.nextNode()) && out.length < 1000) {
    var parent = node.parentElement;
    if (parent && /^(SCRIPT|STYLE|NOSCRIPT|TEXTAREA)$/.test(parent.tagName)) continue;
    var hay = (node.nodeValue || '').toLowerCase(), at = 0, hit;
    while ((hit = hay.indexOf(needle, at)) >= 0 && out.length < 1000) {
      out.push({n: node, o: hit});
      at = hit + Math.max(1, needle.length);
    }
  }
  return out;
}
var st = window.__shadowFind;
if (fresh || !st || st.q !== q || !st.m.length ||
    !st.m[Math.min(st.idx, st.m.length - 1)].n.isConnected) {
  st = {q: q, m: collect(), idx: back ? -1 : 0};
  window.__shadowFind = st;
}
var total = st.m.length;
if (!total) {
  if (sel) sel.removeAllRanges();
  return {found: false, index: 0, total: 0};
}
st.idx = (fresh || st.idx < 0)
  ? (back ? total - 1 : 0)
  : ((st.idx + (back ? -1 : 1)) % total + total) % total;
var match = st.m[st.idx];
if (!match.n.isConnected) {
  // Page mutated under the stored matches: recollect once and land on
  // the nearest surviving position instead of throwing on a dead node.
  st.m = collect();
  total = st.m.length;
  if (!total) return {found: false, index: 0, total: 0};
  st.idx = Math.min(st.idx, total - 1);
  match = st.m[st.idx];
}
try {
  var range = document.createRange();
  range.setStart(match.n, match.o);
  range.setEnd(match.n, match.o + q.length);
  if (sel) { sel.removeAllRanges(); sel.addRange(range); }
  var el = match.n.parentElement;
  if (el && el.scrollIntoView) {
    try { el.scrollIntoView({block: 'center'}); } catch (e) { el.scrollIntoView(); }
  }
} catch (e) {
  return {found: false, index: 0, total: total};
}
return {found: true, index: st.idx + 1, total: total};
"#;

/// Clear the find selection/state (see [`SERVO_FIND_SCRIPT`]).
const SERVO_FIND_CLEAR_SCRIPT: &str =
    "window.getSelection() && window.getSelection().removeAllRanges(); \
     delete window.__shadowFind; return true;";

/// True when the frame's aspect differs from the desired size's by more
/// than 1% (rounding/DPR scale passes; a dropped or clamped window rect
/// does not).
fn aspect_mismatch(desired: (u32, u32), frame: (u32, u32)) -> bool {
    let (dw, dh) = (desired.0.max(1) as f64, desired.1.max(1) as f64);
    let (fw, fh) = (frame.0.max(1) as f64, frame.1.max(1) as f64);
    ((fw / fh) - (dw / dh)).abs() / (dw / dh) > 0.01
}

/// Pixel size from a PNG's IHDR chunk, without decoding the image.
fn png_dimensions(png: &[u8]) -> Option<(u32, u32)> {
    const SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    if png.len() < 24 || &png[..8] != SIGNATURE || &png[12..16] != b"IHDR" {
        return None;
    }
    let width = u32::from_be_bytes(png[16..20].try_into().ok()?);
    let height = u32::from_be_bytes(png[20..24].try_into().ok()?);
    if width == 0 || height == 0 {
        return None;
    }
    Some((width, height))
}

/// Merge consecutive scrolls into one script call.
fn merge_scrolls(cmds: Vec<ServoCmd>) -> Vec<ServoCmd> {
    let mut merged: Vec<ServoCmd> = Vec::with_capacity(cmds.len());
    for cmd in cmds {
        match (merged.last_mut(), cmd) {
            (
                Some(ServoCmd::Scroll { dx, dy, .. }),
                ServoCmd::Scroll {
                    dx: ndx, dy: ndy, ..
                },
            ) => {
                *dx += ndx;
                *dy += ndy;
            }
            (_, cmd) => merged.push(cmd),
        }
    }
    merged
}

/// Mark moves/resizes superseded by a later move/click/resize in the same
/// batch; executing them would only queue stale WebDriver round-trips.
fn superseded_flags(cmds: &[ServoCmd]) -> Vec<bool> {
    let mut flags = vec![false; cmds.len()];
    let mut seen_move_or_click = false;
    let mut seen_resize = false;
    let mut seen_zoom = false;
    for (i, cmd) in cmds.iter().enumerate().rev() {
        match cmd {
            ServoCmd::Move { .. } => {
                flags[i] = seen_move_or_click;
                seen_move_or_click = true;
            }
            ServoCmd::Click { .. } => seen_move_or_click = true,
            ServoCmd::Resize { .. } => {
                flags[i] = seen_resize;
                seen_resize = true;
            }
            // Only the last zoom in a batch matters; Find steps are
            // never superseded (each one moves the match).
            ServoCmd::Zoom { .. } => {
                flags[i] = seen_zoom;
                seen_zoom = true;
            }
            _ => {}
        }
    }
    flags
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_to_cap() {
        assert_eq!(backoff(SHOT_BASE, SHOT_MAX), Duration::from_millis(320));
        assert_eq!(backoff(Duration::from_millis(2_080), SHOT_MAX), SHOT_MAX);
        assert_eq!(backoff(SHOT_MAX, SHOT_MAX), SHOT_MAX);
    }

    #[test]
    fn adaptive_pacing_from_measured_cost() {
        // 1280x800 on the target PC (~70ms shots) -> ~105ms period.
        assert_eq!(
            adaptive_shot_base(Duration::from_millis(70)),
            Duration::from_millis(105)
        );
        // 1920x1080 (~130ms shots) -> ~195ms period, still >> old 520ms.
        assert_eq!(
            adaptive_shot_base(Duration::from_millis(130)),
            Duration::from_millis(195)
        );
        // Clamps: fast pages don't spin, slow pages don't exceed old rate.
        assert_eq!(
            adaptive_shot_base(Duration::from_millis(10)),
            Duration::from_millis(100)
        );
        assert_eq!(
            adaptive_shot_base(Duration::from_millis(900)),
            Duration::from_millis(520)
        );
        assert_eq!(
            urgent_shot_gap(Duration::from_millis(130)),
            Duration::from_millis(120)
        );
        assert_eq!(
            urgent_shot_gap(Duration::from_millis(10)),
            Duration::from_millis(33)
        );
        assert_eq!(
            ema_shot_cost(Duration::from_millis(80), Duration::from_millis(130)),
            Duration::from_millis(105)
        );
    }

    #[test]
    fn frame_hash_dedupes_identical_frames() {
        let a = vec![7u8; 100_000];
        let mut b = a.clone();
        assert_eq!(frame_hash(&a), frame_hash(&b));
        b[99_999] = 8;
        assert_ne!(frame_hash(&a), frame_hash(&b));
        assert_ne!(frame_hash(b""), frame_hash(b"x"));
    }

    #[test]
    fn superseded_moves_and_resizes() {
        let cmds = vec![
            ServoCmd::Move { x: 1, y: 1 },
            ServoCmd::Move { x: 2, y: 2 },
            ServoCmd::Resize {
                width: 800,
                height: 600,
            },
            ServoCmd::Click {
                x: 2,
                y: 2,
                button: 0,
            },
            ServoCmd::Resize {
                width: 1024,
                height: 768,
            },
            ServoCmd::Move { x: 3, y: 3 },
        ];
        assert_eq!(
            superseded_flags(&cmds),
            vec![true, true, true, false, false, false]
        );
    }

    #[test]
    fn resize_size_normalization_and_aspect_check() {
        // Mirrors the engine clamp so desired/request/frame agree.
        assert_eq!(normalize_size(1100, 700), (1100, 700));
        assert_eq!(normalize_size(150, 100), (200, 160));
        assert_eq!(normalize_size(0, 0), (200, 160));

        // Exact and DPR-scaled frames pass; rounding passes.
        assert!(!aspect_mismatch((1100, 700), (1100, 700)));
        assert!(!aspect_mismatch((1100, 700), (2200, 1400)));
        assert!(!aspect_mismatch((1240, 640), (1239, 641)));
        // QA mismatch: engine stuck at the 1100x700 fallback while the
        // viewport is 1240x640 — must be caught and re-issued.
        assert!(aspect_mismatch((1240, 640), (1100, 700)));
        assert!(aspect_mismatch((1100, 700), (1024, 768)));
    }

    #[test]
    fn png_dimensions_reads_ihdr() {
        let mut png = Vec::new();
        png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        png.extend_from_slice(&13u32.to_be_bytes());
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&1100u32.to_be_bytes());
        png.extend_from_slice(&700u32.to_be_bytes());
        png.extend_from_slice(&[8, 6, 0, 0, 0]);
        assert_eq!(png_dimensions(&png), Some((1100, 700)));
        assert_eq!(png_dimensions(&png[..20]), None, "truncated");
        assert_eq!(png_dimensions(b"not a png at all........"), None);
        assert_eq!(png_dimensions(&[]), None);
    }

    #[test]
    fn zoom_effective_size_divides_content_and_clamps() {
        // 100% is the content size itself.
        assert_eq!(effective_size((1100, 700), 1.0), (1100, 700));
        // Zoom in: engine renders fewer CSS pixels, viewport scales up.
        assert_eq!(effective_size((1100, 700), 2.0), (550, 350));
        assert_eq!(effective_size((1240, 640), 1.25), (992, 512));
        // Zoom out grows the rect, capped uniformly (aspect kept).
        assert_eq!(effective_size((1100, 700), 0.5), (2200, 1400));
        let capped = effective_size((1600, 900), 0.25);
        assert_eq!(capped, (3200, 1800));
        assert!(!aspect_mismatch((1600, 900), capped));
        // Extreme zoom-in stops at the engine floor, like set_window_rect.
        assert_eq!(effective_size((1100, 700), 5.0), (220, 160));
        // Out-of-ladder / non-finite levels clamp instead of exploding.
        assert_eq!(normalize_zoom(100.0), 5.0);
        assert_eq!(normalize_zoom(0.01), 0.25);
        assert_eq!(normalize_zoom(f64::NAN), 1.0);
        assert_eq!(effective_size((1100, 700), f64::INFINITY), (1100, 700));
    }

    #[test]
    fn superseded_zooms_keep_only_the_last() {
        let cmds = vec![
            ServoCmd::Zoom { level: 1.25 },
            ServoCmd::Find {
                query: "x".to_string(),
                backwards: false,
                fresh: true,
            },
            ServoCmd::Zoom { level: 1.5 },
            ServoCmd::Find {
                query: "x".to_string(),
                backwards: false,
                fresh: false,
            },
        ];
        // Find steps are never dropped; the stale zoom is.
        assert_eq!(superseded_flags(&cmds), vec![true, false, false, false]);
    }

    #[test]
    fn find_script_takes_query_as_argument() {
        // The query must arrive via arguments[0], never interpolated,
        // and the script must not rely on window.find (absent in Servo).
        assert!(SERVO_FIND_SCRIPT.contains("arguments[0]"));
        assert!(!SERVO_FIND_SCRIPT.contains("window.find"));
        assert!(SERVO_FIND_CLEAR_SCRIPT.contains("__shadowFind"));
    }

    #[test]
    fn consecutive_scrolls_merge() {
        let merged = merge_scrolls(vec![
            ServoCmd::Scroll {
                dx: 0.0,
                dy: 10.0,
                x: 0,
                y: 0,
            },
            ServoCmd::Scroll {
                dx: 1.0,
                dy: 20.0,
                x: 0,
                y: 0,
            },
            ServoCmd::Shot,
            ServoCmd::Scroll {
                dx: 0.0,
                dy: 5.0,
                x: 0,
                y: 0,
            },
        ]);
        assert_eq!(merged.len(), 3);
        match &merged[0] {
            ServoCmd::Scroll { dx, dy, .. } => assert_eq!((*dx, *dy), (1.0, 30.0)),
            other => panic!("expected merged scroll, got {other:?}"),
        }
    }
}

fn flush_keys(session: &ServoSession, key_buf: &mut Vec<String>) {
    if key_buf.is_empty() {
        return;
    }
    let keys = std::mem::take(key_buf);
    let _ = session.send_keys(&keys);
}

#[allow(clippy::too_many_arguments)]
fn refresh_meta(
    session: &ServoSession,
    seq: u64,
    send: &impl Fn(ServoEvent),
    last_url: &mut String,
    last_title: &mut String,
    can_back: bool,
    can_forward: bool,
) {
    let url = session.current_url().unwrap_or_else(|_| last_url.clone());
    let title = session.title().unwrap_or_else(|_| last_title.clone());
    *last_url = url.clone();
    *last_title = title.clone();
    send(ServoEvent::Meta {
        seq,
        url,
        title,
        can_back,
        can_forward,
    });
}

/// Navigate and classify failures. Servo answers WebDriver `/url` with HTTP
/// 200 even when the page could not load; its generated error page has the
/// title "Error loading page", which we treat as a load failure so the UI can
/// fall back to another engine.
fn do_navigate(
    session: &ServoSession,
    url: &str,
    load_timeout: Duration,
) -> Result<(String, String), (FailureKind, String)> {
    let read_timeout = load_timeout + Duration::from_secs(3);
    session
        .navigate(url, read_timeout)
        .map_err(|err| (error_kind(&err), err.to_string()))?;
    if let Some(error_text) = detect_servo_error_page(session) {
        return Err((FailureKind::LoadError, error_text));
    }
    let final_url = session.current_url().unwrap_or_else(|_| url.to_string());
    if shadow_core::url::is_web_url(url)
        && (final_url.trim().is_empty() || final_url == "about:blank")
    {
        // Navigation silently went nowhere. Reporting this as loaded would
        // overwrite the target URL with about:blank and block fallback.
        return Err((
            FailureKind::LoadError,
            "Servo vẫn ở about:blank, không tải được trang đích".to_string(),
        ));
    }
    let title = session.title().unwrap_or_default();
    Ok((final_url, title))
}

fn detect_servo_error_page(session: &ServoSession) -> Option<String> {
    let script = "return {title: document.title, text: (document.body ? document.body.innerText : '').slice(0, 400)};";
    let value = session.execute_sync(script, vec![]).ok()?;
    let title = value.get("title").and_then(|v| v.as_str()).unwrap_or("");
    if title == "Error loading page" {
        let text = value
            .get("text")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        if text.is_empty() {
            Some("Servo báo lỗi tải trang".to_string())
        } else {
            Some(text.to_string())
        }
    } else {
        None
    }
}
