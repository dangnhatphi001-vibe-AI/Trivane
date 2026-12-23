//! Standalone prototype (NOT wired into the app): pure arbitration logic for
//! touch/mouse drag on the tab strip + 1-finger page scroll fallback.
//!
//! Run:  rustc --edition 2021 --test touch_drag_scroll.rs -o /tmp/tds && /tmp/tds
//!
//! Design (see ../../research-touch-drag-scroll-2026-12-22.md):
//! - Mouse drag on a tab        -> reorder immediately past threshold
//!   (mouse already has wheel/scrollbar for the strip).
//! - Touch swipe on tab strip   -> scroll the strip (GtkScrolledWindow
//!   kinetic), because that is what a finger expects on an overflowing
//!   strip; reorder only after a long-press "pick up", like Android Chrome.
//! - Touch with no strip overflow -> nothing to scroll, drag = reorder.
//! - Page (Servo fallback only; CEF gets raw touch, WebKit is native):
//!   finger drag -> scrollBy(-dx,-dy) so content follows the finger,
//!   tap only fires on release if it stayed a tap, fling = inertia decay.

// ---------------------------------------------------------------- tab strip

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointerKind {
    Mouse,
    Touch,
    Pen,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabGesture {
    /// Below threshold / waiting for long-press: do not claim the sequence,
    /// a plain tap/click must still reach the tab button.
    Pending,
    /// Claim sequence, suppress the button click, reorder the tab.
    Reorder,
    /// Deny our gesture, let GtkScrolledWindow kinetic-scroll the strip.
    StripScroll,
    /// Vertical pull-away (tear-off territory): cancel, no click.
    Cancelled,
}

pub const MOUSE_DRAG_THRESHOLD_PX: f64 = 5.0;
pub const TOUCH_SLOP_PX: f64 = 10.0;
pub const LONG_PRESS_MS: u64 = 350;
pub const TEAR_OFF_PX: f64 = 28.0;

#[derive(Clone, Debug)]
pub struct TabArbiter {
    kind: PointerKind,
    strip_overflows: bool,
    picked_up: bool, // long-press fired while still ~stationary
    state: TabGesture,
}

impl TabArbiter {
    pub fn new(kind: PointerKind, strip_overflows: bool) -> Self {
        Self {
            kind,
            strip_overflows,
            picked_up: false,
            state: TabGesture::Pending,
        }
    }

    /// Timer callback (GtkGestureLongPress::pressed) at LONG_PRESS_MS.
    /// Only meaningful for touch; mouse/pen reorder without it.
    pub fn on_long_press(&mut self) {
        if self.kind == PointerKind::Touch && self.state == TabGesture::Pending {
            self.picked_up = true;
        }
    }

    /// offset = current - start, in widget px (GestureDrag::drag-update).
    pub fn on_update(&mut self, dx: f64, dy: f64) -> TabGesture {
        if self.state != TabGesture::Pending {
            return self.state;
        }
        let (ax, ay) = (dx.abs(), dy.abs());
        // Pulling a tab far out of the strip vertically is tear-off /
        // drag-to-other-window territory; until that exists, cancel
        // cleanly instead of reordering by accident. Mouse only: a touch
        // vertical swipe on the strip is just a scroll attempt.
        if self.kind != PointerKind::Touch && ay > TEAR_OFF_PX && ay > ax * 1.5 {
            self.state = TabGesture::Cancelled;
            return self.state;
        }
        match self.kind {
            PointerKind::Mouse | PointerKind::Pen => {
                if ax > MOUSE_DRAG_THRESHOLD_PX && ax >= ay {
                    self.state = TabGesture::Reorder;
                }
            }
            PointerKind::Touch => {
                if self.picked_up {
                    if ax > TOUCH_SLOP_PX * 0.5 {
                        self.state = TabGesture::Reorder;
                    }
                } else if ax > TOUCH_SLOP_PX && ax >= ay {
                    // Quick horizontal swipe before pick-up.
                    self.state = if self.strip_overflows {
                        TabGesture::StripScroll
                    } else {
                        TabGesture::Reorder
                    };
                }
            }
        }
        self.state
    }

    /// On release: true if the tab button's `clicked` must be swallowed.
    pub fn suppress_click(&self) -> bool {
        self.state != TabGesture::Pending
    }
}

/// Insertion index while reordering: tab centres are the switch points
/// (Chrome behaviour), so the dragged tab swaps only after its centre
/// crosses a neighbour's centre. `centres` = centre x of every tab in
/// strip coordinates, `dragged` = index being dragged, `pointer_x` in the
/// same coordinates. Returns the index the dragged tab should occupy.
pub fn insertion_index(centres: &[f64], dragged: usize, pointer_x: f64) -> usize {
    let mut idx = dragged;
    for (i, &c) in centres.iter().enumerate() {
        if i < dragged && pointer_x < c {
            idx = idx.min(i);
        }
        if i > dragged && pointer_x > c {
            idx = idx.max(i);
        }
    }
    idx.min(centres.len().saturating_sub(1))
}

/// Edge auto-scroll velocity (px/frame at 60 Hz) for the strip while
/// dragging near its left/right edge; 0 outside the edge zones.
pub fn edge_autoscroll(pointer_x: f64, strip_width: f64) -> f64 {
    const EDGE: f64 = 32.0;
    const MAX: f64 = 14.0;
    if pointer_x < EDGE {
        -MAX * (1.0 - (pointer_x.max(0.0) / EDGE))
    } else if pointer_x > strip_width - EDGE {
        MAX * (1.0 - ((strip_width - pointer_x).max(0.0) / EDGE))
    } else {
        0.0
    }
}

// ---------------------------------------------------------------- page scroll

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PageTouch {
    /// Still a possible tap: forward nothing yet (today's code clicks on
    /// press, so a scroll drag first clicks whatever is under the finger).
    Pending,
    /// Scroll delta for the engine: content follows finger => -finger delta.
    Scroll { dx: f64, dy: f64 },
    /// Released as a tap: now (and only now) synthesize the click.
    Tap { x: f64, y: f64 },
    /// Released after scrolling; fling velocity px/ms for inertia.
    Fling { vx: f64, vy: f64 },
    Cancelled,
}

const TAP_SLOP_PX: f64 = 10.0;
const TAP_MAX_MS: u64 = 400;
const MIN_FLING_PX_PER_MS: f64 = 0.08;

#[derive(Clone, Debug, Default)]
pub struct PageTouchScroller {
    start: Option<(f64, f64, u64)>, // x, y, t_ms
    last: (f64, f64, u64),
    scrolling: bool,
    vel: (f64, f64), // EMA of finger velocity, px/ms
}

impl PageTouchScroller {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn on_begin(&mut self, x: f64, y: f64, t_ms: u64) -> PageTouch {
        // A new touch also stops any running inertia (caller cancels its
        // tick callback when it sees begin) -- same as WebKitGTK/Chromium.
        *self = Self {
            start: Some((x, y, t_ms)),
            last: (x, y, t_ms),
            scrolling: false,
            vel: (0.0, 0.0),
        };
        PageTouch::Pending
    }

    pub fn on_update(&mut self, x: f64, y: f64, t_ms: u64) -> PageTouch {
        let Some((sx, sy, _)) = self.start else {
            return PageTouch::Cancelled;
        };
        let (lx, ly, lt) = self.last;
        let dt = t_ms.saturating_sub(lt).max(1) as f64;
        // EMA velocity: recent samples dominate, jitter is damped.
        let (ivx, ivy) = ((x - lx) / dt, (y - ly) / dt);
        self.vel = (
            self.vel.0 * 0.65 + ivx * 0.35,
            self.vel.1 * 0.65 + ivy * 0.35,
        );
        self.last = (x, y, t_ms);

        if !self.scrolling {
            if (x - sx).hypot(y - sy) <= TAP_SLOP_PX {
                return PageTouch::Pending;
            }
            self.scrolling = true;
            // Emit the whole accumulated offset once, so the page does not
            // lag 10px behind the finger for the rest of the gesture.
            return PageTouch::Scroll {
                dx: -(x - sx),
                dy: -(y - sy),
            };
        }
        PageTouch::Scroll {
            dx: -(x - lx),
            dy: -(y - ly),
        }
    }

    pub fn on_end(&mut self, x: f64, y: f64, t_ms: u64) -> PageTouch {
        let Some((sx, sy, st)) = self.start.take() else {
            return PageTouch::Cancelled;
        };
        if !self.scrolling {
            if t_ms.saturating_sub(st) <= TAP_MAX_MS && (x - sx).hypot(y - sy) <= TAP_SLOP_PX {
                return PageTouch::Tap { x, y };
            }
            return PageTouch::Cancelled; // long-press: context menu territory
        }
        // Finger velocity -> scroll velocity is negated (content follows).
        let (vx, vy) = (-self.vel.0, -self.vel.1);
        if vx.hypot(vy) < MIN_FLING_PX_PER_MS {
            return PageTouch::Cancelled; // just stop, no inertia
        }
        PageTouch::Fling { vx, vy }
    }

    pub fn on_cancel(&mut self) -> PageTouch {
        self.start = None;
        self.scrolling = false;
        PageTouch::Cancelled
    }
}

/// One inertia frame: exponential decay, GTK kinetic uses a similar
/// friction model. Returns (scroll_dx, scroll_dy, new_vx, new_vy);
/// caller stops when speed < MIN_FLING_PX_PER_MS.
pub fn inertia_step(vx: f64, vy: f64, dt_ms: f64) -> (f64, f64, f64, f64) {
    const FRICTION_PER_MS: f64 = 0.0045; // ~ halving every 154 ms
    let decay = (-FRICTION_PER_MS * dt_ms).exp();
    (vx * dt_ms, vy * dt_ms, vx * decay, vy * decay)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mouse_drag_reorders_touch_swipe_scrolls_overflowing_strip() {
        let mut m = TabArbiter::new(PointerKind::Mouse, true);
        assert_eq!(m.on_update(3.0, 0.0), TabGesture::Pending);
        assert_eq!(m.on_update(30.0, 2.0), TabGesture::Reorder);
        assert!(m.suppress_click());

        let mut t = TabArbiter::new(PointerKind::Touch, true);
        assert_eq!(t.on_update(8.0, 0.0), TabGesture::Pending);
        assert_eq!(t.on_update(40.0, 3.0), TabGesture::StripScroll);
    }

    #[test]
    fn touch_long_press_picks_tab_up_for_reorder() {
        let mut t = TabArbiter::new(PointerKind::Touch, true);
        assert_eq!(t.on_update(2.0, 1.0), TabGesture::Pending);
        t.on_long_press();
        assert_eq!(t.on_update(30.0, 2.0), TabGesture::Reorder);
        // Long-press arriving after a swipe started must not hijack it.
        let mut t2 = TabArbiter::new(PointerKind::Touch, true);
        assert_eq!(t2.on_update(40.0, 0.0), TabGesture::StripScroll);
        t2.on_long_press();
        assert_eq!(t2.on_update(80.0, 0.0), TabGesture::StripScroll);
    }

    #[test]
    fn touch_drag_reorders_when_strip_fits() {
        let mut t = TabArbiter::new(PointerKind::Touch, false);
        assert_eq!(t.on_update(40.0, 0.0), TabGesture::Reorder);
    }

    #[test]
    fn mouse_vertical_pull_cancels_instead_of_reordering() {
        let mut m = TabArbiter::new(PointerKind::Mouse, false);
        assert_eq!(m.on_update(4.0, 60.0), TabGesture::Cancelled);
        assert!(m.suppress_click());
    }

    #[test]
    fn insertion_uses_neighbour_centres() {
        let centres = [100.0, 300.0, 500.0, 700.0];
        assert_eq!(insertion_index(&centres, 0, 250.0), 0); // not past centre 1
        assert_eq!(insertion_index(&centres, 0, 350.0), 1);
        assert_eq!(insertion_index(&centres, 0, 900.0), 3);
        assert_eq!(insertion_index(&centres, 3, 450.0), 2);
        assert_eq!(insertion_index(&centres, 3, 50.0), 0);
        assert_eq!(insertion_index(&centres, 2, 500.0), 2);
    }

    #[test]
    fn edge_autoscroll_ramps() {
        assert_eq!(edge_autoscroll(400.0, 800.0), 0.0);
        assert!(edge_autoscroll(0.0, 800.0) < -13.0);
        assert!(edge_autoscroll(800.0, 800.0) > 13.0);
        assert!(edge_autoscroll(16.0, 800.0).abs() < edge_autoscroll(0.0, 800.0).abs());
    }

    #[test]
    fn page_tap_only_fires_on_release() {
        let mut p = PageTouchScroller::new();
        assert_eq!(p.on_begin(100.0, 100.0, 0), PageTouch::Pending);
        assert_eq!(p.on_update(103.0, 102.0, 80), PageTouch::Pending);
        assert_eq!(
            p.on_end(103.0, 102.0, 120),
            PageTouch::Tap { x: 103.0, y: 102.0 }
        );
        // Held still too long = long-press, not a tap.
        let mut p = PageTouchScroller::new();
        p.on_begin(0.0, 0.0, 0);
        assert_eq!(p.on_end(0.0, 0.0, 900), PageTouch::Cancelled);
    }

    #[test]
    fn page_drag_scrolls_content_with_finger_and_flings() {
        let mut p = PageTouchScroller::new();
        p.on_begin(200.0, 500.0, 0);
        // Finger moves up 60px: page scrolls down (+dy), full offset once.
        assert_eq!(
            p.on_update(200.0, 440.0, 50),
            PageTouch::Scroll { dx: 0.0, dy: 60.0 }
        );
        match p.on_update(200.0, 380.0, 100) {
            PageTouch::Scroll { dy, .. } => assert_eq!(dy, 60.0),
            other => panic!("expected scroll, got {other:?}"),
        }
        match p.on_end(200.0, 380.0, 110) {
            PageTouch::Fling { vy, .. } => assert!(vy > 0.3, "vy={vy}"),
            other => panic!("expected fling, got {other:?}"),
        }
    }

    #[test]
    fn slow_drag_release_has_no_inertia_and_inertia_decays() {
        let mut p = PageTouchScroller::new();
        p.on_begin(0.0, 300.0, 0);
        p.on_update(0.0, 200.0, 1000); // 0.1 px/ms then hold still
        p.on_update(0.0, 200.0, 2000);
        p.on_update(0.0, 200.0, 3000);
        assert_eq!(p.on_end(0.0, 200.0, 3010), PageTouch::Cancelled);

        let (dx, _, nvx, _) = inertia_step(1.0, 0.0, 16.0);
        assert_eq!(dx, 16.0);
        assert!(nvx < 1.0 && nvx > 0.9);
        // ~1s of frames: nearly stopped.
        let (mut vx, mut vy) = (2.0, 0.0);
        for _ in 0..60 {
            let (_, _, a, b) = inertia_step(vx, vy, 16.7);
            vx = a;
            vy = b;
        }
        assert!(vx < MIN_FLING_PX_PER_MS, "vx={vx}");
    }
}
