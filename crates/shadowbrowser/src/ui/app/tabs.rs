//! Tab lifecycle, navigation planning and engine fallback orchestration.

use std::time::{Duration, Instant};

use gtk::pango;
use gtk::prelude::*;
use webkit2gtk::WebViewExt as _;

use shadow_core::chrome_import::{import_chrome, ImportOptions, ImportReport};
use shadow_core::crypto::Vault;
use shadow_core::engine::{is_sensitive_auth_url, plan_url, EngineKind, EnginePreference};
use shadow_core::health::{FailureKind, HostHealth};
use shadow_core::palette::SplitLayout;
use shadow_core::paths::expand_tilde;
use shadow_core::storage::{unix_now, Storage};
use shadow_core::tab::{PageSnapshot, SessionSnapshot, SessionTab, SleepPolicy, TabId};
use shadow_core::url::{host_of, is_internal_url, is_web_url};
use shadow_core::workspace::{
    GroupId, PinKind, SidebarMode, SpaceId, SplitPair, Workspace, WorkspaceSnapshot,
};

use super::tab_drag::{slot_x, strip_width, tab_width};
use super::{refresh_icon_theme, set_button_icon, with_app, Action, App, TabMode, TabUi, UiEvent};
use crate::ui::home::{self, EngineStatus, HomeData};
use crate::ui::truncate_chars;

pub(super) fn title_from_url(url: &str) -> String {
    if url == "shadow://gpu" {
        return "Chẩn đoán GPU".to_string();
    }
    if url == "shadow://settings" {
        return "Cài đặt".to_string();
    }
    if url == "shadow://home" || url.starts_with("shadow://") {
        return "Trang chủ".to_string();
    }
    if url == "about:blank" {
        return "Trang trống".to_string();
    }
    if let Some(host) = host_of(url) {
        return host;
    }
    url.to_string()
}

/// shadow://gpu — native diagnostics page (chrome://gpu equivalent),
/// rendered from the same live probes as the Doctor dialog.
fn populate_gpu_page(container: &gtk::Box) {
    while let Some(child) = container.children().last() {
        container.remove(child);
    }
    container.set_spacing(10);
    let title = gtk::Label::new(Some("shadow://gpu — Chẩn đoán GPU"));
    title.style_context().add_class("hero-title");
    title.set_xalign(0.0);
    container.pack_start(&title, false, false, 0);
    let sub = gtk::Label::new(Some(
        "Renderer, Mesa, Vulkan/OpenGL, VA-API và trạng thái tăng tốc từng nhân, đo thật trên máy này.",
    ));
    sub.style_context().add_class("muted");
    sub.set_xalign(0.0);
    sub.set_line_wrap(true);
    container.pack_start(&sub, false, false, 0);
    {
        let hz = std::env::var("SHADOW_DISPLAY_HZ").unwrap_or_else(|_| "?".into());
        let max_hz = std::env::var("SHADOW_MAX_DISPLAY_HZ").unwrap_or_else(|_| "?".into());
        let label = gtk::Label::new(Some(&format!(
            "Nhịp khung hình: màn hình chứa cửa sổ {hz} Hz · màn nhanh nhất {max_hz} Hz · trần hiện tại {} fps (tự do 60–1000 Hz theo màn hình, không khóa 60/75)",
            crate::engines::frame_rate_hz()
        )));
        label.style_context().add_class("muted");
        label.set_xalign(0.0);
        label.set_line_wrap(true);
        container.pack_start(&label, false, false, 0);
    }
    for check in crate::doctor::collect_gpu_checks() {
        let row = gtk::Box::new(gtk::Orientation::Vertical, 2);
        row.style_context().add_class("card");
        let name = gtk::Label::new(Some(&format!(
            "{} {}",
            if check.ok { "✓" } else { "✗" },
            check.name
        )));
        name.style_context().add_class("card-title");
        name.set_xalign(0.0);
        name.set_line_wrap(true);
        row.pack_start(&name, false, false, 0);
        let detail = gtk::Label::new(Some(&check.detail));
        detail.style_context().add_class("muted");
        detail.set_xalign(0.0);
        detail.set_line_wrap(true);
        detail.set_selectable(true);
        row.pack_start(&detail, false, false, 0);
        container.pack_start(&row, false, false, 0);
    }
    container.show_all();
}

/// shadow://settings — landing page that opens the real Settings dialog.
fn populate_settings_link_page(
    weak: &std::rc::Weak<std::cell::RefCell<App>>,
    container: &gtk::Box,
) {
    while let Some(child) = container.children().last() {
        container.remove(child);
    }
    container.set_spacing(12);
    let title = gtk::Label::new(Some("Cài đặt Trivane"));
    title.style_context().add_class("hero-title");
    title.set_xalign(0.5);
    container.pack_start(&title, false, false, 0);
    let btn = gtk::Button::with_label("Mở Cài đặt");
    btn.style_context().add_class("btn-primary");
    btn.set_halign(gtk::Align::Center);
    let w = weak.clone();
    btn.connect_clicked(move |_| super::send(&w, Action::ShowSettings));
    container.pack_start(&btn, false, false, 0);
    container.show_all();
}

// ------------------------------------------------------------ motion
//
// Lightweight chrome motion (PhiShadow 22/12/2026: tab mới ra luôn
// nhìn chán, muốn chuyển cảnh nhẹ mượt như Chrome). Rules for the
// i3-4350/R7 430 target:
// * 60–90 ms ease-out, paint/offset of the tab strip only — page
//   content itself switches instantly, never delayed by animation.
//   Strip slides/drag are offset-only (GtkFixed, strip.rs): no
//   size/margin animation, so no relayout per frame (M1).
// * Driven by a per-widget tick callback (frame clock), NOT a timer:
//   it removes itself when done, so idle cost is exactly zero and
//   nothing wakes the CPU between interactions.
// * No backdrop blur anywhere; "glass" depth is the static
//   gradient/shadow already in style.rs (fake blur, painted once).
// * Reduced motion: persisted key `ui.reduced_motion` (`1`/`0`,
//   default `0` = motion ON; Settings → "Giảm chuyển động" already
//   writes it and customize.rs already zeroes CSS transitions).
//   Tick animations consult the same key and skip entirely, so the
//   toggle makes every duration effectively 0 ms.

/// Persisted reduced-motion key; must stay in sync with
/// `dialogs::customize::KEY_REDUCED_MOTION`.
pub(super) const MOTION_REDUCED_KEY: &str = "ui.reduced_motion";
const TAB_ENTER_MS: f64 = 85.0;
const TAB_CLOSE_MS: f64 = 70.0;
const TAB_SWITCH_MS: f64 = 70.0;
pub(super) const POPOVER_ENTER_MS: f64 = 70.0;
/// Strip content height: tab margin-top (4) + pill (26) in
/// style.rs. The GtkFixed requests exactly this so the headerbar
/// stays one compact row.
const TAB_STRIP_HEIGHT: i32 = 30;

pub(super) fn motion_enabled(storage: &Storage) -> bool {
    // Default (key absent) = motion on; only an explicit `1`
    // (reduced motion) turns it off.
    storage
        .get_setting(MOTION_REDUCED_KEY)
        .ok()
        .flatten()
        .as_deref()
        != Some("1")
}

fn ease_out_cubic(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

/// Run `apply(eased_progress)` on the widget's frame clock for
/// `duration_ms`, then stop. The callback removes itself at t=1
/// (and dies with the widget), so there is no background timer and
/// no idle wakeup. `apply` receives the widget too so callers do
/// not need a second strong reference cycle.
pub(super) fn animate_widget<F>(widget: &gtk::Widget, duration_ms: f64, mut apply: F)
where
    F: FnMut(&gtk::Widget, f64) + 'static,
{
    if duration_ms <= 0.0 {
        apply(widget, 1.0);
        return;
    }
    // gtk's tick callback is `Fn`, so state lives in RefCells.
    let start_us = std::cell::RefCell::new(None::<i64>);
    let apply = std::cell::RefCell::new(apply);
    widget.add_tick_callback(move |w, clock| {
        let now = clock.frame_time();
        let start = *start_us.borrow_mut().get_or_insert(now);
        let t = ((now - start) as f64 / 1000.0 / duration_ms).clamp(0.0, 1.0);
        apply.borrow_mut()(w, ease_out_cubic(t));
        if t >= 1.0 {
            gtk::glib::ControlFlow::Break
        } else {
            gtk::glib::ControlFlow::Continue
        }
    });
}

/// Fade a freshly shown popover/menu in over [`POPOVER_ENTER_MS`].
/// Opacity only — no slide (moving a toplevel/popover window each
/// frame jitters under Wayland) and no blur. Coordinator/menu code
/// can call this right after `popup()`; no-op when motion is off.
pub(super) fn animate_popover_in(widget: &gtk::Widget, motion: bool) {
    if !motion {
        widget.set_opacity(1.0);
        return;
    }
    widget.set_opacity(0.0);
    animate_widget(widget, POPOVER_ENTER_MS, |w, t| {
        w.set_opacity(t);
    });
}

/// Cheap drift signature for the tick: active space, group
/// collapsed flags, and per tab (id, pinned, active, vertical, split,
/// workspace placement). Placement is included so a space/group/
/// essential/keep-awake change re-renders the sidebar even if a
/// handler forgets to sync layout itself.
pub(super) type TabLayoutSignature = (
    SpaceId,
    Vec<(GroupId, bool)>,
    Vec<(
        TabId,
        bool,
        bool,
        bool,
        bool,
        Option<(SpaceId, Option<GroupId>, PinKind, bool)>,
    )>,
);

impl App {
    pub(super) fn engine_available(&self, engine: EngineKind) -> bool {
        match engine {
            EngineKind::Servo => self.engines.servo_available(),
            EngineKind::WebKit => self.engines.webkit_available(),
            EngineKind::Chromium => self.engines.cef_available(),
        }
    }

    fn unavailable_reason(&self, engine: EngineKind) -> String {
        match engine {
            EngineKind::Servo => format!(
                "nhân chưa sẵn sàng: không thấy servoshell tại {}",
                self.engines.servo_bin.display()
            ),
            EngineKind::WebKit => "nhân chưa sẵn sàng: bản dựng không có WebKitGTK".to_string(),
            EngineKind::Chromium => format!(
                "nhân chưa sẵn sàng: thiếu helper CEF ({}) hoặc runtime CEF",
                self.engines.cef_helper.display()
            ),
        }
    }

    pub(super) fn content_viewport_size(&self) -> (u32, u32) {
        let w = self.stack.allocated_width();
        let h = self.stack.allocated_height();
        if w >= 200 && h >= 150 {
            (w as u32, h as u32)
        } else {
            (1100, 700)
        }
    }

    // ------------------------------------------- workspace / vertical tabs
    //
    // `Workspace` is an overlay on `TabManager`: register on open/restore,
    // unregister on close, touch on select. Pin state has two writers
    // (tab context menu + palette both flip `TabState::pinned`), so
    // `reconcile_workspace` re-syncs `PinKind` from the manager before
    // every render instead of trusting each call site to mirror it
    // (an Essential survives while the tab stays pinned; after restore
    // the workspace wins once and `TabState::pinned` is synced back).
    // Persistence: `save_session` writes session + workspace snapshot
    // in one transaction, both built from the same restorable-only tab
    // list so snapshot tab positions always index the saved session;
    // `restore_session` reindexes the snapshot for profiles saved
    // before that invariant. The `workspace_restored` guard keeps a
    // failed startup restore from overwriting the stored workspace.

    /// An explicit user tab action after startup lifts the workspace
    /// persistence guard: the live tab set is now the user's intent,
    /// even if the saved workspace never restored.
    fn note_explicit_tab_action(&mut self) {
        if self.startup_complete {
            self.workspace_restored = true;
        }
    }

    pub(super) fn workspace_register(&mut self, id: TabId, pinned: bool, now: i64) {
        if self.workspace.register_tab(id, None, now).is_ok() && pinned {
            let _ = self.workspace.set_pin(id, PinKind::Pinned);
        }
    }

    /// Make the workspace mirror the live tab set: register anything
    /// missing, drop anything closed, sync pin kinds (an existing
    /// Essential stays Essential while the tab remains pinned).
    fn reconcile_workspace(&mut self) {
        let now = unix_now();
        let live: Vec<(TabId, bool)> = self.tabs.tabs().iter().map(|t| (t.id, t.pinned)).collect();
        for stale in self.workspace.tab_order().to_vec() {
            if !live.iter().any(|(id, _)| *id == stale) {
                self.workspace.unregister_tab(stale);
            }
        }
        for (id, pinned) in live {
            if !self.workspace.is_registered(id) {
                self.workspace_register(id, pinned, now);
                continue;
            }
            let cur = self
                .workspace
                .placement(id)
                .map(|p| p.pin)
                .unwrap_or_default();
            let want = match (pinned, cur) {
                (true, PinKind::Essential) => PinKind::Essential,
                (true, _) => PinKind::Pinned,
                (false, _) => PinKind::None,
            };
            if want != cur {
                let _ = self.workspace.set_pin(id, want);
            }
        }
    }

    /// The one commit path for every workspace mutation from the UI
    /// (docs/WORKSPACE-UI-WIRING.md §2): persist session+workspace in
    /// one transaction, re-render the sidebar/switcher, refresh chrome.
    /// Handlers must not call `storage.*` or render the sidebar alone.
    pub(super) fn workspace_commit(&mut self) {
        self.note_explicit_tab_action();
        self.save_session();
        self.sync_tab_layout();
        self.sync_chrome();
    }

    /// Set a tab's [`PinKind`] and mirror it into `TabState::pinned`
    /// (the two-writer trap, wiring doc §3): workspace first so the
    /// essential cap rejects before the manager changes, then the
    /// manager mirror so the next reconcile cannot demote an
    /// Essential. Toasts + commits on success; toasts the core error
    /// (already Vietnamese) and changes nothing on failure.
    pub(super) fn set_pin_kind(&mut self, id: TabId, pin: PinKind) {
        self.reconcile_workspace();
        let left_group = self
            .workspace
            .placement(id)
            .and_then(|p| p.group_id)
            .and_then(|gid| self.workspace.group(gid))
            .map(|g| g.name.clone());
        match self.workspace.set_pin(id, pin) {
            Ok(_) => {
                self.tabs.set_pinned(id, pin.is_pinned());
                self.workspace_commit();
                let mut msg = match pin {
                    PinKind::Essential => {
                        "Đã ghim Essential (hiện ở mọi space, không tự ngủ)".to_string()
                    }
                    PinKind::Pinned => "Đã ghim tab (không tự ngủ)".to_string(),
                    PinKind::None => "Đã bỏ ghim tab".to_string(),
                };
                if pin.is_pinned() {
                    if let Some(name) = left_group {
                        msg.push_str(&format!(" — đã rời nhóm “{name}”"));
                    }
                }
                self.toast(msg);
            }
            Err(e) => self.toast(format!("{e}")),
        }
    }

    /// Switch the active space (switcher / space menu). The visible
    /// tab follows: an Essential stays put (it renders everywhere),
    /// otherwise the most recently used tab of the target space is
    /// selected, and an empty space opens a fresh home tab so the
    /// sidebar never shows one space while viewing another's tab.
    pub(super) fn switch_space(&mut self, id: SpaceId) {
        self.reconcile_workspace();
        if self.workspace.active_space_id() == id {
            return;
        }
        if let Err(e) = self.workspace.set_active_space(id) {
            self.toast(format!("{e}"));
            return;
        }
        let active = self.tabs.active_id();
        let active_essential = active.is_some_and(|tab| {
            self.workspace.placement(tab).map(|p| p.pin) == Some(PinKind::Essential)
        });
        // A visible split only survives the switch when both panes
        // still belong to the projection (essential or target space).
        if let Some(pair) = self.visible_split() {
            let stays = [pair.primary, pair.secondary].iter().all(|tab| {
                self.workspace
                    .placement(*tab)
                    .is_some_and(|p| p.pin == PinKind::Essential || p.space_id == id)
            });
            if !stays {
                self.close_split_ui(false);
            }
        }
        if active_essential {
            self.workspace_commit();
        } else {
            // Most recently accessed tab homed in the target space;
            // sidebar order breaks ties (max_by keeps the last max,
            // so compare with a strict > scan instead).
            let mut best: Option<(TabId, i64)> = None;
            for tab in self.workspace.tabs_in_space(id) {
                if !self.tab_uis.contains_key(&tab) {
                    continue;
                }
                let at = self
                    .workspace
                    .placement(tab)
                    .map(|p| p.last_accessed_at)
                    .unwrap_or(0);
                if best.is_none_or(|(_, best_at)| at > best_at) {
                    best = Some((tab, at));
                }
            }
            match best {
                // Already viewing the target space's tab: select_tab
                // would short-circuit without saving/rendering, so
                // commit the active-space change explicitly.
                Some((tab, _)) if Some(tab) == active => self.workspace_commit(),
                // select_tab saves + syncs layout/chrome itself; the
                // active-space change rides the same save.
                Some((tab, _)) => self.select_tab(tab),
                None => self.open_new_tab("shadow://home".to_string(), true),
            }
        }
        if let Some(space) = self.workspace.space(id) {
            let name = space.name.clone();
            self.toast(format!("Space: {name}"));
        }
    }

    /// Move one tab to another space from its context menu, tearing
    /// down a visible split the move dissolved (core already closed
    /// the pair; the pane widget must follow).
    pub(super) fn move_tab_to_space_ui(&mut self, id: TabId, to: SpaceId) {
        self.reconcile_workspace();
        let split_visible = self.visible_split().is_some_and(|pair| pair.contains(id));
        match self.workspace.move_tab_to_space(id, to) {
            Ok(outcome) => {
                if split_visible && outcome.split_dissolved_partner.is_some() {
                    self.close_split_ui(false);
                }
                self.workspace_commit();
                if let Some(space) = self.workspace.space(to) {
                    let name = space.name.clone();
                    self.toast(format!("Đã chuyển tab sang space “{name}”"));
                }
            }
            Err(e) => self.toast(format!("{e}")),
        }
    }

    /// Keep-awake toggle from the tab menu. Turning it on for an
    /// asleep tab wakes it now (the intent is "this tab stays
    /// awake"); turning it off leaves sleep to the normal cycle.
    /// `sleep_tab` rescues keep-awake tabs from `apply_sleep`, so
    /// the flag is effective immediately (wiring doc §8).
    pub(super) fn toggle_keep_awake_ui(&mut self, id: TabId) {
        self.reconcile_workspace();
        let on = !self.workspace.placement(id).is_some_and(|p| p.keep_awake);
        match self.workspace.set_keep_awake(id, on) {
            Ok(_) => {
                self.workspace_commit();
                if on {
                    self.wake_tab(id);
                }
                self.toast(if on {
                    "Giữ tab luôn thức (keep-awake)"
                } else {
                    "Đã tắt keep-awake — tab ngủ lại theo chu kỳ thường"
                });
            }
            Err(e) => self.toast(format!("{e}")),
        }
    }

    fn tab_layout_signature(&self) -> TabLayoutSignature {
        let active = self.tabs.active_id();
        let split = self.visible_split();
        let groups = self
            .workspace
            .groups()
            .iter()
            .map(|g| (g.id, g.collapsed))
            .collect();
        let tabs = self
            .tabs
            .tabs()
            .iter()
            .map(|t| {
                (
                    t.id,
                    t.pinned,
                    active == Some(t.id),
                    self.vertical_tabs,
                    split.is_some_and(|pair| pair.contains(t.id)),
                    self.workspace
                        .placement(t.id)
                        .map(|p| (p.space_id, p.group_id, p.pin, p.keep_awake)),
                )
            })
            .collect();
        (self.workspace.active_space_id(), groups, tabs)
    }

    /// Window width used for sidebar mode decisions. Before the first
    /// allocation the window reports ~0; fall back to the default size
    /// (1240, expanded) instead of collapsing to the rail at startup —
    /// the tick re-syncs once a real allocation exists. The 560px
    /// floor keeps an explicitly-enabled vertical sidebar on the 56px
    /// rail in tiny windows instead of `Auto` hiding it outright.
    fn sidebar_window_width(&self) -> u32 {
        let allocated = self
            .window
            .as_ref()
            .map(|w| w.allocated_width())
            .unwrap_or(0);
        let width = if allocated > 1 {
            allocated as u32
        } else {
            1240
        };
        width.max(560)
    }

    fn sidebar_mode(&self) -> SidebarMode {
        self.sidebar_prefs
            .effective_mode(self.sidebar_window_width())
    }

    /// Make EVERY toast allocation-proof, permanently (QA gui-long
    /// black box, rounds 1-2). The toast label is built with
    /// line-wrap on inside a slide-up revealer in the content
    /// overlay: a wrapping label's height-for-minimum-width is huge
    /// (sleep text: 220px tall at its 85px minimum width vs 40px at
    /// its 468px natural width), and under allocation churn (1s
    /// tick sleep/wake, layout flips) the revealer can stick at that
    /// tall allocation with the pill clipped below its window,
    /// leaving a text-less black box. Round 1 only unwrapped the
    /// sleep toast and restored wrap on expiry, so the wake /
    /// vertical / split toasts could still stick.
    ///
    /// Fix for all toasts, with no restore path: the label never
    /// wraps (one ellipsized line, capped at 90 chars, so its height
    /// is one line at ANY allocated width) and the revealer never
    /// slides (transition type None, duration 0, so there is no
    /// animated allocation to stall). This is the single source of
    /// truth for toast motion: `build_ui` only sets the construction
    /// defaults, the motion pass (`ui::apply_motion`) does not touch
    /// the toast at all, and the notify hooks installed here
    /// re-assert on every toast text/reveal change and immediately
    /// undo any later flip of wrap/transition back on. Installed
    /// from `sync_tab_layout` (called by `build_ui` before the first
    /// tab/toast); deliberately NOT re-asserted on the idle tick —
    /// the hooks cover every edge that can change geometry, and a
    /// per-tick `queue_resize`/`queue_draw` while a toast is up was
    /// a guaranteed repaint every second. Long toast text now
    /// ellipsizes instead of wrapping -- the price of a toast that
    /// can never become a black box. Expiry also unmaps the
    /// revealer itself (see `enforce_toast_geometry`): an
    /// un-revealed revealer left mapped in the overlay paints a
    /// black rectangle the size of the expired toast.
    fn harden_toast(&self) {
        enforce_toast_geometry(&self.toast_label, &self.toast_revealer);
        let ctx = self.toast_label.style_context();
        if ctx.has_class("toast-hardened") {
            return;
        }
        ctx.add_class("toast-hardened");
        // Every toast: `App::toast` sets the text, then reveals.
        // Enforce on both edges so geometry is already one-line
        // before the reveal allocates.
        let revealer = self.toast_revealer.clone();
        self.toast_label
            .connect_notify_local(Some("text"), move |label, _| {
                enforce_toast_geometry(label, &revealer);
            });
        let label = self.toast_label.clone();
        self.toast_revealer
            .connect_notify_local(Some("reveal-child"), move |revealer, _| {
                enforce_toast_geometry(&label, revealer);
            });
        // Nobody may re-arm the black box: wrap or a slide
        // transition flipped back on is undone in the same notify.
        // `enforce_toast_geometry` only sets values that differ, so
        // these hooks cannot recurse.
        let revealer = self.toast_revealer.clone();
        self.toast_label
            .connect_notify_local(Some("line-wrap"), move |label, _| {
                enforce_toast_geometry(label, &revealer);
            });
        let label = self.toast_label.clone();
        self.toast_revealer
            .connect_notify_local(Some("transition-type"), move |revealer, _| {
                enforce_toast_geometry(&label, revealer);
            });
        let label = self.toast_label.clone();
        self.toast_revealer.connect_notify_local(
            Some("transition-duration"),
            move |revealer, _| {
                enforce_toast_geometry(&label, revealer);
            },
        );
    }

    /// Cheap drift check for the tick: re-render only when the tab
    /// set, a pin, the active tab or the orientation actually changed,
    /// or when a window resize crossed the expanded/rail breakpoint
    /// (the panel's size request no longer matches the mode's width).
    /// Allocation-free: the stored signature is compared in place
    /// instead of building a fresh one (two `Vec`s + a placement
    /// lookup per tab) on every tick just to throw it away.
    pub(super) fn sync_tab_layout_if_changed(&mut self) {
        let mode_drift = self.vertical_tabs
            && self.sidebar_panel.size_request().0
                != self.sidebar_prefs.sidebar_width_px(self.sidebar_mode()) as i32;
        if mode_drift || self.tab_layout_drifted() {
            self.sync_tab_layout();
        }
    }

    /// In-place version of `tab_layout_signature() != tab_layout_sig`.
    fn tab_layout_drifted(&self) -> bool {
        let (space, groups, tabs) = &self.tab_layout_sig;
        if *space != self.workspace.active_space_id()
            || groups.len() != self.workspace.groups().len()
            || tabs.len() != self.tabs.tabs().len()
        {
            return true;
        }
        if groups
            .iter()
            .zip(self.workspace.groups())
            .any(|(saved, group)| *saved != (group.id, group.collapsed))
        {
            return true;
        }
        let active = self.tabs.active_id();
        let split = self.visible_split();
        tabs.iter().zip(self.tabs.tabs()).any(|(saved, tab)| {
            *saved
                != (
                    tab.id,
                    tab.pinned,
                    active == Some(tab.id),
                    self.vertical_tabs,
                    split.is_some_and(|pair| pair.contains(tab.id)),
                    self.workspace
                        .placement(tab.id)
                        .map(|p| (p.space_id, p.group_id, p.pin, p.keep_awake)),
                )
        })
    }

    /// Render tabs in the current orientation. Vertical: workspace
    /// sidebar rows (essentials/pinned/groups) into `sidebar_box`,
    /// falling back to the flat projection if the workspace projection
    /// ever errors. Horizontal: the same tab widgets reparented back
    /// into the headerbar strip in manager order. Widgets are reused,
    /// so signals, context menus and engine state survive the flip;
    /// the page stack and palette overlay are never touched.
    pub(super) fn sync_tab_layout(&mut self) {
        // `build_ui` calls this before the first tab lands, so the
        // toast is hardened before any toast can be shown.
        self.harden_toast();
        self.reconcile_workspace();
        self.tab_layout_sig = self.tab_layout_signature();

        let toggle_ctx = self.btn_sidebar_toggle.style_context();
        let toggle_tip = if self.vertical_tabs {
            "Tab dọc đang bật — bấm để về tab ngang (Ctrl+Alt+V)"
        } else {
            "Bật tab dọc (Ctrl+Alt+V)"
        };
        if toggle_ctx.has_class("active") != self.vertical_tabs {
            if self.vertical_tabs {
                toggle_ctx.add_class("active");
            } else {
                toggle_ctx.remove_class("active");
            }
        }
        if self.btn_sidebar_toggle.tooltip_text().as_deref() != Some(toggle_tip) {
            self.btn_sidebar_toggle.set_tooltip_text(Some(toggle_tip));
        }

        // Row geometry per orientation. Sidebar rows fill the panel, but
        // the title must stay shrinkable: a large width-chars/max-width
        // inflates the row's natural width past the 240px panel, and
        // hexpand on the row used to propagate up through the panel so
        // the content row split its extra space evenly with the page
        // (panel allocated ~755px on wide windows instead of 240px).
        // Small width-chars + ellipsize + hexpand title = the label
        // takes whatever the panel leaves and truncates with "…".
        let vertical = self.vertical_tabs;
        if !vertical {
            // Adaptive equal width (Chrome): shrink as tabs pile
            // up, floor then scroll. Frozen during a drag so the
            // strip never relayouts under the pointer.
            if !self.strip_drag_active() {
                self.tab_strip_width =
                    tab_width(self.strip_available_width(), self.tabs.tabs().len());
            }
            if let Some(window) = &self.window {
                self.strip_motion.last_window_width = window.allocated_width();
            }
        }
        let mode = self.sidebar_mode();
        let rail = vertical && mode == SidebarMode::Rail;
        // Guarded geometry: sync runs on every tab switch, and each
        // unguarded setter queues a strip relayout even when the
        // orientation (hence every value here) is unchanged.
        for tab in self.tab_uis.values() {
            if tab.tab_root.hexpands() != vertical {
                tab.tab_root.set_hexpand(vertical);
            }
            if tab.tab_root.halign() != gtk::Align::Fill {
                tab.tab_root.set_halign(gtk::Align::Fill);
            }
            // Adaptive strip width (title ellipsizes inside it),
            // natural width in the sidebar where the panel owns
            // the geometry.
            let root_width = if vertical {
                -1
            } else {
                self.tab_strip_width.round() as i32
            };
            // Height pinned in the strip: theme button metrics
            // otherwise inflate the pill to ~42px despite the CSS
            // min-height/padding (measured, M1 baseline).
            let root_height = if vertical { -1 } else { TAB_STRIP_HEIGHT };
            if tab.tab_root.size_request() != (root_width, root_height) {
                tab.tab_root.set_size_request(root_width, root_height);
            }
            if let Some(main_btn) = tab.tab_root.children().first() {
                // Fill the tab so the close button stays at the right
                // edge and the whole tab is the click target.
                if !main_btn.hexpands() {
                    main_btn.set_hexpand(true);
                }
            }
            if tab.tab_badge.hexpands() {
                tab.tab_badge.set_hexpand(false);
            }
            if tab.tab_title.ellipsize() != pango::EllipsizeMode::End {
                tab.tab_title.set_ellipsize(pango::EllipsizeMode::End);
            }
            if !tab.tab_title.hexpands() {
                tab.tab_title.set_hexpand(true);
            }
            // Small width-chars: the label's natural width must not
            // inflate the 200px tab past its size request (badge +
            // 16 chars + close ≈ 200); hexpand + ellipsize take the
            // rest. Title is left-aligned like Chrome, not centred.
            if tab.tab_title.width_chars() != 4 {
                tab.tab_title.set_width_chars(4);
            }
            let max_chars = if vertical { 20 } else { 16 };
            if tab.tab_title.max_width_chars() != max_chars {
                tab.tab_title.set_max_width_chars(max_chars);
            }
            if tab.tab_title.xalign() != 0.0 {
                tab.tab_title.set_xalign(0.0);
            }
        }

        if vertical {
            if self.tab_bar.is_visible() {
                self.tab_bar.set_visible(false);
            }
            // Exact panel width (240 expanded / 56 rail) and, crucially,
            // hexpand=false on the panel itself so descendant expand
            // flags cannot make it share the page's extra space.
            Self::apply_sidebar_prefs(
                &self.sidebar_panel.clone(),
                &self.sidebar_prefs,
                self.sidebar_window_width(),
            );
            // Header + scroll area fill the panel width; the rows box
            // fills the scroll viewport instead of sitting at its
            // natural width against the right edge.
            for child in self.sidebar_panel.children() {
                if child.halign() != gtk::Align::Fill {
                    child.set_halign(gtk::Align::Fill);
                }
                if !child.hexpands() {
                    child.set_hexpand(true);
                }
            }
            if self.sidebar_box.halign() != gtk::Align::Fill {
                self.sidebar_box.set_halign(gtk::Align::Fill);
            }
            if !self.sidebar_box.hexpands() {
                self.sidebar_box.set_hexpand(true);
            }
            if self.sidebar_space_label.ellipsize() != pango::EllipsizeMode::End {
                self.sidebar_space_label
                    .set_ellipsize(pango::EllipsizeMode::End);
            }
            if self.sidebar_space_label.max_width_chars() != 20 {
                self.sidebar_space_label.set_max_width_chars(20);
            }
            if self.sidebar_space_label.width_chars() != 1 {
                self.sidebar_space_label.set_width_chars(1);
            }
            if let Some(space) = self.workspace.space(self.workspace.active_space_id()) {
                let markup = format!(
                    "<span foreground=\"{}\">●</span> {}",
                    space.color.hex(),
                    gtk::glib::markup_escape_text(&space.name)
                );
                if self.sidebar_space_label.label() != markup.as_str() {
                    self.sidebar_space_label.set_markup(&markup);
                }
            }
            let container = self.sidebar_box.clone();
            // Rows first, then render: cloning the whole Workspace
            // per sync (the old route) allocated every space/group
            // string on every tab switch.
            match self
                .workspace
                .sidebar_rows(self.workspace.active_space_id(), self.tabs.active_id())
            {
                Ok(rows) => self.render_sidebar_rows(&container, &rows),
                Err(_) => {
                    // Never leave an empty sidebar: flat projection
                    // of the same tab list (pinned first) renders.
                    self.render_flat_sidebar(&container);
                }
            }
            // Fill the panel width without stretching rows vertically.
            for tab in self.tab_uis.values() {
                if tab.tab_root.parent().as_ref() == Some(container.upcast_ref())
                    && container.query_child_packing(&tab.tab_root)
                        != (false, true, 0, gtk::PackType::Start)
                {
                    container.set_child_packing(
                        &tab.tab_root,
                        false,
                        true,
                        0,
                        gtk::PackType::Start,
                    );
                }
            }
            if !self.sidebar_panel.is_visible() {
                self.sidebar_panel.show_all();
            }
            // Rail (56px): badge-only rows. Applied after show_all,
            // which would otherwise resurrect the hidden pieces.
            // Section/group headers and the space name have no room
            // either; tooltips on the rows still name each tab.
            if self.sidebar_space_label.is_visible() == rail {
                self.sidebar_space_label.set_visible(!rail);
            }
            for child in self.sidebar_box.children() {
                let ctx = child.style_context();
                if (ctx.has_class("sidebar-section") || ctx.has_class("sidebar-group"))
                    && child.is_visible() == rail
                {
                    child.set_visible(!rail);
                }
            }
            for tab in self.tab_uis.values() {
                if tab.tab_title.is_visible() == rail {
                    tab.tab_title.set_visible(!rail);
                }
                if let Some(close_btn) = tab.tab_root.children().get(1) {
                    if close_btn.is_visible() == rail {
                        close_btn.set_visible(!rail);
                    }
                }
            }
            // Space switcher at the panel foot; rebuilt every sync so
            // it always mirrors `workspace.spaces()`. It stays usable
            // on the rail (dots only) — see chrome::render_space_switcher.
            self.render_space_switcher(rail);
        } else {
            if self.sidebar_panel.hexpands() {
                self.sidebar_panel.set_hexpand(false);
            }
            if self.sidebar_panel.is_visible() {
                self.sidebar_panel.set_visible(false);
            }
            for tab in self.tab_uis.values() {
                if !tab.tab_title.is_visible() {
                    tab.tab_title.set_visible(true);
                }
                if let Some(close_btn) = tab.tab_root.children().get(1) {
                    if !close_btn.is_visible() {
                        close_btn.set_visible(true);
                    }
                }
            }
            if !self.tab_bar.is_visible() {
                self.tab_bar.set_visible(true);
            }
            // GtkFixed strip: every tab sits at its slot X.
            // Reorder/open/close/resize become FLIP slides from
            // the current allocation to the new slot — offset
            // only, no relayout per frame. During a drag the
            // drag state owns positions, so sync leaves them be.
            let order: Vec<TabId> = self.tabs.tabs().iter().map(|t| t.id).collect();
            let width = self.tab_strip_width;
            let total = strip_width(order.len(), width).ceil() as i32;
            if self.tab_box.size_request() != (total, TAB_STRIP_HEIGHT) {
                self.tab_box.set_size_request(total, TAB_STRIP_HEIGHT);
            }
            let dragging = self.strip_drag_active();
            let motion = motion_enabled(&self.storage);
            for (index, id) in order.iter().enumerate() {
                let Some(root) = self.tab_uis.get(id).map(|t| t.tab_root.clone()) else {
                    continue;
                };
                let ctx = root.style_context();
                for class in ["sidebar-row", "essential", "keep-awake"] {
                    if ctx.has_class(class) {
                        ctx.remove_class(class);
                    }
                }
                if root.margin_start() != 0 {
                    root.set_margin_start(0);
                }
                let slot = slot_x(index, width);
                if root.parent().as_ref() != Some(self.tab_box.upcast_ref()) {
                    if let Some(parent) = root.parent() {
                        if let Ok(parent) = parent.downcast::<gtk::Container>() {
                            parent.remove(&root);
                        }
                    }
                    self.tab_box.put(&root, slot.round() as i32, 0);
                    root.show_all();
                } else if !dragging {
                    let alloc = root.allocation();
                    let cur_x = alloc.x() as f64;
                    if motion
                        && alloc.width() > 1
                        && alloc.x() >= 0
                        && root.is_visible()
                        && (cur_x - slot).abs() > 0.5
                    {
                        self.strip_flip(root, cur_x, slot);
                    } else if (cur_x - slot).abs() > 0.5 {
                        self.tab_box.move_(&root, slot.round() as i32, 0);
                    }
                }
            }
            // Drop leftover section/group headers from the last
            // sidebar render.
            for child in self.sidebar_box.children() {
                self.sidebar_box.remove(&child);
            }
            if !self.tab_box.is_visible() {
                self.tab_box.show_all();
            }
            if !self.tab_bar.is_visible() {
                self.tab_bar.show_all();
            }
            if std::env::var_os("SHADOW_TABSTRIP_PERF").is_some() {
                let first = order
                    .first()
                    .and_then(|id| self.tab_uis.get(id))
                    .map(|t| t.tab_root.allocation());
                eprintln!(
                    "[tabstrip-alloc] header={:?} tab_bar={:?} scroll={:?} strip={:?} first_tab={:?} width={:.0}",
                    self.chrome_header.as_ref().map(|h| h.allocation()),
                    self.tab_bar.allocation(),
                    self.tab_scroll.allocation(),
                    self.tab_box.allocation(),
                    first,
                    width
                );
                eprintln!(
                    "[tabstrip-alloc] roots={:?}",
                    order
                        .iter()
                        .map(|id| (
                            *id,
                            self.tab_uis.get(id).map(|t| t.tab_root.allocation().x())
                        ))
                        .collect::<Vec<_>>()
                );
            }
        }
    }

    pub(super) fn toggle_vertical_tabs(&mut self) {
        self.vertical_tabs = !self.vertical_tabs;
        self.sync_tab_layout();
        self.sync_chrome();
        self.toast(if self.vertical_tabs {
            "Tab dọc: sidebar workspace bên trái (Ctrl+Alt+V để về tab ngang)"
        } else {
            "Tab ngang như cũ"
        });
    }

    // ------------------------------------------------------------ split view
    //
    // Minimal safe two-pane split. The workspace `SplitPair` is the
    // source of truth; the UI only mirrors it: the primary tab stays in
    // the page stack (left pane), the secondary tab's page is
    // reparented into `split_secondary_host` (right pane) and moved
    // back into the stack when the split dissolves. Invariant: at most
    // one split is visible and it always contains the active tab —
    // selecting/opening another tab dissolves it first, so session,
    // vertical sidebar and palette keep their existing semantics.
    //
    // Engine safety: only internal / WebKitGTK panes may split.
    // Servo/CEF viewports are sized from the full content area
    // (`on_content_resized` broadcasts one size), so pairing them
    // would render at the wrong size; those tabs are refused with a
    // toast instead. Navigating inside a split is likewise pinned to
    // WebKit-only candidates (see `navigate_tab`).

    /// The split currently on screen, if any. A workspace pair whose
    /// secondary page is not in the secondary host is stale bookkeeping
    /// (should not happen given the invariant above) and is ignored.
    pub(super) fn visible_split(&self) -> Option<SplitPair> {
        let pair = *self.workspace.splits().first()?;
        let secondary = self.tab_uis.get(&pair.secondary)?;
        let in_host = secondary.page.parent().is_some_and(|parent| {
            parent == self.split_secondary_host.clone().upcast::<gtk::Widget>()
        });
        (in_host && self.tab_uis.contains_key(&pair.primary)).then_some(pair)
    }

    fn split_eligible(&self, id: TabId) -> bool {
        self.tab_uis
            .get(&id)
            .is_some_and(|t| split_eligible_mode(t.mode, t.active_engine, is_internal_url(&t.url)))
    }

    pub(super) fn toggle_split(&mut self) {
        self.note_explicit_tab_action();
        if self.visible_split().is_some() {
            self.close_split_ui(true);
            return;
        }
        let Some(active) = self.tabs.active_id() else {
            return;
        };
        if !self.split_eligible(active) {
            self.toast(
                "Split chỉ hỗ trợ trang nội bộ/WebKitGTK cho an toàn —                  tab Servo/Chromium (CEF) hãy đổi nhân sang WebKitGTK trước",
            );
            return;
        }
        let order: Vec<(TabId, bool)> = self
            .tabs
            .tabs()
            .iter()
            .map(|t| (t.id, self.split_eligible(t.id)))
            .collect();
        let partner = match choose_split_partner(&order, active) {
            Some(id) => id,
            None => {
                // No eligible partner yet: open a fresh home tab in the
                // background and pair with it (never steals focus).
                self.open_new_tab("shadow://home".to_string(), false);
                match self.tabs.tabs().last().map(|t| t.id) {
                    Some(id) if id != active => id,
                    _ => return,
                }
            }
        };
        self.create_split_pair(active, partner);
    }

    /// Split the active tab with a specific partner (tab context menu).
    pub(super) fn split_with_tab(&mut self, partner: TabId) {
        self.note_explicit_tab_action();
        if let Some(pair) = self.visible_split() {
            if pair.contains(partner) {
                self.select_tab(partner);
            } else {
                self.toast("Đang có split — đóng split trước (Ctrl+Alt+S)");
            }
            return;
        }
        let Some(active) = self.tabs.active_id() else {
            return;
        };
        if partner == active {
            self.toggle_split();
            return;
        }
        if !self.split_eligible(active) || !self.split_eligible(partner) {
            self.toast(
                "Split chỉ hỗ trợ trang nội bộ/WebKitGTK cho an toàn —                  một trong hai tab đang dùng Servo/Chromium (CEF)",
            );
            return;
        }
        self.create_split_pair(active, partner);
    }

    fn create_split_pair(&mut self, primary: TabId, secondary: TabId) {
        self.reconcile_workspace();
        // Defensive: a stale pair from an earlier state must not block
        // creation ("already split"); the visible one is handled by
        // callers, anything else is bookkeeping only.
        if self.visible_split().is_none() {
            for stale in self.workspace.splits().to_vec() {
                self.workspace.close_split(stale.primary);
            }
        }
        if let Err(e) = self
            .workspace
            .create_split(primary, secondary, SplitLayout::SideBySide)
        {
            self.toast(format!("Không chia đôi được: {e}"));
            return;
        }
        let Some(page) = self.tab_uis.get(&secondary).map(|t| t.page.clone()) else {
            self.workspace.close_split(primary);
            return;
        };
        if let Some(parent) = page.parent() {
            if let Ok(container) = parent.downcast::<gtk::Container>() {
                container.remove(&page);
            }
        }
        page.set_hexpand(true);
        page.set_vexpand(true);
        self.split_secondary_host.pack_start(&page, true, true, 0);
        self.split_primary_header.set_visible(true);
        self.split_primary_header.show_all();
        self.split_secondary_header.set_visible(true);
        self.split_secondary_host.set_visible(true);
        page.show_all();
        self.split_secondary_host.show_all();
        // 50/50 divider (workspace default ratio is 500 permille).
        // Deferred to idle: at startup (SHADOW_SPLIT=1) the paned has
        // no real allocation yet, and a position computed then would
        // stick at a bogus narrow width once the window is sized.
        let weak = self.me.clone();
        gtk::glib::idle_add_local_once(move || {
            if let Some(rc) = weak.upgrade() {
                if let Ok(mut app) = rc.try_borrow_mut() {
                    if app.visible_split().is_some() {
                        let width = app.split_paned.allocated_width();
                        if width >= 400 {
                            app.split_syncing = true;
                            app.split_paned.set_position(width / 2);
                            app.split_syncing = false;
                        }
                    }
                }
            }
        });
        self.show_active_page();
        self.set_tab_foreground(secondary);
        self.sync_tab_layout();
        self.sync_chrome();
        self.toast(
            "Đã chia đôi màn hình — bấm tiêu đề pane hoặc Ctrl+Alt+←/→ để đổi pane,              Ctrl+Alt+S để đóng split",
        );
    }

    /// Dissolve the visible split: both tabs stay open, the secondary
    /// page returns to the stack and the active tab expands full-width.
    /// Returns false when no split is visible.
    pub(super) fn close_split_ui(&mut self, notify: bool) -> bool {
        let Some(pair) = self.visible_split() else {
            return false;
        };
        self.workspace.close_split(pair.primary);
        if let Some(page) = self.tab_uis.get(&pair.secondary).map(|t| t.page.clone()) {
            self.split_secondary_host.remove(&page);
            self.stack
                .add_named(&page, &format!("tab-{}", pair.secondary));
            page.show_all();
        }
        self.split_secondary_host.set_visible(false);
        self.split_secondary_header.set_visible(false);
        self.split_primary_header.set_visible(false);
        self.show_active_page();
        self.sync_tab_layout();
        self.sync_chrome();
        if notify {
            self.toast("Đã đóng split — cả hai tab vẫn mở");
        }
        true
    }

    /// Focus the left (`primary`) or right pane; the focused pane's tab
    /// becomes the active tab so address bar/toolbar follow it.
    pub(super) fn focus_split_pane(&mut self, primary: bool) {
        let Some(pair) = self.visible_split() else {
            if primary {
                // Ctrl+Alt+← with no split: harmless no-op, stay quiet
                // for the left key, hint only on the right one.
            } else {
                self.toast("Chưa có split — Ctrl+Alt+S để chia đôi màn hình");
            }
            return;
        };
        let target = if primary {
            pair.primary
        } else {
            pair.secondary
        };
        self.select_tab(target);
    }

    /// Divider dragged: persist the ratio into the workspace pair.
    pub(super) fn on_split_divider_moved(&mut self, ratio_permille: u16) {
        if self.split_syncing {
            return;
        }
        if let Some(pair) = self.visible_split() {
            let _ = self.workspace.set_split_ratio(pair.primary, ratio_permille);
        }
    }

    // ------------------------------------------------------------- tab creation

    fn build_tab_ui(&mut self, id: TabId, url: &str, title: &str) -> TabUi {
        let tab_root = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        tab_root.style_context().add_class("tab");
        // Adaptive strip width; `sync_tab_layout` re-asserts this
        // per orientation (sidebar rows go back to natural width).
        tab_root.set_size_request(self.tab_strip_width.round() as i32, TAB_STRIP_HEIGHT);

        let main_btn = gtk::Button::new();
        main_btn.style_context().add_class("tab-main");
        main_btn.set_relief(gtk::ReliefStyle::None);
        main_btn.set_can_focus(false);
        main_btn.set_hexpand(true);
        let main_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let badge = gtk::Label::new(Some("…"));
        badge.style_context().add_class("tab-badge");
        badge.set_valign(gtk::Align::Center);
        let title_lbl = gtk::Label::new(Some(title));
        title_lbl.style_context().add_class("tab-title");
        title_lbl.set_ellipsize(pango::EllipsizeMode::End);
        title_lbl.set_max_width_chars(16);
        title_lbl.set_width_chars(4);
        title_lbl.set_xalign(0.0);
        title_lbl.set_hexpand(true);
        main_box.pack_start(&badge, false, false, 0);
        main_box.pack_start(&title_lbl, true, true, 0);
        main_btn.add(&main_box);

        let close_btn = gtk::Button::new();
        set_button_icon(&close_btn, &["window-close-symbolic"], "×", 14);
        close_btn.style_context().add_class("tab-close");
        close_btn.set_relief(gtk::ReliefStyle::None);
        close_btn.set_can_focus(false);
        close_btn.set_valign(gtk::Align::Center);
        close_btn.set_tooltip_text(Some("Đóng tab"));

        tab_root.pack_start(&main_btn, true, true, 0);
        tab_root.pack_end(&close_btn, false, false, 0);

        {
            let w = self.me.clone();
            main_btn.connect_clicked(move |_| super::send(&w, Action::SelectTab(id)));
        }
        // Drag-to-reorder (strip.rs): raw pointer events so mouse
        // and emulated touch share one path; the press selects,
        // motion past 4px drags 1:1, release drops. Button-1
        // events stop here so the headerbar does not turn the
        // drag into a window move (measured under Xvfb); the
        // button's own class handlers still emit `clicked`, whose
        // drag tail is suppressed in `perform`. Right/middle
        // proceed to the context-menu handler (chrome.rs).
        main_btn.add_events(
            gtk::gdk::EventMask::BUTTON_PRESS_MASK
                | gtk::gdk::EventMask::BUTTON_RELEASE_MASK
                | gtk::gdk::EventMask::POINTER_MOTION_MASK,
        );
        {
            let w = self.me.clone();
            let strip = self.tab_box.clone();
            main_btn.connect_button_press_event(move |btn, event| {
                if event.button() == 1 {
                    let (x, y) = event.position();
                    if std::env::var_os("SHADOW_TABSTRIP_PERF").is_some() {
                        eprintln!(
                            "[tabstrip] press event id={id} pos=({x:.0},{y:.0}) btn_alloc={:?} root_alloc={:?}",
                            btn.allocation(),
                            btn.parent().map(|p| p.allocation())
                        );
                    }
                    if let Some((sx, _)) =
                        btn.translate_coordinates(&strip, x as i32, y as i32)
                    {
                        with_app(&w, |app| app.tab_press(id, sx as f64));
                    }
                    return gtk::glib::Propagation::Stop;
                }
                gtk::glib::Propagation::Proceed
            });
        }
        {
            let w = self.me.clone();
            let strip = self.tab_box.clone();
            main_btn.connect_motion_notify_event(move |btn, event| {
                if event.state().contains(gtk::gdk::ModifierType::BUTTON1_MASK) {
                    let (x, y) = event.position();
                    if let Some((sx, _)) = btn.translate_coordinates(&strip, x as i32, y as i32) {
                        with_app(&w, |app| app.tab_drag_motion(id, sx as f64));
                    }
                    return gtk::glib::Propagation::Stop;
                }
                gtk::glib::Propagation::Proceed
            });
        }
        {
            let w = self.me.clone();
            main_btn.connect_button_release_event(move |_, event| {
                if event.button() == 1 {
                    with_app(&w, |app| app.tab_release(id));
                    return gtk::glib::Propagation::Stop;
                }
                gtk::glib::Propagation::Proceed
            });
        }
        {
            let w = self.me.clone();
            close_btn.connect_clicked(move |_| super::send(&w, Action::CloseTab(id)));
        }
        let index = self
            .tabs
            .tabs()
            .iter()
            .position(|t| t.id == id)
            .unwrap_or_else(|| self.tab_uis.len());
        self.tab_box.put(
            &tab_root,
            slot_x(index, self.tab_strip_width).round() as i32,
            0,
        );
        tab_root.show_all();

        // Page container: internal scroll layer + optional engine widgets.
        let page = gtk::Overlay::new();
        page.style_context().add_class("tab-page");
        let internal_scroll =
            gtk::ScrolledWindow::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
        internal_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        internal_scroll.set_hexpand(true);
        internal_scroll.set_vexpand(true);
        internal_scroll.style_context().add_class("home-scroll");
        let internal_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
        internal_box.set_halign(gtk::Align::Fill);
        internal_scroll.add(&internal_box);
        // GtkOverlay allocates overlay children relative to its main
        // child. If internal_scroll is hidden before first allocation
        // (tab opened at startup), it stays 1x1 and every engine widget
        // is allocated 1x1 forever: page loads but viewport stays black.
        // Keep an always-visible dummy main child; internal is overlay.
        let page_base = gtk::Box::new(gtk::Orientation::Vertical, 0);
        page_base.set_hexpand(true);
        page_base.set_vexpand(true);
        page.add(&page_base);
        page.add_overlay(&internal_scroll);

        TabUi {
            id,
            seq: 0,
            page,
            internal_scroll,
            internal_box,
            viewport: None,
            webview: None,
            tab_root,
            tab_title: title_lbl,
            tab_badge: badge,
            mode: TabMode::Internal,
            active_engine: None,
            loading: false,
            load_deadline: None,
            url: url.to_string(),
            loaded_url: String::new(),
            title: title.to_string(),
            plan_reason: String::new(),
            candidates: Vec::new(),
            next_candidate: 0,
            failed_tries: Vec::new(),
            preference: self.settings.default_engine,
            can_back: false,
            can_forward: false,
            engine_back: false,
            engine_forward: false,
            history: shadow_core::tab::TabHistory::new(),
            pending_restore: None,
            restore_reload_done: false,
            restore_in_flight: false,
            snapshots: std::collections::HashMap::new(),
            capture_token: 0,
            pending_navigate: None,
            pending_sleep: None,
            servo_tx: None,
            servo_pid: None,
            servo_back: false,
            servo_forward: false,
            cef_id: None,
            painted: None,
        }
    }

    /// Open a new tab. Foreground tabs become active immediately; when
    /// `activate` is false the tab is loaded in the background.
    pub(super) fn open_new_tab(&mut self, url: String, activate: bool) {
        if self.shutting_down {
            return;
        }
        self.note_explicit_tab_action();
        // A foreground tab takes the whole viewport; background opens
        // (e.g. the fresh home partner `toggle_split` creates) keep it.
        if activate {
            self.close_split_ui(false);
        }
        let now = unix_now();
        let title = title_from_url(&url);
        let prev_active = self.tabs.active_id();
        let id = self.tabs.open(url.clone(), title.clone(), now, activate);
        self.workspace_register(id, false, now);
        let ui = self.build_tab_ui(id, &url, &title);
        self.stack.add_named(&ui.page, &format!("tab-{id}"));
        self.tab_uis.insert(id, ui);
        if let Some(page) = self.tab_uis.get(&id).map(|t| t.page.clone()) {
            page.show_all();
        }
        let became_active = self.tabs.active_id() == Some(id) && activate;
        if became_active {
            if let Some(prev) = prev_active {
                if prev != id {
                    self.set_tab_background(prev);
                }
            }
            self.show_active_page();
            self.set_tab_foreground(id);
        }
        if is_internal_url(&url) {
            // Render internal first (cheap) then navigate (also handles blank).
            self.navigate_tab(id, &url);
        } else {
            self.navigate_tab(id, &url);
        }
        if became_active {
            self.workspace.touch_tab(id, now);
        }
        self.save_session();
        self.sync_chrome();
        self.sync_tab_layout();
        self.animate_tab_enter(id);
    }

    pub(super) fn action_open_url(&mut self, raw: &str, new_tab: bool) {
        let url = shadow_core::url::normalize_user_input(raw);
        if std::env::var_os("SHADOW_DEBUG").is_some() {
            eprintln!("[dbg] action_open_url raw={raw:?} -> url={url:?} new_tab={new_tab}");
        }
        if new_tab {
            self.open_new_tab(url, true);
        } else if let Some(id) = self.tabs.active_id() {
            self.navigate_tab(id, &url);
            self.focus_page_of(id);
        } else {
            self.open_new_tab(url, true);
        }
    }

    // --------------------------------------------------------------- selection

    pub(super) fn show_active_page(&mut self) {
        // While split, the stack (left pane) always shows the primary
        // tab; the secondary page lives in the right host regardless
        // of which pane is focused/active.
        if let Some(pair) = self.visible_split() {
            self.stack
                .set_visible_child_name(&format!("tab-{}", pair.primary));
            return;
        }
        if let Some(id) = self.tabs.active_id() {
            self.stack.set_visible_child_name(&format!("tab-{id}"));
        }
    }

    /// New-tab entrance: fade + slide in from just left of its
    /// slot (offset only — the old width-grow relayouted the whole
    /// strip every frame). Neighbours whose width shrank FLIP to
    /// their new slots in `sync_tab_layout`. Vertical sidebar:
    /// fade + slide in from the left edge.
    fn animate_tab_enter(&mut self, id: TabId) {
        if !motion_enabled(&self.storage) {
            return;
        }
        let Some(root) = self.tab_uis.get(&id).map(|t| t.tab_root.clone()) else {
            return;
        };
        let vertical = self.vertical_tabs;
        root.set_opacity(0.0);
        if vertical {
            let base_margin = root.margin_start();
            root.set_margin_start(base_margin + 12);
            animate_widget(root.upcast_ref(), TAB_ENTER_MS, move |w, t| {
                w.set_opacity(t);
                w.set_margin_start(base_margin + ((1.0 - t) * 12.0).round() as i32);
            });
        } else {
            // Slot from model index, not allocation: a just-opened
            // tab may not be allocated yet (x=-1), and flipping to
            // that parked it at the strip's left edge (measured).
            let index = self
                .tabs
                .tabs()
                .iter()
                .position(|t| t.id == id)
                .unwrap_or(0);
            let slot = slot_x(index, self.tab_strip_width);
            animate_widget(root.upcast_ref(), TAB_ENTER_MS, |w, t| {
                w.set_opacity(t);
            });
            self.strip_flip(root, slot - 12.0, slot);
        }
    }

    /// Tab-switch feedback: the newly active pill settles from a
    /// slight dim (70 ms). Page content is NOT faded — engine
    /// surfaces (CEF/Servo child windows) ignore GTK opacity and a
    /// fading WebView would only add a full-page repaint on the
    /// iGPU. The active-background colour already cross-fades via
    /// the `.tab` CSS transition in style.rs.
    fn animate_tab_switch(&self, id: TabId) {
        if !motion_enabled(&self.storage) {
            return;
        }
        let Some(root) = self.tab_uis.get(&id).map(|t| t.tab_root.clone()) else {
            return;
        };
        root.set_opacity(0.55);
        animate_widget(root.upcast_ref(), TAB_SWITCH_MS, |w, t| {
            w.set_opacity(0.55 + 0.45 * t);
        });
    }

    /// Close animation without delaying teardown: leave a plain
    /// ghost box where the tab was and fade it over 70 ms while
    /// survivors FLIP closed; engine/session cleanup already
    /// happened instantly in `close_tab`. Geometry is captured
    /// before teardown so the ghost can be inserted *after*
    /// `sync_tab_layout`. Returns (vertical, sidebar index,
    /// strip x, width, height).
    fn tab_close_ghost_slot(&self, root: &gtk::Box) -> Option<(bool, i32, i32, i32, i32)> {
        if !motion_enabled(&self.storage) {
            return None;
        }
        let parent = root.parent()?;
        let alloc = root.allocation();
        if alloc.width() <= 1 || alloc.height() <= 1 {
            return None; // never allocated (startup/restore): nothing to slide
        }
        let vertical = parent.as_ptr() != self.tab_box.as_ptr() as *mut _;
        let index = parent
            .downcast_ref::<gtk::Container>()
            .map(|c| {
                c.children()
                    .iter()
                    .position(|ch| ch.as_ptr() as usize == root.as_ptr() as usize)
                    .unwrap_or(0) as i32
            })
            .unwrap_or(0);
        Some((vertical, index, alloc.x(), alloc.width(), alloc.height()))
    }

    fn animate_tab_close_ghost(&self, slot: Option<(bool, i32, i32, i32, i32)>) {
        let Some((vertical, index, x0, w0, h0)) = slot else {
            return;
        };
        let ghost = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        let ctx = ghost.style_context();
        ctx.add_class("tab");
        ctx.add_class("motion-ghost");
        ghost.set_opacity(0.45);
        if vertical {
            // Sidebar rows still shrink-close (Box layout, one row).
            ghost.set_size_request(-1, h0);
            ghost.set_hexpand(true);
            self.sidebar_box.pack_start(&ghost, false, false, 0);
            let index = index
                .min(self.sidebar_box.children().len() as i32 - 1)
                .max(0);
            self.sidebar_box.reorder_child(&ghost, index);
        } else {
            // Strip ghost only fades where the pill was; surviving
            // tabs FLIP closed over it in `sync_tab_layout`. No
            // width animation, so no per-frame strip relayout.
            ghost.set_size_request(w0, TAB_STRIP_HEIGHT);
            self.tab_box.put(&ghost, x0, 0);
        }
        ghost.show();
        animate_widget(ghost.upcast_ref(), TAB_CLOSE_MS, move |w, t| {
            w.set_opacity(0.45 * (1.0 - t));
            if vertical {
                w.set_size_request(-1, ((h0 as f64) * (1.0 - t)).round() as i32);
            }
            if t >= 1.0 {
                if let Some(p) = w.parent().and_then(|p| p.downcast::<gtk::Container>().ok()) {
                    p.remove(w);
                }
            }
        });
    }

    pub(super) fn select_tab(&mut self, id: TabId) {
        if !self.tab_uis.contains_key(&id) {
            return;
        }
        self.note_explicit_tab_action();
        // Split: selecting either pane only moves focus (both stay
        // visible, neither engine is backgrounded); selecting any
        // other tab dissolves the split and falls through normally.
        if let Some(pair) = self.visible_split() {
            if pair.contains(id) {
                let now = unix_now();
                let was_asleep = self
                    .tab_uis
                    .get(&id)
                    .is_some_and(|t| t.mode == TabMode::Asleep);
                let _ = self.workspace.focus_split_pane(id);
                self.tabs.select(id, now);
                self.workspace.touch_tab(id, now);
                self.show_active_page();
                self.set_tab_foreground(id);
                if was_asleep {
                    self.wake_tab(id);
                }
                self.focus_page_of(id);
                self.save_session();
                self.sync_chrome();
                self.sync_tab_layout();
                self.animate_tab_switch(id);
                return;
            }
            self.close_split_ui(false);
        }
        let prev = self.tabs.active_id();
        let was_asleep = self
            .tab_uis
            .get(&id)
            .is_some_and(|t| t.mode == TabMode::Asleep);
        if prev == Some(id) && !was_asleep {
            self.workspace.touch_tab(id, unix_now());
            if !self.focus_viewport_tab(id) {
                self.focus_webkit_tab(id);
            }
            self.sync_chrome();
            return;
        }
        let now = unix_now();
        self.tabs.select(id, now);
        self.workspace.touch_tab(id, now);
        if let Some(prev_id) = prev {
            if prev_id != id {
                self.set_tab_background(prev_id);
            }
        }
        self.show_active_page();
        self.set_tab_foreground(id);
        if was_asleep {
            self.wake_tab(id);
        }
        if !self.focus_viewport_tab(id) {
            self.focus_webkit_tab(id);
        }
        self.save_session();
        self.sync_chrome();
        self.sync_tab_layout();
        self.animate_tab_switch(id);
    }

    pub(super) fn set_tab_background(&mut self, id: TabId) {
        let mut cef_uid = None;
        let mut servo_tx = None;
        if let Some(tab) = self.tab_uis.get_mut(&id) {
            if let Some(tx) = &tab.servo_tx {
                servo_tx = Some(tx.clone());
            }
            if let Some(uid) = tab.cef_id {
                cef_uid = Some(uid);
            }
        }
        if let Some(tx) = servo_tx {
            let _ = tx.send(crate::ui::servo_worker::ServoCmd::Active(false));
        }
        if let Some(uid) = cef_uid {
            if self.cef_ready {
                if let Some(cef) = &self.cef {
                    let _ = cef.set_visibility(uid, false);
                }
            } else if let Some(p) = self.cef_pending.iter_mut().find(|p| p.cef_id == uid) {
                p.visible = false;
            }
        }
    }

    pub(super) fn set_tab_foreground(&mut self, id: TabId) {
        let mut cef_uid = None;
        let mut servo_tx = None;
        if let Some(tab) = self.tab_uis.get_mut(&id) {
            if let Some(tx) = &tab.servo_tx {
                servo_tx = Some(tx.clone());
            }
            if let Some(uid) = tab.cef_id {
                cef_uid = Some(uid);
            }
        }
        if let Some(tx) = servo_tx {
            let _ = tx.send(crate::ui::servo_worker::ServoCmd::Active(true));
        }
        if let Some(uid) = cef_uid {
            if self.cef_ready {
                if let Some(cef) = &self.cef {
                    let _ = cef.set_visibility(uid, true);
                    let _ = cef.focus(uid, true);
                }
            } else if let Some(p) = self.cef_pending.iter_mut().find(|p| p.cef_id == uid) {
                p.visible = true;
            }
        }
    }

    /// Move focus into the active page (used after typing an address).
    pub(super) fn focus_page_of(&mut self, id: TabId) {
        if !self.focus_viewport_tab(id) {
            self.focus_webkit_tab(id);
        }
    }

    pub(super) fn close_tab(&mut self, id: TabId) {
        let Some(_) = self.tab_uis.get(&id) else {
            return;
        };
        self.note_explicit_tab_action();
        // Closing either pane dissolves the split first so the
        // survivor's page is back in the stack before teardown.
        if self.visible_split().is_some_and(|pair| pair.contains(id)) {
            self.close_split_ui(false);
        }
        let was_active = self.tabs.active_id() == Some(id);
        // Motion only: remember where the pill sat; the shrinking
        // ghost is inserted after the final sync below.
        let ghost_slot = self
            .tab_uis
            .get(&id)
            .and_then(|t| self.tab_close_ghost_slot(&t.tab_root));
        self.workspace.unregister_tab(id);
        self.release_engine(id);
        if let Some(tab) = self.tab_uis.remove(&id) {
            if let Some(parent) = tab.page.parent() {
                if let Ok(container) = parent.downcast::<gtk::Container>() {
                    container.remove(&tab.page);
                }
            }
            if let Some(parent) = tab.tab_root.parent() {
                if let Ok(container) = parent.downcast::<gtk::Container>() {
                    container.remove(&tab.tab_root);
                }
            }
            // `tab` drops here, releasing WebView / Viewport / labels.
        }
        let now = unix_now();
        let new_active = self.tabs.close(id, now);
        if self.tabs.is_empty() {
            self.open_new_tab("shadow://home".to_string(), true);
            self.animate_tab_close_ghost(ghost_slot);
            return;
        }
        if was_active {
            if let Some(new_id) = new_active {
                let next_asleep = self
                    .tab_uis
                    .get(&new_id)
                    .is_some_and(|t| t.mode == TabMode::Asleep);
                self.show_active_page();
                self.set_tab_foreground(new_id);
                if next_asleep {
                    self.wake_tab(new_id);
                } else {
                    self.focus_page_of(new_id);
                }
            }
        }
        self.maybe_shutdown_idle_cef();
        self.save_session();
        self.sync_chrome();
        self.sync_tab_layout();
        self.animate_tab_close_ghost(ghost_slot);
    }

    pub(super) fn retry_tab(&mut self, id: TabId) {
        let Some(tab) = self.tab_uis.get(&id) else {
            return;
        };
        let url = if tab.url.trim().is_empty() {
            "shadow://home".to_string()
        } else {
            tab.url.clone()
        };
        self.navigate_tab(id, &url);
        self.sync_chrome();
    }

    pub(super) fn set_preference(&mut self, pref: EnginePreference) {
        let Some(id) = self.tabs.active_id() else {
            return;
        };
        let url = {
            let Some(tab) = self.tab_uis.get_mut(&id) else {
                return;
            };
            if tab.preference == pref {
                return;
            }
            tab.preference = pref;
            tab.url.clone()
        };
        if self
            .tab_uis
            .get(&id)
            .is_some_and(|t| t.mode == TabMode::Internal || t.mode == TabMode::Asleep)
        {
            self.toast(format!(
                "Nhân cho tab này: {} (áp dụng khi mở trang web)",
                crate::ui::home::pref_label(pref)
            ));
            self.sync_chrome();
            return;
        }
        let url = if url.trim().is_empty() {
            "shadow://home".to_string()
        } else {
            url
        };
        // Honest warning before an engine switch: form/scroll/ordinary
        // cookies/localStorage travel via snapshot, but HttpOnly login
        // cookies stay in the old engine profile — switching back
        // restores the session, the new engine may look logged out.
        if is_web_url(&url) {
            self.toast(
                "Chuyển nhân: form/cuộn/localStorage được mang theo (cookie không mang theo để tránh hỏng phiên đăng nhập);                  cookie đăng nhập HttpOnly ở lại nhân cũ — quay lại nhân cũ còn                  nguyên phiên, nhân mới có thể trông như chưa đăng nhập",
            );
        }
        self.navigate_tab(id, &url);
        self.sync_chrome();
    }

    // ------------------------------------------------------------- navigation

    /// Stop the tab's current engine resources (view/process) and bump its
    /// sequence so late events from the old engine are ignored.
    pub(super) fn release_engine(&mut self, tab_id: TabId) {
        let mut close_cef: Option<u64> = None;
        let servo_tx;
        {
            let Some(tab) = self.tab_uis.get_mut(&tab_id) else {
                return;
            };
            tab.seq = tab.seq.wrapping_add(1);
            tab.loading = false;
            tab.load_deadline = None;
            servo_tx = tab.servo_tx.take();
            tab.servo_pid = None;
            tab.servo_back = false;
            tab.servo_forward = false;
            if let Some(uid) = tab.cef_id.take() {
                self.cef_tabs.remove(&uid);
                self.cef_pending.retain(|p| p.cef_id != uid);
                close_cef = Some(uid);
            }
            if let Some(view) = tab.webview.take() {
                tab.page.remove(&view);
            }
            if let Some(vp) = tab.viewport.take() {
                tab.page.remove(vp.widget());
            }
            tab.active_engine = None;
        }
        if let Some(tx) = servo_tx {
            let _ = tx.send(crate::ui::servo_worker::ServoCmd::Shutdown);
        }
        if let Some(uid) = close_cef {
            if self.cef_ready {
                if let Some(cef) = &self.cef {
                    let _ = cef.close_tab(uid);
                }
            }
        }
    }

    /// Recompute the chrome back/forward flags: engine-internal
    /// history OR the shell stack. The shell stack is what keeps
    /// Back alive after an engine switch destroys the old view.
    pub(super) fn sync_back_forward(&mut self, tab_id: TabId) {
        if let Some(tab) = self.tab_uis.get_mut(&tab_id) {
            tab.can_back = tab.engine_back || tab.servo_back || tab.history.can_back();
            tab.can_forward = tab.engine_forward || tab.servo_forward || tab.history.can_forward();
        }
    }

    /// True when the tab is showing a live web page whose scroll /
    /// form / cookie state can still be captured before teardown.
    fn tab_has_live_web_page(&self, tab_id: TabId) -> bool {
        self.tab_uis.get(&tab_id).is_some_and(|t| {
            matches!(t.mode, TabMode::WebKit | TabMode::Servo | TabMode::Cef)
                && is_web_url(&t.loaded_url)
        })
    }

    /// Ask the tab's engine to snapshot the live page (scroll, form,
    /// non-HttpOnly cookies). The result lands in
    /// [`Self::snapshot_captured`]; a timeout there guarantees the
    /// waiting navigation/sleep proceeds even if the engine never
    /// answers. Returns false when no capture could be sent.
    fn begin_snapshot_capture(&mut self, tab_id: TabId) -> bool {
        let token = {
            let Some(tab) = self.tab_uis.get_mut(&tab_id) else {
                return false;
            };
            tab.capture_token = tab.capture_token.wrapping_add(1);
            tab.capture_token
        };
        let id = format!("shadow-snapshot:{token}");
        let sent = self.eval_in_tab(tab_id, &id, PageSnapshot::capture_script());
        if sent {
            // Backstop: proceed without a snapshot after 600 ms.
            let weak = self.me.clone();
            gtk::glib::timeout_add_local_once(Duration::from_millis(600), move || {
                super::with_app(&weak, |app| app.snapshot_captured(tab_id, token, None));
            });
        }
        sent
    }

    /// Run JS in the tab's current engine page. WebKit answers via
    /// callback, CEF/Servo via their eval-result events routed by
    /// `id` in `servo_cef`. Returns false when the engine channel
    /// does not exist (yet).
    #[allow(deprecated)] // webkit2gtk 1.1: run_javascript is the available API
    pub(super) fn eval_in_tab(&mut self, tab_id: TabId, id: &str, script: &str) -> bool {
        let Some(tab) = self.tab_uis.get(&tab_id) else {
            return false;
        };
        match tab.mode {
            TabMode::WebKit => {
                let Some(view) = tab.webview.clone() else {
                    return false;
                };
                let weak = self.me.clone();
                let id = id.to_string();
                view.run_javascript(script, None::<&gtk::gio::Cancellable>, move |result| {
                    let text = result.ok().and_then(|r| {
                        r.js_value().map(|v| {
                            use javascriptcore::ValueExt as _;
                            v.to_str().to_string()
                        })
                    });
                    super::with_app(&weak, |app| app.eval_result(tab_id, &id, text.as_deref()));
                });
                true
            }
            TabMode::Cef => {
                if !self.cef_ready {
                    return false;
                }
                match (tab.cef_id, &self.cef) {
                    (Some(uid), Some(cef)) => cef.eval(uid, id, script).is_ok(),
                    _ => false,
                }
            }
            TabMode::Servo => match &tab.servo_tx {
                Some(tx) => tx
                    .send(crate::ui::servo_worker::ServoCmd::Eval {
                        id: id.to_string(),
                        script: script.to_string(),
                    })
                    .is_ok(),
                None => false,
            },
            _ => false,
        }
    }

    /// One eval answer from any engine, routed by id prefix:
    /// `shadow-snapshot:<token>` / `shadow-restore:<token>`.
    pub(super) fn eval_result(&mut self, tab_id: TabId, id: &str, text: Option<&str>) {
        if let Some(token) = id
            .strip_prefix("shadow-snapshot:")
            .and_then(|t| t.parse::<u64>().ok())
        {
            let snapshot = text.and_then(PageSnapshot::from_json_str);
            self.snapshot_captured(tab_id, token, snapshot);
        } else if id.starts_with("shadow-restore:") {
            let injected = text
                .and_then(|t| serde_json::from_str::<serde_json::Value>(t).ok())
                .and_then(|v| v.get("injected").and_then(|n| n.as_u64()))
                .unwrap_or(0);
            self.restore_applied(tab_id, injected);
        }
    }

    /// A pre-teardown snapshot arrived (or timed out with `None`):
    /// stash it for shell back/forward, arm it as the pending
    /// restore when the waiting navigation/sleep returns to the
    /// same URL, then run the waiting continuation.
    pub(super) fn snapshot_captured(
        &mut self,
        tab_id: TabId,
        token: u64,
        snapshot: Option<PageSnapshot>,
    ) {
        let (pending_navigate, pending_sleep) = {
            let Some(tab) = self.tab_uis.get_mut(&tab_id) else {
                return;
            };
            if tab.capture_token != token {
                return; // stale capture; a newer one owns the continuation
            }
            // Consume the token so the timeout and the real answer
            // cannot both run the continuation.
            tab.capture_token = tab.capture_token.wrapping_add(1);
            if let Some(snap) = snapshot {
                tab.history.set_current_scroll(snap.scroll_x, snap.scroll_y);
                let same_target = tab
                    .pending_navigate
                    .as_deref()
                    .is_some_and(|u| u == snap.url)
                    || tab.pending_sleep.is_some();
                tab.snapshots.insert(snap.url.clone(), snap.clone());
                if tab.snapshots.len() > 50 {
                    // Bound memory: drop arbitrary old entries.
                    let excess = tab.snapshots.len() - 50;
                    let keys: Vec<String> = tab.snapshots.keys().take(excess).cloned().collect();
                    for key in keys {
                        tab.snapshots.remove(&key);
                    }
                }
                if same_target {
                    tab.pending_restore = Some(snap);
                    tab.restore_reload_done = false;
                    tab.restore_in_flight = false;
                }
            }
            (tab.pending_navigate.take(), tab.pending_sleep.take())
        };
        self.sync_back_forward(tab_id);
        if let Some(url) = pending_navigate {
            self.navigate_tab_now(tab_id, &url);
        } else if let Some(notify) = pending_sleep {
            self.sleep_tab_inner(tab_id, notify, true);
        }
    }

    /// After a page loads, restore the pending snapshot into it
    /// (cookies first — if any were injected the page reloads once
    /// so the server sees them, then form/scroll restore runs).
    pub(super) fn apply_pending_restore(
        &mut self,
        tab_id: TabId,
        engine: EngineKind,
        loaded_url: &str,
    ) {
        let script = {
            let Some(tab) = self.tab_uis.get_mut(&tab_id) else {
                return;
            };
            if tab.restore_in_flight {
                return;
            }
            let Some(snap) = tab.pending_restore.clone() else {
                return;
            };
            // Cookies may only be injected on their own origin;
            // form/scroll only on the exact URL they came from.
            let same_origin = host_of(&snap.url) == host_of(loaded_url)
                && snap.url.split(':').next() == loaded_url.split(':').next();
            if !same_origin {
                tab.pending_restore = None;
                tab.restore_reload_done = false;
                return;
            }
            let mut snap = snap;
            if snap.url != loaded_url {
                snap.form.clear();
                snap.scroll_x = 0.0;
                snap.scroll_y = 0.0;
            }
            let script = snap.restore_script(
                !tab.restore_reload_done && !shadow_core::engine::is_sensitive_auth_url(&tab.url),
            );
            tab.pending_restore = Some(snap);
            tab.restore_in_flight = true;
            script
        };
        let _ = engine;
        let token = self
            .tab_uis
            .get(&tab_id)
            .map(|t| t.capture_token)
            .unwrap_or(0);
        if !self.eval_in_tab(tab_id, &format!("shadow-restore:{token}"), &script) {
            if let Some(tab) = self.tab_uis.get_mut(&tab_id) {
                tab.restore_in_flight = false;
            }
        }
    }

    fn restore_applied(&mut self, tab_id: TabId, injected: u64) {
        let reload = {
            let Some(tab) = self.tab_uis.get_mut(&tab_id) else {
                return;
            };
            if !tab.restore_in_flight {
                return;
            }
            tab.restore_in_flight = false;
            if injected > 0 && !tab.restore_reload_done {
                // Cookies were injected after load; reload once so
                // the server sees them, keeping the snapshot for the
                // form/scroll pass on the reloaded page.
                tab.restore_reload_done = true;
                if let Some(snap) = &mut tab.pending_restore {
                    snap.cookies.clear();
                }
                true
            } else {
                tab.pending_restore = None;
                tab.restore_reload_done = false;
                false
            }
        };
        if reload {
            self.reload_tab_engine(tab_id);
        }
    }

    /// Reload the tab's current engine in place (no teardown).
    fn reload_tab_engine(&mut self, tab_id: TabId) {
        let Some(tab) = self.tab_uis.get(&tab_id) else {
            return;
        };
        match tab.mode {
            TabMode::WebKit => {
                if let Some(view) = tab.webview.clone() {
                    view.reload();
                }
            }
            TabMode::Cef => {
                if self.cef_ready {
                    if let (Some(uid), Some(cef)) = (tab.cef_id, &self.cef) {
                        let _ = cef.reload(uid);
                    }
                }
            }
            TabMode::Servo => {
                if let Some(tx) = &tab.servo_tx {
                    let _ = tx.send(crate::ui::servo_worker::ServoCmd::Reload);
                }
            }
            _ => {}
        }
    }

    /// Shell-history Back/Forward: used when the current engine has
    /// no internal history in that direction (fresh view after an
    /// engine switch, sleep/wake or restart). Restores the target
    /// entry's scroll/form snapshot when one was captured.
    pub(super) fn shell_history_go(&mut self, tab_id: TabId, forward: bool) -> bool {
        let target = {
            let Some(tab) = self.tab_uis.get_mut(&tab_id) else {
                return false;
            };
            let entry = if forward {
                tab.history.forward_target()
            } else {
                tab.history.back_target()
            };
            let Some(entry) = entry.cloned() else {
                return false;
            };
            tab.pending_restore = Some(tab.snapshots.get(&entry.url).cloned().unwrap_or_else(
                || PageSnapshot {
                    url: entry.url.clone(),
                    scroll_x: entry.scroll_x,
                    scroll_y: entry.scroll_y,
                    form: Vec::new(),
                    cookies: String::new(),
                    local_storage: Vec::new(),
                    session_storage: Vec::new(),
                },
            ));
            tab.restore_reload_done = false;
            tab.restore_in_flight = false;
            entry.url
        };
        self.navigate_tab(tab_id, &target);
        true
    }

    pub(super) fn navigate_tab(&mut self, tab_id: TabId, raw_url: &str) {
        if self.shutting_down || !self.tab_uis.contains_key(&tab_id) {
            return;
        }
        let url = raw_url.trim().to_string();
        // Leaving a live web page (engine switch, typed navigation,
        // shell back/forward, retry): snapshot scroll/form/cookies
        // first so nothing the user typed or scrolled is lost when
        // the engine view is destroyed. The navigation itself runs
        // from `snapshot_captured` (600 ms timeout backstop).
        if self.tab_has_live_web_page(tab_id) {
            let already_waiting = self
                .tab_uis
                .get(&tab_id)
                .is_some_and(|t| t.pending_navigate.is_some());
            if already_waiting {
                // Newer target wins; the in-flight capture continues.
                if let Some(tab) = self.tab_uis.get_mut(&tab_id) {
                    tab.pending_navigate = Some(url);
                }
                return;
            }
            if self.begin_snapshot_capture(tab_id) {
                if let Some(tab) = self.tab_uis.get_mut(&tab_id) {
                    tab.pending_navigate = Some(url);
                }
                return;
            }
        }
        self.navigate_tab_now(tab_id, &url);
    }

    fn navigate_tab_now(&mut self, tab_id: TabId, raw_url: &str) {
        if self.shutting_down || !self.tab_uis.contains_key(&tab_id) {
            return;
        }
        let url = raw_url.trim().to_string();
        if std::env::var_os("SHADOW_DEBUG").is_some() {
            eprintln!("[dbg] navigate_tab id={tab_id} url={url:?}");
        }
        if is_internal_url(&url) {
            self.release_engine(tab_id);
            self.navigate_internal(tab_id, &url);
            self.save_session();
            self.sync_chrome();
            return;
        }
        self.release_engine(tab_id);

        let preference = self
            .tab_uis
            .get(&tab_id)
            .map(|t| t.preference)
            .unwrap_or(EnginePreference::Auto);
        let now = unix_now();
        let host = host_of(&url);
        let health = host
            .as_deref()
            .and_then(|h| self.storage.load_host_health(h).ok().flatten());
        let plan = plan_url(
            &url,
            preference,
            self.settings.extensions_enabled,
            health.as_ref(),
            now,
        );
        if plan.servo_auth_warning {
            self.toast("⚠ Ép Servo trang đăng nhập: có thể lỗi cookie/mất phiên");
        }
        let mut candidates = Vec::new();
        if std::env::var_os("SHADOW_DEBUG").is_some() {
            eprintln!(
                "[dbg] plan host={host:?} cands={:?} reason={}",
                plan.candidates, plan.reason
            );
        }
        let mut skipped: Vec<(EngineKind, String)> = Vec::new();
        for cand in &plan.candidates {
            if self.engine_available(*cand) {
                candidates.push(*cand);
            } else {
                skipped.push((*cand, self.unavailable_reason(*cand)));
            }
        }
        // Inside a split only WebKitGTK may render (Servo/CEF viewport
        // sizing assumes the full content area). If WebKit is not even
        // a candidate (extensions force CEF, WebKit unavailable), the
        // split dissolves and the page loads full-width as usual.
        let mut plan_reason = plan.reason.clone();
        if self
            .visible_split()
            .is_some_and(|pair| pair.contains(tab_id))
        {
            if candidates.contains(&EngineKind::WebKit) {
                candidates.retain(|e| *e == EngineKind::WebKit);
                plan_reason.push_str(" · split: chỉ WebKitGTK/nội bộ cho an toàn");
            } else {
                self.close_split_ui(false);
                self.toast("Trang này cần nhân khác WebKitGTK — đã đóng split để mở toàn màn hình");
            }
        }
        self.tabs.update_meta(tab_id, Some(&url), Some("Đang tải…"));
        {
            let Some(tab) = self.tab_uis.get_mut(&tab_id) else {
                return;
            };
            tab.url = url.clone();
            tab.loaded_url.clear();
            tab.title = "Đang tải…".to_string();
            tab.plan_reason = plan_reason;
            tab.candidates = candidates;
            tab.next_candidate = 0;
            tab.failed_tries = skipped;
            tab.engine_back = false;
            tab.engine_forward = false;
            tab.can_back = tab.history.can_back();
            tab.can_forward = tab.history.can_forward();
            tab.mode = TabMode::Loading;
            tab.internal_scroll.set_visible(false);
        }
        if std::env::var_os("SHADOW_DEBUG").is_some() {
            eprintln!(
                "[dbg] candidates={:?} failed_tries={:?}",
                self.tab_uis.get(&tab_id).map(|t| t.candidates.clone()),
                self.tab_uis.get(&tab_id).map(|t| t.failed_tries.clone())
            );
        }
        self.refresh_tab_chrome(tab_id);
        self.show_active_page();
        self.advance_fallback(tab_id);
        self.save_session();
        self.sync_chrome();
    }

    fn navigate_internal(&mut self, tab_id: TabId, url: &str) {
        let blank = url == "about:blank";
        let gpu_page = url == "shadow://gpu";
        let settings_page = url == "shadow://settings";
        if !blank && !gpu_page && !settings_page && url != "shadow://home" {
            self.toast(format!(
                "Không có trang nội bộ {url} — có shadow://home, shadow://gpu, shadow://settings"
            ));
        }
        let title = if blank {
            "Trang trống"
        } else if gpu_page {
            "Chẩn đoán GPU"
        } else if settings_page {
            "Cài đặt"
        } else {
            "Trang chủ"
        };
        self.tabs.update_meta(tab_id, Some(url), Some(title));
        let data = if blank {
            None
        } else {
            Some(self.build_home_data())
        };
        let weak = self.me.clone();
        {
            let Some(tab) = self.tab_uis.get_mut(&tab_id) else {
                return;
            };
            tab.url = url.to_string();
            tab.loaded_url = url.to_string();
            tab.title = title.to_string();
            tab.mode = TabMode::Internal;
            tab.active_engine = None;
            tab.loading = false;
            tab.load_deadline = None;
            tab.candidates.clear();
            tab.next_candidate = 0;
            tab.failed_tries.clear();
            tab.plan_reason = "trang nội bộ của Trivane".to_string();
            // Internal pages are shell-history entries too, so Back
            // from a web page can return home and Forward come back.
            tab.history.visit(url, title);
            tab.engine_back = false;
            tab.engine_forward = false;
            tab.can_back = tab.history.can_back();
            tab.can_forward = tab.history.can_forward();
            tab.internal_scroll.set_visible(true);
            tab.internal_scroll.set_valign(gtk::Align::Fill);
            tab.internal_box.set_valign(gtk::Align::Fill);
            if gpu_page {
                populate_gpu_page(&tab.internal_box);
            } else if settings_page {
                populate_settings_link_page(&weak, &tab.internal_box);
            } else if let Some(data) = &data {
                home::populate_home(&weak, &tab.internal_box, data, tab_id);
            } else {
                home::populate_blank(&tab.internal_box);
                tab.internal_box.show_all();
            }
        }
        self.refresh_tab_chrome(tab_id);
        self.show_active_page();
        self.maybe_shutdown_idle_cef();
    }

    /// Start the next candidate engine for a tab, or show the failure page
    /// when every candidate has been tried.
    pub(super) fn advance_fallback(&mut self, tab_id: TabId) {
        loop {
            let next = {
                let Some(tab) = self.tab_uis.get_mut(&tab_id) else {
                    return;
                };
                if tab.next_candidate < tab.candidates.len() && tab.mode == TabMode::Loading {
                    let e = tab.candidates[tab.next_candidate];
                    tab.next_candidate += 1;
                    Some((e, tab.url.clone()))
                } else {
                    None
                }
            };
            let Some((engine, url)) = next else {
                if self
                    .tab_uis
                    .get(&tab_id)
                    .is_some_and(|t| t.mode == TabMode::Loading)
                {
                    self.show_failure_page(tab_id);
                }
                return;
            };
            match self.start_engine(tab_id, engine, &url) {
                Ok(()) => {
                    let note = self
                        .tab_uis
                        .get(&tab_id)
                        .and_then(|t| t.failed_tries.last().cloned());
                    if let Some((failed, msg)) = note {
                        self.toast(format!(
                            "{} lỗi ({}) — tự chuyển sang {}",
                            failed.short_name(),
                            truncate_chars(&msg, 80),
                            engine.short_name()
                        ));
                    }
                    self.sync_chrome();
                    return;
                }
                Err((kind, msg)) => {
                    self.record_failure(tab_id, engine, kind, msg);
                }
            }
        }
    }

    /// Configure a tab for a new engine attempt, then start the engine.
    /// Returns a synchronous failure `(kind, message)` for engines that fail
    /// before any asynchronous event can be produced (e.g. CEF spawn error).
    pub(super) fn start_engine(
        &mut self,
        tab_id: TabId,
        engine: EngineKind,
        url: &str,
    ) -> Result<(), (FailureKind, String)> {
        let timeout = self.settings.load_timeout_secs.max(1);
        let extra = match engine {
            EngineKind::Servo => 22,
            EngineKind::WebKit => 4,
            EngineKind::Chromium => 12,
        };
        let seq = {
            let Some(tab) = self.tab_uis.get_mut(&tab_id) else {
                return Err((FailureKind::Other, "tab đã đóng".to_string()));
            };
            tab.seq = tab.seq.wrapping_add(1);
            let seq = tab.seq;
            tab.mode = TabMode::Loading;
            tab.active_engine = Some(engine);
            tab.loading = true;
            tab.load_deadline = Some(Instant::now() + Duration::from_secs(timeout + extra));
            tab.internal_scroll.set_visible(false);
            tab.engine_back = false;
            tab.engine_forward = false;
            tab.can_back = tab.history.can_back();
            tab.can_forward = tab.history.can_forward();
            seq
        };
        self.refresh_tab_chrome(tab_id);
        match engine {
            EngineKind::Servo => self.start_servo(tab_id, seq, url, timeout),
            EngineKind::WebKit => self.start_webkit(tab_id, seq, url),
            EngineKind::Chromium => self.start_cef(tab_id, seq, url),
        }
    }

    fn show_failure_page(&mut self, tab_id: TabId) {
        let title = "Không mở được trang".to_string();
        self.tabs.update_meta(tab_id, None, Some(&title));
        let weak = self.me.clone();
        {
            let Some(tab) = self.tab_uis.get_mut(&tab_id) else {
                return;
            };
            tab.mode = TabMode::Failed;
            tab.active_engine = None;
            tab.loading = false;
            tab.load_deadline = None;
            tab.title = title.clone();
            tab.internal_scroll.set_visible(true);
            tab.internal_scroll.set_valign(gtk::Align::Fill);
            tab.internal_box.set_valign(gtk::Align::Fill);
            home::populate_error(
                &weak,
                &tab.internal_box,
                tab_id,
                &tab.url,
                &tab.failed_tries,
                &tab.plan_reason,
            );
        }
        self.refresh_tab_chrome(tab_id);
        self.show_active_page();
        self.maybe_shutdown_idle_cef();
        self.sync_chrome();
    }

    // --------------------------------------------------------- failure / health

    pub(super) fn handle_engine_failure(
        &mut self,
        tab_id: TabId,
        seq: u64,
        engine: EngineKind,
        kind: FailureKind,
        message: String,
    ) {
        let matches = self.tab_uis.get(&tab_id).is_some_and(|t| {
            t.seq == seq
                && t.active_engine == Some(engine)
                && matches!(
                    t.mode,
                    TabMode::Loading | TabMode::WebKit | TabMode::Servo | TabMode::Cef
                )
        });
        if !matches || self.shutting_down {
            return;
        }
        self.record_failure(tab_id, engine, kind, message);
        self.release_engine(tab_id);
        // Keep the tab logically in Loading so advance_fallback continues.
        if let Some(tab) = self.tab_uis.get_mut(&tab_id) {
            if tab.mode != TabMode::Loading {
                tab.mode = TabMode::Loading;
            }
        }
        self.advance_fallback(tab_id);
        self.maybe_shutdown_idle_cef();
    }

    fn record_failure(
        &mut self,
        tab_id: TabId,
        engine: EngineKind,
        kind: FailureKind,
        message: String,
    ) {
        let url = {
            let Some(tab) = self.tab_uis.get_mut(&tab_id) else {
                return;
            };
            let text = if message.trim().is_empty() {
                kind.label().to_string()
            } else {
                format!("{}: {}", kind.label(), message)
            };
            tab.failed_tries.push((engine, text));
            tab.loading = false;
            tab.load_deadline = None;
            tab.url.clone()
        };
        if let Some(host) = host_of(&url) {
            let now = unix_now();
            let mut health = self
                .storage
                .load_host_health(&host)
                .ok()
                .flatten()
                .unwrap_or_else(|| HostHealth::new(&host));
            health.record_failure(engine, now);
            let _ = self.storage.save_host_health(&health);
        }
        self.refresh_tab_chrome(tab_id);
    }

    /// Called when an engine reports that a page finished loading. Handles the
    /// initial load (Loading -> engine mode) as well as later in-tab
    /// navigations.
    pub(super) fn on_engine_loaded(
        &mut self,
        tab_id: TabId,
        seq: u64,
        engine: EngineKind,
        url: &str,
        title: &str,
    ) {
        let expected_mode = match engine {
            EngineKind::WebKit => TabMode::WebKit,
            EngineKind::Servo => TabMode::Servo,
            EngineKind::Chromium => TabMode::Cef,
        };
        let (was_initial, final_url, final_title, prev_loaded, url_changed) = {
            let Some(tab) = self.tab_uis.get_mut(&tab_id) else {
                return;
            };
            if tab.seq != seq || tab.active_engine != Some(engine) {
                return;
            }
            if tab.mode != TabMode::Loading && tab.mode != expected_mode {
                return;
            }
            let was_initial = tab.mode == TabMode::Loading;
            let final_url = if url.trim().is_empty() {
                if tab.loaded_url.is_empty() {
                    tab.url.clone()
                } else {
                    tab.loaded_url.clone()
                }
            } else {
                url.trim().to_string()
            };
            let final_title = if title.trim().is_empty() || title.trim() == "Đang tải…" {
                title_from_url(&final_url)
            } else {
                title.trim().to_string()
            };
            let prev_loaded = tab.loaded_url.clone();
            let url_changed = final_url != prev_loaded;
            tab.mode = expected_mode;
            tab.loading = false;
            tab.load_deadline = None;
            tab.url = final_url.clone();
            tab.loaded_url = final_url.clone();
            tab.title = final_title.clone();
            (
                was_initial,
                final_url,
                final_title,
                prev_loaded,
                url_changed,
            )
        };
        let _ = prev_loaded;
        // Auth guard: a Servo tab that redirects/clicks into a sensitive
        // login page (e.g. Google CookieMismatch) must not stay on Servo
        // in Auto — reload it on Chromium/WebKit before any session is
        // created/lost there. Explicit Servo force only gets a warning.
        if engine == EngineKind::Servo && is_sensitive_auth_url(&final_url) {
            let pref = self
                .tab_uis
                .get(&tab_id)
                .map(|t| t.preference)
                .unwrap_or(EnginePreference::Auto);
            if pref == EnginePreference::Auto {
                self.toast(
                    "Trang đăng nhập nhạy cảm: tự chuyển khỏi Servo sang                      Chromium/WebKit để giữ cookie/phiên đăng nhập",
                );
                self.navigate_tab(tab_id, &final_url);
                return;
            }
            if url_changed {
                self.toast(
                    "⚠ Servo trên trang đăng nhập: cookie/đăng nhập có thể lỗi                      (CookieMismatch, mất phiên) — nên dùng Chromium/WebKit",
                );
            }
        }
        self.tabs
            .update_meta(tab_id, Some(&final_url), Some(&final_title));

        let now = unix_now();
        let should_record = !self.private && is_web_url(&final_url) && (was_initial || url_changed);
        if should_record {
            let _ = self.storage.record_visit(&final_url, &final_title, now);
            if let Some(host) = host_of(&final_url) {
                let mut health = self
                    .storage
                    .load_host_health(&host)
                    .ok()
                    .flatten()
                    .unwrap_or_else(|| HostHealth::new(&host));
                health.record_success(engine, now);
                let _ = self.storage.save_host_health(&health);
            }
        }
        // Shell history stack: every settled load is a visit (link
        // clicks, engine back/forward, typed navigation, engine
        // switch reload). `visit` recognises back/forward moves and
        // reloads, so the stack stays a faithful session history
        // that survives the engine view being destroyed.
        if is_web_url(&final_url) {
            if let Some(tab) = self.tab_uis.get_mut(&tab_id) {
                tab.history.visit(&final_url, &final_title);
            }
            self.sync_back_forward(tab_id);
            // Restore scroll/form/carried cookies captured before
            // the previous engine view was torn down.
            self.apply_pending_restore(tab_id, engine, &final_url);
        }
        self.refresh_tab_chrome(tab_id);
        self.save_session();
        self.sync_chrome();
    }

    /// Live URL/title update (no history recording).
    pub(super) fn update_meta_live(
        &mut self,
        tab_id: TabId,
        seq: u64,
        engine: EngineKind,
        url: Option<&str>,
        title: Option<&str>,
    ) {
        let (new_url, new_title) = {
            let Some(tab) = self.tab_uis.get_mut(&tab_id) else {
                return;
            };
            if tab.seq != seq || tab.active_engine != Some(engine) {
                return;
            }
            let mut changed = false;
            if let Some(u) = url.filter(|u| !u.trim().is_empty()) {
                if u != tab.url {
                    tab.url = u.to_string();
                    if tab.mode == TabMode::Loading {
                        self.tabs.update_meta(tab_id, Some(u), None);
                    }
                    changed = true;
                }
            }
            if let Some(t) = title.filter(|t| !t.trim().is_empty()) {
                if t != tab.title {
                    tab.title = t.to_string();
                    changed = true;
                }
            }
            if !changed {
                return;
            }
            (tab.url.clone(), tab.title.clone())
        };
        // Only persist the title live; URL is persisted once the load commits.
        // Mark the session dirty instead of writing on every title tick;
        // the 1s UI tick flushes it.
        let _ = new_url;
        self.session_dirty = true;
        self.tabs.update_meta(tab_id, None, Some(&new_title));
        self.refresh_tab_chrome(tab_id);
        self.sync_chrome();
    }

    // --------------------------------------------------------- session restore

    /// Persist the current tab set (order, URL, title, pinned, active)
    /// plus the workspace snapshot, in one storage transaction. Called
    /// on every tab-set/navigation change and on clean shutdown;
    /// title-only churn goes through `session_dirty`.
    ///
    /// Index invariant: only restorable tabs are persisted, and the
    /// session snapshot and the workspace snapshot are both built from
    /// that same `kept` list in the same order — workspace tab
    /// positions index into the saved session, so the pair can never
    /// drift apart when `TabManager::restore` drops a
    /// `javascript:`/`data:`/empty-URL tab. Such tabs stay alive for
    /// the current session; they just do not survive a restart (the
    /// same visible behaviour as before, with the filtering moved to
    /// write time). No-op when nothing restorable exists, so a failed
    /// startup cannot wipe the previously saved pair.
    ///
    /// Guard: while `workspace_restored` is false (saved session not
    /// yet restored successfully and no explicit user tab action), the
    /// flat session is written alone and the stored workspace key is
    /// left untouched. `None` is never passed to
    /// `save_session_with_workspace` here — that would delete the
    /// stored snapshot.
    pub(super) fn save_session(&mut self) {
        // Private window: session/history never persist, not even
        // into the throwaway profile.
        if self.private {
            return;
        }
        if self.tabs.is_empty() || self.tab_uis.is_empty() {
            return;
        }
        // Placement complete and PinKind synced from the manager
        // (Essential kept while pinned) before snapshotting.
        self.reconcile_workspace();
        let active_id = self.tabs.active_id();
        let mut kept_ids: Vec<TabId> = Vec::new();
        let mut kept_tabs: Vec<SessionTab> = Vec::new();
        let mut kept_mask: Vec<bool> = Vec::new();
        let mut active_pos: Option<usize> = None;
        for (i, state) in self.tabs.tabs().iter().enumerate() {
            if active_id == Some(state.id) {
                active_pos = Some(i);
            }
            // The UI copy is fresher than the manager during
            // loads/redirects; freshen first, then filter.
            let mut url = state.url.clone();
            let mut title = state.title.clone();
            if let Some(ui) = self.tab_uis.get(&state.id) {
                if !ui.url.trim().is_empty() {
                    url = ui.url.clone();
                }
                let ui_title = ui.title.trim();
                if !ui_title.is_empty() && ui_title != "Đang tải…" {
                    title = ui.title.clone();
                } else if title.trim().is_empty() || title == "Đang tải…" {
                    title = title_from_url(&url);
                }
            }
            let kept = SessionSnapshot::is_restorable_url(&url);
            kept_mask.push(kept);
            if kept {
                kept_ids.push(state.id);
                // Engine preference + shell history persist with the
                // tab, so restart returns it to the engine where the
                // user is logged in, Back stack intact.
                let (preference, history, history_index) = self
                    .tab_uis
                    .get(&state.id)
                    .map(|ui| {
                        (
                            ui.preference.as_str().to_string(),
                            ui.history.entries().to_vec(),
                            ui.history.index().unwrap_or(0),
                        )
                    })
                    .unwrap_or_default();
                kept_tabs.push(SessionTab {
                    url,
                    title,
                    pinned: state.pinned,
                    preference,
                    history,
                    history_index,
                });
            }
        }
        if kept_tabs.is_empty() {
            return;
        }
        // Active tab filtered out → nearest kept neighbour becomes the
        // saved active tab (session stays the authority on active).
        let active_index = active_pos
            .and_then(|pos| nearest_kept_index(&kept_mask, pos))
            .unwrap_or(0);
        let snapshot = SessionSnapshot {
            tabs: kept_tabs,
            active_index,
            saved_at: unix_now(),
        };
        let result = if self.workspace_restored {
            let ws_snapshot = self
                .workspace
                .to_snapshot(&kept_ids, kept_ids.get(active_index).copied());
            self.storage
                .save_session_with_workspace(&snapshot, Some(&ws_snapshot))
        } else {
            self.storage.save_session(&snapshot)
        };
        match result {
            Ok(()) => self.session_dirty = false,
            Err(e) => {
                eprintln!("[session] không lưu được phiên: {e}");
                // Keep dirty so the tick retries (with backoff, so a
                // persistently failing disk is not hammered + logged
                // every tick — see `session_retry_at` in `tick`).
                self.session_dirty = true;
            }
        }
    }

    /// Rebuild tabs + workspace from the session/workspace snapshots
    /// loaded at startup. Background tabs return asleep with only
    /// their placeholder rendered — no engine is spawned for them.
    /// When `spawn_active` is true the previously active tab loads
    /// immediately (the single renderer restore may spawn); otherwise
    /// it also stays asleep and the caller opens another tab.
    /// Returns false when there is nothing restorable; the workspace
    /// guard then stays up so the stored spaces/groups survive.
    pub(super) fn restore_session(&mut self, spawn_active: bool) -> bool {
        if self.shutting_down || !self.tab_uis.is_empty() {
            return false;
        }
        let Some(snapshot) = self.pending_session.take() else {
            // No saved session: an orphan workspace snapshot has no
            // tabs to attach to; the guard is already up (fresh
            // profile semantics) and the first pair save replaces it.
            self.pending_workspace.take();
            return false;
        };
        // Which saved positions survive `TabManager::restore`'s
        // restorable-URL filter — the workspace snapshot indexes the
        // *saved* order, so it must be reindexed onto the kept order
        // before `from_snapshot`, or every placement after a dropped
        // tab shifts onto its neighbour.
        let kept_mask: Vec<bool> = snapshot
            .tabs
            .iter()
            .map(|t| SessionSnapshot::is_restorable_url(&t.url))
            .collect();
        let policy = SleepPolicy::new(
            self.settings.tab_sleep_secs,
            self.settings.max_awake_background,
        );
        self.tabs = shadow_core::tab::TabManager::restore(&snapshot, policy, unix_now());
        if self.tabs.is_empty() {
            // Saved session existed but nothing restorable: keep the
            // guard up; build_ui's fallback home tab + save must not
            // replace the stored workspace with a default one.
            self.pending_workspace.take();
            return false;
        }
        let restored_ids: Vec<TabId> = self.tabs.tabs().iter().map(|t| t.id).collect();
        let session_pins: Vec<(TabId, bool)> =
            self.tabs.tabs().iter().map(|t| (t.id, t.pinned)).collect();

        // Workspace first, before any tab UI exists, so the reverse
        // pin sync below settles `TabState::pinned` before the first
        // `reconcile_workspace` could demote a restored Essential
        // whose session pin was stale.
        let mut workspace_ok = false;
        match self.pending_workspace.take() {
            Some(mut ws_snapshot) => {
                remap_snapshot_indices(&mut ws_snapshot, &kept_mask);
                match Workspace::from_snapshot(&ws_snapshot, &restored_ids) {
                    Ok(ws) => {
                        self.workspace = ws;
                        workspace_ok = true;
                    }
                    Err(e) => {
                        // Practically unreachable (storage already
                        // falls back on corrupt/future versions); never
                        // fail restore over it — flat registration,
                        // guard stays up until an explicit user action.
                        eprintln!("[session] không khôi phục được workspace: {e}");
                        self.workspace = Workspace::new();
                    }
                }
            }
            None => {
                // Saved session but no workspace snapshot: the load
                // failed at startup (storage synthesises a legacy
                // snapshot otherwise). Flat-register; guard stays up
                // so we do not overwrite a workspace we never read.
                self.workspace = Workspace::new();
            }
        }
        // Tabs missing from the snapshot (or every tab, on the flat
        // fallback) land in the active space with their session pin.
        for (id, pinned) in &session_pins {
            if !self.workspace.is_registered(*id) {
                self.workspace_register(*id, *pinned, unix_now());
            }
        }
        if workspace_ok {
            // Workspace is the source of truth for pin kind after
            // restore: mirror it back into the manager (Essential ⇒
            // pinned, stale session pin without placement ⇒ unpinned).
            for id in &restored_ids {
                if let Some(p) = self.workspace.placement(*id) {
                    let pinned = p.pin.is_pinned();
                    self.tabs.set_pinned(*id, pinned);
                }
            }
            self.workspace_restored = true;
        }

        let states: Vec<(TabId, String, String, bool)> = self
            .tabs
            .tabs()
            .iter()
            .map(|t| (t.id, t.url.clone(), t.title.clone(), t.is_asleep()))
            .collect();
        let active = self.tabs.active_id();
        // Saved per-tab profile state, aligned with the restored tab
        // order (both are the restorable-filtered session order).
        let saved_profiles: Vec<(String, Vec<shadow_core::tab::HistoryEntry>, usize)> = snapshot
            .tabs
            .iter()
            .filter(|t| SessionSnapshot::is_restorable_url(&t.url))
            .map(|t| (t.preference.clone(), t.history.clone(), t.history_index))
            .collect();
        for (pos, (id, url, title, asleep)) in states.iter().enumerate() {
            let title = if title.trim().is_empty() {
                title_from_url(url)
            } else {
                title.clone()
            };
            let ui = self.build_tab_ui(*id, url, &title);
            self.stack.add_named(&ui.page, &format!("tab-{id}"));
            self.tab_uis.insert(*id, ui);
            if let Some((preference, history, history_index)) = saved_profiles.get(pos) {
                if let Some(tab) = self.tab_uis.get_mut(id) {
                    if let Some(pref) = EnginePreference::parse(preference) {
                        tab.preference = pref;
                    }
                    tab.history =
                        shadow_core::tab::TabHistory::from_parts(history.clone(), *history_index);
                    // Restore the reading position on first load.
                    if let Some(current) = tab.history.current().cloned() {
                        if current.url == *url && (current.scroll_x > 0.0 || current.scroll_y > 0.0)
                        {
                            tab.pending_restore = Some(PageSnapshot {
                                url: current.url,
                                scroll_x: current.scroll_x,
                                scroll_y: current.scroll_y,
                                form: Vec::new(),
                                cookies: String::new(),
                                local_storage: Vec::new(),
                                session_storage: Vec::new(),
                            });
                        }
                    }
                    tab.can_back = tab.history.can_back();
                    tab.can_forward = tab.history.can_forward();
                }
            }
            if let Some(page) = self.tab_uis.get(id).map(|t| t.page.clone()) {
                page.show_all();
            }
            if *asleep || !spawn_active {
                self.render_asleep_page(*id);
            }
        }
        self.show_active_page();
        if let Some(id) = active {
            self.workspace.touch_tab(id, unix_now());
        }
        self.restore_workspace_split(spawn_active);
        if spawn_active {
            if let Some(id) = active {
                let url = self
                    .tab_uis
                    .get(&id)
                    .map(|t| t.url.clone())
                    .unwrap_or_else(|| "shadow://home".to_string());
                self.navigate_tab(id, &url);
            }
        }
        self.sync_chrome();
        self.sync_tab_layout();
        true
    }

    /// Rebuild the visible split pane from a restored workspace pair,
    /// or drop restored pairs that cannot be shown. Only a pair
    /// containing the active tab with both panes split-eligible
    /// (internal/WebKit) is mounted — a snapshot split with a
    /// background asleep tab never spawns a second renderer at
    /// startup. The pair itself already lives in the workspace (with
    /// its saved ratio/layout), so this only reparents the secondary
    /// page; `create_split_pair` would reject it as already-split and
    /// reset the ratio. Dropped pairs are persisted as dropped by the
    /// caller's post-restore `save_session`.
    fn restore_workspace_split(&mut self, spawn_active: bool) {
        let pairs = self.workspace.splits().to_vec();
        if pairs.is_empty() {
            return;
        }
        let active = self.tabs.active_id();
        let candidate = if spawn_active {
            pairs.iter().copied().find(|pair| {
                active.is_some_and(|a| pair.contains(a))
                    && self.split_eligible(pair.primary)
                    && self.split_eligible(pair.secondary)
            })
        } else {
            None
        };
        for pair in &pairs {
            if Some(*pair) != candidate {
                self.workspace.close_split(pair.primary);
            }
        }
        let Some(pair) = candidate else {
            return;
        };
        let Some(page) = self.tab_uis.get(&pair.secondary).map(|t| t.page.clone()) else {
            self.workspace.close_split(pair.primary);
            return;
        };
        if let Some(parent) = page.parent() {
            if let Ok(container) = parent.downcast::<gtk::Container>() {
                container.remove(&page);
            }
        }
        page.set_hexpand(true);
        page.set_vexpand(true);
        self.split_secondary_host.pack_start(&page, true, true, 0);
        self.split_primary_header.set_visible(true);
        self.split_primary_header.show_all();
        self.split_secondary_header.set_visible(true);
        self.split_secondary_host.set_visible(true);
        page.show_all();
        self.split_secondary_host.show_all();
        // Saved divider ratio, deferred to idle like `create_split_pair`
        // (the paned has no real allocation yet at startup).
        let ratio_permille = pair.ratio_permille;
        let weak = self.me.clone();
        gtk::glib::idle_add_local_once(move || {
            if let Some(rc) = weak.upgrade() {
                if let Ok(mut app) = rc.try_borrow_mut() {
                    if app.visible_split().is_some() {
                        let width = app.split_paned.allocated_width();
                        if width >= 400 {
                            app.split_syncing = true;
                            app.split_paned
                                .set_position(width * ratio_permille as i32 / 1000);
                            app.split_syncing = false;
                        }
                    }
                }
            }
        });
        self.show_active_page();
        // The visible non-active pane: wake it only when it is an
        // internal page (no renderer spawn); an eligible WebKit pane
        // is already awake by construction at restore time.
        let other = if active == Some(pair.primary) {
            pair.secondary
        } else {
            pair.primary
        };
        let other_url = self.tab_uis.get(&other).map(|t| t.url.clone());
        if let Some(url) = other_url.filter(|u| is_internal_url(u)) {
            self.navigate_tab(other, &url);
        }
        self.set_tab_foreground(pair.secondary);
    }

    // ------------------------------------------------------------------- sleep

    /// Render the asleep placeholder for a tab without touching its engine
    /// (used by session restore, where no engine was ever spawned).
    pub(super) fn render_asleep_page(&mut self, id: TabId) {
        let idle = self.settings.tab_sleep_secs;
        let weak = self.me.clone();
        {
            let Some(tab) = self.tab_uis.get_mut(&id) else {
                return;
            };
            tab.mode = TabMode::Asleep;
            tab.active_engine = None;
            tab.loading = false;
            tab.load_deadline = None;
            tab.engine_back = false;
            tab.engine_forward = false;
            tab.can_back = tab.history.can_back();
            tab.can_forward = tab.history.can_forward();
            tab.internal_scroll.set_visible(true);
            tab.internal_scroll.set_valign(gtk::Align::Fill);
            tab.internal_box.set_valign(gtk::Align::Fill);
            home::populate_asleep(&weak, &tab.internal_box, id, &tab.title, &tab.url, idle);
        }
        self.refresh_tab_chrome(id);
    }

    pub(super) fn sleep_tab(&mut self, id: TabId, notify: bool) {
        self.sleep_tab_inner(id, notify, false);
    }

    fn sleep_tab_inner(&mut self, id: TabId, notify: bool, capture_done: bool) {
        if !self.tab_uis.contains_key(&id) {
            return;
        }
        if self.tabs.active_id() == Some(id) {
            return;
        }
        // A visible split pane never sleeps; undo the manager-side
        // transition `apply_sleep` may have already made.
        if self.visible_split().is_some_and(|pair| pair.contains(id)) {
            self.tabs.set_asleep(id, false);
            return;
        }
        // Keep-awake / Essential tabs never sleep either (wiring doc
        // §8). `TabManager::apply_sleep` only exempts pinned/audible,
        // so a keep-awake unpinned tab arrives here already
        // transitioned — rescue it the same way as a split pane.
        // (Filtering before `apply_sleep` in the tick is the cleaner
        // phase-4 shape; this guard makes the flag effective today
        // from both call sites.)
        if self
            .workspace
            .placement(id)
            .is_some_and(|p| p.keep_awake || p.pin == PinKind::Essential)
        {
            self.tabs.set_asleep(id, false);
            return;
        }
        if self
            .tab_uis
            .get(&id)
            .is_some_and(|t| t.mode == TabMode::Asleep)
        {
            return;
        }
        // Snapshot scroll/form/cookies before teardown so wake
        // restores the page as the user left it. The guards above
        // re-run when the capture completes (`capture_done`), in
        // case the tab became active/keep-awake meanwhile.
        if !capture_done && self.tab_has_live_web_page(id) {
            let already_waiting = self
                .tab_uis
                .get(&id)
                .is_some_and(|t| t.pending_sleep.is_some() || t.pending_navigate.is_some());
            if already_waiting {
                return;
            }
            if self.begin_snapshot_capture(id) {
                if let Some(tab) = self.tab_uis.get_mut(&id) {
                    tab.pending_sleep = Some(notify);
                }
                return;
            }
        }
        // `apply_sleep` may have already transitioned the manager; only
        // bail out when the tab cannot sleep at all.
        let already_asleep = self.tabs.get(id).is_some_and(|t| t.is_asleep());
        if !already_asleep && !self.tabs.set_asleep(id, true) {
            return;
        }
        self.release_engine(id);
        self.render_asleep_page(id);
        let info = self
            .tab_uis
            .get(&id)
            .map(|t| (t.title.clone(), t.url.clone()))
            .unwrap_or_default();
        if notify {
            let label = if info.0.trim().is_empty() {
                info.1.clone()
            } else {
                info.0.clone()
            };
            // No one-off geometry here any more: `harden_toast`
            // keeps every toast (this sleep one included) one
            // ellipsized line with no slide transition, and
            // nothing ever restores wrap -- see its doc comment.
            self.harden_toast();
            self.toast(format!(
                "Tab “{}” đã ngủ để tiết kiệm RAM — chọn lại tab để đánh thức",
                truncate_chars(&label, 36)
            ));
        }
        self.maybe_shutdown_idle_cef();
        self.sync_chrome();
    }

    pub(super) fn wake_tab(&mut self, id: TabId) {
        let Some(tab) = self.tab_uis.get(&id) else {
            return;
        };
        if tab.mode != TabMode::Asleep {
            return;
        }
        let url = if tab.url.trim().is_empty() {
            "shadow://home".to_string()
        } else {
            tab.url.clone()
        };
        self.toast("Đánh thức tab đang ngủ — tải lại trang");
        self.navigate_tab(id, &url);
    }

    // --------------------------------------------------------------- internal

    pub(super) fn build_home_data(&self) -> HomeData {
        let servo_ok = self.engines.servo_available();
        let cef_ok = self.engines.cef_available();
        let webkit_ok = self.engines.webkit_available();
        let ext_note = if self.settings.extensions_enabled {
            format!(
                " · {} extension đang bật",
                self.settings.extension_dirs.len()
            )
        } else {
            " · extension tắt".to_string()
        };
        let engines = vec![
            EngineStatus {
                kind: EngineKind::Servo,
                available: servo_ok,
                detail: if servo_ok {
                    format!("{}", self.engines.servo_bin.display())
                } else {
                    format!("Chưa có: {}", self.engines.servo_bin.display())
                },
            },
            EngineStatus {
                kind: EngineKind::WebKit,
                available: webkit_ok,
                detail: "WebKitGTK nhúng native trong tiến trình UI".to_string(),
            },
            EngineStatus {
                kind: EngineKind::Chromium,
                available: cef_ok,
                detail: if cef_ok {
                    format!(
                        "Một helper dùng chung · tối đa {} renderer{}",
                        self.settings.cef_renderer_limit, ext_note
                    )
                } else {
                    format!(
                        "Chưa có helper/runtime: {}",
                        self.engines.cef_helper.display()
                    )
                },
            },
        ];
        HomeData {
            engines,
            recent: self.storage.history(6, None).unwrap_or_default(),
            bookmarks: self
                .storage
                .list_bookmarks(None)
                .unwrap_or_default()
                .into_iter()
                .take(6)
                .collect(),
            password_count: self.storage.password_count().unwrap_or(0),
            total_tabs: self.tabs.len(),
            asleep_tabs: self.tabs.asleep_count(),
            default_engine: self.settings.default_engine,
            extensions_enabled: self.settings.extensions_enabled,
            sleep_secs: self.settings.tab_sleep_secs,
            max_awake_bg: self.settings.max_awake_background,
        }
    }

    pub(super) fn refresh_home_pages(&mut self) {
        let ids: Vec<TabId> = self
            .tab_uis
            .iter()
            .filter(|(_, t)| t.mode == TabMode::Internal && t.url == "shadow://home")
            .map(|(id, _)| *id)
            .collect();
        if ids.is_empty() {
            return;
        }
        let data = self.build_home_data();
        let weak = self.me.clone();
        for id in ids {
            if let Some(tab) = self.tab_uis.get(&id) {
                home::populate_home(&weak, &tab.internal_box, &data, id);
            }
        }
    }

    // ------------------------------------------------------------- bookmarks

    pub(super) fn toggle_bookmark(&mut self) {
        let Some(id) = self.tabs.active_id() else {
            return;
        };
        let Some(tab) = self.tab_uis.get(&id) else {
            return;
        };
        let url = if is_web_url(&tab.loaded_url) {
            tab.loaded_url.clone()
        } else if is_web_url(&tab.url) {
            tab.url.clone()
        } else {
            self.toast("Chỉ đặt dấu trang cho trang web http(s)");
            return;
        };
        let title = if tab.title.trim().is_empty() || tab.title == "Đang tải…" {
            if let Some(host) = host_of(&url) {
                host
            } else {
                url.clone()
            }
        } else {
            tab.title.clone()
        };
        match self.storage.find_bookmark_by_url(&url) {
            Ok(Some(bid)) => {
                let _ = self.storage.delete_bookmark(bid);
                self.toast("Đã bỏ dấu trang");
            }
            _ => {
                let _ = self
                    .storage
                    .add_bookmark(&url, &title, "", unix_now(), "local");
                self.toast("Đã thêm dấu trang");
            }
        }
        self.refresh_bookmark_bar();
        self.refresh_home_pages();
        self.sync_chrome();
    }

    // ------------------------------------------------------ settings / import

    pub(super) fn apply_settings(&mut self, mut new_settings: shadow_core::settings::Settings) {
        new_settings.sanitize();
        let theme_changed = new_settings.theme != self.settings.theme;
        let icon_theme_changed = new_settings.icon_theme != self.settings.icon_theme;
        let cef_changed = new_settings.extension_dirs != self.settings.extension_dirs
            || new_settings.extensions_enabled != self.settings.extensions_enabled
            || new_settings.cef_renderer_limit != self.settings.cef_renderer_limit;
        self.settings = new_settings;
        if theme_changed {
            // Push, not poll: `ui::run` installs this sink so a theme
            // change re-skins live in the same call stack. (It used
            // to poll `settings.theme` every 500 ms forever — a
            // permanent idle wakeup for a rare settings change.)
            if let Some(sink) = &self.theme_sink {
                sink(self.settings.theme);
            }
        }
        if icon_theme_changed {
            // Live A/B/C flip: re-render every registered button and
            // swap the window class that carries glass/B-W button
            // backgrounds. No restart, pixbufs cached per set.
            refresh_icon_theme(self.settings.icon_theme);
            if let Some(window) = &self.window {
                let ctx = window.style_context();
                for set in shadow_core::settings::IconTheme::ALL {
                    ctx.remove_class(set.css_class());
                }
                ctx.add_class(self.settings.icon_theme.css_class());
            }
        }
        if let Err(e) = self.settings.save(&self.storage) {
            self.toast(format!("Không lưu được cài đặt: {e}"));
        } else if cef_changed {
            self.toast("Đã lưu cài đặt — thay đổi CEF áp dụng khi helper CEF rảnh/khởi động lại");
        } else {
            self.toast("Đã lưu cài đặt");
        }
        let policy = SleepPolicy::new(
            self.settings.tab_sleep_secs,
            self.settings.max_awake_background,
        );
        self.tabs.set_policy(policy);
        // Tightened ceilings apply now, not at the next idle deadline.
        let due = self.tabs.apply_sleep(unix_now());
        for id in due {
            self.sleep_tab(id, false);
        }
        if cef_changed {
            self.cef_restart_pending = true;
            self.maybe_shutdown_idle_cef();
        }
        self.refresh_home_pages();
        self.sync_chrome();
    }

    pub(super) fn run_import(&mut self, profile: String, options: ImportOptions) {
        if self.import_running {
            self.toast("Đang nhập từ Chrome…");
            return;
        }
        if !options.any() {
            self.toast("Chưa chọn loại dữ liệu nào để nhập");
            return;
        }
        let profile_path = expand_tilde(profile.trim());
        if !profile_path.is_dir() {
            self.toast(format!(
                "Không thấy thư mục hồ sơ Chrome: {}",
                profile_path.display()
            ));
            return;
        }
        self.import_running = true;
        self.toast("Đang nhập từ Chrome (chỉ đọc, sao chép DB ra thư mục tạm)…");
        let tx = self.ui_tx.clone();
        let db = self.paths.db_path();
        let key = self.paths.vault_key_path();
        let spawn = std::thread::Builder::new()
            .name("chrome-import".to_string())
            .spawn(move || {
                let result: Result<ImportReport, String> = (|| {
                    let storage = Storage::open(&db).map_err(|e| e.to_string())?;
                    let vault = Vault::open_or_create(&key).map_err(|e| e.to_string())?;
                    import_chrome(&profile_path, &options, &storage, &vault)
                        .map_err(|e| e.to_string())
                })();
                let _ = tx.send(UiEvent::ImportComplete(result));
            });
        if let Err(e) = spawn {
            self.import_running = false;
            self.toast(format!("Không tạo được luồng nhập: {e}"));
        }
    }

    pub(super) fn handle_import_complete(&mut self, result: Result<ImportReport, String>) {
        self.import_running = false;
        match result {
            Ok(report) => {
                let mut msg = format!(
                    "Đã nhập từ Chrome: {} dấu trang, {} lịch sử, {} mật khẩu",
                    report.bookmarks_imported, report.history_imported, report.passwords_imported
                );
                if report.passwords_failed > 0 {
                    msg.push_str(&format!(
                        " ({} mật khẩu chưa giải mã được)",
                        report.passwords_failed
                    ));
                }
                if !report.warnings.is_empty() {
                    msg.push_str(&format!(" · {} cảnh báo", report.warnings.len()));
                }
                self.toast(msg);
                self.refresh_bookmark_bar();
            }
            Err(e) => self.toast(format!("Nhập từ Chrome thất bại: {e}")),
        }
        self.refresh_home_pages();
        self.sync_chrome();
    }
}

/// Pin the shared toast to one ellipsized line with no revealer
/// transition, forever. See `App::harden_toast` for why: a wrapping
/// label in a slide-up revealer is the gui-long black box. Only
/// values that differ are set, so calling this from the property
/// notify hooks it installs cannot recurse, and once hardened it is
/// a pure getter pass — no setters, and no `queue_resize`/
/// `queue_draw` unless something actually changed (the reveal edge
/// itself counts: unmapping on expiry sets `changed` on the next
/// show, so a stale allocation is still unstuck before the frame
/// that paints the toast; a text swap while visible re-queues via
/// `set_text` itself).
fn enforce_toast_geometry(label: &gtk::Label, revealer: &gtk::Revealer) {
    let mut changed = false;
    if label.is_line_wrap() {
        label.set_line_wrap(false);
        changed = true;
    }
    if label.ellipsize() != pango::EllipsizeMode::End {
        label.set_ellipsize(pango::EllipsizeMode::End);
        changed = true;
    }
    if label.max_width_chars() != 90 {
        label.set_max_width_chars(90);
        changed = true;
    }
    if label.lines() != 1 {
        label.set_lines(1);
        changed = true;
    }
    if !label.is_single_line_mode() {
        label.set_single_line_mode(true);
        changed = true;
    }
    // Fixed placement: centered pill at the bottom of the overlay,
    // never expanding into the page area.
    if label.halign() != gtk::Align::Center {
        label.set_halign(gtk::Align::Center);
        changed = true;
    }
    if label.valign() != gtk::Align::Center {
        label.set_valign(gtk::Align::Center);
        changed = true;
    }
    if label.hexpands() {
        label.set_hexpand(false);
        changed = true;
    }
    if label.vexpands() {
        label.set_vexpand(false);
        changed = true;
    }
    if revealer.transition_type() != gtk::RevealerTransitionType::None {
        revealer.set_transition_type(gtk::RevealerTransitionType::None);
        changed = true;
    }
    if revealer.transition_duration() != 0 {
        revealer.set_transition_duration(0);
        changed = true;
    }
    if revealer.halign() != gtk::Align::Center {
        revealer.set_halign(gtk::Align::Center);
        changed = true;
    }
    if revealer.valign() != gtk::Align::End {
        revealer.set_valign(gtk::Align::End);
        changed = true;
    }
    if revealer.hexpands() {
        revealer.set_hexpand(false);
        changed = true;
    }
    if revealer.vexpands() {
        revealer.set_vexpand(false);
        changed = true;
    }
    if revealer.reveals_child() {
        if !revealer.is_visible() {
            revealer.set_visible(true);
            changed = true;
        }
        if changed {
            label.queue_resize();
            label.queue_draw();
            revealer.queue_resize();
            revealer.queue_draw();
        }
    } else if revealer.is_visible() {
        // Expiry (or startup) hid the child, but a merely
        // un-revealed revealer can keep its last allocation mapped
        // in the overlay, painting a text-less black rectangle the
        // exact size of the toast that just expired (round 2 QA:
        // 468x41, pill gone). Unmap the revealer itself so there
        // is no window left to paint, and repaint the overlay area
        // it covered. The next toast re-shows it via the
        // reveal-child hook above, synchronously inside
        // `App::toast`, before any frame is painted.
        revealer.set_visible(false);
        if let Some(parent) = revealer.parent() {
            parent.queue_draw();
        }
    }
}

/// Whether a tab may take part in a split: internal pages and
/// WebKitGTK render correctly at pane size; Servo/CEF viewports are
/// sized for the full content area, so they are refused. A sleeping
/// tab only qualifies when waking it lands on an internal page; a
/// failed tab qualifies because its error page is internal markup.
pub(super) fn split_eligible_mode(
    mode: TabMode,
    engine: Option<EngineKind>,
    internal_url: bool,
) -> bool {
    match mode {
        TabMode::Internal | TabMode::Failed => true,
        TabMode::WebKit => true,
        TabMode::Loading => engine == Some(EngineKind::WebKit),
        TabMode::Asleep => internal_url,
        TabMode::Servo | TabMode::Cef => false,
    }
}

/// Pick the split partner: the next eligible tab after `active` in
/// strip order, wrapping around. `order` pairs tab ids with their
/// split eligibility. `None` means the caller should open a fresh
/// home tab as partner instead of pairing with an ineligible tab.
pub(super) fn choose_split_partner(order: &[(TabId, bool)], active: TabId) -> Option<TabId> {
    let pos = order.iter().position(|(id, _)| *id == active)?;
    (1..order.len())
        .map(|step| order[(pos + step) % order.len()])
        .find(|(id, eligible)| *eligible && *id != active)
        .map(|(id, _)| id)
}

/// Reindex a workspace snapshot from saved-session positions onto
/// kept-tab positions. `kept_mask[i]` says whether saved tab `i`
/// survived the restorable-URL filter; entries pointing at dropped
/// (or out-of-range) tabs are removed, splits survive only when both
/// panes survive, and a dropped active tab becomes `None` (the
/// session's active index stays authoritative). Profiles saved by
/// current builds never need this — `save_session` persists only
/// restorable tabs — but older profiles may carry a `javascript:`/
/// `data:` tab mid-session, and without the remap every placement
/// after it would silently attach to the neighbouring tab.
pub(super) fn remap_snapshot_indices(snapshot: &mut WorkspaceSnapshot, kept_mask: &[bool]) {
    let mut new_index: Vec<Option<usize>> = Vec::with_capacity(kept_mask.len());
    let mut next = 0usize;
    for kept in kept_mask {
        if *kept {
            new_index.push(Some(next));
            next += 1;
        } else {
            new_index.push(None);
        }
    }
    let map = |old: usize| new_index.get(old).copied().flatten();
    snapshot
        .tabs
        .retain_mut(|entry| match map(entry.tab_index) {
            Some(i) => {
                entry.tab_index = i;
                true
            }
            None => false,
        });
    snapshot.splits.retain_mut(|split| {
        match (map(split.primary_index), map(split.secondary_index)) {
            (Some(p), Some(s)) => {
                split.primary_index = p;
                split.secondary_index = s;
                true
            }
            _ => false,
        }
    });
    snapshot.active_tab_index = snapshot.active_tab_index.and_then(map);
}

/// Index into the kept list for the saved active tab: itself when
/// kept, otherwise the nearest kept neighbour in original order
/// (ties prefer the following tab). `None` when nothing is kept.
pub(super) fn nearest_kept_index(kept_mask: &[bool], active_pos: usize) -> Option<usize> {
    let kept_positions: Vec<usize> = kept_mask
        .iter()
        .enumerate()
        .filter(|(_, kept)| **kept)
        .map(|(i, _)| i)
        .collect();
    if kept_positions.is_empty() {
        return None;
    }
    // First kept at or after the active position wins ties (following
    // neighbour); only fall back to the preceding one when it is
    // strictly nearer or no following tab exists.
    let following = kept_positions.iter().position(|&p| p >= active_pos);
    match following {
        Some(i) if kept_positions[i] == active_pos => Some(i),
        Some(0) => Some(0),
        Some(i) => {
            let after = kept_positions[i] - active_pos;
            let before = active_pos - kept_positions[i - 1];
            Some(if before < after { i - 1 } else { i })
        }
        None => Some(kept_positions.len() - 1),
    }
}

#[cfg(test)]
mod split_tests {
    use super::*;

    #[test]
    fn motion_easing_is_bounded_and_monotonic() {
        assert_eq!(ease_out_cubic(0.0), 0.0);
        assert_eq!(ease_out_cubic(1.0), 1.0);
        assert_eq!(ease_out_cubic(-1.0), 0.0);
        assert_eq!(ease_out_cubic(2.0), 1.0);
        let mut prev = 0.0;
        for i in 1..=20 {
            let v = ease_out_cubic(i as f64 / 20.0);
            assert!(v >= prev && v <= 1.0, "easing not monotonic at {i}");
            prev = v;
        }
        // Ease-out: most of the travel happens early (snappy start).
        assert!(ease_out_cubic(0.5) > 0.8);
    }

    #[test]
    fn motion_durations_stay_in_60_90ms_band() {
        for ms in [TAB_ENTER_MS, TAB_CLOSE_MS, TAB_SWITCH_MS, POPOVER_ENTER_MS] {
            assert!((60.0..=90.0).contains(&ms), "duration {ms} outside band");
        }
        assert_eq!(MOTION_REDUCED_KEY, "ui.reduced_motion");
    }

    #[test]
    fn only_internal_and_webkit_panes_may_split() {
        assert!(split_eligible_mode(TabMode::Internal, None, true));
        assert!(split_eligible_mode(
            TabMode::WebKit,
            Some(EngineKind::WebKit),
            false
        ));
        assert!(split_eligible_mode(
            TabMode::Loading,
            Some(EngineKind::WebKit),
            false
        ));
        assert!(split_eligible_mode(TabMode::Failed, None, false));
        assert!(split_eligible_mode(TabMode::Asleep, None, true));
        assert!(!split_eligible_mode(TabMode::Asleep, None, false));
        assert!(!split_eligible_mode(
            TabMode::Servo,
            Some(EngineKind::Servo),
            false
        ));
        assert!(!split_eligible_mode(
            TabMode::Cef,
            Some(EngineKind::Chromium),
            false
        ));
        assert!(!split_eligible_mode(
            TabMode::Loading,
            Some(EngineKind::Chromium),
            false
        ));
    }

    #[test]
    fn partner_is_next_eligible_wrapping_around() {
        let order = vec![(1, true), (2, false), (3, true), (4, true)];
        assert_eq!(choose_split_partner(&order, 1), Some(3));
        assert_eq!(choose_split_partner(&order, 3), Some(4));
        assert_eq!(choose_split_partner(&order, 4), Some(1));
        // Only the active tab is eligible: caller opens a home partner.
        assert_eq!(choose_split_partner(&[(1, true), (2, false)], 1), None);
        assert_eq!(choose_split_partner(&[(1, true)], 1), None);
        assert_eq!(choose_split_partner(&order, 99), None);
    }

    #[test]
    fn nearest_kept_prefers_self_then_nearest_neighbour() {
        // Active kept: its own kept index.
        assert_eq!(nearest_kept_index(&[true, false, true], 2), Some(1));
        assert_eq!(nearest_kept_index(&[true, false, true], 0), Some(0));
        // Active dropped, tie between neighbours: following wins.
        assert_eq!(nearest_kept_index(&[true, false, true], 1), Some(1));
        // Strictly nearer preceding neighbour wins.
        assert_eq!(nearest_kept_index(&[true, false, false, true], 1), Some(0));
        assert_eq!(nearest_kept_index(&[true, false, false, true], 2), Some(1));
        // Edges and empty.
        assert_eq!(nearest_kept_index(&[false, true], 0), Some(0));
        assert_eq!(nearest_kept_index(&[true, false], 1), Some(0));
        assert_eq!(nearest_kept_index(&[false, false], 0), None);
        assert_eq!(nearest_kept_index(&[], 0), None);
    }

    /// The index trap end to end, purely: a saved session with a
    /// non-restorable tab in the middle must not shift placements
    /// onto neighbouring tabs after reindex + `from_snapshot`.
    #[test]
    fn remap_keeps_placements_on_the_right_tabs() {
        use shadow_core::palette::SplitLayout;

        // Live workspace over saved-order tab ids 10..14; tab 11 is
        // the `javascript:` tab restore will drop.
        let mut ws = Workspace::new();
        let work = ws.create_space("Việc", None).unwrap();
        for id in [10, 11, 12, 13] {
            ws.register_tab(id, None, 100).unwrap();
        }
        ws.move_tab_to_space(10, work).unwrap();
        ws.move_tab_to_space(12, work).unwrap();
        ws.set_pin(13, PinKind::Essential).unwrap();
        ws.set_keep_awake(10, true).unwrap();
        let group = ws
            .create_group_with_tabs(work, "Nhóm", None, &[12])
            .unwrap();
        ws.create_split(10, 12, SplitLayout::SideBySide).unwrap();
        ws.set_active_space(work).unwrap();
        let mut snap = ws.to_snapshot(&[10, 11, 12, 13], Some(11));
        assert_eq!(snap.active_tab_index, Some(1));

        // Restore drops saved index 1; new ids are re-minted 20,21,22
        // for saved tabs 10,12,13 respectively.
        remap_snapshot_indices(&mut snap, &[true, false, true, true]);
        assert_eq!(snap.active_tab_index, None, "dropped active clears");
        let restored = Workspace::from_snapshot(&snap, &[20, 21, 22]).unwrap();

        assert_eq!(restored.active_space_id(), work);
        let p20 = restored.placement(20).expect("tab 10 placement");
        assert!(p20.keep_awake, "keep-awake stays on saved tab 10");
        assert_eq!(p20.pin, PinKind::None);
        let p21 = restored.placement(21).expect("tab 12 placement");
        assert_eq!(p21.space_id, work, "space stays on saved tab 12");
        assert_eq!(p21.group_id, Some(group));
        let p22 = restored.placement(22).expect("tab 13 placement");
        assert_eq!(p22.pin, PinKind::Essential, "essential stays on tab 13");
        let splits = restored.splits();
        assert_eq!(splits.len(), 1);
        assert!(splits[0].contains(20) && splits[0].contains(21));
    }

    #[test]
    fn remap_drops_entries_and_splits_touching_dropped_tabs() {
        use shadow_core::palette::SplitLayout;

        let mut ws = Workspace::new();
        for id in [10, 11, 12] {
            ws.register_tab(id, None, 100).unwrap();
        }
        ws.create_split(10, 11, SplitLayout::SideBySide).unwrap();
        let mut snap = ws.to_snapshot(&[10, 11, 12], Some(12));
        // Saved tab 11 dropped: its placement and the split go, the
        // rest reindex without shifting.
        remap_snapshot_indices(&mut snap, &[true, false, true]);
        assert_eq!(
            snap.tabs.iter().map(|t| t.tab_index).collect::<Vec<_>>(),
            vec![0, 1]
        );
        assert!(snap.splits.is_empty());
        assert_eq!(snap.active_tab_index, Some(1));
        // Out-of-range indices (corrupt/legacy) drop instead of panic.
        snap.tabs[0].tab_index = 99;
        remap_snapshot_indices(&mut snap, &[true, true]);
        assert_eq!(snap.tabs.len(), 1);
    }
}
