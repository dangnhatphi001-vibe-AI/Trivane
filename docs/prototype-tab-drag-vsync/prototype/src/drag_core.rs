//! Pure tab-drag geometry / animation core — no GTK, no allocation in
//! the per-frame path beyond the small `Vec`s created once at drag
//! start. This is the piece proposed for `shadow-core` (or a pure
//! module in `ui/app/`) so the state machine is unit-testable without
//! a display. The GTK prototype in `main.rs` is only an adapter:
//! pointer/touch in, x-offsets out, paint cached surfaces.
//!
//! Model (Chromium-like, per research-ui-shell-vsync.md §6):
//! * widths + gap are frozen at drag start; layout never runs again
//!   until drop commits the new order once;
//! * the dragged tab follows the pointer 1:1 (no easing, no lag);
//! * neighbours slide to their new slot with a critically-damped
//!   spring, so re-targeting mid-slide keeps velocity (no restart
//!   jump when the target index flips back and forth);
//! * target index flips when the dragged tab's centre crosses
//!   ~0.53 of the way from its current slot centre to the
//!   neighbour's slot centre, plus 2 px hysteresis. (Crossing
//!   0.53 of the neighbour's own width instead would create a
//!   >200 px dead zone on the way back — caught by unit tests.)

/// Fraction of the neighbour's width the dragged centre must cross
/// before the insertion index flips (Chromium uses ~0.53).
pub const SWAP_FRACTION: f64 = 0.53;
/// Extra px past the threshold, kills index flicker on the boundary.
pub const HYSTERESIS_PX: f64 = 2.0;
/// Mouse drag threshold: below this it is still a click.
pub const MOUSE_THRESHOLD_PX: f64 = 4.0;
/// Touch threshold is larger and axis-locked: a mostly-vertical
/// touch belongs to strip scrolling, not to tab drag.
pub const TOUCH_THRESHOLD_PX: f64 = 6.0;
pub const TOUCH_REJECT_PX: f64 = 10.0;
/// Neighbour slide spring. Critically damped, omega chosen so a
/// 202 px slide visually settles in ~130-160 ms at 75 Hz.
pub const SPRING_OMEGA: f64 = 42.0;
/// Auto-scroll zone at each strip edge while dragging.
pub const AUTOSCROLL_EDGE_PX: f64 = 24.0;
pub const AUTOSCROLL_MAX_PX_S: f64 = 900.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PressDecision {
    /// Not enough movement yet; keep the click alive.
    Pending,
    /// Claim the sequence: this is a drag, suppress the click.
    Drag,
    /// Touch is scrolling the strip; deny the sequence for good.
    RejectScroll,
}

/// Decide from the offset since press. Mouse never rejects (the user
/// may move down then sideways; tear-off is a later phase), touch
/// rejects a vertical-dominant gesture so kinetic scrolling wins.
pub fn press_decision(dx: f64, dy: f64, touch: bool) -> PressDecision {
    if touch {
        if dy.abs() > TOUCH_REJECT_PX && dy.abs() > dx.abs() {
            return PressDecision::RejectScroll;
        }
        if dx.abs() > TOUCH_THRESHOLD_PX && dx.abs() > dy.abs() {
            return PressDecision::Drag;
        }
        PressDecision::Pending
    } else if dx.abs() > MOUSE_THRESHOLD_PX {
        PressDecision::Drag
    } else {
        PressDecision::Pending
    }
}

/// One drag session over a frozen strip geometry. Indices are
/// positions in the *original* order; `target` is the insertion
/// index the dragged tab would land at if dropped now.
#[derive(Clone, Debug)]
pub struct DragSession {
    widths: Vec<f64>,
    gap: f64,
    origin: usize,
    target: usize,
    /// Inclusive index bounds the dragged tab may move within
    /// (pinned-run clamp; `0..=n-1` when unconstrained).
    lo: usize,
    hi: usize,
    /// Pointer x relative to the dragged tab's left edge at grab.
    grab_offset: f64,
    drag_x: f64,
}

impl DragSession {
    pub fn new(
        widths: Vec<f64>,
        gap: f64,
        origin: usize,
        grab_offset: f64,
        lo: usize,
        hi: usize,
    ) -> Self {
        let n = widths.len();
        assert!(n > 0 && origin < n);
        let lo = lo.min(origin);
        let hi = hi.max(origin).min(n - 1);
        let mut s = DragSession {
            widths,
            gap,
            origin,
            target: origin,
            lo,
            hi,
            grab_offset,
            drag_x: 0.0,
        };
        s.drag_x = s.slot_x(origin);
        s
    }

    pub fn origin(&self) -> usize {
        self.origin
    }
    pub fn target(&self) -> usize {
        self.target
    }
    pub fn drag_x(&self) -> f64 {
        self.drag_x
    }
    pub fn total_width(&self) -> f64 {
        self.widths.iter().sum::<f64>() + self.gap * (self.widths.len() - 1) as f64
    }

    /// Left edge of slot `i` in the original order.
    pub fn slot_x(&self, i: usize) -> f64 {
        self.widths[..i].iter().sum::<f64>() + self.gap * i as f64
    }

    /// Visual order if dropped now: original order with `origin`
    /// moved to `target`. Written into `out` (no per-frame alloc).
    pub fn visual_order(&self, out: &mut Vec<usize>) {
        out.clear();
        out.extend(0..self.widths.len());
        let id = out.remove(self.origin);
        out.insert(self.target, id);
    }

    /// Slot left edges in visual order (slot k holds visual_order[k]).
    /// Widths travel with their tab, so slots shift when a narrow
    /// pinned tab swaps with a wide one.
    pub fn visual_slot_x(&self, order: &[usize], out: &mut Vec<f64>) {
        out.clear();
        let mut x = 0.0;
        for &tab in order {
            out.push(x);
            x += self.widths[tab] + self.gap;
        }
    }

    /// Where tab `tab` (original index) should rest visually now.
    /// For the dragged tab this is its drop slot (the gap), not its
    /// pointer position.
    pub fn rest_x(&self, tab: usize, order: &[usize], slots: &[f64]) -> f64 {
        let pos = order.iter().position(|&t| t == tab).unwrap_or(tab);
        slots[pos]
    }

    fn clamp_drag_x(&self, x: f64) -> f64 {
        let min = self.slot_x(self.lo);
        let max = self.slot_x(self.hi) + self.widths[self.hi] - self.widths[self.origin];
        x.clamp(min, max.max(min))
    }

    /// Feed the pointer position in strip-content coordinates.
    /// Returns true if the target index changed (neighbours must
    /// re-target their springs). Dragged x is updated 1:1.
    pub fn pointer_move(&mut self, pointer_x: f64) -> bool {
        self.drag_x = self.clamp_drag_x(pointer_x - self.grab_offset);
        let centre = self.drag_x + self.widths[self.origin] / 2.0;
        let mut order = Vec::new();
        let mut slots = Vec::new();
        let mut changed = false;
        loop {
            self.visual_order(&mut order);
            self.visual_slot_x(&order, &mut slots);
            let slot_centre = |pos: usize| slots[pos] + self.widths[order[pos]] / 2.0;
            if self.target < self.hi {
                let (here, next) = (slot_centre(self.target), slot_centre(self.target + 1));
                let threshold = here + SWAP_FRACTION * (next - here) + HYSTERESIS_PX;
                if centre > threshold {
                    self.target += 1;
                    changed = true;
                    continue;
                }
            }
            if self.target > self.lo {
                let (here, prev) = (slot_centre(self.target), slot_centre(self.target - 1));
                let threshold = here - SWAP_FRACTION * (here - prev) - HYSTERESIS_PX;
                if centre < threshold {
                    self.target -= 1;
                    changed = true;
                    continue;
                }
            }
            break;
        }
        changed
    }

    /// Cancel (Esc): target snaps back to origin; caller springs the
    /// dragged tab home instead of following the pointer.
    pub fn cancel(&mut self) {
        self.target = self.origin;
    }
}

/// Contiguous run of equal `pinned` flag containing `origin`:
/// a pinned tab may only reorder inside its pinned run and a normal
/// tab may not be dragged into it. If pinned tabs are scattered
/// (current horizontal strip does not sort them), each run is its
/// own clamp — no invented reordering.
pub fn pinned_run_bounds(pinned: &[bool], origin: usize) -> (usize, usize) {
    let flag = pinned[origin];
    let mut lo = origin;
    while lo > 0 && pinned[lo - 1] == flag {
        lo -= 1;
    }
    let mut hi = origin;
    while hi + 1 < pinned.len() && pinned[hi + 1] == flag {
        hi += 1;
    }
    (lo, hi)
}

/// Critically-damped spring for one neighbour's x. Re-targeting is
/// free: change `to`, velocity carries over.
#[derive(Clone, Copy, Debug)]
pub struct Slide {
    pub x: f64,
    pub v: f64,
    pub to: f64,
}

impl Slide {
    pub fn new(x: f64) -> Self {
        Slide { x, v: 0.0, to: x }
    }
    pub fn retarget(&mut self, to: f64) {
        self.to = to;
    }
    pub fn settled(&self) -> bool {
        (self.x - self.to).abs() < 0.5 && self.v.abs() < 10.0
    }
    /// Advance by `dt_s` (frame interval, clamped by caller to
    /// <= 1/30 so a hitch cannot destabilise the integrator).
    /// Returns true while still moving. `reduced_motion` snaps.
    pub fn step(&mut self, dt_s: f64, reduced_motion: bool) -> bool {
        if reduced_motion {
            self.x = self.to;
            self.v = 0.0;
            return false;
        }
        if self.settled() {
            self.x = self.to;
            self.v = 0.0;
            return false;
        }
        // Semi-implicit Euler, zeta = 1: a = w^2 (to-x) - 2w v.
        // Substep at <=1/120 s so a 30 Hz hitch (dt clamped to
        // 1/30) cannot make the integrator oscillate.
        let dt = dt_s.clamp(0.0, 1.0 / 30.0);
        let steps = ((dt * 120.0).ceil() as u32).max(1);
        let h = dt / steps as f64;
        for _ in 0..steps {
            let a = SPRING_OMEGA * SPRING_OMEGA * (self.to - self.x)
                - 2.0 * SPRING_OMEGA * self.v;
            self.v += a * h;
            self.x += self.v * h;
        }
        if self.settled() {
            self.x = self.to;
            self.v = 0.0;
            false
        } else {
            true
        }
    }
}

/// Auto-scroll velocity (px/s, signed) for a pointer at viewport x
/// `px` in a viewport `viewport_w` wide. Quadratic ramp inside the
/// edge zone so entering it does not lurch.
pub fn autoscroll_velocity(px: f64, viewport_w: f64) -> f64 {
    if px < AUTOSCROLL_EDGE_PX {
        let depth = ((AUTOSCROLL_EDGE_PX - px) / AUTOSCROLL_EDGE_PX).clamp(0.0, 1.0);
        -AUTOSCROLL_MAX_PX_S * depth * depth
    } else if px > viewport_w - AUTOSCROLL_EDGE_PX {
        let depth =
            ((px - (viewport_w - AUTOSCROLL_EDGE_PX)) / AUTOSCROLL_EDGE_PX).clamp(0.0, 1.0);
        AUTOSCROLL_MAX_PX_S * depth * depth
    } else {
        0.0
    }
}

/// Motion-event coalescer: the compositor may deliver several
/// motion events per frame; only the newest matters. The tick
/// callback consumes one point per frame, so input->paint latency
/// is at most one frame and no event queue builds up.
#[derive(Clone, Copy, Debug, Default)]
pub struct MotionCoalescer {
    latest: Option<(f64, f64)>,
}

impl MotionCoalescer {
    pub fn push(&mut self, x: f64, y: f64) {
        self.latest = Some((x, y));
    }
    pub fn take(&mut self) -> Option<(f64, f64)> {
        self.latest.take()
    }
    pub fn peek(&self) -> Option<(f64, f64)> {
        self.latest
    }
}

/// Frame-interval / CPU statistics for the M1 gate: judge by p95
/// interval and dropped frames (>20 ms at 75 Hz), not mean fps.
#[derive(Clone, Debug, Default)]
pub struct FrameStats {
    pub intervals_ms: Vec<f64>,
    pub cpu_ms: Vec<f64>,
}

impl FrameStats {
    pub fn record(&mut self, interval_ms: f64, cpu_ms: f64) {
        if interval_ms > 0.0 {
            self.intervals_ms.push(interval_ms);
        }
        self.cpu_ms.push(cpu_ms);
    }
    fn percentile(sorted: &[f64], q: f64) -> f64 {
        if sorted.is_empty() {
            return 0.0;
        }
        let idx = ((sorted.len() - 1) as f64 * q).round() as usize;
        sorted[idx]
    }
    pub fn summary(&self) -> StatsSummary {
        let mut iv = self.intervals_ms.clone();
        let mut cpu = self.cpu_ms.clone();
        iv.sort_by(|a, b| a.partial_cmp(b).unwrap());
        cpu.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let dropped = iv.iter().filter(|&&v| v > 20.0).count();
        StatsSummary {
            frames: iv.len(),
            interval_p50: Self::percentile(&iv, 0.50),
            interval_p95: Self::percentile(&iv, 0.95),
            interval_p99: Self::percentile(&iv, 0.99),
            interval_max: iv.last().copied().unwrap_or(0.0),
            dropped_pct: if iv.is_empty() {
                0.0
            } else {
                dropped as f64 * 100.0 / iv.len() as f64
            },
            cpu_p50: Self::percentile(&cpu, 0.50),
            cpu_p95: Self::percentile(&cpu, 0.95),
            cpu_max: cpu.last().copied().unwrap_or(0.0),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct StatsSummary {
    pub frames: usize,
    pub interval_p50: f64,
    pub interval_p95: f64,
    pub interval_p99: f64,
    pub interval_max: f64,
    pub dropped_pct: f64,
    pub cpu_p50: f64,
    pub cpu_p95: f64,
    pub cpu_max: f64,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strip(n: usize) -> DragSession {
        DragSession::new(vec![200.0; n], 2.0, 0, 100.0, 0, n - 1)
    }

    #[test]
    fn click_thresholds() {
        assert_eq!(press_decision(3.0, 0.0, false), PressDecision::Pending);
        assert_eq!(press_decision(5.0, 0.0, false), PressDecision::Drag);
        // Mouse may wander down first; never rejected.
        assert_eq!(press_decision(1.0, 60.0, false), PressDecision::Pending);
        // Touch: horizontal claims, vertical scrolls.
        assert_eq!(press_decision(8.0, 2.0, true), PressDecision::Drag);
        assert_eq!(
            press_decision(2.0, 14.0, true),
            PressDecision::RejectScroll
        );
        assert_eq!(press_decision(8.0, 9.0, true), PressDecision::Pending);
    }

    #[test]
    fn drag_follows_pointer_1_to_1_and_clamps() {
        let mut s = strip(12);
        s.pointer_move(350.0); // grab offset 100 -> x=250
        assert_eq!(s.drag_x(), 250.0);
        s.pointer_move(-500.0);
        assert_eq!(s.drag_x(), 0.0);
        s.pointer_move(99_999.0);
        // Right edge of last slot minus own width.
        assert_eq!(s.drag_x(), 11.0 * 202.0);
    }

    #[test]
    fn swap_threshold_and_hysteresis() {
        let mut s = strip(12);
        // Centre must pass 100 + 0.53*202 + 2 = 209.06,
        // i.e. drag_x > 109.06. Just below: no swap.
        assert!(!s.pointer_move(100.0 + 108.0));
        assert_eq!(s.target(), 0);
        assert!(s.pointer_move(100.0 + 111.0));
        assert_eq!(s.target(), 1);
        // Hysteresis dead zone on the way back is ~16 px, not
        // hundreds: at drag_x=100 (centre 200) target stays 1,
        // at drag_x=80 (centre 180 < 302-109.06) it flips home.
        s.pointer_move(100.0 + 100.0);
        assert_eq!(s.target(), 1);
        s.pointer_move(100.0 + 80.0);
        assert_eq!(s.target(), 0);
    }

    #[test]
    fn fast_drag_swaps_many_and_order_is_permutation() {
        let mut s = strip(12);
        assert!(s.pointer_move(100.0 + 10.0 * 202.0));
        assert_eq!(s.target(), 10);
        let mut order = Vec::new();
        s.visual_order(&mut order);
        assert_eq!(order[10], 0);
        let mut sorted = order.clone();
        sorted.sort_unstable();
        assert_eq!(sorted, (0..12).collect::<Vec<_>>());
        // Neighbour rest positions are exactly the slot grid.
        let mut slots = Vec::new();
        s.visual_slot_x(&order, &mut slots);
        for (k, &x) in slots.iter().enumerate() {
            assert_eq!(x, k as f64 * 202.0);
        }
    }

    #[test]
    fn variable_widths_slots_travel_with_tab() {
        // Pinned 48px + two 200px.
        let mut s = DragSession::new(vec![48.0, 200.0, 200.0], 2.0, 1, 100.0, 0, 2);
        s.pointer_move(50.0 + 100.0 + 202.0);
        assert_eq!(s.target(), 2);
        let mut order = Vec::new();
        s.visual_order(&mut order);
        assert_eq!(order, vec![0, 2, 1]);
        let mut slots = Vec::new();
        s.visual_slot_x(&order, &mut slots);
        assert_eq!(slots, vec![0.0, 50.0, 252.0]);
        assert_eq!(s.rest_x(1, &order, &slots), 252.0);
    }

    #[test]
    fn pinned_run_clamp() {
        let pinned = [true, true, false, false, true];
        assert_eq!(pinned_run_bounds(&pinned, 0), (0, 1));
        assert_eq!(pinned_run_bounds(&pinned, 2), (2, 3));
        assert_eq!(pinned_run_bounds(&pinned, 4), (4, 4));
        // A normal tab cannot be dragged into the pinned run.
        let (lo, hi) = pinned_run_bounds(&pinned, 2);
        let mut s = DragSession::new(vec![200.0; 5], 2.0, 2, 100.0, lo, hi);
        s.pointer_move(-1000.0);
        assert_eq!(s.target(), 2);
        assert_eq!(s.drag_x(), 2.0 * 202.0);
    }

    #[test]
    fn cancel_returns_target_home() {
        let mut s = strip(6);
        s.pointer_move(100.0 + 3.0 * 202.0);
        assert_eq!(s.target(), 3);
        s.cancel();
        assert_eq!(s.target(), 0);
    }

    #[test]
    fn spring_settles_without_overshoot_at_75hz() {
        let mut slide = Slide::new(202.0);
        slide.retarget(0.0);
        let dt = 1.0 / 75.0;
        let mut frames = 0;
        let mut min_x = f64::MAX;
        while slide.step(dt, false) {
            frames += 1;
            min_x = min_x.min(slide.x);
            assert!(frames < 60, "spring must settle");
        }
        assert_eq!(slide.x, 0.0);
        assert!(min_x > -1.0, "no visible overshoot, min {min_x}");
        // Visually settled (<2 px tail) well inside 200 ms;
        // exact snap may take a few frames longer.
        assert!((8..=18).contains(&frames), "frames={frames}");
    }

    #[test]
    fn spring_retarget_keeps_velocity() {
        let mut slide = Slide::new(0.0);
        slide.retarget(202.0);
        for _ in 0..4 {
            slide.step(1.0 / 75.0, false);
        }
        let v_before = slide.v;
        assert!(v_before > 0.0);
        slide.retarget(0.0); // flip back mid-flight
        assert_eq!(slide.v, v_before, "velocity must carry over");
        let mut frames = 0;
        while slide.step(1.0 / 75.0, false) {
            frames += 1;
            assert!(frames < 60);
        }
        assert_eq!(slide.x, 0.0);
    }

    #[test]
    fn reduced_motion_snaps() {
        let mut slide = Slide::new(0.0);
        slide.retarget(202.0);
        assert!(!slide.step(1.0 / 75.0, true));
        assert_eq!(slide.x, 202.0);
    }

    #[test]
    fn autoscroll_ramp() {
        assert_eq!(autoscroll_velocity(400.0, 800.0), 0.0);
        assert!(autoscroll_velocity(23.0, 800.0) < 0.0);
        assert_eq!(autoscroll_velocity(0.0, 800.0), -AUTOSCROLL_MAX_PX_S);
        assert_eq!(autoscroll_velocity(800.0, 800.0), AUTOSCROLL_MAX_PX_S);
        // Gentle at the zone edge.
        assert!(autoscroll_velocity(20.0, 800.0).abs() < 100.0);
    }

    #[test]
    fn coalescer_keeps_newest_only() {
        let mut c = MotionCoalescer::default();
        c.push(1.0, 1.0);
        c.push(2.0, 2.0);
        c.push(3.0, 3.0);
        assert_eq!(c.take(), Some((3.0, 3.0)));
        assert_eq!(c.take(), None);
    }

    #[test]
    fn frame_stats_gate_numbers() {
        let mut st = FrameStats::default();
        for _ in 0..90 {
            st.record(13.33, 1.0);
        }
        for _ in 0..10 {
            st.record(26.66, 3.0); // dropped a 75 Hz beat
        }
        let s = st.summary();
        assert_eq!(s.frames, 100);
        assert!((s.dropped_pct - 10.0).abs() < 0.01);
        assert!(s.interval_p95 > 20.0);
        assert_eq!(s.cpu_p50, 1.0);
    }
}
