//! Shared CEF (Chromium Embedded Framework) helper client.
//!
//! All Chromium tabs live inside one `shadow-cef` browser process. The helper
//! speaks length-prefixed binary frames on stdout (JSON events and raw BGRA
//! dirty-rectangle frames) and accepts newline-delimited JSON commands on
//! stdin. BGRA is deliberate: cairo ARGB32 on little-endian is BGRA in
//! memory, so the shell paints CEF pixels with no channel swap and no
//! full-frame copy (the old RGBA path paid a scalar swap per pixel in the
//! helper plus two full-frame copies).

use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{BufReader, Read, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use shadow_core::paths::EnginePaths;

#[derive(Debug)]
pub enum CefError {
    Unavailable(String),
    Spawn(String),
    Io(std::io::Error),
    Protocol(String),
    Stopped,
}

impl fmt::Display for CefError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CefError::Unavailable(e) => write!(f, "CEF chưa sẵn sàng: {e}"),
            CefError::Spawn(e) => write!(f, "không khởi động được helper CEF: {e}"),
            CefError::Io(e) => write!(f, "lỗi vào/ra CEF: {e}"),
            CefError::Protocol(e) => write!(f, "lỗi giao thức CEF: {e}"),
            CefError::Stopped => f.write_str("helper CEF đã dừng"),
        }
    }
}

impl std::error::Error for CefError {}

impl From<std::io::Error> for CefError {
    fn from(value: std::io::Error) -> Self {
        CefError::Io(value)
    }
}

#[derive(Clone, Debug)]
pub enum CefEvent {
    /// A JSON event from the helper (created, load_end, eval_result, ...).
    Event(Value),
    /// One OSR paint for a tab: BGRA pixels for `dirty` rectangles
    /// (`[x, y, w, h]` in view pixels), concatenated row by row in
    /// dirty order. The receiver keeps a persistent `width*height`
    /// BGRA buffer and copies only these rows into it. A full-frame
    /// paint is a single dirty rect covering the view.
    Frame {
        tab: u64,
        width: u32,
        height: u32,
        dirty: Vec<[u32; 4]>,
        bgra: Vec<u8>,
    },
    /// The helper's stdout closed.
    Eof,
    /// The helper output could not be parsed.
    ProtocolError(String),
}

#[derive(Clone, Debug)]
pub struct CefConfig {
    pub helper: PathBuf,
    pub cef_root: Option<PathBuf>,
    /// CEF `root_cache_path`. Despite the historical name this is
    /// profile data (the helper puts the Chromium profile with
    /// cookies/localStorage in `profile/` below it), so callers
    /// pass `ShadowPaths::cef_profile_root()` inside the durable
    /// profile — never a cache directory.
    pub cache_dir: PathBuf,
    pub log_path: PathBuf,
    pub renderer_limit: usize,
    pub extension_dirs: Vec<String>,
    /// Hardware acceleration for the helper's GPU process (ANGLE
    /// GL-EGL + GPU rasterization + VA-API decode on the system Mesa).
    /// `false` is the old software-OSR mode (`--disable-gpu`).
    /// Defaults from [`super::gpu_acceleration_enabled`] — the
    /// persisted `gpu_acceleration_enabled` key / env override — at
    /// config-build time, so toggling the setting applies the next
    /// time the helper (re)starts.
    pub gpu_acceleration: bool,
    /// Chromium sandbox for renderer/utility subprocesses. ON by
    /// default: namespace-sandbox conditions were verified read-only
    /// on PhiShadow's PC (userns open, AppArmor not active on the
    /// XanMod kernel — docs/CEF-SANDBOX-VERIFICATION.md), and
    /// Chromium fails closed (aborts) rather than running
    /// unsandboxed when no backend exists. Explicit opt-out only:
    /// `SHADOW_CEF_NO_SANDBOX=1`. Stock-Ubuntu installs additionally
    /// need the AppArmor `userns` profile in the .deb (packaging
    /// follow-up in the same doc). The helper reports the effective
    /// value in its `ready` event.
    pub sandbox: bool,
    /// Windowless frame-rate ceiling resolved from frame pacing +
    /// real display refresh rate (60–1000 Hz, never locked to 60).
    pub frame_rate: u32,
}

/// Effective CEF sandbox switch from the environment (default ON).
pub fn cef_sandbox_enabled() -> bool {
    if std::env::var("SHADOW_CEF_NO_SANDBOX")
        .map(|v| matches!(v.trim(), "1" | "on" | "true" | "TRUE"))
        .unwrap_or(false)
    {
        return false;
    }
    !std::env::var("SHADOW_CEF_SANDBOX")
        .map(|v| matches!(v.trim(), "0" | "off" | "false" | "FALSE"))
        .unwrap_or(false)
}

impl CefConfig {
    pub fn from_engine_paths(
        paths: &EnginePaths,
        cache_dir: &Path,
        renderer_limit: usize,
        extension_dirs: Vec<String>,
    ) -> Self {
        let cache_dir = cache_dir.to_path_buf();
        let log_path = cache_dir.join("cef.log");
        Self {
            helper: paths.cef_helper.clone(),
            cef_root: paths.cef_root.clone(),
            cache_dir,
            log_path,
            renderer_limit: renderer_limit.max(1),
            extension_dirs,
            gpu_acceleration: super::gpu_acceleration_enabled(),
            sandbox: cef_sandbox_enabled(),
            frame_rate: super::frame_rate_hz(),
        }
    }

    /// Pin the GPU switch explicitly (tests, doctor probes) instead of
    /// reading the persisted key.
    pub fn with_gpu_acceleration(mut self, enabled: bool) -> Self {
        self.gpu_acceleration = enabled;
        self
    }

    pub fn validate(&self) -> Result<(), CefError> {
        if !self.helper.is_file() {
            return Err(CefError::Unavailable(format!(
                "không thấy helper {} (chạy scripts/build.sh)",
                self.helper.display()
            )));
        }
        let Some(root) = &self.cef_root else {
            return Err(CefError::Unavailable(
                "không tìm thấy thư mục CEF trong engines/chromium".to_string(),
            ));
        };
        // Both layouts EnginePaths::cef_available accepts: nested
        // upstream (Release/ + Resources/) and packaged flat
        // (libcef.so + icudtl.dat + resources.pak side by side).
        // Validating only the nested shape made a flat install
        // report CEF unavailable at spawn time.
        let nested = root.join("Release/libcef.so").exists()
            && root.join("Resources/icudtl.dat").exists()
            && root.join("Resources/resources.pak").exists();
        let flat = root.join("libcef.so").exists()
            && root.join("icudtl.dat").exists()
            && root.join("resources.pak").exists();
        if !nested && !flat {
            return Err(CefError::Unavailable(format!(
                "thiếu runtime CEF trong {} (cần Release/libcef.so + Resources/ hoặc layout phẳng libcef.so + icudtl.dat + resources.pak)",
                root.display()
            )));
        }
        Ok(())
    }
}

/// CEF's Ozone backend is X11: without DISPLAY/XAUTHORITY the helper dies
/// with "Missing X server or $DISPLAY" even though the GTK shell itself is
/// happily running on Wayland (seen on PhiShadow's GNOME/Wayland PC when the
/// app was launched without the Xwayland variables in its environment).
/// Fill in the missing variables by discovering the live Xwayland socket and
/// Mutter's auth file, without overriding values the session already set.
fn apply_x11_env(cmd: &mut Command) {
    if std::env::var_os("DISPLAY").is_none() {
        for n in 0..4 {
            if Path::new(&format!("/tmp/.X11-unix/X{n}")).exists() {
                cmd.env("DISPLAY", format!(":{n}"));
                break;
            }
        }
    }
    if std::env::var_os("XAUTHORITY").is_none() {
        let runtime = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .map(|_| PathBuf::from(format!("/run/user/{}", unsafe { libc::getuid() })))
            });
        if let Some(dir) = runtime {
            if let Ok(entries) = fs::read_dir(&dir) {
                let mut auth: Vec<PathBuf> = entries
                    .filter_map(|e| e.ok().map(|e| e.path()))
                    .filter(|p| {
                        p.file_name()
                            .map(|n| n.to_string_lossy().starts_with(".mutter-Xwaylandauth."))
                            .unwrap_or(false)
                    })
                    .collect();
                auth.sort();
                if let Some(path) = auth.pop() {
                    cmd.env("XAUTHORITY", path);
                }
            }
        }
    }
}

/// Owns the single shared CEF helper process. Dropping it terminates the
/// helper's whole process group so no renderer lingers.
pub struct CefEngine {
    child: Child,
    stdin: Arc<Mutex<ChildStdin>>,
    alive: Arc<std::sync::atomic::AtomicBool>,
    exited: bool,
}

impl CefEngine {
    /// Spawn the helper. `sink` is invoked on the reader thread for every
    /// event/frame; the GTK UI forwards these into a `glib::Sender`, tests can
    /// use a `std::sync::mpsc::Sender`.
    pub fn spawn<F>(config: &CefConfig, sink: F) -> Result<Self, CefError>
    where
        F: Fn(CefEvent) + Send + 'static,
    {
        config.validate()?;
        fs::create_dir_all(&config.cache_dir)?;
        let stderr_path = config.cache_dir.join("cef-stderr.log");
        let stderr = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&stderr_path)?;

        // Canonicalize so CEF's root_cache_path/cache_path child check does
        // not trip over symlinked ~/.cache (seen on PhiShadow's PC where
        // ~/.cache -> ~/ssd15/.cache made cache_path "invalid").
        let cache_dir =
            fs::canonicalize(&config.cache_dir).unwrap_or_else(|_| config.cache_dir.clone());

        let mut cmd = Command::new(&config.helper);
        apply_x11_env(&mut cmd);
        super::apply_session_audio_env(&mut cmd);
        cmd.arg(format!("--shadow-cache={}", cache_dir.display()));
        cmd.arg(format!("--shadow-log={}", config.log_path.display()));
        cmd.arg(format!(
            "--renderer-process-limit={}",
            config.renderer_limit.max(1)
        ));
        // The helper branches its Chromium GPU switches on this (see
        // `super::cef_gpu_switches` for the exact list per position).
        cmd.arg(if config.gpu_acceleration {
            "--shadow-gpu=on"
        } else {
            "--shadow-gpu=off"
        });
        cmd.arg(format!(
            "--shadow-frame-rate={}",
            config.frame_rate.clamp(1, 1000)
        ));
        cmd.arg(if config.sandbox {
            "--shadow-sandbox=on"
        } else {
            "--shadow-sandbox=off"
        });
        if let Some(root) = &config.cef_root {
            cmd.arg(format!(
                "--shadow-resources={}",
                root.join("Resources").display()
            ));
            cmd.arg(format!(
                "--shadow-locales={}",
                root.join("Resources/locales").display()
            ));
        }
        for dir in &config.extension_dirs {
            cmd.arg(format!("--shadow-extension={dir}"));
        }
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::from(stderr));
        unsafe {
            cmd.pre_exec(|| {
                libc::setpgid(0, 0);
                Ok(())
            });
        }
        let mut child = cmd.spawn().map_err(|e| CefError::Spawn(e.to_string()))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| CefError::Spawn("thiếu stdin".to_string()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| CefError::Spawn("thiếu stdout".to_string()))?;
        let alive = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let alive_reader = alive.clone();

        thread::Builder::new()
            .name("cef-reader".to_string())
            .spawn(move || {
                let mut reader = BufReader::new(stdout);
                loop {
                    match read_packet(&mut reader) {
                        Ok(Some(CefEvent::Eof)) | Ok(None) => {
                            alive_reader.store(false, std::sync::atomic::Ordering::SeqCst);
                            sink(CefEvent::Eof);
                            break;
                        }
                        Ok(Some(ev)) => sink(ev),
                        Err(e) => {
                            alive_reader.store(false, std::sync::atomic::Ordering::SeqCst);
                            sink(CefEvent::ProtocolError(e));
                            break;
                        }
                    }
                }
            })
            .map_err(|e| CefError::Spawn(e.to_string()))?;

        Ok(Self {
            child,
            stdin: Arc::new(Mutex::new(stdin)),
            alive,
            exited: false,
        })
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(std::sync::atomic::Ordering::SeqCst)
    }

    pub fn send(&self, cmd: &Value) -> Result<(), CefError> {
        if !self.is_alive() {
            return Err(CefError::Stopped);
        }
        let mut line = serde_json::to_string(cmd).map_err(|e| CefError::Protocol(e.to_string()))?;
        line.push('\n');
        let mut stdin = self.stdin.lock().map_err(|_| CefError::Stopped)?;
        stdin.write_all(line.as_bytes())?;
        stdin.flush()?;
        Ok(())
    }

    /// Queue a tab in the helper. Creation is asynchronous (`created`
    /// event), but callers do not need to wait for it: the helper keeps
    /// focus/visibility/resize as state and replays a pending navigate
    /// once the browser exists, and commands for a closing/unknown tab
    /// are dropped instead of reported as `no such tab` errors.
    pub fn create_tab(
        &self,
        tab: u64,
        url: &str,
        width: u32,
        height: u32,
        visible: bool,
    ) -> Result<(), CefError> {
        self.send(&json!({
            "cmd": "create", "tab": tab, "url": url,
            "width": width.max(1), "height": height.max(1), "visible": visible
        }))
    }

    pub fn close_tab(&self, tab: u64) -> Result<(), CefError> {
        self.send(&json!({"cmd": "close", "tab": tab}))
    }

    pub fn navigate(&self, tab: u64, url: &str) -> Result<(), CefError> {
        self.send(&json!({"cmd": "navigate", "tab": tab, "url": url}))
    }

    pub fn back(&self, tab: u64) -> Result<(), CefError> {
        self.send(&json!({"cmd": "back", "tab": tab}))
    }

    pub fn forward(&self, tab: u64) -> Result<(), CefError> {
        self.send(&json!({"cmd": "forward", "tab": tab}))
    }

    pub fn reload(&self, tab: u64) -> Result<(), CefError> {
        self.send(&json!({"cmd": "reload", "tab": tab}))
    }

    pub fn stop(&self, tab: u64) -> Result<(), CefError> {
        self.send(&json!({"cmd": "stop", "tab": tab}))
    }

    pub fn resize(&self, tab: u64, width: u32, height: u32) -> Result<(), CefError> {
        self.send(
            &json!({"cmd": "resize", "tab": tab, "width": width.max(1), "height": height.max(1)}),
        )
    }

    pub fn set_visibility(&self, tab: u64, visible: bool) -> Result<(), CefError> {
        self.send(&json!({"cmd": "visibility", "tab": tab, "visible": visible}))
    }

    pub fn focus(&self, tab: u64, focused: bool) -> Result<(), CefError> {
        self.send(&json!({"cmd": "focus", "tab": tab, "focused": focused}))
    }

    pub fn mouse(
        &self,
        tab: u64,
        action: &str,
        x: i32,
        y: i32,
        button: u8,
        modifiers: u32,
    ) -> Result<(), CefError> {
        self.send(&json!({
            "cmd": "mouse", "tab": tab, "action": action,
            "x": x, "y": y, "button": button, "modifiers": modifiers
        }))
    }

    /// Wheel input in CEF sign convention (positive = up/left).
    /// `precise` = touchpad surface deltas (no scroll animation,
    /// 1:1); discrete/hi-res mouse notches go as pixel granularity
    /// so Chromium animates the glide like Chrome. `ended` marks
    /// touchpad gesture end (phase ENDED, zero delta).
    #[allow(clippy::too_many_arguments)]
    pub fn wheel(
        &self,
        tab: u64,
        x: i32,
        y: i32,
        dx: f64,
        dy: f64,
        ticks_x: f64,
        ticks_y: f64,
        precise: bool,
        ended: bool,
        modifiers: u32,
    ) -> Result<(), CefError> {
        self.send(&json!({
            "cmd": "wheel", "tab": tab, "x": x, "y": y,
            "dx": dx, "dy": dy, "ticks_x": ticks_x, "ticks_y": ticks_y,
            "precise": precise, "ended": ended, "modifiers": modifiers
        }))
    }

    /// One raw touch contact (`phase`: pressed|moved|released|cancelled).
    /// Chromium's gesture recognizer turns these into touch scroll with
    /// momentum and pinch zoom inside the page.
    pub fn touch(&self, tab: u64, phase: &str, id: i32, x: f64, y: f64) -> Result<(), CefError> {
        self.send(&json!({
            "cmd": "touch", "tab": tab, "phase": phase, "id": id, "x": x, "y": y
        }))
    }

    pub fn key(&self, tab: u64, key: &str, modifiers: u32) -> Result<(), CefError> {
        self.send(&json!({"cmd": "key", "tab": tab, "key": key, "modifiers": modifiers}))
    }

    pub fn text(&self, tab: u64, text: &str) -> Result<(), CefError> {
        self.send(&json!({"cmd": "text", "tab": tab, "text": text}))
    }

    pub fn eval(&self, tab: u64, id: &str, expr: &str) -> Result<(), CefError> {
        self.send(&json!({"cmd": "eval", "tab": tab, "id": id, "expr": expr}))
    }

    /// Ask the helper to close every browser and quit; falls back to SIGKILL
    /// after a short grace period.
    pub fn shutdown(&mut self) {
        let _ = self.send(&json!({"cmd": "shutdown"}));
        let deadline = Instant::now() + Duration::from_millis(1500);
        while Instant::now() < deadline {
            if let Ok(Some(_)) = self.child.try_wait() {
                self.exited = true;
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
        self.force_kill();
    }

    fn force_kill(&mut self) {
        if self.exited {
            return;
        }
        self.exited = true;
        let pid = self.child.id() as i32;
        if pid > 0 {
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for CefEngine {
    fn drop(&mut self) {
        // If the helper is still alive (unexpected drop path), take it and
        // its renderer children down with the process group.
        self.force_kill();
    }
}

fn read_exact_or_eof<R: Read>(reader: &mut R, buf: &mut [u8]) -> Result<bool, String> {
    let mut read = 0;
    while read < buf.len() {
        match reader.read(&mut buf[read..]) {
            Ok(0) if read == 0 => return Ok(false),
            Ok(0) => return Err("EOF giữa khung dữ liệu".to_string()),
            Ok(n) => read += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(true)
}

fn read_packet<R: Read>(reader: &mut R) -> Result<Option<CefEvent>, String> {
    let mut len_buf = [0u8; 4];
    if !read_exact_or_eof(reader, &mut len_buf)? {
        return Ok(Some(CefEvent::Eof));
    }
    let payload_len = u32::from_le_bytes(len_buf) as usize;
    if payload_len == 0 || payload_len > 64 * 1024 * 1024 {
        return Err(format!("độ dài khung CEF không hợp lệ: {payload_len}"));
    }
    // Stream the packet: read the type byte, then exactly the parts
    // each kind needs. The old code read the whole payload into one
    // Vec and then copied the pixels out of it again — two full-frame
    // copies per paint on the shell side alone.
    let mut kind = [0u8; 1];
    if !read_exact_or_eof(reader, &mut kind)? {
        return Err("EOF giữa payload CEF".to_string());
    }
    match kind[0] {
        1 => {
            let mut body = vec![0u8; payload_len - 1];
            if !read_exact_or_eof(reader, &mut body)? {
                return Err("EOF giữa payload CEF".to_string());
            }
            let event: Value = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
            Ok(Some(CefEvent::Event(event)))
        }
        2 => {
            if payload_len < 5 {
                return Err("khung ảnh CEF quá ngắn".to_string());
            }
            let mut hl_buf = [0u8; 4];
            if !read_exact_or_eof(reader, &mut hl_buf)? {
                return Err("EOF giữa header ảnh CEF".to_string());
            }
            let header_len = u32::from_le_bytes(hl_buf) as usize;
            if 5 + header_len > payload_len {
                return Err("header ảnh CEF bị cắt".to_string());
            }
            let mut header_bytes = vec![0u8; header_len];
            if !read_exact_or_eof(reader, &mut header_bytes)? {
                return Err("EOF giữa header ảnh CEF".to_string());
            }
            let header: Value = serde_json::from_slice(&header_bytes).map_err(|e| e.to_string())?;
            let tab = header.get("tab").and_then(|v| v.as_u64()).unwrap_or(0);
            let width = header.get("width").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
            let height = header.get("height").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
            if header.get("format").and_then(|v| v.as_str()) != Some("bgra") {
                return Err(
                    "helper CEF cũ (frame RGBA) không khớp shell BGRA — build lại helper"
                        .to_string(),
                );
            }
            let mut dirty: Vec<[u32; 4]> = Vec::new();
            if let Some(rects) = header.get("dirty").and_then(|v| v.as_array()) {
                for r in rects {
                    let Some(r) = r.as_array() else { continue };
                    let get = |i: usize| r.get(i).and_then(|v| v.as_u64()).unwrap_or(0) as u32;
                    dirty.push([get(0), get(1), get(2), get(3)]);
                }
            }
            if dirty.is_empty() {
                dirty.push([0, 0, width, height]);
            }
            let pixel_len = payload_len - 5 - header_len;
            let expected: usize = dirty
                .iter()
                .map(|r| r[2] as usize * r[3] as usize * 4)
                .sum();
            if pixel_len != expected {
                return Err(format!(
                    "kích thước ảnh CEF lệch: {pixel_len} != {expected}"
                ));
            }
            let mut bgra = vec![0u8; pixel_len];
            if !read_exact_or_eof(reader, &mut bgra)? {
                return Err("EOF giữa payload CEF".to_string());
            }
            Ok(Some(CefEvent::Frame {
                tab,
                width,
                height,
                dirty,
                bgra,
            }))
        }
        other => Err(format!("loại khung CEF không hỗ trợ: {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packet_parsing_events_and_frames() {
        // Event packet.
        let body = br#"{"event":"ready"}"#;
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&((body.len() + 1) as u32).to_le_bytes());
        bytes.push(1);
        bytes.extend_from_slice(body);
        let ev = read_packet(&mut &bytes[..]).unwrap().unwrap();
        match ev {
            CefEvent::Event(v) => assert_eq!(v["event"], "ready"),
            other => panic!("unexpected {other:?}"),
        }

        // Frame packet: 4x2 view, one 1x1 dirty rect at (2,1), BGRA.
        let header = br#"{"event":"frame","tab":7,"width":4,"height":2,"format":"bgra","dirty":[[2,1,1,1]]}"#;
        let mut payload = Vec::new();
        payload.push(2);
        payload.extend_from_slice(&(header.len() as u32).to_le_bytes());
        payload.extend_from_slice(header);
        payload.extend_from_slice(&[10, 20, 30, 255]);
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&payload);
        let frame = read_packet(&mut &bytes[..]).unwrap().unwrap();
        match frame {
            CefEvent::Frame {
                tab,
                width,
                height,
                dirty,
                bgra,
            } => {
                assert_eq!(
                    (tab, width, height, dirty.as_slice(), bgra.as_slice()),
                    (7, 4, 2, &[[2, 1, 1, 1]][..], &[10, 20, 30, 255][..])
                );
            }
            other => panic!("unexpected {other:?}"),
        }
    }
}
