//! Real vector chrome icons, drawn with Cairo paths — no image
//! assets and no SVG loader (the target machines have no rsvg
//! pixbuf loader, so Adwaita symbolic SVGs cannot be relied on).
//!
//! Three icon sets, chosen by [`IconTheme`] (persisted in settings,
//! `SHADOW_ICON_THEME` overrides per run):
//!
//! * **A · ChromeMaterial** — filled shapes in Chrome's `#e8eaed`.
//! * **B · Outline** (default, chủ đạo) — thin outline strokes
//!   (~1.5px at 18px), pure white `#ffffff`, minimal two-colour.
//! * **C · ShadowGlass** — white core strokes over a purple
//!   `#a855f7` → cyan `#22d3ee` gradient glow; solid shapes take
//!   the gradient fill.
//!
//! Every glyph is authored on a 24×24 grid and scaled to the
//! requested pixel size, so it stays recognisable at 16–18px.
//! Rendered pixbufs are cached per `(kind, theme, size)` on the
//! calling thread: toolbar rebuilds and theme flips then cost a
//! hash lookup, not a redraw.
//!
//! Coordinator wiring: declare `pub mod icons;` in `ui/mod.rs`,
//! then in `set_button_icon_tinted` try this module first —
//! `names.iter().find_map(|n| kind_for_symbolic_name(n))` →
//! `render_icon(kind, current_icon_theme, size)` — and only fall
//! back to the Adwaita theme / glyph label when it returns `None`
//! (unknown name). No `gtk::init` is needed to render: a Cairo
//! image surface and a `Pixbuf` are display-independent, which the
//! unit tests below rely on.

use std::cell::RefCell;
use std::collections::HashMap;
use std::f64::consts::{PI, TAU};

use cairo::{Context, FillRule, Format, ImageSurface, LineCap, LineJoin, LinearGradient, Operator};
use gtk::gdk_pixbuf::{Colorspace, Pixbuf};
use shadow_core::settings::IconTheme;

/// One chrome glyph. The set covers every button the shell draws;
/// [`kind_for_symbolic_name`] maps the Adwaita names the call sites
/// already pass onto these.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IconKind {
    Back,
    Forward,
    Reload,
    Stop,
    Home,
    Star,
    StarFilled,
    Download,
    Profile,
    Menu,
    Settings,
    Plus,
    Close,
    Layers,
    Sidebar,
    Split,
    Search,
    History,
    Bookmark,
    Password,
    ThemeSystem,
    ThemeLight,
    ThemeDark,
    Import,
    Check,
    /// Command palette (terminal-prompt glyph).
    Palette,
    Globe,
}

impl IconKind {
    pub const ALL: [IconKind; 27] = [
        IconKind::Back,
        IconKind::Forward,
        IconKind::Reload,
        IconKind::Stop,
        IconKind::Home,
        IconKind::Star,
        IconKind::StarFilled,
        IconKind::Download,
        IconKind::Profile,
        IconKind::Menu,
        IconKind::Settings,
        IconKind::Plus,
        IconKind::Close,
        IconKind::Layers,
        IconKind::Sidebar,
        IconKind::Split,
        IconKind::Search,
        IconKind::History,
        IconKind::Bookmark,
        IconKind::Password,
        IconKind::ThemeSystem,
        IconKind::ThemeLight,
        IconKind::ThemeDark,
        IconKind::Import,
        IconKind::Check,
        IconKind::Palette,
        IconKind::Globe,
    ];
}

/// Map an Adwaita/freedesktop symbolic icon name (with or without
/// the `-symbolic` suffix) to a glyph this module can draw.
/// Unknown names return `None` so the caller keeps its existing
/// theme/glyph fallback instead of painting the wrong icon.
pub fn kind_for_symbolic_name(name: &str) -> Option<IconKind> {
    // Call sites pass lowercase literals and this runs per omnibox
    // row / button render, so the common path must not allocate:
    // borrow when already lowercase, allocate once otherwise.
    let trimmed = name.trim();
    let lowered;
    let base = if trimmed.bytes().any(|b| b.is_ascii_uppercase()) {
        lowered = trimmed.to_ascii_lowercase();
        lowered.strip_suffix("-symbolic").unwrap_or(&lowered)
    } else {
        trimmed.strip_suffix("-symbolic").unwrap_or(trimmed)
    };
    Some(match base {
        "go-previous" => IconKind::Back,
        "go-next" => IconKind::Forward,
        "view-refresh" => IconKind::Reload,
        "process-stop" => IconKind::Stop,
        "window-close" | "edit-clear" => IconKind::Close,
        "go-home" => IconKind::Home,
        "non-starred" => IconKind::Star,
        "starred" => IconKind::StarFilled,
        "folder-download" | "emblem-downloads" => IconKind::Download,
        "avatar-default" | "user-info" => IconKind::Profile,
        "view-more" => IconKind::Menu,
        "preferences-system" => IconKind::Settings,
        "list-add" | "tab-new" => IconKind::Plus,
        "sidebar-show" | "view-sidebar" => IconKind::Sidebar,
        "view-dual" | "view-grid" => IconKind::Split,
        "system-search" | "edit-find" => IconKind::Search,
        "document-open-recent" => IconKind::History,
        "dialog-password" | "channel-secure" | "channel-insecure" => IconKind::Password,
        "display-brightness" => IconKind::ThemeSystem,
        "weather-clear" => IconKind::ThemeLight,
        "weather-clear-night" => IconKind::ThemeDark,
        "document-open" => IconKind::Import,
        "object-select" => IconKind::Check,
        "emblem-web" | "web-browser" => IconKind::Globe,
        // Bookmark ribbon / layers / palette have no Adwaita name in
        // use yet; accept the obvious ones so call sites can adopt
        // them without another mapping round.
        "bookmark-new" | "user-bookmarks" => IconKind::Bookmark,
        "view-paged" | "window-new" => IconKind::Layers,
        "utilities-terminal" | "system-run" => IconKind::Palette,
        _ => return None,
    })
}

thread_local! {
    /// `(kind, theme discriminant, size, tint)` → pixbuf. `IconTheme`
    /// has no `Hash` derive in shadow-core, hence the `u8`; `tint`
    /// is `None` for the set's own colours (A grey / B white /
    /// C gradient) and `Some(rgb)` for a flat recolour (gold star,
    /// omnibox blue-grey). Thread-local because `Pixbuf` is not
    /// `Send`; the UI thread is the only renderer in practice.
    /// Cached pixbufs are shared handles: callers must never mutate
    /// one in place (that would corrupt every other user of the
    /// entry) — [`render_icon_tinted`] copies before recolouring.
    static CACHE: RefCell<HashMap<(IconKind, u8, i32, Option<(u8, u8, u8)>), Pixbuf>> =
        RefCell::new(HashMap::new());
}

fn theme_key(theme: IconTheme) -> u8 {
    match theme {
        IconTheme::ChromeMaterial => 0,
        IconTheme::Outline => 1,
        IconTheme::ShadowGlass => 2,
    }
}

/// Render `kind` in `theme` at `size`×`size` px (16–18 in the
/// toolbar; anything in `1..=256` works). Cached: repeat calls
/// with the same arguments return the same pixbuf. `None` only
/// for a non-positive size or a Cairo allocation failure — the
/// caller then keeps its glyph fallback.
pub fn render_icon(kind: IconKind, theme: IconTheme, size: i32) -> Option<Pixbuf> {
    render_cached(kind, theme, size, None)
}

/// [`render_icon`] recoloured flat to `tint` (alpha preserved),
/// cached per `(kind, theme, size, tint)`. The base pixbuf is
/// copied before recolouring: mutating the cached handle in place
/// (the old `tint_pixbuf` path) silently recoloured the shared
/// cache entry for every later caller — e.g. starring a page turned
/// the cached B-outline star gold for the unstarred state too.
pub fn render_icon_tinted(
    kind: IconKind,
    theme: IconTheme,
    size: i32,
    tint: (u8, u8, u8),
) -> Option<Pixbuf> {
    render_cached(kind, theme, size, Some(tint))
}

fn render_cached(
    kind: IconKind,
    theme: IconTheme,
    size: i32,
    tint: Option<(u8, u8, u8)>,
) -> Option<Pixbuf> {
    if size <= 0 {
        return None;
    }
    let size = size.min(256);
    let key = (kind, theme_key(theme), size, tint);
    if let Some(hit) = CACHE.with(|c| c.borrow().get(&key).cloned()) {
        return Some(hit);
    }
    let pixbuf = match tint {
        None => draw_icon(kind, theme, size)?,
        Some(tint) => {
            let base = render_icon(kind, theme, size)?;
            let copy = base.copy()?;
            recolour(&copy, tint);
            copy
        }
    };
    CACHE.with(|c| {
        let mut cache = c.borrow_mut();
        // 27 kinds × 3 themes × a handful of sizes/tints is tiny;
        // the cap only guards against a caller sweeping arbitrary
        // sizes.
        if cache.len() >= 512 {
            cache.clear();
        }
        cache.insert(key, pixbuf.clone());
    });
    Some(pixbuf)
}

/// Flat-recolour every non-transparent pixel of an owned pixbuf.
fn recolour(pixbuf: &Pixbuf, tint: (u8, u8, u8)) {
    if !pixbuf.has_alpha() || pixbuf.n_channels() != 4 {
        return;
    }
    let rowstride = pixbuf.rowstride() as usize;
    let width = pixbuf.width() as usize;
    // SAFETY: caller passes a fresh `copy()` nobody else shares;
    // the slice is bounded by rowstride*height, writes stay in-row.
    let pixels = unsafe { pixbuf.pixels() };
    for row in pixels.chunks_exact_mut(rowstride) {
        for px in row[..width * 4].as_chunks_mut::<4>().0 {
            if px[3] > 0 {
                px[0] = tint.0;
                px[1] = tint.1;
                px[2] = tint.2;
            }
        }
    }
}

fn draw_icon(kind: IconKind, theme: IconTheme, size: i32) -> Option<Pixbuf> {
    let mut surface = ImageSurface::create(Format::ARgb32, size, size).ok()?;
    {
        let cr = Context::new(&surface).ok()?;
        let s = size as f64 / 24.0;
        cr.scale(s, s);
        cr.set_line_cap(LineCap::Round);
        cr.set_line_join(LineJoin::Round);
        draw_glyph(&cr, kind, theme);
    }
    surface.flush();
    let stride = surface.stride() as usize;
    let data = surface.data().ok()?;
    // Cairo ARGB32 is premultiplied, native-endian (BGRA on the
    // little-endian machines this ships on); Pixbuf wants straight
    // RGBA, so un-premultiply while swizzling.
    let mut rgba = vec![0u8; (size * size * 4) as usize];
    for y in 0..size as usize {
        for x in 0..size as usize {
            let src = y * stride + x * 4;
            let dst = (y * size as usize + x) * 4;
            let (b, g, r, a) = (data[src], data[src + 1], data[src + 2], data[src + 3]);
            if a == 0 || a == 255 {
                rgba[dst] = r;
                rgba[dst + 1] = g;
                rgba[dst + 2] = b;
            } else {
                let un = |c: u8| ((c as u32 * 255 + a as u32 / 2) / a as u32).min(255) as u8;
                rgba[dst] = un(r);
                rgba[dst + 1] = un(g);
                rgba[dst + 2] = un(b);
            }
            rgba[dst + 3] = a;
        }
    }
    drop(data);
    Some(Pixbuf::from_bytes(
        &gtk::glib::Bytes::from(&rgba[..]),
        Colorspace::Rgb,
        true,
        8,
        size,
        size,
        size * 4,
    ))
}

// ---------------------------------------------------------------------
// Paint helpers. Each takes a path-builder closure so the ShadowGlass
// glow pass can rebuild the same path wider underneath the core.
// Widths are in 24-grid units: outline 2.0 ≈ 1.5px at 18px.
// ---------------------------------------------------------------------

/// Purple `#a855f7` → cyan `#22d3ee` diagonal gradient (grid space).
fn glass_gradient(alpha: f64) -> LinearGradient {
    let grad = LinearGradient::new(3.0, 3.0, 21.0, 21.0);
    grad.add_color_stop_rgba(0.0, 0.659, 0.333, 0.969, alpha);
    grad.add_color_stop_rgba(1.0, 0.133, 0.827, 0.933, alpha);
    grad
}

/// Solid paint for set A (`#e8eaed`) / B (white); C gets the
/// gradient when `gradient_for_glass`, else white.
fn set_solid(cr: &Context, theme: IconTheme, gradient_for_glass: bool) {
    match theme {
        IconTheme::ChromeMaterial => cr.set_source_rgba(0.910, 0.918, 0.929, 1.0),
        IconTheme::Outline => cr.set_source_rgba(1.0, 1.0, 1.0, 1.0),
        IconTheme::ShadowGlass => {
            if gradient_for_glass {
                let _ = cr.set_source(&glass_gradient(1.0));
            } else {
                cr.set_source_rgba(1.0, 1.0, 1.0, 1.0);
            }
        }
    }
}

fn stroke_width(theme: IconTheme, filled_w: f64, outline_w: f64) -> f64 {
    match theme {
        IconTheme::ChromeMaterial => filled_w,
        IconTheme::Outline => outline_w,
        IconTheme::ShadowGlass => (filled_w + outline_w) / 2.0 + 0.2,
    }
}

/// Stroke a path: thick in A, thin in B, white core over a
/// gradient glow in C.
fn stroke(cr: &Context, theme: IconTheme, filled_w: f64, outline_w: f64, path: impl Fn(&Context)) {
    let w = stroke_width(theme, filled_w, outline_w);
    if theme == IconTheme::ShadowGlass {
        for (extra, alpha) in [(2.6, 0.30), (1.2, 0.45)] {
            cr.new_path();
            path(cr);
            let _ = cr.set_source(&glass_gradient(alpha));
            cr.set_line_width(w + extra);
            let _ = cr.stroke();
        }
    }
    cr.new_path();
    path(cr);
    set_solid(cr, theme, false);
    cr.set_line_width(w);
    let _ = cr.stroke();
}

/// Fill in A, outline-stroke in B/C — the workhorse for shapes
/// whose silhouette reads either way (home, star, bookmark…).
fn fill_or_stroke(cr: &Context, theme: IconTheme, path: impl Fn(&Context)) {
    fill_or_stroke_rule(cr, theme, FillRule::Winding, path);
}

fn fill_or_stroke_rule(cr: &Context, theme: IconTheme, rule: FillRule, path: impl Fn(&Context)) {
    match theme {
        IconTheme::ChromeMaterial => {
            cr.new_path();
            path(cr);
            set_solid(cr, theme, false);
            cr.set_fill_rule(rule);
            let _ = cr.fill();
            cr.set_fill_rule(FillRule::Winding);
        }
        _ => stroke(cr, theme, 2.6, 2.0, path),
    }
}

/// Fill in every set (menu dots, filled star, half-disc): A grey,
/// B white, C gradient over a soft glow outline.
fn fill_always(cr: &Context, theme: IconTheme, path: impl Fn(&Context)) {
    if theme == IconTheme::ShadowGlass {
        cr.new_path();
        path(cr);
        let _ = cr.set_source(&glass_gradient(0.35));
        cr.set_line_width(3.4);
        let _ = cr.stroke();
    }
    cr.new_path();
    path(cr);
    set_solid(cr, theme, true);
    let _ = cr.fill();
}

/// Fill only where the set is solid (A fully, C as a translucent
/// gradient wash, B not at all) — sidebar/split pane shading.
fn fill_pane(cr: &Context, theme: IconTheme, path: impl Fn(&Context)) {
    match theme {
        IconTheme::ChromeMaterial => {
            cr.new_path();
            path(cr);
            set_solid(cr, theme, false);
            let _ = cr.fill();
        }
        IconTheme::ShadowGlass => {
            cr.new_path();
            path(cr);
            let _ = cr.set_source(&glass_gradient(0.45));
            let _ = cr.fill();
        }
        IconTheme::Outline => {}
    }
}

/// Erase a detail out of a filled shape (lock keyhole, page fold)
/// so the button background shows through.
fn erase(cr: &Context, path: impl Fn(&Context), stroke_w: Option<f64>) {
    cr.new_path();
    path(cr);
    cr.set_operator(Operator::Clear);
    match stroke_w {
        Some(w) => {
            cr.set_line_width(w);
            let _ = cr.stroke();
        }
        None => {
            let _ = cr.fill();
        }
    }
    cr.set_operator(Operator::Over);
}

// ---------------------------------------------------------------------
// Path building blocks (24×24 grid).
// ---------------------------------------------------------------------

fn polyline(cr: &Context, pts: &[(f64, f64)]) {
    for (i, &(x, y)) in pts.iter().enumerate() {
        if i == 0 {
            cr.move_to(x, y);
        } else {
            cr.line_to(x, y);
        }
    }
}

fn polygon(cr: &Context, pts: &[(f64, f64)]) {
    polyline(cr, pts);
    cr.close_path();
}

fn circle(cr: &Context, cx: f64, cy: f64, r: f64) {
    cr.new_sub_path();
    cr.arc(cx, cy, r, 0.0, TAU);
    cr.close_path();
}

fn rounded_rect(cr: &Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    cr.new_sub_path();
    cr.arc(x + w - r, y + r, r, -PI / 2.0, 0.0);
    cr.arc(x + w - r, y + h - r, r, 0.0, PI / 2.0);
    cr.arc(x + r, y + h - r, r, PI / 2.0, PI);
    cr.arc(x + r, y + r, r, PI, 3.0 * PI / 2.0);
    cr.close_path();
}

fn star_points(cx: f64, cy: f64, outer: f64, inner: f64) -> Vec<(f64, f64)> {
    (0..10)
        .map(|i| {
            let r = if i % 2 == 0 { outer } else { inner };
            let a = -PI / 2.0 + i as f64 * PI / 5.0;
            (cx + r * a.cos(), cy + r * a.sin())
        })
        .collect()
}

/// Gear outline: 8 teeth alternating outer/inner radius, plus the
/// centre hole as a second sub-path (even-odd fill in set A).
fn gear_path(cr: &Context) {
    let (cx, cy, outer, inner) = (12.0, 12.0, 8.9, 6.8);
    let step = TAU / 8.0;
    for i in 0..8 {
        let a = i as f64 * step - PI / 2.0;
        let pts = [
            (a, inner),
            (a + step * 0.14, outer),
            (a + step * 0.42, outer),
            (a + step * 0.56, inner),
        ];
        for (j, &(ang, r)) in pts.iter().enumerate() {
            let (x, y) = (cx + r * ang.cos(), cy + r * ang.sin());
            if i == 0 && j == 0 {
                cr.move_to(x, y);
            } else {
                cr.line_to(x, y);
            }
        }
    }
    cr.close_path();
    circle(cr, cx, cy, 3.1);
}

// ---------------------------------------------------------------------
// The glyphs.
// ---------------------------------------------------------------------

fn draw_glyph(cr: &Context, kind: IconKind, theme: IconTheme) {
    match kind {
        IconKind::Back => {
            stroke(cr, theme, 3.4, 2.1, |c| {
                polyline(c, &[(15.5, 4.5), (8.0, 12.0), (15.5, 19.5)])
            });
        }
        IconKind::Forward => {
            stroke(cr, theme, 3.4, 2.1, |c| {
                polyline(c, &[(8.5, 4.5), (16.0, 12.0), (8.5, 19.5)])
            });
        }
        IconKind::Reload => {
            // Arc open on the right, filled arrowhead at its top
            // end pointing right (Material refresh silhouette).
            stroke(cr, theme, 3.0, 2.0, |c| {
                c.new_sub_path();
                c.arc_negative(12.0, 12.5, 7.3, -0.9, -0.9 - (TAU - 1.3));
            });
            fill_always(cr, theme, |c| {
                polygon(c, &[(14.7, 2.6), (21.2, 6.3), (15.0, 9.6)])
            });
        }
        IconKind::Stop => {
            stroke(cr, theme, 3.4, 2.1, |c| {
                polyline(c, &[(6.5, 6.5), (17.5, 17.5)]);
                polyline(c, &[(17.5, 6.5), (6.5, 17.5)]);
            });
        }
        IconKind::Home => {
            // Roof + walls + door notch in one silhouette.
            fill_or_stroke(cr, theme, |c| {
                polygon(
                    c,
                    &[
                        (12.0, 3.8),
                        (20.5, 11.0),
                        (18.6, 11.0),
                        (18.6, 20.2),
                        (14.6, 20.2),
                        (14.6, 15.2),
                        (9.4, 15.2),
                        (9.4, 20.2),
                        (5.4, 20.2),
                        (5.4, 11.0),
                        (3.5, 11.0),
                    ],
                )
            });
        }
        IconKind::Star => {
            let pts = star_points(12.0, 12.3, 8.6, 3.6);
            fill_or_stroke(cr, theme, |c| polygon(c, &pts));
        }
        IconKind::StarFilled => {
            let pts = star_points(12.0, 12.3, 8.6, 3.6);
            fill_always(cr, theme, |c| polygon(c, &pts));
        }
        IconKind::Download => {
            stroke(cr, theme, 3.0, 2.0, |c| {
                polyline(c, &[(12.0, 3.8), (12.0, 14.0)]);
                polyline(c, &[(7.2, 10.0), (12.0, 14.8), (16.8, 10.0)]);
            });
            stroke(cr, theme, 3.0, 2.0, |c| {
                polyline(c, &[(4.5, 15.5), (4.5, 19.8), (19.5, 19.8), (19.5, 15.5)])
            });
        }
        IconKind::Profile => {
            fill_or_stroke(cr, theme, |c| circle(c, 12.0, 8.6, 3.9));
            fill_or_stroke(cr, theme, |c| {
                c.new_sub_path();
                c.arc(12.0, 21.5, 6.8, PI, TAU);
                c.close_path();
            });
        }
        IconKind::Menu => {
            for y in [5.5, 12.0, 18.5] {
                fill_always(cr, theme, |c| circle(c, 12.0, y, 1.9));
            }
        }
        IconKind::Settings => {
            fill_or_stroke_rule(cr, theme, FillRule::EvenOdd, gear_path);
        }
        IconKind::Plus => {
            stroke(cr, theme, 3.2, 2.1, |c| {
                polyline(c, &[(12.0, 5.0), (12.0, 19.0)]);
                polyline(c, &[(5.0, 12.0), (19.0, 12.0)]);
            });
        }
        IconKind::Close => {
            stroke(cr, theme, 3.0, 2.0, |c| {
                polyline(c, &[(7.0, 7.0), (17.0, 17.0)]);
                polyline(c, &[(17.0, 7.0), (7.0, 17.0)]);
            });
        }
        IconKind::Layers => {
            fill_or_stroke(cr, theme, |c| {
                polygon(c, &[(12.0, 3.8), (20.2, 8.4), (12.0, 13.0), (3.8, 8.4)])
            });
            stroke(cr, theme, 2.8, 2.0, |c| {
                polyline(c, &[(4.2, 13.6), (12.0, 18.0), (19.8, 13.6)]);
                polyline(c, &[(4.2, 17.2), (12.0, 21.4), (19.8, 17.2)]);
            });
        }
        IconKind::Sidebar => {
            fill_pane(cr, theme, |c| rounded_rect(c, 5.3, 6.3, 3.9, 11.4, 1.2));
            stroke(cr, theme, 2.8, 2.0, |c| {
                rounded_rect(c, 4.0, 5.0, 16.0, 14.0, 2.5);
                polyline(c, &[(9.5, 5.0), (9.5, 19.0)]);
            });
            if theme == IconTheme::ChromeMaterial {
                // Pane fill and frame share one colour in set A;
                // knock the divider out so the pane still reads.
                erase(cr, |c| polyline(c, &[(9.5, 6.2), (9.5, 17.8)]), Some(1.4));
            }
        }
        IconKind::Split => {
            fill_pane(cr, theme, |c| rounded_rect(c, 5.3, 6.3, 5.9, 11.4, 1.2));
            stroke(cr, theme, 2.8, 2.0, |c| {
                rounded_rect(c, 4.0, 5.0, 16.0, 14.0, 2.5);
                polyline(c, &[(12.0, 5.0), (12.0, 19.0)]);
            });
            if theme == IconTheme::ChromeMaterial {
                erase(cr, |c| polyline(c, &[(12.0, 6.2), (12.0, 17.8)]), Some(1.4));
            }
        }
        IconKind::Search => {
            stroke(cr, theme, 3.2, 2.0, |c| circle(c, 10.8, 10.8, 6.3));
            stroke(cr, theme, 3.4, 2.2, |c| {
                polyline(c, &[(15.5, 15.5), (20.2, 20.2)])
            });
        }
        IconKind::History => {
            stroke(cr, theme, 2.9, 2.0, |c| circle(c, 12.0, 12.0, 8.2));
            stroke(cr, theme, 2.9, 2.0, |c| {
                polyline(c, &[(12.0, 7.4), (12.0, 12.0), (15.9, 14.2)])
            });
        }
        IconKind::Bookmark => {
            fill_or_stroke(cr, theme, |c| {
                polygon(
                    c,
                    &[
                        (7.0, 3.8),
                        (17.0, 3.8),
                        (17.0, 20.4),
                        (12.0, 16.2),
                        (7.0, 20.4),
                    ],
                )
            });
        }
        IconKind::Password => {
            stroke(cr, theme, 2.9, 2.0, |c| {
                c.new_sub_path();
                c.arc(12.0, 10.6, 4.6, PI, TAU);
            });
            fill_or_stroke(cr, theme, |c| rounded_rect(c, 5.8, 10.4, 12.4, 9.8, 2.0));
            if theme == IconTheme::ChromeMaterial {
                erase(cr, |c| circle(c, 12.0, 15.3, 1.6), None);
            } else {
                fill_always(cr, theme, |c| circle(c, 12.0, 15.3, 1.6));
            }
        }
        IconKind::ThemeSystem => {
            stroke(cr, theme, 2.8, 2.0, |c| circle(c, 12.0, 12.0, 8.2));
            fill_always(cr, theme, |c| {
                c.new_sub_path();
                c.arc(12.0, 12.0, 8.2, PI / 2.0, 3.0 * PI / 2.0);
                c.close_path();
            });
        }
        IconKind::ThemeLight => {
            fill_or_stroke(cr, theme, |c| circle(c, 12.0, 12.0, 4.2));
            stroke(cr, theme, 2.9, 2.0, |c| {
                for i in 0..8 {
                    let a = i as f64 * PI / 4.0;
                    polyline(
                        c,
                        &[
                            (12.0 + 6.3 * a.cos(), 12.0 + 6.3 * a.sin()),
                            (12.0 + 8.7 * a.cos(), 12.0 + 8.7 * a.sin()),
                        ],
                    );
                }
            });
        }
        IconKind::ThemeDark => {
            // Crescent: outer arc through the west, inner arc back.
            fill_or_stroke(cr, theme, |c| {
                c.new_sub_path();
                c.arc_negative(11.0, 12.0, 8.6, -1.05, -1.05 - (TAU - 2.1));
                c.arc(16.8, 12.0, 7.91, 1.735, TAU - 1.735);
                c.close_path();
            });
        }
        IconKind::Import => {
            stroke(cr, theme, 2.8, 2.0, |c| {
                polygon(
                    c,
                    &[
                        (6.5, 3.8),
                        (14.5, 3.8),
                        (18.0, 7.3),
                        (18.0, 20.2),
                        (6.5, 20.2),
                    ],
                );
                polyline(c, &[(14.5, 3.8), (14.5, 7.3), (18.0, 7.3)]);
            });
            stroke(cr, theme, 2.8, 2.0, |c| {
                polyline(c, &[(12.2, 10.2), (12.2, 16.4)]);
                polyline(c, &[(9.4, 13.8), (12.2, 16.6), (15.0, 13.8)]);
            });
        }
        IconKind::Check => {
            stroke(cr, theme, 3.6, 2.2, |c| {
                polyline(c, &[(4.8, 12.8), (10.0, 18.0), (19.2, 6.2)])
            });
        }
        IconKind::Palette => {
            stroke(cr, theme, 2.8, 2.0, |c| {
                rounded_rect(c, 3.8, 5.0, 16.4, 14.0, 2.5)
            });
            stroke(cr, theme, 2.9, 2.0, |c| {
                polyline(c, &[(7.0, 9.3), (10.6, 12.0), (7.0, 14.7)]);
                polyline(c, &[(12.6, 15.4), (16.9, 15.4)]);
            });
        }
        IconKind::Globe => {
            stroke(cr, theme, 2.8, 2.0, |c| circle(c, 12.0, 12.0, 8.3));
            stroke(cr, theme, 2.4, 1.8, |c| {
                // Meridian ellipse via cubic Béziers (κ ≈ 0.5523).
                let (cx, cy, rx, ry) = (12.0, 12.0, 3.8, 8.3);
                let k = 0.5523;
                c.new_sub_path();
                c.move_to(cx, cy - ry);
                c.curve_to(cx + rx * k, cy - ry, cx + rx, cy - ry * k, cx + rx, cy);
                c.curve_to(cx + rx, cy + ry * k, cx + rx * k, cy + ry, cx, cy + ry);
                c.curve_to(cx - rx * k, cy + ry, cx - rx, cy + ry * k, cx - rx, cy);
                c.curve_to(cx - rx, cy - ry * k, cx - rx * k, cy - ry, cx, cy - ry);
                c.close_path();
                polyline(c, &[(3.7, 12.0), (20.3, 12.0)]);
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn symbolic_names_map_to_kinds() {
        let cases = [
            ("go-previous-symbolic", IconKind::Back),
            ("go-next-symbolic", IconKind::Forward),
            ("view-refresh-symbolic", IconKind::Reload),
            ("process-stop-symbolic", IconKind::Stop),
            ("window-close-symbolic", IconKind::Close),
            ("go-home-symbolic", IconKind::Home),
            ("non-starred-symbolic", IconKind::Star),
            ("starred-symbolic", IconKind::StarFilled),
            ("folder-download-symbolic", IconKind::Download),
            ("emblem-downloads-symbolic", IconKind::Download),
            ("avatar-default-symbolic", IconKind::Profile),
            ("user-info-symbolic", IconKind::Profile),
            ("view-more-symbolic", IconKind::Menu),
            ("preferences-system-symbolic", IconKind::Settings),
            ("list-add-symbolic", IconKind::Plus),
            ("sidebar-show-symbolic", IconKind::Sidebar),
            ("view-sidebar-symbolic", IconKind::Sidebar),
            ("view-dual-symbolic", IconKind::Split),
            ("view-grid-symbolic", IconKind::Split),
            ("system-search-symbolic", IconKind::Search),
            ("edit-find-symbolic", IconKind::Search),
            ("document-open-recent-symbolic", IconKind::History),
            ("dialog-password-symbolic", IconKind::Password),
            ("display-brightness-symbolic", IconKind::ThemeSystem),
            ("weather-clear-symbolic", IconKind::ThemeLight),
            ("weather-clear-night-symbolic", IconKind::ThemeDark),
            ("document-open-symbolic", IconKind::Import),
            ("object-select-symbolic", IconKind::Check),
            ("emblem-web-symbolic", IconKind::Globe),
            ("web-browser-symbolic", IconKind::Globe),
            // Bare names (no suffix) resolve too.
            ("go-previous", IconKind::Back),
            ("starred", IconKind::StarFilled),
        ];
        for (name, kind) in cases {
            assert_eq!(kind_for_symbolic_name(name), Some(kind), "{name}");
        }
        assert_eq!(kind_for_symbolic_name("dialog-warning-symbolic"), None);
        assert_eq!(kind_for_symbolic_name(""), None);
        assert_eq!(kind_for_symbolic_name("not-an-icon"), None);
    }

    fn has_opaque_pixel(pixbuf: &Pixbuf) -> bool {
        pixbuf
            .read_pixel_bytes()
            .iter()
            .skip(3)
            .step_by(4)
            .any(|&a| a > 0)
    }

    /// Cairo surface + Pixbuf need no GTK display / `gtk::init`,
    /// so this runs headless in CI.
    #[test]
    fn renders_every_kind_in_every_theme() {
        for theme in IconTheme::ALL {
            for kind in IconKind::ALL {
                let pixbuf =
                    render_icon(kind, theme, 18).unwrap_or_else(|| panic!("{kind:?} in {theme:?}"));
                assert_eq!((pixbuf.width(), pixbuf.height()), (18, 18), "{kind:?}");
                assert!(pixbuf.has_alpha(), "{kind:?}");
                assert!(has_opaque_pixel(&pixbuf), "{kind:?} in {theme:?} is blank");
            }
        }
    }

    #[test]
    fn renders_at_toolbar_and_retina_sizes() {
        for size in [16, 18, 24, 36] {
            let pixbuf = render_icon(IconKind::Settings, IconTheme::Outline, size).unwrap();
            assert_eq!((pixbuf.width(), pixbuf.height()), (size, size));
            assert!(has_opaque_pixel(&pixbuf));
        }
        assert!(render_icon(IconKind::Back, IconTheme::Outline, 0).is_none());
        assert!(render_icon(IconKind::Back, IconTheme::Outline, -4).is_none());
    }

    #[test]
    fn themes_actually_differ_and_cache_is_stable() {
        let a = render_icon(IconKind::Star, IconTheme::ChromeMaterial, 18).unwrap();
        let b = render_icon(IconKind::Star, IconTheme::Outline, 18).unwrap();
        let c = render_icon(IconKind::Star, IconTheme::ShadowGlass, 18).unwrap();
        assert_ne!(a.read_pixel_bytes(), b.read_pixel_bytes());
        assert_ne!(b.read_pixel_bytes(), c.read_pixel_bytes());
        // Second call hits the cache and returns identical pixels.
        let b2 = render_icon(IconKind::Star, IconTheme::Outline, 18).unwrap();
        assert_eq!(b.read_pixel_bytes(), b2.read_pixel_bytes());
    }

    #[test]
    fn tinted_render_never_mutates_the_base_cache() {
        // Regression: tinting used to recolour the shared cached
        // pixbuf in place, so one gold (starred) paint recoloured
        // the plain B-outline star for every later caller.
        let base_before = render_icon(IconKind::StarFilled, IconTheme::Outline, 18).unwrap();
        let pixels_before = base_before.read_pixel_bytes().to_vec();
        let gold = render_icon_tinted(
            IconKind::StarFilled,
            IconTheme::Outline,
            18,
            (255, 209, 102),
        )
        .unwrap();
        assert_ne!(gold.read_pixel_bytes().as_ref(), pixels_before.as_slice());
        // Opaque pixels of the tinted copy are exactly the tint.
        assert!(gold
            .read_pixel_bytes()
            .chunks_exact(4)
            .filter(|px| px[3] == 255)
            .all(|px| px[..3] == [255, 209, 102]));
        let base_after = render_icon(IconKind::StarFilled, IconTheme::Outline, 18).unwrap();
        assert_eq!(
            base_after.read_pixel_bytes().as_ref(),
            pixels_before.as_slice()
        );
        // Tinted entry is cached too: repeat call, identical pixels.
        let gold2 = render_icon_tinted(
            IconKind::StarFilled,
            IconTheme::Outline,
            18,
            (255, 209, 102),
        )
        .unwrap();
        assert_eq!(gold.read_pixel_bytes(), gold2.read_pixel_bytes());
        // A different tint is a different entry, not an overwrite.
        let blue = render_icon_tinted(
            IconKind::StarFilled,
            IconTheme::Outline,
            18,
            (219, 230, 255),
        )
        .unwrap();
        assert_ne!(blue.read_pixel_bytes(), gold.read_pixel_bytes());
    }

    #[test]
    fn symbolic_names_tolerate_case_and_padding() {
        assert_eq!(
            kind_for_symbolic_name("  Go-Previous-Symbolic "),
            Some(IconKind::Back)
        );
        assert_eq!(
            kind_for_symbolic_name("STARRED"),
            Some(IconKind::StarFilled)
        );
    }
}
