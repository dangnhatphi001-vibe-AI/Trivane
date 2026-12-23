//! Environment checks shared by `shadowbrowser doctor` and the Doctor dialog.
//!
//! The `GPU · …` checks are the `chrome://gpu`-style diagnostics: real
//! renderer/Mesa/Vulkan/VA-API facts probed from the *system* driver
//! stack (Trivane bundles no Mesa — see `collect_gpu_checks`),
//! plus the per-engine acceleration status driven by the
//! `gpu_acceleration_enabled` switch. [`gpu_report_html`] renders the
//! same checks as a standalone page for the future `shadow://gpu`
//! route; until that route exists the Doctor dialog shows them as a
//! section and `shadowbrowser doctor` prints them.

use std::path::Path;

use shadow_core::paths::{EnginePaths, ShadowPaths};

#[derive(Clone, Debug)]
pub struct Check {
    pub name: String,
    pub ok: bool,
    pub detail: String,
}

impl Check {
    fn new(name: &str, ok: bool, detail: impl Into<String>) -> Self {
        Self {
            name: name.to_string(),
            ok,
            detail: detail.into(),
        }
    }
}

fn executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

pub fn collect_checks(paths: &ShadowPaths, engines: &EnginePaths) -> Vec<Check> {
    let mut checks = Vec::new();

    checks.push(Check::new(
        "WebKitGTK",
        engines.webkit_available(),
        if engines.webkit_available() {
            "liên kết native trong binary (không cần tiến trình phụ)".to_string()
        } else {
            "chỉ hỗ trợ Linux/WebKitGTK trong bản dựng này".to_string()
        },
    ));

    let servo_ok = executable(&engines.servo_bin);
    checks.push(Check::new(
        "Servo (headless WebDriver)",
        servo_ok,
        if servo_ok {
            format!("{}", engines.servo_bin.display())
        } else {
            format!(
                "không thấy {} (chạy scripts/build.sh hoặc đặt SHADOW_SERVO_BIN)",
                engines.servo_bin.display()
            )
        },
    ));

    let helper_ok = executable(&engines.cef_helper);
    checks.push(Check::new(
        "CEF helper",
        helper_ok,
        if helper_ok {
            format!("{}", engines.cef_helper.display())
        } else {
            format!(
                "không thấy {} (chạy scripts/build.sh)",
                engines.cef_helper.display()
            )
        },
    ));

    match &engines.cef_root {
        Some(root) => {
            let lib = root.join("Release/libcef.so");
            let icu = root.join("Resources/icudtl.dat");
            let pak = root.join("Resources/resources.pak");
            let missing: Vec<String> = [
                ("Release/libcef.so", &lib),
                ("Resources/icudtl.dat", &icu),
                ("Resources/resources.pak", &pak),
            ]
            .iter()
            .filter(|(_, p)| !p.exists())
            .map(|(rel, _)| rel.to_string())
            .collect();
            checks.push(Check::new(
                "CEF runtime",
                missing.is_empty(),
                if missing.is_empty() {
                    format!("{}", root.display())
                } else {
                    format!("thiếu: {}", missing.join(", "))
                },
            ));
        }
        None => checks.push(Check::new(
            "CEF runtime",
            false,
            "không tìm thấy engines/chromium/cef_binary_*/Release/libcef.so",
        )),
    }

    checks.push(Check::new(
        "Chromium/CEF sẵn sàng",
        engines.cef_available(),
        if engines.cef_available() {
            "helper + runtime đầy đủ".to_string()
        } else {
            "cần build helper CEF và giải nén CEF runtime".to_string()
        },
    ));

    let display = std::env::var("WAYLAND_DISPLAY")
        .ok()
        .filter(|v| !v.is_empty())
        .map(|v| format!("WAYLAND_DISPLAY={v}"))
        .or_else(|| {
            std::env::var("DISPLAY")
                .ok()
                .filter(|v| !v.is_empty())
                .map(|v| format!("DISPLAY={v}"))
        });
    match display {
        Some(d) => checks.push(Check::new("Màn hình đồ hoạ", true, d)),
        None => checks.push(Check::new(
            "Màn hình đồ hoạ",
            false,
            "không có DISPLAY/WAYLAND_DISPLAY — GUI cần môi trường đồ hoạ (hoặc Xvfb)",
        )),
    }

    let data_ok = paths.root.exists() || std::fs::create_dir_all(&paths.root).is_ok();
    checks.push(Check::new(
        "Thư mục dữ liệu",
        data_ok,
        format!("{}", paths.root.display()),
    ));

    let key_path = paths.vault_key_path();
    if key_path.exists() {
        let key_ok = std::fs::metadata(&key_path)
            .map(|m| m.len() == 32)
            .unwrap_or(false);
        let mode_note = {
            use std::os::unix::fs::PermissionsExt;
            std::fs::metadata(&key_path)
                .map(|m| format!("mode {:o}", m.permissions().mode() & 0o777))
                .unwrap_or_else(|_| "không đọc được metadata".to_string())
        };
        checks.push(Check::new(
            "Khoá vault",
            key_ok,
            format!("{} ({mode_note})", key_path.display()),
        ));
    } else {
        checks.push(Check::new(
            "Khoá vault",
            true,
            "chưa tạo — sẽ sinh tự động (0600) khi lưu mật khẩu đầu tiên",
        ));
    }

    // Sandbox + extension truth (P0, measured 22/12/2026 — see
    // docs/CEF-WEBKIT-P0-2026-12-22.md). Both sandboxes are opt-in
    // until verified on the target Ubuntu; doctor must say so plainly
    // instead of implying the renderer is contained when it is not.
    let cef_sandbox = crate::engines::cef::cef_sandbox_enabled();
    checks.push(Check::new(
        "Sandbox · Chromium/CEF",
        cef_sandbox,
        if cef_sandbox {
            "BẬT mặc định (namespace sandbox; điều kiện userns đã kiểm chứng trên \
             PC PhiShadow) — helper báo trạng thái thật trong sự kiện ready; \
             Ubuntu stock cần AppArmor profile userns trong .deb, thiếu backend \
             CEF sẽ abort fail-closed chứ không chạy trần"
                .to_string()
        } else {
            "TẮT theo SHADOW_CEF_NO_SANDBOX: renderer chạy với quyền user đầy đủ".to_string()
        },
    ));
    let webkit_sandbox = crate::ui::app::webkit_engine::webkit_sandbox_enabled();
    checks.push(Check::new(
        "Sandbox · WebKitGTK",
        webkit_sandbox,
        if webkit_sandbox {
            "BẬT (SHADOW_WEBKIT_SANDBOX): bubblewrap, Downloads được bind ghi".to_string()
        } else {
            "TẮT (mặc định API 4.1): bật thử bằng SHADOW_WEBKIT_SANDBOX=1, \
             kiểm chứng tải file/WebRTC/GPU trên máy thật rồi mới đổi mặc định"
                .to_string()
        },
    ));
    checks.push(Check::new(
        "Extension · Chromium/CEF",
        true,
        "ĐÃ KIỂM CHỨNG chạy thật trong OSR Alloy (22/12/2026, \
         docs/CEF-EXTENSION-VERDICT-2026-12-22.md): MV3 unpacked qua \
         --load-extension chạy content script, service worker, \
         chrome.storage.local và declarativeNetRequest chặn thật. MV2 và \
         file .crx không nạp; chrome://extensions bị Alloy chặn; popup/action \
         UI không có bề mặt hiển thị — không hứa các phần đó",
    ));

    checks.extend(collect_network_checks());
    checks.extend(collect_gpu_checks());

    checks
}

// ------------------------------------------------------------ GPU report

/// Run a probe tool with a hard timeout; `None` when the tool is
/// absent, fails, or overruns. Doctor must never hang the UI on a
/// broken driver stack, so every external probe goes through here.
fn probe_output(program: &str, args: &[&str]) -> Option<String> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    use std::sync::mpsc;
    use std::time::Duration;

    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = String::new();
        let _ = stdout.read_to_string(&mut buf);
        let _ = tx.send(buf);
    });
    match rx.recv_timeout(Duration::from_secs(3)) {
        Ok(out) => {
            let _ = child.wait();
            if out.trim().is_empty() {
                None
            } else {
                Some(out)
            }
        }
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            None
        }
    }
}

/// `key: value` / `key = value` field from probe output (first match).
fn probe_field<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines().find_map(|line| {
        let line = line.trim();
        let rest = line.strip_prefix(key)?.trim_start();
        let rest = rest.strip_prefix(':').or_else(|| rest.strip_prefix('='))?;
        Some(rest.trim())
    })
}

/// Mesa version from a `libgallium-<version>…so` filename in the
/// system DRI directory — the no-display fallback when glxinfo /
/// vulkaninfo cannot run. This is also the proof the app links the
/// system Mesa: there is no bundled copy to find.
fn mesa_version_from_libgallium() -> Option<String> {
    for dir in [
        "/usr/lib/x86_64-linux-gnu",
        "/usr/lib64",
        "/usr/lib/aarch64-linux-gnu",
    ] {
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if let Some(rest) = name.strip_prefix("libgallium-") {
                    let version: String = rest
                        .chars()
                        .take_while(|c| c.is_ascii_digit() || *c == '.')
                        .collect();
                    if version.contains('.') {
                        return Some(version.trim_end_matches('.').to_string());
                    }
                }
            }
        }
    }
    None
}

/// DRM devices from sysfs: `card1: AMD (0x1002:0x6611), driver amdgpu`.
fn drm_devices() -> Vec<String> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir("/sys/class/drm") else {
        return out;
    };
    let mut cards: Vec<_> = entries
        .flatten()
        .filter(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name.starts_with("card") && name[4..].chars().all(|c| c.is_ascii_digit())
        })
        .collect();
    cards.sort_by_key(|e| e.file_name());
    for card in cards {
        let dev = card.path().join("device");
        let read = |f: &str| {
            std::fs::read_to_string(dev.join(f))
                .map(|s| s.trim().to_string())
                .unwrap_or_default()
        };
        let vendor = read("vendor");
        let vendor_name = match vendor.as_str() {
            "0x1002" => "AMD",
            "0x8086" => "Intel",
            "0x10de" => "NVIDIA",
            _ => "GPU",
        };
        let driver = std::fs::read_link(dev.join("driver"))
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_else(|| "?".to_string());
        out.push(format!(
            "{}: {vendor_name} ({vendor}:{}), driver {driver}",
            card.file_name().to_string_lossy(),
            read("device")
        ));
    }
    out
}

/// VA-API decode/encode elements from `gst-inspect-1.0 va` output
/// (`vah264dec: VA-API H.264 Decoder in AMD Radeon …`), the fallback
/// when `vainfo` is not installed. Returns e.g. `H.264, MPEG2`.
fn va_codecs_from_gst(text: &str) -> Vec<String> {
    let mut codecs = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if let Some((elem, _)) = line.split_once(':') {
            if let Some(rest) = elem.strip_prefix("va") {
                if let Some(codec) = rest.strip_suffix("dec") {
                    let label = match codec {
                        "h264" => "H.264",
                        "h265" | "hevc" => "HEVC",
                        "mpeg2" => "MPEG2",
                        "vp9" => "VP9",
                        "av1" => "AV1",
                        "jpeg" => "JPEG",
                        other => other,
                    };
                    if !codecs.iter().any(|c| c == label) {
                        codecs.push(label.to_string());
                    }
                }
            }
        }
    }
    codecs
}

/// VA-API profiles from `vainfo` output (`VAProfileH264Main :
/// VAEntrypointVLD`), decode entrypoints only.
fn va_profiles_from_vainfo(text: &str) -> Vec<String> {
    let mut profiles = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("VAProfile") {
            if line.contains("VAEntrypointVLD") {
                let name = rest.split(':').next().unwrap_or("").trim().to_string();
                if !name.is_empty() && !profiles.contains(&name) {
                    profiles.push(name);
                }
            }
        }
    }
    profiles
}

/// Full GPU diagnostics (the `shadow://gpu` content). Probed once per
/// process and cached — the Doctor dialog and CLI share the result.
/// Every line is a measured fact or explicitly "chưa kiểm chứng";
/// nothing here guesses a renderer string.
pub fn collect_gpu_checks() -> Vec<Check> {
    static CACHE: std::sync::OnceLock<Vec<Check>> = std::sync::OnceLock::new();
    CACHE.get_or_init(probe_gpu_checks).clone()
}

fn probe_gpu_checks() -> Vec<Check> {
    let mut checks = Vec::new();
    let gpu_on = crate::engines::gpu_acceleration_enabled();

    checks.push(Check::new(
        "GPU · Công tắc tăng tốc đồ hoạ",
        true,
        format!(
            "{} (khoá cài đặt `{}`, mặc định bật; ghi đè tạm bằng {}=0/1)",
            if gpu_on { "BẬT" } else { "TẮT — chạy phần mềm" },
            crate::engines::GPU_ACCELERATION_SETTING_KEY,
            crate::engines::ENV_GPU_ACCELERATION,
        ),
    ));

    let devices = drm_devices();
    checks.push(Check::new(
        "GPU · Thiết bị DRM",
        !devices.is_empty(),
        if devices.is_empty() {
            "không thấy /sys/class/drm/card* — không có GPU DRM".to_string()
        } else {
            devices.join("; ")
        },
    ));

    // OpenGL/EGL renderer + Mesa version from the system stack.
    let glx = probe_output("glxinfo", &["-B"]);
    let mesa_glx = glx
        .as_deref()
        .and_then(|t| probe_field(t, "Version"))
        .map(str::to_string);
    match glx.as_deref() {
        Some(text) => {
            let device = probe_field(text, "Device").unwrap_or("?");
            let accelerated = probe_field(text, "Accelerated").unwrap_or("?");
            let vram = probe_field(text, "Video memory").unwrap_or("?");
            let core = probe_field(text, "Max core profile version").unwrap_or("?");
            checks.push(Check::new(
                "GPU · OpenGL renderer (glxinfo)",
                accelerated == "yes",
                format!(
                    "{device}; OpenGL core {core}; VRAM {vram}; accelerated={accelerated}"
                ),
            ));
        }
        None => checks.push(Check::new(
            "GPU · OpenGL renderer (glxinfo)",
            false,
            "không chạy được glxinfo (thiếu mesa-utils hoặc không có màn hình)",
        )),
    }
    if let Some(egl) = probe_output("eglinfo", &[]) {
        if let (Some(renderer), Some(version)) = (
            probe_field(&egl, "OpenGL ES profile renderer"),
            probe_field(&egl, "OpenGL ES profile version"),
        ) {
            checks.push(Check::new(
                "GPU · EGL / OpenGL ES (eglinfo)",
                true,
                format!("{renderer}; {version}"),
            ));
        }
    }

    // Vulkan devices (RADV/ANV/llvmpipe…).
    let mut mesa_vk = None;
    match probe_output("vulkaninfo", &["--summary"]) {
        Some(text) => {
            let mut devices = Vec::new();
            let mut current: Vec<(&str, &str)> = Vec::new();
            let flush = |current: &Vec<(&str, &str)>, devices: &mut Vec<String>| {
                let get = |k: &str| {
                    current
                        .iter()
                        .find(|(name, _)| *name == k)
                        .map(|(_, v)| *v)
                };
                if let Some(name) = get("deviceName") {
                    devices.push(format!(
                        "{name} (Vulkan {}, {})",
                        get("apiVersion").unwrap_or("?"),
                        get("driverInfo").unwrap_or("?")
                    ));
                }
            };
            for line in text.lines() {
                let line = line.trim();
                for key in ["apiVersion", "deviceName", "driverInfo"] {
                    if let Some(v) = probe_field(line, key) {
                        if key == "apiVersion" && !current.is_empty() {
                            flush(&current, &mut devices);
                            current.clear();
                        }
                        if key == "driverInfo" && mesa_vk.is_none() {
                            // "Mesa 26.3.2 - kisak-mesa PPA"
                            mesa_vk = v
                                .strip_prefix("Mesa ")
                                .map(|r| r.split_whitespace().next().unwrap_or("").to_string())
                                .filter(|s| !s.is_empty());
                        }
                        current.push((key, v));
                    }
                }
            }
            flush(&current, &mut devices);
            let hw = devices.iter().any(|d| !d.contains("llvmpipe"));
            checks.push(Check::new(
                "GPU · Vulkan (vulkaninfo)",
                hw,
                if devices.is_empty() {
                    "không có thiết bị Vulkan".to_string()
                } else {
                    devices.join("; ")
                },
            ));
        }
        None => checks.push(Check::new(
            "GPU · Vulkan (vulkaninfo)",
            false,
            "không chạy được vulkaninfo (thiếu vulkan-tools hoặc không có ICD)",
        )),
    }

    let mesa = mesa_glx.or(mesa_vk).or_else(mesa_version_from_libgallium);
    checks.push(Check::new(
        "GPU · Mesa hệ thống",
        mesa.is_some(),
        match &mesa {
            Some(v) => format!(
                "Mesa {v} của hệ thống (Trivane không đóng gói Mesa riêng — \
                 dùng driver hệ thống để khớp kernel/DRM và không phình .deb)"
            ),
            None => "không đọc được phiên bản Mesa từ glxinfo/vulkaninfo/libgallium".to_string(),
        },
    ));

    // VA-API hardware video decode.
    let va_detail = if let Some(vainfo) = probe_output("vainfo", &[]) {
        let profiles = va_profiles_from_vainfo(&vainfo);
        if profiles.is_empty() {
            None
        } else {
            Some(format!("giải mã phần cứng: {}", profiles.join(", ")))
        }
    } else if let Some(gst) = probe_output("gst-inspect-1.0", &["va"]) {
        let codecs = va_codecs_from_gst(&gst);
        if codecs.is_empty() {
            None
        } else {
            Some(format!(
                "giải mã phần cứng (qua GStreamer va): {}",
                codecs.join(", ")
            ))
        }
    } else {
        None
    };
    checks.push(Check::new(
        "GPU · VA-API giải mã video",
        va_detail.is_some(),
        va_detail.unwrap_or_else(|| {
            "không thấy vainfo/GStreamer va — video giải mã bằng CPU".to_string()
        }),
    ));

    // Per-engine status. Wording stays honest: "bật" means the flags
    // are applied at engine start; the renderer strings above are the
    // system stack those flags run on.
    checks.push(Check::new(
        "GPU · Nhân Chromium/CEF",
        true,
        if gpu_on {
            format!(
                "BẬT khi helper khởi động: GPU process ANGLE GL-EGL + raster GPU + \
                 VA-API ({}); khung OSR vẫn trả về CPU buffer",
                crate::engines::cef_gpu_switches(true).join(" ")
            )
        } else {
            format!(
                "TẮT: phần mềm OSR ({}) — WebGL không khả dụng",
                crate::engines::cef_gpu_switches(false).join(" ")
            )
        },
    ));
    let dmabuf_disabled = std::env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER")
        .is_some_and(|v| !v.is_empty() && v != "0");
    checks.push(Check::new(
        "GPU · Nhân WebKitGTK",
        true,
        if gpu_on {
            format!(
                "BẬT: HardwareAccelerationPolicy::Always + WebGL; DMA-BUF renderer {}",
                if dmabuf_disabled {
                    "bị tắt bởi WEBKIT_DISABLE_DMABUF_RENDERER"
                } else {
                    "theo mặc định WebKitGTK (Wayland)"
                }
            )
        } else {
            "TẮT: HardwareAccelerationPolicy::Never + WebGL tắt (áp dụng cho tab WebKit mở sau)"
                .to_string()
        },
    ));
    checks.push(Check::new(
        "GPU · Nhân Servo",
        true,
        "WebGL chạy trên GPU hệ thống (đo 22/12/2026 trên R7 430: renderer radeonsi thật); \
         WebGPU tắt mặc định (navigator.gpu vắng); công tắc trên chưa nối vào Servo — \
         tắt công tắc không tắt GPU của Servo"
            .to_string(),
    ));

    checks
}

/// Standalone HTML rendering of the GPU checks — the page body for a
/// future `shadow://gpu` route (route wiring lives in the tab/internal
/// page code, outside this module). Escapes all probe text.
pub fn gpu_report_html(checks: &[Check]) -> String {
    fn esc(s: &str) -> String {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
    }
    let mut html = String::from(
        "<!doctype html><meta charset=\"utf-8\"><title>shadow://gpu</title>\
         <h1>shadow://gpu — Chẩn đoán GPU Trivane</h1><table>",
    );
    for check in checks.iter().filter(|c| c.name.starts_with("GPU ·")) {
        html.push_str(&format!(
            "<tr><th>{}</th><td>{}</td><td>{}</td></tr>",
            esc(&check.name),
            if check.ok { "OK" } else { "THIẾU" },
            esc(&check.detail)
        ));
    }
    html.push_str("</table>");
    html
}

pub fn print_report(checks: &[Check]) {
    for c in checks {
        let mark = if c.ok { "OK  " } else { "THIẾU" };
        println!("[{mark}] {}: {}", c.name, c.detail);
    }
    let failed = checks.iter().filter(|c| !c.ok).count();
    println!();
    if failed == 0 {
        println!("Tất cả {} kiểm tra đều đạt.", checks.len());
    } else {
        println!(
            "{failed}/{} kiểm tra chưa đạt — xem chi tiết ở trên.",
            checks.len()
        );
    }
}

#[cfg(test)]
mod gpu_tests {
    use super::*;

    // Captured from PhiShadow's PC (R7 430 / Mesa 26.3.2 Kisak).
    const GLX: &str = "name of display: :0\ndirect rendering: Yes\n\
        Extended renderer info (GLX_MESA_query_renderer):\n    \
        Vendor: AMD (0x1002)\n    \
        Device: AMD Radeon R7 200 Series (radeonsi, oland, ACO, DRM 3.64, 7.3.10-x64v3-xanmod2) (0x6611)\n    \
        Version: 26.3.2\n    Accelerated: yes\n    Video memory: 2048MB\n    \
        Max core profile version: 4.6\n";

    #[test]
    fn parses_glxinfo_fields() {
        assert_eq!(probe_field(GLX, "Version"), Some("26.3.2"));
        assert_eq!(probe_field(GLX, "Accelerated"), Some("yes"));
        assert_eq!(probe_field(GLX, "Video memory"), Some("2048MB"));
        assert!(probe_field(GLX, "Device").unwrap().contains("radeonsi, oland"));
        assert_eq!(probe_field(GLX, "Nope"), None);
    }

    #[test]
    fn parses_va_codecs_from_gst_and_vainfo() {
        let gst = "  vah264dec: VA-API H.264 Decoder in AMD Radeon R7 200 Series\n  \
                   vampeg2dec: VA-API Mpeg2 Decoder in AMD Radeon R7 200 Series\n  \
                   vapostproc: VA-API Video Postprocessor\n";
        assert_eq!(va_codecs_from_gst(gst), vec!["H.264", "MPEG2"]);
        let vainfo = "VAProfileH264Main               : VAEntrypointVLD\n\
                      VAProfileH264Main               : VAEntrypointEncSlice\n\
                      VAProfileVP9Profile0            : VAEntrypointVLD\n";
        assert_eq!(
            va_profiles_from_vainfo(vainfo),
            vec!["H264Main", "VP9Profile0"]
        );
    }

    #[test]
    fn gpu_html_escapes_and_filters() {
        let checks = vec![
            Check::new("GPU · X", true, "<script>alert(1)</script>"),
            Check::new("WebKitGTK", true, "not gpu"),
        ];
        let html = gpu_report_html(&checks);
        assert!(html.contains("&lt;script&gt;"));
        assert!(!html.contains("not gpu"));
        assert!(html.contains("shadow://gpu"));
    }
}

/// Network report: TCP congestion control is the kernel's (BBR/BBRv3
/// cannot be bundled by a browser); QUIC in CEF uses Chromium's
/// BBR-based QUIC congestion control. Report the truth, never
/// silently change sysctl/kernel settings.
pub fn collect_network_checks() -> Vec<Check> {
    #[cfg(windows)]
    {
        // Windows 11 22H2+ ships BBR/BBR2 in the kernel TCP stack
        // (CongestionProvider), default is CUBIC. Reading it needs
        // Get-NetTCPSetting; changing it needs admin netsh and has
        // known loopback bugs on some 23H2/24H2 builds — report and
        // guide only, never touch registry/netsh ourselves. The
        // download manager is portable and benefits automatically
        // from whichever congestion provider Windows is using;
        // CEF QUIC/HTTP3 carries its own BBR in the QUIC stack.
        return vec![Check::new(
            "Mạng · TCP congestion control (Windows)",
            true,
            "Windows 11 22H2+ có sẵn BBR/BBR2 trong kernel (mặc định CUBIC). \
             Kiểm tra: PowerShell `Get-NetTCPSetting | Select SettingName, CongestionProvider`. \
             Bật BBR2 (cần admin, cân nhắc bug loopback ở một số bản 23H2/24H2): \
             `netsh int tcp set supplemental template=Internet congestionprovider=BBR2` \
             (+ InternetCustom/Datacenter/DatacenterCustom/Compat); khôi phục bằng \
             `congestionprovider=CUBIC`. Trivane không tự sửa registry/netsh; \
             download manager đa luồng + QUIC/HTTP3 (BBR trong QUIC stack) hưởng lợi \
             tự động từ congestion provider hiện tại."
                .to_string(),
        )];
    }
    #[cfg(not(windows))]
    {
        let read = |path: &str| {
            std::fs::read_to_string(path)
                .map(|v| v.trim().to_string())
                .unwrap_or_else(|_| "?".to_string())
        };
        let cc = read("/proc/sys/net/ipv4/tcp_congestion_control");
        let avail = read("/proc/sys/net/ipv4/tcp_available_congestion_control");
        let qdisc = read("/proc/sys/net/core/default_qdisc");
        vec![
            Check::new(
                "Mạng · TCP congestion control (kernel)",
                cc.contains("bbr"),
                format!(
                    "hiện tại: {cc} · kernel có: {avail} · qdisc: {qdisc}. \
                     BBR/BBRv3 là thuật toán ở kernel/QUIC stack, trình duyệt không \
                     đóng gói kernel module cho mọi máy được; WebKit/Servo dùng TCP \
                     hệ thống này, Chromium/CEF bật QUIC/HTTP3 (congestion control \
                     BBR trong QUIC stack). Muốn BBR hệ thống: sysctl \
                     net.ipv4.tcp_congestion_control=bbr + qdisc fq (cần quyền admin, \
                     Trivane không tự sửa kernel)"
                ),
            ),
            Check::new(
                "Tải xuống · đa luồng + verify checksum",
                true,
                "Mặc định 4 luồng segment song song, tự thích ứng 1-8 theo tốc độ/lỗi/429; \
                 tối đa 3 file đồng thời, 2 file/host. File ghi .part, verify SHA-256/512 \
                 (checksum chính thức cạnh file nếu có) rồi mới đổi tên thành file hoàn chỉnh. \
                 Trang qua Cloudflare hưởng HTTP/3/QUIC/Brotli/cache CDN của nhân Chromium/WebKit; \
                 download manager dùng HTTP/1.1 nhiều kết nối song song (kiểu IDM). \
                 DNS-over-HTTPS Cloudflare 1.1.1.1 là tùy chọn tắt mặc định trong cài đặt."
                    .to_string(),
            ),
        ]
    }
}
