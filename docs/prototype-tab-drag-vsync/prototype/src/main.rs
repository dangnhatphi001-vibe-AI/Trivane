//! GTK3 tab-drag spike: three ways to move tabs, measured.
//!
//! Modes:
//!   bench-box-size    current approach: animate size_request/margin
//!                     in a GtkBox (relayout every frame)
//!   bench-fixed       GtkFixed + move() per frame (real widgets)
//!   bench-overlay     GtkBox untouched + DrawingArea overlay that
//!                     blits cached tab snapshots at x offsets
//!   bench-overlay0    overlay + real tabs at opacity 0 underneath
//!   interactive       (default) overlay drag with mouse AND touch
//!                     via GtkGestureDrag, neighbour spring slide,
//!                     autoscroll, Esc cancel, drop commits order
//!
//! Bench method: synchronous layout+paint CPU per frame (mutate ->
//! size_allocate whole window -> draw strip into an offscreen
//! surface), plus size-allocate/draw signal counters. This isolates
//! the CPU the shell itself spends; it is NOT a vsync/present
//! measurement (Xvfb has no 75 Hz compositor). Present-interval
//! stats must be taken on the real PC with the tick-callback stats
//! hook described in ../README.md.

mod drag_core;

use drag_core::{
    autoscroll_velocity, pinned_run_bounds, press_decision, DragSession, FrameStats,
    MotionCoalescer, PressDecision, Slide,
};
use gtk::prelude::*;
use gtk::{gdk, glib, pango};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Instant;

const TAB_W: i32 = 200;
const TAB_H: i32 = 36;
const GAP: i32 = 2;

fn install_css() {
    let provider = gtk::CssProvider::new();
    provider
        .load_from_data(
            b"
            window { background: #202124; }
            .strip-bg { background-image: linear-gradient(to bottom, #3c4043, #292a2d); }
            .tab { background: #35363a; border-radius: 8px 8px 0 0; }
            .tab.active { background: #4a4d52; }
            .tab-main { background: transparent; border: none; color: #e8eaed;
                        padding: 6px 8px; }
            .tab-main:hover { background: rgba(255,255,255,0.08); }
            .tab-close { background: transparent; border: none; color: #bdc1c6;
                         padding: 2px 6px; }
            .toolbar { color: #9aa0a6; padding: 8px; }
            ",
        )
        .unwrap();
    gtk::StyleContext::add_provider_for_screen(
        &gdk::Screen::default().unwrap(),
        &provider,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
}

/// Tab widget shaped like the real one: Box > [main button
/// (badge+title), close button], fixed 200px strip width.
fn build_tab(id: usize, active: bool) -> (gtk::Box, gtk::Button) {
    let root = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    root.style_context().add_class("tab");
    if active {
        root.style_context().add_class("active");
    }
    root.set_size_request(TAB_W, TAB_H);
    let main_btn = gtk::Button::new();
    main_btn.style_context().add_class("tab-main");
    main_btn.set_can_focus(false);
    main_btn.set_hexpand(true);
    let inner = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let badge = gtk::Label::new(Some("W"));
    let title = gtk::Label::new(Some(&format!("Tab {id} — tiêu đề dài để ellipsize")));
    title.set_ellipsize(pango::EllipsizeMode::End);
    title.set_max_width_chars(16);
    title.set_width_chars(4);
    title.set_xalign(0.0);
    title.set_hexpand(true);
    inner.pack_start(&badge, false, false, 0);
    inner.pack_start(&title, true, true, 0);
    main_btn.add(&inner);
    let close = gtk::Button::with_label("×");
    close.style_context().add_class("tab-close");
    close.set_can_focus(false);
    root.pack_start(&main_btn, true, true, 0);
    root.pack_end(&close, false, false, 0);
    (root, main_btn)
}

/// Rasterise a tab widget once into a cached surface (the
/// "transform layer" GTK3 does not provide). Scale-factor aware.
fn snapshot(root: &gtk::Box) -> cairo::ImageSurface {
    let alloc = root.allocation();
    let scale = root.scale_factor().max(1);
    let surface = cairo::ImageSurface::create(
        cairo::Format::ARgb32,
        alloc.width() * scale,
        alloc.height() * scale,
    )
    .unwrap();
    {
        let cr = cairo::Context::new(&surface).unwrap();
        cr.scale(scale as f64, scale as f64);
        cr.translate(-alloc.x() as f64, -alloc.y() as f64);
        root.draw(&cr);
    }
    surface
}

#[derive(Default)]
struct Counters {
    win_alloc: Cell<u64>,
    strip_alloc: Cell<u64>,
    tab_alloc: Cell<u64>,
    tab_draw: Cell<u64>,
}

fn watch(counters: &Rc<Counters>, window: &gtk::Window, strip: &gtk::Widget, tab0: &gtk::Box) {
    let c = counters.clone();
    window.connect_size_allocate(move |_, _| c.win_alloc.set(c.win_alloc.get() + 1));
    let c = counters.clone();
    strip.connect_size_allocate(move |_, _| c.strip_alloc.set(c.strip_alloc.get() + 1));
    let c = counters.clone();
    tab0.connect_size_allocate(move |_, _| c.tab_alloc.set(c.tab_alloc.get() + 1));
    let c = counters.clone();
    tab0.connect_draw(move |_, _| {
        c.tab_draw.set(c.tab_draw.get() + 1);
        glib::Propagation::Proceed
    });
}

/// Process CPU time (user+system) in ms from /proc/self/stat.
/// Wall-clock per-frame timing is meaningless when the machine is
/// shared/throttled; CPU time excludes scheduler waiting.
fn process_cpu_ms() -> f64 {
    let stat = std::fs::read_to_string("/proc/self/stat").unwrap_or_default();
    // Fields after the parenthesised comm: utime=field14, stime=15,
    // i.e. indices 11,12 in the post-comm split. USER_HZ=100.
    let after = stat.rsplit(')').next().unwrap_or("");
    let f: Vec<&str> = after.split_whitespace().collect();
    let ticks: f64 = [11usize, 12]
        .iter()
        .filter_map(|&i| f.get(i).and_then(|v| v.parse::<f64>().ok()))
        .sum();
    ticks * 10.0
}

fn pump() {
    while gtk::events_pending() {
        gtk::main_iteration_do(false);
    }
}

/// One bench frame's worth of tab x positions: dragged tab ping-pongs
/// across the strip, three neighbours slide the other way.
fn frame_offsets(frame: usize, frames: usize, n: usize) -> Vec<f64> {
    let total = (n as i32 * (TAB_W + GAP)) as f64;
    let t = frame as f64 / frames as f64;
    let tri = if t < 0.5 { t * 2.0 } else { 2.0 - t * 2.0 };
    let drag_x = tri * (total - TAB_W as f64);
    (0..n)
        .map(|i| {
            let slot = i as f64 * (TAB_W + GAP) as f64;
            if i == 0 {
                drag_x
            } else if (1..=3).contains(&i) {
                // Neighbours yield one slot as the dragged tab passes.
                let yield_amt = ((drag_x - slot + TAB_W as f64) / TAB_W as f64).clamp(0.0, 1.0);
                slot - yield_amt * (TAB_W + GAP) as f64
            } else {
                slot
            }
        })
        .collect()
}

fn bench(mode: &str, n: usize, frames: usize) {
    gtk::init().unwrap();
    install_css();
    let window = gtk::Window::new(gtk::WindowType::Toplevel);
    window.set_default_size(1600, 220);
    let vbox = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let toolbar = gtk::Label::new(Some("toolbar (static)"));
    toolbar.style_context().add_class("toolbar");
    toolbar.set_xalign(0.0);
    vbox.pack_start(&toolbar, false, false, 0);

    let tabs: Vec<(gtk::Box, gtk::Button)> =
        (0..n).map(|i| build_tab(i, i == 0)).collect();
    let counters = Rc::new(Counters::default());
    // Overlay paint state: (surfaces, offsets) read by draw handler.
    let overlay_state: Rc<RefCell<Option<(Vec<cairo::ImageSurface>, Vec<f64>)>>> =
        Rc::new(RefCell::new(None));

    let strip_host: gtk::Widget = match mode {
        "bench-fixed" | "bench-fixed-damage" => {
            let fixed = gtk::Fixed::new();
            fixed.style_context().add_class("strip-bg");
            fixed.set_size_request(n as i32 * (TAB_W + GAP), TAB_H);
            for (i, (root, _)) in tabs.iter().enumerate() {
                fixed.put(root, i as i32 * (TAB_W + GAP), 0);
            }
            vbox.pack_start(&fixed, false, false, 0);
            fixed.upcast()
        }
        "bench-overlay" | "bench-overlay0" | "bench-overlay-damage" => {
            let overlay = gtk::Overlay::new();
            let tab_box = gtk::Box::new(gtk::Orientation::Horizontal, GAP);
            tab_box.style_context().add_class("strip-bg");
            for (root, _) in &tabs {
                tab_box.pack_start(root, false, false, 0);
            }
            overlay.add(&tab_box);
            let area = gtk::DrawingArea::new();
            let state = overlay_state.clone();
            area.connect_draw(move |_, cr| {
                if let Some((surfaces, offsets)) = state.borrow().as_ref() {
                    // Strip background (gradient) then blit snapshots.
                    let grad = cairo::LinearGradient::new(0.0, 0.0, 0.0, TAB_H as f64);
                    grad.add_color_stop_rgb(0.0, 0.235, 0.251, 0.263);
                    grad.add_color_stop_rgb(1.0, 0.161, 0.165, 0.176);
                    cr.set_source(&grad).unwrap();
                    cr.rectangle(0.0, 0.0, 4000.0, TAB_H as f64);
                    cr.fill().unwrap();
                    // Neighbours first, dragged (index 0) on top.
                    for i in (0..surfaces.len()).rev() {
                        cr.set_source_surface(&surfaces[i], offsets[i], 0.0)
                            .unwrap();
                        cr.paint().unwrap();
                    }
                }
                glib::Propagation::Proceed
            });
            overlay.add_overlay(&area);
            overlay.set_overlay_pass_through(&area, true);
            vbox.pack_start(&overlay, false, false, 0);
            overlay.upcast()
        }
        _ => {
            // bench-box-size: current GtkBox strip.
            let tab_box = gtk::Box::new(gtk::Orientation::Horizontal, GAP);
            tab_box.style_context().add_class("strip-bg");
            for (root, _) in &tabs {
                tab_box.pack_start(root, false, false, 0);
            }
            vbox.pack_start(&tab_box, false, false, 0);
            tab_box.upcast()
        }
    };
    let page = gtk::Label::new(Some("page (static)"));
    vbox.pack_start(&page, true, true, 0);
    window.add(&vbox);
    watch(&counters, &window, &strip_host, &tabs[0].0);
    window.show_all();
    pump();

    if mode.starts_with("bench-overlay") {
        let surfaces: Vec<_> = tabs.iter().map(|(r, _)| snapshot(r)).collect();
        *overlay_state.borrow_mut() = Some((surfaces, frame_offsets(0, frames, n)));
        if mode == "bench-overlay0" {
            for (root, _) in &tabs {
                root.set_opacity(0.0);
            }
            pump();
        }
    }

    let alloc = strip_host.allocation();
    let surface =
        cairo::ImageSurface::create(cairo::Format::ARgb32, alloc.width().max(1), TAB_H).unwrap();
    let mut stats = FrameStats::default();
    let warmup = 60usize;
    let (mut base_win, mut base_strip, mut base_tab, mut base_draw) = (0, 0, 0, 0);
    let mut cpu_start = 0.0;
    for frame in 0..frames + warmup {
        let offsets = frame_offsets(frame % frames, frames, n);
        let drag_x = offsets[0];
        let start = Instant::now();
        match mode {
            "bench-fixed" | "bench-fixed-damage" => {
                let fixed = strip_host.clone().downcast::<gtk::Fixed>().unwrap();
                for i in 0..4.min(n) {
                    fixed.move_(&tabs[i].0, offsets[i].round() as i32, 0);
                }
            }
            "bench-overlay" | "bench-overlay0" | "bench-overlay-damage" => {
                if let Some((_, offs)) = overlay_state.borrow_mut().as_mut() {
                    *offs = offsets;
                }
                strip_host.queue_draw();
            }
            _ => {
                // Current enter/close animation: one tab's
                // size_request sweeps 28..200, relayouting the box.
                let w = 28.0 + (TAB_W as f64 - 28.0) * ((frame % 12) as f64 / 11.0);
                tabs[0].0.set_size_request(w.round() as i32, TAB_H);
            }
        }
        // Force the layout phase + paint the strip synchronously.
        window.size_allocate(&window.allocation());
        {
            let cr = cairo::Context::new(&surface).unwrap();
            cr.translate(-alloc.x() as f64, -alloc.y() as f64);
            if mode.ends_with("-damage") {
                // Real GTK damage for move()/overlay: only the
                // moved tabs' old+new rects (~3 tabs wide), unlike
                // box size animation which shifts/damages all.
                cr.rectangle(drag_x - 202.0, 0.0, 3.0 * 202.0, TAB_H as f64);
                cr.clip();
            }
            strip_host.draw(&cr);
        }
        let cpu_ms = start.elapsed().as_secs_f64() * 1000.0;
        if frame == warmup - 1 {
            cpu_start = process_cpu_ms();
            base_win = counters.win_alloc.get();
            base_strip = counters.strip_alloc.get();
            base_tab = counters.tab_alloc.get();
            base_draw = counters.tab_draw.get();
        } else if frame >= warmup {
            stats.record(0.0, cpu_ms);
        }
    }
    let s = stats.summary();
    let f = frames as f64;
    let cpu_per_frame = (process_cpu_ms() - cpu_start) / frames as f64;
    println!(
        "{mode}: tabs={n} frames={frames} process-cpu/frame={cpu_per_frame:.3}ms          wall_ms p50={:.3} p95={:.3} max={:.3} | \
         size-allocate/frame window={:.2} strip={:.2} tab0={:.2} | tab0 draw/frame={:.2}",
        s.cpu_p50,
        s.cpu_p95,
        s.cpu_max,
        (counters.win_alloc.get() - base_win) as f64 / f,
        (counters.strip_alloc.get() - base_strip) as f64 / f,
        (counters.tab_alloc.get() - base_tab) as f64 / f,
        (counters.tab_draw.get() - base_draw) as f64 / f,
    );
}

// ------------------------------------------------------------ interactive

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    Idle,
    Pressed,
    Dragging,
    Dropping,   // released: dragged springs to its slot, then commit
    Cancelling, // Esc: springs home, order unchanged
}

struct DragUi {
    phase: Phase,
    order: Vec<usize>, // tab ids in current box order
    session: Option<DragSession>,
    slides: Vec<Slide>, // per tab id
    surfaces: Vec<cairo::ImageSurface>,
    dragged: usize,
    start_root_x: f64,
    start_drag_x: f64,
    grab_offset: f64,
    start_scroll: f64,
    coalescer: MotionCoalescer,
    ticking: bool,
    last_frame_us: i64,
    stats: FrameStats,
}

fn interactive(n: usize) {
    gtk::init().unwrap();
    install_css();
    let window = gtk::Window::new(gtk::WindowType::Toplevel);
    window.set_title("Tab drag prototype — kéo tab, Esc hủy");
    window.set_default_size(1100, 260);
    let vbox = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let hint = gtk::Label::new(Some(
        "Kéo tab bằng chuột hoặc cảm ứng. Tab khác trượt né (spring). Esc = hủy.",
    ));
    hint.style_context().add_class("toolbar");
    hint.set_xalign(0.0);
    vbox.pack_start(&hint, false, false, 0);

    let overlay = gtk::Overlay::new();
    let scroll = gtk::ScrolledWindow::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
    scroll.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Never);
    scroll.set_propagate_natural_height(true);
    let tab_box = gtk::Box::new(gtk::Orientation::Horizontal, GAP);
    tab_box.style_context().add_class("strip-bg");
    let tabs: Vec<(gtk::Box, gtk::Button)> =
        (0..n).map(|i| build_tab(i, i == 2)).collect();
    for (root, _) in &tabs {
        tab_box.pack_start(root, false, false, 0);
    }
    scroll.add(&tab_box);
    overlay.add(&scroll);
    let area = gtk::DrawingArea::new();
    overlay.add_overlay(&area);
    overlay.set_overlay_pass_through(&area, true);
    vbox.pack_start(&overlay, false, false, 0);
    let page = gtk::Label::new(Some("page"));
    vbox.pack_start(&page, true, true, 0);
    window.add(&vbox);

    let roots: Vec<gtk::Box> = tabs.iter().map(|(r, _)| r.clone()).collect();
    let ui = Rc::new(RefCell::new(DragUi {
        phase: Phase::Idle,
        order: (0..n).collect(),
        session: None,
        slides: (0..n).map(|i| Slide::new(i as f64 * (TAB_W + GAP) as f64)).collect(),
        surfaces: Vec::new(),
        dragged: 0,
        start_root_x: 0.0,
        start_drag_x: 0.0,
        grab_offset: 0.0,
        start_scroll: 0.0,
        coalescer: MotionCoalescer::default(),
        ticking: false,
        last_frame_us: 0,
        stats: FrameStats::default(),
    }));

    // Overlay paint: only while dragging/dropping. Damage-limited
    // by queue_draw_area in the tick; cairo clip does the rest.
    {
        let ui = ui.clone();
        let scroll = scroll.clone();
        area.connect_draw(move |_, cr| {
            let ui = ui.borrow();
            if ui.phase == Phase::Idle || ui.phase == Phase::Pressed {
                return glib::Propagation::Proceed;
            }
            let scroll_x = scroll.hadjustment().value();
            let grad = cairo::LinearGradient::new(0.0, 0.0, 0.0, TAB_H as f64);
            grad.add_color_stop_rgb(0.0, 0.235, 0.251, 0.263);
            grad.add_color_stop_rgb(1.0, 0.161, 0.165, 0.176);
            cr.set_source(&grad).unwrap();
            if let Ok((x1, y1, x2, y2)) = cr.clip_extents() {
                cr.rectangle(x1, y1, x2 - x1, y2 - y1);
                cr.fill().unwrap();
            }
            for &id in ui.order.iter().filter(|&&id| id != ui.dragged) {
                cr.set_source_surface(&ui.surfaces[id], ui.slides[id].x - scroll_x, 0.0)
                    .unwrap();
                cr.paint().unwrap();
            }
            // Dragged tab on top, lifted 1px with a soft shadow.
            let dx = ui.slides[ui.dragged].x - scroll_x;
            cr.set_source_rgba(0.0, 0.0, 0.0, 0.35);
            cr.rectangle(dx + 2.0, 3.0, TAB_W as f64, TAB_H as f64);
            cr.fill().unwrap();
            cr.set_source_surface(&ui.surfaces[ui.dragged], dx, -1.0)
                .unwrap();
            cr.paint().unwrap();
            glib::Propagation::Proceed
        });
    }

    // Tick driver: one callback for the whole strip, installed at
    // drag start, removed when everything settles (idle = 0 wakeups).
    fn ensure_tick(
        ui: &Rc<RefCell<DragUi>>,
        area: &gtk::DrawingArea,
        scroll: &gtk::ScrolledWindow,
        tab_box: &gtk::Box,
        roots: &[gtk::Box],
    ) {
        if ui.borrow().ticking {
            return;
        }
        ui.borrow_mut().ticking = true;
        let ui = ui.clone();
        let area = area.clone();
        let scroll = scroll.clone();
        let tab_box = tab_box.clone();
        let roots: Vec<gtk::Box> = roots.to_vec();
        area.clone().add_tick_callback(move |_, clock| {
            let frame_start = Instant::now();
            let now_us = clock.frame_time();
            let mut done = false;
            {
                let mut ui = ui.borrow_mut();
                let dt = if ui.last_frame_us > 0 {
                    (now_us - ui.last_frame_us) as f64 / 1_000_000.0
                } else {
                    1.0 / 75.0
                };
                let interval_ms = dt * 1000.0;
                ui.last_frame_us = now_us;
                match ui.phase {
                    Phase::Dragging => {
                        // Autoscroll first: it shifts content coords.
                        if let Some((root_x, _)) = ui.coalescer.peek() {
                            let vp_x = root_x - ui.start_root_x
                                + (ui.start_drag_x - ui.start_scroll);
                            let vel = autoscroll_velocity(vp_x, scroll.allocated_width() as f64);
                            if vel != 0.0 {
                                let adj = scroll.hadjustment();
                                adj.set_value(
                                    (adj.value() + vel * dt)
                                        .clamp(adj.lower(), adj.upper() - adj.page_size()),
                                );
                            }
                        }
                        if let Some((root_x, _)) = ui.coalescer.take() {
                            let scroll_delta = scroll.hadjustment().value() - ui.start_scroll;
                            // Pointer in strip-content coords:
                            // slot + in-tab grab offset + root delta
                            // + however far autoscroll moved content.
                            let pointer_content_x = ui.start_drag_x
                                + ui.grab_offset
                                + (root_x - ui.start_root_x)
                                + scroll_delta;
                            if let Some(session) = ui.session.as_mut() {
                                session.pointer_move(pointer_content_x);
                            }
                        }
                        retarget_neighbours(&mut ui);
                        if let Some(drag_x) = ui.session.as_ref().map(|s| s.drag_x()) {
                            let dragged = ui.dragged;
                            ui.slides[dragged].x = drag_x; // 1:1
                            ui.slides[dragged].v = 0.0;
                            ui.slides[dragged].to = drag_x;
                        }
                        step_slides(&mut ui, dt);
                    }
                    Phase::Dropping | Phase::Cancelling => {
                        let moving = step_slides(&mut ui, dt);
                        if !moving {
                            // Commit once: repack real widgets in the
                            // final order under the overlay, then hide
                            // the overlay in the same frame.
                            if ui.phase == Phase::Dropping {
                                if let Some(session) = &ui.session {
                                    let mut order = Vec::new();
                                    session.visual_order(&mut order);
                                    ui.order = order.iter().map(|&pos| ui.order[pos]).collect();
                                }
                            }
                            for &id in &ui.order.clone() {
                                tab_box.remove(&roots[id]);
                                tab_box.pack_start(&roots[id], false, false, 0);
                            }
                            tab_box.show_all();
                            println!("order now: {:?}", ui.order);
                            let s = ui.stats.summary();
                            println!(
                                "drag stats: frames={} interval p50={:.2} p95={:.2} max={:.2} \
                                 dropped={:.1}% tick-cpu p95={:.3}ms",
                                s.frames, s.interval_p50, s.interval_p95, s.interval_max,
                                s.dropped_pct, s.cpu_p95
                            );
                            ui.phase = Phase::Idle;
                            ui.session = None;
                            ui.surfaces.clear();
                            ui.ticking = false;
                            done = true;
                        }
                    }
                    _ => {
                        ui.ticking = false;
                        done = true;
                    }
                }
                let cpu = frame_start.elapsed().as_secs_f64() * 1000.0;
                ui.stats.record(interval_ms, cpu);
            }
            // Damage: whole strip height, but only while dragging;
            // real code unions old/new rects of moved surfaces.
            area.queue_draw_area(0, 0, area.allocated_width(), TAB_H + 4);
            if done {
                glib::ControlFlow::Break
            } else {
                glib::ControlFlow::Continue
            }
        });
    }

    fn retarget_neighbours(ui: &mut DragUi) {
        let Some(session) = &ui.session else { return };
        let mut order = Vec::new();
        session.visual_order(&mut order);
        let mut slots = Vec::new();
        session.visual_slot_x(&order, &mut slots);
        for (pos, &orig_pos) in order.iter().enumerate() {
            let id = ui.order[orig_pos];
            if id != ui.dragged {
                ui.slides[id].retarget(slots[pos]);
            }
        }
    }

    fn step_slides(ui: &mut DragUi, dt: f64) -> bool {
        let mut moving = false;
        for id in 0..ui.slides.len() {
            if ui.phase == Phase::Dragging && id == ui.dragged {
                continue;
            }
            if ui.slides[id].step(dt, false) {
                moving = true;
            }
        }
        moving
    }

    // Gesture per tab main button: mouse + touch unified.
    for (id, (root, main_btn)) in tabs.iter().enumerate() {
        let gesture = gtk::GestureDrag::new(main_btn);
        gesture.set_touch_only(false);
        gesture.set_button(1);
        // Capture phase on the button so we can claim the sequence
        // before the ScrolledWindow's kinetic-scroll gesture does.
        gesture.set_propagation_phase(gtk::PropagationPhase::Capture);
        let press: Rc<RefCell<Option<(f64, f64, bool)>>> = Rc::new(RefCell::new(None));
        {
            let ui = ui.clone();
            let press = press.clone();
            let root = root.clone();
            let roots = roots.clone();
            let area = area.clone();
            let scroll = scroll.clone();
            let tab_box = tab_box.clone();
            let gesture_c = gesture.clone();
            gesture.connect_drag_begin(move |g, start_x, _start_y| {
                let seq = g.current_sequence();
                let event = g.last_event(seq.as_ref());
                let (root_x, root_y) = event
                    .as_ref()
                    .and_then(|e| e.root_coords())
                    .unwrap_or((0.0, 0.0));
                let touch = event
                    .as_ref()
                    .map(|e| e.event_type() == gdk::EventType::TouchBegin)
                    .unwrap_or(false);
                *press.borrow_mut() = Some((root_x, root_y, touch));
                let mut ui = ui.borrow_mut();
                if ui.phase != Phase::Idle {
                    return;
                }
                ui.phase = Phase::Pressed;
                ui.dragged = id;
                ui.start_root_x = root_x;
                ui.start_scroll = scroll.hadjustment().value();
                let pos = ui.order.iter().position(|&t| t == id).unwrap();
                ui.start_drag_x = pos as f64 * (TAB_W + GAP) as f64;
                // start_x is relative to the main button, which
                // starts at the tab's left edge: that is exactly
                // the grab offset inside the tab.
                ui.grab_offset = start_x.clamp(0.0, TAB_W as f64);
                let _ = &root;
                let _ = &roots;
                let _ = &area;
                let _ = &tab_box;
                let _ = &gesture_c;
            });
        }
        {
            let ui = ui.clone();
            let press = press.clone();
            let roots = roots.clone();
            let area = area.clone();
            let scroll = scroll.clone();
            let tab_box = tab_box.clone();
            gesture.connect_drag_update(move |g, offset_x, offset_y| {
                let Some((_, _, touch)) = *press.borrow() else {
                    return;
                };
                let seq = g.current_sequence();
                let root_x = g
                    .last_event(seq.as_ref())
                    .and_then(|e| e.root_coords())
                    .map(|(x, _)| x)
                    .unwrap_or(0.0);
                let mut st = ui.borrow_mut();
                match st.phase {
                    Phase::Pressed => match press_decision(offset_x, offset_y, touch) {
                        PressDecision::Pending => {}
                        PressDecision::RejectScroll => {
                            g.set_state(gtk::EventSequenceState::Denied);
                            st.phase = Phase::Idle;
                        }
                        PressDecision::Drag => {
                            // Claim: button click is suppressed,
                            // kinetic scrolling loses the sequence.
                            g.set_state(gtk::EventSequenceState::Claimed);
                            let n = st.order.len();
                            let pos = st.order.iter().position(|&t| t == st.dragged).unwrap();
                            let pinned = vec![false; n];
                            let (lo, hi) = pinned_run_bounds(&pinned, pos);
                            // Snapshot every tab once, frozen geometry.
                            st.surfaces = st
                                .order
                                .iter()
                                .map(|&tid| snapshot(&roots[tid]))
                                .collect();
                            // surfaces indexed by position; reindex by id
                            let mut by_id: Vec<Option<cairo::ImageSurface>> =
                                (0..n).map(|_| None).collect();
                            let order_snapshot = st.order.clone();
                            for (pos2, surf) in st.surfaces.drain(..).enumerate() {
                                by_id[order_snapshot[pos2]] = Some(surf);
                            }
                            st.surfaces =
                                by_id.into_iter().map(|s| s.unwrap()).collect();
                            for pos2 in 0..n {
                                let tid = st.order[pos2];
                                st.slides[tid] =
                                    Slide::new(pos2 as f64 * (TAB_W + GAP) as f64);
                            }
                            st.session = Some(DragSession::new(
                                vec![TAB_W as f64; n],
                                GAP as f64,
                                pos,
                                st.grab_offset,
                                lo,
                                hi,
                            ));
                            st.phase = Phase::Dragging;
                            st.stats = FrameStats::default();
                            st.last_frame_us = 0;
                            st.coalescer.push(root_x, 0.0);
                            drop(st);
                            ensure_tick(&ui, &area, &scroll, &tab_box, &roots);
                        }
                    },
                    Phase::Dragging => {
                        st.coalescer.push(root_x, 0.0);
                    }
                    _ => {}
                }
            });
        }
        {
            let ui = ui.clone();
            let area = area.clone();
            let scroll = scroll.clone();
            let tab_box = tab_box.clone();
            let roots = roots.clone();
            gesture.connect_drag_end(move |_, _, _| {
                let mut st = ui.borrow_mut();
                match st.phase {
                    Phase::Pressed => st.phase = Phase::Idle, // plain click
                    Phase::Dragging => {
                        // Dragged tab springs from pointer x to slot.
                        let mut order = Vec::new();
                        let mut slots = Vec::new();
                        if let Some(session) = &st.session {
                            session.visual_order(&mut order);
                            session.visual_slot_x(&order, &mut slots);
                            let target = session.target();
                            let dragged = st.dragged;
                            st.slides[dragged].retarget(slots[target]);
                        }
                        st.phase = Phase::Dropping;
                        drop(st);
                        ensure_tick(&ui, &area, &scroll, &tab_box, &roots);
                    }
                    _ => {}
                }
            });
        }
        // Prototype only: keep the gesture alive for the process
        // lifetime. Real code stores it in TabUi.
        std::mem::forget(gesture);
        let _ = root;
    }

    // Esc cancels an active drag.
    {
        let ui = ui.clone();
        window.connect_key_press_event(move |_, event| {
            if event.keyval() == gdk::keys::constants::Escape {
                let mut ui = ui.borrow_mut();
                if ui.phase == Phase::Dragging {
                    if let Some(session) = ui.session.as_mut() {
                        session.cancel();
                    }
                    let home = ui.start_drag_x;
                    let dragged = ui.dragged;
                    ui.slides[dragged].retarget(home);
                    retarget_neighbours(&mut ui);
                    ui.phase = Phase::Cancelling;
                    return glib::Propagation::Stop;
                }
            }
            glib::Propagation::Proceed
        });
    }

    window.connect_delete_event(|_, _| {
        gtk::main_quit();
        glib::Propagation::Proceed
    });
    window.show_all();
    gtk::main();
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mode = args.get(1).map(|s| s.as_str()).unwrap_or("interactive");
    let n: usize = args
        .iter()
        .find_map(|a| a.strip_prefix("--tabs="))
        .and_then(|v| v.parse().ok())
        .unwrap_or(12);
    let frames: usize = args
        .iter()
        .find_map(|a| a.strip_prefix("--frames="))
        .and_then(|v| v.parse().ok())
        .unwrap_or(600);
    match mode {
        "bench-box-size" | "bench-fixed" | "bench-overlay" | "bench-overlay0"
        | "bench-fixed-damage" | "bench-overlay-damage" => {
            bench(mode, n, frames)
        }
        _ => interactive(n),
    }
}
