//! WebKitGTK adapter: a native `WebView` embedded directly in the tab page.
//!
//! Downloads are wired to `storage` here too: the shared `WebContext`'s
//! `download-started` signal creates a real `DownloadItem` row, the
//! destination is chosen under the user's Downloads directory with a
//! sanitised, de-duplicated filename (never overwriting), and
//! progress/finished/failed callbacks update that same row. Nothing is
//! synthesised — byte counts come from `WebKitDownload` itself and a
//! download is only recorded `completed` when the destination file is
//! actually on disk.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use gtk::gio::prelude::FileExt as GioFileExt;
use gtk::prelude::*;
use gtk::{gdk, glib};
use webkit2gtk::{
    CookieAcceptPolicy, CookieManagerExt, CookiePersistentStorage, Download,
    DownloadError as WebKitDownloadError, DownloadExt, FindControllerExt, FindOptions,
    HardwareAccelerationPolicy, LoadEvent, NavigationPolicyDecision, NavigationPolicyDecisionExt,
    NetworkError, PermissionRequestExt, PolicyDecisionExt, PolicyDecisionType, PolicyError,
    ResponsePolicyDecision, ResponsePolicyDecisionExt, SettingsExt, URIRequestExt, URIResponseExt,
    WebContext, WebContextExt, WebProcessTerminationReason, WebView, WebViewExt,
    WebsiteDataManager, WebsiteDataManagerExt,
};

use shadow_core::engine::EngineKind;
use shadow_core::health::FailureKind;
use shadow_core::library::{
    filename_from_url, sanitize_filename, unique_filename, DownloadItem, DownloadState,
    FALLBACK_FILENAME,
};
use shadow_core::scroll::{webkit_supplement, ScrollKind};
use shadow_core::shortcuts::{FocusContext, Modifiers, Shortcut, ShortcutAction, ShortcutRegistry};
use shadow_core::storage::{unix_now, Storage};
use shadow_core::tab::TabId;

use super::input::stored_zoom_level;
use super::{with_app, Action, App, TabMode};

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

thread_local! {
    /// The one shared WebKit context for this process, keyed by the
    /// profile dirs it was built for. Every WebKit tab must share it:
    /// cookies/localStorage live in the context's data manager, so a
    /// per-tab context would mean a per-tab login.
    static WEBKIT_SHARED_CONTEXT: RefCell<Option<((PathBuf, PathBuf, PathBuf), WebContext)>> =
        const { RefCell::new(None) };
}

/// Build (once) the shared WebKit context with an explicit,
/// profile-backed `WebsiteDataManager`.
///
/// This is the fix for "WebKit không lưu đăng nhập": a bare
/// `WebView::new()` uses WebKitGTK's default data manager, whose
/// directories are derived from the program name and whose cookie
/// jar has **no persistent storage** — cookies (logins) lived in
/// memory and died with the process, and site data landed wherever
/// the default manager guessed. Here data goes to
/// `<profile>/engines/webkit`, cache to `<cache>/webkit`, and
/// cookies to a SQLite file inside the profile, so they survive
/// engine switches, sleep/wake and app restarts alike.
pub fn shared_webkit_context(paths: &shadow_core::paths::ShadowPaths) -> WebContext {
    let key = (
        paths.webkit_data_dir(),
        paths.webkit_cache_dir(),
        paths.webkit_cookie_file(),
    );
    WEBKIT_SHARED_CONTEXT.with(|slot| {
        if let Some((known, context)) = &*slot.borrow() {
            if *known == key {
                return context.clone();
            }
        }
        let _ = std::fs::create_dir_all(&key.0);
        let _ = std::fs::create_dir_all(&key.1);
        let manager = WebsiteDataManager::builder()
            .base_data_directory(key.0.to_string_lossy().into_owned())
            .base_cache_directory(key.1.to_string_lossy().into_owned())
            .is_ephemeral(false)
            .build();
        if let Some(cookies) = manager.cookie_manager() {
            cookies
                .set_persistent_storage(&key.2.to_string_lossy(), CookiePersistentStorage::Sqlite);
            // Chrome-like default: accept cookies (including the
            // third-party ones SSO/login flows set). The previous
            // implicit policy plus in-memory jar is what made logins
            // vanish; persistence is the point of the profile.
            cookies.set_accept_policy(CookieAcceptPolicy::Always);
        } else {
            eprintln!("[profile] WebKit không có cookie manager — cookie sẽ không bền");
        }
        let context = WebContext::with_website_data_manager(&manager);
        // Sandbox (bubblewrap) is OFF by default on the webkit2gtk-4.1
        // API and must be enabled before the first web process spawns.
        // Opt-in via SHADOW_WEBKIT_SANDBOX=1 until verified on
        // PhiShadow's PC (downloads, WebRTC/media, DMA-BUF GPU path —
        // see docs/CEF-WEBKIT-P0-2026-12-22.md); flipping the default
        // after that test is a one-line change here. The profile and
        // cache dirs are bound by WebKit itself; Downloads needs an
        // explicit writable path or sandboxed downloads fail.
        if webkit_sandbox_enabled() {
            context.add_path_to_sandbox(&key.0, false);
            context.add_path_to_sandbox(&key.1, false);
            if let Some(home) = std::env::var_os("HOME") {
                let downloads = PathBuf::from(home).join("Downloads");
                let _ = std::fs::create_dir_all(&downloads);
                context.add_path_to_sandbox(&downloads, false);
            }
            context.set_sandbox_enabled(true);
            eprintln!("[profile] WebKit sandbox BẬT (SHADOW_WEBKIT_SANDBOX)");
        }
        *slot.borrow_mut() = Some((key, context.clone()));
        context
    })
}

/// Effective WebKit sandbox switch from the environment.
pub fn webkit_sandbox_enabled() -> bool {
    std::env::var("SHADOW_WEBKIT_SANDBOX")
        .map(|v| matches!(v.trim(), "1" | "on" | "true" | "TRUE"))
        .unwrap_or(false)
}

/// True when `uri` is the WebView's initial blank page rather than the
/// navigation target. A fresh WebView starts on about:blank; its load
/// events must never be mistaken for the target page (that overwrote
/// `tab.url`, cleared the watchdog deadline and blocked fallback).
fn is_initial_blank(uri: &str, target: &str) -> bool {
    (uri.trim().is_empty() || uri == "about:blank") && target != "about:blank"
}

/// True when keyboard focus belongs in this tab's WebView: active tab with
/// a WebView, either already loaded (`WebKit`) or still on its first load
/// (`Loading` with the WebKit engine, e.g. selected before it finished).
/// Other tabs return `false` so callers can fall through (e.g. to
/// `focus_viewport_tab` for Servo/CEF).
/// Find/zoom shortcut for a key pressed inside the WebView, or `None`
/// to let the page have the key. The window-level handler in `mod.rs`
/// only claims Ctrl+T/W/L/R and the Servo/CEF viewport handler never
/// sees WebKit keys (focus is in the native WebView), so without this
/// Ctrl+F / Ctrl++ would fall through to the page and do nothing.
/// `name` is the GDK keyval name (`f`, `G`, `plus`, `KP_Add`, …).
fn webkit_find_zoom_action(
    name: &str,
    ctrl: bool,
    alt: bool,
    shift: bool,
) -> Option<ShortcutAction> {
    use ShortcutAction as S;
    if !ctrl || alt {
        return None;
    }
    Some(match name {
        "f" | "F" => S::FindInPage,
        "g" => S::FindNext,
        "G" => S::FindPrev,
        // Ctrl+= is Ctrl++ on layouts where `+` needs Shift; Chrome
        // zooms in for both. Ctrl+_ is Ctrl+Shift+-, still zoom out.
        "plus" | "equal" | "KP_Add" => S::ZoomIn,
        "minus" | "underscore" | "KP_Subtract" => S::ZoomOut,
        "0" | "KP_0" => S::ZoomReset,
        _ if shift && name.eq_ignore_ascii_case("g") => S::FindPrev,
        _ => return None,
    })
}

/// Browser action bound to this key press while a WebKit page has focus,
/// via the shared shortcut registry in `Page` context — the same lookup
/// the Servo/CEF viewport does (`ui/viewport.rs::page_shortcut_action`,
/// duplicated here because that helper is private to its module).
/// Text-editing chords are never intercepted, so Ctrl+A/C/V/X/Z and
/// word-wise caret movement always reach the page. Ctrl+K is absent on
/// purpose: the palette's capture-phase window controller claims it
/// before the WebView ever sees the key.
fn webkit_page_shortcut_action(name: &str, modifiers: Modifiers) -> Option<ShortcutAction> {
    let shortcut = Shortcut::from_gdk_name(name, modifiers)?;
    if shortcut.is_text_editing() {
        return None;
    }
    static REGISTRY: OnceLock<ShortcutRegistry> = OnceLock::new();
    REGISTRY
        .get_or_init(ShortcutRegistry::chrome_defaults)
        .lookup(FocusContext::Page, shortcut)
}

fn webkit_focus_applies(
    mode: TabMode,
    engine: Option<EngineKind>,
    is_active: bool,
    has_webview: bool,
) -> bool {
    is_active
        && has_webview
        && matches!(
            (mode, engine),
            (TabMode::WebKit, Some(EngineKind::WebKit))
                | (TabMode::Loading, Some(EngineKind::WebKit))
        )
}

/// Retry a WebView focus grab until it is actually drawable, re-validating
/// on every attempt that the tab is still active, still on the same load
/// attempt and still showing the same WebView — so a quick switch away, or
/// the user clicking into the address entry, cancels the steal. Mirrors
/// the Servo/CEF viewport retry in `servo_cef`.
fn schedule_webkit_focus_retry(
    weak: std::rc::Weak<std::cell::RefCell<App>>,
    tab_id: TabId,
    seq: u64,
    view: WebView,
    addr_had_focus: bool,
    attempts_left: u8,
) {
    glib::timeout_add_local_once(Duration::from_millis(16), move || {
        let Some(rc) = weak.upgrade() else { return };
        let still_target = match rc.try_borrow() {
            Ok(app) => {
                let tab_ok = app.tab_uis.get(&tab_id).is_some_and(|t| {
                    t.seq == seq
                        && webkit_focus_applies(
                            t.mode,
                            t.active_engine,
                            app.tabs.active_id() == Some(tab_id),
                            t.webview.is_some(),
                        )
                        && t.webview.as_ref().is_some_and(|v| v == &view)
                });
                let addr_gained_focus = app.addr.has_focus() && !addr_had_focus;
                tab_ok && !addr_gained_focus
            }
            Err(_) => {
                if attempts_left > 0 {
                    schedule_webkit_focus_retry(
                        weak,
                        tab_id,
                        seq,
                        view,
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
        if view.is_drawable() {
            view.grab_focus();
        } else if attempts_left > 0 {
            schedule_webkit_focus_retry(weak, tab_id, seq, view, addr_had_focus, attempts_left - 1);
        }
    });
}

// ---------------------------------------------------------------------------
// Downloads: WebContext `download-started` -> storage `downloads` rows
// ---------------------------------------------------------------------------

/// Progress writes are throttled: at most one storage write per this many
/// new bytes or this much wall time (the panel polls once a second and
/// derives speed from the stored byte counts, so sub-second writes buy
/// nothing). Started/destination/finished/failed always write immediately.
const DOWNLOAD_PROGRESS_MIN_BYTES: u64 = 256 * 1024;
const DOWNLOAD_PROGRESS_MIN_INTERVAL: Duration = Duration::from_millis(750);
/// Idle retries for a storage write that found `App` already borrowed
/// (synchronous signal re-entry) or hit a transient SQLite error.
const DOWNLOAD_WRITE_MAX_RETRIES: u8 = 100;

thread_local! {
    /// Contexts already carrying our `download-started` handler, with the
    /// slot holding the current `App` weak reference. `start_webkit` runs
    /// per tab/attempt on the same default context; connecting again would
    /// create one storage row per connected handler for a single download.
    static WEBKIT_DOWNLOAD_CONTEXTS: RefCell<
        Vec<(WebContext, Rc<RefCell<Weak<RefCell<App>>>>)>,
    > = const { RefCell::new(Vec::new()) };
    /// Startup recovery (`mark_interrupted_downloads`) runs exactly once,
    /// before the first WebKit download of this process can exist — running
    /// it again later would park downloads that are genuinely in flight.
    static WEBKIT_DOWNLOADS_RECOVERED: Cell<bool> = const { Cell::new(false) };
    /// Destination paths claimed by in-flight downloads. Two downloads of
    /// the same filename started together must not pick the same path
    /// before either file exists on disk (`allow-overwrite` is off, so a
    /// collision would fail one of them instead of de-duplicating).
    static RESERVED_DESTINATIONS: RefCell<HashSet<PathBuf>> =
        RefCell::new(HashSet::new());
}

/// Live bookkeeping for one `WebKitDownload`, shared by its signal
/// closures. The `DownloadItem` is the exact row persisted to storage;
/// `id == 0` until the first write assigns the rowid.
struct DownloadTrack {
    item: DownloadItem,
    /// Item changed since the last successful storage write.
    dirty: bool,
    /// The row was deleted from storage (e.g. in the downloads panel)
    /// while the download kept running: respect the deletion and stop
    /// writing instead of resurrecting the row on the next progress tick.
    detached: bool,
    last_written_bytes: u64,
    last_write_at: Instant,
    retry_scheduled: bool,
    reserved: Option<PathBuf>,
}

/// Where downloads land: `SHADOW_DOWNLOAD_DIR` override, else the XDG
/// user Downloads directory, else `~/Downloads`. There is no settings
/// field for this yet; the env override matches the other `SHADOW_*`
/// knobs and lets tests/fixtures redirect downloads to a scratch dir.
fn download_dir() -> PathBuf {
    if let Ok(custom) = std::env::var("SHADOW_DOWNLOAD_DIR") {
        if !custom.trim().is_empty() {
            return shadow_core::paths::expand_tilde(custom.trim());
        }
    }
    glib::user_special_dir(glib::UserDirectory::Downloads)
        .unwrap_or_else(|| glib::home_dir().join("Downloads"))
}

/// Pick the destination path inside `dir` for an untrusted suggested
/// filename: directory parts are stripped by `sanitize_filename`, taken
/// names get the Chrome-style ` (n)` suffix, and the result is verified
/// to sit directly inside `dir` (anything else falls back to a plain
/// `download` name) so a hostile `Content-Disposition` can never escape
/// the downloads folder.
fn destination_in_dir(dir: &Path, suggested: &str, url: &str, taken: &BTreeSet<String>) -> PathBuf {
    let base = if suggested.trim().is_empty() {
        filename_from_url(url)
    } else {
        sanitize_filename(suggested)
    };
    let path = dir.join(unique_filename(&base, taken));
    if path.parent() == Some(dir) {
        path
    } else {
        dir.join(unique_filename(FALLBACK_FILENAME, taken))
    }
}

/// Create `dir` if needed and claim a collision-free destination inside
/// it, considering both files already on disk and paths reserved by
/// other in-flight downloads. The claim is held until
/// [`release_destination`] runs on finished/failed.
fn reserve_destination(dir: &Path, suggested: &str, url: &str) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    // Canonicalise so the containment check and the reservation set use
    // one spelling of the directory even through symlinks/`..`.
    let dir = dir.canonicalize()?;
    loop {
        let mut taken: BTreeSet<String> = std::fs::read_dir(&dir)
            .map(|entries| {
                entries
                    .filter_map(|entry| entry.ok())
                    .filter_map(|entry| entry.file_name().into_string().ok())
                    .map(|name| name.to_lowercase())
                    .collect()
            })
            .unwrap_or_default();
        RESERVED_DESTINATIONS.with(|reserved| {
            for path in reserved.borrow().iter() {
                if path.parent() == Some(dir.as_path()) {
                    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                        taken.insert(name.to_lowercase());
                    }
                }
            }
        });
        let path = destination_in_dir(&dir, suggested, url, &taken);
        // `symlink_metadata` (not `exists`) so a dangling symlink with
        // this name also counts as taken instead of being followed.
        let free = std::fs::symlink_metadata(&path).is_err()
            && RESERVED_DESTINATIONS.with(|reserved| {
                let mut reserved = reserved.borrow_mut();
                if reserved.contains(&path) {
                    false
                } else {
                    reserved.insert(path.clone());
                    true
                }
            });
        if free {
            return Ok(path);
        }
        // Lost a race with another download/filesystem change: loop and
        // pick the next ` (n)` name with a fresh taken-set.
    }
}

fn release_destination(path: &Path) {
    RESERVED_DESTINATIONS.with(|reserved| {
        reserved.borrow_mut().remove(path);
    });
}

/// `Content-Length: 0`/absent both arrive as 0 from WebKit; only a
/// positive length is a known total (a real empty file completes with
/// `received == 0` and no total, which the panel renders correctly).
fn total_from_content_length(content_length: u64) -> Option<u64> {
    (content_length > 0).then_some(content_length)
}

/// Whether a response must become a download instead of a navigation:
/// a MIME type WebKit cannot display, or an explicit
/// `Content-Disposition: attachment`. WebKitGTK does not start the
/// download on its own when `decide-policy` is left unhandled — the
/// load just dies as "Frame load interrupted" — so the response policy
/// below has to call `decision.download()` itself.
fn response_is_download(mime_supported: bool, content_disposition: Option<&str>) -> bool {
    if !mime_supported {
        return true;
    }
    content_disposition.is_some_and(|value| {
        value
            .split(';')
            .next()
            .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("attachment"))
    })
}

fn progress_flush_due(bytes_since_write: u64, since_write: Duration) -> bool {
    bytes_since_write >= DOWNLOAD_PROGRESS_MIN_BYTES
        || since_write >= DOWNLOAD_PROGRESS_MIN_INTERVAL
}

/// Fold the download's current response (total size, MIME type, suggested
/// filename, final URL after redirects) into the item. Returns whether
/// anything changed. The filename is only adopted before a destination
/// has been chosen; afterwards the on-disk name is authoritative.
fn apply_response(item: &mut DownloadItem, download: &Download) -> bool {
    let Some(response) = download.response() else {
        return false;
    };
    let mut changed = false;
    let total = total_from_content_length(response.content_length());
    if total.is_some() && item.total_bytes != total {
        item.set_total_bytes(total);
        changed = true;
    }
    if let Some(mime) = response.mime_type().map(|m| m.to_string()) {
        if !mime.trim().is_empty() && item.mime_type.as_deref() != Some(mime.as_str()) {
            item.mime_type = Some(mime);
            changed = true;
        }
    }
    if item.url.trim().is_empty() {
        if let Some(uri) = response.uri().map(|u| u.to_string()) {
            if !uri.trim().is_empty() {
                item.url = uri;
                changed = true;
            }
        }
    }
    if item.save_path.is_none() {
        if let Some(suggested) = response.suggested_filename().map(|s| s.to_string()) {
            let name = sanitize_filename(&suggested);
            if item.filename != name {
                item.filename = name;
                changed = true;
            }
        }
    }
    changed
}

/// Record a real `finished` signal. Completion is only claimed when the
/// destination file is verifiably on disk, and then the file's actual
/// size is the received/total truth (content-length can disagree after
/// content-decoding). A finished download with no file is recorded as
/// failed, never as a fake success. Terminal items are left alone so a
/// late signal cannot rewrite history.
fn apply_finished(item: &mut DownloadItem, received: u64, now: i64) {
    if item.state.is_terminal() {
        return;
    }
    item.received_bytes = item.received_bytes.max(received);
    if let Some(path) = item.save_path.clone() {
        match std::fs::metadata(&path) {
            Ok(meta) if meta.is_file() => {
                item.received_bytes = meta.len();
                item.total_bytes = Some(meta.len());
            }
            _ => {
                let _ = item.fail(
                    "WebKit báo tải xong nhưng không thấy file đích trên đĩa",
                    now,
                );
                return;
            }
        }
    }
    if item.state == DownloadState::Queued {
        let _ = item.start(now);
    }
    let _ = item.complete(now);
}

/// Record a real `failed` signal: user/network cancellation becomes
/// `cancelled`, everything else `failed` with WebKit's own message.
fn apply_failed(item: &mut DownloadItem, cancelled: bool, message: &str, now: i64) {
    if item.state.is_terminal() {
        return;
    }
    if cancelled {
        let _ = item.cancel(now);
    } else {
        let message = if message.trim().is_empty() {
            "Tải xuống thất bại (WebKit không kèm thông điệp lỗi)"
        } else {
            message
        };
        let _ = item.fail(message.to_string(), now);
    }
}

/// Persist one item snapshot. `Ok(Some(id))` is the stored rowid,
/// `Ok(None)` means the row no longer exists (deleted while downloading).
fn write_download(storage: &Storage, item: &DownloadItem) -> Result<Option<u64>, String> {
    if item.id == 0 {
        storage
            .create_download(item)
            .map(Some)
            .map_err(|e| e.to_string())
    } else {
        match storage.update_download(item) {
            Ok(true) => Ok(Some(item.id)),
            Ok(false) => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }
}

/// Write the track's item to storage, honouring the progress throttle
/// unless `force`. When `App` is already borrowed (or SQLite hiccups)
/// the write is retried on idle instead of dropped — a lost `finished`
/// write would leave the row `active` forever.
fn flush_download(weak: &Weak<RefCell<App>>, track: &Rc<RefCell<DownloadTrack>>, force: bool) {
    flush_download_left(weak, track, force, DOWNLOAD_WRITE_MAX_RETRIES);
}

fn flush_download_left(
    weak: &Weak<RefCell<App>>,
    track: &Rc<RefCell<DownloadTrack>>,
    force: bool,
    attempts_left: u8,
) {
    let snapshot = {
        let track_ref = track.borrow();
        if track_ref.detached || !track_ref.dirty {
            return;
        }
        if !force
            && !progress_flush_due(
                track_ref
                    .item
                    .received_bytes
                    .saturating_sub(track_ref.last_written_bytes),
                track_ref.last_write_at.elapsed(),
            )
        {
            return;
        }
        track_ref.item.clone()
    };
    match with_app(weak, |app| write_download(&app.storage, &snapshot)) {
        Some(Ok(Some(id))) => {
            let mut track_ref = track.borrow_mut();
            track_ref.item.id = id;
            track_ref.dirty = false;
            track_ref.last_written_bytes = snapshot.received_bytes;
            track_ref.last_write_at = Instant::now();
        }
        Some(Ok(None)) => {
            let mut track_ref = track.borrow_mut();
            track_ref.detached = true;
            track_ref.dirty = false;
        }
        Some(Err(error)) => {
            // The retry budget travels with the attempt chain: a fresh
            // engine event may start a new chain, but one chain never
            // resets its own budget and spins on a persistent DB error.
            if attempts_left > 0 {
                schedule_download_flush_retry(weak.clone(), Rc::clone(track), attempts_left - 1);
            } else {
                eprintln!(
                    "[download] bỏ cuộc ghi storage sau {DOWNLOAD_WRITE_MAX_RETRIES} lần thử: {error}"
                );
                track.borrow_mut().dirty = false;
            }
        }
        None => {
            // `App` borrowed re-entrantly, or already gone. Only the
            // former is worth retrying.
            if weak.upgrade().is_some() {
                if attempts_left > 0 {
                    schedule_download_flush_retry(
                        weak.clone(),
                        Rc::clone(track),
                        attempts_left - 1,
                    );
                } else {
                    eprintln!(
                        "[download] bỏ cuộc ghi storage sau {DOWNLOAD_WRITE_MAX_RETRIES} lần thử (App vẫn đang bận)"
                    );
                    track.borrow_mut().dirty = false;
                }
            }
        }
    }
}

fn schedule_download_flush_retry(
    weak: Weak<RefCell<App>>,
    track: Rc<RefCell<DownloadTrack>>,
    attempts_left: u8,
) {
    {
        let mut track_ref = track.borrow_mut();
        if track_ref.retry_scheduled || track_ref.detached || !track_ref.dirty {
            return;
        }
        track_ref.retry_scheduled = true;
    }
    glib::timeout_add_local_once(Duration::from_millis(16), move || {
        track.borrow_mut().retry_scheduled = false;
        flush_download_left(&weak, &track, true, attempts_left);
    });
}

fn toast_download(weak: &Weak<RefCell<App>>, text: String) {
    with_app(weak, |app| app.toast(text));
}

/// One real download began on the shared WebContext: create its storage
/// row and follow it to completion. All signal closures share the same
/// [`DownloadTrack`], so every event updates the one row.
fn on_webkit_download_started(weak: Weak<RefCell<App>>, context: &WebContext, download: &Download) {
    // Multi-connection manager takeover (v0.4.17): http(s) downloads go
    // through shadow_core::download — parallel segments, .part file,
    // checksum verification before the real filename appears. WebKit's
    // own single-stream download is cancelled; session cookies for the
    // URL are handed over so logged-in downloads keep working (core
    // only sends them to the original host).
    let manager_url = download
        .request()
        .and_then(|request| request.uri())
        .map(|uri| uri.to_string())
        .filter(|uri| uri.starts_with("http://") || uri.starts_with("https://"));
    if let Some(url) = manager_url {
        let suggested = download
            .response()
            .and_then(|response| response.suggested_filename())
            .map(|name| name.to_string());
        download.cancel();
        let start = move |weak: Weak<RefCell<App>>, url: String, headers: Vec<(String, String)>| {
            let started = with_app(&weak, |app| {
                crate::downloads_manager::start_download(
                    app.paths.db_path(),
                    &app.settings.clone(),
                    crate::downloads_manager::StartDownload {
                        url: url.clone(),
                        filename: suggested.clone(),
                        headers,
                        existing_id: None,
                    },
                )
            });
            match started {
                Some(Ok(_)) => toast_download(
                    &weak,
                    "Đang tải đa luồng — file hoàn tất sau khi verify checksum".to_string(),
                ),
                Some(Err(e)) => {
                    toast_download(&weak, format!("Không bắt đầu tải đa luồng được: {e}"))
                }
                None => {}
            }
        };
        match context.cookie_manager() {
            Some(cookies) => {
                let weak_cb = weak.clone();
                let url_cb = url.clone();
                cookies.cookies(&url, None::<&gtk::gio::Cancellable>, move |result| {
                    let mut headers = Vec::new();
                    if let Ok(jar) = result {
                        let pairs: Vec<String> = jar
                            .iter()
                            .filter_map(|cookie| {
                                let mut cookie = cookie.clone();
                                match (cookie.name(), cookie.value()) {
                                    (Some(name), Some(value)) => Some(format!("{name}={value}")),
                                    _ => None,
                                }
                            })
                            .collect();
                        if !pairs.is_empty() {
                            headers.push(("Cookie".to_string(), pairs.join("; ")));
                        }
                    }
                    start(weak_cb, url_cb, headers);
                });
            }
            None => start(weak, url, Vec::new()),
        }
        return;
    }
    let now = unix_now();
    let url = download
        .request()
        .and_then(|request| request.uri())
        .map(|uri| uri.to_string())
        .filter(|uri| !uri.trim().is_empty())
        .or_else(|| {
            download
                .response()
                .and_then(|response| response.uri())
                .map(|uri| uri.to_string())
        })
        .unwrap_or_default();
    let mut item = DownloadItem::from_url(0, &url, None, now);
    apply_response(&mut item, download);
    let _ = item.start(now);
    let track = Rc::new(RefCell::new(DownloadTrack {
        item,
        dirty: true,
        detached: false,
        last_written_bytes: 0,
        last_write_at: Instant::now(),
        retry_scheduled: false,
        reserved: None,
    }));

    // Destination: sanitised + de-duplicated inside the downloads dir,
    // overwrite forbidden. Returning `true` claims the decision; on a
    // filesystem error the download is cancelled and the row records the
    // real failure instead of letting WebKit fall back to its default
    // destination (which would overwrite an existing file of that name).
    {
        let weak = weak.clone();
        let track = Rc::clone(&track);
        download.connect_decide_destination(move |download, suggested| {
            let url = track.borrow().item.url.clone();
            match reserve_destination(&download_dir(), suggested, &url) {
                Ok(path) => {
                    download.set_allow_overwrite(false);
                    // webkit2gtk 4.1 destinations are file URIs.
                    download.set_destination(&gtk::gio::File::for_path(&path).uri());
                    {
                        let mut track_ref = track.borrow_mut();
                        if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                            track_ref.item.filename = name.to_string();
                        }
                        track_ref.item.save_path = Some(path.to_string_lossy().into_owned());
                        track_ref.reserved = Some(path);
                        track_ref.dirty = true;
                    }
                    flush_download(&weak, &track, true);
                    true
                }
                Err(error) => {
                    {
                        let mut track_ref = track.borrow_mut();
                        let _ = track_ref.item.fail(
                            format!("không tạo được thư mục/đích tải xuống: {error}"),
                            unix_now(),
                        );
                        track_ref.dirty = true;
                    }
                    flush_download(&weak, &track, true);
                    download.cancel();
                    true
                }
            }
        });
    }

    // WebKit confirms the destination it actually created; if it ever
    // differs from the reserved path, storage follows the real file.
    {
        let weak = weak.clone();
        let track = Rc::clone(&track);
        download.connect_created_destination(move |_download, destination| {
            let Some(path) = gtk::gio::File::for_uri(destination).path() else {
                return;
            };
            let mut track_ref = track.borrow_mut();
            if track_ref.item.save_path.as_deref() == Some(path.to_string_lossy().as_ref()) {
                return;
            }
            if let Some(old) = track_ref.reserved.take() {
                release_destination(&old);
            }
            if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                track_ref.item.filename = name.to_string();
            }
            track_ref.item.save_path = Some(path.to_string_lossy().into_owned());
            track_ref.reserved = Some(path);
            track_ref.dirty = true;
            drop(track_ref);
            flush_download(&weak, &track, true);
        });
    }

    // Response can arrive after `download-started` (context-menu
    // downloads): total/mime/suggested name land here.
    {
        let weak = weak.clone();
        let track = Rc::clone(&track);
        download.connect_response_notify(move |download| {
            let changed = {
                let mut track_ref = track.borrow_mut();
                let changed = apply_response(&mut track_ref.item, download);
                if changed {
                    track_ref.dirty = true;
                }
                changed
            };
            if changed {
                flush_download(&weak, &track, true);
            }
        });
    }

    // Progress: `received_data_length` is cumulative bytes received.
    {
        let weak = weak.clone();
        let track = Rc::clone(&track);
        download.connect_received_data(move |download, _chunk_length| {
            {
                let mut track_ref = track.borrow_mut();
                if track_ref.item.state.is_terminal() {
                    return;
                }
                // Monotonic + clamped by core; a queued item receiving
                // bytes becomes active there too.
                let _ = track_ref
                    .item
                    .record_progress(download.received_data_length(), unix_now());
                track_ref.dirty = true;
            }
            flush_download(&weak, &track, false);
        });
    }

    {
        let weak = weak.clone();
        let track = Rc::clone(&track);
        download.connect_finished(move |download| {
            let (filename, completed) = {
                let mut track_ref = track.borrow_mut();
                apply_finished(
                    &mut track_ref.item,
                    download.received_data_length(),
                    unix_now(),
                );
                if let Some(path) = track_ref.reserved.take() {
                    release_destination(&path);
                }
                track_ref.dirty = true;
                (
                    track_ref.item.filename.clone(),
                    track_ref.item.state == DownloadState::Completed,
                )
            };
            flush_download(&weak, &track, true);
            if completed {
                toast_download(&weak, format!("Đã tải xong {filename}"));
            } else {
                toast_download(&weak, format!("Tải xuống thất bại: {filename}"));
            }
        });
    }

    {
        let weak = weak.clone();
        let track = Rc::clone(&track);
        download.connect_failed(move |download, error| {
            let cancelled = error.kind::<WebKitDownloadError>()
                == Some(WebKitDownloadError::CancelledByUser)
                || error.kind::<NetworkError>() == Some(NetworkError::Cancelled);
            let (filename, state) = {
                let mut track_ref = track.borrow_mut();
                // Keep the byte count honest up to the failure point.
                let received = download.received_data_length();
                if received > track_ref.item.received_bytes && !track_ref.item.state.is_terminal() {
                    let _ = track_ref.item.record_progress(received, unix_now());
                }
                apply_failed(&mut track_ref.item, cancelled, &error.message(), unix_now());
                if let Some(path) = track_ref.reserved.take() {
                    release_destination(&path);
                }
                track_ref.dirty = true;
                (track_ref.item.filename.clone(), track_ref.item.state)
            };
            flush_download(&weak, &track, true);
            if state == DownloadState::Failed {
                toast_download(&weak, format!("Tải xuống thất bại: {filename}"));
            }
        });
    }

    // The row exists from the moment the download starts, so the panel
    // shows it even before the first byte arrives.
    flush_download(&weak, &track, true);
}

impl App {
    /// Connect the download handler to this WebView's context (once per
    /// context) and run one-time startup recovery of interrupted rows.
    fn ensure_webkit_download_handler(&mut self, view: &WebView) {
        if !WEBKIT_DOWNLOADS_RECOVERED.replace(true) {
            match self.storage.mark_interrupted_downloads(unix_now()) {
                Ok(count) if count > 0 => {
                    eprintln!("[download] {count} tải xuống dở dang từ phiên trước -> tạm dừng");
                }
                Ok(_) => {}
                Err(error) => {
                    eprintln!("[download] không khôi phục được tải xuống dở dang: {error}");
                }
            }
        }
        let Some(context) = view.context() else {
            return;
        };
        let pending = WEBKIT_DOWNLOAD_CONTEXTS.with(|contexts| {
            let mut contexts = contexts.borrow_mut();
            if let Some((_, slot)) = contexts.iter().find(|(known, _)| known == &context) {
                *slot.borrow_mut() = self.me.clone();
                return None;
            }
            let slot = Rc::new(RefCell::new(self.me.clone()));
            contexts.push((context.clone(), Rc::clone(&slot)));
            Some((context, slot))
        });
        if let Some((context, slot)) = pending {
            context.connect_download_started(move |context, download| {
                let weak = slot.borrow().clone();
                on_webkit_download_started(weak, context, download);
            });
        }
    }

    pub(super) fn start_webkit(
        &mut self,
        tab_id: TabId,
        seq: u64,
        url: &str,
    ) -> Result<(), (FailureKind, String)> {
        // Shared profile-backed context (cookies/localStorage persist
        // across tabs, engine switches and restarts) — never the
        // implicit default manager with its in-memory cookie jar.
        let context = shared_webkit_context(&self.paths);
        let view = WebView::with_context(&context);
        if let Some(settings) = WebViewExt::settings(&view) {
            settings.set_enable_javascript(true);
            // Site data is profile data: localStorage/IndexedDB on,
            // explicitly, so a future WebKit default change cannot
            // silently log every site out.
            settings.set_enable_html5_local_storage(true);
            settings.set_enable_html5_database(true);
            settings.set_enable_media(true);
            settings.set_enable_media_stream(true);
            settings.set_enable_mediasource(true);
            settings.set_enable_webaudio(true);
            // GPU switch (`gpu_acceleration_enabled`, default ON — see
            // engines/mod.rs), read fresh per WebView so a settings
            // toggle applies to the next WebKit tab without restarting
            // the shell. ON: always composite on the GPU (WebKitGTK's
            // DMA-BUF renderer on Wayland is its own default; we do
            // not set WEBKIT_DISABLE_DMABUF_RENDERER) + WebGL on the
            // system Mesa. OFF is a real software fallback: no GPU
            // compositing, WebGL disabled.
            let gpu = crate::engines::gpu_acceleration_enabled();
            settings.set_hardware_acceleration_policy(if gpu {
                HardwareAccelerationPolicy::Always
            } else {
                HardwareAccelerationPolicy::Never
            });
            settings.set_enable_webgl(gpu);
            // Animated (kinetic) scrolling for wheel/touchpad instead
            // of instant jumps; WebKit's compositor drives it, so it
            // costs no shell CPU. Touch drag scrolling is native to
            // the WebView widget already.
            settings.set_enable_smooth_scrolling(true);
            settings.set_media_playback_requires_user_gesture(false);
            settings.set_javascript_can_open_windows_automatically(false);
            settings.set_enable_developer_extras(false);
            view.set_settings(&settings);
        }
        // White, like every browser's pre-paint surface. The previous dark
        // navy made a still-blank WebView read as a black screen.
        view.set_background_color(&gdk::RGBA::new(1.0, 1.0, 1.0, 1.0));
        view.set_hexpand(true);
        view.set_vexpand(true);
        // HTML5 fullscreen: WebKit asks the embedder to hide browser
        // chrome; returning false lets WebKit proceed with its own
        // fullscreen handling while we hide tab strip/toolbar.
        {
            let weak = self.me.clone();
            view.connect_enter_fullscreen(move |_view| {
                with_app(&weak, |app| app.set_html_fullscreen(true));
                false
            });
            let weak = self.me.clone();
            view.connect_leave_fullscreen(move |_view| {
                with_app(&weak, |app| app.set_html_fullscreen(false));
                false
            });
        }
        // Downloads from any WebKit tab (unsupported MIME, attachment,
        // context-menu save) land in storage via the shared context.
        self.ensure_webkit_download_handler(&view);
        // A fallback/retry creates a fresh WebView at 100%; restore the
        // zoom the user had on this tab.
        let zoom = stored_zoom_level(tab_id);
        if (zoom - 1.0).abs() > f64::EPSILON {
            view.set_zoom_level(zoom);
        }

        // ---- scroll distance parity ----
        // WebKitGTK's native notch step (~81px) is shorter than
        // Chrome's 120px and has no settings API. Let native
        // handling run (kinetic/smooth/nested scrollers intact),
        // then inject a supplementary smooth delta for the
        // shortfall at the user's scroll-speed setting. Ctrl+wheel
        // (page zoom) is left alone. Guard stops the synthetic
        // event re-entering this handler.
        {
            let weak = self.me.clone();
            view.connect_scroll_event(move |view, event| {
                use std::cell::Cell;
                thread_local! {
                    static SUPPLEMENTING: Cell<bool> = const { Cell::new(false) };
                }
                if SUPPLEMENTING.with(|g| g.get()) {
                    return glib::Propagation::Proceed;
                }
                if event.state().contains(gdk::ModifierType::CONTROL_MASK) {
                    return glib::Propagation::Proceed;
                }
                let percent =
                    with_app(&weak, |app| app.settings.scroll_speed_percent).unwrap_or(100);
                let touchpad = event
                    .device()
                    .is_some_and(|d| d.source() == gdk::InputSource::Touchpad);
                let (kind, notch_x, notch_y, dx, dy) = match event.direction() {
                    gdk::ScrollDirection::Up => (ScrollKind::Discrete, 0.0, -1.0, 0.0, 0.0),
                    gdk::ScrollDirection::Down => (ScrollKind::Discrete, 0.0, 1.0, 0.0, 0.0),
                    gdk::ScrollDirection::Left => (ScrollKind::Discrete, -1.0, 0.0, 0.0, 0.0),
                    gdk::ScrollDirection::Right => (ScrollKind::Discrete, 1.0, 0.0, 0.0, 0.0),
                    _ if event.is_stop() => return glib::Propagation::Proceed,
                    _ => {
                        let (dx, dy) = event.delta();
                        (
                            if touchpad {
                                ScrollKind::SmoothTouchpad
                            } else {
                                ScrollKind::SmoothMouse
                            },
                            0.0,
                            0.0,
                            dx,
                            dy,
                        )
                    }
                };
                let (extra_x, extra_y) = webkit_supplement(kind, notch_x, notch_y, dx, dy, percent, view.allocated_height() as f64);
                if extra_x == 0.0 && extra_y == 0.0 {
                    return glib::Propagation::Proceed;
                }
                // Clone the event, retarget it as a smooth delta
                // carrying only the shortfall, and dispatch it to
                // the same view after native handling of the
                // original (idle, so ordering stays sane).
                let mut synthetic: gdk::Event = (**event).clone();
                unsafe {
                    use glib::translate::ToGlibPtrMut;
                    let raw =
                        <gdk::Event as ToGlibPtrMut<*mut gdk::ffi::GdkEvent>>::to_glib_none_mut(
                            &mut synthetic,
                        )
                        .0 as *mut gdk::ffi::GdkEventScroll;
                    (*raw).direction = gdk::ffi::GDK_SCROLL_SMOOTH;
                    (*raw).delta_x = extra_x;
                    (*raw).delta_y = extra_y;
                    (*raw).is_stop = 0;
                }
                let view = view.clone();
                glib::idle_add_local_once(move || {
                    SUPPLEMENTING.with(|g| g.set(true));
                    view.event(&mut synthetic);
                    SUPPLEMENTING.with(|g| g.set(false));
                });
                glib::Propagation::Proceed
            });
        }

        // ---- browser shortcuts inside the page ----
        // Focus lives in the native WebView, so neither the window
        // handler nor the Servo/CEF viewport handler sees these keys:
        // find/zoom first, then the shared registry in `Page` context
        // (Ctrl+T/W/L/R, F5, Alt+Left, …). Editing chords and unbound
        // keys proceed to the page untouched. Ctrl+K never reaches
        // here — the palette's capture-phase controller claims it.
        {
            let weak = self.me.clone();
            view.connect_key_press_event(move |_view, ev| {
                let state = ev.state();
                let ctrl = state.contains(gdk::ModifierType::CONTROL_MASK);
                let alt = state.contains(gdk::ModifierType::MOD1_MASK);
                let shift = state.contains(gdk::ModifierType::SHIFT_MASK);
                let meta = state.contains(gdk::ModifierType::SUPER_MASK)
                    || state.contains(gdk::ModifierType::META_MASK);
                let name = ev
                    .keyval()
                    .name()
                    .map(|n| n.to_string())
                    .unwrap_or_default();
                if name == "Escape" && !ctrl && !alt {
                    // Esc in the page closes an open find bar (and its
                    // highlight); otherwise it falls through to the
                    // registry (StopLoading), like Servo/CEF.
                    let handled = with_app(&weak, |app| {
                        if app.find_bar_open_for(tab_id) {
                            app.close_find_bar();
                            true
                        } else {
                            false
                        }
                    })
                    .unwrap_or(false);
                    if handled {
                        return glib::Propagation::Stop;
                    }
                }
                let action = webkit_find_zoom_action(&name, ctrl, alt, shift).or_else(|| {
                    webkit_page_shortcut_action(&name, Modifiers::new(ctrl, alt, shift, meta))
                });
                let Some(action) = action else {
                    return glib::Propagation::Proceed;
                };
                // `None` means App was already borrowed (synchronous
                // signal re-entry): let the key proceed rather than
                // swallowing it — it bubbles to the window handler,
                // which still covers Ctrl+T/W/L/R.
                match with_app(&weak, |app| app.viewport_shortcut(tab_id, action)) {
                    Some(true) => glib::Propagation::Stop,
                    // Bound but not implemented yet: normally proceed so
                    // the page/native WebKit keeps the key (Ctrl+P/U,
                    // F11). Ctrl+Shift+T/W are the exception — proceeding
                    // bubbles to the window handler, which ignores Shift
                    // and would turn them into NewTab/CloseTab.
                    Some(false)
                        if matches!(
                            action,
                            ShortcutAction::ReopenClosedTab | ShortcutAction::CloseWindow
                        ) =>
                    {
                        glib::Propagation::Stop
                    }
                    _ => glib::Propagation::Proceed,
                }
            });
        }

        // ---- find results → find-bar status line ----
        // Deferred to idle: the signals can fire synchronously inside
        // `search()` while `App` is already borrowed by the dispatch.
        if let Some(find) = view.find_controller() {
            let weak = self.me.clone();
            find.connect_found_text(move |_find, count| {
                let weak = weak.clone();
                glib::idle_add_local_once(move || {
                    with_app(&weak, |app| {
                        app.set_find_status(tab_id, &format!("{count} kết quả"));
                    });
                });
            });
            let weak = self.me.clone();
            find.connect_failed_to_find_text(move |_find| {
                let weak = weak.clone();
                glib::idle_add_local_once(move || {
                    with_app(&weak, |app| {
                        app.set_find_status(tab_id, "Không tìm thấy");
                    });
                });
            });
        }

        // A fresh WebView starts life on about:blank. Its load events must
        // never be mistaken for the target page: previously the blank
        // load-finished ran `on_engine_loaded`, overwrote `tab.url` with
        // about:blank, cleared the watchdog deadline and blocked fallback,
        // leaving a blank (dark) page that never recovered.
        let target_url = url.to_string();
        let blank_retries = Rc::new(Cell::new(0u8));
        // Set by the response policy when a navigation becomes a
        // download: the frame load is interrupted and the view settles
        // back on the blank page. That blank `Finished` must settle the
        // tab, not re-issue `load_uri` (which would download again).
        let download_interrupted = Rc::new(Cell::new(false));

        // ---- load-changed ----
        {
            let weak = self.me.clone();
            let target = target_url.clone();
            let blank_retries = Rc::clone(&blank_retries);
            let download_interrupted = Rc::clone(&download_interrupted);
            view.connect_load_changed(move |view, event| {
                dbg_log!("[dbg] wk load_changed tab={tab_id} seq={seq} event={event:?} uri={:?} title={:?}", view.uri(), view.title());
                let uri = view.uri().map(|s| s.to_string()).unwrap_or_default();
                // Only the *initial* blank page is stale. Once a page has
                // loaded (mode left Loading), a later in-tab navigation to
                // about:blank is the user's business and flows normally.
                let still_first_load = weak
                    .upgrade()
                    .and_then(|rc| {
                        rc.try_borrow().ok().map(|app| {
                            app.tab_uis.get(&tab_id).is_some_and(|t| {
                                t.seq == seq && t.mode == TabMode::Loading
                            })
                        })
                    })
                    .unwrap_or(true);
                if still_first_load && is_initial_blank(&uri, &target) {
                    if event == LoadEvent::Finished && download_interrupted.replace(false) {
                        // Navigation turned into a download (recorded in
                        // storage by the context handler): settle the tab
                        // on the blank page at the target URL instead of
                        // re-issuing the load or falling back an engine.
                        if let Some(rc) = weak.upgrade() {
                            if let Ok(mut app) = rc.try_borrow_mut() {
                                app.on_engine_loaded(tab_id, seq, EngineKind::WebKit, "", "");
                            }
                        }
                        return;
                    }
                    if event == LoadEvent::Finished && !view.is_loading() {
                        // Nothing is loading and we are still on the blank
                        // page: the target navigation was dropped. Re-issue
                        // it a couple of times, then fail so the fallback
                        // chain moves to the next engine.
                        let n = blank_retries.get();
                        if n < 2 {
                            blank_retries.set(n + 1);
                            dbg_log!("[dbg] wk blank finished, re-issuing load_uri target={target:?} attempt={}", n + 1);
                            view.load_uri(&target);
                        } else if let Some(rc) = weak.upgrade() {
                            if let Ok(mut app) = rc.try_borrow_mut() {
                                app.handle_engine_failure(
                                    tab_id,
                                    seq,
                                    EngineKind::WebKit,
                                    FailureKind::LoadError,
                                    "WebKitGTK chỉ mở about:blank, không tải được trang đích"
                                        .to_string(),
                                );
                            }
                        }
                    }
                    // Started/Committed/Redirected for the initial blank
                    // page, and a stale blank Finished while the real load
                    // is in flight, are ignored entirely.
                    return;
                }
                if let Some(rc) = weak.upgrade() {
                    if let Ok(mut app) = rc.try_borrow_mut() {
                        match event {
                            LoadEvent::Started => app.webkit_load_started(tab_id, seq),
                            LoadEvent::Committed => {
                                let u = view.uri().map(|s| s.to_string());
                                dbg_log!("[dbg] wk committed uri={u:?} title={:?}", view.title());
                                let t = view.title().map(|s| s.to_string());
                                app.webkit_load_committed(tab_id, seq, u.as_deref(), t.as_deref());
                            }
                            LoadEvent::Finished => {
                                dbg_log!("[dbg] wk finished uri={:?} title={:?}", view.uri(), view.title());
                                let u = view.uri().map(|s| s.to_string()).unwrap_or_default();
                                let t = view.title().map(|s| s.to_string()).unwrap_or_default();
                                app.webkit_load_finished(
                                    tab_id,
                                    seq,
                                    &u,
                                    &t,
                                    view.can_go_back(),
                                    view.can_go_forward(),
                                );
                            }
                            _ => {}
                        }
                    }
                }
            });
        }

        // ---- load-failed ----
        {
            let weak = self.me.clone();
            let target = target_url.clone();
            view.connect_load_failed(move |_view, _event, failing_uri, error| {
                dbg_log!(
                    "[dbg] wk load_failed uri={failing_uri:?} err={:?} msg={}",
                    error.kind::<NetworkError>(),
                    error.message()
                );
                if is_initial_blank(failing_uri, &target) {
                    // The initial blank page failing is not the target
                    // navigation failing; do not fall back because of it.
                    return true;
                }
                if error.kind::<NetworkError>() == Some(NetworkError::Cancelled) {
                    // User stopped the load or a new navigation superseded it.
                    return true;
                }
                if error.kind::<PolicyError>()
                    == Some(PolicyError::FrameLoadInterruptedByPolicyChange)
                {
                    // The response policy turned this navigation into a
                    // download; the interrupted frame load is expected and
                    // must not trigger engine fallback.
                    return true;
                }
                let message = if failing_uri.trim().is_empty() {
                    error.message().to_string()
                } else {
                    format!("{} ({})", error.message(), failing_uri)
                };
                if let Some(rc) = weak.upgrade() {
                    if let Ok(mut app) = rc.try_borrow_mut() {
                        app.handle_engine_failure(
                            tab_id,
                            seq,
                            EngineKind::WebKit,
                            FailureKind::LoadError,
                            message,
                        );
                    }
                }
                true
            });
        }

        // ---- render process terminated ----
        {
            let weak = self.me.clone();
            view.connect_web_process_terminated(move |_view, reason| {
                let label = match reason {
                    WebProcessTerminationReason::Crashed => "tiến trình WebKit bị crash",
                    WebProcessTerminationReason::ExceededMemoryLimit => {
                        "tiến trình WebKit vượt giới hạn bộ nhớ"
                    }
                    WebProcessTerminationReason::TerminatedByApi => "tiến trình WebKit bị dừng",
                    _ => "tiến trình WebKit kết thúc bất thường",
                };
                if let Some(rc) = weak.upgrade() {
                    if let Ok(mut app) = rc.try_borrow_mut() {
                        app.handle_engine_failure(
                            tab_id,
                            seq,
                            EngineKind::WebKit,
                            FailureKind::ProcessCrash,
                            label.to_string(),
                        );
                    }
                }
            });
        }

        // ---- popups open as a new Trivane tab; attachment /
        // unsupported-MIME responses become downloads ----
        {
            let weak = self.me.clone();
            let download_interrupted = Rc::clone(&download_interrupted);
            view.connect_decide_policy(move |_view, decision, decision_type| {
                if decision_type == PolicyDecisionType::Response {
                    // Unsupported MIME / attachment responses become real
                    // downloads (recorded in storage by the context
                    // handler); everything else keeps WebKit's default.
                    if let Some(response_decision) =
                        decision.downcast_ref::<ResponsePolicyDecision>()
                    {
                        let disposition = response_decision.response().and_then(|response| {
                            response
                                .http_headers()
                                .and_then(|headers| headers.one("Content-Disposition"))
                                .map(|value| value.to_string())
                        });
                        if response_is_download(
                            response_decision.is_mime_type_supported(),
                            disposition.as_deref(),
                        ) {
                            download_interrupted.set(true);
                            decision.download();
                            return true;
                        }
                    }
                    return false;
                }
                if decision_type != PolicyDecisionType::NewWindowAction {
                    return false;
                }
                let mut target: Option<String> = None;
                if let Some(nav) = decision.downcast_ref::<NavigationPolicyDecision>() {
                    if let Some(action) = nav.navigation_action() {
                        if let Some(req) = action.request() {
                            target = req.uri().map(|u| u.to_string());
                        }
                    }
                }
                decision.ignore();
                if let Some(url) = target {
                    if shadow_core::url::is_web_url(&url) {
                        if let Some(rc) = weak.upgrade() {
                            if let Ok(mut app) = rc.try_borrow_mut() {
                                app.perform(Action::OpenUrl { url, new_tab: true });
                            }
                        }
                    }
                }
                true
            });
        }
        view.connect_create(|_view, _action| None::<gtk::Widget>);
        // Deny-all, fail-closed: every permission request (camera/mic,
        // geolocation, notifications, device enumeration, pointer lock,
        // DRM/EME, missing-plugin installs) is refused silently — no
        // prompt, no per-origin memory, no allow path. Sites see a
        // rejected promise; pointer-lock games and DRM video will not
        // work until a permission UI exists. Returning `true` marks the
        // request handled so WebKit never decides on its own. See
        // docs/WEBKIT-SHORTCUT-PERMISSION.md.
        view.connect_permission_request(|_view, request| {
            request.deny();
            true
        });

        // ---- title / uri live updates ----
        {
            let weak = self.me.clone();
            view.connect_title_notify(move |view| {
                let title = view.title().map(|s| s.to_string()).unwrap_or_default();
                if title.trim().is_empty() {
                    return;
                }
                if let Some(rc) = weak.upgrade() {
                    if let Ok(mut app) = rc.try_borrow_mut() {
                        app.update_meta_live(tab_id, seq, EngineKind::WebKit, None, Some(&title));
                    }
                }
            });
        }
        {
            let weak = self.me.clone();
            view.connect_uri_notify(move |view| {
                let Some(uri) = view.uri().map(|s| s.to_string()) else {
                    return;
                };
                if uri.trim().is_empty() || uri == "about:blank" {
                    return;
                }
                if let Some(rc) = weak.upgrade() {
                    if let Ok(mut app) = rc.try_borrow_mut() {
                        let loading = app
                            .tab_uis
                            .get(&tab_id)
                            .is_some_and(|t| t.mode == TabMode::Loading);
                        if !loading {
                            app.update_meta_live(tab_id, seq, EngineKind::WebKit, Some(&uri), None);
                        }
                    }
                }
            });
        }

        // Attach to the tab page.
        {
            let Some(tab) = self.tab_uis.get_mut(&tab_id) else {
                return Err((FailureKind::Other, "tab đã đóng".to_string()));
            };
            tab.page.add_overlay(&view);
            tab.webview = Some(view.clone());
            tab.loading = true;
            tab.load_deadline = Some(
                Instant::now()
                    + Duration::from_secs(self_timeout_secs(self.settings.load_timeout_secs)),
            );
            view.show_all();
        }
        // Defer the first navigation (and focus grab) to the next main-loop
        // iteration, after the WebView has been mapped/allocated inside the
        // tab overlay. Issuing load_uri synchronously on a just-added,
        // not-yet-realized WebView can lose the navigation and leave the
        // initial about:blank on screen; grabbing focus that early is
        // likewise dropped, leaving the keyboard in the address entry.
        // The idle callback re-checks that this attempt is still current
        // and whether the tab is active *then* — capturing `is_active` /
        // `is_visible` up front let a tab selected-then-deselected before
        // the idle ran steal focus from the now-active tab (a hidden stack
        // page still reports `is_visible() == true`).
        dbg_log!("[dbg] wk start_webkit defer load_uri url={target_url:?}");
        defer_webkit_first_load(self.me.clone(), tab_id, seq, view, target_url, 10);
        Ok(())
    }

    /// Move keyboard focus into a WebKit tab's WebView. Call this when the
    /// tab becomes the active one. Returns `true` when focus was directed
    /// at the WebView (loaded or still loading); `false` for
    /// Servo/CEF/internal/asleep/failed/background tabs so the caller can
    /// fall through (e.g. to `focus_viewport_tab`). The grab is issued
    /// immediately and retried until the WebView is drawable, with the
    /// same guards as the Servo/CEF viewport retry.
    pub(super) fn focus_webkit_tab(&mut self, tab_id: TabId) -> bool {
        let Some(tab) = self.tab_uis.get(&tab_id) else {
            return false;
        };
        if !webkit_focus_applies(
            tab.mode,
            tab.active_engine,
            self.tabs.active_id() == Some(tab_id),
            tab.webview.is_some(),
        ) {
            return false;
        }
        let seq = tab.seq;
        let Some(view) = tab.webview.clone() else {
            return false;
        };
        let addr_had_focus = self.addr.has_focus();
        view.grab_focus();
        schedule_webkit_focus_retry(self.me.clone(), tab_id, seq, view, addr_had_focus, 10);
        true
    }

    /// One find step on the tab's WebView via its `FindController`
    /// (real highlight + scroll-to-match, case-insensitive, wraps).
    /// `fresh` starts a new search for `query`; otherwise steps to the
    /// next/previous match of the controller's current search text.
    /// Returns `false` when the tab has no WebView/find controller.
    pub(super) fn webkit_find(
        &mut self,
        tab_id: TabId,
        query: &str,
        backwards: bool,
        fresh: bool,
    ) -> bool {
        let Some(find) = self
            .tab_uis
            .get(&tab_id)
            .and_then(|t| t.webview.as_ref())
            .and_then(|view| view.find_controller())
        else {
            return false;
        };
        if fresh {
            let mut options = FindOptions::CASE_INSENSITIVE | FindOptions::WRAP_AROUND;
            if backwards {
                options |= FindOptions::BACKWARDS;
            }
            // Cap highlighted matches so a one-letter query on a huge
            // page does not stall the web process.
            find.search(query, options.bits(), 1000);
        } else if backwards {
            find.search_previous();
        } else {
            find.search_next();
        }
        true
    }

    /// Remove the find highlight from the tab's WebView.
    pub(super) fn webkit_find_clear(&mut self, tab_id: TabId) {
        if let Some(find) = self
            .tab_uis
            .get(&tab_id)
            .and_then(|t| t.webview.as_ref())
            .and_then(|view| view.find_controller())
        {
            find.search_finish();
        }
    }

    /// Set the tab's real page zoom (`WebView::zoom-level`).
    pub(super) fn webkit_set_zoom(&mut self, tab_id: TabId, level: f64) -> bool {
        let Some(view) = self.tab_uis.get(&tab_id).and_then(|t| t.webview.clone()) else {
            return false;
        };
        view.set_zoom_level(level);
        true
    }

    pub(super) fn webkit_zoom_level(&self, tab_id: TabId) -> Option<f64> {
        self.tab_uis
            .get(&tab_id)
            .and_then(|t| t.webview.as_ref())
            .map(|view| view.zoom_level())
    }

    fn webkit_load_started(&mut self, tab_id: TabId, seq: u64) {
        let timeout = self.settings.load_timeout_secs;
        let Some(tab) = self.tab_uis.get_mut(&tab_id) else {
            return;
        };
        if tab.seq != seq || tab.active_engine != Some(EngineKind::WebKit) {
            return;
        }
        tab.loading = true;
        if tab.mode == TabMode::WebKit {
            tab.load_deadline = Some(Instant::now() + Duration::from_secs(timeout + 4));
        }
        self.refresh_tab_chrome(tab_id);
        self.sync_chrome();
    }

    fn webkit_load_committed(
        &mut self,
        tab_id: TabId,
        seq: u64,
        url: Option<&str>,
        title: Option<&str>,
    ) {
        // Keep `loaded_url` untouched until `load-finished` so `on_engine_loaded`
        // can detect in-tab navigations and record them in history. Never
        // let the initial about:blank overwrite the target URL.
        let url = url.filter(|u| !u.trim().is_empty() && *u != "about:blank");
        self.update_meta_live(tab_id, seq, EngineKind::WebKit, url, title);
    }

    fn webkit_load_finished(
        &mut self,
        tab_id: TabId,
        seq: u64,
        url: &str,
        title: &str,
        can_back: bool,
        can_fwd: bool,
    ) {
        // Defense in depth (the load-changed handler already filters this):
        // a blank finish while a web page is still loading is the initial
        // about:blank, not the target page. Keep Loading and the watchdog
        // deadline so the real load or the fallback can still happen.
        let stale_blank = self.tab_uis.get(&tab_id).is_some_and(|t| {
            t.seq == seq
                && t.mode == TabMode::Loading
                && (url.trim().is_empty() || url == "about:blank")
                && shadow_core::url::is_web_url(&t.url)
        });
        if stale_blank {
            return;
        }
        if let Some(tab) = self.tab_uis.get_mut(&tab_id) {
            if tab.seq == seq {
                tab.engine_back = can_back;
                tab.engine_forward = can_fwd;
            }
        }
        // on_engine_loaded visits the shell history and syncs the
        // combined back/forward flags.
        self.on_engine_loaded(tab_id, seq, EngineKind::WebKit, url, title);
    }
}

fn self_timeout_secs(base: u64) -> u64 {
    base.max(1) + 4
}

/// Issue the first `load_uri` (and focus grab, when active) on the next
/// main-loop iteration, after the WebView has been mapped/allocated.
/// Re-validates the attempt at run time: if the tab was closed, fell back
/// to another engine, or was superseded before the idle ran, the stale
/// WebView is left alone instead of navigating a detached widget.
fn defer_webkit_first_load(
    weak: std::rc::Weak<std::cell::RefCell<App>>,
    tab_id: TabId,
    seq: u64,
    view: WebView,
    target_url: String,
    attempts_left: u8,
) {
    glib::idle_add_local_once(move || {
        let Some(rc) = weak.upgrade() else { return };
        let (current, is_active) = match rc.try_borrow() {
            Ok(app) => {
                let current = app.tab_uis.get(&tab_id).is_some_and(|t| {
                    t.seq == seq
                        && t.active_engine == Some(EngineKind::WebKit)
                        && t.webview.as_ref().is_some_and(|v| v == &view)
                });
                (current, app.tabs.active_id() == Some(tab_id))
            }
            Err(_) => {
                if attempts_left > 0 {
                    defer_webkit_first_load(weak, tab_id, seq, view, target_url, attempts_left - 1);
                }
                return;
            }
        };
        if !current {
            return;
        }
        view.load_uri(&target_url);
        if is_active {
            // Focus through the guarded path (immediate grab + drawable
            // retry); fall back to a direct grab if App is borrowed.
            match rc.try_borrow_mut() {
                Ok(mut app) => {
                    app.focus_webkit_tab(tab_id);
                }
                Err(_) => {
                    if view.is_drawable() {
                        view.grab_focus();
                    }
                }
            }
        }
    });
}

#[allow(dead_code)]
fn _keep_glib_import(_: glib::Propagation) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initial_blank_is_not_the_target() {
        // Fresh WebView on about:blank while a web page is the target:
        // stale, must be ignored / re-issued, never treated as loaded.
        assert!(is_initial_blank("about:blank", "https://example.com/"));
        assert!(is_initial_blank("", "https://example.com/"));
        assert!(is_initial_blank("  ", "https://example.com/"));
        // Blank is the actual target: a real page.
        assert!(!is_initial_blank("about:blank", "about:blank"));
        // Real reported URL: not blank.
        assert!(!is_initial_blank(
            "https://example.com/",
            "https://example.com/"
        ));
    }

    #[test]
    fn webkit_focus_applies_only_to_active_webkit() {
        assert!(webkit_focus_applies(
            TabMode::WebKit,
            Some(EngineKind::WebKit),
            true,
            true
        ));
        // Selected before the first load finished.
        assert!(webkit_focus_applies(
            TabMode::Loading,
            Some(EngineKind::WebKit),
            true,
            true
        ));
        // Background tab never steals focus.
        assert!(!webkit_focus_applies(
            TabMode::WebKit,
            Some(EngineKind::WebKit),
            false,
            true
        ));
        // No WebView installed: nothing to focus.
        assert!(!webkit_focus_applies(
            TabMode::WebKit,
            Some(EngineKind::WebKit),
            true,
            false
        ));
        // Servo/CEF and non-engine modes fall through to their handlers.
        assert!(!webkit_focus_applies(
            TabMode::Servo,
            Some(EngineKind::Servo),
            true,
            true
        ));
        assert!(!webkit_focus_applies(
            TabMode::Cef,
            Some(EngineKind::Chromium),
            true,
            true
        ));
        assert!(!webkit_focus_applies(
            TabMode::Loading,
            Some(EngineKind::Servo),
            true,
            true
        ));
        assert!(!webkit_focus_applies(TabMode::Internal, None, true, true));
        assert!(!webkit_focus_applies(TabMode::Asleep, None, true, true));
    }

    #[test]
    fn webkit_keys_map_find_and_zoom_only_with_ctrl() {
        use ShortcutAction as S;
        assert_eq!(
            webkit_find_zoom_action("f", true, false, false),
            Some(S::FindInPage)
        );
        assert_eq!(
            webkit_find_zoom_action("g", true, false, false),
            Some(S::FindNext)
        );
        assert_eq!(
            webkit_find_zoom_action("G", true, false, true),
            Some(S::FindPrev)
        );
        assert_eq!(
            webkit_find_zoom_action("plus", true, false, true),
            Some(S::ZoomIn)
        );
        assert_eq!(
            webkit_find_zoom_action("equal", true, false, false),
            Some(S::ZoomIn)
        );
        assert_eq!(
            webkit_find_zoom_action("KP_Add", true, false, false),
            Some(S::ZoomIn)
        );
        assert_eq!(
            webkit_find_zoom_action("minus", true, false, false),
            Some(S::ZoomOut)
        );
        assert_eq!(
            webkit_find_zoom_action("0", true, false, false),
            Some(S::ZoomReset)
        );
        // No Ctrl, or Alt involved: the page keeps the key.
        assert_eq!(webkit_find_zoom_action("f", false, false, false), None);
        assert_eq!(webkit_find_zoom_action("f", true, true, false), None);
        assert_eq!(webkit_find_zoom_action("t", true, false, false), None);
    }

    #[test]
    fn webkit_page_shortcuts_use_registry_page_context() {
        use ShortcutAction as S;
        let ctrl = Modifiers::CTRL;
        // The chords that used to die inside the WebView.
        assert_eq!(webkit_page_shortcut_action("t", ctrl), Some(S::NewTab));
        assert_eq!(webkit_page_shortcut_action("w", ctrl), Some(S::CloseTab));
        assert_eq!(
            webkit_page_shortcut_action("l", ctrl),
            Some(S::FocusAddress)
        );
        assert_eq!(webkit_page_shortcut_action("r", ctrl), Some(S::Reload));
        assert_eq!(
            webkit_page_shortcut_action("Left", Modifiers::ALT),
            Some(S::Back)
        );
        assert_eq!(
            webkit_page_shortcut_action("Escape", Modifiers::NONE),
            Some(S::StopLoading)
        );
        // Ctrl+K belongs to the palette capture controller, not here.
        assert_eq!(webkit_page_shortcut_action("k", ctrl), None);
        // Editing chords always reach the page.
        for name in ["a", "c", "v", "x", "z"] {
            assert_eq!(webkit_page_shortcut_action(name, ctrl), None, "{name}");
        }
        assert_eq!(webkit_page_shortcut_action("Left", ctrl), None);
        // Plain typing is not a shortcut.
        assert_eq!(webkit_page_shortcut_action("t", Modifiers::NONE), None);
    }

    #[test]
    fn download_destination_cannot_escape_downloads_dir() {
        let dir = Path::new("/home/user/Downloads");
        let taken = BTreeSet::new();
        // Traversal / absolute / Windows paths collapse to a leaf name
        // directly inside the downloads dir.
        for suggested in [
            "../../etc/passwd",
            "/etc/passwd",
            "..\\..\\Windows\\evil.exe",
            "C:\\Users\\x\\setup.exe",
        ] {
            let path = destination_in_dir(dir, suggested, "https://x.example/f", &taken);
            assert_eq!(path.parent(), Some(dir), "{suggested}");
        }
        assert_eq!(
            destination_in_dir(dir, "../../etc/passwd", "", &taken),
            dir.join("passwd")
        );
        // Empty suggestion derives from the URL; no usable name at all
        // falls back instead of producing an empty/hidden filename.
        assert_eq!(
            destination_in_dir(dir, "", "https://x.example/a/report.pdf?dl=1", &taken),
            dir.join("report.pdf")
        );
        assert_eq!(
            destination_in_dir(dir, "...", "https://x.example/", &taken),
            dir.join(FALLBACK_FILENAME)
        );
        // Taken names (case-insensitive) get the ` (n)` suffix.
        let taken: BTreeSet<String> = ["report.pdf".to_string(), "report (1).pdf".to_string()]
            .into_iter()
            .collect();
        assert_eq!(
            destination_in_dir(dir, "Report.PDF", "", &taken),
            dir.join("Report (2).PDF")
        );
    }

    #[test]
    fn reserve_destination_dedupes_on_disk_and_in_flight() {
        let base = std::env::temp_dir().join(format!(
            "shadow-webkit-download-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let dir = base.join("nested/downloads");
        // Creates the directory and claims the plain name first.
        let first = reserve_destination(&dir, "file.zip", "https://x.example/file.zip").unwrap();
        assert_eq!(first.file_name().unwrap(), "file.zip");
        assert!(dir.is_dir());
        // A second in-flight download of the same name is de-duplicated
        // by the reservation even though no file exists yet.
        let second = reserve_destination(&dir, "file.zip", "https://x.example/file.zip").unwrap();
        assert_eq!(second.file_name().unwrap(), "file (1).zip");
        // After release, an on-disk file still forces de-duplication.
        release_destination(&first);
        std::fs::write(&first, b"done").unwrap();
        let third = reserve_destination(&dir, "file.zip", "https://x.example/file.zip").unwrap();
        assert_eq!(third.file_name().unwrap(), "file (2).zip");
        release_destination(&second);
        release_destination(&third);
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn finished_download_records_real_file_size_or_fails() {
        let base = std::env::temp_dir().join(format!(
            "shadow-webkit-download-finished-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let file = base.join("data.bin");
        std::fs::write(&file, b"12345").unwrap();

        // Server claimed 100 bytes; the file on disk is the truth.
        let mut item =
            DownloadItem::new(7, "https://x.example/data.bin", "data.bin", Some(100), 10);
        item.start(10).unwrap();
        item.save_path = Some(file.to_string_lossy().into_owned());
        apply_finished(&mut item, 3, 20);
        assert_eq!(item.state, DownloadState::Completed);
        assert_eq!(item.received_bytes, 5);
        assert_eq!(item.total_bytes, Some(5));
        assert_eq!(item.completed_at, Some(20));
        // A late failed signal cannot rewrite a completed download.
        apply_failed(&mut item, false, "late error", 30);
        assert_eq!(item.state, DownloadState::Completed);

        // Finished with no file on disk is a failure, not a fake success.
        let mut missing =
            DownloadItem::new(8, "https://x.example/gone.bin", "gone.bin", Some(10), 10);
        missing.start(10).unwrap();
        missing.save_path = Some(base.join("gone.bin").to_string_lossy().into_owned());
        apply_finished(&mut missing, 10, 20);
        assert_eq!(missing.state, DownloadState::Failed);
        assert!(missing.error.is_some());

        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn failed_download_maps_cancel_and_error() {
        let mut cancelled = DownloadItem::new(1, "https://x.example/a", "a", None, 10);
        cancelled.start(10).unwrap();
        apply_failed(&mut cancelled, true, "cancelled", 11);
        assert_eq!(cancelled.state, DownloadState::Cancelled);

        let mut failed = DownloadItem::new(2, "https://x.example/b", "b", None, 10);
        failed.start(10).unwrap();
        apply_failed(&mut failed, false, "connection reset", 11);
        assert_eq!(failed.state, DownloadState::Failed);
        assert_eq!(failed.error.as_deref(), Some("connection reset"));
    }

    #[test]
    fn download_events_persist_through_storage() {
        // The exact write sequence the signal handlers perform:
        // started (create) -> progress (update) -> finished (update).
        let storage = Storage::open_in_memory().unwrap();
        let mut item = DownloadItem::new(0, "https://x.example/f.zip", "f.zip", Some(100), 10);
        item.start(10).unwrap();
        let id = write_download(&storage, &item).unwrap().unwrap();
        assert!(id > 0);
        item.id = id;

        item.record_progress(40, 11).unwrap();
        assert_eq!(write_download(&storage, &item).unwrap(), Some(id));
        let row = storage.get_download(id).unwrap().unwrap();
        assert_eq!(row.state, DownloadState::Active);
        assert_eq!(row.received_bytes, 40);

        item.record_progress(100, 12).unwrap();
        item.complete(12).unwrap();
        assert_eq!(write_download(&storage, &item).unwrap(), Some(id));
        let row = storage.get_download(id).unwrap().unwrap();
        assert_eq!(row.state, DownloadState::Completed);
        assert_eq!(row.received_bytes, 100);

        // Row deleted mid-download: writes report detached instead of
        // resurrecting it.
        assert!(storage.delete_download(id).unwrap());
        assert_eq!(write_download(&storage, &item).unwrap(), None);
    }

    #[test]
    fn response_download_decision_covers_mime_and_attachment() {
        assert!(response_is_download(false, None));
        assert!(response_is_download(false, Some("inline")));
        assert!(response_is_download(
            true,
            Some("attachment; filename=\"f.zip\"")
        ));
        assert!(response_is_download(true, Some(" Attachment ")));
        assert!(!response_is_download(true, None));
        assert!(!response_is_download(true, Some("inline; filename=x.pdf")));
        assert!(!response_is_download(true, Some("attachmentx")));
    }

    #[test]
    fn download_progress_throttle_and_unknown_total() {
        assert_eq!(total_from_content_length(0), None);
        assert_eq!(total_from_content_length(42), Some(42));
        assert!(!progress_flush_due(1024, Duration::from_millis(10)));
        assert!(progress_flush_due(
            DOWNLOAD_PROGRESS_MIN_BYTES,
            Duration::from_millis(10)
        ));
        assert!(progress_flush_due(0, DOWNLOAD_PROGRESS_MIN_INTERVAL));
    }
}
