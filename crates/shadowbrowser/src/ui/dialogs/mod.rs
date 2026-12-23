//! Modal dialogs: Chrome import, settings, environment check, data lists
//! and the downloads panel.

pub mod customize;
pub mod data;
mod doctor;
mod downloads;
mod import;
mod settings;

pub use customize::show_customize;
pub use doctor::show_doctor;
pub use downloads::show_downloads;
pub use import::show_import;
pub use settings::show_settings;

use gtk::prelude::*;
use gtk::{pango, Align};

/// Create a modal dialog consistent with the browser's dark theme.
pub(crate) fn make_dialog(
    parent: &gtk::Window,
    title: &str,
    width: i32,
    height: i32,
    buttons: &[(&str, gtk::ResponseType)],
) -> gtk::Dialog {
    let dialog = gtk::Dialog::with_buttons(
        Some(title),
        Some(parent),
        gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
        buttons,
    );
    dialog.set_default_size(width, height);
    dialog.set_modal(true);
    dialog.set_position(gtk::WindowPosition::CenterOnParent);
    dialog
}

/// Styled vertical container inside a dialog's content area.
pub(crate) fn dialog_body(dialog: &gtk::Dialog) -> gtk::Box {
    let area = dialog.content_area();
    area.style_context().add_class("dialog-body");
    area.set_spacing(10);
    area.set_margin_top(16);
    area.set_margin_bottom(14);
    area.set_margin_start(18);
    area.set_margin_end(18);
    area
}

pub(crate) fn dialog_title(text: &str) -> gtk::Label {
    let lbl = gtk::Label::new(Some(text));
    lbl.style_context().add_class("dialog-title");
    lbl.set_xalign(0.0);
    lbl.set_line_wrap(true);
    lbl.set_line_wrap_mode(pango::WrapMode::WordChar);
    lbl
}

pub(crate) fn dialog_sub(text: &str) -> gtk::Label {
    let lbl = gtk::Label::new(Some(text));
    lbl.style_context().add_class("dialog-sub");
    lbl.set_xalign(0.0);
    lbl.set_line_wrap(true);
    lbl.set_line_wrap_mode(pango::WrapMode::WordChar);
    lbl.set_max_width_chars(80);
    lbl
}

pub(crate) fn field_label(text: &str) -> gtk::Label {
    let lbl = gtk::Label::new(Some(text));
    lbl.style_context().add_class("field-label");
    lbl.set_xalign(0.0);
    lbl
}

pub(crate) fn muted(text: &str) -> gtk::Label {
    let lbl = gtk::Label::new(Some(text));
    lbl.style_context().add_class("muted");
    lbl.set_xalign(0.0);
    lbl.set_line_wrap(true);
    lbl.set_line_wrap_mode(pango::WrapMode::WordChar);
    lbl.set_max_width_chars(80);
    lbl
}

pub(crate) fn warn(text: &str) -> gtk::Label {
    let lbl = gtk::Label::new(Some(text));
    lbl.style_context().add_class("warn-text");
    lbl.set_xalign(0.0);
    lbl.set_line_wrap(true);
    lbl.set_line_wrap_mode(pango::WrapMode::WordChar);
    lbl.set_max_width_chars(80);
    lbl
}

pub(crate) fn styled_button(label: &str, class: &str) -> gtk::Button {
    let btn = gtk::Button::with_label(label);
    btn.style_context().add_class(class);
    btn.set_valign(Align::Center);
    btn
}

pub(crate) fn scrolled_list() -> (gtk::ScrolledWindow, gtk::Box) {
    let scroll = gtk::ScrolledWindow::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
    scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroll.set_hexpand(true);
    scroll.set_vexpand(true);
    scroll.set_min_content_height(240);
    scroll.style_context().add_class("list-frame");
    let list = gtk::Box::new(gtk::Orientation::Vertical, 4);
    list.set_margin_top(8);
    list.set_margin_bottom(8);
    list.set_margin_start(8);
    list.set_margin_end(8);
    scroll.add(&list);
    (scroll, list)
}

pub(crate) fn row_box() -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    row.set_margin_top(4);
    row.set_margin_bottom(4);
    row
}

pub(crate) fn row_text(title: &str, sub: &str) -> gtk::Box {
    let col = gtk::Box::new(gtk::Orientation::Vertical, 2);
    col.set_hexpand(true);
    let title_lbl = gtk::Label::new(Some(title));
    title_lbl.style_context().add_class("row-title");
    title_lbl.set_xalign(0.0);
    title_lbl.set_ellipsize(pango::EllipsizeMode::End);
    title_lbl.set_max_width_chars(70);
    let sub_lbl = gtk::Label::new(Some(sub));
    sub_lbl.style_context().add_class("row-sub");
    sub_lbl.set_xalign(0.0);
    sub_lbl.set_ellipsize(pango::EllipsizeMode::Middle);
    sub_lbl.set_max_width_chars(80);
    col.pack_start(&title_lbl, false, false, 0);
    col.pack_start(&sub_lbl, false, false, 0);
    col
}
