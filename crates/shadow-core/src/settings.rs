//! Persistent user settings stored in the SQLite `settings` table, with a few
//! environment overrides that are handy for tests and power users.

use std::env;

use serde::{Deserialize, Serialize};

use crate::engine::EnginePreference;
use crate::paths::{check_extension_dir, expand_tilde, ExtensionDirCheck};
use crate::storage::Storage;

pub const DEFAULT_CHROME_PROFILE: &str = "~/.config/google-chrome";
pub const ENV_TAB_SLEEP_SECS: &str = "SHADOW_TAB_SLEEP_SECS";
pub const ENV_MAX_AWAKE_BG: &str = "SHADOW_MAX_AWAKE_BG";
pub const ENV_CHROME_PROFILE: &str = "SHADOW_CHROME_PROFILE";
pub const ENV_DEFAULT_ENGINE: &str = "SHADOW_DEFAULT_ENGINE";
pub const ENV_EXTENSION_DIRS: &str = "SHADOW_EXTENSION_DIRS";
/// Explicit per-run consent to enable extensions. Naming directories in
/// [`ENV_EXTENSION_DIRS`] is *not* consent by itself: an unpacked extension
/// is arbitrary code with broad Chromium privileges, so a directory the
/// user has not already enabled in persisted settings stays disabled until
/// this is set to `1`/`true`/`yes`/`on` (or the user enables it in the UI).
pub const ENV_EXTENSIONS_ENABLED: &str = "SHADOW_EXTENSIONS_ENABLED";
pub const ENV_CEF_RENDERER_LIMIT: &str = "SHADOW_CEF_RENDERER_LIMIT";
pub const ENV_LOAD_TIMEOUT_SECS: &str = "SHADOW_LOAD_TIMEOUT_SECS";
/// Per-run theme override (`system`/`light`/`dark`), handy for QA
/// screenshots. Runtime-only like every other `SHADOW_*` override: it is
/// never written back by [`Settings::save`] unless the caller saves the
/// env-overridden struct as-is.
pub const ENV_THEME: &str = "SHADOW_THEME";
/// Per-run icon-theme override (`chrome`/`outline`/`glass`), handy for QA
/// screenshots of the three button sets. Runtime-only like `SHADOW_THEME`.
pub const ENV_ICON_THEME: &str = "SHADOW_ICON_THEME";
pub const ENV_SCROLL_SPEED_PERCENT: &str = "SHADOW_SCROLL_SPEED_PERCENT";
pub const DEFAULT_SCROLL_SPEED_PERCENT: u32 = 100;
pub const MIN_SCROLL_SPEED_PERCENT: u32 = 50;
pub const MAX_SCROLL_SPEED_PERCENT: u32 = 300;

/// Hard resource ceilings. Whatever the UI spin boxes or environment say,
/// persisted/effective settings never exceed these: background tabs sleep
/// after at most 300s, at most 4 background tabs stay awake, and CEF runs
/// at most 2 renderer processes.
pub const MAX_TAB_SLEEP_SECS: i64 = 300;
pub const MIN_TAB_SLEEP_SECS: i64 = 15;
pub const MAX_AWAKE_BACKGROUND: usize = 4;
pub const MAX_CEF_RENDERER_LIMIT: usize = 2;
/// Ceiling on configured extension directories; anything past this in env
/// or persisted settings is dropped with a report warning instead of being
/// stat'ed / manifest-parsed without bound.
pub const MAX_EXTENSION_DIRS: usize = 32;

/// What extension validation / consent enforcement found while loading.
/// Returned by [`Settings::apply_env`] and [`Settings::load_with_report`];
/// [`Settings::load`] prints the warning lines to stderr so a rejected or
/// unconsented extension is never silently swallowed before the UI grows a
/// surface for this report.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExtensionReport {
    /// Per-directory inspection results (see `paths::check_extension_dir`).
    pub checks: Vec<ExtensionDirCheck>,
    /// Report-level warnings: unconsented env dirs held back, duplicates,
    /// over-cap entries, invalid consent flag, …
    pub warnings: Vec<String>,
    /// Directories named by `SHADOW_EXTENSION_DIRS` that were not already
    /// in persisted settings, i.e. never consented to in the UI.
    pub unconsented_env_dirs: Vec<String>,
    /// `SHADOW_EXTENSIONS_ENABLED` parsed as explicit consent this run.
    pub explicit_env_consent: bool,
    /// Effective `extensions_enabled` after validation + consent rules.
    pub extensions_enabled: bool,
}

impl ExtensionReport {
    /// Nothing rejected, held back, or worth warning about.
    pub fn is_clean(&self) -> bool {
        self.warnings.is_empty()
            && self.unconsented_env_dirs.is_empty()
            && self
                .checks
                .iter()
                .all(|c| c.is_valid() && c.warnings.is_empty())
    }

    /// Human-readable report lines (valid entries included).
    pub fn lines(&self) -> Vec<String> {
        let mut lines: Vec<String> = self.checks.iter().map(|c| c.summary_line()).collect();
        lines.extend(self.warnings.iter().cloned());
        lines
    }

    /// Only the lines a user must not miss: rejections, held-back
    /// unconsented dirs, broad-permission and other warnings.
    pub fn warning_lines(&self) -> Vec<String> {
        let mut lines: Vec<String> = self
            .checks
            .iter()
            .filter(|c| !c.is_valid())
            .map(|c| c.summary_line())
            .collect();
        for check in &self.checks {
            for warning in &check.warnings {
                lines.push(format!("{}: {warning}", check.input));
            }
        }
        lines.extend(self.warnings.iter().cloned());
        lines
    }
}

fn parse_env_bool(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

/// Identity used for consent/dedupe comparison: canonical path when the
/// directory exists (so `~/ext`, `/home/u/ext` and a symlink to it are the
/// same already-consented extension), else the tilde-expanded spelling.
fn extension_dir_key(input: &str) -> String {
    let expanded = expand_tilde(input.trim());
    std::fs::canonicalize(&expanded)
        .unwrap_or(expanded)
        .to_string_lossy()
        .into_owned()
}

/// Chrome (GTK shell) colour scheme the user asked for.
///
/// The default is [`ThemePreference::Dark`]: the shell shipped dark-only,
/// so an update must not flip existing users to light unasked. `System`
/// follows the desktop (the UI resolves it, see `ui/mod.rs`); `Light` /
/// `Dark` pin the scheme regardless of the desktop. This only covers the
/// browser chrome — web content keeps whatever `prefers-color-scheme`
/// each engine reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ThemePreference {
    System,
    Light,
    #[default]
    Dark,
}

impl ThemePreference {
    pub const ALL: [ThemePreference; 3] = [
        ThemePreference::System,
        ThemePreference::Light,
        ThemePreference::Dark,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            ThemePreference::System => "system",
            ThemePreference::Light => "light",
            ThemePreference::Dark => "dark",
        }
    }

    /// Parse a persisted/env value. Unknown or empty input is `None` so
    /// callers keep the current (default-dark) value instead of guessing.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "system" | "auto" => Some(ThemePreference::System),
            "light" => Some(ThemePreference::Light),
            "dark" => Some(ThemePreference::Dark),
            _ => None,
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            ThemePreference::System => "Theo hệ thống",
            ThemePreference::Light => "Sáng",
            ThemePreference::Dark => "Tối",
        }
    }

    /// Resolve to a concrete scheme. `system_dark` is the UI's reading of
    /// the desktop (GTK theme name today); it is only consulted for
    /// [`ThemePreference::System`].
    pub fn is_dark(self, system_dark: bool) -> bool {
        match self {
            ThemePreference::System => system_dark,
            ThemePreference::Light => false,
            ThemePreference::Dark => true,
        }
    }
}

/// Toolbar button / icon set the user picked (PhiShadow duyệt cả 3 bộ
/// chiều 22/12/2026, muốn thì chọn):
///
/// * `ChromeMaterial` (A): filled light-grey icons, closest to
///   Google Chrome's Material Symbols.
/// * `Outline` (B, default — PhiShadow chốt 15:09 22/12/2026 làm phong
///   cách chủ đạo): thin 1.5px outline strokes, pure white on black,
///   minimal two-colour look.
/// * `ShadowGlass` (C): frosted-glass buttons with purple/cyan glow,
///   Trivane's own identity.
///
/// The UI draws every icon as a real vector (Cairo paths in
/// `ui/icons.rs`); the AI mockup sheets were only the design reference.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum IconTheme {
    ChromeMaterial,
    #[default]
    Outline,
    ShadowGlass,
}

impl IconTheme {
    pub const ALL: [IconTheme; 3] = [
        IconTheme::ChromeMaterial,
        IconTheme::Outline,
        IconTheme::ShadowGlass,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            IconTheme::ChromeMaterial => "chrome",
            IconTheme::Outline => "outline",
            IconTheme::ShadowGlass => "glass",
        }
    }

    /// Parse a persisted/env value, accepting the A/B/C letters and the
    /// long names too. Unknown input is `None` so callers keep the
    /// current (default Chrome) set instead of guessing.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "chrome" | "material" | "chrome-material" | "a" => Some(IconTheme::ChromeMaterial),
            "outline" | "minimal" | "b" => Some(IconTheme::Outline),
            "glass" | "shadow" | "shadow-glass" | "c" => Some(IconTheme::ShadowGlass),
            _ => None,
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            IconTheme::ChromeMaterial => "A · Chrome Material",
            IconTheme::Outline => "B · Outline tối giản",
            IconTheme::ShadowGlass => "C · Shadow Glass tím",
        }
    }

    /// CSS class the shell puts on the window so button backgrounds
    /// (glass fill/glow for set C) follow the icon set live.
    pub fn css_class(self) -> &'static str {
        match self {
            IconTheme::ChromeMaterial => "icon-theme-chrome",
            IconTheme::Outline => "icon-theme-outline",
            IconTheme::ShadowGlass => "icon-theme-glass",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    pub default_engine: EnginePreference,
    /// `#[serde(default)]`: settings JSON written before this field
    /// existed must still deserialize (as dark, the shipped default).
    #[serde(default)]
    pub theme: ThemePreference,
    /// Button/icon set (A Chrome Material / B Outline default /
    /// C Shadow Glass). `#[serde(default)]` for pre-field settings JSON.
    #[serde(default)]
    pub icon_theme: IconTheme,
    pub extensions_enabled: bool,
    pub extension_dirs: Vec<String>,
    pub tab_sleep_secs: i64,
    pub max_awake_background: usize,
    pub cef_renderer_limit: usize,
    pub chrome_profile: String,
    pub load_timeout_secs: u64,
    /// Download manager starting connections per file (default 4,
    /// adaptive between 1 and `download_max_connections`).
    #[serde(default = "default_download_connections")]
    pub download_connections: usize,
    #[serde(default = "default_download_max_connections")]
    pub download_max_connections: usize,
    /// Resolve download hostnames via Cloudflare DNS-over-HTTPS
    /// (1.1.1.1). Off by default — turning it on changes the DNS
    /// provider that sees download hostnames.
    #[serde(default)]
    pub doh_cloudflare: bool,
    /// Wheel/touchpad scroll distance multiplier, percent. 100 = Chrome
    /// Linux parity (120 CSS px per wheel notch); see ui/viewport.rs.
    #[serde(default = "default_scroll_speed_percent")]
    pub scroll_speed_percent: u32,
}

fn default_download_connections() -> usize {
    4
}
fn default_download_max_connections() -> usize {
    8
}
fn default_scroll_speed_percent() -> u32 {
    DEFAULT_SCROLL_SPEED_PERCENT
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            default_engine: EnginePreference::Auto,
            theme: ThemePreference::Dark,
            icon_theme: IconTheme::Outline,
            extensions_enabled: false,
            extension_dirs: Vec::new(),
            tab_sleep_secs: 300,
            max_awake_background: 4,
            cef_renderer_limit: 2,
            chrome_profile: DEFAULT_CHROME_PROFILE.to_string(),
            load_timeout_secs: 20,
            download_connections: default_download_connections(),
            download_max_connections: default_download_max_connections(),
            doh_cloudflare: false,
            scroll_speed_percent: DEFAULT_SCROLL_SPEED_PERCENT,
        }
    }
}

impl Settings {
    /// Load persisted values, then apply environment overrides. Environment
    /// overrides are intentionally not written back to the database.
    /// Extension directories are validated and consent-checked (see
    /// [`Self::apply_env`]); anything rejected or held back is reported on
    /// stderr rather than silently enabled or silently dropped.
    pub fn load(storage: &Storage) -> Self {
        let (s, report) = Self::load_with_report(storage);
        for line in report.warning_lines() {
            eprintln!("shadowbrowser: cảnh báo extension: {line}");
        }
        s
    }

    /// [`Self::load`] plus the [`ExtensionReport`], for callers (doctor, a
    /// future settings dialog) that surface the report themselves.
    pub fn load_with_report(storage: &Storage) -> (Self, ExtensionReport) {
        let mut s = Self::load_persisted(storage);
        let mut report = s.apply_env(|name| env::var(name).ok());
        s.sanitize();
        report.extensions_enabled = s.extensions_enabled;
        (s, report)
    }

    /// Inspect the currently configured extension directories without
    /// mutating anything (for a settings dialog validating before save).
    pub fn validate_extension_dirs(&self) -> Vec<ExtensionDirCheck> {
        crate::paths::check_extension_dirs(self.extension_dirs.iter().map(String::as_str))
    }

    /// Load only what is persisted (no environment), sanitized. Corrupt or
    /// out-of-range stored values fall back to defaults/ceilings instead of
    /// propagating into the runtime.
    pub fn load_persisted(storage: &Storage) -> Self {
        let mut s = Settings::default();
        if let Some(v) = storage.get_setting("default_engine").ok().flatten() {
            if let Some(p) = EnginePreference::parse(&v) {
                s.default_engine = p;
            }
        }
        if let Some(v) = storage.get_setting("theme").ok().flatten() {
            if let Some(t) = ThemePreference::parse(&v) {
                s.theme = t;
            }
        }
        if let Some(v) = storage.get_setting("icon_theme").ok().flatten() {
            if let Some(t) = IconTheme::parse(&v) {
                s.icon_theme = t;
            }
        }
        if let Some(v) = storage.get_setting("extensions_enabled").ok().flatten() {
            s.extensions_enabled = v == "1" || v.eq_ignore_ascii_case("true");
        }
        if let Some(v) = storage.get_setting("extension_dirs").ok().flatten() {
            s.extension_dirs = v
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(str::to_string)
                .collect();
        }
        if let Some(v) = storage.get_setting("tab_sleep_secs").ok().flatten() {
            if let Ok(n) = v.trim().parse() {
                s.tab_sleep_secs = n;
            }
        }
        if let Some(v) = storage.get_setting("max_awake_background").ok().flatten() {
            if let Ok(n) = v.trim().parse() {
                s.max_awake_background = n;
            }
        }
        if let Some(v) = storage.get_setting("cef_renderer_limit").ok().flatten() {
            if let Ok(n) = v.trim().parse() {
                s.cef_renderer_limit = n;
            }
        }
        if let Some(v) = storage.get_setting("chrome_profile").ok().flatten() {
            if !v.trim().is_empty() {
                s.chrome_profile = v;
            }
        }
        if let Some(v) = storage.get_setting("load_timeout_secs").ok().flatten() {
            if let Ok(n) = v.trim().parse() {
                s.load_timeout_secs = n;
            }
        }

        if let Some(v) = storage.get_setting("download_connections").ok().flatten() {
            if let Ok(n) = v.trim().parse() {
                s.download_connections = n;
            }
        }
        if let Some(v) = storage
            .get_setting("download_max_connections")
            .ok()
            .flatten()
        {
            if let Ok(n) = v.trim().parse() {
                s.download_max_connections = n;
            }
        }
        if let Some(v) = storage.get_setting("doh_cloudflare").ok().flatten() {
            s.doh_cloudflare = v == "1" || v.eq_ignore_ascii_case("true");
        }
        if let Some(v) = storage.get_setting("scroll_speed_percent").ok().flatten() {
            if let Ok(n) = v.trim().parse() {
                s.scroll_speed_percent = n;
            }
        }
        s.sanitize();
        s
    }

    /// Apply `SHADOW_*` environment overrides from `get` (injectable for
    /// tests). Overrides are runtime-only; [`Self::save`] persists the
    /// struct as-is, so callers must not save an env-overridden copy if the
    /// override should stay temporary. Values are sanitized by the caller.
    ///
    /// Extensions get stricter treatment than the numeric knobs, because
    /// enabling one runs third-party code with broad Chromium privileges:
    ///
    /// * `SHADOW_EXTENSION_DIRS` only *names* directories. It never flips
    ///   `extensions_enabled` on by itself (the old behaviour: any process
    ///   that could set env for the launch silently got code execution).
    /// * A named directory that is not already in the persisted list is
    ///   "unconsented": extensions stay disabled for this run and the
    ///   report names the held-back directories.
    /// * Consent for this run is explicit: `SHADOW_EXTENSIONS_ENABLED=1`
    ///   (or directories identical to the already-enabled persisted set).
    ///   `=0` forces extensions off regardless of persisted state.
    /// * Every directory is validated (`paths::check_extension_dir`:
    ///   absolute, exists, owned by this user, not world-writable, sane
    ///   `manifest.json`). When extensions would run, invalid entries are
    ///   dropped from the effective list; when disabled, the list is kept
    ///   intact for the user to fix, with the problems only reported.
    pub fn apply_env(&mut self, get: impl Fn(&str) -> Option<String>) -> ExtensionReport {
        if let Some(v) = get(ENV_TAB_SLEEP_SECS) {
            if let Ok(n) = v.trim().parse::<i64>() {
                self.tab_sleep_secs = n;
            }
        }
        if let Some(v) = get(ENV_MAX_AWAKE_BG) {
            if let Ok(n) = v.trim().parse::<usize>() {
                self.max_awake_background = n;
            }
        }
        if let Some(v) = get(ENV_CHROME_PROFILE) {
            if !v.trim().is_empty() {
                self.chrome_profile = v.trim().to_string();
            }
        }
        if let Some(v) = get(ENV_DEFAULT_ENGINE) {
            if let Some(p) = EnginePreference::parse(&v) {
                self.default_engine = p;
            }
        }
        if let Some(v) = get(ENV_THEME) {
            if let Some(t) = ThemePreference::parse(&v) {
                self.theme = t;
            }
        }
        if let Some(v) = get(ENV_ICON_THEME) {
            if let Some(t) = IconTheme::parse(&v) {
                self.icon_theme = t;
            }
        }
        let mut report = ExtensionReport::default();
        // Explicit consent flag, parsed before dirs so both branches below
        // share it. An unparsable value is reported and treated as *no*
        // consent, never as consent.
        let consent_flag = match get(ENV_EXTENSIONS_ENABLED) {
            Some(v) => match parse_env_bool(&v) {
                Some(parsed) => Some(parsed),
                None => {
                    report.warnings.push(format!(
                        "{ENV_EXTENSIONS_ENABLED}={v:?} không hợp lệ (dùng 1/0); coi như chưa đồng ý bật extension"
                    ));
                    None
                }
            },
            None => None,
        };
        report.explicit_env_consent = consent_flag == Some(true);

        if let Some(v) = get(ENV_EXTENSION_DIRS) {
            let persisted_keys: Vec<String> = self
                .extension_dirs
                .iter()
                .map(|d| extension_dir_key(d))
                .collect();
            let was_enabled = self.extensions_enabled;
            let mut dirs: Vec<String> = Vec::new();
            let mut seen: Vec<String> = Vec::new();
            for entry in v.split(':').map(str::trim).filter(|l| !l.is_empty()) {
                let key = extension_dir_key(entry);
                if seen.contains(&key) {
                    report
                        .warnings
                        .push(format!("bỏ qua extension dir trùng lặp: {entry}"));
                    continue;
                }
                seen.push(key);
                dirs.push(entry.to_string());
            }
            if dirs.len() > MAX_EXTENSION_DIRS {
                report.warnings.push(format!(
                    "{ENV_EXTENSION_DIRS} có {} thư mục, chỉ giữ {MAX_EXTENSION_DIRS} đầu tiên",
                    dirs.len()
                ));
                dirs.truncate(MAX_EXTENSION_DIRS);
            }
            report.unconsented_env_dirs = dirs
                .iter()
                .filter(|d| !persisted_keys.contains(&extension_dir_key(d)))
                .cloned()
                .collect();
            self.extension_dirs = dirs;
            self.extensions_enabled = match consent_flag {
                Some(explicit) => explicit,
                // No explicit flag: only the exact set the user already
                // enabled in persisted settings may stay on. Any new
                // directory from env holds the whole set back — enabling
                // just the old subset would silently change what runs.
                None if report.unconsented_env_dirs.is_empty() => was_enabled,
                None => {
                    report.warnings.push(format!(
                        "{ENV_EXTENSION_DIRS} chứa extension chưa được đồng ý ({}); \
                         extension giữ TẮT cho lần chạy này — bật trong Cài đặt hoặc đặt {ENV_EXTENSIONS_ENABLED}=1 nếu đúng là của bạn",
                        report.unconsented_env_dirs.join(", ")
                    ));
                    false
                }
            };
        } else if let Some(explicit) = consent_flag {
            // Consent flag without dirs toggles the persisted set.
            self.extensions_enabled = explicit;
        }

        if let Some(v) = get(ENV_CEF_RENDERER_LIMIT) {
            if let Ok(n) = v.trim().parse::<usize>() {
                self.cef_renderer_limit = n;
            }
        }
        if let Some(v) = get(ENV_SCROLL_SPEED_PERCENT) {
            if let Ok(n) = v.trim().parse::<u32>() {
                self.scroll_speed_percent = n;
            }
        }
        if let Some(v) = get(ENV_LOAD_TIMEOUT_SECS) {
            if let Ok(n) = v.trim().parse::<u64>() {
                self.load_timeout_secs = n;
            }
        }

        // Validate whatever set is now configured (env or persisted).
        // Enforcement only bites when extensions would actually run:
        // invalid entries are dropped from the effective list, and if none
        // survive, extensions turn off. A disabled set is left untouched
        // so the user can see and fix it in settings.
        report.checks = self
            .extension_dirs
            .iter()
            .map(|d| check_extension_dir(d))
            .collect();
        if self.extensions_enabled {
            let valid: Vec<String> = report
                .checks
                .iter()
                .filter(|c| c.is_valid())
                .map(|c| c.input.clone())
                .collect();
            if valid.len() != self.extension_dirs.len() {
                report.warnings.push(
                    "extension không hợp lệ đã bị loại khỏi lần chạy này (xem chi tiết từng thư mục)"
                        .to_string(),
                );
            }
            self.extension_dirs = valid;
            if self.extension_dirs.is_empty() {
                self.extensions_enabled = false;
            }
        }
        report.extensions_enabled = self.extensions_enabled;
        report
    }

    /// Clamp every field into its supported range, including the hard
    /// resource ceilings (sleep <= 300s, <= 4 awake background tabs,
    /// <= 2 CEF renderers).
    pub fn sanitize(&mut self) {
        self.tab_sleep_secs = self
            .tab_sleep_secs
            .clamp(MIN_TAB_SLEEP_SECS, MAX_TAB_SLEEP_SECS);
        self.max_awake_background = self.max_awake_background.min(MAX_AWAKE_BACKGROUND);
        self.cef_renderer_limit = self.cef_renderer_limit.clamp(1, MAX_CEF_RENDERER_LIMIT);
        self.load_timeout_secs = self.load_timeout_secs.clamp(1, 600);
        self.scroll_speed_percent = self
            .scroll_speed_percent
            .clamp(MIN_SCROLL_SPEED_PERCENT, MAX_SCROLL_SPEED_PERCENT);
        self.download_connections = self.download_connections.clamp(1, 16);
        self.download_max_connections = self
            .download_max_connections
            .clamp(self.download_connections, 16);
        if self.chrome_profile.trim().is_empty() {
            self.chrome_profile = DEFAULT_CHROME_PROFILE.to_string();
        }
        // Pure-shape cleanup only (no filesystem): trim, drop empties and
        // control-char entries, de-duplicate, cap. Existence/manifest/
        // ownership validation lives in `apply_env` so `save` never erases
        // a configured directory just because it is temporarily missing.
        let mut seen: Vec<String> = Vec::new();
        self.extension_dirs.retain_mut(|d| {
            *d = d.trim().to_string();
            if d.is_empty() || d.chars().any(|c| c.is_control()) || seen.contains(d) {
                return false;
            }
            seen.push(d.clone());
            true
        });
        self.extension_dirs.truncate(MAX_EXTENSION_DIRS);
        if self.extension_dirs.is_empty() {
            self.extensions_enabled = false;
        }
    }

    /// Persist atomically. The stored copy is sanitized first, so direct
    /// field mutation by the UI can never write out-of-ceiling values.
    pub fn save(&self, storage: &Storage) -> rusqlite::Result<()> {
        let mut s = self.clone();
        s.sanitize();
        let pairs: Vec<(&str, String)> = vec![
            ("default_engine", s.default_engine.as_str().to_string()),
            ("theme", s.theme.as_str().to_string()),
            ("icon_theme", s.icon_theme.as_str().to_string()),
            (
                "extensions_enabled",
                if s.extensions_enabled { "1" } else { "0" }.to_string(),
            ),
            ("extension_dirs", s.extension_dirs.join("\n")),
            ("tab_sleep_secs", s.tab_sleep_secs.to_string()),
            ("max_awake_background", s.max_awake_background.to_string()),
            ("cef_renderer_limit", s.cef_renderer_limit.to_string()),
            ("chrome_profile", s.chrome_profile.clone()),
            ("load_timeout_secs", s.load_timeout_secs.to_string()),
            ("download_connections", s.download_connections.to_string()),
            (
                "download_max_connections",
                s.download_max_connections.to_string(),
            ),
            (
                "doh_cloudflare",
                if s.doh_cloudflare { "1" } else { "0" }.to_string(),
            ),
            ("scroll_speed_percent", s.scroll_speed_percent.to_string()),
        ];
        let refs: Vec<(&str, &str)> = pairs.iter().map(|(k, v)| (*k, v.as_str())).collect();
        storage.set_settings(&refs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_resource_ceilings() {
        let s = Settings::default();
        assert_eq!(s.tab_sleep_secs, 300);
        assert_eq!(s.max_awake_background, 4);
        assert_eq!(s.cef_renderer_limit, 2);
        // Shipped dark-only: an update must not flip users to light.
        assert_eq!(s.theme, ThemePreference::Dark);
        assert_eq!(ThemePreference::default(), ThemePreference::Dark);
    }

    #[test]
    fn theme_parse_resolve_and_roundtrip() {
        assert_eq!(
            ThemePreference::parse("system"),
            Some(ThemePreference::System)
        );
        assert_eq!(
            ThemePreference::parse(" Auto "),
            Some(ThemePreference::System)
        );
        assert_eq!(
            ThemePreference::parse("LIGHT"),
            Some(ThemePreference::Light)
        );
        assert_eq!(ThemePreference::parse("dark"), Some(ThemePreference::Dark));
        assert_eq!(ThemePreference::parse(""), None);
        assert_eq!(ThemePreference::parse("solarized"), None);
        for t in ThemePreference::ALL {
            assert_eq!(ThemePreference::parse(t.as_str()), Some(t));
        }
        // Only System consults the desktop reading.
        assert!(ThemePreference::System.is_dark(true));
        assert!(!ThemePreference::System.is_dark(false));
        assert!(!ThemePreference::Light.is_dark(true));
        assert!(ThemePreference::Dark.is_dark(false));

        let storage = Storage::open_in_memory().unwrap();
        // Nothing persisted yet: dark default, not system.
        assert_eq!(
            Settings::load_persisted(&storage).theme,
            ThemePreference::Dark
        );
        let s = Settings {
            theme: ThemePreference::System,
            ..Settings::default()
        };
        s.save(&storage).unwrap();
        assert_eq!(
            Settings::load_persisted(&storage).theme,
            ThemePreference::System
        );
        // Corrupt stored value falls back to dark instead of guessing.
        storage.set_setting("theme", "neon").unwrap();
        assert_eq!(
            Settings::load_persisted(&storage).theme,
            ThemePreference::Dark
        );

        // Env override wins for the run; garbage env keeps the value.
        let mut s = Settings::default();
        s.apply_env(|name| match name {
            ENV_THEME => Some("light".to_string()),
            _ => None,
        });
        assert_eq!(s.theme, ThemePreference::Light);
        s.apply_env(|name| match name {
            ENV_THEME => Some("bogus".to_string()),
            _ => None,
        });
        assert_eq!(s.theme, ThemePreference::Light);
    }

    #[test]
    fn icon_theme_parse_roundtrip_and_persist() {
        assert_eq!(Settings::default().icon_theme, IconTheme::Outline);
        assert_eq!(IconTheme::parse("chrome"), Some(IconTheme::ChromeMaterial));
        assert_eq!(IconTheme::parse(" A "), Some(IconTheme::ChromeMaterial));
        assert_eq!(IconTheme::parse("outline"), Some(IconTheme::Outline));
        assert_eq!(IconTheme::parse("B"), Some(IconTheme::Outline));
        assert_eq!(IconTheme::parse("glass"), Some(IconTheme::ShadowGlass));
        assert_eq!(
            IconTheme::parse("shadow-glass"),
            Some(IconTheme::ShadowGlass)
        );
        assert_eq!(IconTheme::parse(""), None);
        assert_eq!(IconTheme::parse("neon"), None);
        for t in IconTheme::ALL {
            assert_eq!(IconTheme::parse(t.as_str()), Some(t));
            assert!(!t.display_name().is_empty());
            assert!(t.css_class().starts_with("icon-theme-"));
        }
        let storage = Storage::open_in_memory().unwrap();
        assert_eq!(
            Settings::load_persisted(&storage).icon_theme,
            IconTheme::Outline
        );
        let s = Settings {
            icon_theme: IconTheme::ShadowGlass,
            ..Settings::default()
        };
        s.save(&storage).unwrap();
        assert_eq!(
            Settings::load_persisted(&storage).icon_theme,
            IconTheme::ShadowGlass
        );
        storage.set_setting("icon_theme", "bogus").unwrap();
        assert_eq!(
            Settings::load_persisted(&storage).icon_theme,
            IconTheme::Outline
        );
        let mut s = Settings::default();
        s.apply_env(|name| match name {
            ENV_ICON_THEME => Some("chrome".to_string()),
            _ => None,
        });
        assert_eq!(s.icon_theme, IconTheme::ChromeMaterial);
        s.apply_env(|name| match name {
            ENV_ICON_THEME => Some("bogus".to_string()),
            _ => None,
        });
        assert_eq!(s.icon_theme, IconTheme::ChromeMaterial);
    }

    #[test]
    fn sanitize_enforces_ceilings() {
        let mut s = Settings {
            tab_sleep_secs: 86_400,
            max_awake_background: 32,
            cef_renderer_limit: 8,
            load_timeout_secs: 0,
            ..Settings::default()
        };
        s.sanitize();
        assert_eq!(s.tab_sleep_secs, MAX_TAB_SLEEP_SECS);
        assert_eq!(s.max_awake_background, MAX_AWAKE_BACKGROUND);
        assert_eq!(s.cef_renderer_limit, MAX_CEF_RENDERER_LIMIT);
        assert_eq!(s.load_timeout_secs, 1);

        let mut s = Settings {
            tab_sleep_secs: -10,
            cef_renderer_limit: 0,
            ..Settings::default()
        };
        s.sanitize();
        assert_eq!(s.tab_sleep_secs, MIN_TAB_SLEEP_SECS);
        assert_eq!(s.cef_renderer_limit, 1);
    }

    #[test]
    fn save_load_roundtrip_is_durable_and_clamped() {
        let storage = Storage::open_in_memory().unwrap();
        let s = Settings {
            default_engine: EnginePreference::WebKit,
            tab_sleep_secs: 120,
            max_awake_background: 99, // must be clamped on save
            cef_renderer_limit: 99,
            extension_dirs: vec!["/tmp/ext".to_string()],
            extensions_enabled: true,
            ..Settings::default()
        };
        s.save(&storage).unwrap();

        let loaded = Settings::load_persisted(&storage);
        assert_eq!(loaded.default_engine, EnginePreference::WebKit);
        assert_eq!(loaded.tab_sleep_secs, 120);
        assert_eq!(loaded.max_awake_background, MAX_AWAKE_BACKGROUND);
        assert_eq!(loaded.cef_renderer_limit, MAX_CEF_RENDERER_LIMIT);
        assert_eq!(loaded.extension_dirs, vec!["/tmp/ext".to_string()]);
        assert!(loaded.extensions_enabled);
    }

    #[test]
    fn corrupt_stored_values_fall_back() {
        let storage = Storage::open_in_memory().unwrap();
        storage
            .set_setting("tab_sleep_secs", "not-a-number")
            .unwrap();
        storage.set_setting("cef_renderer_limit", "999").unwrap();
        storage.set_setting("default_engine", "gecko").unwrap();
        storage.set_setting("chrome_profile", "   ").unwrap();
        let loaded = Settings::load_persisted(&storage);
        assert_eq!(loaded.tab_sleep_secs, 300);
        assert_eq!(loaded.cef_renderer_limit, MAX_CEF_RENDERER_LIMIT);
        assert_eq!(loaded.default_engine, EnginePreference::Auto);
        assert_eq!(loaded.chrome_profile, DEFAULT_CHROME_PROFILE);
    }

    #[test]
    fn env_overrides_apply_but_stay_capped() {
        let mut s = Settings::default();
        s.apply_env(|name| match name {
            ENV_TAB_SLEEP_SECS => Some("60".to_string()),
            ENV_CEF_RENDERER_LIMIT => Some("8".to_string()),
            ENV_MAX_AWAKE_BG => Some("bogus".to_string()),
            _ => None,
        });
        s.sanitize();
        assert_eq!(s.tab_sleep_secs, 60);
        assert_eq!(s.cef_renderer_limit, MAX_CEF_RENDERER_LIMIT);
        assert_eq!(
            s.max_awake_background, 4,
            "unparsable env keeps persisted value"
        );
    }

    fn ext_fixture(tag: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("shadow-ext-settings-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // Deterministic modes regardless of the test runner's umask
            // (group-writable fixtures would trip the warning path).
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        std::fs::write(
            dir.join("manifest.json"),
            r#"{"manifest_version":3,"name":"Fixture","version":"1.0"}"#,
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(
                dir.join("manifest.json"),
                std::fs::Permissions::from_mode(0o644),
            )
            .unwrap();
        }
        dir
    }

    #[test]
    fn env_extension_dirs_never_auto_enable_unconsented() {
        // Audit F6 regression: env naming a (valid!) directory must not
        // flip extensions on — that is unconsented third-party code.
        let dir = ext_fixture("unconsented");
        let dir_s = dir.to_string_lossy().into_owned();
        let mut s = Settings::default();
        let report = s.apply_env(|name| match name {
            ENV_EXTENSION_DIRS => Some(dir_s.clone()),
            _ => None,
        });
        s.sanitize();
        assert!(!s.extensions_enabled, "env dirs alone must not enable");
        assert_eq!(s.extension_dirs, vec![dir_s.clone()]);
        assert_eq!(report.unconsented_env_dirs, vec![dir_s]);
        assert!(report.checks[0].is_valid());
        assert!(
            report
                .warning_lines()
                .iter()
                .any(|l| l.contains("chưa được đồng ý")),
            "report must warn: {:?}",
            report.warning_lines()
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn explicit_env_consent_enables_only_valid_dirs() {
        let good = ext_fixture("consented-good");
        let good_s = good.to_string_lossy().into_owned();
        let mut s = Settings::default();
        let report = s.apply_env(|name| match name {
            ENV_EXTENSION_DIRS => Some(format!("{good_s}:/nonexistent/ext-xyz:relative/ext")),
            ENV_EXTENSIONS_ENABLED => Some("1".to_string()),
            _ => None,
        });
        s.sanitize();
        assert!(report.explicit_env_consent);
        assert!(s.extensions_enabled);
        // Invalid entries dropped from the effective set, with reasons.
        assert_eq!(s.extension_dirs, vec![good_s]);
        assert_eq!(report.checks.len(), 3);
        assert_eq!(report.checks.iter().filter(|c| !c.is_valid()).count(), 2);
        assert!(!report.warning_lines().is_empty());
        std::fs::remove_dir_all(&good).unwrap();

        // Consent with nothing valid left turns extensions back off.
        let mut s = Settings::default();
        let report = s.apply_env(|name| match name {
            ENV_EXTENSION_DIRS => Some("/nonexistent/ext-xyz".to_string()),
            ENV_EXTENSIONS_ENABLED => Some("true".to_string()),
            _ => None,
        });
        s.sanitize();
        assert!(!s.extensions_enabled);
        assert!(s.extension_dirs.is_empty());
        assert!(!report.is_clean());
    }

    #[test]
    fn already_consented_persisted_set_survives_env_but_new_dir_holds_back() {
        let known = ext_fixture("known");
        let known_s = known.to_string_lossy().into_owned();
        let stranger = ext_fixture("stranger");
        let stranger_s = stranger.to_string_lossy().into_owned();

        // Same set the user already enabled: stays enabled, no warning.
        let mut s = Settings {
            extension_dirs: vec![known_s.clone()],
            extensions_enabled: true,
            ..Settings::default()
        };
        let report = s.apply_env(|name| match name {
            ENV_EXTENSION_DIRS => Some(known_s.clone()),
            _ => None,
        });
        assert!(s.extensions_enabled);
        assert!(report.unconsented_env_dirs.is_empty());
        assert!(report.is_clean(), "{:?}", report.lines());

        // Adding one new directory via env holds the whole set back.
        let mut s = Settings {
            extension_dirs: vec![known_s.clone()],
            extensions_enabled: true,
            ..Settings::default()
        };
        let report = s.apply_env(|name| match name {
            ENV_EXTENSION_DIRS => Some(format!("{known_s}:{stranger_s}")),
            _ => None,
        });
        assert!(!s.extensions_enabled);
        assert_eq!(report.unconsented_env_dirs, vec![stranger_s]);

        // Explicit =0 forces off even for the consented set; a garbage
        // flag is not consent and is reported.
        let mut s = Settings {
            extension_dirs: vec![known_s.clone()],
            extensions_enabled: true,
            ..Settings::default()
        };
        s.apply_env(|name| match name {
            ENV_EXTENSIONS_ENABLED => Some("0".to_string()),
            _ => None,
        });
        assert!(!s.extensions_enabled);

        let mut s = Settings::default();
        let report = s.apply_env(|name| match name {
            ENV_EXTENSION_DIRS => Some(known_s.clone()),
            ENV_EXTENSIONS_ENABLED => Some("sure-why-not".to_string()),
            _ => None,
        });
        assert!(
            !s.extensions_enabled,
            "garbage consent flag must not enable"
        );
        assert!(report
            .warnings
            .iter()
            .any(|w| w.contains(ENV_EXTENSIONS_ENABLED)));
        std::fs::remove_dir_all(&known).unwrap();
        std::fs::remove_dir_all(&stranger).unwrap();
    }

    #[test]
    fn persisted_enabled_but_invalid_dir_is_dropped_at_load_env_stage() {
        // No env at all: a persisted-enabled directory that no longer
        // validates must not reach the engine.
        let mut s = Settings {
            extension_dirs: vec!["/nonexistent/ext-xyz".to_string()],
            extensions_enabled: true,
            ..Settings::default()
        };
        let report = s.apply_env(|_| None);
        s.sanitize();
        assert!(!s.extensions_enabled);
        assert!(s.extension_dirs.is_empty());
        assert!(!report.warning_lines().is_empty());

        // Disabled set is preserved for fixing, problems only reported.
        let mut s = Settings {
            extension_dirs: vec!["/nonexistent/ext-xyz".to_string()],
            extensions_enabled: false,
            ..Settings::default()
        };
        let report = s.apply_env(|_| None);
        assert_eq!(s.extension_dirs, vec!["/nonexistent/ext-xyz".to_string()]);
        assert!(!report.checks[0].is_valid());
    }

    #[test]
    fn env_extension_dirs_dedupe_and_cap() {
        let dir = ext_fixture("dedupe");
        let dir_s = dir.to_string_lossy().into_owned();
        let many = std::iter::repeat(dir_s.clone())
            .take(3)
            .collect::<Vec<_>>()
            .join(":");
        let mut s = Settings::default();
        let report = s.apply_env(|name| match name {
            ENV_EXTENSION_DIRS => Some(many.clone()),
            _ => None,
        });
        assert_eq!(s.extension_dirs, vec![dir_s]);
        assert_eq!(
            report
                .warnings
                .iter()
                .filter(|w| w.contains("trùng lặp"))
                .count(),
            2
        );
        std::fs::remove_dir_all(&dir).unwrap();

        let over_cap = (0..MAX_EXTENSION_DIRS + 5)
            .map(|i| format!("/nonexistent/ext-{i}"))
            .collect::<Vec<_>>()
            .join(":");
        let mut s = Settings::default();
        let report = s.apply_env(|name| match name {
            ENV_EXTENSION_DIRS => Some(over_cap.clone()),
            _ => None,
        });
        assert_eq!(s.extension_dirs.len(), MAX_EXTENSION_DIRS);
        assert!(report.warnings.iter().any(|w| w.contains("chỉ giữ")));
    }
}
