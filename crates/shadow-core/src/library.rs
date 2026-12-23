//! Library core: pure logic for downloads, bookmarks and history.
//!
//! This module is the engine/UI/storage-independent half of three patches:
//!
//! - **v0.3.2 downloads** — [`DownloadItem`] state machine, progress,
//!   EWMA speed/ETA ([`SpeedTracker`]), filename sanitising/deduping and
//!   `Content-Disposition`/URL filename extraction.
//! - **v0.3.3 bookmarks** — folder-path normalisation, a folder
//!   [`BookmarkTreeNode`] tree built from flat [`Bookmark`] rows, grouping
//!   by folder and diacritic-insensitive ranked search.
//! - **v0.3.4 history** — relative-day grouping ([`group_history`]),
//!   per-day/per-host grouping and ranked search over [`HistoryEntry`].
//!
//! Nothing here touches SQLite, the filesystem or GTK: callers snapshot
//! rows from `storage`, call these functions, and render/persist the
//! result. Timestamps are Unix seconds (milliseconds only where a name
//! says `_ms`), matching `storage`. Search folds Vietnamese diacritics
//! via [`crate::palette::fold_for_search`], so `dau trang` finds
//! `Dấu trang` exactly like the command palette does.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::palette::fold_for_search;
use crate::storage::{Bookmark, HistoryEntry};
use crate::url::host_of;

// ===========================================================================
// Downloads (v0.3.2)
// ===========================================================================

/// Longest filename (in bytes) [`sanitize_filename`] will produce. Well
/// under the common 255-byte filesystem limit, leaving room for the
/// ` (n)` suffix [`unique_filename`] may append.
pub const MAX_FILENAME_BYTES: usize = 200;
/// Fallback name when a download has no usable filename at all.
pub const FALLBACK_FILENAME: &str = "download";

/// Lifecycle of one download. Persisted via [`DownloadState::as_str`] /
/// [`DownloadState::from_str`] so storage never stores a Rust discriminant.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadState {
    Queued,
    Active,
    Paused,
    Completed,
    Failed,
    Cancelled,
}

impl DownloadState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Active => "active",
            Self::Paused => "paused",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    /// Parse a persisted state; unknown values (older/newer schema) map to
    /// `None` so the caller can decide instead of silently guessing.
    #[allow(clippy::should_implement_trait)] // Option, not Result: unknown = caller decides
    pub fn from_str(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "queued" => Some(Self::Queued),
            "active" | "downloading" | "in_progress" => Some(Self::Active),
            "paused" => Some(Self::Paused),
            "completed" | "complete" | "done" => Some(Self::Completed),
            "failed" | "error" => Some(Self::Failed),
            "cancelled" | "canceled" => Some(Self::Cancelled),
            _ => None,
        }
    }

    /// Vietnamese UI label.
    pub fn label(self) -> &'static str {
        match self {
            Self::Queued => "Đang chờ",
            Self::Active => "Đang tải",
            Self::Paused => "Tạm dừng",
            Self::Completed => "Hoàn tất",
            Self::Failed => "Thất bại",
            Self::Cancelled => "Đã hủy",
        }
    }

    /// No further progress will arrive without an explicit retry.
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }

    /// Bytes may be flowing right now.
    pub fn is_active(self) -> bool {
        self == Self::Active
    }

    pub fn can_pause(self) -> bool {
        matches!(self, Self::Queued | Self::Active)
    }

    pub fn can_resume(self) -> bool {
        self == Self::Paused
    }

    pub fn can_cancel(self) -> bool {
        matches!(self, Self::Queued | Self::Active | Self::Paused)
    }

    /// Failed/cancelled downloads can be queued again; a completed one is
    /// re-downloaded as a *new* item instead.
    pub fn can_retry(self) -> bool {
        matches!(self, Self::Failed | Self::Cancelled)
    }

    /// Whether `self -> next` is a legal transition. Same-state is always
    /// legal (idempotent engine callbacks).
    pub fn can_transition_to(self, next: Self) -> bool {
        use DownloadState::*;
        if self == next {
            return true;
        }
        matches!(
            (self, next),
            (Queued, Active | Paused | Failed | Cancelled)
                | (Active, Paused | Completed | Failed | Cancelled)
                | (Paused, Queued | Active | Failed | Cancelled)
                | (Failed, Queued | Cancelled)
                | (Cancelled, Queued)
        )
    }
}

/// Why a download operation was rejected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DownloadError {
    InvalidTransition {
        from: DownloadState,
        to: DownloadState,
    },
}

impl std::fmt::Display for DownloadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidTransition { from, to } => {
                write!(
                    f,
                    "không thể chuyển tải xuống từ {} sang {}",
                    from.as_str(),
                    to.as_str()
                )
            }
        }
    }
}

impl std::error::Error for DownloadError {}

/// One download as core logic sees it. The engine adapter owns the actual
/// byte stream; this struct owns state, progress maths and naming.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DownloadItem {
    pub id: u64,
    pub url: String,
    /// Always passed through [`sanitize_filename`] by [`DownloadItem::new`].
    pub filename: String,
    pub mime_type: Option<String>,
    /// `None` when the server sent no `Content-Length`.
    pub total_bytes: Option<u64>,
    pub received_bytes: u64,
    pub state: DownloadState,
    pub started_at: i64,
    pub updated_at: i64,
    pub completed_at: Option<i64>,
    pub error: Option<String>,
    /// Destination path once chosen, as a plain string so this stays
    /// serialisable and platform-neutral.
    pub save_path: Option<String>,
    /// SHA-256 of the finished file (download manager, v0.4.17+).
    #[serde(default)]
    pub sha256: Option<String>,
    /// "source_verified" | "local_only" (see `download::VerifyStatus`).
    #[serde(default)]
    pub verify_status: Option<String>,
    /// Where the expected checksum came from, when source-verified.
    #[serde(default)]
    pub verify_source: Option<String>,
}

impl DownloadItem {
    /// New queued download; `filename` is sanitised (empty/unsafe names
    /// become [`FALLBACK_FILENAME`]).
    pub fn new(
        id: u64,
        url: impl Into<String>,
        filename: &str,
        total_bytes: Option<u64>,
        now: i64,
    ) -> Self {
        Self {
            id,
            url: url.into(),
            filename: sanitize_filename(filename),
            mime_type: None,
            total_bytes,
            received_bytes: 0,
            state: DownloadState::Queued,
            started_at: now,
            updated_at: now,
            completed_at: None,
            error: None,
            save_path: None,
            sha256: None,
            verify_status: None,
            verify_source: None,
        }
    }

    /// Like [`DownloadItem::new`], deriving the filename from the URL.
    pub fn from_url(id: u64, url: &str, total_bytes: Option<u64>, now: i64) -> Self {
        let name = filename_from_url(url);
        Self::new(id, url.to_string(), &name, total_bytes, now)
    }

    fn transition(&mut self, to: DownloadState, now: i64) -> Result<(), DownloadError> {
        if !self.state.can_transition_to(to) {
            return Err(DownloadError::InvalidTransition {
                from: self.state,
                to,
            });
        }
        self.state = to;
        self.updated_at = now;
        Ok(())
    }

    pub fn start(&mut self, now: i64) -> Result<(), DownloadError> {
        self.transition(DownloadState::Active, now)
    }

    pub fn pause(&mut self, now: i64) -> Result<(), DownloadError> {
        self.transition(DownloadState::Paused, now)
    }

    pub fn resume(&mut self, now: i64) -> Result<(), DownloadError> {
        self.error = None;
        self.transition(DownloadState::Active, now)
    }

    pub fn cancel(&mut self, now: i64) -> Result<(), DownloadError> {
        self.transition(DownloadState::Cancelled, now)
    }

    pub fn fail(&mut self, error: impl Into<String>, now: i64) -> Result<(), DownloadError> {
        self.transition(DownloadState::Failed, now)?;
        self.error = Some(error.into());
        Ok(())
    }

    /// Queue a failed/cancelled download again, resetting progress.
    pub fn retry(&mut self, now: i64) -> Result<(), DownloadError> {
        self.transition(DownloadState::Queued, now)?;
        self.received_bytes = 0;
        self.error = None;
        self.completed_at = None;
        self.started_at = now;
        Ok(())
    }

    pub fn complete(&mut self, now: i64) -> Result<(), DownloadError> {
        self.transition(DownloadState::Completed, now)?;
        if let Some(total) = self.total_bytes {
            self.received_bytes = self.received_bytes.max(total);
        }
        self.completed_at = Some(now);
        self.error = None;
        Ok(())
    }

    /// Record engine progress. Monotonic: a smaller `received` (stale
    /// callback) is ignored rather than rewinding the bar, and the value
    /// is clamped to `total_bytes` when known. A queued download receiving
    /// bytes implicitly becomes active. Returns `true` when this update
    /// reached the known total (caller should then verify + [`complete`]).
    ///
    /// [`complete`]: DownloadItem::complete
    pub fn record_progress(&mut self, received: u64, now: i64) -> Result<bool, DownloadError> {
        match self.state {
            DownloadState::Queued => self.transition(DownloadState::Active, now)?,
            DownloadState::Active => {}
            other => {
                return Err(DownloadError::InvalidTransition {
                    from: other,
                    to: DownloadState::Active,
                })
            }
        }
        let clamped = match self.total_bytes {
            Some(total) => received.min(total),
            None => received,
        };
        self.received_bytes = self.received_bytes.max(clamped);
        self.updated_at = now;
        Ok(self.is_fully_received())
    }

    /// Learn/revise the total size mid-download (redirect, range reply).
    pub fn set_total_bytes(&mut self, total: Option<u64>) {
        self.total_bytes = total;
        if let Some(total) = total {
            self.received_bytes = self.received_bytes.min(total);
        }
    }

    pub fn is_fully_received(&self) -> bool {
        matches!(self.total_bytes, Some(total) if total > 0 && self.received_bytes >= total)
            || (self.total_bytes == Some(0) && self.state == DownloadState::Completed)
    }

    pub fn remaining_bytes(&self) -> Option<u64> {
        self.total_bytes
            .map(|t| t.saturating_sub(self.received_bytes))
    }

    /// `0.0..=1.0`, or `None` when the total is unknown/zero and the
    /// download has not completed (render an indeterminate bar).
    pub fn progress_fraction(&self) -> Option<f64> {
        if self.state == DownloadState::Completed {
            return Some(1.0);
        }
        match self.total_bytes {
            Some(total) if total > 0 => {
                Some((self.received_bytes as f64 / total as f64).clamp(0.0, 1.0))
            }
            _ => None,
        }
    }

    /// Whole percent `0..=100`, `None` when indeterminate.
    pub fn progress_percent(&self) -> Option<u8> {
        self.progress_fraction().map(|f| (f * 100.0).floor() as u8)
    }

    /// Seconds left at `speed_bps`; `None` when total/speed is unknown.
    pub fn eta_seconds(&self, speed_bps: Option<f64>) -> Option<u64> {
        estimate_eta_seconds(self.remaining_bytes()?, speed_bps?)
    }
}

/// ETA for `remaining` bytes at `speed_bps` (bytes/sec), rounded up so the
/// UI never promises "0s" while bytes remain. `None` for non-positive or
/// non-finite speed.
pub fn estimate_eta_seconds(remaining: u64, speed_bps: f64) -> Option<u64> {
    if remaining == 0 {
        return Some(0);
    }
    if !speed_bps.is_finite() || speed_bps <= 0.0 {
        return None;
    }
    Some((remaining as f64 / speed_bps).ceil() as u64)
}

/// Smoothed download-speed estimator (exponentially weighted moving
/// average over progress callbacks). Feed it `(received_bytes, now_ms)`;
/// it tolerates out-of-order clocks and restarts (byte count rewinding).
#[derive(Clone, Debug, PartialEq)]
pub struct SpeedTracker {
    alpha: f64,
    last_bytes: Option<u64>,
    last_at_ms: i64,
    ewma_bps: Option<f64>,
}

impl Default for SpeedTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl SpeedTracker {
    /// Smoothing factor: higher reacts faster, lower is steadier.
    pub const DEFAULT_ALPHA: f64 = 0.3;

    pub fn new() -> Self {
        Self::with_alpha(Self::DEFAULT_ALPHA)
    }

    pub fn with_alpha(alpha: f64) -> Self {
        Self {
            alpha: if alpha.is_finite() {
                alpha.clamp(0.01, 1.0)
            } else {
                Self::DEFAULT_ALPHA
            },
            last_bytes: None,
            last_at_ms: 0,
            ewma_bps: None,
        }
    }

    /// Observe a progress sample; returns the current smoothed speed in
    /// bytes/sec once at least two usable samples exist.
    pub fn observe(&mut self, received_bytes: u64, now_ms: i64) -> Option<f64> {
        let (last_bytes, last_at) = match self.last_bytes {
            Some(b) => (b, self.last_at_ms),
            None => {
                self.last_bytes = Some(received_bytes);
                self.last_at_ms = now_ms;
                return None;
            }
        };
        if received_bytes < last_bytes {
            // Restart/retry: old samples describe a different transfer.
            self.reset();
            self.last_bytes = Some(received_bytes);
            self.last_at_ms = now_ms;
            return None;
        }
        let dt_ms = now_ms - last_at;
        if dt_ms <= 0 {
            return self.ewma_bps;
        }
        let instant = (received_bytes - last_bytes) as f64 * 1000.0 / dt_ms as f64;
        self.ewma_bps = Some(match self.ewma_bps {
            Some(prev) => self.alpha * instant + (1.0 - self.alpha) * prev,
            None => instant,
        });
        self.last_bytes = Some(received_bytes);
        self.last_at_ms = now_ms;
        self.ewma_bps
    }

    pub fn speed_bps(&self) -> Option<f64> {
        self.ewma_bps
    }

    /// ETA for a download with `remaining` bytes left at the tracked speed.
    pub fn eta_seconds(&self, remaining: u64) -> Option<u64> {
        estimate_eta_seconds(remaining, self.ewma_bps?)
    }

    pub fn reset(&mut self) {
        self.last_bytes = None;
        self.last_at_ms = 0;
        self.ewma_bps = None;
    }
}

/// In-memory download collection for the UI/storage layer: id allocation,
/// lookup, aggregate progress and housekeeping. Persistence is the
/// caller's job (snapshot [`DownloadList::items`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DownloadList {
    items: Vec<DownloadItem>,
    next_id: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DownloadCounts {
    pub queued: usize,
    pub active: usize,
    pub paused: usize,
    pub completed: usize,
    pub failed: usize,
    pub cancelled: usize,
}

impl DownloadCounts {
    pub fn total(&self) -> usize {
        self.queued + self.active + self.paused + self.completed + self.failed + self.cancelled
    }
}

impl DownloadList {
    pub fn new() -> Self {
        Self {
            items: Vec::new(),
            next_id: 1,
        }
    }

    /// Restore from persisted items; id allocation continues past the max.
    pub fn from_items(items: Vec<DownloadItem>) -> Self {
        let next_id = items.iter().map(|i| i.id).max().map(|m| m + 1).unwrap_or(1);
        Self { items, next_id }
    }

    /// Add a queued download, returning its id. The filename is sanitised
    /// and made unique against items already in the list.
    pub fn add(&mut self, url: &str, filename: &str, total_bytes: Option<u64>, now: i64) -> u64 {
        let existing: BTreeSet<String> = self
            .items
            .iter()
            .map(|i| i.filename.to_lowercase())
            .collect();
        let name = unique_filename(&sanitize_filename(filename), &existing);
        let id = self.next_id;
        self.next_id += 1;
        self.items.push(DownloadItem::new(
            id,
            url.to_string(),
            &name,
            total_bytes,
            now,
        ));
        id
    }

    pub fn items(&self) -> &[DownloadItem] {
        &self.items
    }

    /// Newest first, the order a downloads panel renders.
    pub fn iter_newest(&self) -> impl Iterator<Item = &DownloadItem> {
        self.items.iter().rev()
    }

    pub fn get(&self, id: u64) -> Option<&DownloadItem> {
        self.items.iter().find(|i| i.id == id)
    }

    pub fn get_mut(&mut self, id: u64) -> Option<&mut DownloadItem> {
        self.items.iter_mut().find(|i| i.id == id)
    }

    pub fn remove(&mut self, id: u64) -> Option<DownloadItem> {
        let pos = self.items.iter().position(|i| i.id == id)?;
        Some(self.items.remove(pos))
    }

    /// Drop completed/cancelled entries ("clear finished"); failed ones
    /// stay so the user can retry. Returns how many were removed.
    pub fn clear_finished(&mut self) -> usize {
        let before = self.items.len();
        self.items
            .retain(|i| !matches!(i.state, DownloadState::Completed | DownloadState::Cancelled));
        before - self.items.len()
    }

    pub fn counts(&self) -> DownloadCounts {
        let mut c = DownloadCounts::default();
        for item in &self.items {
            match item.state {
                DownloadState::Queued => c.queued += 1,
                DownloadState::Active => c.active += 1,
                DownloadState::Paused => c.paused += 1,
                DownloadState::Completed => c.completed += 1,
                DownloadState::Failed => c.failed += 1,
                DownloadState::Cancelled => c.cancelled += 1,
            }
        }
        c
    }

    pub fn has_active(&self) -> bool {
        self.items.iter().any(|i| i.state.is_active())
    }

    /// Aggregate `0.0..=1.0` over downloads with a known total (taskbar /
    /// panel header bar). `None` when nothing measurable exists.
    pub fn aggregate_progress(&self) -> Option<f64> {
        let (mut received, mut total) = (0u128, 0u128);
        for item in &self.items {
            if let Some(t) = item.total_bytes {
                if t > 0 {
                    received += item.received_bytes.min(t) as u128;
                    total += t as u128;
                }
            }
        }
        if total == 0 {
            None
        } else {
            Some((received as f64 / total as f64).clamp(0.0, 1.0))
        }
    }
}

// ---------------------------------------------------------------------------
// Filename handling
// ---------------------------------------------------------------------------

/// Make an untrusted filename safe to write into a downloads folder:
///
/// - strips any directory part (`../../etc/passwd`, `C:\x\y.exe` -> leaf);
/// - replaces control chars and `<>:"|?*` with `_`;
/// - trims leading/trailing dots and spaces (hidden files, Windows rules);
/// - prefixes Windows reserved device names (`CON`, `PRN`, `COM1`, ...);
/// - caps length at [`MAX_FILENAME_BYTES`] bytes, preserving the extension;
/// - empty results become [`FALLBACK_FILENAME`].
///
/// Unicode (Vietnamese names) is preserved as-is.
pub fn sanitize_filename(name: &str) -> String {
    let leaf = name.rsplit(['/', '\\']).next().unwrap_or("");
    let mut cleaned: String = leaf
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*') {
                '_'
            } else {
                c
            }
        })
        .collect();
    cleaned = cleaned.trim().trim_matches('.').trim().to_string();
    if cleaned.is_empty() {
        return FALLBACK_FILENAME.to_string();
    }
    if is_windows_reserved(split_extension(&cleaned).0) {
        cleaned = format!("_{cleaned}");
    }
    if cleaned.len() > MAX_FILENAME_BYTES {
        cleaned = truncate_preserving_extension(&cleaned, MAX_FILENAME_BYTES);
    }
    let cleaned = cleaned.trim_end_matches(['.', ' ']).to_string();
    if cleaned.is_empty() {
        FALLBACK_FILENAME.to_string()
    } else {
        cleaned
    }
}

fn is_windows_reserved(stem: &str) -> bool {
    let upper = stem.trim().to_ascii_uppercase();
    matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ((upper.starts_with("COM") || upper.starts_with("LPT"))
            && upper.len() == 4
            && upper[3..].chars().all(|c| ('1'..='9').contains(&c)))
}

/// Split `name.ext` into (`name`, `.ext`); a leading dot (`.gitignore`) or
/// trailing dot does not count as an extension.
fn split_extension(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(i) if i > 0 && i + 1 < name.len() && name.len() - i <= 17 => (&name[..i], &name[i..]),
        _ => (name, ""),
    }
}

fn truncate_preserving_extension(name: &str, max_bytes: usize) -> String {
    let (stem, ext) = split_extension(name);
    let budget = max_bytes.saturating_sub(ext.len());
    let mut out = String::new();
    for c in stem.chars() {
        if out.len() + c.len_utf8() > budget {
            break;
        }
        out.push(c);
    }
    if out.is_empty() {
        // Extension alone eats the budget: hard-truncate the whole name.
        for c in name.chars() {
            if out.len() + c.len_utf8() > max_bytes {
                break;
            }
            out.push(c);
        }
        return out;
    }
    out.push_str(ext);
    out
}

/// Chrome-style dedupe: `file.pdf`, `file (1).pdf`, `file (2).pdf`, ...
/// `existing_lowercase` holds already-taken names, lowercased.
pub fn unique_filename(name: &str, existing_lowercase: &BTreeSet<String>) -> String {
    if !existing_lowercase.contains(&name.to_lowercase()) {
        return name.to_string();
    }
    let (stem, ext) = split_extension(name);
    for n in 1.. {
        let candidate = format!("{stem} ({n}){ext}");
        if !existing_lowercase.contains(&candidate.to_lowercase()) {
            return candidate;
        }
    }
    unreachable!("u32 range of suffixes cannot all be taken")
}

/// Derive a filename from a URL's last path segment (percent-decoded,
/// query/fragment stripped). Falls back to [`FALLBACK_FILENAME`].
pub fn filename_from_url(url: &str) -> String {
    let without_fragment = url.split('#').next().unwrap_or("");
    let without_query = without_fragment.split('?').next().unwrap_or("");
    let trimmed = without_query.trim_end_matches('/');
    // A bare host ("https://example.com") is not a filename.
    if let Some(after_scheme) = trimmed.split("://").nth(1) {
        if !after_scheme.contains('/') {
            return FALLBACK_FILENAME.to_string();
        }
    }
    let segment = trimmed.rsplit('/').next().unwrap_or("");
    if segment.is_empty() {
        return FALLBACK_FILENAME.to_string();
    }
    sanitize_filename(&percent_decode(segment))
}

/// Extract the filename from a `Content-Disposition` header value,
/// preferring RFC 5987 `filename*=UTF-8''...` over plain `filename=`.
/// Returns the sanitised name, or `None` when the header carries none.
pub fn filename_from_content_disposition(header: &str) -> Option<String> {
    let lower = header.to_ascii_lowercase();
    if let Some(pos) = lower.find("filename*=") {
        let value = header[pos + "filename*=".len()..]
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .trim_matches('"');
        // charset'lang'percent-encoded
        let encoded = value.rsplit('\'').next().unwrap_or(value);
        let decoded = percent_decode(encoded);
        if !decoded.trim().is_empty() {
            return Some(sanitize_filename(&decoded));
        }
    }
    if let Some(pos) = lower.find("filename=") {
        let rest = header[pos + "filename=".len()..].trim_start();
        let value = if let Some(quoted) = rest.strip_prefix('"') {
            quoted.split('"').next().unwrap_or("")
        } else {
            rest.split(';').next().unwrap_or("").trim()
        };
        if !value.trim().is_empty() {
            return Some(sanitize_filename(value));
        }
    }
    None
}

/// Minimal percent-decoding (`%XX` -> byte, UTF-8 lossy). `+` stays a
/// literal plus, as it should in a path segment.
fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(byte) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(byte);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

// ---------------------------------------------------------------------------
// Human formatting (downloads panel)
// ---------------------------------------------------------------------------

/// `512 B`, `1.5 KB`, `20 MB`, `1.2 GB` (binary units, one decimal max).
pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    let text = format!("{value:.1}");
    let text = text.strip_suffix(".0").unwrap_or(&text);
    format!("{text} {}", UNITS[unit])
}

/// `1.5 MB/s`; `--` when speed is unknown.
pub fn format_speed(speed_bps: Option<f64>) -> String {
    match speed_bps {
        Some(bps) if bps.is_finite() && bps >= 0.0 => format!("{}/s", format_bytes(bps as u64)),
        _ => "--".to_string(),
    }
}

/// `45s`, `3m 05s`, `1h 02m`, `2d 03h`; `--` when unknown.
pub fn format_eta(eta_seconds: Option<u64>) -> String {
    let Some(secs) = eta_seconds else {
        return "--".to_string();
    };
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m {:02}s", secs / 60, secs % 60)
    } else if secs < 86_400 {
        format!("{}h {:02}m", secs / 3600, (secs % 3600) / 60)
    } else {
        format!("{}d {:02}h", secs / 86_400, (secs % 86_400) / 3600)
    }
}

// ===========================================================================
// Shared search scoring (bookmarks + history)
// ===========================================================================

/// Folded whitespace tokens of a query; empty for a blank query.
fn query_tokens(query: &str) -> Vec<String> {
    fold_for_search(query)
        .split_whitespace()
        .map(str::to_string)
        .collect()
}

/// AND-match every token against weighted folded fields. Score rewards
/// title matches over folder over URL, and prefix/word-start hits over
/// mid-word substrings. `None` when any token matches nothing.
fn match_score(tokens: &[String], fields: &[(&str, i64)]) -> Option<i64> {
    let mut total = 0i64;
    for token in tokens {
        let mut best: Option<i64> = None;
        for (field, weight) in fields {
            if let Some(pos) = field.find(token.as_str()) {
                let mut score = *weight;
                if pos == 0 {
                    score += 40;
                } else if field[..pos].ends_with(|c: char| !c.is_alphanumeric()) {
                    score += 20;
                }
                best = Some(best.map_or(score, |b| b.max(score)));
            }
        }
        total += best?;
    }
    Some(total)
}

// ===========================================================================
// Bookmarks (v0.3.3)
// ===========================================================================

/// Normalise a bookmark folder path: `/` and `\` both separate segments,
/// blank/`.`/`..` segments drop out, segments are trimmed.
/// `"  Học tập // Toán / "` -> `"Học tập/Toán"`; root is `""`.
pub fn normalize_folder_path(path: &str) -> String {
    path.split(['/', '\\'])
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "." && *s != "..")
        .collect::<Vec<_>>()
        .join("/")
}

/// Segments of a normalised folder path (`""` -> no segments).
pub fn folder_segments(path: &str) -> Vec<String> {
    let normalized = normalize_folder_path(path);
    if normalized.is_empty() {
        Vec::new()
    } else {
        normalized.split('/').map(str::to_string).collect()
    }
}

/// Parent folder path, `None` for root-level folders and the root itself.
pub fn parent_folder(path: &str) -> Option<String> {
    let normalized = normalize_folder_path(path);
    normalized.rfind('/').map(|i| normalized[..i].to_string())
}

/// True when `path` is `ancestor` or nested under it (root contains all).
pub fn is_in_folder(path: &str, ancestor: &str) -> bool {
    let (path, ancestor) = (normalize_folder_path(path), normalize_folder_path(ancestor));
    ancestor.is_empty() || path == ancestor || path.starts_with(&format!("{ancestor}/"))
}

/// Rewrite a folder path for a folder rename/move: paths inside `old`
/// move under `new`, others return `None` (unchanged). Renaming to root
/// (`new == ""`) lifts children to the top level.
pub fn rebase_folder_path(path: &str, old: &str, new: &str) -> Option<String> {
    let (path, old, new) = (
        normalize_folder_path(path),
        normalize_folder_path(old),
        normalize_folder_path(new),
    );
    if old.is_empty() || !is_in_folder(&path, &old) {
        return None;
    }
    let rest = path[old.len()..].trim_start_matches('/');
    Some(normalize_folder_path(&format!("{new}/{rest}")))
}

/// One node of the bookmark folder tree. The root node has empty
/// `name`/`path` and holds root-level bookmarks.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BookmarkTreeNode {
    pub name: String,
    /// Full normalised path (`""` for root, `"Học tập/Toán"` nested).
    pub path: String,
    pub bookmarks: Vec<Bookmark>,
    pub children: Vec<BookmarkTreeNode>,
}

impl BookmarkTreeNode {
    fn new(name: String, path: String) -> Self {
        Self {
            name,
            path,
            bookmarks: Vec::new(),
            children: Vec::new(),
        }
    }

    /// Bookmarks in this folder and every subfolder.
    pub fn total_bookmarks(&self) -> usize {
        self.bookmarks.len()
            + self
                .children
                .iter()
                .map(Self::total_bookmarks)
                .sum::<usize>()
    }

    /// Every folder path in the tree (excluding root), depth-first in
    /// display order — for a "move to folder" picker.
    pub fn folder_paths(&self) -> Vec<String> {
        let mut out = Vec::new();
        for child in &self.children {
            out.push(child.path.clone());
            out.extend(child.folder_paths());
        }
        out
    }

    /// Look up a folder by path (input is normalised first).
    pub fn find_folder(&self, path: &str) -> Option<&BookmarkTreeNode> {
        let target = normalize_folder_path(path);
        if target.is_empty() {
            return Some(self);
        }
        let mut node = self;
        for segment in target.split('/') {
            node = node.children.iter().find(|c| c.name == segment)?;
        }
        Some(node)
    }

    fn sort_recursive(&mut self) {
        self.children.sort_by(|a, b| {
            fold_for_search(&a.name)
                .cmp(&fold_for_search(&b.name))
                .then(a.name.cmp(&b.name))
        });
        self.bookmarks.sort_by(|a, b| {
            fold_for_search(&a.title)
                .cmp(&fold_for_search(&b.title))
                .then(b.added_at.cmp(&a.added_at))
                .then(a.id.cmp(&b.id))
        });
        for child in &mut self.children {
            child.sort_recursive();
        }
    }
}

/// Build the folder tree from flat bookmark rows. Folders sort
/// alphabetically (diacritic-folded), bookmarks by title then newest.
/// Folder paths are normalised, so `"A//B"` and `"A/B"` merge.
pub fn build_bookmark_tree(bookmarks: &[Bookmark]) -> BookmarkTreeNode {
    let mut root = BookmarkTreeNode::default();
    for bookmark in bookmarks {
        let segments = folder_segments(&bookmark.folder);
        insert_bookmark(&mut root, &segments, bookmark.clone());
    }
    root.sort_recursive();
    root
}

fn insert_bookmark(node: &mut BookmarkTreeNode, segments: &[String], bookmark: Bookmark) {
    let Some((head, rest)) = segments.split_first() else {
        node.bookmarks.push(bookmark);
        return;
    };
    let child_path = if node.path.is_empty() {
        head.clone()
    } else {
        format!("{}/{head}", node.path)
    };
    let pos = match node.children.iter().position(|c| c.name == *head) {
        Some(pos) => pos,
        None => {
            node.children
                .push(BookmarkTreeNode::new(head.clone(), child_path));
            node.children.len() - 1
        }
    };
    insert_bookmark(&mut node.children[pos], rest, bookmark);
}

/// Bookmarks directly in each folder (root `""` first, then alphabetical).
/// Only folders holding at least one bookmark appear; use
/// [`build_bookmark_tree`] when empty intermediate folders matter.
#[derive(Clone, Debug, PartialEq)]
pub struct BookmarkFolderGroup<'a> {
    pub folder: String,
    pub bookmarks: Vec<&'a Bookmark>,
}

pub fn group_bookmarks_by_folder(bookmarks: &[Bookmark]) -> Vec<BookmarkFolderGroup<'_>> {
    let mut map: BTreeMap<String, Vec<&Bookmark>> = BTreeMap::new();
    for bookmark in bookmarks {
        map.entry(normalize_folder_path(&bookmark.folder))
            .or_default()
            .push(bookmark);
    }
    let mut groups: Vec<BookmarkFolderGroup<'_>> = map
        .into_iter()
        .map(|(folder, mut items)| {
            items.sort_by(|a, b| b.added_at.cmp(&a.added_at).then(a.id.cmp(&b.id)));
            BookmarkFolderGroup {
                folder,
                bookmarks: items,
            }
        })
        .collect();
    groups.sort_by(|a, b| match (a.folder.is_empty(), b.folder.is_empty()) {
        (true, false) => std::cmp::Ordering::Less,
        (false, true) => std::cmp::Ordering::Greater,
        _ => fold_for_search(&a.folder).cmp(&fold_for_search(&b.folder)),
    });
    groups
}

/// Ranked, diacritic-insensitive bookmark search over title, folder and
/// URL. Every query token must match somewhere (AND). A blank query
/// returns everything, newest first. `limit == 0` means unlimited.
pub fn search_bookmarks<'a>(
    bookmarks: &'a [Bookmark],
    query: &str,
    limit: usize,
) -> Vec<&'a Bookmark> {
    let tokens = query_tokens(query);
    let mut scored: Vec<(i64, &Bookmark)> = bookmarks
        .iter()
        .filter_map(|b| {
            if tokens.is_empty() {
                return Some((0, b));
            }
            let title = fold_for_search(&b.title);
            let folder = fold_for_search(&b.folder);
            let url = fold_for_search(&b.url);
            match_score(&tokens, &[(&title, 100), (&folder, 50), (&url, 30)]).map(|s| (s, b))
        })
        .collect();
    scored.sort_by(|(sa, a), (sb, b)| {
        sb.cmp(sa)
            .then(b.added_at.cmp(&a.added_at))
            .then(a.id.cmp(&b.id))
    });
    let mut out: Vec<&Bookmark> = scored.into_iter().map(|(_, b)| b).collect();
    if limit > 0 {
        out.truncate(limit);
    }
    out
}

/// URLs bookmarked more than once (exact match), for a cleanup hint.
pub fn duplicate_bookmark_urls(bookmarks: &[Bookmark]) -> Vec<String> {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for b in bookmarks {
        *counts.entry(b.url.as_str()).or_default() += 1;
    }
    counts
        .into_iter()
        .filter(|(_, n)| *n > 1)
        .map(|(url, _)| url.to_string())
        .collect()
}

// ===========================================================================
// History (v0.3.4)
// ===========================================================================

const SECONDS_PER_DAY: i64 = 86_400;

/// Local day index for a Unix timestamp given the viewer's UTC offset in
/// minutes (Vietnam: `420`). Floor division keeps pre-1970/negative
/// offsets correct.
pub fn local_day_index(unix_seconds: i64, tz_offset_minutes: i32) -> i64 {
    (unix_seconds + tz_offset_minutes as i64 * 60).div_euclid(SECONDS_PER_DAY)
}

/// Unix second at which the local day containing `unix_seconds` starts.
pub fn local_day_start(unix_seconds: i64, tz_offset_minutes: i32) -> i64 {
    local_day_index(unix_seconds, tz_offset_minutes) * SECONDS_PER_DAY
        - tz_offset_minutes as i64 * 60
}

/// Relative age bucket for the history page's section headers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HistoryBucket {
    Today,
    Yesterday,
    /// 2..=6 days ago.
    ThisWeek,
    /// 7..=29 days ago.
    ThisMonth,
    Older,
}

impl HistoryBucket {
    pub const ALL: [HistoryBucket; 5] = [
        Self::Today,
        Self::Yesterday,
        Self::ThisWeek,
        Self::ThisMonth,
        Self::Older,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Today => "today",
            Self::Yesterday => "yesterday",
            Self::ThisWeek => "this_week",
            Self::ThisMonth => "this_month",
            Self::Older => "older",
        }
    }

    /// Vietnamese section header.
    pub fn label(self) -> &'static str {
        match self {
            Self::Today => "Hôm nay",
            Self::Yesterday => "Hôm qua",
            Self::ThisWeek => "Tuần này",
            Self::ThisMonth => "Tháng này",
            Self::Older => "Cũ hơn",
        }
    }

    /// Bucket for `visited_at` relative to `now` in the viewer's timezone.
    /// Future timestamps (clock skew, imports) count as today.
    pub fn of(visited_at: i64, now: i64, tz_offset_minutes: i32) -> Self {
        let days_ago = local_day_index(now, tz_offset_minutes)
            - local_day_index(visited_at, tz_offset_minutes);
        match days_ago {
            i64::MIN..=0 => Self::Today,
            1 => Self::Yesterday,
            2..=6 => Self::ThisWeek,
            7..=29 => Self::ThisMonth,
            _ => Self::Older,
        }
    }
}

/// One non-empty history section, entries newest first.
#[derive(Clone, Debug, PartialEq)]
pub struct HistoryGroup<'a> {
    pub bucket: HistoryBucket,
    pub entries: Vec<&'a HistoryEntry>,
}

/// Group history into Today/Yesterday/This week/This month/Older
/// sections (empty sections omitted), entries newest first.
pub fn group_history<'a>(
    entries: &'a [HistoryEntry],
    now: i64,
    tz_offset_minutes: i32,
) -> Vec<HistoryGroup<'a>> {
    let mut buckets: BTreeMap<usize, Vec<&HistoryEntry>> = BTreeMap::new();
    for entry in entries {
        let bucket = HistoryBucket::of(entry.visited_at, now, tz_offset_minutes);
        let idx = HistoryBucket::ALL
            .iter()
            .position(|b| *b == bucket)
            .unwrap_or(4);
        buckets.entry(idx).or_default().push(entry);
    }
    buckets
        .into_iter()
        .map(|(idx, mut items)| {
            sort_history_newest(&mut items);
            HistoryGroup {
                bucket: HistoryBucket::ALL[idx],
                entries: items,
            }
        })
        .collect()
}

/// One local calendar day of history.
#[derive(Clone, Debug, PartialEq)]
pub struct HistoryDayGroup<'a> {
    /// Unix second of local midnight starting this day.
    pub day_start: i64,
    pub entries: Vec<&'a HistoryEntry>,
}

/// Group history by local calendar day, newest day first, entries newest
/// first — for a date-headed history page.
pub fn group_history_by_day<'a>(
    entries: &'a [HistoryEntry],
    tz_offset_minutes: i32,
) -> Vec<HistoryDayGroup<'a>> {
    let mut map: BTreeMap<i64, Vec<&HistoryEntry>> = BTreeMap::new();
    for entry in entries {
        map.entry(local_day_start(entry.visited_at, tz_offset_minutes))
            .or_default()
            .push(entry);
    }
    map.into_iter()
        .rev()
        .map(|(day_start, mut items)| {
            sort_history_newest(&mut items);
            HistoryDayGroup {
                day_start,
                entries: items,
            }
        })
        .collect()
}

/// History collapsed by host, for "most visited sites" style views.
#[derive(Clone, Debug, PartialEq)]
pub struct HistoryHostGroup<'a> {
    /// Lowercase host, or `""` when the URL has none (internal pages).
    pub host: String,
    pub entries: Vec<&'a HistoryEntry>,
    pub total_visits: i64,
    pub last_visited_at: i64,
}

/// Group by host, most recently visited host first.
pub fn group_history_by_host<'a>(entries: &'a [HistoryEntry]) -> Vec<HistoryHostGroup<'a>> {
    let mut map: BTreeMap<String, Vec<&HistoryEntry>> = BTreeMap::new();
    for entry in entries {
        map.entry(host_of(&entry.url).unwrap_or_default())
            .or_default()
            .push(entry);
    }
    let mut groups: Vec<HistoryHostGroup<'a>> = map
        .into_iter()
        .map(|(host, mut items)| {
            sort_history_newest(&mut items);
            HistoryHostGroup {
                total_visits: items.iter().map(|e| e.visit_count.max(0)).sum(),
                last_visited_at: items.iter().map(|e| e.visited_at).max().unwrap_or(0),
                host,
                entries: items,
            }
        })
        .collect();
    groups.sort_by(|a, b| {
        b.last_visited_at
            .cmp(&a.last_visited_at)
            .then(a.host.cmp(&b.host))
    });
    groups
}

fn sort_history_newest(entries: &mut [&HistoryEntry]) {
    entries.sort_by(|a, b| b.visited_at.cmp(&a.visited_at).then(a.id.cmp(&b.id)));
}

/// Ranked, diacritic-insensitive history search over title and URL, with
/// a small frecency boost from `visit_count`. A blank query returns
/// everything, newest first. `limit == 0` means unlimited.
pub fn search_history<'a>(
    entries: &'a [HistoryEntry],
    query: &str,
    limit: usize,
) -> Vec<&'a HistoryEntry> {
    let tokens = query_tokens(query);
    let mut scored: Vec<(i64, &HistoryEntry)> = entries
        .iter()
        .filter_map(|e| {
            if tokens.is_empty() {
                return Some((0, e));
            }
            let title = fold_for_search(&e.title);
            let url = fold_for_search(&e.url);
            match_score(&tokens, &[(&title, 100), (&url, 30)])
                .map(|s| (s + e.visit_count.clamp(0, 20), e))
        })
        .collect();
    scored.sort_by(|(sa, a), (sb, b)| {
        sb.cmp(sa)
            .then(b.visited_at.cmp(&a.visited_at))
            .then(a.id.cmp(&b.id))
    });
    let mut out: Vec<&HistoryEntry> = scored.into_iter().map(|(_, e)| e).collect();
    if limit > 0 {
        out.truncate(limit);
    }
    out
}

/// Most-visited entries (visit count, then recency) — new-tab shortcuts.
pub fn top_history_sites(entries: &[HistoryEntry], limit: usize) -> Vec<&HistoryEntry> {
    let mut sorted: Vec<&HistoryEntry> = entries.iter().collect();
    sorted.sort_by(|a, b| {
        b.visit_count
            .cmp(&a.visit_count)
            .then(b.visited_at.cmp(&a.visited_at))
            .then(a.id.cmp(&b.id))
    });
    if limit > 0 {
        sorted.truncate(limit);
    }
    sorted
}

// ===========================================================================
// Tests
// ===========================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn bookmark(id: i64, url: &str, title: &str, folder: &str, added_at: i64) -> Bookmark {
        Bookmark {
            id,
            url: url.to_string(),
            title: title.to_string(),
            folder: folder.to_string(),
            added_at,
            source: "local".to_string(),
        }
    }

    fn history(id: i64, url: &str, title: &str, visited_at: i64, visit_count: i64) -> HistoryEntry {
        HistoryEntry {
            id,
            url: url.to_string(),
            title: title.to_string(),
            visited_at,
            visit_count,
            source: "local".to_string(),
        }
    }

    // ---------------------------------------------------------- downloads

    #[test]
    fn download_state_roundtrips_and_labels() {
        for state in [
            DownloadState::Queued,
            DownloadState::Active,
            DownloadState::Paused,
            DownloadState::Completed,
            DownloadState::Failed,
            DownloadState::Cancelled,
        ] {
            assert_eq!(DownloadState::from_str(state.as_str()), Some(state));
            assert!(!state.label().is_empty());
        }
        assert_eq!(
            DownloadState::from_str("downloading"),
            Some(DownloadState::Active)
        );
        assert_eq!(DownloadState::from_str("bogus"), None);
        assert!(DownloadState::Completed.is_terminal());
        assert!(!DownloadState::Paused.is_terminal());
        assert!(DownloadState::Failed.can_retry());
        assert!(!DownloadState::Completed.can_retry());
    }

    #[test]
    fn download_lifecycle_happy_path_and_progress() {
        let mut item = DownloadItem::new(1, "https://x.example/f.zip", "f.zip", Some(1000), 10);
        assert_eq!(item.state, DownloadState::Queued);
        assert_eq!(item.progress_percent(), Some(0));
        assert!(!item.record_progress(250, 11).unwrap());
        assert_eq!(item.state, DownloadState::Active, "bytes imply active");
        assert_eq!(item.progress_fraction(), Some(0.25));
        assert_eq!(item.remaining_bytes(), Some(750));
        item.pause(12).unwrap();
        assert!(
            item.record_progress(300, 13).is_err(),
            "paused rejects progress"
        );
        item.resume(14).unwrap();
        assert!(item.record_progress(1000, 15).unwrap(), "reached total");
        item.complete(16).unwrap();
        assert_eq!(item.progress_percent(), Some(100));
        assert_eq!(item.completed_at, Some(16));
        assert!(item.pause(17).is_err(), "completed is terminal");
        assert!(item.retry(18).is_err(), "completed cannot retry in place");
    }

    #[test]
    fn download_progress_is_monotonic_and_clamped() {
        let mut item = DownloadItem::new(1, "https://x.example/f", "f", Some(100), 0);
        item.record_progress(80, 1).unwrap();
        item.record_progress(40, 2).unwrap();
        assert_eq!(item.received_bytes, 80, "stale callback must not rewind");
        item.record_progress(10_000, 3).unwrap();
        assert_eq!(item.received_bytes, 100, "clamped to total");
    }

    #[test]
    fn download_unknown_total_is_indeterminate() {
        let mut item = DownloadItem::new(1, "https://x.example/f", "f", None, 0);
        item.record_progress(12345, 1).unwrap();
        assert_eq!(item.progress_fraction(), None);
        assert_eq!(item.progress_percent(), None);
        assert_eq!(item.remaining_bytes(), None);
        assert_eq!(item.eta_seconds(Some(1000.0)), None);
        item.complete(2).unwrap();
        assert_eq!(item.progress_fraction(), Some(1.0));
    }

    #[test]
    fn download_fail_and_retry_resets() {
        let mut item = DownloadItem::new(1, "https://x.example/f", "f", Some(100), 0);
        item.record_progress(50, 1).unwrap();
        item.fail("mất mạng", 2).unwrap();
        assert_eq!(item.error.as_deref(), Some("mất mạng"));
        item.retry(3).unwrap();
        assert_eq!(item.state, DownloadState::Queued);
        assert_eq!(item.received_bytes, 0);
        assert_eq!(item.error, None);
        item.cancel(4).unwrap();
        assert!(item.start(5).is_err(), "cancelled must retry via queue");
        item.retry(6).unwrap();
        item.start(7).unwrap();
    }

    #[test]
    fn speed_tracker_ewma_and_eta() {
        let mut tracker = SpeedTracker::new();
        assert_eq!(tracker.observe(0, 0), None, "first sample is a baseline");
        assert_eq!(tracker.observe(1000, 1000), Some(1000.0));
        // Instant 2000 B/s blended at alpha 0.3 -> 1300 B/s.
        let speed = tracker.observe(3000, 2000).unwrap();
        assert!((speed - 1300.0).abs() < 0.001, "got {speed}");
        assert_eq!(tracker.eta_seconds(2600), Some(2));
        // Same/backwards clock: no new information, keep last speed.
        assert_eq!(tracker.observe(3000, 2000), Some(speed));
        assert_eq!(tracker.observe(3000, 1500), Some(speed));
        // Byte count rewound (restart): tracker resets.
        assert_eq!(tracker.observe(10, 3000), None);
        assert_eq!(tracker.speed_bps(), None);
    }

    #[test]
    fn eta_edge_cases() {
        assert_eq!(estimate_eta_seconds(0, 0.0), Some(0));
        assert_eq!(estimate_eta_seconds(100, 0.0), None);
        assert_eq!(estimate_eta_seconds(100, -5.0), None);
        assert_eq!(estimate_eta_seconds(100, f64::NAN), None);
        assert_eq!(estimate_eta_seconds(101, 100.0), Some(2), "rounds up");
    }

    #[test]
    fn sanitize_filename_blocks_traversal_and_illegal_chars() {
        assert_eq!(sanitize_filename("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_filename(r"C:\Users\x\evil.exe"), "evil.exe");
        assert_eq!(sanitize_filename("a/b:c?.pdf"), "b_c_.pdf");
        assert_eq!(sanitize_filename("  report .pdf "), "report .pdf");
        assert_eq!(sanitize_filename("..."), FALLBACK_FILENAME);
        assert_eq!(sanitize_filename(""), FALLBACK_FILENAME);
        assert_eq!(sanitize_filename(".hidden"), "hidden");
        assert_eq!(
            sanitize_filename("tài liệu ôn thi.pdf"),
            "tài liệu ôn thi.pdf"
        );
        assert_eq!(sanitize_filename("name..."), "name");
        assert_eq!(sanitize_filename("a\u{0007}b.txt"), "a_b.txt");
    }

    #[test]
    fn sanitize_filename_reserved_and_length() {
        assert_eq!(sanitize_filename("CON.txt"), "_CON.txt");
        assert_eq!(sanitize_filename("com1"), "_com1");
        assert_eq!(sanitize_filename("console.txt"), "console.txt");
        let long = format!("{}.pdf", "a".repeat(300));
        let out = sanitize_filename(&long);
        assert!(out.len() <= MAX_FILENAME_BYTES, "len {}", out.len());
        assert!(out.ends_with(".pdf"), "extension preserved: {out}");
        let long_vn = format!("{}.txt", "ế".repeat(200));
        let out = sanitize_filename(&long_vn);
        assert!(out.len() <= MAX_FILENAME_BYTES);
        assert!(out.ends_with(".txt"));
    }

    #[test]
    fn unique_filename_chrome_style() {
        let mut existing: BTreeSet<String> = ["file.pdf".to_string()].into_iter().collect();
        assert_eq!(unique_filename("file.pdf", &existing), "file (1).pdf");
        existing.insert("file (1).pdf".to_string());
        assert_eq!(unique_filename("FILE.PDF", &existing), "FILE (2).PDF");
        assert_eq!(unique_filename("other", &existing), "other");
        existing.insert("other".to_string());
        assert_eq!(unique_filename("other", &existing), "other (1)");
    }

    #[test]
    fn filename_from_url_decodes_and_falls_back() {
        assert_eq!(
            filename_from_url("https://example.com/files/t%C3%A0i%20li%E1%BB%87u.pdf?dl=1#x"),
            "tài liệu.pdf"
        );
        assert_eq!(filename_from_url("https://example.com/"), FALLBACK_FILENAME);
        assert_eq!(filename_from_url("https://example.com"), FALLBACK_FILENAME);
        assert_eq!(filename_from_url("https://example.com/a/b.zip/"), "b.zip");
    }

    #[test]
    fn filename_from_content_disposition_prefers_rfc5987() {
        assert_eq!(
            filename_from_content_disposition(
                "attachment; filename=\"fallback.pdf\"; filename*=UTF-8''t%C3%A0i%20li%E1%BB%87u.pdf"
            )
            .as_deref(),
            Some("tài liệu.pdf")
        );
        assert_eq!(
            filename_from_content_disposition("attachment; filename=\"a;b.pdf\"").as_deref(),
            Some("a;b.pdf")
        );
        assert_eq!(
            filename_from_content_disposition("attachment; filename=plain.zip").as_deref(),
            Some("plain.zip")
        );
        assert_eq!(filename_from_content_disposition("inline"), None);
        assert_eq!(
            filename_from_content_disposition("attachment; filename=\"../../evil.sh\"").as_deref(),
            Some("evil.sh")
        );
    }

    #[test]
    fn download_list_ids_counts_and_aggregate() {
        let mut list = DownloadList::new();
        let a = list.add("https://x.example/f.pdf", "f.pdf", Some(100), 1);
        let b = list.add("https://x.example/f.pdf", "f.pdf", Some(300), 2);
        assert_ne!(a, b);
        assert_eq!(
            list.get(b).unwrap().filename,
            "f (1).pdf",
            "deduped in list"
        );
        list.get_mut(a).unwrap().record_progress(100, 3).unwrap();
        list.get_mut(a).unwrap().complete(4).unwrap();
        list.get_mut(b).unwrap().record_progress(150, 5).unwrap();
        assert_eq!(list.aggregate_progress(), Some(250.0 / 400.0));
        let counts = list.counts();
        assert_eq!((counts.completed, counts.active, counts.total()), (1, 1, 2));
        assert!(list.has_active());
        assert_eq!(list.clear_finished(), 1);
        assert_eq!(list.items().len(), 1);
        // Restored lists continue id allocation past existing ids.
        let restored = DownloadList::from_items(list.items().to_vec());
        let mut restored = restored;
        let c = restored.add("https://x.example/g", "g", None, 6);
        assert!(c > b);
        assert_eq!(restored.iter_newest().next().unwrap().id, c);
        assert!(restored.remove(c).is_some());
        assert!(restored.remove(c).is_none());
    }

    #[test]
    fn formatting_helpers() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(1536), "1.5 KB");
        assert_eq!(format_bytes(20 * 1024 * 1024), "20 MB");
        assert_eq!(format_speed(Some(1536.0)), "1.5 KB/s");
        assert_eq!(format_speed(None), "--");
        assert_eq!(format_eta(Some(45)), "45s");
        assert_eq!(format_eta(Some(185)), "3m 05s");
        assert_eq!(format_eta(Some(3720)), "1h 02m");
        assert_eq!(format_eta(None), "--");
    }

    // ---------------------------------------------------------- bookmarks

    #[test]
    fn folder_path_normalisation() {
        assert_eq!(
            normalize_folder_path("  Học tập // Toán / "),
            "Học tập/Toán"
        );
        assert_eq!(normalize_folder_path(r"A\B\..\C"), "A/B/C");
        assert_eq!(normalize_folder_path(""), "");
        assert_eq!(normalize_folder_path("///"), "");
        assert_eq!(folder_segments("A/B"), vec!["A", "B"]);
        assert!(folder_segments("").is_empty());
        assert_eq!(parent_folder("A/B/C").as_deref(), Some("A/B"));
        assert_eq!(parent_folder("A"), None);
        assert!(is_in_folder("A/B", "A"));
        assert!(is_in_folder("A/B", ""));
        assert!(!is_in_folder("AB", "A"), "prefix is not containment");
    }

    #[test]
    fn rebase_folder_path_for_rename() {
        assert_eq!(
            rebase_folder_path("Học/Toán", "Học", "Trường").as_deref(),
            Some("Trường/Toán")
        );
        assert_eq!(rebase_folder_path("Học", "Học", "").as_deref(), Some(""));
        assert_eq!(rebase_folder_path("Khác/Toán", "Học", "Trường"), None);
        assert_eq!(
            rebase_folder_path("Học", "", "Trường"),
            None,
            "root cannot rename"
        );
    }

    #[test]
    fn bookmark_tree_builds_sorts_and_finds() {
        let marks = vec![
            bookmark(1, "https://a.example/", "Zebra", "", 10),
            bookmark(2, "https://b.example/", "Toán 11", "Học tập/Toán", 20),
            bookmark(3, "https://c.example/", "Địa lý", "Học tập", 30),
            bookmark(4, "https://d.example/", "Âm nhạc", "Giải trí", 40),
            bookmark(5, "https://e.example/", "Hình học", "Học tập//Toán", 50),
        ];
        let tree = build_bookmark_tree(&marks);
        assert_eq!(tree.total_bookmarks(), 5);
        assert_eq!(tree.bookmarks.len(), 1);
        let top: Vec<&str> = tree.children.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(top, vec!["Giải trí", "Học tập"], "folded alphabetical");
        let toan = tree.find_folder("Học tập/Toán").unwrap();
        assert_eq!(toan.path, "Học tập/Toán");
        let titles: Vec<&str> = toan.bookmarks.iter().map(|b| b.title.as_str()).collect();
        assert_eq!(titles, vec!["Hình học", "Toán 11"]);
        assert_eq!(
            tree.folder_paths(),
            vec!["Giải trí", "Học tập", "Học tập/Toán"]
        );
        assert!(tree.find_folder("Không có").is_none());
        assert!(tree.find_folder("").is_some(), "root lookup");
    }

    #[test]
    fn bookmark_grouping_root_first() {
        let marks = vec![
            bookmark(1, "https://a.example/", "A", "Zeta", 10),
            bookmark(2, "https://b.example/", "B", "", 20),
            bookmark(3, "https://c.example/", "C", "Alpha", 30),
            bookmark(4, "https://d.example/", "D", "Zeta", 40),
        ];
        let groups = group_bookmarks_by_folder(&marks);
        let folders: Vec<&str> = groups.iter().map(|g| g.folder.as_str()).collect();
        assert_eq!(folders, vec!["", "Alpha", "Zeta"]);
        assert_eq!(groups[2].bookmarks[0].id, 4, "newest first in folder");
    }

    #[test]
    fn bookmark_search_folds_diacritics_and_ranks() {
        let marks = vec![
            bookmark(1, "https://toan.example/", "Tài liệu Toán", "Học tập", 10),
            bookmark(2, "https://example.com/toan", "Trang khác", "", 99),
            bookmark(3, "https://van.example/", "Văn học", "Học tập", 50),
        ];
        let hits = search_bookmarks(&marks, "tai lieu toan", 0);
        assert_eq!(hits.len(), 1, "AND across tokens, folded");
        assert_eq!(hits[0].id, 1);
        let hits = search_bookmarks(&marks, "toan", 0);
        assert_eq!(hits[0].id, 1, "title beats URL-only match");
        let hits = search_bookmarks(&marks, "hoc tap", 0);
        assert_eq!(hits.len(), 2, "folder matches");
        assert_eq!(
            search_bookmarks(&marks, "", 0)[0].id,
            2,
            "blank = newest first"
        );
        assert_eq!(search_bookmarks(&marks, "", 1).len(), 1, "limit applies");
        assert!(search_bookmarks(&marks, "khong co", 0).is_empty());
    }

    #[test]
    fn duplicate_bookmark_detection() {
        let marks = vec![
            bookmark(1, "https://a.example/", "A", "", 1),
            bookmark(2, "https://a.example/", "A2", "F", 2),
            bookmark(3, "https://b.example/", "B", "", 3),
        ];
        assert_eq!(duplicate_bookmark_urls(&marks), vec!["https://a.example/"]);
    }

    // ------------------------------------------------------------ history

    /// Arbitrary midday anchor; only relative day maths matters.
    const NOW: i64 = 1_767_258_000;
    const VN: i32 = 420;

    #[test]
    fn history_buckets_by_local_day() {
        let day = SECONDS_PER_DAY;
        assert_eq!(HistoryBucket::of(NOW, NOW, VN), HistoryBucket::Today);
        assert_eq!(
            HistoryBucket::of(NOW + day, NOW, VN),
            HistoryBucket::Today,
            "future = today"
        );
        assert_eq!(
            HistoryBucket::of(NOW - day, NOW, VN),
            HistoryBucket::Yesterday
        );
        assert_eq!(
            HistoryBucket::of(NOW - 3 * day, NOW, VN),
            HistoryBucket::ThisWeek
        );
        assert_eq!(
            HistoryBucket::of(NOW - 10 * day, NOW, VN),
            HistoryBucket::ThisMonth
        );
        assert_eq!(
            HistoryBucket::of(NOW - 60 * day, NOW, VN),
            HistoryBucket::Older
        );
        assert_eq!(HistoryBucket::Today.label(), "Hôm nay");
    }

    #[test]
    fn history_grouping_sections_and_order() {
        let day = SECONDS_PER_DAY;
        let entries = vec![
            history(1, "https://old.example/", "Cũ", NOW - 90 * day, 1),
            history(2, "https://a.example/", "Sáng nay", NOW - 3600, 2),
            history(3, "https://b.example/", "Vừa xong", NOW - 60, 1),
            history(4, "https://c.example/", "Hôm qua", NOW - day, 1),
        ];
        let groups = group_history(&entries, NOW, VN);
        let buckets: Vec<HistoryBucket> = groups.iter().map(|g| g.bucket).collect();
        assert_eq!(
            buckets,
            vec![
                HistoryBucket::Today,
                HistoryBucket::Yesterday,
                HistoryBucket::Older
            ],
            "empty sections omitted"
        );
        assert_eq!(groups[0].entries[0].id, 3, "newest first");
        assert!(group_history(&[], NOW, VN).is_empty());
    }

    #[test]
    fn history_grouping_by_day_and_host() {
        let day = SECONDS_PER_DAY;
        let entries = vec![
            history(1, "https://www.youtube.com/watch?v=1", "Video", NOW, 5),
            history(
                2,
                "https://www.youtube.com/watch?v=2",
                "Video 2",
                NOW - 60,
                3,
            ),
            history(3, "https://github.com/x/y", "Repo", NOW - day, 2),
        ];
        let days = group_history_by_day(&entries, VN);
        assert_eq!(days.len(), 2);
        assert!(days[0].day_start > days[1].day_start, "newest day first");
        assert_eq!(days[0].entries.len(), 2);
        assert_eq!(local_day_start(NOW, VN), days[0].day_start);

        let hosts = group_history_by_host(&entries);
        assert_eq!(hosts[0].host, "www.youtube.com");
        assert_eq!(hosts[0].total_visits, 8);
        assert_eq!(hosts[0].entries.len(), 2);
        assert_eq!(hosts[1].host, "github.com");
    }

    #[test]
    fn history_search_folds_ranks_and_limits() {
        let entries = vec![
            history(1, "https://example.com/", "Đóng tab nhanh", NOW, 1),
            history(2, "https://dong.example/", "Trang khác", NOW + 100, 1),
            history(3, "https://example.com/dong", "Khác nữa", NOW + 200, 50),
        ];
        let hits = search_history(&entries, "dong tab", 0);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].id, 1, "folded title AND-match");
        let hits = search_history(&entries, "dong", 0);
        assert_eq!(hits[0].id, 1, "title prefix beats url+frecency");
        assert_eq!(search_history(&entries, "", 2).len(), 2);
        assert_eq!(search_history(&entries, "", 0)[0].id, 3, "blank = newest");
    }

    #[test]
    fn top_history_sites_by_visits() {
        let entries = vec![
            history(1, "https://a.example/", "A", NOW, 2),
            history(2, "https://b.example/", "B", NOW - 100, 9),
            history(3, "https://c.example/", "C", NOW + 100, 9),
        ];
        let top = top_history_sites(&entries, 2);
        assert_eq!(top.iter().map(|e| e.id).collect::<Vec<_>>(), vec![3, 2]);
    }
}
