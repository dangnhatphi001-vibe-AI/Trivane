//! Horizontal tab strip motion (M1, 22/12/2026): drag-to-reorder
//! with neighbours sliding out of the way, FLIP animations for
//! open/close/reorder/resize, smooth wheel scroll and edge
//! auto-scroll — all offset-only.
//!
//! The strip is a `GtkFixed`; tabs sit at slot X positions computed
//! by [`super::tab_drag`]. Nothing here calls `set_size_request`,
//! margins or pack/unpack during motion: a frame is at most a few
//! `GtkFixed::move_` calls (paint invalidation of the moved pills),
//! driven by one self-removing tick callback on the frame clock, so
//! idle cost stays zero and motion is vsync-paced on the 75 Hz
//! target (13.3 ms budget; input slice is pure arithmetic).
//!
//! Set `SHADOW_TABSTRIP_PERF=1` to log the frame ruler
//! (`frames/fps/p50/p95/dropped%`) to stderr after each drag or
//! FLIP burst — the M0 baseline instrument for the real PC.

use gtk::prelude::*;

use shadow_core::tab::TabId;

use super::tab_drag::{slot_x, DragSession, FrameStats};
use super::tabs::motion_enabled;
use super::{with_app, App};

/// Neighbour slide / drop settle duration. Longer than hover fades
/// because the travel is a full tab width (Chrome ~150 ms).
const SLIDE_MS: f64 = 140.0;
/// Edge auto-scroll zone and speed (px/s at the very edge).
const EDGE_ZONE_PX: f64 = 24.0;
const EDGE_SPEED_PX_S: f64 = 420.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum DragPhase {
    /// Pressed but under the drag threshold: still a click.
    Pressed,
    Dragging,
    /// Released/Esc: animating to the final slot, then commit.
    Dropping,
}

struct DragState {
    id: TabId,
    session: DragSession,
    phase: DragPhase,
    /// Latest pointer in strip-content coords (coalesced: motion
    /// events only store, the tick + immediate move consume).
    pointer_x: f64,
    /// Latest pointer in viewport coords, for edge auto-scroll.
    pointer_view_x: f64,
    /// Neighbour visual X per tab index (eased toward visual_x).
    current_x: Vec<f64>,
}

struct FlipAnim {
    root: gtk::Box,
    from_x: f64,
    to_x: f64,
    start_us: Option<i64>,
    duration_ms: f64,
}

/// All strip motion state, owned by `App`. Default = idle.
#[derive(Default)]
pub(in crate::ui) struct StripMotion {
    drag: Option<DragState>,
    anims: Vec<FlipAnim>,
    tick_running: bool,
    last_frame_us: Option<i64>,
    stats: FrameStats,
    /// Smooth wheel-scroll destination (adjustment value).
    scroll_target: Option<f64>,
    /// Reorder to apply once the drop animation settles.
    pending_commit: Option<(TabId, usize)>,
    /// Window width at last strip layout (resize drift check).
    pub(super) last_window_width: i32,
    resize_idle_pending: bool,
}

fn perf_log_enabled() -> bool {
    std::env::var_os("SHADOW_TABSTRIP_PERF").is_some_and(|v| v != "0")
}

impl App {
    pub(super) fn strip_drag_active(&self) -> bool {
        self.strip_motion
            .drag
            .as_ref()
            .is_some_and(|d| d.phase == DragPhase::Dragging)
    }

    /// Available strip width: window minus window controls, the
    /// "+" button and header padding. Before first allocation the
    /// default window width keeps tabs at the cap.
    pub(super) fn strip_available_width(&self) -> f64 {
        let win_w = self
            .window
            .as_ref()
            .map(|w| w.allocated_width())
            .unwrap_or(0);
        if win_w > 400 {
            (win_w - 148) as f64
        } else {
            0.0
        }
    }

    fn ensure_strip_tick(&mut self) {
        if self.strip_motion.tick_running {
            return;
        }
        self.strip_motion.tick_running = true;
        self.strip_motion.last_frame_us = None;
        let weak = self.me.clone();
        self.tab_box.add_tick_callback(move |_, clock| {
            let now = clock.frame_time();
            match with_app(&weak, |app| app.strip_tick(now)) {
                Some(true) => gtk::glib::ControlFlow::Continue,
                Some(false) => gtk::glib::ControlFlow::Break,
                // App borrowed (nested signal) or gone: retry next
                // frame if it still exists, else stop.
                None if weak.upgrade().is_some() => gtk::glib::ControlFlow::Continue,
                None => gtk::glib::ControlFlow::Break,
            }
        });
    }

    /// Queue a FLIP slide for `root` from `from_x` to `to_x`
    /// (replacing any in-flight slide for the same tab).
    pub(super) fn strip_flip(&mut self, root: gtk::Box, from_x: f64, to_x: f64) {
        if (from_x - to_x).abs() < 0.5 {
            self.tab_box.move_(&root, to_x.round() as i32, 0);
            return;
        }
        self.strip_motion
            .anims
            .retain(|a| a.root.as_ptr() != root.as_ptr());
        self.tab_box.move_(&root, from_x.round() as i32, 0);
        self.strip_motion.anims.push(FlipAnim {
            root,
            from_x,
            to_x,
            start_us: None,
            duration_ms: SLIDE_MS,
        });
        self.ensure_strip_tick();
    }

    // ------------------------------------------------------------ press/drag

    /// Pointer pressed on a tab (strip coords). Selects the tab
    /// immediately, Chrome-style, then arms the drag session; a
    /// release under the threshold remains a plain click.
    pub(super) fn tab_press(&mut self, id: TabId, pointer_x: f64) {
        if perf_log_enabled() {
            eprintln!("[tabstrip] press id={id} x={pointer_x:.0} vertical={}", self.vertical_tabs);
        }
        if self.vertical_tabs || self.strip_motion.drag.is_some() {
            return;
        }
        if self.suppress_tab_click == Some(id) {
            self.suppress_tab_click = None;
        }
        if self.tabs.active_id() != Some(id) {
            self.select_tab(id);
        }
        let order: Vec<TabId> = self.tabs.tabs().iter().map(|t| t.id).collect();
        let Some(origin) = order.iter().position(|&t| t == id) else {
            return;
        };
        // Pinned fence only when pinned tabs really lead the strip.
        let pinned_prefix = self
            .tabs
            .tabs()
            .iter()
            .take_while(|t| t.pinned)
            .count();
        let pinned_count = if self.tabs.tabs().iter().filter(|t| t.pinned).count()
            == pinned_prefix
        {
            pinned_prefix
        } else {
            0
        };
        let width = self.tab_strip_width;
        let session = DragSession::begin(origin, order.len(), width, pinned_count, pointer_x);
        let current_x = (0..order.len()).map(|i| slot_x(i, width)).collect();
        // GTK grab on the tab button: without it the headerbar's
        // window-move gesture claims the motion sequence and the
        // whole window drags instead of the tab (measured Xvfb).
        if let Some(main_btn) = self
            .tab_uis
            .get(&id)
            .and_then(|t| t.tab_root.children().into_iter().next())
        {
            main_btn.grab_add();
        }
        let adj = self.tab_scroll.hadjustment();
        self.strip_motion.drag = Some(DragState {
            id,
            session,
            phase: DragPhase::Pressed,
            pointer_x,
            pointer_view_x: pointer_x - adj.value(),
            current_x,
        });
    }

    pub(super) fn tab_drag_motion(&mut self, id: TabId, pointer_x: f64) {
        let Some(drag) = self.strip_motion.drag.as_mut() else {
            return;
        };
        if drag.id != id || drag.phase == DragPhase::Dropping {
            return;
        }
        drag.pointer_x = pointer_x;
        drag.pointer_view_x = pointer_x - self.tab_scroll.hadjustment().value();
        let was_active = drag.session.active;
        drag.session.update(pointer_x);
        if !drag.session.active {
            return;
        }
        let drag_x = drag.session.drag_x;
        if !was_active {
            if perf_log_enabled() {
                eprintln!("[tabstrip] drag active id={id} x={pointer_x:.0}");
            }
            drag.phase = DragPhase::Dragging;
            // The click that follows release is the tail of this
            // drag, not a select (selection already happened on
            // press).
            self.suppress_tab_click = Some(id);
            if let Some(root) = self.tab_uis.get(&id).map(|t| t.tab_root.clone()) {
                root.style_context().add_class("dragging");
                root.set_has_tooltip(false);
                // Raise above neighbours: GtkFixed draws children
                // in order, so re-putting at the same spot puts the
                // dragged pill on top. One-off, not per frame.
                self.tab_box.remove(&root);
                self.tab_box.put(&root, drag_x.round() as i32, 0);
                root.show_all();
            }
            self.ensure_strip_tick();
        }
        // Dragged tab follows the pointer 1:1 right in the motion
        // handler; GTK coalesces the repaint into the next frame.
        if let Some(root) = self.tab_uis.get(&id).map(|t| t.tab_root.clone()) {
            self.tab_box.move_(&root, drag_x.round() as i32, 0);
        }
    }

    pub(super) fn tab_release(&mut self, id: TabId) {
        if perf_log_enabled() {
            eprintln!("[tabstrip] release id={id}");
        }
        let Some(drag) = self.strip_motion.drag.as_ref() else {
            return;
        };
        if drag.id != id {
            return;
        }
        if drag.phase != DragPhase::Dragging {
            if let Some(main_btn) = self
                .tab_uis
                .get(&id)
                .and_then(|t| t.tab_root.children().into_iter().next())
            {
                main_btn.grab_remove();
            }
            self.strip_motion.drag = None;
            return;
        }
        let target = drag.session.target;
        self.finish_drag(target, true);
    }

    /// Esc during drag: slide back home, model untouched.
    pub(super) fn cancel_tab_drag(&mut self) -> bool {
        let Some(drag) = self.strip_motion.drag.as_ref() else {
            return false;
        };
        if drag.phase != DragPhase::Dragging {
            return false;
        }
        let origin = drag.session.origin;
        self.finish_drag(origin, false);
        true
    }

    fn finish_drag(&mut self, final_index: usize, commit: bool) {
        let Some(mut drag) = self.strip_motion.drag.take() else {
            return;
        };
        if let Some(main_btn) = self
            .tab_uis
            .get(&drag.id)
            .and_then(|t| t.tab_root.children().into_iter().next())
        {
            main_btn.grab_remove();
        }
        drag.phase = DragPhase::Dropping;
        let id = drag.id;
        let width = drag.session.width;
        let order: Vec<TabId> = self.tabs.tabs().iter().map(|t| t.id).collect();
        // Final visual slot per current index, as if the move to
        // `final_index` already happened.
        let mut probe = drag.session.clone();
        probe.target = final_index;
        let motion = motion_enabled(&self.storage);
        if let Some(root) = self.tab_uis.get(&id).map(|t| t.tab_root.clone()) {
            root.style_context().remove_class("dragging");
            root.set_has_tooltip(true);
            let to = slot_x(final_index, width);
            if motion {
                self.strip_flip(root, drag.session.drag_x, to);
            } else {
                self.tab_box.move_(&root, to.round() as i32, 0);
            }
        }
        for (index, tab_id) in order.iter().enumerate() {
            if *tab_id == id {
                continue;
            }
            let Some(root) = self.tab_uis.get(tab_id).map(|t| t.tab_root.clone()) else {
                continue;
            };
            let to = probe.visual_x(index);
            let from = drag.current_x.get(index).copied().unwrap_or(to);
            if motion {
                self.strip_flip(root, from, to);
            } else {
                self.tab_box.move_(&root, to.round() as i32, 0);
            }
        }
        if commit && final_index != drag.session.origin {
            if motion && !self.strip_motion.anims.is_empty() {
                // Apply the model move when the settle animation
                // lands, so sync_tab_layout finds every pill
                // already home (no snap, no double FLIP).
                self.strip_motion.pending_commit = Some((id, final_index));
            } else {
                self.commit_tab_move(id, final_index);
            }
        } else {
            self.suppress_tab_click = None;
        }
        if self.strip_motion.anims.is_empty() {
            self.strip_motion.stats = FrameStats::default();
        } else {
            self.ensure_strip_tick();
        }
    }

    fn commit_tab_move(&mut self, id: TabId, target: usize) {
        self.suppress_tab_click = None;
        self.tabs.move_tab(id, target);
        // Keep the workspace/sidebar order in step: move before
        // whatever now follows the tab (None = end).
        let after = self
            .tabs
            .tabs()
            .iter()
            .position(|t| t.id == id)
            .and_then(|pos| self.tabs.tabs().get(pos + 1))
            .map(|t| t.id);
        let _ = self.workspace.move_tab_before(id, after);
        self.save_session();
        self.sync_tab_layout();
        self.sync_chrome();
    }

    /// Keyboard reorder (Ctrl+Shift+PageUp/Down): same FLIP path
    /// as a drop, via `sync_tab_layout`'s position diff.
    pub(super) fn move_active_tab_by(&mut self, delta: i32) -> bool {
        if self.vertical_tabs || self.strip_drag_active() {
            return false;
        }
        let Some(id) = self.tabs.active_id() else {
            return false;
        };
        let order: Vec<TabId> = self.tabs.tabs().iter().map(|t| t.id).collect();
        let Some(pos) = order.iter().position(|&t| t == id) else {
            return false;
        };
        let target = (pos as i32 + delta).clamp(0, order.len() as i32 - 1) as usize;
        if target == pos {
            return true;
        }
        self.commit_tab_move(id, target);
        true
    }

    // ------------------------------------------------------------ scroll

    /// Wheel over the strip: horizontalise and glide. The tick
    /// eases the adjustment to the target, so a wheel notch is a
    /// short smooth slide instead of a jump; touch keeps the
    /// scrolled window's own kinetic scrolling.
    pub(super) fn strip_wheel(&mut self, delta: f64) {
        let adj = self.tab_scroll.hadjustment();
        let max = (adj.upper() - adj.page_size()).max(adj.lower());
        if max <= adj.lower() {
            return;
        }
        let base = self.strip_motion.scroll_target.unwrap_or_else(|| adj.value());
        let target = (base + delta).clamp(adj.lower(), max);
        if motion_enabled(&self.storage) {
            self.strip_motion.scroll_target = Some(target);
            self.ensure_strip_tick();
        } else {
            adj.set_value(target);
        }
    }

    /// Window resized: re-run strip layout once per idle turn
    /// (coalesced), so tab width adapts without relayout storms
    /// during the resize drag itself.
    pub(super) fn strip_window_resized(&mut self, width: i32) {
        if self.vertical_tabs || self.strip_drag_active() {
            return;
        }
        if (width - self.strip_motion.last_window_width).abs() < 8
            || self.strip_motion.resize_idle_pending
        {
            return;
        }
        self.strip_motion.resize_idle_pending = true;
        let weak = self.me.clone();
        gtk::glib::idle_add_local_once(move || {
            with_app(&weak, |app| {
                app.strip_motion.resize_idle_pending = false;
                app.sync_tab_layout();
            });
        });
    }

    // ------------------------------------------------------------ tick

    /// One frame-clock tick. Returns `true` to keep ticking.
    fn strip_tick(&mut self, now_us: i64) -> bool {
        let dt_ms = match self.strip_motion.last_frame_us {
            Some(prev) => (now_us - prev) as f64 / 1000.0,
            None => 13.33,
        };
        self.strip_motion.last_frame_us = Some(now_us);
        let busy = self.strip_drag_active()
            || !self.strip_motion.anims.is_empty()
            || self.strip_motion.scroll_target.is_some();
        if busy && dt_ms > 0.0 {
            self.strip_motion.stats.push_interval_ms(dt_ms);
        }

        // FLIP slides.
        let mut anims = std::mem::take(&mut self.strip_motion.anims);
        anims.retain_mut(|anim| {
            let start = *anim.start_us.get_or_insert(now_us);
            let t = ((now_us - start) as f64 / 1000.0 / anim.duration_ms).clamp(0.0, 1.0);
            let eased = 1.0 - (1.0 - t).powi(3);
            let x = anim.from_x + (anim.to_x - anim.from_x) * eased;
            if anim.root.parent().as_ref() == Some(self.tab_box.upcast_ref()) {
                self.tab_box.move_(&anim.root, x.round() as i32, 0);
            }
            t < 1.0
        });
        self.strip_motion.anims = anims;

        // Drag: edge auto-scroll + neighbours easing to their gap.
        if self.strip_drag_active() {
            self.drag_tick(dt_ms);
        }

        // Smooth wheel scroll.
        if let Some(target) = self.strip_motion.scroll_target {
            let adj = self.tab_scroll.hadjustment();
            let cur = adj.value();
            let next = cur + (target - cur) * (1.0 - (-dt_ms / 45.0).exp());
            if (target - next).abs() < 0.5 {
                adj.set_value(target);
                self.strip_motion.scroll_target = None;
            } else {
                adj.set_value(next);
            }
        }

        // Drop settle finished: apply the model move now.
        if self.strip_motion.anims.is_empty() {
            if let Some((id, target)) = self.strip_motion.pending_commit.take() {
                self.commit_tab_move(id, target);
            }
        }

        let keep = self.strip_drag_active()
            || !self.strip_motion.anims.is_empty()
            || self.strip_motion.scroll_target.is_some();
        if !keep {
            self.strip_motion.tick_running = false;
            self.strip_motion.last_frame_us = None;
            if perf_log_enabled() && self.strip_motion.stats.frames() > 0 {
                eprintln!("[tabstrip-perf] {}", self.strip_motion.stats.report());
            }
            self.strip_motion.stats = FrameStats::default();
        }
        keep
    }

    fn drag_tick(&mut self, dt_ms: f64) {
        // Edge auto-scroll first: it shifts the content pointer.
        {
            let adj = self.tab_scroll.hadjustment();
            let page = adj.page_size();
            let max = (adj.upper() - page).max(adj.lower());
            if max > adj.lower() {
                let view_x = self
                    .strip_motion
                    .drag
                    .as_ref()
                    .map(|d| d.pointer_view_x)
                    .unwrap_or(0.0);
                let velocity = if view_x < EDGE_ZONE_PX {
                    -EDGE_SPEED_PX_S * (1.0 - view_x.max(0.0) / EDGE_ZONE_PX)
                } else if view_x > page - EDGE_ZONE_PX {
                    EDGE_SPEED_PX_S * (1.0 - (page - view_x).max(0.0) / EDGE_ZONE_PX)
                } else {
                    0.0
                };
                if velocity != 0.0 {
                    let next = (adj.value() + velocity * dt_ms / 1000.0)
                        .clamp(adj.lower(), max);
                    if (next - adj.value()).abs() > f64::EPSILON {
                        adj.set_value(next);
                        if let Some(drag) = self.strip_motion.drag.as_mut() {
                            drag.pointer_x = drag.pointer_view_x + next;
                            let px = drag.pointer_x;
                            drag.session.update(px);
                            let drag_x = drag.session.drag_x;
                            let id = drag.id;
                            if let Some(root) =
                                self.tab_uis.get(&id).map(|t| t.tab_root.clone())
                            {
                                self.tab_box.move_(&root, drag_x.round() as i32, 0);
                            }
                        }
                    }
                }
            }
        }

        // Neighbours ease toward their shifted slot; retargeting is
        // free because the target is recomputed every frame.
        let order: Vec<TabId> = self.tabs.tabs().iter().map(|t| t.id).collect();
        let Some(drag) = self.strip_motion.drag.as_mut() else {
            return;
        };
        let blend = 1.0 - (-dt_ms / 50.0).exp();
        let mut moves: Vec<(gtk::Box, i32)> = Vec::new();
        for (index, tab_id) in order.iter().enumerate() {
            if *tab_id == drag.id {
                continue;
            }
            let target = drag.session.visual_x(index);
            let cur = drag.current_x.get_mut(index);
            let Some(cur) = cur else { continue };
            *cur += (target - *cur) * blend;
            if (target - *cur).abs() < 0.5 {
                *cur = target;
            }
            if let Some(root) = self.tab_uis.get(tab_id).map(|t| t.tab_root.clone()) {
                moves.push((root, cur.round() as i32));
            }
        }
        for (root, x) in moves {
            self.tab_box.move_(&root, x, 0);
        }
    }
}
