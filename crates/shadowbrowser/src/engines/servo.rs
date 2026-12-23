//! Servo adapter: launches `servoshell --headless --webdriver=<port>` and
//! drives it over the WebDriver HTTP API (no external HTTP client crate).
//!
//! Each Servo tab owns one process. When the tab sleeps or closes, the whole
//! process group is terminated, so an unused Servo engine holds no RAM.

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use serde_json::{json, Value};

#[derive(Debug)]
pub enum ServoError {
    Spawn(String),
    NotReady(String),
    Exited(String),
    Timeout(String),
    Http(u16, String),
    Protocol(String),
    Io(std::io::Error),
    Json(serde_json::Error),
    Base64(String),
}

impl fmt::Display for ServoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ServoError::Spawn(e) => write!(f, "không khởi động được Servo: {e}"),
            ServoError::NotReady(e) => write!(f, "Servo chưa sẵn sàng: {e}"),
            ServoError::Exited(e) => write!(f, "tiến trình Servo đã thoát: {e}"),
            ServoError::Timeout(e) => write!(f, "Servo quá thời gian: {e}"),
            ServoError::Http(code, msg) => write!(f, "WebDriver HTTP {code}: {msg}"),
            ServoError::Protocol(e) => write!(f, "lỗi giao thức WebDriver: {e}"),
            ServoError::Io(e) => write!(f, "lỗi vào/ra: {e}"),
            ServoError::Json(e) => write!(f, "lỗi JSON: {e}"),
            ServoError::Base64(e) => write!(f, "lỗi ảnh chụp: {e}"),
        }
    }
}

impl std::error::Error for ServoError {}

impl From<std::io::Error> for ServoError {
    fn from(value: std::io::Error) -> Self {
        ServoError::Io(value)
    }
}
impl From<serde_json::Error> for ServoError {
    fn from(value: serde_json::Error) -> Self {
        ServoError::Json(value)
    }
}

fn find_free_port() -> Result<u16, ServoError> {
    let listener =
        TcpListener::bind(("127.0.0.1", 0)).map_err(|e| ServoError::Spawn(e.to_string()))?;
    let port = listener
        .local_addr()
        .map_err(|e| ServoError::Spawn(e.to_string()))?
        .port();
    drop(listener);
    Ok(port)
}

struct WdClient {
    addr: SocketAddr,
}

impl WdClient {
    fn call(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
        timeout: Duration,
    ) -> Result<Value, ServoError> {
        let (status, body_bytes) = self.call_raw(method, path, body, timeout)?;
        let parsed: Value = if body_bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&body_bytes).unwrap_or_else(
                |_| json!({"value": {"error": String::from_utf8_lossy(&body_bytes).to_string()}}),
            )
        };

        if status >= 400 {
            let msg = parsed
                .get("value")
                .and_then(|v| v.get("message").or(Some(v)))
                .map(|v| {
                    v.as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| v.to_string())
                })
                .unwrap_or_else(|| "lỗi không rõ".to_string());
            return Err(ServoError::Http(status, msg));
        }
        Ok(parsed.get("value").cloned().unwrap_or(Value::Null))
    }

    /// Raw HTTP round-trip returning `(status, body)`. The screenshot path
    /// uses this directly: at 1920×1080 the body is ~690KiB of base64 JSON,
    /// and parsing it into a `serde_json::Value` (then cloning the string
    /// out) doubles the allocation churn on every frame for no benefit.
    fn call_raw(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
        timeout: Duration,
    ) -> Result<(u16, Vec<u8>), ServoError> {
        let mut stream = TcpStream::connect_timeout(&self.addr, Duration::from_secs(2))?;
        stream.set_read_timeout(Some(timeout))?;
        stream.set_write_timeout(Some(Duration::from_secs(5)))?;
        let payload = body.map(|b| b.to_string()).unwrap_or_default();
        let request = format!(
            "{method} {path} HTTP/1.1\r\nHost: {}\r\nAccept: application/json\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            self.addr,
            payload.len(),
            payload
        );
        stream.write_all(request.as_bytes())?;
        stream.flush()?;

        let mut reader = BufReader::new(stream);
        let mut status_line = String::new();
        let n = reader.read_line(&mut status_line)?;
        if n == 0 {
            return Err(ServoError::Protocol(
                "kết nối đóng trước khi có phản hồi".to_string(),
            ));
        }
        let mut parts = status_line.split_whitespace();
        let _version = parts.next();
        let status: u16 = parts
            .next()
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| ServoError::Protocol(format!("status line lạ: {status_line:?}")))?;

        let mut content_length: Option<usize> = None;
        let mut chunked = false;
        loop {
            let mut line = String::new();
            let n = reader.read_line(&mut line)?;
            if n == 0 || line == "\r\n" || line == "\n" {
                break;
            }
            if let Some((name, value)) = line.split_once(':') {
                let name = name.trim().to_ascii_lowercase();
                let value = value.trim();
                if name == "content-length" {
                    content_length = value.parse().ok();
                } else if name == "transfer-encoding"
                    && value.to_ascii_lowercase().contains("chunked")
                {
                    chunked = true;
                }
            }
        }

        let body_bytes = if chunked {
            read_chunked(&mut reader)?
        } else if let Some(len) = content_length {
            let mut buf = vec![0u8; len];
            reader.read_exact(&mut buf)?;
            buf
        } else {
            let mut buf = Vec::new();
            reader.read_to_end(&mut buf)?;
            buf
        };

        Ok((status, body_bytes))
    }
}

/// Extract the base64 payload from a WebDriver screenshot body
/// (`{"value":"<base64>"}`) without a full JSON parse. Base64 contains no
/// `"` or `\`, so the first closing quote ends the payload. Returns `None`
/// for any other shape; the caller falls back to the JSON path.
fn extract_screenshot_base64(body: &[u8]) -> Option<&[u8]> {
    const MARKER: &[u8] = b"\"value\":\"";
    let start = body.windows(MARKER.len()).position(|w| w == MARKER)? + MARKER.len();
    let rest = &body[start..];
    let end = rest.iter().position(|&b| b == b'"')?;
    let payload = &rest[..end];
    if payload.is_empty()
        || !payload
            .iter()
            .all(|&b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
    {
        return None;
    }
    Some(payload)
}

fn read_chunked<R: BufRead>(reader: &mut R) -> Result<Vec<u8>, ServoError> {
    let mut out = Vec::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        let size_str = line.trim().split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_str, 16)
            .map_err(|_| ServoError::Protocol(format!("chunk size lạ: {size_str:?}")))?;
        if size == 0 {
            // Consume trailers until blank line.
            loop {
                let mut trailer = String::new();
                let n = reader.read_line(&mut trailer)?;
                if n == 0 || trailer == "\r\n" || trailer == "\n" {
                    break;
                }
            }
            break;
        }
        let mut chunk = vec![0u8; size];
        reader.read_exact(&mut chunk)?;
        out.extend_from_slice(&chunk);
        let mut crlf = [0u8; 2];
        let _ = reader.read_exact(&mut crlf);
    }
    Ok(out)
}

/// A live Servo WebDriver session. Dropping it kills the process group.
pub struct ServoSession {
    child: Child,
    client: WdClient,
    session_id: String,
    port: u16,
    log_path: PathBuf,
}

impl ServoSession {
    pub fn launch(
        servo_bin: &Path,
        log_dir: &Path,
        width: u32,
        height: u32,
        timeout: Duration,
    ) -> Result<Self, ServoError> {
        if !servo_bin.is_file() {
            return Err(ServoError::Spawn(format!(
                "không thấy servoshell tại {}",
                servo_bin.display()
            )));
        }
        fs::create_dir_all(log_dir).ok();
        let port = find_free_port()?;
        let log_path = log_dir.join(format!("servo-{}-{}.log", std::process::id(), port));
        let log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
            .map_err(|e| ServoError::Spawn(format!("không mở được log Servo: {e}")))?;
        let log_err = log
            .try_clone()
            .map_err(|e| ServoError::Spawn(e.to_string()))?;

        // Persistent profile: Servo site data (localStorage) lives
        // inside the Trivane profile, not ~/.local/share/servoshell.
        // Copy-only migration of the legacy dir, source kept intact.
        // NOTE: Servo cookies are in-process only in servoshell and do
        // not survive process death — known engine limit.
        let profile_paths = shadow_core::paths::ShadowPaths::discover();
        let _ = profile_paths.ensure();
        // Private window: never copy legacy site data in.
        if std::env::var_os("TRIVANE_PRIVATE").is_none() {
            if let Some(home) = std::env::var_os("HOME") {
                let legacy = PathBuf::from(home).join(".local/share/servoshell");
                let dst = profile_paths.servo_data_dir().join("servoshell");
                let _ = shadow_core::paths::copy_dir_if_absent(&legacy, &dst);
            }
        }
        let mut cmd = Command::new(servo_bin);
        super::apply_session_audio_env(&mut cmd);
        cmd.env("XDG_DATA_HOME", profile_paths.servo_data_dir())
            .env("XDG_CACHE_HOME", profile_paths.servo_cache_dir())
            .arg(format!(
                "--config-dir={}",
                profile_paths.servo_config_dir().display()
            ));
        cmd.arg("--headless")
            // Media/MSE paths (YouTube etc.) sit behind experimental web
            // platform features in Servo; without this, pages play video
            // with no audible output (PhiShadow report 22/12/2026).
            .arg("--enable-experimental-web-platform-features")
            // Initial size up front (verified against the bundled
            // servoshell: the first screenshot already has these dims),
            // so launch needs no window/rect round-trip and the first
            // frame is not rendered at the 1024x740 default then redone.
            .arg(format!(
                "--window-size={}x{}",
                width.max(200),
                height.max(160)
            ))
            .arg(format!("--webdriver={port}"))
            .stdin(Stdio::null())
            .stdout(Stdio::from(log))
            .stderr(Stdio::from(log_err));
        // Put servoshell in its own process group so cleanup can kill any
        // helper processes it might spawn.
        unsafe {
            cmd.pre_exec(|| {
                libc::setpgid(0, 0);
                Ok(())
            });
        }
        let mut child = cmd.spawn().map_err(|e| ServoError::Spawn(format!("{e}")))?;
        let addr: SocketAddr = format!("127.0.0.1:{port}")
            .parse()
            .expect("valid loopback socket address");
        let client = WdClient { addr };

        // Wait for /status.
        let start = Instant::now();
        let mut ready = false;
        while start.elapsed() < Duration::from_secs(12) {
            if let Ok(Some(status)) = child.try_wait() {
                return Err(ServoError::Exited(format!(
                    "servoshell thoát sớm ({status})"
                )));
            }
            if let Ok(v) = client.call("GET", "/status", None, Duration::from_millis(800)) {
                if v.get("ready").and_then(|r| r.as_bool()) == Some(true) {
                    ready = true;
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(80));
        }
        if !ready {
            kill_process_group(&mut child);
            return Err(ServoError::NotReady(
                "hết thời gian chờ cổng WebDriver".to_string(),
            ));
        }

        let mut session = Self {
            child,
            client,
            session_id: String::new(),
            port,
            log_path,
        };
        // Session creation can take ~4s on first launch while Servo sets up.
        let session_resp = session.client.call(
            "POST",
            "/session",
            Some(&json!({"capabilities": {"alwaysMatch": {"browserName": "servo"}}})),
            Duration::from_secs(30),
        )?;
        let id = session_resp
            .get("sessionId")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ServoError::Protocol("thiếu sessionId trong phản hồi".to_string()))?
            .to_string();
        session.session_id = id;
        // No window/rect call: `--window-size` above already set the
        // initial size, and the worker's screenshot-aspect check re-issues
        // a rect if a Servo build ever ignores the flag.
        let _ = session.call(
            "POST",
            "/timeouts",
            Some(&json!({"pageLoad": timeout.as_millis() as u64, "script": 10_000, "implicit": 0})),
            Duration::from_secs(5),
        );
        Ok(session)
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn log_path(&self) -> &Path {
        &self.log_path
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    fn session_path(&self, suffix: &str) -> String {
        format!("/session/{}{}", self.session_id, suffix)
    }

    fn call(
        &self,
        method: &str,
        suffix: &str,
        body: Option<&Value>,
        timeout: Duration,
    ) -> Result<Value, ServoError> {
        let path = if let Some(rest) = suffix.strip_prefix("RAW:") {
            rest.to_string()
        } else {
            self.session_path(suffix)
        };
        self.client.call(method, &path, body, timeout)
    }

    pub fn navigate(&self, url: &str, timeout: Duration) -> Result<(), ServoError> {
        self.call("POST", "/url", Some(&json!({"url": url})), timeout)
            .map(|_| ())
    }

    pub fn current_url(&self) -> Result<String, ServoError> {
        Ok(self
            .call("GET", "/url", None, Duration::from_secs(5))?
            .as_str()
            .unwrap_or("")
            .to_string())
    }

    pub fn title(&self) -> Result<String, ServoError> {
        Ok(self
            .call("GET", "/title", None, Duration::from_secs(5))?
            .as_str()
            .unwrap_or("")
            .to_string())
    }

    pub fn execute_sync(&self, script: &str, args: Vec<Value>) -> Result<Value, ServoError> {
        self.call(
            "POST",
            "/execute/sync",
            Some(&json!({"script": script, "args": args})),
            Duration::from_secs(6),
        )
    }

    pub fn source(&self) -> Result<String, ServoError> {
        Ok(self
            .call("GET", "/source", None, Duration::from_secs(10))?
            .as_str()
            .unwrap_or("")
            .to_string())
    }

    /// PNG bytes of the current viewport.
    pub fn screenshot_png(&self) -> Result<Vec<u8>, ServoError> {
        let path = self.session_path("/screenshot");
        let (status, body) = self
            .client
            .call_raw("GET", &path, None, Duration::from_secs(8))?;
        if status >= 400 {
            return Err(ServoError::Http(
                status,
                String::from_utf8_lossy(&body).chars().take(300).collect(),
            ));
        }
        if let Some(encoded) = extract_screenshot_base64(&body) {
            return BASE64
                .decode(encoded)
                .map_err(|e| ServoError::Base64(e.to_string()));
        }
        // Unexpected shape: fall back to the generic JSON path.
        let value: Value = serde_json::from_slice(&body)?;
        let encoded = value.get("value").and_then(|v| v.as_str()).ok_or_else(|| {
            ServoError::Protocol("screenshot không phải chuỗi base64".to_string())
        })?;
        BASE64
            .decode(encoded)
            .map_err(|e| ServoError::Base64(e.to_string()))
    }

    pub fn set_window_rect(&self, width: u32, height: u32) -> Result<(), ServoError> {
        self.call(
            "POST",
            "/window/rect",
            Some(&json!({"width": width.max(200), "height": height.max(160), "x": 0, "y": 0})),
            Duration::from_secs(5),
        )
        .map(|_| ())
    }

    pub fn back(&self) -> Result<(), ServoError> {
        self.call("POST", "/back", Some(&json!({})), Duration::from_secs(15))
            .map(|_| ())
    }

    pub fn forward(&self) -> Result<(), ServoError> {
        self.call(
            "POST",
            "/forward",
            Some(&json!({})),
            Duration::from_secs(15),
        )
        .map(|_| ())
    }

    pub fn reload(&self) -> Result<(), ServoError> {
        self.call("POST", "/reload", Some(&json!({})), Duration::from_secs(20))
            .map(|_| ())
    }

    pub fn pointer_click(&self, x: i32, y: i32, button: u8) -> Result<(), ServoError> {
        let btn = match button {
            1 => 1,
            2 => 2,
            _ => 0,
        };
        let body = json!({"actions": [{
            "type": "pointer", "id": "mouse", "parameters": {"pointerType": "mouse"},
            "actions": [
                {"type": "pointerMove", "duration": 0, "x": x, "y": y, "origin": "viewport"},
                // No pause between down/up: measured on the target PC it
                // added ~80ms to every click round-trip (108ms vs 24ms),
                // all of it queued ahead of the repaint screenshot.
                {"type": "pointerDown", "button": btn},
                {"type": "pointerUp", "button": btn}
            ]
        }]});
        self.call("POST", "/actions", Some(&body), Duration::from_secs(10))
            .map(|_| ())
    }

    pub fn pointer_move(&self, x: i32, y: i32) -> Result<(), ServoError> {
        let body = json!({"actions": [{
            "type": "pointer", "id": "mouse", "parameters": {"pointerType": "mouse"},
            "actions": [{"type": "pointerMove", "duration": 0, "x": x, "y": y, "origin": "viewport"}]
        }]});
        self.call("POST", "/actions", Some(&body), Duration::from_secs(10))
            .map(|_| ())
    }

    pub fn scroll_by(&self, dx: f64, dy: f64) -> Result<(), ServoError> {
        self.execute_sync(
            "window.scrollBy(arguments[0], arguments[1]); return window.scrollY;",
            vec![json!(dx), json!(dy)],
        )
        .map(|_| ())
    }

    /// Send WebDriver key actions (values are single characters or WebDriver
    /// codepoints such as `\u{E007}` for Enter).
    pub fn send_keys(&self, keys: &[String]) -> Result<(), ServoError> {
        let mut actions = Vec::with_capacity(keys.len() * 2);
        for key in keys {
            actions.push(json!({"type": "keyDown", "value": key}));
            actions.push(json!({"type": "keyUp", "value": key}));
        }
        let body = json!({"actions": [{"type": "key", "id": "keyboard", "actions": actions}]});
        self.call("POST", "/actions", Some(&body), Duration::from_secs(10))
            .map(|_| ())
    }

    pub fn type_text(&self, text: &str) -> Result<(), ServoError> {
        let keys: Vec<String> = text.chars().map(webdriver_key_for_char).collect();
        if keys.is_empty() {
            return Ok(());
        }
        self.send_keys(&keys)
    }

    /// Send an explicit sequence of keyDown/keyUp actions. `actions` items
    /// are `(is_down, webdriver_key_value)`.
    pub fn send_key_actions(&self, actions: &[(bool, String)]) -> Result<(), ServoError> {
        if actions.is_empty() {
            return Ok(());
        }
        let list: Vec<Value> = actions
            .iter()
            .map(|(down, value)| {
                json!({"type": if *down { "keyDown" } else { "keyUp" }, "value": value})
            })
            .collect();
        let body = json!({"actions": [{"type": "key", "id": "keyboard", "actions": list}]});
        self.call("POST", "/actions", Some(&body), Duration::from_secs(10))
            .map(|_| ())
    }

    /// Graceful shutdown so Servo can flush its cookie jar / HSTS /
    /// auth cache to the profile: DELETE the WebDriver session, give
    /// the process a short window to exit on its own, then SIGTERM,
    /// and only SIGKILL as the last resort. The old path SIGKILLed
    /// immediately, so no Servo cookie ever reached disk and login
    /// sessions died with the process.
    pub fn shutdown(mut self) {
        let _ = self.client.call(
            "DELETE",
            &self.session_path(""),
            None,
            Duration::from_millis(800),
        );
        if wait_child_exit(&mut self.child, Duration::from_millis(700)) {
            return;
        }
        signal_process_group(&self.child, libc::SIGTERM);
        if wait_child_exit(&mut self.child, Duration::from_millis(700)) {
            return;
        }
        kill_process_group(&mut self.child);
    }
}

impl Drop for ServoSession {
    fn drop(&mut self) {
        // If shutdown() already reaped the child this is a no-op.
        kill_process_group(&mut self.child);
    }
}

fn signal_process_group(child: &Child, signal: i32) {
    let pid = child.id() as i32;
    if pid > 0 {
        unsafe {
            libc::kill(-pid, signal);
        }
    }
}

fn wait_child_exit(child: &mut Child, timeout: Duration) -> bool {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return true,
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(_) => return true,
        }
    }
}

fn kill_process_group(child: &mut Child) {
    let pid = child.id() as i32;
    if pid > 0 {
        unsafe {
            libc::kill(-pid, libc::SIGKILL);
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Map a typed character to a WebDriver key action value.
pub fn webdriver_key_for_char(c: char) -> String {
    match c {
        '\n' | '\r' => "\u{E007}".to_string(),
        '\t' => "\u{E004}".to_string(),
        '\u{8}' => "\u{E003}".to_string(),
        '\u{1b}' => "\u{E00C}".to_string(),
        _ => c.to_string(),
    }
}

/// Map a GDK key name (from `gdk::EventKey`) to a WebDriver key value.
pub fn webdriver_key_for_gdk(name: &str) -> Option<String> {
    let value = match name {
        "Return" | "KP_Enter" => "\u{E007}",
        "BackSpace" => "\u{E003}",
        "Tab" => "\u{E004}",
        "Escape" => "\u{E00C}",
        "Delete" => "\u{E017}",
        "Home" => "\u{E011}",
        "End" => "\u{E010}",
        "Page_Up" => "\u{E00E}",
        "Page_Down" => "\u{E00F}",
        "Left" | "KP_Left" => "\u{E012}",
        "Up" | "KP_Up" => "\u{E013}",
        "Right" | "KP_Right" => "\u{E014}",
        "Down" | "KP_Down" => "\u{E015}",
        "space" => " ",
        _ => {
            if name.chars().count() == 1 {
                return Some(name.to_string());
            }
            return None;
        }
    };
    Some(value.to_string())
}

#[allow(dead_code)]
fn _assert_paths(_: &File) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screenshot_base64_extraction() {
        assert_eq!(
            extract_screenshot_base64(br#"{"value":"aGVsbG8="}"#),
            Some(&b"aGVsbG8="[..])
        );
        assert_eq!(
            extract_screenshot_base64(br#"{"value": {"error":"x"}}"#),
            None
        );
        assert_eq!(extract_screenshot_base64(br#"{"value":""}"#), None);
        assert_eq!(extract_screenshot_base64(b"not json"), None);
        // Escaped/non-base64 payload must not be trusted.
        assert_eq!(extract_screenshot_base64(br#"{"value":"a\"b"}"#), None);
    }

    #[test]
    fn key_mapping() {
        assert_eq!(webdriver_key_for_char('\n'), "\u{E007}");
        assert_eq!(webdriver_key_for_gdk("Return").as_deref(), Some("\u{E007}"));
        assert_eq!(webdriver_key_for_gdk("a").as_deref(), Some("a"));
        assert_eq!(webdriver_key_for_gdk("Shift_L"), None);
    }
}
