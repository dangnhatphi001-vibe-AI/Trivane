//! Command-palette core: pure ranking logic with no UI or engine deps.
//!
//! The palette merges five result kinds — open tabs (switch-to-tab),
//! bookmarks, history, built-in commands, and a URL/search fallback — into
//! one deterministically ranked list. The UI only has to:
//!
//! 1. snapshot its tabs/history/bookmarks into the `Palette*` input DTOs
//!    (engine + RAM live in the UI layer, not in [`crate::tab::TabState`],
//!    so they arrive here as plain fields — RAM is `Option` because a
//!    sleeping or internal tab may have no measurable renderer);
//! 2. call [`rank_palette`] on every keystroke;
//! 3. render [`PaletteItem`]s (title/subtitle/badge/RAM are precomputed)
//!    and dispatch the chosen item's [`PaletteAction`] — primary on Enter,
//!    [`PaletteItem::secondary_actions`] for per-tab close/pin/engine/split.
//!
//! Matching is diacritic-insensitive for Vietnamese: the query `dong tab`
//! matches `Đóng tab`, and `tim kiem` matches `tìm kiếm` (see
//! [`fold_for_search`]). Query prefixes narrow the scope: `>` commands
//! only, `@` open tabs only. An empty query is a tab switcher (most
//! recently used first, active tab demoted so Enter jumps to the previous
//! tab, Alt-Tab style).

use serde::{Deserialize, Serialize};

use crate::engine::EngineKind;
use crate::storage::{Bookmark, HistoryEntry};
use crate::tab::{TabId, TabState, TabStatus};
use crate::url::{
    classify_user_input, host_of, is_internal_url, OmniboxKind, DEFAULT_SEARCH_TEMPLATE,
};

/// Default number of rows the palette shows.
pub const DEFAULT_PALETTE_LIMIT: usize = 12;
/// Hard ceiling so a bad setting cannot make ranking render thousands of rows.
pub const MAX_PALETTE_LIMIT: usize = 50;

// ---------------------------------------------------------------------------
// Inputs (DTOs the UI fills in)
// ---------------------------------------------------------------------------

/// One open tab as the palette sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaletteTab {
    pub id: TabId,
    pub title: String,
    pub url: String,
    /// Engine currently rendering the tab; `None` for internal pages
    /// (`shadow://…`) or when the UI does not know yet.
    pub engine: Option<EngineKind>,
    pub status: TabStatus,
    pub pinned: bool,
    pub audible: bool,
    pub last_active_at: i64,
    /// Renderer memory if measured; `None` = unknown/asleep/internal.
    pub ram_bytes: Option<u64>,
}

impl PaletteTab {
    /// Build from core tab state plus the two facts only the UI knows:
    /// which engine renders it and how much RAM that renderer uses.
    pub fn from_tab_state(
        tab: &TabState,
        engine: Option<EngineKind>,
        ram_bytes: Option<u64>,
    ) -> Self {
        Self {
            id: tab.id,
            title: tab.title.clone(),
            url: tab.url.clone(),
            engine,
            status: tab.status,
            pinned: tab.pinned,
            audible: tab.audible,
            last_active_at: tab.last_active_at,
            ram_bytes,
        }
    }

    pub fn is_asleep(&self) -> bool {
        self.status == TabStatus::Asleep
    }

    /// Badge to render for this tab (asleep wins over engine: the renderer
    /// is gone, so the engine name would be a lie).
    pub fn badge(&self) -> EngineBadge {
        EngineBadge::for_tab(self)
    }
}

/// One history row as the palette sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaletteHistory {
    pub url: String,
    pub title: String,
    pub visited_at: i64,
    pub visit_count: i64,
}

impl From<&HistoryEntry> for PaletteHistory {
    fn from(e: &HistoryEntry) -> Self {
        Self {
            url: e.url.clone(),
            title: e.title.clone(),
            visited_at: e.visited_at,
            visit_count: e.visit_count,
        }
    }
}

/// One bookmark as the palette sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaletteBookmark {
    pub url: String,
    pub title: String,
    pub folder: String,
    pub added_at: i64,
}

impl From<&Bookmark> for PaletteBookmark {
    fn from(b: &Bookmark) -> Self {
        Self {
            url: b.url.clone(),
            title: b.title.clone(),
            folder: b.folder.clone(),
            added_at: b.added_at,
        }
    }
}

/// Knobs for one ranking pass.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaletteOptions {
    /// Max rows returned (clamped to `1..=MAX_PALETTE_LIMIT`; `0` means
    /// the default, so a zeroed setting never blanks the palette).
    pub limit: usize,
    /// Search template with `%s`/`{query}` for the search fallback row.
    pub search_template: String,
}

impl Default for PaletteOptions {
    fn default() -> Self {
        Self {
            limit: DEFAULT_PALETTE_LIMIT,
            search_template: DEFAULT_SEARCH_TEMPLATE.to_string(),
        }
    }
}

impl PaletteOptions {
    fn effective_limit(&self) -> usize {
        if self.limit == 0 {
            DEFAULT_PALETTE_LIMIT
        } else {
            self.limit.min(MAX_PALETTE_LIMIT)
        }
    }
}

/// Everything one ranking pass needs. Borrowed slices: ranking allocates
/// only the result rows, so it is cheap enough per keystroke.
#[derive(Clone, Debug)]
pub struct PaletteInput<'a> {
    pub query: &'a str,
    pub tabs: &'a [PaletteTab],
    pub history: &'a [PaletteHistory],
    pub bookmarks: &'a [PaletteBookmark],
    /// Tab the palette was opened from; target of close/pin/engine/split
    /// commands. Falls back to the tab with `TabStatus::Active`.
    pub active_tab: Option<TabId>,
    /// Unix seconds, for recency bonuses (injected for testability).
    pub now: i64,
    pub options: PaletteOptions,
}

impl<'a> PaletteInput<'a> {
    pub fn new(query: &'a str, tabs: &'a [PaletteTab], now: i64) -> Self {
        Self {
            query,
            tabs,
            history: &[],
            bookmarks: &[],
            active_tab: None,
            now,
            options: PaletteOptions::default(),
        }
    }
}

// ---------------------------------------------------------------------------
// Outputs
// ---------------------------------------------------------------------------

/// Which engine a tab runs on, as a renderable badge. `Asleep` and
/// `Internal` are badges of their own because "no renderer" is exactly
/// what the user needs to see before switching.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EngineBadge {
    Servo,
    WebKit,
    Cef,
    Internal,
    Asleep,
}

impl EngineBadge {
    pub fn for_tab(tab: &PaletteTab) -> Self {
        if tab.is_asleep() {
            return EngineBadge::Asleep;
        }
        if is_internal_url(&tab.url) {
            return EngineBadge::Internal;
        }
        match tab.engine {
            Some(EngineKind::Servo) => EngineBadge::Servo,
            Some(EngineKind::WebKit) => EngineBadge::WebKit,
            Some(EngineKind::Chromium) => EngineBadge::Cef,
            // Web page whose engine the UI has not reported yet: it is
            // certainly not internal, and Chromium is the compatibility
            // fallback the router would land on — but claiming CEF would
            // be guessing. Internal is wrong too; Asleep is wrongest.
            // WebKit is the router's standard first pick, so it is the
            // least-wrong placeholder until the UI reports the engine.
            None => EngineBadge::WebKit,
        }
    }

    pub fn for_engine(engine: EngineKind) -> Self {
        match engine {
            EngineKind::Servo => EngineBadge::Servo,
            EngineKind::WebKit => EngineBadge::WebKit,
            EngineKind::Chromium => EngineBadge::Cef,
        }
    }

    /// Stable id for CSS classes / icons.
    pub fn as_str(self) -> &'static str {
        match self {
            EngineBadge::Servo => "servo",
            EngineBadge::WebKit => "webkit",
            EngineBadge::Cef => "cef",
            EngineBadge::Internal => "internal",
            EngineBadge::Asleep => "asleep",
        }
    }

    /// Short label shown in the row.
    pub fn label(self) -> &'static str {
        match self {
            EngineBadge::Servo => "Servo",
            EngineBadge::WebKit => "WebKit",
            EngineBadge::Cef => "CEF",
            EngineBadge::Internal => "Nội bộ",
            EngineBadge::Asleep => "Đang ngủ",
        }
    }
}

/// How a split arranges the two panes. Named by geometry, not by
/// "horizontal/vertical", which every toolkit defines the opposite way.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SplitLayout {
    /// Two panes next to each other (left | right).
    SideBySide,
    /// Two panes stacked (top / bottom).
    Stacked,
}

impl SplitLayout {
    pub fn label(self) -> &'static str {
        match self {
            SplitLayout::SideBySide => "cạnh nhau",
            SplitLayout::Stacked => "trên dưới",
        }
    }
}

/// What choosing a palette row does. The UI matches on this and performs
/// the effect; the core never touches windows or engines itself.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "action")]
pub enum PaletteAction {
    /// Switch to an already-open tab (waking it if asleep).
    SwitchToTab {
        tab_id: TabId,
    },
    /// Open a URL in a new tab (history/bookmark/typed URL).
    OpenUrl {
        url: String,
    },
    /// Run a web search for the typed query.
    SearchWeb {
        query: String,
        url: String,
    },
    /// Open a fresh tab (internal home page).
    NewTab,
    CloseTab {
        tab_id: TabId,
    },
    /// Pin if unpinned, unpin if pinned.
    TogglePin {
        tab_id: TabId,
    },
    /// Re-render the tab on another engine.
    SwitchEngine {
        tab_id: TabId,
        engine: EngineKind,
    },
    /// Split the tab's pane, opening the same tab in the new pane.
    SplitTab {
        tab_id: TabId,
        layout: SplitLayout,
    },
}

/// Result-kind tag for icons/grouping in the UI.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PaletteItemKind {
    Tab,
    Bookmark,
    History,
    Command,
    Url,
    Search,
}

impl PaletteItemKind {
    /// Lower wins ties and dedupe: an open tab beats reopening its URL.
    fn priority(self) -> u8 {
        match self {
            PaletteItemKind::Tab => 0,
            PaletteItemKind::Bookmark => 1,
            PaletteItemKind::History => 2,
            PaletteItemKind::Command => 3,
            PaletteItemKind::Url => 4,
            PaletteItemKind::Search => 5,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            PaletteItemKind::Tab => "tab",
            PaletteItemKind::Bookmark => "bookmark",
            PaletteItemKind::History => "history",
            PaletteItemKind::Command => "command",
            PaletteItemKind::Url => "url",
            PaletteItemKind::Search => "search",
        }
    }
}

/// One ranked palette row, ready to render.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaletteItem {
    pub kind: PaletteItemKind,
    pub title: String,
    /// URL for tab/history/bookmark rows, hint text for commands.
    pub subtitle: String,
    pub url: Option<String>,
    pub tab_id: Option<TabId>,
    /// Engine badge (tab rows, and engine-switch commands).
    pub badge: Option<EngineBadge>,
    /// Renderer RAM for tab rows when known.
    pub ram_bytes: Option<u64>,
    pub pinned: bool,
    pub is_active: bool,
    pub is_asleep: bool,
    /// Ranking score (higher = better); exposed for debugging/telemetry.
    pub score: i64,
    /// Enter / click.
    pub action: PaletteAction,
    /// Per-row extras (tab rows: close, pin, switch engine, split) for
    /// keyboard shortcuts or a context menu on the highlighted row.
    pub secondary_actions: Vec<PaletteAction>,
}

impl PaletteItem {
    /// Preformatted RAM label (`"128 MB"`), `None` when unknown so the UI
    /// can hide the chip instead of showing a fake `0 MB`.
    pub fn ram_label(&self) -> Option<String> {
        format_ram(self.ram_bytes)
    }
}

/// Human RAM label: `512 KB`, `128 MB`, `1.2 GB`. `None` stays `None`.
pub fn format_ram(ram_bytes: Option<u64>) -> Option<String> {
    let bytes = ram_bytes?;
    const KB: u64 = 1024;
    const MB: u64 = 1024 * KB;
    const GB: u64 = 1024 * MB;
    Some(if bytes >= GB {
        format!("{:.1} GB", bytes as f64 / GB as f64)
    } else if bytes >= MB {
        format!("{} MB", (bytes + MB / 2) / MB)
    } else if bytes >= KB {
        format!("{} KB", (bytes + KB / 2) / KB)
    } else {
        format!("{bytes} B")
    })
}

/// Sum of known tab RAM (unknown tabs contribute 0). For a palette footer
/// like "12 tab · ~840 MB".
pub fn total_ram_bytes(tabs: &[PaletteTab]) -> u64 {
    tabs.iter().filter_map(|t| t.ram_bytes).sum()
}

// ---------------------------------------------------------------------------
// Vietnamese-insensitive folding + fuzzy match
// ---------------------------------------------------------------------------

/// Lowercase and strip Vietnamese diacritics so `Đóng`, `dong` and `ĐÔNG`
/// all fold to `dong`. Handles precomposed characters and combining marks
/// (NFD input from some IMEs). Non-Vietnamese letters pass through
/// lowercased; this is intentionally a small table, not full Unicode
/// normalization — no new dependency for one palette.
pub fn fold_for_search(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        // Combining diacritical marks (NFD): drop.
        if ('\u{0300}'..='\u{036f}').contains(&c) {
            continue;
        }
        for lower in c.to_lowercase() {
            out.push(fold_char(lower));
        }
    }
    out
}

fn fold_char(c: char) -> char {
    match c {
        'à' | 'á' | 'ả' | 'ã' | 'ạ' | 'ă' | 'ằ' | 'ắ' | 'ẳ' | 'ẵ' | 'ặ' | 'â' | 'ầ' | 'ấ' | 'ẩ'
        | 'ẫ' | 'ậ' => 'a',
        'è' | 'é' | 'ẻ' | 'ẽ' | 'ẹ' | 'ê' | 'ề' | 'ế' | 'ể' | 'ễ' | 'ệ' => 'e',
        'ì' | 'í' | 'ỉ' | 'ĩ' | 'ị' => 'i',
        'ò' | 'ó' | 'ỏ' | 'õ' | 'ọ' | 'ô' | 'ồ' | 'ố' | 'ổ' | 'ỗ' | 'ộ' | 'ơ' | 'ờ' | 'ớ' | 'ở'
        | 'ỡ' | 'ợ' => 'o',
        'ù' | 'ú' | 'ủ' | 'ũ' | 'ụ' | 'ư' | 'ừ' | 'ứ' | 'ử' | 'ữ' | 'ự' => 'u',
        'ỳ' | 'ý' | 'ỷ' | 'ỹ' | 'ỵ' => 'y',
        'đ' => 'd',
        other => other,
    }
}

/// Subsequence ("fuzzy") match score of `needle` inside `haystack`
/// (both already folded), or `None` if not a subsequence. Rewards
/// consecutive runs and word-boundary hits; penalizes gaps. Always scores
/// below a plain substring hit so exact text wins.
fn fuzzy_score(needle: &str, haystack: &str) -> Option<i64> {
    if needle.is_empty() {
        return Some(0);
    }
    let mut score: i64 = 0;
    let mut prev_matched = false;
    let mut prev_char = ' ';
    let mut chars = haystack.chars();
    let mut pos = 0usize;
    let mut first_pos: Option<usize> = None;
    let mut last_pos = 0usize;
    for want in needle.chars() {
        let mut found = false;
        for c in chars.by_ref() {
            pos += 1;
            if c == want {
                if first_pos.is_none() {
                    first_pos = Some(pos);
                }
                last_pos = pos;
                found = true;
                score += 10;
                if prev_matched {
                    score += 15; // consecutive run
                }
                if !prev_char.is_alphanumeric() {
                    score += 20; // word boundary / acronym hit
                }
                prev_matched = true;
                prev_char = c;
                break;
            }
            score -= 1; // gap
            prev_matched = false;
            prev_char = c;
        }
        if !found {
            return None;
        }
    }
    // Reject subsequence hits stretched across a whole title ("dong"
    // scattered through "doi nhan sang…"): a real abbreviation stays
    // within roughly three characters per typed character.
    let span = last_pos + 1 - first_pos.unwrap_or(last_pos);
    if span > needle.chars().count() * 3 {
        return None;
    }
    Some(score)
}

// ---------------------------------------------------------------------------
// Ranking
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    All,
    CommandsOnly,
    TabsOnly,
}

fn parse_scope(query: &str) -> (Scope, &str) {
    let trimmed = query.trim();
    if let Some(rest) = trimmed.strip_prefix('>') {
        (Scope::CommandsOnly, rest.trim())
    } else if let Some(rest) = trimmed.strip_prefix('@') {
        (Scope::TabsOnly, rest.trim())
    } else {
        (Scope::All, trimmed)
    }
}

/// Recency bonus buckets; future timestamps (clock skew) count as fresh.
fn recency_bonus(now: i64, ts: i64) -> i64 {
    let age = now.saturating_sub(ts).max(0);
    if age < 3_600 {
        60
    } else if age < 86_400 {
        40
    } else if age < 7 * 86_400 {
        20
    } else if age < 30 * 86_400 {
        10
    } else {
        0
    }
}

/// Score one query token against folded fields; `None` = token absent.
/// Title beats host beats URL beats keywords beats fuzzy.
fn token_score(token: &str, title: &str, host: &str, url: &str, keywords: &str) -> Option<i64> {
    if title == token {
        return Some(1_000);
    }
    if title.starts_with(token) {
        return Some(800);
    }
    if title
        .split(|c: char| !c.is_alphanumeric())
        .any(|w| w.starts_with(token))
    {
        return Some(650);
    }
    if let Some(pos) = title.find(token) {
        return Some(500 - (pos.min(50) as i64));
    }
    if !host.is_empty() && host.contains(token) {
        return Some(430);
    }
    if let Some(pos) = url.find(token) {
        return Some(350 - (pos.min(50) as i64));
    }
    if !keywords.is_empty() && keywords.contains(token) {
        return Some(300);
    }
    // Fuzzy only for tokens long enough that subsequence hits mean
    // something; a 1–2 char subsequence matches almost everything.
    if token.chars().count() >= 3 {
        if let Some(s) = fuzzy_score(token, title) {
            return Some(150 + s.min(100));
        }
        if let Some(s) = fuzzy_score(token, url) {
            return Some(80 + s.min(60));
        }
    }
    None
}

/// Score a candidate against the whole query: every token must match
/// somewhere (AND semantics), plus a phrase bonus when the full query
/// appears verbatim in the title.
fn match_score(query_folded: &str, title: &str, url: &str, keywords: &str) -> Option<i64> {
    let host = host_of(url).unwrap_or_default();
    let host_folded = fold_for_search(&host);
    let mut total = 0i64;
    for token in query_folded.split_whitespace() {
        total += token_score(token, title, &host_folded, url, keywords)?;
    }
    if query_folded.contains(' ') && title.contains(query_folded) {
        total += 300;
    }
    Some(total)
}

/// URL identity for dedupe: scheme+host lowercased, trailing slash and
/// default ports ignored, path/query kept case-sensitive.
fn normalize_url_key(url: &str) -> String {
    let trimmed = url.trim();
    let (scheme, rest) = match trimmed.split_once("://") {
        Some((s, r)) => (s.to_ascii_lowercase(), r),
        None => return trimmed.trim_end_matches('/').to_string(),
    };
    let (authority, path) = match rest.find(['/', '?', '#']) {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    let authority = authority.to_ascii_lowercase();
    let authority = authority
        .strip_suffix(":80")
        .filter(|_| scheme == "http")
        .or_else(|| authority.strip_suffix(":443").filter(|_| scheme == "https"))
        .unwrap_or(&authority)
        .to_string();
    format!("{scheme}://{authority}{}", path.trim_end_matches('/'))
}

fn display_title(title: &str, url: &str) -> String {
    let t = title.trim();
    if t.is_empty() {
        host_of(url).unwrap_or_else(|| url.to_string())
    } else {
        t.to_string()
    }
}

/// Secondary actions for a tab row: everything the user might do to that
/// tab without switching to it first.
fn tab_secondary_actions(tab: &PaletteTab) -> Vec<PaletteAction> {
    let mut actions = vec![
        PaletteAction::CloseTab { tab_id: tab.id },
        PaletteAction::TogglePin { tab_id: tab.id },
    ];
    if !is_internal_url(&tab.url) {
        for engine in EngineKind::ALL {
            if tab.engine != Some(engine) {
                actions.push(PaletteAction::SwitchEngine {
                    tab_id: tab.id,
                    engine,
                });
            }
        }
    }
    actions.push(PaletteAction::SplitTab {
        tab_id: tab.id,
        layout: SplitLayout::SideBySide,
    });
    actions.push(PaletteAction::SplitTab {
        tab_id: tab.id,
        layout: SplitLayout::Stacked,
    });
    actions
}

struct CommandSpec {
    title: String,
    subtitle: String,
    keywords: &'static str,
    badge: Option<EngineBadge>,
    action: PaletteAction,
}

/// Built-in command catalog for the current context. Tab commands target
/// the active tab and disappear when there is none; engine-switch
/// commands skip the engine already in use and internal pages.
fn built_in_commands(active: Option<&PaletteTab>) -> Vec<CommandSpec> {
    let mut cmds = vec![CommandSpec {
        title: "Mở tab mới".to_string(),
        subtitle: "Trang chủ Trivane".to_string(),
        keywords: "new tab mo tab moi trang chu home",
        badge: Some(EngineBadge::Internal),
        action: PaletteAction::NewTab,
    }];
    let Some(tab) = active else {
        return cmds;
    };
    let tab_name = display_title(&tab.title, &tab.url);
    cmds.push(CommandSpec {
        title: "Đóng tab hiện tại".to_string(),
        subtitle: tab_name.clone(),
        keywords: "close tab dong tab tat tab",
        badge: Some(tab.badge()),
        action: PaletteAction::CloseTab { tab_id: tab.id },
    });
    cmds.push(CommandSpec {
        title: if tab.pinned {
            "Bỏ ghim tab hiện tại".to_string()
        } else {
            "Ghim tab hiện tại".to_string()
        },
        subtitle: tab_name.clone(),
        keywords: "pin unpin ghim bo ghim tab",
        badge: Some(tab.badge()),
        action: PaletteAction::TogglePin { tab_id: tab.id },
    });
    if !is_internal_url(&tab.url) {
        for engine in EngineKind::ALL {
            if tab.engine == Some(engine) {
                continue;
            }
            cmds.push(CommandSpec {
                title: format!("Đổi nhân sang {}", EngineBadge::for_engine(engine).label()),
                subtitle: format!("{tab_name} · {}", engine.tagline()),
                keywords: match engine {
                    EngineKind::Servo => "switch engine doi nhan servo nhe",
                    EngineKind::WebKit => "switch engine doi nhan webkit webkitgtk",
                    EngineKind::Chromium => "switch engine doi nhan cef chromium chrome",
                },
                badge: Some(EngineBadge::for_engine(engine)),
                action: PaletteAction::SwitchEngine {
                    tab_id: tab.id,
                    engine,
                },
            });
        }
    }
    for layout in [SplitLayout::SideBySide, SplitLayout::Stacked] {
        cmds.push(CommandSpec {
            title: format!("Chia đôi màn hình ({})", layout.label()),
            subtitle: tab_name.clone(),
            keywords: "split chia doi man hinh hai pane",
            badge: Some(tab.badge()),
            action: PaletteAction::SplitTab {
                tab_id: tab.id,
                layout,
            },
        });
    }
    cmds
}

/// Rank palette rows for `input`. Deterministic: equal scores break ties
/// by kind priority, then folded title, then URL/tab id, so the list does
/// not reshuffle between keystrokes or input orderings.
pub fn rank_palette(input: &PaletteInput<'_>) -> Vec<PaletteItem> {
    let limit = input.options.effective_limit();
    let (scope, query) = parse_scope(input.query);
    let query_folded = fold_for_search(query);
    let active_id = input
        .active_tab
        .filter(|id| input.tabs.iter().any(|t| t.id == *id))
        .or_else(|| {
            input
                .tabs
                .iter()
                .find(|t| t.status == TabStatus::Active)
                .map(|t| t.id)
        });
    let active_tab = active_id.and_then(|id| input.tabs.iter().find(|t| t.id == id));

    let mut items: Vec<PaletteItem> = Vec::new();

    // --- Tabs -------------------------------------------------------------
    if scope != Scope::CommandsOnly {
        for tab in input.tabs {
            let title = display_title(&tab.title, &tab.url);
            let is_active = Some(tab.id) == active_id;
            let base = if query_folded.is_empty() {
                // Switcher mode: pure MRU. The active tab is demoted so
                // Enter lands on the previous tab, not back on itself.
                recency_bonus(input.now, tab.last_active_at)
                    + (tab.last_active_at % 86_400).clamp(0, 3_600) / 60
            } else {
                let Some(m) = match_score(
                    &query_folded,
                    &fold_for_search(&title),
                    &fold_for_search(&tab.url),
                    "",
                ) else {
                    continue;
                };
                400 + m + recency_bonus(input.now, tab.last_active_at) / 2
            };
            let score = base + if tab.pinned { 30 } else { 0 } + if tab.audible { 10 } else { 0 }
                - if tab.is_asleep() { 20 } else { 0 }
                - if is_active { 80 } else { 0 };
            items.push(PaletteItem {
                kind: PaletteItemKind::Tab,
                title,
                subtitle: tab.url.clone(),
                url: Some(tab.url.clone()),
                tab_id: Some(tab.id),
                badge: Some(tab.badge()),
                ram_bytes: tab.ram_bytes,
                pinned: tab.pinned,
                is_active,
                is_asleep: tab.is_asleep(),
                score,
                action: PaletteAction::SwitchToTab { tab_id: tab.id },
                secondary_actions: tab_secondary_actions(tab),
            });
        }
    }

    // --- Bookmarks + history (not in switcher/prefix modes) ---------------
    if scope == Scope::All && !query_folded.is_empty() {
        for bm in input.bookmarks {
            let title = display_title(&bm.title, &bm.url);
            let Some(m) = match_score(
                &query_folded,
                &fold_for_search(&title),
                &fold_for_search(&bm.url),
                &fold_for_search(&bm.folder),
            ) else {
                continue;
            };
            items.push(PaletteItem {
                kind: PaletteItemKind::Bookmark,
                title,
                subtitle: if bm.folder.trim().is_empty() {
                    bm.url.clone()
                } else {
                    format!("{} · {}", bm.folder.trim(), bm.url)
                },
                url: Some(bm.url.clone()),
                tab_id: None,
                badge: None,
                ram_bytes: None,
                pinned: false,
                is_active: false,
                is_asleep: false,
                score: 260 + m,
                action: PaletteAction::OpenUrl {
                    url: bm.url.clone(),
                },
                secondary_actions: Vec::new(),
            });
        }
        for h in input.history {
            let title = display_title(&h.title, &h.url);
            let Some(m) = match_score(
                &query_folded,
                &fold_for_search(&title),
                &fold_for_search(&h.url),
                "",
            ) else {
                continue;
            };
            let freq = h.visit_count.clamp(0, 25) * 2;
            items.push(PaletteItem {
                kind: PaletteItemKind::History,
                title,
                subtitle: h.url.clone(),
                url: Some(h.url.clone()),
                tab_id: None,
                badge: None,
                ram_bytes: None,
                pinned: false,
                is_active: false,
                is_asleep: false,
                score: 220 + m + freq + recency_bonus(input.now, h.visited_at),
                action: PaletteAction::OpenUrl { url: h.url.clone() },
                secondary_actions: Vec::new(),
            });
        }
    }

    // --- Commands ---------------------------------------------------------
    if scope != Scope::TabsOnly {
        for cmd in built_in_commands(active_tab) {
            let score = if query_folded.is_empty() {
                // Switcher mode: only "new tab" trails the tab list;
                // destructive commands need an explicit query/prefix.
                if cmd.action == PaletteAction::NewTab {
                    -1_000
                } else {
                    continue;
                }
            } else {
                let Some(m) = match_score(
                    &query_folded,
                    &fold_for_search(&cmd.title),
                    "",
                    cmd.keywords,
                ) else {
                    continue;
                };
                300 + m
            };
            items.push(PaletteItem {
                kind: PaletteItemKind::Command,
                title: cmd.title,
                subtitle: cmd.subtitle,
                url: None,
                tab_id: active_id,
                badge: cmd.badge,
                ram_bytes: None,
                pinned: false,
                is_active: false,
                is_asleep: false,
                score,
                action: cmd.action,
                secondary_actions: Vec::new(),
            });
        }
    }

    // --- Dedupe by URL: open tab > bookmark > history ---------------------
    items.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then(a.kind.priority().cmp(&b.kind.priority()))
            .then(fold_for_search(&a.title).cmp(&fold_for_search(&b.title)))
            .then(a.url.cmp(&b.url))
            .then(a.tab_id.cmp(&b.tab_id))
    });
    let mut seen_urls: Vec<String> = Vec::new();
    items.retain(|item| match &item.url {
        Some(url) if item.kind != PaletteItemKind::Command => {
            let key = normalize_url_key(url);
            if seen_urls.contains(&key) {
                false
            } else {
                seen_urls.push(key);
                true
            }
        }
        _ => true,
    });

    // --- URL / search fallback: always available, always last -------------
    let mut fallback = None;
    if scope == Scope::All && !query.is_empty() {
        let (kind, url) = classify_user_input(query, &input.options.search_template);
        let already_listed = items
            .iter()
            .any(|i| i.url.as_deref().map(normalize_url_key) == Some(normalize_url_key(&url)));
        if !already_listed {
            fallback = Some(match kind {
                OmniboxKind::Search => PaletteItem {
                    kind: PaletteItemKind::Search,
                    title: format!("Tìm kiếm: {query}"),
                    subtitle: url.clone(),
                    url: Some(url.clone()),
                    tab_id: None,
                    badge: None,
                    ram_bytes: None,
                    pinned: false,
                    is_active: false,
                    is_asleep: false,
                    score: i64::MIN / 2,
                    action: PaletteAction::SearchWeb {
                        query: query.to_string(),
                        url,
                    },
                    secondary_actions: Vec::new(),
                },
                OmniboxKind::Url | OmniboxKind::Internal => PaletteItem {
                    kind: PaletteItemKind::Url,
                    title: format!("Mở {query}"),
                    subtitle: url.clone(),
                    url: Some(url.clone()),
                    tab_id: None,
                    badge: if is_internal_url(&url) {
                        Some(EngineBadge::Internal)
                    } else {
                        None
                    },
                    ram_bytes: None,
                    pinned: false,
                    is_active: false,
                    is_asleep: false,
                    score: i64::MIN / 2,
                    action: PaletteAction::OpenUrl { url },
                    secondary_actions: Vec::new(),
                },
            });
        }
    }

    // Reserve the last slot for the fallback (when there is room for at
    // least one real result above it) so search is never crowded out.
    if let Some(fb) = fallback {
        if limit >= 2 {
            items.truncate(limit - 1);
        } else if !items.is_empty() {
            // limit == 1: a real match beats the fallback.
            return items.into_iter().take(1).collect();
        }
        items.push(fb);
    }
    items.truncate(limit);
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000;

    fn tab(
        id: TabId,
        title: &str,
        url: &str,
        engine: Option<EngineKind>,
        status: TabStatus,
    ) -> PaletteTab {
        PaletteTab {
            id,
            title: title.to_string(),
            url: url.to_string(),
            engine,
            status,
            pinned: false,
            audible: false,
            last_active_at: NOW - 60,
            ram_bytes: None,
        }
    }

    fn input<'a>(query: &'a str, tabs: &'a [PaletteTab]) -> PaletteInput<'a> {
        PaletteInput::new(query, tabs, NOW)
    }

    #[test]
    fn fold_strips_vietnamese_diacritics_and_case() {
        assert_eq!(fold_for_search("Đóng tab"), "dong tab");
        assert_eq!(fold_for_search("TÌM KIẾM"), "tim kiem");
        assert_eq!(fold_for_search("Đường đời ướt"), "duong doi uot");
        assert_eq!(fold_for_search("phở bò"), "pho bo");
        // NFD combining marks are dropped too.
        assert_eq!(fold_for_search("Đo\u{0301}ng"), "dong");
        assert_eq!(fold_for_search("YouTube"), "youtube");
    }

    #[test]
    fn unaccented_query_matches_vietnamese_tab_title() {
        let tabs = vec![
            tab(
                1,
                "Hướng dẫn đóng gói",
                "https://example.com/a",
                Some(EngineKind::WebKit),
                TabStatus::Background,
            ),
            tab(2, "Trang chủ", "shadow://home", None, TabStatus::Active),
        ];
        let items = rank_palette(&input("dong goi", &tabs));
        assert_eq!(items[0].kind, PaletteItemKind::Tab);
        assert_eq!(items[0].action, PaletteAction::SwitchToTab { tab_id: 1 });
    }

    #[test]
    fn open_tab_beats_history_and_bookmark_for_same_url() {
        let tabs = vec![tab(
            7,
            "Rust docs",
            "https://doc.rust-lang.org/",
            Some(EngineKind::Servo),
            TabStatus::Background,
        )];
        let history = vec![PaletteHistory {
            url: "https://doc.rust-lang.org".to_string(), // trailing slash differs
            title: "Rust docs".to_string(),
            visited_at: NOW,
            visit_count: 99,
        }];
        let bookmarks = vec![PaletteBookmark {
            url: "https://DOC.rust-lang.org:443/".to_string(),
            title: "Rust docs".to_string(),
            folder: "Dev".to_string(),
            added_at: NOW,
        }];
        let mut inp = input("rust", &tabs);
        inp.history = &history;
        inp.bookmarks = &bookmarks;
        let items = rank_palette(&inp);
        let rust_rows: Vec<_> = items.iter().filter(|i| i.title == "Rust docs").collect();
        assert_eq!(
            rust_rows.len(),
            1,
            "same URL must dedupe to one row: {items:?}"
        );
        assert_eq!(
            rust_rows[0].kind,
            PaletteItemKind::Tab,
            "switch-to-tab wins"
        );
    }

    #[test]
    fn ranking_tab_then_bookmark_then_history_then_search() {
        let tabs = vec![tab(
            1,
            "Bóng chuyền",
            "https://a.example/",
            Some(EngineKind::WebKit),
            TabStatus::Background,
        )];
        let bookmarks = vec![PaletteBookmark {
            url: "https://b.example/".into(),
            title: "Bóng chuyền hay".into(),
            folder: String::new(),
            added_at: NOW,
        }];
        let history = vec![PaletteHistory {
            url: "https://c.example/".into(),
            title: "Xem bóng chuyền".into(),
            visited_at: NOW - 90 * 86_400,
            visit_count: 1,
        }];
        let mut inp = input("bong chuyen", &tabs);
        inp.bookmarks = &bookmarks;
        inp.history = &history;
        let items = rank_palette(&inp);
        let kinds: Vec<_> = items.iter().map(|i| i.kind).collect();
        assert_eq!(
            kinds,
            vec![
                PaletteItemKind::Tab,
                PaletteItemKind::Bookmark,
                PaletteItemKind::History,
                PaletteItemKind::Search,
            ]
        );
        assert!(matches!(items[3].action, PaletteAction::SearchWeb { .. }));
    }

    #[test]
    fn url_like_query_gets_open_url_fallback_search_otherwise() {
        let tabs: Vec<PaletteTab> = vec![];
        let items = rank_palette(&input("example.com/docs", &tabs));
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].kind, PaletteItemKind::Url);
        assert_eq!(
            items[0].action,
            PaletteAction::OpenUrl {
                url: "https://example.com/docs".to_string()
            }
        );

        let items = rank_palette(&input("cach nau pho", &tabs));
        assert_eq!(items[0].kind, PaletteItemKind::Search);
        match &items[0].action {
            PaletteAction::SearchWeb { query, url } => {
                assert_eq!(query, "cach nau pho");
                assert!(
                    url.contains("cach%20nau%20pho") || url.contains("cach+nau+pho"),
                    "{url}"
                );
            }
            other => panic!("expected SearchWeb, got {other:?}"),
        }
    }

    #[test]
    fn badges_cover_servo_webkit_cef_internal_asleep() {
        let tabs = vec![
            tab(
                1,
                "A",
                "https://a.example/",
                Some(EngineKind::Servo),
                TabStatus::Background,
            ),
            tab(
                2,
                "B",
                "https://b.example/",
                Some(EngineKind::WebKit),
                TabStatus::Background,
            ),
            tab(
                3,
                "C",
                "https://youtube.com/",
                Some(EngineKind::Chromium),
                TabStatus::Background,
            ),
            tab(4, "Home", "shadow://home", None, TabStatus::Background),
            tab(
                5,
                "Ngủ",
                "https://e.example/",
                Some(EngineKind::Chromium),
                TabStatus::Asleep,
            ),
        ];
        let badges: Vec<_> = tabs.iter().map(|t| t.badge()).collect();
        assert_eq!(
            badges,
            vec![
                EngineBadge::Servo,
                EngineBadge::WebKit,
                EngineBadge::Cef,
                EngineBadge::Internal,
                EngineBadge::Asleep,
            ]
        );
        assert_eq!(EngineBadge::Cef.label(), "CEF");
        assert_eq!(EngineBadge::Asleep.as_str(), "asleep");
    }

    #[test]
    fn ram_is_optional_and_formatted() {
        assert_eq!(format_ram(None), None);
        assert_eq!(format_ram(Some(512 * 1024)).as_deref(), Some("512 KB"));
        assert_eq!(
            format_ram(Some(128 * 1024 * 1024)).as_deref(),
            Some("128 MB")
        );
        assert_eq!(format_ram(Some(1_288_490_188)).as_deref(), Some("1.2 GB"));

        let mut t = tab(
            1,
            "YT",
            "https://youtube.com/",
            Some(EngineKind::Chromium),
            TabStatus::Active,
        );
        t.ram_bytes = Some(300 * 1024 * 1024);
        let asleep = tab(
            2,
            "Old",
            "https://old.example/",
            Some(EngineKind::WebKit),
            TabStatus::Asleep,
        );
        assert_eq!(total_ram_bytes(&[t.clone(), asleep]), 300 * 1024 * 1024);
        let items = rank_palette(&input("yt", &[t]));
        assert_eq!(items[0].ram_label().as_deref(), Some("300 MB"));
    }

    #[test]
    fn empty_query_is_mru_switcher_with_active_demoted() {
        let mut active = tab(
            1,
            "Hiện tại",
            "https://a.example/",
            Some(EngineKind::WebKit),
            TabStatus::Active,
        );
        active.last_active_at = NOW;
        let mut prev = tab(
            2,
            "Trước đó",
            "https://b.example/",
            Some(EngineKind::WebKit),
            TabStatus::Background,
        );
        prev.last_active_at = NOW - 120;
        let mut older = tab(
            3,
            "Cũ hơn",
            "https://c.example/",
            Some(EngineKind::Servo),
            TabStatus::Asleep,
        );
        older.last_active_at = NOW - 3_600;
        let tabs = vec![active, prev, older];
        let items = rank_palette(&input("", &tabs));
        let ids: Vec<_> = items.iter().filter_map(|i| i.tab_id).collect();
        assert_eq!(
            ids.first(),
            Some(&2),
            "Enter should jump to previous tab: {items:?}"
        );
        assert_eq!(items.last().unwrap().action, PaletteAction::NewTab);
        assert!(items.iter().all(|i| i.kind != PaletteItemKind::History));
    }

    #[test]
    fn command_prefix_and_unaccented_command_search() {
        let tabs = vec![tab(
            9,
            "Video",
            "https://youtube.com/watch",
            Some(EngineKind::Chromium),
            TabStatus::Active,
        )];
        // ">" prefix: commands only, no search fallback.
        let items = rank_palette(&input("> dong", &tabs));
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].action, PaletteAction::CloseTab { tab_id: 9 });

        // Without prefix, unaccented Vietnamese still finds the command.
        let items = rank_palette(&input("ghim tab", &tabs));
        assert!(items
            .iter()
            .any(|i| i.action == PaletteAction::TogglePin { tab_id: 9 }));

        // Engine switch offers the other engines, not the current CEF.
        let items = rank_palette(&input("> doi nhan", &tabs));
        let engines: Vec<_> = items
            .iter()
            .filter_map(|i| match i.action {
                PaletteAction::SwitchEngine { engine, .. } => Some(engine),
                _ => None,
            })
            .collect();
        assert_eq!(engines.len(), 2);
        assert!(!engines.contains(&EngineKind::Chromium));
        assert!(items.iter().all(|i| i.kind == PaletteItemKind::Command));

        // Split commands exist in both layouts.
        let items = rank_palette(&input("> chia doi", &tabs));
        let layouts: Vec<_> = items
            .iter()
            .filter_map(|i| match i.action {
                PaletteAction::SplitTab { layout, .. } => Some(layout),
                _ => None,
            })
            .collect();
        assert!(layouts.contains(&SplitLayout::SideBySide));
        assert!(layouts.contains(&SplitLayout::Stacked));
    }

    #[test]
    fn at_prefix_limits_to_tabs() {
        let tabs = vec![tab(
            1,
            "Rust",
            "https://rust-lang.org/",
            Some(EngineKind::WebKit),
            TabStatus::Background,
        )];
        let history = vec![PaletteHistory {
            url: "https://rustup.rs/".into(),
            title: "Rustup".into(),
            visited_at: NOW,
            visit_count: 5,
        }];
        let mut inp = input("@rust", &tabs);
        inp.history = &history;
        let items = rank_palette(&inp);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].kind, PaletteItemKind::Tab);
    }

    #[test]
    fn tab_row_secondary_actions_cover_close_pin_engine_split() {
        let tabs = vec![tab(
            3,
            "Docs",
            "https://docs.rs/",
            Some(EngineKind::Servo),
            TabStatus::Background,
        )];
        let items = rank_palette(&input("docs", &tabs));
        let sec = &items[0].secondary_actions;
        assert!(sec.contains(&PaletteAction::CloseTab { tab_id: 3 }));
        assert!(sec.contains(&PaletteAction::TogglePin { tab_id: 3 }));
        assert!(sec.contains(&PaletteAction::SwitchEngine {
            tab_id: 3,
            engine: EngineKind::Chromium
        }));
        assert!(!sec.contains(&PaletteAction::SwitchEngine {
            tab_id: 3,
            engine: EngineKind::Servo
        }));
        assert!(sec
            .iter()
            .any(|a| matches!(a, PaletteAction::SplitTab { .. })));

        // Internal tabs get no engine-switch actions.
        let tabs = vec![tab(4, "Home", "shadow://home", None, TabStatus::Background)];
        let items = rank_palette(&input("home", &tabs));
        assert!(!items[0]
            .secondary_actions
            .iter()
            .any(|a| matches!(a, PaletteAction::SwitchEngine { .. })));
    }

    #[test]
    fn fuzzy_subsequence_matches_but_ranks_below_substring() {
        let tabs = vec![
            tab(
                1,
                "YouTube Music",
                "https://music.youtube.com/",
                Some(EngineKind::Chromium),
                TabStatus::Background,
            ),
            tab(
                2,
                "Ytmnd archive",
                "https://ytmnd.example/",
                Some(EngineKind::WebKit),
                TabStatus::Background,
            ),
        ];
        // "ytm" is a substring of tab 2's title, only a subsequence of tab 1's.
        let items = rank_palette(&input("ytm", &tabs));
        let tab_ids: Vec<_> = items.iter().filter_map(|i| i.tab_id).collect();
        assert_eq!(tab_ids, vec![2, 1], "{items:?}");
    }

    #[test]
    fn limit_is_respected_and_fallback_keeps_last_slot() {
        let tabs: Vec<PaletteTab> = (0..30)
            .map(|i| {
                tab(
                    i + 1,
                    &format!("Trang {i}"),
                    &format!("https://site{i}.example/"),
                    Some(EngineKind::WebKit),
                    TabStatus::Background,
                )
            })
            .collect();
        let mut inp = input("trang", &tabs);
        inp.options.limit = 5;
        let items = rank_palette(&inp);
        assert_eq!(items.len(), 5);
        assert_eq!(items.last().unwrap().kind, PaletteItemKind::Search);

        // limit = 0 falls back to the default instead of blanking.
        inp.options.limit = 0;
        assert_eq!(rank_palette(&inp).len(), DEFAULT_PALETTE_LIMIT);
        // Absurd limits clamp.
        inp.options.limit = 10_000;
        assert!(rank_palette(&inp).len() <= MAX_PALETTE_LIMIT);
    }

    #[test]
    fn history_frequency_and_recency_break_ties() {
        let history = vec![
            PaletteHistory {
                url: "https://rare.example/".into(),
                title: "Tin tức".into(),
                visited_at: NOW - 60 * 86_400,
                visit_count: 1,
            },
            PaletteHistory {
                url: "https://often.example/".into(),
                title: "Tin tức".into(),
                visited_at: NOW - 60,
                visit_count: 40,
            },
        ];
        let tabs: Vec<PaletteTab> = vec![];
        let mut inp = input("tin tuc", &tabs);
        inp.history = &history;
        let items = rank_palette(&inp);
        assert_eq!(items[0].url.as_deref(), Some("https://often.example/"));
    }

    #[test]
    fn ranking_is_deterministic_regardless_of_input_order() {
        let mk = |id: TabId, name: &str| {
            tab(
                id,
                name,
                &format!("https://{name}.example/"),
                Some(EngineKind::WebKit),
                TabStatus::Background,
            )
        };
        let forward = vec![mk(1, "alpha"), mk(2, "beta"), mk(3, "gamma")];
        let mut reversed = forward.clone();
        reversed.reverse();
        // Query matches all three via the shared ".example" URL substring.
        let a: Vec<_> = rank_palette(&input("example", &forward))
            .iter()
            .map(|i| i.tab_id)
            .collect();
        let b: Vec<_> = rank_palette(&input("example", &reversed))
            .iter()
            .map(|i| i.tab_id)
            .collect();
        assert_eq!(a, b);
    }

    #[test]
    fn no_active_tab_means_only_new_tab_command() {
        let tabs: Vec<PaletteTab> = vec![];
        let items = rank_palette(&input("> ", &tabs));
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].action, PaletteAction::NewTab);
    }

    #[test]
    fn pinned_and_asleep_adjust_tab_score() {
        let mut pinned = tab(
            1,
            "Docs pinned",
            "https://a.example/",
            Some(EngineKind::WebKit),
            TabStatus::Background,
        );
        pinned.pinned = true;
        let plain = tab(
            2,
            "Docs plain",
            "https://b.example/",
            Some(EngineKind::WebKit),
            TabStatus::Background,
        );
        let asleep = tab(
            3,
            "Docs asleep",
            "https://c.example/",
            Some(EngineKind::WebKit),
            TabStatus::Asleep,
        );
        let tabs = vec![asleep, plain, pinned];
        let items = rank_palette(&input("docs", &tabs));
        let ids: Vec<_> = items.iter().filter_map(|i| i.tab_id).collect();
        assert_eq!(ids, vec![1, 2, 3]);
        assert!(items[0].pinned);
        assert!(items[2].is_asleep);
        assert_eq!(items[2].badge, Some(EngineBadge::Asleep));
    }
}
