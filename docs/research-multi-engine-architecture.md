# Kiến trúc đa nhân bền vững cho ShadowBrowser — nghiên cứu 22/12/2026

Phạm vi: chỉ nghiên cứu cho kế hoạch đập kiến trúc. Không sửa code tính năng,
không cài lên PC. Căn cứ: code v0.4.12 trong repo (đọc trực tiếp), header CEF
158.0.7 đóng gói trong `engines/chromium/`, tài liệu chính thức
CEF/WebKitGTK/Servo/Chromium (nguồn ở cuối). Máy đích: i3-4350, 10GB RAM,
R7 430 (VA-API chỉ H.264/MPEG2), màn 75Hz.

## 0. Kết luận trước

Đừng đập cả ba nhân thành ba "công dân ngang hàng". Kiến trúc bền vững trên
máy yếu là **một shell giám sát + ba làn (lane) có vai trò lệch hẳn nhau**:

| Làn | Vai trò đích | Process đích | Đường frame đích |
|---|---|---|---|
| WebKitGTK | Nhân mặc định hằng ngày | Trong shell (UI) + web/network process của upstream | DMA-BUF sẵn có của upstream, không tự chế |
| CEF/Chromium | Làn tương thích: video, web app nặng, DRM/WebRTC, extension (có điều kiện, mục 7) | 1 helper dùng chung mọi tab CEF (giữ nguyên), renderer giới hạn 2 | OSR CPU qua shm + dirty-rect trước; DMA-BUF là spike thăm dò, không phải nền |
| Servo | Làn thử nghiệm trang thật nhẹ | Giai đoạn 1: 1 servoshell/tab nhưng trần 1–2 tab thức; giai đoạn 2: 1 helper nhúng libservo nhiều WebView | Screenshot chỉ là tạm; đích là paint thẳng vào GL của shell |

Ba quyết định nền tảng:

1. **Một profile logic, ba kho vật lý riêng theo nhân.** Không đồng bộ cookie
   liên tục giữa các nhân (mục 3). Thay vào đó: *dính nhân theo host đã đăng
   nhập* (sticky engine) + nhập cookie một lần có chủ đích khi người dùng đòi.
2. **Shell là nơi duy nhất giữ dữ liệu người dùng cấp trình duyệt**: lịch sử,
   dấu trang, mật khẩu (vault), quyền theo origin, luật chọn nhân, session.
   Nhân chỉ giữ dữ liệu site (cookie/storage/cache) trong thư mục của nó.
   Đây đúng là hướng code hiện tại đang đi — giữ và siết chặt, không đổi.
3. **Mọi tính năng xuyên nhân (private, permission, extension, autofill) làm
   ở shell qua một broker chung**, mỗi nhân một adapter mỏng. Nhân nào không
   có cửa API thì tính năng đó *tắt rõ ràng trên nhân đó* và router né nhân
   đó khi trang cần tính năng — không giả vờ hỗ trợ.

## 1. Hiện trạng (đọc từ code v0.4.12)

### 1.1 Process model hiện tại

- **Shell** Rust/GTK3 (`gtk 0.18`, `webkit2gtk 2.0.1` = API webkit2gtk-4.1):
  một process, giữ toàn bộ UI + SQLite + vault.
- **WebKit**: một `WebContext` dùng chung cho mọi tab WebKit
  (`ui/app/webkit_engine.rs: shared_webkit_context`), `WebsiteDataManager`
  bền vững trỏ vào profile, cookie SQLite riêng. Web process/network process
  do upstream tự spawn. Code **chưa bật sandbox** (không gọi
  `set_sandbox_enabled`) — trên API 4.1 sandbox mặc định tắt [W3][W4].
- **CEF**: một helper `shadow-cef` dùng chung mọi tab Chromium
  (`engines/cef.rs`, `native/cef/shadow_cef.cc`), OSR windowless,
  `windowless_frame_rate = 20`, `--process-per-site`,
  `--renderer-process-limit` mặc định 2 (settings, trần theo perf budget).
  Helper tự tắt khi không còn tab CEF (`maybe_shutdown_idle_cef`).
  **Sandbox đang tắt cứng**: `settings.no_sandbox = true` + switch
  `no-sandbox`. Frame: `OnPaint` BGRA → vòng lặp đổi sang RGBA từng pixel →
  pipe stdout (length-prefixed) → `GdkPixbuf` → `DrawingArea` cairo.
- **Servo**: một `servoshell --headless --webdriver=<port>` **cho mỗi tab**
  (`engines/servo.rs`), single-process (không `--multiprocess`/`--sandbox`),
  frame = screenshot PNG base64 qua WebDriver, poll thích ứng
  (`SHOT_BASE 160ms`, backoff tới 3s khi tĩnh). Đo trên PC: RSS ~236MB khi
  chưa tải trang, ~425MB sau 3 trang; spawn→session ~830ms
  (`docs/SERVO-LAG-2026-12-22.md`).
- **Ngủ tab**: nền >5 phút thì ngủ, tối đa 4 tab nền thức, tab active/pinned/
  đang phát tiếng không ngủ (`shadow-core/src/tab.rs`). Session khôi phục chỉ
  metadata, tab nền mở lại ở trạng thái ngủ — đúng chuẩn tiết kiệm RAM.
- **Crash**: WebKit `web-process-terminated`, CEF `OnRenderProcessTerminated`
  và Servo chết process đều đi vào cùng một chuỗi fallback
  (`advance_fallback`) + ghi health theo host (2 lần fail → khóa nhân đó cho
  host 1 giờ, `health.rs`).

### 1.2 Profile hiện tại

`~/.local/share/shadowbrowser/` (0700): `shadowbrowser.db` (history,
bookmarks, downloads, passwords đã mã hóa, settings, session_tabs,
engine_host_health), `vault.key` (AES-256-GCM, file 0600),
`engines/webkit/` (+ `cookies.sqlite`), `engines/cef/profile/`
(root_cache_path = `engines/cef`), `engines/servo/` (XDG_DATA_HOME +
`--config-dir` của servoshell). Cache dùng-một-lần ở
`~/.cache/shadowbrowser/`. Migration copy-only từ layout cũ đã có
(`paths.rs`). Đây là layout đúng; các vấn đề còn lại nằm ở *ngữ nghĩa*
(cookie không qua nhân, Servo mất cookie khi process chết — code tự ghi nhận
ở `engines/servo.rs`), không phải ở đường dẫn.

### 1.3 Router Auto hiện tại

Deterministic, không học máy (`shadow-core/src/engine.rs`): trang nội bộ →
không nhân; bật extension → Chromium bắt buộc; host nặng (YouTube, GitHub,
Shopee, ChatGPT…) → Chromium → WebKit, Servo bị loại khỏi chuỗi; host thật
nhẹ (example.*, lite.cnn.com, file txt/md/json…) → Servo trước; còn lại
WebKit → Chromium → Servo. Health theo host được phép đẩy nhân từng chạy tốt
lên đầu và khóa nhân fail lặp, nhưng **không được** đẩy Servo lên đầu ngoài
trang thật nhẹ. Người dùng ép nhân thủ công luôn thắng Auto. Có luật nhân
theo host do người dùng chốt từ thanh fallback.

### 1.4 Chưa có / đang fail-closed

- **Private/incognito: chưa có** (Ctrl+Shift+N không có action). Cả ba nhân
  đều đang chạy profile bền vững duy nhất.
- **Permission: deny-all cả ba nhân.** WebKit `connect_permission_request` →
  `deny()`; CEF `CefPermissionHandler` deny media + prompt, kèm event
  `permission_denied`; Servo qua WebDriver không có cửa hỏi nên mặc nhiên
  không cấp. Camera/mic/vị trí/thông báo/pointer-lock/DRM đều không dùng được.
- **Extension**: chỉ đường `--load-extension` + `--disable-extensions-except`
  truyền cho CEF khi người dùng bật và đồng ý từng thư mục unpacked
  (`settings.rs` kiểm tra manifest + consent). **Chưa có bằng chứng nó chạy
  thật trong cấu hình hiện tại** — xem mục 7, đây là rủi ro số một cần kiểm
  chứng trước khi hứa tính năng.
- **Mật khẩu**: vault + nhập từ Chrome có thật; autofill/lưu mật khẩu từ form
  chưa làm (code tự ghi ở `ui/app/mod.rs`). Khóa vault nằm cùng thư mục với
  DB — chống được người đọc file rời, không chống được tiến trình chạy cùng
  user đọc cả hai file.

## 2. Process model đích

### 2.1 Nguyên tắc chung cho máy 10GB

- Trần cứng số renderer thức đồng thời trên **toàn trình duyệt**, không phải
  từng nhân: hiện tại 4 tab nền thức + 1 active là hợp lý; nhưng 5 tab đó mà
  gồm 2 CEF + 2 Servo + 1 WebKit thì vẫn nặng (Servo ~425MB/tab, CEF renderer
  vài trăm MB). Budget theo *chi phí nhân* (Servo/CEF đắt, WebKit rẻ hơn vì
  dùng chung network process và thư viện hệ thống) thay vì đếm tab thuần.
  `perf.rs` đã có khung budget — mở rộng nó thành nguồn sự thật duy nhất.
- Nhân đắt chỉ spawn khi cần và **chết khi rảnh** (CEF đã làm; Servo chết theo
  tab ngủ/đóng). Không giữ helper ấm "cho nhanh" trên máy này.
- Crash một renderer chỉ giết một tab; crash helper CEF giết mọi tab CEF —
  chấp nhận được nếu shell tự khởi động lại helper và khôi phục các tab CEF
  từ session metadata (đường này cần test riêng, mục 10).

### 2.2 WebKitGTK: giữ trong shell, bật sandbox, cân nhắc GTK4 sau

Upstream đã là đa process: UI process (shell) + web process cho từng view/
site + network process dùng chung; process-swap khi điều hướng cross-site.
Giới hạn số web process bằng API đã bị deprecated từ 2.26 và thành no-op vì
lý do bảo mật [W5] — tức là **không bóp được WebKit xuống ít process hơn
bằng API**; đòn bẩy duy nhất là ngủ/đóng WebView (đã có) và không tạo
WebView cho tab ngủ (đã có).

Việc cần làm: gọi `webkit_web_context_set_sandbox_enabled(true)` trước khi
web process đầu tiên sinh ra. Trên API 4.1 sandbox (bubblewrap) mặc định tắt
và app phải tự bật [W3][W4]; rủi ro chính là WebRTC (ICE trong web process
khi build libnice cũ bị `--unshare-net` chặn) và đường dẫn dữ liệu ngoài
profile cần `add_path_to_sandbox`. Phải test trên đúng bản WebKitGTK của PC
trước khi chốt mặc định.

GTK4 + webkitgtk-6.0 là hướng dài hạn đúng (sandbox bắt buộc, process-swap
bắt buộc, `NetworkSession` thay WebsiteDataManager, DMA-BUF texture builder
chuẩn GTK4 [W2][W6]) nhưng là một đợt port UI lớn, không phải điều kiện để
kiến trúc đa nhân bền. Xếp cuối lộ trình, đánh giá riêng.

### 2.3 CEF: một helper dùng chung là đúng, sửa sandbox + frame

Một browser process CEF host nhiều browser OSR là mô hình upstream khuyến
nghị; renderer/GPU/network là subprocess riêng, mặc định một renderer cho
mỗi origin, `--process-per-site` gộp cùng site để tiết kiệm RAM — đánh đổi
cô lập yếu hơn site-isolation đầy đủ của Chrome [C1][C5]. Với trần renderer
2 trên i3, đây là đánh đổi đúng cho máy này, nhưng phải ghi rõ: hai tab khác
site có thể chung renderer khi chạm trần, và sandbox là hàng rào còn lại —
mà sandbox đang tắt.

**Bật sandbox CEF là việc bảo mật quan trọng nhất của cả kế hoạch.** Hiện
`no_sandbox=true` nghĩa là renderer chạy JS của web với quyền của user.
Trên Linux, Chromium sandbox dùng user namespace không đặc quyền nếu kernel/
AppArmor cho phép, không thì cần `chrome-sandbox` setuid root đóng trong
.deb [C2]. Ubuntu mới hạn chế unprivileged userns qua AppArmor cho app không
có profile — phải kiểm chứng trên PC thật (helper có chạy được khi bỏ
`no-sandbox` không, GPU process có sống không) trước khi hứa. Nếu userns bị
chặn, đường setuid trong gói .deb là đường chuẩn của CEF trên Linux [C2].

Giữ helper tách khỏi shell (không nhúng libcef vào process GTK): crash CEF
không giết shell, đổi GPU switch/extension set chỉ cần restart helper, và
vòng đời message loop CEF không giành giật GTK main loop. Đây là quyết định
đúng đã có, không đập.

### 2.4 Servo: trần tab ngay, helper nhúng là đích thật

Một servoshell/tab cho cô lập crash hoàn hảo nhưng mỗi tab ~236MB nền +
screenshot poll. Giai đoạn 1 (không đập): trần **1 tab Servo thức** (tab
Servo thứ hai mở thì tab cũ ngủ), giữ Auto chỉ đưa Servo lên đầu ở trang
thật nhẹ như hiện tại. Thử `--multiprocess --sandbox` của servoshell
(content process riêng + gaol sandbox [S1][S2]) — nếu ổn định trên bản
0.9.0 đóng gói thì bật, vì single-process nghĩa là một trang độc/crash giết
cả tab và không có hàng rào hệ thống nào.

Đích thật là **một helper `shadow-servo` nhúng libservo** (crate `servo`,
`Servo` + nhiều `WebView`, `WebViewDelegate` nhận permission/navigation/
frame-ready [S3][S4]), nói chuyện với shell bằng cùng kiểu protocol
JSON-lines + frame như CEF helper. Lợi: một process cho mọi tab Servo
(WebRender dùng chung khi chung RenderingContext [S5]), frame-ready event
thay poll screenshot, permission prompt có cửa, cookie/storage do
`Opts.storage_directory` quyết định [S1]. Giá: API nhúng của Servo còn biến
động theo release (breaking change gần như mỗi tháng [S6]), build libservo
nặng, và phải tự làm input/IME/accessibility mà WebDriver đang gánh hộ.
Vì vậy đây là **spike có timebox**, không phải cam kết: nếu spike không đạt
tiêu chí (mục 10) thì Servo ở lại vai làn thử nghiệm trần 1 tab, và đó vẫn
là kiến trúc bền — chỉ là Servo không lớn lên được.

## 3. Profile / cookie / storage: riêng từng nhân, dính nhân theo host

Ba nhân dùng ba định dạng kho site-data không tương thích (Chromium profile,
WebKit SQLite + storage dir, Servo storage dir). Không có cách "dùng chung
một kho cookie" thật; chỉ có đồng bộ qua API:

- CEF: `CefCookieManager::VisitAllCookies/VisitUrlCookies/SetCookie/
  DeleteCookies/FlushStore` trên request context [C3 — header đóng gói].
- WebKit: `CookieManager` get/set cookie bất đồng bộ trên WebsiteDataManager.
- Servo: qua WebDriver có lệnh cookie của chuẩn WebDriver (kể cả cờ
  HttpOnly trong đối tượng cookie), nhưng servoshell hiện tại được ghi nhận
  là cookie chỉ trong process, không bền qua cái chết của process. Qua
  libservo, `storage_directory` là nơi chứa local storage + cookie [S1] —
  tính bền phải kiểm chứng trên bản đóng gói, không suy từ tài liệu.

Đồng bộ liên tục hai chiều là cái bẫy: xung đột ghi, cookie session vs bền,
SameSite/partitioned cookie, localStorage/IndexedDB không đi theo cookie nên
đăng nhập vẫn vỡ nửa vời, và bề mặt tấn công (một nhân bị chiếm đọc được
cookie của nhân kia qua kênh đồng bộ). **Quyết định: không đồng bộ liên
tục.** Thay bằng ba cơ chế rẻ và đoán được:

1. **Sticky engine theo host**: host nào đã đăng nhập/chạy tốt trên nhân nào
   thì Auto quay lại nhân đó (mở rộng health hiện tại thành "host này thuộc
   về nhân X" khi người dùng chốt hoặc khi fallback từng cứu trang). Session
   restore đã giữ preference theo tab — mở rộng sang theo host.
2. **Snapshot qua nhân hiện tại** (scroll/form/cookie không-HttpOnly) giữ
   nguyên, ghi rõ giới hạn HttpOnly trong UI khi chuyển nhân trang đã đăng
   nhập: "chuyển nhân có thể phải đăng nhập lại".
3. **Nhập cookie một lần theo origin, có nút bấm và đồng ý rõ ràng** (ví dụ
   "Mang đăng nhập example.com từ Chromium sang WebKit"): đọc qua API chính
   thức của nhân nguồn, ghi qua API nhân đích, chỉ cookie bền, báo số lượng.
   Đây là tính năng sau, không phải nền móng.

Xóa dữ liệu duyệt web phải xóa cả ba kho + DB shell trong một thao tác có
báo cáo từng phần; hiện tại đường xóa theo từng nhân chưa thống nhất — đưa
vào broker dữ liệu của shell (mục 5).

## 4. Đường frame / GPU

### 4.1 WebKit: đã là đường tốt nhất, chỉ cần xác minh không bị tắt

Ở chế độ accelerated, WebKitGTK luôn chuyển frame composited từ web process
sang UI process bằng DMA-BUF (GBM), import một lần, fence đồng bộ, không
copy pixel qua CPU [W1]. Shell không cần làm gì thêm ngoài: đảm bảo
`HardwareAccelerationPolicy` bật (đã có theo switch GPU), không để biến môi
trường kiểu `WEBKIT_DISABLE_DMABUF_RENDERER` lọt vào, và kiểm chứng trên PC
là đường DMA-BUF thật sự chạy với R7 430 + Xwayland/Wayland (doctor hiện tại
nên thêm dòng này). Đây là lý do WebKit là nhân mặc định: frame không tốn
CPU của i3.

### 4.2 CEF OSR: tối ưu đường CPU trước, DMA-BUF là thăm dò

Hiện tại mỗi frame tốn: GPU process composite → đọc về CPU buffer BGRA →
copy + đổi kênh màu từng pixel trong helper → pipe qua stdout → pixbuf →
cairo scale/draw. Ở 1280×800×4B ≈ 4MB/frame, 20fps là ~80MB/s qua pipe cộng
hai lần copy trên CPU yếu — đây là chi phí thật, và `windowless_frame_rate
= 20` đang là trần cảm nhận cho video/animation CEF.

Thứ tự tối ưu không cần upstream:

1. Bỏ vòng đổi BGRA→RGBA: cairo `ARGB32` trên little-endian chính là BGRA
   trong bộ nhớ; vẽ thẳng buffer CEF, chỉ ép alpha khi cần.
2. Chỉ gửi **dirty rects** (OnPaint đã cho) thay vì full frame; phía shell
   giữ pixbuf bền và cập nhật vùng bẩn.
3. Chuyển frame qua **memfd/shm ring** (fd truyền qua socketpair lúc spawn,
   hoặc memfd + thông báo qua pipe hiện tại) thay vì pipe byte: bỏ một lần
   copy kernel và trần băng thông pipe.
4. `windowless_frame_rate` thích ứng: 60 khi tab active + đang có animation/
   video, thấp khi tĩnh, 0/`WasHidden` khi nền (đã ẩn tab nền). Kèm
   `external_begin_frame_enabled` + `SendExternalBeginFrame` để shell nhịp
   theo vsync 75Hz thay vì CEF tự chạy 20Hz [C3 — header đóng gói].
5. Resize: giữ frame cũ scale tạm (đã có letterbox không méo) và debounce
   `WasResized`.

Về shared texture: header CEF 158 đóng gói có
`cef_accelerated_paint_info_t` với plane DMA-BUF (fd/stride/offset/modifier)
cho Linux, nhưng chú thích của `shared_texture_enabled` vẫn ghi "currently
only supported on Windows (D3D11)" [C3]. Báo cáo bên thứ ba cuối 2026 cho
thấy `OnAcceleratedPaint` DMA-BUF trên Linux đã chạy được ở một số bản CEF
156+ với GPU process thật, và cũng có báo cáo bật cờ mà vẫn chỉ nhận
`OnPaint` khi không có GPU [C6]. Kết luận: **spike thăm dò có tiêu chí
dừng** — bật `shared_texture_enabled`, đếm callback trên PC thật với R7 430;
nếu có DMA-BUF thì helper copy GPU→texture của mình trong callback (handle
chỉ sống trong callback) rồi gửi fd qua SCM_RIGHTS cho shell import bằng
EGL/GdkDmabufTexture (GTK3 hạn chế hơn GTK4 ở bước import). Nếu không có
callback, đường CPU tối ưu ở trên là đáp án và không quay lại chuyện này
mỗi release.

### 4.3 Servo: bỏ screenshot là điều kiện để Servo mượt

Screenshot PNG + base64 + decode là trần ~2–6fps cảm nhận và ăn CPU cả hai
phía (số đo ở `docs/SERVO-LAG-2026-12-22.md`; nhịp poll hiện tại đã hạ
xuống 160ms thích ứng nên đỡ hơn baseline đó, nhưng kiến trúc vẫn là chụp
ảnh). Không có flag nào của servoshell biến nó thành đường frame thật.
Đường thật duy nhất là nhúng libservo: `notify_new_frame_ready` →
`WebView::paint` → `RenderingContext::present` [S3][S5], với
RenderingContext tùy biến vẽ vào GL của shell (GtkGLArea/FBO dùng chung
context EGL), hoặc tối thiểu offscreen context rồi đọc texture. Đây là cùng
một spike với mục 2.4 — gộp làm một quyết định.

## 5. Broker của shell: private, permission, dữ liệu

Một module trong shell (shadow-core cho logic, ui cho prompt) sở hữu:

- **Partition**: mỗi tab thuộc `Normal` hoặc `Private`. Mọi quyết định
  (ghi lịch sử, session, lưu mật khẩu, permission nhớ lâu, cookie bền) tra
  partition trước. Private tab không bao giờ vào `session_tabs`/history.
- **Permission store**: khóa (origin, feature, partition) → allow/deny/hỏi
  lại, chỉ nhớ lâu ở Normal. Prompt một UI duy nhất, hàng đợi một prompt một
  lúc, tự deny khi tab đóng/điều hướng.
- **Data broker**: xóa lịch sử/cookie/storage theo khoảng thời gian hoặc
  theo site, gọi xuống từng nhân và báo cáo phần nào xóa được/không.

### 5.1 Private mode theo nhân

- **WebKit**: một `WebContext` ephemeral dùng chung cho mọi tab private
  (WebsiteDataManager ephemeral: không ghi gì xuống đĩa [W2]). Chia sẻ một
  context private là đúng ngữ nghĩa Chrome incognito (các tab private thấy
  nhau, đóng hết thì sạch). Đóng tab private cuối cùng → hủy context.
- **CEF**: `CefRequestContext` riêng với `cache_path` rỗng = incognito,
  storage trong RAM, không persist profile data (dữ liệu cấp cài đặt ở
  root_cache_path vẫn ghi [C4]). Helper cần thêm lệnh tạo browser với
  context private và hủy context khi hết tab. Cookie manager của context
  này tách hẳn context thường.
- **Servo**: servoshell `--temporary-storage` (dữ liệu không bền qua restart
  [S2]) cho process tab private; qua libservo là `storage_directory = None`
  (thư mục tạm [S1]). Vì mỗi tab Servo một process, private Servo tự nhiên
  cách ly từng tab — khác ngữ nghĩa hai nhân kia, ghi rõ trong UI hoặc chấp
  nhận.

Router: tab private vẫn Auto như thường, nhưng health/sticky **không ghi**
từ phiên private (không để private rò sang profile thường qua luật chọn
nhân), và extension mặc định tắt trong private như Chrome.

### 5.2 Permission prompt theo nhân

Feature tối thiểu: camera, mic, chia sẻ màn hình, vị trí, thông báo,
clipboard đọc, pointer lock, DRM/EME, truy cập storage bên thứ ba.

- **WebKit**: `permission-request` signal cho từng loại
  (UserMedia/Geolocation/Notification/PointerLock/DeviceInfo/Clipboard/
  MediaKeySystem/WebsiteDataAccess…) [W7]. Adapter: tra broker → allow/deny
  ngay, hoặc giữ request object và hiện prompt rồi trả lời. Vị trí cần
  GeolocationManager cấp tọa độ (GeoClue/portal) — nếu không có nguồn vị
  trí thật thì deny kèm lý do, không bịa tọa độ. Thông báo đi qua
  Gio.Notification/xdg-desktop-portal của shell.
- **CEF**: `OnRequestMediaAccessPermission` và `OnShowPermissionPrompt` đã
  có sẵn trong helper, hiện deny ngay [C3]. Đích: helper gửi event kèm
  prompt_id, **giữ callback**, shell hỏi broker/người dùng, gửi lệnh trả
  lời xuống helper để `Continue(ACCEPT/DENY)` hoặc media `Continue(mask)/
  Cancel`. Cần timeout phía helper (tab đóng → deny) để callback không treo.
  Loại quyền CEF liệt kê sẵn trong `cef_permission_type_t` (geolocation,
  notifications, mic/camera stream, clipboard, pointer lock, protected
  media…) khớp gần hết danh sách trên.
- **Servo**: chỉ qua libservo `WebViewDelegate::request_permission`
  (allow/deny theo feature [S3][S4]). Qua WebDriver: không có cửa — Servo
  giữ deny-all và router né Servo cho host từng xin quyền (meet, bản đồ…),
  hoặc UI nói thẳng "nhân này chưa hỏi quyền được, chuyển nhân?".

Mặc định vẫn fail-closed: chưa có quyết định của người dùng thì deny, và
deny của người dùng được nhớ theo origin ở Normal để trang không hỏi lại
mỗi lần tải.

## 6. Router Auto: giữ deterministic, thêm tín hiệu thật

Giữ khung hiện tại (bảng host + health + ép thủ công thắng tất cả). Thêm
theo thứ tự giá trị:

1. **Sticky host→nhân** (mục 3) và **luật người dùng theo host** thắng
   bảng host cứng.
2. **Nhu cầu tính năng của trang**: extension bật → CEF; host từng xin
   camera/mic/vị trí → nhân có permission prompt; DRM/Widevine → nhân nào
   kiểm chứng được là phát được (CEF đóng gói có Widevine hay không phải
   kiểm chứng, không suy); WebRTC → CEF/WebKit tùy kiểm chứng sandbox.
3. **Áp lực tài nguyên**: RAM trống thấp / đã có helper CEF đang chạy /
   Servo đang thức → ưu tiên nhân đã ấm và rẻ, hoãn spawn nhân đắt cho
   trang thường. Đây là tín hiệu mà bảng host tĩnh không có.
4. **Khả năng theo phiên bản nhân**: bảng capability có version (nhân nào
   làm được gì ở bản đóng gói hiện tại) để router không hứa điều nhân
   không làm được — ví dụ extension (mục 7), permission Servo, cookie bền
   Servo.
5. Health: giữ cooldown, nhưng phân biệt *lỗi mạng/trang* với *nhân crash/
   không render* — hiện tại fallback có thể khóa nhân vì lỗi không phải của
   nhân. Chỉ failure kind thuộc nhân mới ghi health.

Không học máy, không điểm số mờ: mọi quyết định router phải giải thích được
bằng một dòng lý do như hiện tại (`RoutePlan.reason`) — đó là tính năng,
không phải hạn chế.

## 7. Extension: sự thật khó nghe về CEF hiện tại

- API extension kiểu Alloy (`CefRequestContext::LoadExtension`,
  `CefExtension`) **đã bị gỡ từ CEF M128**; header 158 đóng gói không còn
  `cef_extension*.h` và không có `LoadExtension` [C3][C7].
- Chrome extension API đầy đủ chỉ hỗ trợ với **Chrome style**
  browser/window; **windowless (OSR) luôn là Alloy style** theo header
  (`runtime_style`: "Alloy style will always be used if
  windowless_rendering_enabled is true") [C3][C7].
- Hệ quả: đường `--load-extension` hiện tại trong helper OSR Alloy-style
  **rất có thể không nạp extension nào cả** (switch của Chromium bị runtime
  Alloy bỏ qua), dù settings/consent phía shell đã làm tử tế. Đây là điều
  phải kiểm chứng đầu tiên bằng một extension unpacked tối thiểu có dấu
  hiệu quan sát được (content script đổi DOM / background log), trước mọi
  lời hứa "bật extension thì ép Chromium".

Các đường khả thi, xếp theo chi phí:

1. **Chấp nhận subset tự chế xuyên nhân**: content script + CSS + chặn
   request theo danh sách (kiểu uBlock rút gọn) do shell tiêm: WebKit qua
   `UserContentManager` (user script/style/content filter biên dịch sẵn
   [W8]), CEF qua execute-JS lúc document-start tương đương, Servo qua user
   script (servoshell từng có `--userscripts`, bản mới chuyển sang
   UserContentManager của libservo [S6]). Không phải Chrome extension,
   không chạy được extension đóng gói sẵn, nhưng phủ nhu cầu thật (chặn
   quảng cáo cơ bản, userscript) trên cả ba nhân với một định dạng.
2. **Làn CEF Chrome-style cửa sổ riêng** cho tab cần extension thật: mất
   tích hợp shell (tab strip, omnibox của ShadowBrowser không điều khiển
   được cửa sổ Chrome đó), đổi lại extension Chrome chạy thật. Chỉ đáng nếu
   nhu cầu extension đóng gói là thật và thường xuyên.
3. **WebKit WebExtensions API mới** (WebExtension từ 2.52, context còn
   unstable ở 2.56 [W8]): theo dõi, kiểm tra bản WebKitGTK trên PC; chưa
   phải nền để xây ngay.
4. Servo: không có WebExtension; chỉ userscript như đường 1.

Router giữ luật "extension bật → Chromium" chỉ sau khi kiểm chứng đường
nào trong các đường trên là thật; nếu không, đổi nhãn tính năng thành đúng
subset nó làm được.

## 8. Mật khẩu / vault

Giữ vault ở shell, không bao giờ đưa khóa hay DB mật khẩu cho process nhân.
Ba việc theo thứ tự:

1. **Khóa vault ra khỏi thư mục profile**: ưu tiên Secret Service (keyring)
   — crate `keyring` đã là dependency cho nhập Chrome — với fallback file
   0600 khi không có secret service, và đường di trú không mất mật khẩu cũ.
   Hiện tại khóa + DB cùng thư mục nghĩa là mã hóa chỉ chống đọc rời từng
   file.
2. **Autofill/lưu qua script tiêm ở isolated world** nơi nhân hỗ trợ
   (WebKit user script world riêng qua UserContentManager; CEF execute JS
   trong frame — trang có thể quan sát, nên chỉ điền khi người dùng bấm,
   không tự điền lúc tải trang; Servo qua WebDriver execute tương tự).
   Nhận diện form đăng nhập là heuristic dễ sai: bắt đầu bằng "điền khi bấm
   nút trên thanh địa chỉ" + "đề nghị lưu sau khi submit thấy mật khẩu",
   không tự động hóa toàn phần.
3. Private: không đề nghị lưu, không autofill trừ khi người dùng mở vault
   thủ công trong phiên đó.

## 9. Thứ tự làm đề xuất

Mỗi bước độc lập, xong là dùng được, không bước nào bắt buộc đập bước trước:

- **P0 — Kiểm chứng sự thật (rẻ, quyết định mọi thứ sau):**
  extension CEF có nạp thật không (mục 7); CEF bỏ `no-sandbox` có chạy trên
  PC không (userns/AppArmor/setuid); WebKit sandbox bật có vỡ WebRTC/
  download không; WebKit DMA-BUF có chạy thật không; Servo
  `--multiprocess --sandbox` có ổn không; cookie Servo có bền qua restart
  process với `--config-dir` hiện tại không. Ghi kết quả vào bảng capability.
- **P1 — Bảo mật + private + permission:** bật sandbox CEF/WebKit theo kết
  quả P0; partition Private cho WebKit (ephemeral) + CEF (request context
  incognito) + Servo (temporary); permission broker + prompt cho WebKit/CEF,
  Servo deny rõ ràng; khóa vault sang Secret Service.
- **P2 — Frame CEF + router:** dirty-rect + bỏ đổi kênh màu + shm ring +
  frame rate thích ứng/external begin frame; sticky host→nhân; budget RAM
  xuyên nhân; health phân biệt loại lỗi.
- **P3 — Spike Servo helper nhúng libservo** (timebox, tiêu chí ở mục 10)
  và **spike CEF DMA-BUF** trên PC thật. Cả hai đều có đường lui rõ ràng.
- **P4 — Extension subset xuyên nhân** (content script/filter) hoặc làn
  Chrome-style, tùy nhu cầu thật sau P0; autofill bấm-để-điền.
- **P5 — Đánh giá port GTK4/webkitgtk-6.0** như một dự án riêng, khi các
  làn trên đã ổn định.

## 10. Rủi ro và tiêu chí dừng

| Rủi ro | Hậu quả | Cách chặn |
|---|---|---|
| Extension CEF hiện tại không chạy mà UI vẫn hứa | Router ép Chromium vô ích, mất niềm tin | P0 kiểm chứng trước mọi việc khác; đổi nhãn theo sự thật |
| Bật sandbox CEF vỡ GPU/WebRTC trên Ubuntu/AppArmor | Nhân tương thích chết | P0 thử trên PC; đường lui setuid `chrome-sandbox` trong .deb; giữ switch tắt khẩn cấp có ghi log |
| Helper CEF crash giết mọi tab CEF | Mất phiên làm việc làn Chromium | Tự restart helper + khôi phục tab từ metadata; test kill helper giữa chừng |
| Đồng bộ cookie xuyên nhân gây vỡ đăng nhập/rò rỉ | Hỏng cả ba profile | Không đồng bộ liên tục (mục 3); chỉ nhập một lần có đồng ý |
| Spike libservo ngốn thời gian, API đổi mỗi release | Servo không bao giờ xong | Timebox + tiêu chí: 2 tab một process, frame-ready không screenshot, permission delegate chạy, cookie bền — thiếu một là dừng, Servo ở vai làn nhẹ trần 1 tab |
| DMA-BUF CEF không có callback trên R7 430 | Tốn công vô ích | Spike đếm callback trước khi viết đường import; đường CPU P2 là đáp án mặc định |
| Private rò qua health/session/history | Private thành giả | Partition tra ở mọi đường ghi; test: duyệt private xong kiểm tra DB + ba kho nhân không đổi |
| Permission callback CEF treo khi tab đóng | Helper kẹt, trang treo promise | Timeout + deny khi tab đóng/điều hướng, phía helper tự dọn |
| RAM: ba nhân cùng ấm trên 10GB | Swap, giật toàn máy | Budget xuyên nhân (P2), trần Servo thức, CEF renderer 2, ngủ tab giữ nguyên |
| Port GTK4 làm giữa chừng | UI vỡ diện rộng | Để P5, không trộn với đập kiến trúc nhân |

## 11. Nguồn

Code và tài liệu trong repo: `crates/shadow-core/src/{engine,health,tab,
paths,settings,crypto,storage}.rs`,
`crates/shadowbrowser/src/engines/{mod,cef,servo}.rs`,
`crates/shadowbrowser/src/ui/{servo_worker,viewport}.rs`,
`crates/shadowbrowser/src/ui/app/{webkit_engine,servo_cef,tabs}.rs`,
`native/cef/shadow_cef.cc`, `docs/SERVO-LAG-2026-12-22.md`,
`docs/CEF-PERMISSION-DOWNLOAD.md`, `docs/WEBKIT-SHORTCUT-PERMISSION.md`.

CEF/Chromium:

- [C1] CEF General Usage — process model, OSR:
  https://chromiumembedded.github.io/cef/general_usage.html
- [C2] CEF Sandbox setup (Linux: userns / chrome-sandbox setuid):
  https://chromiumembedded.github.io/cef/sandbox_setup.html
- [C3] Header CEF 158.0.7 đóng gói trong repo:
  `engines/chromium/cef_binary_158.0.7+g8900448+chromium-158.0.8127.108_linux64_minimal/include/`
  (`cef_render_handler.h`, `internal/cef_types_linux.h`,
  `cef_request_context.h`, `cef_cookie.h`, `cef_permission_handler.h`;
  không có `cef_extension*.h`/`LoadExtension`).
- [C4] `cef_settings_t`: cache_path rỗng = incognito, root_cache_path:
  https://cef-builds.spotifycdn.com/docs/154.0/structcef__settings__t.html
- [C5] Chromium process model & site isolation:
  https://chromium.googlesource.com/chromium/src/+show/main/docs/process_model_and_site_isolation.md
- [C6] Báo cáo `OnAcceleratedPaint` DMA-BUF Linux (bên thứ ba, 12/2026):
  https://github.com/b-editor/beutl/issues/5809 và
  https://github.com/b-editor/beutl/issues/5775
- [C7] CEF issue 3685 — Alloy bootstrap/extension API gỡ từ M128, Chrome
  extension API chỉ Chrome style:
  https://github.com/chromiumembedded/cef/issues/3685

WebKitGTK:

- [W1] Graphics — DMA-BUF renderer, accelerated vs non-accelerated:
  https://docs.webkit.org/Ports/WebKitGTK%20and%20WPE%20WebKit/Graphics.html
- [W2] WebsiteDataManager / ephemeral context:
  https://webkitgtk.org/reference/webkit2gtk/2.38.1/class.WebsiteDataManager.html
- [W3] WebContext — sandbox/process model API:
  https://webkitgtk.org/reference/webkit2gtk/2.34.6/WebKitWebContext.html
- [W4] Sandbox WebKitGTK mặc định tắt ở API 4.1, phải tự bật:
  https://blogs.gnome.org/mcatanzaro/2020/03/31/sandboxing-webkitgtk-apps/
- [W5] Web process count limit deprecated/no-op từ 2.26: cùng [W3] bản
  2.28.1: https://webkitgtk.org/reference/webkit2gtk/2.28.1/WebKitWebContext.html
- [W6] Migration GTK4/webkitgtk-6.0 — sandbox bắt buộc, NetworkSession:
  https://webkitgtk.org/reference/webkitgtk/stable/migrating-to-webkitgtk-6.0.html
- [W7] PermissionRequest và các loại request:
  https://webkitgtk.org/reference/webkitgtk/stable/iface.PermissionRequest.html
- [W8] UserContentManager (script/style/filter):
  https://webkitgtk.org/reference/webkit2gtk/2.37.1/class.UserContentManager.html

Servo:

- [S1] `Opts` — multiprocess, sandbox, storage/cache directory:
  https://doc.servo.org/servo/opts/struct.Opts.html
- [S2] servoshell `CmdArgs` — `--multiprocess`, `--sandbox`,
  `--temporary-storage`, `--webdriver`:
  https://doc.servo.org/servoshell/prefs/struct.CmdArgs.html
- [S3] `WebViewDelegate` — permission/navigation/frame-ready:
  https://doc.servo.org/servo/trait.WebViewDelegate.html
- [S4] `webview_delegate` — PermissionRequest allow/deny:
  https://doc.servo.org/servo/webview_delegate/index.html
- [S5] Paint/RenderingContext — WebRender dùng chung, present:
  https://doc.servo.org/paint/struct.Paint.html
- [S6] Blog Servo 2026 — userscripts/UserContentManager, breaking change
  embedding API: https://servo.org/blog/2026/04/30/march-in-servo/ và
  https://servo.org/blog/2026/06/30/may-in-servo/
