# ShadowBrowser — báo cáo qua đêm 21/12/2026

## Clone
- Kéo từ PC PhiShadow về `~/workspace/projects/ShadowBrowser`: source 10.588 dòng Rust, Servo servoshell 132MB, CEF helper 1,9MB; tổng ban đầu 138MB. CEF runtime 158.0.7 tải lại từ CDN chính thức trên máy trợ lý (325MB tar). Không sửa/xóa gì trên PC user.
- Lưu ý: rsync `--exclude engines` ban đầu loại nhầm `crates/shadowbrowser/src/engines/`; đã kéo bổ sung 3 file (cef.rs/mod.rs/servo.rs) trước khi PC tắt.

## 5 agent song song
- A UI Chrome-like (lần 1 tràn output, làm lại A2): style.rs + home.rs — dark theme Chrome mới, tab/omnibox pill, transition 150–200ms ease-out, NTP search pill + shortcut icon.
- B Engine: sửa focus Servo (grab deferred sau layout, chỉ tab active) và WebKit about:blank (bỏ qua blank load event, defer load_uri, re-issue tối đa 2 lần rồi fallback, nền trắng). Router/fallback kiểm tra đúng chuỗi.
- C Core: session snapshot/restore (tab nền ngủ hết), tab ngủ budget chặt, settings trần cứng 300s/4/2, omnibox kiểu Chrome, import Chrome đồng ý từng loại, storage session/history/bookmark.
- D QA: fixture server mở rộng 26/26 self-test, scripts/qa.py+qa.sh+verify.sh, docs/QA.md, test fixture_routes.
- E Research TikTok/web/skills: docs/research-tiktok-skills.md; TikTok không có video đáng tin không đăng nhập; tín hiệu Chrome 2026 = Vertical Tabs + Split View; ý hay nhất: command palette Ctrl+K kèm badge nhân+RAM, vertical tabs lazy, toast chuyển nhân. Skills clone vào skills/ (emilkowalski, rust-skills x2, anthropics sparse) — chưa chạy script nào, chờ PhiShadow duyệt trước khi nạp cho agent khác.

## Kiểm chứng độc lập (coordinator)
- `cargo test --workspace` (Xvfb): **72/72 pass** (core 67, còn lại 5).
- `cargo build -p shadowbrowser`: xanh, binary debug 52MB.
- Doctor: 7/8 OK (chỉ thiếu DISPLAY khi chạy headless; GUI chạy dưới Xvfb).
- Probe Servo `/light`: OK, PNG 39KB. Probe CEF `/heavy` dưới Xvfb: OK, PNG 183KB (CEF cần display; symlink dist/cef đã sửa sang đường dẫn tương đối local).
- GUI home screenshot: artifacts/overnight/gui-home.png; RSS tiến trình chính ~112MB (debug build, trang chủ, chưa nạp nhân nặng).
- Screenshot: artifacts/overnight/{gui-home,probe-servo-light,probe-cef-heavy}.png

## Còn lại / bước tiếp
1. Nối session restore + apply_sleep + history_suggestions từ core vào UI; thu hẹp spin box settings khớp trần 300/4/2.
2. select_tab grab focus viewport Servo/CEF khi chuyển tab; watchdog Servo đừng gia hạn vô hạn.
3. Command palette Ctrl+K + badge nhân/RAM; vertical tabs; toast chuyển nhân (theo research).
4. Đo RAM/CPU release build + YouTube thật trên PC PhiShadow (VA-API R7 430) sau thi.
5. Chưa publish/push GitHub (chưa chốt tên/giấy phép).
