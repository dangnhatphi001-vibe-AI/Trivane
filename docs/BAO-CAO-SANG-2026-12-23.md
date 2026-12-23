# Báo cáo sáng 23/12/2026 — ShadowBrowser đêm 22–23/12

## Kết quả
- PC: v0.4.14 đã cài đè tối 22/12 (0.4.13 → 0.4.14), doctor 18/21 qua SSH (3 thiếu do phiên SSH không DISPLAY, WebKit sandbox tắt mặc định, glxinfo). Ổ còn 8,3GB sau cài.
- v0.4.16 đóng .deb sẵn (gồm vòng sửa P0 từ đủ 12 báo cáo agent) trên máy trợ lý, sha256 `d646e11693b7743a307e93cdb654a4af7cf5a18a0373e76795de1c783f6642b0`. PC tắt lúc ~23:37 (SSH closed) nên chưa cài — sáng 23/12 mở máy thì cài đè + đồng bộ source + doctor.
- Source PC đã kéo về máy trợ lý tối 22/12 (`ShadowBrowser-pc-pull-20261222`, v0.4.13), đối chiếu không mất thay đổi riêng PC. Profile backup PC còn nguyên.
- Swarm: 12 agent con Muse thật (3 nghiên cứu + 3 QA + 5 poteto + 1 chaos) + coordinator. Không dùng OpenCode/model ngoài.

## Servo Google CookieMismatch
Nguyên nhân: cookie Servo in-process, tắt Servo bằng SIGKILL nên không flush; ép Servo/redirect trong tab Servo vào trang auth không hàng rào.
Sửa v0.4.14: `PageClass::Auth` + `is_sensitive_auth_url` (accounts.google.com, login/auth/oauth/sso, ngân hàng/ví VN...); Auto trang auth Chromium → WebKit tuyệt đối không Servo; ép Servo thủ công cảnh báo CookieMismatch/mất phiên; tab Servo Auto redirect vào auth tự chuyển nhân; Servo tắt sạch DELETE WebDriver → SIGTERM → SIGKILL. CLI resolve accounts.google.com ra Auth Chromium → WebKit.

## Chuyển nhân không mất dữ liệu
Snapshot mang scroll/form/cookie thường + localStorage/sessionStorage (same-origin, trần an toàn), restore chỉ set key chưa có; toast cảnh báo trước chuyển nhân. Giới hạn thẳng: HttpOnly không mang qua nhân khác được — sticky host auth + cảnh báo + quay lại nhân cũ còn nguyên phiên. Servo nguồn vẫn yếu nhất (cookie process). Chưa test thật từng cặp với tài khoản thật (không phá phiên PhiShadow).

## Frame pacing 60–1000Hz
`FramePacingMode` Free/Auto/PowerSave, clamp 1–1000, cài đặt Hiệu suất, vỏ đọc GDK refresh rate publish env, CEF `--shadow-frame-rate` trần 1000, `shadow://gpu` hiện Hz. Màn 75Hz hiển thị tối đa 75fps, code không khóa 60/75. Chưa đo frame pacing thật trên PC sau bản mới.

## Mạng + BBR
CEF native bật `enable-quic` (QUIC/HTTP3, congestion BBR trong QUIC stack); doctor hiện TCP congestion control/qdisc thật + hướng dẫn. PC kernel XanMod đã BBR + fq sẵn. BBRv3 phụ thuộc kernel, app không đóng gói kernel module, không tự sửa sysctl.

## QA đêm + chaos (poteto)
QA lái tay Xvfb lòi: trang lỗi trắng, menu ⋮ cắt đáy, Esc không đóng menu, shadow://bogus im lặng, log dbg lộ URL, thiếu --version → sửa hết ở v0.4.15. Báo cáo: artifacts/qa/night-v0414/QA-REPORT.md.
Chaos trên fixture sao chép /tmp (không đụng profile thật): shortcut JSON hỏng/sai kiểu/thư mục, DB mất bảng history, session dở dang, cache mất → GUI vẫn mở (OPEN-OK), DB integrity ok, không sập. Chưa có backup tự động cho file hỏng (backup-like NONE) — việc tiếp theo.

## Test
Workspace Xvfb: core 256 + UI 155 + engines 2/2 xanh (CEF sandbox tắt chỉ trên VM root test). CEF helper rebuild checksum verified.

## Còn thiếu/chưa đạt
- Cài v0.4.16 + đồng bộ source sáng 23/12 khi PC mở.
- Đo frame pacing/RAM thật trên PC i3-4350/R7 430 sau bản mới; Servo embed chưa tích hợp (chưa đo PC).
- HttpOnly qua nhân khác: không thể, đã giảm thiểu sticky + cảnh báo.
- Private mode/permission prompt/LICENSE chưa v1.0.0.

## Vòng P0 khuya (v0.4.16)
Servo snapshot `return`, Unicode cap, không inject cookie auth, nguồn thắng stale, DB hỏng quarantine, ui.startup lạ=restore, cache hỏng không giết GUI, refresh_home không nuốt gpu/settings, theme sáng home. P0 còn lại: audible/sleep nhạc nền, CEF H.264 routing FB/IG/TikTok, kéo chuột CEF/Servo + motion 62,5Hz, fullscreen desync, host rule chưa nối, doctor OK chưa đo.
