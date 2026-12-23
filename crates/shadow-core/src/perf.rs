//! Performance core: tab RAM measurement/estimation, renderer budget and
//! LRU discard planning. Pure logic only — no `/proc` reads, no GTK, no
//! engine calls. The UI/engine layer reads the text (or PIDs) and feeds it
//! here, exactly like [`crate::palette`] receives RAM as a plain field.
//!
//! Design rules that shape this module:
//!
//! - **PSS over RSS.** Summed RSS double-counts shared pages (every CEF
//!   renderer maps the same `libcef.so`), so totals and per-tab numbers
//!   prefer PSS from `/proc/<pid>/smaps_rollup` and only fall back to RSS,
//!   always labelled with their [`RamSource`] so the UI never presents an
//!   estimate as a measurement.
//! - **A shared renderer frees nothing until its last tab goes.** Discarding
//!   one of three tabs sharing a CEF renderer process releases ~0 bytes and
//!   does not reduce the renderer count. The discard planner accounts for
//!   this instead of crediting each tab with `pss / n` of freed RAM.
//! - **Hard ceilings are a product promise, not a suggestion.** Whatever the
//!   machine's RAM, the budget never exceeds the settings ceilings
//!   (<= 4 awake background tabs, <= 2 CEF renderers; see
//!   [`crate::settings`]). A 32 GiB machine gets the same caps as the
//!   10 GiB target machine — only the RAM soft/hard watermarks scale.
//! - **Protected tabs are never discarded**, even under hard pressure:
//!   active/visible (split pane), pinned, audible, keep-awake and
//!   unsaved-form tabs. If they alone bust the budget the plan says so
//!   (`still_over_*`) instead of silently breaking the promise.
//! - **Hysteresis.** Crossing the soft watermark alone does not discard
//!   anything; it takes idle expiry, a count cap, or real system pressure.
//!   That stops discard/restore thrashing around one threshold.

use serde::{Deserialize, Serialize};

use crate::engine::EngineKind;
use crate::settings::{MAX_AWAKE_BACKGROUND, MAX_CEF_RENDERER_LIMIT};
use crate::tab::{TabId, TabStatus};

pub const KIB: u64 = 1024;
pub const MIB: u64 = 1024 * KIB;
pub const GIB: u64 = 1024 * MIB;

/// Cold-start per-renderer RAM priors, used only until real PSS samples are
/// observed (see [`RamEstimator`]). These are deliberately rough starting
/// points to be calibrated against QA baselines on the target machine
/// (i3-4350 / 10 GiB) — they are estimates, never measurements, and every
/// number derived from them carries [`RamSource::EnginePrior`].
pub const SERVO_PRIOR_BYTES: u64 = 48 * MIB;
pub const WEBKIT_PRIOR_BYTES: u64 = 96 * MIB;
pub const CHROMIUM_PRIOR_BYTES: u64 = 160 * MIB;

/// Observations outside this range are treated as bogus (dead PID, parse of
/// the wrong process) and ignored by [`RamEstimator`].
pub const MAX_PLAUSIBLE_RENDERER_BYTES: u64 = 8 * GIB;

// ---------------------------------------------------------------------------
// /proc text parsing (callers do the file IO)
// ---------------------------------------------------------------------------

/// Memory figures for one process, all optional: a kernel without
/// `smaps_rollup`, a process that died mid-read, or a permission denial must
/// degrade to "unknown", never to a fabricated zero.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcMemory {
    pub rss_bytes: Option<u64>,
    pub pss_bytes: Option<u64>,
    pub pss_anon_bytes: Option<u64>,
    pub pss_file_bytes: Option<u64>,
    pub pss_shmem_bytes: Option<u64>,
    pub shared_clean_bytes: Option<u64>,
    pub shared_dirty_bytes: Option<u64>,
    pub private_clean_bytes: Option<u64>,
    pub private_dirty_bytes: Option<u64>,
    pub swap_bytes: Option<u64>,
    pub swap_pss_bytes: Option<u64>,
}

impl ProcMemory {
    /// Unique Set Size: private pages only — what killing the process
    /// actually returns to the system. `None` unless at least one private
    /// figure was present.
    pub fn uss_bytes(&self) -> Option<u64> {
        match (self.private_clean_bytes, self.private_dirty_bytes) {
            (None, None) => None,
            (clean, dirty) => Some(clean.unwrap_or(0).saturating_add(dirty.unwrap_or(0))),
        }
    }

    /// Best single number for "how much RAM is this process": PSS if known,
    /// else RSS. The source says which one it was.
    pub fn best_bytes(&self) -> Option<(u64, RamSource)> {
        if let Some(pss) = self.pss_bytes {
            Some((pss, RamSource::MeasuredPss))
        } else {
            self.rss_bytes.map(|rss| (rss, RamSource::MeasuredRss))
        }
    }
}

/// Where a RAM number came from. The UI must render estimates differently
/// from measurements (e.g. `~160 MB` vs `163 MB`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RamSource {
    /// Tab is asleep/discarded: no renderer exists, cost is really zero.
    Discarded,
    /// Internal page (`shadow://…`): rendered by the shell, no renderer.
    Internal,
    MeasuredPss,
    /// PSS of a renderer shared by several tabs, split evenly.
    SharedPssShare,
    MeasuredRss,
    SharedRssShare,
    /// Cold-start engine prior, no samples observed yet.
    EnginePrior,
    /// Prior blended with observed samples ([`RamEstimator`]).
    LearnedPrior,
}

impl RamSource {
    pub fn is_measured(self) -> bool {
        matches!(
            self,
            RamSource::MeasuredPss
                | RamSource::SharedPssShare
                | RamSource::MeasuredRss
                | RamSource::SharedRssShare
        )
    }
}

/// Parse a `Key: 123 kB` value into bytes. Returns `None` for missing,
/// negative or non-numeric values instead of guessing.
fn parse_kib_value(raw: &str) -> Option<u64> {
    let mut parts = raw.split_whitespace();
    let number: u64 = parts.next()?.parse().ok()?;
    match parts.next() {
        // /proc always reports KiB here despite the "kB" label.
        Some("kB") | Some("KB") | Some("KiB") | None => Some(number.saturating_mul(KIB)),
        Some(_) => None,
    }
}

/// Parse `/proc/<pid>/smaps_rollup` text. Unknown keys are ignored so newer
/// kernels (extra `Pss_Dirty:` etc.) do not break parsing.
pub fn parse_smaps_rollup(text: &str) -> ProcMemory {
    let mut mem = ProcMemory::default();
    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let slot = match key.trim() {
            "Rss" => &mut mem.rss_bytes,
            "Pss" => &mut mem.pss_bytes,
            "Pss_Anon" => &mut mem.pss_anon_bytes,
            "Pss_File" => &mut mem.pss_file_bytes,
            "Pss_Shmem" => &mut mem.pss_shmem_bytes,
            "Shared_Clean" => &mut mem.shared_clean_bytes,
            "Shared_Dirty" => &mut mem.shared_dirty_bytes,
            "Private_Clean" => &mut mem.private_clean_bytes,
            "Private_Dirty" => &mut mem.private_dirty_bytes,
            "Swap" => &mut mem.swap_bytes,
            "SwapPss" => &mut mem.swap_pss_bytes,
            _ => continue,
        };
        if let Some(bytes) = parse_kib_value(value) {
            *slot = Some(bytes);
        }
    }
    mem
}

/// Subset of `/proc/<pid>/status` — cheaper than `smaps_rollup` (no page
/// table walk) but RSS-only, so it is the fallback, not the headline.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcStatus {
    pub rss_bytes: Option<u64>,
    pub rss_hwm_bytes: Option<u64>,
    pub rss_anon_bytes: Option<u64>,
    pub rss_file_bytes: Option<u64>,
    pub rss_shmem_bytes: Option<u64>,
    pub swap_bytes: Option<u64>,
    pub threads: Option<u32>,
}

pub fn parse_proc_status(text: &str) -> ProcStatus {
    let mut status = ProcStatus::default();
    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        match key.trim() {
            "VmRSS" => status.rss_bytes = parse_kib_value(value),
            "VmHWM" => status.rss_hwm_bytes = parse_kib_value(value),
            "RssAnon" => status.rss_anon_bytes = parse_kib_value(value),
            "RssFile" => status.rss_file_bytes = parse_kib_value(value),
            "RssShmem" => status.rss_shmem_bytes = parse_kib_value(value),
            "VmSwap" => status.swap_bytes = parse_kib_value(value),
            "Threads" => {
                status.threads = value.split_whitespace().next().and_then(|n| n.parse().ok())
            }
            _ => {}
        }
    }
    status
}

impl From<&ProcStatus> for ProcMemory {
    fn from(status: &ProcStatus) -> Self {
        ProcMemory {
            rss_bytes: status.rss_bytes,
            swap_bytes: status.swap_bytes,
            ..ProcMemory::default()
        }
    }
}

/// One `/proc/<pid>/stat` line. `comm` may contain spaces and parentheses,
/// so fields are split after the *last* `)` — the same trick `scripts/qa.py`
/// uses. `starttime_ticks` together with the PID identifies a process
/// incarnation, which is how callers detect PID reuse before attributing a
/// renderer's RAM to a tab.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcStat {
    pub pid: u32,
    pub comm: String,
    pub ppid: u32,
    pub utime_ticks: u64,
    pub stime_ticks: u64,
    pub num_threads: u64,
    pub starttime_ticks: u64,
    pub vsize_bytes: u64,
    pub rss_bytes: u64,
}

impl ProcStat {
    pub fn cpu_ticks(&self) -> u64 {
        self.utime_ticks.saturating_add(self.stime_ticks)
    }
}

pub fn parse_proc_stat(text: &str, page_size_bytes: u64) -> Option<ProcStat> {
    let open = text.find('(')?;
    let close = text.rfind(')')?;
    if close <= open {
        return None;
    }
    let pid: u32 = text[..open].trim().parse().ok()?;
    let comm = text[open + 1..close].to_string();
    // Fields after comm start at field 3 (state); indices below are
    // field_number - 3.
    let fields: Vec<&str> = text[close + 1..].split_whitespace().collect();
    let get = |field: usize| fields.get(field - 3).copied();
    let parse_u64 = |field: usize| get(field).and_then(|v| v.parse::<u64>().ok());
    let rss_pages: i64 = get(24).and_then(|v| v.parse().ok()).unwrap_or(0);
    Some(ProcStat {
        pid,
        comm,
        ppid: get(4).and_then(|v| v.parse().ok())?,
        utime_ticks: parse_u64(14)?,
        stime_ticks: parse_u64(15)?,
        num_threads: parse_u64(20).unwrap_or(0),
        starttime_ticks: parse_u64(22).unwrap_or(0),
        vsize_bytes: parse_u64(23).unwrap_or(0),
        rss_bytes: (rss_pages.max(0) as u64).saturating_mul(page_size_bytes),
    })
}

/// System memory from `/proc/meminfo`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemInfo {
    pub total_bytes: u64,
    pub available_bytes: u64,
    pub free_bytes: u64,
    pub cached_bytes: u64,
    pub swap_total_bytes: u64,
    pub swap_free_bytes: u64,
}

impl MemInfo {
    /// Fraction of RAM still available without swapping (0.0–1.0).
    /// `MemAvailable` already accounts for reclaimable cache, unlike
    /// `MemFree`, so this is the number pressure decisions should use.
    pub fn available_fraction(&self) -> f64 {
        if self.total_bytes == 0 {
            return 1.0;
        }
        (self.available_bytes as f64 / self.total_bytes as f64).clamp(0.0, 1.0)
    }
}

pub fn parse_meminfo(text: &str) -> MemInfo {
    let mut info = MemInfo::default();
    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let Some(bytes) = parse_kib_value(value) else {
            continue;
        };
        match key.trim() {
            "MemTotal" => info.total_bytes = bytes,
            "MemAvailable" => info.available_bytes = bytes,
            "MemFree" => info.free_bytes = bytes,
            "Cached" => info.cached_bytes = bytes,
            "SwapTotal" => info.swap_total_bytes = bytes,
            "SwapFree" => info.swap_free_bytes = bytes,
            _ => {}
        }
    }
    info
}

/// One line of `/proc/pressure/memory` (PSI). `avg10` is the share of the
/// last 10 s tasks stalled on memory; `full` means *every* task stalled.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PsiLine {
    pub avg10: f64,
    pub avg60: f64,
    pub avg300: f64,
    pub total_us: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MemoryPsi {
    pub some: PsiLine,
    pub full: PsiLine,
}

pub fn parse_memory_psi(text: &str) -> MemoryPsi {
    let mut psi = MemoryPsi::default();
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let slot = match parts.next() {
            Some("some") => &mut psi.some,
            Some("full") => &mut psi.full,
            _ => continue,
        };
        for part in parts {
            let Some((key, value)) = part.split_once('=') else {
                continue;
            };
            match key {
                "avg10" => slot.avg10 = value.parse().unwrap_or(0.0),
                "avg60" => slot.avg60 = value.parse().unwrap_or(0.0),
                "avg300" => slot.avg300 = value.parse().unwrap_or(0.0),
                "total" => slot.total_us = value.parse().unwrap_or(0),
                _ => {}
            }
        }
    }
    psi
}

/// Totals over a process tree. PSS is `None` unless *every* process
/// reported it — a partial PSS sum presented as a total would understate
/// RAM and quietly poison budget decisions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryTotals {
    pub processes: usize,
    pub rss_bytes: u64,
    pub rss_known_processes: usize,
    pub pss_bytes: Option<u64>,
    pub pss_known_processes: usize,
    pub uss_bytes: Option<u64>,
    pub swap_bytes: u64,
}

pub fn total_memory(processes: &[ProcMemory]) -> MemoryTotals {
    let mut totals = MemoryTotals {
        processes: processes.len(),
        ..MemoryTotals::default()
    };
    let mut pss_sum = 0u64;
    let mut uss_sum = 0u64;
    let mut uss_known = 0usize;
    for proc in processes {
        if let Some(rss) = proc.rss_bytes {
            totals.rss_bytes = totals.rss_bytes.saturating_add(rss);
            totals.rss_known_processes += 1;
        }
        if let Some(pss) = proc.pss_bytes {
            pss_sum = pss_sum.saturating_add(pss);
            totals.pss_known_processes += 1;
        }
        if let Some(uss) = proc.uss_bytes() {
            uss_sum = uss_sum.saturating_add(uss);
            uss_known += 1;
        }
        totals.swap_bytes = totals
            .swap_bytes
            .saturating_add(proc.swap_bytes.unwrap_or(0));
    }
    if !processes.is_empty() && totals.pss_known_processes == processes.len() {
        totals.pss_bytes = Some(pss_sum);
    }
    if !processes.is_empty() && uss_known == processes.len() {
        totals.uss_bytes = Some(uss_sum);
    }
    totals
}

/// CPU use as % of one core (100% = one core saturated), from cumulative
/// tick counters. Returns 0 for a zero/negative interval instead of NaN.
pub fn cpu_percent(prev_ticks: u64, now_ticks: u64, elapsed_ms: u64, ticks_per_sec: u64) -> f64 {
    if elapsed_ms == 0 || ticks_per_sec == 0 || now_ticks <= prev_ticks {
        return 0.0;
    }
    let cpu_secs = (now_ticks - prev_ticks) as f64 / ticks_per_sec as f64;
    cpu_secs / (elapsed_ms as f64 / 1000.0) * 100.0
}

// ---------------------------------------------------------------------------
// Per-tab RAM estimation
// ---------------------------------------------------------------------------

/// Rough page heaviness, scaling the engine prior when nothing is measured.
/// The UI/router already classifies pages; this is its memory shadow.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PageWeight {
    Light,
    #[default]
    Normal,
    Heavy,
    Media,
}

impl PageWeight {
    /// Multiplier in permille (1000 = 1.0x) to stay in integer arithmetic.
    pub fn permille(self) -> u64 {
        match self {
            PageWeight::Light => 600,
            PageWeight::Normal => 1000,
            PageWeight::Heavy => 1800,
            PageWeight::Media => 2500,
        }
    }
}

pub fn engine_prior_bytes(engine: EngineKind) -> u64 {
    match engine {
        EngineKind::Servo => SERVO_PRIOR_BYTES,
        EngineKind::WebKit => WEBKIT_PRIOR_BYTES,
        EngineKind::Chromium => CHROMIUM_PRIOR_BYTES,
    }
}

/// Everything the planner needs to know about one tab. The UI fills this in
/// from tab state + engine bookkeeping; `renderer_pid` is what makes shared
/// CEF renderers visible to the budget (tabs with the same PID share one
/// process). `None` PID on a live tab is counted conservatively as its own
/// renderer, so the UI should supply PIDs for CEF tabs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TabPerfSample {
    pub tab_id: TabId,
    /// `None` = internal page, no renderer process.
    pub engine: Option<EngineKind>,
    pub status: TabStatus,
    pub pinned: bool,
    pub audible: bool,
    /// User toggled keep-awake for this tab (v0.2.5).
    pub keep_awake: bool,
    /// Visible in a split pane even though not the single "active" tab.
    pub visible: bool,
    /// Form input / editor state that discarding would lose.
    pub has_unsaved_form: bool,
    pub last_active_at: i64,
    pub renderer_pid: Option<u32>,
    pub measured_pss_bytes: Option<u64>,
    pub measured_rss_bytes: Option<u64>,
    pub page_weight: PageWeight,
}

impl TabPerfSample {
    pub fn new(
        tab_id: TabId,
        engine: Option<EngineKind>,
        status: TabStatus,
        last_active_at: i64,
    ) -> Self {
        Self {
            tab_id,
            engine,
            status,
            pinned: false,
            audible: false,
            keep_awake: false,
            visible: status == TabStatus::Active,
            has_unsaved_form: false,
            last_active_at,
            renderer_pid: None,
            measured_pss_bytes: None,
            measured_rss_bytes: None,
            page_weight: PageWeight::Normal,
        }
    }

    /// Holds a live renderer (or engine view) right now.
    pub fn is_live(&self) -> bool {
        self.engine.is_some() && self.status != TabStatus::Asleep
    }

    pub fn is_background_live(&self) -> bool {
        self.is_live() && self.status == TabStatus::Background && !self.visible
    }

    /// Never auto-discarded, at any pressure level.
    pub fn is_protected(&self) -> bool {
        self.status == TabStatus::Active
            || self.visible
            || self.pinned
            || self.audible
            || self.keep_awake
            || self.has_unsaved_form
    }

    pub fn idle_secs(&self, now: i64) -> i64 {
        now.saturating_sub(self.last_active_at).max(0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TabRamEstimate {
    pub bytes: u64,
    pub source: RamSource,
    /// Live tabs sharing this renderer, including this one (1 = sole owner).
    pub shared_with: usize,
}

/// Split a shared renderer's bytes across its tabs, remainder to the first
/// tabs so the shares always sum back to the measured total.
pub fn attribute_shared(total_bytes: u64, tab_ids: &[TabId]) -> Vec<(TabId, u64)> {
    if tab_ids.is_empty() {
        return Vec::new();
    }
    let n = tab_ids.len() as u64;
    let base = total_bytes / n;
    let remainder = total_bytes % n;
    tab_ids
        .iter()
        .enumerate()
        .map(|(i, id)| (*id, base + u64::from((i as u64) < remainder)))
        .collect()
}

/// Learned per-engine renderer size: an EWMA of observed PSS, shrunk toward
/// the cold-start prior until enough samples exist. One heavy YouTube tab
/// must not permanently inflate every Chromium estimate, hence EWMA with a
/// modest alpha instead of a plain mean, and prior shrinkage with weight 3.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct EngineRamStats {
    samples: u32,
    ewma_bytes: f64,
    min_bytes: u64,
    max_bytes: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RamEstimator {
    stats: [EngineRamStats; 3],
}

impl RamEstimator {
    /// EWMA weight of each new sample.
    pub const ALPHA: f64 = 0.25;
    /// Pseudo-samples the prior counts for when blending.
    pub const PRIOR_WEIGHT: f64 = 3.0;

    pub fn new() -> Self {
        Self::default()
    }

    /// Record one renderer's measured PSS. Zero/absurd values (dead PID,
    /// wrong process) are ignored. Returns whether it was accepted.
    pub fn observe(&mut self, engine: EngineKind, pss_bytes: u64) -> bool {
        if pss_bytes == 0 || pss_bytes > MAX_PLAUSIBLE_RENDERER_BYTES {
            return false;
        }
        let stats = &mut self.stats[engine.index()];
        if stats.samples == 0 {
            stats.ewma_bytes = pss_bytes as f64;
            stats.min_bytes = pss_bytes;
            stats.max_bytes = pss_bytes;
        } else {
            stats.ewma_bytes =
                stats.ewma_bytes * (1.0 - Self::ALPHA) + pss_bytes as f64 * Self::ALPHA;
            stats.min_bytes = stats.min_bytes.min(pss_bytes);
            stats.max_bytes = stats.max_bytes.max(pss_bytes);
        }
        stats.samples = stats.samples.saturating_add(1);
        true
    }

    pub fn sample_count(&self, engine: EngineKind) -> u32 {
        self.stats[engine.index()].samples
    }

    /// Estimated bytes for one renderer of `engine` showing a page of
    /// `weight`, plus whether any real sample informed it.
    pub fn estimate(&self, engine: EngineKind, weight: PageWeight) -> (u64, RamSource) {
        let prior = engine_prior_bytes(engine) as f64;
        let stats = &self.stats[engine.index()];
        let (base, source) = if stats.samples == 0 {
            (prior, RamSource::EnginePrior)
        } else {
            let n = stats.samples as f64;
            let blended =
                (prior * Self::PRIOR_WEIGHT + stats.ewma_bytes * n) / (Self::PRIOR_WEIGHT + n);
            (blended, RamSource::LearnedPrior)
        };
        let bytes = (base * weight.permille() as f64 / 1000.0).round() as u64;
        (bytes.max(MIB), source)
    }
}

/// Estimate one tab's RAM. `shared_with` is the number of live tabs on the
/// same renderer PID (see [`estimate_all_tabs`] to compute it). Measured
/// PSS/RSS of a shared renderer is split evenly; a prior is per-renderer,
/// so it is split too.
pub fn estimate_tab_ram(
    sample: &TabPerfSample,
    shared_with: usize,
    estimator: Option<&RamEstimator>,
) -> TabRamEstimate {
    let shared_with = shared_with.max(1);
    if sample.status == TabStatus::Asleep {
        return TabRamEstimate {
            bytes: 0,
            source: RamSource::Discarded,
            shared_with: 1,
        };
    }
    let Some(engine) = sample.engine else {
        return TabRamEstimate {
            bytes: 0,
            source: RamSource::Internal,
            shared_with: 1,
        };
    };
    let share = |total: u64| total / shared_with as u64;
    if let Some(pss) = sample.measured_pss_bytes {
        return TabRamEstimate {
            bytes: share(pss),
            source: if shared_with > 1 {
                RamSource::SharedPssShare
            } else {
                RamSource::MeasuredPss
            },
            shared_with,
        };
    }
    if let Some(rss) = sample.measured_rss_bytes {
        return TabRamEstimate {
            bytes: share(rss),
            source: if shared_with > 1 {
                RamSource::SharedRssShare
            } else {
                RamSource::MeasuredRss
            },
            shared_with,
        };
    }
    let (prior, source) = match estimator {
        Some(estimator) => estimator.estimate(engine, sample.page_weight),
        None => (
            engine_prior_bytes(engine) * sample.page_weight.permille() / 1000,
            RamSource::EnginePrior,
        ),
    };
    TabRamEstimate {
        bytes: share(prior),
        source,
        shared_with,
    }
}

/// Live tabs sharing `sample`'s renderer PID (itself included). Tabs without
/// a PID are their own renderer.
pub fn shared_renderer_count(sample: &TabPerfSample, tabs: &[TabPerfSample]) -> usize {
    match sample.renderer_pid {
        None => 1,
        Some(pid) => tabs
            .iter()
            .filter(|t| t.is_live() && t.renderer_pid == Some(pid))
            .count()
            .max(1),
    }
}

pub fn estimate_all_tabs(
    tabs: &[TabPerfSample],
    estimator: Option<&RamEstimator>,
) -> Vec<(TabId, TabRamEstimate)> {
    tabs.iter()
        .map(|tab| {
            (
                tab.tab_id,
                estimate_tab_ram(tab, shared_renderer_count(tab, tabs), estimator),
            )
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Renderer budget
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PressureLevel {
    Normal,
    Soft,
    Hard,
}

/// Caps the browser tries to stay inside. Count caps are hard ceilings from
/// settings; RAM watermarks are soft/hard triggers for the discard planner.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RendererBudget {
    /// Live tabs total, including visible pane(s). At most
    /// `max_background_live + 2` (split view shows two panes).
    pub max_live_tabs: usize,
    pub max_background_live: usize,
    pub max_chromium_renderers: usize,
    pub max_webkit_renderers: usize,
    pub max_servo_renderers: usize,
    pub soft_ram_bytes: u64,
    pub hard_ram_bytes: u64,
}

impl Default for RendererBudget {
    fn default() -> Self {
        // Sized for the 10 GiB target machine.
        Self {
            max_live_tabs: 1 + MAX_AWAKE_BACKGROUND,
            max_background_live: MAX_AWAKE_BACKGROUND,
            max_chromium_renderers: MAX_CEF_RENDERER_LIMIT,
            // WebKit/Servo caps must cover the whole live allowance
            // (1 visible + 4 background, all on one engine = 5 renderers);
            // a cap of 4 would discard a legal tab. Only CEF has a tighter
            // per-engine ceiling, because its renderers are the heavy ones.
            max_webkit_renderers: 1 + MAX_AWAKE_BACKGROUND,
            max_servo_renderers: 1 + MAX_AWAKE_BACKGROUND,
            soft_ram_bytes: 1280 * MIB,
            hard_ram_bytes: 1792 * MIB,
        }
    }
}

impl RendererBudget {
    /// Budget for a machine with `total_ram_bytes` (0 = unknown). Count caps
    /// shrink on small machines but never grow past the hard ceilings;
    /// watermarks scale as ~1/8 and ~1/6 of RAM, clamped so a huge machine
    /// does not license a multi-GB browser and a tiny one still gets a
    /// workable floor.
    pub fn for_system_ram(total_ram_bytes: u64) -> Self {
        if total_ram_bytes == 0 {
            return Self::default();
        }
        let mut budget = Self::default();
        if total_ram_bytes <= 4 * GIB {
            budget.max_background_live = 2;
            budget.max_chromium_renderers = 1;
        } else if total_ram_bytes <= 8 * GIB {
            budget.max_background_live = 3;
        }
        budget.max_live_tabs = 1 + budget.max_background_live;
        budget.soft_ram_bytes = (total_ram_bytes / 8).clamp(384 * MIB, 1536 * MIB);
        budget.hard_ram_bytes = (total_ram_bytes / 6).clamp(512 * MIB, 2048 * MIB);
        budget.sanitize();
        budget
    }

    /// Budget honoring the user's settings ceilings on this machine.
    pub fn from_settings(
        max_awake_background: usize,
        cef_renderer_limit: usize,
        total_ram_bytes: u64,
    ) -> Self {
        let mut budget = Self::for_system_ram(total_ram_bytes);
        budget.max_background_live = budget.max_background_live.min(max_awake_background);
        budget.max_chromium_renderers = budget.max_chromium_renderers.min(cef_renderer_limit);
        budget.max_live_tabs = 1 + budget.max_background_live;
        budget.sanitize();
        budget
    }

    pub fn sanitize(&mut self) {
        self.max_background_live = self.max_background_live.min(MAX_AWAKE_BACKGROUND);
        self.max_chromium_renderers = self.max_chromium_renderers.clamp(1, MAX_CEF_RENDERER_LIMIT);
        self.max_webkit_renderers = self.max_webkit_renderers.max(1);
        self.max_servo_renderers = self.max_servo_renderers.max(1);
        // Two visible panes (split view) + background allowance is the most
        // live tabs the product ever promises to hold.
        self.max_live_tabs = self.max_live_tabs.clamp(1, self.max_background_live + 2);
        self.soft_ram_bytes = self.soft_ram_bytes.max(64 * MIB);
        self.hard_ram_bytes = self.hard_ram_bytes.max(self.soft_ram_bytes);
    }

    pub fn max_renderers(&self, engine: EngineKind) -> usize {
        match engine {
            EngineKind::Servo => self.max_servo_renderers,
            EngineKind::WebKit => self.max_webkit_renderers,
            EngineKind::Chromium => self.max_chromium_renderers,
        }
    }
}

/// Distinct renderer processes for `engine`: shared PIDs count once, a live
/// tab without a PID counts as its own renderer (conservative).
pub fn count_renderers(tabs: &[TabPerfSample], engine: EngineKind) -> usize {
    let mut pids: Vec<u32> = Vec::new();
    let mut unknown = 0usize;
    for tab in tabs
        .iter()
        .filter(|t| t.is_live() && t.engine == Some(engine))
    {
        match tab.renderer_pid {
            Some(pid) => {
                if !pids.contains(&pid) {
                    pids.push(pid);
                }
            }
            None => unknown += 1,
        }
    }
    pids.len() + unknown
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BudgetReport {
    pub live_tabs: usize,
    pub background_live: usize,
    pub servo_renderers: usize,
    pub webkit_renderers: usize,
    pub chromium_renderers: usize,
    /// Sum of per-tab estimates (shared renderers counted once via shares).
    pub estimated_ram_bytes: u64,
    pub measured_tabs: usize,
    pub estimated_tabs: usize,
    pub pressure: PressureLevel,
    pub over_soft_bytes: u64,
    pub over_hard_bytes: u64,
    pub excess_live_tabs: usize,
    pub excess_background_live: usize,
    pub excess_chromium_renderers: usize,
}

impl BudgetReport {
    pub fn renderers(&self, engine: EngineKind) -> usize {
        match engine {
            EngineKind::Servo => self.servo_renderers,
            EngineKind::WebKit => self.webkit_renderers,
            EngineKind::Chromium => self.chromium_renderers,
        }
    }

    pub fn within_budget(&self) -> bool {
        self.excess_live_tabs == 0
            && self.excess_background_live == 0
            && self.excess_chromium_renderers == 0
            && self.over_hard_bytes == 0
    }
}

pub fn evaluate_budget(
    tabs: &[TabPerfSample],
    budget: &RendererBudget,
    estimator: Option<&RamEstimator>,
) -> BudgetReport {
    let estimates = estimate_all_tabs(tabs, estimator);
    let estimated_ram_bytes = estimates
        .iter()
        .fold(0u64, |sum, (_, e)| sum.saturating_add(e.bytes));
    let measured_tabs = estimates
        .iter()
        .filter(|(_, e)| e.source.is_measured())
        .count();
    let live_tabs = tabs.iter().filter(|t| t.is_live()).count();
    let background_live = tabs.iter().filter(|t| t.is_background_live()).count();
    let chromium_renderers = count_renderers(tabs, EngineKind::Chromium);
    let pressure = if estimated_ram_bytes > budget.hard_ram_bytes {
        PressureLevel::Hard
    } else if estimated_ram_bytes > budget.soft_ram_bytes {
        PressureLevel::Soft
    } else {
        PressureLevel::Normal
    };
    BudgetReport {
        live_tabs,
        background_live,
        servo_renderers: count_renderers(tabs, EngineKind::Servo),
        webkit_renderers: count_renderers(tabs, EngineKind::WebKit),
        chromium_renderers,
        estimated_ram_bytes,
        measured_tabs,
        estimated_tabs: live_tabs.saturating_sub(measured_tabs),
        pressure,
        over_soft_bytes: estimated_ram_bytes.saturating_sub(budget.soft_ram_bytes),
        over_hard_bytes: estimated_ram_bytes.saturating_sub(budget.hard_ram_bytes),
        excess_live_tabs: live_tabs.saturating_sub(budget.max_live_tabs),
        excess_background_live: background_live.saturating_sub(budget.max_background_live),
        excess_chromium_renderers: chromium_renderers.saturating_sub(budget.max_chromium_renderers),
    }
}

/// Combine the budget report with system signals. PSI `full` stalls or
/// <5% available RAM is hard pressure even if our own estimate looks fine
/// (another app may be eating the machine); soft is the early warning.
pub fn pressure_level(
    report: &BudgetReport,
    meminfo: Option<&MemInfo>,
    psi: Option<&MemoryPsi>,
) -> PressureLevel {
    let mut level = report.pressure;
    if let Some(mem) = meminfo {
        let available = mem.available_fraction();
        if available < 0.05 {
            level = PressureLevel::Hard;
        } else if available < 0.12 && level == PressureLevel::Normal {
            level = PressureLevel::Soft;
        }
    }
    if let Some(psi) = psi {
        if psi.full.avg10 >= 1.0 {
            level = PressureLevel::Hard;
        } else if psi.some.avg10 >= 5.0 && level == PressureLevel::Normal {
            level = PressureLevel::Soft;
        }
    }
    level
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpawnBlockReason {
    LiveTabCap,
    BackgroundCap,
    RendererCap,
    HardRamWatermark,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpawnDecision {
    Allow,
    /// Spawn only after discarding something (planner picks what).
    DiscardFirst {
        reason: SpawnBlockReason,
    },
    /// At a cap and every live tab is protected; spawning would break a
    /// hard ceiling, so the caller must queue/refuse instead.
    DenyProtected {
        reason: SpawnBlockReason,
    },
}

/// May a new renderer for `engine` spawn right now? Restoring a session or
/// waking a tab asks this first, so restore can never spawn a renderer per
/// tab. `background` = the new tab will not be visible.
pub fn spawn_decision(
    engine: EngineKind,
    background: bool,
    tabs: &[TabPerfSample],
    budget: &RendererBudget,
    estimator: Option<&RamEstimator>,
) -> SpawnDecision {
    let report = evaluate_budget(tabs, budget, estimator);
    let reason = if report.renderers(engine) >= budget.max_renderers(engine) {
        Some(SpawnBlockReason::RendererCap)
    } else if report.live_tabs >= budget.max_live_tabs {
        Some(SpawnBlockReason::LiveTabCap)
    } else if background && report.background_live >= budget.max_background_live {
        Some(SpawnBlockReason::BackgroundCap)
    } else if report.pressure == PressureLevel::Hard {
        Some(SpawnBlockReason::HardRamWatermark)
    } else {
        None
    };
    match reason {
        None => SpawnDecision::Allow,
        Some(reason) => {
            let discardable = tabs.iter().any(|t| t.is_live() && !t.is_protected());
            if discardable {
                SpawnDecision::DiscardFirst { reason }
            } else {
                SpawnDecision::DenyProtected { reason }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// LRU discard planning (v0.2.3)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiscardReason {
    IdleTimeout,
    LiveTabBudget,
    BackgroundBudget,
    RendererLimit,
    RamSoftWatermark,
    RamHardWatermark,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscardPolicy {
    /// Idle seconds before a background tab discards on schedule alone.
    /// Clamped to the 300 s product ceiling by [`Self::sanitize`].
    pub idle_secs: i64,
    /// Minimum idle before pressure (soft) may discard a tab early.
    pub pressure_min_idle_secs: i64,
    /// Minimum idle under hard pressure / count caps. Still never zero by
    /// default, so a tab the user just left is not yanked instantly; the
    /// planner only relaxes to 0 when a hard cap cannot otherwise be met.
    pub hard_min_idle_secs: i64,
}

impl Default for DiscardPolicy {
    fn default() -> Self {
        Self {
            idle_secs: crate::tab::DEFAULT_TAB_SLEEP_SECS,
            pressure_min_idle_secs: 60,
            hard_min_idle_secs: 15,
        }
    }
}

impl DiscardPolicy {
    pub fn sanitize(&mut self) {
        self.idle_secs = self.idle_secs.clamp(0, crate::tab::DEFAULT_TAB_SLEEP_SECS);
        self.pressure_min_idle_secs = self.pressure_min_idle_secs.clamp(0, self.idle_secs.max(0));
        self.hard_min_idle_secs = self
            .hard_min_idle_secs
            .clamp(0, self.pressure_min_idle_secs);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscardAction {
    pub tab_id: TabId,
    pub reason: DiscardReason,
    pub idle_secs: i64,
    /// Bytes actually expected back. Zero for a tab whose shared renderer
    /// stays alive for other tabs; the full renderer size is credited to
    /// the action that discards the renderer's last tab.
    pub est_freed_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscardPlan {
    /// In discard order (LRU first).
    pub actions: Vec<DiscardAction>,
    pub freed_bytes: u64,
    pub projected_live_tabs: usize,
    pub projected_background_live: usize,
    pub projected_ram_bytes: u64,
    /// Protected tabs that were kept no matter what.
    pub protected_tabs: Vec<TabId>,
    /// True when protected tabs alone keep us over a hard limit — the UI
    /// should surface this instead of the planner breaking its promise.
    pub still_over_hard_ram: bool,
    pub still_over_live_cap: bool,
    pub still_over_renderer_cap: bool,
}

impl DiscardPlan {
    pub fn is_empty(&self) -> bool {
        self.actions.is_empty()
    }
}

/// Plan which background tabs to discard at `now`.
///
/// Phase 1 (schedule): every unprotected live tab idle at least
/// `policy.idle_secs`, oldest first — this mirrors `TabManager::tabs_to_sleep`
/// but with RAM/protection awareness (keep-awake, unsaved form, split pane).
/// Phase 2 (budget/pressure): while a count cap, renderer cap, the hard RAM
/// watermark, or — only under soft/hard system pressure — the soft watermark
/// is still exceeded, discard the least-recently-used eligible tab, stopping
/// the moment targets are met so we never discard one tab more than needed.
pub fn plan_discard(
    tabs: &[TabPerfSample],
    budget: &RendererBudget,
    policy: &DiscardPolicy,
    pressure: PressureLevel,
    now: i64,
    estimator: Option<&RamEstimator>,
) -> DiscardPlan {
    let mut policy = *policy;
    policy.sanitize();
    let mut budget = *budget;
    budget.sanitize();

    let estimates = estimate_all_tabs(tabs, estimator);
    let estimate_of = |id: TabId| -> TabRamEstimate {
        estimates
            .iter()
            .find(|(tab_id, _)| *tab_id == id)
            .map(|(_, e)| *e)
            .unwrap_or(TabRamEstimate {
                bytes: 0,
                source: RamSource::Discarded,
                shared_with: 1,
            })
    };
    let total_ram: u64 = estimates
        .iter()
        .fold(0u64, |sum, (_, e)| sum.saturating_add(e.bytes));

    let protected_tabs: Vec<TabId> = tabs
        .iter()
        .filter(|t| t.is_live() && t.is_protected())
        .map(|t| t.tab_id)
        .collect();

    // Planned discards in order, with the reason each was chosen.
    let mut planned: Vec<(TabId, DiscardReason)> = Vec::new();
    let is_planned = |planned: &[(TabId, DiscardReason)], id: TabId| {
        planned.iter().any(|(planned_id, _)| *planned_id == id)
    };

    // Projected state after the current plan. Freed RAM only materializes
    // when a renderer's last live tab is planned.
    let projected = |planned: &[(TabId, DiscardReason)]| {
        let remaining: Vec<&TabPerfSample> = tabs
            .iter()
            .filter(|t| t.is_live() && !is_planned(planned, t.tab_id))
            .collect();
        let live = remaining.len();
        let background = remaining.iter().filter(|t| t.is_background_live()).count();
        let mut freed = 0u64;
        for (id, _) in planned {
            let Some(tab) = tabs.iter().find(|t| t.tab_id == *id) else {
                continue;
            };
            let renderer_survives = match tab.renderer_pid {
                Some(pid) => remaining.iter().any(|t| t.renderer_pid == Some(pid)),
                None => false,
            };
            if !renderer_survives {
                // Credit the whole renderer once: this tab's share times the
                // group size reconstructs the measured/prior total.
                let estimate = estimate_of(*id);
                let group = shared_renderer_count(tab, tabs) as u64;
                // Only the last planned tab of the group gets the credit;
                // earlier ones see a surviving (planned) sibling below.
                let later_sibling_planned = planned
                    .iter()
                    .skip_while(|(planned_id, _)| *planned_id != *id)
                    .skip(1)
                    .any(|(planned_id, _)| {
                        tabs.iter().any(|t| {
                            t.tab_id == *planned_id
                                && t.renderer_pid.is_some()
                                && t.renderer_pid == tab.renderer_pid
                        })
                    });
                if !later_sibling_planned {
                    freed = freed.saturating_add(estimate.bytes.saturating_mul(group));
                }
            }
        }
        let ram = total_ram.saturating_sub(freed);
        (live, background, ram, freed)
    };

    let renderer_excess = |planned: &[(TabId, DiscardReason)]| -> Vec<EngineKind> {
        let remaining: Vec<TabPerfSample> = tabs
            .iter()
            .filter(|t| t.is_live() && !is_planned(planned, t.tab_id))
            .copied()
            .collect();
        EngineKind::ALL
            .into_iter()
            .filter(|engine| count_renderers(&remaining, *engine) > budget.max_renderers(*engine))
            .collect()
    };

    // Phase 1: idle schedule, LRU first.
    let mut idle_due: Vec<&TabPerfSample> = tabs
        .iter()
        .filter(|t| t.is_live() && !t.is_protected() && t.idle_secs(now) >= policy.idle_secs)
        .collect();
    idle_due.sort_by_key(|t| (t.last_active_at, t.tab_id));
    for tab in idle_due {
        planned.push((tab.tab_id, DiscardReason::IdleTimeout));
    }

    // Phase 2: budget / pressure.
    loop {
        let (live, background, ram, _) = projected(&planned);
        let excess_engines = renderer_excess(&planned);
        let over_live = live > budget.max_live_tabs;
        let over_background = background > budget.max_background_live;
        let over_hard = ram > budget.hard_ram_bytes;
        let over_soft = pressure != PressureLevel::Normal && ram > budget.soft_ram_bytes;
        if !over_live && !over_background && !over_hard && !over_soft && excess_engines.is_empty() {
            break;
        }
        let hard_situation = over_hard || over_live || !excess_engines.is_empty();
        let min_idle = if hard_situation || pressure == PressureLevel::Hard {
            policy.hard_min_idle_secs
        } else {
            policy.pressure_min_idle_secs
        };

        let mut candidates: Vec<&TabPerfSample> = tabs
            .iter()
            .filter(|t| {
                t.is_live()
                    && !t.is_protected()
                    && !is_planned(&planned, t.tab_id)
                    // When a renderer cap is the violation, only tabs of an
                    // excess engine make progress toward fixing it.
                    && (excess_engines.is_empty()
                        || t.engine.map(|e| excess_engines.contains(&e)).unwrap_or(false))
            })
            .collect();
        if candidates.is_empty() {
            break;
        }
        // LRU first; under a renderer cap prefer a tab whose discard
        // actually removes a renderer (sole owner of its PID) over one
        // sharing a process that would stay alive anyway.
        let sole_owner = |tab: &TabPerfSample| shared_renderer_count(tab, tabs) <= 1;
        candidates.sort_by_key(|t| {
            (
                !excess_engines.is_empty() && !sole_owner(t),
                t.last_active_at,
                t.tab_id,
            )
        });
        let pick = candidates
            .iter()
            .find(|t| t.idle_secs(now) >= min_idle)
            .copied()
            // Hard caps outrank the min-idle courtesy: relax to any idle
            // time rather than stay over a hard ceiling.
            .or_else(|| hard_situation.then(|| candidates[0]));
        let Some(pick) = pick else {
            break;
        };
        let reason = if !excess_engines.is_empty() {
            DiscardReason::RendererLimit
        } else if over_live {
            DiscardReason::LiveTabBudget
        } else if over_background {
            DiscardReason::BackgroundBudget
        } else if over_hard {
            DiscardReason::RamHardWatermark
        } else {
            DiscardReason::RamSoftWatermark
        };
        planned.push((pick.tab_id, reason));
    }

    let (live, background, ram, freed) = projected(&planned);
    // Per-action freed bytes: same accounting as `projected`, attributed to
    // the action that removes the renderer's last tab.
    let actions: Vec<DiscardAction> = planned
        .iter()
        .map(|(id, reason)| {
            let tab = tabs.iter().find(|t| t.tab_id == *id);
            let est_freed_bytes = match tab {
                Some(tab) => {
                    let remaining_has_renderer = tabs.iter().any(|t| {
                        t.is_live()
                            && t.tab_id != *id
                            && !is_planned(&planned, t.tab_id)
                            && t.renderer_pid.is_some()
                            && t.renderer_pid == tab.renderer_pid
                    });
                    let later_sibling = planned
                        .iter()
                        .skip_while(|(planned_id, _)| planned_id != id)
                        .skip(1)
                        .any(|(planned_id, _)| {
                            tabs.iter().any(|t| {
                                t.tab_id == *planned_id
                                    && t.renderer_pid.is_some()
                                    && t.renderer_pid == tab.renderer_pid
                            })
                        });
                    if remaining_has_renderer || later_sibling {
                        0
                    } else {
                        estimate_of(*id)
                            .bytes
                            .saturating_mul(shared_renderer_count(tab, tabs) as u64)
                    }
                }
                None => 0,
            };
            DiscardAction {
                tab_id: *id,
                reason: *reason,
                idle_secs: tab.map(|t| t.idle_secs(now)).unwrap_or(0),
                est_freed_bytes,
            }
        })
        .collect();

    DiscardPlan {
        freed_bytes: actions
            .iter()
            .fold(0u64, |sum, a| sum.saturating_add(a.est_freed_bytes)),
        projected_live_tabs: live,
        projected_background_live: background,
        projected_ram_bytes: ram,
        protected_tabs,
        still_over_hard_ram: ram > budget.hard_ram_bytes,
        still_over_live_cap: live > budget.max_live_tabs,
        still_over_renderer_cap: !renderer_excess(&planned).is_empty(),
        actions,
    }
    .with_freed(freed)
}

impl DiscardPlan {
    fn with_freed(mut self, freed: u64) -> Self {
        // `projected` and the per-action sum must agree; keep the projected
        // figure as the headline so projected_ram + freed == total_ram.
        debug_assert_eq!(self.freed_bytes, freed);
        self.freed_bytes = freed;
        self
    }
}

// ---------------------------------------------------------------------------
// Sampling statistics (QA baseline / v0.5 release numbers)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct SampleStats {
    pub count: usize,
    pub min_bytes: u64,
    pub max_bytes: u64,
    pub mean_bytes: f64,
    pub median_bytes: u64,
    pub p95_bytes: u64,
}

/// Median/p95 use nearest-rank on sorted samples — deterministic and easy
/// to reproduce in the QA script for cross-checking.
pub fn summarize_bytes(samples: &[u64]) -> Option<SampleStats> {
    if samples.is_empty() {
        return None;
    }
    let mut sorted = samples.to_vec();
    sorted.sort_unstable();
    let n = sorted.len();
    let rank = |pct: usize| -> u64 {
        let idx = ((pct * n).div_ceil(100)).clamp(1, n) - 1;
        sorted[idx]
    };
    Some(SampleStats {
        count: n,
        min_bytes: sorted[0],
        max_bytes: sorted[n - 1],
        mean_bytes: samples.iter().map(|s| *s as f64).sum::<f64>() / n as f64,
        median_bytes: rank(50),
        p95_bytes: rank(95),
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemorySample {
    pub at_ms: u64,
    pub rss_bytes: u64,
    pub pss_bytes: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct MemorySummary {
    pub samples: usize,
    pub duration_ms: u64,
    pub peak_rss_bytes: u64,
    pub peak_pss_bytes: Option<u64>,
    /// Mean over the final idle window (page settled), like QA's idle RSS.
    pub idle_mean_rss_bytes: f64,
    pub idle_mean_pss_bytes: Option<f64>,
}

pub fn summarize_memory_samples(
    samples: &[MemorySample],
    idle_window_ms: u64,
) -> Option<MemorySummary> {
    let first = samples.first()?;
    let last_at = samples.iter().map(|s| s.at_ms).max().unwrap_or(first.at_ms);
    let window_start = last_at.saturating_sub(idle_window_ms);
    let idle: Vec<&MemorySample> = samples.iter().filter(|s| s.at_ms >= window_start).collect();
    let idle_pss: Vec<u64> = idle.iter().filter_map(|s| s.pss_bytes).collect();
    Some(MemorySummary {
        samples: samples.len(),
        duration_ms: last_at.saturating_sub(first.at_ms),
        peak_rss_bytes: samples.iter().map(|s| s.rss_bytes).max().unwrap_or(0),
        peak_pss_bytes: samples.iter().filter_map(|s| s.pss_bytes).max(),
        idle_mean_rss_bytes: idle.iter().map(|s| s.rss_bytes as f64).sum::<f64>()
            / idle.len().max(1) as f64,
        idle_mean_pss_bytes: if idle_pss.is_empty() {
            None
        } else {
            Some(idle_pss.iter().map(|s| *s as f64).sum::<f64>() / idle_pss.len() as f64)
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tab(id: TabId, engine: EngineKind, status: TabStatus, last_active_at: i64) -> TabPerfSample {
        TabPerfSample::new(id, Some(engine), status, last_active_at)
    }

    fn bg(id: TabId, engine: EngineKind, last_active_at: i64) -> TabPerfSample {
        tab(id, engine, TabStatus::Background, last_active_at)
    }

    #[test]
    fn parses_smaps_rollup_pss_rss_uss_swap() {
        let text = "\
00400000-7ffd0000 ---p 00000000 00:00 0                          [rollup]
Rss:              204800 kB
Pss:              163840 kB
Pss_Anon:         131072 kB
Pss_File:          32768 kB
Pss_Shmem:             0 kB
Shared_Clean:      40960 kB
Shared_Dirty:          0 kB
Private_Clean:     16384 kB
Private_Dirty:    147456 kB
Referenced:       204800 kB
Swap:               1024 kB
SwapPss:             512 kB
Locked:                0 kB
";
        let mem = parse_smaps_rollup(text);
        assert_eq!(mem.rss_bytes, Some(204800 * KIB));
        assert_eq!(mem.pss_bytes, Some(163840 * KIB));
        assert_eq!(mem.uss_bytes(), Some((16384 + 147456) * KIB));
        assert_eq!(mem.swap_pss_bytes, Some(512 * KIB));
        assert_eq!(
            mem.best_bytes(),
            Some((163840 * KIB, RamSource::MeasuredPss))
        );
    }

    #[test]
    fn parse_tolerates_garbage_and_missing_fields() {
        let mem = parse_smaps_rollup("Rss: not-a-number kB\nPss: -5 kB\nWeird: 10 kB\n");
        assert_eq!(mem, ProcMemory::default());
        assert_eq!(mem.best_bytes(), None);
        assert_eq!(mem.uss_bytes(), None);
        // Unknown unit is rejected, not silently treated as KiB.
        assert_eq!(parse_smaps_rollup("Rss: 10 MB\n").rss_bytes, None);
    }

    #[test]
    fn parses_proc_status_fallback() {
        let text = "Name:\tWebKitWebProcess\nVmHWM:\t  180000 kB\nVmRSS:\t  150000 kB\nRssAnon:\t  100000 kB\nRssFile:\t   50000 kB\nRssShmem:\t       0 kB\nVmSwap:\t    2048 kB\nThreads:\t12\n";
        let status = parse_proc_status(text);
        assert_eq!(status.rss_bytes, Some(150000 * KIB));
        assert_eq!(status.rss_hwm_bytes, Some(180000 * KIB));
        assert_eq!(status.threads, Some(12));
        let mem = ProcMemory::from(&status);
        assert_eq!(
            mem.best_bytes(),
            Some((150000 * KIB, RamSource::MeasuredRss))
        );
    }

    #[test]
    fn parses_proc_stat_with_parens_and_spaces_in_comm() {
        // comm = "Web Content (renderer)" — naive splitting breaks here.
        let text = "4242 (Web Content (renderer)) S 100 4242 4242 0 -1 4194304 1000 0 0 0 300 100 0 0 20 0 8 0 987654 500000000 25000 18446744073709551615";
        let stat = parse_proc_stat(text, 4096).unwrap();
        assert_eq!(stat.pid, 4242);
        assert_eq!(stat.comm, "Web Content (renderer)");
        assert_eq!(stat.ppid, 100);
        assert_eq!(stat.cpu_ticks(), 400);
        assert_eq!(stat.num_threads, 8);
        assert_eq!(stat.starttime_ticks, 987654);
        assert_eq!(stat.rss_bytes, 25000 * 4096);
        assert_eq!(parse_proc_stat("garbage", 4096), None);
    }

    #[test]
    fn parses_meminfo_and_psi() {
        let mem = parse_meminfo(
            "MemTotal:       10485760 kB\nMemFree:         1048576 kB\nMemAvailable:    5242880 kB\nCached:          2097152 kB\nSwapTotal:       4194304 kB\nSwapFree:        4194304 kB\n",
        );
        assert_eq!(mem.total_bytes, 10485760 * KIB);
        assert!((mem.available_fraction() - 0.5).abs() < 1e-9);
        assert_eq!(MemInfo::default().available_fraction(), 1.0);

        let psi = parse_memory_psi(
            "some avg10=6.25 avg60=2.00 avg300=0.50 total=123456\nfull avg10=1.50 avg60=0.25 avg300=0.00 total=654321\n",
        );
        assert_eq!(psi.some.avg10, 6.25);
        assert_eq!(psi.full.total_us, 654321);
    }

    #[test]
    fn totals_refuse_partial_pss() {
        let full = ProcMemory {
            rss_bytes: Some(200 * MIB),
            pss_bytes: Some(160 * MIB),
            private_dirty_bytes: Some(140 * MIB),
            ..Default::default()
        };
        let partial = ProcMemory {
            rss_bytes: Some(100 * MIB),
            ..Default::default()
        };
        let totals = total_memory(&[full, partial]);
        assert_eq!(totals.rss_bytes, 300 * MIB);
        assert_eq!(totals.pss_bytes, None, "partial PSS must not pose as total");
        assert_eq!(totals.pss_known_processes, 1);
        let totals = total_memory(&[full, full]);
        assert_eq!(totals.pss_bytes, Some(320 * MIB));
        assert_eq!(totals.uss_bytes, Some(280 * MIB));
        assert_eq!(total_memory(&[]).pss_bytes, None);
    }

    #[test]
    fn cpu_percent_from_ticks() {
        // 100 ticks at 100 Hz over 1 s = one full core.
        assert_eq!(cpu_percent(1000, 1100, 1000, 100), 100.0);
        assert_eq!(cpu_percent(1000, 1050, 1000, 100), 50.0);
        assert_eq!(cpu_percent(1000, 1000, 1000, 100), 0.0);
        assert_eq!(cpu_percent(1000, 1100, 0, 100), 0.0);
    }

    #[test]
    fn estimate_asleep_and_internal_are_zero() {
        let asleep = bg(1, EngineKind::Chromium, 0);
        let mut asleep = asleep;
        asleep.status = TabStatus::Asleep;
        asleep.measured_pss_bytes = Some(500 * MIB); // stale measurement
        let est = estimate_tab_ram(&asleep, 1, None);
        assert_eq!(est.bytes, 0);
        assert_eq!(est.source, RamSource::Discarded);

        let internal = TabPerfSample::new(2, None, TabStatus::Active, 0);
        let est = estimate_tab_ram(&internal, 1, None);
        assert_eq!((est.bytes, est.source), (0, RamSource::Internal));
    }

    #[test]
    fn estimate_prefers_pss_and_splits_shared_renderer() {
        let mut a = bg(1, EngineKind::Chromium, 0);
        a.renderer_pid = Some(777);
        a.measured_pss_bytes = Some(300 * MIB);
        a.measured_rss_bytes = Some(400 * MIB);
        let mut b = bg(2, EngineKind::Chromium, 0);
        b.renderer_pid = Some(777);
        b.measured_pss_bytes = Some(300 * MIB);
        let tabs = vec![a, b];
        let estimates = estimate_all_tabs(&tabs, None);
        assert_eq!(estimates[0].1.bytes, 150 * MIB);
        assert_eq!(estimates[0].1.source, RamSource::SharedPssShare);
        assert_eq!(estimates[0].1.shared_with, 2);
        let sum: u64 = estimates.iter().map(|(_, e)| e.bytes).sum();
        assert_eq!(sum, 300 * MIB, "shares sum back to the renderer total");
    }

    #[test]
    fn attribute_shared_remainder_sums_exactly() {
        let shares = attribute_shared(100, &[1, 2, 3]);
        assert_eq!(shares, vec![(1, 34), (2, 33), (3, 33)]);
        assert!(attribute_shared(100, &[]).is_empty());
    }

    #[test]
    fn prior_scales_with_page_weight_and_engine() {
        let mut media = bg(1, EngineKind::Chromium, 0);
        media.page_weight = PageWeight::Media;
        let est = estimate_tab_ram(&media, 1, None);
        assert_eq!(est.bytes, CHROMIUM_PRIOR_BYTES * 2500 / 1000);
        assert_eq!(est.source, RamSource::EnginePrior);
        let servo = bg(2, EngineKind::Servo, 0);
        assert!(estimate_tab_ram(&servo, 1, None).bytes < est.bytes);
    }

    #[test]
    fn estimator_blends_prior_with_observations() {
        let mut estimator = RamEstimator::new();
        let (cold, source) = estimator.estimate(EngineKind::WebKit, PageWeight::Normal);
        assert_eq!((cold, source), (WEBKIT_PRIOR_BYTES, RamSource::EnginePrior));
        assert!(!estimator.observe(EngineKind::WebKit, 0));
        assert!(!estimator.observe(EngineKind::WebKit, 64 * GIB));
        for _ in 0..10 {
            assert!(estimator.observe(EngineKind::WebKit, 200 * MIB));
        }
        let (learned, source) = estimator.estimate(EngineKind::WebKit, PageWeight::Normal);
        assert_eq!(source, RamSource::LearnedPrior);
        // Shrunk toward the 96 MiB prior, but clearly moved toward 200 MiB.
        assert!(
            learned > 160 * MIB && learned < 200 * MIB,
            "learned={learned}"
        );
        assert_eq!(estimator.sample_count(EngineKind::WebKit), 10);
        // Other engines untouched.
        assert_eq!(estimator.sample_count(EngineKind::Servo), 0);
    }

    #[test]
    fn budget_never_exceeds_hard_ceilings_on_big_machines() {
        let budget = RendererBudget::for_system_ram(32 * GIB);
        assert_eq!(budget.max_background_live, MAX_AWAKE_BACKGROUND);
        assert_eq!(budget.max_chromium_renderers, MAX_CEF_RENDERER_LIMIT);
        assert!(budget.soft_ram_bytes <= 1536 * MIB);
        assert!(budget.hard_ram_bytes <= 2048 * MIB);
        assert!(budget.hard_ram_bytes >= budget.soft_ram_bytes);
    }

    #[test]
    fn budget_shrinks_on_small_machines_and_honors_settings() {
        let small = RendererBudget::for_system_ram(4 * GIB);
        assert_eq!(small.max_background_live, 2);
        assert_eq!(small.max_chromium_renderers, 1);
        assert_eq!(small.max_live_tabs, 3);
        // User settings can only tighten, never loosen past the machine tier.
        let tightened = RendererBudget::from_settings(1, 1, 16 * GIB);
        assert_eq!(tightened.max_background_live, 1);
        assert_eq!(tightened.max_chromium_renderers, 1);
        let loosened = RendererBudget::from_settings(99, 99, 4 * GIB);
        assert_eq!(loosened.max_background_live, 2);
        assert_eq!(loosened.max_chromium_renderers, 1);
        assert_eq!(RendererBudget::for_system_ram(0), RendererBudget::default());
    }

    #[test]
    fn evaluate_counts_shared_renderer_once_unknown_pid_conservatively() {
        let mut a = tab(1, EngineKind::Chromium, TabStatus::Active, 100);
        a.renderer_pid = Some(10);
        let mut b = bg(2, EngineKind::Chromium, 90);
        b.renderer_pid = Some(10); // same renderer as active tab
        let c = bg(3, EngineKind::Chromium, 80); // no PID: own renderer
        let report = evaluate_budget(&[a, b, c], &RendererBudget::default(), None);
        assert_eq!(report.chromium_renderers, 2);
        assert_eq!(report.live_tabs, 3);
        assert_eq!(report.background_live, 2);
        assert_eq!(report.excess_chromium_renderers, 0);
    }

    #[test]
    fn spawn_decision_blocks_at_renderer_cap() {
        let budget = RendererBudget::default();
        let mut tabs = vec![tab(1, EngineKind::Chromium, TabStatus::Active, 100)];
        tabs[0].renderer_pid = Some(10);
        let mut second = bg(2, EngineKind::Chromium, 90);
        second.renderer_pid = Some(11);
        tabs.push(second);
        // Two CEF renderers already: a third must discard first.
        assert_eq!(
            spawn_decision(EngineKind::Chromium, true, &tabs, &budget, None),
            SpawnDecision::DiscardFirst {
                reason: SpawnBlockReason::RendererCap
            }
        );
        // WebKit is a different pool.
        assert_eq!(
            spawn_decision(EngineKind::WebKit, true, &tabs, &budget, None),
            SpawnDecision::Allow
        );
        // If the background tab is pinned, nothing may be discarded.
        tabs[1].pinned = true;
        assert_eq!(
            spawn_decision(EngineKind::Chromium, true, &tabs, &budget, None),
            SpawnDecision::DenyProtected {
                reason: SpawnBlockReason::RendererCap
            }
        );
    }

    #[test]
    fn pressure_combines_budget_meminfo_and_psi() {
        let report = evaluate_budget(&[], &RendererBudget::default(), None);
        assert_eq!(pressure_level(&report, None, None), PressureLevel::Normal);
        let low = MemInfo {
            total_bytes: 10 * GIB,
            available_bytes: GIB, // 10%
            ..Default::default()
        };
        assert_eq!(
            pressure_level(&report, Some(&low), None),
            PressureLevel::Soft
        );
        let critical = MemInfo {
            available_bytes: 256 * MIB,
            ..low
        };
        assert_eq!(
            pressure_level(&report, Some(&critical), None),
            PressureLevel::Hard
        );
        let psi = MemoryPsi {
            some: PsiLine {
                avg10: 9.0,
                ..Default::default()
            },
            full: PsiLine {
                avg10: 2.0,
                ..Default::default()
            },
        };
        assert_eq!(
            pressure_level(&report, None, Some(&psi)),
            PressureLevel::Hard
        );
    }

    #[test]
    fn discard_idle_lru_and_protection() {
        let now = 10_000;
        let mut tabs = vec![
            tab(1, EngineKind::WebKit, TabStatus::Active, now),
            bg(2, EngineKind::WebKit, now - 400), // idle-expired, oldest
            bg(3, EngineKind::WebKit, now - 350), // idle-expired
            bg(4, EngineKind::WebKit, now - 10),  // fresh
        ];
        tabs[1].pinned = false;
        let mut pinned_old = bg(5, EngineKind::WebKit, now - 900);
        pinned_old.pinned = true;
        let mut form_old = bg(6, EngineKind::WebKit, now - 800);
        form_old.has_unsaved_form = true;
        let mut audible_old = bg(7, EngineKind::WebKit, now - 700);
        audible_old.audible = true;
        tabs.extend([pinned_old, form_old, audible_old]);
        // Wide budget so only the idle schedule acts.
        let budget = RendererBudget {
            max_live_tabs: 6,
            max_background_live: 4,
            ..RendererBudget::default()
        };
        let plan = plan_discard(
            &tabs,
            &budget,
            &DiscardPolicy::default(),
            PressureLevel::Normal,
            now,
            None,
        );
        let ids: Vec<TabId> = plan.actions.iter().map(|a| a.tab_id).collect();
        assert_eq!(ids, vec![2, 3], "LRU order, protected tabs untouched");
        assert!(plan
            .actions
            .iter()
            .all(|a| a.reason == DiscardReason::IdleTimeout));
        assert!(plan.protected_tabs.contains(&5));
        assert!(plan.protected_tabs.contains(&6));
        assert!(plan.protected_tabs.contains(&7));
    }

    #[test]
    fn discard_stops_as_soon_as_budget_is_met() {
        let now = 1_000;
        // Active + 6 background, cap is 4 background: exactly 2 discards,
        // the two oldest, even though none is idle-expired.
        let mut tabs = vec![tab(1, EngineKind::Servo, TabStatus::Active, now)];
        for i in 0..6 {
            tabs.push(bg(10 + i, EngineKind::Servo, now - 100 + i as i64 * 10));
        }
        let plan = plan_discard(
            &tabs,
            &RendererBudget::default(),
            &DiscardPolicy::default(),
            PressureLevel::Normal,
            now,
            None,
        );
        let ids: Vec<TabId> = plan.actions.iter().map(|a| a.tab_id).collect();
        assert_eq!(ids, vec![10, 11]);
        assert_eq!(plan.projected_background_live, 4);
        assert!(!plan.still_over_live_cap);
    }

    #[test]
    fn shared_renderer_frees_nothing_until_last_tab() {
        let now = 1_000;
        let mut tabs = vec![tab(1, EngineKind::WebKit, TabStatus::Active, now)];
        // Three background tabs on one CEF renderer, 300 MiB PSS total.
        for i in 0..3 {
            let mut t = bg(10 + i, EngineKind::Chromium, now - 400 + i as i64);
            t.renderer_pid = Some(555);
            t.measured_pss_bytes = Some(300 * MIB);
            tabs.push(t);
        }
        let plan = plan_discard(
            &tabs,
            &RendererBudget::default(),
            &DiscardPolicy::default(),
            PressureLevel::Normal,
            now,
            None,
        );
        assert_eq!(plan.actions.len(), 3, "all idle-expired");
        assert_eq!(plan.actions[0].est_freed_bytes, 0);
        assert_eq!(plan.actions[1].est_freed_bytes, 0);
        assert_eq!(plan.actions[2].est_freed_bytes, 300 * MIB);
        assert_eq!(plan.freed_bytes, 300 * MIB);
    }

    #[test]
    fn renderer_cap_prefers_sole_owner_over_shared() {
        let now = 1_000;
        let mut tabs = vec![tab(1, EngineKind::WebKit, TabStatus::Active, now)];
        // Oldest tab shares a renderer with the next one; discarding it
        // alone would not reduce the renderer count. The sole-owner tab is
        // newer but is the one whose discard fixes the cap.
        let mut shared_a = bg(10, EngineKind::Chromium, now - 200);
        shared_a.renderer_pid = Some(100);
        let mut shared_b = bg(11, EngineKind::Chromium, now - 190);
        shared_b.renderer_pid = Some(100);
        let mut sole = bg(12, EngineKind::Chromium, now - 180);
        sole.renderer_pid = Some(200);
        let mut third = bg(13, EngineKind::Chromium, now - 170);
        third.renderer_pid = Some(300);
        tabs.extend([shared_a, shared_b, sole, third]);
        // 3 CEF renderers > cap 2.
        let plan = plan_discard(
            &tabs,
            &RendererBudget::default(),
            &DiscardPolicy::default(),
            PressureLevel::Normal,
            now,
            None,
        );
        assert_eq!(plan.actions.len(), 1);
        assert_eq!(plan.actions[0].tab_id, 12);
        assert_eq!(plan.actions[0].reason, DiscardReason::RendererLimit);
        assert!(!plan.still_over_renderer_cap);
    }

    #[test]
    fn soft_watermark_alone_does_not_discard_without_pressure() {
        let now = 1_000;
        let mut heavy = bg(2, EngineKind::Chromium, now - 120);
        heavy.measured_pss_bytes = Some(1400 * MIB); // over soft, under hard
        let tabs = vec![tab(1, EngineKind::WebKit, TabStatus::Active, now), heavy];
        let budget = RendererBudget::default();
        let calm = plan_discard(
            &tabs,
            &budget,
            &DiscardPolicy::default(),
            PressureLevel::Normal,
            now,
            None,
        );
        assert!(calm.is_empty(), "hysteresis: soft alone is not a trigger");
        let pressured = plan_discard(
            &tabs,
            &budget,
            &DiscardPolicy::default(),
            PressureLevel::Soft,
            now,
            None,
        );
        assert_eq!(pressured.actions.len(), 1);
        assert_eq!(pressured.actions[0].reason, DiscardReason::RamSoftWatermark);
    }

    #[test]
    fn hard_pressure_relaxes_min_idle_but_never_protection() {
        let now = 1_000;
        let mut fresh_heavy = bg(2, EngineKind::Chromium, now - 5);
        fresh_heavy.measured_pss_bytes = Some(3 * GIB);
        let mut pinned_heavy = bg(3, EngineKind::Chromium, now - 500);
        pinned_heavy.pinned = true;
        pinned_heavy.measured_pss_bytes = Some(3 * GIB);
        pinned_heavy.renderer_pid = Some(999);
        fresh_heavy.renderer_pid = Some(998);
        let tabs = vec![
            tab(1, EngineKind::WebKit, TabStatus::Active, now),
            fresh_heavy,
            pinned_heavy,
        ];
        let plan = plan_discard(
            &tabs,
            &RendererBudget::default(),
            &DiscardPolicy::default(),
            PressureLevel::Hard,
            now,
            None,
        );
        let ids: Vec<TabId> = plan.actions.iter().map(|a| a.tab_id).collect();
        assert_eq!(
            ids,
            vec![2],
            "fresh tab goes under hard pressure, pinned stays"
        );
        assert!(
            plan.still_over_hard_ram,
            "pinned tab alone busts the watermark"
        );
    }

    #[test]
    fn discard_policy_clamps_to_product_ceiling() {
        let mut policy = DiscardPolicy {
            idle_secs: 3600,
            pressure_min_idle_secs: 9999,
            hard_min_idle_secs: 9999,
        };
        policy.sanitize();
        assert_eq!(policy.idle_secs, 300);
        assert!(policy.pressure_min_idle_secs <= 300);
        assert!(policy.hard_min_idle_secs <= policy.pressure_min_idle_secs);
    }

    #[test]
    fn summarize_bytes_median_p95() {
        let stats = summarize_bytes(&[10, 20, 30, 40, 100]).unwrap();
        assert_eq!(stats.median_bytes, 30);
        assert_eq!(stats.p95_bytes, 100);
        assert_eq!(stats.min_bytes, 10);
        assert_eq!(stats.mean_bytes, 40.0);
        assert_eq!(summarize_bytes(&[]), None);
        assert_eq!(summarize_bytes(&[7]).unwrap().p95_bytes, 7);
    }

    #[test]
    fn summarize_memory_samples_peak_and_idle_window() {
        let samples: Vec<MemorySample> = (0..=10)
            .map(|i| MemorySample {
                at_ms: i * 1000,
                rss_bytes: if i == 3 { 500 * MIB } else { 200 * MIB },
                pss_bytes: Some(160 * MIB),
            })
            .collect();
        let summary = summarize_memory_samples(&samples, 3000).unwrap();
        assert_eq!(summary.peak_rss_bytes, 500 * MIB);
        assert_eq!(summary.peak_pss_bytes, Some(160 * MIB));
        assert_eq!(summary.idle_mean_rss_bytes, 200.0 * MIB as f64);
        assert_eq!(summary.duration_ms, 10_000);
        assert_eq!(summarize_memory_samples(&[], 3000), None);
    }
}

// ---------------------------------------------------------------------------
// Frame pacing: free 60–1000 Hz, adaptive to the real display
// ---------------------------------------------------------------------------

/// How the shell/engines pace frames. No fixed 60/75 cap: the rate
/// follows the real refresh rate of the display showing the window
/// (Wayland/GNOME, multi-monitor), clamped to 1–1000 Hz. A 75 Hz
/// panel still shows at most 75 fps — the code just never locks
/// itself below what the hardware can present.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FramePacingMode {
    /// Fastest display attached (up to 1000 Hz).
    Free,
    /// Display currently containing the window.
    #[default]
    Auto,
    /// Battery saver: at most 60 Hz.
    PowerSave,
}

impl FramePacingMode {
    pub fn parse(value: Option<&str>) -> Self {
        match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
            Some("free" | "tu-do" | "max") => Self::Free,
            Some("powersave" | "power-save" | "battery" | "tiet-kiem") => Self::PowerSave,
            _ => Self::Auto,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Free => "free",
            Self::Auto => "auto",
            Self::PowerSave => "powersave",
        }
    }
}

/// Resolve the frame-rate ceiling for a mode. `window_hz` = refresh
/// rate of the monitor containing the window, `max_hz` = fastest
/// attached monitor; 0/None = unknown (headless). Result 1–1000.
pub fn resolve_frame_rate(mode: FramePacingMode, window_hz: Option<u32>, max_hz: Option<u32>) -> u32 {
    let sane = |hz: Option<u32>| hz.filter(|h| *h >= 24 && *h <= 1000);
    let rate = match mode {
        FramePacingMode::Free => sane(max_hz).or_else(|| sane(window_hz)).unwrap_or(240),
        FramePacingMode::Auto => sane(window_hz).or_else(|| sane(max_hz)).unwrap_or(60),
        FramePacingMode::PowerSave => sane(window_hz).unwrap_or(60).min(60),
    };
    rate.clamp(1, 1000)
}

#[cfg(test)]
mod frame_pacing_tests {
    use super::*;
    #[test]
    fn pacing_follows_display_60_to_1000() {
        // PhiShadow panel: 75 Hz shows 75, code does not lock 60.
        assert_eq!(resolve_frame_rate(FramePacingMode::Auto, Some(75), Some(75)), 75);
        assert_eq!(resolve_frame_rate(FramePacingMode::Free, Some(75), Some(240)), 240);
        assert_eq!(resolve_frame_rate(FramePacingMode::Free, Some(60), Some(1000)), 1000);
        assert_eq!(resolve_frame_rate(FramePacingMode::Auto, Some(1000), None), 1000);
        assert_eq!(resolve_frame_rate(FramePacingMode::PowerSave, Some(240), Some(240)), 60);
        assert_eq!(resolve_frame_rate(FramePacingMode::Auto, None, None), 60);
        assert_eq!(resolve_frame_rate(FramePacingMode::Free, None, None), 240);
        assert_eq!(FramePacingMode::parse(Some("free")), FramePacingMode::Free);
        assert_eq!(FramePacingMode::parse(Some("garbage")), FramePacingMode::Auto);
    }
}
