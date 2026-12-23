//! Pure tab-strip geometry + drag state machine (M1, 22/12/2026).
//!
//! No GTK types here on purpose: the strip layout math (adaptive tab
//! width, slot positions, drag target index with Chromium-style
//! threshold + hysteresis, neighbour "make room" offsets) and the
//! frame-interval ruler are unit-testable without a display, and the
//! same math ports unchanged to a future GTK4 strip (transform
//! instead of `GtkFixed::move_`).
//!
//! Invariants the GTK layer relies on:
//! * While dragging, every tab keeps the width frozen at drag start;
//!   only X offsets change, so no relayout happens per frame.
//! * The dragged tab follows the pointer 1:1 (no easing); neighbours
//!   animate to their shifted slot (handled by the tick callback).
//! * Pinned tabs only reorder inside the pinned range, normal tabs
//!   never enter it (clamped target index).

/// Widest a tab gets when the strip has room (Chrome caps ~240;
/// 192 keeps title+badge+close readable on the 75 Hz target PC
/// while fitting more tabs before shrinking starts).
pub const TAB_WIDTH_MAX: f64 = 192.0;
/// Narrowest before the strip scrolls instead of shrinking further.
pub const TAB_WIDTH_MIN: f64 = 72.0;
/// Gap between neighbouring pills.
pub const TAB_GAP: f64 = 2.0;
/// Pointer travel (px) before a press becomes a drag; below this a
/// press is still a plain click (and the close button stays safe).
pub const DRAG_THRESHOLD_PX: f64 = 4.0;
/// Fraction of a tab the dragged tab's centre must cross before the
/// target index flips (Chromium uses ~0.53 of the effective width).
pub const TARGET_CROSS_FRACTION: f64 = 0.53;
/// Extra px past the boundary required to flip, so the target does
/// not oscillate when the pointer hovers exactly on a boundary.
pub const TARGET_HYSTERESIS_PX: f64 = 2.0;

/// Equal tab width for `count` tabs in `available` px of strip.
/// Shrinks Chrome-style as tabs pile up, floors at
/// [`TAB_WIDTH_MIN`] (past that the strip scrolls), caps at
/// [`TAB_WIDTH_MAX`]. Unknown/zero available (before first
/// allocation) yields the cap.
pub fn tab_width(available: f64, count: usize) -> f64 {
    if count == 0 || available <= 0.0 {
        return TAB_WIDTH_MAX;
    }
    let gaps = TAB_GAP * (count - 1) as f64;
    ((available - gaps) / count as f64).clamp(TAB_WIDTH_MIN, TAB_WIDTH_MAX)
}

/// Total strip content width for `count` tabs of `width`.
pub fn strip_width(count: usize, width: f64) -> f64 {
    if count == 0 {
        0.0
    } else {
        count as f64 * width + (count - 1) as f64 * TAB_GAP
    }
}

/// Left edge of slot `index` for tabs of `width`.
pub fn slot_x(index: usize, width: f64) -> f64 {
    index as f64 * (width + TAB_GAP)
}

/// One in-flight drag. Coordinates are strip-content px (the
/// `GtkFixed` child space), so scrolling does not change the math.
#[derive(Clone, Debug)]
pub struct DragSession {
    /// Index the tab started at.
    pub origin: usize,
    /// Index it would land at if dropped now.
    pub target: usize,
    /// Tab count frozen at drag start.
    pub count: usize,
    /// Tab width frozen at drag start.
    pub width: f64,
    /// Pointer offset inside the tab at press time.
    pub grab_offset: f64,
    /// Current left edge of the dragged tab (pointer 1:1, clamped).
    pub drag_x: f64,
    /// Inclusive index range the target may move in (pinned fence).
    pub range: (usize, usize),
    /// True once the pointer passed [`DRAG_THRESHOLD_PX`].
    pub active: bool,
    press_x: f64,
}

impl DragSession {
    /// `pinned_count` tabs lead the strip; a pinned tab's range is
    /// the pinned block, a normal tab's range starts after it.
    pub fn begin(
        origin: usize,
        count: usize,
        width: f64,
        pinned_count: usize,
        pointer_x: f64,
    ) -> Self {
        let origin = origin.min(count.saturating_sub(1));
        let range = if origin < pinned_count {
            (0, pinned_count.saturating_sub(1))
        } else {
            (pinned_count.min(count.saturating_sub(1)), count.saturating_sub(1))
        };
        Self {
            origin,
            target: origin,
            count,
            width,
            grab_offset: (pointer_x - slot_x(origin, width)).clamp(0.0, width),
            drag_x: slot_x(origin, width),
            range,
            active: false,
            press_x: pointer_x,
        }
    }

    /// Feed the latest pointer position. Returns `true` when the
    /// target index changed (neighbours must retarget). Before the
    /// threshold this only arms `active`; the tab does not move, so
    /// a click never nudges the strip.
    pub fn update(&mut self, pointer_x: f64) -> bool {
        if !self.active {
            if (pointer_x - self.press_x).abs() < DRAG_THRESHOLD_PX {
                return false;
            }
            self.active = true;
        }
        let max_x = strip_width(self.count, self.width) - self.width;
        self.drag_x = (pointer_x - self.grab_offset).clamp(0.0, max_x.max(0.0));
        let next = self.target_for(self.drag_x);
        let changed = next != self.target;
        self.target = next;
        changed
    }

    fn target_for(&self, drag_x: f64) -> usize {
        if self.count <= 1 {
            return 0;
        }
        let step = self.width + TAB_GAP;
        // Centre crossing: the flip boundary between slot i and
        // i+1 sits TARGET_CROSS_FRACTION of a step past slot i's
        // centre, so the dragged centre must travel 53% of a tab
        // width before neighbours swap (Chromium's threshold).
        let centre = drag_x + self.width / 2.0;
        let boundary = |i: usize| {
            slot_x(i, self.width) + self.width / 2.0 + TARGET_CROSS_FRACTION * step
        };
        let raw = ((centre - self.width / 2.0 - TARGET_CROSS_FRACTION * step) / step).floor()
            as i64
            + 1;
        let mut candidate = raw.clamp(0, self.count as i64 - 1) as usize;
        // Hysteresis against the current target: require the centre
        // to be TARGET_HYSTERESIS_PX past the flip boundary.
        if candidate > self.target {
            if centre < boundary(self.target) + TARGET_HYSTERESIS_PX {
                candidate = self.target;
            }
        } else if candidate < self.target {
            if centre > boundary(self.target - 1) - TARGET_HYSTERESIS_PX {
                candidate = self.target;
            }
        }
        candidate.clamp(self.range.0, self.range.1)
    }

    /// Where tab `index` should visually sit right now: the dragged
    /// tab at `drag_x`, neighbours shifted one slot to open the
    /// drop gap, everyone else home. This is the whole "tabs slide
    /// out of the way" rule; the GTK layer only eases toward it.
    pub fn visual_x(&self, index: usize) -> f64 {
        if index == self.origin {
            return self.drag_x;
        }
        let slot = if self.origin < self.target && index > self.origin && index <= self.target {
            index - 1
        } else if self.target < self.origin && index >= self.target && index < self.origin {
            index + 1
        } else {
            index
        };
        slot_x(slot, self.width)
    }
}

/// Frame-interval ruler (M0): collects present-to-present intervals
/// during a drag/animation and summarises them the way the plan's
/// gate is written — p95 interval and dropped-frame share, not a
/// flattering average FPS.
#[derive(Clone, Debug, Default)]
pub struct FrameStats {
    intervals_ms: Vec<f64>,
}

impl FrameStats {
    pub fn push_interval_ms(&mut self, ms: f64) {
        // Ignore tab-switch / first-frame gaps; a real dropped frame
        // at 75 Hz is ~26 ms, anything past 250 ms is not motion.
        if ms > 0.0 && ms < 250.0 {
            self.intervals_ms.push(ms);
        }
    }

    pub fn frames(&self) -> usize {
        self.intervals_ms.len()
    }

    fn percentile(&self, q: f64) -> f64 {
        if self.intervals_ms.is_empty() {
            return 0.0;
        }
        let mut sorted = self.intervals_ms.clone();
        sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let idx = ((sorted.len() - 1) as f64 * q).round() as usize;
        sorted[idx]
    }

    pub fn p50_ms(&self) -> f64 {
        self.percentile(0.50)
    }

    pub fn p95_ms(&self) -> f64 {
        self.percentile(0.95)
    }

    /// Share of intervals over 20 ms (≈ a missed 75 Hz beat).
    pub fn dropped_pct(&self) -> f64 {
        if self.intervals_ms.is_empty() {
            return 0.0;
        }
        let dropped = self.intervals_ms.iter().filter(|&&ms| ms > 20.0).count();
        dropped as f64 * 100.0 / self.intervals_ms.len() as f64
    }

    pub fn mean_fps(&self) -> f64 {
        if self.intervals_ms.is_empty() {
            return 0.0;
        }
        let mean = self.intervals_ms.iter().sum::<f64>() / self.intervals_ms.len() as f64;
        if mean > 0.0 {
            1000.0 / mean
        } else {
            0.0
        }
    }

    /// One-line gate report: `frames=… fps=… p50=…ms p95=…ms dropped=…%`.
    pub fn report(&self) -> String {
        format!(
            "frames={} fps={:.1} p50={:.2}ms p95={:.2}ms dropped={:.2}%",
            self.frames(),
            self.mean_fps(),
            self.p50_ms(),
            self.p95_ms(),
            self.dropped_pct()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn width_shrinks_then_floors_then_caps() {
        assert_eq!(tab_width(2000.0, 5), TAB_WIDTH_MAX);
        assert_eq!(tab_width(0.0, 5), TAB_WIDTH_MAX);
        let w = tab_width(1000.0, 8);
        assert!((w - 123.25).abs() < 0.01, "w={w}");
        assert_eq!(tab_width(1000.0, 40), TAB_WIDTH_MIN);
        assert_eq!(strip_width(0, 100.0), 0.0);
        assert_eq!(strip_width(3, 100.0), 304.0);
        assert_eq!(slot_x(2, 100.0), 204.0);
    }

    #[test]
    fn press_below_threshold_does_not_move_tab() {
        let mut s = DragSession::begin(1, 5, 100.0, 0, 140.0);
        assert!(!s.update(143.0));
        assert!(!s.active);
        assert_eq!(s.drag_x, slot_x(1, 100.0));
        assert_eq!(s.target, 1);
    }

    #[test]
    fn drag_right_opens_gap_and_targets_last() {
        let mut s = DragSession::begin(0, 5, 100.0, 0, 50.0);
        s.update(50.0 + 4.0 * 102.0); // centre over last slot
        assert!(s.active);
        assert_eq!(s.target, 4);
        // Neighbours shifted one slot left, gap at the end.
        assert_eq!(s.visual_x(1), slot_x(0, 100.0));
        assert_eq!(s.visual_x(4), slot_x(3, 100.0));
        assert_eq!(s.visual_x(0), s.drag_x);
    }

    #[test]
    fn drag_left_and_clamp_at_edges() {
        let mut s = DragSession::begin(4, 5, 100.0, 0, 458.0);
        s.update(-500.0);
        assert_eq!(s.drag_x, 0.0);
        assert_eq!(s.target, 0);
        assert_eq!(s.visual_x(0), slot_x(1, 100.0));
        s.update(5000.0);
        assert_eq!(s.drag_x, strip_width(5, 100.0) - 100.0);
        assert_eq!(s.target, 4);
    }

    #[test]
    fn target_needs_crossing_plus_hysteresis() {
        // Width 100, origin 0, grab at centre. Boundary to target 1:
        // centre > 50 + 0.53*102 + 2 = 106.06 -> pointer past that.
        let mut s = DragSession::begin(0, 5, 100.0, 0, 50.0);
        s.update(104.0);
        assert_eq!(s.target, 0, "not yet past boundary+hysteresis");
        s.update(107.0);
        assert_eq!(s.target, 1);
        // Coming back needs centre < 104.06-2=102.06.
        s.update(104.0);
        assert_eq!(s.target, 1, "hysteresis holds target");
        s.update(102.0);
        assert_eq!(s.target, 0);
    }

    #[test]
    fn pinned_fence_both_ways() {
        // 2 pinned of 6: normal tab cannot enter slots 0..1.
        let mut s = DragSession::begin(3, 6, 100.0, 2, 356.0);
        s.update(-100.0);
        assert_eq!(s.target, 2);
        // Pinned tab cannot leave the pinned block.
        let mut p = DragSession::begin(0, 6, 100.0, 2, 50.0);
        p.update(2000.0);
        assert_eq!(p.target, 1);
    }

    #[test]
    fn frame_stats_gate_numbers() {
        let mut st = FrameStats::default();
        for _ in 0..95 {
            st.push_interval_ms(13.33);
        }
        for _ in 0..5 {
            st.push_interval_ms(26.66);
        }
        st.push_interval_ms(900.0); // ignored: not motion
        assert_eq!(st.frames(), 100);
        assert!((st.p50_ms() - 13.33).abs() < 0.01);
        assert!((st.dropped_pct() - 5.0).abs() < 0.01);
        assert!(st.mean_fps() > 70.0 && st.mean_fps() < 75.0);
        assert!(st.report().contains("p95="));
    }

    #[test]
    fn drag_update_is_cheap() {
        // Logic budget: a motion update must be far under the
        // 0.5 ms input slice of the 13.3 ms frame. 20k updates
        // (with visual_x for 12 tabs each) should take milliseconds
        // total even on the i3-4350; assert a generous ceiling and
        // print the real number for the report.
        let mut s = DragSession::begin(0, 12, 120.0, 0, 60.0);
        let t0 = std::time::Instant::now();
        let mut acc = 0.0;
        for i in 0..20_000 {
            let x = 60.0 + (i % 1200) as f64;
            s.update(x);
            for idx in 0..12 {
                acc += s.visual_x(idx);
            }
        }
        let elapsed = t0.elapsed();
        println!(
            "drag logic: 20k updates x12 tabs in {:?} ({:.0} ns/update), acc={acc:.0}",
            elapsed,
            elapsed.as_nanos() as f64 / 20_000.0
        );
        assert!(elapsed.as_millis() < 200, "drag logic too slow: {elapsed:?}");
    }
}
