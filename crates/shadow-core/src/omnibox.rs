//! Omnibox (address-bar) suggestion core: pure ranking logic, no UI deps.
//!
//! This is the address-bar counterpart of [`crate::palette`]. The palette is
//! a command launcher (commands, engine switching, split, RAM); the omnibox
//! is narrower and Chrome-shaped:
//!
//! 1. the **default row** is always what Enter would do with the typed text
//!    verbatim — navigate when [`classify_user_input`] says it is a URL,
//!    search otherwise — pinned first so Enter never surprises;
//! 2. below it, ranked **open tabs** (switch, don't reopen), **bookmarks**
//!    and **history**, deduplicated by URL with tab > bookmark > history
//!    priority and per-kind quotas so history cannot flood the popup;
//! 3. an empty query is *zero-suggest*: recent/frequent pages only, no
//!    search row;
//! 4. [`inline_completion`] offers the grey suffix Chrome shows while typing
//!    a host prefix (`git` → `github.com`), from local data only.
//!
//! Deliberate non-goals: no remote search suggestions (the typed query never
//! leaves the machine before Enter), no fuzzy subsequence matching (the
//! palette has it; in an address bar it is noise), no favicon fetching (the
//! UI renders [`OmniboxIcon`] + [`SecurityState`], or a letter avatar).
//!
//! Matching reuses the palette's Vietnamese diacritic folding, so
//! `tim kiem` matches `Tìm kiếm` and `dong` matches `Đóng`.
//!
//! Wiring (coordinator, not done here to avoid edit conflicts): add
//! `pub mod omnibox;` to `lib.rs`. See `docs/OMNIBOX-DESIGN.md`.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::palette::{fold_for_search, PaletteBookmark, PaletteHistory, PaletteTab};
use crate::tab::{TabId, TabStatus};
use crate::url::{
    classify_user_input, host_of, is_internal_url, is_loopback_host, OmniboxKind,
    DEFAULT_SEARCH_TEMPLATE,
};

/// Default number of suggestion rows (Chrome shows about this many).
pub const DEFAULT_OMNIBOX_LIMIT: usize = 8;
/// Hard ceiling so a bad setting cannot render a screenful of rows.
pub const MAX_OMNIBOX_LIMIT: usize = 12;

/// Placeholder shown in the empty address entry (Chrome wording).
/// The home page keeps the entry empty so this is what the user sees
/// instead of `shadow://home`; focusing/clicking then starts typing
/// immediately instead of editing the internal URL.
pub const OMNIBOX_PLACEHOLDER: &str = "Tìm kiếm hoặc nhập địa chỉ";

/// True for the internal home page (the new-tab page).
pub fn is_home_url(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    lower == "shadow://home" || lower == "shadow://home/"
}

/// Text the address entry shows for `url` when unfocused / restored
/// after Esc. Home shows nothing (the placeholder takes over, like
/// Chrome's new-tab page); every other page shows its real URL so
/// click/Ctrl+L can select it all for replacement.
pub fn address_bar_text(url: &str) -> &str {
    if is_home_url(url) {
        ""
    } else {
        url
    }
}

// ---------------------------------------------------------------------------
// Inputs
// ---------------------------------------------------------------------------

/// Knobs for one ranking pass.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OmniboxOptions {
    /// Max rows returned, default row included (clamped to
    /// `1..=MAX_OMNIBOX_LIMIT`; `0` means the default, so a zeroed setting
    /// never blanks the omnibox).
    pub limit: usize,
    /// Search template with `%s`/`{query}` for the default search row.
    pub search_template: String,
    /// Display name of that search engine for the default row
    /// (`Tìm Google: …`). Keep in sync with `search_template`; the
    /// persisted choice is `ui.search_engine` (see
    /// `crate::url::SEARCH_ENGINE_SETTING_KEY`).
    pub search_engine_name: String,
    /// Empty query shows recent/frequent pages. Off = empty popup.
    pub zero_suggest: bool,
}

impl Default for OmniboxOptions {
    fn default() -> Self {
        Self {
            limit: DEFAULT_OMNIBOX_LIMIT,
            search_template: DEFAULT_SEARCH_TEMPLATE.to_string(),
            search_engine_name: crate::url::SearchEngine::default().label().to_string(),
            zero_suggest: true,
        }
    }
}

impl OmniboxOptions {
    fn effective_limit(&self) -> usize {
        if self.limit == 0 {
            DEFAULT_OMNIBOX_LIMIT
        } else {
            self.limit.min(MAX_OMNIBOX_LIMIT)
        }
    }
}

/// Everything one ranking pass needs. Reuses the palette DTOs so the UI
/// snapshots tabs/history/bookmarks once and feeds both surfaces.
#[derive(Clone, Debug)]
pub struct OmniboxInput<'a> {
    pub query: &'a str,
    pub tabs: &'a [PaletteTab],
    pub history: &'a [PaletteHistory],
    pub bookmarks: &'a [PaletteBookmark],
    /// Tab whose address bar this is. It is never suggested back as a
    /// switch-to row. Falls back to the tab with `TabStatus::Active`.
    pub active_tab: Option<TabId>,
    /// Unix seconds, for recency/frecency (injected for testability).
    pub now: i64,
    pub options: OmniboxOptions,
}

impl<'a> OmniboxInput<'a> {
    pub fn new(query: &'a str, tabs: &'a [PaletteTab], now: i64) -> Self {
        Self {
            query,
            tabs,
            history: &[],
            bookmarks: &[],
            active_tab: None,
            now,
            options: OmniboxOptions::default(),
        }
    }
}

// ---------------------------------------------------------------------------
// Security state + icons (lock / page / warning)
// ---------------------------------------------------------------------------

/// What the engine reported about the TLS certificate. Most adapters cannot
/// report this yet; `Unknown` must never be rendered as "verified".
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TlsVerdict {
    Valid,
    Invalid,
    #[default]
    Unknown,
}

/// Connection-security classification for the address-bar icon and for the
/// small badge on suggestion rows. Pure function of URL + [`TlsVerdict`]:
/// see [`security_for_url`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecurityState {
    /// HTTPS with a certificate the engine verified.
    Verified,
    /// HTTPS, but no certificate verdict available — lock icon, honest label.
    Https,
    /// HTTPS with an invalid certificate.
    CertificateError,
    /// Plain HTTP on a public host.
    Insecure,
    /// HTTP(S) to loopback / private LAN / `.local`: a local page, shown
    /// with the neutral page icon instead of a warning.
    Local,
    /// `shadow://…` / `about:blank` internal page.
    Internal,
    /// `file://…` on this machine.
    File,
    /// Anything else (`data:`, empty, unknown scheme): neutral page icon.
    Neutral,
}

impl SecurityState {
    pub fn as_str(self) -> &'static str {
        match self {
            SecurityState::Verified => "verified",
            SecurityState::Https => "https",
            SecurityState::CertificateError => "certificate_error",
            SecurityState::Insecure => "insecure",
            SecurityState::Local => "local",
            SecurityState::Internal => "internal",
            SecurityState::File => "file",
            SecurityState::Neutral => "neutral",
        }
    }

    /// Short Vietnamese label for the site-info popover / tooltip title.
    pub fn label(self) -> &'static str {
        match self {
            SecurityState::Verified => "Kết nối bảo mật",
            SecurityState::Https => "Kết nối HTTPS",
            SecurityState::CertificateError => "Chứng chỉ không hợp lệ",
            SecurityState::Insecure => "Không bảo mật",
            SecurityState::Local => "Trang cục bộ",
            SecurityState::Internal => "Trang nội bộ",
            SecurityState::File => "Tệp cục bộ",
            SecurityState::Neutral => "Trang",
        }
    }

    /// One-line explanation; never claims more than the engine proved.
    pub fn tooltip(self) -> &'static str {
        match self {
            SecurityState::Verified => "Chứng chỉ TLS đã được nhân trình duyệt xác thực.",
            SecurityState::Https => "Trang dùng HTTPS; nhân hiện tại chưa báo thông tin chứng chỉ.",
            SecurityState::CertificateError => {
                "Chứng chỉ TLS không hợp lệ — đừng nhập mật khẩu hay thông tin nhạy cảm."
            }
            SecurityState::Insecure => "Trang dùng HTTP thường; dữ liệu gửi đi không được mã hoá.",
            SecurityState::Local => "Địa chỉ trong máy hoặc mạng nội bộ của bạn.",
            SecurityState::Internal => "Trang của chính Trivane.",
            SecurityState::File => "Tệp trên máy của bạn.",
            SecurityState::Neutral => "Thông tin trang.",
        }
    }

    /// Icon for the left end of the address bar.
    pub fn icon(self) -> OmniboxIcon {
        match self {
            SecurityState::Verified | SecurityState::Https => OmniboxIcon::Lock,
            SecurityState::CertificateError => OmniboxIcon::BrokenLock,
            SecurityState::Insecure => OmniboxIcon::Warning,
            SecurityState::Local | SecurityState::Neutral => OmniboxIcon::Page,
            SecurityState::Internal => OmniboxIcon::Internal,
            SecurityState::File => OmniboxIcon::File,
        }
    }

    /// True when the UI should use warning colours.
    pub fn is_warning(self) -> bool {
        matches!(
            self,
            SecurityState::CertificateError | SecurityState::Insecure
        )
    }
}

/// Classify a URL's security for display. HTTPS to a LAN host is still
/// `Https`/`Verified` (encryption is real); only plain HTTP gets the
/// local-page treatment instead of a warning.
pub fn security_for_url(url: &str, tls: TlsVerdict) -> SecurityState {
    let lower = url.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return SecurityState::Neutral;
    }
    if is_internal_url(&lower) || lower.starts_with("shadow://") {
        return SecurityState::Internal;
    }
    if lower.starts_with("file://") {
        return SecurityState::File;
    }
    if lower.starts_with("https://") {
        return match tls {
            TlsVerdict::Valid => SecurityState::Verified,
            TlsVerdict::Invalid => SecurityState::CertificateError,
            TlsVerdict::Unknown => SecurityState::Https,
        };
    }
    if lower.starts_with("http://") {
        return match host_of(&lower) {
            Some(host) if is_local_host(&host) => SecurityState::Local,
            _ => SecurityState::Insecure,
        };
    }
    SecurityState::Neutral
}

/// Icon shown at the left of the address bar for the current page.
pub fn address_bar_icon(url: &str, tls: TlsVerdict) -> OmniboxIcon {
    security_for_url(url, tls).icon()
}

fn is_local_host(host: &str) -> bool {
    if is_loopback_host(host) {
        return true;
    }
    if host.ends_with(".local")
        || host.ends_with(".lan")
        || host.ends_with(".home")
        || host.ends_with(".internal")
        || host.ends_with(".intranet")
        || host.ends_with(".corp")
    {
        return true;
    }
    // Private / link-local IPv4 (mirrors the scheme choice in `url.rs`).
    let parts: Vec<&str> = host.split('.').collect();
    if parts.len() == 4 {
        if let Ok(o) = parts
            .iter()
            .map(|p| p.parse::<u8>())
            .collect::<Result<Vec<u8>, _>>()
        {
            return o[0] == 10
                || (o[0] == 172 && (16..=31).contains(&o[1]))
                || (o[0] == 192 && o[1] == 168)
                || (o[0] == 169 && o[1] == 254);
        }
    }
    false
}

/// Renderable icon for a suggestion row or the address bar. The UI maps
/// this to a themed icon via [`OmniboxIcon::gtk_icon_name`], falling back
/// to a letter avatar when the icon theme lacks the name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OmniboxIcon {
    Lock,
    BrokenLock,
    Warning,
    /// Neutral page / site-info ("tune") icon.
    Page,
    Search,
    Tab,
    Bookmark,
    History,
    Globe,
    Internal,
    File,
}

impl OmniboxIcon {
    pub fn as_str(self) -> &'static str {
        match self {
            OmniboxIcon::Lock => "lock",
            OmniboxIcon::BrokenLock => "broken_lock",
            OmniboxIcon::Warning => "warning",
            OmniboxIcon::Page => "page",
            OmniboxIcon::Search => "search",
            OmniboxIcon::Tab => "tab",
            OmniboxIcon::Bookmark => "bookmark",
            OmniboxIcon::History => "history",
            OmniboxIcon::Globe => "globe",
            OmniboxIcon::Internal => "internal",
            OmniboxIcon::File => "file",
        }
    }

    /// Freedesktop/Adwaita symbolic icon name. Verify against the runtime
    /// icon theme and fall back to a letter avatar when missing.
    pub fn gtk_icon_name(self) -> &'static str {
        match self {
            OmniboxIcon::Lock => "channel-secure-symbolic",
            OmniboxIcon::BrokenLock => "channel-insecure-symbolic",
            OmniboxIcon::Warning => "dialog-warning-symbolic",
            OmniboxIcon::Page => "emblem-web-symbolic",
            OmniboxIcon::Search => "system-search-symbolic",
            OmniboxIcon::Tab => "tab-new-symbolic",
            OmniboxIcon::Bookmark => "starred-symbolic",
            OmniboxIcon::History => "document-open-recent-symbolic",
            OmniboxIcon::Globe => "web-browser-symbolic",
            OmniboxIcon::Internal => "go-home-symbolic",
            OmniboxIcon::File => "document-open-symbolic",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            OmniboxIcon::Lock => "Kết nối bảo mật",
            OmniboxIcon::BrokenLock => "Chứng chỉ không hợp lệ",
            OmniboxIcon::Warning => "Không bảo mật",
            OmniboxIcon::Page => "Trang",
            OmniboxIcon::Search => "Tìm kiếm",
            OmniboxIcon::Tab => "Tab đang mở",
            OmniboxIcon::Bookmark => "Dấu trang",
            OmniboxIcon::History => "Lịch sử",
            OmniboxIcon::Globe => "Trang web",
            OmniboxIcon::Internal => "Trang nội bộ",
            OmniboxIcon::File => "Tệp cục bộ",
        }
    }
}

// ---------------------------------------------------------------------------
// Outputs
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SuggestionKind {
    /// The typed text itself, interpreted as a URL/internal page.
    TypedUrl,
    /// The typed text as a web search.
    Search,
    /// Switch to an already-open tab.
    Tab,
    Bookmark,
    History,
}

impl SuggestionKind {
    /// Lower wins dedupe: switching beats reopening the same URL.
    fn priority(self) -> u8 {
        match self {
            SuggestionKind::Tab => 0,
            SuggestionKind::Bookmark => 1,
            SuggestionKind::History => 2,
            SuggestionKind::TypedUrl => 3,
            SuggestionKind::Search => 4,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            SuggestionKind::TypedUrl => "typed_url",
            SuggestionKind::Search => "search",
            SuggestionKind::Tab => "tab",
            SuggestionKind::Bookmark => "bookmark",
            SuggestionKind::History => "history",
        }
    }
}

/// What choosing a row does. The UI performs the effect; core never touches
/// windows or engines.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "action")]
pub enum OmniboxAction {
    SwitchToTab { tab_id: TabId },
    Navigate { url: String },
    Search { query: String, url: String },
}

/// One suggestion row, ready to render.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Suggestion {
    pub kind: SuggestionKind,
    pub title: String,
    /// URL (tab/bookmark/history/typed) or hint text (search).
    pub subtitle: String,
    pub url: Option<String>,
    pub tab_id: Option<TabId>,
    /// Primary row icon (kind icon; lock/page/warning for the typed row).
    pub icon: OmniboxIcon,
    /// Security of `url`, for the small lock/warning badge. `Neutral` for
    /// the search row.
    pub security: SecurityState,
    /// Ranking score (higher = better); exposed for debugging. The default
    /// row is pinned first regardless of score.
    pub score: i64,
    /// True for the row Enter activates without arrowing (typed/search).
    pub is_default: bool,
    /// This URL is also bookmarked (merged during dedupe).
    pub is_bookmarked: bool,
    /// This URL is also open in some tab (merged during dedupe).
    pub is_open_tab: bool,
    /// Text to put in the entry while this row is highlighted.
    pub fill_text: String,
    pub action: OmniboxAction,
}

// ---------------------------------------------------------------------------
// Ranking
// ---------------------------------------------------------------------------

/// Rank omnibox suggestions for `input`. Deterministic: equal scores break
/// ties by kind priority, folded title, then URL/tab id, so the popup does
/// not reshuffle between keystrokes or input orderings.
pub fn rank_suggestions(input: &OmniboxInput<'_>) -> Vec<Suggestion> {
    let limit = input.options.effective_limit();
    let query = input.query.trim();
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

    if query.is_empty() {
        if !input.options.zero_suggest {
            return Vec::new();
        }
        let mut rows = collect_candidates(input, "", active_id);
        sort_rows(&mut rows);
        rows.truncate(limit);
        return rows;
    }

    let default_row = default_row(
        query,
        &input.options.search_template,
        &input.options.search_engine_name,
    );
    let query_folded = fold_for_search(query);
    let mut rows = collect_candidates(input, &query_folded, active_id);
    // The typed row already represents this exact navigation; a history/
    // bookmark/tab row for the identical URL would be a duplicate Enter.
    if let Some(url) = &default_row.url {
        let key = normalize_url_key(url);
        rows.retain(|r| r.url.as_deref().map(normalize_url_key).as_ref() != Some(&key));
    }
    sort_rows(&mut rows);
    let picked = apply_quotas(rows, limit.saturating_sub(1));

    let mut out = Vec::with_capacity(picked.len() + 1);
    out.push(default_row);
    out.extend(picked);
    out
}

fn default_row(query: &str, search_template: &str, search_engine_name: &str) -> Suggestion {
    let (kind, url) = classify_user_input(query, search_template);
    match kind {
        OmniboxKind::Search => {
            // `?query` forces a search for the rest; display that text.
            let shown = query.strip_prefix('?').map(str::trim).unwrap_or(query);
            let engine = if search_engine_name.trim().is_empty() {
                "Google"
            } else {
                search_engine_name.trim()
            };
            Suggestion {
                kind: SuggestionKind::Search,
                // Local suggestion row (no remote suggest API: the
                // query never leaves the machine before Enter).
                title: format!("Tìm {engine}: {shown}"),
                subtitle: format!("Tìm kiếm {engine}"),
                url: Some(url.clone()),
                tab_id: None,
                icon: OmniboxIcon::Search,
                security: SecurityState::Neutral,
                score: 10_000,
                is_default: true,
                is_bookmarked: false,
                is_open_tab: false,
                fill_text: query.to_string(),
                action: OmniboxAction::Search {
                    query: shown.to_string(),
                    url,
                },
            }
        }
        OmniboxKind::Url | OmniboxKind::Internal => {
            let security = security_for_url(&url, TlsVerdict::Unknown);
            Suggestion {
                kind: SuggestionKind::TypedUrl,
                title: display_title("", &url),
                subtitle: url.clone(),
                url: Some(url.clone()),
                tab_id: None,
                icon: security.icon(),
                security,
                score: 10_000,
                is_default: true,
                is_bookmarked: false,
                is_open_tab: false,
                fill_text: query.to_string(),
                action: OmniboxAction::Navigate { url },
            }
        }
    }
}

/// Tab/bookmark/history candidates matching `query_folded` (empty = all,
/// zero-suggest scoring), deduplicated by URL.
fn collect_candidates(
    input: &OmniboxInput<'_>,
    query_folded: &str,
    active_id: Option<TabId>,
) -> Vec<Suggestion> {
    let mut rows: Vec<Suggestion> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    let mut push = |row: Suggestion, rows: &mut Vec<Suggestion>| {
        let Some(url) = &row.url else { return };
        let key = normalize_url_key(url);
        match index.get(&key) {
            None => {
                index.insert(key, rows.len());
                rows.push(row);
            }
            Some(&i) => merge_into(&mut rows[i], row),
        }
    };

    for tab in input.tabs {
        if Some(tab.id) == active_id || is_internal_url(&tab.url) {
            continue; // already here / internal tabs are not destinations
        }
        if !is_suggestible_url(&tab.url) {
            continue;
        }
        let title = display_title(&tab.title, &tab.url);
        let Some(mut score) = match_score(query_folded, &title, &tab.url, "") else {
            continue;
        };
        score += 180; // switching beats reopening
        score += recency_bonus(input.now, tab.last_active_at) / 2;
        if tab.pinned {
            score += 30;
        }
        if tab.status == TabStatus::Asleep {
            score -= 40; // switching wakes it: still useful, slightly costly
        }
        let host = host_of(&tab.url).unwrap_or_else(|| tab.url.clone());
        let mut subtitle = format!("Chuyển tới tab đang mở · {host}");
        if tab.status == TabStatus::Asleep {
            subtitle.push_str(" · đang ngủ");
        }
        if tab.pinned {
            subtitle.push_str(" · đã ghim");
        }
        push(
            Suggestion {
                kind: SuggestionKind::Tab,
                title,
                subtitle,
                url: Some(tab.url.clone()),
                tab_id: Some(tab.id),
                icon: OmniboxIcon::Tab,
                security: security_for_url(&tab.url, TlsVerdict::Unknown),
                score,
                is_default: false,
                is_bookmarked: false,
                is_open_tab: true,
                fill_text: tab.url.clone(),
                action: OmniboxAction::SwitchToTab { tab_id: tab.id },
            },
            &mut rows,
        );
    }

    for bm in input.bookmarks {
        if !is_suggestible_url(&bm.url) {
            continue;
        }
        let title = display_title(&bm.title, &bm.url);
        let Some(mut score) = match_score(query_folded, &title, &bm.url, &bm.folder) else {
            continue;
        };
        score += 140; // deliberately saved beats merely visited
        score += recency_bonus(input.now, bm.added_at) / 4;
        let subtitle = if bm.folder.trim().is_empty() {
            bm.url.clone()
        } else {
            format!("{} · {}", bm.url, bm.folder.trim())
        };
        push(
            Suggestion {
                kind: SuggestionKind::Bookmark,
                title,
                subtitle,
                url: Some(bm.url.clone()),
                tab_id: None,
                icon: OmniboxIcon::Bookmark,
                security: security_for_url(&bm.url, TlsVerdict::Unknown),
                score,
                is_default: false,
                is_bookmarked: true,
                is_open_tab: false,
                fill_text: bm.url.clone(),
                action: OmniboxAction::Navigate {
                    url: bm.url.clone(),
                },
            },
            &mut rows,
        );
    }

    for h in input.history {
        if !is_suggestible_url(&h.url) {
            continue;
        }
        let title = display_title(&h.title, &h.url);
        let Some(mut score) = match_score(query_folded, &title, &h.url, "") else {
            continue;
        };
        score += frecency_bonus(input.now, h.visited_at, h.visit_count);
        push(
            Suggestion {
                kind: SuggestionKind::History,
                title,
                subtitle: h.url.clone(),
                url: Some(h.url.clone()),
                tab_id: None,
                icon: OmniboxIcon::History,
                security: security_for_url(&h.url, TlsVerdict::Unknown),
                score,
                is_default: false,
                is_bookmarked: false,
                is_open_tab: false,
                fill_text: h.url.clone(),
                action: OmniboxAction::Navigate { url: h.url.clone() },
            },
            &mut rows,
        );
    }

    rows
}

/// Merge a duplicate-URL row into the kept one: higher-priority kind wins
/// the action/icon, flags OR together, score keeps the best plus a small
/// "known from two sources" bonus.
fn merge_into(kept: &mut Suggestion, other: Suggestion) {
    let bookmarked = kept.is_bookmarked || other.is_bookmarked;
    let open_tab = kept.is_open_tab || other.is_open_tab;
    let score = kept.score.max(other.score) + 25;
    if other.kind.priority() < kept.kind.priority() {
        *kept = other;
    }
    kept.is_bookmarked = bookmarked;
    kept.is_open_tab = open_tab;
    kept.score = score;
}

fn sort_rows(rows: &mut [Suggestion]) {
    rows.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then(a.kind.priority().cmp(&b.kind.priority()))
            .then(fold_for_search(&a.title).cmp(&fold_for_search(&b.title)))
            .then(a.url.cmp(&b.url))
            .then(a.tab_id.cmp(&b.tab_id))
    });
}

/// Per-kind caps first (tabs ≤2, bookmarks ≤3, history ≤4), then backfill
/// remaining slots in score order so a history-only profile still fills
/// the popup. Final order stays pure score order.
fn apply_quotas(sorted: Vec<Suggestion>, slots: usize) -> Vec<Suggestion> {
    if sorted.len() <= slots {
        return sorted;
    }
    let cap = |kind: SuggestionKind| match kind {
        SuggestionKind::Tab => 2,
        SuggestionKind::Bookmark => 3,
        _ => 4,
    };
    let mut taken = vec![false; sorted.len()];
    let mut counts: HashMap<u8, usize> = HashMap::new();
    let mut picked = 0usize;
    for (i, row) in sorted.iter().enumerate() {
        if picked >= slots {
            break;
        }
        let n = counts.entry(row.kind.priority()).or_default();
        if *n < cap(row.kind) {
            *n += 1;
            taken[i] = true;
            picked += 1;
        }
    }
    for (i, _) in sorted.iter().enumerate() {
        if picked >= slots {
            break;
        }
        if !taken[i] {
            taken[i] = true;
            picked += 1;
        }
    }
    sorted
        .into_iter()
        .zip(taken)
        .filter_map(|(row, keep)| keep.then_some(row))
        .collect()
}

// ---------------------------------------------------------------------------
// Matching + scoring
// ---------------------------------------------------------------------------

/// Only destinations a suggestion may navigate to. Imported data must never
/// smuggle `javascript:`/`data:`/`blob:` into a clickable row.
fn is_suggestible_url(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("file://")
        || lower.starts_with("shadow://")
        || lower == "about:blank"
}

/// Score a candidate against the folded query; every token must match
/// somewhere (AND semantics). Empty query matches everything with 0 (the
/// caller adds kind/frecency bonuses). No fuzzy matching, by design.
fn match_score(query_folded: &str, title: &str, url: &str, folder: &str) -> Option<i64> {
    if query_folded.is_empty() {
        return Some(0);
    }
    let title_f = fold_for_search(title);
    let url_f = fold_for_search(url);
    let host_f = fold_for_search(&host_of(url).unwrap_or_default());
    let folder_f = fold_for_search(folder);
    let mut total = 0i64;
    for token in query_folded.split_whitespace() {
        total += token_score(token, &title_f, &host_f, &url_f, &folder_f)?;
    }
    if query_folded.contains(' ') && title_f.contains(query_folded) {
        total += 200; // exact phrase in the title
    }
    if !query_folded.contains(' ') && host_f.starts_with(query_folded) {
        total += 250; // typing the host itself: strongest omnibox signal
    }
    Some(total)
}

fn token_score(token: &str, title: &str, host: &str, url: &str, folder: &str) -> Option<i64> {
    let mut best: Option<i64> = None;
    let mut consider = |score: i64| {
        best = Some(best.map_or(score, |b: i64| b.max(score)));
    };
    if title == token {
        consider(900);
    } else if title.starts_with(token) {
        consider(750);
    } else if title
        .split(|c: char| !c.is_alphanumeric())
        .any(|w| w.starts_with(token))
    {
        consider(620);
    } else if let Some(pos) = title.find(token) {
        consider(480 - pos.min(50) as i64);
    }
    if !host.is_empty() {
        if host == token {
            consider(880);
        } else if host.starts_with(token) {
            consider(820);
        } else if host.split('.').any(|label| label.starts_with(token)) {
            consider(700);
        } else if host.contains(token) {
            consider(560);
        }
    }
    if let Some(pos) = url.find(token) {
        consider(380 - pos.min(50) as i64);
    }
    if !folder.is_empty() && folder.contains(token) {
        consider(300);
    }
    best
}

/// Recency buckets; future timestamps (clock skew) count as fresh.
fn recency_bonus(now: i64, ts: i64) -> i64 {
    let age = now.saturating_sub(ts).max(0);
    if age < 3_600 {
        120
    } else if age < 86_400 {
        80
    } else if age < 7 * 86_400 {
        40
    } else if age < 30 * 86_400 {
        20
    } else {
        0
    }
}

/// History frecency: visit count (log-scaled, capped) + recency.
fn frecency_bonus(now: i64, visited_at: i64, visit_count: i64) -> i64 {
    let visits = visit_count.max(0) as f64;
    let by_count = ((visits + 1.0).ln() * 60.0) as i64;
    by_count.min(240) + recency_bonus(now, visited_at)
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

// ---------------------------------------------------------------------------
// Inline completion + match highlighting (UI helpers)
// ---------------------------------------------------------------------------

/// Grey-suffix completion for a host/path prefix being typed, e.g. query
/// `git` → `Some("github.com")`, `github.com/ph` → the full path. Returns
/// the completed text (scheme stripped, as Chrome displays it); the UI
/// shows `query` normally and the remainder selected/greyed. Local data
/// only; `None` for search-like input (spaces, leading `?`), when the
/// query is already complete, or when nothing starts with it.
pub fn inline_completion(input: &OmniboxInput<'_>) -> Option<String> {
    let query = input.query.trim();
    if query.is_empty()
        || query.starts_with('?')
        || query.chars().any(|c| c.is_whitespace())
        || !query
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-._~:/?#[]@!$&'()*+,;=%".contains(c))
    {
        return None;
    }
    let query_l = query.to_ascii_lowercase();
    let mut best: Option<(i64, String)> = None;
    let mut consider = |url: &str, weight: i64| {
        if !is_suggestible_url(url) || is_internal_url(url) {
            return;
        }
        let text = strip_scheme(url);
        let text_l = text.to_ascii_lowercase();
        if text_l.len() <= query_l.len() || !text_l.starts_with(&query_l) {
            return;
        }
        // An exactly-typed host is complete: never extend it into a path
        // the user did not ask for (`github.com` must Enter to the root).
        // Typing the slash (`github.com/…`) re-enables path completion.
        let host_part = text_l.split('/').next().unwrap_or(&text_l);
        if query_l == host_part {
            return;
        }
        // Prefer strong sources, then the shortest completion (host root
        // beats a deep path at equal weight).
        let score = weight * 1000 - text.len() as i64;
        if best.as_ref().is_none_or(|(s, _)| score > *s) {
            best = Some((score, text.to_string()));
        }
    };
    for tab in input.tabs {
        consider(&tab.url, 3);
    }
    for bm in input.bookmarks {
        consider(&bm.url, 2);
    }
    for h in input.history {
        let weight = 1 + (h.visit_count.clamp(0, 50) / 10);
        consider(&h.url, weight);
    }
    best.map(|(_, text)| text)
}

fn strip_scheme(url: &str) -> &str {
    let text = match url.split_once("://") {
        Some((_, rest)) => rest,
        None => url,
    };
    // A bare root path adds nothing to complete to.
    text.strip_suffix('/')
        .filter(|t| !t.contains('/'))
        .unwrap_or(text)
}

/// Byte ranges in `text` matching the query tokens, diacritic-insensitively
/// (`dong` highlights `Đóng`), merged and sorted — for bolding matched text
/// in suggestion rows. Ranges are on char boundaries of the original text.
pub fn match_ranges(text: &str, query: &str) -> Vec<(usize, usize)> {
    let query_folded = fold_for_search(query.trim());
    if query_folded.is_empty() || text.is_empty() {
        return Vec::new();
    }
    // Fold char by char, remembering which original byte range each folded
    // char came from (combining marks fold to nothing and are skipped).
    let mut folded: Vec<char> = Vec::new();
    let mut origin: Vec<(usize, usize)> = Vec::new();
    for (start, c) in text.char_indices() {
        for f in fold_for_search(&c.to_string()).chars() {
            folded.push(f);
            origin.push((start, start + c.len_utf8()));
        }
    }
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for token in query_folded.split_whitespace() {
        let needle: Vec<char> = token.chars().collect();
        if needle.is_empty() || needle.len() > folded.len() {
            continue;
        }
        let mut i = 0;
        while i + needle.len() <= folded.len() {
            if folded[i..i + needle.len()] == needle[..] {
                ranges.push((origin[i].0, origin[i + needle.len() - 1].1));
                i += needle.len();
            } else {
                i += 1;
            }
        }
    }
    ranges.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for range in ranges {
        match merged.last_mut() {
            Some(last) if range.0 <= last.1 => last.1 = last.1.max(range.1),
            _ => merged.push(range),
        }
    }
    merged
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000;

    fn tab(id: TabId, title: &str, url: &str) -> PaletteTab {
        PaletteTab {
            id,
            title: title.to_string(),
            url: url.to_string(),
            engine: None,
            status: TabStatus::Background,
            pinned: false,
            audible: false,
            last_active_at: NOW - 60,
            ram_bytes: None,
        }
    }

    fn hist(title: &str, url: &str, visited_at: i64, visit_count: i64) -> PaletteHistory {
        PaletteHistory {
            url: url.to_string(),
            title: title.to_string(),
            visited_at,
            visit_count,
        }
    }

    fn bm(title: &str, url: &str, folder: &str) -> PaletteBookmark {
        PaletteBookmark {
            url: url.to_string(),
            title: title.to_string(),
            folder: folder.to_string(),
            added_at: NOW - 86_400,
        }
    }

    fn input<'a>(
        query: &'a str,
        tabs: &'a [PaletteTab],
        history: &'a [PaletteHistory],
        bookmarks: &'a [PaletteBookmark],
    ) -> OmniboxInput<'a> {
        OmniboxInput {
            query,
            tabs,
            history,
            bookmarks,
            active_tab: None,
            now: NOW,
            options: OmniboxOptions::default(),
        }
    }

    #[test]
    fn search_query_default_row_is_search() {
        let rows = rank_suggestions(&input("trình duyệt lai", &[], &[], &[]));
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].kind, SuggestionKind::Search);
        assert!(rows[0].is_default);
        assert_eq!(rows[0].icon, OmniboxIcon::Search);
        match &rows[0].action {
            OmniboxAction::Search { query, url } => {
                assert_eq!(query, "trình duyệt lai");
                assert!(url.starts_with("https://www.google.com/search?q="), "{url}");
            }
            other => panic!("expected search, got {other:?}"),
        }
    }

    #[test]
    fn typed_url_default_row_navigates_with_lock() {
        let rows = rank_suggestions(&input("example.com/docs", &[], &[], &[]));
        assert_eq!(rows[0].kind, SuggestionKind::TypedUrl);
        assert_eq!(rows[0].icon, OmniboxIcon::Lock);
        assert_eq!(rows[0].security, SecurityState::Https);
        assert_eq!(
            rows[0].action,
            OmniboxAction::Navigate {
                url: "https://example.com/docs".to_string()
            }
        );
    }

    #[test]
    fn javascript_input_becomes_search_never_navigation() {
        let rows = rank_suggestions(&input("javascript:alert(1)", &[], &[], &[]));
        assert_eq!(rows[0].kind, SuggestionKind::Search);
        assert!(rows
            .iter()
            .all(|r| !matches!(&r.action, OmniboxAction::Navigate { url } if url.starts_with("javascript:"))));
    }

    #[test]
    fn open_tab_beats_history_for_same_url_and_merges_flags() {
        let tabs = vec![tab(7, "GitHub", "https://github.com/")];
        let history = vec![hist("GitHub", "https://github.com", NOW - 60, 50)];
        let bookmarks = vec![bm("GitHub", "https://github.com/", "")];
        let rows = rank_suggestions(&input("github", &tabs, &history, &bookmarks));
        let dest: Vec<_> = rows.iter().filter(|r| !r.is_default).collect();
        assert_eq!(dest.len(), 1, "{rows:?}");
        assert_eq!(dest[0].kind, SuggestionKind::Tab);
        assert_eq!(dest[0].action, OmniboxAction::SwitchToTab { tab_id: 7 });
        assert!(dest[0].is_bookmarked && dest[0].is_open_tab);
        assert!(dest[0].subtitle.contains("Chuyển tới tab"));
    }

    #[test]
    fn bookmark_beats_history_and_shows_folder() {
        let history = vec![hist(
            "Rust Book",
            "https://doc.rust-lang.org/book/",
            NOW,
            99,
        )];
        let bookmarks = vec![bm(
            "Rust Book",
            "https://doc.rust-lang.org/book/",
            "Học tập",
        )];
        let rows = rank_suggestions(&input("rust book", &[], &history, &bookmarks));
        let dest: Vec<_> = rows.iter().filter(|r| !r.is_default).collect();
        assert_eq!(dest.len(), 1);
        assert_eq!(dest[0].kind, SuggestionKind::Bookmark);
        assert!(dest[0].subtitle.contains("Học tập"));
    }

    #[test]
    fn active_tab_is_not_suggested_back() {
        let mut active = tab(1, "GitHub", "https://github.com/");
        active.status = TabStatus::Active;
        let tabs = vec![active, tab(2, "GitLab", "https://gitlab.com/")];
        let rows = rank_suggestions(&input("git", &tabs, &[], &[]));
        assert!(rows.iter().all(|r| r.tab_id != Some(1)), "{rows:?}");
        assert!(rows.iter().any(|r| r.tab_id == Some(2)));
    }

    #[test]
    fn vietnamese_folded_matching_and_token_and() {
        let history = vec![
            hist("Tìm kiếm nâng cao", "https://example.com/tim", NOW, 3),
            hist("Đóng tab nhanh", "https://example.com/dong", NOW, 3),
            hist("Tìm một nửa", "https://example.com/nua", NOW, 3),
        ];
        let rows = rank_suggestions(&input("tim kiem", &[], &history, &[]));
        let urls: Vec<_> = rows.iter().filter_map(|r| r.url.as_deref()).collect();
        assert!(urls.contains(&"https://example.com/tim"), "{rows:?}");
        // AND semantics: "Tìm một nửa" lacks "kiem".
        assert!(!urls.contains(&"https://example.com/nua"));
        let rows = rank_suggestions(&input("dong", &[], &history, &[]));
        assert!(rows
            .iter()
            .any(|r| r.url.as_deref() == Some("https://example.com/dong")));
    }

    #[test]
    fn frecency_orders_history() {
        let history = vec![
            hist(
                "Rust old",
                "https://old.example.com/rust",
                NOW - 90 * 86_400,
                1,
            ),
            hist("Rust hot", "https://hot.example.com/rust", NOW - 60, 80),
        ];
        let rows = rank_suggestions(&input("rust", &[], &history, &[]));
        let dest: Vec<_> = rows.iter().filter(|r| !r.is_default).collect();
        assert_eq!(dest[0].url.as_deref(), Some("https://hot.example.com/rust"));
    }

    #[test]
    fn quotas_cap_kinds_then_backfill() {
        let history: Vec<_> = (0..10)
            .map(|i| {
                hist(
                    &format!("Rust {i}"),
                    &format!("https://h{i}.example.com/rust"),
                    NOW - i,
                    10,
                )
            })
            .collect();
        let rows = rank_suggestions(&input("rust", &[], &history, &[]));
        // Default search row + 7 history rows (backfilled past the cap of 4).
        assert_eq!(rows.len(), DEFAULT_OMNIBOX_LIMIT);
        assert_eq!(
            rows.iter()
                .filter(|r| r.kind == SuggestionKind::History)
                .count(),
            7
        );
    }

    #[test]
    fn empty_query_is_zero_suggest_without_default_row() {
        let history = vec![
            hist("Recent", "https://recent.example.com/", NOW - 60, 2),
            hist("Older", "https://older.example.com/", NOW - 86_400, 2),
        ];
        let rows = rank_suggestions(&input("  ", &[], &history, &[]));
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|r| !r.is_default));
        assert_eq!(rows[0].url.as_deref(), Some("https://recent.example.com/"));

        let mut off = input("", &[], &history, &[]);
        off.options.zero_suggest = false;
        assert!(rank_suggestions(&off).is_empty());
    }

    #[test]
    fn unsafe_candidate_schemes_are_dropped() {
        let history = vec![
            hist("Evil", "javascript:alert(1)", NOW, 99),
            hist("Data", "data:text/html,hi", NOW, 99),
            hist("Good", "https://good.example.com/", NOW, 1),
        ];
        let bookmarks = vec![bm("Evil bm", "javascript:alert(2)", "")];
        let rows = rank_suggestions(&input("evil", &[], &history, &bookmarks));
        assert!(rows.iter().all(|r| r.is_default), "{rows:?}");
        let rows = rank_suggestions(&input("", &[], &history, &bookmarks));
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].url.as_deref(), Some("https://good.example.com/"));
    }

    #[test]
    fn typed_url_duplicate_candidate_is_removed() {
        let history = vec![hist("Example", "https://example.com/", NOW, 99)];
        let rows = rank_suggestions(&input("example.com", &[], &history, &[]));
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].kind, SuggestionKind::TypedUrl);
    }

    #[test]
    fn inline_completion_host_and_path_prefix() {
        let history = vec![
            hist("GitHub", "https://github.com/", NOW, 80),
            hist("GitLab", "https://gitlab.com/", NOW, 2),
            hist("Profile", "https://github.com/phishadow", NOW, 5),
        ];
        assert_eq!(
            inline_completion(&input("git", &[], &history, &[])).as_deref(),
            Some("github.com")
        );
        assert_eq!(
            inline_completion(&input("github.com/ph", &[], &history, &[])).as_deref(),
            Some("github.com/phishadow")
        );
        // Search-like or already-complete input never completes.
        assert_eq!(
            inline_completion(&input("git hub", &[], &history, &[])),
            None
        );
        assert_eq!(inline_completion(&input("?git", &[], &history, &[])), None);
        assert_eq!(
            inline_completion(&input("github.com", &[], &history, &[])),
            None
        );
        assert_eq!(inline_completion(&input("zzz", &[], &history, &[])), None);
    }

    #[test]
    fn security_matrix() {
        use SecurityState::*;
        assert_eq!(
            security_for_url("https://example.com", TlsVerdict::Valid),
            Verified
        );
        assert_eq!(
            security_for_url("https://example.com", TlsVerdict::Unknown),
            Https
        );
        assert_eq!(
            security_for_url("https://example.com", TlsVerdict::Invalid),
            CertificateError
        );
        assert_eq!(
            security_for_url("http://example.com", TlsVerdict::Unknown),
            Insecure
        );
        assert_eq!(
            security_for_url("http://localhost:3000", TlsVerdict::Unknown),
            Local
        );
        assert_eq!(
            security_for_url("http://127.0.0.1:8765", TlsVerdict::Unknown),
            Local
        );
        assert_eq!(
            security_for_url("http://192.168.1.1", TlsVerdict::Unknown),
            Local
        );
        assert_eq!(
            security_for_url("http://printer.local", TlsVerdict::Unknown),
            Local
        );
        assert_eq!(
            security_for_url("shadow://home", TlsVerdict::Unknown),
            Internal
        );
        assert_eq!(
            security_for_url("about:blank", TlsVerdict::Unknown),
            Internal
        );
        assert_eq!(
            security_for_url("file:///home/x/a.html", TlsVerdict::Unknown),
            File
        );
        assert_eq!(security_for_url("", TlsVerdict::Unknown), Neutral);
        // HTTPS on LAN is still HTTPS, not downgraded to Local.
        assert_eq!(
            security_for_url("https://192.168.1.1", TlsVerdict::Unknown),
            Https
        );
    }

    #[test]
    fn icons_and_warning_flags() {
        assert_eq!(
            address_bar_icon("https://example.com", TlsVerdict::Unknown),
            OmniboxIcon::Lock
        );
        assert_eq!(
            address_bar_icon("http://example.com", TlsVerdict::Unknown),
            OmniboxIcon::Warning
        );
        assert_eq!(
            address_bar_icon("http://localhost:3000", TlsVerdict::Unknown),
            OmniboxIcon::Page
        );
        assert_eq!(
            address_bar_icon("shadow://settings", TlsVerdict::Unknown),
            OmniboxIcon::Internal
        );
        assert!(SecurityState::Insecure.is_warning());
        assert!(SecurityState::CertificateError.is_warning());
        assert!(!SecurityState::Https.is_warning());
        // Unknown TLS must not claim verification in its label/tooltip.
        assert!(!SecurityState::Https.tooltip().contains("đã được"));
        assert_eq!(OmniboxIcon::Lock.gtk_icon_name(), "channel-secure-symbolic");
        assert_eq!(OmniboxIcon::Search.as_str(), "search");
    }

    #[test]
    fn match_ranges_fold_vietnamese_to_original_bytes() {
        let text = "Đóng tab nhanh";
        let ranges = match_ranges(text, "dong tab");
        assert_eq!(ranges.len(), 2);
        assert_eq!(&text[ranges[0].0..ranges[0].1], "Đóng");
        assert_eq!(&text[ranges[1].0..ranges[1].1], "tab");
        assert!(match_ranges(text, "xyz").is_empty());
        assert!(match_ranges(text, "").is_empty());
        // Overlapping token hits merge into one range.
        assert_eq!(match_ranges("aaaa", "aa aaa").len(), 1);
    }

    #[test]
    fn limit_clamps_and_order_is_deterministic() {
        let history: Vec<_> = (0..20)
            .map(|i| {
                hist(
                    &format!("Rust {i:02}"),
                    &format!("https://h{i:02}.example.com/"),
                    NOW - 86_400,
                    5,
                )
            })
            .collect();
        let mut reversed = history.clone();
        reversed.reverse();
        let a = rank_suggestions(&input("rust", &[], &history, &[]));
        let b = rank_suggestions(&input("rust", &[], &reversed, &[]));
        let urls_a: Vec<_> = a.iter().map(|r| r.url.clone()).collect();
        let urls_b: Vec<_> = b.iter().map(|r| r.url.clone()).collect();
        assert_eq!(urls_a, urls_b);

        let mut huge = input("rust", &[], &history, &[]);
        huge.options.limit = 999;
        assert_eq!(rank_suggestions(&huge).len(), MAX_OMNIBOX_LIMIT);
        let mut zero = input("rust", &[], &history, &[]);
        zero.options.limit = 0;
        assert_eq!(rank_suggestions(&zero).len(), DEFAULT_OMNIBOX_LIMIT);
    }

    #[test]
    fn internal_typed_row_and_custom_search_template() {
        let rows = rank_suggestions(&input("shadow:home", &[], &[], &[]));
        assert_eq!(rows[0].kind, SuggestionKind::TypedUrl);
        assert_eq!(rows[0].icon, OmniboxIcon::Internal);
        assert_eq!(rows[0].security, SecurityState::Internal);

        let mut custom = input("rust lang", &[], &[], &[]);
        custom.options.search_template = "https://search.example/?q={query}".to_string();
        let rows = rank_suggestions(&custom);
        assert_eq!(
            rows[0].action,
            OmniboxAction::Search {
                query: "rust lang".to_string(),
                url: "https://search.example/?q=rust%20lang".to_string()
            }
        );
    }

    #[test]
    fn search_row_names_the_engine_and_home_shows_placeholder() {
        // Default engine is Google; the pinned row says so verbatim.
        let rows = rank_suggestions(&input("bóng chuyền", &[], &[], &[]));
        assert_eq!(rows[0].title, "Tìm Google: bóng chuyền");
        assert_eq!(rows[0].subtitle, "Tìm kiếm Google");
        // A persisted DuckDuckGo/Bing choice renames the row to match
        // the template it will actually open.
        let mut ddg = input("rust lang", &[], &[], &[]);
        ddg.options.search_template = crate::url::SearchEngine::DuckDuckGo.template().into();
        ddg.options.search_engine_name = crate::url::SearchEngine::DuckDuckGo.label().into();
        let rows = rank_suggestions(&ddg);
        assert_eq!(rows[0].title, "Tìm DuckDuckGo: rust lang");
        assert_eq!(
            rows[0].url.as_deref(),
            Some("https://duckduckgo.com/?q=rust%20lang")
        );
        // Home: entry stays empty, placeholder shows instead of the
        // internal URL. Other pages show (and select) the real URL.
        assert_eq!(OMNIBOX_PLACEHOLDER, "Tìm kiếm hoặc nhập địa chỉ");
        assert_eq!(address_bar_text("shadow://home"), "");
        assert_eq!(address_bar_text("shadow://home/"), "");
        assert!(is_home_url("SHADOW://HOME"));
        assert_eq!(address_bar_text("shadow://gpu"), "shadow://gpu");
        assert_eq!(
            address_bar_text("https://example.com/docs"),
            "https://example.com/docs"
        );
        assert!(!is_home_url("https://example.com/"));
    }

    #[test]
    fn asleep_tab_still_switchable_but_ranked_below_awake() {
        let mut asleep = tab(1, "Rust asleep", "https://asleep.example.com/rust");
        asleep.status = TabStatus::Asleep;
        let awake = tab(2, "Rust awake", "https://awake.example.com/rust");
        let tabs = vec![asleep, awake];
        let rows = rank_suggestions(&input("rust", &tabs, &[], &[]));
        let dest: Vec<_> = rows.iter().filter(|r| !r.is_default).collect();
        assert_eq!(dest[0].tab_id, Some(2));
        assert!(dest[1].subtitle.contains("đang ngủ"));
    }
}
