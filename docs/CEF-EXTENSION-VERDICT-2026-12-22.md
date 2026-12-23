# CEF extension: verdict kiểm chứng thật (22/12/2026)

Kiểm chứng giả thuyết ở `research-multi-engine-architecture.md` §7
("`--load-extension` trong helper OSR Alloy-style rất có thể không nạp
extension nào cả"). **Giả thuyết sai một nửa quan trọng: MV3 unpacked
nạp và chạy thật.** Không sửa code chính trong đợt này; chỉ test + doc.

## Cách test

- Helper: `dist/cef/shadow-cef` (CEF 158.0.7 / Chromium 158.0.8127.108,
  sha256 `c3ed14e6…bbe92`, build 22/12 09:45 UTC, mới hơn
  `native/cef/shadow_cef.cc` 09:39 UTC), chạy dưới `xvfb-run`, profile
  tạm riêng từng case, trang đích `http://127.0.0.1:<port>/`.
- Drive đúng giao thức shell: stdin JSON-lines (`create`/`eval`/
  `navigate`/`shutdown`), stdout khung u32-LE + type byte; extension
  truyền bằng `--shadow-extension=<dir>` như `engines/cef.rs:249` spawn.
- Script + kết quả thô: `artifacts/cef-extension-probe/probe.py`,
  `probe2.py`, `result-gpu-off.json`, `result-probe2.json`.
  Chạy lại: `xvfb-run -a python3 artifacts/cef-extension-probe/probe.py`.

## Kết quả đo

| Case | Kết quả |
|---|---|
| Control (không extension) | title `probe-page`, marker `null` — sạch |
| **MV3 unpacked** (content script `document_idle`) | **title + marker `EXT-MV3-OK`** — content script chạy thật, cả `--shadow-gpu=off` lẫn `on` (mặc định shell) |
| MV3 đầy đủ | marker `EXT-FULL-OK`, service worker trả `SW-PONG` qua `chrome.runtime.sendMessage`, `chrome.storage.local` ghi/đọc `STORAGE-OK`, **declarativeNetRequest chặn thật** `/blocked.js` (global không chạy) |
| Hai MV3 cùng lúc | cả hai cùng chạy (marker của ext-full + title của ext-mv3) — nối dấu phẩy trong helper ổn |
| **MV2 unpacked** | **không nạp**: `cef.log` ghi `Extension error: Failed to load extension from: …/ext-mv2. Cannot install extension because it uses an unsupported manifest version.` (Chromium 158 đã bỏ MV2) |
| File `.crx` truyền thẳng | **không nạp**: `Extension error: Failed to load extension from: …/probe.crx. Manifest file is missing or unreadable` — `--load-extension` chỉ nhận thư mục unpacked |
| `chrome://extensions/` | **bị chặn Alloy**: `Navigation to chrome://extensions/ is blocked in Alloy-style browser.` + `load_error ERR_ABORTED`; trang cũ giữ nguyên |

## Hệ quả / lệch hiện tại (chưa sửa, chờ quyết)

1. **Lời hứa "bật extension → ép Chromium" là thật với MV3 unpacked** —
   content script, service worker, storage, DNR đều chạy trong OSR
   Alloy. Không cần làn Chrome-style chỉ vì extension cơ bản; subset tự
   chế (research §7 đường 1) là lựa chọn, không còn là bắt buộc.
2. **Validator nhận MV2 nhưng runtime từ chối**: `paths.rs:713` chấp
   nhận `manifest_version` 2 hoặc 3 và báo "extension hợp lệ", trong
   khi Chromium 158 không nạp MV2. Nên thu về chỉ 3 (hoặc cảnh báo rõ
   MV2 sẽ không chạy) để report trong Cài đặt không hứa láo.
3. **UI hứa `.crx` nhưng cả hai tầng đều không nhận**: settings ghi
   "đường dẫn .crx hoặc thư mục extension đã giải nén"
   (`ui/dialogs/settings.rs:1830,1853,1859`), nhưng
   `check_extension_dir` loại file ("không phải thư mục") và helper
   cũng không nạp được `.crx`. Hoặc sửa chữ UI thành chỉ thư mục
   unpacked, hoặc thêm bước giải nén `.crx` trước khi nạp.
4. **Không có trang quản lý extension**: `chrome://extensions/` bị
   Alloy chặn, helper không phát event nào về extension đã nạp/lỗi nạp
   (lỗi chỉ nằm trong `cef.log`). Người dùng không có chỗ xem/tắt từng
   extension, popup `action` cũng không có bề mặt hiển thị trong shell.
   Muốn UX tử tế cần shell tự dựng danh sách từ settings + đọc lỗi nạp
   từ log/helper.
5. Chưa kiểm chứng: extension thật đóng gói từ Web Store (uBlock Origin
   Lite…), quyền `webRequest`/host rộng trên https, content script
   `document_start`, side panel/options page, cập nhật extension khi
   đổi thư mục mà không restart helper (hiện đổi extension set =
   restart helper theo thiết kế spawn-time).

## Ghi chú môi trường

- Máy swarm load ~22 lúc chạy case `.crx` lần hai khiến helper không
  kịp `ready` trong 30–60s; verdict `.crx` dựa trên dòng lỗi
  `load_error_reporter` trong `cef.log` của lần chạy đầu + validator
  phía Rust, không dựa trên timeout đó.
- `profile_ext_evidence` trong JSON yếu (chỉ thấy khóa `extensions`
  chung trong `Default/Preferences`, không có thư mục `Extensions/<id>`
  vì extension nạp từ đường dẫn ngoài profile) — bằng chứng chính là
  DOM/title/SW/DNR đo qua `eval`, không phải profile.
