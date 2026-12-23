//! Profile persistence: the durable user profile must survive closing
//! and reopening the app, per engine.
//!
//! - Shell profile (history, bookmarks, settings, session with
//!   per-tab engine preference + shell history, encrypted passwords):
//!   write through `Storage`, drop it, reopen the same DB file.
//! - CEF: set a persistent + HttpOnly cookie and localStorage in one
//!   helper process, shut it down, respawn with the same profile
//!   root, read them back.
//! - WebKitGTK: same round-trip through the exact shared context the
//!   app builds (`shared_webkit_context`), in two child processes of
//!   this test binary so the cookie jar really has to come from disk.
//!
//! Engine tests skip when the engine/display is unavailable, unless
//! `SHADOW_REQUIRE_ENGINES=1` (scripts/verify.sh).

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;
use shadow_core::crypto::Vault;
use shadow_core::engine::EnginePreference;
use shadow_core::paths::{EnginePaths, ShadowPaths};
use shadow_core::settings::Settings;
use shadow_core::storage::Storage;
use shadow_core::tab::{HistoryEntry, SessionSnapshot, SessionTab};
use shadowbrowser::engines::cef::{CefConfig, CefEngine, CefEvent};

// ---------------------------------------------------------------- fixture

struct Fixture {
    port: u16,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl Fixture {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind fixture");
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = stop.clone();
        let handle = thread::spawn(move || {
            while !stop_thread.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        thread::spawn(move || {
                            let _ = handle_conn(stream);
                        });
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            port,
            stop,
            handle: Some(handle),
        }
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{}", self.port, path)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn handle_conn(mut stream: TcpStream) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") || buf.len() > 16 * 1024 {
            break;
        }
    }
    let text = String::from_utf8_lossy(&buf);
    let path = text
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .unwrap_or("/")
        .split('?')
        .next()
        .unwrap_or("/")
        .to_string();
    let cookie_header = text
        .lines()
        .find(|l| l.to_ascii_lowercase().starts_with("cookie:"))
        .map(|l| l[7..].trim().to_string())
        .unwrap_or_default();
    let body = format!(
        "<!doctype html><html><head><title>Profile Fixture</title></head>\
         <body><p id=\"cookie-header\">{cookie_header}</p></body></html>"
    );
    let mut header = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\n\
         Content-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    if path == "/set" {
        // One script-visible and one HttpOnly persistent cookie:
        // a login cookie is usually the HttpOnly kind.
        header.push_str("Set-Cookie: fixture_login=abc123; Max-Age=86400; Path=/\r\n");
        header.push_str("Set-Cookie: fixture_http=xyz789; Max-Age=86400; Path=/; HttpOnly\r\n");
    }
    header.push_str("\r\n");
    stream.write_all(header.as_bytes())?;
    stream.write_all(body.as_bytes())?;
    stream.flush()
}

fn temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "shadow-profile-{label}-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn engine_required_or_skip(name: &str, available: bool) -> bool {
    if available {
        return true;
    }
    if std::env::var("SHADOW_REQUIRE_ENGINES").as_deref() == Ok("1") {
        panic!("SHADOW_REQUIRE_ENGINES=1 but {name} is not available");
    }
    eprintln!("[skip] {name} not available for profile persistence test");
    false
}

fn has_display() -> bool {
    std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty())
        || std::path::Path::new("/tmp/.X11-unix/X0").exists()
}

// ------------------------------------------------------- shell profile DB

#[test]
fn shell_profile_survives_close_and_reopen() {
    let dir = temp_dir("shell");
    let paths = ShadowPaths::with_root(dir.join("profile"));
    paths.ensure().unwrap();

    {
        let storage = Storage::open(&paths.db_path()).unwrap();
        storage
            .record_visit("https://example.com/", "Example", 100)
            .unwrap();
        storage
            .add_bookmark("https://example.com/", "Example", "", 100, "local")
            .unwrap();
        let mut settings = Settings::default();
        settings.default_engine = EnginePreference::Chromium;
        settings.save(&storage).unwrap();

        let vault = Vault::open_or_create(&paths.vault_key_path()).unwrap();
        let cipher = vault.encrypt(b"fixture-password").unwrap();
        assert!(!cipher.contains("fixture-password"));
        storage
            .upsert_password("https://example.com", "phi", &cipher, 100, "local")
            .unwrap();

        let session = SessionSnapshot {
            tabs: vec![SessionTab {
                url: "https://example.com/account".into(),
                title: "Account".into(),
                pinned: true,
                preference: "chromium".into(),
                history: vec![
                    HistoryEntry {
                        url: "https://example.com/".into(),
                        title: "Example".into(),
                        scroll_x: 0.0,
                        scroll_y: 0.0,
                    },
                    HistoryEntry {
                        url: "https://example.com/account".into(),
                        title: "Account".into(),
                        scroll_x: 0.0,
                        scroll_y: 480.0,
                    },
                ],
                history_index: 1,
            }],
            active_index: 0,
            saved_at: 100,
        };
        storage.save_session(&session).unwrap();
    } // storage + vault dropped: "app closed"

    {
        let storage = Storage::open(&paths.db_path()).unwrap();
        let history = storage.history(10, None).unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].url, "https://example.com/");
        assert!(storage.is_bookmarked("https://example.com/").unwrap());
        assert_eq!(
            Settings::load(&storage).default_engine,
            EnginePreference::Chromium
        );
        let session = storage.load_session().unwrap().unwrap();
        assert_eq!(session.tabs[0].preference, "chromium");
        assert_eq!(session.tabs[0].history.len(), 2);
        assert_eq!(session.tabs[0].history_index, 1);
        assert_eq!(session.tabs[0].history[1].scroll_y, 480.0);
        assert!(session.tabs[0].pinned);

        let vault = Vault::open_or_create(&paths.vault_key_path()).unwrap();
        let passwords = storage.list_passwords().unwrap();
        assert_eq!(passwords.len(), 1);
        let cipher = storage
            .password_ciphertext(passwords[0].id)
            .unwrap()
            .unwrap();
        assert_eq!(vault.decrypt_string(&cipher).unwrap(), "fixture-password");
        // The DB file itself must not contain the plaintext password.
        let raw = std::fs::read(paths.db_path()).unwrap();
        assert!(
            !raw.windows(16).any(|w| w == b"fixture-password"),
            "password must never be stored in plaintext"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

// --------------------------------------------------------------------- CEF

fn cef_wait_load(rx: &mpsc::Receiver<CefEvent>, tab: u64) {
    let deadline = Instant::now() + Duration::from_secs(25);
    loop {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .unwrap_or_default();
        assert!(!remaining.is_zero(), "timeout waiting CEF load_end");
        match rx.recv_timeout(remaining) {
            Ok(CefEvent::Event(v)) => {
                if v.get("event").and_then(Value::as_str) == Some("load_end")
                    && v.get("tab").and_then(Value::as_u64) == Some(tab)
                {
                    return;
                }
            }
            Ok(CefEvent::Eof) => panic!("CEF helper exited unexpectedly"),
            Ok(_) => {}
            Err(_) => panic!("timeout waiting CEF load_end"),
        }
    }
}

fn cef_eval(
    engine: &CefEngine,
    rx: &mpsc::Receiver<CefEvent>,
    tab: u64,
    id: &str,
    expr: &str,
) -> String {
    engine.eval(tab, id, expr).expect("send eval");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .unwrap_or_default();
        assert!(!remaining.is_zero(), "timeout waiting CEF eval {id}");
        match rx.recv_timeout(remaining) {
            Ok(CefEvent::Event(v)) => {
                if v.get("event").and_then(Value::as_str) == Some("eval_result")
                    && v.get("id").and_then(Value::as_str) == Some(id)
                {
                    return v["result"]["result"]
                        .get("value")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                }
            }
            Ok(CefEvent::Eof) => panic!("CEF helper exited unexpectedly"),
            Ok(_) => {}
            Err(_) => panic!("timeout waiting CEF eval {id}"),
        }
    }
}

fn cef_phase(paths: &ShadowPaths, engines: &EnginePaths, url: &str, script: &str) -> String {
    let config = CefConfig::from_engine_paths(engines, &paths.cef_profile_root(), 2, vec![]);
    let (tx, rx) = mpsc::channel::<CefEvent>();
    let mut engine = CefEngine::spawn(&config, move |ev| {
        let _ = tx.send(ev);
    })
    .expect("spawn CEF helper");
    // Wait ready, then create the tab.
    let deadline = Instant::now() + Duration::from_secs(25);
    loop {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .unwrap_or_default();
        assert!(!remaining.is_zero(), "timeout waiting CEF ready");
        match rx.recv_timeout(remaining) {
            Ok(CefEvent::Event(v)) if v.get("event").and_then(Value::as_str) == Some("ready") => {
                break
            }
            Ok(CefEvent::Eof) => panic!("CEF helper exited before ready"),
            Ok(_) => {}
            Err(_) => panic!("timeout waiting CEF ready"),
        }
    }
    engine.create_tab(1, url, 900, 640, true).unwrap();
    cef_wait_load(&rx, 1);
    let out = cef_eval(&engine, &rx, 1, "profile-probe", script);
    engine.shutdown();
    out
}

#[test]
fn cef_cookies_and_localstorage_survive_helper_restart() {
    let engines = EnginePaths::discover();
    if !engine_required_or_skip("cef", engines.cef_available() && has_display()) {
        return;
    }
    let fixture = Fixture::start();
    let dir = temp_dir("cef");
    let paths = ShadowPaths::with_root(dir.join("profile"));
    paths.ensure().unwrap();

    let written = cef_phase(
        &paths,
        &engines,
        &fixture.url("/set"),
        "localStorage.setItem('fixture_ls','ls-value'); \
         document.cookie + '|' + localStorage.getItem('fixture_ls')",
    );
    assert!(
        written.contains("fixture_login=abc123"),
        "written: {written}"
    );
    assert!(written.contains("ls-value"), "written: {written}");
    assert!(
        paths.cef_profile_root().join("profile").is_dir(),
        "CEF profile must live inside the durable profile"
    );

    // Fresh helper process, same profile root: cookies (including
    // the HttpOnly one, visible in the request header echo) and
    // localStorage must still be there.
    let read = cef_phase(
        &paths,
        &engines,
        &fixture.url("/read"),
        "document.getElementById('cookie-header').textContent + '|' + \
         document.cookie + '|' + localStorage.getItem('fixture_ls')",
    );
    assert!(read.contains("fixture_login=abc123"), "read: {read}");
    assert!(
        read.contains("fixture_http=xyz789"),
        "HttpOnly cookie lost: {read}"
    );
    assert!(read.contains("ls-value"), "localStorage lost: {read}");
    let _ = std::fs::remove_dir_all(&dir);
}

// ------------------------------------------------------------------ WebKit

/// Child-process phase for the WebKit round-trip. Driven by env:
/// `SHADOW_WK_PHASE=write|read`, `SHADOW_WK_PROFILE=<dir>`,
/// `SHADOW_WK_URL=<fixture base>`. Writes the observed
/// `cookie|localStorage|header` string to `<profile>/wk-result.txt`.
#[test]
#[allow(deprecated)] // webkit2gtk 1.1 run_javascript
fn webkit_profile_child_phase() {
    let Ok(phase) = std::env::var("SHADOW_WK_PHASE") else {
        return; // not a child invocation
    };
    let profile = PathBuf::from(std::env::var("SHADOW_WK_PROFILE").unwrap());
    let base = std::env::var("SHADOW_WK_URL").unwrap();
    let paths = ShadowPaths::with_root(profile.clone());
    paths.ensure().unwrap();

    gtk::init().expect("gtk init (needs DISPLAY/Xvfb)");
    let context = shadowbrowser::ui::app::webkit_engine::shared_webkit_context(&paths);
    let view = webkit2gtk::WebView::with_context(&context);
    let window = gtk::Window::new(gtk::WindowType::Toplevel);
    window.set_default_size(900, 640);
    window.add(&view);
    window.show_all();

    use gtk::prelude::*;
    use webkit2gtk::{LoadEvent, WebViewExt as _};
    let main_loop = gtk::glib::MainLoop::new(None, false);
    let result_path = profile.join("wk-result.txt");
    let script = if phase == "write" {
        "localStorage.setItem('fixture_ls','ls-value'); \
         document.cookie + '|' + localStorage.getItem('fixture_ls')"
    } else {
        "document.getElementById('cookie-header').textContent + '|' + \
         document.cookie + '|' + localStorage.getItem('fixture_ls')"
    };
    let loop_clone = main_loop.clone();
    view.connect_load_changed(move |view, event| {
        if event != LoadEvent::Finished {
            return;
        }
        let uri = view.uri().map(|s| s.to_string()).unwrap_or_default();
        if uri.is_empty() || uri == "about:blank" {
            return;
        }
        let loop_clone = loop_clone.clone();
        let result_path = result_path.clone();
        view.run_javascript(script, None::<&gtk::gio::Cancellable>, move |result| {
            let text = result
                .ok()
                .and_then(|r| r.js_value())
                .map(|v| {
                    use javascriptcore::ValueExt as _;
                    v.to_str().to_string()
                })
                .unwrap_or_default();
            let _ = std::fs::write(&result_path, text);
            loop_clone.quit();
        });
    });
    let page = if phase == "write" { "/set" } else { "/read" };
    view.load_uri(&format!("{base}{page}"));
    let loop_timeout = main_loop.clone();
    gtk::glib::timeout_add_local_once(Duration::from_secs(20), move || {
        loop_timeout.quit();
    });
    main_loop.run();
    assert!(
        profile.join("wk-result.txt").exists(),
        "webkit {phase} phase produced no result"
    );
}

#[test]
fn webkit_cookies_and_localstorage_survive_process_restart() {
    if !engine_required_or_skip("webkit/display", has_display()) {
        return;
    }
    if std::env::var("SHADOW_WK_PHASE").is_ok() {
        return; // we are the child; the phase test does the work
    }
    let fixture = Fixture::start();
    let dir = temp_dir("webkit");
    let profile = dir.join("profile");
    let exe = std::env::current_exe().unwrap();
    for phase in ["write", "read"] {
        let status = std::process::Command::new(&exe)
            .args(["--exact", "webkit_profile_child_phase", "--nocapture"])
            .env("SHADOW_WK_PHASE", phase)
            .env("SHADOW_WK_PROFILE", &profile)
            .env("SHADOW_WK_URL", fixture.url(""))
            .status()
            .expect("spawn webkit child phase");
        assert!(status.success(), "webkit {phase} phase failed: {status}");
        let observed = std::fs::read_to_string(profile.join("wk-result.txt")).unwrap();
        assert!(
            observed.contains("fixture_login=abc123"),
            "webkit {phase}: cookie missing in {observed:?}"
        );
        assert!(
            observed.contains("ls-value"),
            "webkit {phase}: localStorage missing in {observed:?}"
        );
        if phase == "read" {
            assert!(
                observed.contains("fixture_http=xyz789"),
                "webkit read: HttpOnly cookie lost across restart: {observed:?}"
            );
        }
    }
    assert!(
        ShadowPaths::with_root(profile.clone())
            .webkit_cookie_file()
            .exists(),
        "cookie jar file must exist inside the profile"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
