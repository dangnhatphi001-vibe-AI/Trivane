//! Application state, widget construction and action dispatch.
//!
//! The implementation is split across sibling modules (`tabs`, `webkit_engine`,
//! `servo_cef`, `input`, `chrome`) that all add inherent methods to [`App`].

mod chrome;
mod input;
mod palette_ui;
mod servo_cef;
mod strip;
mod tab_drag;
mod tabs;
/// Public only so the profile-persistence integration test can build
/// the exact shared WebKit context the app uses.
pub mod webkit_engine;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::{Rc, Weak};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use gtk::prelude::*;
use gtk::{gdk, glib, pango};
use webkit2gtk::WebView;

use shadow_core::chrome_import::{ImportOptions, ImportReport};
use shadow_core::crypto::{Vault, PASSWORD_CLIPBOARD_TTL_SECS};
use shadow_core::engine::{EngineKind, EnginePreference};
use shadow_core::omnibox::{
    address_bar_icon, address_bar_text, inline_completion, is_home_url, match_ranges,
    rank_suggestions, security_for_url, OmniboxAction, OmniboxIcon, OmniboxInput, OmniboxOptions,
    SecurityState, Suggestion, SuggestionKind, TlsVerdict, OMNIBOX_PLACEHOLDER,
};
use shadow_core::palette::{PaletteBookmark, PaletteHistory, PaletteTab};
use shadow_core::paths::{EnginePaths, ShadowPaths};
use shadow_core::settings::{IconTheme, Settings, ThemePreference};
use shadow_core::storage::unix_now;
use shadow_core::storage::{Bookmark, HistoryEntry, PasswordRecord, Storage};
use shadow_core::tab::TabStatus;
use shadow_core::tab::{SessionSnapshot, SleepPolicy, TabId, TabManager};
use shadow_core::workspace::{GroupId, SidebarPrefs, Workspace, WorkspaceSnapshot};

use crate::doctor;
use crate::engines::cef::{CefEngine, CefEvent};
use crate::perf_sampler::{
    PerfUiCache, TabProcessHint, PERF_SAMPLE_INTERVAL, PERF_SAMPLE_INTERVAL_HIDDEN_UI,
};

use super::bookmark_bar::{BookmarkBar, BookmarkBarAction};
use super::dialogs;
use super::icons::{kind_for_symbolic_name, render_icon, render_icon_tinted, IconKind};
use super::servo_worker::{ServoCmd, ServoEnvelope};
use super::viewport::Viewport;

pub type AppRef = Rc<RefCell<App>>;

/// Events posted from background threads into the GTK main loop.
pub enum UiEvent {
    Servo(ServoEnvelope),
    Cef(CefEvent),
    ImportComplete(Result<ImportReport, String>),
}

/// User intent raised by widgets, dialogs or tests.
#[derive(Clone, Debug)]
pub enum Action {
    NewTab,
    /// Ctrl+Shift+N / menu: spawn a private window (separate
    /// process, throwaway tmpfs profile, deleted on close).
    NewPrivateWindow,
    OpenUrl {
        url: String,
        new_tab: bool,
    },
    NavigateTab {
        tab: TabId,
        url: String,
    },
    SelectTab(TabId),
    CloseTab(TabId),
    Retry(TabId),
    Back,
    Forward,
    Reload,
    Stop,
    ToggleBookmark,
    SetPreference(EnginePreference),
    ShowHistory,
    ShowDownloads,
    ShowBookmarks,
    ShowPasswords,
    ShowImport,
    ShowSettings,
    ShowDoctor,
    ShowPalette,
    /// Pin the chrome colour scheme (system/light/dark). Persisted via
    /// `apply_settings`, which pushes through `theme_sink` so `ui::run`
    /// re-skins the shell live, no restart needed.
    SetTheme(ThemePreference),
    /// Pick a button/icon set (A Chrome Material / B Outline trắng đen /
    /// C Shadow Glass). Persisted via `apply_settings`, applied live to
    /// every registered chrome button, no restart.
    SetIconTheme(IconTheme),
    /// Flip between the horizontal tab strip (default) and the vertical
    /// workspace sidebar. Layout only: tab set/session are untouched.
    ToggleVerticalTabs,
    /// Toggle the two-pane split view (Ctrl+Alt+S): pair the active tab
    /// with the next eligible tab, or dissolve the visible split.
    ToggleSplit,
    /// Dissolve the visible split, keeping both tabs open.
    CloseSplit,
    /// Focus one pane of the visible split (`true` = left/primary).
    FocusSplitPane {
        primary: bool,
    },
    ApplySettings(Settings),
    RunImport {
        profile: String,
        options: ImportOptions,
    },
    RefreshHome,
    /// Flip NTP between Chrome-like compact home and dashboard.
    ToggleHomeDashboard,
    /// Chrome-style Customize panel (appearance/accent/background/
    /// shortcuts/bookmark bar), applies immediately.
    ShowCustomize,
    /// Re-read `ui.*` preferences after Settings/Customize changed
    /// them: visual CSS, bookmark-bar visibility, home refresh.
    RefreshChromePrefs,
    // ---- main menu (⋮) actions with no older variant ----
    /// Menu row whose backend does not exist yet. Never a silent
    /// no-op: `perform` toasts "«name» chưa hỗ trợ…" so the row is
    /// honest in the UI and on click.
    MenuUnsupported(&'static str),
    /// Local-profile row: toast the real vault/password state.
    /// There is no account/sync sign-in to report.
    ShowProfileStatus,
    /// Zoom the active tab one ladder step (+1/-1) or reset (0).
    ZoomStep(i32),
    /// Open the find bar on the active tab (Ctrl+F path).
    FindInPage,
    /// Confirm-then-clear browsing history (Ctrl+Shift+Del path).
    ClearBrowsingData,
    /// Print the active tab (Ctrl+P path; WebKit dialog today).
    PrintPage,
    /// Copy the active tab's URL (share submenu).
    CopyActiveUrl,
    /// "Nhóm thẻ" submenu: new group containing the active tab.
    NewGroupForActiveTab,
    /// "Nhóm thẻ" submenu: move the active tab into a group
    /// (`None` = leave its group).
    AssignActiveTabToGroup(Option<GroupId>),
    /// Quit the whole browser (save session, exit main loop).
    Quit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabMode {
    Internal,
    Loading,
    WebKit,
    Servo,
    Cef,
    Asleep,
    Failed,
}

/// Inputs of the last `paint_tab` (chrome.rs) for one tab.
/// `sync_chrome` repaints every tab on every tick; when this
/// signature is unchanged the paint is skipped entirely instead
/// of re-setting label texts/tooltips/classes (each a GTK
/// relayout/redraw queue) for the whole strip every second.
pub struct PaintedTabSig {
    pub is_active: bool,
    pub pinned: bool,
    pub in_split: bool,
    pub mode: TabMode,
    pub active_engine: Option<EngineKind>,
    pub loading: bool,
    pub title: String,
    pub url: String,
    pub ram: String,
    pub workspace_note: String,
}

/// All GTK state for one tab. Engine-specific handles live here so they can be
/// dropped independently on sleep/close/fallback.
pub struct TabUi {
    pub id: TabId,
    pub seq: u64,
    pub page: gtk::Overlay,
    pub internal_scroll: gtk::ScrolledWindow,
    pub internal_box: gtk::Box,
    pub viewport: Option<Viewport>,
    pub webview: Option<WebView>,
    pub tab_root: gtk::Box,
    pub tab_title: gtk::Label,
    pub tab_badge: gtk::Label,
    pub mode: TabMode,
    pub active_engine: Option<EngineKind>,
    pub loading: bool,
    pub load_deadline: Option<Instant>,
    /// Address shown / being loaded (kept in sync with the tab state).
    pub url: String,
    pub loaded_url: String,
    pub title: String,
    pub plan_reason: String,
    pub candidates: Vec<EngineKind>,
    pub next_candidate: usize,
    pub failed_tries: Vec<(EngineKind, String)>,
    pub preference: EnginePreference,
    /// Back/forward availability shown in chrome: engine-internal
    /// history OR the shell stack below (see `tabs::sync_back_forward`).
    pub can_back: bool,
    pub can_forward: bool,
    /// Engine-internal back/forward only (WebKit/CEF report here,
    /// Servo in `servo_back`/`servo_forward`). When false, Back falls
    /// through to the shell history stack.
    pub engine_back: bool,
    pub engine_forward: bool,
    /// Shell-managed back/forward stack: survives engine switches,
    /// sleep/wake and (via the session) app restarts, unlike each
    /// engine's internal history.
    pub history: shadow_core::tab::TabHistory,
    /// Page snapshot (scroll/form/non-HttpOnly cookies) waiting to be
    /// restored into the next engine that loads the same URL.
    pub pending_restore: Option<shadow_core::tab::PageSnapshot>,
    /// True once a cookie-injection reload already happened for
    /// `pending_restore`, so restore cannot reload-loop.
    pub restore_reload_done: bool,
    /// A restore eval is in flight for `pending_restore`.
    pub restore_in_flight: bool,
    /// Form/scroll snapshots by URL for shell back/forward returns.
    /// Memory only, never persisted.
    pub snapshots: std::collections::HashMap<String, shadow_core::tab::PageSnapshot>,
    /// Token of the in-flight pre-navigation snapshot capture;
    /// stale capture results are dropped.
    pub capture_token: u64,
    /// Navigation target waiting for the snapshot capture to finish.
    pub pending_navigate: Option<String>,
    /// Sleep request (notify flag) waiting for snapshot capture.
    pub pending_sleep: Option<bool>,
    pub servo_tx: Option<mpsc::Sender<ServoCmd>>,
    pub servo_pid: Option<u32>,
    pub servo_back: bool,
    pub servo_forward: bool,
    pub cef_id: Option<u64>,
    /// Last painted tab-strip signature; `None` until first paint.
    pub painted: Option<PaintedTabSig>,
}

// ------------------------------------------------------------- omnibox UI
//
// Address-bar suggestions (docs/OMNIBOX-DESIGN.md): ranking is pure logic
// in `shadow_core::omnibox`; this module only snapshots tabs/history/
// bookmarks, renders `Suggestion` rows into a popover anchored under the
// entry, and dispatches the chosen `OmniboxAction`. This replaces the old
// `gtk::EntryCompletion` (history-only, no icons/actions per row). CSS is
// loaded from here, like the palette, so the feature stays in one file.

/// Omnibox widgets + the state of the open suggestion popover.
pub(super) struct OmniboxUi {
    popover: gtk::Popover,
    scroll: gtk::ScrolledWindow,
    list: gtk::ListBox,
    /// Site-information popover opened from the lock/page icon at the
    /// left end of the entry; content is rebuilt on every open.
    site_popover: gtk::Popover,
    site_box: gtk::Box,
    wired: bool,
    open: bool,
    /// The suggestion popover may only open after the user has
    /// deliberately engaged the address entry (click, keypress, or
    /// Ctrl+L via `focus_address`). GTK hands initial focus to the
    /// entry at startup — it is the first focusable widget in the
    /// toolbar — and that programmatic focus-in must not pop the
    /// zero-suggest list over the new-tab page. Once armed it stays
    /// armed: later focus-ins are the user's own navigation.
    focus_open_armed: bool,
    items: Vec<Suggestion>,
    selected: usize,
    /// Text the user actually typed (before arrow-key `fill_text` or the
    /// inline-completion suffix rewrote the entry). Esc/arrow-back-to-
    /// default restore it; ranking always runs on it.
    query: String,
    /// Full inline-completed text currently shown with its suffix
    /// selected (`git` + grey `hub.com`), if any. Enter accepts it,
    /// Tab accepts it into the entry, typing/Backspace replace/delete
    /// the selected suffix first (GTK selection semantics = Chrome's).
    inline_full: Option<String>,
    /// Last (url, icon name, A/B/C set) painted into the entry, so
    /// the 1s tick can keep the lock icon truthful without
    /// repainting it every second — and a theme flip still does.
    painted_icon: Option<(String, &'static str, IconTheme)>,
}

impl OmniboxUi {
    fn new() -> Self {
        let popover = gtk::Popover::new(None::<&gtk::Widget>);
        popover.style_context().add_class("omnibox-popover");
        popover.set_position(gtk::PositionType::Bottom);
        // Non-modal: the entry keeps focus and keystrokes while the
        // popover is up; arrows/Enter are handled on the entry itself.
        popover.set_modal(false);
        let list = gtk::ListBox::new();
        list.style_context().add_class("omnibox-list");
        list.set_selection_mode(gtk::SelectionMode::Single);
        list.set_activate_on_single_click(true);
        list.set_can_focus(false);
        let scroll = gtk::ScrolledWindow::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
        scroll.style_context().add_class("omnibox-scroll");
        scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        scroll.set_propagate_natural_height(true);
        scroll.set_max_content_height(8 * 52);
        scroll.add(&list);
        popover.add(&scroll);
        scroll.show_all();

        let site_popover = gtk::Popover::new(None::<&gtk::Widget>);
        site_popover.style_context().add_class("omnibox-popover");
        site_popover.set_position(gtk::PositionType::Bottom);
        let site_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
        site_box.style_context().add_class("omnibox-site");
        site_box.set_size_request(340, -1);
        site_popover.add(&site_box);
        site_box.show_all();

        Self {
            popover,
            scroll,
            list,
            site_popover,
            site_box,
            wired: false,
            open: false,
            focus_open_armed: false,
            items: Vec::new(),
            selected: 0,
            query: String::new(),
            inline_full: None,
            painted_icon: None,
        }
    }
}

const OMNIBOX_CSS: &str = r#"
.omnibox-popover {
  background-color: #35363a;
  border: 1px solid rgba(255,255,255,0.11);
  border-radius: 14px;
  box-shadow: 0 3px 8px rgba(0,0,0,0.50);
  padding: 4px;
}
.omnibox-scroll, .omnibox-scroll viewport { background-color: transparent; border: none; }
.omnibox-list { background-color: transparent; }
.omnibox-list row {
  background-color: transparent; border-radius: 10px; padding: 0;
  transition: background-color 45ms ease-out;
}
.omnibox-list row:hover { background-color: rgba(255,255,255,0.06); }
.omnibox-list row:selected { background-color: rgba(255,255,255,0.12); }
.omnibox-row { padding: 6px 10px 6px 10px; }
.omnibox-icon {
  color: #e8eaed; background-color: #202124; border-radius: 999px;
  font-size: 14px; font-weight: 700; padding: 6px 0;
}
.omnibox-icon.lock, .omnibox-icon.search { color: #7ef0c4; background-color: #143d33; }
.omnibox-icon.warning, .omnibox-icon.broken_lock { color: #ffb86b; background-color: #3d2c14; }
.omnibox-icon.bookmark { color: #ffd166; }
.omnibox-title { color: #e8eaed; font-size: 14px; }
.omnibox-sub { color: #9aa0a6; font-size: 12px; }
.omnibox-badge {
  color: #bdc1c6; background-color: rgba(255,255,255,0.07);
  font-size: 10px; font-weight: 700; border-radius: 999px; padding: 2px 8px;
}
.omnibox-badge.warning { color: #ffb86b; background-color: rgba(255,184,107,0.14); }
.omnibox-badge.secure { color: #7ef0c4; background-color: rgba(126,240,196,0.12); }
.omnibox-enter-hint { color: #9aa0a6; font-size: 12px; font-weight: 700; }
.omnibox-site { padding: 10px 14px; }
.omnibox-site-title { color: #e8eaed; font-size: 15px; font-weight: 700; }
.omnibox-site-title.warning { color: #ffb86b; }
.omnibox-site-body { color: #bdc1c6; font-size: 13px; }
.omnibox-site-url { color: #9aa0a6; font-size: 12px; }
"#;

/// Glyph fallback when the icon theme lacks the symbolic name (the
/// design doc forbids leaving a blank cell).
fn omnibox_icon_glyph(icon: OmniboxIcon) -> &'static str {
    match icon {
        OmniboxIcon::Lock => "🔒",
        OmniboxIcon::BrokenLock => "⚠",
        OmniboxIcon::Warning => "⚠",
        OmniboxIcon::Page => "🌐",
        OmniboxIcon::Search => "⌕",
        OmniboxIcon::Tab => "◧",
        OmniboxIcon::Bookmark => "★",
        OmniboxIcon::History => "◷",
        OmniboxIcon::Globe => "🌐",
        OmniboxIcon::Internal => "⌂",
        OmniboxIcon::File => "🗎",
    }
}

/// First icon name the runtime theme actually has, so a missing
/// Adwaita name degrades to a generic page icon instead of a broken
/// image. `None` = caller renders the glyph fallback.
fn themed_icon_name(icon: OmniboxIcon) -> Option<&'static str> {
    let adwaita = gtk::IconTheme::new();
    adwaita.set_custom_theme(Some("Adwaita"));
    if let Some(screen) = gdk::Screen::default() {
        adwaita.set_screen(&screen);
    }
    let themes: Vec<gtk::IconTheme> = gtk::IconTheme::default()
        .into_iter()
        .chain([adwaita])
        .collect();
    [
        icon.gtk_icon_name(),
        "emblem-web-symbolic",
        "web-browser-symbolic",
        "dialog-information-symbolic",
    ]
    .into_iter()
    .find(|name| themes.iter().any(|theme| theme.has_icon(name)))
}

/// Chrome-dark toolbar icon grey (#c9ccd1): one step lighter than
/// Chrome's #bdc1c6 because a pixbuf cannot brighten on hover the
/// way Chrome's vector icons do.
pub(super) const CHROME_ICON_TINT: (u8, u8, u8) = (201, 204, 209);

thread_local! {
    /// Resolved symbolic fallback pixbufs, `(name, size, tint)`.
    /// Without this every omnibox row rebuild (per keystroke) and
    /// every unmapped button re-created an `IconTheme`, re-ran
    /// `has_icon`/`lookup_icon` and re-rasterised the Adwaita SVG
    /// via `load_symbolic`. Positive hits only, so an icon theme
    /// installed mid-session is still picked up. Shared handles:
    /// callers must not mutate the returned pixbuf.
    static SYMBOLIC_CACHE: RefCell<
        HashMap<String, Vec<(i32, (u8, u8, u8), gtk::gdk_pixbuf::Pixbuf)>>,
    > = RefCell::new(HashMap::new());
}

/// Pixbuf for the first symbolic icon name the runtime theme (or
/// Adwaita, which ships the full symbolic set) actually has, tinted
/// to `tint`. Headless/minimal desktops often default to a theme
/// without the symbolic names, and `set_icon_from_icon_name` would
/// paint a broken-image square even though Adwaita on disk has them.
pub(super) fn symbolic_icon_pixbuf(
    names: &[&str],
    size: i32,
    tint: (u8, u8, u8),
) -> Option<gtk::gdk_pixbuf::Pixbuf> {
    for name in names {
        if let Some(hit) = SYMBOLIC_CACHE.with(|c| {
            c.borrow().get(*name).and_then(|entries| {
                entries
                    .iter()
                    .find(|(s, t, _)| *s == size && *t == tint)
                    .map(|(_, _, pixbuf)| pixbuf.clone())
            })
        }) {
            return Some(hit);
        }
    }
    // Adwaita first: its symbolic SVGs recolour via load_symbolic,
    // while a default theme's PNG fallback would stay near-black on
    // the dark chrome.
    let adwaita = gtk::IconTheme::new();
    adwaita.set_custom_theme(Some("Adwaita"));
    if let Some(screen) = gdk::Screen::default() {
        adwaita.set_screen(&screen);
    }
    let mut themes = vec![adwaita];
    if let Some(theme) = gtk::IconTheme::default() {
        themes.push(theme);
    }
    for name in names {
        for theme in &themes {
            if !theme.has_icon(name) {
                continue;
            }
            if let Some(info) = theme.lookup_icon(name, size, gtk::IconLookupFlags::FORCE_SYMBOLIC)
            {
                // Symbolic icons are near-black by default and
                // load_symbolic recolouring is theme-dependent, so
                // tint the alpha mask ourselves: guaranteed contrast
                // on the dark chrome, any icon theme.
                let fg = gdk::RGBA::new(
                    tint.0 as f64 / 255.0,
                    tint.1 as f64 / 255.0,
                    tint.2 as f64 / 255.0,
                    1.0,
                );
                if let Ok(pixbuf) = info
                    .load_symbolic(&fg, None, None, None)
                    .map(|(pixbuf, _was_symbolic)| pixbuf)
                    .or_else(|_| info.load_icon())
                {
                    // Fresh from the loader, not shared yet: safe
                    // to tint in place, then cache the result.
                    let pixbuf = tint_pixbuf(pixbuf, tint);
                    SYMBOLIC_CACHE.with(|c| {
                        c.borrow_mut().entry(name.to_string()).or_default().push((
                            size,
                            tint,
                            pixbuf.clone(),
                        ));
                    });
                    return Some(pixbuf);
                }
            }
        }
    }
    None
}

/// Pixbuf for an omnibox suggestion icon (light blue-grey tint,
/// matching the row avatar discs). Goes through the A/B/C vector
/// cache like every other chrome icon: rows are rebuilt per
/// keystroke, and the old direct `symbolic_icon_pixbuf` route
/// re-rasterised an Adwaita SVG for every row of every keystroke.
/// Only unmapped names (warning) reach the symbolic fallback,
/// which is cached too.
fn omnibox_icon_pixbuf(icon: OmniboxIcon, size: i32) -> Option<gtk::gdk_pixbuf::Pixbuf> {
    themed_icon_pixbuf(
        &[icon.gtk_icon_name(), "emblem-web-symbolic"],
        size,
        (219, 230, 255),
    )
}

// ------------------------------------------------------ icon theme (A/B/C)

thread_local! {
    /// Live button/icon set. B Outline trắng-đen is the shipped
    /// default; `build_ui` seeds this from persisted settings before
    /// any button is built, `refresh_icon_theme` flips it live.
    static CURRENT_ICON_THEME: Cell<IconTheme> = const { Cell::new(IconTheme::Outline) };
    /// Every button that ever got an icon, so a theme flip re-renders
    /// them all in place. Weak refs: closed-tab buttons prune
    /// themselves on the next refresh.
    static ICON_BUTTONS: RefCell<Vec<IconSlot>> = const { RefCell::new(Vec::new()) };
    /// Standalone icon images (menu ⋮ button child, engine-combo
    /// layers mark) refreshed the same way.
    static ICON_IMAGES: RefCell<Vec<(glib::WeakRef<gtk::Image>, usize, IconKind, i32)>> =
        const { RefCell::new(Vec::new()) };
}

struct IconSlot {
    btn: glib::WeakRef<gtk::Button>,
    /// Identity of the button, for dedupe without upgrading every
    /// weak ref on each registration. A stale slot whose address
    /// was reused by a new button is replaced by that button's own
    /// registration; theme flips still go through the weak ref.
    btn_ptr: usize,
    names: Vec<&'static str>,
    glyph: &'static str,
    size: i32,
    tint: (u8, u8, u8),
}

pub(super) fn current_icon_theme() -> IconTheme {
    CURRENT_ICON_THEME.with(|c| c.get())
}

pub(super) fn set_current_icon_theme(theme: IconTheme) {
    CURRENT_ICON_THEME.with(|c| c.set(theme));
}

/// Flip the live icon set and re-render every registered button/image
/// in place. Pixbufs are cached per (kind, theme, size) in
/// `ui::icons`, so flipping back and forth does not redraw paths.
pub(super) fn refresh_icon_theme(theme: IconTheme) {
    set_current_icon_theme(theme);
    ICON_BUTTONS.with(|slots| {
        let mut slots = slots.borrow_mut();
        slots.retain(|slot| slot.btn.upgrade().is_some());
        for slot in slots.iter() {
            if let Some(btn) = slot.btn.upgrade() {
                render_button_icon(&btn, &slot.names, slot.glyph, slot.size, slot.tint);
            }
        }
    });
    ICON_IMAGES.with(|images| {
        let mut images = images.borrow_mut();
        images.retain(|(img, _, _, _)| img.upgrade().is_some());
        for (img, _, kind, size) in images.iter() {
            if let (Some(img), Some(pixbuf)) = (img.upgrade(), render_icon(*kind, theme, *size)) {
                img.set_from_pixbuf(Some(&pixbuf));
            }
        }
    });
}

/// Register a standalone icon image for live theme flips and paint it
/// with the current set right away.
pub(super) fn register_icon_image(img: &gtk::Image, kind: IconKind, size: i32) {
    if let Some(pixbuf) = render_icon(kind, current_icon_theme(), size) {
        img.set_from_pixbuf(Some(&pixbuf));
    }
    ICON_IMAGES.with(|images| {
        let mut images = images.borrow_mut();
        if images.len() >= 512 {
            images.retain(|(i, _, _, _)| i.upgrade().is_some());
        }
        let entry = (img.downgrade(), img.as_ptr() as usize, kind, size);
        match images.iter_mut().find(|(_, ptr, _, _)| *ptr == entry.1) {
            Some(existing) => *existing = entry,
            None => images.push(entry),
        }
    });
}

/// Themed pixbuf for a symbolic name: our own Cairo vector in the
/// current A/B/C set when the name maps to a known kind, else the
/// Adwaita symbolic fallback. `tint` only recolours the starred
/// state (gold) so it stays readable in every set.
fn themed_icon_pixbuf(
    names: &[&str],
    size: i32,
    tint: (u8, u8, u8),
) -> Option<gtk::gdk_pixbuf::Pixbuf> {
    for name in names {
        if let Some(kind) = kind_for_symbolic_name(name) {
            // CHROME_ICON_TINT is the sentinel for "the set's own
            // colours" (A grey / B white / C gradient); any other
            // tint is a flat recolour. Both are cached in
            // `ui::icons` — never tint a cached pixbuf in place.
            let pixbuf = if tint == CHROME_ICON_TINT {
                render_icon(kind, current_icon_theme(), size)
            } else {
                render_icon_tinted(kind, current_icon_theme(), size, tint)
            };
            if let Some(pixbuf) = pixbuf {
                return Some(pixbuf);
            }
        }
    }
    symbolic_icon_pixbuf(names, size, tint)
}

/// Put a clean symbolic vector icon on a chrome button, replacing
/// the old text glyphs (◀ ▶ ⟳ ⌂ ☆ ⋮ …) whose rendering depended on
/// whatever font happened to carry them. Falls back to the glyph
/// label when no theme has any of `names`, so a button is never
/// blank. The label is left untouched when an icon lands — callers
/// that want icon-only simply never set one (or clear it).
pub(super) fn set_button_icon<B: IsA<gtk::Button>>(
    btn: &B,
    names: &[&'static str],
    fallback_glyph: &'static str,
    size: i32,
) {
    set_button_icon_tinted(btn, names, fallback_glyph, size, CHROME_ICON_TINT);
}

pub(super) fn set_button_icon_tinted<B: IsA<gtk::Button>>(
    btn: &B,
    names: &[&'static str],
    fallback_glyph: &'static str,
    size: i32,
    tint: (u8, u8, u8),
) {
    let btn = btn.upcast_ref::<gtk::Button>();
    // Register for live A/B/C flips (names/glyph are string literals
    // at every call site, hence &'static). Re-registering the same
    // button (bookmark star toggling starred/unstarred) replaces
    // its slot instead of stacking duplicates that a theme flip
    // would re-render one by one. Dead slots (closed tabs) are
    // pruned in bulk once the vec grows, not by upgrading every
    // weak ref on every tab creation (O(tabs²) over a session).
    ICON_BUTTONS.with(|slots| {
        let mut slots = slots.borrow_mut();
        if slots.len() >= 512 {
            slots.retain(|slot| slot.btn.upgrade().is_some());
            if slots.len() > 1024 {
                let excess = slots.len() - 1024;
                slots.drain(..excess);
            }
        }
        let slot = IconSlot {
            btn: btn.downgrade(),
            btn_ptr: btn.as_ptr() as usize,
            names: names.to_vec(),
            glyph: fallback_glyph,
            size,
            tint,
        };
        match slots.iter_mut().find(|s| s.btn_ptr == slot.btn_ptr) {
            Some(existing) => *existing = slot,
            None => slots.push(slot),
        }
    });
    render_button_icon(btn, names, fallback_glyph, size, tint);
}

fn render_button_icon(
    btn: &gtk::Button,
    names: &[&str],
    fallback_glyph: &str,
    size: i32,
    tint: (u8, u8, u8),
) {
    match themed_icon_pixbuf(names, size, tint) {
        Some(pixbuf) => {
            // Reuse the existing image widget (theme flip / star
            // toggle): swapping in a fresh GtkImage each time
            // churns widgets and forces a button relayout, while
            // set_from_pixbuf at the same size is a repaint.
            match btn.image().and_downcast::<gtk::Image>() {
                Some(image) => image.set_from_pixbuf(Some(&pixbuf)),
                None => {
                    let image = gtk::Image::from_pixbuf(Some(&pixbuf));
                    btn.set_image(Some(&image));
                }
            }
            if !btn.must_always_show_image() {
                btn.set_always_show_image(true);
            }
        }
        None => {
            if btn.image().is_some() {
                btn.set_image(None::<&gtk::Image>);
            }
            if btn.label().as_deref() != Some(fallback_glyph) {
                btn.set_label(fallback_glyph);
            }
        }
    }
}

/// Recolour a pixbuf's opaque pixels to `tint`, preserving alpha
/// (symbolic-icon mask treatment).
fn tint_pixbuf(pixbuf: gtk::gdk_pixbuf::Pixbuf, tint: (u8, u8, u8)) -> gtk::gdk_pixbuf::Pixbuf {
    // SVG loaders may hand back RGB without alpha; add it so the
    // mask treatment below always applies.
    let pixbuf = if pixbuf.has_alpha() {
        pixbuf
    } else {
        pixbuf.add_alpha(false, 0, 0, 0).unwrap_or(pixbuf)
    };
    if pixbuf.has_alpha() && pixbuf.n_channels() == 4 {
        let rowstride = pixbuf.rowstride() as usize;
        let width = pixbuf.width() as usize;
        // SAFETY: pixbuf is owned here and not shared; the slice is
        // bounded by rowstride*height and we only write inside rows.
        let pixels = unsafe { pixbuf.pixels() };
        for row in pixels.chunks_exact_mut(rowstride) {
            for px in row[..width * 4].as_chunks_mut::<4>().0 {
                if px[3] > 0 {
                    px[0] = tint.0;
                    px[1] = tint.1;
                    px[2] = tint.2;
                }
            }
        }
    }
    pixbuf
}

/// Pango markup for `text` with the query matches bolded
/// (`match_ranges` is diacritic-insensitive, byte ranges into the
/// original). Everything outside the `<b>` tags is escaped.
fn highlighted_markup(text: &str, query: &str) -> String {
    let ranges = match_ranges(text, query);
    if ranges.is_empty() {
        return glib::markup_escape_text(text).to_string();
    }
    let mut out = String::with_capacity(text.len() + ranges.len() * 7);
    let mut pos = 0;
    for (start, end) in ranges {
        if start > pos {
            out.push_str(&glib::markup_escape_text(&text[pos..start]));
        }
        out.push_str("<b>");
        out.push_str(&glib::markup_escape_text(&text[start..end]));
        out.push_str("</b>");
        pos = end;
    }
    if pos < text.len() {
        out.push_str(&glib::markup_escape_text(&text[pos..]));
    }
    out
}

/// What an address-bar keypress means for the omnibox. Pure so the
/// navigation contract is unit-testable without GTK.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OmniboxKey {
    Move(i32),
    /// Enter on the highlighted row (`new_tab` = Ctrl/Alt+Enter).
    Activate {
        new_tab: bool,
    },
    /// Esc: close the popover, restore the current page address
    /// (empty on home) and hand focus back to the page.
    Dismiss,
    /// Tab accepting the inline-completion suffix into the entry.
    AcceptInline,
    /// Not ours: let GTK/the window handler have it.
    Pass,
}

fn omnibox_key_action(
    name: &str,
    ctrl: bool,
    shift: bool,
    alt: bool,
    _popover_open: bool,
    has_inline: bool,
) -> OmniboxKey {
    match name {
        "down" if !ctrl && !alt => OmniboxKey::Move(1),
        "up" if !ctrl && !alt => OmniboxKey::Move(-1),
        "page_down" if !ctrl && !alt => OmniboxKey::Move(8),
        "page_up" if !ctrl && !alt => OmniboxKey::Move(-8),
        "n" if ctrl && !alt => OmniboxKey::Move(1),
        "p" if ctrl && !alt => OmniboxKey::Move(-1),
        "return" | "kp_enter" => OmniboxKey::Activate {
            new_tab: ctrl || alt,
        },
        // Esc is claimed whenever the entry itself has focus (this
        // handler only runs there), popover open or not: abandon
        // the edit, restore the address, unfocus (Chrome).
        "escape" if !ctrl && !alt => OmniboxKey::Dismiss,
        "tab" if !ctrl && !alt && !shift && has_inline => OmniboxKey::AcceptInline,
        _ => OmniboxKey::Pass,
    }
}

pub struct CefPending {
    pub cef_id: u64,
    pub tab_id: TabId,
    pub seq: u64,
    pub url: String,
    pub width: u32,
    pub height: u32,
    pub visible: bool,
}

/// Read real monitor refresh rates from GDK (milli-Hz) and publish
/// them for engine frame pacing: SHADOW_DISPLAY_HZ = monitor at the
/// window, SHADOW_MAX_DISPLAY_HZ = fastest attached monitor. This is
/// what frees pacing from a fixed 60/75 cap (60–1000 Hz by display).
pub(super) fn publish_display_refresh_rates(window: &gtk::Window) {
    use gtk::prelude::*;
    let display = window.display();
    let mut max_hz = 0u32;
    for i in 0..display.n_monitors() {
        if let Some(monitor) = display.monitor(i) {
            let hz = (monitor.refresh_rate() / 1000).max(0) as u32;
            max_hz = max_hz.max(hz);
        }
    }
    let window_hz = window
        .window()
        .and_then(|w| display.monitor_at_window(&w))
        .map(|m| (m.refresh_rate() / 1000).max(0) as u32)
        .filter(|h| *h > 0)
        .unwrap_or(max_hz);
    if window_hz > 0 {
        std::env::set_var("SHADOW_DISPLAY_HZ", window_hz.to_string());
    }
    if max_hz > 0 {
        std::env::set_var("SHADOW_MAX_DISPLAY_HZ", max_hz.to_string());
    }
    eprintln!("[frame-pacing] display window={window_hz}Hz max={max_hz}Hz");
}

pub struct App {
    pub(super) paths: ShadowPaths,
    pub(super) engines: EnginePaths,
    pub(super) storage: Storage,
    pub(super) vault: Option<Vault>,
    pub(super) settings: Settings,
    /// Private (incognito) window: throwaway profile, no history /
    /// session persistence, extensions off. Set from TRIVANE_PRIVATE.
    pub(super) private: bool,
    pub(super) tabs: TabManager,
    /// Vertical-tabs overlay (spaces/groups/pins) keyed by `TabId`;
    /// `TabManager` stays the owner of the flat tab list and session.
    pub(super) workspace: Workspace,
    pub(super) sidebar_prefs: SidebarPrefs,
    /// False = horizontal tab strip in the headerbar (default);
    /// true = workspace sidebar beside the page stack.
    pub(super) vertical_tabs: bool,
    /// Bookmark bar under the toolbar (docs/BOOKMARK-BAR.md); created
    /// in `build_ui`, `None` until then.
    pub(super) bookmark_bar: Option<BookmarkBar>,
    /// Last rendered tab-layout signature (ids + pinned + active +
    /// orientation); `tick` re-renders only when it changes, which is
    /// how pin toggles from the context menu/palette reach the sidebar
    /// without those modules knowing about the workspace.
    pub(super) tab_layout_sig: tabs::TabLayoutSignature,
    /// Last rendered sidebar rows + container identity, so a tab
    /// switch (which calls `sync_tab_layout`) does not tear down
    /// and rebuild every section/group header and reparent every
    /// row when only the active tab changed.
    pub(super) sidebar_rows_cache: Option<(usize, Vec<shadow_core::workspace::SidebarRow>)>,
    /// Last rendered space-switcher signature (rail, active space,
    /// per-space id/name/icon/colour); rebuilt only on real change.
    pub(super) space_switcher_cache: Option<(bool, u64, Vec<(u64, String, String, String)>)>,
    pub(super) ui_tx: glib::Sender<UiEvent>,
    pub(super) ui_rx: Option<glib::Receiver<UiEvent>>,
    pub(super) me: Weak<RefCell<App>>,
    pub(super) initial_url: String,
    /// True when the user passed a URL on the command line; that URL opens
    /// as a new active tab on top of the restored (sleeping) session.
    pub(super) initial_url_explicit: bool,
    /// Session loaded from storage at startup, consumed by `build_ui`.
    pub(super) pending_session: Option<SessionSnapshot>,
    /// Workspace snapshot loaded beside the session (spaces/groups/
    /// essentials/keep-awake/splits, tab positions indexing into the
    /// saved session order), consumed by `restore_session`. `None`
    /// with a saved session means the load failed — see the guard below.
    pub(super) pending_workspace: Option<WorkspaceSnapshot>,
    /// Startup guard for workspace persistence: true only when it is
    /// safe to write the session+workspace pair — nothing was saved
    /// (fresh profile), the saved workspace restored successfully, or
    /// the user took an explicit tab action after startup. While
    /// false (saved session exists but restore has not succeeded),
    /// `save_session` writes the flat session only and never touches
    /// the stored workspace key, so a failed restore cannot replace
    /// the user's spaces/groups with a default workspace.
    pub(super) workspace_restored: bool,
    /// False during `build_ui`'s initial restore/open/save sequence;
    /// explicit-action detection for the guard above only counts
    /// actions after startup completes.
    pub(super) startup_complete: bool,
    /// Session metadata changed since the last save (flushed by `tick`).
    pub(super) session_dirty: bool,
    /// Backoff deadline after a failed session save: `tick` does not
    /// retry (DB write + stderr log) before this instant. `None`
    /// when the last save succeeded or none has failed yet.
    pub(super) session_retry_at: Option<Instant>,
    /// Live theme re-skin callback installed by `ui::run`;
    /// `apply_settings` pushes through it on a theme change instead
    /// of `ui::run` polling `settings.theme` every 500 ms.
    pub(super) theme_sink: Option<Rc<dyn Fn(ThemePreference)>>,

    // Window + chrome widgets.
    pub(super) window: Option<gtk::Window>,
    /// Headerbar (tab strip) + toolbar, stored so HTML5 fullscreen can
    /// hide the whole browser chrome like Chrome does.
    pub(super) chrome_header: Option<gtk::HeaderBar>,
    pub(super) chrome_toolbar: Option<gtk::Box>,
    /// True while a page (YouTube…) holds HTML5 fullscreen: chrome UI
    /// hidden, window fullscreen. Restored on leave-fullscreen/Esc.
    pub(super) html_fullscreen: bool,
    pub(super) stack: gtk::Stack,
    /// Horizontal tab strip: a `GtkFixed` whose children sit at
    /// slot X offsets owned by `tabs::sync_tab_layout` / the drag
    /// state machine, so animation and dragging only `move_` tabs
    /// (paint) and never relayout the strip per frame (M1).
    pub(super) tab_box: gtk::Fixed,
    /// Scroll host of the strip (kinetic touch scroll + wheel).
    pub(super) tab_scroll: gtk::ScrolledWindow,
    /// Current equal tab width in the strip (adaptive, Chrome-style).
    pub(super) tab_strip_width: f64,
    /// In-flight strip motion: drag session, FLIP animations,
    /// smooth-scroll target, frame ruler. See `strip::StripMotion`.
    pub(super) strip_motion: strip::StripMotion,
    /// Tab whose next click is the tail of a drag, not a select.
    pub(super) suppress_tab_click: Option<TabId>,
    /// Headerbar host of the horizontal strip (hidden in vertical mode).
    pub(super) tab_bar: gtk::Box,
    /// Sidebar panel placed beside the content stack (hidden by default).
    pub(super) sidebar_panel: gtk::Box,
    /// Rows container the sidebar renderer owns (cleared/rebuilt per
    /// render; tab widgets are reparented into it, never recreated).
    pub(super) sidebar_box: gtk::Box,
    pub(super) sidebar_space_label: gtk::Label,
    pub(super) btn_sidebar_toggle: gtk::Button,
    pub(super) addr: gtk::Entry,
    pub(super) btn_back: gtk::Button,
    pub(super) btn_forward: gtk::Button,
    pub(super) btn_reload: gtk::Button,
    pub(super) btn_stop: gtk::Button,
    pub(super) btn_star: gtk::Button,
    pub(super) engine_combo: gtk::ComboBoxText,
    pub(super) status_left: gtk::Label,
    pub(super) status_right: gtk::Label,
    pub(super) toast_revealer: gtk::Revealer,
    pub(super) toast_label: gtk::Label,
    pub(super) toast_seq: u64,
    pub(super) toast_until: Option<Instant>,
    pub(super) palette: palette_ui::PaletteUi,
    pub(super) omnibox: OmniboxUi,
    /// Headerbar split toggle (mirrors Ctrl+Alt+S / menu item).
    pub(super) btn_split_toggle: gtk::Button,
    /// Two-pane container: child1 = primary host (header + page stack),
    /// child2 = secondary host. Child2/headers stay hidden (no-show-all)
    /// until a split is created, so single-pane layout is unchanged.
    pub(super) split_paned: gtk::Paned,
    pub(super) split_primary_header: gtk::Box,
    pub(super) split_primary_btn: gtk::Button,
    pub(super) split_secondary_host: gtk::Box,
    pub(super) split_secondary_header: gtk::Box,
    pub(super) split_secondary_btn: gtk::Button,
    /// True while code (not the user dragging) sets the divider, so the
    /// position notify does not write a bogus ratio into the workspace.
    pub(super) split_syncing: bool,

    // Runtime state.
    pub(super) tab_uis: HashMap<TabId, TabUi>,
    pub(super) cef: Option<CefEngine>,
    pub(super) cef_ready: bool,
    pub(super) cef_pending: Vec<CefPending>,
    pub(super) cef_tabs: HashMap<u64, TabId>,
    pub(super) next_cef_id: u64,
    pub(super) servo_pids: HashSet<u32>,
    pub(super) perf: PerfUiCache,
    pub(super) servo_by_seq: HashMap<(TabId, u64), u32>,
    pub(super) suppress_combo: bool,
    pub(super) shutting_down: bool,
    pub(super) import_running: bool,
    pub(super) cef_restart_pending: bool,
    pub(super) last_content_size: (u32, u32),
}

/// Dispatch an action from a widget callback holding a `Weak` reference.
/// Uses `try_borrow_mut` so synchronous GTK signals fired while `App` is
/// already borrowed (e.g. `combo.set_active_id`) are ignored instead of
/// panicking.
pub fn send(weak: &Weak<RefCell<App>>, action: Action) {
    if let Some(rc) = weak.upgrade() {
        if let Ok(mut app) = rc.try_borrow_mut() {
            app.perform(action);
        }
    }
}

/// Run `f` with a temporary borrow of the app (used by dialog callbacks).
pub(crate) fn with_app<R>(weak: &Weak<RefCell<App>>, f: impl FnOnce(&mut App) -> R) -> Option<R> {
    let rc = weak.upgrade()?;
    let mut app = rc.try_borrow_mut().ok()?;
    Some(f(&mut app))
}

/// Arm the next `tick` as a one-shot timeout on the nearest real
/// deadline (`App::next_tick_delay`), re-arming after each run.
/// Stops when the app is gone. If the app is borrowed when the
/// timer fires (nested main loop, e.g. a modal dialog), the tick is
/// skipped and retried in 1 s — same cadence the old fixed timer
/// effectively had under a modal.
fn schedule_tick(weak: Weak<RefCell<App>>) {
    let delay = weak
        .upgrade()
        .and_then(|rc| rc.try_borrow().ok().map(|app| app.next_tick_delay()))
        .unwrap_or(Duration::from_secs(1));
    glib::timeout_add_local_once(delay, move || {
        let Some(rc) = weak.upgrade() else {
            return;
        };
        let ran = rc.try_borrow_mut().map(|mut app| app.tick()).is_ok();
        if ran {
            schedule_tick(weak);
        } else {
            glib::timeout_add_local_once(Duration::from_secs(1), move || schedule_tick(weak));
        }
    });
}

// ------------------------------------------------------------ main menu (⋮)

/// One row of the Chrome-style three-dot menu. Kept as plain data (no
/// GTK) so grouping, shortcuts and checked state are unit-testable;
/// `App::rebuild_main_menu` renders it.
#[derive(Clone, Debug)]
enum MenuEntry {
    Separator,
    Item {
        icon: &'static str,
        title: String,
        /// Right-aligned accelerator hint. Only chords that actually
        /// do something are shown — including chords whose only
        /// behaviour today is the "chưa hỗ trợ" toast (Ctrl+N,
        /// Ctrl+Shift+N), so the hint never promises a dead key.
        shortcut: Option<&'static str>,
        /// Renders a ✓ in the check column (current theme, group…).
        checked: bool,
        /// Backend does not exist yet: the row is dimmed, carries a
        /// "Chưa hỗ trợ" badge and toasts on click. Never silent.
        unsupported: bool,
        action: Action,
    },
    /// Row with a trailing › that swaps the popover content for its
    /// children (plus a "‹ Quay lại" row). Chrome fly-outs do not
    /// fit a GtkPopover anchored to the headerbar, so the submenu
    /// replaces the list in place, like Chrome on narrow windows.
    Submenu {
        icon: &'static str,
        title: String,
        children: Vec<MenuEntry>,
    },
    /// "Thu phóng  −  100%  +" row. Percent is the active tab's real
    /// level at menu-open time; −/+ step it without closing the
    /// popover and the label follows the applied level.
    Zoom {
        percent: i64,
    },
    /// Local-profile header row: avatar disc + two text lines.
    /// There is no account sign-in in Trivane, so the lines
    /// report the real local state (vault / saved passwords) and
    /// never invent a user name.
    Profile {
        title: String,
        subtitle: String,
    },
}

fn menu_item(
    icon: &'static str,
    title: impl Into<String>,
    shortcut: Option<&'static str>,
    action: Action,
) -> MenuEntry {
    MenuEntry::Item {
        icon,
        title: title.into(),
        shortcut,
        checked: false,
        unsupported: false,
        action,
    }
}

/// Row for a Chrome feature with no backend yet: shown (so the menu
/// shape matches Chrome and the gap is discoverable), badged
/// "Chưa hỗ trợ", and clicking toasts instead of doing nothing.
fn menu_unsupported(
    icon: &'static str,
    title: &'static str,
    shortcut: Option<&'static str>,
) -> MenuEntry {
    MenuEntry::Item {
        icon,
        title: title.into(),
        shortcut,
        checked: false,
        unsupported: true,
        action: Action::MenuUnsupported(title),
    }
}

/// Snapshot of live shell state the menu renders from. Built fresh
/// on every popover open in `rebuild_main_menu`, so zoom percent,
/// profile/vault state, groups and extension state are never stale.
struct MainMenuState {
    vertical_tabs: bool,
    split_open: bool,
    theme: ThemePreference,
    icon_theme: IconTheme,
    home_dashboard: bool,
    /// Active tab's real zoom percent (100 when never zoomed).
    zoom_percent: i64,
    /// Vault key file exists on disk.
    vault_exists: bool,
    /// Saved password records in storage.
    password_count: i64,
    /// (id, name, tab count, contains the active tab)
    groups: Vec<(GroupId, String, usize, bool)>,
    extensions_enabled: bool,
    extension_dir_count: usize,
    private: bool,
}

/// Menu contents in Chrome's (Vietnamese) order:
/// new tab/window/incognito · profile · passwords · history ·
/// downloads · bookmarks · tab groups · extensions · clear data ·
/// zoom · print · find · translate · find-and-edit · cast/save/share ·
/// more tools (submenu: palette, home, appearance, layout, import,
/// doctor, customize-home) · settings · help · quit.
///
/// Rows backed by a real feature dispatch its `Action`; rows without
/// a backend are `menu_unsupported` (badged + toast), never dead.
fn main_menu_entries(state: &MainMenuState) -> Vec<MenuEntry> {
    let profile_subtitle = if state.private {
        "Ẩn danh — không lưu lịch sử, cookie hay phiên; đóng cửa sổ là xóa sạch".to_string()
    } else if state.vault_exists {
        format!(
            "Chưa đăng nhập tài khoản · Vault cục bộ · {} mật khẩu đã lưu",
            state.password_count
        )
    } else {
        "Chưa đăng nhập tài khoản · Chưa tạo vault mật khẩu".to_string()
    };

    // "Nhóm thẻ" submenu: real workspace groups. Creating a group
    // with the active tab and moving the active tab between groups
    // reuse the tab context menu's paths (chrome.rs).
    let mut group_children = vec![menu_item(
        "＋",
        "Nhóm mới với thẻ này…",
        None,
        Action::NewGroupForActiveTab,
    )];
    if state.groups.is_empty() {
        group_children.push(menu_item(
            "▦",
            "Chưa có nhóm nào — tạo nhóm đầu tiên ở trên",
            None,
            Action::NewGroupForActiveTab,
        ));
    } else {
        group_children.push(MenuEntry::Separator);
        for (gid, name, count, has_active) in &state.groups {
            group_children.push(MenuEntry::Item {
                icon: "▦",
                title: format!("{name} ({count} thẻ)"),
                shortcut: None,
                checked: *has_active,
                unsupported: false,
                action: Action::AssignActiveTabToGroup(Some(*gid)),
            });
        }
        if state.groups.iter().any(|(_, _, _, has_active)| *has_active) {
            group_children.push(MenuEntry::Separator);
            group_children.push(menu_item(
                "✕",
                "Rời nhóm (thẻ hiện tại)",
                None,
                Action::AssignActiveTabToGroup(None),
            ));
        }
    }

    // "Tùy chỉnh trang chủ/ảnh nền": home layout + appearance
    // switches, plus the real Customize panel (wallpaper etc.).
    let mut customize_children = vec![MenuEntry::Item {
        icon: "▦",
        title: "Trang chủ dạng dashboard".into(),
        shortcut: None,
        checked: state.home_dashboard,
        unsupported: false,
        action: Action::ToggleHomeDashboard,
    }];
    for (icon, pref) in [
        ("◐", ThemePreference::System),
        ("☀", ThemePreference::Light),
        ("☾", ThemePreference::Dark),
    ] {
        customize_children.push(MenuEntry::Item {
            icon,
            title: format!("Giao diện: {}", pref.display_name().to_lowercase()),
            shortcut: None,
            checked: state.theme == pref,
            unsupported: false,
            action: Action::SetTheme(pref),
        });
    }
    for (icon, set) in [
        ("●", IconTheme::ChromeMaterial),
        ("○", IconTheme::Outline),
        ("◆", IconTheme::ShadowGlass),
    ] {
        customize_children.push(MenuEntry::Item {
            icon,
            title: format!("Bộ nút: {}", set.display_name()),
            shortcut: None,
            checked: state.icon_theme == set,
            unsupported: false,
            action: Action::SetIconTheme(set),
        });
    }
    customize_children.push(MenuEntry::Separator);
    // Real panel (dialogs::customize): appearance/accent/wallpaper.
    customize_children.push(menu_item(
        "🖼",
        "Ảnh nền + panel tùy chỉnh…",
        None,
        Action::ShowCustomize,
    ));

    // "Công cụ khác" submenu: Trivane extras that Chrome
    // parks here (palette/home/layout/import/doctor/customize).
    let more_tools = vec![
        menu_item("⚡", "Bảng lệnh", Some("Ctrl+K"), Action::ShowPalette),
        menu_item(
            "⌂",
            "Trang chủ",
            Some("Alt+Home"),
            Action::OpenUrl {
                url: "shadow://home".into(),
                new_tab: false,
            },
        ),
        MenuEntry::Submenu {
            icon: "✎",
            title: "Tùy chỉnh trang chủ/ảnh nền".into(),
            children: customize_children,
        },
        MenuEntry::Separator,
        menu_item(
            "▤",
            if state.vertical_tabs {
                "Tắt tab dọc (về tab ngang)"
            } else {
                "Bật tab dọc"
            },
            Some("Ctrl+Alt+V"),
            Action::ToggleVerticalTabs,
        ),
        menu_item(
            "◫",
            if state.split_open {
                "Đóng split (giữ cả hai tab)"
            } else {
                "Chia đôi màn hình"
            },
            Some("Ctrl+Alt+S"),
            // Toggle, not CloseSplit: one row whose label follows
            // the state, exactly like the headerbar split button.
            Action::ToggleSplit,
        ),
        MenuEntry::Separator,
        menu_item("⇩", "Nhập từ Chrome…", None, Action::ShowImport),
        menu_item("✓", "Kiểm tra môi trường", None, Action::ShowDoctor),
    ];

    vec![
        menu_item("＋", "Thẻ mới", Some("Ctrl+T"), Action::NewTab),
        menu_unsupported("▢", "Cửa sổ mới", Some("Ctrl+N")),
        menu_item(
            "🕶",
            "Cửa sổ ẩn danh mới",
            Some("Ctrl+Shift+N"),
            Action::NewPrivateWindow,
        ),
        MenuEntry::Separator,
        MenuEntry::Profile {
            title: if state.private {
                "🕶 Ẩn danh".into()
            } else {
                "Hồ sơ cục bộ".into()
            },
            subtitle: profile_subtitle,
        },
        MenuEntry::Separator,
        // Password manager is real; form autofill is not built yet,
        // so the row opens the manager (report notes the gap).
        menu_item(
            "🔑",
            "Mật khẩu và tự động điền",
            None,
            Action::ShowPasswords,
        ),
        menu_item("◷", "Nhật ký", Some("Ctrl+H"), Action::ShowHistory),
        menu_item(
            "⬇",
            "Tệp đã tải xuống",
            Some("Ctrl+J"),
            Action::ShowDownloads,
        ),
        menu_item(
            "☆",
            "Dấu trang và danh sách",
            Some("Ctrl+Shift+O"),
            Action::ShowBookmarks,
        ),
        MenuEntry::Submenu {
            icon: "▦",
            title: "Nhóm thẻ".into(),
            children: group_children,
        },
        // Extension dirs/enable flag are real settings (CEF); the
        // row opens Settings where the extension section lives.
        menu_item(
            "🧩",
            format!(
                "Tiện ích mở rộng ({}, {} thư mục)",
                if state.extensions_enabled {
                    "đang bật"
                } else {
                    "đang tắt"
                },
                state.extension_dir_count
            ),
            None,
            Action::ShowSettings,
        ),
        MenuEntry::Separator,
        menu_item(
            "🗑",
            "Xóa dữ liệu duyệt web",
            Some("Ctrl+Shift+Del"),
            Action::ClearBrowsingData,
        ),
        MenuEntry::Separator,
        MenuEntry::Zoom {
            percent: state.zoom_percent,
        },
        menu_item("🖨", "In", Some("Ctrl+P"), Action::PrintPage),
        menu_item(
            "⌕",
            "Tìm kiếm trên trang",
            Some("Ctrl+F"),
            Action::FindInPage,
        ),
        menu_unsupported("🌐", "Dịch", None),
        menu_unsupported("✎", "Tìm và chỉnh sửa", None),
        MenuEntry::Submenu {
            icon: "⇪",
            title: "Truyền, lưu và chia sẻ".into(),
            children: vec![
                menu_item("⧉", "Chép liên kết trang này", None, Action::CopyActiveUrl),
                menu_unsupported("⇩", "Lưu trang thành tệp", None),
                menu_unsupported("📺", "Truyền tới thiết bị khác", None),
            ],
        },
        MenuEntry::Separator,
        MenuEntry::Submenu {
            icon: "⚒",
            title: "Công cụ khác".into(),
            children: more_tools,
        },
        menu_item("⚙", "Cài đặt", Some("Ctrl+,"), Action::ShowSettings),
        menu_item("🎨", "Tùy chỉnh…", None, Action::ShowCustomize),
        MenuEntry::Submenu {
            icon: "?",
            title: "Trợ giúp".into(),
            children: vec![
                menu_item("✓", "Kiểm tra môi trường", None, Action::ShowDoctor),
                menu_item(
                    "⚡",
                    "Bảng lệnh (mọi lệnh)",
                    Some("Ctrl+K"),
                    Action::ShowPalette,
                ),
                menu_unsupported("ⓘ", "Giới thiệu Trivane", None),
            ],
        },
        MenuEntry::Separator,
        menu_item("⏻", "Thoát", None, Action::Quit),
    ]
}

/// Menu palette: light greys on the dark popover (Chrome dark menu),
/// scoped to `.sb-main-menu` so other popovers/menus keep their
/// skin. Loaded once from `build_ui` at APPLICATION+20, above the
/// base sheet in style.rs. Text #e8eaed, secondary #9aa0a6,
/// hover rgba(255,255,255,0.08) — no blue tint.
const MAIN_MENU_CSS: &str = r#"
.sb-main-menu {
  background-color: #292a2d;
  border: 1px solid rgba(255,255,255,0.10);
  border-radius: 14px;
  box-shadow: 0 4px 14px rgba(0,0,0,0.55);
  padding: 4px;
}
.sb-main-menu .menu-box { padding: 4px; }
.sb-main-menu .menu-item {
  background: transparent; background-image: none;
  border: none; box-shadow: none;
  padding: 7px 12px; border-radius: 9px;
  color: #e8eaed; font-size: 13.5px;
  transition: background-color 60ms ease-out;
}
.sb-main-menu .menu-item:hover { background-color: rgba(255,255,255,0.08); color: #ffffff; }
.sb-main-menu .menu-item:active { background-color: rgba(255,255,255,0.14); transition-duration: 0ms; }
.sb-main-menu .menu-item label { color: #e8eaed; }
.sb-main-menu .menu-shortcut { color: #9aa0a6; font-size: 12px; }
.sb-main-menu .menu-unsupported { opacity: 0.62; }
.sb-main-menu .menu-badge {
  color: #bdc1c6; background-color: rgba(255,255,255,0.09);
  font-size: 10.5px; font-weight: 700;
  border-radius: 999px; padding: 2px 8px;
}
.sb-main-menu separator { background-color: rgba(255,255,255,0.09); min-height: 1px; margin: 4px 8px; }
.sb-main-menu .menu-profile { padding: 6px 12px; }
.sb-main-menu .menu-avatar {
  background-color: #3c4043; color: #e8eaed;
  border-radius: 999px; font-size: 15px; font-weight: 700;
  padding: 7px 0;
}
.sb-main-menu .menu-profile-title { color: #e8eaed; font-size: 14px; font-weight: 700; }
.sb-main-menu .menu-profile-sub { color: #9aa0a6; font-size: 11.5px; }
.sb-main-menu .menu-zoom-btn {
  background: transparent; background-image: none;
  border: 1px solid rgba(255,255,255,0.14); box-shadow: none;
  color: #e8eaed; border-radius: 999px;
  min-width: 30px; min-height: 28px; padding: 0;
  font-size: 15px; font-weight: 700;
}
.sb-main-menu .menu-zoom-btn:hover { background-color: rgba(255,255,255,0.10); color: #ffffff; }
.sb-main-menu .menu-zoom-pct { color: #e8eaed; font-size: 13px; font-weight: 700; }
"#;

impl App {
    #[allow(deprecated)]
    pub fn new(initial_url: Option<String>) -> Result<Self, String> {
        let paths = ShadowPaths::discover();
        paths
            .ensure()
            .map_err(|e| format!("không tạo được thư mục dữ liệu: {e}"))?;
        let engines = EnginePaths::discover();
        let storage = Storage::open(&paths.db_path())
            .map_err(|e| format!("không mở được cơ sở dữ liệu: {e}"))?;
        let private = std::env::var_os("TRIVANE_PRIVATE").is_some();
        let mut settings = Settings::load(&storage);
        if private {
            // Extensions never run in a private window (Chrome
            // default), even if env named directories.
            settings.extensions_enabled = false;
            settings.extension_dirs.clear();
        }
        let policy = SleepPolicy::new(settings.tab_sleep_secs, settings.max_awake_background);
        let tabs = TabManager::new(policy);
        let (ui_tx, ui_rx) = glib::MainContext::channel::<UiEvent>(glib::Priority::DEFAULT_IDLE);
        let initial_url_explicit = initial_url.as_deref().is_some_and(|u| !u.trim().is_empty());
        let mut initial_url = match initial_url {
            Some(u) if !u.trim().is_empty() => shadow_core::url::normalize_user_input(&u),
            _ => "shadow://home".to_string(),
        };
        // Session restore: metadata only. Background tabs come back asleep
        // (see `restore_session`), so relaunch spawns at most one renderer.
        let mut pending_session = if private {
            None
        } else {
            match storage.load_session() {
                Ok(snap) => snap.filter(|snap| !snap.is_empty()),
                Err(e) => {
                    eprintln!("[session] không đọc được phiên đã lưu: {e}");
                    None
                }
            }
        };
        // Workspace snapshot beside the session. Storage synthesises a
        // legacy snapshot (one default space, pins kept) for profiles
        // saved before workspace persistence, and falls back to it on
        // corrupt/future-version values, so `None` here with a saved
        // session means a real IO error — the guard then keeps
        // `save_session` from overwriting a workspace we failed to read.
        let mut pending_workspace = if private {
            None
        } else {
            match storage.load_workspace_snapshot() {
                Ok(snap) => snap,
                Err(e) => {
                    eprintln!("[session] không đọc được workspace đã lưu: {e}");
                    None
                }
            }
        };
        // Startup preference (Settings → Khi khởi động): anything but
        // "restore" skips the saved session on a plain launch; an
        // explicit command-line URL always wins.
        if !initial_url_explicit {
            let prefs = dialogs::customize::UiPrefs::load(&storage);
            if matches!(prefs.startup.as_str(), "home" | "page") {
                pending_session = None;
                pending_workspace = None;
                if prefs.startup == "page" && !prefs.startup_page.trim().is_empty() {
                    initial_url = shadow_core::url::normalize_user_input(prefs.startup_page.trim());
                }
            }
        }
        // Nothing saved → the default workspace is the truth and may
        // persist from the first save. A saved session must restore
        // first (or the user acts explicitly) before the pair is written.
        let workspace_restored = pending_session.is_none();
        // Horizontal strip stays the default; SHADOW_VERTICAL_TABS=1
        // (or the header/menu toggle, Ctrl+Alt+V) opts into the sidebar.
        let vertical_tabs = std::env::var("SHADOW_VERTICAL_TABS")
            .map(|v| {
                matches!(
                    v.trim().to_ascii_lowercase().as_str(),
                    "1" | "true" | "vertical" | "yes"
                )
            })
            .unwrap_or(false);
        Ok(Self {
            paths,
            engines,
            storage,
            vault: None,
            settings,
            private,
            tabs,
            workspace: Workspace::new(),
            sidebar_prefs: SidebarPrefs::default(),
            vertical_tabs,
            bookmark_bar: None,
            tab_layout_sig: (0, Vec::new(), Vec::new()),
            sidebar_rows_cache: None,
            space_switcher_cache: None,
            ui_tx,
            ui_rx: Some(ui_rx),
            me: Weak::new(),
            initial_url,
            initial_url_explicit,
            pending_session,
            pending_workspace,
            workspace_restored,
            startup_complete: false,
            session_dirty: false,
            session_retry_at: None,
            theme_sink: None,
            window: None,
            chrome_header: None,
            chrome_toolbar: None,
            html_fullscreen: false,
            stack: gtk::Stack::new(),
            tab_box: gtk::Fixed::new(),
            tab_scroll: gtk::ScrolledWindow::new(
                None::<&gtk::Adjustment>,
                None::<&gtk::Adjustment>,
            ),
            tab_strip_width: tab_drag::TAB_WIDTH_MAX,
            strip_motion: strip::StripMotion::default(),
            suppress_tab_click: None,
            tab_bar: gtk::Box::new(gtk::Orientation::Horizontal, 4),
            sidebar_panel: gtk::Box::new(gtk::Orientation::Vertical, 0),
            sidebar_box: gtk::Box::new(gtk::Orientation::Vertical, 2),
            sidebar_space_label: gtk::Label::new(None),
            btn_sidebar_toggle: gtk::Button::new(),
            addr: gtk::Entry::new(),
            btn_back: gtk::Button::new(),
            btn_forward: gtk::Button::new(),
            btn_reload: gtk::Button::new(),
            btn_stop: gtk::Button::new(),
            btn_star: gtk::Button::new(),
            engine_combo: gtk::ComboBoxText::new(),
            status_left: gtk::Label::new(None),
            status_right: gtk::Label::new(None),
            toast_revealer: gtk::Revealer::new(),
            toast_label: gtk::Label::new(None),
            toast_seq: 0,
            toast_until: None,
            palette: palette_ui::PaletteUi::new(),
            omnibox: OmniboxUi::new(),
            btn_split_toggle: gtk::Button::new(),
            split_paned: gtk::Paned::new(gtk::Orientation::Horizontal),
            split_primary_header: gtk::Box::new(gtk::Orientation::Horizontal, 4),
            split_primary_btn: gtk::Button::new(),
            split_secondary_host: gtk::Box::new(gtk::Orientation::Vertical, 0),
            split_secondary_header: gtk::Box::new(gtk::Orientation::Horizontal, 4),
            split_secondary_btn: gtk::Button::new(),
            split_syncing: false,
            tab_uis: HashMap::new(),
            cef: None,
            cef_ready: false,
            cef_pending: Vec::new(),
            cef_tabs: HashMap::new(),
            next_cef_id: 1,
            servo_pids: HashSet::new(),
            perf: PerfUiCache::new(),
            servo_by_seq: HashMap::new(),
            suppress_combo: false,
            shutting_down: false,
            import_running: false,
            cef_restart_pending: false,
            last_content_size: (0, 0),
        })
    }

    pub fn build_ui(&mut self, rc: &AppRef) {
        // Seed the live icon set before any button is built so the
        // first paint already uses the persisted A/B/C choice.
        set_current_icon_theme(self.settings.icon_theme);
        self.me = Rc::downgrade(rc);
        let weak = self.me.clone();

        // ------------------------------------------------------ event channel
        if let Some(rx) = self.ui_rx.take() {
            let weak_ev = weak.clone();
            rx.attach(Some(&glib::MainContext::default()), move |event| {
                if let Some(rc) = weak_ev.upgrade() {
                    if let Ok(mut app) = rc.try_borrow_mut() {
                        app.handle_ui_event(event);
                    }
                }
                glib::ControlFlow::Continue
            });
        }

        // ------------------------------------------------------------- window
        let window = gtk::Window::new(gtk::WindowType::Toplevel);
        window.set_title(if self.private {
            "Trivane Ẩn danh"
        } else {
            "Trivane"
        });
        window.set_default_size(1240, 830);
        // Window identity comes from the prgname pinned in ui::run
        // ("shadowbrowser" = Wayland app_id / X11 WM_CLASS instance,
        // matching StartupWMClass in the .desktop file); gtk-rs no
        // longer exposes gtk_window_set_wmclass.
        {
            // Closing the window must end the process: without this
            // the widget dies but gtk::main() runs on headless
            // (engines alive, and a private window's throwaway
            // profile never wiped). Same teardown as Action::Quit.
            let weak_close = weak.clone();
            window.connect_delete_event(move |_, _| {
                with_app(&weak_close, |app| app.save_session());
                gtk::main_quit();
                glib::Propagation::Proceed
            });
        }
        window.style_context().add_class("shadow-window");
        window
            .style_context()
            .add_class(self.settings.icon_theme.css_class());

        // --------------------------------------------------------- header bar
        let header = gtk::HeaderBar::new();
        header.set_show_close_button(true);
        header.set_title(Some(if self.private {
            "Trivane Ẩn danh"
        } else {
            "Trivane"
        }));

        // Vertical/horizontal tab toggle: always visible in the header
        // so the way back is obvious whichever layout is active.
        set_button_icon(
            &self.btn_sidebar_toggle,
            &["sidebar-show-symbolic", "view-sidebar-symbolic"],
            "▤",
            16,
        );
        self.btn_sidebar_toggle.set_can_focus(false);
        self.btn_sidebar_toggle
            .set_tooltip_text(Some("Tab dọc (Ctrl+Alt+V)"));
        self.btn_sidebar_toggle
            .style_context()
            .add_class("tool-btn");
        self.btn_sidebar_toggle
            .style_context()
            .add_class("sidebar-toggle");
        {
            let w = weak.clone();
            self.btn_sidebar_toggle
                .connect_clicked(move |_| send(&w, Action::ToggleVerticalTabs));
        }

        // Split-view toggle, next to the vertical-tabs toggle so both
        // layout switches (and the way back) are always visible.
        set_button_icon(
            &self.btn_split_toggle,
            &["view-dual-symbolic", "view-grid-symbolic"],
            "◫",
            16,
        );
        self.btn_split_toggle.set_can_focus(false);
        self.btn_split_toggle.style_context().add_class("tool-btn");
        self.btn_split_toggle
            .set_tooltip_text(Some("Chia đôi màn hình (Ctrl+Alt+S)"));
        {
            let w = weak.clone();
            self.btn_split_toggle
                .connect_clicked(move |_| send(&w, Action::ToggleSplit));
        }

        let tab_bar = self.tab_bar.clone();
        tab_bar.set_hexpand(true);
        tab_bar.set_spacing(2);
        let tab_scroll = self.tab_scroll.clone();
        // External: no scrollbar ever (Chrome strip), still
        // scrollable via wheel/kinetic/edge auto-scroll.
        tab_scroll.set_policy(gtk::PolicyType::External, gtk::PolicyType::Never);
        tab_scroll.set_kinetic_scrolling(true);
        tab_scroll.set_overlay_scrolling(false);
        // Fixed 30px strip row: GtkButton natural height (~33px
        // theme metrics) would otherwise inflate the headerbar;
        // the pill's square bottom edge clips into the toolbar
        // exactly like Chrome's merged active tab.
        tab_scroll.set_propagate_natural_height(false);
        tab_scroll.set_min_content_height(30);
        tab_scroll.set_max_content_height(30);
        // Shrink-wrap to the tabs' natural width so the "+" button
        // sits immediately after the last tab (Chrome), instead of
        // the old fixed 260px viewport that left a dead gap with one
        // tab open. The box still caps the scroll area at the space
        // available, so with many tabs it scrolls rather than pushing
        // "+" (and the window controls) off-screen; min-content-width
        // keeps roughly one tab visible at that point.
        tab_scroll.set_propagate_natural_width(true);
        tab_scroll.set_min_content_width(96);
        tab_scroll.set_hexpand(false);
        tab_scroll.style_context().add_class("tab-scroll");
        // Tabs sit on the strip's bottom edge so the active tab merges
        // into the toolbar below, Chrome-style.
        self.tab_box.set_valign(gtk::Align::End);
        tab_scroll.add(&self.tab_box);
        // Wheel over the strip scrolls tabs horizontally with a
        // glide (strip.rs); handled on the strip itself so the
        // scrolled window's instant jump never also fires.
        self.tab_box
            .add_events(gtk::gdk::EventMask::SCROLL_MASK | gtk::gdk::EventMask::SMOOTH_SCROLL_MASK);
        {
            let w = weak.clone();
            self.tab_box.connect_scroll_event(move |_, event| {
                let (dx, dy) = event.delta();
                let delta = if dx.abs() > dy.abs() { dx } else { dy };
                let step = match event.direction() {
                    gtk::gdk::ScrollDirection::Smooth => delta * 48.0,
                    gtk::gdk::ScrollDirection::Down | gtk::gdk::ScrollDirection::Right => 120.0,
                    gtk::gdk::ScrollDirection::Up | gtk::gdk::ScrollDirection::Left => -120.0,
                    _ => 0.0,
                };
                if step != 0.0 {
                    with_app(&w, |app| app.strip_wheel(step));
                    glib::Propagation::Stop
                } else {
                    glib::Propagation::Proceed
                }
            });
        }
        tab_bar.pack_start(&tab_scroll, false, false, 0);
        let add_btn = gtk::Button::new();
        set_button_icon(&add_btn, &["list-add-symbolic"], "+", 16);
        add_btn.set_valign(gtk::Align::Center);
        add_btn.style_context().add_class("tab-add");
        add_btn.set_tooltip_text(Some("Tab mới (Ctrl+T)"));
        {
            let w = weak.clone();
            add_btn.connect_clicked(move |_| send(&w, Action::NewTab));
        }
        tab_bar.pack_start(&add_btn, false, false, 0);
        header.set_custom_title(Some(&tab_bar));

        // Main menu: Chrome-style three-dot (⋮) popover. Rows are
        // rebuilt on every open so the theme check mark and the
        // vertical/split labels always match the live shell state.
        let menu_btn = gtk::MenuButton::new();
        menu_btn.style_context().add_class("tool-btn");
        // Chrome's ⋮: GtkMenuButton ignores Button::set_image and
        // paints its own open-menu (≡) icon, so the vector dots go
        // in as the button's child widget instead.
        {
            // Themed Cairo vector (A/B/C), registered for live flips.
            let image = gtk::Image::new();
            image.set_valign(gtk::Align::Center);
            register_icon_image(&image, IconKind::Menu, 16);
            menu_btn.add(&image);
        }
        menu_btn.set_tooltip_text(Some("Tùy chỉnh và điều khiển Trivane"));
        let popover = gtk::Popover::new(None::<&gtk::Widget>);
        popover.style_context().add_class("sb-main-menu");
        if let Some(screen) = gdk::Screen::default() {
            let provider = gtk::CssProvider::new();
            let _ = provider.load_from_data(MAIN_MENU_CSS.as_bytes());
            gtk::StyleContext::add_provider_for_screen(
                &screen,
                &provider,
                gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 20,
            );
        }
        let menu_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
        menu_box.style_context().add_class("menu-box");
        menu_box.set_size_request(376, -1);
        self.rebuild_main_menu(&menu_box, &popover);
        {
            let w = weak.clone();
            let menu_box = menu_box.clone();
            let pop = popover.clone();
            popover.connect_show(move |_| {
                // If `App` is borrowed right now the previous rows
                // stay; they are at most one state change stale.
                with_app(&w, |app| app.rebuild_main_menu(&menu_box, &pop));
            });
        }
        // Chrome's menu is taller than small windows: scroll the
        // rows instead of letting the popover run off-screen.
        let menu_scroll =
            gtk::ScrolledWindow::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
        menu_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        menu_scroll.set_propagate_natural_height(true);
        menu_scroll.set_propagate_natural_width(true);
        // Without explicit floors the scrolled window collapses to
        // a sliver inside the popover (screenshot-verified): the
        // box's natural height is not propagated through the
        // viewport on first open.
        menu_scroll.set_min_content_width(384);
        menu_scroll.set_min_content_height(240);
        menu_scroll.set_max_content_height(560);
        menu_scroll.set_size_request(392, 560);
        menu_scroll.add(&menu_box);
        // The popover is its own toplevel: window.show_all() does
        // not recurse into it, so the scroll wrapper must be shown
        // explicitly or the menu opens as an empty sliver.
        menu_scroll.show_all();
        popover.connect_key_press_event(|pop, event| {
            if event.keyval() == gtk::gdk::keys::constants::Escape {
                pop.popdown();
                gtk::glib::Propagation::Stop
            } else {
                gtk::glib::Propagation::Proceed
            }
        });
        popover.add(&menu_scroll);
        menu_btn.set_popover(Some(&popover));
        window.set_titlebar(Some(&header));
        self.chrome_header = Some(header.clone());

        // ------------------------------------------------------------ toolbar
        let toolbar = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        toolbar.style_context().add_class("toolbar");
        self.chrome_toolbar = Some(toolbar.clone());

        for (btn, icons, glyph, tip) in [
            (
                &self.btn_back,
                &["go-previous-symbolic"][..],
                "◀",
                "Quay lại (Alt+←)",
            ),
            (
                &self.btn_forward,
                &["go-next-symbolic"][..],
                "▶",
                "Tiến tới (Alt+→)",
            ),
            (
                &self.btn_reload,
                &["view-refresh-symbolic"][..],
                "⟳",
                "Tải lại (Ctrl+R)",
            ),
            (
                &self.btn_stop,
                &["process-stop-symbolic", "window-close-symbolic"][..],
                "✕",
                "Dừng tải (Esc)",
            ),
        ] {
            set_button_icon(btn, icons, glyph, 16);
            btn.set_tooltip_text(Some(tip));
            btn.set_can_focus(false);
            btn.style_context().add_class("tool-btn");
            toolbar.pack_start(btn, false, false, 0);
        }
        {
            let w = weak.clone();
            self.btn_back
                .connect_clicked(move |_| send(&w, Action::Back));
            let w = weak.clone();
            self.btn_forward
                .connect_clicked(move |_| send(&w, Action::Forward));
            let w = weak.clone();
            self.btn_reload
                .connect_clicked(move |_| send(&w, Action::Reload));
            let w = weak.clone();
            self.btn_stop
                .connect_clicked(move |_| send(&w, Action::Stop));
        }

        let home_btn = gtk::Button::new();
        set_button_icon(&home_btn, &["go-home-symbolic"], "⌂", 16);
        home_btn.set_tooltip_text(Some("Trang chủ (Alt+Home)"));
        home_btn.set_can_focus(false);
        home_btn.style_context().add_class("tool-btn");
        {
            let w = weak.clone();
            home_btn.connect_clicked(move |_| {
                send(
                    &w,
                    Action::OpenUrl {
                        url: "shadow://home".into(),
                        new_tab: false,
                    },
                )
            });
        }
        toolbar.pack_start(&home_btn, false, false, 0);

        self.addr.set_placeholder_text(Some(OMNIBOX_PLACEHOLDER));
        self.addr.set_hexpand(true);
        self.addr.set_width_chars(40);
        self.addr.style_context().add_class("addr-entry");
        // Omnibox popover (shadow_core::omnibox::rank_suggestions over
        // tabs/bookmarks/history) + lock icon; replaces EntryCompletion.
        self.wire_omnibox(&weak);
        toolbar.pack_start(&self.addr, true, true, 0);

        self.engine_combo.append(Some("auto"), "Auto");
        self.engine_combo.append(Some("servo"), "Servo");
        self.engine_combo.append(Some("webkit"), "WebKit");
        self.engine_combo.append(Some("chromium"), "CEF");
        self.engine_combo.set_active_id(Some("auto"));
        self.engine_combo.set_tooltip_text(Some(
            "Nhân trình duyệt cho tab này: Auto tự chọn nhẹ nhất, lỗi thì tự dự phòng",
        ));
        self.engine_combo.set_can_focus(false);
        self.engine_combo.style_context().add_class("combo");
        {
            let w = weak.clone();
            self.engine_combo.connect_changed(move |combo| {
                let id = combo
                    .active_id()
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| "auto".into());
                let Some(pref) = EnginePreference::parse(&id) else {
                    return;
                };
                if let Some(rc) = w.upgrade() {
                    if let Ok(mut app) = rc.try_borrow_mut() {
                        if app.suppress_combo {
                            return;
                        }
                        app.perform(Action::SetPreference(pref));
                    }
                }
            });
        }
        set_button_icon(
            &self.btn_star,
            &["non-starred-symbolic", "starred-symbolic"],
            "☆",
            16,
        );
        self.btn_star
            .set_tooltip_text(Some("Thêm dấu trang cho tab này (Ctrl+D)"));
        self.btn_star.set_can_focus(false);
        self.btn_star.style_context().add_class("tool-btn");
        {
            let w = weak.clone();
            self.btn_star
                .connect_clicked(move |_| send(&w, Action::ToggleBookmark));
        }
        toolbar.pack_start(&self.btn_star, false, false, 0);
        {
            // Layers mark so the engine combo reads as "engine" at a
            // glance in every icon set; registered for live flips.
            let engine_icon = gtk::Image::new();
            engine_icon.set_valign(gtk::Align::Center);
            engine_icon.set_tooltip_text(Some(
                "Nhân trình duyệt cho tab này: Auto tự chọn nhẹ nhất, lỗi thì tự dự phòng",
            ));
            register_icon_image(&engine_icon, IconKind::Layers, 16);
            toolbar.pack_start(&engine_icon, false, false, 0);
        }
        toolbar.pack_start(&self.engine_combo, false, false, 0);
        toolbar.pack_start(&self.btn_sidebar_toggle, false, false, 0);
        toolbar.pack_start(&self.btn_split_toggle, false, false, 0);
        for (icons, glyph, tip, action) in [
            (
                &["folder-download-symbolic", "emblem-downloads-symbolic"][..],
                "⬇",
                "Tải xuống (Ctrl+J)",
                Action::ShowDownloads,
            ),
            (
                &["avatar-default-symbolic", "user-info-symbolic"][..],
                "◉",
                "Hồ sơ / Cài đặt",
                Action::ShowSettings,
            ),
        ] {
            let btn = gtk::Button::new();
            set_button_icon(&btn, icons, glyph, 16);
            btn.set_tooltip_text(Some(tip));
            btn.set_can_focus(false);
            btn.style_context().add_class("tool-btn");
            let w = weak.clone();
            btn.connect_clicked(move |_| send(&w, action.clone()));
            toolbar.pack_start(&btn, false, false, 0);
        }
        if self.private {
            let badge = gtk::Label::new(Some("🕶 Ẩn danh"));
            badge.style_context().add_class("private-badge");
            badge.set_tooltip_text(Some(
                "Chế độ ẩn danh: không lưu lịch sử/cookie/phiên, đóng cửa sổ là xóa sạch",
            ));
            toolbar.pack_start(&badge, false, false, 0);
        }
        toolbar.pack_start(&menu_btn, false, false, 0);

        // ------------------------------------------------------- content area
        let content_overlay = gtk::Overlay::new();
        content_overlay.set_hexpand(true);
        content_overlay.set_vexpand(true);
        self.stack.set_hexpand(true);
        self.stack.set_vexpand(true);

        // Split view: primary host (pane header + the usual page stack)
        // and secondary host (pane header + the partner tab's page,
        // reparented in on split, back into the stack on close) sit in
        // a horizontal Paned. Headers/secondary host start hidden
        // (re-hidden right after `window.show_all()` below) until a
        // split exists, so the default single-pane layout, session
        // restore and palette overlay are untouched.
        for (header, btn, primary) in [
            (&self.split_primary_header, &self.split_primary_btn, true),
            (
                &self.split_secondary_header,
                &self.split_secondary_btn,
                false,
            ),
        ] {
            header.style_context().add_class("toolbar");
            header.set_visible(false);
            btn.set_can_focus(false);
            btn.set_hexpand(true);
            btn.style_context().add_class("tool-btn");
            btn.set_tooltip_text(Some(if primary {
                "Pane trái — bấm để tập trung (Ctrl+Alt+←)"
            } else {
                "Pane phải — bấm để tập trung (Ctrl+Alt+→)"
            }));
            {
                let w = weak.clone();
                btn.connect_clicked(move |_| send(&w, Action::FocusSplitPane { primary }));
            }
            header.pack_start(btn, true, true, 0);
            let close_btn = gtk::Button::with_label("Đóng split");
            set_button_icon(&close_btn, &["window-close-symbolic"], "✕", 16);
            close_btn.set_can_focus(false);
            close_btn.style_context().add_class("tool-btn");
            close_btn.set_tooltip_text(Some("Đóng split, giữ cả hai tab (Ctrl+Alt+S)"));
            {
                let w = weak.clone();
                close_btn.connect_clicked(move |_| send(&w, Action::CloseSplit));
            }
            header.pack_end(&close_btn, false, false, 0);
        }
        let primary_host = gtk::Box::new(gtk::Orientation::Vertical, 0);
        primary_host.pack_start(&self.split_primary_header, false, false, 0);
        primary_host.pack_start(&self.stack, true, true, 0);
        self.split_secondary_host.set_visible(false);
        self.split_secondary_host
            .pack_start(&self.split_secondary_header, false, false, 0);
        self.split_paned.set_hexpand(true);
        self.split_paned.set_vexpand(true);
        // shrink=true: pane content (home dashboard, WebKit) may have a
        // large natural width; the divider must still reach 50/50.
        self.split_paned.pack1(&primary_host, true, true);
        self.split_paned
            .pack2(&self.split_secondary_host, true, true);
        {
            // Dragging the divider persists the ratio into the workspace
            // SplitPair (clamped 200..=800 permille by shadow-core).
            let w = weak.clone();
            self.split_paned.connect_position_notify(move |paned| {
                let width = paned.allocated_width();
                if width < 200 {
                    return;
                }
                let ratio = ((paned.position() as i64 * 1000) / width as i64).clamp(0, 1000) as u16;
                with_app(&w, |app| app.on_split_divider_moved(ratio));
            });
        }
        content_overlay.add(&self.split_paned);

        self.toast_label.set_line_wrap(true);
        self.toast_label.set_max_width_chars(90);
        self.toast_label.style_context().add_class("toast");
        // No toast animation at all: `harden_toast` enforces
        // None/0 forever (black-box guard), and instant feedback
        // costs zero repaint frames on weak GPUs (i3-4350/R7 430).
        self.toast_revealer
            .set_transition_type(gtk::RevealerTransitionType::None);
        self.toast_revealer.set_transition_duration(0);
        self.toast_revealer.set_halign(gtk::Align::Center);
        self.toast_revealer.set_valign(gtk::Align::End);
        self.toast_revealer.set_margin_bottom(12);
        self.toast_revealer.add(&self.toast_label);
        self.toast_revealer.set_reveal_child(false);
        content_overlay.add_overlay(&self.toast_revealer);
        content_overlay.set_overlay_pass_through(&self.toast_revealer, true);

        // Command palette (Ctrl+K / Ctrl+Shift+P) floats above the page
        // and the toast; hidden until summoned, shown instantly.
        let palette_root = self.build_palette(&weak, &window);
        content_overlay.add_overlay(&palette_root);

        // ---------------------------------------------------------- statusbar
        // Hidden by default (Chrome has no permanent status strip;
        // the page gets the full height). The labels keep updating in
        // `sync_chrome` and stay in the a11y tree, and
        // SHADOW_STATUS_BAR=1 brings the strip back for debugging.
        let show_status_bar = std::env::var("SHADOW_STATUS_BAR")
            .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
            .unwrap_or(false);
        let status = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        status.style_context().add_class("statusbar");
        if show_status_bar {
            status.set_visible(true);
        } else {
            // no_show_all so the window's show_all() cannot resurrect
            // the strip (it would also block the labels, which is
            // why it is only set on the hidden path).
            status.set_no_show_all(true);
            status.set_visible(false);
        }
        self.status_left.set_xalign(0.0);
        self.status_left.set_hexpand(true);
        self.status_left.set_ellipsize(pango::EllipsizeMode::End);
        self.status_left.style_context().add_class("status-label");
        self.status_right.set_xalign(1.0);
        self.status_right.style_context().add_class("status-right");
        status.pack_start(&self.status_left, true, true, 0);
        status.pack_end(&self.status_right, false, false, 0);

        // ------------------------------------------- vertical-tabs sidebar
        // Panel sits beside the page stack; `sidebar_box` inside the
        // scroll area is the container `render_sidebar_rows` owns.
        // Header (space name + new-tab) lives outside `sidebar_box`
        // because every render clears that box's children.
        self.sidebar_panel
            .style_context()
            .add_class("sidebar-panel");
        self.sidebar_panel
            .set_size_request(self.sidebar_prefs.width_px as i32, -1);
        let sidebar_header = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        sidebar_header.style_context().add_class("sidebar-header");
        self.sidebar_space_label
            .style_context()
            .add_class("sidebar-space");
        self.sidebar_space_label.set_xalign(0.0);
        self.sidebar_space_label.set_hexpand(true);
        self.sidebar_space_label
            .set_ellipsize(pango::EllipsizeMode::End);
        sidebar_header.pack_start(&self.sidebar_space_label, true, true, 0);
        let sidebar_add = gtk::Button::new();
        set_button_icon(&sidebar_add, &["list-add-symbolic"], "+", 16);
        sidebar_add.style_context().add_class("sidebar-add");
        sidebar_add.set_can_focus(false);
        sidebar_add.set_tooltip_text(Some("Tab mới (Ctrl+T)"));
        {
            let w = weak.clone();
            sidebar_add.connect_clicked(move |_| send(&w, Action::NewTab));
        }
        sidebar_header.pack_end(&sidebar_add, false, false, 0);
        self.sidebar_panel
            .pack_start(&sidebar_header, false, false, 0);

        let sidebar_scroll =
            gtk::ScrolledWindow::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
        sidebar_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        sidebar_scroll.set_vexpand(true);
        sidebar_scroll.style_context().add_class("sidebar-scroll");
        self.sidebar_box.style_context().add_class("sidebar-box");
        sidebar_scroll.add(&self.sidebar_box);
        self.sidebar_panel
            .pack_start(&sidebar_scroll, true, true, 0);
        // Visibility is owned by `sync_tab_layout` (called right after
        // `window.show_all()` below): horizontal strip is the default,
        // so the panel starts hidden unless vertical mode was opted in.

        let content_row = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        content_row.pack_start(&self.sidebar_panel, false, false, 0);
        content_row.pack_start(&content_overlay, true, true, 0);

        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.pack_start(&toolbar, false, false, 0);
        // Bookmark bar (docs/BOOKMARK-BAR.md mục 3): widget owns its
        // visibility/overflow; actions map onto the app Action bus,
        // Delete goes through with_app (no Action variant for it).
        let bar = {
            let w = weak.clone();
            BookmarkBar::new(move |action| match action {
                BookmarkBarAction::Open { url, new_tab } => {
                    send(&w, Action::OpenUrl { url, new_tab })
                }
                BookmarkBarAction::OpenAll { urls } => {
                    for url in urls {
                        send(&w, Action::OpenUrl { url, new_tab: true });
                    }
                }
                BookmarkBarAction::ShowAll => send(&w, Action::ShowBookmarks),
                BookmarkBarAction::Delete { id } => {
                    with_app(&w, |app| {
                        app.delete_bookmark(id);
                        app.toast("Đã bỏ dấu trang");
                    });
                }
            })
        };
        dialogs::customize::apply_visual_prefs(&self.storage);
        root.pack_start(bar.widget(), false, false, 0);
        self.bookmark_bar = Some(bar);
        self.refresh_bookmark_bar();
        root.pack_start(&content_row, true, true, 0);
        root.pack_start(&status, false, false, 0);
        window.add(&root);

        // ------------------------------------------------- global shortcuts
        {
            let w = weak.clone();
            window.connect_key_press_event(move |_win, ev| {
                let state = ev.state();
                let ctrl = state.contains(gdk::ModifierType::CONTROL_MASK);
                let alt = state.contains(gdk::ModifierType::MOD1_MASK);
                let shift = state.contains(gdk::ModifierType::SHIFT_MASK);
                let name = ev
                    .keyval()
                    .name()
                    .map(|n| n.to_ascii_lowercase())
                    .unwrap_or_default();
                // Library chords shown in the ⋮ menu. Page viewports
                // intercept Ctrl+H / Ctrl+Shift+O themselves (shortcut
                // registry) and stop propagation, so these window-level
                // arms only fire when focus is on the chrome; Ctrl+J
                // (downloads, Chrome) is not in the registry yet.
                if ctrl && !alt && shift && name == "o" {
                    send(&w, Action::ShowBookmarks);
                    return glib::Propagation::Stop;
                }
                if ctrl && !alt {
                    match name.as_str() {
                        "t" => {
                            send(&w, Action::NewTab);
                            return glib::Propagation::Stop;
                        }
                        "h" if !shift => {
                            send(&w, Action::ShowHistory);
                            return glib::Propagation::Stop;
                        }
                        "j" if !shift => {
                            send(&w, Action::ShowDownloads);
                            return glib::Propagation::Stop;
                        }
                        "w" => {
                            with_app(&w, |app| {
                                if let Some(id) = app.tabs.active_id() {
                                    app.perform(Action::CloseTab(id));
                                }
                            });
                            return glib::Propagation::Stop;
                        }
                        "l" => {
                            with_app(&w, |app| app.focus_address());
                            return glib::Propagation::Stop;
                        }
                        "r" => {
                            send(&w, Action::Reload);
                            return glib::Propagation::Stop;
                        }
                        _ => {}
                    }
                }
                if ctrl && alt && name == "v" {
                    send(&w, Action::ToggleVerticalTabs);
                    return glib::Propagation::Stop;
                }
                if ctrl && alt && name == "s" {
                    send(&w, Action::ToggleSplit);
                    return glib::Propagation::Stop;
                }
                if ctrl && alt && name == "left" {
                    send(&w, Action::FocusSplitPane { primary: true });
                    return glib::Propagation::Stop;
                }
                if ctrl && alt && name == "right" {
                    send(&w, Action::FocusSplitPane { primary: false });
                    return glib::Propagation::Stop;
                }
                if name == "f11" {
                    with_app(&w, |app| {
                        let on = !app.html_fullscreen;
                        app.set_html_fullscreen(on);
                    });
                    return glib::Propagation::Stop;
                }
                if name == "f5" {
                    send(&w, Action::Reload);
                    return glib::Propagation::Stop;
                }
                if alt && name == "left" {
                    send(&w, Action::Back);
                    return glib::Propagation::Stop;
                }
                if alt && name == "right" {
                    send(&w, Action::Forward);
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            });
        }

        // Keep headless engine viewports in sync with the content area.
        {
            let w = weak.clone();
            self.stack.connect_size_allocate(move |_stack, alloc| {
                let width = alloc.width().max(1) as u32;
                let height = alloc.height().max(1) as u32;
                if let Some(rc) = w.upgrade() {
                    if let Ok(mut app) = rc.try_borrow_mut() {
                        app.on_content_resized(width, height);
                    }
                }
            });
        }

        {
            let w = weak.clone();
            window.connect_size_allocate(move |_, alloc| {
                with_app(&w, |app| app.strip_window_resized(alloc.width()));
            });
        }
        publish_display_refresh_rates(&window);
        window.show_all();
        self.toast_revealer.set_reveal_child(false);
        // Split chrome starts hidden; `create_split_pair` shows it.
        self.split_primary_header.set_visible(false);
        self.split_secondary_header.set_visible(false);
        self.split_secondary_host.set_visible(false);
        self.window = Some(window);
        // Apply the initial tab orientation before the first tab lands
        // (hides the sidebar in the default horizontal mode).
        self.sync_tab_layout();

        // First tab(s): restore the saved session when there is one.
        // Background tabs return asleep and only the active tab loads, so
        // restore spawns at most one renderer. An explicit command-line URL
        // opens as a new active tab instead of loading the restored active
        // tab (which then stays asleep in the background).
        let explicit = self.initial_url_explicit;
        let restored = self.restore_session(!explicit);
        if explicit || !restored {
            let url = self.initial_url.clone();
            self.open_new_tab(url, true);
        }
        self.save_session();
        self.sync_chrome();
        self.sync_tab_layout();
        // Startup sequence done: from here, tab actions are the user's
        // and may lift the workspace-persistence guard (see
        // `workspace_restored`).
        self.startup_complete = true;
        // SHADOW_SPLIT=1 opts into split view at startup (same spirit as
        // SHADOW_VERTICAL_TABS); refuses cleanly on Servo/CEF tabs.
        if std::env::var("SHADOW_SPLIT")
            .map(|v| {
                matches!(
                    v.trim().to_ascii_lowercase().as_str(),
                    "1" | "true" | "split" | "yes"
                )
            })
            .unwrap_or(false)
        {
            self.toggle_split();
        }

        // Watchdog + background tab sleep timer. One-shot chain,
        // re-armed on the nearest real deadline (see
        // `next_tick_delay`) instead of a fixed 1 s wakeup forever:
        // idle with nothing loading/toasting/saving wakes every
        // 2 s (focused) / 5 s (unfocused) / 15 s (unmapped), and
        // the tick body itself is gated to near-zero when nothing
        // is due.
        schedule_tick(weak.clone());
    }

    // ------------------------------------------------------------ omnibox

    /// Wire the address entry to the suggestion popover + lock icon.
    /// Called once from `build_ui`; every callback goes through
    /// `with_app`, so programmatic `set_text` while `App` is borrowed
    /// (arrow-key fill, inline suffix, `sync_chrome`) cannot re-enter
    /// the ranking path.
    fn wire_omnibox(&mut self, weak: &Weak<RefCell<App>>) {
        if self.omnibox.wired {
            return;
        }
        self.omnibox.wired = true;
        if let Some(screen) = gdk::Screen::default() {
            let provider = gtk::CssProvider::new();
            let _ = provider.load_from_data(OMNIBOX_CSS.as_bytes());
            gtk::StyleContext::add_provider_for_screen(
                &screen,
                &provider,
                gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 10,
            );
        }
        self.omnibox.popover.set_relative_to(Some(&self.addr));
        self.omnibox.site_popover.set_relative_to(Some(&self.addr));
        if let Some(acc) = self.omnibox.list.accessible() {
            gtk::atk::prelude::AtkObjectExt::set_role(&acc, gtk::atk::Role::ListBox);
            gtk::atk::prelude::AtkObjectExt::set_name(&acc, "Gợi ý địa chỉ");
        }
        self.addr
            .set_icon_activatable(gtk::EntryIconPosition::Primary, true);
        self.update_address_security_icon();

        // Typing re-ranks. The inline suffix is part of the entry text,
        // so ignore the echo of our own completion paint.
        {
            let w = weak.clone();
            self.addr.connect_changed(move |entry| {
                let text = entry.text().to_string();
                with_app(&w, |app| app.on_omnibox_changed(&text));
            });
        }
        // A real click in the entry is deliberate engagement: arm
        // the focus-open below and select the whole address on first
        // engagement (deferred to idle so the click's own caret
        // placement has landed and cannot collapse the selection).
        // GTK's initial programmatic focus at startup stays unarmed
        // and must not pop suggestions on its own.
        {
            let w = weak.clone();
            self.addr.connect_button_press_event(move |entry, _| {
                let already_focused = entry.has_focus();
                let was_armed = with_app(&w, |app| {
                    let was = app.omnibox.focus_open_armed;
                    app.omnibox.focus_open_armed = true;
                    was
                })
                .unwrap_or(true);
                // Chrome: the first click into the omnibox selects
                // the whole address (typing replaces it); a click
                // while already editing just moves the caret (and
                // double-click still selects a word). "First" also
                // covers GTK's programmatic startup focus: the entry
                // may already hold focus before the user ever
                // engaged it (`was_armed == false`), which is exactly
                // the shadow://home click that used to do nothing.
                let first_engage = !already_focused || !was_armed;
                let w2 = w.clone();
                glib::idle_add_local_once(move || {
                    with_app(&w2, |app| {
                        if !app.addr.has_focus() {
                            return;
                        }
                        if first_engage {
                            if is_home_url(&app.addr.text()) {
                                app.addr.set_text("");
                            } else {
                                app.addr.select_region(0, -1);
                            }
                        }
                        app.open_omnibox_for_focus();
                    });
                });
                glib::Propagation::Proceed
            });
        }
        // Focus: zero-suggest when the whole address is selected
        // (Ctrl+L / click-to-select-all), otherwise rank what's there.
        // Deferred to idle so `focus_address`'s select-all has landed.
        // Gated on `focus_open_armed` in `open_omnibox_for_focus`.
        {
            let w = weak.clone();
            self.addr.connect_focus_in_event(move |_, _| {
                let w2 = w.clone();
                glib::idle_add_local_once(move || {
                    with_app(&w2, |app| {
                        if app.addr.has_focus() {
                            app.open_omnibox_for_focus();
                        }
                    });
                });
                glib::Propagation::Proceed
            });
        }
        // Focus leaving the entry closes the popover — deferred, so a
        // click on a row (activation) lands before the idle close.
        {
            let w = weak.clone();
            self.addr.connect_focus_out_event(move |_, _| {
                let w2 = w.clone();
                glib::idle_add_local_once(move || {
                    with_app(&w2, |app| {
                        if !app.addr.has_focus() {
                            app.close_omnibox();
                        }
                    });
                });
                glib::Propagation::Proceed
            });
        }
        // Navigation keys + Enter (Ctrl/Alt+Enter = new tab, which
        // `connect_activate` alone cannot see).
        {
            let w = weak.clone();
            self.addr.connect_key_press_event(move |_, ev| {
                let name = ev
                    .keyval()
                    .name()
                    .map(|n| n.to_ascii_lowercase())
                    .unwrap_or_default();
                let state = ev.state();
                let handled = with_app(&w, |app| {
                    app.on_omnibox_key(
                        &name,
                        state.contains(gdk::ModifierType::CONTROL_MASK),
                        state.contains(gdk::ModifierType::SHIFT_MASK),
                        state.contains(gdk::ModifierType::MOD1_MASK),
                    )
                })
                .unwrap_or(false);
                if handled {
                    glib::Propagation::Stop
                } else {
                    glib::Propagation::Proceed
                }
            });
            let w = weak.clone();
            self.addr.connect_activate(move |_| {
                // Fallback path (programmatic activation); the key
                // handler above claims real Enter presses first.
                with_app(&w, |app| app.activate_omnibox_selection(false));
            });
        }
        // Lock/page icon at the left end: site-information popover.
        {
            let w = weak.clone();
            self.addr.connect_icon_press(move |_, pos, _| {
                if pos == gtk::EntryIconPosition::Primary {
                    with_app(&w, |app| app.show_site_info());
                }
            });
        }
        // Row click = Enter on that row; middle click = new tab.
        {
            let w = weak.clone();
            self.omnibox.list.connect_row_activated(move |_, row| {
                let idx = row.index();
                if idx >= 0 {
                    with_app(&w, |app| app.execute_omnibox(idx as usize, false));
                }
            });
            let w = weak.clone();
            self.omnibox
                .list
                .connect_button_press_event(move |list, ev| {
                    if ev.button() != 2 {
                        return glib::Propagation::Proceed;
                    }
                    let (_, y) = ev.position();
                    if let Some(row) = list.row_at_y(y as i32) {
                        let idx = row.index();
                        if idx >= 0 {
                            with_app(&w, |app| app.execute_omnibox(idx as usize, true));
                            return glib::Propagation::Stop;
                        }
                    }
                    glib::Propagation::Proceed
                });
        }
    }

    fn on_omnibox_changed(&mut self, text: &str) {
        // `is_focus()` goes false while the popover grab is up even
        // though keystrokes still land in the entry, so gate on
        // has_focus / popover-open instead. Programmatic set_text
        // while App is borrowed never reaches here (with_app); the
        // armed check covers the rest (idle paints, session restore)
        // — real typing arms first via `on_omnibox_key`/click.
        if !self.omnibox.focus_open_armed && !self.omnibox.open {
            return;
        }
        if !self.addr.has_focus() && !self.omnibox.open {
            return;
        }
        if self.omnibox.inline_full.as_deref() == Some(text) {
            return; // echo of the inline-completion paint
        }
        self.refresh_omnibox(text, true);
    }

    fn open_omnibox_for_focus(&mut self) {
        // Startup/programmatic focus (GTK focuses the entry on map;
        // it is the toolbar's first focusable widget) must not pop
        // suggestions over the page. Only a user who clicked, typed,
        // or pressed Ctrl+L gets the focus-open.
        if !self.omnibox.focus_open_armed {
            return;
        }
        // Clicking the lock icon focuses the entry and opens site
        // info; the deferred focus-in must not reopen suggestions
        // on top of it.
        if self.omnibox.site_popover.is_visible() {
            return;
        }
        let text = self.addr.text().to_string();
        let all_selected = !text.is_empty()
            && self
                .addr
                .selection_bounds()
                .is_some_and(|(a, b)| a == 0 && b as usize == text.chars().count());
        if all_selected {
            // Zero-suggest: recent/frequent pages, no default row for
            // the address already sitting selected in the entry.
            self.refresh_omnibox("", false);
        } else {
            self.refresh_omnibox(&text.clone(), false);
        }
    }

    /// Snapshot sources, rank, render, show. `query` is what the user
    /// typed; `apply_inline` paints the grey completion suffix (only
    /// on real typing, never on focus/arrow restore).
    fn refresh_omnibox(&mut self, query: &str, apply_inline: bool) {
        let was_open = self.omnibox.open;
        let tabs = self.omnibox_tab_snapshot();
        let history: Vec<PaletteHistory> = self
            .storage
            .history(200, None)
            .unwrap_or_default()
            .iter()
            .map(PaletteHistory::from)
            .collect();
        let bookmarks: Vec<PaletteBookmark> = self
            .bookmarks(None)
            .iter()
            .map(PaletteBookmark::from)
            .collect();
        let input = OmniboxInput {
            query,
            tabs: &tabs,
            history: &history,
            bookmarks: &bookmarks,
            active_tab: self.tabs.active_id(),
            now: unix_now(),
            options: {
                // Persisted engine (`ui.search_engine`, default
                // Google) drives both the search URL and the
                // "Tìm Google: …" row label.
                let engine_id = dialogs::customize::UiPrefs::load(&self.storage).search_engine;
                OmniboxOptions {
                    search_template: dialogs::customize::search_template(&engine_id).to_string(),
                    search_engine_name: dialogs::customize::SEARCH_ENGINES
                        .iter()
                        .find(|(id, _, _)| *id == engine_id)
                        .map(|(_, label, _)| label.to_string())
                        .unwrap_or_else(|| "Google".to_string()),
                    ..OmniboxOptions::default()
                }
            },
        };
        self.omnibox.items = rank_suggestions(&input);
        let completion = if apply_inline {
            inline_completion(&input)
        } else {
            None
        };
        self.omnibox.selected = 0;
        self.omnibox.query = query.to_string();
        self.omnibox.inline_full = None;
        self.render_omnibox();
        if self.omnibox.items.is_empty() || (!self.addr.has_focus() && !was_open) {
            self.omnibox.open = false;
            self.omnibox.popover.popdown();
            return;
        }
        self.omnibox.open = true;
        self.show_omnibox_popover();
        // Inline completion: append the suffix selected, preserving
        // the case the user typed (`Git` -> `Git` + `hub.com`).
        // Deferred to idle: during `changed` the cursor position has
        // not caught up with the inserted character yet, so an
        // immediate "cursor at end" check would always fail.
        if let Some(full) = completion {
            if self.addr.text() == query
                && full.len() > query.len()
                && full
                    .get(..query.len())
                    .is_some_and(|p| p.eq_ignore_ascii_case(query))
            {
                let display = format!("{query}{}", &full[query.len()..]);
                let typed = query.to_string();
                let weak = self.me.clone();
                glib::idle_add_local_once(move || {
                    with_app(&weak, |app| {
                        // Only paint if nothing moved on since: same
                        // typed text, cursor at end, no selection,
                        // popover still open on this query.
                        if app.omnibox.open
                            && app.omnibox.query == typed
                            && app.addr.text() == typed.as_str()
                            && app.addr.position() as usize == typed.chars().count()
                            && app.addr.selection_bounds().is_none()
                        {
                            app.omnibox.inline_full = Some(display.clone());
                            app.addr.set_text(&display);
                            app.addr.select_region(typed.chars().count() as i32, -1);
                        }
                    });
                });
            }
        }
    }

    fn show_omnibox_popover(&mut self) {
        let width = self.addr.allocated_width().max(420);
        // Size the scroll window, not just the list: a ScrolledWindow's
        // natural size inside a popover collapses to a pill otherwise.
        // Guarded: this runs per keystroke, and re-asserting the same
        // size request queues a popover relayout each time.
        if self.omnibox.scroll.size_request().0 != width {
            self.omnibox.scroll.set_size_request(width, -1);
        }
        if self.omnibox.list.size_request().0 != width {
            self.omnibox.list.set_size_request(width, -1);
        }
        // Point at the whole entry so the popover (same width) aligns
        // with it instead of centring on the caret.
        self.omnibox.popover.set_pointing_to(&gdk::Rectangle::new(
            0,
            0,
            self.addr.allocated_width().max(1),
            self.addr.allocated_height().max(1),
        ));
        self.omnibox.popover.popup();
        self::tabs::animate_popover_in(
            self.omnibox.popover.upcast_ref(),
            self::tabs::motion_enabled(&self.storage),
        );
    }

    fn close_omnibox(&mut self) {
        self.omnibox.open = false;
        self.omnibox.inline_full = None;
        self.omnibox.popover.popdown();
    }

    /// Tab snapshot for ranking (same projection the palette uses,
    /// minus RAM: the omnibox never shows it).
    fn omnibox_tab_snapshot(&self) -> Vec<PaletteTab> {
        self.tabs
            .tabs()
            .iter()
            .map(|state| {
                let ui = self.tab_uis.get(&state.id);
                let mode = ui.map(|t| t.mode).unwrap_or(TabMode::Internal);
                let engine = ui.and_then(|t| t.active_engine).or(match mode {
                    TabMode::WebKit => Some(EngineKind::WebKit),
                    TabMode::Servo => Some(EngineKind::Servo),
                    TabMode::Cef => Some(EngineKind::Chromium),
                    _ => None,
                });
                let mut tab = PaletteTab::from_tab_state(state, engine, None);
                if let Some(ui) = ui {
                    if !ui.title.trim().is_empty() {
                        tab.title = ui.title.clone();
                    }
                    if !ui.url.trim().is_empty() {
                        tab.url = ui.url.clone();
                    }
                }
                if mode == TabMode::Asleep {
                    tab.status = TabStatus::Asleep;
                }
                tab
            })
            .collect()
    }

    fn render_omnibox(&mut self) {
        let list = self.omnibox.list.clone();
        for child in list.children() {
            list.remove(&child);
        }
        let weak = self.me.clone();
        let query = self.omnibox.query.clone();
        let items = self.omnibox.items.clone();
        for (idx, item) in items.iter().enumerate() {
            list.add(&self.omnibox_row(item, &query, idx, &weak));
        }
        list.show_all();
        if let Some(row) = list.row_at_index(self.omnibox.selected as i32) {
            list.select_row(Some(&row));
        }
    }

    fn omnibox_row(
        &self,
        item: &Suggestion,
        query: &str,
        idx: usize,
        weak: &Weak<RefCell<App>>,
    ) -> gtk::ListBoxRow {
        let row_box = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        row_box.style_context().add_class("omnibox-row");

        // Kind/security icon: themed symbolic when available, glyph
        // avatar otherwise — never a blank cell.
        let icon_box = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        icon_box.style_context().add_class("omnibox-icon");
        icon_box.style_context().add_class(item.icon.as_str());
        icon_box.set_size_request(32, 32);
        icon_box.set_valign(gtk::Align::Center);
        icon_box.set_halign(gtk::Align::Center);
        match omnibox_icon_pixbuf(item.icon, 18) {
            Some(pixbuf) => {
                let img = gtk::Image::from_pixbuf(Some(&pixbuf));
                img.set_valign(gtk::Align::Center);
                icon_box.pack_start(&img, true, true, 0);
            }
            None => {
                let glyph = gtk::Label::new(Some(omnibox_icon_glyph(item.icon)));
                glyph.set_valign(gtk::Align::Center);
                icon_box.pack_start(&glyph, true, true, 0);
            }
        }
        if let Some(acc) = icon_box.accessible() {
            gtk::atk::prelude::AtkObjectExt::set_name(&acc, item.icon.label());
        }
        row_box.pack_start(&icon_box, false, false, 0);

        let texts = gtk::Box::new(gtk::Orientation::Vertical, 1);
        texts.set_valign(gtk::Align::Center);
        let title = gtk::Label::new(None);
        title.set_markup(&highlighted_markup(&item.title, query));
        title.style_context().add_class("omnibox-title");
        title.set_xalign(0.0);
        title.set_ellipsize(pango::EllipsizeMode::End);
        title.set_max_width_chars(72);
        texts.pack_start(&title, false, false, 0);
        if !item.subtitle.is_empty() && item.subtitle != item.title {
            let sub = gtk::Label::new(None);
            sub.set_markup(&highlighted_markup(&item.subtitle, query));
            sub.style_context().add_class("omnibox-sub");
            sub.set_xalign(0.0);
            sub.set_ellipsize(pango::EllipsizeMode::End);
            sub.set_max_width_chars(84);
            texts.pack_start(&sub, false, false, 0);
        }
        row_box.pack_start(&texts, true, true, 0);

        // Badges: security (lock/warning) for URL rows whose primary
        // icon is not already the security icon, plus merged-source
        // flags from dedupe (bookmarked / open in a tab).
        let badge = |text: &str, class: Option<&str>, tip: &str| {
            let label = gtk::Label::new(Some(text));
            label.style_context().add_class("omnibox-badge");
            if let Some(class) = class {
                label.style_context().add_class(class);
            }
            label.set_valign(gtk::Align::Center);
            label.set_tooltip_text(Some(tip));
            row_box.pack_start(&label, false, false, 0);
        };
        if item.url.is_some() && item.kind != SuggestionKind::TypedUrl {
            match item.security {
                SecurityState::Verified | SecurityState::Https => {
                    badge("🔒 HTTPS", Some("secure"), item.security.tooltip())
                }
                SecurityState::CertificateError | SecurityState::Insecure => {
                    badge("⚠ HTTP", Some("warning"), item.security.tooltip())
                }
                _ => {}
            }
        }
        if item.is_open_tab && item.kind != SuggestionKind::Tab {
            badge("Tab đang mở", None, "Địa chỉ này đang mở trong một tab");
        }
        if item.is_bookmarked && item.kind != SuggestionKind::Bookmark {
            badge("★", None, "Đã có trong dấu trang");
        }
        if item.is_default {
            let hint = gtk::Label::new(Some("↵"));
            hint.style_context().add_class("omnibox-enter-hint");
            hint.set_valign(gtk::Align::Center);
            hint.set_tooltip_text(Some("Enter sẽ mở hàng này"));
            row_box.pack_start(&hint, false, false, 0);
        }

        let row = gtk::ListBoxRow::new();
        row.set_can_focus(false);
        row.add(&row_box);
        if let Some(acc) = row.accessible() {
            gtk::atk::prelude::AtkObjectExt::set_role(&acc, gtk::atk::Role::ListItem);
            gtk::atk::prelude::AtkObjectExt::set_name(
                &acc,
                &format!("{} — {}", item.title, item.subtitle),
            );
        }
        // Hover highlights (without filling the entry, Chrome-style).
        row.add_events(gdk::EventMask::ENTER_NOTIFY_MASK);
        {
            let w = weak.clone();
            row.connect_enter_notify_event(move |_, _| {
                with_app(&w, |app| app.highlight_omnibox(idx, false));
                glib::Propagation::Proceed
            });
        }
        row
    }

    /// Move the highlight; keyboard moves also fill the entry with the
    /// row's `fill_text` (default row restores the typed query).
    fn highlight_omnibox(&mut self, idx: usize, fill: bool) {
        if idx >= self.omnibox.items.len() {
            return;
        }
        // Hover re-enters the same row constantly (crossing child
        // widgets refires enter-notify); re-selecting it queues a
        // list redraw for nothing.
        if !fill && self.omnibox.selected == idx {
            return;
        }
        self.omnibox.selected = idx;
        if let Some(row) = self.omnibox.list.row_at_index(idx as i32) {
            self.omnibox.list.select_row(Some(&row));
        }
        if fill {
            self.omnibox.inline_full = None;
            let text = if self.omnibox.items[idx].is_default {
                self.omnibox.query.clone()
            } else {
                self.omnibox.items[idx].fill_text.clone()
            };
            if self.addr.text() != text.as_str() {
                self.addr.set_text(&text);
            }
            self.addr.set_position(-1);
        }
    }

    fn move_omnibox_selection(&mut self, delta: i32) {
        if !self.omnibox.open {
            // Down on a closed popover reopens it (zero-suggest /
            // current text); Up does nothing.
            if delta > 0 && self.addr.has_focus() {
                self.open_omnibox_for_focus();
            }
            return;
        }
        let len = self.omnibox.items.len();
        if len == 0 {
            return;
        }
        let next = (self.omnibox.selected as i32 + delta).clamp(0, len as i32 - 1);
        self.highlight_omnibox(next as usize, true);
    }

    /// Returns true when the key was claimed.
    fn on_omnibox_key(&mut self, name: &str, ctrl: bool, shift: bool, alt: bool) -> bool {
        // Any keystroke in the entry is deliberate engagement (this
        // also covers Tabbing into the entry, then typing: the key
        // press arms before `changed` fires on insertion).
        self.omnibox.focus_open_armed = true;
        match omnibox_key_action(
            name,
            ctrl,
            shift,
            alt,
            self.omnibox.open,
            self.omnibox.inline_full.is_some(),
        ) {
            OmniboxKey::Move(delta) => {
                self.move_omnibox_selection(delta);
                true
            }
            OmniboxKey::Activate { new_tab } => {
                self.activate_omnibox_selection(new_tab);
                true
            }
            OmniboxKey::Dismiss => {
                self.close_omnibox();
                // Restore the current page address (Esc = abandon
                // edit; home restores to empty + placeholder), then
                // hand focus back to the page like Chrome.
                if let Some(url) = self.active_tab_url() {
                    self.addr.set_text(address_bar_text(&url));
                }
                self.omnibox.query.clear();
                if let Some(id) = self.tabs.active_id() {
                    self.focus_page_of(id);
                }
                if self.addr.has_focus() {
                    if let Some(window) = &self.window {
                        window.set_focus(None::<&gtk::Widget>);
                    }
                }
                true
            }
            OmniboxKey::AcceptInline => {
                if let Some(full) = self.omnibox.inline_full.take() {
                    self.addr.set_position(-1);
                    // Re-rank on the accepted text; no new suffix.
                    self.refresh_omnibox(&full.clone(), false);
                }
                true
            }
            OmniboxKey::Pass => false,
        }
    }

    fn active_tab_url(&self) -> Option<String> {
        let id = self.tabs.active_id()?;
        let tab = self.tab_uis.get(&id)?;
        Some(if tab.loaded_url.is_empty() {
            tab.url.clone()
        } else {
            tab.loaded_url.clone()
        })
    }

    fn activate_omnibox_selection(&mut self, new_tab: bool) {
        // Inline suffix showing + default row highlighted: Enter
        // accepts the completion (`git` + `hub.com` -> github.com),
        // not the bare typed search.
        if self.omnibox.open
            && self.omnibox.selected == 0
            && self.omnibox.items.first().is_some_and(|i| i.is_default)
        {
            if let Some(full) = self.omnibox.inline_full.clone() {
                self.close_omnibox();
                let template = dialogs::customize::search_template(
                    &dialogs::customize::UiPrefs::load(&self.storage).search_engine,
                );
                let url = shadow_core::url::normalize_user_input_with_search(&full, template);
                self.perform(Action::OpenUrl { url, new_tab });
                return;
            }
        }
        if self.omnibox.open && !self.omnibox.items.is_empty() {
            let idx = self.omnibox.selected;
            self.execute_omnibox(idx, new_tab);
            return;
        }
        // Popover closed/empty: Enter does exactly what it always did
        // with the typed text.
        let raw = self.addr.text().to_string();
        if raw.trim().is_empty() {
            return;
        }
        let template = dialogs::customize::search_template(
            &dialogs::customize::UiPrefs::load(&self.storage).search_engine,
        );
        let url = shadow_core::url::normalize_user_input_with_search(&raw, template);
        self.perform(Action::OpenUrl { url, new_tab });
    }

    fn execute_omnibox(&mut self, idx: usize, new_tab: bool) {
        let Some(item) = self.omnibox.items.get(idx).cloned() else {
            return;
        };
        self.close_omnibox();
        match item.action {
            OmniboxAction::SwitchToTab { tab_id } => {
                if new_tab {
                    if let Some(url) = item.url {
                        self.perform(Action::OpenUrl { url, new_tab: true });
                    }
                } else {
                    self.select_tab(tab_id);
                }
            }
            OmniboxAction::Navigate { url } | OmniboxAction::Search { url, .. } => {
                self.perform(Action::OpenUrl { url, new_tab });
            }
        }
        self.update_address_security_icon();
    }

    /// Lock/page/warning icon at the left end of the entry, from the
    /// active tab's URL. No engine reports a TLS verdict yet, so
    /// HTTPS honestly reads "Kết nối HTTPS", never "đã xác thực".
    /// Called on navigation (`perform`/`handle_ui_event`), once at
    /// build, and from the tick as a catch-all for engine-driven
    /// URL changes; repaint is skipped when nothing changed.
    fn update_address_security_icon(&mut self) {
        // Borrow the active URL instead of cloning it: this is the
        // tick catch-all, and the unchanged path (the overwhelming
        // majority) must not allocate. The owned copy is made only
        // when the icon actually repaints.
        let (url, name, security, icon) = {
            let url: &str = match self.tabs.active_id().and_then(|id| self.tab_uis.get(&id)) {
                Some(tab) if !tab.loaded_url.is_empty() => &tab.loaded_url,
                Some(tab) => &tab.url,
                None => "",
            };
            // Guard before `themed_icon_name`: it builds an IconTheme
            // and probes `has_icon`, and this runs on the tick.
            // The icon name is a pure function of the URL, so an
            // unchanged (url, A/B/C set) pair needs no repaint.
            if self
                .omnibox
                .painted_icon
                .as_ref()
                .is_some_and(|(painted_url, _, theme)| {
                    painted_url == url && *theme == current_icon_theme()
                })
            {
                return;
            }
            let security = security_for_url(url, TlsVerdict::Unknown);
            let icon = address_bar_icon(url, TlsVerdict::Unknown);
            let Some(name) = themed_icon_name(icon) else {
                return; // no usable icon in theme; keep whatever is shown
            };
            (url.to_owned(), name, security, icon)
        };
        self.omnibox.painted_icon = Some((url.clone(), name, current_icon_theme()));
        match omnibox_icon_pixbuf(icon, 16) {
            Some(pixbuf) => self
                .addr
                .set_icon_from_pixbuf(gtk::EntryIconPosition::Primary, Some(&pixbuf)),
            None => self
                .addr
                .set_icon_from_icon_name(gtk::EntryIconPosition::Primary, Some(name)),
        }
        let tip = if url.is_empty() {
            format!("{} — {}", security.label(), security.tooltip())
        } else {
            format!("{} — {}\n{}", security.label(), security.tooltip(), url)
        };
        self.addr
            .set_icon_tooltip_text(gtk::EntryIconPosition::Primary, Some(&tip));
        if let Some(acc) = self.addr.accessible() {
            gtk::atk::prelude::AtkObjectExt::set_description(
                &acc,
                &format!("Thanh địa chỉ. {}", security.label()),
            );
        }
    }

    fn show_site_info(&mut self) {
        self.close_omnibox();
        let url = self.active_tab_url().unwrap_or_default();
        let security = security_for_url(&url, TlsVerdict::Unknown);
        for child in self.omnibox.site_box.children() {
            self.omnibox.site_box.remove(&child);
        }
        let title = gtk::Label::new(Some(&format!(
            "{} {}",
            omnibox_icon_glyph(security.icon()),
            security.label()
        )));
        title.style_context().add_class("omnibox-site-title");
        if security.is_warning() {
            title.style_context().add_class("warning");
        }
        title.set_xalign(0.0);
        self.omnibox.site_box.pack_start(&title, false, false, 0);
        let body = gtk::Label::new(Some(security.tooltip()));
        body.style_context().add_class("omnibox-site-body");
        body.set_xalign(0.0);
        body.set_line_wrap(true);
        self.omnibox.site_box.pack_start(&body, false, false, 0);
        if !url.is_empty() {
            let url_label = gtk::Label::new(Some(&url));
            url_label.style_context().add_class("omnibox-site-url");
            url_label.set_xalign(0.0);
            url_label.set_ellipsize(pango::EllipsizeMode::Middle);
            url_label.set_max_width_chars(52);
            url_label.set_selectable(true);
            self.omnibox
                .site_box
                .pack_start(&url_label, false, false, 0);
        }
        self.omnibox.site_box.show_all();
        self.omnibox.site_popover.popup();
        self::tabs::animate_popover_in(
            self.omnibox.site_popover.upcast_ref(),
            self::tabs::motion_enabled(&self.storage),
        );
    }

    /// Snapshot the live state the ⋮ menu renders from (zoom,
    /// profile/vault, groups, extensions) — read fresh on open.
    fn main_menu_state(&self) -> MainMenuState {
        let active = self.tabs.active_id();
        let groups = self
            .workspace
            .groups()
            .iter()
            .map(|g| {
                let members = self.workspace.tabs_in_group(g.id);
                let has_active = active.is_some_and(|id| members.contains(&id));
                (g.id, g.name.clone(), members.len(), has_active)
            })
            .collect();
        MainMenuState {
            vertical_tabs: self.vertical_tabs,
            split_open: self.visible_split().is_some(),
            theme: self.settings.theme,
            icon_theme: self.settings.icon_theme,
            home_dashboard: !super::home::compact_home(),
            zoom_percent: self.active_zoom_percent(),
            vault_exists: self.paths.vault_key_path().exists(),
            password_count: self.storage.password_count().unwrap_or(0),
            groups,
            extensions_enabled: self.settings.extensions_enabled,
            extension_dir_count: self.settings.extension_dirs.len(),
            private: self.private,
        }
    }

    /// (Re)render the three-dot menu from live shell state.
    /// Top level on every open; submenu rows swap the list in
    /// place (see `MenuEntry::Submenu`).
    fn rebuild_main_menu(&self, menu_box: &gtk::Box, popover: &gtk::Popover) {
        let entries = main_menu_entries(&self.main_menu_state());
        self.render_main_menu(menu_box, popover, entries, None);
    }

    fn render_main_menu(
        &self,
        menu_box: &gtk::Box,
        popover: &gtk::Popover,
        entries: Vec<MenuEntry>,
        back: Option<Vec<MenuEntry>>,
    ) {
        for child in menu_box.children() {
            menu_box.remove(&child);
        }
        if let Some(parent) = back {
            let b = gtk::Button::new();
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let arrow = gtk::Label::new(Some("‹"));
            arrow.set_size_request(36, -1);
            row.pack_start(&arrow, false, false, 0);
            let title = gtk::Label::new(Some("Quay lại"));
            title.set_xalign(0.0);
            title.set_hexpand(true);
            row.pack_start(&title, true, true, 0);
            b.add(&row);
            b.set_can_focus(false);
            b.style_context().add_class("menu-item");
            let w = self.me.clone();
            let menu_box2 = menu_box.clone();
            let pop = popover.clone();
            b.connect_clicked(move |_| {
                let parent = parent.clone();
                with_app(&w, |app| {
                    app.render_main_menu(&menu_box2, &pop, parent, None)
                });
            });
            menu_box.pack_start(&b, false, false, 0);
            let sep = gtk::Separator::new(gtk::Orientation::Horizontal);
            menu_box.pack_start(&sep, false, false, 2);
        }
        for entry in &entries {
            match entry {
                MenuEntry::Separator => {
                    let sep = gtk::Separator::new(gtk::Orientation::Horizontal);
                    menu_box.pack_start(&sep, false, false, 2);
                }
                MenuEntry::Profile { title, subtitle } => {
                    let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
                    row.style_context().add_class("menu-profile");
                    let avatar = gtk::Label::new(Some("👤"));
                    avatar.style_context().add_class("menu-avatar");
                    avatar.set_size_request(36, 36);
                    avatar.set_valign(gtk::Align::Center);
                    row.pack_start(&avatar, false, false, 0);
                    let texts = gtk::Box::new(gtk::Orientation::Vertical, 1);
                    let t = gtk::Label::new(Some(title));
                    t.style_context().add_class("menu-profile-title");
                    t.set_xalign(0.0);
                    texts.pack_start(&t, false, false, 0);
                    let sub = gtk::Label::new(Some(subtitle));
                    sub.style_context().add_class("menu-profile-sub");
                    sub.set_xalign(0.0);
                    sub.set_line_wrap(true);
                    sub.set_max_width_chars(38);
                    texts.pack_start(&sub, false, false, 0);
                    row.pack_start(&texts, true, true, 0);
                    let b = gtk::Button::new();
                    b.add(&row);
                    b.set_can_focus(false);
                    b.style_context().add_class("menu-item");
                    b.set_tooltip_text(Some("Trivane chưa có đăng nhập tài khoản/đồng bộ"));
                    let w = self.me.clone();
                    let pop = popover.clone();
                    b.connect_clicked(move |_| {
                        pop.popdown();
                        send(&w, Action::ShowProfileStatus);
                    });
                    menu_box.pack_start(&b, false, false, 0);
                }
                MenuEntry::Zoom { percent } => {
                    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                    let check = gtk::Label::new(Some(""));
                    check.set_size_request(14, -1);
                    row.pack_start(&check, false, false, 0);
                    let icon_label = gtk::Label::new(Some("⌕"));
                    icon_label.set_size_request(22, -1);
                    icon_label.set_opacity(0.85);
                    row.pack_start(&icon_label, false, false, 0);
                    let title = gtk::Label::new(Some("Thu phóng"));
                    title.set_xalign(0.0);
                    title.set_hexpand(true);
                    row.pack_start(&title, true, true, 0);
                    let pct = gtk::Label::new(Some(&format!("{percent}%")));
                    pct.style_context().add_class("menu-zoom-pct");
                    pct.set_size_request(52, -1);
                    // − / % / + step the real zoom and stay open so
                    // the percent can be walked like Chrome's row;
                    // clicking the percent resets to 100%.
                    for (glyph, dir, tip) in [
                        ("−", -1, "Thu nhỏ (Ctrl+−)"),
                        ("", 0, "Đặt lại 100% (Ctrl+0)"),
                        ("+", 1, "Phóng to (Ctrl++)"),
                    ] {
                        let b = gtk::Button::new();
                        if dir == 0 {
                            b.add(&pct);
                            b.set_size_request(56, -1);
                        } else {
                            b.set_label(glyph);
                        }
                        b.set_can_focus(false);
                        b.style_context().add_class("menu-zoom-btn");
                        b.set_tooltip_text(Some(tip));
                        let w = self.me.clone();
                        let pct2 = pct.clone();
                        b.connect_clicked(move |_| {
                            if let Some(Some(new_pct)) = with_app(&w, |app| {
                                let tab = app.tabs.active_id()?;
                                app.apply_zoom(tab, dir);
                                Some(app.active_zoom_percent())
                            }) {
                                pct2.set_text(&format!("{new_pct}%"));
                            }
                        });
                        row.pack_start(&b, false, false, 0);
                    }
                    let wrap = gtk::Box::new(gtk::Orientation::Horizontal, 0);
                    wrap.style_context().add_class("menu-item");
                    wrap.pack_start(&row, true, true, 0);
                    menu_box.pack_start(&wrap, false, false, 0);
                }
                MenuEntry::Submenu {
                    icon,
                    title,
                    children,
                } => {
                    let row = self.main_menu_row(icon, title, None, false, false);
                    let arrow = gtk::Label::new(Some("›"));
                    arrow.style_context().add_class("menu-shortcut");
                    row.pack_end(&arrow, false, false, 0);
                    let b = gtk::Button::new();
                    b.add(&row);
                    b.set_can_focus(false);
                    b.style_context().add_class("menu-item");
                    let w = self.me.clone();
                    let menu_box2 = menu_box.clone();
                    let pop = popover.clone();
                    let children = children.clone();
                    let parent = entries.clone();
                    b.connect_clicked(move |_| {
                        let children = children.clone();
                        let parent = parent.clone();
                        with_app(&w, |app| {
                            app.render_main_menu(&menu_box2, &pop, children, Some(parent))
                        });
                    });
                    menu_box.pack_start(&b, false, false, 0);
                }
                MenuEntry::Item {
                    icon,
                    title,
                    shortcut,
                    checked,
                    unsupported,
                    action,
                } => {
                    let row = self.main_menu_row(icon, title, *shortcut, *checked, *unsupported);
                    let b = gtk::Button::new();
                    b.add(&row);
                    b.set_can_focus(false);
                    b.style_context().add_class("menu-item");
                    if *unsupported {
                        b.style_context().add_class("menu-unsupported");
                        b.set_tooltip_text(Some("Chưa hỗ trợ trong Trivane"));
                    }
                    let w = self.me.clone();
                    let pop = popover.clone();
                    let action = action.clone();
                    b.connect_clicked(move |_| {
                        pop.popdown();
                        send(&w, action.clone());
                    });
                    menu_box.pack_start(&b, false, false, 0);
                }
            }
        }
        menu_box.show_all();
    }

    /// check · icon · title · [Chưa hỗ trợ badge] · shortcut row,
    /// shared by item and submenu rows.
    fn main_menu_row(
        &self,
        icon: &str,
        title: &str,
        shortcut: Option<&str>,
        checked: bool,
        unsupported: bool,
    ) -> gtk::Box {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let check = gtk::Label::new(Some(if checked { "✓" } else { "" }));
        check.set_size_request(14, -1);
        row.pack_start(&check, false, false, 0);
        // Vector icon when the theme has one; the glyph in the
        // entry data is the fallback, never blank.
        let icon_name = match icon {
            "＋" => Some("list-add-symbolic"),
            "⚡" => Some("system-search-symbolic"),
            "⌂" => Some("go-home-symbolic"),
            "◷" => Some("document-open-recent-symbolic"),
            "⬇" => Some("folder-download-symbolic"),
            "☆" => Some("non-starred-symbolic"),
            "🔑" => Some("dialog-password-symbolic"),
            "◐" => Some("display-brightness-symbolic"),
            "☀" => Some("weather-clear-symbolic"),
            "☾" => Some("weather-clear-night-symbolic"),
            "▤" => Some("sidebar-show-symbolic"),
            "▦" => Some("view-grid-symbolic"),
            "◫" => Some("view-dual-symbolic"),
            "⇩" => Some("document-open-symbolic"),
            "⚙" => Some("preferences-system-symbolic"),
            "✓" => Some("object-select-symbolic"),
            "▢" => Some("window-new-symbolic"),
            "🕶" => Some("face-cool-symbolic"),
            "🧩" => Some("application-x-addon-symbolic"),
            "🗑" => Some("user-trash-symbolic"),
            "🖨" => Some("printer-symbolic"),
            "⌕" => Some("edit-find-symbolic"),
            "🌐" => Some("web-browser-symbolic"),
            "✎" => Some("document-edit-symbolic"),
            "⇪" => Some("send-to-symbolic"),
            "⧉" => Some("edit-copy-symbolic"),
            "📺" => Some("video-display-symbolic"),
            "⚒" => Some("applications-system-symbolic"),
            "?" => Some("help-browser-symbolic"),
            "⏻" => Some("system-shutdown-symbolic"),
            "✕" => Some("window-close-symbolic"),
            "🖼" => Some("image-x-generic-symbolic"),
            "🎨" => Some("preferences-desktop-theme-symbolic"),
            "ⓘ" => Some("dialog-information-symbolic"),
            _ => None,
        };
        // A/B/C sets: ● filled (Chrome), ○ outline (default),
        // ◆ glass diamond (Shadow Glass).
        let direct_kind = match icon {
            "●" => Some(IconKind::Layers),
            "○" => Some(IconKind::Globe),
            "◆" => Some(IconKind::Settings),
            _ => None,
        };
        let icon_pixbuf = direct_kind
            .and_then(|kind| render_icon(kind, current_icon_theme(), 16))
            .or_else(|| {
                icon_name.and_then(|name| themed_icon_pixbuf(&[name], 16, CHROME_ICON_TINT))
            });
        match icon_pixbuf {
            Some(pixbuf) => {
                let image = gtk::Image::from_pixbuf(Some(&pixbuf));
                image.set_size_request(22, -1);
                image.set_valign(gtk::Align::Center);
                row.pack_start(&image, false, false, 0);
            }
            None => {
                let icon_label = gtk::Label::new(Some(icon));
                icon_label.set_size_request(22, -1);
                icon_label.set_opacity(0.85);
                row.pack_start(&icon_label, false, false, 0);
            }
        }
        let title_label = gtk::Label::new(Some(title));
        title_label.set_xalign(0.0);
        title_label.set_hexpand(true);
        title_label.set_ellipsize(pango::EllipsizeMode::End);
        row.pack_start(&title_label, true, true, 0);
        if unsupported {
            let badge = gtk::Label::new(Some("Chưa hỗ trợ"));
            badge.style_context().add_class("menu-badge");
            // Fixed floor: the pill padding is not in the label's
            // natural width on every theme, which clipped the text.
            badge.set_size_request(88, -1);
            badge.set_xalign(0.5);
            badge.set_valign(gtk::Align::Center);
            row.pack_end(&badge, false, false, 0);
        }
        if let Some(shortcut) = shortcut {
            let hint = gtk::Label::new(Some(shortcut));
            hint.style_context().add_class("menu-shortcut");
            hint.set_xalign(1.0);
            row.pack_end(&hint, false, false, 0);
        }
        row
    }

    fn perf_hints(&self) -> Vec<TabProcessHint> {
        self.tabs
            .tabs()
            .iter()
            .filter_map(|state| {
                let ui = self.tab_uis.get(&state.id)?;
                let (engine, status, pid) = match ui.mode {
                    TabMode::Asleep => (ui.active_engine, TabStatus::Asleep, None),
                    TabMode::Internal => (None, state.status, None),
                    TabMode::Failed => return None,
                    TabMode::Loading if ui.active_engine.is_none() => return None,
                    _ => (
                        ui.active_engine,
                        state.status,
                        ui.servo_pid
                            .filter(|_| ui.active_engine == Some(EngineKind::Servo)),
                    ),
                };
                let mut hint = TabProcessHint::new(state.id, engine, status);
                if let Some(pid) = pid {
                    hint = hint.with_renderer_pid(pid, self.perf.renderer_starttime(state.id, pid));
                }
                Some(hint)
            })
            .collect()
    }

    /// Perf cadence for the current UI state: 3 s only while the
    /// status bar (the one always-visible RAM surface) is actually
    /// mapped; the default hidden status bar stretches sampling to
    /// 10 s, since the numbers then only surface in tab tooltips /
    /// the palette. See `PERF_SAMPLE_INTERVAL_HIDDEN_UI`.
    fn perf_sample_interval(&self) -> Duration {
        if self.status_right.is_mapped() {
            PERF_SAMPLE_INTERVAL
        } else {
            PERF_SAMPLE_INTERVAL_HIDDEN_UI
        }
    }

    /// The exact RAM strings a chrome repaint would show right now
    /// (status total + per-tab tooltip notes, in tab order). The
    /// tick compares this across a perf sample and only pays for
    /// `sync_chrome` (repaint every tab + bookmark DB lookup + a11y
    /// writes) when a visible number actually changed — at idle the
    /// rounded MB figures are usually identical sample to sample.
    fn perf_notes(&self, now: Instant) -> (Option<String>, Vec<(TabId, Option<String>)>) {
        (
            self.perf.total_note(now),
            self.tabs
                .tabs()
                .iter()
                .map(|tab| (tab.id, self.perf.tab_note(tab.id, now)))
                .collect(),
        )
    }

    /// Necessary condition for `apply_sleep` to select anything,
    /// checked without allocating: some eligible background tab is
    /// past the idle window, or awake background tabs exceed the
    /// budget ceiling. When false, `tabs_to_sleep` would return
    /// empty, so the tick skips its collect+sort entirely. (Exact
    /// selection, incl. keep-awake rescue, stays in core/`sleep_tab`.)
    fn sleep_may_be_due(&self, now_i: i64) -> bool {
        let policy = self.tabs.policy();
        let mut awake_background = 0usize;
        for tab in self.tabs.tabs() {
            if tab.status != TabStatus::Background {
                continue;
            }
            awake_background += 1;
            let eligible =
                (policy.sleep_pinned || !tab.pinned) && (policy.sleep_audible || !tab.audible);
            if eligible && now_i.saturating_sub(tab.last_active_at) >= policy.idle_secs {
                return true;
            }
        }
        awake_background > policy.max_awake_background
    }

    /// Delay until the next tick: the nearest real deadline
    /// (watchdog, toast expiry, session-save retry, perf sample,
    /// tab-sleep idle), capped by a catch-all cadence for the
    /// drift/security/CEF checks that have no deadline of their
    /// own — 1 s while anything is loading (title/session churn),
    /// 2 s focused, 5 s otherwise. Floored at 250 ms so a deadline
    /// that stays in the past (e.g. a rescued keep-awake tab) can
    /// never spin the main loop.
    fn next_tick_delay(&self) -> Duration {
        let now = Instant::now();
        let loading = self.tab_uis.values().any(|t| t.mode == TabMode::Loading);
        let focused = self.window.as_ref().is_some_and(|w| w.is_active());
        let mut delay = if loading {
            Duration::from_secs(1)
        } else if focused {
            Duration::from_secs(2)
        } else {
            Duration::from_secs(5)
        };
        let mut consider = |candidate: Duration| {
            if candidate < delay {
                delay = candidate;
            }
        };
        if let Some(until) = self.toast_until {
            consider(until.saturating_duration_since(now));
        }
        for tab in self.tab_uis.values() {
            if tab.mode == TabMode::Loading {
                if let Some(deadline) = tab.load_deadline {
                    consider(deadline.saturating_duration_since(now));
                }
            }
        }
        if self.session_dirty {
            if let Some(retry_at) = self.session_retry_at {
                consider(retry_at.saturating_duration_since(now));
            }
        }
        // Perf sampling is deferred while the window is unmapped
        // (minimized/hidden): nobody can see the numbers, and the
        // first tick after remap samples immediately (age > interval).
        if self.window.as_ref().is_some_and(|w| w.is_mapped()) {
            if let Some(due_in) = self.perf.due_in(now, self.perf_sample_interval()) {
                consider(due_in);
            }
        }
        if let Some(deadline) = self.tabs.next_idle_deadline() {
            let secs = deadline.saturating_sub(shadow_core::storage::unix_now());
            if secs > 0 {
                consider(Duration::from_secs(secs as u64));
            }
        }
        delay.max(Duration::from_millis(250))
    }

    pub(crate) fn tick(&mut self) {
        if self.shutting_down {
            return;
        }
        let now_i = shadow_core::storage::unix_now();
        let now = Instant::now();

        // 1. Stalled loads hit their watchdog deadline and fall back.
        let overdue: Vec<(TabId, u64, Option<EngineKind>)> = self
            .tab_uis
            .values()
            .filter(|t| t.mode == TabMode::Loading)
            .filter_map(|t| {
                t.load_deadline
                    .filter(|d| now >= *d)
                    .map(|_| (t.id, t.seq, t.active_engine))
            })
            .collect();
        for (tab_id, seq, engine) in overdue {
            let Some(engine) = engine else { continue };
            // Give Servo extra room: its worker enforces its own WebDriver
            // timeouts and reports a more precise error.
            if engine == EngineKind::Servo {
                self.servo_watchdog_overdue(tab_id, seq);
                continue;
            }
            self.handle_engine_failure(
                tab_id,
                seq,
                engine,
                shadow_core::health::FailureKind::Timeout,
                format!("quá {} giây chưa tải xong", self.settings.load_timeout_secs),
            );
        }

        // 2. Background tabs sleep per policy (idle window + awake budget).
        // `apply_sleep` transitions the manager; `sleep_tab` then releases
        // the engine view for each tab that actually went to sleep.
        // Gated: with nothing idle-due and the budget not exceeded,
        // `apply_sleep` is a collect+sort that returns empty.
        if self.sleep_may_be_due(now_i) {
            let due = self.tabs.apply_sleep(now_i);
            for id in due {
                self.sleep_tab(id, true);
            }
        }

        // 2a. Perf sample. Only when due at the current cadence
        // (3 s status bar visible / 10 s hidden) and the window is
        // mapped; hints are built only on sampling ticks, and
        // chrome repaints only when a visible RAM string changed.
        let interval = self.perf_sample_interval();
        if self.window.as_ref().is_some_and(|w| w.is_mapped()) && self.perf.is_due(now, interval) {
            let notes_before = self.perf_notes(now);
            let hints = self.perf_hints();
            if self
                .perf
                .refresh_if_due_with_interval(&hints, now, interval)
                && self.perf_notes(now) != notes_before
            {
                self.sync_chrome();
            }
        }

        // 2b. Flush session metadata changed since the last save.
        // A failed save retries with 5 s backoff instead of a DB
        // write + log line on every tick.
        if self.session_dirty && self.session_retry_at.is_none_or(|at| now >= at) {
            self.save_session();
            self.session_retry_at = if self.session_dirty {
                Some(now + Duration::from_secs(5))
            } else {
                None
            };
        }

        // 2c. Tab-layout drift (pin toggled from context menu/palette,
        // bulk close, …) reaches the sidebar/strip on the next tick;
        // allocation-free no-op when the signature is unchanged.
        self.sync_tab_layout_if_changed();

        // 3. Toast expiry.
        if let Some(until) = self.toast_until {
            if now >= until {
                self.toast_revealer.set_reveal_child(false);
                self.toast_until = None;
            }
        }

        // 4. Lock icon catch-all for URL changes no action/event
        // covered (no-op, allocation-free, when unchanged).
        self.update_address_security_icon();

        // 5. Release the shared Chromium helper when no CEF tab
        // needs it. Skipped entirely when no helper state exists —
        // `maybe_shutdown_idle_cef` would only scan every tab to
        // conclude there is nothing to shut down.
        if self.cef.is_some()
            || self.cef_ready
            || self.cef_restart_pending
            || !self.cef_pending.is_empty()
            || !self.cef_tabs.is_empty()
        {
            self.maybe_shutdown_idle_cef();
        }
    }

    /// Spawn a private window: a separate process whose profile
    /// lives in a throwaway tmpfs dir (created + deleted by the
    /// child, see main.rs `--private`). All three engines inherit
    /// the isolated paths, so no cookie/cache/history can leak
    /// into or out of the main profile. Appearance + scroll speed
    /// ride along via env so it feels like the same browser;
    /// extensions deliberately do not.
    fn open_private_window(&mut self) {
        let exe = std::env::current_exe().unwrap_or_else(|_| "shadowbrowser".into());
        let result = std::process::Command::new(exe)
            .arg("--private")
            .env(
                "SHADOW_SCROLL_SPEED_PERCENT",
                self.settings.scroll_speed_percent.to_string(),
            )
            .env("SHADOW_THEME", self.settings.theme.as_str())
            .env("SHADOW_ICON_THEME", self.settings.icon_theme.as_str())
            .env_remove("SHADOW_EXTENSION_DIRS")
            .env_remove("SHADOW_EXTENSIONS_ENABLED")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
        match result {
            Ok(_) => self.toast("Đã mở cửa sổ ẩn danh — đóng là xóa sạch"),
            Err(e) => self.toast(format!("Không mở được cửa sổ ẩn danh: {e}")),
        }
    }

    pub(crate) fn perform(&mut self, action: Action) {
        match action {
            Action::NewTab => self.open_new_tab("shadow://home".to_string(), true),
            Action::NewPrivateWindow => self.open_private_window(),
            Action::OpenUrl { url, new_tab } => self.action_open_url(&url, new_tab),
            Action::NavigateTab { tab, url } => {
                let normalized = shadow_core::url::normalize_user_input(&url);
                self.navigate_tab(tab, &normalized);
            }
            Action::SelectTab(id) => {
                if self.suppress_tab_click == Some(id) {
                    self.suppress_tab_click = None;
                } else {
                    self.select_tab(id);
                }
            }
            Action::CloseTab(id) => self.close_tab(id),
            Action::Retry(id) => self.retry_tab(id),
            Action::Back => self.go_back(),
            Action::Forward => self.go_forward(),
            Action::Reload => self.reload_active(),
            Action::Stop => self.stop_active(),
            Action::ToggleBookmark => self.toggle_bookmark(),
            Action::SetPreference(pref) => self.set_preference(pref),
            Action::ShowHistory => {
                let items = self.history(None);
                if let Some(parent) = self.window.clone() {
                    let w = self.me.clone();
                    glib::idle_add_local_once(move || {
                        dialogs::data::show_history(&w, &parent, items);
                    });
                }
            }
            Action::ShowBookmarks => {
                let items = self.bookmarks(None);
                if let Some(parent) = self.window.clone() {
                    let w = self.me.clone();
                    glib::idle_add_local_once(move || {
                        dialogs::data::show_bookmarks(&w, &parent, items);
                    });
                }
            }
            Action::ShowDownloads => {
                if let Some(parent) = self.window.clone() {
                    let w = self.me.clone();
                    glib::idle_add_local_once(move || {
                        dialogs::show_downloads(&w, &parent);
                    });
                }
            }
            Action::SetTheme(pref) => {
                if self.settings.theme != pref {
                    let mut settings = self.settings.clone();
                    settings.theme = pref;
                    // Persists + refreshes; `apply_settings` pushes
                    // the theme through `theme_sink` to re-skin live.
                    self.apply_settings(settings);
                    self.toast(format!("Giao diện: {}", pref.display_name().to_lowercase()));
                }
            }
            Action::SetIconTheme(set) => {
                if self.settings.icon_theme != set {
                    let mut settings = self.settings.clone();
                    settings.icon_theme = set;
                    // Persists + refreshes every registered button
                    // live in `apply_settings`; no restart.
                    self.apply_settings(settings);
                    self.toast(format!("Bộ nút: {}", set.display_name()));
                }
            }
            Action::ShowPasswords => {
                let items = self.passwords();
                if let Some(parent) = self.window.clone() {
                    let w = self.me.clone();
                    glib::idle_add_local_once(move || {
                        dialogs::data::show_passwords(&w, &parent, items);
                    });
                }
            }
            Action::ShowImport => {
                let profile = self.settings.chrome_profile.clone();
                let running = self.import_running;
                if let Some(parent) = self.window.clone() {
                    let w = self.me.clone();
                    glib::idle_add_local_once(move || {
                        dialogs::show_import(&w, &parent, &profile, running);
                    });
                }
            }
            Action::ShowSettings => {
                let settings = self.settings.clone();
                if let Some(parent) = self.window.clone() {
                    let w = self.me.clone();
                    glib::idle_add_local_once(move || {
                        dialogs::show_settings(&w, &parent, &settings);
                    });
                }
            }
            Action::ShowDoctor => {
                let checks = doctor::collect_checks(&self.paths, &self.engines);
                if let Some(parent) = self.window.clone() {
                    glib::idle_add_local_once(move || {
                        dialogs::show_doctor(&parent, &checks);
                    });
                }
            }
            Action::ShowPalette => self.toggle_palette(false),
            Action::ToggleVerticalTabs => self.toggle_vertical_tabs(),
            Action::ToggleSplit => self.toggle_split(),
            Action::CloseSplit => {
                if !self.close_split_ui(true) {
                    self.toast("Chưa có split nào đang mở (Ctrl+Alt+S để chia đôi)");
                }
            }
            Action::FocusSplitPane { primary } => self.focus_split_pane(primary),
            Action::ApplySettings(new_settings) => self.apply_settings(new_settings),
            Action::RunImport { profile, options } => self.run_import(profile, options),
            Action::RefreshHome => self.refresh_home_pages(),
            Action::ToggleHomeDashboard => {
                super::home::set_compact_home(!super::home::compact_home());
                self.refresh_home_pages();
            }
            Action::ShowCustomize => {
                let theme = self.settings.theme;
                if let Some(parent) = self.window.clone() {
                    let w = self.me.clone();
                    glib::idle_add_local_once(move || {
                        dialogs::show_customize(&w, &parent, theme);
                    });
                }
            }
            Action::RefreshChromePrefs => {
                dialogs::customize::apply_visual_prefs(&self.storage);
                self.refresh_bookmark_bar();
                self.refresh_home_pages();
            }
            Action::MenuUnsupported(name) => {
                self.toast(format!("«{name}» chưa hỗ trợ trong Trivane"));
            }
            Action::ShowProfileStatus => {
                // Real local state only: no account sign-in exists,
                // so report vault + saved-password count instead of
                // inventing a profile name.
                if self.paths.vault_key_path().exists() {
                    let n = self.storage.password_count().unwrap_or(0);
                    self.toast(format!(
                        "Hồ sơ cục bộ — chưa đăng nhập tài khoản · vault đã tạo · {n} mật khẩu đã lưu"
                    ));
                } else {
                    self.toast("Hồ sơ cục bộ — chưa đăng nhập tài khoản · chưa tạo vault mật khẩu");
                }
            }
            Action::ZoomStep(dir) => {
                if let Some(tab) = self.tabs.active_id() {
                    self.apply_zoom(tab, dir);
                }
            }
            Action::FindInPage => {
                if let Some(tab) = self.tabs.active_id() {
                    self.open_find_bar(tab);
                }
            }
            Action::ClearBrowsingData => self.confirm_clear_browsing_data(),
            Action::PrintPage => self.print_active_tab(),
            Action::CopyActiveUrl => {
                if let Some(tab) = self.tabs.active_id() {
                    self.copy_tab_url(tab);
                }
            }
            Action::NewGroupForActiveTab => {
                if let Some(tab) = self.tabs.active_id() {
                    self.prompt_new_group(tab);
                }
            }
            Action::AssignActiveTabToGroup(group) => {
                if let Some(tab) = self.tabs.active_id() {
                    self.assign_group_ui(tab, group);
                }
            }
            Action::Quit => {
                // Same teardown contract as closing the window:
                // persist the session, leave the main loop, and
                // `ui::run` calls `shutdown()` for the engines.
                self.save_session();
                gtk::main_quit();
            }
        }
        // Navigation/tab switch may have changed the active URL.
        self.update_address_security_icon();
    }

    /// Ctrl+Shift+Del / menu "Xóa dữ liệu duyệt web": confirm
    /// first (destructive), then clear what the app actually owns
    /// — the history store. Engine cookies/cache live inside each
    /// engine profile and have no clear API wired yet; the dialog
    /// says so instead of pretending a full Chrome-style wipe.
    fn confirm_clear_browsing_data(&mut self) {
        let Some(parent) = self.window.clone() else {
            return;
        };
        let dialog = gtk::MessageDialog::new(
            Some(&parent),
            gtk::DialogFlags::MODAL,
            gtk::MessageType::Warning,
            gtk::ButtonsType::None,
            "Xóa dữ liệu duyệt web?",
        );
        dialog.set_secondary_text(Some(
            "Sẽ xóa toàn bộ nhật ký duyệt web đã lưu trong Trivane.              Cookie/bộ nhớ đệm trong hồ sơ của từng nhân trình duyệt chưa              xóa được từ đây (chưa hỗ trợ). Dấu trang và mật khẩu không bị xóa.",
        ));
        dialog.add_button("Hủy", gtk::ResponseType::Cancel);
        let clear_btn = dialog.add_button("Xóa nhật ký", gtk::ResponseType::Ok);
        clear_btn.style_context().add_class("destructive-action");
        let w = self.me.clone();
        dialog.connect_response(move |dialog, response| {
            dialog.close();
            if response == gtk::ResponseType::Ok {
                with_app(&w, |app| {
                    app.clear_history();
                    app.toast("Đã xóa nhật ký duyệt web");
                });
            }
        });
        dialog.show_all();
    }

    /// Ctrl+P / menu "In": WebKit tabs get the real print dialog
    /// (`WebKitPrintOperation`); other engines/internal pages have
    /// no print path yet and say so. Deferred to idle: the dialog
    /// runs a nested main loop and must not start while `App` is
    /// borrowed by `perform`.
    fn print_active_tab(&mut self) {
        let Some(tab) = self.tabs.active_id() else {
            return;
        };
        let (mode, engine, webview) = match self.tab_uis.get(&tab) {
            Some(ui) => (ui.mode, ui.active_engine, ui.webview.clone()),
            None => return,
        };
        match (mode, engine, webview) {
            (TabMode::WebKit, Some(EngineKind::WebKit), Some(view))
            | (TabMode::Loading, Some(EngineKind::WebKit), Some(view)) => {
                let parent = self.window.clone();
                glib::idle_add_local_once(move || {
                    use webkit2gtk::PrintOperationExt;
                    let op = webkit2gtk::PrintOperation::new(&view);
                    op.run_dialog(parent.as_ref());
                });
            }
            (_, Some(EngineKind::Chromium), _) => {
                self.toast("In chưa hỗ trợ trên nhân CEF — đổi tab sang WebKit để in")
            }
            (_, Some(EngineKind::Servo), _) => {
                self.toast("In chưa hỗ trợ trên nhân Servo — đổi tab sang WebKit để in")
            }
            _ => self.toast("Trang này không in được (trang nội bộ/chưa tải)"),
        }
    }

    pub(super) fn handle_ui_event(&mut self, event: UiEvent) {
        match event {
            UiEvent::Servo(env) => self.handle_servo_event(env),
            UiEvent::Cef(ev) => self.handle_cef_event(ev),
            UiEvent::ImportComplete(result) => self.handle_import_complete(result),
        }
        // Engine-reported URL changes (redirects, in-page nav) too.
        self.update_address_security_icon();
    }

    // ------------------------------------------------------------ data access

    pub(crate) fn history(&self, query: Option<&str>) -> Vec<HistoryEntry> {
        self.storage.history(300, query).unwrap_or_default()
    }

    pub(crate) fn bookmarks(&self, query: Option<&str>) -> Vec<Bookmark> {
        self.storage.list_bookmarks(query).unwrap_or_default()
    }

    pub(crate) fn passwords(&self) -> Vec<PasswordRecord> {
        self.storage.list_passwords().unwrap_or_default()
    }

    /// HTML5 fullscreen (YouTube video…): hide the whole browser
    /// chrome — headerbar/tab strip, toolbar/omnibox, bookmark bar,
    /// sidebar — and fullscreen the window, exactly like Chrome.
    /// Leaving (Esc or the page exiting) restores everything.
    pub(super) fn set_html_fullscreen(&mut self, on: bool) {
        if self.html_fullscreen == on {
            return;
        }
        self.html_fullscreen = on;
        if let Some(header) = &self.chrome_header {
            header.set_visible(!on);
        }
        if let Some(toolbar) = &self.chrome_toolbar {
            toolbar.set_visible(!on);
        }
        if let Some(bar) = &self.bookmark_bar {
            bar.widget().set_visible(!on);
        }
        if on {
            self.sidebar_panel.set_visible(false);
        } else {
            self.sync_tab_layout();
            self.refresh_bookmark_bar();
        }
        if let Some(window) = &self.window {
            if on {
                window.fullscreen();
            } else {
                window.unfullscreen();
            }
        }
    }

    pub(super) fn refresh_bookmark_bar(&mut self) {
        if let Some(bar) = &self.bookmark_bar {
            let prefs = dialogs::customize::UiPrefs::load(&self.storage);
            bar.set_bar_visible(prefs.show_bookmark_bar && !self.html_fullscreen);
            let _ = bar.refresh(&self.storage);
            // Wiring-side workaround (screenshot-verified 22/12/2026):
            // render() show()s each item button and calls
            // items_box.show_all(), but show_all does not recurse into
            // no_show_all children, so the icon/label box inside every
            // button stays hidden and a non-empty bar paints blank
            // (the empty hint, a direct child, shows fine). Show item
            // internals here without touching visibility the widget
            // owns: item buttons, the hint and the » button are never
            // shown by this walk, so overflow-hidden items stay hidden.
            // Drop this once bookmark_bar.rs shows item children itself
            // (e.g. widget.show_all() per item instead of show()).
            fn show_item_internals(container: &gtk::Container, depth: usize) {
                for child in container.children() {
                    if child.is::<gtk::Viewport>() || child.is::<gtk::Box>() {
                        child.show();
                    } else if depth > 1 && child.is::<gtk::Label>() {
                        // depth 1 is the empty hint: widget-owned.
                        child.show();
                    }
                    if let Ok(inner) = child.downcast::<gtk::Container>() {
                        show_item_internals(&inner, depth + 1);
                    }
                }
            }
            show_item_internals(bar.widget().upcast_ref::<gtk::Container>(), 1);
        }
    }

    pub(crate) fn delete_bookmark(&mut self, id: i64) {
        let _ = self.storage.delete_bookmark(id);
        self.refresh_bookmark_bar();
        self.refresh_home_pages();
        self.sync_chrome();
    }

    pub(crate) fn clear_history(&mut self) {
        let _ = self.storage.clear_history();
        self.refresh_home_pages();
    }

    pub(crate) fn delete_password(&mut self, id: i64) {
        let _ = self.storage.delete_password(id);
        self.refresh_home_pages();
    }

    /// Decrypt one password through the vault and put it on the clipboard.
    /// The plaintext is never logged or stored in a toast.
    pub(crate) fn copy_password_clipboard(&mut self, id: i64) -> Result<(), String> {
        let ciphertext = self
            .storage
            .password_ciphertext(id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "không tìm thấy mật khẩu".to_string())?;
        if self.vault.is_none() {
            let vault =
                Vault::open_or_create(&self.paths.vault_key_path()).map_err(|e| e.to_string())?;
            self.vault = Some(vault);
        }
        let vault = self
            .vault
            .as_ref()
            .ok_or_else(|| "vault chưa sẵn sàng".to_string())?;
        let plain = vault
            .decrypt_string(&ciphertext)
            .map_err(|e| e.to_string())?;
        let clipboard = gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD);
        clipboard.set_text(&plain);
        // Deliberately no `clipboard.store()`: that hands the secret
        // to the clipboard manager, which would keep (and persist)
        // the password after Trivane exits. The passwords
        // dialog arms the TTL auto-clear (`arm_password_clipboard_expiry`)
        // right after this returns.
        self.toast(format!(
            "Đã chép mật khẩu — tự xóa khỏi clipboard sau {PASSWORD_CLIPBOARD_TTL_SECS} giây"
        ));
        Ok(())
    }

    pub(crate) fn toast(&mut self, text: impl Into<String>) {
        let text = text.into();
        self.toast_seq += 1;
        self.toast_label.set_text(&text);
        self.toast_label.set_visible(true);
        self.toast_revealer.set_reveal_child(true);
        self.toast_until = Some(Instant::now() + Duration::from_secs(4));
    }

    /// Stop every engine and process group owned by the browser. Called after
    /// the GTK main loop exits.
    pub fn shutdown(&mut self) {
        if self.shutting_down {
            return;
        }
        // Persist the session before any engine/tab teardown so a clean
        // close always restores the exact tab set. No-op when the UI never
        // built any tab, which preserves the previously saved session.
        self.save_session();
        self.shutting_down = true;
        self.toast_until = None;
        let ids: Vec<TabId> = self.tab_uis.keys().copied().collect();
        for id in ids {
            if let Some(tab) = self.tab_uis.get_mut(&id) {
                if let Some(tx) = tab.servo_tx.take() {
                    let _ = tx.send(ServoCmd::Shutdown);
                }
                tab.webview = None;
                tab.viewport = None;
                tab.page.set_visible(false);
            }
        }
        if let Some(mut cef) = self.cef.take() {
            cef.shutdown();
        }
        self.cef_ready = false;
        self.cef_pending.clear();
        self.cef_tabs.clear();

        // Wait briefly for Servo worker threads to reap their processes.
        let deadline = Instant::now() + Duration::from_millis(2200);
        while Instant::now() < deadline {
            let alive = self
                .servo_pids
                .iter()
                .any(|pid| unsafe { libc::kill(*pid as i32, 0) == 0 });
            if !alive {
                break;
            }
            std::thread::sleep(Duration::from_millis(30));
        }
        self.tab_uis.clear();
    }
}

#[cfg(test)]
mod menu_tests {
    use super::{main_menu_entries, Action, IconTheme, MainMenuState, MenuEntry, ThemePreference};

    fn state() -> MainMenuState {
        MainMenuState {
            vertical_tabs: false,
            split_open: false,
            theme: ThemePreference::Dark,
            icon_theme: IconTheme::Outline,
            home_dashboard: false,
            zoom_percent: 125,
            vault_exists: true,
            password_count: 3,
            groups: Vec::new(),
            extensions_enabled: false,
            extension_dir_count: 0,
            private: false,
        }
    }

    /// Flatten items including submenu children (depth-first).
    fn items(entries: &[MenuEntry]) -> Vec<(&str, Option<&str>, bool, bool, &Action)> {
        let mut out = Vec::new();
        for entry in entries {
            match entry {
                MenuEntry::Item {
                    title,
                    shortcut,
                    checked,
                    unsupported,
                    action,
                    ..
                } => out.push((title.as_str(), *shortcut, *checked, *unsupported, action)),
                MenuEntry::Submenu { children, .. } => out.extend(items(children)),
                _ => {}
            }
        }
        out
    }

    #[test]
    fn menu_follows_chrome_vietnamese_order() {
        let entries = main_menu_entries(&state());
        assert!(matches!(entries.first(), Some(MenuEntry::Item { .. })));
        assert!(matches!(entries.last(), Some(MenuEntry::Item { .. })));
        for pair in entries.windows(2) {
            assert!(
                !(matches!(pair[0], MenuEntry::Separator)
                    && matches!(pair[1], MenuEntry::Separator)),
                "doubled separator"
            );
        }
        // Top-level titles in Chrome order (submenus by their row).
        let titles: Vec<&str> = entries
            .iter()
            .filter_map(|e| match e {
                MenuEntry::Item { title, .. } => Some(title.as_str()),
                MenuEntry::Submenu { title, .. } => Some(title.as_str()),
                MenuEntry::Profile { title, .. } => Some(title.as_str()),
                MenuEntry::Zoom { .. } => Some("Thu phóng"),
                MenuEntry::Separator => None,
            })
            .collect();
        let pos = |needle: &str| {
            titles
                .iter()
                .position(|t| t.starts_with(needle))
                .unwrap_or_else(|| panic!("missing menu row {needle}: {titles:?}"))
        };
        let order = [
            "Thẻ mới",
            "Cửa sổ mới",
            "Cửa sổ ẩn danh mới",
            "Hồ sơ cục bộ",
            "Mật khẩu và tự động điền",
            "Nhật ký",
            "Tệp đã tải xuống",
            "Dấu trang và danh sách",
            "Nhóm thẻ",
            "Tiện ích mở rộng",
            "Xóa dữ liệu duyệt web",
            "Thu phóng",
            "In",
            "Tìm kiếm trên trang",
            "Dịch",
            "Tìm và chỉnh sửa",
            "Truyền, lưu và chia sẻ",
            "Công cụ khác",
            "Cài đặt",
            "Trợ giúp",
            "Thoát",
        ];
        for pair in order.windows(2) {
            assert!(
                pos(pair[0]) < pos(pair[1]),
                "{} before {}",
                pair[0],
                pair[1]
            );
        }
        // Zoom row carries the real percent from state.
        assert!(entries
            .iter()
            .any(|e| matches!(e, MenuEntry::Zoom { percent: 125 })));
        // Profile reports local state, never an invented name.
        let profile = entries.iter().find_map(|e| match e {
            MenuEntry::Profile { title, subtitle } => Some((title, subtitle)),
            _ => None,
        });
        let (title, subtitle) = profile.expect("profile row");
        assert_eq!(title, "Hồ sơ cục bộ");
        assert!(subtitle.contains("Chưa đăng nhập"), "{subtitle}");
        assert!(subtitle.contains("3 mật khẩu"), "{subtitle}");
    }

    #[test]
    fn unsupported_rows_are_badged_and_toast_never_silent() {
        let entries = main_menu_entries(&state());
        for (title, _, _, unsupported, action) in items(&entries) {
            if unsupported {
                assert!(
                    matches!(action, Action::MenuUnsupported(name) if *name == title),
                    "{title} must toast its own name"
                );
            } else {
                assert!(
                    !matches!(action, Action::MenuUnsupported(_)),
                    "{title} is real but dispatches unsupported"
                );
            }
        }
        // The known gaps stay visible + badged, not hidden.
        let rows = items(&entries);
        for gap in [
            "Cửa sổ mới",
            "Dịch",
            "Tìm và chỉnh sửa",
        ] {
            let row = rows.iter().find(|(t, ..)| *t == gap).expect(gap);
            assert!(row.3, "{gap} must be badged chưa hỗ trợ");
        }
    }

    #[test]
    fn menu_shortcuts_match_real_chords() {
        let entries = main_menu_entries(&state());
        let rows = items(&entries);
        let hint = |pred: fn(&Action) -> bool| {
            rows.iter()
                .find(|(_, _, _, _, a)| pred(a))
                .map(|(_, s, _, _, _)| *s)
        };
        assert_eq!(hint(|a| matches!(a, Action::NewTab)), Some(Some("Ctrl+T")));
        assert_eq!(
            hint(|a| matches!(a, Action::NewPrivateWindow)),
            Some(Some("Ctrl+Shift+N"))
        );
        assert_eq!(
            hint(|a| matches!(a, Action::ShowDownloads)),
            Some(Some("Ctrl+J"))
        );
        assert_eq!(
            hint(|a| matches!(a, Action::ClearBrowsingData)),
            Some(Some("Ctrl+Shift+Del"))
        );
        assert_eq!(
            hint(|a| matches!(a, Action::PrintPage)),
            Some(Some("Ctrl+P"))
        );
        assert_eq!(
            hint(|a| matches!(a, Action::FindInPage)),
            Some(Some("Ctrl+F"))
        );
        // "Cài đặt" row (the extensions row also opens Settings,
        // without a chord hint).
        assert_eq!(
            rows.iter()
                .find(|(t, _, _, _, _)| *t == "Cài đặt")
                .map(|(_, s, _, _, _)| *s),
            Some(Some("Ctrl+,"))
        );
        // No chord is promised twice at the top level (submenu
        // duplicates of palette/settings are intentional mirrors).
        let mut seen = std::collections::HashSet::new();
        for entry in &entries {
            if let MenuEntry::Item { icon, shortcut, .. } = entry {
                assert!(!icon.is_empty(), "every row carries an icon");
                if let Some(shortcut) = shortcut {
                    assert!(seen.insert(*shortcut), "duplicate shortcut {shortcut}");
                }
            }
        }
    }

    #[test]
    fn theme_group_and_layout_state_follow_snapshot() {
        let mut st = state();
        st.theme = ThemePreference::Light;
        st.groups = vec![(7, "Học tập".into(), 2, true), (9, "Game".into(), 1, false)];
        let entries = main_menu_entries(&st);
        let rows = items(&entries);
        let theme_checked: Vec<&&Action> = rows
            .iter()
            .filter(|(_, _, checked, _, a)| *checked && matches!(a, Action::SetTheme(_)))
            .map(|(_, _, _, _, a)| a)
            .collect();
        assert_eq!(theme_checked.len(), 1, "exactly one theme checked");
        assert!(matches!(theme_checked[0], Action::SetTheme(p) if *p == ThemePreference::Light));
        // Group rows: counts, active group checked, leave row present.
        assert!(rows.iter().any(|(t, _, checked, _, a)| {
            *t == "Học tập (2 thẻ)"
                && *checked
                && matches!(a, Action::AssignActiveTabToGroup(Some(7)))
        }));
        assert!(rows.iter().any(|(t, _, _, _, a)| t.starts_with("Rời nhóm")
            && matches!(a, Action::AssignActiveTabToGroup(None))));
        // Customize-home submenu exists under Công cụ khác.
        fn has_submenu(entries: &[MenuEntry], needle: &str) -> bool {
            entries.iter().any(|e| match e {
                MenuEntry::Submenu {
                    title, children, ..
                } => title.starts_with(needle) || has_submenu(children, needle),
                _ => false,
            })
        }
        assert!(has_submenu(&entries, "Tùy chỉnh trang chủ/ảnh nền"));
        assert!(has_submenu(&entries, "Công cụ khác"));
    }
}

#[cfg(test)]
mod omnibox_ui_tests {
    use super::{highlighted_markup, omnibox_icon_glyph, omnibox_key_action, OmniboxKey};
    use shadow_core::omnibox::OmniboxIcon;

    #[test]
    fn arrows_and_pages_move_selection() {
        assert_eq!(
            omnibox_key_action("down", false, false, false, true, false),
            OmniboxKey::Move(1)
        );
        assert_eq!(
            omnibox_key_action("up", false, false, false, true, false),
            OmniboxKey::Move(-1)
        );
        assert_eq!(
            omnibox_key_action("page_down", false, false, false, true, false),
            OmniboxKey::Move(8)
        );
        // Down still claimed when closed: it reopens the popover.
        assert_eq!(
            omnibox_key_action("down", false, false, false, false, false),
            OmniboxKey::Move(1)
        );
        assert_eq!(
            omnibox_key_action("n", true, false, false, true, false),
            OmniboxKey::Move(1)
        );
        assert_eq!(
            omnibox_key_action("p", true, false, false, true, false),
            OmniboxKey::Move(-1)
        );
    }

    #[test]
    fn enter_ctrl_enter_escape_and_tab_contract() {
        assert_eq!(
            omnibox_key_action("return", false, false, false, true, false),
            OmniboxKey::Activate { new_tab: false }
        );
        assert_eq!(
            omnibox_key_action("return", true, false, false, true, false),
            OmniboxKey::Activate { new_tab: true }
        );
        assert_eq!(
            omnibox_key_action("kp_enter", false, false, true, false, false),
            OmniboxKey::Activate { new_tab: true }
        );
        // Esc inside the entry always abandons the edit (restore +
        // unfocus), popover open or already closed.
        assert_eq!(
            omnibox_key_action("escape", false, false, false, true, false),
            OmniboxKey::Dismiss
        );
        assert_eq!(
            omnibox_key_action("escape", false, false, false, false, false),
            OmniboxKey::Dismiss
        );
        // Tab accepts the inline suffix only when one is showing.
        assert_eq!(
            omnibox_key_action("tab", false, false, false, true, true),
            OmniboxKey::AcceptInline
        );
        assert_eq!(
            omnibox_key_action("tab", false, false, false, true, false),
            OmniboxKey::Pass
        );
        assert_eq!(
            omnibox_key_action("a", false, false, false, true, false),
            OmniboxKey::Pass
        );
    }

    #[test]
    fn markup_bolds_matches_and_escapes_the_rest() {
        // Diacritic-insensitive: `dong` bolds `Đóng`.
        assert_eq!(highlighted_markup("Đóng tab", "dong"), "<b>Đóng</b> tab");
        // Markup in titles/URLs must never reach Pango unescaped.
        assert_eq!(
            highlighted_markup("<script> & \"x\"", "script"),
            "&lt;<b>script</b>&gt; &amp; &quot;x&quot;"
        );
        assert_eq!(highlighted_markup("GitHub", ""), "GitHub");
        assert_eq!(highlighted_markup("GitHub", "zzz"), "GitHub");
    }

    #[test]
    fn every_icon_has_a_glyph_fallback() {
        for icon in [
            OmniboxIcon::Lock,
            OmniboxIcon::BrokenLock,
            OmniboxIcon::Warning,
            OmniboxIcon::Page,
            OmniboxIcon::Search,
            OmniboxIcon::Tab,
            OmniboxIcon::Bookmark,
            OmniboxIcon::History,
            OmniboxIcon::Globe,
            OmniboxIcon::Internal,
            OmniboxIcon::File,
        ] {
            assert!(!omnibox_icon_glyph(icon).is_empty(), "{icon:?}");
            assert!(!icon.gtk_icon_name().is_empty(), "{icon:?}");
            assert!(!icon.label().is_empty(), "{icon:?}");
        }
    }
}
