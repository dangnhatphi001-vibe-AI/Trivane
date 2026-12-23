//! End-to-end adapter tests against a local HTTP fixture server.
//!
//! These tests exercise real engine processes (headless Servo via WebDriver and
//! the shared CEF OSR helper). If an engine is not built on the machine they
//! skip unless `SHADOW_REQUIRE_ENGINES=1` is set (scripts/verify.sh sets it).

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use shadow_core::paths::EnginePaths;
use shadowbrowser::engines::cef::{CefConfig, CefEngine, CefEvent};
use shadowbrowser::engines::servo::ServoSession;

// ---------------------------------------------------------------- fixture server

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

    fn url(&self, host: &str, path: &str) -> String {
        format!("http://{host}:{}{}", self.port, path)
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
    let (status, body): (&str, Vec<u8>) = match path.as_str() {
        "/light" => (
            "200 OK",
            br#"<!doctype html><html><head><meta charset="utf-8"><title>Light Fixture</title>
<style>body{font-family:sans-serif;padding:24px;background:#f8fafc;color:#0f172a}a{display:inline-block;padding:12px 24px;background:#2563eb;color:#fff;border-radius:8px}input{display:block;margin:16px 0;padding:10px;font-size:16px}</style></head>
<body><h1>Trang nhe</h1><p id="hello">Xin chao fixture</p><a id="go" href="/second">Sang trang 2</a>
<input id="name" placeholder="Nhap ten"><button id="btn" onclick="document.getElementById('out').textContent='Chao '+document.getElementById('name').value">Gui</button>
<div id="out"></div></body></html>"#
                .to_vec(),
        ),
        "/second" => (
            "200 OK",
            b"<!doctype html><html><head><title>Second Page</title></head><body><h1>Trang thu hai</h1></body></html>".to_vec(),
        ),
        "/blank" => (
            "200 OK",
            b"<!doctype html><html><head><title>Blank Page</title></head><body></body></html>".to_vec(),
        ),
        // Mirrors scripts/dev-fixture-server.py routes (same ids/titles) so
        // engine tests and manual QA exercise identical pages.
        "/form" => (
            "200 OK",
            br#"<!doctype html><html><head><meta charset="utf-8"><title>Form Fixture</title></head>
<body><h1>Form Fixture</h1><form id="fixture-form" method="post" action="/form">
<input id="f-name" name="name"><input id="f-email" name="email" type="email">
<button id="f-submit" type="submit">Gui form</button></form>
<div id="form-result"></div></body></html>"#
                .to_vec(),
        ),
        "/heavy" => (
            "200 OK",
            br#"<!doctype html><html><head><meta charset="utf-8"><title>Heavy Fixture</title></head>
<body><h1>Heavy Fixture</h1><canvas id="cv" width="420" height="150"></canvas>
<input id="heavy-name"><button id="heavy-btn">Gui CEF</button><div id="heavy-out"></div>
<script>document.getElementById('cv').getContext('2d').fillRect(0,0,420,150);
window.__heavyReady = true;</script></body></html>"#
                .to_vec(),
        ),
        "/links" => (
            "200 OK",
            br#"<!doctype html><html><head><meta charset="utf-8"><title>Links Fixture</title></head>
<body><h1>Links Fixture</h1><a id="link-internal" href="/second">second</a>
<a id="link-blank" href="/second" target="_blank">blank</a>
<a id="link-mailto" href="mailto:test@example.com">mail</a></body></html>"#
                .to_vec(),
        ),
        "/redirect" => ("302 Found", b"<h1>302</h1>".to_vec()),
        "/slow" => {
            thread::sleep(Duration::from_secs(3));
            (
                "200 OK",
                b"<!doctype html><html><head><title>Slow Page</title></head><body>slow</body></html>".to_vec(),
            )
        }
        _ => ("404 Not Found", b"<h1>Not found</h1>".to_vec()),
    };
    let location = if path == "/redirect" {
        "Location: /second\r\n"
    } else {
        ""
    };
    let header = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n{location}Connection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(header.as_bytes())?;
    stream.write_all(&body)?;
    stream.flush()
}

fn temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir =
        std::env::temp_dir().join(format!("shadow-e2e-{label}-{}-{nanos}", std::process::id()));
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
    eprintln!("[skip] {name} engine is not built on this machine");
    false
}

// ------------------------------------------------------------------------- Servo

#[test]
fn servo_session_navigates_renders_and_accepts_input() {
    let paths = EnginePaths::discover();
    if !engine_required_or_skip("servo", paths.servo_available()) {
        return;
    }
    let fixture = Fixture::start();
    let logs = temp_dir("servo-logs");
    let session = ServoSession::launch(&paths.servo_bin, &logs, 900, 640, Duration::from_secs(20))
        .expect("launch Servo session");

    let light = fixture.url("127.0.0.1", "/light");
    session
        .navigate(&light, Duration::from_secs(20))
        .expect("navigate /light");
    assert_eq!(session.current_url().unwrap(), light);
    assert_eq!(session.title().unwrap(), "Light Fixture");
    let info = session
        .execute_sync(
            "return {title: document.title, text: document.getElementById('hello').textContent, w: innerWidth, h: innerHeight};",
            vec![],
        )
        .unwrap();
    assert_eq!(info["title"], "Light Fixture");
    assert_eq!(info["text"], "Xin chao fixture");
    assert_eq!(info["w"], 900);
    assert_eq!(info["h"], 640);

    let png = session.screenshot_png().expect("screenshot");
    assert!(
        png.len() > 2000,
        "screenshot suspiciously small: {}",
        png.len()
    );
    assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    let png_w = u32::from_be_bytes([png[16], png[17], png[18], png[19]]);
    let png_h = u32::from_be_bytes([png[20], png[21], png[22], png[23]]);
    assert_eq!((png_w, png_h), (900, 640));

    // Real pointer + keyboard input through WebDriver actions.
    let coords = |id: &str| -> (i32, i32) {
        let script = format!(
            "const r = document.getElementById('{id}').getBoundingClientRect(); return [Math.round(r.x + r.width / 2), Math.round(r.y + r.height / 2)];"
        );
        let v = session.execute_sync(&script, vec![]).unwrap();
        (v[0].as_f64().unwrap() as i32, v[1].as_f64().unwrap() as i32)
    };
    let (ix, iy) = coords("name");
    session.pointer_click(ix, iy, 0).unwrap();
    session.type_text("Binh").unwrap();
    let typed = session
        .execute_sync("return document.getElementById('name').value;", vec![])
        .unwrap();
    assert_eq!(typed, json!("Binh"));

    let (bx, by) = coords("btn");
    session.pointer_click(bx, by, 0).unwrap();
    thread::sleep(Duration::from_millis(150));
    let out = session
        .execute_sync("return document.getElementById('out').textContent;", vec![])
        .unwrap();
    assert_eq!(out, json!("Chao Binh"));

    // Click a link, navigate, then go back.
    let (gx, gy) = coords("go");
    session.pointer_click(gx, gy, 0).unwrap();
    let deadline = Instant::now() + Duration::from_secs(4);
    while Instant::now() < deadline
        && session.current_url().unwrap() != fixture.url("127.0.0.1", "/second")
    {
        thread::sleep(Duration::from_millis(80));
    }
    assert_eq!(
        session.current_url().unwrap(),
        fixture.url("127.0.0.1", "/second")
    );
    assert_eq!(session.title().unwrap(), "Second Page");
    session.back().unwrap();
    let deadline = Instant::now() + Duration::from_secs(4);
    while Instant::now() < deadline && session.current_url().unwrap() != light {
        thread::sleep(Duration::from_millis(80));
    }
    assert_eq!(session.current_url().unwrap(), light);

    session.shutdown();
    let _ = std::fs::remove_dir_all(&logs);
}

// --------------------------------------------------------------------------- CEF

fn wait_for_event<F>(
    rx: &mpsc::Receiver<CefEvent>,
    timeout: Duration,
    mut pred: F,
) -> (Value, usize, Option<(u64, u32, u32, Vec<u8>)>)
where
    F: FnMut(&Value) -> bool,
{
    let deadline = Instant::now() + timeout;
    let mut frames = 0usize;
    let mut last_frame = None;
    let mut seen = Vec::new();
    loop {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .unwrap_or_default();
        if remaining.is_zero() {
            panic!("timeout waiting for CEF event; seen: {seen:?}");
        }
        match rx.recv_timeout(remaining) {
            Ok(CefEvent::Frame {
                tab,
                width,
                height,
                bgra,
                ..
            }) => {
                frames += 1;
                last_frame = Some((tab, width, height, bgra));
            }
            Ok(CefEvent::Event(v)) => {
                if v.get("event").and_then(|e| e.as_str()) != Some("frame") {
                    seen.push(v.to_string());
                }
                if pred(&v) {
                    return (v, frames, last_frame);
                }
            }
            Ok(CefEvent::Eof) => panic!("CEF helper exited unexpectedly; seen: {seen:?}"),
            Ok(CefEvent::ProtocolError(e)) => panic!("CEF protocol error: {e}; seen: {seen:?}"),
            Err(_) => panic!("timeout waiting for CEF event; seen: {seen:?}"),
        }
    }
}

fn cef_eval(
    engine: &CefEngine,
    rx: &mpsc::Receiver<CefEvent>,
    tab: u64,
    id: &str,
    expr: &str,
) -> Option<String> {
    engine.eval(tab, id, expr).expect("send eval");
    let (ev, _, _) = wait_for_event(rx, Duration::from_secs(8), |v| {
        v.get("event").and_then(|e| e.as_str()) == Some("eval_result")
            && v.get("id").and_then(|i| i.as_str()) == Some(id)
    });
    assert_eq!(
        ev.get("ok").and_then(|v| v.as_bool()),
        Some(true),
        "eval failed: {ev}"
    );
    // DevTools result: { "result": { "result": { "type": "string", "value": "..." } } }
    let val = &ev["result"]["result"];
    if let Some(s) = val.get("value").and_then(|v| v.as_str()) {
        Some(s.to_string())
    } else if val.get("type").and_then(|t| t.as_str()) == Some("undefined") {
        None
    } else {
        Some(val["value"].to_string())
    }
}

#[test]
fn cef_shared_helper_loads_tabs_renders_frames_and_handles_input() {
    let paths = EnginePaths::discover();
    if !engine_required_or_skip("cef", paths.cef_available()) {
        return;
    }
    let fixture = Fixture::start();
    let cache = temp_dir("cef-cache");
    let config = CefConfig::from_engine_paths(&paths, &cache, 2, vec![]);
    let (tx, rx) = mpsc::channel::<CefEvent>();
    let mut engine = CefEngine::spawn(&config, move |ev| {
        let _ = tx.send(ev);
    })
    .expect("spawn CEF helper");

    wait_for_event(&rx, Duration::from_secs(20), |v| {
        v.get("event").and_then(|e| e.as_str()) == Some("ready")
    });

    // Tab 1: load, render, evaluate JS.
    engine
        .create_tab(1, &fixture.url("127.0.0.1", "/light"), 900, 640, true)
        .unwrap();
    let (load, _frames, _) = wait_for_event(&rx, Duration::from_secs(20), |v| {
        v.get("event").and_then(|e| e.as_str()) == Some("load_end")
            && v.get("tab").and_then(|t| t.as_u64()) == Some(1)
    });
    assert_eq!(load["http_status"], 200);

    // Wait for a painted frame for tab 1 and validate dimensions/content. The
    // helper may emit an initial uniform (pre-paint) frame right after load,
    // so keep collecting until a frame with actual page content arrives.
    engine.set_visibility(1, true).unwrap();
    let deadline = Instant::now() + Duration::from_secs(8);
    let mut got_frame = None;
    let mut frame_count = 0usize;
    while Instant::now() < deadline {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(CefEvent::Frame {
                tab: 1,
                width,
                height,
                dirty,
                bgra,
            }) => {
                frame_count += 1;
                assert_eq!((width, height), (900, 640));
                // BGRA dirty-rect payload: exactly the dirty area.
                let expected: usize = dirty
                    .iter()
                    .map(|r| r[2] as usize * r[3] as usize * 4)
                    .sum();
                assert_eq!(bgra.len(), expected);
                // The fixture has a light background and dark text, so a
                // painted frame must not be a single flat color.
                let first = &bgra[0..4];
                let distinct = bgra.chunks_exact(4).any(|px| px != first);
                if distinct {
                    got_frame = Some((width, height, bgra));
                    break;
                }
            }
            Ok(CefEvent::Event(_)) => {}
            Ok(other) => panic!("unexpected CEF event while waiting for frame: {other:?}"),
            Err(_) => {}
        }
    }
    let (fw, fh, _rgba) = got_frame
        .unwrap_or_else(|| panic!("no painted CEF frame for tab 1 after {frame_count} frame(s)"));
    assert_eq!((fw, fh), (900, 640));

    let title = cef_eval(&engine, &rx, 1, "title1", "document.title").unwrap();
    assert_eq!(title, "Light Fixture");
    let text = cef_eval(
        &engine,
        &rx,
        1,
        "text1",
        "document.getElementById('hello').textContent",
    )
    .unwrap();
    assert_eq!(text, "Xin chao fixture");

    // Input: click the input, type, click the button, read result.
    let rect_json = cef_eval(
        &engine,
        &rx,
        1,
        "rects",
        "JSON.stringify(['name','btn'].map(id => { const r = document.getElementById(id).getBoundingClientRect(); return [Math.round(r.x + r.width/2), Math.round(r.y + r.height/2)]; }))",
    )
    .unwrap();
    let rects: Value = serde_json::from_str(&rect_json).unwrap();
    let (ix, iy) = (
        rects[0][0].as_i64().unwrap() as i32,
        rects[0][1].as_i64().unwrap() as i32,
    );
    let (bx, by) = (
        rects[1][0].as_i64().unwrap() as i32,
        rects[1][1].as_i64().unwrap() as i32,
    );
    engine.focus(1, true).unwrap();
    engine.mouse(1, "click", ix, iy, 0, 0).unwrap();
    thread::sleep(Duration::from_millis(150));
    engine.text(1, "Binh").unwrap();
    thread::sleep(Duration::from_millis(200));
    let val = cef_eval(
        &engine,
        &rx,
        1,
        "val1",
        "document.getElementById('name').value",
    )
    .unwrap();
    assert_eq!(val, "Binh", "typed text did not reach the focused input");
    engine.mouse(1, "click", bx, by, 0, 0).unwrap();
    thread::sleep(Duration::from_millis(250));
    let out = cef_eval(
        &engine,
        &rx,
        1,
        "out1",
        "document.getElementById('out').textContent",
    )
    .unwrap();
    assert_eq!(out, "Chao Binh");

    // Tab 2 and tab 3 are hosted by the same helper process (local + localhost
    // origin, plus a distinct loopback alias).
    engine
        .create_tab(2, &fixture.url("127.0.0.1", "/second"), 800, 600, false)
        .unwrap();
    engine
        .create_tab(3, &fixture.url("localhost", "/light"), 640, 480, false)
        .unwrap();
    wait_for_event(&rx, Duration::from_secs(15), |v| {
        v.get("event").and_then(|e| e.as_str()) == Some("load_end")
            && v.get("tab").and_then(|t| t.as_u64()) == Some(2)
    });
    wait_for_event(&rx, Duration::from_secs(15), |v| {
        v.get("event").and_then(|e| e.as_str()) == Some("load_end")
            && v.get("tab").and_then(|t| t.as_u64()) == Some(3)
    });
    let title2 = cef_eval(&engine, &rx, 2, "title2", "document.title").unwrap();
    assert_eq!(title2, "Second Page");
    let title3 = cef_eval(&engine, &rx, 3, "title3", "document.title").unwrap();
    assert_eq!(title3, "Light Fixture");

    // Renderer processes for the helper must respect the limit of 2.
    let helper = config.helper.to_string_lossy().to_string();
    let renderers = count_helper_processes(&helper, Some("--type=renderer"));
    assert!(
        renderers <= 2,
        "renderer-process-limit=2 violated: {renderers} renderers"
    );

    // Tab 2 is hidden: showing it must produce frames with its own dimensions.
    engine.set_visibility(2, true).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut tab2_frame = false;
    while Instant::now() < deadline {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(CefEvent::Frame {
                tab: 2,
                width,
                height,
                ..
            }) => {
                assert_eq!((width, height), (800, 600));
                tab2_frame = true;
                break;
            }
            Ok(_) => {}
            Err(_) => {}
        }
    }
    assert!(tab2_frame, "visible tab 2 produced no frame");

    // Closing the last tabs and shutting down ends the helper cleanly.
    engine.close_tab(1).unwrap();
    engine.close_tab(2).unwrap();
    engine.close_tab(3).unwrap();
    engine.shutdown();
    // Drain remaining events; shutdown_complete should have been emitted.
    let mut saw_shutdown_complete = false;
    while let Ok(ev) = rx.recv_timeout(Duration::from_millis(300)) {
        if let CefEvent::Event(v) = ev {
            if v.get("event").and_then(|e| e.as_str()) == Some("shutdown_complete") {
                saw_shutdown_complete = true;
            }
        }
    }
    assert!(
        saw_shutdown_complete,
        "helper did not report shutdown_complete"
    );
    drop(engine);
    let _ = std::fs::remove_dir_all(&cache);
}

fn count_helper_processes(helper: &str, arg_filter: Option<&str>) -> usize {
    let mut count = 0;
    if let Ok(entries) = std::fs::read_dir("/proc") {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if !name.chars().all(|c| c.is_ascii_digit()) {
                continue;
            }
            let Ok(cmdline) = std::fs::read(entry.path().join("cmdline")) else {
                continue;
            };
            let parts: Vec<&str> = cmdline
                .split(|b| *b == 0)
                .filter(|s| !s.is_empty())
                .map(|s| std::str::from_utf8(s).unwrap_or(""))
                .collect();
            if parts.first() == Some(&helper) {
                if let Some(filter) = arg_filter {
                    if parts.iter().any(|p| *p == filter) {
                        count += 1;
                    }
                } else {
                    count += 1;
                }
            }
        }
    }
    count
}
