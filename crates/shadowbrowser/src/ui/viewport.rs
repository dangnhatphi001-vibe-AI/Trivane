//! On-screen viewport for engine adapters that produce pixels (Servo frames
//! from WebDriver screenshots, CEF off-screen RGBA frames).
//!
//! The widget is a `DrawingArea` inside an `Overlay`; input events are mapped
//! from widget coordinates to engine viewport coordinates and forwarded to the
//! owning tab through methods on [`super::app::App`].
//!
//! Keyboard events are checked against the `shadow_core::shortcuts` registry
//! *before* forwarding: browser shortcuts (Ctrl+T/W/L/R, Alt+Left, …) are
//! dispatched to the app instead of being swallowed by the page, while
//! typing, text-editing chords (Ctrl+A/C/V/X/Z, Ctrl+Left, …) and shortcuts
//! the app cannot perform yet still reach the page untouched.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::sync::OnceLock;

use gtk::gdk_pixbuf::Pixbuf;
use gtk::prelude::*;
use gtk::{gdk, glib};

use shadow_core::scroll::ScrollKind;
use shadow_core::shortcuts::{FocusContext, Modifiers, Shortcut, ShortcutAction, ShortcutRegistry};

/// Browser action bound to this key press while the page has focus, if any.
///
/// Defaults only for now: `App` does not own a `ShortcutRegistry` yet, so
/// user remaps (`apply_overrides`) have nowhere to live — wiring that up
/// needs a field in `app/mod.rs`, outside this module. Text-editing chords
/// are never intercepted, even if a future remap binds them.
fn page_shortcut_action(name: &str, modifiers: Modifiers) -> Option<ShortcutAction> {
    let shortcut = Shortcut::from_gdk_name(name, modifiers)?;
    if shortcut.is_text_editing() {
        return None;
    }
    static REGISTRY: OnceLock<ShortcutRegistry> = OnceLock::new();
    REGISTRY
        .get_or_init(ShortcutRegistry::chrome_defaults)
        .lookup(FocusContext::Page, shortcut)
}

/// Normalized key input sent to an engine.
#[derive(Clone, Debug)]
pub enum KeyInput {
    /// Printable text (one or more Unicode characters).
    Text(String),
    /// Named non-printable key: Enter, Backspace, Tab, Escape, Space, Delete,
    /// Home, End, PageUp, PageDown, ArrowLeft/Right/Up/Down.
    Special(String),
    /// Ctrl/Alt/Shift + key.
    Combo {
        key: String,
        ctrl: bool,
        alt: bool,
        shift: bool,
    },
}

/// Rectangle a frame occupies inside the widget allocation: the frame is
/// scaled by ONE uniform factor (the smaller of the two axis ratios) and
/// centred, letterboxing the leftover space.
///
/// The previous draw scaled X and Y independently (`w/pw`, `h/ph`), so any
/// mismatch between frame aspect and allocation aspect distorted the page —
/// e.g. a Servo frame rendered at the 1100x700 fallback size shown in a
/// wider, shorter allocation came out stretched horizontally and squashed
/// vertically. Mismatches are routine: the engine size is set from the
/// content stack before the viewport is allocated, a resize sent while the
/// Servo worker is still starting has no channel to land on yet, and Servo
/// may clamp or ignore a window-rect request. Letterboxing keeps the page
/// undistorted in all of those cases; once the engine catches up with the
/// allocation the rectangle is the full allocation and nothing changes.
fn frame_rect(alloc_w: f64, alloc_h: f64, frame_w: f64, frame_h: f64) -> (f64, f64, f64, f64) {
    let alloc_w = alloc_w.max(1.0);
    let alloc_h = alloc_h.max(1.0);
    let frame_w = frame_w.max(1.0);
    let frame_h = frame_h.max(1.0);
    let scale = (alloc_w / frame_w).min(alloc_h / frame_h);
    let w = frame_w * scale;
    let h = frame_h * scale;
    ((alloc_w - w) / 2.0, (alloc_h - h) / 2.0, w, h)
}

/// Widget point -> engine viewport point, inverting [`frame_rect`] so a
/// click lands where the (possibly letterboxed) frame actually shows the
/// page. Points in the letterbox bars clamp to the nearest page edge.
fn widget_to_engine(
    alloc_w: f64,
    alloc_h: f64,
    engine_w: u32,
    engine_h: u32,
    x: f64,
    y: f64,
) -> (i32, i32) {
    let ew = engine_w.max(1);
    let eh = engine_h.max(1);
    let (rx, ry, rw, rh) = frame_rect(alloc_w, alloc_h, ew as f64, eh as f64);
    let ex = ((x - rx) * ew as f64 / rw.max(1.0)).round() as i32;
    let ey = ((y - ry) * eh as f64 / rh.max(1.0)).round() as i32;
    (
        ex.clamp(0, ew.saturating_sub(1) as i32),
        ey.clamp(0, eh.saturating_sub(1) as i32),
    )
}

/// Persistent CEF frame: full-view BGRA pixels, updated in place from
/// dirty rectangles. Cairo ARGB32 on little-endian is BGRA in memory,
/// so drawing wraps this buffer directly — no channel swap, no
/// per-frame allocation/copy of the whole frame.
pub struct BgraFrame {
    pub pixels: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// Copy dirty-rectangle rows from a CEF paint payload into a
/// persistent full-view BGRA buffer. Rects are clamped to the view;
/// payload rows are consumed in dirty order even for clamped rows so
/// offsets stay in sync.
pub fn apply_dirty(pixels: &mut [u8], width: u32, height: u32, dirty: &[[u32; 4]], bgra: &[u8]) {
    let stride = width as usize * 4;
    let mut src = 0usize;
    for &[x, y, w, h] in dirty {
        let row_bytes = w as usize * 4;
        for row in 0..h {
            let (dx, dy) = (x as usize, (y + row) as usize);
            if dy < height as usize && dx < width as usize {
                let copy = row_bytes.min(stride - dx * 4);
                let dst = dy * stride + dx * 4;
                if src + copy <= bgra.len() && dst + copy <= pixels.len() {
                    pixels[dst..dst + copy].copy_from_slice(&bgra[src..src + copy]);
                }
            }
            src += row_bytes;
        }
    }
}

pub struct Viewport {
    pub overlay: gtk::Overlay,
    pub area: gtk::DrawingArea,
    pub label: gtk::Label,
    pub pixbuf: Rc<RefCell<Option<Pixbuf>>>,
    pub frame: Rc<RefCell<Option<BgraFrame>>>,
    pub loading: Rc<Cell<bool>>,
    /// Engine viewport size in pixels (used for coordinate mapping).
    pub dims: Rc<Cell<(u32, u32)>>,
}

impl Viewport {
    pub fn new(
        app: &Rc<RefCell<super::app::App>>,
        tab_id: u64,
        placeholder: &str,
        width: u32,
        height: u32,
    ) -> Self {
        let weak: Weak<RefCell<super::app::App>> = Rc::downgrade(app);
        let overlay = gtk::Overlay::new();
        overlay.set_hexpand(true);
        overlay.set_vexpand(true);
        overlay.style_context().add_class("viewport");

        let area = gtk::DrawingArea::new();
        area.set_hexpand(true);
        area.set_vexpand(true);
        area.set_can_focus(true);
        // Clicking the page must move keyboard focus into the viewport,
        // otherwise typing keeps going to the address entry.
        area.set_focus_on_click(true);
        area.add_events(
            gdk::EventMask::BUTTON_PRESS_MASK
                | gdk::EventMask::BUTTON_RELEASE_MASK
                | gdk::EventMask::POINTER_MOTION_MASK
                | gdk::EventMask::SCROLL_MASK
                | gdk::EventMask::SMOOTH_SCROLL_MASK
                | gdk::EventMask::TOUCH_MASK
                | gdk::EventMask::KEY_PRESS_MASK
                | gdk::EventMask::KEY_RELEASE_MASK
                | gdk::EventMask::FOCUS_CHANGE_MASK,
        );
        overlay.add(&area);

        let label = gtk::Label::new(Some(placeholder));
        label.style_context().add_class("viewport-placeholder");
        label.set_halign(gtk::Align::Center);
        label.set_valign(gtk::Align::Center);
        label.set_line_wrap(true);
        label.set_justify(gtk::Justification::Center);
        label.set_can_focus(false);
        overlay.add_overlay(&label);
        overlay.set_overlay_pass_through(&label, true);

        let pixbuf: Rc<RefCell<Option<Pixbuf>>> = Rc::new(RefCell::new(None));
        let frame: Rc<RefCell<Option<BgraFrame>>> = Rc::new(RefCell::new(None));
        let loading = Rc::new(Cell::new(true));
        let dims = Rc::new(Cell::new((width.max(1), height.max(1))));

        // ---- draw ----
        {
            let pixbuf = Rc::clone(&pixbuf);
            let frame = Rc::clone(&frame);
            let loading = Rc::clone(&loading);
            area.connect_draw(move |area, cr| {
                let w = area.allocated_width().max(1) as f64;
                let h = area.allocated_height().max(1) as f64;
                // Backdrop.
                cr.set_source_rgb(0.043, 0.063, 0.125);
                let _ = cr.paint();
                // CEF BGRA frame first (the common case): wrap the
                // persistent buffer as a cairo ARGB32 surface — BGRA
                // in memory on little-endian — and paint it. The
                // surface is created and dropped inside this draw,
                // while the RefCell borrow keeps the pixels alive and
                // unmutated; cairo never retains the pointer past
                // paint because the surface is dropped before return.
                let frame_borrow = frame.borrow();
                if let Some(f) = frame_borrow.as_ref() {
                    let pw = f.width.max(1) as f64;
                    let ph = f.height.max(1) as f64;
                    let (rx, ry, rw, _rh) = frame_rect(w, h, pw, ph);
                    let scale = rw / pw;
                    // SAFETY: f.pixels holds width*height*4 bytes for
                    // the whole draw (borrow above), stride = width*4,
                    // and the surface is dropped at the end of this
                    // block before the borrow is released.
                    let surface = unsafe {
                        gtk::cairo::ImageSurface::create_for_data_unsafe(
                            f.pixels.as_ptr() as *mut u8,
                            gtk::cairo::Format::ARgb32,
                            f.width as i32,
                            f.height as i32,
                            (f.width * 4) as i32,
                        )
                    };
                    if let Ok(surface) = surface {
                        let _ = cr.save();
                        let _ = cr.translate(rx, ry);
                        let _ = cr.scale(scale, scale);
                        let _ = cr.set_source_surface(&surface, 0.0, 0.0);
                        // Nearest when unscaled (the steady state:
                        // engine size == allocation) avoids cairo
                        // resampling every frame; bilinear only while
                        // letterboxed during a resize.
                        if (scale - 1.0).abs() < f64::EPSILON {
                            cr.source().set_filter(gtk::cairo::Filter::Nearest);
                        }
                        let _ = cr.paint();
                        let _ = cr.restore();
                    }
                } else if let Some(pb) = pixbuf.borrow().as_ref() {
                    let pw = pb.width().max(1) as f64;
                    let ph = pb.height().max(1) as f64;
                    // Uniform scale + centring (letterbox). Scaling each
                    // axis to the allocation stretched the page whenever
                    // the frame aspect differed from the widget aspect.
                    let (rx, ry, rw, _rh) = frame_rect(w, h, pw, ph);
                    let scale = rw / pw;
                    let _ = cr.save();
                    let _ = cr.translate(rx, ry);
                    let _ = cr.scale(scale, scale);
                    cr.set_source_pixbuf(pb, 0.0, 0.0);
                    let _ = cr.paint();
                    let _ = cr.restore();
                }
                drop(frame_borrow);
                if loading.get() {
                    // Thin accent bar while a load is in flight.
                    cr.set_source_rgba(0.43, 0.66, 1.0, 0.9);
                    cr.rectangle(0.0, 0.0, w, 3.0);
                    let _ = cr.fill();
                }
                glib::Propagation::Proceed
            });
        }

        // Coordinate mapping helper: widget pixels -> engine viewport
        // pixels. Must invert the draw transform exactly (uniform scale,
        // centred), using the live frame size when there is one — `dims`
        // is set from that same frame, but before the first frame it only
        // holds the size requested at spawn.
        let map = {
            let dims = Rc::clone(&dims);
            let pixbuf = Rc::clone(&pixbuf);
            let frame = Rc::clone(&frame);
            move |area: &gtk::DrawingArea, x: f64, y: f64| -> (i32, i32) {
                let aw = area.allocated_width().max(1) as f64;
                let ah = area.allocated_height().max(1) as f64;
                let (ew, eh) = if let Some(f) = frame.borrow().as_ref() {
                    (f.width.max(1), f.height.max(1))
                } else if let Some(pb) = pixbuf.borrow().as_ref() {
                    (pb.width().max(1) as u32, pb.height().max(1) as u32)
                } else {
                    dims.get()
                };
                widget_to_engine(aw, ah, ew, eh, x, y)
            }
        };

        // ---- mouse buttons ----
        {
            let weak = weak.clone();
            let map = map.clone();
            area.connect_button_press_event(move |area, event| {
                area.grab_focus();
                let (ex, ey) = map(area, event.position().0, event.position().1);
                let button = match event.button() {
                    1 => 0u8,
                    2 => 1,
                    3 => 2,
                    _ => return glib::Propagation::Proceed,
                };
                if let Some(rc) = weak.upgrade() {
                    if let Ok(mut a) = rc.try_borrow_mut() {
                        a.viewport_click(tab_id, ex, ey, button);
                    }
                }
                glib::Propagation::Stop
            });
        }

        // ---- mouse motion (throttled) ----
        {
            let weak = weak.clone();
            let map = map.clone();
            let last: Rc<Cell<Option<std::time::Instant>>> = Rc::new(Cell::new(None));
            area.connect_motion_notify_event(move |area, event| {
                let now = std::time::Instant::now();
                if let Some(prev) = last.get() {
                    // 16ms ≈ one 60fps frame: the old 50ms throttle
                    // capped hover/drag feedback at 20Hz, which reads
                    // as lag next to a 60fps page.
                    if now.duration_since(prev) < std::time::Duration::from_millis(16) {
                        return glib::Propagation::Proceed;
                    }
                }
                last.set(Some(now));
                let (ex, ey) = map(area, event.position().0, event.position().1);
                if let Some(rc) = weak.upgrade() {
                    if let Ok(mut a) = rc.try_borrow_mut() {
                        a.viewport_move(tab_id, ex, ey);
                    }
                }
                glib::Propagation::Proceed
            });
        }

        // ---- wheel / touchpad scroll ----
        {
            let weak = weak.clone();
            let map = map.clone();
            area.connect_scroll_event(move |area, event| {
                let (ex, ey) = map(area, event.position().0, event.position().1);
                // Raw GDK semantics go to App, which normalises to
                // Chrome-parity CSS pixels (shadow_core::scroll):
                // discrete = one notch, smooth delta 1.0 = one
                // hi-res notch (wl_pointer.axis / 10), touchpad =
                // fractional surface units. The old hard-coded
                // 90px/70px here was 75%/58% of Chrome's 120px.
                let touchpad = event
                    .device()
                    .is_some_and(|d| d.source() == gdk::InputSource::Touchpad);
                let (kind, notch_x, notch_y, dx, dy) = match event.direction() {
                    gdk::ScrollDirection::Up => (ScrollKind::Discrete, 0.0, -1.0, 0.0, 0.0),
                    gdk::ScrollDirection::Down => (ScrollKind::Discrete, 0.0, 1.0, 0.0, 0.0),
                    gdk::ScrollDirection::Left => (ScrollKind::Discrete, -1.0, 0.0, 0.0, 0.0),
                    gdk::ScrollDirection::Right => (ScrollKind::Discrete, 1.0, 0.0, 0.0, 0.0),
                    _ if event.is_stop() => (ScrollKind::Stop, 0.0, 0.0, 0.0, 0.0),
                    _ => {
                        let (dx, dy) = event.delta();
                        let kind = if touchpad {
                            ScrollKind::SmoothTouchpad
                        } else {
                            ScrollKind::SmoothMouse
                        };
                        (kind, 0.0, 0.0, dx, dy)
                    }
                };
                let state = event.state();
                let modifiers = (state.contains(gdk::ModifierType::SHIFT_MASK) as u32) * 2
                    | (state.contains(gdk::ModifierType::CONTROL_MASK) as u32) * 4
                    | (state.contains(gdk::ModifierType::MOD1_MASK) as u32) * 8;
                if let Some(rc) = weak.upgrade() {
                    if let Ok(mut a) = rc.try_borrow_mut() {
                        a.viewport_scroll(
                            tab_id, ex, ey, kind, notch_x, notch_y, dx, dy, modifiers,
                        );
                    }
                }
                glib::Propagation::Stop
            });
        }

        // ---- touch (CEF gesture recognition: scroll/momentum/pinch) ----
        {
            let weak = weak.clone();
            let map = map.clone();
            // GDK sequences have no numeric id; assign small slot ids
            // (CEF tracks at most 16 contacts) for the contact's life.
            let slots: Rc<RefCell<Vec<Option<gdk::EventSequence>>>> =
                Rc::new(RefCell::new(vec![None; 16]));
            area.connect_touch_event(move |area, event| {
                let Some(touch) = event.downcast_ref::<gdk::EventTouch>() else {
                    return glib::Propagation::Proceed;
                };
                // Pointer-emulated touch would double-report alongside
                // the button/motion events GTK already synthesizes.
                if touch.is_emulating_pointer() {
                    return glib::Propagation::Proceed;
                }
                let phase = match event.event_type() {
                    gdk::EventType::TouchBegin => "pressed",
                    gdk::EventType::TouchUpdate => "moved",
                    gdk::EventType::TouchEnd => "released",
                    gdk::EventType::TouchCancel => "cancelled",
                    _ => return glib::Propagation::Proceed,
                };
                let seq = touch.event_sequence();
                let id = {
                    let mut slots = slots.borrow_mut();
                    let existing = slots.iter().position(|s| s.is_some() && *s == seq);
                    match (phase, existing) {
                        (_, Some(i)) => {
                            if phase == "released" || phase == "cancelled" {
                                slots[i] = None;
                            }
                            i as i32
                        }
                        ("pressed", None) => match slots.iter().position(|s| s.is_none()) {
                            Some(i) => {
                                slots[i] = seq;
                                i as i32
                            }
                            None => return glib::Propagation::Stop,
                        },
                        _ => return glib::Propagation::Stop,
                    }
                };
                if phase == "pressed" {
                    area.grab_focus();
                }
                let (ex, ey) = map(area, touch.position().0, touch.position().1);
                if let Some(rc) = weak.upgrade() {
                    if let Ok(mut a) = rc.try_borrow_mut() {
                        a.viewport_touch(tab_id, phase, id, ex as f64, ey as f64);
                    }
                }
                glib::Propagation::Stop
            });
        }

        // ---- keyboard ----
        {
            let weak = weak.clone();
            area.connect_key_press_event(move |_area, event| {
                if event.is_modifier() {
                    return glib::Propagation::Proceed;
                }
                let state = event.state();
                let ctrl = state.contains(gdk::ModifierType::CONTROL_MASK);
                let alt = state.contains(gdk::ModifierType::MOD1_MASK);
                let shift = state.contains(gdk::ModifierType::SHIFT_MASK);
                let meta = state.contains(gdk::ModifierType::SUPER_MASK)
                    || state.contains(gdk::ModifierType::META_MASK);
                let keyval = event.keyval();
                let name = keyval.name().map(|n| n.to_string()).unwrap_or_default();

                // Browser shortcuts first: without this, every Ctrl/Alt
                // combo below is forwarded to the engine with
                // `Propagation::Stop`, so the window-level handler never
                // sees Ctrl+T/W/L/R while the page has focus.
                if let Some(action) =
                    page_shortcut_action(&name, Modifiers::new(ctrl, alt, shift, meta))
                {
                    if let Some(rc) = weak.upgrade() {
                        match rc.try_borrow_mut() {
                            Ok(mut a) => {
                                if a.viewport_shortcut(tab_id, action) {
                                    return glib::Propagation::Stop;
                                }
                                // Bound in the registry but not implemented
                                // in the app yet (find-in-page, zoom, …):
                                // fall through and forward to the page
                                // rather than swallowing the key silently.
                            }
                            // App already borrowed (synchronous GTK signal
                            // re-entry): let the event bubble to the window
                            // handler instead of dropping it here.
                            Err(_) => return glib::Propagation::Proceed,
                        }
                    }
                }
                if meta {
                    // `KeyInput::Combo` cannot carry Super/Meta; forwarding
                    // would degrade Super+T to typing "t" into the page.
                    // Leave it for the window manager / window handler.
                    return glib::Propagation::Proceed;
                }

                let special = match name.as_str() {
                    "Return" | "KP_Enter" => Some("Enter"),
                    "BackSpace" => Some("Backspace"),
                    "Tab" | "ISO_Left_Tab" => Some("Tab"),
                    "Escape" => Some("Escape"),
                    "Delete" | "KP_Delete" => Some("Delete"),
                    "Home" | "KP_Home" => Some("Home"),
                    "End" | "KP_End" => Some("End"),
                    "Page_Up" | "KP_Page_Up" => Some("PageUp"),
                    "Page_Down" | "KP_Page_Down" => Some("PageDown"),
                    "Left" | "KP_Left" => Some("ArrowLeft"),
                    "Right" | "KP_Right" => Some("ArrowRight"),
                    "Up" | "KP_Up" => Some("ArrowUp"),
                    "Down" | "KP_Down" => Some("ArrowDown"),
                    "space" | "KP_Space" => Some("Space"),
                    _ => None,
                };

                if let Some(special) = special {
                    if special == "Space" && !ctrl && !alt {
                        if let Some(rc) = weak.upgrade() {
                            if let Ok(mut a) = rc.try_borrow_mut() {
                                a.viewport_key(tab_id, KeyInput::Text(" ".to_string()));
                            }
                        }
                    } else if ctrl || alt || shift {
                        // Shift+Tab / Shift+Arrow must keep the modifier
                        // instead of degrading to the plain special key.
                        if let Some(rc) = weak.upgrade() {
                            if let Ok(mut a) = rc.try_borrow_mut() {
                                a.viewport_key(
                                    tab_id,
                                    KeyInput::Combo {
                                        key: special.to_string(),
                                        ctrl,
                                        alt,
                                        shift,
                                    },
                                );
                            }
                        }
                    } else if let Some(rc) = weak.upgrade() {
                        if let Ok(mut a) = rc.try_borrow_mut() {
                            a.viewport_key(tab_id, KeyInput::Special(special.to_string()));
                        }
                    }
                    return glib::Propagation::Stop;
                }

                if ctrl || alt {
                    // Printable shortcut like Ctrl+C / Ctrl+V / Ctrl+A.
                    if let Some(ch) = keyval.to_unicode() {
                        let lower: String = ch.to_lowercase().collect();
                        if let Some(rc) = weak.upgrade() {
                            if let Ok(mut a) = rc.try_borrow_mut() {
                                a.viewport_key(
                                    tab_id,
                                    KeyInput::Combo {
                                        key: lower,
                                        ctrl,
                                        alt,
                                        shift,
                                    },
                                );
                            }
                        }
                    }
                    return glib::Propagation::Stop;
                }

                if let Some(ch) = keyval.to_unicode() {
                    if !ch.is_control() {
                        if let Some(rc) = weak.upgrade() {
                            if let Ok(mut a) = rc.try_borrow_mut() {
                                a.viewport_key(tab_id, KeyInput::Text(ch.to_string()));
                            }
                        }
                        return glib::Propagation::Stop;
                    }
                }
                glib::Propagation::Proceed
            });
        }

        // ---- focus -> engine focus flag ----
        {
            let weak = weak.clone();
            area.connect_focus_in_event(move |_area, _event| {
                if let Some(rc) = weak.upgrade() {
                    if let Ok(mut a) = rc.try_borrow_mut() {
                        a.viewport_focus(tab_id, true);
                    }
                }
                glib::Propagation::Proceed
            });
        }

        Self {
            overlay,
            area,
            label,
            pixbuf,
            frame,
            loading,
            dims,
        }
    }

    pub fn widget(&self) -> &gtk::Overlay {
        &self.overlay
    }

    /// Move keyboard focus into the page viewport. Callers that just added
    /// the viewport to the window should prefer the deferred variant in
    /// `servo_cef` (grabbing before the widget is mapped can be dropped,
    /// leaving focus in the address entry).
    pub fn grab_focus(&self) {
        self.area.grab_focus();
    }

    pub fn set_pixbuf(&self, pb: Pixbuf) {
        *self.frame.borrow_mut() = None;
        *self.pixbuf.borrow_mut() = Some(pb);
        if self.label.is_visible() {
            self.label.set_visible(false);
        }
        self.area.queue_draw();
    }

    pub fn has_frame(&self) -> bool {
        self.frame.borrow().is_some() || self.pixbuf.borrow().is_some()
    }

    /// Apply one CEF paint: copy only the dirty rows into the
    /// persistent BGRA buffer and queue redraws for just those areas
    /// (mapped through the letterbox transform). A size change
    /// reallocates the buffer; the helper forces a full-frame dirty
    /// rect after resize/visibility changes, so no stale pixels from
    /// a previous size or a background period survive.
    pub fn apply_bgra_frame(&self, width: u32, height: u32, dirty: &[[u32; 4]], bgra: &[u8]) {
        if width == 0 || height == 0 {
            return;
        }
        {
            let mut slot = self.frame.borrow_mut();
            let needs_alloc = slot
                .as_ref()
                .map(|f| f.width != width || f.height != height)
                .unwrap_or(true);
            if needs_alloc {
                *slot = Some(BgraFrame {
                    pixels: vec![0u8; width as usize * height as usize * 4],
                    width,
                    height,
                });
            }
            let f = slot.as_mut().expect("frame just allocated");
            apply_dirty(&mut f.pixels, width, height, dirty, bgra);
        }
        *self.pixbuf.borrow_mut() = None;
        self.dims.set((width, height));
        if self.label.is_visible() {
            self.label.set_visible(false);
        }
        // Queue only the dirty areas when the widget is allocated;
        // fall back to a full redraw before first allocation.
        let aw = self.area.allocated_width();
        let ah = self.area.allocated_height();
        if aw <= 1 || ah <= 1 {
            self.area.queue_draw();
            return;
        }
        let (rx, ry, rw, _rh) = frame_rect(aw as f64, ah as f64, width as f64, height as f64);
        let scale = rw / width.max(1) as f64;
        for &[x, y, w, h] in dirty {
            let qx = (rx + x as f64 * scale).floor() as i32;
            let qy = (ry + y as f64 * scale).floor() as i32;
            let qw = ((w as f64 * scale).ceil() as i32 + 1).max(1);
            let qh = ((h as f64 * scale).ceil() as i32 + 1).max(1);
            self.area.queue_draw_area(qx, qy, qw, qh);
        }
    }

    pub fn hide_placeholder(&self) {
        if self.label.is_visible() {
            self.label.set_visible(false);
        }
    }

    pub fn set_loading(&self, loading: bool) {
        // paint_tab syncs this on every chrome refresh; an
        // unchanged state must not queue a full viewport redraw.
        let changed = self.loading.get() != loading;
        self.loading.set(loading);
        // Show the placeholder label only while loading and until the first
        // frame has arrived; afterwards the thin accent bar is enough.
        let has_frame = self.has_frame();
        let label_visible = loading && !has_frame;
        if self.label.is_visible() != label_visible {
            self.label.set_visible(label_visible);
            self.area.queue_draw();
        } else if changed {
            self.area.queue_draw();
        }
    }

    pub fn clear_frame(&self) {
        *self.pixbuf.borrow_mut() = None;
        *self.frame.borrow_mut() = None;
        self.area.queue_draw();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn action(name: &str, modifiers: Modifiers) -> Option<ShortcutAction> {
        page_shortcut_action(name, modifiers)
    }

    #[test]
    fn browser_shortcuts_are_intercepted_on_the_page() {
        // The original hole: these used to be forwarded to the engine.
        assert_eq!(action("t", Modifiers::CTRL), Some(ShortcutAction::NewTab));
        assert_eq!(action("w", Modifiers::CTRL), Some(ShortcutAction::CloseTab));
        assert_eq!(
            action("l", Modifiers::CTRL),
            Some(ShortcutAction::FocusAddress)
        );
        assert_eq!(action("r", Modifiers::CTRL), Some(ShortcutAction::Reload));
        assert_eq!(action("F5", Modifiers::NONE), Some(ShortcutAction::Reload));
        assert_eq!(
            action("R", Modifiers::CTRL_SHIFT),
            Some(ShortcutAction::HardReload)
        );
        assert_eq!(action("Left", Modifiers::ALT), Some(ShortcutAction::Back));
        assert_eq!(
            action("Right", Modifiers::ALT),
            Some(ShortcutAction::Forward)
        );
        assert_eq!(
            action("Escape", Modifiers::NONE),
            Some(ShortcutAction::StopLoading)
        );
        assert_eq!(
            action("Tab", Modifiers::CTRL),
            Some(ShortcutAction::NextTab)
        );
        // Shift+Tab arrives as ISO_Left_Tab from GDK.
        assert_eq!(
            action("ISO_Left_Tab", Modifiers::CTRL_SHIFT),
            Some(ShortcutAction::PrevTab)
        );
        assert_eq!(
            action("3", Modifiers::CTRL),
            Some(ShortcutAction::SelectTab(3))
        );
        assert_eq!(
            action("d", Modifiers::CTRL),
            Some(ShortcutAction::ToggleBookmark)
        );
        assert_eq!(
            action("h", Modifiers::CTRL),
            Some(ShortcutAction::ShowHistory)
        );
    }

    #[test]
    fn editing_and_typing_stay_with_the_page() {
        for name in ["a", "c", "v", "x", "z", "y"] {
            assert_eq!(action(name, Modifiers::CTRL), None, "Ctrl+{name}");
        }
        assert_eq!(action("Left", Modifiers::CTRL), None);
        assert_eq!(action("Right", Modifiers::CTRL), None);
        assert_eq!(action("BackSpace", Modifiers::CTRL), None);
        assert_eq!(action("Delete", Modifiers::CTRL), None);
        // Plain typing, plain Tab/Shift+Tab (focus movement inside the
        // page) and unbound page shortcuts are not intercepted.
        assert_eq!(action("t", Modifiers::NONE), None);
        assert_eq!(action("Tab", Modifiers::NONE), None);
        assert_eq!(action("ISO_Left_Tab", Modifiers::SHIFT), None);
        assert_eq!(action("Return", Modifiers::NONE), None);
        // Alt+Enter is address-bar scope only.
        assert_eq!(action("Return", Modifiers::ALT), None);
        // Unknown / bare-modifier keys fall through untouched.
        assert_eq!(action("Control_L", Modifiers::CTRL), None);
        assert_eq!(action("XF86AudioPlay", Modifiers::NONE), None);
    }

    #[test]
    fn frame_rect_never_distorts() {
        // QA case: 1100x700 Servo frame in a wider/shorter allocation.
        // Old code scaled X by 1240/1100 and Y by 640/700 (stretch +
        // squash); the rect must keep the 1100:700 aspect instead.
        let (x, y, w, h) = frame_rect(1240.0, 640.0, 1100.0, 700.0);
        assert!(
            (w / h - 1100.0 / 700.0).abs() < 1e-9,
            "aspect kept: {w}x{h}"
        );
        assert_eq!(h, 640.0, "height is the limiting axis");
        assert!(x > 0.0 && y == 0.0, "centred with side bars: x={x} y={y}");
        assert!((x - (1240.0 - w) / 2.0).abs() < 1e-9);

        // Taller allocation than frame: top/bottom bars.
        let (x, y, w, h) = frame_rect(800.0, 900.0, 1100.0, 700.0);
        assert!((w / h - 1100.0 / 700.0).abs() < 1e-9);
        assert_eq!(w, 800.0);
        assert!(x == 0.0 && y > 0.0);

        // Matching aspect: full-bleed, exactly the old behaviour.
        assert_eq!(
            frame_rect(1100.0, 700.0, 1100.0, 700.0),
            (0.0, 0.0, 1100.0, 700.0)
        );
        assert_eq!(
            frame_rect(2200.0, 1400.0, 1100.0, 700.0),
            (0.0, 0.0, 2200.0, 1400.0)
        );

        // Degenerate sizes stay finite and inside the allocation.
        let (x, y, w, h) = frame_rect(0.0, 0.0, 0.0, 0.0);
        assert!(x >= 0.0 && y >= 0.0 && w <= 1.0 && h <= 1.0);
    }

    #[test]
    fn widget_to_engine_inverts_letterbox() {
        // 1100x700 frame letterboxed in 1240x640: drawn width is
        // 640*1100/700 ~= 1005.7, so bars are ~117px on each side.
        let (rx, _ry, rw, _rh) = frame_rect(1240.0, 640.0, 1100.0, 700.0);
        // Centre of the widget is the centre of the page.
        assert_eq!(
            widget_to_engine(1240.0, 640.0, 1100, 700, 620.0, 320.0),
            (550, 350)
        );
        // Frame corners map to page corners, not stretched positions.
        assert_eq!(widget_to_engine(1240.0, 640.0, 1100, 700, rx, 0.0), (0, 0));
        assert_eq!(
            widget_to_engine(1240.0, 640.0, 1100, 700, rx + rw - 1.0, 639.0),
            (1099, 699)
        );
        // Clicks in the bars clamp to the nearest edge.
        assert_eq!(
            widget_to_engine(1240.0, 640.0, 1100, 700, 0.0, 320.0),
            (0, 350)
        );
        assert_eq!(
            widget_to_engine(1240.0, 640.0, 1100, 700, 1239.0, 320.0),
            (1099, 350)
        );
        // Full-bleed case is the plain proportional mapping.
        assert_eq!(
            widget_to_engine(1100.0, 700.0, 1100, 700, 275.0, 175.0),
            (275, 175)
        );
    }

    #[test]
    fn apply_dirty_copies_only_dirty_rows() {
        // 4x3 view, dirty 2x2 at (1,1): payload is 2 rows of 2 BGRA px.
        let mut pixels = vec![0u8; 4 * 3 * 4];
        let payload: Vec<u8> = (1..=16).collect();
        apply_dirty(&mut pixels, 4, 3, &[[1, 1, 2, 2]], &payload);
        // Row 0 untouched.
        assert!(pixels[0..16].iter().all(|&b| b == 0));
        // Row 1: px0 untouched, px1..3 = payload[0..8], px3 untouched.
        assert_eq!(&pixels[16..20], &[0, 0, 0, 0]);
        assert_eq!(&pixels[20..28], &payload[0..8]);
        assert_eq!(&pixels[28..32], &[0, 0, 0, 0]);
        // Row 2: payload[8..16] at px1..3.
        assert_eq!(&pixels[36..44], &payload[8..16]);
        // Out-of-view rects are clamped without desyncing offsets:
        // a 2x1 rect at (3,0) writes only its first pixel.
        let payload2: Vec<u8> = vec![9, 9, 9, 255, 8, 8, 8, 255];
        apply_dirty(&mut pixels, 4, 3, &[[3, 0, 2, 1]], &payload2);
        assert_eq!(&pixels[12..16], &[9, 9, 9, 255]);
    }
}
