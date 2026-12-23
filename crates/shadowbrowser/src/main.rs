//! Trivane entry point: GUI with no arguments, plus verification and
//! maintenance subcommands (`doctor`, `resolve`, `import`, `probe`).

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use shadow_core::chrome_import::{import_chrome, ImportOptions, ImportReport};
use shadow_core::crypto::Vault;
use shadow_core::engine::{plan_url, EngineKind, EnginePreference};
use shadow_core::health::HostHealth;
use shadow_core::paths::{expand_tilde, EnginePaths, ShadowPaths};
use shadow_core::settings::Settings;
use shadow_core::storage::{unix_now, Storage};

use shadowbrowser::doctor;
use shadowbrowser::engines::cef::{CefConfig, CefEngine, CefEvent};
use shadowbrowser::engines::servo::ServoSession;
use shadowbrowser::png_util;
use shadowbrowser::ui;

const USAGE: &str = "\
Trivane — trình duyệt lai Servo / WebKitGTK / Chromium (CEF)

CÁCH DÙNG:
  shadowbrowser [url]                     Mở giao diện (mặc định shadow://home)
  shadowbrowser --private [url]           Cửa sổ ẩn danh: hồ sơ tạm, đóng là xóa sạch
  shadowbrowser doctor                    Kiểm tra nhân, helper, runtime và kho dữ liệu
  shadowbrowser resolve <url> [--engine auto|servo|webkit|chromium] [--extensions]
                                          Xem kế hoạch chọn nhân + chuỗi dự phòng
  shadowbrowser import chrome <profile> --bookmarks --history --passwords --consent [--json]
                                          Nhập có đồng ý rõ ràng từ hồ sơ Chrome (chỉ đọc)
  shadowbrowser probe servo|cef <url> --out <file.png> [--timeout <giây>]
                                          Chụp nhanh một trang qua nhân cụ thể để kiểm chứng
  shadowbrowser download <url> [--dir <thư mục>] [--connections <n>] [--max-connections <n>]
                               [--sha256 <hash>] [--sha512 <hash>] [--doh-cloudflare]
                                          Tải đa luồng segment + verify checksum (ISO/kernel an toàn)

Ghi chú:
  - import từ chối chạy nếu thiếu --consent hoặc không chọn loại dữ liệu nào.
  - Biến môi trường: SHADOW_HOME, SHADOW_ROOT, SHADOW_SERVO_BIN, SHADOW_CEF_HELPER,
    SHADOW_CEF_ROOT, SHADOW_TAB_SLEEP_SECS, SHADOW_MAX_AWAKE_BG, SHADOW_LOAD_TIMEOUT_SECS,
    SHADOW_DEFAULT_ENGINE, SHADOW_EXTENSION_DIRS, SHADOW_CEF_RENDERER_LIMIT.
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        return match ui::run(None) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("shadowbrowser: {e}");
                ExitCode::from(1)
            }
        };
    }
    if args[0] == "--private" || args[0] == "--incognito" {
        return run_private(args.get(1).cloned());
    }
    match args[0].as_str() {
        "-V" | "--version" | "version" => {
            println!("shadowbrowser {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        "-h" | "--help" | "help" => {
            println!("{USAGE}");
            ExitCode::SUCCESS
        }
        "doctor" => cmd_doctor(),
        "resolve" => cmd_resolve(&args[1..]),
        "import" => cmd_import(&args[1..]),
        "probe" => cmd_probe(&args[1..]),
        "download" => cmd_download(&args[1..]),
        other if other.starts_with('-') => {
            eprintln!("shadowbrowser: tùy chọn không hỗ trợ: {other}\n\n{USAGE}");
            ExitCode::from(2)
        }
        url => match ui::run(Some(url.to_string())) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("shadowbrowser: {e}");
                ExitCode::from(1)
            }
        },
    }
}

/// Private window: profile + cache in a throwaway directory under
/// XDG_RUNTIME_DIR (tmpfs, owner-only), deleted when the window
/// closes. Every engine derives its data dirs from SHADOW_HOME /
/// SHADOW_CACHE_DIR, so WebKit cookies, the CEF profile and Servo
/// site data are all born and die inside it; history/session are
/// additionally never written (App::private guards).
fn run_private(url: Option<String>) -> ExitCode {
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|d| d.is_dir())
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join(format!(
        "trivane-private-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    if let Err(e) = std::fs::create_dir_all(&dir) {
        eprintln!("shadowbrowser: không tạo được hồ sơ ẩn danh tạm: {e}");
        return ExitCode::from(1);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    std::env::set_var("TRIVANE_PRIVATE", "1");
    std::env::set_var("SHADOW_HOME", dir.join("profile"));
    std::env::set_var("SHADOW_CACHE_DIR", dir.join("cache"));
    std::env::remove_var("SHADOW_EXTENSION_DIRS");
    std::env::remove_var("SHADOW_EXTENSIONS_ENABLED");
    let result = ui::run(url);
    // Engines are stopped by ui::run's shutdown before it returns;
    // wipe the whole throwaway profile now. A crash leaves it in
    // tmpfs, which the session clears at logout.
    let _ = std::fs::remove_dir_all(&dir);
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("shadowbrowser: {e}");
            ExitCode::from(1)
        }
    }
}

// --------------------------------------------------------------------- doctor

fn cmd_doctor() -> ExitCode {
    let paths = ShadowPaths::discover();
    let engines = EnginePaths::discover();
    let checks = doctor::collect_checks(&paths, &engines);
    doctor::print_report(&checks);
    if checks.iter().all(|c| c.ok) {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

// -------------------------------------------------------------------- resolve

fn cmd_resolve(args: &[String]) -> ExitCode {
    let mut raw_url: Option<String> = None;
    let mut pref = std::env::var("SHADOW_DEFAULT_ENGINE")
        .ok()
        .and_then(|v| EnginePreference::parse(&v))
        .unwrap_or_default();
    let mut extensions = std::env::var("SHADOW_EXTENSION_DIRS")
        .map(|v| !v.trim().is_empty())
        .unwrap_or(false);
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--engine" | "--prefer" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    eprintln!("thiếu giá trị cho --engine");
                    return ExitCode::from(2);
                };
                match EnginePreference::parse(v) {
                    Some(p) => pref = p,
                    None => {
                        eprintln!("nhân không hợp lệ: {v} (auto|servo|webkit|chromium)");
                        return ExitCode::from(2);
                    }
                }
            }
            "--extensions" => extensions = true,
            "--no-extensions" => extensions = false,
            "-h" | "--help" => {
                println!("shadowbrowser resolve <url> [--engine auto|servo|webkit|chromium] [--extensions]");
                return ExitCode::SUCCESS;
            }
            other if other.starts_with("--") => {
                eprintln!("tùy chọn không hỗ trợ: {other}");
                return ExitCode::from(2);
            }
            other => {
                if raw_url.is_some() {
                    eprintln!("chỉ nhận một URL");
                    return ExitCode::from(2);
                }
                raw_url = Some(other.to_string());
            }
        }
        i += 1;
    }
    let Some(raw) = raw_url else {
        eprintln!("thiếu URL\n\nshadowbrowser resolve <url> [--engine …] [--extensions]");
        return ExitCode::from(2);
    };
    let url = shadow_core::url::normalize_user_input(&raw);
    let paths = ShadowPaths::discover();
    let host = shadow_core::url::host_of(&url);
    let health: Option<HostHealth> = if paths.db_path().exists() {
        host.as_deref().and_then(|h| {
            Storage::open(&paths.db_path())
                .ok()
                .and_then(|s| s.load_host_health(h).ok().flatten())
        })
    } else {
        None
    };
    let plan = plan_url(&url, pref, extensions, health.as_ref(), unix_now());
    println!("URL:        {url}");
    println!(
        "Host:       {}",
        host.as_deref().unwrap_or("(không có / nội bộ)")
    );
    println!("Lớp trang:  {}", plan.page_class.label());
    println!(
        "Chuỗi nhân: {}",
        plan.candidates
            .iter()
            .map(|e| format!("{} ({})", e.short_name(), e.as_str()))
            .collect::<Vec<_>>()
            .join(" → ")
    );
    println!("Lý do:      {}", plan.reason);
    println!(
        "Ưu tiên:    {} · extension: {}",
        pref.as_str(),
        if extensions { "bật" } else { "tắt" }
    );
    if let Some(h) = &health {
        let dis = EngineKind::ALL
            .iter()
            .filter(|e| h.is_disabled(**e, unix_now()))
            .map(|e| e.short_name())
            .collect::<Vec<_>>();
        println!(
            "Health:     ưu tiên học được: {} · tạm loại: {}",
            h.preferred.map(|e| e.short_name()).unwrap_or("chưa có"),
            if dis.is_empty() {
                "không".to_string()
            } else {
                dis.join(", ")
            }
        );
    }
    ExitCode::SUCCESS
}

// --------------------------------------------------------------------- import

fn cmd_import(args: &[String]) -> ExitCode {
    let Some(sub) = args.first() else {
        eprintln!("thiếu nguồn: hiện hỗ trợ `import chrome <profile>`");
        return ExitCode::from(2);
    };
    if sub != "chrome" {
        eprintln!("nguồn không hỗ trợ: {sub} (hiện chỉ có `chrome`)");
        return ExitCode::from(2);
    }
    let mut profile: Option<String> = None;
    let mut options = ImportOptions::default();
    let mut consent = false;
    let mut json = false;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--bookmarks" => options.bookmarks = true,
            "--history" => options.history = true,
            "--passwords" => options.passwords = true,
            "--consent" => consent = true,
            "--json" => json = true,
            "--profile" => {
                i += 1;
                match args.get(i) {
                    Some(p) => profile = Some(p.clone()),
                    None => {
                        eprintln!("thiếu giá trị cho --profile");
                        return ExitCode::from(2);
                    }
                }
            }
            "-h" | "--help" => {
                println!(
                    "shadowbrowser import chrome <profile> --bookmarks --history --passwords --consent [--json]\n\
                     Bắt buộc có --consent và ít nhất một loại dữ liệu. Chỉ đọc; dữ liệu Chrome không bị sửa."
                );
                return ExitCode::SUCCESS;
            }
            other if other.starts_with("--") => {
                eprintln!("tùy chọn không hỗ trợ: {other}");
                return ExitCode::from(2);
            }
            other => {
                if profile.is_some() {
                    eprintln!("chỉ nhận một đường dẫn hồ sơ");
                    return ExitCode::from(2);
                }
                profile = Some(other.to_string());
            }
        }
        i += 1;
    }

    if !consent {
        eprintln!(
            "Từ chối nhập: cần cờ --consent rõ ràng của bạn (chúng tôi không tự động đọc dữ liệu Chrome)."
        );
        return ExitCode::from(2);
    }
    if !options.any() {
        eprintln!(
            "Từ chối nhập: chưa chọn loại dữ liệu nào (--bookmarks, --history, --passwords)."
        );
        return ExitCode::from(2);
    }
    let profile_raw = profile.unwrap_or_else(|| Settings::default().chrome_profile);
    let profile_path = expand_tilde(&profile_raw);
    if !profile_path.is_dir() {
        eprintln!(
            "Không thấy thư mục hồ sơ Chrome: {}",
            profile_path.display()
        );
        return ExitCode::from(2);
    }
    let paths = ShadowPaths::discover();
    if let Err(e) = paths.ensure() {
        eprintln!("Không chuẩn bị được thư mục dữ liệu: {e}");
        return ExitCode::from(1);
    }
    let storage = match Storage::open(&paths.db_path()) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("Không mở được cơ sở dữ liệu Trivane: {e}");
            return ExitCode::from(1);
        }
    };
    let vault = match Vault::open_or_create(&paths.vault_key_path()) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("Không mở được vault: {e}");
            return ExitCode::from(1);
        }
    };
    match import_chrome(&profile_path, &options, &storage, &vault) {
        Ok(report) => {
            if json {
                match serde_json::to_string_pretty(&report) {
                    Ok(s) => println!("{s}"),
                    Err(e) => {
                        eprintln!("lỗi JSON: {e}");
                        return ExitCode::from(1);
                    }
                }
            } else {
                print_import_report(&report);
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("Nhập từ Chrome thất bại: {e}");
            ExitCode::from(1)
        }
    }
}

fn print_import_report(r: &ImportReport) {
    println!("Đã nhập từ Chrome (chỉ đọc):");
    println!(
        "  Dấu trang: {} nhập, {} bỏ qua",
        r.bookmarks_imported, r.bookmarks_skipped
    );
    println!(
        "  Lịch sử:   {} nhập, {} bỏ qua",
        r.history_imported, r.history_skipped
    );
    println!(
        "  Mật khẩu:  {} nhập, {} bỏ qua, {} không giải mã được",
        r.passwords_imported, r.passwords_skipped, r.passwords_failed
    );
    for w in &r.warnings {
        println!("  Cảnh báo: {w}");
    }
}

// ---------------------------------------------------------------------- probe

fn cmd_probe(args: &[String]) -> ExitCode {
    let Some(kind) = args.first().map(|s| s.to_ascii_lowercase()) else {
        eprintln!("thiếu nhân: `probe servo|cef <url> --out <file.png>`");
        return ExitCode::from(2);
    };
    if kind == "-h" || kind == "--help" {
        println!("shadowbrowser probe servo|cef <url> --out <file.png> [--timeout <giây>]");
        return ExitCode::SUCCESS;
    }
    let mut url: Option<String> = None;
    let mut out: Option<PathBuf> = None;
    let mut timeout_secs: u64 = 25;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--out" | "-o" => {
                i += 1;
                match args.get(i) {
                    Some(p) => out = Some(PathBuf::from(p)),
                    None => {
                        eprintln!("thiếu đường dẫn cho --out");
                        return ExitCode::from(2);
                    }
                }
            }
            "--timeout" => {
                i += 1;
                match args.get(i).and_then(|v| v.parse::<u64>().ok()) {
                    Some(v) if v > 0 => timeout_secs = v.clamp(3, 180),
                    _ => {
                        eprintln!("--timeout cần số giây dương");
                        return ExitCode::from(2);
                    }
                }
            }
            other if other.starts_with("--") => {
                eprintln!("tùy chọn không hỗ trợ: {other}");
                return ExitCode::from(2);
            }
            other => {
                if url.is_some() {
                    eprintln!("chỉ nhận một URL");
                    return ExitCode::from(2);
                }
                url = Some(other.to_string());
            }
        }
        i += 1;
    }
    let Some(raw) = url else {
        eprintln!("thiếu URL");
        return ExitCode::from(2);
    };
    let Some(out) = out else {
        eprintln!("thiếu --out <file.png>");
        return ExitCode::from(2);
    };
    let url = shadow_core::url::normalize_user_input(&raw);
    let result = match kind.as_str() {
        "servo" => probe_servo(&url, &out, timeout_secs),
        "cef" | "chromium" | "chrome" => probe_cef(&url, &out, timeout_secs),
        other => {
            eprintln!("nhân không hỗ trợ cho probe: {other} (servo|cef)");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(summary) => {
            println!("{summary}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("probe {kind} thất bại: {e}");
            ExitCode::from(1)
        }
    }
}

fn probe_servo(url: &str, out: &PathBuf, timeout_secs: u64) -> Result<String, String> {
    let engines = EnginePaths::discover();
    if !engines.servo_bin.is_file() {
        return Err(format!(
            "không thấy servoshell tại {}",
            engines.servo_bin.display()
        ));
    }
    let paths = ShadowPaths::discover();
    let log_dir = paths.logs_dir();
    let _ = std::fs::create_dir_all(&log_dir);
    let timeout = Duration::from_secs(timeout_secs);
    let session = ServoSession::launch(&engines.servo_bin, &log_dir, 1100, 720, timeout)
        .map_err(|e| e.to_string())?;
    let pid = session.pid();
    let nav = session.navigate(url, timeout).map_err(|e| e.to_string());
    if let Err(e) = nav {
        session.shutdown();
        return Err(e);
    }
    // Give the page its first paint before grabbing the screenshot.
    std::thread::sleep(Duration::from_millis(900));
    let title = session.title().unwrap_or_default();
    let final_url = session.current_url().unwrap_or_else(|_| url.to_string());
    let is_error_page = title == "Error loading page";
    let shot = session.screenshot_png();
    session.shutdown();
    if is_error_page {
        return Err(format!(
            "Servo báo trang lỗi (title '{title}') cho {final_url}"
        ));
    }
    let png = shot.map_err(|e| e.to_string())?;
    if let Some(parent) = out.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = std::fs::create_dir_all(parent);
        }
    }
    std::fs::write(out, &png).map_err(|e| format!("không ghi được {}: {e}", out.display()))?;
    Ok(format!(
        "probe servo OK: pid {pid} · title '{title}' · url {final_url} · {} byte PNG → {}",
        png.len(),
        out.display()
    ))
}

fn probe_cef(url: &str, out: &PathBuf, timeout_secs: u64) -> Result<String, String> {
    let engines = EnginePaths::discover();
    let paths = ShadowPaths::discover();
    // Same durable profile root the UI uses, so the probe shares
    // the real CEF cookies/localStorage instead of a cache-side jar.
    let _ = paths.ensure();
    let cache_dir = paths.cef_profile_root();
    let _ = std::fs::create_dir_all(&cache_dir);
    let config = CefConfig::from_engine_paths(&engines, &cache_dir, 2, Vec::new());
    let (tx, rx) = mpsc::channel::<CefEvent>();
    let mut engine = CefEngine::spawn(&config, move |ev| {
        let _ = tx.send(ev);
    })
    .map_err(|e| e.to_string())?;

    // 1. Wait for the helper's `ready` event.
    let ready_deadline = Instant::now() + Duration::from_secs(10);
    let mut ready = false;
    while Instant::now() < ready_deadline && !ready {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(CefEvent::Event(v)) => match v.get("event").and_then(|e| e.as_str()) {
                Some("ready") => ready = true,
                Some("fatal") => {
                    engine.shutdown();
                    return Err(format!("helper CEF fatal: {v}"));
                }
                _ => {}
            },
            Ok(CefEvent::Eof) => {
                engine.shutdown();
                return Err("helper CEF thoát trước khi ready".to_string());
            }
            Ok(_) => {}
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    if !ready {
        engine.shutdown();
        return Err("hết giờ chờ helper CEF ready".to_string());
    }

    let (w, h) = (1024u32, 720u32);
    engine
        .create_tab(1, url, w, h, true)
        .map_err(|e| e.to_string())?;

    let deadline = Instant::now() + Duration::from_secs(timeout_secs.clamp(3, 90));
    let mut last_frame: Option<(u32, u32, Vec<u8>)> = None;
    let mut load_state: Option<String> = None;
    let mut load_error: Option<String> = None;
    let mut loaded_at: Option<Instant> = None;
    let mut title = String::new();
    let mut final_url = url.to_string();
    let mut closed_reason: Option<String> = None;

    while Instant::now() < deadline {
        if let Some(t) = loaded_at {
            if t.elapsed() >= Duration::from_millis(900) && last_frame.is_some() {
                break;
            }
        }
        if let Some(t) = load_error.as_ref().and_then(|_| loaded_at) {
            if t.elapsed() >= Duration::from_millis(500) {
                break;
            }
        }
        match rx.recv_timeout(Duration::from_millis(120)) {
            Ok(CefEvent::Frame {
                width,
                height,
                dirty,
                bgra,
                ..
            }) => {
                // Accumulate dirty rects into a persistent BGRA
                // buffer, same as the UI viewport does.
                let buf = match &mut last_frame {
                    Some((w, h, buf)) if *w == width && *h == height => buf,
                    _ => {
                        last_frame = Some((
                            width,
                            height,
                            vec![0u8; width as usize * height as usize * 4],
                        ));
                        &mut last_frame.as_mut().expect("just set").2
                    }
                };
                shadowbrowser::ui::viewport::apply_dirty(buf, width, height, &dirty, &bgra);
            }
            Ok(CefEvent::Event(v)) => {
                let kind = v.get("event").and_then(|e| e.as_str()).unwrap_or("");
                match kind {
                    "load_start" | "url" => {
                        if let Some(u) = v.get("url").and_then(|u| u.as_str()) {
                            final_url = u.to_string();
                        }
                    }
                    "title" => {
                        if let Some(t) = v.get("title").and_then(|t| t.as_str()) {
                            title = t.to_string();
                        }
                    }
                    "load_end" => {
                        if let Some(u) = v.get("url").and_then(|u| u.as_str()) {
                            final_url = u.to_string();
                        }
                        let status = v.get("http_status").and_then(|s| s.as_i64()).unwrap_or(0);
                        load_state = Some(format!("load_end http_status={status}"));
                        loaded_at = Some(Instant::now());
                    }
                    "load_error" => {
                        let code = v.get("code").and_then(|c| c.as_i64()).unwrap_or(0);
                        let err = v.get("error").and_then(|e| e.as_str()).unwrap_or("");
                        let failed = v.get("url").and_then(|u| u.as_str()).unwrap_or("");
                        if code != -3 {
                            load_error =
                                Some(format!("load_error code={code} '{err}' url={failed}"));
                        }
                        if loaded_at.is_none() {
                            loaded_at = Some(Instant::now());
                        }
                    }
                    "fatal" => {
                        closed_reason = Some(format!("fatal: {v}"));
                        break;
                    }
                    _ => {}
                }
            }
            Ok(CefEvent::Eof) => {
                closed_reason = Some("helper CEF thoát".to_string());
                break;
            }
            Ok(CefEvent::ProtocolError(e)) => {
                closed_reason = Some(format!("lỗi giao thức: {e}"));
                break;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                closed_reason = Some("kênh CEF đóng".to_string());
                break;
            }
        }
    }
    engine.shutdown();

    if let Some(err) = load_error {
        return Err(format!("{err} (url {final_url})"));
    }
    if let Some(reason) = closed_reason {
        return Err(reason);
    }
    let Some((fw, fh, mut rgba)) = last_frame else {
        return Err(format!(
            "không nhận được frame CEF nào ({}; url {final_url})",
            load_state.unwrap_or_else(|| "chưa có load_end".to_string())
        ));
    };
    // Buffer is BGRA (cairo order); PNG wants RGBA. Swap in place —
    // probe-only path, never the UI hot path.
    for px in rgba.chunks_exact_mut(4) {
        px.swap(0, 2);
        px[3] = 255;
    }
    png_util::write_rgba_png(out, fw, fh, &rgba)?;
    Ok(format!(
        "probe cef OK: title '{title}' · url {final_url} · {fw}x{fh} BGRA→RGBA → {} ({} byte PNG)",
        out.display(),
        rgba.len()
    ))
}

// ------------------------------------------------------------------- download

fn cmd_download(args: &[String]) -> ExitCode {
    use shadow_core::download::{
        download_file, DownloadControl, DownloadFailure, DownloadOptions, DownloadRequest,
    };
    let mut url: Option<String> = None;
    let mut dir: Option<PathBuf> = None;
    let mut options = DownloadOptions::default();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--dir" => {
                i += 1;
                dir = args.get(i).map(PathBuf::from);
            }
            "--connections" => {
                i += 1;
                options.connections = args.get(i).and_then(|v| v.parse().ok()).unwrap_or(4);
            }
            "--max-connections" => {
                i += 1;
                options.max_connections = args.get(i).and_then(|v| v.parse().ok()).unwrap_or(8);
            }
            "--sha256" => {
                i += 1;
                options.expected_sha256 = args.get(i).cloned();
            }
            "--sha512" => {
                i += 1;
                options.expected_sha512 = args.get(i).cloned();
            }
            "--doh-cloudflare" => options.doh_cloudflare = true,
            other if !other.starts_with('-') && url.is_none() => url = Some(other.to_string()),
            other => {
                eprintln!("shadowbrowser download: tùy chọn không hỗ trợ: {other}");
                return ExitCode::from(2);
            }
        }
        i += 1;
    }
    let Some(url) = url else {
        eprintln!("shadowbrowser download: thiếu URL\n\n{USAGE}");
        return ExitCode::from(2);
    };
    let dest_dir = dir.unwrap_or_else(shadowbrowser::downloads_manager::download_dir);
    let started = Instant::now();
    let last_print = std::sync::Mutex::new(Instant::now() - Duration::from_secs(1));
    let request = DownloadRequest {
        url,
        dest_dir,
        filename: None,
        options,
    };
    match download_file(&request, &DownloadControl::new(), &|progress| {
        let mut last = last_print.lock().unwrap();
        if last.elapsed() < Duration::from_millis(500) {
            return;
        }
        *last = Instant::now();
        let pct = progress
            .percent()
            .map(|p| format!("{p}%"))
            .unwrap_or_else(|| "?%".to_string());
        let speed = progress
            .speed_bps
            .map(|s| format!("{:.1} MB/s", s / 1_000_000.0))
            .unwrap_or_default();
        eprintln!(
            "[{}] {} {}/{} byte · đoạn {}/{} · {}",
            progress.phase,
            pct,
            progress.received_bytes,
            progress.total_bytes.unwrap_or(0),
            progress.segments_done,
            progress.segments_total,
            speed
        );
    }) {
        Ok(outcome) => {
            println!("Hoàn tất: {}", outcome.path.display());
            println!(
                "Dung lượng: {} byte · {} đoạn · {} luồng{} · {:.1}s",
                outcome.bytes,
                outcome.segments,
                outcome.connections_used,
                if outcome.ranged {
                    " (Range song song)"
                } else {
                    " (1 luồng, server không hỗ trợ Range)"
                },
                started.elapsed().as_secs_f64()
            );
            if outcome.resumed_bytes > 0 {
                println!(
                    "Resume: dùng lại {} byte đã verify từ lần tải dở",
                    outcome.resumed_bytes
                );
            }
            if outcome.repaired_chunks > 0 {
                println!("Đã tải lại {} đoạn hỏng", outcome.repaired_chunks);
            }
            println!("SHA-256: {}", outcome.sha256);
            println!("SHA-512: {}", outcome.sha512);
            println!("Verify: {}", outcome.verify.label_vi());
            for warning in &outcome.warnings {
                println!("{warning}");
            }
            ExitCode::SUCCESS
        }
        Err(DownloadFailure::Error(msg)) => {
            eprintln!("Tải thất bại: {msg}");
            ExitCode::from(1)
        }
        Err(other) => {
            eprintln!("{other}");
            ExitCode::from(1)
        }
    }
}
