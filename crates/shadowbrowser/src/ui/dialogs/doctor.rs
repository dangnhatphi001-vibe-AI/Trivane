//! Environment check dialog (same checks as `shadowbrowser doctor`).

use gtk::prelude::*;
use gtk::Align;

use crate::doctor::Check;

use super::{dialog_body, dialog_sub, dialog_title, make_dialog, row_box, row_text, scrolled_list};

pub fn show_doctor(parent: &gtk::Window, checks: &[Check]) {
    let dialog = make_dialog(
        parent,
        "Kiểm tra môi trường",
        780,
        600,
        &[("Đóng", gtk::ResponseType::Close)],
    );
    let body = dialog_body(&dialog);
    body.pack_start(
        &dialog_title("Kiểm tra môi trường Trivane"),
        false,
        false,
        0,
    );
    body.pack_start(
        &dialog_sub("Cùng danh sách với lệnh `shadowbrowser doctor`. Nhân nào thiếu sẽ bị bỏ qua khi chọn nhân. Mục GPU là chẩn đoán kiểu chrome://gpu (renderer/Mesa/Vulkan/VA-API thật của hệ thống); route shadow://gpu chưa nối nên tạm xem tại đây."),
        false,
        false,
        0,
    );

    let (scroll, list) = scrolled_list();
    let mut gpu_section_started = false;
    for check in checks {
        if check.name.starts_with("GPU ·") && !gpu_section_started {
            gpu_section_started = true;
            list.pack_start(
                &dialog_title("GPU — chẩn đoán đồ hoạ (shadow://gpu)"),
                false,
                false,
                6,
            );
        }
        let row = row_box();
        let pill = gtk::Label::new(Some(if check.ok { "OK" } else { "THIẾU" }));
        pill.style_context().add_class("pill");
        pill.style_context()
            .add_class(if check.ok { "ok" } else { "missing" });
        pill.set_valign(Align::Start);
        pill.set_size_request(62, -1);
        row.pack_start(&pill, false, false, 0);
        row.pack_start(&row_text(&check.name, &check.detail), true, true, 0);
        list.pack_start(&row, false, false, 0);
    }
    list.show_all();
    body.pack_start(&scroll, true, true, 0);
    body.show_all();

    dialog.run();
    dialog.close();
}
