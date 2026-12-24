//! Engine selection rules: keep a fallback chain and let learned host health
//! reorder or skip engines — within the Auto policy below.
//!
//! Servo is only Auto-first for *truly* light pages (example.*, plain-text
//! files, text-only editions). On weak hardware (e.g. i3-4350 / R7 430) Servo
//! lags badly on real-world JS/layout — Wikipedia, docs.rs and Hacker News
//! included — so Auto puts WebKitGTK first everywhere else and keeps Servo as
//! the last fallback (or out of the chain entirely for heavy apps). Learned
//! health may not promote Servo past that policy; forcing Servo manually in
//! the engine picker always still works.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::health::HostHealth;
use crate::url::{host_of, is_internal_url, is_loopback_host, is_web_url};

/// Concrete engines shipped in this build. Gecko is intentionally absent from
/// runtime selection until an embeddable Gecko is integrated.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EngineKind {
    Servo,
    WebKit,
    Chromium,
}

impl EngineKind {
    pub const ALL: [EngineKind; 3] = [EngineKind::Servo, EngineKind::WebKit, EngineKind::Chromium];

    pub fn as_str(self) -> &'static str {
        match self {
            EngineKind::Servo => "servo",
            EngineKind::WebKit => "webkit",
            EngineKind::Chromium => "chromium",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "servo" => Some(EngineKind::Servo),
            "webkit" | "webkitgtk" | "webkit2gtk" => Some(EngineKind::WebKit),
            "chromium" | "cef" | "chrome" => Some(EngineKind::Chromium),
            _ => None,
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            EngineKind::Servo => "Servo",
            EngineKind::WebKit => "WebKitGTK",
            EngineKind::Chromium => "Chromium (CEF)",
        }
    }

    pub fn short_name(self) -> &'static str {
        match self {
            EngineKind::Servo => "Servo",
            EngineKind::WebKit => "WebKitGTK",
            EngineKind::Chromium => "Chromium",
        }
    }

    pub fn tagline(self) -> &'static str {
        match self {
            EngineKind::Servo => "Chỉ trang thật nhẹ · dễ lag với JS/layout nặng",
            EngineKind::WebKit => "Cân bằng · hệ thống Linux",
            EngineKind::Chromium => "Tương thích cao · YouTube, extension",
        }
    }

    /// Relative memory weight used to keep the lightest engine first.
    pub fn weight(self) -> u8 {
        match self {
            EngineKind::Servo => 1,
            EngineKind::WebKit => 2,
            EngineKind::Chromium => 3,
        }
    }

    pub fn index(self) -> usize {
        match self {
            EngineKind::Servo => 0,
            EngineKind::WebKit => 1,
            EngineKind::Chromium => 2,
        }
    }
}

impl fmt::Display for EngineKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.short_name())
    }
}

/// What the user asked for in the engine picker.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum EnginePreference {
    #[default]
    Auto,
    Servo,
    WebKit,
    Chromium,
}

impl EnginePreference {
    pub fn as_str(self) -> &'static str {
        match self {
            EnginePreference::Auto => "auto",
            EnginePreference::Servo => "servo",
            EnginePreference::WebKit => "webkit",
            EnginePreference::Chromium => "chromium",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "auto" | "" => Some(EnginePreference::Auto),
            "servo" => Some(EnginePreference::Servo),
            "webkit" | "webkitgtk" => Some(EnginePreference::WebKit),
            "chromium" | "cef" | "chrome" => Some(EnginePreference::Chromium),
            _ => None,
        }
    }

    pub fn engine(self) -> Option<EngineKind> {
        match self {
            EnginePreference::Auto => None,
            EnginePreference::Servo => Some(EngineKind::Servo),
            EnginePreference::WebKit => Some(EngineKind::WebKit),
            EnginePreference::Chromium => Some(EngineKind::Chromium),
        }
    }

    pub fn from_engine(engine: Option<EngineKind>) -> Self {
        match engine {
            None => EnginePreference::Auto,
            Some(EngineKind::Servo) => EnginePreference::Servo,
            Some(EngineKind::WebKit) => EnginePreference::WebKit,
            Some(EngineKind::Chromium) => EnginePreference::Chromium,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PageClass {
    Internal,
    Light,
    Heavy,
    /// Legacy (pre-0.4.22): enabling extensions used to force Chromium
    /// for every page. The router no longer produces this class — pages
    /// route by weight and extensions only run on Chromium pages — but
    /// the variant stays so stored plans still deserialize.
    Extension,
    /// Unknown/normal site: WebKit first.
    Standard,
    /// Login / auth / banking: Servo cookie handling is not trusted
    /// (Google CookieMismatch, lost HttpOnly session on process death),
    /// so Auto never puts Servo in the chain.
    Auth,
}

impl PageClass {
    pub fn label(self) -> &'static str {
        match self {
            PageClass::Internal => "trang nội bộ",
            PageClass::Light => "trang nhẹ",
            PageClass::Heavy => "trang nặng / cần tương thích cao",
            PageClass::Extension => "cần extension Chrome",
            PageClass::Standard => "trang thường",
            PageClass::Auth => "trang đăng nhập/xác thực nhạy cảm",
        }
    }
}

#[derive(Clone, Debug)]
pub struct RouteRequest<'a> {
    pub url: &'a str,
    pub preference: EnginePreference,
    pub extensions_enabled: bool,
    pub health: Option<&'a HostHealth>,
    pub now: i64,
}

impl<'a> RouteRequest<'a> {
    pub fn auto(url: &'a str) -> Self {
        Self {
            url,
            preference: EnginePreference::Auto,
            extensions_enabled: false,
            health: None,
            now: 0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoutePlan {
    pub url: String,
    pub host: Option<String>,
    pub page_class: PageClass,
    pub candidates: Vec<EngineKind>,
    pub reason: String,
    pub explicit: bool,
    /// True when the user explicitly forced Servo onto a sensitive
    /// auth page: UI must warn cookie/login may break.
    pub servo_auth_warning: bool,
}

impl RoutePlan {
    pub fn first(&self) -> Option<EngineKind> {
        self.candidates.first().copied()
    }

    /// Human-readable fallback chain for the status bar / CLI.
    pub fn chain_label(&self) -> String {
        self.candidates
            .iter()
            .map(|e| e.short_name())
            .collect::<Vec<_>>()
            .join(" → ")
    }
}

#[derive(Clone, Debug, Default)]
pub struct Router;

const HEAVY_HOSTS: &[&str] = &[
    "youtube.com",
    "youtu.be",
    "googlevideo.com",
    "ytimg.com",
    "netflix.com",
    "spotify.com",
    "disneyplus.com",
    "hulu.com",
    "twitch.tv",
    "web.whatsapp.com",
    "whatsapp.com",
    "discord.com",
    "figma.com",
    "notion.so",
    "docs.google.com",
    "drive.google.com",
    "meet.google.com",
    "mail.google.com",
    "accounts.google.com",
    "myaccount.google.com",
    "facebook.com",
    "instagram.com",
    "x.com",
    "twitter.com",
    "linkedin.com",
    "tiktok.com",
    "teams.microsoft.com",
    "zoom.us",
    "canva.com",
    "chromewebstore.google.com",
    "chrome.google.com",
    // JS-heavy web apps where Servo is not a realistic Auto candidate and
    // Chromium compatibility matters most. Deliberately not exhaustive:
    // ordinary JS sites (Stack Overflow, Amazon, eBay, …) stay Standard,
    // where WebKitGTK already goes first and Servo is only the last
    // fallback — pushing them here would just pay Chromium's RAM cost on a
    // weak machine for no Servo-avoidance gain.
    "github.com",
    "gitlab.com",
    "shopee.vn",
    "shopee.com",
    "lazada.vn",
    "lazada.com",
    "chatgpt.com",
    "openai.com",
    "claude.ai",
    "gemini.google.com",
    "reddit.com",
];

/// Hosts that are *truly* light: near-static, text-first pages Servo can
/// actually handle without lagging. This is the only host list Auto may put
/// Servo first for (plus plain-text file extensions below).
const LIGHT_HOSTS: &[&str] = &[
    "example.com",
    "example.org",
    "example.net",
    "lite.cnn.com",
    "text.npr.org",
    "httpbin.org",
    "neverssl.com",
    "info.cern.ch",
    "motherfuckingwebsite.com",
];

/// Hosts that *look* like light reading but ship enough JS/layout that Servo
/// lags on weak hardware. Auto treats them as Standard (WebKitGTK first,
/// Servo last fallback only); they are listed explicitly so the reason can
/// say so instead of pretending they are light.
const WEBKIT_FIRST_HOSTS: &[&str] = &[
    "wikipedia.org",
    "wiktionary.org",
    "wikisource.org",
    "wikibooks.org",
    "docs.rs",
    "doc.rust-lang.org",
    "rust-lang.org",
    "news.ycombinator.com",
];

const LIGHT_EXTENSIONS: &[&str] = &["txt", "md", "json", "xml", "csv", "rst"];

fn host_matches(host: &str, domain: &str) -> bool {
    host == domain
        || host
            .strip_suffix(domain)
            .is_some_and(|prefix| prefix.ends_with('.'))
}

pub fn is_heavy_host(host: &str) -> bool {
    HEAVY_HOSTS.iter().any(|d| host_matches(host, d))
}

/// Hosts whose whole job is authentication / banking. Servo's cookie
/// jar is in-process and dies with the servoshell process, and Google
/// answers its login flow with CookieMismatch — so Auto must never
/// route these to Servo, not even as last fallback.
const AUTH_HOSTS: &[&str] = &[
    "accounts.google.com",
    "myaccount.google.com",
    "login.microsoftonline.com",
    "login.live.com",
    "appleid.apple.com",
    "auth0.com",
    "okta.com",
    "onelogin.com",
    "login.yahoo.com",
    "id.atlassian.com",
    "github.com/login",
    // Vietnamese banks / wallets (login surfaces).
    "vietcombank.com.vn",
    "techcombank.com.vn",
    "mbbank.com.vn",
    "bidv.com.vn",
    "agribank.com.vn",
    "acb.com.vn",
    "vpbank.com.vn",
    "tpb.vn",
    "sacombank.com.vn",
    "vietinbank.vn",
    "hdbank.com.vn",
    "vib.com.vn",
    "shb.com.vn",
    "msb.com.vn",
    "ocb.com.vn",
    "momo.vn",
    "zalopay.vn",
    "vnpay.vn",
];

const AUTH_HOST_LABELS: &[&str] = &[
    "login", "auth", "oauth", "oauth2", "sso", "signin", "sign-in", "accounts",
    "idp", "securelogin", "dangnhap", "dang-nhap",
];

const AUTH_PATH_SEGMENTS: &[&str] = &[
    "login", "signin", "sign-in", "oauth", "oauth2", "sso", "saml", "openid",
    "dang-nhap", "dangnhap",
];

/// Sensitive login/auth/banking URL? Host list, auth-looking host
/// label (login.*, auth.*, sso.*…), bank-looking host, or an
/// auth path segment (/login, /oauth2, /sso…). Deliberately errs
/// toward Chromium/WebKit: a false positive only costs Servo.
pub fn is_sensitive_auth_url(url: &str) -> bool {
    let Some(host) = host_of(url) else { return false };
    let host = host.to_ascii_lowercase();
    if AUTH_HOSTS.iter().any(|d| !d.contains('/') && host_matches(&host, d)) {
        return true;
    }
    if host.split('.').any(|label| {
        AUTH_HOST_LABELS.contains(&label) || label.contains("bank") || label.contains("nganhang")
    }) {
        return true;
    }
    let path = url
        .split(['?', '#'])
        .next()
        .unwrap_or(url)
        .splitn(4, '/')
        .nth(3)
        .unwrap_or("");
    // Auth path only near the root (/login, /oauth2/…, /account/login):
    // a deep segment like /wiki/Login is an article title, not a login.
    let segs: Vec<String> = path
        .split('/')
        .filter(|seg| !seg.is_empty())
        .map(|seg| seg.to_ascii_lowercase())
        .collect();
    let is_auth_seg = |seg: &str| {
        AUTH_PATH_SEGMENTS.contains(&seg)
            || seg == "auth"
            || seg.starts_with("login.")
            || seg.starts_with("signin.")
    };
    match segs.first() {
        Some(first) if is_auth_seg(first) => true,
        Some(first)
            if matches!(first.as_str(), "account" | "accounts" | "auth" | "user" | "users") =>
        {
            segs.get(1).is_some_and(|second| is_auth_seg(second))
        }
        _ => false,
    }
}

/// Google-family hosts (google.*, youtube.*, accounts.*): snapshot
/// cookie/storage restore must never touch these — see tab.rs.
pub fn is_google_family_url(url: &str) -> bool {
    let Some(host) = host_of(url) else { return false };
    let host = host.to_ascii_lowercase();
    host == "google.com"
        || host.ends_with(".google.com")
        || host.contains(".google.")
        || host.starts_with("google.")
        || host == "youtube.com"
        || host.ends_with(".youtube.com")
        || host == "youtu.be"
        || host.ends_with(".googleusercontent.com")
        || host.ends_with(".gstatic.com")
}

/// Truly-light hosts only. Loopback is intentionally *not* light by itself:
/// a localhost dev server is usually a JS-heavy web app, so it routes as
/// Standard unless the URL is a plain-text file (see LIGHT_EXTENSIONS).
pub fn is_known_light_host(host: &str) -> bool {
    LIGHT_HOSTS.iter().any(|d| host_matches(host, d))
}

fn is_webkit_first_host(host: &str) -> bool {
    WEBKIT_FIRST_HOSTS.iter().any(|d| host_matches(host, d))
}

fn url_path_has_light_extension(url: &str) -> bool {
    let path = url
        .split(['?', '#'])
        .next()
        .unwrap_or(url)
        .rsplit('/')
        .next()
        .unwrap_or("");
    match path.rsplit_once('.') {
        Some((_, ext)) => LIGHT_EXTENSIONS.iter().any(|e| ext.eq_ignore_ascii_case(e)),
        None => false,
    }
}

impl Router {
    /// Build a deterministic candidate chain. Never returns an empty chain for
    /// web pages.
    pub fn plan(&self, request: &RouteRequest<'_>) -> RoutePlan {
        let url = request.url.trim().to_string();
        let host = host_of(&url);

        if is_internal_url(&url) {
            return RoutePlan {
                url,
                host: None,
                page_class: PageClass::Internal,
                candidates: Vec::new(),
                reason: "trang nội bộ của Trivane".to_string(),
                explicit: false,
                servo_auth_warning: false,
            };
        }

        if !is_web_url(&url) {
            return RoutePlan {
                url: url.clone(),
                host,
                page_class: PageClass::Heavy,
                candidates: vec![EngineKind::Chromium, EngineKind::WebKit],
                reason: "lược đồ không phải HTTP(S): dùng nhân tương thích cao".to_string(),
                explicit: false,
                servo_auth_warning: false,
            };
        }

        let host_ref = host.as_deref().unwrap_or("");
        // `servo_auto_first` is the Auto policy gate: only truly light pages
        // may start on Servo. Health promotion below must respect it, so a
        // past Servo success can never drag Servo back to the front of a
        // JS/layout-heavy page. An explicit user pick bypasses this entirely.
        let sensitive_auth = is_sensitive_auth_url(&url);
        let (page_class, mut base, base_reason, servo_auto_first) = if sensitive_auth {
            (
                PageClass::Auth,
                vec![EngineKind::Chromium, EngineKind::WebKit],
                format!(
                    "{host_ref} là trang đăng nhập/xác thực nhạy cảm: cookie Servo                          không bền (Google CookieMismatch, mất phiên HttpOnly khi                          process chết) nên Auto tuyệt đối không dùng Servo, ưu tiên                          Chromium/WebKit giữ phiên; ép Servo thủ công vẫn được nhưng                          có thể lỗi cookie/đăng nhập"
                ),
                false,
            )
        } else if is_heavy_host(host_ref) {
            (
                PageClass::Heavy,
                vec![EngineKind::Chromium, EngineKind::WebKit],
                format!(
                    "{host_ref} là ứng dụng web nặng/cần tương thích cao nên Auto \
                         không đưa Servo vào chuỗi (Servo lag trên máy yếu); \
                         ép Servo thủ công vẫn được"
                ),
                false,
            )
        } else if is_known_light_host(host_ref) || url_path_has_light_extension(&url) {
            (
                PageClass::Light,
                vec![EngineKind::Servo, EngineKind::WebKit, EngineKind::Chromium],
                format!("{host_ref} thật nhẹ (chủ yếu chữ/tệp tĩnh) nên Auto thử Servo trước"),
                true,
            )
        } else if is_webkit_first_host(host_ref) {
            (
                PageClass::Standard,
                vec![EngineKind::WebKit, EngineKind::Chromium, EngineKind::Servo],
                format!(
                    "{host_ref} nhìn nhẹ nhưng JS/layout thực tế làm Servo lag trên \
                         máy yếu, nên Auto ưu tiên WebKitGTK, Servo chỉ dự phòng cuối; \
                         ép Servo thủ công vẫn được"
                ),
                false,
            )
        } else if is_loopback_host(host_ref) {
            (
                PageClass::Standard,
                vec![EngineKind::WebKit, EngineKind::Chromium, EngineKind::Servo],
                format!(
                    "{host_ref} là máy local: dev app thường JS nặng nên Auto ưu tiên \
                         WebKitGTK, Servo chỉ dự phòng cuối (tệp txt/md/json… vẫn Servo \
                         trước); ép Servo thủ công vẫn được"
                ),
                false,
            )
        } else {
            (
                PageClass::Standard,
                vec![EngineKind::WebKit, EngineKind::Chromium, EngineKind::Servo],
                format!(
                    "{host_ref} là trang thường: Servo lag trên máy yếu với trang \
                         JS/layout nhiều nên Auto ưu tiên WebKitGTK, Servo chỉ dự phòng \
                         cuối; ép Servo thủ công vẫn được"
                ),
                false,
            )
        };

        // An explicit pick always wins, even with extensions enabled:
        // extensions only run on Chromium pages, so picking Servo/WebKit
        // means this page runs without them — that is the user's call,
        // and the reason string says so instead of silently overriding.
        if request.preference != EnginePreference::Auto {
            if let Some(chosen) = request.preference.engine() {
                let mut rest = base;
                rest.retain(|e| *e != chosen);
                // Explicit Chromium should not fall all the way back to Servo
                // before WebKit; the standard order already has WebKit first.
                let mut candidates = vec![chosen];
                candidates.extend(rest);
                let servo_auth_warning = chosen == EngineKind::Servo && sensitive_auth;
                return RoutePlan {
                    url,
                    host,
                    page_class,
                    candidates,
                    reason: if servo_auth_warning {
                        "người dùng ép Servo thủ công trên trang đăng nhập nhạy cảm:                          cookie/đăng nhập có thể lỗi (CookieMismatch, mất phiên) —                          nên dùng Chromium/WebKit"
                            .to_string()
                    } else {
                        format!(
                            "người dùng ép {} thủ công nên đi trước chính sách Auto \
                             (dự phòng nếu lỗi){}",
                            chosen.short_name(),
                            if request.extensions_enabled
                                && chosen != EngineKind::Chromium
                            {
                                "; extension Chrome chỉ chạy trên Chromium \
                                 nên trang này không có extension"
                            } else {
                                ""
                            }
                        )
                    },
                    explicit: true,
                    servo_auth_warning,
                };
            }
        }

        // Apply learned host health: skip temporarily disabled engines and
        // promote the engine that last worked for this host. One hard limit:
        // a Servo preference never overrides the Auto policy above — outside
        // truly light pages Servo stays wherever the base chain put it (last
        // fallback, or absent for heavy apps), no matter what health learned.
        if let Some(health) = request.health {
            base.retain(|e| !health.is_disabled(*e, request.now));
            if let Some(pref) = health.preferred {
                let policy_blocks_servo = pref == EngineKind::Servo && !servo_auto_first;
                if !policy_blocks_servo {
                    if let Some(pos) = base.iter().position(|e| *e == pref) {
                        if pos > 0 {
                            let chosen = base.remove(pos);
                            base.insert(0, chosen);
                        }
                    }
                }
            }
        }
        if base.is_empty() {
            // Even when every engine was recently disabled, the user still
            // needs a page to load; Chromium is the last-resort compatibility
            // engine.
            base.push(EngineKind::Chromium);
        }

        let reason = match base.first().copied() {
            Some(first) if first != EngineKind::Servo && page_class == PageClass::Light => {
                format!(
                    "{base_reason}; Servo chưa ổn định gần đây nên ưu tiên {}",
                    first.short_name()
                )
            }
            _ => base_reason,
        };

        RoutePlan {
            url,
            host,
            page_class,
            candidates: base,
            reason,
            explicit: false,
            servo_auth_warning: false,
        }
    }
}

/// Convenience for callers that do not keep a Router value around.
pub fn plan_url(
    url: &str,
    preference: EnginePreference,
    extensions_enabled: bool,
    health: Option<&HostHealth>,
    now: i64,
) -> RoutePlan {
    Router.plan(&RouteRequest {
        url,
        preference,
        extensions_enabled,
        health,
        now,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::health::HostHealth;

    fn plan(url: &str, pref: EnginePreference, health: Option<&HostHealth>, now: i64) -> RoutePlan {
        plan_url(url, pref, false, health, now)
    }

    #[test]
    fn internal_pages_need_no_engine() {
        let p = plan("shadow://home", EnginePreference::Auto, None, 0);
        assert_eq!(p.page_class, PageClass::Internal);
        assert!(p.candidates.is_empty());
    }

    #[test]
    fn truly_light_sites_try_servo_first_then_webkit_then_chromium() {
        for url in [
            "https://example.com/",
            "https://example.org/",
            "https://example.net/page",
            "https://lite.cnn.com/",
            "https://text.npr.org/",
        ] {
            let p = plan(url, EnginePreference::Auto, None, 0);
            assert_eq!(p.page_class, PageClass::Light, "{url}");
            assert_eq!(
                p.candidates,
                vec![EngineKind::Servo, EngineKind::WebKit, EngineKind::Chromium],
                "{url}"
            );
        }
    }

    #[test]
    fn reading_sites_that_lag_on_servo_start_on_webkit() {
        // Wikipedia/docs.rs/Hacker News look like light reading but their
        // JS/layout makes Servo lag on weak hardware: Auto must not put
        // Servo first; it stays only as the last fallback.
        for url in [
            "https://en.wikipedia.org/wiki/Rust",
            "https://vi.wikipedia.org/wiki/Rust",
            "https://en.wiktionary.org/wiki/rust",
            "https://docs.rs/serde/latest/serde/",
            "https://doc.rust-lang.org/book/",
            "https://www.rust-lang.org/",
            "https://news.ycombinator.com/item?id=1",
        ] {
            let p = plan(url, EnginePreference::Auto, None, 0);
            assert_eq!(p.page_class, PageClass::Standard, "{url}");
            assert_eq!(
                p.candidates,
                vec![EngineKind::WebKit, EngineKind::Chromium, EngineKind::Servo],
                "{url}"
            );
            assert!(p.reason.contains("Servo lag"), "{url}: {}", p.reason);
            assert!(
                p.reason.contains("ép Servo thủ công vẫn được"),
                "{url}: {}",
                p.reason
            );
        }
        let p = plan(
            "https://en.wikipedia.org/wiki/Rust",
            EnginePreference::Auto,
            None,
            0,
        );
        assert_eq!(p.host.as_deref(), Some("en.wikipedia.org"));
    }

    #[test]
    fn text_files_are_light_but_loopback_dev_apps_are_not() {
        // A localhost dev server is usually a JS-heavy app: WebKit first.
        for url in ["http://127.0.0.1:8765/", "http://localhost:5173/app"] {
            let p = plan(url, EnginePreference::Auto, None, 0);
            assert_eq!(p.page_class, PageClass::Standard, "{url}");
            assert_eq!(
                p.candidates,
                vec![EngineKind::WebKit, EngineKind::Chromium, EngineKind::Servo],
                "{url}"
            );
        }
        // …but a plain-text file is truly light wherever it is served from,
        // loopback included.
        for url in [
            "http://127.0.0.1:8765/notes.txt",
            "http://localhost:8000/README.md",
            "https://example.org/notes.md",
            "https://unknown.example/data.txt?x=1",
            "https://unknown.example/data.json",
            "https://unknown.example/feed.xml",
            "https://unknown.example/table.csv",
            "https://unknown.example/doc.rst",
        ] {
            let p = plan(url, EnginePreference::Auto, None, 0);
            assert_eq!(p.page_class, PageClass::Light, "{url}");
            assert_eq!(p.candidates[0], EngineKind::Servo, "{url}");
        }
    }

    #[test]
    fn youtube_and_friends_start_on_chromium() {
        for url in [
            "https://www.youtube.com/watch?v=abc",
            "https://youtu.be/abc",
            "https://music.youtube.com/",
            "https://meet.google.com/xyz",
            "https://x.com/home",
        ] {
            let p = plan(url, EnginePreference::Auto, None, 0);
            assert_eq!(p.page_class, PageClass::Heavy, "{url}");
            assert_eq!(
                p.candidates,
                vec![EngineKind::Chromium, EngineKind::WebKit],
                "{url}"
            );
        }
        // A domain merely containing "youtube.com" as a suffix of another
        // label must not match.
        let p = plan("https://notyoutube.com/", EnginePreference::Auto, None, 0);
        assert_ne!(p.candidates[0], EngineKind::Chromium);
    }

    #[test]
    fn js_heavy_web_apps_have_no_servo_in_auto_chain() {
        for url in [
            "https://github.com/rust-lang/rust",
            "https://gitlab.com/gitlab-org/gitlab",
            "https://shopee.vn/",
            "https://lazada.vn/",
            "https://chatgpt.com/",
            "https://claude.ai/",
            "https://gemini.google.com/app",
            "https://www.reddit.com/r/rust/",
            "https://mail.google.com/",
            "https://drive.google.com/",
            "https://www.tiktok.com/",
        ] {
            let p = plan(url, EnginePreference::Auto, None, 0);
            assert_eq!(p.page_class, PageClass::Heavy, "{url}");
            assert_eq!(
                p.candidates,
                vec![EngineKind::Chromium, EngineKind::WebKit],
                "{url}"
            );
            assert!(!p.candidates.contains(&EngineKind::Servo), "{url}");
        }
    }

    #[test]
    fn ordinary_js_sites_stay_standard_webkit_first_servo_last() {
        // Not Heavy: WebKitGTK first already avoids Servo without paying
        // Chromium's RAM cost on a weak machine.
        for url in [
            "https://stackoverflow.com/questions/1",
            "https://www.amazon.com/dp/B000000000",
            "https://www.ebay.com/itm/1",
        ] {
            let p = plan(url, EnginePreference::Auto, None, 0);
            assert_eq!(p.page_class, PageClass::Standard, "{url}");
            assert_eq!(
                p.candidates,
                vec![EngineKind::WebKit, EngineKind::Chromium, EngineKind::Servo],
                "{url}"
            );
        }
    }

    #[test]
    fn unknown_sites_start_on_webkit() {
        let p = plan(
            "https://some-random-blog.dev/post",
            EnginePreference::Auto,
            None,
            0,
        );
        assert_eq!(p.page_class, PageClass::Standard);
        assert_eq!(p.candidates[0], EngineKind::WebKit);
        assert_eq!(p.candidates[1], EngineKind::Chromium);
    }

    #[test]
    fn explicit_engine_goes_first_but_keeps_fallbacks() {
        let p = plan("https://example.com/", EnginePreference::Chromium, None, 0);
        assert!(p.explicit);
        assert_eq!(p.candidates[0], EngineKind::Chromium);
        assert!(p.candidates.contains(&EngineKind::WebKit));
        assert!(p.candidates.contains(&EngineKind::Servo));

        let p = plan("https://www.youtube.com/", EnginePreference::Servo, None, 0);
        assert_eq!(
            p.candidates,
            vec![EngineKind::Servo, EngineKind::Chromium, EngineKind::WebKit]
        );
    }

    #[test]
    fn explicit_servo_still_goes_first_on_every_page_kind() {
        // The Auto policy never blocks a manual Servo pick.
        for url in [
            "https://example.com/",
            "https://en.wikipedia.org/wiki/Rust",
            "https://docs.rs/serde/",
            "https://news.ycombinator.com/",
            "https://some-random-blog.dev/post",
            "http://localhost:5173/",
            "https://github.com/rust-lang/rust",
            "https://www.youtube.com/watch?v=abc",
        ] {
            let p = plan(url, EnginePreference::Servo, None, 0);
            assert!(p.explicit, "{url}");
            assert_eq!(p.candidates[0], EngineKind::Servo, "{url}");
        }
    }

    #[test]
    fn extensions_do_not_force_chromium_on_auto() {
        // Light page still tries Servo first, standard page WebKit first,
        // heavy page Chromium first (where extensions actually run).
        let light = plan_url(
            "https://example.com/",
            EnginePreference::Auto,
            true,
            None,
            0,
        );
        assert_eq!(light.page_class, PageClass::Light);
        assert_eq!(light.candidates[0], EngineKind::Servo);

        let standard = plan_url(
            "https://some-random-blog.dev/post",
            EnginePreference::Auto,
            true,
            None,
            0,
        );
        assert_eq!(standard.page_class, PageClass::Standard);
        assert_eq!(standard.candidates[0], EngineKind::WebKit);

        let heavy = plan_url(
            "https://www.youtube.com/watch?v=abc",
            EnginePreference::Auto,
            true,
            None,
            0,
        );
        assert_eq!(heavy.page_class, PageClass::Heavy);
        assert_eq!(heavy.candidates[0], EngineKind::Chromium);
    }

    #[test]
    fn extensions_do_not_override_explicit_light_engine() {
        for (pref, engine) in [
            (EnginePreference::Servo, EngineKind::Servo),
            (EnginePreference::WebKit, EngineKind::WebKit),
        ] {
            let p = plan_url("https://example.com/", pref, true, None, 0);
            assert!(p.explicit, "{pref:?}");
            assert_eq!(p.candidates[0], engine, "{pref:?}");
            assert!(
                p.reason.contains("không có extension"),
                "{pref:?}: {}",
                p.reason
            );
        }
    }

    #[test]
    fn preferred_engine_from_health_moves_to_front() {
        let host = "en.wikipedia.org";
        let mut health = HostHealth::new(host);
        health.record_failure(EngineKind::Servo, 100);
        health.record_success(EngineKind::WebKit, 110);
        let p = plan(
            "https://en.wikipedia.org/wiki/Rust",
            EnginePreference::Auto,
            Some(&health),
            120,
        );
        // One Servo failure does not disable it yet, but the WebKit
        // preference (and the Auto policy) keep WebKitGTK in front and
        // Servo last.
        assert_eq!(
            p.candidates,
            vec![EngineKind::WebKit, EngineKind::Chromium, EngineKind::Servo]
        );
        assert!(p.reason.contains("WebKitGTK"));
    }

    #[test]
    fn health_preferred_servo_cannot_override_auto_policy() {
        // A past Servo success must not drag Servo to the front of a
        // standard or light-looking-but-heavy page.
        for (url, host) in [
            ("https://en.wikipedia.org/wiki/Rust", "en.wikipedia.org"),
            ("https://docs.rs/serde/", "docs.rs"),
            ("https://news.ycombinator.com/", "news.ycombinator.com"),
            ("https://some-random-blog.dev/post", "some-random-blog.dev"),
            ("http://localhost:5173/", "localhost"),
        ] {
            let mut health = HostHealth::new(host);
            health.record_success(EngineKind::Servo, 100);
            assert_eq!(health.preferred, Some(EngineKind::Servo));
            let p = plan(url, EnginePreference::Auto, Some(&health), 120);
            assert_eq!(
                p.candidates,
                vec![EngineKind::WebKit, EngineKind::Chromium, EngineKind::Servo],
                "{url}"
            );
        }
        // Heavy apps: Servo is not even in the chain to promote.
        let mut health = HostHealth::new("github.com");
        health.record_success(EngineKind::Servo, 100);
        let p = plan(
            "https://github.com/rust-lang/rust",
            EnginePreference::Auto,
            Some(&health),
            120,
        );
        assert_eq!(p.candidates, vec![EngineKind::Chromium, EngineKind::WebKit]);
    }

    #[test]
    fn health_preferred_servo_still_allowed_on_truly_light_pages() {
        for (url, host) in [
            ("https://example.com/", "example.com"),
            ("https://unknown.example/data.txt", "unknown.example"),
        ] {
            let mut health = HostHealth::new(host);
            health.record_success(EngineKind::Servo, 100);
            let p = plan(url, EnginePreference::Auto, Some(&health), 120);
            assert_eq!(p.candidates[0], EngineKind::Servo, "{url}");
        }
    }

    #[test]
    fn health_preferred_non_servo_still_promotes() {
        let mut health = HostHealth::new("some-random-blog.dev");
        health.record_success(EngineKind::Chromium, 100);
        let p = plan(
            "https://some-random-blog.dev/post",
            EnginePreference::Auto,
            Some(&health),
            120,
        );
        assert_eq!(
            p.candidates,
            vec![EngineKind::Chromium, EngineKind::WebKit, EngineKind::Servo]
        );
    }

    #[test]
    fn repeated_failures_disable_engine_during_cooldown() {
        let host = "example.com";
        let mut health = HostHealth::new(host);
        health.record_failure(EngineKind::Servo, 100);
        health.record_failure(EngineKind::Servo, 110);
        let p = plan(
            "https://example.com/",
            EnginePreference::Auto,
            Some(&health),
            120,
        );
        assert_eq!(p.candidates, vec![EngineKind::WebKit, EngineKind::Chromium]);
        // After the cooldown expires Servo is eligible again.
        let later = 110 + crate::health::COOLDOWN_SECS + 1;
        let p = plan(
            "https://example.com/",
            EnginePreference::Auto,
            Some(&health),
            later,
        );
        assert_eq!(p.candidates[0], EngineKind::Servo);
    }

    #[test]
    fn explicit_choice_overrides_disabled_engine() {
        let host = "example.com";
        let mut health = HostHealth::new(host);
        health.record_failure(EngineKind::Servo, 100);
        health.record_failure(EngineKind::Servo, 110);
        let p = plan(
            "https://example.com/",
            EnginePreference::Servo,
            Some(&health),
            120,
        );
        assert_eq!(p.candidates[0], EngineKind::Servo);
        assert!(p.candidates.contains(&EngineKind::WebKit));
    }

    #[test]
    fn empty_after_health_filter_still_has_chromium() {
        let host = "example.com";
        let mut health = HostHealth::new(host);
        health.record_failure(EngineKind::Servo, 100);
        health.record_failure(EngineKind::Servo, 101);
        health.record_failure(EngineKind::WebKit, 102);
        health.record_failure(EngineKind::WebKit, 103);
        health.record_failure(EngineKind::Chromium, 104);
        health.record_failure(EngineKind::Chromium, 105);
        let p = plan(
            "https://example.com/",
            EnginePreference::Auto,
            Some(&health),
            110,
        );
        assert_eq!(p.candidates, vec![EngineKind::Chromium]);
    }

    #[test]
    fn sensitive_auth_never_auto_servo() {
        for url in [
            "https://accounts.google.com/signin/v2/identifier",
            "https://accounts.google.com/CookieMismatch",
            "https://login.microsoftonline.com/common/oauth2/v2.0/authorize",
            "https://appleid.apple.com/auth/authorize",
            "https://login.example.com/",
            "https://auth.example.org/callback",
            "https://sso.company.vn/",
            "https://example.com/login",
            "https://example.com/oauth2/authorize?client_id=x",
            "https://example.com/sso/saml",
            "https://www.vietcombank.com.vn/",
            "https://ebanking.example.com/",
            "https://momo.vn/",
        ] {
            assert!(is_sensitive_auth_url(url), "{url}");
            let p = plan(url, EnginePreference::Auto, None, 0);
            assert_eq!(p.page_class, PageClass::Auth, "{url}");
            assert_eq!(
                p.candidates,
                vec![EngineKind::Chromium, EngineKind::WebKit],
                "{url}"
            );
            assert!(!p.servo_auth_warning, "{url}");
            // Learned Servo health must not promote Servo back in.
            let host = host_of(url).unwrap();
            let mut health = HostHealth::new(&host);
            health.record_success(EngineKind::Servo, 100);
            let p = plan(url, EnginePreference::Auto, Some(&health), 120);
            assert!(!p.candidates.contains(&EngineKind::Servo), "{url}");
        }
        for url in [
            "https://example.com/",
            "https://en.wikipedia.org/wiki/Login",
            "https://docs.rs/serde/",
            "https://some-random-blog.dev/post",
        ] {
            assert!(!is_sensitive_auth_url(url), "{url}");
        }
    }

    #[test]
    fn explicit_servo_on_auth_warns_but_still_goes_first() {
        let p = plan(
            "https://accounts.google.com/signin",
            EnginePreference::Servo,
            None,
            0,
        );
        assert!(p.explicit);
        assert!(p.servo_auth_warning);
        assert_eq!(p.candidates[0], EngineKind::Servo);
        assert!(p.reason.contains("CookieMismatch"), "{}", p.reason);
        let p = plan("https://example.com/", EnginePreference::Servo, None, 0);
        assert!(!p.servo_auth_warning);
    }

    #[test]
    fn engine_kind_roundtrip() {
        for e in EngineKind::ALL {
            assert_eq!(EngineKind::parse(e.as_str()), Some(e));
            assert_eq!(
                EnginePreference::parse(e.as_str()).and_then(|p| p.engine()),
                Some(e)
            );
        }
        assert_eq!(
            EnginePreference::parse("auto"),
            Some(EnginePreference::Auto)
        );
        assert_eq!(EngineKind::parse("gecko"), None);
    }
}
