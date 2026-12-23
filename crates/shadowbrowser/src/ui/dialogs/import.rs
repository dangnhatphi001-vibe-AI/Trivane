//! Opt-in Chrome import dialog.

use std::cell::RefCell;
use std::rc::{Rc, Weak};

use gtk::prelude::*;

use shadow_core::chrome_import::ImportOptions;

use super::{dialog_body, dialog_sub, dialog_title, field_label, make_dialog, muted, warn};
use crate::ui::app::{send, Action, App};

/// Consent is bound to the exact selection: the label always names the
/// categories and profile that would be read, and any change to either
/// resets the consent checkbox (see `show_import`).
fn consent_label(profile: &str, options: &ImportOptions) -> String {
    let mut categories = Vec::new();
    if options.bookmarks {
        categories.push("dấu trang");
    }
    if options.history {
        categories.push("lịch sử");
    }
    if options.passwords {
        categories.push("mật khẩu");
    }
    let categories = if categories.is_empty() {
        "chưa chọn mục nào".to_string()
    } else {
        categories.join(", ")
    };
    let profile = profile.trim();
    let profile = if profile.is_empty() {
        "hồ sơ Chrome ở trên".to_string()
    } else if profile.chars().count() > 60 {
        let head: String = profile.chars().take(28).collect();
        let tail: String = profile.chars().skip(profile.chars().count() - 28).collect();
        format!("{head}…{tail}")
    } else {
        profile.to_string()
    };
    format!("Tôi đồng ý cho Trivane đọc {categories} từ {profile}")
}

/// The Accept button needs a category, consent for the current selection,
/// a profile, and no import already running.
fn accept_enabled(options: &ImportOptions, consent: bool, profile: &str, running: bool) -> bool {
    options.any() && consent && !profile.trim().is_empty() && !running
}

pub fn show_import(
    weak: &Weak<RefCell<App>>,
    parent: &gtk::Window,
    profile_default: &str,
    running: bool,
) {
    let dialog = make_dialog(
        parent,
        "Nhập dữ liệu từ Chrome",
        640,
        560,
        &[
            ("Huỷ", gtk::ResponseType::Cancel),
            ("Nhập", gtk::ResponseType::Accept),
        ],
    );
    if let Some(btn) = dialog.widget_for_response(gtk::ResponseType::Accept) {
        btn.style_context().add_class("btn-primary");
    }

    let body = dialog_body(&dialog);
    body.pack_start(
        &dialog_title("Nhập dấu trang, lịch sử và mật khẩu từ Chrome"),
        false,
        false,
        0,
    );
    body.pack_start(
        &dialog_sub(
            "Chỉ đọc khi bạn chủ động chọn. Trivane sao chép tệp Chrome ra thư mục tạm rồi mới đọc; \
             không sửa dữ liệu Chrome và không tự động chạy khi khởi động.",
        ),
        false,
        false,
        0,
    );

    body.pack_start(
        &field_label("Thư mục hồ sơ Chrome (profile)"),
        false,
        false,
        4,
    );
    let profile_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let profile_entry = gtk::Entry::new();
    profile_entry.set_text(profile_default);
    profile_entry.set_hexpand(true);
    profile_entry.set_placeholder_text(Some("~/.config/google-chrome"));
    profile_entry.style_context().add_class("entry");
    let pick_btn = gtk::Button::with_label("Chọn…");
    pick_btn.style_context().add_class("btn-ghost");
    {
        let dialog_c = dialog.clone();
        let profile_c = profile_entry.clone();
        pick_btn.connect_clicked(move |_| {
            let chooser = gtk::FileChooserNative::new(
                Some("Chọn thư mục hồ sơ Chrome"),
                Some(&dialog_c),
                gtk::FileChooserAction::SelectFolder,
                Some("Chọn"),
                Some("Huỷ"),
            );
            let response = chooser.run();
            if response == gtk::ResponseType::Accept {
                if let Some(path) = chooser.filename() {
                    profile_c.set_text(&path.to_string_lossy());
                }
            }
            chooser.hide();
        });
    }
    profile_row.pack_start(&profile_entry, true, true, 0);
    profile_row.pack_start(&pick_btn, false, false, 0);
    body.pack_start(&profile_row, false, false, 0);

    body.pack_start(
        &field_label("Dữ liệu muốn nhập (mặc định không chọn)"),
        false,
        false,
        8,
    );
    let chk_bookmarks = gtk::CheckButton::with_label("Dấu trang (Bookmarks)");
    let chk_history = gtk::CheckButton::with_label("Lịch sử duyệt web (History)");
    let chk_passwords = gtk::CheckButton::with_label(
        "Mật khẩu (Login Data) — sẽ được mã hoá lại bằng vault của Trivane",
    );
    for chk in [&chk_bookmarks, &chk_history, &chk_passwords] {
        chk.set_active(false);
        chk.style_context().add_class("check");
        body.pack_start(chk, false, false, 0);
    }
    body.pack_start(
        &warn(
            "Mật khẩu chỉ được giải mã khi bạn tick chọn. Trên Linux, Chrome thường mã hoá khoá bằng \
             keyring hệ thống; mục nào không giải mã được sẽ được bỏ qua và báo lại, không ghi dữ liệu rác.",
        ),
        false,
        false,
        6,
    );

    let consent =
        gtk::CheckButton::with_label(&consent_label(profile_default, &ImportOptions::default()));
    consent.set_active(false);
    consent.style_context().add_class("check");
    body.pack_start(&consent, false, false, 10);

    let hint = gtk::Label::new(Some(
        "Cần chọn ít nhất một loại dữ liệu và tick đồng ý để bật nút Nhập.",
    ));
    hint.style_context().add_class("muted");
    hint.set_xalign(0.0);
    body.pack_start(&hint, false, false, 0);
    if running {
        let status = muted("Đang có tác vụ nhập chạy nền — hoàn tất rồi hãy mở lại hộp thoại này.");
        body.pack_start(&status, false, false, 0);
    }
    body.show_all();

    let update_sensitivity = {
        let dialog = dialog.clone();
        let profile = profile_entry.clone();
        let consent = consent.clone();
        let checks = [
            chk_bookmarks.clone(),
            chk_history.clone(),
            chk_passwords.clone(),
        ];
        let hint = hint.clone();
        move || {
            let options = ImportOptions {
                bookmarks: checks[0].is_active(),
                history: checks[1].is_active(),
                passwords: checks[2].is_active(),
            };
            let profile_text = profile.text();
            // The consent label always reflects the current selection.
            consent.set_label(&consent_label(&profile_text, &options));
            let ok = accept_enabled(&options, consent.is_active(), &profile_text, running);
            dialog.set_response_sensitive(gtk::ResponseType::Accept, ok);
            if running {
                hint.set_text("Đang có tác vụ nhập chạy nền — chờ hoàn tất rồi mới nhập tiếp.");
            } else if ok {
                hint.set_text(
                    "Sẵn sàng nhập các mục đã chọn (chỉ đọc, an toàn cho dữ liệu Chrome).",
                );
            } else if !options.any() {
                hint.set_text("Chưa chọn loại dữ liệu nào — Trivane sẽ không đọc gì.");
            } else if !consent.is_active() {
                hint.set_text("Cần tick đồng ý trước khi đọc hồ sơ Chrome.");
            } else {
                hint.set_text("Cần nhập thư mục hồ sơ Chrome.");
            }
        }
    };
    let update = Rc::new(update_sensitivity);
    {
        let u = update.clone();
        consent.connect_toggled(move |_| u());
    }
    // Consent is for one exact selection: changing any category or the
    // profile after ticking consent revokes it, so the user re-confirms
    // what will actually be read (e.g. adding passwords afterwards).
    for chk in [&chk_bookmarks, &chk_history, &chk_passwords] {
        let u = update.clone();
        let consent_c = consent.clone();
        chk.connect_toggled(move |_| {
            consent_c.set_active(false);
            u();
        });
    }
    {
        let u = update.clone();
        let consent_c = consent.clone();
        profile_entry.connect_changed(move |_| {
            consent_c.set_active(false);
            u();
        });
    }
    (update)();

    let response = dialog.run();
    dialog.close();
    if response != gtk::ResponseType::Accept {
        return;
    }
    let options = ImportOptions {
        bookmarks: chk_bookmarks.is_active(),
        history: chk_history.is_active(),
        passwords: chk_passwords.is_active(),
    };
    let profile = profile_entry.text().to_string();
    if accept_enabled(&options, consent.is_active(), &profile, running) {
        send(weak, Action::RunImport { profile, options });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consent_label_names_categories_and_profile() {
        let label = consent_label(
            "/home/u/.config/google-chrome",
            &ImportOptions {
                bookmarks: true,
                history: false,
                passwords: true,
            },
        );
        assert!(label.contains("dấu trang, mật khẩu"), "{label}");
        assert!(label.contains("/home/u/.config/google-chrome"), "{label}");
        assert!(!label.contains("lịch sử"), "{label}");

        let empty = consent_label("  ", &ImportOptions::default());
        assert!(empty.contains("chưa chọn mục nào"), "{empty}");
    }

    #[test]
    fn accept_requires_selection_consent_profile_and_not_running() {
        let opts = ImportOptions::only_passwords();
        assert!(accept_enabled(&opts, true, "/profile", false));
        // No category selected.
        assert!(!accept_enabled(
            &ImportOptions::default(),
            true,
            "/profile",
            false
        ));
        // Consent revoked (e.g. profile/category changed after ticking).
        assert!(!accept_enabled(&opts, false, "/profile", false));
        // Empty profile.
        assert!(!accept_enabled(&opts, true, "  ", false));
        // Another import already running.
        assert!(!accept_enabled(&opts, true, "/profile", true));
    }
}
