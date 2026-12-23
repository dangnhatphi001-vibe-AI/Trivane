//! Command palette overlay (Ctrl+K / Ctrl+Shift+P), Chrome-style card
//! floating over the page. Ranking/matching lives in
//! `shadow_core::palette`; this module only snapshots tabs/history/
//! bookmarks, renders [`PaletteItem`] rows and dispatches the chosen
//! [`PaletteAction`] onto the existing tab operations.
//!
//! Opening is instant (no revealer/animation): keyboard-summoned UI must
//! never feel delayed. Only hover paint transitions, like the rest of
//! the chrome stylesheet. The palette CSS is loaded from here instead of
//! `ui/style.rs` so the feature stays in one module.

use std::cell::RefCell;
use std::rc::Weak;

use gtk::prelude::*;
use gtk::{gdk, glib, pango};

use shadow_core::engine::{EngineKind, EnginePreference};
use shadow_core::palette::{
    format_ram, rank_palette, total_ram_bytes, PaletteAction, PaletteBookmark, PaletteHistory,
    PaletteInput, PaletteItem, PaletteItemKind, PaletteOptions, PaletteTab, SplitLayout,
};
use shadow_core::perf::{CHROMIUM_PRIOR_BYTES, SERVO_PRIOR_BYTES, WEBKIT_PRIOR_BYTES};
use shadow_core::shortcuts::Modifiers;
use shadow_core::storage::unix_now;
use shadow_core::tab::{TabId, TabStatus};

use super::{with_app, App, TabMode};
use crate::perf_sampler::AttributionKind;
/// Rows are ~54px; used only to keep the selected row scrolled into view.
const ROW_H: f64 = 54.0;

/// Palette widgets + the snapshot taken when it opened. History/bookmarks
/// are fetched once per open (not per keystroke); tabs are re-snapshotted
/// after pin/close so the list stays truthful while it remains open.
pub(crate) struct PaletteUi {
    root: gtk::EventBox,
    entry: gtk::Entry,
    list: gtk::ListBox,
    scroll: gtk::ScrolledWindow,
    footer: gtk::Label,
    /// Capture-phase GtkEventControllerKey on the window (raw pointer:
    /// the gtk crate's v3_24 feature is off, so it is created via FFI in
    /// `install_global_shortcuts`; the widget owns the controller).
    /// It is the single shortcut dispatch for the whole window, not
    /// just the palette — it lives here because this module created
    /// the controller first for Ctrl+K.
    _key_controller: Option<*mut std::ffi::c_void>,
    wired: bool,
    open: bool,
    items: Vec<PaletteItem>,
    selected: usize,
    tabs: Vec<PaletteTab>,
    history: Vec<PaletteHistory>,
    bookmarks: Vec<PaletteBookmark>,
}

impl PaletteUi {
    pub(super) fn new() -> Self {
        let root = gtk::EventBox::new();
        root.style_context().add_class("palette-backdrop");
        root.set_hexpand(true);
        root.set_vexpand(true);
        root.set_visible(false);
        root.set_no_show_all(true);

        // Card wrapper swallows clicks so only true backdrop clicks close.
        let card_wrap = gtk::EventBox::new();
        card_wrap.set_halign(gtk::Align::Center);
        card_wrap.set_valign(gtk::Align::Start);
        card_wrap.set_margin_top(54);
        let card = gtk::Box::new(gtk::Orientation::Vertical, 0);
        card.style_context().add_class("palette-card");
        card.set_size_request(680, -1);
        card_wrap.add(&card);
        root.add(&card_wrap);

        // ---- search row ----
        let search_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        search_row.style_context().add_class("palette-search");
        let icon = gtk::Label::new(Some("⌕"));
        icon.style_context().add_class("palette-search-icon");
        search_row.pack_start(&icon, false, false, 0);
        let entry = gtk::Entry::new();
        entry.style_context().add_class("palette-entry");
        entry.set_placeholder_text(Some(
            "Tìm tab, lịch sử, dấu trang hoặc gõ lệnh…   ( > lệnh · @ tab )",
        ));
        entry.set_hexpand(true);
        search_row.pack_start(&entry, true, true, 0);
        let esc = gtk::Label::new(Some("Esc"));
        esc.style_context().add_class("palette-kbd");
        search_row.pack_start(&esc, false, false, 0);
        card.pack_start(&search_row, false, false, 0);

        let sep = gtk::Separator::new(gtk::Orientation::Horizontal);
        sep.style_context().add_class("palette-sep");
        card.pack_start(&sep, false, false, 0);

        // ---- results ----
        let list = gtk::ListBox::new();
        list.style_context().add_class("palette-list");
        list.set_selection_mode(gtk::SelectionMode::Single);
        list.set_activate_on_single_click(true);
        let scroll = gtk::ScrolledWindow::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
        scroll.style_context().add_class("palette-scroll");
        scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        scroll.set_propagate_natural_height(true);
        scroll.set_max_content_height(486);
        scroll.add(&list);
        card.pack_start(&scroll, false, false, 0);

        let footer = gtk::Label::new(None);
        footer.style_context().add_class("palette-footer");
        footer.set_xalign(0.0);
        footer.set_ellipsize(pango::EllipsizeMode::End);
        card.pack_start(&footer, false, false, 0);

        // Root stays hidden (no_show_all) until summoned; its children
        // must already be shown so flipping root visibility is instant.
        card_wrap.show_all();

        Self {
            root,
            entry,
            list,
            scroll,
            footer,
            _key_controller: None,
            wired: false,
            open: false,
            items: Vec::new(),
            selected: 0,
            tabs: Vec::new(),
            history: Vec::new(),
            bookmarks: Vec::new(),
        }
    }
}

const PALETTE_CSS: &str = r#"
.palette-backdrop { background-color: rgba(4,6,11,0.55); }
.palette-card {
  background-color: #1e2432;
  border: 1px solid rgba(255,255,255,0.11);
  border-radius: 18px;
  box-shadow: 0 3px 8px rgba(0,0,0,0.55);
  padding: 6px;
}
.palette-search { padding: 8px 10px 8px 16px; }
.palette-search-icon { color: #8ab4f8; font-size: 20px; font-weight: 700; }
.palette-entry {
  background-color: transparent; background-image: none;
  border: none; box-shadow: none;
  color: #eef3ff; font-size: 16px; padding: 4px 2px;
  caret-color: #8ab4f8;
}
.palette-entry placeholder { color: #8b94a7; }
.palette-kbd {
  color: #9aa3b5; font-size: 11px; font-weight: 700;
  border: 1px solid rgba(255,255,255,0.16); border-radius: 6px;
  padding: 2px 7px;
}
.palette-sep { background-color: rgba(255,255,255,0.08); min-height: 1px; margin: 2px 6px; }
.palette-scroll, .palette-scroll viewport { background-color: transparent; border: none; }
.palette-list { background-color: transparent; }
.palette-list row {
  background-color: transparent; border-radius: 12px; padding: 0;
  transition: background-color 45ms ease-out;
}
.palette-list row:hover { background-color: rgba(255,255,255,0.06); }
.palette-list row:selected { background-color: rgba(138,180,248,0.18); }
.palette-list row:selected .palette-title { color: #ffffff; }
.palette-row { padding: 7px 10px 7px 12px; }
.palette-icon {
  color: #a9c4ff; background-color: #232b3e; border-radius: 999px;
  font-size: 14px; font-weight: 700; padding: 6px 0;
}
.palette-icon.command { color: #ffd58a; background-color: #3b3320; }
.palette-icon.bookmark { color: #ffd166; }
.palette-icon.search, .palette-icon.url { color: #7ef0c4; background-color: #143d33; }
.palette-title { color: #e6edff; font-size: 14px; font-weight: 600; }
.palette-sub { color: #8194bd; font-size: 12px; }
.palette-ram { color: #9fb0d4; font-size: 11px; font-weight: 600; }
.palette-state {
  color: #7ef0c4; background-color: #123f35; font-size: 10px;
  font-weight: 700; border-radius: 999px; padding: 2px 8px;
}
.palette-row-btn {
  background-color: transparent; background-image: none;
  border: none; box-shadow: none; color: #9aa0a6;
  font-size: 13px; min-width: 26px; min-height: 26px; padding: 2px;
  border-radius: 999px;
  transition: background-color 45ms ease-out, color 45ms ease-out;
}
.palette-row-btn:hover { color: #ffffff; background-color: rgba(255,255,255,0.14); }
.palette-row-btn:active { background-color: rgba(255,255,255,0.22); transition-duration: 0ms; }
.palette-footer { color: #7f91b7; font-size: 11px; padding: 7px 14px 5px 14px; }
.palette-empty { color: #8b94a7; font-size: 13px; padding: 18px 14px; }
"#;

/// Fallback per-tab RAM when the perf sampler has no fresh number for
/// the tab (no/stale snapshot, tab absent): the core engine prior,
/// labelled as an estimate in the footer. The real figure comes from
/// `App::perf` (`PerfUiCache::tab_sample`, sampled in `tick()`; see
/// `docs/PERF-SAMPLER.md` §8.2) — opening the palette never samples.
fn estimate_ram(mode: TabMode, engine: Option<EngineKind>) -> Option<u64> {
    match mode {
        TabMode::Internal | TabMode::Asleep => None,
        _ => Some(match engine {
            Some(EngineKind::Servo) => SERVO_PRIOR_BYTES,
            Some(EngineKind::WebKit) => WEBKIT_PRIOR_BYTES,
            Some(EngineKind::Chromium) => CHROMIUM_PRIOR_BYTES,
            None => WEBKIT_PRIOR_BYTES,
        }),
    }
}

/// Palette RAM for one tab from a sampler figure: a discarded/internal
/// tab really has no renderer (`None`, like the fallback), every other
/// attribution (measured, shared, pool share, prior) bills its bytes.
/// `None` input = no fresh sample → caller uses [`estimate_ram`].
fn sampled_ram(sample: Option<(AttributionKind, u64)>) -> Option<Option<u64>> {
    sample.map(|(kind, bytes)| match kind {
        AttributionKind::Discarded | AttributionKind::Internal => None,
        _ => Some(bytes),
    })
}

fn kind_icon(kind: PaletteItemKind) -> &'static str {
    match kind {
        PaletteItemKind::Tab => "◧",
        PaletteItemKind::Bookmark => "★",
        PaletteItemKind::History => "◷",
        PaletteItemKind::Command => "⌘",
        PaletteItemKind::Url => "↗",
        PaletteItemKind::Search => "⌕",
    }
}

impl App {
    /// Build the overlay, load its CSS, wire signals and the capture-phase
    /// global-shortcut controller (palette chords + the single registry
    /// dispatch in `input.rs`). Capture phase is required: the Servo/CEF
    /// viewport consumes every Ctrl+combo before the window's
    /// bubble-phase handler would see it.
    pub(super) fn build_palette(
        &mut self,
        weak: &Weak<RefCell<App>>,
        window: &gtk::Window,
    ) -> gtk::EventBox {
        if !self.palette.wired {
            self.palette.wired = true;
            if let Some(screen) = gdk::Screen::default() {
                let provider = gtk::CssProvider::new();
                let _ = provider.load_from_data(PALETTE_CSS.as_bytes());
                gtk::StyleContext::add_provider_for_screen(
                    &screen,
                    &provider,
                    gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 10,
                );
            }
            self.wire_palette(weak);
        }
        self.palette._key_controller = Some(install_global_shortcuts(window, weak.clone()));
        self.palette.root.clone()
    }

    fn wire_palette(&mut self, weak: &Weak<RefCell<App>>) {
        // Backdrop click closes; the card wrapper stops its own clicks.
        {
            let w = weak.clone();
            self.palette.root.connect_button_press_event(move |_, _| {
                with_app(&w, |app| app.close_palette());
                glib::Propagation::Stop
            });
            if let Some(card_wrap) = self.palette.root.child() {
                card_wrap.connect_button_press_event(|_, _| glib::Propagation::Stop);
            }
        }
        // Typing re-ranks. `try_borrow` inside with_app makes the
        // programmatic set_text in open_palette a no-op here (it re-ranks
        // explicitly), so there is no double render.
        {
            let w = weak.clone();
            self.palette.entry.connect_changed(move |_| {
                with_app(&w, |app| {
                    if app.palette.open {
                        app.palette.selected = 0;
                        app.rerank_palette();
                    }
                });
            });
        }
        // Engine focus retries (Servo/CEF/WebKit) only respect the
        // address entry, so a load finishing under an open palette would
        // steal typing into the page. While the palette is open, its
        // entry always wins focus back.
        {
            let w = weak.clone();
            self.palette.entry.connect_focus_out_event(move |_, _| {
                let w2 = w.clone();
                glib::idle_add_local_once(move || {
                    with_app(&w2, |app| {
                        if app.palette.open && !app.palette.entry.has_focus() {
                            app.palette.entry.grab_focus();
                        }
                    });
                });
                glib::Propagation::Proceed
            });
        }
        {
            let w = weak.clone();
            self.palette.entry.connect_key_press_event(move |_, ev| {
                let name = ev
                    .keyval()
                    .name()
                    .map(|n| n.to_ascii_lowercase())
                    .unwrap_or_default();
                let ctrl = ev.state().contains(gdk::ModifierType::CONTROL_MASK);
                let handled = with_app(&w, |app| match name.as_str() {
                    "escape" => {
                        app.close_palette();
                        true
                    }
                    "down" | "tab" => {
                        app.move_palette_selection(1);
                        true
                    }
                    "up" | "iso_left_tab" => {
                        app.move_palette_selection(-1);
                        true
                    }
                    "page_down" => {
                        app.move_palette_selection(8);
                        true
                    }
                    "page_up" => {
                        app.move_palette_selection(-8);
                        true
                    }
                    "n" if ctrl => {
                        app.move_palette_selection(1);
                        true
                    }
                    "p" if ctrl => {
                        app.move_palette_selection(-1);
                        true
                    }
                    "return" | "kp_enter" => {
                        app.activate_palette_selection();
                        true
                    }
                    _ => false,
                })
                .unwrap_or(false);
                if handled {
                    glib::Propagation::Stop
                } else {
                    glib::Propagation::Proceed
                }
            });
        }
        {
            let w = weak.clone();
            self.palette.list.connect_row_activated(move |_, row| {
                let idx = row.index();
                if idx >= 0 {
                    with_app(&w, |app| app.activate_palette_index(idx as usize));
                }
            });
        }
        {
            let w = weak.clone();
            self.palette.list.connect_row_selected(move |_, row| {
                if let Some(row) = row {
                    let idx = row.index();
                    if idx >= 0 {
                        with_app(&w, |app| {
                            if (idx as usize) < app.palette.items.len() {
                                app.palette.selected = idx as usize;
                            }
                        });
                    }
                }
            });
        }
    }

    pub(super) fn toggle_palette(&mut self, commands: bool) {
        if self.palette.open {
            // Ctrl+Shift+P while open in plain mode switches to commands
            // instead of closing; anything else toggles shut.
            let query = self.palette.entry.text().to_string();
            if commands && !query.trim_start().starts_with('>') {
                self.palette.entry.set_text("> ");
                self.palette.entry.set_position(-1);
                self.palette.selected = 0;
                self.rerank_palette();
                return;
            }
            self.close_palette();
        } else {
            self.open_palette(if commands { "> " } else { "" });
        }
    }

    fn open_palette(&mut self, initial_query: &str) {
        self.palette.history = self
            .history(None)
            .iter()
            .map(PaletteHistory::from)
            .collect();
        self.palette.bookmarks = self
            .bookmarks(None)
            .iter()
            .map(PaletteBookmark::from)
            .collect();
        self.snapshot_palette_tabs();
        self.palette.open = true;
        self.palette.selected = 0;
        self.palette.entry.set_text(initial_query);
        self.rerank_palette();
        // Instant show, no animation; entry takes focus immediately.
        self.palette.root.set_visible(true);
        self.palette.entry.grab_focus();
        self.palette.entry.set_position(-1);
    }

    fn close_palette(&mut self) {
        if !self.palette.open {
            return;
        }
        self.palette.open = false;
        self.palette.root.set_visible(false);
        if let Some(id) = self.tabs.active_id() {
            self.focus_page_of(id);
        }
    }

    fn snapshot_palette_tabs(&mut self) {
        let states: Vec<_> = self.tabs.tabs().to_vec();
        let now = std::time::Instant::now();
        self.palette.tabs = states
            .iter()
            .map(|state| {
                let ui = self.tab_uis.get(&state.id);
                let mode = ui.map(|t| t.mode).unwrap_or(TabMode::Internal);
                let engine = ui.and_then(|t| t.active_engine).or(match mode {
                    TabMode::WebKit => Some(EngineKind::WebKit),
                    TabMode::Servo => Some(EngineKind::Servo),
                    TabMode::Cef => Some(EngineKind::Chromium),
                    _ => None,
                });
                // Real per-tab RAM from the sampler when a fresh
                // snapshot covers this tab; labelled prior otherwise.
                let ram = sampled_ram(
                    self.perf
                        .tab_sample(state.id, now)
                        .map(|s| (s.attribution, s.bytes())),
                )
                .unwrap_or_else(|| estimate_ram(mode, engine));
                let mut tab = PaletteTab::from_tab_state(state, engine, ram);
                if let Some(ui) = ui {
                    if !ui.title.trim().is_empty() {
                        tab.title = ui.title.clone();
                    }
                    if !ui.url.trim().is_empty() {
                        tab.url = ui.url.clone();
                    }
                }
                if mode == TabMode::Asleep {
                    tab.status = TabStatus::Asleep;
                    tab.ram_bytes = None;
                }
                tab
            })
            .collect();
    }

    fn rerank_palette(&mut self) {
        let query = self.palette.entry.text().to_string();
        let rank = |q: &str| {
            rank_palette(&PaletteInput {
                query: q,
                tabs: &self.palette.tabs,
                history: &self.palette.history,
                bookmarks: &self.palette.bookmarks,
                active_tab: self.tabs.active_id(),
                now: unix_now(),
                options: PaletteOptions::default(),
            })
        };
        self.palette.items = if query.trim() == ">" {
            // Bare ">" (Ctrl+Shift+P landing): core ranking treats the
            // empty command query as switcher mode and returns only
            // "new tab", so merge the full command catalog from a few
            // scoped queries, deduped by action, in menu order.
            let mut merged: Vec<PaletteItem> = Vec::new();
            for q in [
                "> mo tab",
                "> dong tab",
                "> ghim",
                "> doi nhan",
                "> chia doi",
            ] {
                for item in rank(q) {
                    if !merged.iter().any(|i| i.action == item.action) {
                        merged.push(item);
                    }
                }
            }
            merged
        } else {
            rank(&query)
        };
        if self.palette.selected >= self.palette.items.len() {
            self.palette.selected = self.palette.items.len().saturating_sub(1);
        }
        self.render_palette();
    }

    fn render_palette(&mut self) {
        let list = self.palette.list.clone();
        for child in list.children() {
            list.remove(&child);
        }
        if self.palette.items.is_empty() {
            let label = gtk::Label::new(Some(
                "Không có kết quả — thử bỏ tiền tố > / @ hoặc gõ từ khoá khác",
            ));
            label.style_context().add_class("palette-empty");
            label.set_xalign(0.0);
            let row = gtk::ListBoxRow::new();
            row.set_activatable(false);
            row.set_selectable(false);
            row.add(&label);
            list.add(&row);
        }
        let weak = self.me.clone();
        let items = self.palette.items.clone();
        for item in &items {
            list.add(&self.palette_row(item, &weak));
        }
        list.show_all();
        if let Some(row) = list.row_at_index(self.palette.selected as i32) {
            if !self.palette.items.is_empty() {
                list.select_row(Some(&row));
            }
        }
        // Keep the keyboard selection in view without stealing focus
        // from the entry.
        let adj = self.palette.scroll.vadjustment();
        {
            let top = self.palette.selected as f64 * ROW_H;
            let page = adj.page_size();
            if page > 0.0 {
                if top < adj.value() {
                    adj.set_value(top);
                } else if top + ROW_H > adj.value() + page {
                    adj.set_value(top + ROW_H - page);
                }
            }
        }
        let total = format_ram(Some(total_ram_bytes(&self.palette.tabs)))
            .unwrap_or_else(|| "0 MB".to_string());
        self.palette.footer.set_text(&format!(
            "{} tab · ~{} RAM (đo/ước tính theo tab)   ·   ↑↓ chọn · Enter mở · > lệnh · @ tab",
            self.palette.tabs.len(),
            total
        ));
    }

    fn palette_row(&self, item: &PaletteItem, weak: &Weak<RefCell<App>>) -> gtk::ListBoxRow {
        let row_box = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        row_box.style_context().add_class("palette-row");

        let icon = gtk::Label::new(Some(kind_icon(item.kind)));
        icon.style_context().add_class("palette-icon");
        icon.style_context().add_class(item.kind.as_str());
        icon.set_size_request(32, 32);
        icon.set_valign(gtk::Align::Center);
        row_box.pack_start(&icon, false, false, 0);

        let texts = gtk::Box::new(gtk::Orientation::Vertical, 1);
        texts.set_valign(gtk::Align::Center);
        let title = gtk::Label::new(Some(&item.title));
        title.style_context().add_class("palette-title");
        title.set_xalign(0.0);
        title.set_ellipsize(pango::EllipsizeMode::End);
        title.set_max_width_chars(58);
        texts.pack_start(&title, false, false, 0);
        if !item.subtitle.is_empty() {
            let sub = gtk::Label::new(Some(&item.subtitle));
            sub.style_context().add_class("palette-sub");
            sub.set_xalign(0.0);
            sub.set_ellipsize(pango::EllipsizeMode::End);
            sub.set_max_width_chars(72);
            texts.pack_start(&sub, false, false, 0);
        }
        row_box.pack_start(&texts, true, true, 0);

        if item.pinned {
            let pin = gtk::Label::new(Some("Đã ghim"));
            pin.style_context().add_class("palette-state");
            pin.set_valign(gtk::Align::Center);
            row_box.pack_start(&pin, false, false, 0);
        }
        if item.is_active {
            let active = gtk::Label::new(Some("Đang mở"));
            active.style_context().add_class("palette-state");
            active.set_valign(gtk::Align::Center);
            row_box.pack_start(&active, false, false, 0);
        }
        if let Some(badge) = item.badge {
            let label = gtk::Label::new(Some(badge.label()));
            label.style_context().add_class("tab-badge");
            label.style_context().add_class(badge.as_str());
            label.set_valign(gtk::Align::Center);
            row_box.pack_start(&label, false, false, 0);
        }
        if let Some(ram) = item.ram_label() {
            let label = gtk::Label::new(Some(&format!("~{ram}")));
            label.style_context().add_class("palette-ram");
            label.set_valign(gtk::Align::Center);
            label.set_tooltip_text(Some("RAM đo/ước tính theo tab — hover tab để xem nguồn số"));
            row_box.pack_start(&label, false, false, 0);
        }

        // Per-tab quick actions from the core's secondary_actions:
        // pin/unpin and close without leaving the palette.
        if item.kind == PaletteItemKind::Tab {
            if let Some(tab_id) = item.tab_id {
                let pin_btn = gtk::Button::with_label(if item.pinned { "⚲" } else { "📌" });
                pin_btn.style_context().add_class("palette-row-btn");
                pin_btn.set_can_focus(false);
                pin_btn.set_valign(gtk::Align::Center);
                pin_btn.set_tooltip_text(Some(if item.pinned {
                    "Bỏ ghim tab"
                } else {
                    "Ghim tab"
                }));
                {
                    let w = weak.clone();
                    pin_btn.connect_clicked(move |_| {
                        with_app(&w, |app| {
                            app.dispatch_palette_action(PaletteAction::TogglePin { tab_id }, false)
                        });
                    });
                }
                row_box.pack_start(&pin_btn, false, false, 0);

                let close_btn = gtk::Button::with_label("✕");
                close_btn.style_context().add_class("palette-row-btn");
                close_btn.set_can_focus(false);
                close_btn.set_valign(gtk::Align::Center);
                close_btn.set_tooltip_text(Some("Đóng tab"));
                {
                    let w = weak.clone();
                    close_btn.connect_clicked(move |_| {
                        with_app(&w, |app| {
                            app.dispatch_palette_action(PaletteAction::CloseTab { tab_id }, false)
                        });
                    });
                }
                row_box.pack_start(&close_btn, false, false, 0);
            }
        }

        let row = gtk::ListBoxRow::new();
        row.add(&row_box);
        row
    }

    fn move_palette_selection(&mut self, delta: i32) {
        let len = self.palette.items.len();
        if len == 0 {
            return;
        }
        let next = (self.palette.selected as i32 + delta).clamp(0, len as i32 - 1);
        self.palette.selected = next as usize;
        // Re-render is overkill; just move the GTK selection + scroll.
        if let Some(row) = self.palette.list.row_at_index(next) {
            self.palette.list.select_row(Some(&row));
        }
        let adj = self.palette.scroll.vadjustment();
        {
            let top = next as f64 * ROW_H;
            let page = adj.page_size();
            if page > 0.0 {
                if top < adj.value() {
                    adj.set_value(top);
                } else if top + ROW_H > adj.value() + page {
                    adj.set_value(top + ROW_H - page);
                }
            }
        }
    }

    fn activate_palette_selection(&mut self) {
        let idx = self.palette.selected;
        self.activate_palette_index(idx);
    }

    fn activate_palette_index(&mut self, idx: usize) {
        let Some(item) = self.palette.items.get(idx).cloned() else {
            return;
        };
        self.dispatch_palette_action(item.action, true);
    }

    /// Perform one palette action. `close_first` is true for Enter/click
    /// on a row (palette dismisses, then the effect lands); false for the
    /// per-row pin/close buttons, which refresh the list in place.
    /// Hide the palette without moving focus (the action that follows
    /// decides where focus lands; `close_palette` is the Esc/backdrop
    /// path that hands focus back to the page).
    fn hide_palette(&mut self) {
        self.palette.open = false;
        self.palette.root.set_visible(false);
    }

    fn dispatch_palette_action(&mut self, action: PaletteAction, close_first: bool) {
        if close_first {
            self.hide_palette();
        }
        match action {
            PaletteAction::SwitchToTab { tab_id } => self.select_tab(tab_id),
            PaletteAction::OpenUrl { url } => {
                self.perform(super::Action::OpenUrl { url, new_tab: true })
            }
            PaletteAction::SearchWeb { url, .. } => {
                self.perform(super::Action::OpenUrl { url, new_tab: true })
            }
            PaletteAction::NewTab => self.open_new_tab("shadow://home".to_string(), true),
            PaletteAction::CloseTab { tab_id } => {
                self.close_tab(tab_id);
                if !close_first {
                    self.refresh_palette_in_place();
                }
            }
            PaletteAction::TogglePin { tab_id } => {
                let pinned = self.tabs.get(tab_id).map(|t| !t.pinned).unwrap_or(true);
                self.tabs.set_pinned(tab_id, pinned);
                self.session_dirty = true;
                self.save_session();
                self.sync_chrome();
                self.toast(if pinned {
                    "Đã ghim tab"
                } else {
                    "Đã bỏ ghim tab"
                });
                if !close_first {
                    self.refresh_palette_in_place();
                }
            }
            PaletteAction::SwitchEngine { tab_id, engine } => {
                self.palette_switch_engine(tab_id, engine)
            }
            PaletteAction::SplitTab { tab_id, layout } => self.palette_split_tab(tab_id, layout),
        }
    }

    /// Palette split command, dispatched onto the real split UI in
    /// `tabs.rs`: the active tab toggles the split (creating a partner
    /// when none is eligible, dissolving an open split), any other tab
    /// becomes the partner pane beside the active tab. The split UI
    /// only renders side-by-side panes, so a stacked request still
    /// splits but says so instead of silently pretending.
    fn palette_split_tab(&mut self, tab_id: TabId, layout: SplitLayout) {
        if !self.tab_uis.contains_key(&tab_id) {
            self.toast("Tab không còn tồn tại");
            return;
        }
        let had_split = self.visible_split().is_some();
        if self.tabs.active_id() == Some(tab_id) {
            self.toggle_split();
        } else {
            self.split_with_tab(tab_id);
        }
        if layout == SplitLayout::Stacked && !had_split && self.visible_split().is_some() {
            self.toast(
                "Đã chia đôi cạnh nhau — layout trên/dưới chưa có trong bản này, \
                 Ctrl+Alt+S để đóng split",
            );
        }
    }

    fn refresh_palette_in_place(&mut self) {
        self.snapshot_palette_tabs();
        self.rerank_palette();
        self.palette.entry.grab_focus();
    }

    fn palette_switch_engine(&mut self, tab_id: TabId, engine: EngineKind) {
        let pref = EnginePreference::from_engine(Some(engine));
        let mode = self.tab_uis.get(&tab_id).map(|t| t.mode);
        match mode {
            // Sleeping/internal: remember the preference; wake/navigation
            // picks it up, no double load.
            Some(TabMode::Asleep) | Some(TabMode::Internal) => {
                if let Some(tab) = self.tab_uis.get_mut(&tab_id) {
                    tab.preference = pref;
                }
                if self.tabs.active_id() == Some(tab_id) {
                    self.sync_chrome();
                }
                self.toast(format!(
                    "Nhân cho tab này: {} (áp dụng khi mở trang web)",
                    engine.display_name()
                ));
            }
            Some(_) => {
                if self.tabs.active_id() != Some(tab_id) {
                    self.select_tab(tab_id);
                }
                // set_preference no-ops when the preference is unchanged
                // even if a fallback engine is actually rendering; force
                // the reload in that case so the command always lands.
                let same_pref = self
                    .tab_uis
                    .get(&tab_id)
                    .is_some_and(|t| t.preference == pref);
                if same_pref {
                    self.retry_tab(tab_id);
                } else {
                    self.set_preference(pref);
                }
            }
            None => {}
        }
    }
}

// ---------------------------------------------------------------------------
// Capture-phase shortcut installation via FFI — the ONE dispatch for
// every focus and every engine (UX audit P0, docs/UX-FIRST-USE-AUDIT.md
// mục 1).
//
// `gtk::EventControllerKey` needs the gtk crate's `v3_24` feature, which
// this workspace does not enable; the symbols themselves are in every
// GTK >= 3.24 runtime. Capture phase matters: the Servo/CEF viewport
// consumes all Ctrl+combos in its bubble-phase handler and the WebKit
// view keeps focus natively, so a window key-press handler or an accel
// group would never see Ctrl+J / F11 / Ctrl+Alt+S while a page has
// focus — while the registry-only page handlers never saw Ctrl+D / Esc
// / Alt+Home from chrome/omnibox focus. This controller runs before
// the focused widget in all of those cases and asks
// `App::dispatch_global_shortcut` (input.rs) to consult the single
// `shadow_core::shortcuts` registry with the current focus context.
//
// Claimed here by name, before the registry: the two palette chords
// (Ctrl+K plain / Ctrl+Shift+P commands — the distinction is a
// property of the chord) and Ctrl+Shift+T (reopen closed tab, claimed
// even when `App` cannot be borrowed so it can never degrade into
// Ctrl+T in a fallback handler). While the palette is open nothing
// else is claimed, so its typing/selection keys are never stolen.
// Everything the dispatch declines propagates untouched to the focused
// widget/page (typing, editing chords, omnibox Escape/Alt+Enter,
// bound-but-unimplemented Ctrl+P/U, …); the viewport/WebKit/window
// bubble handlers remain only as fallback for borrow re-entry.
// ---------------------------------------------------------------------------

type CaptureKeyFn = Box<dyn Fn(u32, gdk::ModifierType) -> bool>;

extern "C" {
    fn gtk_event_controller_key_new(widget: *mut std::ffi::c_void) -> *mut std::ffi::c_void;
    fn gtk_event_controller_set_propagation_phase(controller: *mut std::ffi::c_void, phase: i32);
    fn g_signal_connect_data(
        instance: *mut std::ffi::c_void,
        detailed_signal: *const std::ffi::c_char,
        handler: Option<
            extern "C" fn(*mut std::ffi::c_void, u32, u32, u32, *mut std::ffi::c_void) -> i32,
        >,
        data: *mut std::ffi::c_void,
        destroy_data: Option<extern "C" fn(*mut std::ffi::c_void)>,
        connect_flags: i32,
    ) -> u64;
}

extern "C" fn capture_key_trampoline(
    _controller: *mut std::ffi::c_void,
    keyval: u32,
    _keycode: u32,
    state: u32,
    data: *mut std::ffi::c_void,
) -> i32 {
    // SAFETY: `data` is the Box<CaptureKeyFn> leaked in
    // install_global_shortcuts and freed by capture_key_destroy when
    // the controller is finalized; GTK calls this only on the main
    // thread while the controller lives.
    let f = unsafe { &*(data as *const CaptureKeyFn) };
    let handled = f(keyval, gdk::ModifierType::from_bits_truncate(state));
    i32::from(handled)
}

extern "C" fn capture_key_destroy(data: *mut std::ffi::c_void) {
    // SAFETY: paired with Box::into_raw in install_global_shortcuts.
    unsafe { drop(Box::from_raw(data as *mut CaptureKeyFn)) };
}

fn install_global_shortcuts(
    window: &gtk::Window,
    weak: Weak<RefCell<App>>,
) -> *mut std::ffi::c_void {
    use glib::translate::ToGlibPtr;
    let handler: CaptureKeyFn = Box::new(move |keyval, state| {
        let modifiers = Modifiers::new(
            state.contains(gdk::ModifierType::CONTROL_MASK),
            state.contains(gdk::ModifierType::MOD1_MASK),
            state.contains(gdk::ModifierType::SHIFT_MASK),
            state.contains(gdk::ModifierType::SUPER_MASK)
                || state.contains(gdk::ModifierType::META_MASK),
        );
        // Original-case GDK name ("F11", "Left", "J"): the registry
        // normalizes case/shift itself, and lowercasing here would
        // break names like "ISO_Left_Tab" / "KP_Add".
        let name = gdk::keys::Key::from(keyval)
            .name()
            .map(|n| n.to_string())
            .unwrap_or_default();
        // Palette chords first, claimed by name (see block comment).
        // Exact modifiers: Ctrl+Alt+K etc. are not palette chords.
        if modifiers == Modifiers::CTRL && name.eq_ignore_ascii_case("k") {
            with_app(&weak, |app| app.toggle_palette(false));
            return true;
        }
        if modifiers == Modifiers::CTRL_SHIFT && name.eq_ignore_ascii_case("p") {
            with_app(&weak, |app| app.toggle_palette(true));
            return true;
        }
        // Claimed unconditionally (even if `with_app` cannot borrow
        // during signal re-entry): letting it propagate could reach a
        // fallback handler and degrade into Ctrl+T.
        if modifiers == Modifiers::CTRL_SHIFT && name.eq_ignore_ascii_case("t") {
            with_app(&weak, |app| {
                app.hide_palette();
                app.reopen_closed_tab();
            });
            return true;
        }
        // Everything else: the single registry dispatch, except while
        // the palette is open — its entry owns typing, Escape, arrows
        // and Ctrl+N/P selection. `None` (App already borrowed) also
        // declines, leaving the key to the bubble-phase fallbacks.
        with_app(&weak, |app| {
            if app.palette.open {
                false
            } else {
                app.dispatch_global_shortcut(&name, modifiers)
            }
        })
        .unwrap_or(false)
    });
    // SAFETY: window is a live GtkWidget; the controller is owned by the
    // widget once created for it, and the boxed handler is freed by the
    // destroy notify when the signal connection is torn down.
    unsafe {
        let widget_ptr: *mut gtk::ffi::GtkWindow = window.to_glib_none().0;
        let controller = gtk_event_controller_key_new(widget_ptr as *mut std::ffi::c_void);
        // GTK_PHASE_CAPTURE = 1.
        gtk_event_controller_set_propagation_phase(controller, 1);
        g_signal_connect_data(
            controller,
            b"key-pressed\0".as_ptr() as *const std::ffi::c_char,
            Some(capture_key_trampoline),
            Box::into_raw(Box::new(handler)) as *mut std::ffi::c_void,
            Some(capture_key_destroy),
            0,
        );
        controller
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sampled_ram_bills_measured_and_pool_but_not_zero_tabs() {
        // Measured / pool-share bytes reach the palette as-is.
        assert_eq!(
            sampled_ram(Some((AttributionKind::MeasuredRenderer, 163))),
            Some(Some(163))
        );
        assert_eq!(
            sampled_ram(Some((AttributionKind::EnginePoolShare, 210))),
            Some(Some(210))
        );
        assert_eq!(
            sampled_ram(Some((AttributionKind::Prior, 160))),
            Some(Some(160))
        );
        // Discarded/internal: really no renderer, shown as no figure.
        assert_eq!(
            sampled_ram(Some((AttributionKind::Discarded, 0))),
            Some(None)
        );
        assert_eq!(
            sampled_ram(Some((AttributionKind::Internal, 0))),
            Some(None)
        );
        // No fresh sample: outer None tells the caller to fall back.
        assert_eq!(sampled_ram(None), None);
    }

    #[test]
    fn estimate_ram_fallback_uses_core_priors() {
        assert_eq!(
            estimate_ram(TabMode::Cef, Some(EngineKind::Chromium)),
            Some(CHROMIUM_PRIOR_BYTES)
        );
        assert_eq!(
            estimate_ram(TabMode::Servo, Some(EngineKind::Servo)),
            Some(SERVO_PRIOR_BYTES)
        );
        assert_eq!(
            estimate_ram(TabMode::Asleep, Some(EngineKind::Chromium)),
            None
        );
        assert_eq!(estimate_ram(TabMode::Internal, None), None);
    }
}
