//! Application stylesheet (GTK 3 CSS). Loaded once at startup.
//!
//! Visual direction (v0.4.3 Chrome-fidelity): current-Chrome dark chrome — merged active tab,
//! pill omnibox, circular toolbar buttons, rounded popover menu, NTP
//! shortcut tiles. Motion rules: hover/focus fades are 60–80 ms ease-out
//! and only animate paint properties (background, color, border) —
//! never box-shadow (blur repaint per frame is the expensive part on
//! weak iGPU/software-GL),
//! never layout (margin/padding), so nothing reflows under the pointer.
//! Press feedback (`:active`) is instant (`transition-duration: 0ms`) so
//! clicks and keyboard shortcuts never feel animated or delayed.
//!
//! Tab/popover motion: new tab slides+fades in, closing tab ghost
//! fades while survivors FLIP closed, drag/reorder slides are
//! offset-only on the GtkFixed strip (`ui/app/strip.rs`, tick
//! callback, zero idle cost), popover/menu fade 70 ms — paint parts
//! are the CSS transitions/keyframes below. NO backdrop blur anywhere:
//! depth is faked with static translucent gradients + one small static
//! shadow (glass theme, `.motion-ghost`, popover), painted once, never
//! re-blurred per frame. Reduced motion (`ui.reduced_motion=1`,
//! default off = motion on): customize.rs zeroes CSS transition
//! durations and tabs.rs skips tick animations; NOTE for coordinator:
//! the reduced-motion provider should also zero `animation-duration`
//! so the popover keyframes below stop too.

pub const CSS: &str = r#"
* {
  font-family: "Roboto", "Noto Sans", "DejaVu Sans", "Cantarell", sans-serif;
}
.private-badge {
  background-color: #5f6368; color: #ffffff; font-weight: 700;
  border-radius: 999px; padding: 3px 10px; margin: 0 4px;
}
window {
  /* Chrome dark grey, not pitch black: page #303134, frame #35363a,
     toolbar/active tab #3c4043. */
  background-color: #303134;
  color: #e8eaed;
}

/* ---------- Tab strip (headerbar) ---------- */
headerbar {
  background-image: none;
  background-color: #35363a;
  border-bottom: none;
  box-shadow: none;
  /* Compact strip (M1): height comes from the 30px tab row, not
     a tall min-height. GTK min-height is content-box, so every
     min-height below is paired with small padding on purpose —
     the old 40/34px mins + padding made a 52+52px chrome. */
  min-height: 0;
  padding: 0 4px 0 6px;
}
headerbar .title {
  color: #e8edf7;
}
/* Window controls: quiet circles, red only on close hover (Chrome/Linux). */
headerbar button.titlebutton {
  background-image: none;
  background-color: transparent;
  border: none;
  box-shadow: none;
  color: #c4c9d1;
  min-width: 20px;
  min-height: 20px;
  margin: 3px 2px;
  padding: 2px;
  border-radius: 999px;
  transition: background-color 70ms ease-out, color 70ms ease-out;
}
headerbar button.titlebutton:hover { background-color: rgba(255,255,255,0.09); color: #ffffff; }
headerbar button.titlebutton:active { background-color: rgba(255,255,255,0.16); transition-duration: 0ms; }
headerbar button.titlebutton.close:hover { background-color: #b3261e; color: #ffffff; }
headerbar button.titlebutton.close:active { background-color: #8c1d18; transition-duration: 0ms; }
/* Menu button lives in the headerbar: keep it a circle, not a tall pill. */
headerbar .tool-btn { margin: 2px; min-width: 20px; min-height: 20px; padding: 3px; }

.tabbar {
  background: transparent;
}
.brand-btn {
  background: transparent;
  background-image: none;
  border: none;
  box-shadow: none;
  color: #8fb0ff;
  font-weight: 700;
  letter-spacing: 0.2px;
  padding: 4px 10px;
  min-height: 24px;
  border-radius: 999px;
}
.tab-scroll {
  background: transparent;
  border: none;
}
.tab-scroll viewport {
  background: transparent;
}
/* Chrome tab: inactive tabs sit on the frame; the active tab uses the
   exact toolbar colour, rounded top corners and a square bottom edge so
   it visually merges into the toolbar below (no floating pill/shadow). */
.tab {
  background: transparent;
  border-radius: 8px 8px 0 0;
  margin: 4px 1px 0 1px;
  padding: 0;
  /* background = active/hover cross-fade; opacity backs the
     tick-driven enter/switch fades in tabs.rs. */
  transition: background-color 70ms ease-out, opacity 70ms ease-out;
}
/* Closing-tab ghost (tabs.rs): fake-blur placeholder — translucent
   static gradient + hairline, no real blur, shrinks over 70 ms. */
.tab.motion-ghost {
  background-color: rgba(255,255,255,0.05);
  background-image: linear-gradient(180deg, rgba(255,255,255,0.07), rgba(255,255,255,0.02));
  box-shadow: inset 0 0 0 1px rgba(255,255,255,0.08);
}
.tab:hover { background-color: #292a2d; }
.tab.active {
  background-color: #3c4043;
  box-shadow: none;
}
/* Dragged pill (strip.rs): lifted look, static shadow painted
   once — the pill itself only moves, never relayouts. */
.tab.dragging {
  background-color: #45484c;
  box-shadow: 0 2px 8px rgba(0,0,0,0.45);
}
.tab-main {
  background: transparent;
  background-image: none;
  border: none;
  box-shadow: none;
  padding: 2px 4px 2px 9px;
  color: #c4c9d1;
  font-size: 12px;
  min-height: 0;
  border-radius: 8px 8px 0 0;
  transition: background-color 70ms ease-out, color 70ms ease-out;
}
.tab-main:hover {
  background-color: transparent;
  color: #e8eaed;
}
.tab-main:active { background-color: rgba(255,255,255,0.12); transition-duration: 0ms; }
.tab.active .tab-main:hover { background-color: transparent; }
.tab-main.active {
  color: #e8eaed;
}
.tab-title {
  font-size: 12px;
}
.tab-close {
  background: transparent;
  background-image: none;
  border: none;
  box-shadow: none;
  padding: 1px;
  margin-right: 4px;
  color: #9aa0a6;
  font-size: 12px;
  min-height: 0;
  min-width: 18px;
  border-radius: 999px;
  transition: background-color 60ms ease-out, color 60ms ease-out;
}
.tab-close:hover {
  color: #ffffff;
  background-color: rgba(255,255,255,0.14);
}
.tab-close:active { background-color: rgba(255,255,255,0.22); transition-duration: 0ms; }
/* Engine badge: the one place engine identity is always visible. */
.tab-badge {
  font-size: 9px;
  font-weight: 700;
  letter-spacing: 0.4px;
  padding: 0 5px;
  border-radius: 999px;
  margin-right: 2px;
  background-color: #2a3a66;
  color: #e8eaed;
}
.tab-badge.servo { background-color: #143d33; color: #7ef0c4; }
.tab-badge.webkit { background-color: #1c3a5e; color: #8ec8ff; }
.tab-badge.cef { background-color: #43306b; color: #d6b8ff; }
.tab-badge.internal { background-color: transparent; color: #9aa0a6; font-size: 13px; padding: 1px 2px; }
.tab-badge.asleep { background-color: #3b3320; color: #ffd58a; }
.tab-badge.error { background-color: #4a1f2c; color: #ff9fb0; }
.tab-add {
  background: transparent;
  background-image: none;
  border: none;
  box-shadow: none;
  color: #c4c9d1;
  font-size: 16px;
  font-weight: 700;
  padding: 2px;
  margin: 3px 1px;
  min-height: 20px;
  min-width: 20px;
  border-radius: 999px;
  transition: background-color 70ms ease-out, color 70ms ease-out;
}
.tab-add:hover {
  color: #ffffff;
  background-color: rgba(255,255,255,0.09);
}
.tab-add:active { background-color: rgba(255,255,255,0.16); transition-duration: 0ms; }
/* Pinned pill in the horizontal strip: quieter, hairline edge, pin glyph
   is in the title text (paint_tab). */
.tab.pinned {
  background-color: rgba(255,209,102,0.08);
  box-shadow: inset 0 0 0 1px rgba(255,209,102,0.22);
}
.tab.pinned.active {
  background-color: #35363a;
  box-shadow: inset 0 0 0 1px rgba(255,209,102,0.35),
              inset 0 1px 0 rgba(255,255,255,0.05),
              0 1px 3px rgba(0,0,0,0.35);
}
/* Header toggle for vertical/horizontal tabs; .active = sidebar on. */
.sidebar-toggle.active {
  background-color: rgba(138,180,248,0.20);
  color: #ffffff;
  box-shadow: inset 0 0 0 1px rgba(138,180,248,0.45);
}

/* ---------- Vertical tabs sidebar (workspace) ---------- */
/* Width is owned by apply_sidebar_prefs (size request 240 expanded /
   56 rail + hexpand=false on the panel); these min-widths mirror it so
   a stray natural-width child can never stretch the panel again. */
.sidebar-panel {
  background-color: #202124;
  border-right: 1px solid rgba(255,255,255,0.06);
  min-width: 240px;
}
.sidebar-panel.rail { min-width: 56px; }
.sidebar-header {
  padding: 10px 8px 6px 14px;
}
.sidebar-panel.rail .sidebar-header { padding: 10px 4px 6px 4px; }
.sidebar-space {
  color: #e8edf7;
  font-size: 13px;
  font-weight: 700;
  letter-spacing: 0.2px;
}
.sidebar-add {
  background: transparent;
  background-image: none;
  border: none;
  box-shadow: none;
  color: #c4c9d1;
  font-size: 16px;
  font-weight: 700;
  padding: 2px;
  min-height: 28px;
  min-width: 28px;
  border-radius: 999px;
  transition: background-color 70ms ease-out, color 70ms ease-out;
}
.sidebar-add:hover { color: #ffffff; background-color: rgba(255,255,255,0.09); }
.sidebar-add:active { background-color: rgba(255,255,255,0.16); transition-duration: 0ms; }
.sidebar-scroll, .sidebar-scroll viewport {
  background: transparent;
  border: none;
}
.sidebar-box { padding: 2px 8px 10px 8px; }
.sidebar-panel.rail .sidebar-box { padding: 2px 4px 10px 4px; }
.sidebar-section {
  color: #9aa0a6;
  font-size: 11px;
  font-weight: 700;
  letter-spacing: 0.8px;
  margin: 12px 6px 4px 6px;
}
.sidebar-group {
  color: #e8eaed;
  font-size: 12px;
  font-weight: 700;
  margin: 10px 6px 3px 6px;
  padding: 3px 6px;
  border-radius: 8px;
  background-color: rgba(255,255,255,0.04);
}
/* Group colour tints (class = GroupColor::as_str). */
.sidebar-group.grey   { box-shadow: inset 3px 0 0 #80868b; }
.sidebar-group.blue   { box-shadow: inset 3px 0 0 #1a73e8; }
.sidebar-group.red    { box-shadow: inset 3px 0 0 #d93025; }
.sidebar-group.yellow { box-shadow: inset 3px 0 0 #f9ab00; }
.sidebar-group.green  { box-shadow: inset 3px 0 0 #188038; }
.sidebar-group.pink   { box-shadow: inset 3px 0 0 #d01884; }
.sidebar-group.purple { box-shadow: inset 3px 0 0 #9334e6; }
.sidebar-group.cyan   { box-shadow: inset 3px 0 0 #007b83; }
.sidebar-group.orange { box-shadow: inset 3px 0 0 #e8710a; }
/* Sidebar tab row: same widget as the strip pill, full-width card. */
.sidebar-row {
  border-radius: 10px;
  margin: 1px 0;
  transition: background-color 70ms ease-out, opacity 70ms ease-out;
}
.sidebar-row .tab-main {
  border-radius: 8px;
  padding: 4px 8px 4px 10px;
  min-height: 24px;
}
.sidebar-row:hover { background-color: rgba(255,255,255,0.05); }
.sidebar-row.active {
  background-color: #35363a;
  box-shadow: inset 0 0 0 1px rgba(255,255,255,0.07),
              inset 3px 0 0 #8ab4f8,
              0 1px 3px rgba(0,0,0,0.35);
}
.sidebar-row.active .tab-main:hover { background-color: transparent; }
.sidebar-row.pinned {
  background-color: rgba(255,209,102,0.07);
  box-shadow: inset 0 0 0 1px rgba(255,209,102,0.20);
}
.sidebar-row.pinned.active {
  background-color: #35363a;
  box-shadow: inset 0 0 0 1px rgba(255,209,102,0.35),
              inset 3px 0 0 #ffd166,
              0 1px 3px rgba(0,0,0,0.35);
}
.sidebar-row.essential {
  box-shadow: inset 0 0 0 1px rgba(126,240,196,0.30);
}
.sidebar-row.essential.active {
  box-shadow: inset 0 0 0 1px rgba(126,240,196,0.40),
              inset 3px 0 0 #7ef0c4,
              0 1px 3px rgba(0,0,0,0.35);
}
.sidebar-row.keep-awake .tab-title { color: #ffd58a; }
.sidebar-row.split {
  box-shadow: inset 0 0 0 1px rgba(214,184,255,0.35);
}
.sidebar-row .tab-close { margin-right: 4px; }
/* Rail rows are badge-only (title/close hidden in tabs.rs): centre the
   badge in the 56px panel instead of leaving it at the left padding. */
.sidebar-panel.rail .sidebar-row .tab-main {
  padding: 4px;
  min-height: 24px;
}
.sidebar-panel.rail .sidebar-row .tab-badge { margin-right: 0; }

/* Tab right-click menu (strip + sidebar share it). */
.tab-context-menu {
  background-color: #292a2d;
  border: 1px solid rgba(255,255,255,0.09);
  border-radius: 12px;
  padding: 6px;
  color: #e8edf7;
}
.tab-context-menu menuitem {
  padding: 6px 12px;
  border-radius: 8px;
  transition: background-color 60ms ease-out, color 60ms ease-out;
}
.tab-context-menu menuitem:hover {
  background-color: rgba(255,255,255,0.08);
  color: #ffffff;
}
.tab-context-menu menuitem:disabled { color: #9aa0a6; }
.tab-context-menu separator {
  background-color: rgba(255,255,255,0.08);
  min-height: 1px;
  margin: 4px 8px;
}

/* ---------- Toolbar + omnibox ---------- */
.toolbar {
  background-color: #3c4043;
  padding: 3px 6px;
  border-bottom: none;
}
.tool-btn {
  background-color: transparent;
  background-image: none;
  border: none;
  box-shadow: none;
  color: #e8eaed;
  font-size: 15px;
  padding: 3px;
  border-radius: 999px;
  min-height: 22px;
  min-width: 22px;
  transition: background-color 70ms ease-out, color 70ms ease-out;
}
.tool-btn:hover { background-color: rgba(255,255,255,0.09); color: #ffffff; }
.tool-btn:active { background-color: rgba(255,255,255,0.16); transition-duration: 0ms; }
.tool-btn:disabled { color: #80868b; background-color: transparent; opacity: 0.45; }
.tool-btn.danger { color: #ffb0b0; }
.tool-btn.starred { color: #ffd166; }
.addr-entry {
  background-color: #2f3337;
  background-image: none;
  border: 1px solid transparent;
  border-radius: 999px;
  color: #e8eaed;
  font-size: 13px;
  min-height: 22px;
  padding: 3px 12px;
  caret-color: #8ab4f8;
  transition: background-color 80ms ease-out, border-color 80ms ease-out;
}
.addr-entry:hover { background-color: #292a2d; }
.addr-entry:focus {
  background-color: #2b2d30;
  border-color: transparent;
  box-shadow: 0 1px 3px rgba(0,0,0,0.35);
}
.addr-entry image { color: #9aa0a6; }
.addr-entry placeholder { color: #9aa0a6; }
.combo {
  background-color: transparent;
  color: #e8eaed;
}
.combo button {
  background-image: none;
  background-color: #202124;
  border: none;
  box-shadow: none;
  color: #bdc1c6;
  font-size: 12px;
  border-radius: 999px;
  padding: 3px 8px;
  min-height: 22px;
  transition: background-color 70ms ease-out, color 70ms ease-out;
}
.combo button:hover { background-color: rgba(255,255,255,0.09); color: #ffffff; }
.combo button:active { background-color: rgba(255,255,255,0.16); transition-duration: 0ms; }
.combo arrow { color: #bdc1c6; }

/* ---------- Menu popover + combo/context menus ---------- */
/* Popover/menu entrance: 70 ms opacity fade only. No slide (moving
   a popover window per frame jitters) and no backdrop blur — the
   static shadow below is the fake depth. Context menus are built
   fresh per popup so this replays; reused popovers (omnibox/main
   menu, owned by mod.rs) may not replay a CSS animation on
   re-popup — those should call tabs::animate_popover_in instead. */
@keyframes sb-pop-in {
  from { opacity: 0; }
  to { opacity: 1; }
}
popover, menu {
  animation: sb-pop-in 70ms ease-out;
}
popover {
  background-color: #292a2d;
  border: 1px solid rgba(255,255,255,0.09);
  border-radius: 16px;
  box-shadow: 0 4px 12px rgba(0,0,0,0.50);
}
.menu-box { padding: 6px; }
.menu-item {
  background: transparent;
  background-image: none;
  border: none;
  box-shadow: none;
  padding: 8px 14px;
  color: #e8edf7;
  border-radius: 10px;
  transition: background-color 60ms ease-out, color 60ms ease-out;
}
.menu-item:hover { background-color: rgba(255,255,255,0.08); color: #ffffff; }
.menu-item:active { background-color: rgba(255,255,255,0.14); transition-duration: 0ms; }
popover modelbutton { color: #e8edf7; padding: 6px 12px; }
popover separator, menu separator {
  background-color: rgba(255,255,255,0.08);
  min-height: 1px;
  margin: 4px 8px;
}
menu {
  background-color: #292a2d;
  border: 1px solid rgba(255,255,255,0.09);
  border-radius: 12px;
  padding: 6px;
  color: #e8edf7;
}
menuitem {
  padding: 6px 12px;
  border-radius: 8px;
  transition: background-color 60ms ease-out, color 60ms ease-out;
}
menuitem:hover { background-color: rgba(255,255,255,0.08); color: #ffffff; }
menuitem:disabled { color: #80868b; }
tooltip {
  background-color: #35363a;
  border: 1px solid rgba(255,255,255,0.10);
  border-radius: 8px;
  color: #e8eaed;
  box-shadow: 0 2px 8px rgba(0,0,0,0.40);
}
tooltip label { font-size: 12px; padding: 2px 4px; }

.loading-bar trough {
  background-color: transparent;
  min-height: 3px;
  border: none;
}
.loading-bar progress {
  background-color: #8ab4f8;
  min-height: 3px;
  border-radius: 0 2px 2px 0;
}

.statusbar {
  background-color: #202124;
  padding: 3px 12px;
  border-top: 1px solid rgba(255,255,255,0.05);
}
.status-label { color: #bdc1c6; font-size: 12px; }
.status-right { color: #9aa0a6; font-size: 12px; }

/* Toast label: exactly one ellipsized line, no wrap, and the
   revealer has no slide transition (both pinned in app code,
   `harden_toast` in ui/app/tabs.rs — a wrapping label in a
   slide-up revealer rendered as a text-less black box in QA
   gui-long). The revealer owns the bottom margin — no extra
   margin here. min-height keeps the pill one line tall even for
   the shortest text; nothing here may reintroduce a second line. */
/* The toast revealer (the only revealer in the app) must not paint
   its allocation: an opaque revealer window is what showed as the
   black rectangle around/behind the pill. */
revealer {
  background-color: transparent;
  border: none;
  box-shadow: none;
}
.toast {
  background-color: #35363a;
  border: 1px solid rgba(255,255,255,0.10);
  border-radius: 20px;
  color: #e8eaed;
  font-size: 13px;
  min-height: 18px;
  padding: 10px 18px;
  box-shadow: 0 4px 12px rgba(0,0,0,0.50);
}

.viewport-placeholder {
  color: #bdc1c6;
  font-size: 14px;
  padding: 12px;
}

/* ---------- Home / new-tab page ---------- */
.home-scroll { background-color: #202124; border: none; }
.home-scroll viewport { background-color: #202124; }
.home { padding: 34px 56px 40px 56px; }
.hero-kicker { color: #9aa0a6; font-weight: 500; font-size: 12px; letter-spacing: 1.6px; }
.hero-title { font-size: 40px; font-weight: 500; color: #e8eaed; letter-spacing: -0.5px; }
.hero-sub { color: #bdc1c6; font-size: 15px; }
.section-title { color: #e8eaed; font-weight: 700; font-size: 15px; margin-top: 6px; }
.card {
  background-color: #35363a;
  border: 1px solid rgba(255,255,255,0.07);
  border-radius: 20px;
  padding: 20px;
  box-shadow: 0 1px 3px rgba(0,0,0,0.30);
}
/* Status is a tint, not a full green outline on every card. */
.card-ok { border-color: rgba(126,240,196,0.16); }
.card-missing { border-color: rgba(255,159,176,0.30); }
.card-title { font-size: 16px; font-weight: 700; color: #e8eaed; }
.card-desc { color: #bdc1c6; font-size: 12px; }
.pill { font-size: 11px; font-weight: 700; padding: 3px 9px; border-radius: 999px; }
.pill.ok { background-color: #123f35; color: #7ef0c4; }
.pill.missing { background-color: #4a1f2c; color: #ff9fb0; }
.pill.weight { background-color: #1c2c55; color: #8ab4f8; }
.pill.soft { background-color: #1c2745; color: #bdc1c6; }
.link-btn {
  background-color: #292a2d;
  background-image: none;
  border: 1px solid rgba(255,255,255,0.07);
  box-shadow: 0 1px 3px rgba(0,0,0,0.30);
  border-radius: 16px;
  padding: 14px 16px;
  color: #e8eaed;
  transition: background-color 80ms ease-out, border-color 80ms ease-out;
}
.link-btn:hover {
  background-color: #35363a;
  border-color: rgba(138,180,248,0.40);
  box-shadow: 0 2px 6px rgba(0,0,0,0.38);
}
.link-btn:active { background-color: #3c4043; transition-duration: 0ms; }
.link-title { color: #e8eaed; font-weight: 600; }
.link-sub { color: #9aa0a6; font-size: 11px; }
/* Chrome NTP shortcut tile: circular icon, label under it, soft hover disc.
   Hover paints only — no margin/size change, so neighbours never shift. */
.shortcut-tile {
  background: transparent;
  background-image: none;
  border: none;
  box-shadow: none;
  border-radius: 16px;
  padding: 12px 8px 10px 8px;
  color: #e8eaed;
  transition: background-color 70ms ease-out;
}
.shortcut-tile:hover { background-color: rgba(255,255,255,0.06); }
.shortcut-tile:active { background-color: rgba(255,255,255,0.11); transition-duration: 0ms; }
.shortcut-tile:focus {
  background-color: rgba(255,255,255,0.06);
  box-shadow: 0 0 0 2px rgba(138,180,248,0.35);
}
.shortcut-icon {
  background-color: #35363a;
  color: #e8eaed;
  font-size: 19px;
  font-weight: 800;
  border-radius: 999px;
  padding: 10px 0;
  box-shadow: inset 0 0 0 1px rgba(255,255,255,0.06);
}
.shortcut-name { color: #e8eaed; font-weight: 600; font-size: 13px; }
.shortcut-sub { color: #9aa0a6; font-size: 11px; }
/* ⋯ options button on a shortcut tile: opacity-revealed on hover/focus
   from Rust (no layout shift), quiet disc like Chrome's NTP. */
.shortcut-menu-btn {
  min-width: 26px;
  min-height: 26px;
  padding: 0;
  border-radius: 999px;
  background: transparent;
  background-image: none;
  border: none;
  box-shadow: none;
  color: #bdc1c6;
  font-size: 15px;
  font-weight: 700;
  transition: background-color 70ms ease-out;
}
.shortcut-menu-btn:hover { background-color: rgba(255,255,255,0.10); color: #ffffff; }
.shortcut-menu-btn:active { background-color: rgba(255,255,255,0.16); transition-duration: 0ms; }
.shortcut-menu-btn:focus {
  background-color: rgba(255,255,255,0.10);
  box-shadow: 0 0 0 2px rgba(138,180,248,0.35);
}
/* "+" add-shortcut tile: hollow disc, dimmed when the row is full. */
.shortcut-add .shortcut-add-icon {
  background-color: transparent;
  color: #bdc1c6;
  box-shadow: inset 0 0 0 1px rgba(255,255,255,0.22);
  font-size: 22px;
  font-weight: 400;
}
.shortcut-add:hover .shortcut-add-icon {
  color: #ffffff;
  box-shadow: inset 0 0 0 1px rgba(255,255,255,0.40);
}
.shortcut-add:disabled { opacity: 0.45; }
.shortcut-add:disabled:hover { background-color: transparent; }
/* Inline validation error in the add/edit shortcut dialog. */
.shortcut-dialog .shortcut-error {
  background-color: rgba(255,154,154,0.10);
  border: 1px solid rgba(255,154,154,0.40);
  border-radius: 10px;
  padding: 8px 10px;
  color: #ffb3b3;
  font-size: 13px;
}
.link-row {
  background-color: transparent;
  background-image: none;
  border: none;
  box-shadow: none;
  padding: 7px 10px;
  border-radius: 12px;
  transition: background-color 60ms ease-out;
}
.link-row:hover { background-color: rgba(255,255,255,0.06); }
.link-row:active { background-color: rgba(255,255,255,0.10); transition-duration: 0ms; }
.row-icon {
  background-color: #35363a;
  color: #8ab4f8;
  font-size: 13px;
  font-weight: 700;
  border-radius: 999px;
  padding: 5px 0;
}
.row-title { color: #e8eaed; font-weight: 600; }
.row-sub { color: #9aa0a6; font-size: 12px; }
.muted { color: #9aa0a6; font-size: 12px; }
.action-row { padding: 8px 6px; border-top: 1px solid #3c4043; }

.error-box { padding: 44px; }
.error-title { font-size: 26px; font-weight: 800; color: #ffd6d6; }
.error-big { font-size: 30px; color: #ffcf8a; }
.error-detail { color: #bdc1c6; font-size: 14px; }
.error-code {
  background-color: #292a2d;
  border: 1px solid #5f6368;
  border-radius: 10px;
  padding: 10px 14px;
  color: #ffb3b3;
  font-size: 12px;
}
.btn-primary {
  background-color: #3f6fe0;
  background-image: none;
  border: none;
  box-shadow: none;
  color: #ffffff;
  border-radius: 999px;
  padding: 9px 20px;
  font-weight: 700;
  transition: background-color 75ms ease-out;
}
.btn-primary:hover { background-color: #5483f2; box-shadow: 0 2px 6px rgba(63,111,224,0.40); }
.btn-primary:active { background-color: #3560c4; transition-duration: 0ms; }
.btn-primary:disabled { background-color: #3c4043; color: #9aa0a6; }
.btn-ghost {
  background-color: transparent;
  background-image: none;
  border: 1px solid #5f6368;
  box-shadow: none;
  color: #e8eaed;
  border-radius: 999px;
  padding: 8px 16px;
  transition: background-color 75ms ease-out, border-color 75ms ease-out;
}
.btn-ghost:hover { background-color: rgba(255,255,255,0.08); }
.btn-ghost:active { background-color: rgba(255,255,255,0.13); transition-duration: 0ms; }
.btn-ghost:disabled { color: #80868b; border-color: #3c4043; }
.btn-danger { color: #ff9a9a; border-color: #5a2c3a; }

.dialog-body { padding: 16px; }
.dialog-title { font-size: 18px; font-weight: 800; color: #e8eaed; }
.dialog-sub { color: #bdc1c6; font-size: 13px; }
.field-label { color: #bdc1c6; font-weight: 600; font-size: 13px; }
.entry {
  background-color: #2f3337;
  background-image: none;
  border: 1px solid rgba(255,255,255,0.10);
  border-radius: 12px;
  color: #e8eaed;
  padding: 7px 12px;
  caret-color: #8ab4f8;
  transition: border-color 80ms ease-out;
}
.entry:focus { border-color: rgba(138,180,248,0.55); box-shadow: 0 0 0 2px rgba(138,180,248,0.22); }
.entry placeholder { color: #9aa0a6; }
.list-frame {
  background-color: #35363a;
  border: 1px solid rgba(255,255,255,0.07);
  border-radius: 16px;
  padding: 6px;
}
.warn-text { color: #ffcf8a; }
.ok-text { color: #7ef0c4; }
.danger-text { color: #ff9a9a; }
.check { color: #e8eaed; }
.check check {
  background-color: #202124;
  background-image: none;
  border: 1px solid #2c4070;
  color: #ffffff;
}
.check check:checked { background-color: #3f6fe0; border-color: #3f6fe0; }

/* Chrome-style NTP search + focus/selection/scrollbar */
.home-search {
  background-color: #35363a;
  background-image: none;
  border: 1px solid rgba(255,255,255,0.08);
  border-radius: 999px;
  color: #e8eaed;
  font-size: 16px;
  padding: 12px 22px;
  caret-color: #8ab4f8;
  box-shadow: 0 1px 4px rgba(0,0,0,0.35);
  transition: background-color 80ms ease-out, border-color 80ms ease-out;
}
.home-search:hover { background-color: #3c4043; box-shadow: 0 2px 8px rgba(0,0,0,0.40); }
.home-search:focus {
  background-color: #35363a;
  border-color: transparent;
  box-shadow: 0 1px 4px rgba(0,0,0,0.45);
}
.home-search image { color: #9aa0a6; }
.home-search placeholder { color: #9aa0a6; }
/* Keyboard focus ring. Tab/toolbar buttons are can_focus(false) in app code,
   so this only appears for genuinely focusable controls (tiles, dialogs). */
button:focus { box-shadow: 0 0 0 2px rgba(138,180,248,0.35); }
selection { background-color: rgba(138,180,248,0.40); color: #ffffff; }
scrollbar { background-color: transparent; border: none; }
scrollbar trough { background-color: transparent; border: none; }
scrollbar slider {
  background-color: rgba(255,255,255,0.18);
  border-radius: 999px;
  min-width: 6px;
  min-height: 6px;
  margin: 2px;
  transition: background-color 65ms ease-out;
}
scrollbar slider:hover { background-color: rgba(255,255,255,0.32); }
scrollbar slider:active { background-color: rgba(255,255,255,0.45); transition-duration: 0ms; }
scrollbar button { min-width: 0; min-height: 0; padding: 0; border: none; background: transparent; }

/* ---------- Icon themes A/B/C (v0.4.10) ----------
   A Chrome Material = base sheet above (no overrides).
   B Outline = pure black/white, default. C Shadow Glass = purple/cyan
   fake-glass (static gradients/glow, NO backdrop blur). */
/* ===== Bộ B: outline trắng–đen (mặc định) =====
   Xám Chrome sáng trong tối (PhiShadow 22/12/2026, đừng đen kịt):
   frame/tab strip #35363a, toolbar + tab active #3c4043,
   omnibox/entry #2f3337 chữ #e8eaed, nền trang #2b2d30,
   chữ phụ #bdc1c6 / mờ #9aa0a6, hairline trắng alpha. */
.icon-theme-outline window,
.icon-theme-outline .home-scroll,
.icon-theme-outline .home-scroll viewport { background-color: #2b2d30; color: #e8eaed; }
.icon-theme-outline headerbar { background-color: #35363a; background-image: none; box-shadow: none; }
.icon-theme-outline headerbar .title { color: #e8eaed; }
.icon-theme-outline headerbar button.titlebutton { color: #bdc1c6; }
.icon-theme-outline headerbar button.titlebutton:hover { background-color: rgba(255,255,255,0.09); color: #ffffff; }
.icon-theme-outline headerbar button.titlebutton:active { background-color: rgba(255,255,255,0.16); }
.icon-theme-outline headerbar button.titlebutton.close:hover { background-color: #b3261e; color: #ffffff; }
.icon-theme-outline headerbar button.titlebutton.close:active { background-color: #8c1d18; }
.icon-theme-outline .brand-btn { color: #e8eaed; }

/* Tab strip */
.icon-theme-outline .tab { background-color: transparent; color: #bdc1c6; }
.icon-theme-outline .tab:hover { background-color: rgba(255,255,255,0.06); }
.icon-theme-outline .tab.active { background-color: #3c4043; color: #e8eaed; box-shadow: inset 0 0 0 1px rgba(255,255,255,0.08); }
.icon-theme-outline .tab-main { color: #bdc1c6; }
.icon-theme-outline .tab.active .tab-main,
.icon-theme-outline .tab-main.active { color: #e8eaed; }
.icon-theme-outline .tab-title { color: inherit; }
.icon-theme-outline .tab-close { color: #9aa0a6; }
.icon-theme-outline .tab-close:hover { background-color: rgba(255,255,255,0.14); color: #ffffff; }
.icon-theme-outline .tab-close:active { background-color: rgba(255,255,255,0.22); }
.icon-theme-outline .tab-add { color: #bdc1c6; }
.icon-theme-outline .tab-add:hover { background-color: rgba(255,255,255,0.09); color: #ffffff; }
.icon-theme-outline .tab-add:active { background-color: rgba(255,255,255,0.16); }
/* Badge nhân: một kiểu outline cho mọi nhân, chữ badge mang danh tính */
.icon-theme-outline .tab-badge { background-color: transparent; color: #bdc1c6; box-shadow: inset 0 0 0 1px rgba(255,255,255,0.16); }
.icon-theme-outline .tab-badge.servo,
.icon-theme-outline .tab-badge.webkit,
.icon-theme-outline .tab-badge.cef,
.icon-theme-outline .tab-badge.asleep { background-color: transparent; color: #bdc1c6; }
.icon-theme-outline .tab-badge.internal { background-color: transparent; color: #9aa0a6; box-shadow: none; }
.icon-theme-outline .tab-badge.error { background-color: transparent; color: #e06666; box-shadow: inset 0 0 0 1px rgba(224,102,102,0.55); }
/* Pinned / keep-awake: thanh trắng thay vàng */
.icon-theme-outline .tab.pinned,
.icon-theme-outline .sidebar-row.keep-awake { box-shadow: inset 0 0 0 1px rgba(255,255,255,0.22); }
.icon-theme-outline .sidebar-row.keep-awake .tab-title { color: #e8eaed; }
.icon-theme-outline .sidebar-panel { background-color: #35363a; border-right: 1px solid rgba(255,255,255,0.06); }
.icon-theme-outline .sidebar-row:hover { background-color: rgba(255,255,255,0.05); }
.icon-theme-outline .sidebar-row.active { background-color: #3c4043; box-shadow: inset 0 0 0 1px rgba(255,255,255,0.08), inset 3px 0 0 #e8eaed; }
.icon-theme-outline .sidebar-add { color: #bdc1c6; }
.icon-theme-outline .sidebar-add:hover { background-color: rgba(255,255,255,0.09); color: #ffffff; }
/* .sidebar-group.* giữ màu người dùng gán — không override (§3) */

/* Toolbar + omnibox */
.icon-theme-outline .toolbar { background-color: #3c4043; }
.icon-theme-outline .tool-btn { background-color: transparent; color: #e8eaed; }
.icon-theme-outline .tool-btn:hover { background-color: rgba(255,255,255,0.09); color: #ffffff; }
.icon-theme-outline .tool-btn:active { background-color: rgba(255,255,255,0.16); }
.icon-theme-outline .tool-btn:disabled { color: #80868b; background-color: transparent; opacity: 0.45; }
.icon-theme-outline .tool-btn.starred { color: #e8eaed; }        /* ★ trắng, bỏ vàng */
.icon-theme-outline .tool-btn.danger { color: #e06666; }         /* ngoại lệ đỏ */
.icon-theme-outline .addr-entry { background-color: #2f3337; background-image: none; border: 1px solid rgba(255,255,255,0.16); color: #e8eaed; caret-color: #ffffff; box-shadow: none; }
.icon-theme-outline .addr-entry:hover { background-color: #34383d; border-color: rgba(255,255,255,0.24); }
.icon-theme-outline .addr-entry:focus { background-color: #2b2d30; border-color: rgba(255,255,255,0.50); box-shadow: 0 0 0 2px rgba(255,255,255,0.10); }
.icon-theme-outline .addr-entry image { color: #9aa0a6; }        /* khóa xám, bỏ xanh */
.icon-theme-outline .addr-entry placeholder { color: #9aa0a6; }
.icon-theme-outline .combo { background-color: transparent; color: #e8eaed; }
.icon-theme-outline .combo button { background-color: #2f3337; background-image: none; border: 1px solid rgba(255,255,255,0.16); color: #bdc1c6; box-shadow: none; }
.icon-theme-outline .combo button:hover { background-color: rgba(255,255,255,0.09); color: #ffffff; }
.icon-theme-outline .combo button:active { background-color: rgba(255,255,255,0.16); }
.icon-theme-outline .combo arrow { color: #bdc1c6; }

/* Menu / popover trong cây window (phần toplevel ở block companion) */
.icon-theme-outline .menu-item { background-color: transparent; color: #e8eaed; }
.icon-theme-outline .menu-item:hover { background-color: rgba(255,255,255,0.08); color: #ffffff; }
.icon-theme-outline .menu-item:active { background-color: rgba(255,255,255,0.14); }
.icon-theme-outline .menu-item:disabled { color: #80868b; }

/* Statusbar, loading, entry, nút, checkbox */
.icon-theme-outline .statusbar { background-color: #35363a; border-top: 1px solid rgba(255,255,255,0.06); }
.icon-theme-outline .status-label { color: #bdc1c6; }
.icon-theme-outline .status-right { color: #9aa0a6; }
.icon-theme-outline .loading-bar progress { background-color: #e8eaed; }
.icon-theme-outline .entry { background-color: #2f3337; border: 1px solid rgba(255,255,255,0.16); color: #e8eaed; caret-color: #ffffff; }
.icon-theme-outline .entry:focus { border-color: rgba(255,255,255,0.50); box-shadow: 0 0 0 2px rgba(255,255,255,0.10); }
.icon-theme-outline .entry placeholder { color: #9aa0a6; }
.icon-theme-outline .btn-primary { background-color: #e8eaed; background-image: none; border: 1px solid #e8eaed; color: #202124; box-shadow: none; }
.icon-theme-outline .btn-primary:hover { background-color: #ffffff; border-color: #ffffff; box-shadow: none; }
.icon-theme-outline .btn-primary:active { background-color: #d9d9d9; border-color: #d9d9d9; }
.icon-theme-outline .btn-primary:disabled { background-color: #3c4043; border-color: #3c4043; color: #9aa0a6; }
.icon-theme-outline .btn-ghost { background-color: transparent; border: 1px solid rgba(255,255,255,0.22); color: #f0f0f0; box-shadow: none; }
.icon-theme-outline .btn-ghost:hover { background-color: rgba(255,255,255,0.06); border-color: rgba(255,255,255,0.38); }
.icon-theme-outline .btn-ghost:active { background-color: rgba(255,255,255,0.12); }
.icon-theme-outline .btn-danger { color: #e06666; border-color: rgba(224,102,102,0.45); }
.icon-theme-outline .check { color: #e8eaed; }
.icon-theme-outline .check check { background-color: #2f3337; border: 1px solid rgba(255,255,255,0.30); color: #202124; }
.icon-theme-outline .check check:checked { background-color: #e8eaed; border-color: #e8eaed; }
.icon-theme-outline .dialog-title { color: #e8eaed; }
.icon-theme-outline .dialog-sub, .icon-theme-outline .field-label { color: #bdc1c6; }
.icon-theme-outline .warn-text, .icon-theme-outline .danger-text { color: #e06666; }
.icon-theme-outline .ok-text { color: #e8eaed; }
.icon-theme-outline button:focus { box-shadow: 0 0 0 2px rgba(255,255,255,0.40); }
.icon-theme-outline selection { background-color: rgba(255,255,255,0.28); color: #ffffff; }
.icon-theme-outline scrollbar slider { background-color: rgba(255,255,255,0.18); }
.icon-theme-outline scrollbar slider:hover { background-color: rgba(255,255,255,0.32); }
.icon-theme-outline scrollbar slider:active { background-color: rgba(255,255,255,0.45); }


.icon-theme-outline popover { background-color: #35373b; border: 1px solid rgba(255,255,255,0.14); color: #e8eaed; box-shadow: 0 4px 12px rgba(0,0,0,0.55); }
.icon-theme-outline popover .menu-item:hover { background-color: rgba(255,255,255,0.08); color: #ffffff; }
.icon-theme-outline .home-search { background-color: #3c4043; border: 1px solid rgba(255,255,255,0.16); color: #e8eaed; caret-color: #ffffff; box-shadow: none; }
.icon-theme-outline .home-search:hover { background-color: #45494e; box-shadow: none; }
.icon-theme-outline .home-search:focus { background-color: #35373b; border-color: rgba(255,255,255,0.50); box-shadow: 0 0 0 2px rgba(255,255,255,0.10); }
.icon-theme-outline .home-search image, .icon-theme-outline .home-search placeholder { color: #9aa0a6; }

/* ===== Bộ C: glass tím–cyan (provider override, không blur) ===== */
.icon-theme-glass window,
.icon-theme-glass .home-scroll,
.icon-theme-glass .home-scroll viewport {
  background-color: #14102a;
  background-image: linear-gradient(135deg, #1b1440 0%, #14102a 45%, #0d1b33 100%);
  color: #f2f0ff;
}
.icon-theme-glass headerbar {
  background-color: rgba(27,20,64,0.55);
  background-image: linear-gradient(90deg, rgba(124,58,237,0.18), rgba(8,145,178,0.14));
  box-shadow: inset 0 -1px 0 rgba(167,139,250,0.22);
}
.icon-theme-glass headerbar .title { color: #f2f0ff; }
.icon-theme-glass headerbar button.titlebutton { color: #c4b5fd; }
.icon-theme-glass headerbar button.titlebutton:hover { background-color: rgba(167,139,250,0.20); color: #ffffff; }
.icon-theme-glass headerbar button.titlebutton.close:hover { background-color: #b3261e; color: #ffffff; }
.icon-theme-glass .brand-btn { color: #a5f3fc; }
.icon-theme-glass .tab { background-color: transparent; color: #b8b3d9; }
.icon-theme-glass .tab:hover { background-color: rgba(167,139,250,0.14); }
.icon-theme-glass .tab.active {
  background-color: rgba(255,255,255,0.08);
  background-image: linear-gradient(180deg, rgba(255,255,255,0.10), rgba(255,255,255,0.03));
  color: #ffffff;
  box-shadow: inset 0 0 0 1px rgba(103,232,249,0.35), 0 0 14px rgba(103,232,249,0.16);
}
.icon-theme-glass .tab-main { color: #b8b3d9; }
.icon-theme-glass .tab.active .tab-main, .icon-theme-glass .tab-main.active { color: #ffffff; }
.icon-theme-glass .tab-close { color: #8b85b8; }
.icon-theme-glass .tab-close:hover { background-color: rgba(167,139,250,0.25); color: #ffffff; }
.icon-theme-glass .tab-add { color: #c4b5fd; }
.icon-theme-glass .tab-add:hover { background-color: rgba(167,139,250,0.20); color: #ffffff; }
.icon-theme-glass .sidebar-panel { background-color: rgba(20,16,42,0.60); border-right: 1px solid rgba(167,139,250,0.20); }
.icon-theme-glass .sidebar-row:hover { background-color: rgba(167,139,250,0.12); }
.icon-theme-glass .sidebar-row.active { background-color: rgba(255,255,255,0.08); box-shadow: inset 0 0 0 1px rgba(103,232,249,0.35), inset 3px 0 0 #67e8f9; }
.icon-theme-glass .toolbar {
  background-color: rgba(255,255,255,0.05);
  background-image: linear-gradient(90deg, rgba(124,58,237,0.14), rgba(8,145,178,0.10));
  box-shadow: inset 0 -1px 0 rgba(167,139,250,0.18);
}
.icon-theme-glass .tool-btn { background-color: transparent; color: #e6e2ff; }
.icon-theme-glass .tool-btn:hover { background-color: rgba(167,139,250,0.20); color: #ffffff; box-shadow: 0 0 10px rgba(167,139,250,0.25); }
.icon-theme-glass .tool-btn:active { background-color: rgba(103,232,249,0.22); }
.icon-theme-glass .tool-btn:disabled { color: #6d6794; opacity: 0.45; }
.icon-theme-glass .tool-btn.starred { color: #ffd166; }
.icon-theme-glass .tool-btn.danger { color: #fda4af; }
.icon-theme-glass .addr-entry {
  background-color: rgba(13,10,32,0.55);
  background-image: linear-gradient(180deg, rgba(255,255,255,0.06), rgba(255,255,255,0.02));
  border: 1px solid rgba(167,139,250,0.35);
  color: #f2f0ff; caret-color: #67e8f9; box-shadow: none;
}
.icon-theme-glass .addr-entry:hover { border-color: rgba(103,232,249,0.45); }
.icon-theme-glass .addr-entry:focus { background-color: rgba(13,10,32,0.75); border-color: rgba(103,232,249,0.70); box-shadow: 0 0 0 2px rgba(103,232,249,0.18), 0 0 16px rgba(103,232,249,0.20); }
.icon-theme-glass .addr-entry image { color: #a5f3fc; }
.icon-theme-glass .addr-entry placeholder { color: #8b85b8; }
.icon-theme-glass .combo button { background-color: rgba(13,10,32,0.55); background-image: none; border: 1px solid rgba(167,139,250,0.35); color: #c4b5fd; box-shadow: none; }
.icon-theme-glass .combo button:hover { background-color: rgba(167,139,250,0.20); color: #ffffff; }
.icon-theme-glass .combo arrow { color: #c4b5fd; }
.icon-theme-glass .menu-item { background-color: transparent; color: #e6e2ff; }
.icon-theme-glass .menu-item:hover { background-color: rgba(167,139,250,0.18); color: #ffffff; }
.icon-theme-glass .menu-item:active { background-color: rgba(103,232,249,0.22); }
.icon-theme-glass .statusbar { background-color: rgba(20,16,42,0.60); border-top: 1px solid rgba(167,139,250,0.18); }
.icon-theme-glass .status-label { color: #c4b5fd; }
.icon-theme-glass .status-right { color: #8b85b8; }
.icon-theme-glass .loading-bar progress { background-color: #67e8f9; box-shadow: 0 0 8px rgba(103,232,249,0.55); }
.icon-theme-glass .entry { background-color: rgba(13,10,32,0.55); border: 1px solid rgba(167,139,250,0.35); color: #f2f0ff; caret-color: #67e8f9; }
.icon-theme-glass .entry:focus { border-color: rgba(103,232,249,0.70); box-shadow: 0 0 0 2px rgba(103,232,249,0.18); }
.icon-theme-glass .btn-primary { background-color: #7c3aed; background-image: linear-gradient(135deg, #8b5cf6, #0891b2); border: 1px solid rgba(167,139,250,0.55); color: #ffffff; box-shadow: 0 0 14px rgba(124,58,237,0.35); }
.icon-theme-glass .btn-primary:hover { background-image: linear-gradient(135deg, #a78bfa, #06b6d4); box-shadow: 0 0 18px rgba(103,232,249,0.35); }
.icon-theme-glass .btn-ghost { background-color: rgba(255,255,255,0.05); border: 1px solid rgba(167,139,250,0.40); color: #e6e2ff; }
.icon-theme-glass .btn-ghost:hover { background-color: rgba(167,139,250,0.18); border-color: rgba(103,232,249,0.55); }
.icon-theme-glass .check check { background-color: rgba(13,10,32,0.55); border: 1px solid rgba(167,139,250,0.45); color: #ffffff; }
.icon-theme-glass .check check:checked { background-color: #7c3aed; border-color: #a78bfa; }
.icon-theme-glass button:focus { box-shadow: 0 0 0 2px rgba(103,232,249,0.45); }
.icon-theme-glass selection { background-color: rgba(124,58,237,0.55); color: #ffffff; }
.icon-theme-glass scrollbar slider { background-color: rgba(167,139,250,0.35); }
.icon-theme-glass scrollbar slider:hover { background-color: rgba(103,232,249,0.50); }
/* Trang chủ dưới glass (thắng sheet home +5 nhờ provider +8) */
.icon-theme-glass .home, .icon-theme-glass .error-box { background-color: transparent; color: #f2f0ff; }
.icon-theme-glass .home .hero-title, .icon-theme-glass .home .ntp-wordmark { color: #ffffff; }
.icon-theme-glass .home .hero-kicker { color: #a5f3fc; }
.icon-theme-glass .home .hero-sub { color: #c4b5fd; }
.icon-theme-glass .home .home-search { background-color: rgba(13,10,32,0.55); border: 1px solid rgba(167,139,250,0.40); color: #f2f0ff; caret-color: #67e8f9; box-shadow: 0 0 18px rgba(124,58,237,0.22); }
.icon-theme-glass .home .home-search:hover { border-color: rgba(103,232,249,0.50); }
.icon-theme-glass .home .home-search:focus { background-color: rgba(13,10,32,0.75); border-color: rgba(103,232,249,0.75); box-shadow: 0 0 0 2px rgba(103,232,249,0.18), 0 0 20px rgba(103,232,249,0.25); }
.icon-theme-glass .home .shortcut-icon { background-color: rgba(255,255,255,0.07); color: #ffffff; box-shadow: inset 0 0 0 1px rgba(167,139,250,0.40); }
.icon-theme-glass .home .shortcut-tile:hover { background-color: rgba(167,139,250,0.14); }
.icon-theme-glass .home .card { background-color: rgba(255,255,255,0.05); border: 1px solid rgba(167,139,250,0.28); box-shadow: 0 8px 24px rgba(0,0,0,0.35); }
.icon-theme-glass .home .btn-primary { background-color: #7c3aed; background-image: linear-gradient(135deg, #8b5cf6, #0891b2); border-color: rgba(167,139,250,0.55); color: #ffffff; }


.icon-theme-glass popover { background-color: rgba(24,18,52,0.97); border: 1px solid rgba(167,139,250,0.40); color: #e6e2ff; box-shadow: 0 6px 18px rgba(0,0,0,0.55), 0 0 12px rgba(124,58,237,0.25); }
.icon-theme-glass popover .menu-item:hover { background-color: rgba(167,139,250,0.20); color: #ffffff; }

"#;
