//! GTK3 tab-drag spike: GtkOverlay drag layer + placeholder + paint-offset FLIP.
//!
//! Research prototype only — not wired into ShadowBrowser. It mirrors
//! the real strip geometry (tab_root = GtkBox[main_btn, close_btn],
//! 200px wide, spacing 2, inside ScrolledWindow inside a HeaderBar
//! custom title) so the findings transfer; see ../README.md.
//!
//! Architecture being tested ("variant O1"):
//!   Window > GtkOverlay
//!              |- main: VBox[HeaderBar(tab_bar), fake page]
//!              '- overlay child (only while dragging): the real
//!                 tab_root widget, reparented out of tab_box,
//!                 positioned by the `get-child-position` signal,
//!                 pass-through so it never eats events.
//!   Each tab_root sits in a wrapper Box in tab_box. While dragging,
//!   the wrapper stays behind as the placeholder slot and siblings
//!   slide via paint-offset FLIP: the wrapper's draw handler does
//!   cairo_translate(offset) + propagate_draw(tab_root), animating
//!   offset to 0. No layout runs during the slide. (Margin-FLIP was
//!   tried first and is broken in GtkBox: the compensating negative
//!   margin, -(tab_w+spacing), exceeds the tab width, so GTK clamps
//!   allocations and warns — see ../README.md §3.)
//!   One capture-phase GtkGestureDrag on the overlay hit-tests tabs
//!   manually, so reparenting the dragged widget cannot break an
//!   active grab/gesture sequence on the tab itself, and the close
//!   button keeps working (gesture denies the sequence there).
//!
//! Run:      cargo run            (needs a display; Xvfb works)
//! Selftest: cargo run -- --selftest
//!   Drives press/drag/release through the same handler functions the
//!   gesture calls, asserts the final order, prints frame/layout
//!   counters, exits 0/1. Counters under Xvfb prove mechanism, not
//!   vsync — frame-interval numbers must come from the real machine.

mod logic;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gdk, glib};

use logic::*;

const TAB_W: i32 = 200;
const SPACING: i32 = 2;
const N_TABS: usize = 8;
const FLIP_MS: f64 = 140.0;
const SETTLE_MS: f64 = 120.0;

const CSS: &str = "
window { background-color: #202124; }
headerbar { background-color: #202124; border: none; box-shadow: none; padding: 0 4px; }
.tab { background-color: #292a2d; border-radius: 10px 10px 0 0; margin: 6px 1px 0 1px; }
.tab.active { background-color: #3c4043; }
.tab.dragging { background-color: #4a4d52; box-shadow: 0 4px 14px rgba(0,0,0,0.55); }
.tab-main { background: transparent; border: none; box-shadow: none; color: #e8eaed;
            padding: 5px 4px 5px 10px; min-height: 24px; }
.tab-close { background: transparent; border: none; box-shadow: none; color: #c4c9d1; padding: 2px; }
.drag-placeholder { background-color: rgba(138,180,248,0.10);
                   box-shadow: inset 0 0 0 1px rgba(138,180,248,0.35);
                   border-radius: 10px 10px 0 0; margin: 6px 1px 0 1px; }
.page { background-color: #35363a; color: #9aa0a6; }
.status { color: #9aa0a6; padding: 6px 10px; font-size: 12px; }
";

#[derive(Default)]
struct Counters {
    motion_updates: u64,
    tick_frames: u64,
    placeholder_moves: u64,
}

/// Drag-layer state read by the `get-child-position` signal handler.
/// It MUST live outside the App RefCell: `gtk_overlay_add_overlay`
/// emits get-child-position synchronously, i.e. re-entrantly while
/// the press handler already holds `borrow_mut()` — a handler that
/// borrows App panics (found by the selftest, first run). Same for
/// size-allocate counters: allocation signals can fire synchronously
/// from reorder_child/remove inside borrowed code. Cells only.
#[derive(Default)]
struct LayerState {
    /// (tab_root ptr, x, y, w, h) of the floating tab, if any.
    rect: Cell<Option<(usize, i32, i32, i32, i32)>>,
    child_position_calls: Cell<u64>,
    tab_box_allocations: Cell<u64>,
    overlay_allocations: Cell<u64>,
}

struct Drag {
    id: usize,
    /// Pointer position in overlay coords, latest motion sample.
    pointer: (f64, f64),
    /// Where inside the tab the pointer grabbed it (overlay space).
    grab_offset: (f64, f64),
    /// Strip row top in overlay coords (dragged tab's home y).
    strip_y: f64,
    /// Viewport (scrolled window) rect in overlay coords, for
    /// auto-scroll + content-space conversion. Refreshed per tick.
    viewport: (f64, f64), // (x, width)
    /// Frozen centres of remaining tabs, strip-content space.
    remaining_centres: Vec<f64>,
    /// Current placeholder insertion index into remaining list.
    insertion: usize,
    origin_insertion: usize,
    /// Dragged tab rect in overlay coords (what get-child-position
    /// returns). Updated only in the tick, never per motion event.
    rect: (i32, i32, i32, i32),
    /// Settle/cancel animation of rect.x; None while tracking pointer.
    settle: Option<(Anim, bool)>, // (anim, commit?)
}

struct App {
    overlay: gtk::Overlay,
    tab_box: gtk::Box,
    scrolled: gtk::ScrolledWindow,
    status: gtk::Label,
    /// Tab ids in strip order (the model move_tab would maintain).
    order: Vec<usize>,
    /// tab_root widgets by id.
    roots: Vec<gtk::Box>,
    /// Wrapper per tab in tab_box; stays as placeholder while dragging.
    wrappers: Vec<gtk::Box>,
    /// Paint offset (px) per tab for sibling FLIP; read by draw
    /// handlers, hence Cells outside any borrow.
    paint_offsets: Vec<Rc<Cell<i32>>>,
    close_btns: Vec<gtk::Button>,
    active: usize,
    /// Press candidate before threshold: (id, start pointer overlay xy).
    pressed: Option<(usize, f64, f64)>,
    drag: Option<Drag>,
    /// Running sibling FLIP: (tab id, full paint offset) + anim 1->0.
    flip: Option<(Vec<(usize, i32)>, Anim)>,
    tick_running: bool,
    counters: Counters,
    layer: Rc<LayerState>,
    selftest_done: Option<bool>,
}

type Shared = Rc<RefCell<App>>;

fn main() {
    let selftest = std::env::args().any(|a| a == "--selftest");
    gtk::init().expect("gtk init (need a display or Xvfb)");

    if let Some(screen) = gdk::Screen::default() {
        let provider = gtk::CssProvider::new();
        let _ = provider.load_from_data(CSS.as_bytes());
        gtk::StyleContext::add_provider_for_screen(
            &screen,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }

    let window = gtk::Window::new(gtk::WindowType::Toplevel);
    window.set_title("tab-drag-overlay prototype");
    window.set_default_size(1100, 420);
    window.connect_delete_event(|_, _| {
        gtk::main_quit();
        glib::Propagation::Proceed
    });

    // --- strip, mirroring ui/app/mod.rs build_ui ---------------------
    let tab_box = gtk::Box::new(gtk::Orientation::Horizontal, SPACING);
    tab_box.set_valign(gtk::Align::End);
    let scrolled = gtk::ScrolledWindow::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
    scrolled.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Never);
    scrolled.set_propagate_natural_height(true);
    scrolled.set_propagate_natural_width(true);
    scrolled.set_min_content_width(140);
    scrolled.add(&tab_box);
    let add_btn = gtk::Button::with_label("+");
    add_btn.set_valign(gtk::Align::Center);
    let tab_bar = gtk::Box::new(gtk::Orientation::Horizontal, 2);
    tab_bar.set_hexpand(true);
    tab_bar.pack_start(&scrolled, false, false, 0);
    tab_bar.pack_start(&add_btn, false, false, 0);
    let header = gtk::HeaderBar::new();
    header.set_show_close_button(true);
    header.set_custom_title(Some(&tab_bar));

    let page = gtk::Label::new(Some(
        "fake page — drag a tab left/right; Esc cancels; close × still works",
    ));
    page.style_context().add_class("page");
    page.set_hexpand(true);
    page.set_vexpand(true);
    let status = gtk::Label::new(Some("order: 0 1 2 3 4 5 6 7"));
    status.set_xalign(0.0);
    status.style_context().add_class("status");

    let main_col = gtk::Box::new(gtk::Orientation::Vertical, 0);
    main_col.pack_start(&header, false, false, 0);
    main_col.pack_start(&page, true, true, 0);
    main_col.pack_start(&status, false, false, 0);

    // Window-level overlay: the drag layer can float over the toolbar
    // and page (tear-off preview later), not just inside the strip.
    let overlay = gtk::Overlay::new();
    overlay.add(&main_col);
    window.add(&overlay);

    // --- tabs, mirroring tabs.rs build_tab_ui ------------------------
    let mut roots = Vec::new();
    let mut wrappers = Vec::new();
    let mut paint_offsets = Vec::new();
    let mut close_btns = Vec::new();
    for id in 0..N_TABS {
        let root = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        root.style_context().add_class("tab");
        if id == 0 {
            root.style_context().add_class("active");
        }
        root.set_size_request(TAB_W, -1);
        let main_btn = gtk::Button::new();
        main_btn.style_context().add_class("tab-main");
        main_btn.set_can_focus(false);
        main_btn.set_hexpand(true);
        let title = gtk::Label::new(Some(&format!("Tab {id} — example.com/{id}")));
        title.set_xalign(0.0);
        title.set_hexpand(true);
        title.set_ellipsize(gtk::pango::EllipsizeMode::End);
        main_btn.add(&title);
        let close_btn = gtk::Button::with_label("×");
        close_btn.style_context().add_class("tab-close");
        close_btn.set_can_focus(false);
        close_btn.set_valign(gtk::Align::Center);
        root.pack_start(&main_btn, true, true, 0);
        root.pack_end(&close_btn, false, false, 0);
        // Wrapper owns the slot in tab_box; tab_root can leave for the
        // overlay while the wrapper remains as placeholder. The draw
        // handler is the FLIP transform: translate + propagate.
        let wrapper = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        wrapper.pack_start(&root, true, true, 0);
        let offset = Rc::new(Cell::new(0i32));
        {
            let offset = offset.clone();
            let root = root.clone();
            wrapper.connect_draw(move |w, cr| {
                let off = offset.get();
                if off == 0 {
                    return glib::Propagation::Proceed; // default draw
                }
                let _ = cr.save();
                cr.reset_clip();
                cr.translate(off as f64, 0.0);
                w.propagate_draw(&root, cr);
                let _ = cr.restore();
                glib::Propagation::Stop
            });
        }
        tab_box.pack_start(&wrapper, false, false, 0);
        roots.push(root);
        wrappers.push(wrapper);
        paint_offsets.push(offset);
        close_btns.push(close_btn);
    }

    let layer = Rc::new(LayerState::default());
    let app: Shared = Rc::new(RefCell::new(App {
        layer: layer.clone(),
        overlay: overlay.clone(),
        tab_box: tab_box.clone(),
        scrolled: scrolled.clone(),
        status,
        order: (0..N_TABS).collect(),
        roots,
        wrappers,
        paint_offsets,
        close_btns,
        active: 0,
        pressed: None,
        drag: None,
        flip: None,
        tick_running: false,
        counters: Counters::default(),
        selftest_done: None,
    }));

    // Instrumentation: how often does layout actually run?
    {
        let layer = layer.clone();
        tab_box.connect_size_allocate(move |_, _| {
            layer.tab_box_allocations.set(layer.tab_box_allocations.get() + 1);
        });
    }
    {
        let layer = layer.clone();
        overlay.connect_size_allocate(move |_, _| {
            layer.overlay_allocations.set(layer.overlay_allocations.get() + 1);
        });
    }

    // Drag-layer placement. This signal is the GTK3 substitute for a
    // transform: returning a rect allocates the overlay child there.
    // It is called during overlay size-allocate, so moving the tab =
    // queue_resize on the overlay (relayout of overlay children only;
    // the main child keeps its allocation). Counted above.
    {
        let layer = layer.clone();
        overlay.connect_get_child_position(move |_, child| {
            layer.child_position_calls.set(layer.child_position_calls.get() + 1);
            let (ptr, x, y, w, h) = layer.rect.get()?;
            if child.as_ptr() as usize != ptr {
                return None;
            }
            Some(gdk::Rectangle::new(x, y, w, h))
        });
    }

    // One capture-phase gesture on the overlay ancestor. Capture runs
    // before the tab buttons see the press; claiming the sequence
    // steals it from the button, denying lets click/close proceed.
    let gesture = gtk::GestureDrag::new(&overlay);
    gesture.set_propagation_phase(gtk::PropagationPhase::Capture);
    gesture.set_button(1);
    {
        let a = app.clone();
        gesture.connect_drag_begin(move |g, x, y| {
            if press_begin(&a, x, y) {
                g.set_state(gtk::EventSequenceState::Claimed);
            } else {
                g.set_state(gtk::EventSequenceState::Denied);
            }
        });
    }
    {
        let a = app.clone();
        gesture.connect_drag_update(move |_, dx, dy| press_update(&a, dx, dy));
    }
    {
        let a = app.clone();
        gesture.connect_drag_end(move |_, dx, dy| press_end(&a, dx, dy));
    }
    // Keep the gesture alive for the window's lifetime.
    std::mem::forget(gesture);

    {
        let a = app.clone();
        window.connect_key_press_event(move |_, ev| {
            if ev.keyval() == gdk::keys::constants::Escape && cancel_drag(&a) {
                glib::Propagation::Stop
            } else {
                glib::Propagation::Proceed
            }
        });
    }
    for (id, btn) in app.borrow().close_btns.iter().enumerate() {
        let a = app.clone();
        btn.connect_clicked(move |_| {
            a.borrow()
                .status
                .set_text(&format!("close clicked: tab {id} (gesture denied, button kept it)"));
        });
    }

    window.show_all();

    if selftest {
        run_selftest(app.clone());
    }
    gtk::main();
    if selftest {
        std::process::exit(if app.borrow().selftest_done == Some(true) { 0 } else { 1 });
    }
}

/// Widget rect in overlay coordinates, or None before allocation.
fn rect_in_overlay(app: &App, w: &gtk::Widget) -> Option<(f64, f64, f64, f64)> {
    let alloc = w.allocation();
    if alloc.width() <= 1 || alloc.height() <= 1 {
        return None;
    }
    let (x, y) = w.translate_coordinates(&app.overlay, 0, 0)?;
    Some((x as f64, y as f64, alloc.width() as f64, alloc.height() as f64))
}

/// Press landed (overlay coords). Returns true if the gesture should
/// claim the sequence (press is on a tab body, not its close button).
fn press_begin(a: &Shared, x: f64, y: f64) -> bool {
    let mut app = a.borrow_mut();
    if app.drag.is_some() {
        return false;
    }
    for &id in &app.order.clone() {
        let root = app.roots[id].clone().upcast::<gtk::Widget>();
        let Some((rx, ry, rw, rh)) = rect_in_overlay(&app, &root) else {
            continue;
        };
        if x < rx || x >= rx + rw || y < ry || y >= ry + rh {
            continue;
        }
        // Close button keeps its click: deny, button handles it.
        let close = app.close_btns[id].clone().upcast::<gtk::Widget>();
        if let Some((cx, cy, cw, ch)) = rect_in_overlay(&app, &close) {
            if x >= cx && x < cx + cw && y >= cy && y < cy + ch {
                return false;
            }
        }
        app.pressed = Some((id, x, y));
        return true;
    }
    false
}

fn press_update(a: &Shared, dx: f64, dy: f64) {
    let mut app = a.borrow_mut();
    app.counters.motion_updates += 1;
    let Some((id, sx, sy)) = app.pressed else {
        return;
    };
    if app.drag.is_none() {
        if dx.abs() < DRAG_THRESHOLD_PX && dy.abs() < DRAG_THRESHOLD_PX {
            return; // still a click candidate
        }
        start_drag(&mut app, id, sx, sy);
    }
    if let Some(drag) = &mut app.drag {
        // Coalesce: only the latest sample is stored; the tick applies
        // it once per frame. Motion events can outnumber frames.
        drag.pointer = (sx + dx, sy + dy);
    }
    ensure_tick(a, &mut app);
}

fn press_end(a: &Shared, dx: f64, dy: f64) {
    let mut app = a.borrow_mut();
    let Some((id, sx, sy)) = app.pressed.take() else {
        return;
    };
    if app.drag.is_none() {
        // Plain click: select (Chrome selects on press; prototype
        // keeps release-select to prove click survives the gesture).
        app.active = id;
        for (i, root) in app.roots.iter().enumerate() {
            let ctx = root.style_context();
            if i == id {
                ctx.add_class("active");
            } else {
                ctx.remove_class("active");
            }
        }
        app.status.set_text(&format!("selected tab {id} (click, no drag)"));
        return;
    }
    if let Some(drag) = &mut app.drag {
        drag.pointer = (sx + dx, sy + dy);
    }
    begin_settle(&mut app, true);
    ensure_tick(a, &mut app);
}

fn cancel_drag(a: &Shared) -> bool {
    let mut app = a.borrow_mut();
    if app.drag.is_none() {
        return false;
    }
    app.pressed = None;
    begin_settle(&mut app, false);
    ensure_tick(a, &mut app);
    true
}

/// Threshold crossed: freeze geometry, swap tab_root for a placeholder
/// in tab_box, reparent tab_root into the overlay drag layer.
fn start_drag(app: &mut App, id: usize, sx: f64, sy: f64) {
    let root = app.roots[id].clone();
    let (rx, ry, rw, rh) = rect_in_overlay(app, root.upcast_ref()).unwrap_or((sx, sy, TAB_W as f64, 36.0));
    let origin = app.order.iter().position(|&t| t == id).unwrap_or(0);

    // Frozen centres of remaining tabs in strip-content space.
    // Content x = overlay x - viewport x + hadjustment.
    let (vx, vw) = rect_in_overlay(app, app.scrolled.upcast_ref())
        .map(|(x, _, w, _)| (x, w))
        .unwrap_or((0.0, 800.0));
    let hadj = app.scrolled.hadjustment().value();
    let remaining_centres: Vec<f64> = app
        .order
        .iter()
        .filter(|&&t| t != id)
        .map(|&t| {
            let (tx, _, tw, _) =
                rect_in_overlay(app, app.roots[t].upcast_ref()).unwrap_or((0.0, 0.0, TAB_W as f64, 0.0));
            tx - vx + hadj + tw / 2.0
        })
        .collect();

    // The wrapper stays in tab_box as the placeholder slot.
    let wrapper = app.wrappers[id].clone();
    wrapper.remove(&root);
    wrapper.style_context().add_class("drag-placeholder");
    wrapper.set_size_request(rw as i32, rh as i32);

    // The real widget floats in the overlay, above everything.
    root.style_context().add_class("dragging");
    // Publish the rect before add_overlay: it emits get-child-position
    // synchronously and the handler reads only LayerState.
    app.layer.rect.set(Some((
        root.as_ptr() as usize,
        rx as i32,
        ry as i32,
        rw as i32,
        rh as i32,
    )));
    app.overlay.add_overlay(&root);
    app.overlay.set_overlay_pass_through(&root, true);
    root.show();

    app.drag = Some(Drag {
        id,
        pointer: (sx, sy),
        grab_offset: (sx - rx, sy - ry),
        strip_y: ry,
        viewport: (vx, vw),
        remaining_centres,
        insertion: origin,
        origin_insertion: origin,
        rect: (rx as i32, ry as i32, rw as i32, rh as i32),
        settle: None,
    });
}

/// Release/Esc: animate the floating tab into the placeholder slot
/// (commit) or back to its origin slot (cancel), then reparent.
fn begin_settle(app: &mut App, commit: bool) {
    let Some(drag) = &app.drag else { return };
    if drag.settle.is_some() {
        return;
    }
    let target_insertion = if commit { drag.insertion } else { drag.origin_insertion };
    let from_x = drag.rect.0 as f64;
    // Placeholder x in overlay coords (it sits at the target slot;
    // for cancel we first move it home without FLIP — siblings snap
    // back, acceptable for Esc; production would FLIP them too).
    let drag_id = app.drag.as_ref().map(|d| d.id).unwrap_or(0);
    if !commit {
        let wrapper = app.wrappers[drag_id].clone();
        app.tab_box.reorder_child(&wrapper, target_insertion as i32);
        clear_flip(app);
    }
    let wrapper = app.wrappers[drag_id].clone();
    let target_x = rect_in_overlay(app, wrapper.upcast_ref())
        .map(|(x, _, _, _)| x)
        .unwrap_or(from_x);
    let now = now_ms();
    if let Some(drag) = &mut app.drag {
        drag.settle = Some((Anim::new(from_x, target_x, now, SETTLE_MS), commit));
    }
}

/// Drop finished: tab_root back into its wrapper at the
/// insertion index, model order updated (== TabManager::move_tab).
fn finish_drag(app: &mut App, commit: bool) {
    let Some(drag) = app.drag.take() else { return };
    let id = drag.id;
    let insertion = if commit { drag.insertion } else { drag.origin_insertion };
    clear_flip(app);
    let root = app.roots[id].clone();
    app.layer.rect.set(None);
    app.overlay.remove(&root);
    root.style_context().remove_class("dragging");
    let wrapper = app.wrappers[id].clone();
    wrapper.style_context().remove_class("drag-placeholder");
    wrapper.set_size_request(-1, -1);
    wrapper.pack_start(&root, true, true, 0);
    app.tab_box.reorder_child(&wrapper, insertion as i32);
    root.show_all();

    app.order.retain(|&t| t != id);
    app.order.insert(insertion.min(app.order.len()), id);
    let order: Vec<String> = app.order.iter().map(|i| i.to_string()).collect();
    app.status.set_text(&format!(
        "{} tab {id} -> index {insertion}; order: {}",
        if commit { "dropped" } else { "cancelled" },
        order.join(" ")
    ));
}

fn clear_flip(app: &mut App) {
    if let Some((items, _)) = app.flip.take() {
        for (id, _) in items {
            app.paint_offsets[id].set(0);
        }
        app.tab_box.queue_draw();
    }
}

/// Placeholder (dragged tab's wrapper) moved old -> new: slide the
/// siblings between the slots with paint-offset FLIP. Visual x of
/// each wrapper (allocation + current paint offset) is captured
/// before the reorder, so a FLIP already in flight retargets from
/// where tabs actually appear, not from rest. Layout runs once for
/// the reorder; the slide itself is draw-only.
fn move_placeholder(app: &mut App, new_insertion: usize) {
    let Some(drag) = &app.drag else { return };
    if drag.insertion == new_insertion {
        return;
    }
    let drag_id = drag.id;
    // Wrapper ptr -> tab id, and visual x before the move.
    let id_of: std::collections::HashMap<usize, usize> = app
        .wrappers
        .iter()
        .enumerate()
        .map(|(id, w)| (w.as_ptr() as usize, id))
        .collect();
    let visual: std::collections::HashMap<usize, i32> = app
        .tab_box
        .children()
        .iter()
        .map(|c| {
            let id = id_of[&(c.as_ptr() as usize)];
            (id, c.allocation().x() + app.paint_offsets[id].get())
        })
        .collect();

    let wrapper = app.wrappers[drag_id].clone();
    app.tab_box.reorder_child(&wrapper, new_insertion as i32);
    app.counters.placeholder_moves += 1;
    if let Some(drag) = &mut app.drag {
        drag.insertion = new_insertion;
    }

    // Natural x after the move from frozen widths (all TAB_W; the
    // placeholder wrapper keeps the dragged tab's size request).
    let new_children = app.tab_box.children();
    let widths: Vec<i32> = new_children.iter().map(|c| c.allocation().width()).collect();
    let naturals = natural_xs(&widths, SPACING);
    let mut items: Vec<(usize, i32)> = Vec::new();
    for (c, &nat) in new_children.iter().zip(&naturals) {
        let id = id_of[&(c.as_ptr() as usize)];
        if id == drag_id {
            continue; // gap sits at the target slot immediately
        }
        let offset = flip_offset(visual[&id], nat);
        app.paint_offsets[id].set(offset);
        if offset != 0 {
            items.push((id, offset));
        }
    }
    app.tab_box.queue_draw();
    app.flip = Some((items, Anim::new(1.0, 0.0, now_ms(), FLIP_MS)));
}

fn now_ms() -> f64 {
    // Monotonic ms; frame-clock time would be better in production
    // (animate_widget already uses clock.frame_time()).
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64() * 1000.0)
        .unwrap_or(0.0)
}

fn ensure_tick(a: &Shared, app: &mut App) {
    if app.tick_running {
        return;
    }
    app.tick_running = true;
    let a = a.clone();
    let overlay = app.overlay.clone();
    overlay.add_tick_callback(move |_, _clock| {
        let mut app = a.borrow_mut();
        app.counters.tick_frames += 1;
        if tick_step(&mut app, now_ms()) {
            glib::ControlFlow::Continue
        } else {
            app.tick_running = false;
            glib::ControlFlow::Break
        }
    });
}

/// One frame of drag work. Returns true while more frames are needed.
/// Everything position-like happens here, once per frame: dragged-tab
/// rect (queue_resize -> get-child-position), auto-scroll, insertion
/// index, sibling FLIP paint offsets.
fn tick_step(app: &mut App, now: f64) -> bool {
    // Sibling FLIP progress.
    let mut flip_active = false;
    if let Some((items, anim)) = &app.flip {
        let k = anim.value(now);
        for (id, full) in items {
            app.paint_offsets[*id].set((*full as f64 * k).round() as i32);
        }
        app.tab_box.queue_draw();
        flip_active = !anim.done(now);
        if !flip_active {
            clear_flip(app);
        }
    }

    if app.drag.is_none() {
        return flip_active;
    }
    // Refresh viewport geometry (window may have resized mid-drag).
    if let Some((vx, _, vw, _)) = rect_in_overlay(app, app.scrolled.upcast_ref()) {
        if let Some(drag) = &mut app.drag {
            drag.viewport = (vx, vw);
        }
    }
    let drag = app.drag.as_mut().expect("checked above");

    if let Some((anim, commit)) = drag.settle {
        let x = anim.value(now);
        drag.rect.0 = x.round() as i32;
        // Ease y home too.
        let t = 1.0 - (x - anim.to).abs() / (anim.from - anim.to).abs().max(1.0);
        drag.rect.1 = (drag.strip_y + (drag.rect.1 as f64 - drag.strip_y) * (1.0 - t.clamp(0.0, 1.0)))
            .round() as i32;
        let done = anim.done(now);
        let ptr = app.roots[drag.id].as_ptr() as usize;
        let (x, y, w, h) = drag.rect;
        app.layer.rect.set(Some((ptr, x, y, w, h)));
        app.overlay.queue_resize();
        if done {
            finish_drag(app, commit);
            return flip_active;
        }
        return true;
    }

    let (vx, vw) = drag.viewport;
    let (px, py) = drag.pointer;

    // Auto-scroll near viewport edges (per-frame step at ~75Hz;
    // production scales by frame dt from the frame clock).
    let vel = autoscroll_velocity(px - vx, vw);
    if vel != 0.0 {
        let adj = app.scrolled.hadjustment();
        let max = (adj.upper() - adj.page_size()).max(adj.lower());
        adj.set_value((adj.value() + vel / 75.0).clamp(adj.lower(), max));
    }
    let hadj = app.scrolled.hadjustment().value();

    // Dragged tab tracks pointer 1:1 in overlay space, clamped to the
    // viewport horizontally; slight y lift, never leaves the strip
    // row by much (tear-off is out of scope for this spike).
    let content_w = app.tab_box.allocation().width() as f64;
    let min_x = vx - hadj;
    let max_x = vx - hadj + (content_w - drag.rect.2 as f64).max(0.0);
    let new_x = clamp_drag_x(px, drag.grab_offset.0, min_x, max_x);
    let lift = ((py - (drag.strip_y + drag.grab_offset.1)) * 0.35).clamp(-2.0, 18.0);
    let new_rect = (
        new_x.round() as i32,
        (drag.strip_y + lift).round() as i32,
        drag.rect.2,
        drag.rect.3,
    );
    if new_rect != drag.rect {
        drag.rect = new_rect;
        let ptr = app.roots[drag.id].as_ptr() as usize;
        app.layer.rect.set(Some((ptr, new_rect.0, new_rect.1, new_rect.2, new_rect.3)));
        app.overlay.queue_resize();
    }

    // Insertion index from dragged centre in content space.
    let centre_content = new_x - vx + hadj + drag.rect.2 as f64 / 2.0;
    let idx = insertion_index(centre_content, &drag.remaining_centres, drag.insertion);
    if idx != drag.insertion {
        move_placeholder(app, idx);
    }
    true // keep ticking while dragging (auto-scroll needs frames)
}

/// Headless drive: press tab 1, drag it past tab 4, release; then a
/// click on tab 2; then drag tab 0 and Esc-cancel. Asserts order and
/// prints counters. Uses the same handlers as the gesture.
/// Pump the main loop for real time so frame-clock ticks and deferred
/// layout actually run (events_pending alone starves both under Xvfb,
/// which made the counters meaningless on the first selftest run).
fn pump(ms: u64) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(ms);
    while std::time::Instant::now() < deadline {
        while gtk::events_pending() {
            gtk::main_iteration_do(false);
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    while gtk::events_pending() {
        gtk::main_iteration_do(false);
    }
}

fn run_selftest(a: Shared) {
    glib::timeout_add_local(std::time::Duration::from_millis(300), move || {
        let centre = |app: &App, id: usize| {
            let (x, y, w, h) = rect_in_overlay(app, app.roots[id].upcast_ref())
                .expect("tab allocated in selftest");
            (x + w / 2.0, y + h / 2.0)
        };
        // 1) Drag tab 1 rightwards in steps to tab 4's centre.
        let (sx, sy) = centre(&a.borrow(), 1);
        let (tx, _) = centre(&a.borrow(), 4);
        assert!(press_begin(&a, sx, sy), "press on tab 1 claimed");
        for i in 1..=20 {
            let dx = (tx - sx) * i as f64 / 20.0;
            press_update(&a, dx, 0.0);
            pump(20); // let tick + layout run like real frames
        }
        press_end(&a, tx - sx, 0.0);
        // Drive settle to completion deterministically.
        for _ in 0..50 {
            pump(20);
            if a.borrow().drag.is_none() {
                break;
            }
        }
        assert!(a.borrow().drag.is_none(), "settle finished via tick");
        let order1 = a.borrow().order.clone();
        println!("selftest: after drag tab1->tab4 order = {order1:?}");
        assert_eq!(order1, vec![0, 2, 3, 4, 1, 5, 6, 7], "drag reorder");

        // 2) Plain click selects, order untouched.
        let (cx, cy) = centre(&a.borrow(), 2);
        assert!(press_begin(&a, cx, cy));
        press_update(&a, 2.0, 0.0); // below threshold
        press_end(&a, 2.0, 0.0);
        assert_eq!(a.borrow().active, 2, "click selects");
        assert_eq!(a.borrow().order, order1, "click does not reorder");

        // 3) Press on close button is denied (button keeps click).
        let (bx, by, bw, bh) = {
            let app = a.borrow();
            rect_in_overlay(&app, app.close_btns[3].upcast_ref()).unwrap()
        };
        assert!(!press_begin(&a, bx + bw / 2.0, by + bh / 2.0), "close denied");

        // 4) Drag then Esc: order restored.
        let (sx, sy) = centre(&a.borrow(), 0);
        assert!(press_begin(&a, sx, sy));
        press_update(&a, 300.0, 0.0);
        pump(60);
        assert!(cancel_drag(&a), "esc cancels active drag");
        for _ in 0..50 {
            pump(20);
            if a.borrow().drag.is_none() {
                break;
            }
        }
        assert!(a.borrow().drag.is_none(), "cancel settle finished via tick");
        assert_eq!(a.borrow().order, order1, "esc restores order");

        let app = a.borrow();
        let c = &app.counters;
        println!(
            "selftest counters: motion_updates={} tick_frames={} tab_box_allocations={} \
             overlay_allocations={} child_position_calls={} placeholder_moves={}",
            c.motion_updates,
            c.tick_frames,
            app.layer.tab_box_allocations.get(),
            app.layer.overlay_allocations.get(),
            app.layer.child_position_calls.get(),
            c.placeholder_moves
        );
        println!("selftest: PASS");
        drop(app);
        a.borrow_mut().selftest_done = Some(true);
        gtk::main_quit();
        glib::ControlFlow::Break
    });
}
