//! Vertical-tabs workspace model: spaces, coloured tab groups, pinned
//! "essentials", split pairs, keep-awake exemptions and lazy-restore
//! ordering. Pure logic only — no GTK, no engine, no I/O.
//!
//! # Where this sits
//!
//! [`crate::tab::TabManager`] stays the single owner of the flat tab list
//! (URL/title/status/sleep timers). [`Workspace`] is an *overlay* keyed by
//! [`TabId`]: it records which space/group each tab belongs to, how it is
//! pinned, whether the user asked to keep it awake, and which two tabs form
//! a split. The UI keeps both in sync (register on open, unregister on
//! close) and renders the sidebar from [`Workspace::sidebar_rows`] instead
//! of inventing ordering rules in widget code.
//!
//! # Invariants (enforced by every mutator, re-checked on snapshot load)
//!
//! - At least one space always exists; the active space always exists.
//! - A tab is registered at most once and belongs to exactly one space
//!   (its "home" space). Essentials are *displayed* in every space but
//!   still have a home space to return to when unpinned.
//! - A group belongs to one space; only unpinned tabs of that same space
//!   can join it (Chrome's rule: pinned tabs cannot be grouped).
//! - A tab is in at most one split; split partners are distinct tabs of
//!   the same space (an essential may split with a tab of any space,
//!   because essentials are global).
//! - Resource ceilings mirror `settings.rs`: at most
//!   [`MAX_ESSENTIALS`] essentials and [`MAX_KEEP_AWAKE`] user keep-awake
//!   tabs, so exemptions cannot silently eat the whole awake-background
//!   budget (4) plus renderer budget (2 CEF) the rest of the core enforces.
//!
//! # Sleep interaction
//!
//! [`Workspace::keep_awake_reasons`] is the one place that decides why a
//! tab must not sleep for workspace reasons (pinned/essential, explicit
//! keep-awake, visible split partner). `tab.rs` already exempts
//! pinned/audible via `SleepPolicy`; the UI syncs `TabState::pinned` from
//! [`PinKind`] and passes [`Workspace::sleep_exempt_ids`] for the rest.
//! Exempt tabs still *consume* awake-background budget, exactly like
//! pinned tabs do in `TabManager::tabs_to_sleep`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::palette::SplitLayout;
use crate::tab::{SessionSnapshot, TabId, TabState, TabStatus};

pub type SpaceId = u64;
pub type GroupId = u64;

/// Hard ceilings. Spaces/groups are organisational, essentials/keep-awake
/// are resource exemptions, hence the much smaller caps on the latter.
pub const MAX_SPACES: usize = 16;
pub const MAX_GROUPS_PER_SPACE: usize = 32;
pub const MAX_ESSENTIALS: usize = 8;
/// Matches `settings::MAX_AWAKE_BACKGROUND`: keep-awake alone can never
/// claim more awake slots than the background budget allows.
pub const MAX_KEEP_AWAKE: usize = 4;

/// Sidebar geometry (CSS px). The rail shows favicons only.
pub const SIDEBAR_RAIL_WIDTH_PX: u32 = 56;
pub const SIDEBAR_DEFAULT_WIDTH_PX: u32 = 240;
pub const SIDEBAR_MIN_WIDTH_PX: u32 = 180;
pub const SIDEBAR_MAX_WIDTH_PX: u32 = 360;
/// Split ratio bounds in permille of the primary pane (20%..=80%) so a
/// pane can never be dragged to invisibility.
pub const SPLIT_RATIO_MIN_PERMILLE: u16 = 200;
pub const SPLIT_RATIO_MAX_PERMILLE: u16 = 800;
pub const SPLIT_RATIO_DEFAULT_PERMILLE: u16 = 500;

pub const WORKSPACE_SNAPSHOT_VERSION: u32 = 1;

// ------------------------------------------------------------------ colour

/// Tab-group / space colour. The nine Chrome group colours, in Chrome's
/// order, so imported groups map 1:1 later.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GroupColor {
    Grey,
    #[default]
    Blue,
    Red,
    Yellow,
    Green,
    Pink,
    Purple,
    Cyan,
    Orange,
}

impl GroupColor {
    pub fn all() -> [GroupColor; 9] {
        use GroupColor::*;
        [Grey, Blue, Red, Yellow, Green, Pink, Purple, Cyan, Orange]
    }

    /// Stable machine name (also the serde name).
    pub fn as_str(self) -> &'static str {
        match self {
            GroupColor::Grey => "grey",
            GroupColor::Blue => "blue",
            GroupColor::Red => "red",
            GroupColor::Yellow => "yellow",
            GroupColor::Green => "green",
            GroupColor::Pink => "pink",
            GroupColor::Purple => "purple",
            GroupColor::Cyan => "cyan",
            GroupColor::Orange => "orange",
        }
    }

    /// Vietnamese UI label.
    pub fn label(self) -> &'static str {
        match self {
            GroupColor::Grey => "Xám",
            GroupColor::Blue => "Xanh dương",
            GroupColor::Red => "Đỏ",
            GroupColor::Yellow => "Vàng",
            GroupColor::Green => "Xanh lá",
            GroupColor::Pink => "Hồng",
            GroupColor::Purple => "Tím",
            GroupColor::Cyan => "Xanh ngọc",
            GroupColor::Orange => "Cam",
        }
    }

    /// Accent hex for the group chip / space dot. Chosen readable on both
    /// light and dark chrome; the UI may derive tints from it.
    pub fn hex(self) -> &'static str {
        match self {
            GroupColor::Grey => "#80868b",
            GroupColor::Blue => "#1a73e8",
            GroupColor::Red => "#d93025",
            GroupColor::Yellow => "#f9ab00",
            GroupColor::Green => "#188038",
            GroupColor::Pink => "#d01884",
            GroupColor::Purple => "#9334e6",
            GroupColor::Cyan => "#007b83",
            GroupColor::Orange => "#e8710a",
        }
    }

    /// Parse an English or Vietnamese colour name, or one of [`Self::hex`]
    /// values (case-insensitive). Used by import/settings, never guessed.
    pub fn parse(s: &str) -> Option<GroupColor> {
        let t = s.trim().to_ascii_lowercase();
        GroupColor::all()
            .into_iter()
            .find(|c| c.as_str() == t || c.label().to_ascii_lowercase() == t || c.hex() == t)
    }

    /// Next colour in palette order (wraps). For "cycle colour" shortcuts.
    pub fn next(self) -> GroupColor {
        let all = GroupColor::all();
        let i = all.iter().position(|c| *c == self).unwrap_or(0);
        all[(i + 1) % all.len()]
    }
}

// ------------------------------------------------------------------- model

/// A space (Arc-style workspace): a named, coloured bucket of tabs shown
/// one at a time in the sidebar. Spaces share one profile/history; they
/// are purely organisational, not separate cookie jars.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Space {
    pub id: SpaceId,
    pub name: String,
    pub color: GroupColor,
    /// Short text icon (emoji/glyph) for the space switcher; may be empty.
    #[serde(default)]
    pub icon: String,
}

/// A coloured, collapsible tab group inside one space.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TabGroup {
    pub id: GroupId,
    pub space_id: SpaceId,
    pub name: String,
    pub color: GroupColor,
    #[serde(default)]
    pub collapsed: bool,
}

/// How a tab is pinned. `Essential` is Arc's global pin: shown at the top
/// of *every* space. `Pinned` is space-local. Both exempt from sleep and
/// both are excluded from groups.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PinKind {
    #[default]
    None,
    Pinned,
    Essential,
}

impl PinKind {
    pub fn is_pinned(self) -> bool {
        self != PinKind::None
    }
}

/// Workspace metadata for one registered tab.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TabPlacement {
    pub tab_id: TabId,
    /// Home space. Essentials render in all spaces but unpin back here.
    pub space_id: SpaceId,
    pub group_id: Option<GroupId>,
    pub pin: PinKind,
    /// Explicit user "keep awake" (never auto-sleep this tab).
    pub keep_awake: bool,
    /// Last time the tab was selected/focused (unix secs); drives
    /// restore/discard ordering. 0 = never / unknown.
    pub last_accessed_at: i64,
}

/// Which pane of a split is focused. The focused pane's tab is the one
/// the UI reports as `TabManager::active_id`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SplitPane {
    Primary,
    Secondary,
}

/// Two tabs shown side by side / stacked in one viewport.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SplitPair {
    pub primary: TabId,
    pub secondary: TabId,
    pub layout: SplitLayout,
    /// Primary pane share, permille, clamped to 200..=800.
    pub ratio_permille: u16,
    pub focused: SplitPane,
}

impl SplitPair {
    pub fn contains(&self, tab: TabId) -> bool {
        self.primary == tab || self.secondary == tab
    }
    pub fn partner(&self, tab: TabId) -> Option<TabId> {
        if self.primary == tab {
            Some(self.secondary)
        } else if self.secondary == tab {
            Some(self.primary)
        } else {
            None
        }
    }
    pub fn focused_tab(&self) -> TabId {
        match self.focused {
            SplitPane::Primary => self.primary,
            SplitPane::Secondary => self.secondary,
        }
    }
    pub fn unfocused_tab(&self) -> TabId {
        self.partner(self.focused_tab()).unwrap_or(self.primary)
    }
    pub fn role_of(&self, tab: TabId) -> Option<SplitRole> {
        if self.primary == tab {
            Some(SplitRole::Primary)
        } else if self.secondary == tab {
            Some(SplitRole::Secondary)
        } else {
            None
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SplitRole {
    Primary,
    Secondary,
}

/// Why a tab must not be auto-slept. Empty vec = fair game for sleep.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum KeepAwakeReason {
    /// The active (focused) tab.
    Active,
    /// Visible next to the active tab in a split.
    SplitVisible,
    Essential,
    Pinned,
    /// User explicitly toggled keep-awake.
    UserKeepAwake,
    /// Playing audio (reported by the engine/UI, not stored here).
    Audible,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkspaceError {
    UnknownSpace(SpaceId),
    UnknownGroup(GroupId),
    UnknownTab(TabId),
    DuplicateTab(TabId),
    /// The last remaining space cannot be deleted.
    LastSpace,
    SpaceLimit,
    GroupLimit,
    EssentialLimit,
    KeepAwakeLimit,
    /// Group belongs to a different space than the tab.
    CrossSpaceGroup,
    /// Pinned/essential tabs cannot join a group; unpin first.
    PinnedCannotGroup(TabId),
    SplitSelf,
    /// One of the tabs is already in a split; close it first.
    AlreadySplit(TabId),
    /// Split partners must share a space (unless one is essential).
    CrossSpaceSplit,
    UnsupportedSnapshotVersion(u32),
}

impl fmt::Display for WorkspaceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        use WorkspaceError::*;
        match self {
            UnknownSpace(id) => write!(f, "không có space {id}"),
            UnknownGroup(id) => write!(f, "không có nhóm {id}"),
            UnknownTab(id) => write!(f, "tab {id} chưa đăng ký workspace"),
            DuplicateTab(id) => write!(f, "tab {id} đã đăng ký workspace"),
            LastSpace => write!(f, "không xoá được space cuối cùng"),
            SpaceLimit => write!(f, "tối đa {MAX_SPACES} space"),
            GroupLimit => write!(f, "tối đa {MAX_GROUPS_PER_SPACE} nhóm mỗi space"),
            EssentialLimit => write!(f, "tối đa {MAX_ESSENTIALS} essential"),
            KeepAwakeLimit => write!(f, "tối đa {MAX_KEEP_AWAKE} tab keep-awake"),
            CrossSpaceGroup => write!(f, "nhóm thuộc space khác"),
            PinnedCannotGroup(id) => write!(f, "tab {id} đang ghim, không vào nhóm được"),
            SplitSelf => write!(f, "không split một tab với chính nó"),
            AlreadySplit(id) => write!(f, "tab {id} đã ở trong một split"),
            CrossSpaceSplit => write!(f, "hai tab split phải cùng space"),
            UnsupportedSnapshotVersion(v) => {
                write!(f, "workspace snapshot version {v} chưa hỗ trợ")
            }
        }
    }
}
impl std::error::Error for WorkspaceError {}

pub type WorkspaceResult<T> = Result<T, WorkspaceError>;

// ------------------------------------------------------------ sidebar rows

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SidebarSection {
    Essentials,
    Pinned,
    Tabs,
}

impl SidebarSection {
    pub fn label(self) -> &'static str {
        match self {
            SidebarSection::Essentials => "Essentials",
            SidebarSection::Pinned => "Đã ghim",
            SidebarSection::Tabs => "Tab",
        }
    }
}

/// One tab row in the sidebar projection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SidebarTabRow {
    pub tab_id: TabId,
    /// Home space (differs from the viewed space only for essentials).
    pub space_id: SpaceId,
    pub group_id: Option<GroupId>,
    pub group_color: Option<GroupColor>,
    pub pin: PinKind,
    pub keep_awake: bool,
    pub is_active: bool,
    pub split_role: Option<SplitRole>,
    /// 0 = top level, 1 = inside a group.
    pub indent: u8,
}

/// Flattened sidebar content for one space, top to bottom. The UI renders
/// this verbatim; all ordering/collapse rules live here and are tested.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SidebarRow {
    Section {
        kind: SidebarSection,
        count: usize,
    },
    GroupHeader {
        group_id: GroupId,
        name: String,
        color: GroupColor,
        collapsed: bool,
        tab_count: usize,
        /// True even when collapsed, so the header can show activity.
        has_active: bool,
    },
    Tab(SidebarTabRow),
}

// ------------------------------------------------------------ sidebar prefs

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SidebarModePref {
    /// Expanded on wide windows, rail when narrow, hidden when tiny.
    #[default]
    Auto,
    Expanded,
    Rail,
    Hidden,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SidebarMode {
    Expanded,
    Rail,
    Hidden,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SidebarDensity {
    #[default]
    Comfortable,
    Compact,
}

impl SidebarDensity {
    pub fn row_height_px(self) -> u32 {
        match self {
            SidebarDensity::Comfortable => 36,
            SidebarDensity::Compact => 28,
        }
    }
}

/// Persistable sidebar preferences (width/mode/density). Pure values;
/// `settings.rs` owns storage keys when the UI wires this up.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidebarPrefs {
    pub width_px: u32,
    pub mode: SidebarModePref,
    pub density: SidebarDensity,
}

impl Default for SidebarPrefs {
    fn default() -> Self {
        Self {
            width_px: SIDEBAR_DEFAULT_WIDTH_PX,
            mode: SidebarModePref::Auto,
            density: SidebarDensity::Comfortable,
        }
    }
}

impl SidebarPrefs {
    pub fn sanitize(&mut self) {
        self.width_px = self
            .width_px
            .clamp(SIDEBAR_MIN_WIDTH_PX, SIDEBAR_MAX_WIDTH_PX);
    }

    /// Effective mode for a window width. An explicit Expanded/Rail choice
    /// is respected down to 560px; below that the page wins and the
    /// sidebar hides (summonable as overlay by the UI). Auto collapses to
    /// the rail under 1100px so the page keeps a usable width on the
    /// 2-monitor / small-window setups this browser targets.
    pub fn effective_mode(&self, window_width_px: u32) -> SidebarMode {
        if window_width_px < 560 {
            return SidebarMode::Hidden;
        }
        match self.mode {
            SidebarModePref::Hidden => SidebarMode::Hidden,
            SidebarModePref::Rail => SidebarMode::Rail,
            SidebarModePref::Expanded => SidebarMode::Expanded,
            SidebarModePref::Auto => {
                if window_width_px >= 1100 {
                    SidebarMode::Expanded
                } else {
                    SidebarMode::Rail
                }
            }
        }
    }

    pub fn sidebar_width_px(&self, mode: SidebarMode) -> u32 {
        match mode {
            SidebarMode::Expanded => self
                .width_px
                .clamp(SIDEBAR_MIN_WIDTH_PX, SIDEBAR_MAX_WIDTH_PX),
            SidebarMode::Rail => SIDEBAR_RAIL_WIDTH_PX,
            SidebarMode::Hidden => 0,
        }
    }
}

// ---------------------------------------------------------------- workspace

/// Outcome of moving a tab between spaces, so the UI can tear down the
/// split/group visuals that the move invalidated.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MoveOutcome {
    pub from_space: SpaceId,
    pub to_space: SpaceId,
    /// Partner left behind when the move dissolved a split.
    pub split_dissolved_partner: Option<TabId>,
    pub group_cleared: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnregisterOutcome {
    pub placement: TabPlacement,
    pub split_dissolved_partner: Option<TabId>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeleteSpaceOutcome {
    /// Tabs re-homed to the fallback space (never closed).
    pub moved_tabs: Vec<TabId>,
    pub removed_groups: Vec<GroupId>,
    pub fallback_space: SpaceId,
    pub active_space: SpaceId,
}

/// The workspace overlay. See module docs for invariants.
#[derive(Clone, Debug)]
pub struct Workspace {
    spaces: Vec<Space>,
    groups: Vec<TabGroup>,
    placements: BTreeMap<TabId, TabPlacement>,
    /// Global sidebar order of registered tabs (drag-reorder target).
    /// Bucket filtering (essential/pinned/group) happens in projection.
    tab_order: Vec<TabId>,
    splits: Vec<SplitPair>,
    active_space: SpaceId,
    next_space_id: SpaceId,
    next_group_id: GroupId,
}

fn clean_name(name: &str, fallback: &str) -> String {
    let collapsed: String = name.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed: String = collapsed.chars().take(48).collect();
    if trimmed.is_empty() {
        fallback.to_string()
    } else {
        trimmed
    }
}

impl Default for Workspace {
    fn default() -> Self {
        Self::new()
    }
}

impl Workspace {
    /// One default space ("Mặc định", blue), active.
    pub fn new() -> Self {
        Self {
            spaces: vec![Space {
                id: 1,
                name: "Mặc định".into(),
                color: GroupColor::Blue,
                icon: String::new(),
            }],
            groups: Vec::new(),
            placements: BTreeMap::new(),
            tab_order: Vec::new(),
            splits: Vec::new(),
            active_space: 1,
            next_space_id: 2,
            next_group_id: 1,
        }
    }

    // -- accessors ------------------------------------------------------
    pub fn spaces(&self) -> &[Space] {
        &self.spaces
    }
    pub fn groups(&self) -> &[TabGroup] {
        &self.groups
    }
    pub fn splits(&self) -> &[SplitPair] {
        &self.splits
    }
    pub fn active_space_id(&self) -> SpaceId {
        self.active_space
    }
    pub fn space(&self, id: SpaceId) -> Option<&Space> {
        self.spaces.iter().find(|s| s.id == id)
    }
    pub fn group(&self, id: GroupId) -> Option<&TabGroup> {
        self.groups.iter().find(|g| g.id == id)
    }
    pub fn placement(&self, tab: TabId) -> Option<&TabPlacement> {
        self.placements.get(&tab)
    }
    pub fn is_registered(&self, tab: TabId) -> bool {
        self.placements.contains_key(&tab)
    }
    pub fn tab_order(&self) -> &[TabId] {
        &self.tab_order
    }

    pub fn groups_in_space(&self, space: SpaceId) -> Vec<&TabGroup> {
        self.groups.iter().filter(|g| g.space_id == space).collect()
    }

    /// Registered tabs whose home is `space`, in sidebar order
    /// (essentials included; projection decides where they render).
    pub fn tabs_in_space(&self, space: SpaceId) -> Vec<TabId> {
        self.tab_order
            .iter()
            .copied()
            .filter(|t| self.placements.get(t).map(|p| p.space_id) == Some(space))
            .collect()
    }

    pub fn tabs_in_group(&self, group: GroupId) -> Vec<TabId> {
        self.tab_order
            .iter()
            .copied()
            .filter(|t| self.placements.get(t).and_then(|p| p.group_id) == Some(group))
            .collect()
    }

    pub fn essentials(&self) -> Vec<TabId> {
        self.tab_order
            .iter()
            .copied()
            .filter(|t| self.placements.get(t).map(|p| p.pin) == Some(PinKind::Essential))
            .collect()
    }

    pub fn keep_awake_count(&self) -> usize {
        self.placements.values().filter(|p| p.keep_awake).count()
    }

    // -- spaces ---------------------------------------------------------
    /// Create a space. `color: None` picks the next palette colour by
    /// space count so new spaces are visually distinct by default.
    pub fn create_space(
        &mut self,
        name: &str,
        color: Option<GroupColor>,
    ) -> WorkspaceResult<SpaceId> {
        if self.spaces.len() >= MAX_SPACES {
            return Err(WorkspaceError::SpaceLimit);
        }
        let id = self.next_space_id;
        self.next_space_id = self.next_space_id.saturating_add(1);
        let color = color.unwrap_or_else(|| GroupColor::all()[self.spaces.len() % 9]);
        self.spaces.push(Space {
            id,
            name: clean_name(name, "Space mới"),
            color,
            icon: String::new(),
        });
        Ok(id)
    }

    pub fn rename_space(&mut self, id: SpaceId, name: &str) -> WorkspaceResult<()> {
        let s = self
            .spaces
            .iter_mut()
            .find(|s| s.id == id)
            .ok_or(WorkspaceError::UnknownSpace(id))?;
        s.name = clean_name(name, "Space mới");
        Ok(())
    }

    pub fn set_space_color(&mut self, id: SpaceId, color: GroupColor) -> WorkspaceResult<()> {
        let s = self
            .spaces
            .iter_mut()
            .find(|s| s.id == id)
            .ok_or(WorkspaceError::UnknownSpace(id))?;
        s.color = color;
        Ok(())
    }

    pub fn set_space_icon(&mut self, id: SpaceId, icon: &str) -> WorkspaceResult<()> {
        let s = self
            .spaces
            .iter_mut()
            .find(|s| s.id == id)
            .ok_or(WorkspaceError::UnknownSpace(id))?;
        s.icon = icon.trim().chars().take(4).collect();
        Ok(())
    }

    pub fn set_active_space(&mut self, id: SpaceId) -> WorkspaceResult<SpaceId> {
        if self.space(id).is_none() {
            return Err(WorkspaceError::UnknownSpace(id));
        }
        let prev = self.active_space;
        self.active_space = id;
        Ok(prev)
    }

    /// Cycle the active space by `delta` (wraps; Ctrl+Alt+←/→, swipe).
    pub fn cycle_space(&mut self, delta: i32) -> SpaceId {
        let n = self.spaces.len() as i32;
        let cur = self
            .spaces
            .iter()
            .position(|s| s.id == self.active_space)
            .unwrap_or(0) as i32;
        let next = (cur + delta).rem_euclid(n) as usize;
        self.active_space = self.spaces[next].id;
        self.active_space
    }

    /// Reorder spaces in the switcher (index clamped).
    pub fn move_space(&mut self, id: SpaceId, new_index: usize) -> WorkspaceResult<()> {
        let pos = self
            .spaces
            .iter()
            .position(|s| s.id == id)
            .ok_or(WorkspaceError::UnknownSpace(id))?;
        let target = new_index.min(self.spaces.len() - 1);
        let space = self.spaces.remove(pos);
        self.spaces.insert(target, space);
        Ok(())
    }

    /// Delete a space. Its tabs are re-homed to the neighbouring space
    /// (never closed), its groups are removed, splits survive because
    /// both partners move together. The last space cannot be deleted.
    pub fn delete_space(&mut self, id: SpaceId) -> WorkspaceResult<DeleteSpaceOutcome> {
        let pos = self
            .spaces
            .iter()
            .position(|s| s.id == id)
            .ok_or(WorkspaceError::UnknownSpace(id))?;
        if self.spaces.len() == 1 {
            return Err(WorkspaceError::LastSpace);
        }
        self.spaces.remove(pos);
        let fallback = self.spaces[pos.saturating_sub(1).min(self.spaces.len() - 1)].id;
        let removed_groups: Vec<GroupId> = self
            .groups
            .iter()
            .filter(|g| g.space_id == id)
            .map(|g| g.id)
            .collect();
        self.groups.retain(|g| g.space_id != id);
        let mut moved_tabs = Vec::new();
        for tab in &self.tab_order {
            if let Some(p) = self.placements.get_mut(tab) {
                if p.space_id == id {
                    p.space_id = fallback;
                    p.group_id = None;
                    moved_tabs.push(*tab);
                }
            }
        }
        if self.active_space == id {
            self.active_space = fallback;
        }
        Ok(DeleteSpaceOutcome {
            moved_tabs,
            removed_groups,
            fallback_space: fallback,
            active_space: self.active_space,
        })
    }

    // -- tabs -----------------------------------------------------------
    /// Register a freshly opened/restored tab. `space: None` = active
    /// space. New tabs append to the sidebar order.
    pub fn register_tab(
        &mut self,
        tab: TabId,
        space: Option<SpaceId>,
        now: i64,
    ) -> WorkspaceResult<()> {
        if self.placements.contains_key(&tab) {
            return Err(WorkspaceError::DuplicateTab(tab));
        }
        let space_id = space.unwrap_or(self.active_space);
        if self.space(space_id).is_none() {
            return Err(WorkspaceError::UnknownSpace(space_id));
        }
        self.placements.insert(
            tab,
            TabPlacement {
                tab_id: tab,
                space_id,
                group_id: None,
                pin: PinKind::None,
                keep_awake: false,
                last_accessed_at: now,
            },
        );
        self.tab_order.push(tab);
        Ok(())
    }

    /// Unregister a closed tab; dissolves its split if any.
    pub fn unregister_tab(&mut self, tab: TabId) -> Option<UnregisterOutcome> {
        let placement = self.placements.remove(&tab)?;
        self.tab_order.retain(|t| *t != tab);
        let split_dissolved_partner = self.close_split(tab).and_then(|s| s.partner(tab));
        Some(UnregisterOutcome {
            placement,
            split_dissolved_partner,
        })
    }

    /// Record selection/focus for restore & discard ordering.
    pub fn touch_tab(&mut self, tab: TabId, now: i64) {
        if let Some(p) = self.placements.get_mut(&tab) {
            p.last_accessed_at = now;
        }
    }

    /// Drag-reorder: move `tab` before `target` (`None` = end). Bucket
    /// rules still apply in projection, so dragging an essential among
    /// ordinary tabs only reorders it within the essentials strip.
    pub fn move_tab_before(&mut self, tab: TabId, target: Option<TabId>) -> WorkspaceResult<()> {
        if !self.is_registered(tab) {
            return Err(WorkspaceError::UnknownTab(tab));
        }
        if target == Some(tab) {
            return Ok(());
        }
        if let Some(t) = target {
            if !self.is_registered(t) {
                return Err(WorkspaceError::UnknownTab(t));
            }
        }
        self.tab_order.retain(|t| *t != tab);
        match target.and_then(|t| self.tab_order.iter().position(|x| *x == t)) {
            Some(pos) => self.tab_order.insert(pos, tab),
            None => self.tab_order.push(tab),
        }
        Ok(())
    }

    /// Move a tab to another space. Clears its group; dissolves its
    /// split unless the partner is essential (global) — the partner is
    /// reported so the UI can collapse the pane.
    pub fn move_tab_to_space(&mut self, tab: TabId, to: SpaceId) -> WorkspaceResult<MoveOutcome> {
        if self.space(to).is_none() {
            return Err(WorkspaceError::UnknownSpace(to));
        }
        let from = self
            .placement(tab)
            .ok_or(WorkspaceError::UnknownTab(tab))?
            .space_id;
        if from == to {
            return Ok(MoveOutcome {
                from_space: from,
                to_space: to,
                split_dissolved_partner: None,
                group_cleared: false,
            });
        }
        let mut split_dissolved_partner = None;
        if let Some(partner) = self.split_partner(tab) {
            let partner_essential =
                self.placement(partner).map(|p| p.pin) == Some(PinKind::Essential);
            let self_essential = self.placement(tab).map(|p| p.pin) == Some(PinKind::Essential);
            if !partner_essential && !self_essential {
                self.close_split(tab);
                split_dissolved_partner = Some(partner);
            }
        }
        let p = self.placements.get_mut(&tab).expect("checked above");
        let group_cleared = p.group_id.take().is_some();
        p.space_id = to;
        Ok(MoveOutcome {
            from_space: from,
            to_space: to,
            split_dissolved_partner,
            group_cleared,
        })
    }

    /// Set pin kind. Pinning clears group membership. Essential is
    /// capped; re-pinning an existing essential is always allowed.
    /// Returns the previous kind.
    pub fn set_pin(&mut self, tab: TabId, pin: PinKind) -> WorkspaceResult<PinKind> {
        let prev = self
            .placement(tab)
            .ok_or(WorkspaceError::UnknownTab(tab))?
            .pin;
        if pin == PinKind::Essential
            && prev != PinKind::Essential
            && self.essentials().len() >= MAX_ESSENTIALS
        {
            return Err(WorkspaceError::EssentialLimit);
        }
        let p = self.placements.get_mut(&tab).expect("checked above");
        p.pin = pin;
        if pin.is_pinned() {
            p.group_id = None;
        }
        Ok(prev)
    }

    /// Pin-button behaviour: Pinned ⇄ None (essentials unpin to None).
    pub fn toggle_pinned(&mut self, tab: TabId) -> WorkspaceResult<PinKind> {
        let cur = self
            .placement(tab)
            .ok_or(WorkspaceError::UnknownTab(tab))?
            .pin;
        let next = if cur.is_pinned() {
            PinKind::None
        } else {
            PinKind::Pinned
        };
        self.set_pin(tab, next)?;
        Ok(next)
    }

    /// Explicit keep-awake toggle, capped at [`MAX_KEEP_AWAKE`].
    pub fn set_keep_awake(&mut self, tab: TabId, on: bool) -> WorkspaceResult<bool> {
        let cur = self
            .placement(tab)
            .ok_or(WorkspaceError::UnknownTab(tab))?
            .keep_awake;
        if on && !cur && self.keep_awake_count() >= MAX_KEEP_AWAKE {
            return Err(WorkspaceError::KeepAwakeLimit);
        }
        self.placements
            .get_mut(&tab)
            .expect("checked above")
            .keep_awake = on;
        Ok(cur)
    }

    // -- groups ---------------------------------------------------------
    /// Create a group. `color: None` picks the least-used colour in the
    /// space (palette order breaks ties), like Chrome's auto-colour.
    pub fn create_group(
        &mut self,
        space: SpaceId,
        name: &str,
        color: Option<GroupColor>,
    ) -> WorkspaceResult<GroupId> {
        if self.space(space).is_none() {
            return Err(WorkspaceError::UnknownSpace(space));
        }
        if self.groups_in_space(space).len() >= MAX_GROUPS_PER_SPACE {
            return Err(WorkspaceError::GroupLimit);
        }
        let color = color.unwrap_or_else(|| {
            GroupColor::all()
                .into_iter()
                .min_by_key(|c| {
                    self.groups
                        .iter()
                        .filter(|g| g.space_id == space && g.color == *c)
                        .count()
                })
                .unwrap_or_default()
        });
        let id = self.next_group_id;
        self.next_group_id = self.next_group_id.saturating_add(1);
        self.groups.push(TabGroup {
            id,
            space_id: space,
            name: clean_name(name, "Nhóm mới"),
            color,
            collapsed: false,
        });
        Ok(id)
    }

    /// Create a group from existing tabs atomically: every tab is
    /// validated (registered, same space, unpinned) before any mutation.
    pub fn create_group_with_tabs(
        &mut self,
        space: SpaceId,
        name: &str,
        color: Option<GroupColor>,
        tabs: &[TabId],
    ) -> WorkspaceResult<GroupId> {
        for tab in tabs {
            let p = self
                .placement(*tab)
                .ok_or(WorkspaceError::UnknownTab(*tab))?;
            if p.space_id != space {
                return Err(WorkspaceError::CrossSpaceGroup);
            }
            if p.pin.is_pinned() {
                return Err(WorkspaceError::PinnedCannotGroup(*tab));
            }
        }
        let id = self.create_group(space, name, color)?;
        for tab in tabs {
            if let Some(p) = self.placements.get_mut(tab) {
                p.group_id = Some(id);
            }
        }
        Ok(id)
    }

    pub fn rename_group(&mut self, id: GroupId, name: &str) -> WorkspaceResult<()> {
        let g = self
            .groups
            .iter_mut()
            .find(|g| g.id == id)
            .ok_or(WorkspaceError::UnknownGroup(id))?;
        g.name = clean_name(name, "Nhóm mới");
        Ok(())
    }

    pub fn set_group_color(&mut self, id: GroupId, color: GroupColor) -> WorkspaceResult<()> {
        let g = self
            .groups
            .iter_mut()
            .find(|g| g.id == id)
            .ok_or(WorkspaceError::UnknownGroup(id))?;
        g.color = color;
        Ok(())
    }

    pub fn set_group_collapsed(&mut self, id: GroupId, collapsed: bool) -> WorkspaceResult<bool> {
        let g = self
            .groups
            .iter_mut()
            .find(|g| g.id == id)
            .ok_or(WorkspaceError::UnknownGroup(id))?;
        let prev = g.collapsed;
        g.collapsed = collapsed;
        Ok(prev)
    }

    pub fn toggle_group_collapsed(&mut self, id: GroupId) -> WorkspaceResult<bool> {
        let cur = self
            .group(id)
            .ok_or(WorkspaceError::UnknownGroup(id))?
            .collapsed;
        self.set_group_collapsed(id, !cur)?;
        Ok(!cur)
    }

    /// Delete a group; member tabs stay open, ungrouped. Returns them.
    pub fn delete_group(&mut self, id: GroupId) -> WorkspaceResult<Vec<TabId>> {
        let pos = self
            .groups
            .iter()
            .position(|g| g.id == id)
            .ok_or(WorkspaceError::UnknownGroup(id))?;
        self.groups.remove(pos);
        let members = self.tabs_in_group(id);
        for tab in &members {
            if let Some(p) = self.placements.get_mut(tab) {
                p.group_id = None;
            }
        }
        Ok(members)
    }

    /// Assign (`Some`) or remove (`None`) group membership. The group
    /// must live in the tab's home space and the tab must be unpinned.
    pub fn assign_tab_to_group(
        &mut self,
        tab: TabId,
        group: Option<GroupId>,
    ) -> WorkspaceResult<Option<GroupId>> {
        let p = self.placement(tab).ok_or(WorkspaceError::UnknownTab(tab))?;
        let (space_id, pin, prev) = (p.space_id, p.pin, p.group_id);
        if let Some(gid) = group {
            let g = self.group(gid).ok_or(WorkspaceError::UnknownGroup(gid))?;
            if g.space_id != space_id {
                return Err(WorkspaceError::CrossSpaceGroup);
            }
            if pin.is_pinned() {
                return Err(WorkspaceError::PinnedCannotGroup(tab));
            }
        }
        self.placements
            .get_mut(&tab)
            .expect("checked above")
            .group_id = group;
        Ok(prev)
    }

    // -- split ----------------------------------------------------------
    pub fn split_for(&self, tab: TabId) -> Option<&SplitPair> {
        self.splits.iter().find(|s| s.contains(tab))
    }

    pub fn split_partner(&self, tab: TabId) -> Option<TabId> {
        self.split_for(tab).and_then(|s| s.partner(tab))
    }

    /// Pair two tabs into a split (primary focused, 50/50). Fails if
    /// either tab is already split — the UI closes the old split first,
    /// so a tab can never be in two panes at once.
    pub fn create_split(
        &mut self,
        primary: TabId,
        secondary: TabId,
        layout: SplitLayout,
    ) -> WorkspaceResult<SplitPair> {
        if primary == secondary {
            return Err(WorkspaceError::SplitSelf);
        }
        let a = self
            .placement(primary)
            .ok_or(WorkspaceError::UnknownTab(primary))?;
        let b = self
            .placement(secondary)
            .ok_or(WorkspaceError::UnknownTab(secondary))?;
        let same_space = a.space_id == b.space_id;
        let either_essential = a.pin == PinKind::Essential || b.pin == PinKind::Essential;
        if !same_space && !either_essential {
            return Err(WorkspaceError::CrossSpaceSplit);
        }
        for tab in [primary, secondary] {
            if self.split_for(tab).is_some() {
                return Err(WorkspaceError::AlreadySplit(tab));
            }
        }
        let pair = SplitPair {
            primary,
            secondary,
            layout,
            ratio_permille: SPLIT_RATIO_DEFAULT_PERMILLE,
            focused: SplitPane::Primary,
        };
        self.splits.push(pair);
        Ok(pair)
    }

    /// Dissolve the split containing `tab` (either pane). Both tabs stay
    /// open; the UI expands the survivor to the full viewport.
    pub fn close_split(&mut self, tab: TabId) -> Option<SplitPair> {
        let pos = self.splits.iter().position(|s| s.contains(tab))?;
        Some(self.splits.remove(pos))
    }

    pub fn set_split_layout(
        &mut self,
        tab: TabId,
        layout: SplitLayout,
    ) -> WorkspaceResult<SplitPair> {
        let s = self
            .splits
            .iter_mut()
            .find(|s| s.contains(tab))
            .ok_or(WorkspaceError::UnknownTab(tab))?;
        s.layout = layout;
        Ok(*s)
    }

    /// Drag-divider: primary share in permille, clamped 200..=800.
    pub fn set_split_ratio(&mut self, tab: TabId, ratio_permille: u16) -> WorkspaceResult<u16> {
        let s = self
            .splits
            .iter_mut()
            .find(|s| s.contains(tab))
            .ok_or(WorkspaceError::UnknownTab(tab))?;
        s.ratio_permille = ratio_permille.clamp(SPLIT_RATIO_MIN_PERMILLE, SPLIT_RATIO_MAX_PERMILLE);
        Ok(s.ratio_permille)
    }

    /// Swap panes; focus follows the tab that had it.
    pub fn swap_split(&mut self, tab: TabId) -> WorkspaceResult<SplitPair> {
        let s = self
            .splits
            .iter_mut()
            .find(|s| s.contains(tab))
            .ok_or(WorkspaceError::UnknownTab(tab))?;
        std::mem::swap(&mut s.primary, &mut s.secondary);
        s.focused = match s.focused {
            SplitPane::Primary => SplitPane::Secondary,
            SplitPane::Secondary => SplitPane::Primary,
        };
        s.ratio_permille = 1000 - s.ratio_permille;
        Ok(*s)
    }

    /// Focus the pane containing `tab`; returns the now-focused tab
    /// (which the UI makes `TabManager`'s active tab).
    pub fn focus_split_pane(&mut self, tab: TabId) -> WorkspaceResult<TabId> {
        let s = self
            .splits
            .iter_mut()
            .find(|s| s.contains(tab))
            .ok_or(WorkspaceError::UnknownTab(tab))?;
        s.focused = if s.primary == tab {
            SplitPane::Primary
        } else {
            SplitPane::Secondary
        };
        Ok(s.focused_tab())
    }

    pub fn toggle_split_focus(&mut self, tab: TabId) -> WorkspaceResult<TabId> {
        let s = self
            .splits
            .iter_mut()
            .find(|s| s.contains(tab))
            .ok_or(WorkspaceError::UnknownTab(tab))?;
        s.focused = match s.focused {
            SplitPane::Primary => SplitPane::Secondary,
            SplitPane::Secondary => SplitPane::Primary,
        };
        Ok(s.focused_tab())
    }

    // -- keep-awake / sleep ----------------------------------------------
    /// All reasons `tab` must not auto-sleep right now. `active` is
    /// `TabManager::active_id`; `audible` comes from the engine. A split
    /// partner is exempt only while the split is actually visible, i.e.
    /// its partner is the active tab.
    pub fn keep_awake_reasons(
        &self,
        tab: TabId,
        active: Option<TabId>,
        audible: bool,
    ) -> Vec<KeepAwakeReason> {
        let mut reasons = Vec::new();
        if active == Some(tab) {
            reasons.push(KeepAwakeReason::Active);
        } else if active.is_some() && self.split_partner(tab) == active {
            reasons.push(KeepAwakeReason::SplitVisible);
        }
        if let Some(p) = self.placement(tab) {
            match p.pin {
                PinKind::Essential => reasons.push(KeepAwakeReason::Essential),
                PinKind::Pinned => reasons.push(KeepAwakeReason::Pinned),
                PinKind::None => {}
            }
            if p.keep_awake {
                reasons.push(KeepAwakeReason::UserKeepAwake);
            }
        }
        if audible {
            reasons.push(KeepAwakeReason::Audible);
        }
        reasons
    }

    pub fn is_sleep_exempt(&self, tab: TabId, active: Option<TabId>, audible: bool) -> bool {
        !self.keep_awake_reasons(tab, active, audible).is_empty()
    }

    /// Exempt set for a whole tab list — feed to the sleep pass so
    /// keep-awake/split/essential tabs survive it (they still consume
    /// awake-background budget; see module docs).
    pub fn sleep_exempt_ids(
        &self,
        tabs: &[TabState],
        active: Option<TabId>,
        audible: &BTreeSet<TabId>,
    ) -> BTreeSet<TabId> {
        tabs.iter()
            .map(|t| t.id)
            .filter(|id| self.is_sleep_exempt(*id, active, audible.contains(id)))
            .collect()
    }

    /// LRU discard order for background tabs: coldest first, so the UI
    /// sleeps/discards from the front until back inside budget. Tabs in
    /// other spaces go before the active space's, which go before the
    /// active tab's group mates; within a tier, least-recently-accessed
    /// first. Exempt and non-background tabs never appear.
    pub fn discard_order(
        &self,
        tabs: &[TabState],
        active: Option<TabId>,
        audible: &BTreeSet<TabId>,
    ) -> Vec<TabId> {
        let active_space = active
            .and_then(|id| self.placement(id))
            .map(|p| p.space_id)
            .unwrap_or(self.active_space);
        let active_group = active
            .and_then(|id| self.placement(id))
            .and_then(|p| p.group_id);
        let mut candidates: Vec<(u8, i64, TabId)> = tabs
            .iter()
            .filter(|t| t.status == TabStatus::Background)
            .filter(|t| !self.is_sleep_exempt(t.id, active, audible.contains(&t.id)))
            .map(|t| {
                let p = self.placement(t.id);
                let tier = match p {
                    Some(p) if p.space_id != active_space => 0,
                    Some(p) if active_group.is_some() && p.group_id == active_group => 2,
                    _ => 1,
                };
                // Placement recency wins; fall back to the tab's own
                // background timer for unregistered tabs.
                let last = p
                    .map(|p| p.last_accessed_at)
                    .filter(|v| *v != 0)
                    .unwrap_or(t.last_active_at);
                (tier, last, t.id)
            })
            .collect();
        candidates.sort();
        candidates.into_iter().map(|(_, _, id)| id).collect()
    }

    // -- sidebar projection ----------------------------------------------
    fn tab_row(&self, tab: TabId, active: Option<TabId>, indent: u8) -> SidebarTabRow {
        let p = self
            .placement(tab)
            .expect("rows built from registered tabs");
        SidebarTabRow {
            tab_id: tab,
            space_id: p.space_id,
            group_id: p.group_id,
            group_color: p.group_id.and_then(|g| self.group(g)).map(|g| g.color),
            pin: p.pin,
            keep_awake: p.keep_awake,
            is_active: active == Some(tab),
            split_role: self.split_for(tab).and_then(|s| s.role_of(tab)),
            indent,
        }
    }

    /// Flattened sidebar for `space`: essentials (global) first, then
    /// this space's pinned tabs, then ordinary tabs with groups anchored
    /// at their first member and rendered contiguously. A collapsed group
    /// shows only its header — plus the active tab (and its split
    /// partner) if they live inside, so the user never loses their place.
    pub fn sidebar_rows(
        &self,
        space: SpaceId,
        active: Option<TabId>,
    ) -> WorkspaceResult<Vec<SidebarRow>> {
        if self.space(space).is_none() {
            return Err(WorkspaceError::UnknownSpace(space));
        }
        let mut rows = Vec::new();
        let essentials = self.essentials();
        if !essentials.is_empty() {
            rows.push(SidebarRow::Section {
                kind: SidebarSection::Essentials,
                count: essentials.len(),
            });
            rows.extend(
                essentials
                    .iter()
                    .map(|t| SidebarRow::Tab(self.tab_row(*t, active, 0))),
            );
        }
        let pinned: Vec<TabId> = self
            .tab_order
            .iter()
            .copied()
            .filter(|t| {
                self.placement(*t).map(|p| (p.space_id, p.pin)) == Some((space, PinKind::Pinned))
            })
            .collect();
        if !pinned.is_empty() {
            rows.push(SidebarRow::Section {
                kind: SidebarSection::Pinned,
                count: pinned.len(),
            });
            rows.extend(
                pinned
                    .iter()
                    .map(|t| SidebarRow::Tab(self.tab_row(*t, active, 0))),
            );
        }
        let ordinary: Vec<TabId> = self
            .tab_order
            .iter()
            .copied()
            .filter(|t| {
                let p = self.placement(*t);
                p.map(|p| p.space_id) == Some(space) && p.map(|p| p.pin) == Some(PinKind::None)
            })
            .collect();
        if !ordinary.is_empty() && (!essentials.is_empty() || !pinned.is_empty()) {
            rows.push(SidebarRow::Section {
                kind: SidebarSection::Tabs,
                count: ordinary.len(),
            });
        }
        let mut emitted_groups: BTreeSet<GroupId> = BTreeSet::new();
        for tab in &ordinary {
            let group_id = self.placement(*tab).and_then(|p| p.group_id);
            match group_id.and_then(|gid| self.group(gid).map(|g| (gid, g))) {
                Some((gid, group)) => {
                    if !emitted_groups.insert(gid) {
                        continue; // already rendered with the group block
                    }
                    let members = self.tabs_in_group(gid);
                    rows.push(SidebarRow::GroupHeader {
                        group_id: gid,
                        name: group.name.clone(),
                        color: group.color,
                        collapsed: group.collapsed,
                        tab_count: members.len(),
                        has_active: active.map(|a| members.contains(&a)).unwrap_or(false),
                    });
                    for member in members {
                        let visible = !group.collapsed
                            || active == Some(member)
                            || active
                                .map(|a| self.split_partner(member) == Some(a))
                                .unwrap_or(false);
                        if visible {
                            rows.push(SidebarRow::Tab(self.tab_row(member, active, 1)));
                        }
                    }
                }
                None => rows.push(SidebarRow::Tab(self.tab_row(*tab, active, 0))),
            }
        }
        Ok(rows)
    }

    /// Tab ids in visible sidebar order (keyboard navigation, Ctrl+Tab
    /// within a space). Collapsed-group tabs are excluded except the
    /// active one, matching what the user sees.
    pub fn visible_tab_ids(&self, space: SpaceId, active: Option<TabId>) -> Vec<TabId> {
        match self.sidebar_rows(space, active) {
            Ok(rows) => rows
                .into_iter()
                .filter_map(|r| match r {
                    SidebarRow::Tab(row) => Some(row.tab_id),
                    _ => None,
                })
                .collect(),
            Err(_) => Vec::new(),
        }
    }

    // -- snapshot ---------------------------------------------------------
    /// Serialisable structure keyed by tab *position* in
    /// `ordered_tab_ids` (the `TabManager` order), because tab ids are
    /// re-minted on restore. Unregistered tabs are omitted — on load
    /// they land in the active space, ungrouped.
    pub fn to_snapshot(
        &self,
        ordered_tab_ids: &[TabId],
        active_tab: Option<TabId>,
    ) -> WorkspaceSnapshot {
        let index_of: BTreeMap<TabId, usize> = ordered_tab_ids
            .iter()
            .enumerate()
            .map(|(i, id)| (*id, i))
            .collect();
        let tabs = self
            .tab_order
            .iter()
            .filter_map(|tab| {
                let p = self.placement(*tab)?;
                Some(WorkspaceTabSnapshot {
                    tab_index: *index_of.get(tab)?,
                    space_id: p.space_id,
                    group_id: p.group_id,
                    pin: p.pin,
                    keep_awake: p.keep_awake,
                    last_accessed_at: p.last_accessed_at,
                })
            })
            .collect();
        let splits = self
            .splits
            .iter()
            .filter_map(|s| {
                Some(SplitSnapshot {
                    primary_index: *index_of.get(&s.primary)?,
                    secondary_index: *index_of.get(&s.secondary)?,
                    layout: s.layout,
                    ratio_permille: s.ratio_permille,
                    focused: s.focused,
                })
            })
            .collect();
        WorkspaceSnapshot {
            version: WORKSPACE_SNAPSHOT_VERSION,
            spaces: self.spaces.clone(),
            groups: self.groups.clone(),
            tabs,
            splits,
            active_space: Some(self.active_space),
            active_tab_index: active_tab.and_then(|t| index_of.get(&t).copied()),
        }
    }

    /// Rebuild from a snapshot, mapping saved tab positions onto the
    /// freshly restored `tab_ids` (same order as the saved session).
    /// Dangling/duplicate/cross-space references are sanitised away
    /// rather than failing the whole restore; only an unknown snapshot
    /// version is an error. Tabs missing from the snapshot are *not*
    /// auto-registered — the caller registers them into the active
    /// space so restore order stays explicit.
    pub fn from_snapshot(
        snapshot: &WorkspaceSnapshot,
        tab_ids: &[TabId],
    ) -> WorkspaceResult<Workspace> {
        // Prune against the restored session first so out-of-range
        // entries cannot consume essential/keep-awake cap slots, then
        // sanitise every structural invariant in one place
        // (`WorkspaceSnapshot::sanitize`, which also rejects future
        // versions).
        let mut snapshot = snapshot.clone();
        snapshot.prune_to_tab_count(tab_ids.len());
        let snapshot = snapshot.sanitized()?;

        let mut ws = Workspace::new();
        ws.spaces = snapshot.spaces;
        ws.active_space = snapshot.active_space.expect("sanitize guarantees one");
        ws.next_space_id = ws
            .spaces
            .iter()
            .map(|s| s.id)
            .max()
            .unwrap_or(0)
            .saturating_add(1)
            .max(2);
        ws.groups = snapshot.groups;
        ws.next_group_id = ws
            .groups
            .iter()
            .map(|g| g.id)
            .max()
            .unwrap_or(0)
            .saturating_add(1)
            .max(1);
        // Placements in saved sidebar order (snapshot tab order). The
        // duplicate check only fires if `tab_ids` itself repeats an id.
        for entry in &snapshot.tabs {
            let Some(tab) = tab_ids.get(entry.tab_index).copied() else {
                continue;
            };
            if ws.placements.contains_key(&tab) {
                continue;
            }
            ws.placements.insert(
                tab,
                TabPlacement {
                    tab_id: tab,
                    space_id: entry.space_id,
                    group_id: entry.group_id,
                    pin: entry.pin,
                    keep_awake: entry.keep_awake,
                    last_accessed_at: entry.last_accessed_at,
                },
            );
            ws.tab_order.push(tab);
        }
        // Splits were sanitised by index; re-check by runtime id in
        // case `tab_ids` repeats an id or a placement was skipped.
        for s in &snapshot.splits {
            let (Some(primary), Some(secondary)) = (
                tab_ids.get(s.primary_index).copied(),
                tab_ids.get(s.secondary_index).copied(),
            ) else {
                continue;
            };
            if primary == secondary
                || ws.split_for(primary).is_some()
                || ws.split_for(secondary).is_some()
                || ws.placement(primary).is_none()
                || ws.placement(secondary).is_none()
            {
                continue;
            }
            ws.splits.push(SplitPair {
                primary,
                secondary,
                layout: s.layout,
                ratio_permille: s.ratio_permille,
                focused: s.focused,
            });
        }
        Ok(ws)
    }

    /// Build restore candidates from live tab states (index = position
    /// in `tabs`), for [`restore_plan`].
    pub fn restore_candidates(&self, tabs: &[TabState]) -> Vec<RestoreCandidate> {
        let index_of: BTreeMap<TabId, usize> =
            tabs.iter().enumerate().map(|(i, t)| (t.id, i)).collect();
        tabs.iter()
            .enumerate()
            .map(|(i, t)| {
                let p = self.placement(t.id);
                RestoreCandidate {
                    index: i,
                    url: t.url.clone(),
                    space_id: p.map(|p| p.space_id),
                    group_id: p.and_then(|p| p.group_id),
                    pin: p.map(|p| p.pin).unwrap_or(if t.pinned {
                        PinKind::Pinned
                    } else {
                        PinKind::None
                    }),
                    keep_awake: p.map(|p| p.keep_awake).unwrap_or(false),
                    split_partner_index: self
                        .split_partner(t.id)
                        .and_then(|id| index_of.get(&id).copied()),
                    last_accessed_at: p
                        .map(|p| p.last_accessed_at)
                        .filter(|v| *v != 0)
                        .unwrap_or(t.last_active_at),
                }
            })
            .collect()
    }
}

// ------------------------------------------------------------- snapshot IO

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceTabSnapshot {
    pub tab_index: usize,
    pub space_id: SpaceId,
    #[serde(default)]
    pub group_id: Option<GroupId>,
    #[serde(default)]
    pub pin: PinKind,
    #[serde(default)]
    pub keep_awake: bool,
    #[serde(default)]
    pub last_accessed_at: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SplitSnapshot {
    pub primary_index: usize,
    pub secondary_index: usize,
    pub layout: SplitLayout,
    #[serde(default = "default_ratio")]
    pub ratio_permille: u16,
    #[serde(default = "default_focused")]
    pub focused: SplitPane,
}

fn default_ratio() -> u16 {
    SPLIT_RATIO_DEFAULT_PERMILLE
}
fn default_focused() -> SplitPane {
    SplitPane::Primary
}

/// Persisted workspace structure. Stored as JSON under the single
/// `workspace_snapshot` key of the SQLite `settings` table (see
/// `storage::Storage::save_workspace_snapshot`); positions refer to
/// the session tab order, never to runtime tab ids.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceSnapshot {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub spaces: Vec<Space>,
    #[serde(default)]
    pub groups: Vec<TabGroup>,
    #[serde(default)]
    pub tabs: Vec<WorkspaceTabSnapshot>,
    #[serde(default)]
    pub splits: Vec<SplitSnapshot>,
    #[serde(default)]
    pub active_space: Option<SpaceId>,
    #[serde(default)]
    pub active_tab_index: Option<usize>,
}

fn default_version() -> u32 {
    WORKSPACE_SNAPSHOT_VERSION
}

impl WorkspaceSnapshot {
    /// Normalise a snapshot in place, applying every invariant the
    /// mutators enforce: at least one space, deduped/capped
    /// spaces/groups, cleaned names, dangling space/group references
    /// repaired or dropped, pinned tabs ungrouped, essential/keep-awake
    /// caps re-applied (excess essentials demote to pinned, excess
    /// keep-awake clears), and only well-formed splits kept (distinct
    /// restored tabs, one split per tab, same space unless an essential
    /// is involved, ratio clamped). Duplicate tab entries keep the
    /// first. Idempotent.
    ///
    /// The only hard error is a snapshot from a newer build
    /// (`version > WORKSPACE_SNAPSHOT_VERSION`): guessing at its
    /// semantics could silently mangle the user's spaces, so callers
    /// fall back instead. Version 0 (pre-versioning) and a missing
    /// `version` field both upgrade to the current version.
    ///
    /// Tab indices are *not* bounds-checked here — the snapshot alone
    /// does not know the session length. Use
    /// [`Self::prune_to_tab_count`] when it is known;
    /// [`Workspace::from_snapshot`] also drops out-of-range entries.
    pub fn sanitize(&mut self) -> WorkspaceResult<()> {
        if self.version > WORKSPACE_SNAPSHOT_VERSION {
            return Err(WorkspaceError::UnsupportedSnapshotVersion(self.version));
        }
        self.version = WORKSPACE_SNAPSHOT_VERSION;

        // Spaces: dedupe (first wins), cap, clean, guarantee one.
        let mut seen_spaces = BTreeSet::new();
        let mut spaces: Vec<Space> = Vec::new();
        for mut space in std::mem::take(&mut self.spaces) {
            if spaces.len() >= MAX_SPACES || !seen_spaces.insert(space.id) {
                continue;
            }
            space.name = clean_name(&space.name, "Space mới");
            space.icon = space.icon.trim().chars().take(4).collect();
            spaces.push(space);
        }
        if spaces.is_empty() {
            spaces.push(Space {
                id: 1,
                name: "Mặc định".into(),
                color: GroupColor::Blue,
                icon: String::new(),
            });
        }
        self.spaces = spaces;
        if self
            .active_space
            .is_none_or(|id| !self.spaces.iter().any(|s| s.id == id))
        {
            self.active_space = Some(self.spaces[0].id);
        }
        let active_space = self.active_space.expect("just repaired above");

        // Groups: only those whose space survived, deduped, capped
        // per space.
        let mut seen_groups = BTreeSet::new();
        let mut groups: Vec<TabGroup> = Vec::new();
        for mut group in std::mem::take(&mut self.groups) {
            let per_space = groups
                .iter()
                .filter(|g| g.space_id == group.space_id)
                .count();
            if !self.spaces.iter().any(|s| s.id == group.space_id)
                || !seen_groups.insert(group.id)
                || per_space >= MAX_GROUPS_PER_SPACE
            {
                continue;
            }
            group.name = clean_name(&group.name, "Nhóm mới");
            groups.push(group);
        }
        self.groups = groups;

        // Tabs in saved sidebar order, caps re-applied in that order.
        let mut seen_tabs = BTreeSet::new();
        let mut essentials = 0usize;
        let mut keep_awake = 0usize;
        let mut tabs: Vec<WorkspaceTabSnapshot> = Vec::new();
        for mut entry in std::mem::take(&mut self.tabs) {
            if !seen_tabs.insert(entry.tab_index) {
                continue;
            }
            if !self.spaces.iter().any(|s| s.id == entry.space_id) {
                entry.space_id = active_space;
            }
            if entry.pin == PinKind::Essential {
                if essentials >= MAX_ESSENTIALS {
                    entry.pin = PinKind::Pinned;
                } else {
                    essentials += 1;
                }
            }
            entry.group_id = entry.group_id.filter(|gid| {
                !entry.pin.is_pinned()
                    && self
                        .groups
                        .iter()
                        .any(|g| g.id == *gid && g.space_id == entry.space_id)
            });
            if entry.keep_awake {
                if keep_awake >= MAX_KEEP_AWAKE {
                    entry.keep_awake = false;
                } else {
                    keep_awake += 1;
                }
            }
            entry.last_accessed_at = entry.last_accessed_at.max(0);
            tabs.push(entry);
        }
        self.tabs = tabs;

        // Splits: both ends present, distinct, not already split, same
        // space or essential-involved (same rule as create_split).
        let placement_of: BTreeMap<usize, (SpaceId, PinKind)> = self
            .tabs
            .iter()
            .map(|t| (t.tab_index, (t.space_id, t.pin)))
            .collect();
        let mut split_tabs = BTreeSet::new();
        let mut splits: Vec<SplitSnapshot> = Vec::new();
        for mut split in std::mem::take(&mut self.splits) {
            let (Some(&(a_space, a_pin)), Some(&(b_space, b_pin))) = (
                placement_of.get(&split.primary_index),
                placement_of.get(&split.secondary_index),
            ) else {
                continue;
            };
            if split.primary_index == split.secondary_index
                || split_tabs.contains(&split.primary_index)
                || split_tabs.contains(&split.secondary_index)
                || (a_space != b_space
                    && a_pin != PinKind::Essential
                    && b_pin != PinKind::Essential)
            {
                continue;
            }
            split.ratio_permille = split
                .ratio_permille
                .clamp(SPLIT_RATIO_MIN_PERMILLE, SPLIT_RATIO_MAX_PERMILLE);
            split_tabs.insert(split.primary_index);
            split_tabs.insert(split.secondary_index);
            splits.push(split);
        }
        self.splits = splits;
        Ok(())
    }

    /// Consuming [`Self::sanitize`].
    pub fn sanitized(mut self) -> WorkspaceResult<Self> {
        self.sanitize()?;
        Ok(self)
    }

    /// Drop tab/split/active references past `tab_count` (the saved
    /// session length). A snapshot written against a longer session
    /// must not resurrect placements onto unrelated tabs; spaces and
    /// groups are kept regardless, they are the user's organisation
    /// even when every tab is gone.
    pub fn prune_to_tab_count(&mut self, tab_count: usize) {
        self.tabs.retain(|t| t.tab_index < tab_count);
        self.splits
            .retain(|s| s.primary_index < tab_count && s.secondary_index < tab_count);
        self.active_tab_index = self.active_tab_index.filter(|i| *i < tab_count);
    }

    /// Synthesise a workspace for a pre-workspace (flat) session: one
    /// default space holding every tab in session order, pinned taken
    /// from [`crate::tab::SessionTab::pinned`]. This is the backward
    /// compatibility path for profiles saved before workspace
    /// persistence existed — no tab, pin or active position is lost.
    pub fn from_legacy_session(session: &SessionSnapshot) -> Self {
        Self {
            version: WORKSPACE_SNAPSHOT_VERSION,
            spaces: vec![Space {
                id: 1,
                name: "Mặc định".into(),
                color: GroupColor::Blue,
                icon: String::new(),
            }],
            groups: Vec::new(),
            tabs: session
                .tabs
                .iter()
                .enumerate()
                .map(|(i, tab)| WorkspaceTabSnapshot {
                    tab_index: i,
                    space_id: 1,
                    group_id: None,
                    pin: if tab.pinned {
                        PinKind::Pinned
                    } else {
                        PinKind::None
                    },
                    keep_awake: false,
                    last_accessed_at: session.saved_at.max(0),
                })
                .collect(),
            splits: Vec::new(),
            active_space: Some(1),
            active_tab_index: (!session.tabs.is_empty())
                .then(|| session.active_index.min(session.tabs.len() - 1)),
        }
    }
}

// --------------------------------------------------------- lazy restore

/// One tab considered for lazy restore. `index` is its position in the
/// saved session; the plan speaks in those indices so it works both
/// before workspace persistence exists (flat session) and after.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RestoreCandidate {
    pub index: usize,
    pub url: String,
    pub space_id: Option<SpaceId>,
    pub group_id: Option<GroupId>,
    pub pin: PinKind,
    pub keep_awake: bool,
    pub split_partner_index: Option<usize>,
    pub last_accessed_at: i64,
}

/// Wake-up plan for a restored session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RestorePlan {
    /// Every restorable tab index, in the order it should be woken when
    /// the user (or idle prefetch) gets to it.
    pub wake_order: Vec<usize>,
    /// Tabs to actually spawn renderers for at launch: the active tab,
    /// plus its split partner if any. At most 2 — the CEF renderer
    /// ceiling — and usually 1.
    pub initially_awake: Vec<usize>,
    /// Next tabs idle-prefetch may wake, capped by the caller's
    /// awake-background budget. Everything after this stays asleep
    /// until selected; relaunch never spawns a renderer per tab.
    pub prefetch_order: Vec<usize>,
}

/// Order a restored session for lazy wake-up:
///
/// Tier order: active tab, its split partner, essentials (sidebar
/// order), keep-awake tabs, pinned tabs of the active space (sidebar
/// order), the active tab's group mates, other tabs of the active
/// space, pinned tabs of other spaces, then everything else.
/// Within recency tiers, most-recently-accessed first; position breaks
/// ties so the plan is deterministic. Non-restorable URLs
/// (`javascript:`/`data:`…) are dropped via
/// [`SessionSnapshot::is_restorable_url`].
pub fn restore_plan(
    candidates: &[RestoreCandidate],
    active_index: Option<usize>,
    max_prefetch: usize,
) -> RestorePlan {
    let mut seen = BTreeSet::new();
    let kept: Vec<&RestoreCandidate> = candidates
        .iter()
        .filter(|c| SessionSnapshot::is_restorable_url(&c.url))
        .filter(|c| seen.insert(c.index))
        .collect();
    let active = active_index.and_then(|i| kept.iter().find(|c| c.index == i).copied());
    let active_space = active.and_then(|c| c.space_id);
    let active_group = active.and_then(|c| c.group_id);
    let split_partner = active.and_then(|c| c.split_partner_index);

    let tier = |c: &RestoreCandidate| -> u8 {
        if Some(c.index) == active_index && active.is_some() {
            0
        } else if split_partner == Some(c.index)
            || (active_index.is_some() && c.split_partner_index == active_index)
        {
            1
        } else if c.pin == PinKind::Essential {
            2
        } else if c.keep_awake {
            3
        } else if c.pin == PinKind::Pinned && c.space_id == active_space && active_space.is_some() {
            4
        } else if active_group.is_some() && c.group_id == active_group {
            5
        } else if active_space.is_some() && c.space_id == active_space {
            6
        } else if c.pin == PinKind::Pinned {
            7
        } else {
            8
        }
    };

    let mut ordered = kept;
    ordered.sort_by(|a, b| {
        let (ta, tb) = (tier(a), tier(b));
        // Essentials/pinned keep sidebar (position) order; recency tiers
        // wake most-recent first.
        let recency = if ta >= 3 && ta == tb {
            b.last_accessed_at.cmp(&a.last_accessed_at)
        } else {
            std::cmp::Ordering::Equal
        };
        ta.cmp(&tb).then(recency).then(a.index.cmp(&b.index))
    });
    let wake_order: Vec<usize> = ordered.iter().map(|c| c.index).collect();

    let initially_awake: Vec<usize> = match active {
        Some(a) => {
            let mut v = vec![a.index];
            if let Some(partner) = wake_order.iter().copied().find(|i| {
                Some(*i) == split_partner
                    || ordered
                        .iter()
                        .any(|c| c.index == *i && c.split_partner_index == Some(a.index))
            }) {
                if partner != a.index {
                    v.push(partner);
                }
            }
            v
        }
        None => wake_order.first().copied().into_iter().collect(),
    };
    let prefetch_order: Vec<usize> = wake_order
        .iter()
        .copied()
        .filter(|i| !initially_awake.contains(i))
        .take(max_prefetch)
        .collect();
    RestorePlan {
        wake_order,
        initially_awake,
        prefetch_order,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ws_with_tabs(n: u64) -> (Workspace, Vec<TabId>) {
        let mut ws = Workspace::new();
        let ids: Vec<TabId> = (1..=n).collect();
        for id in &ids {
            ws.register_tab(*id, None, *id as i64).unwrap();
        }
        (ws, ids)
    }

    fn row_tab_ids(rows: &[SidebarRow]) -> Vec<TabId> {
        rows.iter()
            .filter_map(|r| match r {
                SidebarRow::Tab(t) => Some(t.tab_id),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn group_color_parse_label_hex_cycle() {
        assert_eq!(GroupColor::parse("blue"), Some(GroupColor::Blue));
        assert_eq!(GroupColor::parse(" Xanh dương "), Some(GroupColor::Blue));
        assert_eq!(GroupColor::parse("#d93025"), Some(GroupColor::Red));
        assert_eq!(GroupColor::parse("chartreuse"), None);
        assert_eq!(GroupColor::Orange.next(), GroupColor::Grey);
        assert_eq!(GroupColor::all().len(), 9);
    }

    #[test]
    fn space_lifecycle_cycle_and_delete_rehomes_tabs() {
        let mut ws = Workspace::new();
        let (a, b, c) = (1, 2, 3);
        ws.register_tab(a, None, 0).unwrap();
        let work = ws.create_space("  Công   việc ", None).unwrap();
        assert_eq!(ws.space(work).unwrap().name, "Công việc");
        ws.register_tab(b, Some(work), 0).unwrap();
        ws.register_tab(c, Some(work), 0).unwrap();
        let g = ws
            .create_group_with_tabs(work, "Docs", None, &[b, c])
            .unwrap();
        ws.set_active_space(work).unwrap();
        assert_eq!(ws.cycle_space(1), 1, "cycles back to default space");
        assert_eq!(ws.cycle_space(-1), work);

        let out = ws.delete_space(work).unwrap();
        assert_eq!(out.moved_tabs, vec![b, c]);
        assert_eq!(out.removed_groups, vec![g]);
        assert_eq!(out.active_space, 1, "active falls back, tabs never close");
        assert_eq!(ws.placement(b).unwrap().space_id, 1);
        assert_eq!(ws.placement(b).unwrap().group_id, None);
        assert_eq!(ws.delete_space(1), Err(WorkspaceError::LastSpace));
        assert_eq!(
            ws.set_active_space(99),
            Err(WorkspaceError::UnknownSpace(99))
        );
    }

    #[test]
    fn register_duplicate_and_unregister_dissolves_split() {
        let (mut ws, ids) = ws_with_tabs(3);
        assert_eq!(
            ws.register_tab(ids[0], None, 0),
            Err(WorkspaceError::DuplicateTab(ids[0]))
        );
        ws.create_split(ids[0], ids[1], SplitLayout::SideBySide)
            .unwrap();
        let out = ws.unregister_tab(ids[0]).unwrap();
        assert_eq!(out.split_dissolved_partner, Some(ids[1]));
        assert!(ws.split_for(ids[1]).is_none());
        assert!(ws.unregister_tab(999).is_none());
        assert_eq!(ws.tab_order(), &[ids[1], ids[2]]);
    }

    #[test]
    fn group_rules_same_space_unpinned_atomic() {
        let (mut ws, ids) = ws_with_tabs(4);
        let other = ws.create_space("Khác", Some(GroupColor::Red)).unwrap();
        ws.move_tab_to_space(ids[3], other).unwrap();
        // Cross-space member rejects the whole creation, nothing mutates.
        assert_eq!(
            ws.create_group_with_tabs(1, "X", None, &[ids[0], ids[3]]),
            Err(WorkspaceError::CrossSpaceGroup)
        );
        assert!(ws.groups().is_empty());
        ws.set_pin(ids[1], PinKind::Pinned).unwrap();
        assert_eq!(
            ws.create_group_with_tabs(1, "X", None, &[ids[1]]),
            Err(WorkspaceError::PinnedCannotGroup(ids[1]))
        );
        let g = ws
            .create_group_with_tabs(1, "Học", None, &[ids[0], ids[2]])
            .unwrap();
        assert_eq!(
            ws.group(g).unwrap().color,
            GroupColor::Grey,
            "least-used colour first"
        );
        // Pinning a grouped tab clears membership.
        ws.set_pin(ids[0], PinKind::Essential).unwrap();
        assert_eq!(ws.placement(ids[0]).unwrap().group_id, None);
        assert_eq!(ws.tabs_in_group(g), vec![ids[2]]);
        // Delete group keeps tabs open.
        assert_eq!(ws.delete_group(g).unwrap(), vec![ids[2]]);
        assert!(ws.is_registered(ids[2]));
    }

    #[test]
    fn essentials_global_pinned_local_in_projection() {
        let (mut ws, ids) = ws_with_tabs(5);
        let work = ws.create_space("Work", None).unwrap();
        ws.move_tab_to_space(ids[4], work).unwrap();
        ws.set_pin(ids[0], PinKind::Essential).unwrap(); // home = space 1
        ws.set_pin(ids[1], PinKind::Pinned).unwrap();
        // Viewed from Work: essential shows, space-1 pinned does not.
        let rows = ws.sidebar_rows(work, Some(ids[4])).unwrap();
        assert_eq!(row_tab_ids(&rows), vec![ids[0], ids[4]]);
        assert!(matches!(
            rows[0],
            SidebarRow::Section {
                kind: SidebarSection::Essentials,
                count: 1
            }
        ));
        // Viewed from home: essential, pinned, then ordinary.
        let rows = ws.sidebar_rows(1, Some(ids[2])).unwrap();
        assert_eq!(row_tab_ids(&rows), vec![ids[0], ids[1], ids[2], ids[3]]);
        assert_eq!(
            ws.visible_tab_ids(1, Some(ids[2])),
            vec![ids[0], ids[1], ids[2], ids[3]]
        );
    }

    #[test]
    fn collapsed_group_hides_tabs_except_active_and_split_partner() {
        let (mut ws, ids) = ws_with_tabs(5);
        let g = ws
            .create_group_with_tabs(
                1,
                "Nhóm",
                Some(GroupColor::Purple),
                &[ids[1], ids[2], ids[3]],
            )
            .unwrap();
        ws.create_split(ids[2], ids[3], SplitLayout::Stacked)
            .unwrap();
        ws.set_group_collapsed(g, true).unwrap();
        // Active outside the group: only header + ordinary tabs.
        let rows = ws.sidebar_rows(1, Some(ids[0])).unwrap();
        assert_eq!(row_tab_ids(&rows), vec![ids[0], ids[4]]);
        let header = rows
            .iter()
            .find_map(|r| match r {
                SidebarRow::GroupHeader {
                    has_active,
                    tab_count,
                    ..
                } => Some((*has_active, *tab_count)),
                _ => None,
            })
            .unwrap();
        assert_eq!(header, (false, 3));
        // Active inside: active + split partner stay visible.
        let rows = ws.sidebar_rows(1, Some(ids[2])).unwrap();
        assert_eq!(row_tab_ids(&rows), vec![ids[0], ids[2], ids[3], ids[4]]);
        // Expanded: group renders contiguously at its first member.
        ws.toggle_group_collapsed(g).unwrap();
        let rows = ws.sidebar_rows(1, Some(ids[0])).unwrap();
        assert_eq!(row_tab_ids(&rows), ids);
    }

    #[test]
    fn split_pair_rules_ratio_swap_focus() {
        let (mut ws, ids) = ws_with_tabs(4);
        let other = ws.create_space("Khác", None).unwrap();
        ws.move_tab_to_space(ids[3], other).unwrap();
        assert_eq!(
            ws.create_split(ids[0], ids[0], SplitLayout::SideBySide),
            Err(WorkspaceError::SplitSelf)
        );
        assert_eq!(
            ws.create_split(ids[0], ids[3], SplitLayout::SideBySide),
            Err(WorkspaceError::CrossSpaceSplit)
        );
        let pair = ws
            .create_split(ids[0], ids[1], SplitLayout::SideBySide)
            .unwrap();
        assert_eq!(pair.focused_tab(), ids[0]);
        assert_eq!(
            ws.create_split(ids[1], ids[2], SplitLayout::Stacked),
            Err(WorkspaceError::AlreadySplit(ids[1]))
        );
        assert_eq!(ws.set_split_ratio(ids[0], 950).unwrap(), 800);
        assert_eq!(ws.set_split_ratio(ids[0], 10).unwrap(), 200);
        ws.set_split_ratio(ids[0], 650).unwrap();
        assert_eq!(ws.toggle_split_focus(ids[0]).unwrap(), ids[1]);
        let swapped = ws.swap_split(ids[0]).unwrap();
        assert_eq!((swapped.primary, swapped.secondary), (ids[1], ids[0]));
        assert_eq!(swapped.focused_tab(), ids[1], "focus follows the tab");
        assert_eq!(swapped.ratio_permille, 350);
        // Essential may split across spaces.
        ws.set_pin(ids[3], PinKind::Essential).unwrap();
        ws.close_split(ids[0]).unwrap();
        assert!(ws
            .create_split(ids[3], ids[2], SplitLayout::Stacked)
            .is_ok());
    }

    #[test]
    fn move_tab_to_space_dissolves_split_and_clears_group() {
        let (mut ws, ids) = ws_with_tabs(3);
        let other = ws.create_space("Khác", None).unwrap();
        let g = ws.create_group_with_tabs(1, "G", None, &[ids[2]]).unwrap();
        ws.create_split(ids[0], ids[1], SplitLayout::SideBySide)
            .unwrap();
        let out = ws.move_tab_to_space(ids[0], other).unwrap();
        assert_eq!(out.split_dissolved_partner, Some(ids[1]));
        assert!(ws.split_for(ids[1]).is_none());
        let out = ws.move_tab_to_space(ids[2], other).unwrap();
        assert!(out.group_cleared);
        assert!(ws.tabs_in_group(g).is_empty());
        // Same-space move is a no-op.
        let out = ws.move_tab_to_space(ids[2], other).unwrap();
        assert_eq!(out.split_dissolved_partner, None);
    }

    #[test]
    fn keep_awake_reasons_and_caps() {
        let (mut ws, ids) = ws_with_tabs(12);
        ws.create_split(ids[0], ids[1], SplitLayout::SideBySide)
            .unwrap();
        // Partner exempt only while split is visible (partner active).
        assert!(ws
            .keep_awake_reasons(ids[1], Some(ids[0]), false)
            .contains(&KeepAwakeReason::SplitVisible));
        assert!(ws
            .keep_awake_reasons(ids[1], Some(ids[2]), false)
            .is_empty());
        ws.set_pin(ids[2], PinKind::Essential).unwrap();
        ws.set_pin(ids[3], PinKind::Pinned).unwrap();
        assert!(ws.is_sleep_exempt(ids[2], Some(ids[0]), false));
        assert!(ws.is_sleep_exempt(ids[3], Some(ids[0]), false));
        assert!(ws.is_sleep_exempt(ids[4], Some(ids[0]), true), "audible");
        for id in &ids[4..8] {
            ws.set_keep_awake(*id, true).unwrap();
        }
        assert_eq!(
            ws.set_keep_awake(ids[8], true),
            Err(WorkspaceError::KeepAwakeLimit)
        );
        ws.set_keep_awake(ids[4], false).unwrap();
        assert!(ws.set_keep_awake(ids[8], true).is_ok());
        // Essential cap.
        let (mut ws2, ids2) = ws_with_tabs(10);
        for id in &ids2[..MAX_ESSENTIALS] {
            ws2.set_pin(*id, PinKind::Essential).unwrap();
        }
        assert_eq!(
            ws2.set_pin(ids2[8], PinKind::Essential),
            Err(WorkspaceError::EssentialLimit)
        );
        assert!(
            ws2.set_pin(ids2[0], PinKind::Essential).is_ok(),
            "re-pin existing essential"
        );
    }

    fn tab_state(id: TabId, status: TabStatus, last: i64) -> TabState {
        TabState {
            id,
            url: format!("https://{id}.example/"),
            title: format!("T{id}"),
            pinned: false,
            audible: false,
            status,
            last_active_at: last,
        }
    }

    #[test]
    fn discard_order_other_space_first_exempt_never() {
        let (mut ws, ids) = ws_with_tabs(6);
        let other = ws.create_space("Khác", None).unwrap();
        ws.move_tab_to_space(ids[4], other).unwrap();
        ws.move_tab_to_space(ids[5], other).unwrap();
        let g = ws
            .create_group_with_tabs(1, "G", None, &[ids[0], ids[2]])
            .unwrap();
        let _ = g;
        ws.set_keep_awake(ids[3], true).unwrap();
        for (i, id) in ids.iter().enumerate() {
            ws.touch_tab(*id, 100 + i as i64);
        }
        let tabs: Vec<TabState> = ids
            .iter()
            .enumerate()
            .map(|(i, id)| {
                tab_state(
                    *id,
                    if i == 0 {
                        TabStatus::Active
                    } else {
                        TabStatus::Background
                    },
                    0,
                )
            })
            .collect();
        // Active ids[0]: other-space (4,5 oldest first), then active-space
        // ungrouped (1), then group mate (2). Keep-awake (3) excluded.
        assert_eq!(
            ws.discard_order(&tabs, Some(ids[0]), &BTreeSet::new()),
            vec![ids[4], ids[5], ids[1], ids[2]]
        );
        let exempt = ws.sleep_exempt_ids(&tabs, Some(ids[0]), &BTreeSet::new());
        assert!(exempt.contains(&ids[0]) && exempt.contains(&ids[3]));
    }

    #[test]
    fn restore_plan_orders_tiers_and_caps_renderers() {
        let cand = |index, pin, space, group, ka, partner, last| RestoreCandidate {
            index,
            url: format!("https://{index}.example/"),
            space_id: space,
            group_id: group,
            pin,
            keep_awake: ka,
            split_partner_index: partner,
            last_accessed_at: last,
        };
        let candidates = vec![
            cand(0, PinKind::None, Some(2), None, false, None, 900), // other space, recent
            cand(1, PinKind::Essential, Some(1), None, false, None, 10), // essential
            cand(2, PinKind::None, Some(1), Some(7), false, Some(3), 500), // active
            cand(3, PinKind::None, Some(1), Some(7), false, Some(2), 400), // split partner
            cand(4, PinKind::Pinned, Some(1), None, false, None, 20), // pinned active space
            cand(5, PinKind::None, Some(1), Some(7), false, None, 300), // group mate
            cand(6, PinKind::None, Some(1), None, true, None, 50),   // keep-awake
            cand(7, PinKind::Pinned, Some(2), None, false, None, 950), // pinned other space
            RestoreCandidate {
                // unsafe URL dropped
                index: 8,
                url: "javascript:alert(1)".into(),
                space_id: Some(1),
                group_id: None,
                pin: PinKind::Essential,
                keep_awake: true,
                split_partner_index: None,
                last_accessed_at: 999,
            },
        ];
        let plan = restore_plan(&candidates, Some(2), 4);
        assert_eq!(plan.wake_order, vec![2, 3, 1, 6, 4, 5, 7, 0]);
        assert_eq!(
            plan.initially_awake,
            vec![2, 3],
            "active + split partner only"
        );
        assert_eq!(
            plan.prefetch_order,
            vec![1, 6, 4, 5],
            "capped by awake-bg budget"
        );
        // No active tab: exactly one renderer at launch.
        let plan = restore_plan(&candidates, None, 2);
        assert_eq!(plan.initially_awake.len(), 1);
        assert_eq!(plan.prefetch_order.len(), 2);
        assert!(restore_plan(&[], None, 4).wake_order.is_empty());
    }

    #[test]
    fn snapshot_roundtrip_remaps_ids_and_sanitises() {
        let (mut ws, ids) = ws_with_tabs(5);
        let work = ws.create_space("Work", Some(GroupColor::Green)).unwrap();
        ws.move_tab_to_space(ids[3], work).unwrap();
        ws.move_tab_to_space(ids[4], work).unwrap();
        let g = ws
            .create_group_with_tabs(1, "Học", Some(GroupColor::Yellow), &[ids[1], ids[2]])
            .unwrap();
        ws.set_group_collapsed(g, true).unwrap();
        ws.set_pin(ids[0], PinKind::Essential).unwrap();
        ws.set_keep_awake(ids[4], true).unwrap();
        ws.create_split(ids[3], ids[4], SplitLayout::Stacked)
            .unwrap();
        ws.set_split_ratio(ids[3], 700).unwrap();
        ws.set_active_space(work).unwrap();

        let snap = ws.to_snapshot(&ids, Some(ids[3]));
        assert_eq!(snap.active_tab_index, Some(3));
        let json = serde_json::to_string(&snap).unwrap();
        let snap: WorkspaceSnapshot = serde_json::from_str(&json).unwrap();

        // Restore onto fresh runtime ids.
        let new_ids: Vec<TabId> = vec![101, 102, 103, 104, 105];
        let restored = Workspace::from_snapshot(&snap, &new_ids).unwrap();
        assert_eq!(restored.active_space_id(), work);
        assert_eq!(restored.essentials(), vec![101]);
        assert_eq!(restored.tabs_in_group(g), vec![102, 103]);
        assert!(restored.group(g).unwrap().collapsed);
        assert!(restored.placement(105).unwrap().keep_awake);
        let split = restored.split_for(104).unwrap();
        assert_eq!(
            (split.primary, split.secondary, split.ratio_permille),
            (104, 105, 700)
        );
        // New spaces/groups don't collide with restored ids.
        let mut restored = restored;
        let s = restored.create_space("Mới", None).unwrap();
        assert!(restored.spaces().iter().filter(|x| x.id == s).count() == 1);
    }

    #[test]
    fn snapshot_sanitises_dangling_refs_and_rejects_future_version() {
        let snap = WorkspaceSnapshot {
            version: WORKSPACE_SNAPSHOT_VERSION,
            spaces: vec![Space {
                id: 5,
                name: "A".into(),
                color: GroupColor::Red,
                icon: String::new(),
            }],
            groups: vec![
                TabGroup {
                    id: 9,
                    space_id: 404,
                    name: "Ghost".into(),
                    color: GroupColor::Blue,
                    collapsed: false,
                },
                TabGroup {
                    id: 10,
                    space_id: 5,
                    name: "Real".into(),
                    color: GroupColor::Blue,
                    collapsed: false,
                },
            ],
            tabs: vec![
                // Pinned + grouped + unknown space: space falls back, group dropped.
                WorkspaceTabSnapshot {
                    tab_index: 0,
                    space_id: 404,
                    group_id: Some(10),
                    pin: PinKind::Pinned,
                    keep_awake: false,
                    last_accessed_at: 1,
                },
                WorkspaceTabSnapshot {
                    tab_index: 0,
                    space_id: 5,
                    group_id: None,
                    pin: PinKind::None,
                    keep_awake: false,
                    last_accessed_at: 2,
                }, // duplicate
                WorkspaceTabSnapshot {
                    tab_index: 99,
                    space_id: 5,
                    group_id: None,
                    pin: PinKind::None,
                    keep_awake: false,
                    last_accessed_at: 3,
                }, // out of range
                WorkspaceTabSnapshot {
                    tab_index: 1,
                    space_id: 5,
                    group_id: Some(10),
                    pin: PinKind::None,
                    keep_awake: false,
                    last_accessed_at: 4,
                },
            ],
            splits: vec![SplitSnapshot {
                primary_index: 0,
                secondary_index: 0,
                layout: SplitLayout::SideBySide,
                ratio_permille: 9999,
                focused: SplitPane::Primary,
            }],
            active_space: Some(404),
            active_tab_index: Some(0),
        };
        let ws = Workspace::from_snapshot(&snap, &[11, 12]).unwrap();
        assert_eq!(ws.active_space_id(), 5);
        assert_eq!(ws.placement(11).unwrap().space_id, 5);
        assert_eq!(ws.placement(11).unwrap().group_id, None);
        assert_eq!(ws.placement(12).unwrap().group_id, Some(10));
        assert!(ws.splits().is_empty(), "self-split dropped");
        assert_eq!(ws.groups().len(), 1, "ghost group dropped");

        let future = WorkspaceSnapshot {
            version: 99,
            ..snap
        };
        assert_eq!(
            Workspace::from_snapshot(&future, &[11]).unwrap_err(),
            WorkspaceError::UnsupportedSnapshotVersion(99)
        );
    }

    #[test]
    fn sidebar_prefs_modes_and_width_clamp() {
        let mut prefs = SidebarPrefs::default();
        assert_eq!(prefs.effective_mode(1400), SidebarMode::Expanded);
        assert_eq!(prefs.effective_mode(900), SidebarMode::Rail);
        assert_eq!(prefs.effective_mode(500), SidebarMode::Hidden);
        assert_eq!(
            prefs.sidebar_width_px(SidebarMode::Rail),
            SIDEBAR_RAIL_WIDTH_PX
        );
        prefs.mode = SidebarModePref::Expanded;
        assert_eq!(
            prefs.effective_mode(700),
            SidebarMode::Expanded,
            "explicit choice respected"
        );
        assert_eq!(
            prefs.effective_mode(500),
            SidebarMode::Hidden,
            "page wins when tiny"
        );
        prefs.width_px = 9999;
        prefs.sanitize();
        assert_eq!(prefs.width_px, SIDEBAR_MAX_WIDTH_PX);
        assert_eq!(SidebarDensity::Compact.row_height_px(), 28);
    }

    #[test]
    fn reorder_within_buckets_via_tab_order() {
        let (mut ws, ids) = ws_with_tabs(4);
        ws.set_pin(ids[0], PinKind::Essential).unwrap();
        ws.set_pin(ids[1], PinKind::Essential).unwrap();
        ws.move_tab_before(ids[1], Some(ids[0])).unwrap();
        assert_eq!(ws.essentials(), vec![ids[1], ids[0]]);
        ws.move_tab_before(ids[2], None).unwrap();
        assert_eq!(
            ws.visible_tab_ids(1, None),
            vec![ids[1], ids[0], ids[3], ids[2]]
        );
        assert_eq!(
            ws.move_tab_before(999, None),
            Err(WorkspaceError::UnknownTab(999))
        );
    }

    #[test]
    fn snapshot_sanitize_caps_dedupes_and_is_idempotent() {
        let tab = |tab_index, pin, keep_awake| WorkspaceTabSnapshot {
            tab_index,
            space_id: 404, // dangling: repaired to the active space
            group_id: Some(10),
            pin,
            keep_awake,
            last_accessed_at: -5,
        };
        let mut tabs: Vec<_> = (0..MAX_ESSENTIALS + 2)
            .map(|i| tab(i, PinKind::Essential, true))
            .collect();
        tabs.push(tab(0, PinKind::None, false)); // duplicate index: first wins
        let mut snap = WorkspaceSnapshot {
            version: 0, // pre-versioning: upgraded, not rejected
            spaces: vec![
                Space {
                    id: 5,
                    name: "  Học   tập ".into(),
                    color: GroupColor::Green,
                    icon: " 📚📚📚📚📚 ".into(),
                },
                Space {
                    id: 5, // duplicate id: dropped
                    name: "Trùng".into(),
                    color: GroupColor::Red,
                    icon: String::new(),
                },
            ],
            groups: vec![TabGroup {
                id: 10,
                space_id: 5,
                name: "Nhóm".into(),
                color: GroupColor::Blue,
                collapsed: false,
            }],
            tabs,
            splits: vec![
                SplitSnapshot {
                    primary_index: 0,
                    secondary_index: 1,
                    layout: SplitLayout::SideBySide,
                    ratio_permille: 9999, // clamped
                    focused: SplitPane::Secondary,
                },
                SplitSnapshot {
                    // Tab 1 already split: dropped.
                    primary_index: 1,
                    secondary_index: 2,
                    layout: SplitLayout::Stacked,
                    ratio_permille: 500,
                    focused: SplitPane::Primary,
                },
            ],
            active_space: Some(404), // dangling: falls back to first space
            active_tab_index: Some(0),
        };
        snap.sanitize().unwrap();
        assert_eq!(snap.version, WORKSPACE_SNAPSHOT_VERSION);
        assert_eq!(snap.spaces.len(), 1);
        assert_eq!(snap.spaces[0].name, "Học tập");
        assert_eq!(snap.spaces[0].icon.chars().count(), 4);
        assert_eq!(snap.active_space, Some(5));
        assert_eq!(snap.tabs.len(), MAX_ESSENTIALS + 2);
        assert!(snap.tabs.iter().all(|t| t.space_id == 5));
        assert!(snap.tabs.iter().all(|t| t.group_id.is_none()), "pinned");
        assert!(snap.tabs.iter().all(|t| t.last_accessed_at == 0));
        assert_eq!(
            snap.tabs
                .iter()
                .filter(|t| t.pin == PinKind::Essential)
                .count(),
            MAX_ESSENTIALS,
            "excess essentials demote to pinned"
        );
        assert_eq!(
            snap.tabs.iter().filter(|t| t.keep_awake).count(),
            MAX_KEEP_AWAKE
        );
        assert_eq!(snap.splits.len(), 1);
        assert_eq!(snap.splits[0].ratio_permille, SPLIT_RATIO_MAX_PERMILLE);

        let once = snap.clone();
        snap.sanitize().unwrap();
        assert_eq!(snap, once, "sanitize is idempotent");

        // Empty snapshot still yields a usable default space.
        let empty = WorkspaceSnapshot {
            version: WORKSPACE_SNAPSHOT_VERSION,
            spaces: vec![],
            groups: vec![],
            tabs: vec![],
            splits: vec![],
            active_space: None,
            active_tab_index: None,
        }
        .sanitized()
        .unwrap();
        assert_eq!(empty.spaces.len(), 1);
        assert_eq!(empty.active_space, Some(empty.spaces[0].id));

        // Future versions are the one hard error.
        let future = WorkspaceSnapshot {
            version: WORKSPACE_SNAPSHOT_VERSION + 1,
            ..empty
        };
        assert_eq!(
            future.sanitized().unwrap_err(),
            WorkspaceError::UnsupportedSnapshotVersion(WORKSPACE_SNAPSHOT_VERSION + 1)
        );
    }

    #[test]
    fn legacy_session_synthesis_and_prune() {
        use crate::tab::SessionTab;
        let session = SessionSnapshot {
            tabs: vec![
                SessionTab {
                    url: "https://a.example/".into(),
                    title: "A".into(),
                    pinned: true,
                    ..Default::default()
                },
                SessionTab {
                    url: "https://b.example/".into(),
                    title: "B".into(),
                    pinned: false,
                    ..Default::default()
                },
            ],
            active_index: 99, // stale: clamped to the last tab
            saved_at: 777,
        };
        let snap = WorkspaceSnapshot::from_legacy_session(&session);
        assert_eq!(snap.version, WORKSPACE_SNAPSHOT_VERSION);
        assert_eq!(snap.spaces.len(), 1);
        assert_eq!(snap.active_space, Some(1));
        assert_eq!(snap.active_tab_index, Some(1));
        assert_eq!(snap.tabs.len(), 2);
        assert_eq!(snap.tabs[0].pin, PinKind::Pinned, "pin survives");
        assert_eq!(snap.tabs[1].pin, PinKind::None);
        assert!(snap.tabs.iter().all(|t| t.last_accessed_at == 777));
        // The synthesised snapshot restores as a plain default workspace.
        let ws = Workspace::from_snapshot(&snap, &[11, 12]).unwrap();
        assert_eq!(ws.placement(11).unwrap().pin, PinKind::Pinned);
        assert_eq!(ws.visible_tab_ids(1, Some(12)), vec![11, 12]);

        let empty = WorkspaceSnapshot::from_legacy_session(&SessionSnapshot {
            tabs: vec![],
            active_index: 0,
            saved_at: 0,
        });
        assert!(empty.tabs.is_empty());
        assert_eq!(empty.active_tab_index, None);

        // Pruning to a shorter session drops dangling tab references
        // but keeps the user's spaces/groups.
        let mut snap = snap;
        snap.active_tab_index = Some(1);
        snap.prune_to_tab_count(1);
        assert_eq!(snap.tabs.len(), 1);
        assert_eq!(snap.active_tab_index, None);
        assert_eq!(snap.spaces.len(), 1);
    }
}
