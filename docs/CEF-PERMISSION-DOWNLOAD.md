# CEF helper: permission + download (fail-closed)

Phạm vi: `native/cef/shadow_cef.cc` (helper Chromium dùng chung cho tab
CEF) và giao thức JSON của nó với Rust. Không sửa Rust UI trong đợt này:
event mới được UI hiện tại bỏ qua an toàn (`cef_json_event` rơi vào
nhánh `_ => {}`), nên helper chặn được ngay, UI toast/hỏi quyền gắn sau.

## Hiện trạng trước khi vá (kiểm chứng 2026-12-22)

Helper **không đăng ký** `CefPermissionHandler` lẫn
`CefDownloadHandler` (`CefClient` chỉ trả render/life-span/load/
display/request/js-dialog). Hệ quả phụ thuộc style CEF — helper không
bật `chrome_runtime` nên là **Alloy style**, và mặc định Alloy theo
header CEF 158 (`cef_permission_handler.h`, `cef_download_handler.h`):

| Yêu cầu của trang | Mặc định Alloy (trước vá) | Rủi ro |
|---|---|---|
| `getUserMedia` camera/mic, chia sẻ màn hình | Deny ngầm | Không event, UI không biết trang vừa xin quyền |
| Permission prompt: geolocation, notifications, clipboard, local fonts, MIDI, file-system-access, local-network… | `CEF_PERMISSION_RESULT_IGNORE` | Promise/callback của trang **treo không resolve** (header ghi rõ); trang chờ vô hạn hoặc tự timeout |
| Download (attachment, alt+click, MIME không hỗ trợ) | Hủy ngầm (`OnBeforeDownload` mặc định `false`) | Hủy im lặng: không file, không event, panel Downloads không có dòng nào |

Probe thật trên helper cũ (trang fixture `http://127.0.0.1` — secure
context, nói thẳng giao thức helper, Xvfb riêng):

- `getUserMedia({audio,video})` → `NotFoundError` (máy VM không có
  thiết bị; không phân biệt được deny-ngầm với thiếu thiết bị, nhưng
  chắc chắn không được cấp).
- `Notification.requestPermission()` → **pending quá 6 giây**, không
  resolve.
- `geolocation.getCurrentPosition` → chỉ thoát nhờ `timeout:4000` của
  trang (`ERR:3 Timeout expired`), trạng thái quyền vẫn `prompt`.
- Điều hướng tới `Content-Disposition: attachment` → `load_error`
  `ERR_ABORTED`, không file nào được ghi, không event download.

Điểm yếu cấu trúc: mặc định trên là của Alloy. Nếu sau này ai bật
Chrome style (`chrome_runtime`), mặc định lật ngược — Chromium tự hiện
prompt quyền và tự xử lý download (ghi file vào thư mục mặc định với
tên server đặt) trong một browser windowless, ngoài tầm kiểm soát của
Rust UI. Fail-closed phải là **tường minh trong code**, không phải hệ
quả phụ của style hiện tại. Đây cũng là mục F6 trong
`docs/SECURITY-AUDIT-OVERNIGHT.md` (phía CEF).

## Đã implement: deny/block tường minh + event

`Tab` trong `shadow_cef.cc` nay implement thêm
`CefPermissionHandler` + `CefDownloadHandler`:

### Permission

- `OnRequestMediaAccessPermission` (camera/mic/desktop capture):
  phát event rồi `callback->Cancel()`, trả `true`. Dùng `Cancel()`
  chứ không `Continue(0)`: header yêu cầu mask được cấp phải khớp mask
  yêu cầu khi cấp quyền `getUserMedia`; `Cancel()` là đường deny được
  CEF tài liệu hoá.
- `OnShowPermissionPrompt` (geolocation, notifications, clipboard và
  mọi `cef_permission_request_types_t` khác): phát event rồi
  `Continue(CEF_PERMISSION_RESULT_DENY)`, trả `true`. `DENY` là kết quả
  "explicit user action": promise của trang resolve thành denied,
  origin được ghi nhận đã bị từ chối thay vì treo `IGNORE`/`prompt`
  mãi. `OnDismissPermissionPrompt` chỉ ghi log helper (denial đã báo
  qua event, tránh trùng).

Event (JSON, cùng framing cũ):

```json
{"event":"permission_denied","tab":1,"kind":"media",
 "origin":"https://example.com","permissions":["microphone","camera"],
 "requested":3}
{"event":"permission_denied","tab":1,"kind":"prompt","prompt_id":7,
 "origin":"https://example.com","permissions":["geolocation"],
 "requested":256}
```

`permissions` là tên ổn định phía wire (`camera`, `microphone`,
`screen_capture`, `geolocation`, `notifications`, `clipboard`, …; bit
lạ của CEF mới hơn hiện thành `"unknown"`), `requested` là bitmask gốc
để debug. Rust UI không cần biết giá trị enum CEF.

### Download

Chặn ở cả ba lớp, vì mỗi lớp phủ một đường vào khác nhau:

1. `CanDownload` — cổng sớm nhất cho download do người dùng kích hoạt
   (attachment/alt+click): phát event, trả `false`.
2. `OnBeforeDownload` — phủ đường bỏ qua `CanDownload` (vd lệnh
   `StartDownload` tương lai): phát event kèm metadata giàu hơn
   (`suggested_name`, `mime_type`, `total_bytes`, `download_id`), trả
   `true` và **không execute callback** — header CEF ghi rõ callback
   bị huỷ mà chưa execute thì download bị hủy ở cả hai style. (Trả
   `false` ở đây là mặc định phụ thuộc style: Alloy hủy, Chrome style
   tự tải — chính là thứ cần tránh.)
3. `OnDownloadUpdated` — lưới cuối: download nào đã `IsInProgress`
   bằng cách nào đó thì `callback->Cancel()` một lần cho mỗi
   `download_id` (có set chống báo trùng theo từng progress update).

```json
{"event":"download_blocked","tab":1,"url":"https://example.com/f.zip",
 "method":"GET","reason":"download_ui_unavailable"}
```

Lý do chặn thay vì tự tải về `~/Downloads` trong helper: panel
Downloads + storage hiện chỉ được nuôi từ WebKit
(`webkit_engine.rs`: chọn đích đã sanitize/chống traversal trong thư
mục Downloads/`SHADOW_DOWNLOAD_DIR`, ghi dòng `DownloadItem`, progress,
toast). Helper tự ghi file sẽ tạo download vô hình — không dòng trong
panel, không kiểm soát tên/đè file, không hủy được từ UI. Trước vá
download CEF vốn đã bị hủy ngầm nên chặn tường minh **không phải hồi
quy**, chỉ thêm khả năng quan sát. Khi UI sẵn sàng, đường mở là:
helper phát `download_requested` → Rust quyết định đích (dùng lại
logic sanitize/unique của WebKit) → lệnh protocol mới
`download_decision {download_id, path|null}` → helper mới
`Continue(path, false)`. Tương tự permission: event
`permission_requested` + lệnh `permission_decision`, nhớ allow/deny
theo origin ở phía Rust. Cả hai đều cần giữ callback sống phía helper
kèm timeout mặc định deny/hủy khi UI không trả lời hoặc tab đóng —
chưa làm trong đợt này vì thuộc Rust UI.

## Kiểm chứng sau vá

Build lại: `scripts/build-cef-helper.sh` (xem
`docs/CEF-HELPER-BUILD.md`) — đợt này build 213 TU, cài
`dist/cef/shadow-cef` 1,57 MiB, `sha256sum -c` OK. Probe cùng fixture
như mục hiện trạng, trên helper mới:

- `Notification.requestPermission()` → resolve **`denied`** ngay
  (trước: pending vô hạn), kèm event `permission_denied`
  `kind:"prompt"`, `permissions:["notifications"]`, `requested:32768`.
- `geolocation.getCurrentPosition` → lỗi **`1: User denied
  Geolocation`** ngay (trước: chờ timeout của trang), event
  `permissions:["geolocation"]`, `requested:256`.
- `getUserMedia({audio,video})` với `--use-fake-device-for-media-stream`
  (chỉ để probe có thiết bị; không phải mặc định helper) → event
  `kind:"media"`, `permissions:["microphone","camera"]`,
  `requested:3`, trang nhận **`NotAllowedError`**. Không có thiết bị
  thì Chromium trả `NotFoundError` trước khi hỏi handler, như cũ.
- Download attachment → event `download_blocked` (`method:"GET"`,
  `reason:"download_ui_unavailable"`), trang ở nguyên, **không file
  nào được ghi** (kiểm tra `~/Downloads` và thư mục cache probe).
- Trang thường vẫn load/render bình thường qua cùng probe
  (`ready`/`created`/`load_end`/eval/shutdown sạch). Chưa chạy
  `cargo test --test engines` trong đợt này: binary Rust debug trong
  môi trường hiện tại thiếu `libwebkit2gtk-4.1.so.0` khi nạp trực
  tiếp; coordinator chạy `scripts/verify.sh` khi hợp nhất.

Lưu ý khi probe tay: đừng bọc helper bằng `xvfb-run` khi nói giao
thức trực tiếp — `xvfb-run` trộn stderr vào stdout làm hỏng framing;
dựng `Xvfb` riêng, đặt `DISPLAY`, spawn helper trực tiếp như Rust làm.

## Ngoài phạm vi / còn treo (ghi nhận, chưa sửa)

- **JS dialog**: `OnJSDialog` tự `Continue(true, …)` (alert/confirm/
  prompt đều coi như đồng ý) và `OnBeforeUnloadDialog` tự cho qua.
  Đây là fail-open kề cận, nhưng đổi hành vi sẽ ảnh hưởng luồng trang
  hiện tại — cần quyết định UI riêng (toast đã có qua event
  `jsdialog`).
- **Autoplay**: helper đặt `mute-audio` +
  `autoplay-policy=no-user-gesture-required` (phục vụ YouTube). Không
  phải permission, nhưng là bề mặt trang tự phát media cần biết.
- **Cert/auth**: không có handler riêng; `OnCertificateError` mặc định
  trả `false` (hủy load), `GetAuthCredentials` mặc định `false`
  (không cấp credential). Fail-closed theo mặc định, chưa có event.
- **Extension**: `SHADOW_CEF_EXTENSIONS`/`--shadow-extension=` nạp
  extension với quyền của nó; permission handler ở đây không phủ quyền
  extension đã cấp lúc cài.
- **Servo**: chưa kiểm chứng permission/download của nhân Servo trong
  đợt này (vẫn là phần còn lại của F6).
