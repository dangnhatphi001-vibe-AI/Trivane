//! Chrome-like keyboard shortcuts: parsing, normalization and a registry.
//!
//! Pure logic only — no GTK/GDK types leak in here, mirroring the rest of
//! `shadow-core`. The UI layer translates a `gdk::EventKey` into
//! `(keyval_name, Modifiers)` and asks [`ShortcutRegistry::lookup`] whether
//! the browser should intercept the key or let it reach the page / text
//! field. See `docs/ACCESSIBILITY-SHORTCUTS.md` for the full table, the
//! focus order and the ATK labelling plan.
//!
//! Canonical text form is Chrome-style: `Ctrl+Shift+T`, `Alt+Left`, `F5`,
//! `Ctrl+1`, `Ctrl+Plus`. Parsing is case-insensitive and accepts common
//! aliases (`Control`, `Option`, `Cmd`/`Super`/`Meta`, `Esc`, `Return`,
//! `PgUp`, `←` is *not* accepted — keep stored strings ASCII).

use std::collections::HashSet;
use std::fmt;

use serde::{Deserialize, Serialize};

/// Modifier keys held while pressing a shortcut.
///
/// `meta` is Super/Win on Linux (GDK `SUPER_MASK`/`META_MASK`); Chrome on
/// Linux barely uses it, but user remaps may.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Modifiers {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub meta: bool,
}

impl Modifiers {
    pub const NONE: Self = Self {
        ctrl: false,
        alt: false,
        shift: false,
        meta: false,
    };
    pub const CTRL: Self = Self {
        ctrl: true,
        alt: false,
        shift: false,
        meta: false,
    };
    pub const ALT: Self = Self {
        ctrl: false,
        alt: true,
        shift: false,
        meta: false,
    };
    pub const SHIFT: Self = Self {
        ctrl: false,
        alt: false,
        shift: true,
        meta: false,
    };
    pub const CTRL_SHIFT: Self = Self {
        ctrl: true,
        alt: false,
        shift: true,
        meta: false,
    };
    pub const CTRL_ALT: Self = Self {
        ctrl: true,
        alt: true,
        shift: false,
        meta: false,
    };

    pub fn new(ctrl: bool, alt: bool, shift: bool, meta: bool) -> Self {
        Self {
            ctrl,
            alt,
            shift,
            meta,
        }
    }

    pub fn is_empty(self) -> bool {
        self == Self::NONE
    }

    /// Parse one modifier token (`ctrl`, `alt`, `shift`, `super`, …).
    /// Returns `None` when the token is not a modifier name.
    fn from_token(token: &str) -> Option<Self> {
        let mut m = Self::NONE;
        match token {
            "ctrl" | "control" | "ctl" => m.ctrl = true,
            "alt" | "option" | "opt" | "mod1" => m.alt = true,
            "shift" => m.shift = true,
            "meta" | "super" | "win" | "windows" | "cmd" | "command" | "mod4" => m.meta = true,
            _ => return None,
        }
        Some(m)
    }

    fn union(self, other: Self) -> Self {
        Self {
            ctrl: self.ctrl || other.ctrl,
            alt: self.alt || other.alt,
            shift: self.shift || other.shift,
            meta: self.meta || other.meta,
        }
    }

    fn overlaps(self, other: Self) -> bool {
        (self.ctrl && other.ctrl)
            || (self.alt && other.alt)
            || (self.shift && other.shift)
            || (self.meta && other.meta)
    }
}

impl fmt::Display for Modifiers {
    /// `Ctrl+Alt+Shift+Super` order, matching Chrome's help pages.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut parts: Vec<&str> = Vec::new();
        if self.ctrl {
            parts.push("Ctrl");
        }
        if self.alt {
            parts.push("Alt");
        }
        if self.shift {
            parts.push("Shift");
        }
        if self.meta {
            parts.push("Super");
        }
        write!(f, "{}", parts.join("+"))
    }
}

/// A non-modifier key, normalized so the same physical shortcut always
/// compares equal regardless of how it was spelled or which layout produced
/// it. Letters are stored lowercase; `Shift` lives in [`Modifiers`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Key {
    /// Letter or digit, lowercase (`'t'`, `'1'`, `'0'`).
    Char(char),
    Tab,
    Enter,
    Escape,
    Space,
    Backspace,
    Delete,
    Home,
    End,
    PageUp,
    PageDown,
    Left,
    Right,
    Up,
    Down,
    /// `F1`..=`F35`.
    Function(u8),
    /// `=`/`+` key; zoom-in. GDK reports `equal` unshifted, `plus` shifted.
    Plus,
    Minus,
    Comma,
    Period,
    Slash,
    Backslash,
    Semicolon,
    Apostrophe,
    Grave,
    BracketLeft,
    BracketRight,
}

impl Key {
    /// Parse a key token from a stored shortcut string (`t`, `F5`, `Left`,
    /// `PgUp`, `plus`, `-`, `=`…). Case-insensitive.
    fn from_token(token: &str) -> Option<Key> {
        let lower = token.to_ascii_lowercase();
        let key = match lower.as_str() {
            "tab" => Key::Tab,
            "enter" | "return" | "kp_enter" => Key::Enter,
            "escape" | "esc" => Key::Escape,
            "space" | "spacebar" => Key::Space,
            "backspace" | "back" => Key::Backspace,
            "delete" | "del" => Key::Delete,
            "home" => Key::Home,
            "end" => Key::End,
            "pageup" | "page_up" | "pgup" | "prior" => Key::PageUp,
            "pagedown" | "page_down" | "pgdn" | "pgdown" | "next" => Key::PageDown,
            "left" | "arrowleft" => Key::Left,
            "right" | "arrowright" => Key::Right,
            "up" | "arrowup" => Key::Up,
            "down" | "arrowdown" => Key::Down,
            "plus" | "+" | "=" | "equal" => Key::Plus,
            "minus" | "-" | "_" => Key::Minus,
            "comma" | "," => Key::Comma,
            "period" | "." => Key::Period,
            "slash" | "/" => Key::Slash,
            "backslash" | "\\" => Key::Backslash,
            "semicolon" | ";" => Key::Semicolon,
            "apostrophe" | "'" => Key::Apostrophe,
            "grave" | "`" | "~" => Key::Grave,
            "bracketleft" | "[" => Key::BracketLeft,
            "bracketright" | "]" => Key::BracketRight,
            _ => {
                if let Some(rest) = lower.strip_prefix('f') {
                    if let Ok(n) = rest.parse::<u8>() {
                        if (1..=35).contains(&n) {
                            return Some(Key::Function(n));
                        }
                    }
                }
                let mut chars = lower.chars();
                match (chars.next(), chars.next()) {
                    (Some(c), None) if c.is_ascii_alphanumeric() => Key::Char(c),
                    _ => return None,
                }
            }
        };
        Some(key)
    }

    /// Map a GDK keyval name (`event.keyval().name()`) to a normalized key.
    ///
    /// Returns the key plus whether `Shift` must be *cleared* from the
    /// modifiers: GDK reports `Ctrl+=` as `equal` (no shift) and
    /// `Ctrl+Shift+=` as `plus` (shift), but Chrome treats both as zoom-in,
    /// so [`Key::Plus`] swallows the shift bit. Same for `Minus`/`underscore`.
    fn from_gdk_name(name: &str) -> Option<(Key, bool)> {
        let (key, clear_shift) = match name {
            "Tab" | "ISO_Left_Tab" => (Key::Tab, false),
            "Return" | "KP_Enter" => (Key::Enter, false),
            "Escape" => (Key::Escape, false),
            "space" | "KP_Space" => (Key::Space, false),
            "BackSpace" => (Key::Backspace, false),
            "Delete" | "KP_Delete" => (Key::Delete, false),
            "Home" | "KP_Home" => (Key::Home, false),
            "End" | "KP_End" => (Key::End, false),
            "Page_Up" | "KP_Page_Up" => (Key::PageUp, false),
            "Page_Down" | "KP_Page_Down" => (Key::PageDown, false),
            "Left" | "KP_Left" => (Key::Left, false),
            "Right" | "KP_Right" => (Key::Right, false),
            "Up" | "KP_Up" => (Key::Up, false),
            "Down" | "KP_Down" => (Key::Down, false),
            "equal" | "plus" | "KP_Add" => (Key::Plus, true),
            "minus" | "underscore" | "KP_Subtract" => (Key::Minus, true),
            "comma" => (Key::Comma, false),
            "period" | "KP_Decimal" => (Key::Period, false),
            "slash" | "KP_Divide" => (Key::Slash, false),
            "backslash" => (Key::Backslash, false),
            "semicolon" => (Key::Semicolon, false),
            "apostrophe" => (Key::Apostrophe, false),
            "grave" | "asciitilde" => (Key::Grave, false),
            "bracketleft" | "braceleft" => (Key::BracketLeft, false),
            "bracketright" | "braceright" => (Key::BracketRight, false),
            _ => {
                if let Some(rest) = name.strip_prefix('F') {
                    if let Ok(n) = rest.parse::<u8>() {
                        if (1..=35).contains(&n) {
                            return Some((Key::Function(n), false));
                        }
                    }
                }
                // Single printable ASCII: letters arrive uppercase when
                // Shift is held ("T"), digits as-is ("1"). Keypad digits
                // arrive as "KP_1".."KP_0" and mean the same as "1".."0".
                let digit = name.strip_prefix("KP_").unwrap_or(name);
                let mut chars = digit.chars();
                match (chars.next(), chars.next()) {
                    (Some(c), None) if c.is_ascii_alphanumeric() => {
                        (Key::Char(c.to_ascii_lowercase()), false)
                    }
                    _ => return None,
                }
            }
        };
        Some((key, clear_shift))
    }
}

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Key::Char(c) => write!(f, "{}", c.to_ascii_uppercase()),
            Key::Function(n) => write!(f, "F{n}"),
            Key::Tab => write!(f, "Tab"),
            Key::Enter => write!(f, "Enter"),
            Key::Escape => write!(f, "Escape"),
            Key::Space => write!(f, "Space"),
            Key::Backspace => write!(f, "Backspace"),
            Key::Delete => write!(f, "Delete"),
            Key::Home => write!(f, "Home"),
            Key::End => write!(f, "End"),
            Key::PageUp => write!(f, "PageUp"),
            Key::PageDown => write!(f, "PageDown"),
            Key::Left => write!(f, "Left"),
            Key::Right => write!(f, "Right"),
            Key::Up => write!(f, "Up"),
            Key::Down => write!(f, "Down"),
            Key::Plus => write!(f, "Plus"),
            Key::Minus => write!(f, "Minus"),
            Key::Comma => write!(f, "Comma"),
            Key::Period => write!(f, "Period"),
            Key::Slash => write!(f, "Slash"),
            Key::Backslash => write!(f, "Backslash"),
            Key::Semicolon => write!(f, "Semicolon"),
            Key::Apostrophe => write!(f, "Apostrophe"),
            Key::Grave => write!(f, "Grave"),
            Key::BracketLeft => write!(f, "BracketLeft"),
            Key::BracketRight => write!(f, "BracketRight"),
        }
    }
}

/// One complete shortcut: modifiers + key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Shortcut {
    pub modifiers: Modifiers,
    pub key: Key,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParseError {
    Empty,
    /// e.g. `Ctrl+Ctrl+T`
    DuplicateModifier(String),
    /// e.g. `Ctrl+Banana`
    UnknownKey(String),
    /// e.g. `Ctrl+Shift` — modifiers with no key.
    MissingKey,
    /// e.g. `T+W` — two non-modifier keys.
    MultipleKeys,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ParseError::Empty => write!(f, "phím tắt trống"),
            ParseError::DuplicateModifier(m) => write!(f, "phím bổ trợ lặp: {m}"),
            ParseError::UnknownKey(k) => write!(f, "không nhận ra phím: {k}"),
            ParseError::MissingKey => write!(f, "thiếu phím chính (chỉ có phím bổ trợ)"),
            ParseError::MultipleKeys => write!(f, "phím tắt chỉ được có một phím chính"),
        }
    }
}

impl std::error::Error for ParseError {}

impl Shortcut {
    pub fn new(modifiers: Modifiers, key: Key) -> Self {
        Self { modifiers, key }
    }

    /// Parse a stored shortcut string: `Ctrl+Shift+T`, `alt+left`, `F5`,
    /// `Ctrl+Plus`, `Ctrl++` (trailing `+` means the plus key).
    pub fn parse(text: &str) -> Result<Self, ParseError> {
        let text = text.trim();
        if text.is_empty() {
            return Err(ParseError::Empty);
        }
        // "Ctrl++" -> tokens ["ctrl", "", ""]; the empty token is the
        // literal '+' key. Normalize by rewriting a trailing "++".
        let owned;
        let text = if let Some(stripped) = text.strip_suffix("++") {
            owned = format!("{stripped}+plus");
            owned.as_str()
        } else if text == "+" {
            owned = "plus".to_string();
            owned.as_str()
        } else {
            text
        };

        let mut modifiers = Modifiers::NONE;
        let mut key: Option<Key> = None;
        for raw in text.split('+') {
            let token = raw.trim().to_ascii_lowercase();
            if token.is_empty() {
                return Err(ParseError::UnknownKey(raw.to_string()));
            }
            if let Some(m) = Modifiers::from_token(&token) {
                if modifiers.overlaps(m) {
                    return Err(ParseError::DuplicateModifier(token));
                }
                modifiers = modifiers.union(m);
                continue;
            }
            if key.is_some() {
                return Err(ParseError::MultipleKeys);
            }
            key = Some(Key::from_token(&token).ok_or(ParseError::UnknownKey(token))?);
        }
        let key = key.ok_or(ParseError::MissingKey)?;
        // Canonicalize zoom keys the same way `from_gdk_name` does, so a
        // stored "Ctrl+Shift+Plus" still matches the physical Ctrl+= press.
        let modifiers = if matches!(key, Key::Plus | Key::Minus) {
            Modifiers {
                shift: false,
                ..modifiers
            }
        } else {
            modifiers
        };
        Ok(Self { modifiers, key })
    }

    /// Build from a GDK keyval name + modifier state, as reported by
    /// `gdk::EventKey`. `None` for keys the registry never binds (dead
    /// keys, media keys, bare modifier presses, …) — the UI should let
    /// those fall through untouched.
    pub fn from_gdk_name(name: &str, modifiers: Modifiers) -> Option<Self> {
        let (key, clear_shift) = Key::from_gdk_name(name)?;
        let modifiers = if clear_shift {
            Modifiers {
                shift: false,
                ..modifiers
            }
        } else {
            modifiers
        };
        Some(Self { modifiers, key })
    }

    /// True for the text-editing chords that must always reach the focused
    /// entry/page (select-all, copy, paste, cut, undo/redo, word-wise
    /// caret movement). These are deliberately *not* in the default
    /// registry; this helper lets the UI double-check before intercepting
    /// a user-remapped binding.
    pub fn is_text_editing(self) -> bool {
        let m = self.modifiers;
        if m.alt || m.meta {
            return false;
        }
        match self.key {
            Key::Char('a' | 'c' | 'v' | 'x' | 'z' | 'y') => m.ctrl && !m.shift,
            Key::Left | Key::Right | Key::Home | Key::End => m.ctrl,
            Key::Backspace | Key::Delete => m.ctrl && !m.shift,
            _ => false,
        }
    }
}

impl fmt::Display for Shortcut {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.modifiers.is_empty() {
            write!(f, "{}", self.key)
        } else {
            write!(f, "{}+{}", self.modifiers, self.key)
        }
    }
}

impl std::str::FromStr for Shortcut {
    type Err = ParseError;
    fn from_str(s: &str) -> Result<Self, ParseError> {
        Self::parse(s)
    }
}

/// What a shortcut does. Variants that already have a counterpart in the
/// UI's `Action` enum are marked in `docs/ACCESSIBILITY-SHORTCUTS.md`;
/// the rest are proposed actions the UI still needs to grow (find-in-page,
/// zoom, reopen-closed-tab, …). The core never performs them itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShortcutAction {
    NewTab,
    CloseTab,
    ReopenClosedTab,
    NextTab,
    PrevTab,
    /// `Ctrl+1`..=`Ctrl+8` select that tab; `Ctrl+9` selects the *last*
    /// tab (Chrome semantics), so `9` does not mean "ninth".
    SelectTab(u8),
    NewWindow,
    NewPrivateWindow,
    CloseWindow,
    FocusAddress,
    /// F6 / Shift+F6: cycle focus between tab strip, toolbar, address
    /// entry and page (see focus order in the docs).
    FocusNextPane,
    FocusPrevPane,
    Reload,
    HardReload,
    StopLoading,
    Back,
    Forward,
    Home,
    ToggleBookmark,
    ShowHistory,
    ShowDownloads,
    ShowBookmarks,
    ShowSettings,
    /// Ctrl+Alt+S: toggle the two-pane split view.
    ToggleSplit,
    /// Ctrl+Alt+V: toggle vertical (sidebar) tabs.
    ToggleVerticalTabs,
    /// Ctrl+Alt+Left/Right: focus the primary/secondary split pane.
    FocusSplitPrimary,
    FocusSplitSecondary,
    CommandPalette,
    FindInPage,
    FindNext,
    FindPrev,
    ZoomIn,
    ZoomOut,
    ZoomReset,
    Fullscreen,
    Print,
    ViewSource,
    ClearBrowsingData,
    OpenMenu,
    /// Address-bar scope: open the typed address in a new tab (Alt+Enter).
    AddressOpenNewTab,
    /// Address-bar scope: Escape restores the current URL and returns
    /// focus to the page (Chrome behaviour) instead of stopping the load.
    AddressRestore,
}

impl ShortcutAction {
    /// Stable snake_case id for persisted user remaps. Never rename these.
    pub fn id(self) -> String {
        match self {
            ShortcutAction::SelectTab(n) => format!("select_tab_{n}"),
            other => format!("{other:?}")
                .chars()
                .enumerate()
                .flat_map(|(i, c)| {
                    if c.is_ascii_uppercase() && i > 0 {
                        vec!['_', c.to_ascii_lowercase()]
                    } else {
                        vec![c.to_ascii_lowercase()]
                    }
                })
                .collect(),
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        use ShortcutAction::*;
        Some(match id {
            "new_tab" => NewTab,
            "close_tab" => CloseTab,
            "reopen_closed_tab" => ReopenClosedTab,
            "next_tab" => NextTab,
            "prev_tab" => PrevTab,
            "new_window" => NewWindow,
            "new_private_window" => NewPrivateWindow,
            "close_window" => CloseWindow,
            "focus_address" => FocusAddress,
            "focus_next_pane" => FocusNextPane,
            "focus_prev_pane" => FocusPrevPane,
            "reload" => Reload,
            "hard_reload" => HardReload,
            "stop_loading" => StopLoading,
            "back" => Back,
            "forward" => Forward,
            "home" => Home,
            "toggle_bookmark" => ToggleBookmark,
            "show_history" => ShowHistory,
            "show_downloads" => ShowDownloads,
            "show_bookmarks" => ShowBookmarks,
            "show_settings" => ShowSettings,
            "toggle_split" => ToggleSplit,
            "toggle_vertical_tabs" => ToggleVerticalTabs,
            "focus_split_primary" => FocusSplitPrimary,
            "focus_split_secondary" => FocusSplitSecondary,
            "command_palette" => CommandPalette,
            "find_in_page" => FindInPage,
            "find_next" => FindNext,
            "find_prev" => FindPrev,
            "zoom_in" => ZoomIn,
            "zoom_out" => ZoomOut,
            "zoom_reset" => ZoomReset,
            "fullscreen" => Fullscreen,
            "print" => Print,
            "view_source" => ViewSource,
            "clear_browsing_data" => ClearBrowsingData,
            "open_menu" => OpenMenu,
            "address_open_new_tab" => AddressOpenNewTab,
            "address_restore" => AddressRestore,
            _ => {
                let n: u8 = id.strip_prefix("select_tab_")?.parse().ok()?;
                if (1..=9).contains(&n) {
                    SelectTab(n)
                } else {
                    return None;
                }
            }
        })
    }

    /// Vietnamese label for menus, tooltips and the settings UI.
    pub fn label_vi(self) -> String {
        use ShortcutAction::*;
        match self {
            NewTab => "Tab mới".into(),
            CloseTab => "Đóng tab".into(),
            ReopenClosedTab => "Mở lại tab vừa đóng".into(),
            NextTab => "Tab tiếp theo".into(),
            PrevTab => "Tab trước".into(),
            SelectTab(9) => "Chuyển tới tab cuối".into(),
            SelectTab(n) => format!("Chuyển tới tab {n}"),
            NewWindow => "Cửa sổ mới".into(),
            NewPrivateWindow => "Cửa sổ ẩn danh mới".into(),
            CloseWindow => "Đóng cửa sổ".into(),
            FocusAddress => "Nhảy tới thanh địa chỉ".into(),
            FocusNextPane => "Chuyển vùng focus tiếp theo".into(),
            FocusPrevPane => "Chuyển vùng focus trước".into(),
            Reload => "Tải lại trang".into(),
            HardReload => "Tải lại bỏ qua bộ nhớ đệm".into(),
            StopLoading => "Dừng tải trang".into(),
            Back => "Quay lại".into(),
            Forward => "Tiến tới".into(),
            Home => "Về trang chủ".into(),
            ToggleBookmark => "Thêm/bỏ dấu trang".into(),
            ShowHistory => "Lịch sử duyệt web".into(),
            ShowDownloads => "Tệp đã tải xuống".into(),
            ShowBookmarks => "Dấu trang".into(),
            ShowSettings => "Cài đặt".into(),
            ToggleSplit => "Chia đôi màn hình".into(),
            ToggleVerticalTabs => "Tab dọc".into(),
            FocusSplitPrimary => "Chuyển sang nửa màn hình trái".into(),
            FocusSplitSecondary => "Chuyển sang nửa màn hình phải".into(),
            CommandPalette => "Bảng lệnh".into(),
            FindInPage => "Tìm trong trang".into(),
            FindNext => "Kết quả tìm tiếp theo".into(),
            FindPrev => "Kết quả tìm trước".into(),
            ZoomIn => "Phóng to trang".into(),
            ZoomOut => "Thu nhỏ trang".into(),
            ZoomReset => "Đặt lại mức phóng".into(),
            Fullscreen => "Toàn màn hình".into(),
            Print => "In trang".into(),
            ViewSource => "Xem mã nguồn trang".into(),
            ClearBrowsingData => "Xóa dữ liệu duyệt web".into(),
            OpenMenu => "Mở menu chính".into(),
            AddressOpenNewTab => "Mở địa chỉ trong tab mới".into(),
            AddressRestore => "Khôi phục địa chỉ hiện tại".into(),
        }
    }
}

/// Where a binding applies. A scoped binding wins over a global one for
/// the same shortcut (Escape in the address bar vs. Escape on the page).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShortcutScope {
    Global,
    AddressBar,
    Page,
}

/// What currently has keyboard focus, as far as dispatch cares.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FocusContext {
    /// Tab strip / toolbar / status bar.
    Chrome,
    /// The omnibox entry (text editing must keep working).
    AddressBar,
    /// Web content (Servo/CEF viewport or WebKit view).
    Page,
    /// A modal dialog or popover menu is up: browser shortcuts must not
    /// fire behind it. GTK handles Escape/arrows inside the dialog itself.
    Modal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Binding {
    pub shortcut: Shortcut,
    pub action: ShortcutAction,
    pub scope: ShortcutScope,
}

/// The set of active bindings: Chrome-like defaults plus optional user
/// remaps. Lookup is linear — a few dozen bindings, checked once per
/// key press, so no hash map is warranted.
#[derive(Clone, Debug, Default)]
pub struct ShortcutRegistry {
    bindings: Vec<Binding>,
}

impl ShortcutRegistry {
    pub fn empty() -> Self {
        Self {
            bindings: Vec::new(),
        }
    }

    /// Chrome-on-Linux defaults, restricted to what Trivane has or
    /// is planned to have. Editing chords (Ctrl+A/C/V/X/Z) are absent on
    /// purpose so they always reach the focused entry/page.
    pub fn chrome_defaults() -> Self {
        use Key::*;
        use Modifiers as M;
        use ShortcutAction as A;
        use ShortcutScope as S;
        let mut r = Self::empty();
        let mut add = |modifiers: M, key: Key, action: A| {
            r.bindings.push(Binding {
                shortcut: Shortcut::new(modifiers, key),
                action,
                scope: S::Global,
            });
        };
        // Tabs & windows
        add(M::CTRL, Char('t'), A::NewTab);
        add(M::CTRL, Char('w'), A::CloseTab);
        add(M::CTRL_SHIFT, Char('t'), A::ReopenClosedTab);
        add(M::CTRL, Tab, A::NextTab);
        add(M::CTRL_SHIFT, Tab, A::PrevTab);
        add(M::CTRL, PageDown, A::NextTab);
        add(M::CTRL, PageUp, A::PrevTab);
        for n in 1..=9u8 {
            add(
                M::CTRL,
                Char(char::from_digit(n as u32, 10).unwrap()),
                A::SelectTab(n),
            );
        }
        add(M::CTRL, Char('n'), A::NewWindow);
        add(M::CTRL_SHIFT, Char('n'), A::NewPrivateWindow);
        add(M::CTRL_SHIFT, Char('w'), A::CloseWindow);
        // Address bar & focus
        add(M::CTRL, Char('l'), A::FocusAddress);
        add(M::ALT, Char('d'), A::FocusAddress);
        // Ctrl+K belongs to the command palette in Trivane.
        add(M::NONE, Function(6), A::FocusNextPane);
        add(M::SHIFT, Function(6), A::FocusPrevPane);
        // Navigation
        add(M::CTRL, Char('r'), A::Reload);
        add(M::NONE, Function(5), A::Reload);
        add(M::CTRL_SHIFT, Char('r'), A::HardReload);
        add(M::SHIFT, Function(5), A::HardReload);
        add(M::NONE, Escape, A::StopLoading);
        add(M::ALT, Left, A::Back);
        add(M::ALT, Right, A::Forward);
        add(M::ALT, Home, A::Home);
        // Page & chrome
        add(M::CTRL, Char('d'), A::ToggleBookmark);
        add(M::CTRL, Char('h'), A::ShowHistory);
        add(M::CTRL, Char('j'), A::ShowDownloads);
        add(M::CTRL_SHIFT, Char('o'), A::ShowBookmarks);
        add(M::CTRL, Comma, A::ShowSettings);
        // Trivane layout chords (toolbar tooltips / ⋮ menu promise
        // these; they must live in the registry, not only in the window
        // bubble handler, or they die while a Servo/CEF page has focus).
        add(M::CTRL_ALT, Char('s'), A::ToggleSplit);
        add(M::CTRL_ALT, Char('v'), A::ToggleVerticalTabs);
        add(M::CTRL_ALT, Left, A::FocusSplitPrimary);
        add(M::CTRL_ALT, Right, A::FocusSplitSecondary);
        add(M::CTRL_SHIFT, Char('p'), A::CommandPalette);
        add(M::CTRL, Char('f'), A::FindInPage);
        add(M::CTRL, Char('g'), A::FindNext);
        add(M::CTRL_SHIFT, Char('g'), A::FindPrev);
        add(M::CTRL, Plus, A::ZoomIn);
        add(M::CTRL, Minus, A::ZoomOut);
        add(M::CTRL, Char('0'), A::ZoomReset);
        add(M::NONE, Function(11), A::Fullscreen);
        add(M::CTRL, Char('p'), A::Print);
        add(M::CTRL, Char('u'), A::ViewSource);
        add(M::CTRL_SHIFT, Delete, A::ClearBrowsingData);
        add(M::ALT, Char('f'), A::OpenMenu);
        add(M::NONE, Function(10), A::OpenMenu);
        // Address-bar-only bindings (win over the global Escape).
        r.bindings.push(Binding {
            shortcut: Shortcut::new(M::ALT, Enter),
            action: A::AddressOpenNewTab,
            scope: S::AddressBar,
        });
        r.bindings.push(Binding {
            shortcut: Shortcut::new(M::NONE, Escape),
            action: A::AddressRestore,
            scope: S::AddressBar,
        });
        r
    }

    pub fn bindings(&self) -> &[Binding] {
        &self.bindings
    }

    /// Decide whether the browser intercepts this key press.
    ///
    /// `Some(action)` = browser handles it, do not forward to the page.
    /// `None` = let it reach the focused widget/page untouched (typing,
    /// editing chords, page shortcuts like a site's own Ctrl+K handler
    /// when unbound, …). In a modal context nothing is intercepted.
    pub fn lookup(&self, context: FocusContext, shortcut: Shortcut) -> Option<ShortcutAction> {
        if context == FocusContext::Modal {
            return None;
        }
        // Scoped bindings first, then global.
        let scoped = match context {
            FocusContext::AddressBar => Some(ShortcutScope::AddressBar),
            FocusContext::Page => Some(ShortcutScope::Page),
            _ => None,
        };
        if let Some(scope) = scoped {
            if let Some(b) = self
                .bindings
                .iter()
                .find(|b| b.scope == scope && b.shortcut == shortcut)
            {
                return Some(b.action);
            }
        }
        self.bindings
            .iter()
            .find(|b| b.scope == ShortcutScope::Global && b.shortcut == shortcut)
            .map(|b| b.action)
    }

    /// Convenience for the UI key handler: GDK name + modifiers + context
    /// straight to an action.
    pub fn lookup_gdk(
        &self,
        context: FocusContext,
        gdk_name: &str,
        modifiers: Modifiers,
    ) -> Option<ShortcutAction> {
        self.lookup(context, Shortcut::from_gdk_name(gdk_name, modifiers)?)
    }

    /// All shortcuts currently bound to an action (for tooltips/menus,
    /// e.g. "Tải lại (Ctrl+R)").
    pub fn shortcuts_for(&self, action: ShortcutAction) -> Vec<Shortcut> {
        self.bindings
            .iter()
            .filter(|b| b.action == action)
            .map(|b| b.shortcut)
            .collect()
    }

    /// Bind `shortcut` to `action` in `scope`, replacing any existing
    /// binding for the same shortcut+scope. Returns the action that was
    /// displaced, if any, so the settings UI can warn about the conflict.
    pub fn bind(
        &mut self,
        shortcut: Shortcut,
        action: ShortcutAction,
        scope: ShortcutScope,
    ) -> Option<ShortcutAction> {
        if let Some(existing) = self
            .bindings
            .iter_mut()
            .find(|b| b.scope == scope && b.shortcut == shortcut)
        {
            return Some(std::mem::replace(&mut existing.action, action));
        }
        self.bindings.push(Binding {
            shortcut,
            action,
            scope,
        });
        None
    }

    /// Remove every binding for an action (user cleared it in settings).
    pub fn unbind_action(&mut self, action: ShortcutAction) {
        self.bindings.retain(|b| b.action != action);
    }

    /// Apply persisted user remaps of the form `(action_id, "Ctrl+Shift+T")`.
    /// Each entry replaces *all* default bindings for that action in the
    /// global scope; an empty string unbinds the action. Bad entries are
    /// skipped and reported, never fatal — a corrupt settings row must not
    /// take the browser down.
    pub fn apply_overrides<'a>(
        &mut self,
        overrides: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> Vec<String> {
        let mut errors = Vec::new();
        for (id, text) in overrides {
            let Some(action) = ShortcutAction::from_id(id) else {
                errors.push(format!("hành động không rõ: {id}"));
                continue;
            };
            if text.trim().is_empty() {
                self.unbind_action(action);
                continue;
            }
            match Shortcut::parse(text) {
                Ok(shortcut) => {
                    self.unbind_action(action);
                    self.bind(shortcut, action, ShortcutScope::Global);
                }
                Err(e) => errors.push(format!("{id}: {e}")),
            }
        }
        errors
    }

    /// Duplicate (shortcut, scope) pairs — should always be empty for
    /// `chrome_defaults()`; useful as a sanity check after remaps.
    pub fn conflicts(&self) -> Vec<Shortcut> {
        let mut seen: HashSet<(Shortcut, ShortcutScope)> = HashSet::new();
        let mut dupes = Vec::new();
        for b in &self.bindings {
            if !seen.insert((b.shortcut, b.scope)) {
                dupes.push(b.shortcut);
            }
        }
        dupes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sc(text: &str) -> Shortcut {
        Shortcut::parse(text).unwrap()
    }

    #[test]
    fn parse_and_display_roundtrip() {
        for text in [
            "Ctrl+T",
            "Ctrl+Shift+T",
            "Alt+Left",
            "F5",
            "Shift+F6",
            "Ctrl+1",
            "Ctrl+Plus",
            "Ctrl+Minus",
            "Ctrl+PageDown",
            "Escape",
            "Alt+Enter",
        ] {
            assert_eq!(sc(text).to_string(), text, "{text}");
        }
    }

    #[test]
    fn parse_is_case_insensitive_with_aliases() {
        assert_eq!(sc("control+shift+t"), sc("Ctrl+Shift+T"));
        assert_eq!(sc("OPTION+d"), sc("Alt+D"));
        assert_eq!(sc("esc"), sc("Escape"));
        assert_eq!(sc("Ctrl+PgUp"), sc("Ctrl+PageUp"));
        assert_eq!(sc("Ctrl++"), sc("Ctrl+Plus"));
        assert_eq!(sc("Ctrl+="), sc("Ctrl+Plus"));
        // Shift is swallowed for zoom keys so Ctrl+= and Ctrl+Shift+=
        // (physical Ctrl++) are the same binding.
        assert_eq!(sc("Ctrl+Shift+Plus"), sc("Ctrl+Plus"));
    }

    #[test]
    fn parse_rejects_garbage() {
        assert_eq!(Shortcut::parse(""), Err(ParseError::Empty));
        assert_eq!(Shortcut::parse("Ctrl+Shift"), Err(ParseError::MissingKey));
        assert_eq!(
            Shortcut::parse("Ctrl+Ctrl+T"),
            Err(ParseError::DuplicateModifier("ctrl".into()))
        );
        assert_eq!(
            Shortcut::parse("Ctrl+Banana"),
            Err(ParseError::UnknownKey("banana".into()))
        );
        assert_eq!(Shortcut::parse("T+W"), Err(ParseError::MultipleKeys));
    }

    #[test]
    fn gdk_names_normalize_to_registry_keys() {
        let ctrl = Modifiers::CTRL;
        let ctrl_shift = Modifiers::CTRL_SHIFT;
        // Shifted letter arrives uppercase from GDK.
        assert_eq!(
            Shortcut::from_gdk_name("T", ctrl_shift),
            Some(sc("Ctrl+Shift+T"))
        );
        assert_eq!(Shortcut::from_gdk_name("t", ctrl), Some(sc("Ctrl+T")));
        // Shift+Tab is ISO_Left_Tab, not Tab.
        assert_eq!(
            Shortcut::from_gdk_name("ISO_Left_Tab", ctrl_shift),
            Some(sc("Ctrl+Shift+Tab"))
        );
        assert_eq!(
            Shortcut::from_gdk_name("Left", Modifiers::ALT),
            Some(sc("Alt+Left"))
        );
        assert_eq!(
            Shortcut::from_gdk_name("F5", Modifiers::NONE),
            Some(sc("F5"))
        );
        // Ctrl+= (equal, no shift) and Ctrl++ (plus, shift) both zoom in.
        assert_eq!(
            Shortcut::from_gdk_name("equal", ctrl),
            Some(sc("Ctrl+Plus"))
        );
        assert_eq!(
            Shortcut::from_gdk_name("plus", ctrl_shift),
            Some(sc("Ctrl+Plus"))
        );
        // Keypad digit means the same as the number row.
        assert_eq!(Shortcut::from_gdk_name("KP_1", ctrl), Some(sc("Ctrl+1")));
        // Bare modifiers / unknown keys fall through.
        assert_eq!(Shortcut::from_gdk_name("Control_L", ctrl), None);
        assert_eq!(
            Shortcut::from_gdk_name("XF86AudioPlay", Modifiers::NONE),
            None
        );
    }

    #[test]
    fn defaults_have_no_conflicts_and_cover_current_ui() {
        let r = ShortcutRegistry::chrome_defaults();
        assert!(r.conflicts().is_empty(), "{:?}", r.conflicts());
        // The seven shortcuts the UI already hardcodes today.
        for (text, action) in [
            ("Ctrl+T", ShortcutAction::NewTab),
            ("Ctrl+W", ShortcutAction::CloseTab),
            ("Ctrl+L", ShortcutAction::FocusAddress),
            ("Ctrl+R", ShortcutAction::Reload),
            ("F5", ShortcutAction::Reload),
            ("Alt+Left", ShortcutAction::Back),
            ("Alt+Right", ShortcutAction::Forward),
        ] {
            assert_eq!(
                r.lookup(FocusContext::Page, sc(text)),
                Some(action),
                "{text}"
            );
        }
    }

    #[test]
    fn context_decides_interception() {
        let r = ShortcutRegistry::chrome_defaults();
        // Escape: restore address in the omnibox, stop loading on the page.
        assert_eq!(
            r.lookup(FocusContext::AddressBar, sc("Escape")),
            Some(ShortcutAction::AddressRestore)
        );
        assert_eq!(
            r.lookup(FocusContext::Page, sc("Escape")),
            Some(ShortcutAction::StopLoading)
        );
        // Alt+Enter only means something in the address bar.
        assert_eq!(
            r.lookup(FocusContext::AddressBar, sc("Alt+Enter")),
            Some(ShortcutAction::AddressOpenNewTab)
        );
        assert_eq!(r.lookup(FocusContext::Page, sc("Alt+Enter")), None);
        // Modal dialog: nothing fires behind it.
        assert_eq!(r.lookup(FocusContext::Modal, sc("Ctrl+T")), None);
        // Editing chords and plain typing are never intercepted.
        for text in [
            "Ctrl+A",
            "Ctrl+C",
            "Ctrl+V",
            "Ctrl+X",
            "Ctrl+Z",
            "Ctrl+Left",
        ] {
            assert_eq!(r.lookup(FocusContext::AddressBar, sc(text)), None, "{text}");
            assert_eq!(r.lookup(FocusContext::Page, sc(text)), None, "{text}");
            assert!(sc(text).is_text_editing(), "{text}");
        }
        assert!(!sc("Ctrl+T").is_text_editing());
    }

    #[test]
    fn p0_chords_bound_in_every_focus_context() {
        // UX audit P0: these were promised by tooltips/menu but only
        // worked for some focus/engine combinations because Ctrl+J and
        // the Ctrl+Alt layout chords lived solely in the window bubble
        // handler (unreachable from a Servo/CEF page) while Ctrl+D /
        // Esc / Alt+Home lived solely here (unreachable from chrome).
        // The registry is now the single source the capture-phase
        // dispatch consults for every focus, so every chord must
        // resolve in Page, Chrome and AddressBar alike.
        let r = ShortcutRegistry::chrome_defaults();
        for (text, action) in [
            ("Ctrl+J", ShortcutAction::ShowDownloads),
            ("F11", ShortcutAction::Fullscreen),
            ("Ctrl+Alt+S", ShortcutAction::ToggleSplit),
            ("Ctrl+Alt+V", ShortcutAction::ToggleVerticalTabs),
            ("Ctrl+Alt+Left", ShortcutAction::FocusSplitPrimary),
            ("Ctrl+Alt+Right", ShortcutAction::FocusSplitSecondary),
            ("Ctrl+D", ShortcutAction::ToggleBookmark),
            ("Alt+Home", ShortcutAction::Home),
            ("Ctrl+Comma", ShortcutAction::ShowSettings),
            ("Ctrl+T", ShortcutAction::NewTab),
            ("Ctrl+L", ShortcutAction::FocusAddress),
            ("Ctrl+W", ShortcutAction::CloseTab),
        ] {
            for context in [
                FocusContext::Page,
                FocusContext::Chrome,
                FocusContext::AddressBar,
            ] {
                assert_eq!(
                    r.lookup(context, sc(text)),
                    Some(action),
                    "{text} {context:?}"
                );
            }
            // …but never behind a modal dialog.
            assert_eq!(r.lookup(FocusContext::Modal, sc(text)), None, "{text}");
        }
        // Escape keeps its per-context meaning; the capture dispatch
        // leaves the address-bar one to the omnibox handler.
        assert_eq!(
            r.lookup(FocusContext::Chrome, sc("Escape")),
            Some(ShortcutAction::StopLoading)
        );
        assert_eq!(
            r.lookup(FocusContext::AddressBar, sc("Escape")),
            Some(ShortcutAction::AddressRestore)
        );
        // Ctrl+Alt+V is not the paste chord, and plain Ctrl+V stays
        // unbound so text fields/pages keep it.
        assert!(!sc("Ctrl+Alt+V").is_text_editing());
        assert_eq!(r.lookup(FocusContext::Page, sc("Ctrl+V")), None);
        // Shift variants are different chords, not aliases: the window
        // fallback handler used to ignore Shift and turn Ctrl+Shift+W
        // into CloseTab.
        assert_eq!(
            r.lookup(FocusContext::Chrome, sc("Ctrl+Shift+W")),
            Some(ShortcutAction::CloseWindow)
        );
        assert_eq!(r.lookup(FocusContext::Chrome, sc("Ctrl+Shift+J")), None);
        assert_eq!(r.lookup(FocusContext::Chrome, sc("Ctrl+Shift+D")), None);
    }

    #[test]
    fn tab_selection_and_cycling() {
        let r = ShortcutRegistry::chrome_defaults();
        assert_eq!(
            r.lookup(FocusContext::Chrome, sc("Ctrl+3")),
            Some(ShortcutAction::SelectTab(3))
        );
        assert_eq!(
            r.lookup(FocusContext::Chrome, sc("Ctrl+9")),
            Some(ShortcutAction::SelectTab(9))
        );
        assert_eq!(
            r.lookup(FocusContext::Chrome, sc("Ctrl+Tab")),
            Some(ShortcutAction::NextTab)
        );
        assert_eq!(
            r.lookup(FocusContext::Chrome, sc("Ctrl+Shift+Tab")),
            Some(ShortcutAction::PrevTab)
        );
    }

    #[test]
    fn remap_replaces_and_reports_conflicts() {
        let mut r = ShortcutRegistry::chrome_defaults();
        // Stealing Ctrl+T for history displaces NewTab.
        let displaced = r.bind(
            sc("Ctrl+T"),
            ShortcutAction::ShowHistory,
            ShortcutScope::Global,
        );
        assert_eq!(displaced, Some(ShortcutAction::NewTab));
        assert_eq!(
            r.lookup(FocusContext::Page, sc("Ctrl+T")),
            Some(ShortcutAction::ShowHistory)
        );
        assert!(r.conflicts().is_empty());
    }

    #[test]
    fn overrides_apply_and_bad_rows_are_skipped() {
        let mut r = ShortcutRegistry::chrome_defaults();
        let errors = r.apply_overrides([
            ("new_tab", "Ctrl+Shift+N"), // remap (also evicts NewWindow's? no: that was Ctrl+N)
            ("reload", ""),              // unbind both Ctrl+R and F5
            ("bogus_action", "Ctrl+Q"),
            ("close_tab", "Ctrl+Banana"),
        ]);
        assert_eq!(errors.len(), 2, "{errors:?}");
        assert_eq!(
            r.lookup(FocusContext::Page, sc("Ctrl+Shift+N")),
            Some(ShortcutAction::NewTab)
        );
        assert_eq!(r.lookup(FocusContext::Page, sc("Ctrl+T")), None);
        assert_eq!(r.lookup(FocusContext::Page, sc("Ctrl+R")), None);
        assert_eq!(r.lookup(FocusContext::Page, sc("F5")), None);
        // The failed close_tab override left the default intact.
        assert_eq!(
            r.lookup(FocusContext::Page, sc("Ctrl+W")),
            Some(ShortcutAction::CloseTab)
        );
    }

    #[test]
    fn action_ids_roundtrip() {
        let r = ShortcutRegistry::chrome_defaults();
        let mut seen = HashSet::new();
        for b in r.bindings() {
            if seen.insert(b.action) {
                assert_eq!(ShortcutAction::from_id(&b.action.id()), Some(b.action));
                assert!(!b.action.label_vi().is_empty());
            }
        }
        assert_eq!(ShortcutAction::SelectTab(9).id(), "select_tab_9");
        assert_eq!(ShortcutAction::from_id("select_tab_0"), None);
    }

    #[test]
    fn shortcuts_for_tooltips() {
        let r = ShortcutRegistry::chrome_defaults();
        let reload = r.shortcuts_for(ShortcutAction::Reload);
        assert!(reload.contains(&sc("Ctrl+R")));
        assert!(reload.contains(&sc("F5")));
    }
}
