//! Mouse-wheel / touchpad scroll normalisation.
//!
//! GNOME/Wayland has no mouse scroll-speed setting to inherit: pointer
//! speed/acceleration does not affect the wheel, and natural-scroll is
//! already applied to the event sign by libinput/compositor before an
//! app sees it. What an app *does* own is how many CSS pixels one
//! wheel notch travels. Chrome on Linux uses 120px/notch (DOM
//! `deltaY` 120) with an animated glide; Trivane previously hard-coded
//! 90px for discrete notches and 70px for smooth (hi-res) deltas in
//! the Servo/CEF viewport, and WebKitGTK's native step is ~79-105px
//! depending on viewport height — all visibly shorter than Chrome.
//!
//! GDK3 semantics relied on here: a discrete direction event is one
//! notch (`delta()` is 0), a smooth event's delta is
//! `wl_pointer.axis / 10`, so one hi-res notch arrives as delta 1.0
//! and a touchpad swipe arrives as fractional surface units.

/// CSS pixels per wheel notch at 100% — Chrome Linux parity.
pub const WHEEL_NOTCH_PX: f64 = 120.0;
/// WebKitGTK's native notch step at a typical viewport height
/// (`pow(height, 2/3)`, measured ~74-93px). Used only to compute the
/// supplementary delta that brings WebKit to the same distance.
pub const WEBKIT_NATIVE_NOTCH_PX: f64 = 81.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScrollKind {
    /// One discrete wheel notch (direction event).
    Discrete,
    /// Smooth delta from a mouse (hi-res wheel): 1.0 = one notch.
    SmoothMouse,
    /// Smooth delta from a touchpad: fractional surface units.
    SmoothTouchpad,
    /// Gesture end (touchpad lift): zero delta, phase signal only.
    Stop,
}

impl ScrollKind {
    pub fn is_precise(self) -> bool {
        matches!(self, ScrollKind::SmoothTouchpad | ScrollKind::Stop)
    }
}

fn factor(percent: u32) -> f64 {
    percent.clamp(50, 300) as f64 / 100.0
}

/// Normalise a GDK scroll event to CSS-pixel deltas (DOM sign:
/// positive = scroll down/right) at the user's speed setting.
///
/// `dx`/`dy` are the raw GDK smooth deltas (ignored for `Discrete`,
/// where `notch_x`/`notch_y` carry ±1). Touchpad deltas keep the
/// pre-existing 70px-per-unit feel at 100% — measured stacks disagree
/// wildly there and the user complaint was the mouse wheel — while
/// mouse notches (discrete or hi-res) land exactly on Chrome's 120px.
pub fn normalize(
    kind: ScrollKind,
    notch_x: f64,
    notch_y: f64,
    dx: f64,
    dy: f64,
    percent: u32,
) -> (f64, f64) {
    let f = factor(percent);
    match kind {
        ScrollKind::Discrete => (notch_x * WHEEL_NOTCH_PX * f, notch_y * WHEEL_NOTCH_PX * f),
        ScrollKind::SmoothMouse => (dx * WHEEL_NOTCH_PX * f, dy * WHEEL_NOTCH_PX * f),
        ScrollKind::SmoothTouchpad => (dx * 70.0 * f, dy * 70.0 * f),
        ScrollKind::Stop => (0.0, 0.0),
    }
}

/// Extra GDK smooth-delta units to inject into a WebKit view after its
/// native handling so the total distance matches the other engines.
/// Returns `(extra_dx, extra_dy)` in GDK units (1.0 = one notch);
/// negative when the user picked a speed below WebKit's native step,
/// in which case the caller should inject nothing (native already
/// overshoots and a reverse delta would feel like a bounce).
pub fn webkit_supplement(
    kind: ScrollKind,
    notch_x: f64,
    notch_y: f64,
    dx: f64,
    dy: f64,
    percent: u32,
    viewport_height: f64,
) -> (f64, f64) {
    // WebKitGTK's discrete step is pow(viewport_height, 2/3)
    // (measured 85px at ~800px height); estimating from the real
    // height keeps the total on target at any window size.
    let native_notch = if viewport_height > 0.0 {
        viewport_height.powf(2.0 / 3.0)
    } else {
        WEBKIT_NATIVE_NOTCH_PX
    };
    let (target_x, target_y) = normalize(kind, notch_x, notch_y, dx, dy, percent);
    // Native distance estimate: discrete/smooth-mouse notch steps at
    // WEBKIT_NATIVE_NOTCH_PX; touchpad precise step is 40px per unit.
    let (native_x, native_y) = match kind {
        ScrollKind::Discrete => (
            notch_x * native_notch,
            notch_y * native_notch,
        ),
        ScrollKind::SmoothMouse => (dx * native_notch, dy * native_notch),
        ScrollKind::SmoothTouchpad => (dx * 40.0, dy * 40.0),
        ScrollKind::Stop => (0.0, 0.0),
    };
    // Convert the shortfall back to GDK units at WebKit's own step.
    let step = match kind {
        ScrollKind::SmoothTouchpad => 40.0,
        _ => native_notch,
    };
    let extra = |target: f64, native: f64| {
        let short = target - native;
        if short.abs() < 1.0 || short.signum() != native.signum() && native != 0.0 {
            0.0
        } else {
            short / step
        }
    };
    (extra(target_x, native_x), extra(target_y, native_y))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notch_matches_chrome_at_100() {
        assert_eq!(
            normalize(ScrollKind::Discrete, 0.0, 1.0, 0.0, 0.0, 100),
            (0.0, 120.0)
        );
        assert_eq!(
            normalize(ScrollKind::Discrete, 0.0, -1.0, 0.0, 0.0, 100),
            (0.0, -120.0)
        );
        // Hi-res wheel: one notch split into eighths sums to 120.
        let mut total = 0.0;
        for _ in 0..8 {
            total += normalize(ScrollKind::SmoothMouse, 0.0, 0.0, 0.0, 0.125, 100).1;
        }
        assert!((total - 120.0).abs() < 1e-9);
    }

    #[test]
    fn speed_percent_scales_and_clamps() {
        assert_eq!(
            normalize(ScrollKind::Discrete, 0.0, 1.0, 0.0, 0.0, 150).1,
            180.0
        );
        assert_eq!(
            normalize(ScrollKind::Discrete, 0.0, 1.0, 0.0, 0.0, 10).1,
            60.0
        );
        assert_eq!(
            normalize(ScrollKind::Discrete, 0.0, 1.0, 0.0, 0.0, 999).1,
            360.0
        );
        assert_eq!(
            normalize(ScrollKind::SmoothTouchpad, 0.0, 0.0, 0.0, 1.0, 100).1,
            70.0
        );
        assert_eq!(
            normalize(ScrollKind::Stop, 0.0, 0.0, 5.0, 5.0, 100),
            (0.0, 0.0)
        );
    }

    #[test]
    fn webkit_supplement_closes_the_gap() {
        // 120 target - 81 native = 39px short = 39/81 GDK units.
        let (_, ey) = webkit_supplement(ScrollKind::Discrete, 0.0, 1.0, 0.0, 0.0, 100, 0.0);
        assert!((ey - 39.0 / 81.0).abs() < 1e-9);
        // At 50% the target (60) is below native: inject nothing.
        assert_eq!(
            webkit_supplement(ScrollKind::Discrete, 0.0, 1.0, 0.0, 0.0, 50, 0.0),
            (0.0, 0.0)
        );
    }
}
