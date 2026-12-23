//! Pure drag geometry / state math for the overlay tab-drag prototype.
//!
//! No GTK types here: this is the part that would move into
//! `shadow-core` (or a pure module) so it can be unit-tested without a
//! display. All coordinates are CSS/logical pixels in "strip content"
//! space (i.e. including the scrolled window's horizontal offset)
//! unless a function says otherwise.

/// Pointer travel (px) before a press becomes a drag. Below this the
/// press is a plain click (select tab). Chrome uses ~4-5 px.
pub const DRAG_THRESHOLD_PX: f64 = 4.0;

/// Extra distance past a neighbour's centre required before the
/// insertion index flips, so the placeholder does not oscillate when
/// the pointer sits exactly on a boundary.
pub const HYSTERESIS_PX: f64 = 2.0;

/// Distance from the viewport edge where strip auto-scroll starts.
pub const AUTOSCROLL_EDGE_PX: f64 = 24.0;

/// Max auto-scroll speed, px per second, at the very edge.
pub const AUTOSCROLL_MAX_PX_PER_SEC: f64 = 900.0;

pub fn ease_out_cubic(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

/// X of the dragged tab's left edge: pointer minus where inside the tab
/// the user grabbed it, clamped so the tab never leaves the strip's
/// content range. The tab tracks the pointer 1:1 — no easing, ever.
pub fn clamp_drag_x(pointer_x: f64, grab_offset_x: f64, min_x: f64, max_x: f64) -> f64 {
    (pointer_x - grab_offset_x).clamp(min_x, max_x.max(min_x))
}

/// Insertion index (0..=remaining.len()) for the placeholder, given the
/// dragged tab's centre and the frozen centres of the *remaining* tabs
/// in their original slots.
///
/// Rule (Chromium-like): the placeholder sits after every remaining tab
/// whose centre the dragged centre has passed. Hysteresis is applied
/// relative to `current` so crossing back requires travelling
/// `HYSTERESIS_PX` past the boundary in the other direction.
pub fn insertion_index(drag_centre_x: f64, remaining_centres: &[f64], current: usize) -> usize {
    let raw = remaining_centres
        .iter()
        .filter(|&&c| drag_centre_x > c)
        .count();
    if raw > current {
        // Moving right: must clear the next centre by the hysteresis.
        // remaining_centres[current] is the first centre not yet passed
        // at the old index... except when raw jumps several slots at
        // once (fast flick): then the pointer is far past, accept.
        if raw == current + 1
            && drag_centre_x < remaining_centres[current] + HYSTERESIS_PX
        {
            return current;
        }
        raw
    } else if raw < current {
        // Moving left: symmetric guard on the centre just re-crossed.
        if raw + 1 == current
            && drag_centre_x > remaining_centres[raw] - HYSTERESIS_PX
        {
            return current;
        }
        raw
    } else {
        current
    }
}

/// Clamp an insertion index to the region the dragged tab may enter.
/// Pinned tabs reorder only inside the pinned region
/// `[0, pinned_count]`; normal tabs only inside
/// `[pinned_count, total]` (indices are in the list *without* the
/// dragged tab, so `total` here is remaining.len()).
#[allow(dead_code)] // wired at integration; prototype tabs are unpinned
pub fn clamp_insertion(
    index: usize,
    dragged_pinned: bool,
    pinned_remaining: usize,
    remaining_len: usize,
) -> usize {
    if dragged_pinned {
        index.min(pinned_remaining)
    } else {
        index.clamp(pinned_remaining.min(remaining_len), remaining_len)
    }
}

/// Natural (layout) left edges for a row of frozen-width children in a
/// GtkBox with `spacing`, in box order. Used to compute FLIP offsets
/// without waiting for a size-allocate round-trip.
pub fn natural_xs(widths: &[i32], spacing: i32) -> Vec<i32> {
    let mut xs = Vec::with_capacity(widths.len());
    let mut x = 0;
    for &w in widths {
        xs.push(x);
        x += w + spacing;
    }
    xs
}

/// Paint offset for one sibling in a FLIP slide: where it appears now
/// minus where layout just put it. Animating the offset to 0 (applied
/// as cairo_translate in the wrapper's draw handler) slides it home
/// with zero relayout.
///
/// The margin-based alternative is broken in GtkBox and was removed
/// after the prototype proved it: giving siblings visual offsets via
/// margin_start needs a compensating negative margin of
/// -(tab_width + spacing) on the placeholder (or on the first shifted
/// tab when dragging left). That exceeds the tab width, so GTK clamps
/// the allocation (placeholder squeezed to ~2px), emits
/// adjust_size_allocation warnings, and following tabs jump. Paint
/// offset has no such limit.
pub fn flip_offset(visual_x: i32, natural_x: i32) -> i32 {
    visual_x - natural_x
}

/// Auto-scroll velocity (px/sec, signed) for a pointer at
/// `pointer_viewport_x` inside a viewport `viewport_w` wide. Zero
/// outside the edge zones, ramping linearly to the max at the edge.
pub fn autoscroll_velocity(pointer_viewport_x: f64, viewport_w: f64) -> f64 {
    if pointer_viewport_x < AUTOSCROLL_EDGE_PX {
        let depth = (AUTOSCROLL_EDGE_PX - pointer_viewport_x) / AUTOSCROLL_EDGE_PX;
        -AUTOSCROLL_MAX_PX_PER_SEC * depth.clamp(0.0, 1.0)
    } else if pointer_viewport_x > viewport_w - AUTOSCROLL_EDGE_PX {
        let depth =
            (pointer_viewport_x - (viewport_w - AUTOSCROLL_EDGE_PX)) / AUTOSCROLL_EDGE_PX;
        AUTOSCROLL_MAX_PX_PER_SEC * depth.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// A retargetable 1-D animation: `retarget` starts from the *current*
/// interpolated value, so rapid insertion-index changes never jump.
#[derive(Debug, Clone, Copy)]
pub struct Anim {
    pub from: f64,
    pub to: f64,
    pub start_ms: f64,
    pub duration_ms: f64,
}

impl Anim {
    pub fn new(from: f64, to: f64, now_ms: f64, duration_ms: f64) -> Self {
        Self { from, to, start_ms: now_ms, duration_ms }
    }

    pub fn value(&self, now_ms: f64) -> f64 {
        if self.duration_ms <= 0.0 {
            return self.to;
        }
        let t = ((now_ms - self.start_ms) / self.duration_ms).clamp(0.0, 1.0);
        self.from + (self.to - self.from) * ease_out_cubic(t)
    }

    pub fn done(&self, now_ms: f64) -> bool {
        now_ms - self.start_ms >= self.duration_ms
    }

    #[allow(dead_code)] // FLIP retargets by recapturing visual x instead
    pub fn retarget(&mut self, to: f64, now_ms: f64, duration_ms: f64) {
        self.from = self.value(now_ms);
        self.to = to;
        self.start_ms = now_ms;
        self.duration_ms = duration_ms;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // 4 remaining tabs, 200px wide, spacing 2: centres at 100,302,504,706
    // in the frozen layout *with* the dragged tab removed and the
    // placeholder occupying its slot — the prototype freezes centres of
    // the remaining tabs at their pre-drag visual positions instead;
    // either way the function only needs a sorted centre list.
    const CENTRES: [f64; 4] = [100.0, 302.0, 504.0, 706.0];

    #[test]
    fn insertion_follows_centres() {
        assert_eq!(insertion_index(50.0, &CENTRES, 0), 0);
        assert_eq!(insertion_index(150.0, &CENTRES, 0), 1);
        assert_eq!(insertion_index(600.0, &CENTRES, 0), 3);
        assert_eq!(insertion_index(900.0, &CENTRES, 0), 4);
    }

    #[test]
    fn insertion_hysteresis_prevents_oscillation() {
        // Just past centre 302 by 1px: not enough to flip from 1 to 2.
        assert_eq!(insertion_index(303.0, &CENTRES, 1), 1);
        assert_eq!(insertion_index(305.0, &CENTRES, 1), 2);
        // Coming back: 301 is within hysteresis of 302, stays at 2.
        assert_eq!(insertion_index(301.0, &CENTRES, 2), 2);
        assert_eq!(insertion_index(299.0, &CENTRES, 2), 1);
    }

    #[test]
    fn insertion_fast_flick_jumps_slots() {
        assert_eq!(insertion_index(900.0, &CENTRES, 0), 4);
        assert_eq!(insertion_index(0.0, &CENTRES, 4), 0);
    }

    #[test]
    fn pinned_region_clamp() {
        // 2 pinned remaining of 6 remaining.
        assert_eq!(clamp_insertion(5, true, 2, 6), 2);
        assert_eq!(clamp_insertion(1, true, 2, 6), 1);
        assert_eq!(clamp_insertion(0, false, 2, 6), 2);
        assert_eq!(clamp_insertion(6, false, 2, 6), 6);
        // No pinned tabs: normal tab may go anywhere.
        assert_eq!(clamp_insertion(0, false, 0, 6), 0);
    }

    #[test]
    fn drag_x_clamped_to_strip() {
        assert_eq!(clamp_drag_x(500.0, 60.0, 0.0, 1000.0), 440.0);
        assert_eq!(clamp_drag_x(10.0, 60.0, 0.0, 1000.0), 0.0);
        assert_eq!(clamp_drag_x(5000.0, 60.0, 0.0, 1000.0), 1000.0);
    }

    #[test]
    fn flip_offset_signs() {
        // Dragging right: siblings B,C appear one slot (202) right of
        // their new natural spots; dragging left: one slot left.
        assert_eq!(flip_offset(404, 202), 202);
        assert_eq!(flip_offset(202, 404), -202);
        assert_eq!(flip_offset(202, 202), 0);
    }

    #[test]
    fn natural_xs_with_spacing() {
        assert_eq!(natural_xs(&[200, 200, 200], 2), vec![0, 202, 404]);
        assert_eq!(natural_xs(&[], 2), Vec::<i32>::new());
    }

    #[test]
    fn autoscroll_ramps_at_edges() {
        assert_eq!(autoscroll_velocity(400.0, 800.0), 0.0);
        assert!(autoscroll_velocity(0.0, 800.0) <= -899.0);
        assert!(autoscroll_velocity(800.0, 800.0) >= 899.0);
        let mid = autoscroll_velocity(12.0, 800.0);
        assert!(mid < 0.0 && mid > -900.0);
    }

    #[test]
    fn anim_retarget_is_continuous() {
        let mut a = Anim::new(0.0, 202.0, 0.0, 140.0);
        let mid = a.value(70.0);
        assert!(mid > 100.0 && mid < 202.0);
        a.retarget(0.0, 70.0, 140.0);
        assert!((a.value(70.0) - mid).abs() < 0.001);
        assert_eq!(a.value(210.0), 0.0);
        assert!(a.done(210.0));
    }
}
