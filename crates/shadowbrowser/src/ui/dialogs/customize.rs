//! Chrome-style "Tùy chỉnh" (Customize) panel + the UI preferences it
//! and the settings page share.
//!
//! Preferences live in the existing storage settings KV under `ui.*`
//! keys (no shadow-core schema change, so they survive alongside the
//! core `Settings` fields and are wiped by "Đặt lại cài đặt"):
//!
//! * `ui.accent` — theme colour id (see [`ACCENTS`]); applied live as a
//!   CSS provider over the base/light sheets.
//! * `ui.home_background` — file name (not a path) of the copied
//!   new-tab background inside the profile data root
//!   (`ShadowPaths::discover().root`, next to `home-shortcuts.json`).
//!   The home page reads the `home-customize.json` contract file
//!   (wallpaper / show_shortcuts / shortcut_mode) that every
//!   [`UiPrefs::save`] rewrites, plus `home-wallpaper.<ext>`; it
//!   re-reads both on `Action::RefreshHome`.
//! * `ui.show_shortcuts` (`1`/`0`), `ui.shortcuts_source`
//!   (`mine`/`most_visited`) — read by the home page on refresh.
//! * `ui.show_bookmark_bar` (`1`/`0`) — applied by
//!   `App::refresh_bookmark_bar`.
//! * `ui.search_engine` — id in [`SEARCH_ENGINES`]; the omnibox reads
//!   its template for suggestions and Enter-to-search.
//! * `ui.startup` (`restore`/`home`/`page`) + `ui.startup_page` —
//!   read once in `App::new` before session restore.
//! * `gpu_acceleration_enabled` (`1`/`0`, default `1`) — the GPU
//!   toggle; engine flag wiring reads this key at launch.
//! * `ui.memory_saver` (`off`/`moderate`/`balanced`/`maximum`) —
//!   preset label for the tab-sleep ceilings in core `Settings`.
//! * `ui.download_dir`, `ui.download_ask`, `ui.download_show_done`,
//!   `ui.language`, `ui.block_third_party_cookies`,
//!   `ui.offer_save_password` — persisted choices whose engine-side
//!   wiring does not exist yet; the settings UI says so instead of
//!   pretending they already take effect.
//! * `ui.font_size` (`small`/`medium`/`large`), `ui.reduced_motion`
//!   (`1`/`0`) — applied live through the same CSS provider.
//!
//! Everything in the panel applies immediately (Chrome behaviour):
//! theme through `Action::SetTheme`, the rest by writing the KV,
//! re-applying the visual provider and sending
//! `Action::RefreshChromePrefs` (bookmark bar + home refresh).

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Weak;

use gtk::prelude::*;
use gtk::Align;

use shadow_core::paths::ShadowPaths;
use shadow_core::settings::ThemePreference;
use shadow_core::storage::Storage;

use super::{dialog_body, dialog_sub, dialog_title, make_dialog, muted};
use crate::ui::app::{send, Action, App};

pub(crate) const KEY_ACCENT: &str = "ui.accent";
pub(crate) const KEY_HOME_BACKGROUND: &str = "ui.home_background";
pub(crate) const KEY_SHOW_SHORTCUTS: &str = "ui.show_shortcuts";
pub(crate) const KEY_SHORTCUTS_SOURCE: &str = "ui.shortcuts_source";
pub(crate) const KEY_SHOW_BOOKMARK_BAR: &str = "ui.show_bookmark_bar";
pub(crate) const KEY_SEARCH_ENGINE: &str = "ui.search_engine";
pub(crate) const KEY_STARTUP: &str = "ui.startup";
pub(crate) const KEY_STARTUP_PAGE: &str = "ui.startup_page";
pub(crate) const KEY_LANGUAGE: &str = "ui.language";
pub(crate) const KEY_DOWNLOAD_DIR: &str = "ui.download_dir";
pub(crate) const KEY_DOWNLOAD_ASK: &str = "ui.download_ask";
pub(crate) const KEY_DOWNLOAD_SHOW_DONE: &str = "ui.download_show_done";
pub(crate) const KEY_MEMORY_SAVER: &str = "ui.memory_saver";
pub(crate) const KEY_FONT_SIZE: &str = "ui.font_size";
pub(crate) const KEY_REDUCED_MOTION: &str = "ui.reduced_motion";
pub(crate) const KEY_FRAME_PACING: &str = "ui.frame_pacing";
/// GPU toggle. Coordinator/engine wiring: read this key at launch;
/// `1` (default) = hardware acceleration on, `0` = off.
pub(crate) const KEY_HARDWARE_ACCELERATION: &str = "gpu_acceleration_enabled";
pub(crate) const KEY_BLOCK_3P_COOKIES: &str = "ui.block_third_party_cookies";
pub(crate) const KEY_OFFER_SAVE_PASSWORD: &str = "ui.offer_save_password";

const ALL_KEYS: [&str; 18] = [
    KEY_ACCENT,
    KEY_HOME_BACKGROUND,
    KEY_SHOW_SHORTCUTS,
    KEY_SHORTCUTS_SOURCE,
    KEY_SHOW_BOOKMARK_BAR,
    KEY_SEARCH_ENGINE,
    KEY_STARTUP,
    KEY_STARTUP_PAGE,
    KEY_LANGUAGE,
    KEY_DOWNLOAD_DIR,
    KEY_DOWNLOAD_ASK,
    KEY_DOWNLOAD_SHOW_DONE,
    KEY_MEMORY_SAVER,
    KEY_FONT_SIZE,
    KEY_REDUCED_MOTION,
    KEY_HARDWARE_ACCELERATION,
    KEY_BLOCK_3P_COOKIES,
    KEY_OFFER_SAVE_PASSWORD,
];

/// (id, label, hex, on-accent hex). `default` keeps the button-set
/// palette untouched (no accent CSS at all).
pub(crate) const ACCENTS: [(&str, &str, Option<(&str, &str)>); 8] = [
    ("default", "Mặc định", None),
    ("blue", "Xanh Chrome", Some(("#8ab4f8", "#202124"))),
    ("purple", "Tím", Some(("#a78bfa", "#202124"))),
    ("green", "Xanh lá", Some(("#81c995", "#202124"))),
    ("orange", "Cam", Some(("#f9ab78", "#202124"))),
    ("pink", "Hồng", Some(("#f28b82", "#202124"))),
    ("yellow", "Vàng", Some(("#fdd663", "#202124"))),
    ("teal", "Xanh ngọc", Some(("#78d9ec", "#202124"))),
];

/// (id, label, search template with `%s`).
/// Google is the shipped default (PhiShadow 22/12/2026); the choice
/// persists under `ui.search_engine` for the omnibox wiring.
pub(crate) const SEARCH_ENGINES: [(&str, &str, &str); 5] = [
    ("google", "Google", "https://www.google.com/search?q=%s"),
    ("duckduckgo", "DuckDuckGo", "https://duckduckgo.com/?q=%s"),
    ("bing", "Bing", "https://www.bing.com/search?q=%s"),
    (
        "brave",
        "Brave Search",
        "https://search.brave.com/search?q=%s",
    ),
    ("yandex", "Yandex", "https://yandex.com/search/?text=%s"),
];

pub(crate) fn search_template(id: &str) -> &'static str {
    SEARCH_ENGINES
        .iter()
        .find(|(eid, _, _)| *eid == id)
        .map(|(_, _, t)| *t)
        .unwrap_or(SEARCH_ENGINES[0].2)
}

/// Memory-saver preset → (tab_sleep_secs, max_awake_background),
/// inside the core hard caps (<= 300 s, <= 4 awake).
pub(crate) fn memory_saver_preset(id: &str) -> Option<(i64, usize)> {
    match id {
        "off" => Some((300, 4)),
        "moderate" => Some((300, 4)),
        "balanced" => Some((120, 2)),
        "maximum" => Some((60, 1)),
        _ => None,
    }
}

#[derive(Clone, Debug)]
pub(crate) struct UiPrefs {
    pub accent: String,
    pub home_background: Option<String>,
    pub show_shortcuts: bool,
    pub shortcuts_source: String,
    pub show_bookmark_bar: bool,
    pub search_engine: String,
    pub startup: String,
    pub startup_page: String,
    pub language: String,
    pub download_dir: String,
    pub download_ask: bool,
    pub download_show_done: bool,
    pub memory_saver: String,
    pub font_size: String,
    pub reduced_motion: bool,
    pub frame_pacing: String,
    pub hardware_acceleration: bool,
    pub block_third_party_cookies: bool,
    pub offer_save_password: bool,
}

impl Default for UiPrefs {
    fn default() -> Self {
        Self {
            accent: "default".into(),
            home_background: None,
            show_shortcuts: true,
            shortcuts_source: "mine".into(),
            show_bookmark_bar: true,
            search_engine: "google".into(),
            startup: "restore".into(),
            startup_page: String::new(),
            language: "vi".into(),
            download_dir: String::new(),
            download_ask: false,
            download_show_done: true,
            memory_saver: "moderate".into(),
            font_size: "medium".into(),
            reduced_motion: false,
            frame_pacing: "auto".into(),
            hardware_acceleration: true,
            block_third_party_cookies: false,
            offer_save_password: true,
        }
    }
}

fn get(storage: &Storage, key: &str) -> Option<String> {
    storage.get_setting(key).ok().flatten()
}

fn get_bool(storage: &Storage, key: &str, default: bool) -> bool {
    match get(storage, key).as_deref() {
        Some("1") | Some("true") => true,
        Some("0") | Some("false") => false,
        _ => default,
    }
}

impl UiPrefs {
    pub(crate) fn load(storage: &Storage) -> Self {
        let d = Self::default();
        Self {
            accent: get(storage, KEY_ACCENT).unwrap_or(d.accent),
            home_background: get(storage, KEY_HOME_BACKGROUND).filter(|s| !s.trim().is_empty()),
            show_shortcuts: get_bool(storage, KEY_SHOW_SHORTCUTS, d.show_shortcuts),
            shortcuts_source: get(storage, KEY_SHORTCUTS_SOURCE).unwrap_or(d.shortcuts_source),
            show_bookmark_bar: get_bool(storage, KEY_SHOW_BOOKMARK_BAR, d.show_bookmark_bar),
            search_engine: get(storage, KEY_SEARCH_ENGINE).unwrap_or(d.search_engine),
            startup: get(storage, KEY_STARTUP).unwrap_or(d.startup),
            startup_page: get(storage, KEY_STARTUP_PAGE).unwrap_or_default(),
            language: get(storage, KEY_LANGUAGE).unwrap_or(d.language),
            download_dir: get(storage, KEY_DOWNLOAD_DIR).unwrap_or_default(),
            download_ask: get_bool(storage, KEY_DOWNLOAD_ASK, d.download_ask),
            download_show_done: get_bool(storage, KEY_DOWNLOAD_SHOW_DONE, d.download_show_done),
            memory_saver: get(storage, KEY_MEMORY_SAVER).unwrap_or(d.memory_saver),
            font_size: get(storage, KEY_FONT_SIZE).unwrap_or(d.font_size),
            reduced_motion: get_bool(storage, KEY_REDUCED_MOTION, d.reduced_motion),
            frame_pacing: get(storage, KEY_FRAME_PACING).unwrap_or(d.frame_pacing),
            hardware_acceleration: get_bool(
                storage,
                KEY_HARDWARE_ACCELERATION,
                d.hardware_acceleration,
            ),
            block_third_party_cookies: get_bool(
                storage,
                KEY_BLOCK_3P_COOKIES,
                d.block_third_party_cookies,
            ),
            offer_save_password: get_bool(storage, KEY_OFFER_SAVE_PASSWORD, d.offer_save_password),
        }
    }

    pub(crate) fn save(&self, storage: &Storage) -> Result<(), String> {
        let b = |v: bool| if v { "1" } else { "0" };
        let pairs: [(&str, &str); 18] = [
            (KEY_ACCENT, &self.accent),
            (KEY_SHOW_SHORTCUTS, b(self.show_shortcuts)),
            (KEY_SHORTCUTS_SOURCE, &self.shortcuts_source),
            (KEY_SHOW_BOOKMARK_BAR, b(self.show_bookmark_bar)),
            (KEY_SEARCH_ENGINE, &self.search_engine),
            (KEY_STARTUP, &self.startup),
            (KEY_STARTUP_PAGE, &self.startup_page),
            (KEY_LANGUAGE, &self.language),
            (KEY_DOWNLOAD_DIR, &self.download_dir),
            (KEY_DOWNLOAD_ASK, b(self.download_ask)),
            (KEY_DOWNLOAD_SHOW_DONE, b(self.download_show_done)),
            (KEY_MEMORY_SAVER, &self.memory_saver),
            (KEY_FONT_SIZE, &self.font_size),
            (KEY_REDUCED_MOTION, b(self.reduced_motion)),
            (KEY_FRAME_PACING, &self.frame_pacing),
            (KEY_HARDWARE_ACCELERATION, b(self.hardware_acceleration)),
            (KEY_BLOCK_3P_COOKIES, b(self.block_third_party_cookies)),
            (KEY_OFFER_SAVE_PASSWORD, b(self.offer_save_password)),
        ];
        storage
            .set_settings(&pairs)
            .map_err(|e| format!("không lưu được tuỳ chọn giao diện: {e}"))?;
        match &self.home_background {
            Some(name) => storage
                .set_setting(KEY_HOME_BACKGROUND, name)
                .map_err(|e| e.to_string())?,
            None => {
                storage
                    .delete_setting(KEY_HOME_BACKGROUND)
                    .map_err(|e| e.to_string())?;
            }
        }
        self.write_home_contract();
        Ok(())
    }

    /// Mirror wallpaper/shortcut choices into `home-customize.json`,
    /// the contract file the home page re-reads on every refresh.
    /// Best-effort: the KV above stays the source of truth here.
    fn write_home_contract(&self) {
        let wallpaper = match &self.home_background {
            Some(name) => format!("\"{name}\""),
            None => "null".to_string(),
        };
        let json = format!(
            "{{\"version\":1,\"wallpaper\":{wallpaper},\"show_shortcuts\":{},\"shortcut_mode\":\"{}\"}}",
            self.show_shortcuts, self.shortcuts_source
        );
        let root = profile_root();
        if std::fs::create_dir_all(&root).is_ok() {
            let tmp = root.join(".home-customize.json.tmp");
            if std::fs::write(&tmp, json).is_ok() {
                let _ = std::fs::rename(&tmp, root.join("home-customize.json"));
            }
        }
    }

    /// Wipe every `ui.*` key (reset-settings). The copied background
    /// file is removed by the caller via [`remove_home_background`].
    pub(crate) fn reset(storage: &Storage) {
        let _ = storage.delete_settings(&ALL_KEYS);
        let _ = std::fs::remove_file(profile_root().join("home-customize.json"));
    }
}

// ------------------------------------------------------- home background

const BACKGROUND_EXTS: [&str; 4] = ["png", "jpg", "jpeg", "webp"];
const MAX_BACKGROUND_BYTES: u64 = 25 * 1024 * 1024;

/// Profile data root — the same directory that holds
/// `home-shortcuts.json` and the database, so the background travels
/// with the profile (and `SHADOW_HOME` overrides apply).
pub(crate) fn profile_root() -> PathBuf {
    ShadowPaths::discover().root
}

pub(crate) fn background_path(file_name: &str) -> PathBuf {
    // Only ever a bare file name we wrote; strip any directory part a
    // hand-edited KV value might smuggle in.
    let name = Path::new(file_name)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    profile_root().join(name)
}

/// Copy `src` into the profile as `home-background.<ext>` and return
/// the stored file name. Validates extension and size first; the copy
/// goes through a temp file + rename so a failed copy never leaves a
/// half-written background behind.
pub(crate) fn install_home_background(src: &Path) -> Result<String, String> {
    let ext = src
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if !BACKGROUND_EXTS.contains(&ext.as_str()) {
        return Err(format!(
            "Định dạng .{ext} chưa hỗ trợ — chọn ảnh PNG, JPG hoặc WebP."
        ));
    }
    let meta = std::fs::metadata(src).map_err(|e| format!("Không đọc được ảnh: {e}"))?;
    if !meta.is_file() {
        return Err("Đường dẫn đã chọn không phải một file ảnh.".into());
    }
    if meta.len() > MAX_BACKGROUND_BYTES {
        return Err(format!(
            "Ảnh nặng {:.1} MB, vượt trần 25 MB cho ảnh nền.",
            meta.len() as f64 / 1_048_576.0
        ));
    }
    let root = profile_root();
    std::fs::create_dir_all(&root).map_err(|e| format!("Không tạo được thư mục hồ sơ: {e}"))?;
    let name = format!("home-wallpaper.{ext}");
    let tmp = root.join(format!(".{name}.tmp"));
    std::fs::copy(src, &tmp).map_err(|e| format!("Không sao chép được ảnh vào hồ sơ: {e}"))?;
    std::fs::rename(&tmp, root.join(&name))
        .map_err(|e| format!("Không đặt được ảnh nền vào hồ sơ: {e}"))?;
    // Drop a previous background stored under a different extension.
    for other in BACKGROUND_EXTS {
        if other != ext {
            let _ = std::fs::remove_file(root.join(format!("home-wallpaper.{other}")));
        }
    }
    Ok(name)
}

pub(crate) fn remove_home_background(file_name: Option<&str>) {
    if let Some(name) = file_name {
        let _ = std::fs::remove_file(background_path(name));
    }
    for ext in BACKGROUND_EXTS {
        let _ = std::fs::remove_file(profile_root().join(format!("home-wallpaper.{ext}")));
    }
}

// ---------------------------------------------------------- visual apply

thread_local! {
    static VISUAL_PROVIDER: RefCell<Option<gtk::CssProvider>> = const { RefCell::new(None) };
}

/// CSS for the current visual prefs (accent, home background, font
/// size, reduced motion). Pure so it is unit-testable without GTK.
pub(crate) fn visual_css(prefs: &UiPrefs) -> String {
    let mut css = String::new();
    if let Some((_, _, Some((hex, on)))) = ACCENTS.iter().find(|(id, _, _)| *id == prefs.accent) {
        css.push_str(&format!(
            ".btn-primary {{ background-color: {hex}; background-image: none; border-color: {hex}; color: {on}; }}\n\
             .btn-primary:hover {{ background-color: {hex}; border-color: {hex}; color: {on}; }}\n\
             .loading-bar progress {{ background-color: {hex}; }}\n\
             selection {{ background-color: {hex}; color: {on}; }}\n\
             .addr-entry:focus, .home .home-search:focus {{ border-color: {hex}; }}\n\
             switch:checked, .sbset-switch:checked {{ background-color: {hex}; border-color: {hex}; }}\n\
             .tab.active {{ box-shadow: inset 0 2px 0 {hex}; }}\n\
             .sidebar-row.active {{ box-shadow: inset 3px 0 0 {hex}; }}\n"
        ));
    }
    // Home background is applied by the home page itself from the
    // home-customize.json contract (see write_home_contract).
    match prefs.font_size.as_str() {
        "small" => css.push_str("* { font-size: 12px; }\n"),
        "large" => css.push_str("* { font-size: 15px; }\n"),
        _ => {}
    }
    if prefs.reduced_motion {
        css.push_str("* { transition-duration: 0ms; transition-delay: 0ms; animation-duration: 0ms; animation-delay: 0ms; }\n");
    }
    css
}

/// (Re)install the visual-prefs CSS provider from persisted prefs.
/// Priority sits above the light sheet (+20) so the chosen accent and
/// background win in both schemes, below no-motion (+30).
pub(crate) fn apply_visual_prefs(storage: &Storage) {
    let prefs = UiPrefs::load(storage);
    let css = visual_css(&prefs);
    let Some(screen) = gtk::gdk::Screen::default() else {
        return;
    };
    VISUAL_PROVIDER.with(|slot| {
        let mut slot = slot.borrow_mut();
        if let Some(old) = slot.take() {
            gtk::StyleContext::remove_provider_for_screen(&screen, &old);
        }
        if css.trim().is_empty() {
            return;
        }
        let provider = gtk::CssProvider::new();
        if provider.load_from_data(css.as_bytes()).is_ok() {
            gtk::StyleContext::add_provider_for_screen(
                &screen,
                &provider,
                gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 25,
            );
            *slot = Some(provider);
        }
    });
}

// ------------------------------------------------------------- panel UI

const PANEL_CSS: &str = r#"
.sbcz-dialog { background-color: #303134; color: #e8eaed; }
.sbcz-card { background-color: #35363a; border: 1px solid rgba(255,255,255,0.08);
  border-radius: 16px; padding: 14px 16px; }
.sbcz-seg { background-color: #3c4043; background-image: none; border: 1px solid rgba(255,255,255,0.10);
  color: #bdc1c6; border-radius: 999px; padding: 7px 12px; font-weight: 600; }
.sbcz-seg:hover { background-color: #45494e; color: #ffffff; }
.sbcz-seg:checked { background-color: #e8eaed; color: #202124; border-color: #e8eaed; }
.sbcz-swatch { border-radius: 999px; min-width: 34px; min-height: 34px; padding: 0;
  border: 2px solid rgba(255,255,255,0.18); background-image: none; }
.sbcz-swatch:hover { border-color: rgba(255,255,255,0.55); }
.sbcz-swatch.sbcz-on { border-color: #ffffff; box-shadow: 0 0 0 2px rgba(255,255,255,0.35); }
.sbcz-switch { background-color: #5f6368; background-image: none; border-radius: 999px;
  min-width: 44px; min-height: 24px; padding: 2px; border: 1px solid rgba(255,255,255,0.12); }
.sbcz-switch slider { background-color: #bdc1c6; background-image: none; border: none;
  border-radius: 999px; min-width: 18px; min-height: 18px; }
.sbcz-switch:checked { background-color: #8ab4f8; border-color: #8ab4f8; }
.sbcz-switch:checked slider { background-color: #ffffff; }
"#;

fn with_app_storage<T>(weak: &Weak<RefCell<App>>, f: impl FnOnce(&Storage) -> T) -> Option<T> {
    let rc = weak.upgrade()?;
    let app = rc.try_borrow().ok()?;
    Some(f(&app.storage))
}

/// Persist one pref change, re-apply visuals, refresh home/bookmark
/// bar. Returns an error string for the panel status line.
fn update_prefs(
    weak: &Weak<RefCell<App>>,
    mutate: impl FnOnce(&mut UiPrefs),
) -> Result<(), String> {
    let result = with_app_storage(weak, |storage| {
        let mut prefs = UiPrefs::load(storage);
        mutate(&mut prefs);
        prefs.save(storage)?;
        apply_visual_prefs(storage);
        Ok::<(), String>(())
    });
    match result {
        Some(Ok(())) => {
            send(weak, Action::RefreshChromePrefs);
            Ok(())
        }
        Some(Err(e)) => Err(e),
        None => Err("Chưa truy cập được dữ liệu lúc này — thử lại sau ít giây.".into()),
    }
}

fn section(title: &str) -> (gtk::Box, gtk::Box) {
    let card = gtk::Box::new(gtk::Orientation::Vertical, 10);
    card.style_context().add_class("sbcz-card");
    let lbl = gtk::Label::new(Some(title));
    lbl.style_context().add_class("row-title");
    lbl.set_xalign(0.0);
    card.pack_start(&lbl, false, false, 0);
    let body = gtk::Box::new(gtk::Orientation::Vertical, 8);
    card.pack_start(&body, false, false, 0);
    (card, body)
}

fn switch_row(label: &str, active: bool) -> (gtk::Box, gtk::Switch) {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    let lbl = gtk::Label::new(Some(label));
    lbl.set_xalign(0.0);
    lbl.set_hexpand(true);
    lbl.set_line_wrap(true);
    row.pack_start(&lbl, true, true, 0);
    let sw = gtk::Switch::new();
    sw.set_active(active);
    sw.set_valign(Align::Center);
    sw.style_context().add_class("sbcz-switch");
    row.pack_end(&sw, false, false, 0);
    (row, sw)
}

/// Pick an image file; `None` when the user cancels.
pub(crate) fn pick_image(parent: &gtk::Window) -> Option<PathBuf> {
    let chooser = gtk::FileChooserDialog::new(
        Some("Chọn ảnh nền trang chủ"),
        Some(parent),
        gtk::FileChooserAction::Open,
    );
    chooser.add_button("Huỷ", gtk::ResponseType::Cancel);
    chooser.add_button("Chọn ảnh", gtk::ResponseType::Accept);
    let filter = gtk::FileFilter::new();
    filter.set_name(Some("Ảnh (PNG, JPG, WebP)"));
    for ext in BACKGROUND_EXTS {
        filter.add_pattern(&format!("*.{ext}"));
        filter.add_pattern(&format!("*.{}", ext.to_ascii_uppercase()));
    }
    chooser.add_filter(filter);
    let pictures = gtk::glib::user_special_dir(gtk::glib::UserDirectory::Pictures);
    if let Some(dir) = pictures {
        chooser.set_current_folder(&dir);
    }
    let response = chooser.run();
    let file = if response == gtk::ResponseType::Accept {
        chooser.filename()
    } else {
        None
    };
    chooser.close();
    file
}

/// Choose + install a new home background immediately. Shared by the
/// panel and the settings page.
pub(crate) fn choose_home_background(
    weak: &Weak<RefCell<App>>,
    parent: &gtk::Window,
) -> Result<Option<String>, String> {
    let Some(src) = pick_image(parent) else {
        return Ok(None);
    };
    let name = install_home_background(&src)?;
    update_prefs(weak, |p| p.home_background = Some(name.clone()))?;
    Ok(Some(name))
}

pub(crate) fn clear_home_background(weak: &Weak<RefCell<App>>) -> Result<(), String> {
    let old = with_app_storage(weak, |s| UiPrefs::load(s).home_background).flatten();
    update_prefs(weak, |p| p.home_background = None)?;
    remove_home_background(old.as_deref());
    Ok(())
}

/// Chrome's Customize side panel, as a modal sheet: appearance,
/// theme colour, new-tab background, shortcuts, bookmark bar.
/// Every control applies immediately.
pub fn show_customize(weak: &Weak<RefCell<App>>, parent: &gtk::Window, theme: ThemePreference) {
    let prefs = with_app_storage(weak, UiPrefs::load).unwrap_or_default();
    let dialog = make_dialog(
        parent,
        "Tùy chỉnh Trivane",
        440,
        720,
        &[("Đóng", gtk::ResponseType::Close)],
    );
    dialog.style_context().add_class("sbcz-dialog");
    if let Some(btn) = dialog.widget_for_response(gtk::ResponseType::Close) {
        btn.style_context().add_class("btn-primary");
    }
    let provider = gtk::CssProvider::new();
    let _ = provider.load_from_data(PANEL_CSS.as_bytes());
    let screen = gtk::gdk::Screen::default();
    if let Some(screen) = &screen {
        gtk::StyleContext::add_provider_for_screen(
            screen,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 1,
        );
    }

    let body = dialog_body(&dialog);
    body.pack_start(&dialog_title("Tùy chỉnh"), false, false, 0);
    body.pack_start(
        &dialog_sub("Mọi thay đổi áp dụng ngay và được lưu trong hồ sơ của bạn."),
        false,
        false,
        0,
    );
    let status = muted("");
    status.set_max_width_chars(52);

    let scroll = gtk::ScrolledWindow::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
    scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroll.set_vexpand(true);
    let col = gtk::Box::new(gtk::Orientation::Vertical, 14);
    col.set_margin_end(6);
    scroll.add(&col);
    body.pack_start(&scroll, true, true, 0);
    body.pack_start(&status, false, false, 0);

    // ---- appearance: device / light / dark ----
    let (card, sec) = section("Giao diện");
    let seg = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    seg.set_homogeneous(true);
    let mut theme_btns: Vec<(ThemePreference, gtk::ToggleButton)> = Vec::new();
    for (label, pref) in [
        ("Thiết bị", ThemePreference::System),
        ("Sáng", ThemePreference::Light),
        ("Tối", ThemePreference::Dark),
    ] {
        let btn = gtk::ToggleButton::with_label(label);
        btn.style_context().add_class("sbcz-seg");
        btn.set_active(theme == pref);
        seg.pack_start(&btn, true, true, 0);
        theme_btns.push((pref, btn));
    }
    for (pref, btn) in &theme_btns {
        let weak = weak.clone();
        let pref = *pref;
        let others: Vec<gtk::ToggleButton> = theme_btns
            .iter()
            .filter(|(p, _)| *p != pref)
            .map(|(_, b)| b.clone())
            .collect();
        let status = status.clone();
        btn.connect_toggled(move |btn| {
            if !btn.is_active() {
                return;
            }
            for other in &others {
                other.set_active(false);
            }
            send(&weak, Action::SetTheme(pref));
            status.set_text(match pref {
                ThemePreference::System => "Giao diện theo thiết bị (hệ thống).",
                ThemePreference::Light => "Đã chuyển sang giao diện sáng.",
                ThemePreference::Dark => "Đã chuyển sang giao diện tối xám Chrome.",
            });
        });
    }
    sec.pack_start(&seg, false, false, 0);
    sec.pack_start(
        &muted(
            "“Thiết bị” đổi sáng/tối cùng hệ thống; “Tối” là xám Chrome (#3c4043), không đen kịt.",
        ),
        false,
        false,
        0,
    );
    col.pack_start(&card, false, false, 0);

    // ---- theme colour swatches ----
    let (card, sec) = section("Màu chủ đề");
    let swatches = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let mut swatch_btns: Vec<(&'static str, gtk::Button)> = Vec::new();
    for (id, label, colour) in ACCENTS {
        let btn = gtk::Button::new();
        btn.style_context().add_class("sbcz-swatch");
        if prefs.accent == id {
            btn.style_context().add_class("sbcz-on");
        }
        btn.set_tooltip_text(Some(label));
        if let Some(acc) = btn.accessible() {
            gtk::atk::prelude::AtkObjectExt::set_name(&acc, &format!("Màu chủ đề {label}"));
        }
        // Per-swatch colour via a tiny provider scoped by a unique class.
        let class = format!("sbcz-sw-{id}");
        btn.style_context().add_class(&class);
        let bg = colour.map(|(hex, _)| hex).unwrap_or("#5f6368");
        let p = gtk::CssProvider::new();
        let _ = p.load_from_data(format!(".{class} {{ background-color: {bg}; }}").as_bytes());
        btn.style_context()
            .add_provider(&p, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 2);
        swatches.pack_start(&btn, false, false, 0);
        swatch_btns.push((id, btn));
    }
    for (id, btn) in &swatch_btns {
        let weak = weak.clone();
        let status = status.clone();
        let id = *id;
        let all: Vec<(&'static str, gtk::Button)> = swatch_btns.clone();
        btn.connect_clicked(
            move |_| match update_prefs(&weak, |p| p.accent = id.to_string()) {
                Ok(()) => {
                    for (other_id, other) in &all {
                        if *other_id == id {
                            other.style_context().add_class("sbcz-on");
                        } else {
                            other.style_context().remove_class("sbcz-on");
                        }
                    }
                    status.set_text("Đã áp dụng màu chủ đề lên giao diện.");
                }
                Err(e) => status.set_text(&e),
            },
        );
    }
    sec.pack_start(&swatches, false, false, 0);
    sec.pack_start(
        &muted("Màu nhấn áp lên nút chính, thanh tải, vùng chọn và tab đang mở."),
        false,
        false,
        0,
    );
    col.pack_start(&card, false, false, 0);

    // ---- home background ----
    let (card, sec) = section("Ảnh nền trang chủ");
    let bg_label = muted(&match &prefs.home_background {
        Some(name) => format!(
            "Đang dùng ảnh đã sao chép vào hồ sơ: {name} ({}).",
            profile_root().display()
        ),
        None => "Chưa đặt ảnh nền — trang chủ dùng nền xám mặc định.".to_string(),
    });
    bg_label.set_max_width_chars(52);
    sec.pack_start(&bg_label, false, false, 0);
    let bg_btns = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let choose = gtk::Button::with_label("Chọn ảnh từ máy…");
    choose.style_context().add_class("btn-primary");
    let remove = gtk::Button::with_label("Bỏ ảnh nền");
    remove.style_context().add_class("btn-ghost");
    remove.set_sensitive(prefs.home_background.is_some());
    bg_btns.pack_start(&choose, false, false, 0);
    bg_btns.pack_start(&remove, false, false, 0);
    sec.pack_start(&bg_btns, false, false, 0);
    {
        let weak = weak.clone();
        let dialog = dialog.clone();
        let bg_label = bg_label.clone();
        let remove = remove.clone();
        let status = status.clone();
        choose.connect_clicked(move |_| {
            let parent: gtk::Window = dialog.clone().upcast();
            match choose_home_background(&weak, &parent) {
                Ok(Some(name)) => {
                    bg_label.set_text(&format!(
                        "Đang dùng ảnh đã sao chép vào hồ sơ: {name} ({}).",
                        profile_root().display()
                    ));
                    remove.set_sensitive(true);
                    status.set_text("Đã đặt ảnh nền trang chủ.");
                }
                Ok(None) => {}
                Err(e) => status.set_text(&e),
            }
        });
    }
    {
        let weak = weak.clone();
        let bg_label = bg_label.clone();
        let status = status.clone();
        remove.connect_clicked(move |btn| match clear_home_background(&weak) {
            Ok(()) => {
                bg_label.set_text("Chưa đặt ảnh nền — trang chủ dùng nền xám mặc định.");
                btn.set_sensitive(false);
                status.set_text("Đã bỏ ảnh nền trang chủ.");
            }
            Err(e) => status.set_text(&e),
        });
    }
    col.pack_start(&card, false, false, 0);

    // ---- shortcuts + bookmark bar ----
    let (card, sec) = section("Lối tắt & thanh dấu trang");
    let (row, show_sw) = switch_row("Hiện lối tắt trên trang chủ", prefs.show_shortcuts);
    sec.pack_start(&row, false, false, 0);
    let source_seg = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    source_seg.set_homogeneous(true);
    let mine = gtk::ToggleButton::with_label("Lối tắt của tôi");
    let most = gtk::ToggleButton::with_label("Trang truy cập nhiều nhất");
    for btn in [&mine, &most] {
        btn.style_context().add_class("sbcz-seg");
    }
    mine.set_active(prefs.shortcuts_source != "most_visited");
    most.set_active(prefs.shortcuts_source == "most_visited");
    source_seg.pack_start(&mine, true, true, 0);
    source_seg.pack_start(&most, true, true, 0);
    sec.pack_start(&source_seg, false, false, 0);
    let (row, bar_sw) = switch_row("Hiện thanh dấu trang", prefs.show_bookmark_bar);
    sec.pack_start(&row, false, false, 0);
    {
        let weak = weak.clone();
        let status = status.clone();
        show_sw.connect_active_notify(move |sw| {
            let on = sw.is_active();
            if let Err(e) = update_prefs(&weak, |p| p.show_shortcuts = on) {
                status.set_text(&e);
            }
        });
    }
    for (btn, other, source) in [(&mine, &most, "mine"), (&most, &mine, "most_visited")] {
        let weak = weak.clone();
        let status = status.clone();
        let other = other.clone();
        btn.connect_toggled(move |btn| {
            if !btn.is_active() {
                return;
            }
            other.set_active(false);
            if let Err(e) = update_prefs(&weak, |p| p.shortcuts_source = source.to_string()) {
                status.set_text(&e);
            }
        });
    }
    {
        let weak = weak.clone();
        let status = status.clone();
        bar_sw.connect_active_notify(move |sw| {
            let on = sw.is_active();
            if let Err(e) = update_prefs(&weak, |p| p.show_bookmark_bar = on) {
                status.set_text(&e);
            }
        });
    }
    col.pack_start(&card, false, false, 0);

    // ---- full settings ----
    let open_settings = gtk::Button::with_label("Mở Cài đặt đầy đủ…");
    open_settings.style_context().add_class("btn-ghost");
    {
        let weak = weak.clone();
        let dialog = dialog.clone();
        open_settings.connect_clicked(move |_| {
            dialog.response(gtk::ResponseType::Close);
            send(&weak, Action::ShowSettings);
        });
    }
    col.pack_start(&open_settings, false, false, 0);

    body.show_all();
    dialog.run();
    dialog.close();
    if let Some(screen) = &screen {
        gtk::StyleContext::remove_provider_for_screen(screen, &provider);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefs_roundtrip_through_kv() {
        // Keep the home-customize.json mirror out of the real profile.
        let tmp = std::env::temp_dir().join(format!("sb-customize-test-{}", std::process::id()));
        std::env::set_var("SHADOW_HOME", &tmp);
        let storage = Storage::open_in_memory().unwrap();
        let mut prefs = UiPrefs::default();
        prefs.accent = "purple".into();
        prefs.show_shortcuts = false;
        prefs.shortcuts_source = "most_visited".into();
        prefs.hardware_acceleration = false;
        prefs.search_engine = "duckduckgo".into();
        prefs.home_background = Some("home-wallpaper.png".into());
        prefs.save(&storage).unwrap();
        let loaded = UiPrefs::load(&storage);
        assert_eq!(loaded.accent, "purple");
        assert!(!loaded.show_shortcuts);
        assert_eq!(loaded.shortcuts_source, "most_visited");
        assert!(!loaded.hardware_acceleration);
        assert_eq!(loaded.search_engine, "duckduckgo");
        assert_eq!(
            loaded.home_background.as_deref(),
            Some("home-wallpaper.png")
        );
        // GPU key is the documented coordinator contract.
        assert_eq!(
            storage
                .get_setting(KEY_HARDWARE_ACCELERATION)
                .unwrap()
                .as_deref(),
            Some("0")
        );
        // The home contract mirror carries the same choices.
        let contract = std::fs::read_to_string(tmp.join("home-customize.json")).unwrap();
        assert!(
            contract.contains("\"wallpaper\":\"home-wallpaper.png\""),
            "{contract}"
        );
        assert!(contract.contains("\"show_shortcuts\":false"), "{contract}");
        assert!(
            contract.contains("\"shortcut_mode\":\"most_visited\""),
            "{contract}"
        );
        UiPrefs::reset(&storage);
        assert!(!tmp.join("home-customize.json").exists());
        std::env::remove_var("SHADOW_HOME");
        let _ = std::fs::remove_dir_all(&tmp);
        let after = UiPrefs::load(&storage);
        assert_eq!(after.accent, "default");
        assert!(after.hardware_acceleration);
        assert!(after.home_background.is_none());
    }

    #[test]
    fn defaults_match_chrome_like_behaviour() {
        let d = UiPrefs::default();
        assert!(d.show_shortcuts && d.show_bookmark_bar);
        assert_eq!(d.startup, "restore");
        assert_eq!(d.search_engine, "google");
        assert!(d.hardware_acceleration);
        assert_eq!(
            search_template("google"),
            "https://www.google.com/search?q=%s"
        );
        assert_eq!(search_template("unknown"), SEARCH_ENGINES[0].2);
    }

    #[test]
    fn memory_saver_presets_stay_inside_core_caps() {
        for id in ["off", "moderate", "balanced", "maximum"] {
            let (sleep, awake) = memory_saver_preset(id).unwrap();
            assert!(sleep <= 300 && awake <= 4, "{id}");
        }
        assert!(memory_saver_preset("turbo").is_none());
        // Maximum saves strictly more than moderate.
        assert!(
            memory_saver_preset("maximum").unwrap().0 < memory_saver_preset("moderate").unwrap().0
        );
    }

    #[test]
    fn visual_css_accent_and_motion() {
        let mut prefs = UiPrefs::default();
        assert!(
            visual_css(&prefs).trim().is_empty(),
            "default = no overrides"
        );
        prefs.accent = "blue".into();
        prefs.reduced_motion = true;
        prefs.font_size = "large".into();
        let css = visual_css(&prefs);
        assert!(css.contains("#8ab4f8"));
        assert!(css.contains("transition-duration: 0ms"));
        assert!(css.contains("font-size: 15px"));
    }

    #[test]
    fn background_path_strips_directories() {
        let p = background_path("../../etc/home-wallpaper.png");
        assert!(p.ends_with("home-wallpaper.png"));
        assert!(!p.to_string_lossy().contains("etc"));
    }
}
