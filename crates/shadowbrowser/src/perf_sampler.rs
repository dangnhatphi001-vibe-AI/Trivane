//! Perf sampler: the `/proc` IO layer behind tab RAM numbers.
//!
//! `shadow_core::perf` is deliberately pure (parsers over text, estimation,
//! budget, discard planning). This module is the other half: it walks the
//! real process tree under the shell, reads PSS/RSS per process, classifies
//! each process by engine role, and attributes RAM to tabs.
//!
//! Honesty rules (the whole point of this module):
//!
//! - **PSS first, RSS labelled.** Totals prefer PSS from
//!   `/proc/<pid>/smaps_rollup`; RSS (from `smaps_rollup` or the cheaper
//!   `/proc/<pid>/status`) is only a fallback and always carries its
//!   [`RamSource`]. Summed RSS double-counts shared pages (`libcef.so` is
//!   mapped by every CEF renderer), so an RSS total is an upper bound, not
//!   "RAM used".
//! - **A partial total is not a total.** If any process in the tree has no
//!   PSS, [`TreeSample::totals`]`.pss_bytes` is `None` (core
//!   `total_memory` enforces this) and [`TreeSample::complete`] is `false`.
//!   Callers show "chưa đo đủ", never a quietly-too-small number.
//! - **Attribution is labelled by strength.** A tab whose renderer PID is
//!   known (Servo today: one `servoshell` per tab) gets an exact measured
//!   number. Tabs without a PID (CEF tabs share one helper; WebKitGTK does
//!   not hand us a WebProcess PID yet) get an even share of that engine's
//!   measured renderer *pool* — the pool total is measured, the per-tab
//!   split is an average, and [`AttributionKind::EnginePoolShare`] says so.
//!   Only when no renderer process exists at all does the engine prior from
//!   `shadow_core::perf` apply, labelled `EnginePrior`/`LearnedPrior`.
//! - **Shared overhead belongs to no tab.** The shell, the CEF browser/GPU/
//!   utility processes and `WebKitNetworkProcess` are reported separately
//!   ([`AttributionReport::overhead_totals`]) so `overhead + Σ tabs +
//!   unattributed` reconciles with the tree total instead of inflating
//!   whichever tab happens to be active.
//! - **PID hints are verified, not trusted.** A hinted PID must be in the
//!   sampled tree, must have the renderer role of the tab's engine, and —
//!   when the caller supplies it — must match the recorded `starttime`, so
//!   a recycled PID is never billed to a tab. Rejections are reported in
//!   [`TabRamSample::hint_problem`], not silently swallowed.
//! - **No cmdline retention.** `argv` may contain URLs; only the executable
//!   basename and the CEF `--type=` role survive classification.
//!
//! Cost: one sample reads `/proc/<pid>/stat` for every process on the
//! system (cheap, to build the parent map) plus `smaps_rollup` for tree
//! members only. `smaps_rollup` walks page tables, so sample on a timer
//! (every 2–5 s, or on tab open/close/discard), never per frame.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use shadow_core::engine::EngineKind;
use shadow_core::palette::format_ram;
use shadow_core::perf::{
    attribute_shared, estimate_tab_ram, parse_proc_stat, parse_proc_status, parse_smaps_rollup,
    total_memory, MemoryTotals, PageWeight, ProcMemory, RamEstimator, RamSource, TabPerfSample,
    TabRamEstimate,
};
use shadow_core::tab::{TabId, TabStatus};

// ---------------------------------------------------------------------------
// Process classification
// ---------------------------------------------------------------------------

/// What a process in the tree *is*, as far as RAM attribution cares.
/// Renderer roles can be billed to tabs; everything else is shared overhead.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcessRole {
    /// The Trivane shell itself (GTK UI, no web content).
    Shell,
    /// One `servoshell` per Servo tab — directly attributable.
    ServoRenderer,
    /// `WebKitWebProcess`: one per WebKitGTK WebView (usually per tab).
    WebKitWeb,
    /// `WebKitNetworkProcess`: shared by all WebKit tabs.
    WebKitNetwork,
    /// `WebKitGPUProcess` when present: shared.
    WebKitGpu,
    /// The `shadow-cef` browser process (no `--type=`): shared by all
    /// Chromium tabs.
    CefBrowser,
    /// CEF `--type=renderer`: hosts one or more Chromium tabs; which ones
    /// is not reported by the helper yet, hence pool attribution.
    CefRenderer,
    CefGpu,
    /// CEF `--type=utility` / `crashpad-handler` / `zygote` / anything else.
    CefUtility,
    /// Anything else in the tree (helpers, future engines, surprises).
    /// Counted in the tree total and in overhead, never billed to a tab.
    Other,
}

impl ProcessRole {
    pub const ALL: [ProcessRole; 10] = [
        ProcessRole::Shell,
        ProcessRole::ServoRenderer,
        ProcessRole::WebKitWeb,
        ProcessRole::WebKitNetwork,
        ProcessRole::WebKitGpu,
        ProcessRole::CefBrowser,
        ProcessRole::CefRenderer,
        ProcessRole::CefGpu,
        ProcessRole::CefUtility,
        ProcessRole::Other,
    ];

    pub fn engine(self) -> Option<EngineKind> {
        match self {
            ProcessRole::ServoRenderer => Some(EngineKind::Servo),
            ProcessRole::WebKitWeb | ProcessRole::WebKitNetwork | ProcessRole::WebKitGpu => {
                Some(EngineKind::WebKit)
            }
            ProcessRole::CefBrowser
            | ProcessRole::CefRenderer
            | ProcessRole::CefGpu
            | ProcessRole::CefUtility => Some(EngineKind::Chromium),
            ProcessRole::Shell | ProcessRole::Other => None,
        }
    }

    /// Holds web content for (at least) one tab; its RAM is tab RAM.
    pub fn is_renderer(self) -> bool {
        matches!(
            self,
            ProcessRole::ServoRenderer | ProcessRole::WebKitWeb | ProcessRole::CefRenderer
        )
    }

    /// Fixed cost of having the engine up at all. Discarding tabs does not
    /// free this until the last tab of the engine goes away.
    pub fn is_shared_overhead(self) -> bool {
        !self.is_renderer()
    }

    pub fn label(self) -> &'static str {
        match self {
            ProcessRole::Shell => "shell",
            ProcessRole::ServoRenderer => "servo renderer",
            ProcessRole::WebKitWeb => "webkit web",
            ProcessRole::WebKitNetwork => "webkit network",
            ProcessRole::WebKitGpu => "webkit gpu",
            ProcessRole::CefBrowser => "cef browser",
            ProcessRole::CefRenderer => "cef renderer",
            ProcessRole::CefGpu => "cef gpu",
            ProcessRole::CefUtility => "cef utility",
            ProcessRole::Other => "other",
        }
    }
}

/// Basename of an `argv[0]` (or any path). `argv[0]` may be a bare name, a
/// full path, or occasionally empty for kernel-spawned helpers.
fn exe_basename(argv0: &str) -> &str {
    argv0.rsplit('/').next().unwrap_or(argv0)
}

/// Parse `/proc/<pid>/cmdline`: NUL-separated argv, usually with a trailing
/// NUL. Empty entries are dropped; non-UTF8 bytes are lossy-converted
/// (classification only needs ASCII names and `--type=`).
pub fn parse_cmdline(bytes: &[u8]) -> Vec<String> {
    bytes
        .split(|b| *b == 0)
        .filter(|part| !part.is_empty())
        .map(|part| String::from_utf8_lossy(part).into_owned())
        .collect()
}

/// Process state character from a `/proc/<pid>/stat` line (field 3, right
/// after the parenthesised `comm`, which may itself contain spaces and
/// parentheses — hence scanning from the *last* `)`).
pub fn parse_stat_state(text: &str) -> Option<char> {
    let close = text.rfind(')')?;
    text[close + 1..].split_whitespace().next()?.chars().next()
}

/// Classify one process from its `comm` and argv.
///
/// `comm` is truncated to 15 visible chars by the kernel
/// (`WebKitWebProces`, `WebKitNetworkPr`), so WebKit matching is by prefix
/// and prefers `argv[0]` when present. CEF subprocesses are recognised by
/// `--type=` even if the helper binary was renamed — anything in our tree
/// carrying `--type=renderer` is a Chromium renderer. Unknown CEF `--type=`
/// values fall into [`ProcessRole::CefUtility`] (overhead), never into a
/// renderer role: misclassifying overhead as tab RAM would let the discard
/// planner "free" RAM that discarding cannot actually free.
pub fn classify_process(comm: &str, argv: &[String]) -> ProcessRole {
    let exe = argv
        .first()
        .map(|a| exe_basename(a))
        .filter(|name| !name.is_empty())
        .unwrap_or(comm);
    let cef_type = argv.iter().find_map(|arg| arg.strip_prefix("--type="));

    // Name-identified engines first: servoshell/WebKit never carry --type=.
    if exe == "servoshell" || comm == "servoshell" {
        return ProcessRole::ServoRenderer;
    }
    if exe.starts_with("WebKitWeb") || comm.starts_with("WebKitWeb") {
        return ProcessRole::WebKitWeb;
    }
    if exe.starts_with("WebKitNetwork") || comm.starts_with("WebKitNetwork") {
        return ProcessRole::WebKitNetwork;
    }
    if exe.starts_with("WebKitGPU") || comm.starts_with("WebKitGPU") {
        return ProcessRole::WebKitGpu;
    }

    match cef_type {
        Some("renderer") => return ProcessRole::CefRenderer,
        Some("gpu-process") => return ProcessRole::CefGpu,
        Some(_) => return ProcessRole::CefUtility,
        None => {}
    }

    if exe == "shadow-cef" || exe == "shadow_cef" || comm == "shadow-cef" {
        return ProcessRole::CefBrowser;
    }
    if exe == "shadowbrowser" || comm == "shadowbrowser" {
        return ProcessRole::Shell;
    }
    ProcessRole::Other
}

// ---------------------------------------------------------------------------
// Tree sampling
// ---------------------------------------------------------------------------

/// Where one process's memory figures came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryReadSource {
    /// `smaps_rollup` read and carried PSS.
    SmapsRollup,
    /// No PSS available; RSS came from `status` (or an RSS-only rollup).
    /// PSS for this process is unknown, so tree PSS total is `None`.
    RssOnly,
    /// Zombie: the process holds no pages, zero is a measurement.
    ZombieZero,
    /// Died mid-sample, permission denied (hidepid/other uid), or no
    /// `smaps_rollup` on this kernel and `status` unreadable too.
    Unavailable,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessSample {
    pub pid: u32,
    pub ppid: u32,
    /// Distance from the nearest sampled root (root = 0).
    pub depth: usize,
    pub comm: String,
    /// Executable basename only — never the full argv (may contain URLs).
    pub exe_name: String,
    pub role: ProcessRole,
    pub state: Option<char>,
    /// `starttime` ticks from `stat`; with the PID it identifies one
    /// process incarnation (PID-reuse guard for tab hints).
    pub starttime_ticks: u64,
    /// utime+stime ticks; feed two samples to `shadow_core::perf::cpu_percent`.
    pub cpu_ticks: u64,
    pub num_threads: u64,
    pub memory: ProcMemory,
    pub memory_source: MemoryReadSource,
}

impl ProcessSample {
    pub fn is_zombie(&self) -> bool {
        self.state == Some('Z')
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoleTotals {
    pub role: ProcessRole,
    pub totals: MemoryTotals,
}

/// Renderer processes of one engine, as a pool. `pss_bytes` is `Some` only
/// when *every* pool process reported PSS; `rss_bytes` is the sum of the
/// known RSS values with `rss_known_processes` saying how many that was.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PoolSummary {
    pub engine: Option<EngineKind>,
    pub processes: usize,
    pub pss_bytes: Option<u64>,
    pub rss_bytes: u64,
    pub rss_known_processes: usize,
}

impl PoolSummary {
    /// Best pool total without mixing PSS and RSS in one sum:
    /// `(bytes, is_pss)`, `None` when neither is complete.
    pub fn best(&self) -> Option<(u64, bool)> {
        if let Some(pss) = self.pss_bytes {
            Some((pss, true))
        } else if self.processes > 0 && self.rss_known_processes == self.processes {
            Some((self.rss_bytes, false))
        } else {
            None
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TreeSample {
    pub sampled_at_unix_ms: u64,
    pub root_pids: Vec<u32>,
    /// Roots that did not exist (already exited, or wrong PID).
    pub missing_root_pids: Vec<u32>,
    /// BFS order from the roots, children sorted by PID (deterministic).
    pub processes: Vec<ProcessSample>,
    pub totals: MemoryTotals,
    /// Per-role totals, only roles present, in [`ProcessRole::ALL`] order.
    pub by_role: Vec<RoleTotals>,
    /// Processes on the whole system whose `stat` was read to build the
    /// parent map (cost accounting for the sampler itself).
    pub scanned_processes: usize,
    /// Tree members whose memory could not be read at all.
    pub unreadable_processes: usize,
    /// A configured cap cut the scan or the tree short.
    pub truncated: bool,
    /// Every root found, nothing truncated/unreadable, PSS known for all:
    /// only then is `totals.pss_bytes` the whole tree's RAM.
    pub complete: bool,
}

impl TreeSample {
    pub fn get(&self, pid: u32) -> Option<&ProcessSample> {
        self.processes.iter().find(|p| p.pid == pid)
    }

    pub fn role_totals(&self, role: ProcessRole) -> Option<MemoryTotals> {
        self.by_role
            .iter()
            .find(|r| r.role == role)
            .map(|r| r.totals)
    }

    pub fn renderers(&self, engine: EngineKind) -> impl Iterator<Item = &ProcessSample> {
        self.processes
            .iter()
            .filter(move |p| p.role.is_renderer() && p.role.engine() == Some(engine))
    }

    pub fn renderer_pool(&self, engine: EngineKind) -> PoolSummary {
        pool_summary(engine, self.renderers(engine))
    }

    /// Shell + engine fixed costs: everything not billed to a tab.
    pub fn overhead_totals(&self) -> MemoryTotals {
        let memories: Vec<ProcMemory> = self
            .processes
            .iter()
            .filter(|p| p.role.is_shared_overhead())
            .map(|p| p.memory)
            .collect();
        total_memory(&memories)
    }

    pub fn renderer_totals(&self) -> MemoryTotals {
        let memories: Vec<ProcMemory> = self
            .processes
            .iter()
            .filter(|p| p.role.is_renderer())
            .map(|p| p.memory)
            .collect();
        total_memory(&memories)
    }
}

fn pool_summary<'a>(
    engine: EngineKind,
    processes: impl Iterator<Item = &'a ProcessSample>,
) -> PoolSummary {
    let mut pool = PoolSummary {
        engine: Some(engine),
        ..PoolSummary::default()
    };
    let mut pss_sum = 0u64;
    let mut pss_known = 0usize;
    for proc in processes {
        pool.processes += 1;
        if let Some(pss) = proc.memory.pss_bytes {
            pss_sum = pss_sum.saturating_add(pss);
            pss_known += 1;
        }
        if let Some(rss) = proc.memory.rss_bytes {
            pool.rss_bytes = pool.rss_bytes.saturating_add(rss);
            pool.rss_known_processes += 1;
        }
    }
    if pool.processes > 0 && pss_known == pool.processes {
        pool.pss_bytes = Some(pss_sum);
    }
    pool
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SamplerConfig {
    /// Injectable for tests (fake proc tree) and containers.
    pub proc_root: PathBuf,
    pub page_size_bytes: u64,
    /// Bound on tree members sampled (a runaway helper must not make the
    /// sampler itself the memory problem).
    pub max_tree_processes: usize,
    /// Bound on system-wide `stat` reads while building the parent map.
    pub max_scanned_processes: usize,
}

impl Default for SamplerConfig {
    fn default() -> Self {
        Self {
            proc_root: PathBuf::from("/proc"),
            page_size_bytes: detect_page_size(),
            max_tree_processes: 512,
            max_scanned_processes: 16_384,
        }
    }
}

fn detect_page_size() -> u64 {
    // SAFETY: sysconf with a valid name has no preconditions.
    let value = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    if value > 0 {
        value as u64
    } else {
        4096
    }
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Read one process's memory: `smaps_rollup` first (PSS), `status` to fill
/// RSS gaps. Never fabricates: missing stays `None`.
fn read_memory(proc_root: &Path, pid: u32, state: Option<char>) -> (ProcMemory, MemoryReadSource) {
    if state == Some('Z') {
        return (
            ProcMemory {
                rss_bytes: Some(0),
                pss_bytes: Some(0),
                ..ProcMemory::default()
            },
            MemoryReadSource::ZombieZero,
        );
    }
    let dir = proc_root.join(pid.to_string());
    let mut memory = std::fs::read_to_string(dir.join("smaps_rollup"))
        .map(|text| parse_smaps_rollup(&text))
        .unwrap_or_default();
    if memory.rss_bytes.is_none() || memory.pss_bytes.is_none() {
        if let Ok(text) = std::fs::read_to_string(dir.join("status")) {
            let status = parse_proc_status(&text);
            if memory.rss_bytes.is_none() {
                memory.rss_bytes = status.rss_bytes;
            }
            if memory.swap_bytes.is_none() {
                memory.swap_bytes = status.swap_bytes;
            }
        }
    }
    let source = if memory.pss_bytes.is_some() {
        MemoryReadSource::SmapsRollup
    } else if memory.rss_bytes.is_some() {
        MemoryReadSource::RssOnly
    } else {
        MemoryReadSource::Unavailable
    };
    (memory, source)
}

// ---------------------------------------------------------------------------
// Tab attribution
// ---------------------------------------------------------------------------

/// What the UI knows about one tab for attribution. `renderer_pid` is the
/// Servo PID today; CEF/WebKit tabs pass `None` until the helper/binding
/// reports per-tab renderer PIDs, and get pool shares meanwhile.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TabProcessHint {
    pub tab_id: TabId,
    /// `None` = internal page, no renderer.
    pub engine: Option<EngineKind>,
    pub status: TabStatus,
    pub renderer_pid: Option<u32>,
    /// `starttime_ticks` captured when the PID was recorded; guards
    /// against billing a recycled PID to this tab.
    pub renderer_starttime_ticks: Option<u64>,
    pub page_weight: PageWeight,
}

impl TabProcessHint {
    pub fn new(tab_id: TabId, engine: Option<EngineKind>, status: TabStatus) -> Self {
        Self {
            tab_id,
            engine,
            status,
            renderer_pid: None,
            renderer_starttime_ticks: None,
            page_weight: PageWeight::Normal,
        }
    }

    pub fn with_renderer_pid(mut self, pid: u32, starttime_ticks: Option<u64>) -> Self {
        self.renderer_pid = Some(pid);
        self.renderer_starttime_ticks = starttime_ticks;
        self
    }

    fn is_live(&self) -> bool {
        self.engine.is_some() && self.status != TabStatus::Asleep
    }
}

/// How strongly a tab's number is grounded. UI rendering: exact figures
/// plain (`163 MB`), everything else with `~` and a source note.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttributionKind {
    /// Asleep/discarded: really zero, no renderer exists.
    Discarded,
    /// Internal page: rendered by the shell, zero renderer RAM.
    Internal,
    /// This tab alone owns the measured renderer process.
    MeasuredRenderer,
    /// Several tabs share one measured renderer PID; split evenly, shares
    /// sum back to the measured total.
    SharedRenderer,
    /// No per-tab PID: even share of the engine's measured renderer pool.
    /// Pool total is measured; the split is an average, not a measurement
    /// of this tab (a heavy tab and a light tab show the same number).
    EnginePoolShare,
    /// No renderer process found/usable: engine prior (possibly learned).
    Prior,
}

/// Why a supplied renderer PID was not used. Reported, never silent:
/// a stale hint usually means the renderer died or the PID was recycled.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HintProblem {
    PidNotInTree,
    /// Same PID, different `starttime`: the original renderer is gone and
    /// the PID now belongs to something else.
    PidReused,
    /// PID is in the tree but is not a renderer of this tab's engine
    /// (e.g. points at the CEF browser process or another engine).
    PidRoleMismatch {
        found: ProcessRole,
    },
    /// Renderer found but its memory could not be read.
    MemoryUnavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TabRamSample {
    pub tab_id: TabId,
    pub engine: Option<EngineKind>,
    pub estimate: TabRamEstimate,
    pub attribution: AttributionKind,
    /// Renderer PID actually billed (hinted tabs only; pool/prior = None).
    pub renderer_pid: Option<u32>,
    /// Renderer processes in the pool this share came from (0 otherwise).
    pub pool_processes: usize,
    pub hint_problem: Option<HintProblem>,
}

impl TabRamSample {
    pub fn bytes(&self) -> u64 {
        self.estimate.bytes
    }

    pub fn source(&self) -> RamSource {
        self.estimate.source
    }

    /// Plain number, no `~`: sole-owner measurement, or a real zero.
    pub fn is_exact(&self) -> bool {
        matches!(
            self.attribution,
            AttributionKind::MeasuredRenderer
                | AttributionKind::Discarded
                | AttributionKind::Internal
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttributionReport {
    /// One entry per input hint, same order.
    pub tabs: Vec<TabRamSample>,
    /// Shell + shared engine processes; belongs to no tab.
    pub overhead_totals: MemoryTotals,
    /// All renderer processes of all engines.
    pub renderer_totals: MemoryTotals,
    /// Σ tab bytes whose source is PSS-based (measured/shared/pool).
    pub attributed_pss_bytes: u64,
    /// Renderer PSS not billed to any tab (e.g. a renderer whose tab
    /// already closed, or pool left over with no live tab of that engine).
    /// `None` when renderer PSS is incomplete and the remainder cannot be
    /// stated honestly. When `Some`, `overhead PSS + attributed PSS +
    /// unattributed PSS == tree PSS total`.
    pub unattributed_renderer_pss_bytes: Option<u64>,
}

impl AttributionReport {
    pub fn get(&self, tab_id: TabId) -> Option<&TabRamSample> {
        self.tabs.iter().find(|t| t.tab_id == tab_id)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PerfSnapshot {
    pub tree: TreeSample,
    pub report: AttributionReport,
}

/// Attribute a sampled tree to tabs. Pure given the tree (plus the optional
/// learned estimator for priors), so it is unit-testable on fake trees.
///
/// Precedence per live tab: verified hinted PID → engine renderer pool
/// share → engine prior. Claimed (hinted) renderers are removed from the
/// pool so their RAM is never billed twice.
pub fn attribute_tabs(
    tree: &TreeSample,
    hints: &[TabProcessHint],
    estimator: Option<&RamEstimator>,
) -> AttributionReport {
    let mut results: Vec<Option<TabRamSample>> = vec![None; hints.len()];
    let mut problems: Vec<Option<HintProblem>> = vec![None; hints.len()];

    // 1. Zero cases and hint verification.
    let mut claimed: HashMap<u32, Vec<usize>> = HashMap::new();
    let mut unhinted: Vec<usize> = Vec::new();
    for (idx, hint) in hints.iter().enumerate() {
        if hint.status == TabStatus::Asleep {
            results[idx] = Some(zero_sample(hint, AttributionKind::Discarded));
            continue;
        }
        let Some(engine) = hint.engine else {
            results[idx] = Some(zero_sample(hint, AttributionKind::Internal));
            continue;
        };
        match hint.renderer_pid {
            None => unhinted.push(idx),
            Some(pid) => match tree.get(pid) {
                None => {
                    problems[idx] = Some(HintProblem::PidNotInTree);
                    unhinted.push(idx);
                }
                Some(proc)
                    if hint.renderer_starttime_ticks.is_some()
                        && hint.renderer_starttime_ticks != Some(proc.starttime_ticks) =>
                {
                    problems[idx] = Some(HintProblem::PidReused);
                    unhinted.push(idx);
                }
                Some(proc) if !proc.role.is_renderer() || proc.role.engine() != Some(engine) => {
                    problems[idx] = Some(HintProblem::PidRoleMismatch { found: proc.role });
                    unhinted.push(idx);
                }
                Some(_) => claimed.entry(pid).or_default().push(idx),
            },
        }
    }

    // 2. Hinted renderers: measured total split exactly among sharing tabs.
    let claimed_pids: HashSet<u32> = claimed.keys().copied().collect();
    for (pid, idxs) in &claimed {
        let proc = tree.get(*pid).expect("claimed pid came from the tree");
        match proc.memory.best_bytes() {
            Some((total, _)) => {
                let tab_ids: Vec<TabId> = idxs.iter().map(|i| hints[*i].tab_id).collect();
                let shares = attribute_shared(total, &tab_ids);
                let is_pss = proc.memory.pss_bytes.is_some();
                for (idx, (_, bytes)) in idxs.iter().zip(shares) {
                    let shared_with = idxs.len();
                    let source = match (is_pss, shared_with > 1) {
                        (true, false) => RamSource::MeasuredPss,
                        (true, true) => RamSource::SharedPssShare,
                        (false, false) => RamSource::MeasuredRss,
                        (false, true) => RamSource::SharedRssShare,
                    };
                    results[*idx] = Some(TabRamSample {
                        tab_id: hints[*idx].tab_id,
                        engine: hints[*idx].engine,
                        estimate: TabRamEstimate {
                            bytes,
                            source,
                            shared_with,
                        },
                        attribution: if shared_with > 1 {
                            AttributionKind::SharedRenderer
                        } else {
                            AttributionKind::MeasuredRenderer
                        },
                        renderer_pid: Some(*pid),
                        pool_processes: 0,
                        hint_problem: None,
                    });
                }
            }
            None => {
                for idx in idxs {
                    problems[*idx] = Some(HintProblem::MemoryUnavailable);
                    results[*idx] = Some(prior_sample(&hints[*idx], estimator, problems[*idx]));
                    if let Some(sample) = &mut results[*idx] {
                        sample.renderer_pid = Some(*pid);
                    }
                }
            }
        }
    }

    // 3. Unhinted live tabs: share of the unclaimed renderer pool of their
    //    engine, else the prior. The pool is consumed whole by the split,
    //    so pool shares always sum to the measured pool total.
    for engine in EngineKind::ALL {
        let idxs: Vec<usize> = unhinted
            .iter()
            .copied()
            .filter(|i| hints[*i].engine == Some(engine))
            .collect();
        if idxs.is_empty() {
            continue;
        }
        let pool = pool_summary(
            engine,
            tree.renderers(engine)
                .filter(|p| !claimed_pids.contains(&p.pid)),
        );
        match pool.best() {
            Some((total, is_pss)) => {
                let tab_ids: Vec<TabId> = idxs.iter().map(|i| hints[*i].tab_id).collect();
                let shares = attribute_shared(total, &tab_ids);
                for (idx, (_, bytes)) in idxs.iter().zip(shares) {
                    results[*idx] = Some(TabRamSample {
                        tab_id: hints[*idx].tab_id,
                        engine: Some(engine),
                        estimate: TabRamEstimate {
                            bytes,
                            source: if is_pss {
                                RamSource::SharedPssShare
                            } else {
                                RamSource::SharedRssShare
                            },
                            shared_with: idxs.len(),
                        },
                        attribution: AttributionKind::EnginePoolShare,
                        renderer_pid: None,
                        pool_processes: pool.processes,
                        hint_problem: problems[*idx],
                    });
                }
            }
            None => {
                for idx in idxs {
                    results[idx] = Some(prior_sample(&hints[idx], estimator, problems[idx]));
                }
            }
        }
    }

    let tabs: Vec<TabRamSample> = results
        .into_iter()
        .map(|r| r.expect("every hint is resolved by one of the passes"))
        .collect();

    let attributed_pss_bytes = tabs
        .iter()
        .filter(|t| {
            matches!(
                t.estimate.source,
                RamSource::MeasuredPss | RamSource::SharedPssShare
            )
        })
        .map(|t| t.estimate.bytes)
        .fold(0u64, u64::saturating_add);
    let renderer_totals = tree.renderer_totals();
    let unattributed_renderer_pss_bytes = renderer_totals
        .pss_bytes
        .map(|total| total.saturating_sub(attributed_pss_bytes));

    AttributionReport {
        tabs,
        overhead_totals: tree.overhead_totals(),
        renderer_totals,
        attributed_pss_bytes,
        unattributed_renderer_pss_bytes,
    }
}

fn zero_sample(hint: &TabProcessHint, attribution: AttributionKind) -> TabRamSample {
    TabRamSample {
        tab_id: hint.tab_id,
        engine: hint.engine,
        estimate: TabRamEstimate {
            bytes: 0,
            source: match attribution {
                AttributionKind::Discarded => RamSource::Discarded,
                _ => RamSource::Internal,
            },
            shared_with: 1,
        },
        attribution,
        renderer_pid: None,
        pool_processes: 0,
        hint_problem: None,
    }
}

fn prior_sample(
    hint: &TabProcessHint,
    estimator: Option<&RamEstimator>,
    hint_problem: Option<HintProblem>,
) -> TabRamSample {
    debug_assert!(hint.is_live());
    let mut sample = TabPerfSample::new(hint.tab_id, hint.engine, hint.status, 0);
    sample.page_weight = hint.page_weight;
    TabRamSample {
        tab_id: hint.tab_id,
        engine: hint.engine,
        estimate: estimate_tab_ram(&sample, 1, estimator),
        attribution: AttributionKind::Prior,
        renderer_pid: None,
        pool_processes: 0,
        hint_problem,
    }
}

// ---------------------------------------------------------------------------
// Sampler
// ---------------------------------------------------------------------------

/// Stateful sampler: config + the learned per-engine RAM estimator.
/// Sampling itself is read-only; learning is explicit ([`Self::learn_from`])
/// because feeding the same renderer into the EWMA on every tick would
/// overweight long-lived tabs.
#[derive(Clone, Debug, Default)]
pub struct PerfSampler {
    config: SamplerConfig,
    estimator: RamEstimator,
}

impl PerfSampler {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_config(config: SamplerConfig) -> Self {
        Self {
            config,
            estimator: RamEstimator::new(),
        }
    }

    pub fn config(&self) -> &SamplerConfig {
        &self.config
    }

    pub fn estimator(&self) -> &RamEstimator {
        &self.estimator
    }

    pub fn estimator_mut(&mut self) -> &mut RamEstimator {
        &mut self.estimator
    }

    /// Sample the tree under `roots` (usually just the shell PID; extra
    /// roots cover helpers that reparented away). Roots are deduplicated;
    /// a root inside another root's tree is sampled once.
    pub fn sample_tree(&self, roots: &[u32]) -> TreeSample {
        let proc_root = &self.config.proc_root;
        let mut truncated = false;

        // Parent map from every process's stat. stat is cheap; the
        // expensive smaps_rollup reads happen only for tree members.
        let mut stats: HashMap<u32, (shadow_core::perf::ProcStat, Option<char>)> = HashMap::new();
        let mut scanned = 0usize;
        if let Ok(entries) = std::fs::read_dir(proc_root) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let Some(pid) = name.to_str().and_then(|n| n.parse::<u32>().ok()) else {
                    continue;
                };
                if scanned >= self.config.max_scanned_processes {
                    truncated = true;
                    break;
                }
                scanned += 1;
                let Ok(text) = std::fs::read_to_string(entry.path().join("stat")) else {
                    continue; // exited between readdir and read: normal race
                };
                if let Some(stat) = parse_proc_stat(&text, self.config.page_size_bytes) {
                    if stat.pid == pid {
                        stats.insert(pid, (stat, parse_stat_state(&text)));
                    }
                }
            }
        }

        let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
        for stat in stats.values().map(|(s, _)| s) {
            if stat.ppid != 0 && stat.ppid != stat.pid {
                children.entry(stat.ppid).or_default().push(stat.pid);
            }
        }
        for kids in children.values_mut() {
            kids.sort_unstable();
        }

        let mut root_pids: Vec<u32> = Vec::new();
        let mut missing_root_pids: Vec<u32> = Vec::new();
        let mut queue: VecDeque<(u32, usize)> = VecDeque::new();
        let mut visited: HashSet<u32> = HashSet::new();
        for root in roots {
            if root_pids.contains(root) || missing_root_pids.contains(root) {
                continue;
            }
            if stats.contains_key(root) {
                root_pids.push(*root);
                if visited.insert(*root) {
                    queue.push_back((*root, 0));
                }
            } else {
                missing_root_pids.push(*root);
            }
        }

        let mut processes: Vec<ProcessSample> = Vec::new();
        let mut unreadable = 0usize;
        while let Some((pid, depth)) = queue.pop_front() {
            if processes.len() >= self.config.max_tree_processes {
                truncated = true;
                break;
            }
            let Some((stat, state)) = stats.get(&pid) else {
                continue;
            };
            let argv = std::fs::read(proc_root.join(pid.to_string()).join("cmdline"))
                .map(|bytes| parse_cmdline(&bytes))
                .unwrap_or_default();
            let role = classify_process(&stat.comm, &argv);
            let exe_name = argv
                .first()
                .map(|a| exe_basename(a).to_string())
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| stat.comm.clone());
            let (memory, memory_source) = read_memory(proc_root, pid, *state);
            if memory_source == MemoryReadSource::Unavailable {
                unreadable += 1;
            }
            processes.push(ProcessSample {
                pid,
                ppid: stat.ppid,
                depth,
                comm: stat.comm.clone(),
                exe_name,
                role,
                state: *state,
                starttime_ticks: stat.starttime_ticks,
                cpu_ticks: stat.cpu_ticks(),
                num_threads: stat.num_threads,
                memory,
                memory_source,
            });
            if let Some(kids) = children.get(&pid) {
                for kid in kids {
                    if visited.insert(*kid) {
                        queue.push_back((*kid, depth + 1));
                    }
                }
            }
        }

        let memories: Vec<ProcMemory> = processes.iter().map(|p| p.memory).collect();
        let totals = total_memory(&memories);
        let by_role = ProcessRole::ALL
            .iter()
            .filter_map(|role| {
                let role_memories: Vec<ProcMemory> = processes
                    .iter()
                    .filter(|p| p.role == *role)
                    .map(|p| p.memory)
                    .collect();
                if role_memories.is_empty() {
                    None
                } else {
                    Some(RoleTotals {
                        role: *role,
                        totals: total_memory(&role_memories),
                    })
                }
            })
            .collect();
        let complete = missing_root_pids.is_empty()
            && !truncated
            && unreadable == 0
            && totals.pss_bytes.is_some();

        TreeSample {
            sampled_at_unix_ms: now_unix_ms(),
            root_pids,
            missing_root_pids,
            processes,
            totals,
            by_role,
            scanned_processes: scanned,
            unreadable_processes: unreadable,
            truncated,
            complete,
        }
    }

    /// Tree under this process (the shell, when called from the UI).
    pub fn sample_self_tree(&self) -> TreeSample {
        self.sample_tree(&[std::process::id()])
    }

    pub fn attribute(&self, tree: &TreeSample, hints: &[TabProcessHint]) -> AttributionReport {
        attribute_tabs(tree, hints, Some(&self.estimator))
    }

    /// Feed measured renderer PSS into the learned estimator. Returns how
    /// many samples were accepted. Call once per sample tick at most;
    /// priors only matter for tabs with no renderer process to measure.
    pub fn learn_from(&mut self, tree: &TreeSample) -> usize {
        let mut accepted = 0;
        for proc in &tree.processes {
            if !proc.role.is_renderer() {
                continue;
            }
            if let (Some(engine), Some(pss)) = (proc.role.engine(), proc.memory.pss_bytes) {
                if self.estimator.observe(engine, pss) {
                    accepted += 1;
                }
            }
        }
        accepted
    }

    /// One-stop: sample the tree, optionally learn from it, attribute tabs.
    pub fn sample(&mut self, roots: &[u32], hints: &[TabProcessHint], learn: bool) -> PerfSnapshot {
        let tree = self.sample_tree(roots);
        if learn {
            self.learn_from(&tree);
        }
        let report = self.attribute(&tree, hints);
        PerfSnapshot { tree, report }
    }
}

// ---------------------------------------------------------------------------
// UI cache: cadence gate + honest labels (wiring contract for chrome.rs)
// ---------------------------------------------------------------------------

/// How often the UI may re-sample while a perf surface is actually on
/// screen (the status bar, when enabled). `smaps_rollup` walks page
/// tables, so this is a timer cadence, never per frame / per
/// `sync_chrome`.
pub const PERF_SAMPLE_INTERVAL: Duration = Duration::from_secs(3);
/// Cadence while no perf surface is visible (status bar hidden, the
/// default): the numbers only surface in tab tooltips / the palette,
/// so sampling at the visible cadence is pure idle cost — one
/// `/proc` walk plus a full chrome repaint every 3 s for text nobody
/// can see. 10 s keeps the snapshot inside [`PERF_STALE_AFTER`], so
/// a tooltip/palette opened at any moment still shows a measured
/// (labelled) number instead of the prior fallback.
pub const PERF_SAMPLE_INTERVAL_HIDDEN_UI: Duration = Duration::from_secs(10);
/// Older than this, a snapshot must not be presented as current: the UI
/// falls back to its labelled prior note until the next sample lands.
/// (Tick stalls, laptop suspend, hidden window — all age the snapshot.)
pub const PERF_STALE_AFTER: Duration = Duration::from_secs(10);

fn ram_bytes_label(bytes: u64) -> String {
    format_ram(Some(bytes)).unwrap_or_else(|| "0 B".to_string())
}

/// Vietnamese tooltip line for one tab sample. The `~` and the source
/// clause are the honesty contract: only a sole-owner measurement (or a
/// real zero) is shown plain; pool shares and priors always say so.
/// Chrome must render this verbatim instead of re-deriving labels.
pub fn format_tab_ram_note(sample: &TabRamSample) -> String {
    let bytes = ram_bytes_label(sample.bytes());
    let engine = sample
        .engine
        .map(|e| e.display_name())
        .unwrap_or("chưa rõ nhân");
    match sample.attribution {
        AttributionKind::Discarded => "RAM: 0 (đang ngủ, không renderer)".to_string(),
        AttributionKind::Internal => "RAM: 0 renderer (trang nội bộ)".to_string(),
        AttributionKind::MeasuredRenderer => match sample.source() {
            RamSource::MeasuredPss => format!("RAM: {bytes} (PSS đo từ renderer {engine})"),
            _ => format!("RAM: {bytes} (RSS đo từ renderer {engine}, chưa có PSS)"),
        },
        AttributionKind::SharedRenderer => {
            let kind = if sample.source() == RamSource::SharedPssShare {
                "PSS"
            } else {
                "RSS"
            };
            format!(
                "RAM: ~{bytes} ({kind} renderer {engine} dùng chung {} tab, chia đều)",
                sample.estimate.shared_with.max(2)
            )
        }
        AttributionKind::EnginePoolShare => {
            let kind = if sample.source() == RamSource::SharedPssShare {
                "PSS"
            } else {
                "RSS"
            };
            format!(
                "RAM: ~{bytes} (chia đều {kind} pool {} renderer {engine} đã đo; chưa đo riêng tab)",
                sample.pool_processes.max(1)
            )
        }
        AttributionKind::Prior => {
            let learned = sample.source() == RamSource::LearnedPrior;
            let shared = if sample.engine == Some(EngineKind::Chromium) {
                "; CEF dùng chung một tiến trình"
            } else {
                ""
            };
            if learned {
                format!(
                    "RAM: ~{bytes} (ước lượng {engine} đã hiệu chuẩn từ mẫu đo, chưa đo riêng tab{shared})"
                )
            } else {
                format!("RAM: ~{bytes} (ước lượng theo nhân, chưa đo riêng tab{shared})")
            }
        }
    }
}

/// Status-bar total for the whole process tree (shell + overhead +
/// renderers) — deliberately *not* the old sum-of-tab-priors, so the
/// label says what it is. Incomplete PSS degrades to a labelled RSS
/// upper bound, never a quietly-too-small "total".
pub fn format_tree_ram_note(tree: &TreeSample) -> String {
    if tree.complete {
        if let Some(pss) = tree.totals.pss_bytes {
            return format!("RAM cây tiến trình {} (PSS)", ram_bytes_label(pss));
        }
    }
    match tree.totals.pss_bytes {
        // PSS present but tree truncated / a root missing: partial sum.
        Some(pss) => format!(
            "~RAM cây tiến trình {} (PSS chưa đo đủ)",
            ram_bytes_label(pss)
        ),
        None if tree.totals.rss_known_processes > 0 => format!(
            "~RAM cây tiến trình {} (RSS, chưa đo đủ PSS)",
            ram_bytes_label(tree.totals.rss_bytes)
        ),
        None => "RAM cây tiến trình: chưa đo được".to_string(),
    }
}

/// Everything the GTK shell needs to hold for perf numbers, with no GTK
/// in it: the sampler, the last snapshot, the cadence gate, and the
/// renderer `starttime` memory that guards PID reuse across samples.
///
/// Wiring contract (exact patch in `docs/PERF-SAMPLER.md` §8):
/// `App` owns one `PerfUiCache`; the existing 1 s `tick()` calls
/// [`Self::refresh_if_due`] and repaints chrome only when it returns
/// `true`; tab open/close/sleep/wake/engine-switch calls
/// [`Self::invalidate`]; painting reads [`Self::tab_note`] /
/// [`Self::total_note`] and falls back to the old prior note on `None`
/// (no snapshot yet, stale snapshot, or tab not in the snapshot).
/// Sampling happens on the caller's thread; [`Self::last_sample_took`]
/// is the evidence for whether that ever needs to move off the GTK
/// main loop.
#[derive(Debug)]
pub struct PerfUiCache {
    sampler: PerfSampler,
    snapshot: Option<PerfSnapshot>,
    sampled_at: Option<Instant>,
    last_sample_took: Option<Duration>,
    dirty: bool,
    /// tab -> (renderer pid, starttime_ticks) last verified in-tree.
    renderer_starttimes: HashMap<TabId, (u32, u64)>,
}

impl Default for PerfUiCache {
    fn default() -> Self {
        Self::new()
    }
}

impl PerfUiCache {
    pub fn new() -> Self {
        Self::with_sampler(PerfSampler::new())
    }

    pub fn with_sampler(sampler: PerfSampler) -> Self {
        Self {
            sampler,
            snapshot: None,
            sampled_at: None,
            last_sample_took: None,
            // First tick samples immediately; no 3 s of prior-only UI.
            dirty: true,
            renderer_starttimes: HashMap::new(),
        }
    }

    /// Tab set / engine assignment changed: sample on the next tick
    /// instead of waiting out the interval. Cheap; call freely.
    pub fn invalidate(&mut self) {
        self.dirty = true;
    }

    pub fn snapshot(&self) -> Option<&PerfSnapshot> {
        self.snapshot.as_ref()
    }

    pub fn sampler(&self) -> &PerfSampler {
        &self.sampler
    }

    /// Wall time of the last sample; QA evidence for main-loop cost.
    pub fn last_sample_took(&self) -> Option<Duration> {
        self.last_sample_took
    }

    pub fn age(&self, now: Instant) -> Option<Duration> {
        self.sampled_at.map(|at| now.saturating_duration_since(at))
    }

    pub fn is_stale(&self, now: Instant) -> bool {
        self.age(now).is_none_or(|age| age > PERF_STALE_AFTER)
    }

    /// `starttime_ticks` to put in the next hint for `tab_id`, but only
    /// while the recorded PID is still the one the UI is hinting.
    pub fn renderer_starttime(&self, tab_id: TabId, pid: u32) -> Option<u64> {
        self.renderer_starttimes
            .get(&tab_id)
            .filter(|(recorded_pid, _)| *recorded_pid == pid)
            .map(|(_, starttime)| *starttime)
    }

    /// Would [`Self::refresh_if_due_with_interval`] sample at `now`?
    /// The tick asks first so it only builds the per-tab hint list
    /// (an allocation + hash lookups) on ticks that will really
    /// sample, instead of every tick.
    pub fn is_due(&self, now: Instant, interval: Duration) -> bool {
        self.dirty || self.age(now).is_none_or(|age| age >= interval)
    }

    /// Time until the next sample is due at `interval` cadence, for
    /// scheduling the tick exactly on the deadline instead of waking
    /// every second to check. `None` when already due.
    pub fn due_in(&self, now: Instant, interval: Duration) -> Option<Duration> {
        if self.dirty {
            return None;
        }
        let age = self.age(now)?;
        interval.checked_sub(age).filter(|left| !left.is_zero())
    }

    /// Sample the shell's own tree if dirty or the interval elapsed.
    /// Returns `true` when a fresh snapshot landed (repaint chrome).
    /// Learning happens exactly once per landed sample.
    pub fn refresh_if_due(&mut self, hints: &[TabProcessHint], now: Instant) -> bool {
        self.refresh_if_due_with_interval(hints, now, PERF_SAMPLE_INTERVAL)
    }

    /// [`Self::refresh_if_due`] at a caller-chosen cadence (the tick
    /// stretches it while no perf surface is visible; see
    /// [`PERF_SAMPLE_INTERVAL_HIDDEN_UI`]).
    pub fn refresh_if_due_with_interval(
        &mut self,
        hints: &[TabProcessHint],
        now: Instant,
        interval: Duration,
    ) -> bool {
        self.refresh_if_due_with_roots_interval(hints, &[std::process::id()], now, interval)
    }

    /// [`Self::refresh_if_due`] with explicit roots (tests, QA tools).
    pub fn refresh_if_due_with_roots(
        &mut self,
        hints: &[TabProcessHint],
        roots: &[u32],
        now: Instant,
    ) -> bool {
        self.refresh_if_due_with_roots_interval(hints, roots, now, PERF_SAMPLE_INTERVAL)
    }

    fn refresh_if_due_with_roots_interval(
        &mut self,
        hints: &[TabProcessHint],
        roots: &[u32],
        now: Instant,
        interval: Duration,
    ) -> bool {
        if !self.is_due(now, interval) {
            return false;
        }
        let started = Instant::now();
        let snapshot = self.sampler.sample(roots, hints, true);
        self.last_sample_took = Some(started.elapsed());
        self.remember_starttimes(hints, &snapshot);
        self.snapshot = Some(snapshot);
        self.sampled_at = Some(now);
        self.dirty = false;
        true
    }

    fn remember_starttimes(&mut self, hints: &[TabProcessHint], snapshot: &PerfSnapshot) {
        // Drop tabs that left the hint set (closed) so the map cannot
        // grow or resurrect a starttime for a reused TabId.
        let live: HashSet<TabId> = hints.iter().map(|h| h.tab_id).collect();
        self.renderer_starttimes
            .retain(|tab_id, _| live.contains(tab_id));
        for tab in &snapshot.report.tabs {
            match tab.renderer_pid {
                // Verified in-tree this sample: record/refresh.
                Some(pid) => {
                    if let Some(proc) = snapshot.tree.get(pid) {
                        self.renderer_starttimes
                            .insert(tab.tab_id, (pid, proc.starttime_ticks));
                    }
                }
                // Hint rejected (dead/recycled/wrong role): forget it,
                // the next hint for a new PID starts unguarded and is
                // re-recorded on its first verified sample.
                None if tab.hint_problem.is_some() => {
                    self.renderer_starttimes.remove(&tab.tab_id);
                }
                None => {}
            }
        }
    }

    /// Fresh per-tab sample, or `None` (no/stale snapshot, tab absent)
    /// meaning "show the labelled fallback, not this number".
    pub fn tab_sample(&self, tab_id: TabId, now: Instant) -> Option<&TabRamSample> {
        if self.is_stale(now) {
            return None;
        }
        self.snapshot.as_ref()?.report.get(tab_id)
    }

    pub fn tab_note(&self, tab_id: TabId, now: Instant) -> Option<String> {
        self.tab_sample(tab_id, now).map(format_tab_ram_note)
    }

    pub fn total_note(&self, now: Instant) -> Option<String> {
        if self.is_stale(now) {
            return None;
        }
        self.snapshot
            .as_ref()
            .map(|snapshot| format_tree_ram_note(&snapshot.tree))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shadow_core::perf::{CHROMIUM_PRIOR_BYTES, MIB, SERVO_PRIOR_BYTES, WEBKIT_PRIOR_BYTES};

    // -- parsers -----------------------------------------------------------

    #[test]
    fn cmdline_splits_on_nul_and_drops_empties() {
        assert_eq!(
            parse_cmdline(b"/usr/bin/servoshell\0--headless\0--webdriver=4444\0"),
            vec!["/usr/bin/servoshell", "--headless", "--webdriver=4444"]
        );
        assert_eq!(parse_cmdline(b"shadowbrowser"), vec!["shadowbrowser"]);
        assert!(parse_cmdline(b"").is_empty());
        assert!(parse_cmdline(b"\0\0").is_empty());
        // Non-UTF8 argv must not panic; classification only needs ASCII.
        assert_eq!(parse_cmdline(b"shadow-cef\0--type=renderer\xff\0").len(), 2);
    }

    #[test]
    fn stat_state_survives_parens_and_spaces_in_comm() {
        // Field layout: pid (comm) state ppid ...
        assert_eq!(
            parse_stat_state("101 (servoshell) S 100 101 101 0 -1 4194304"),
            Some('S')
        );
        assert_eq!(
            parse_stat_state("102 (WebKit (Web) Process) Z 100 102"),
            Some('Z')
        );
        assert_eq!(parse_stat_state("no parens here"), None);
        assert_eq!(parse_stat_state("103 (x)"), None);
    }

    #[test]
    fn classify_by_exe_comm_and_cef_type() {
        let argv = |parts: &[&str]| parts.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            classify_process(
                "servoshell",
                &argv(&["/opt/servo/servoshell", "--headless"])
            ),
            ProcessRole::ServoRenderer
        );
        // Kernel-truncated comm, empty argv (cmdline unreadable).
        assert_eq!(
            classify_process("WebKitWebProces", &[]),
            ProcessRole::WebKitWeb
        );
        assert_eq!(
            classify_process("WebKitNetworkPr", &argv(&["/usr/lib/WebKitNetworkProcess"])),
            ProcessRole::WebKitNetwork
        );
        assert_eq!(
            classify_process("shadow-cef", &argv(&["dist/cef/shadow-cef"])),
            ProcessRole::CefBrowser
        );
        assert_eq!(
            classify_process(
                "shadow-cef",
                &argv(&["dist/cef/shadow-cef", "--type=renderer", "--lang=vi"])
            ),
            ProcessRole::CefRenderer
        );
        assert_eq!(
            classify_process("shadow-cef", &argv(&["shadow-cef", "--type=gpu-process"])),
            ProcessRole::CefGpu
        );
        // Unknown CEF subprocess types are overhead, never tab RAM.
        assert_eq!(
            classify_process(
                "shadow-cef",
                &argv(&["shadow-cef", "--type=crashpad-handler"])
            ),
            ProcessRole::CefUtility
        );
        // Renamed helper: --type= still identifies the renderer.
        assert_eq!(
            classify_process("helper2", &argv(&["/tmp/helper2", "--type=renderer"])),
            ProcessRole::CefRenderer
        );
        assert_eq!(
            classify_process("shadowbrowser", &argv(&["./shadowbrowser"])),
            ProcessRole::Shell
        );
        assert_eq!(
            classify_process("xdg-open", &argv(&["xdg-open", "https://example.com"])),
            ProcessRole::Other
        );
    }

    #[test]
    fn role_engine_and_overhead_mapping() {
        assert_eq!(ProcessRole::ServoRenderer.engine(), Some(EngineKind::Servo));
        assert_eq!(
            ProcessRole::WebKitNetwork.engine(),
            Some(EngineKind::WebKit)
        );
        assert_eq!(ProcessRole::CefBrowser.engine(), Some(EngineKind::Chromium));
        assert_eq!(ProcessRole::Shell.engine(), None);
        assert!(ProcessRole::CefRenderer.is_renderer());
        assert!(ProcessRole::CefBrowser.is_shared_overhead());
        assert!(ProcessRole::WebKitNetwork.is_shared_overhead());
    }

    // -- fake /proc tree ----------------------------------------------------

    struct FakeProc {
        root: PathBuf,
    }

    impl FakeProc {
        fn new(tag: &str) -> Self {
            let root = std::env::temp_dir().join(format!(
                "shadowbrowser-perf-sampler-{tag}-{}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(&root).unwrap();
            Self { root }
        }

        /// Write one process. `pss_kib: None` = smaps_rollup without a Pss
        /// line; `smaps: false` = no smaps_rollup file at all.
        #[allow(clippy::too_many_arguments)]
        fn add(
            &self,
            pid: u32,
            ppid: u32,
            comm: &str,
            argv: &[&str],
            state: char,
            starttime: u64,
            rss_kib: u64,
            pss_kib: Option<u64>,
            smaps: bool,
        ) {
            let dir = self.root.join(pid.to_string());
            std::fs::create_dir_all(&dir).unwrap();
            // stat fields 3..=24: state ppid pgrp session tty tpgid flags
            // minflt cminflt majflt cmajflt utime stime cutime cstime
            // priority nice num_threads itrealvalue starttime vsize rss
            let stat = format!(
                "{pid} ({comm}) {state} {ppid} {pid} {pid} 0 -1 4194304 100 0 0 0 \
                 50 10 0 0 20 0 4 0 {starttime} 100000000 {}",
                rss_kib / 4
            );
            std::fs::write(dir.join("stat"), stat).unwrap();
            let mut cmdline = Vec::new();
            for arg in argv {
                cmdline.extend_from_slice(arg.as_bytes());
                cmdline.push(0);
            }
            std::fs::write(dir.join("cmdline"), cmdline).unwrap();
            std::fs::write(
                dir.join("status"),
                format!("Name:\t{comm}\nVmRSS:\t{rss_kib} kB\nVmSwap:\t0 kB\nThreads:\t4\n"),
            )
            .unwrap();
            if smaps {
                let pss_line = pss_kib
                    .map(|pss| format!("Pss: {pss} kB\n"))
                    .unwrap_or_default();
                std::fs::write(
                    dir.join("smaps_rollup"),
                    format!(
                        "00400000-7ffffffff000 ---p 00000000 00:00 0 [rollup]\n\
                         Rss: {rss_kib} kB\n{pss_line}Private_Dirty: {} kB\nSwap: 0 kB\n",
                        pss_kib.unwrap_or(0) / 2
                    ),
                )
                .unwrap();
            }
        }

        fn sampler(&self) -> PerfSampler {
            PerfSampler::with_config(SamplerConfig {
                proc_root: self.root.clone(),
                page_size_bytes: 4096,
                ..SamplerConfig::default()
            })
        }
    }

    impl Drop for FakeProc {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    /// Shell 100 with: Servo 101, WebKit web 102 + network 103, CEF browser
    /// 104 with renderers 105/106, zombie 108; unrelated 999 (ppid 1).
    /// PSS KiB: shell 40_000, servo 50_000, webkit 90_000, network 20_000,
    /// cef browser 60_000, renderers 150_000 + 170_000.
    fn standard_tree(tag: &str) -> FakeProc {
        let proc = FakeProc::new(tag);
        proc.add(
            100,
            1,
            "shadowbrowser",
            &["./shadowbrowser"],
            'S',
            1000,
            60_000,
            Some(40_000),
            true,
        );
        proc.add(
            101,
            100,
            "servoshell",
            &["/opt/servo/servoshell", "--headless"],
            'S',
            1100,
            80_000,
            Some(50_000),
            true,
        );
        proc.add(
            102,
            100,
            "WebKitWebProces",
            &["/usr/lib/WebKitWebProcess"],
            'S',
            1200,
            140_000,
            Some(90_000),
            true,
        );
        proc.add(
            103,
            100,
            "WebKitNetworkPr",
            &["/usr/lib/WebKitNetworkProcess"],
            'S',
            1200,
            40_000,
            Some(20_000),
            true,
        );
        proc.add(
            104,
            100,
            "shadow-cef",
            &["dist/cef/shadow-cef"],
            'S',
            1300,
            120_000,
            Some(60_000),
            true,
        );
        proc.add(
            105,
            104,
            "shadow-cef",
            &["dist/cef/shadow-cef", "--type=renderer"],
            'S',
            1400,
            260_000,
            Some(150_000),
            true,
        );
        proc.add(
            106,
            104,
            "shadow-cef",
            &["dist/cef/shadow-cef", "--type=renderer"],
            'S',
            1500,
            280_000,
            Some(170_000),
            true,
        );
        proc.add(
            108,
            100,
            "servoshell",
            &["/opt/servo/servoshell"],
            'Z',
            1600,
            0,
            None,
            false,
        );
        proc.add(
            999,
            1,
            "firefox",
            &["firefox"],
            'S',
            500,
            900_000,
            Some(800_000),
            true,
        );
        proc
    }

    const KIB: u64 = 1024;

    #[test]
    fn tree_sample_totals_roles_and_excludes_unrelated() {
        let proc = standard_tree("totals");
        let tree = proc.sampler().sample_tree(&[100, 4242]);
        assert_eq!(tree.missing_root_pids, vec![4242]);
        assert!(
            !tree.complete,
            "missing root must mark the sample incomplete"
        );
        assert_eq!(tree.processes.len(), 8, "999 is not in the tree");
        assert!(tree.get(999).is_none());
        // PSS: 40+50+90+20+60+150+170 (thousand KiB) + zombie 0.
        assert_eq!(tree.totals.pss_bytes, Some(580_000 * KIB));
        assert_eq!(tree.totals.pss_known_processes, 8);
        assert_eq!(
            tree.role_totals(ProcessRole::CefRenderer)
                .unwrap()
                .pss_bytes,
            Some(320_000 * KIB)
        );
        // Overhead = shell + webkit network + cef browser (zombie is a
        // servo renderer role with 0 bytes, counted in renderer totals).
        assert_eq!(tree.overhead_totals().pss_bytes, Some(120_000 * KIB));
        assert_eq!(tree.renderer_totals().pss_bytes, Some(460_000 * KIB));
        let zombie = tree.get(108).unwrap();
        assert!(zombie.is_zombie());
        assert_eq!(zombie.memory_source, MemoryReadSource::ZombieZero);
        assert_eq!(zombie.memory.pss_bytes, Some(0));
        // Depth: renderers are grandchildren via the CEF browser process.
        assert_eq!(tree.get(105).unwrap().depth, 2);
        assert_eq!(tree.get(101).unwrap().depth, 1);
    }

    #[test]
    fn complete_only_when_everything_measured() {
        let proc = standard_tree("complete");
        let tree = proc.sampler().sample_tree(&[100]);
        assert!(tree.complete);
        assert_eq!(tree.unreadable_processes, 0);
    }

    #[test]
    fn missing_pss_makes_total_none_but_rss_survives() {
        let proc = FakeProc::new("nopss");
        proc.add(
            100,
            1,
            "shadowbrowser",
            &["./shadowbrowser"],
            'S',
            1000,
            60_000,
            Some(40_000),
            true,
        );
        // Renderer with RSS-only rollup (no Pss line).
        proc.add(
            101,
            100,
            "servoshell",
            &["servoshell"],
            'S',
            1100,
            80_000,
            None,
            true,
        );
        let tree = proc.sampler().sample_tree(&[100]);
        assert_eq!(tree.totals.pss_bytes, None, "partial PSS is not a total");
        assert_eq!(tree.totals.pss_known_processes, 1);
        assert_eq!(tree.totals.rss_bytes, 140_000 * KIB);
        assert!(!tree.complete);
        assert_eq!(
            tree.get(101).unwrap().memory_source,
            MemoryReadSource::RssOnly
        );
        // Pool falls back to complete RSS, labelled as RSS.
        let pool = tree.renderer_pool(EngineKind::Servo);
        assert_eq!(pool.best(), Some((80_000 * KIB, false)));
    }

    #[test]
    fn status_fallback_when_no_smaps_rollup() {
        let proc = FakeProc::new("statusonly");
        proc.add(
            100,
            1,
            "shadowbrowser",
            &["./shadowbrowser"],
            'S',
            1000,
            60_000,
            None,
            false,
        );
        let tree = proc.sampler().sample_tree(&[100]);
        let shell = tree.get(100).unwrap();
        assert_eq!(shell.memory.rss_bytes, Some(60_000 * KIB));
        assert_eq!(shell.memory.pss_bytes, None);
        assert_eq!(shell.memory_source, MemoryReadSource::RssOnly);
    }

    // -- attribution --------------------------------------------------------

    fn hint(tab_id: TabId, engine: EngineKind) -> TabProcessHint {
        TabProcessHint::new(tab_id, Some(engine), TabStatus::Background)
    }

    #[test]
    fn servo_hint_is_exact_measurement() {
        let proc = standard_tree("servo-hint");
        let sampler = proc.sampler();
        let tree = sampler.sample_tree(&[100]);
        let hints = [hint(1, EngineKind::Servo).with_renderer_pid(101, Some(1100))];
        let report = sampler.attribute(&tree, &hints);
        let tab = report.get(1).unwrap();
        assert_eq!(tab.bytes(), 50_000 * KIB);
        assert_eq!(tab.source(), RamSource::MeasuredPss);
        assert_eq!(tab.attribution, AttributionKind::MeasuredRenderer);
        assert!(tab.is_exact());
        assert_eq!(tab.renderer_pid, Some(101));
    }

    #[test]
    fn cef_tabs_share_measured_pool_and_reconcile() {
        let proc = standard_tree("cef-pool");
        let sampler = proc.sampler();
        let tree = sampler.sample_tree(&[100]);
        let hints = [
            hint(1, EngineKind::Chromium),
            hint(2, EngineKind::Chromium),
            hint(3, EngineKind::Chromium),
        ];
        let report = sampler.attribute(&tree, &hints);
        // Pool 320_000 KiB over 3 tabs: shares sum back exactly.
        let sum: u64 = report.tabs.iter().map(|t| t.bytes()).sum();
        assert_eq!(sum, 320_000 * KIB);
        for tab in &report.tabs {
            assert_eq!(tab.attribution, AttributionKind::EnginePoolShare);
            assert_eq!(tab.source(), RamSource::SharedPssShare);
            assert_eq!(tab.pool_processes, 2);
            assert!(!tab.is_exact(), "pool average must render with ~");
        }
        // Servo/WebKit renderers had no tabs: unattributed, not hidden.
        assert_eq!(
            report.unattributed_renderer_pss_bytes,
            Some((50_000 + 90_000) * KIB)
        );
        // Reconciliation: overhead + attributed + unattributed == tree PSS.
        assert_eq!(
            report.overhead_totals.pss_bytes.unwrap()
                + report.attributed_pss_bytes
                + report.unattributed_renderer_pss_bytes.unwrap(),
            tree.totals.pss_bytes.unwrap()
        );
    }

    #[test]
    fn claimed_renderer_is_removed_from_pool() {
        let proc = standard_tree("claimed");
        let sampler = proc.sampler();
        let tree = sampler.sample_tree(&[100]);
        // One CEF tab somehow knows renderer 105; the other shares what's
        // left (106) instead of double-billing 105.
        let hints = [
            hint(1, EngineKind::Chromium).with_renderer_pid(105, Some(1400)),
            hint(2, EngineKind::Chromium),
        ];
        let report = sampler.attribute(&tree, &hints);
        assert_eq!(report.get(1).unwrap().bytes(), 150_000 * KIB);
        assert_eq!(
            report.get(1).unwrap().attribution,
            AttributionKind::MeasuredRenderer
        );
        assert_eq!(report.get(2).unwrap().bytes(), 170_000 * KIB);
        assert_eq!(report.get(2).unwrap().pool_processes, 1);
    }

    #[test]
    fn two_tabs_one_pid_split_exactly() {
        let proc = standard_tree("shared-pid");
        let sampler = proc.sampler();
        let tree = sampler.sample_tree(&[100]);
        let hints = [
            hint(1, EngineKind::Chromium).with_renderer_pid(105, Some(1400)),
            hint(2, EngineKind::Chromium).with_renderer_pid(105, Some(1400)),
        ];
        let report = sampler.attribute(&tree, &hints);
        assert_eq!(
            report.get(1).unwrap().bytes() + report.get(2).unwrap().bytes(),
            150_000 * KIB
        );
        assert_eq!(
            report.get(1).unwrap().attribution,
            AttributionKind::SharedRenderer
        );
        assert_eq!(report.get(1).unwrap().estimate.shared_with, 2);
    }

    #[test]
    fn bad_hints_are_rejected_and_reported() {
        let proc = standard_tree("bad-hints");
        let sampler = proc.sampler();
        let tree = sampler.sample_tree(&[100]);
        let hints = [
            // PID recycled: starttime does not match the live process.
            hint(1, EngineKind::Servo).with_renderer_pid(101, Some(9999)),
            // Points at the CEF browser process, not a renderer.
            hint(2, EngineKind::Chromium).with_renderer_pid(104, Some(1300)),
            // PID not in the tree at all.
            hint(3, EngineKind::WebKit).with_renderer_pid(777, None),
        ];
        let report = sampler.attribute(&tree, &hints);
        assert_eq!(
            report.get(1).unwrap().hint_problem,
            Some(HintProblem::PidReused)
        );
        assert_eq!(
            report.get(2).unwrap().hint_problem,
            Some(HintProblem::PidRoleMismatch {
                found: ProcessRole::CefBrowser
            })
        );
        assert_eq!(
            report.get(3).unwrap().hint_problem,
            Some(HintProblem::PidNotInTree)
        );
        // Rejected tabs still get honest numbers via their engine pool:
        // servo pool includes the zombie (0) + 101; webkit pool is 102.
        assert_eq!(
            report.get(1).unwrap().attribution,
            AttributionKind::EnginePoolShare
        );
        assert_eq!(report.get(1).unwrap().bytes(), 50_000 * KIB);
        assert_eq!(report.get(3).unwrap().bytes(), 90_000 * KIB);
    }

    #[test]
    fn no_renderer_falls_back_to_labelled_prior() {
        let proc = FakeProc::new("prior");
        proc.add(
            100,
            1,
            "shadowbrowser",
            &["./shadowbrowser"],
            'S',
            1000,
            60_000,
            Some(40_000),
            true,
        );
        let sampler = proc.sampler();
        let tree = sampler.sample_tree(&[100]);
        let hints = [
            hint(1, EngineKind::Servo),
            hint(2, EngineKind::WebKit),
            hint(3, EngineKind::Chromium),
        ];
        let report = sampler.attribute(&tree, &hints);
        assert_eq!(report.get(1).unwrap().bytes(), SERVO_PRIOR_BYTES);
        assert_eq!(report.get(2).unwrap().bytes(), WEBKIT_PRIOR_BYTES);
        assert_eq!(report.get(3).unwrap().bytes(), CHROMIUM_PRIOR_BYTES);
        for tab in &report.tabs {
            assert_eq!(tab.attribution, AttributionKind::Prior);
            assert_eq!(tab.source(), RamSource::EnginePrior);
            assert!(!tab.source().is_measured());
        }
    }

    #[test]
    fn asleep_and_internal_are_real_zeroes() {
        let proc = standard_tree("zeroes");
        let sampler = proc.sampler();
        let tree = sampler.sample_tree(&[100]);
        let hints = [
            TabProcessHint::new(1, Some(EngineKind::Chromium), TabStatus::Asleep),
            TabProcessHint::new(2, None, TabStatus::Active),
        ];
        let report = sampler.attribute(&tree, &hints);
        assert_eq!(report.get(1).unwrap().bytes(), 0);
        assert_eq!(
            report.get(1).unwrap().attribution,
            AttributionKind::Discarded
        );
        assert_eq!(report.get(2).unwrap().bytes(), 0);
        assert_eq!(
            report.get(2).unwrap().attribution,
            AttributionKind::Internal
        );
        assert!(report.get(1).unwrap().is_exact());
    }

    #[test]
    fn learn_from_feeds_estimator_and_shifts_prior() {
        let proc = standard_tree("learn");
        let mut sampler = proc.sampler();
        let tree = sampler.sample_tree(&[100]);
        // Servo 101 (zombie 108 has PSS 0, rejected), WebKit 102, CEF 105+106.
        assert_eq!(sampler.learn_from(&tree), 4);
        assert_eq!(sampler.estimator().sample_count(EngineKind::Chromium), 2);
        let (bytes, source) = sampler
            .estimator()
            .estimate(EngineKind::Chromium, PageWeight::Normal);
        assert_eq!(source, RamSource::LearnedPrior);
        // Learned from ~150-170 MB renderers: near the 160 MiB prior, and
        // definitely not the raw prior constant anymore.
        assert!(bytes > 140 * MIB && bytes < 180 * MIB, "got {bytes}");
    }

    #[test]
    fn sample_one_stop_with_fake_tree() {
        let proc = standard_tree("onestop");
        let mut sampler = proc.sampler();
        let hints = [hint(1, EngineKind::WebKit)];
        let snapshot = sampler.sample(&[100], &hints, true);
        assert!(snapshot.tree.complete);
        assert_eq!(snapshot.report.get(1).unwrap().bytes(), 90_000 * KIB);
        assert_eq!(
            snapshot.report.get(1).unwrap().attribution,
            AttributionKind::EnginePoolShare
        );
    }

    // -- UI cache + labels ---------------------------------------------------

    #[test]
    fn ui_cache_gates_cadence_invalidate_and_staleness() {
        let proc = standard_tree("ui-cache");
        let mut cache = PerfUiCache::with_sampler(proc.sampler());
        let hints = [
            hint(1, EngineKind::Servo).with_renderer_pid(101, None),
            hint(2, EngineKind::Chromium),
        ];
        let t0 = Instant::now();
        // No snapshot yet: UI must fall back, never show a number.
        assert!(cache.tab_note(1, t0).is_none());
        assert!(cache.total_note(t0).is_none());
        // First refresh always lands (dirty from construction).
        assert!(cache.refresh_if_due_with_roots(&hints, &[100], t0));
        assert!(cache.last_sample_took().is_some());
        // Servo hint verified -> starttime remembered for the next hint.
        assert_eq!(cache.renderer_starttime(1, 101), Some(1100));
        assert_eq!(cache.renderer_starttime(1, 999), None);
        let servo_note = cache.tab_note(1, t0).unwrap();
        assert!(
            servo_note.contains("PSS đo từ renderer Servo"),
            "{servo_note}"
        );
        assert!(!servo_note.contains('~'), "measured is plain: {servo_note}");
        let cef_note = cache.tab_note(2, t0).unwrap();
        assert!(
            cef_note.starts_with("RAM: ~") && cef_note.contains("pool 2 renderer"),
            "{cef_note}"
        );
        assert!(cache.total_note(t0).unwrap().contains("(PSS)"));
        // Inside the interval: no re-sample (sync_chrome storms are free).
        assert!(!cache.refresh_if_due_with_roots(&hints, &[100], t0 + Duration::from_secs(1)));
        // The tick's pre-checks agree with the gate, at both cadences:
        // hidden-UI cadence is not due at the visible interval, and
        // `due_in` counts down to the stretched deadline.
        assert!(!cache.is_due(t0 + Duration::from_secs(1), PERF_SAMPLE_INTERVAL));
        assert!(cache.is_due(t0 + PERF_SAMPLE_INTERVAL, PERF_SAMPLE_INTERVAL));
        assert!(!cache.is_due(t0 + PERF_SAMPLE_INTERVAL, PERF_SAMPLE_INTERVAL_HIDDEN_UI));
        assert_eq!(
            cache.due_in(t0 + Duration::from_secs(1), PERF_SAMPLE_INTERVAL_HIDDEN_UI),
            Some(PERF_SAMPLE_INTERVAL_HIDDEN_UI - Duration::from_secs(1))
        );
        assert_eq!(
            cache.due_in(t0 + PERF_SAMPLE_INTERVAL, PERF_SAMPLE_INTERVAL),
            None
        );
        // invalidate() (tab opened/closed/slept) forces the next tick.
        cache.invalidate();
        assert!(cache.refresh_if_due_with_roots(&hints, &[100], t0 + Duration::from_secs(1)));
        // Interval elapsed: due again without invalidate.
        assert!(cache.refresh_if_due_with_roots(
            &hints,
            &[100],
            t0 + Duration::from_secs(1) + PERF_SAMPLE_INTERVAL
        ));
        // Stale snapshot: notes withdraw instead of posing as current.
        let stale = t0
            + Duration::from_secs(1)
            + PERF_SAMPLE_INTERVAL
            + PERF_STALE_AFTER
            + Duration::from_secs(1);
        assert!(cache.is_stale(stale));
        assert!(cache.tab_note(1, stale).is_none());
        assert!(cache.total_note(stale).is_none());
        // Tab absent from snapshot -> fallback, not a borrowed number.
        assert!(cache.tab_note(99, t0).is_none());
    }

    #[test]
    fn ui_cache_forgets_rejected_hint_starttime() {
        let proc = standard_tree("ui-cache-stale-hint");
        let mut cache = PerfUiCache::with_sampler(proc.sampler());
        let t0 = Instant::now();
        let good = [hint(1, EngineKind::Servo).with_renderer_pid(101, None)];
        assert!(cache.refresh_if_due_with_roots(&good, &[100], t0));
        assert_eq!(cache.renderer_starttime(1, 101), Some(1100));
        // Same PID, wrong starttime (recycled): rejected + forgotten.
        let recycled = [hint(1, EngineKind::Servo).with_renderer_pid(101, Some(42))];
        cache.invalidate();
        assert!(cache.refresh_if_due_with_roots(&recycled, &[100], t0));
        assert_eq!(cache.renderer_starttime(1, 101), None);
        // Closed tab leaves the hint set: entry pruned.
        let good = [hint(1, EngineKind::Servo).with_renderer_pid(101, None)];
        cache.invalidate();
        assert!(cache.refresh_if_due_with_roots(&good, &[100], t0));
        assert_eq!(cache.renderer_starttime(1, 101), Some(1100));
        cache.invalidate();
        assert!(cache.refresh_if_due_with_roots(&[], &[100], t0));
        assert_eq!(cache.renderer_starttime(1, 101), None);
    }

    #[test]
    fn ram_notes_never_fake_a_measurement() {
        let proc = standard_tree("ui-notes");
        let sampler = proc.sampler();
        let tree = sampler.sample_tree(&[100]);
        let hints = [
            TabProcessHint::new(1, Some(EngineKind::Chromium), TabStatus::Asleep),
            TabProcessHint::new(2, None, TabStatus::Active),
        ];
        let report = sampler.attribute(&tree, &hints);
        assert_eq!(
            format_tab_ram_note(report.get(1).unwrap()),
            "RAM: 0 (đang ngủ, không renderer)"
        );
        assert_eq!(
            format_tab_ram_note(report.get(2).unwrap()),
            "RAM: 0 renderer (trang nội bộ)"
        );
        // Prior (no renderer in an empty tree): ~ + estimate wording.
        let empty = sampler.sample_tree(&[424_242]);
        let prior = sampler.attribute(&empty, &[hint(3, EngineKind::Chromium)]);
        let note = format_tab_ram_note(prior.get(3).unwrap());
        assert!(
            note.contains("~160 MB") && note.contains("ước lượng") && note.contains("dùng chung"),
            "{note}"
        );
        // Incomplete tree total degrades to a labelled bound.
        let total = format_tree_ram_note(&empty);
        assert!(total.contains("chưa đo"), "{total}");
    }

    #[test]
    fn real_proc_self_sample_is_sane() {
        // Smoke test against the live /proc: our own process must appear,
        // with RSS > 0. PSS may be unavailable in restricted containers,
        // so only assert what must hold everywhere.
        let sampler = PerfSampler::new();
        let tree = sampler.sample_self_tree();
        let me = tree.get(std::process::id()).expect("self in tree");
        assert!(me.memory.rss_bytes.unwrap_or(0) > 0);
        assert_eq!(tree.missing_root_pids.len(), 0);
        assert!(tree.scanned_processes >= tree.processes.len());
    }
}
