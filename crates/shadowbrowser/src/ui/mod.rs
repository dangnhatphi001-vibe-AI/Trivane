//! GTK3 / WebKitGTK user interface for Trivane.

pub mod app;
pub mod bookmark_bar;
pub mod dialogs;
pub mod home;
pub mod icons;
pub mod servo_worker;
pub mod style;
pub mod viewport;

use gtk::prelude::*;
use shadow_core::settings::ThemePreference;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// Light override sheet (`docs/THEME-DESIGN.md` phase 1): colour-only
/// overrides layered over the dark base sheet, the command palette
/// (+10) and the settings dialog (+1). Dark stays byte-identical —
/// going back to dark is just removing this provider. Embedded with
/// `include_str!` so the shipped binary never depends on the docs
/// tree at runtime and the sheet has exactly one source of truth.
const CSS_LIGHT: &str = include_str!("../../../../docs/theme-proposal.css");

/// No-motion override, added at the highest priority while
/// `gtk-enable-animations` is off. GTK3 has no
/// `@media (prefers-reduced-motion)` and does not reliably stop CSS
/// transitions for that setting, so the setting is read in code
/// (see [`ThemeProviders::apply_motion`]).
const CSS_NO_MOTION: &str = "* { transition-duration: 0ms; transition-delay: 0ms; }";

const LIGHT_PRIORITY: u32 = gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 20;
const NO_MOTION_PRIORITY: u32 = gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 30;

/// Live theme/motion providers for the default screen.
///
/// Providers are added/removed on the screen (not a class on the
/// window) so popovers, menus, tooltips and dialogs — separate
/// toplevels — follow the theme too.
struct ThemeProviders {
    light: gtk::CssProvider,
    /// False when the light sheet failed to parse: stay dark and say
    /// so on stderr instead of failing startup over a stylesheet.
    light_ok: bool,
    light_on: Cell<bool>,
    no_motion: gtk::CssProvider,
    no_motion_on: Cell<bool>,
    /// Last preference applied; `apply_settings` pushes changes
    /// through the `theme_sink` installed in [`run`], so a
    /// settings-dialog change applies live without polling.
    pref: Cell<ThemePreference>,
    /// Current desktop dark-mode reading for `System` (see
    /// [`ThemeProviders::note_system_change`]).
    system_dark: Cell<bool>,
    /// Last `gtk-application-prefer-dark-theme` value *we* set, so
    /// the notify handler can tell our own mirroring apart from the
    /// desktop changing it under us.
    prefer_dark_set: Cell<Option<bool>>,
    last_theme_name: RefCell<Option<String>>,
}

/// A GTK theme name that itself says "dark" (`Yaru-dark`, …). Note
/// `Adwaita-dark` never reaches here as-is: GTK normalises it to
/// theme `Adwaita` + dark variant, which surfaces as
/// `gtk-application-prefer-dark-theme = true` instead — both signals
/// are read in [`ThemeProviders::new`].
fn theme_name_is_dark(name: &str) -> bool {
    let name = name.trim().to_ascii_lowercase();
    name == "dark" || name.ends_with("-dark") || name.ends_with("_dark")
}

impl ThemeProviders {
    fn new() -> Self {
        let light = gtk::CssProvider::new();
        let light_ok = match light.load_from_data(CSS_LIGHT.as_bytes()) {
            Ok(()) => true,
            Err(e) => {
                eprintln!("shadowbrowser: không nạp được CSS sáng, giữ theme tối: {e}");
                false
            }
        };
        let no_motion = gtk::CssProvider::new();
        if let Err(e) = no_motion.load_from_data(CSS_NO_MOTION.as_bytes()) {
            eprintln!("shadowbrowser: không nạp được CSS no-motion: {e}");
        }
        // Desktop reading, taken before `apply` mirrors anything into
        // GtkSettings: dark if the theme name says so OR the desktop
        // already asked for the dark variant. No XDG portal dependency
        // in this build; this is the documented GTK3 fallback. An
        // entirely unknown desktop keeps the shipped dark look.
        let (system_dark, theme_name) = match gtk::Settings::default() {
            Some(s) => {
                let name = s.gtk_theme_name().map(|n| n.to_string());
                let dark = s.is_gtk_application_prefer_dark_theme()
                    || name.as_deref().is_some_and(theme_name_is_dark)
                    || name.as_deref().is_none_or(|n| n.trim().is_empty());
                (dark, name)
            }
            None => (true, None),
        };
        Self {
            light,
            light_ok,
            light_on: Cell::new(false),
            no_motion,
            no_motion_on: Cell::new(false),
            pref: Cell::new(ThemePreference::Dark),
            system_dark: Cell::new(system_dark),
            prefer_dark_set: Cell::new(None),
            last_theme_name: RefCell::new(theme_name),
        }
    }

    /// The desktop changed its scheme while running. Update the
    /// `System` reading and re-apply the current preference: for
    /// `System` that flips the chrome, for a pinned scheme it just
    /// restores the `prefer-dark` mirror the desktop overwrote.
    fn note_system_change(&self, system_dark: bool) {
        self.system_dark.set(system_dark);
        self.apply(self.pref.get());
    }

    /// Apply `pref` now: toggle the light provider and mirror the
    /// resolved scheme into `gtk-application-prefer-dark-theme` so
    /// native GTK widgets (file chooser, system menus) match.
    fn apply(&self, pref: ThemePreference) {
        self.pref.set(pref);
        let dark = pref.is_dark(self.system_dark.get());
        if let Some(settings) = gtk::Settings::default() {
            // Record before setting: the notify this triggers must be
            // recognised as ours, not as a desktop scheme change.
            self.prefer_dark_set.set(Some(dark));
            settings.set_gtk_application_prefer_dark_theme(dark);
        }
        let want_light = !dark && self.light_ok;
        if want_light == self.light_on.get() {
            return;
        }
        if let Some(screen) = gtk::gdk::Screen::default() {
            if want_light {
                gtk::StyleContext::add_provider_for_screen(&screen, &self.light, LIGHT_PRIORITY);
            } else {
                gtk::StyleContext::remove_provider_for_screen(&screen, &self.light);
            }
            self.light_on.set(want_light);
        }
    }

    /// Honour `gtk-enable-animations` in both directions: the CSS
    /// sheet kills paint transitions. The toast revealer is NOT
    /// touched here — it never animates in either mode, and
    /// `harden_toast` (`ui/app/tabs.rs`) is the single source of
    /// truth for its transition type/duration (None/0). `:active`
    /// feedback is already 0ms in the base sheet, so press feel does
    /// not change.
    fn apply_motion(&self, animations: bool) {
        let want_no_motion = !animations;
        if want_no_motion == self.no_motion_on.get() {
            return;
        }
        if let Some(screen) = gtk::gdk::Screen::default() {
            if want_no_motion {
                gtk::StyleContext::add_provider_for_screen(
                    &screen,
                    &self.no_motion,
                    NO_MOTION_PRIORITY,
                );
            } else {
                gtk::StyleContext::remove_provider_for_screen(&screen, &self.no_motion);
            }
            self.no_motion_on.set(want_no_motion);
        }
    }
}

fn animations_enabled() -> bool {
    gtk::Settings::default()
        .map(|s| s.is_gtk_enable_animations())
        .unwrap_or(true)
}

/// Start the graphical browser. `initial_url` may be `shadow://home` (default)
/// or any URL to open in the first tab.
pub fn run(initial_url: Option<String>) -> Result<(), String> {
    // Pin the shell identity before GTK creates any toplevel: Wayland
    // app_id / X11 WM_CLASS must match shadowbrowser.desktop
    // (StartupWMClass=shadowbrowser) so GNOME groups every Trivane
    // window under the Trivane dock icon instead of spawning a
    // separate generic/Chromium entry when an engine starts.
    gtk::glib::set_prgname(Some("shadowbrowser"));
    gtk::glib::set_application_name("Trivane");
    if gtk::init().is_err() {
        return Err(
            "không khởi tạo được GTK — cần môi trường đồ hoạ (DISPLAY hoặc WAYLAND_DISPLAY)"
                .to_string(),
        );
    }
    let provider = gtk::CssProvider::new();
    provider
        .load_from_data(style::CSS.as_bytes())
        .map_err(|e| format!("không nạp được CSS: {e}"))?;
    if let Some(screen) = gtk::gdk::Screen::default() {
        gtk::StyleContext::add_provider_for_screen(
            &screen,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }

    // Theme/motion providers layer over the base sheet above. The
    // preference comes from persisted settings (default Dark, env
    // `SHADOW_THEME` overrides per run) and is applied before
    // `build_ui` so the first paint is already the right scheme.
    let theme = Rc::new(ThemeProviders::new());
    let mut app = app::App::new(initial_url)?;
    theme.apply(app.settings.theme);
    // Push-based theme updates: `apply_settings` calls this sink on
    // a theme change, replacing the old 500 ms poll of
    // `settings.theme` (a permanent idle wakeup).
    {
        let theme_sink = Rc::clone(&theme);
        app.theme_sink = Some(Rc::new(move |pref| theme_sink.apply(pref)));
    }
    let rc = Rc::new(RefCell::new(app));
    {
        let mut a = rc.borrow_mut();
        a.build_ui(&rc);
    }
    theme.apply_motion(animations_enabled());

    if let Some(settings) = gtk::Settings::default() {
        // Desktop switched scheme while running. Two signals, because
        // desktops expose it two ways: a `-dark` theme name, and/or
        // the dark-variant flag (GNOME/Adwaita). Only `System`
        // follows the result; a pinned scheme just gets its
        // `prefer-dark` mirror restored (see `note_system_change`).
        let theme_name = Rc::clone(&theme);
        settings.connect_gtk_theme_name_notify(move |s| {
            let name = s.gtk_theme_name().map(|n| n.to_string());
            let changed = *theme_name.last_theme_name.borrow() != name;
            *theme_name.last_theme_name.borrow_mut() = name.clone();
            if changed {
                if let Some(name) = name {
                    theme_name.note_system_change(theme_name_is_dark(&name));
                }
            }
        });
        let theme_variant = Rc::clone(&theme);
        settings.connect_gtk_application_prefer_dark_theme_notify(move |s| {
            let value = s.is_gtk_application_prefer_dark_theme();
            // Ignore the echo of our own mirroring in `apply`.
            if theme_variant.prefer_dark_set.get() != Some(value) {
                theme_variant.note_system_change(value);
            }
        });
        // Reduced-motion toggled in desktop settings: follow live,
        // both ways, no restart.
        let theme_motion = Rc::clone(&theme);
        settings.connect_gtk_enable_animations_notify(move |s| {
            theme_motion.apply_motion(s.is_gtk_enable_animations());
        });
    }

    // No theme poll: in-app theme changes arrive through the
    // `theme_sink` installed above (see `apply_settings`).

    gtk::main();
    // Best-effort cleanup after the main loop exits: stop the shared CEF
    // helper so no renderer process lingers.
    if let Ok(mut a) = rc.try_borrow_mut() {
        a.shutdown();
    }
    Ok(())
}

/// Format a Unix timestamp as local `YYYY-MM-DD HH:MM` without extra crates.
pub fn fmt_time(ts: i64) -> String {
    if ts <= 0 {
        return "—".to_string();
    }
    unsafe {
        let t = ts as libc::time_t;
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&t, &mut tm).is_null() {
            return ts.to_string();
        }
        let mut buf = [0u8; 32];
        let fmt = b"%Y-%m-%d %H:%M\0";
        let n = libc::strftime(
            buf.as_mut_ptr() as *mut libc::c_char,
            buf.len(),
            fmt.as_ptr() as *const libc::c_char,
            &tm,
        );
        let text = String::from_utf8_lossy(&buf[..n]).to_string();
        if text.is_empty() {
            "—".to_string()
        } else {
            text
        }
    }
}

/// Shorten a URL for display (strip scheme and trailing slash on the root).
pub fn truncate_chars(s: &str, max: usize) -> String {
    let cleaned: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if cleaned.chars().count() <= max {
        cleaned
    } else {
        let mut out: String = cleaned.chars().take(max.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

/// Shorten a URL for display (strip scheme, cap at 72 bytes).
///
/// Userinfo is removed first, before any truncation: a credential
/// embedded in the URL (`https://user:pass@host/`) must never reach
/// a label, tooltip, status bar or accessible name, and must not
/// survive just because it fell inside the kept prefix. Trimming
/// first also stops padding from defeating the strip (a leading
/// space would make the scheme unrecognisable to it).
pub fn display_url(url: &str) -> String {
    let stripped = shadow_core::url::strip_url_userinfo(url.trim());
    let trimmed = stripped
        .strip_prefix("https://")
        .or_else(|| stripped.strip_prefix("http://"))
        .unwrap_or(&stripped);
    if trimmed.len() > 72 {
        format!("{}…", &trimmed[..trimmed.floor_char_boundary(71)])
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::display_url;

    #[test]
    fn display_url_never_shows_userinfo() {
        assert_eq!(
            display_url("https://user:pass@example.com/path?q=1#frag"),
            "example.com/path?q=1#frag"
        );
        assert_eq!(display_url("http://user@example.com/"), "example.com/");
        assert_eq!(
            display_url("https://:pass@example.com:8443/"),
            "example.com:8443/"
        );
        // Padding must not defeat the strip.
        assert_eq!(
            display_url("  https://user:pass@example.com/  "),
            "example.com/"
        );
        // Uppercase scheme: no leak even though the lowercase
        // scheme-prefix strip does not apply.
        let shown = display_url("HTTPS://user:pass@Example.COM/");
        assert!(
            !shown.contains("user") && !shown.contains("pass"),
            "{shown}"
        );
        // Protocol-relative authority is stripped too.
        assert_eq!(display_url("//user:pass@example.com/x"), "//example.com/x");
    }

    #[test]
    fn display_url_keeps_non_userinfo_at_signs_and_clean_urls() {
        // '@' outside the authority is not userinfo.
        assert_eq!(
            display_url("https://example.com/@user?email=a@b.example#@x"),
            "example.com/@user?email=a@b.example#@x"
        );
        assert_eq!(display_url("https://example.com/"), "example.com/");
        assert_eq!(display_url("shadow://home"), "shadow://home");
        assert_eq!(display_url("about:blank"), "about:blank");
    }

    #[test]
    fn display_url_truncates_after_stripping() {
        let long = format!(
            "https://user:secretpassword@example.com/{}",
            "a".repeat(100)
        );
        let shown = display_url(&long);
        assert!(!shown.contains("secretpassword"), "{shown}");
        assert!(shown.starts_with("example.com/"), "{shown}");
        assert!(shown.ends_with('…'), "{shown}");
    }
}
