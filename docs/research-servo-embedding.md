# Nghiên cứu Servo embedding cho ShadowBrowser

Ngày: 22/12/2026. Phạm vi: chỉ nghiên cứu, không sửa code tính năng, không cài PC.
Đối chiếu: code hiện tại trong repo + tài liệu/repo chính thức Servo (URL ở cuối).

## 0. Kết luận ngắn

1. **API embedding chính thức đã có và dùng được**: crate `servo` trên crates.io
   (trước đây tên `libservo`, đổi tên khi lên crates.io ở 0.1.0, 04/2026).
   Bản mới nhất **0.9.0** (11/12/2026) — đúng bản servoshell đang bundle trong
   repo (`Servo 0.9.0-e6a7c8e27`, 137.655.448 B). `cargo add servo` là đường
   chính thức, kèm ví dụ `winit_minimal` trong repo servo/servo.
2. **Nhúng trực tiếp vào tiến trình GTK3 là khả thi**, nhưng không có widget
   GTK3 sẵn: `servo-gtk` (được Servo Book giới thiệu) là **GTK4**. Với GTK3
   phải tự viết lớp host: `Servo` + `WebView` + `RenderingContext` +
   delegate + chuyển input. Đây là việc cỡ vài trăm–1.000 dòng, không phải
   đập shell.
3. **Đường render quyết định fps**, có 3 nấc:
   - Nấc 1 (dễ, chắc chắn chạy): `OffscreenRenderingContext` →
     `read_to_image()` lấy RGBA thô → `Pixbuf` → `DrawingArea` như hiện tại.
     Bỏ được PNG encode/decode + base64 + HTTP WebDriver — đúng 3 chi phí
     đang bóp trần 5–9fps. Còn lại 1 lần copy CPU 8,3MB/frame ở 1920×1080.
   - Nấc 2 (GPU thật): texture chia sẻ giữa context GL của Servo (surfman/
     EGL) và `GtkGLArea` của GTK3, hoặc dma-buf + EGLImage. API công khai
     **không** phơi sẵn đường này; phải tự viết `RenderingContext` tùy biến
     hoặc export dma-buf bằng EGL sau `WebView::paint`. Làm được (servo-gtk
     GTK4 và vài browser cộng đồng đã làm), nhưng là phần rủi ro nhất.
   - Nấc 3 (kiến trúc đích nếu đi xa): helper subprocess như CEF helper hiện
     tại + dma-buf qua SCM_RIGHTS. Giữ cách ly crash theo tab như hiện nay.
4. **Đánh đổi lớn nhất của nhúng in-process: crash Servo = crash cả browser**,
   và `WebView` là `Rc<RefCell<…>>` (không `Send`) nên phải sống trên main
   thread GTK, `spin_event_loop` chạy trên main thread. Hiện tại mỗi tab
   Servo là 1 process giết được; nhúng thẳng mất tính chất đó trừ khi bật
   multiprocess (feature riêng, content process re-exec chính binary).
5. **Không build trên PC đích**: ổ còn 9,7GB, build Servo từ source cần
   repo lớn + target nhiều GB (target của chính ShadowBrowser trên máy trợ
   lý đã 18GB). Build trên máy trợ lý/CI rồi ship binary như hiện tại.
   Binary sẽ phình từ 7,4MB lên cỡ servoshell (~131MiB chưa strip) nhưng
   **bỏ được bundle servoshell 133,5MiB** nên tổng gói gần như không đổi.
6. Servo 0.9 vẫn là **tech demo**: Google Docs load được (cần cờ
   experimental), Cloudflare challenge hiện widget nhưng verify không qua,
   trang download vẫn cảnh báo đừng đăng nhập ngân hàng. Giữ WebKitGTK+CEF
   làm nhân chính, Servo cho trang nhẹ là đúng vị trí.

**Đề xuất**: spike nấc 1 trước (đo fps thật trên PC), đạt ngưỡng thì mới
quyết nấc 2/3. Chi tiết spike + tiêu chí ở mục 9.

## 1. Hiện trạng trong repo (đọc code 22/12/2026)

- `crates/shadowbrowser/src/engines/servo.rs` (678 dòng): spawn
  `servoshell --headless --enable-experimental-web-platform-features
  --window-size=… --webdriver=<port>`, mỗi tab 1 process group, điều khiển
  qua WebDriver HTTP tự viết (không crate HTTP). Frame = `GET /screenshot`
  → base64 PNG (~690KiB body ở 1920×1080 theo comment trong code) → decode.
- `crates/shadowbrowser/src/ui/servo_worker.rs` (1.333 dòng): thread riêng
  sở hữu session, pacing screenshot theo EMA chi phí đo được; comment ghi
  screenshot ~50–80ms trên i3-4350, trần thực tế ~9fps ở 1280×800, ~5fps ở
  1920×1080. Input chuột/phím qua WebDriver `/actions`, scroll qua
  `window.scrollBy` bằng execute/sync (không phải wheel event thật).
- `crates/shadowbrowser/src/ui/viewport.rs`: `DrawingArea` + `Pixbuf`,
  decode PNG bằng `PixbufLoader` (`servo_cef.rs:808`). **Không có
  `GtkIMContext`** ở viewport — tiếng Việt hiện đi qua key event thường.
- Profile: đã trỏ `--config-dir` + `XDG_DATA_HOME/CACHE_HOME` vào profile
  ShadowBrowser; comment trong `servo.rs` ghi cookie Servo không sống qua
  process death. Nguyên nhân một phần nằm ở chính app: `shutdown()` gửi
  DELETE rồi `SIGKILL` cả process group ngay — Servo ghi cookie/HSTS/auth
  lúc shutdown sạch, bị giết cứng là mất (bằng chứng ở mục 6).
- Baseline đo thật (`docs/SERVO-LAG-2026-12-22.md`, PC i3-4350): session
  ~0,83s, screenshot 49–138ms ở 1280×800, RSS 236MB trống → ~425MB sau
  3 trang, idle CPU 0,33%/core. Lag cảm nhận chính là nhịp poll screenshot,
  không phải bản thân Servo chậm.

## 2. API/crate embedding chính thức

- Crate tên **`servo`** (không còn `libservo` — đổi tên trong đợt lên
  crates.io, Servo 0.1.0 tháng 04/2026). Từ 0.1.0 mỗi tháng 1 release,
  crate crates.io khớp bản GitHub/servoshell. 0.9.0 ra 11/12/2026, 585
  commit từ 0.8.0. MSRV khai 1.88; workspace Servo tránh Rust 1.90 vì
  miscompilation đã biết — pin toolchain khi build.
- Mô hình API (doc.servo.org, trang crate `servo`):
  1. Implement `EventLoopWaker` — `wake()` phải đảm bảo
     `Servo::spin_event_loop()` được gọi (với GTK: `glib::idle_add` /
     channel về main loop).
  2. `ServoBuilder` tạo `Servo`, tùy chọn `ServoDelegate`, `Opts`
     (gồm `config_dir`, `temporary_storage`, `multiprocess`…) và
     `Preferences` (bật experimental features, pref WebGL2/WebGPU…).
  3. Tạo `RenderingContext` (3 bản dựng sẵn ở mục 3, hoặc tự implement).
  4. `WebViewBuilder` (Servo + RenderingContext + `WebViewDelegate`) tạo
     `WebView` cho mỗi tab. Delegate bắt buộc xử lý tối thiểu
     `notify_new_frame_ready` → `WebView::paint()` →
     `RenderingContext::present()`.
  5. Forward input bằng `WebView::notify_input_event(...)`, điều hướng
     bằng `WebView::load(...)`, rồi `spin_event_loop`.
- `WebView` là handle `Rc<RefCell<WebViewInner>>`: clone = thêm handle,
  drop handle cuối = đóng webview. Hệ quả: **không Send, sống trên thread
  tạo ra nó** — với GTK3 là main thread. Mọi callback delegate cũng về
  thread đó. Đây là ràng buộc kiến trúc cứng, không lách bằng thread riêng
  như `servo_worker` hiện tại được.
- Delegate lo: điều hướng/title/favicon/status, dialog
  alert/confirm/prompt, context menu, file picker, HTTP auth, permission,
  popup `window.open`, embedder control (`<select>`, IME — mục 5),
  intercept request (`load_web_resource` — chặn được subresource, đủ cho
  adblock kiểu fork servo-gtk của Kestrel đã làm).
- Ngoài Rust API còn có **C API** (0.9.0 cho embedder tự quyết thời điểm
  vẽ frame) — không cần cho ShadowBrowser vì shell đã là Rust.
- Ví dụ chính thức tối thiểu: `components/servo/examples/winit_minimal.rs`
  trong repo servo/servo. Servo Book thừa nhận "work is still ongoing to
  make Servo consumable as a webview library" và giới thiệu 2 đường bên
  thứ ba: `tauri-runtime-verso` và **`servo-gtk` (GTK4)**.

### servo-gtk (nacho/servo-gtk) — tham chiếu quan trọng nhất cho GTK

- Widget GTK4, render OpenGL tăng tốc, HiDPI đúng devicePixelRatio, zoom,
  keyboard mapping đầy đủ, dialog/file chooser/auth/permission/context
  menu/popup native, user script/style, có cả C ABI + GObject
  Introspection. 99 commit, 0 release/tag — dự án trẻ, API chưa đóng băng.
- **Kiến trúc của nó không phải in-process thuần**: thư viện chạy Servo
  trong **subprocess** bằng cách re-exec chính binary của app
  (`run_as_runner_if_requested()` phải gọi đầu tiên trong `main()`), giao
  tiếp qua IPC (`proto/ipc.proto`). Tức là ngay cả widget GTK "chính
  thống" nhất cũng chọn cách ly process — trùng hướng CEF helper mà
  ShadowBrowser đã có.
- Tác giả (kỹ sư Amazon, từng làm WebKitGTK) kết luận Servo "chưa sẵn sàng
  production cho nhu cầu của họ" nhưng nhúng thử chỉ mất vài ngày. Đọc
  code servo-gtk là đường tắt tốt nhất để học cách nối GL context + IME +
  input cho GTK, kể cả khi tự viết bản GTK3.
- Không dùng thẳng được cho ShadowBrowser hiện tại vì shell là GTK3
  (`gtk 0.18.2`, `webkit2gtk 2.0.1`). Lên GTK4 là đập shell + đổi
  WebKitGTK sang webkitgtk-6.0 — ngoài phạm vi spike.

## 3. Render surface / GPU / texture chia sẻ

Servo render bằng **WebRender** (GPU rasterizer gốc Firefox) trên
**OpenGL/GLES qua surfman** (thư viện surface/context của Servo). Không có
đường wgpu cho việc trình bày trang; wgpu chỉ nằm trong WebGPU của trang
(mục 7). Trên R7 430/Mesa 26.3.2, GL/EGL là đường chín nhất — Vulkan 1.3
không giúp gì cho WebRender hiện tại.

`RenderingContext` là trait công khai quản lý GL/GLES context. Ba bản
dựng sẵn:

| Context | Cách dùng | Hợp với ShadowBrowser? |
|---|---|---|
| `WindowRenderingContext` | surfman tạo GL context + surface từ `raw-window-handle`, vẽ **toàn bộ cửa sổ** | Không: chrome UI GTK chiếm phần trên cửa sổ |
| `OffscreenRenderingContext` | FBO offscreen gắn trên 1 `WindowRenderingContext` cha; `read_to_image()` đọc RGBA về RAM | Có cho nấc 1; câu hỏi mở ở dưới |
| `SoftwareRenderingContext` | GL phần mềm (llvmpipe), đọc ảnh về RAM | Chỉ để test; đốt CPU i3-4350, không ship |

Điểm cần kiểm chứng trong spike: `OffscreenRenderingContext` cần parent
`WindowRenderingContext`, mà parent cần raw window handle của cửa sổ GTK.
Trên Wayland, surfman tạo EGL surface trên `wl_surface` mà GTK cũng đang
sở hữu — nếu parent không bao giờ `present` thì có an toàn không? Bằng
chứng gián tiếp cho thấy chưa trơn: một browser cộng đồng (rumb/GPUI) phải
**fork Servo** thêm `WindowRenderingContext::new_offscreen_only` để có GPU
context thật mà không trình bày lên cửa sổ ai cả. Nếu upstream 0.9.0 chưa
có đường offscreen-only sạch, lựa chọn là: (a) truyền handle cửa sổ GTK và
không present parent (thử nghiệm), (b) tự implement `RenderingContext`
bọc EGL context tự tạo, (c) patch/fork nhỏ. Spike phải trả lời câu này
trước tiên vì nó quyết định toàn bộ phần còn lại.

Các nấc trình bày frame, chi phí ở 1920×1080×4B = 8,3MB/frame:

- **Hiện tại**: software render headless + PNG encode (150–354KB) + base64
  (+33%) + HTTP + PNG decode GTK. Trần đo được 5–9fps.
- **Nấc 1 — readback RGBA**: WebRender GPU vẽ vào FBO →
  `read_to_image()` copy về RAM (8,3MB) → `Pixbuf::from_bytes` (tránh copy
  thêm nếu quản lý lifetime đúng) → cairo vẽ. Ở 60fps là ~500MB/s copy +
  upload lại khi composite; i3-4350/R7 430 có thể gánh trang nhẹ–vừa,
  nhưng đây vẫn là 2–3 lượt qua framebuffer (GPU→RAM→GPU). Kỳ vọng thực tế
  30–60fps trang thường, cần đo thật — đây là mục tiêu spike.
- **Nấc 2 — texture chia sẻ cùng process**: Servo vẽ vào texture trong
  EGL context của surfman; `GtkGLArea` (GTK3 có sẵn) vẽ quad bằng texture
  đó nếu hai context **share group** (cùng EGL display, share context).
  Trait `RenderingContext` có `create_texture`/`destroy_texture` cho
  surface của WebGL, nhưng không phơi texture của frame trang cho embedder.
  Muốn zero-copy phải tự implement context hoặc gọi GL trực tiếp sau
  `paint()` (blit FBO sang texture của mình trong cùng context, rồi GTK
  sample). Khả thi nhưng chạm unsafe EGL/GLX/Wayland, dễ vỡ khi Servo đổi
  nội bộ paint.
- **Nấc 2b — dma-buf**: sau `paint()`, blit sang texture riêng, export
  bằng `EGL_MESA_image_dma_buf_export` + fence sync fd; phía GTK import
  EGLImage vào `GtkGLArea`. Mesa trên R7 430 hỗ trợ; GTK blog xác nhận
  đường dma-buf→EGLImage→GL texture chạy trên Wayland, X11 backend GLX thì
  không import được (phải ép EGL). Browser cộng đồng rumb đã làm đúng
  đường này (Servo GL/EGL → dma-buf → wgpu Vulkan) và xóa hẳn readback.
  ShadowBrowser chạy Wayland/GNOME nên đường này mở; X11/Xvfb QA giữ
  fallback readback.
- **Nấc 3 — subprocess + dma-buf**: như 2b nhưng frame fd gửi qua
  SCM_RIGHTS từ helper. Giữ được: giết tab = giết process, crash không
  sập shell, profile riêng. Trả giá: tự viết IPC input/frame/delegate
  (servo-gtk đã chứng minh mô hình này chạy được với GTK4; ShadowBrowser
  đã có sẵn kinh nghiệm CEF helper + servo_worker để tái dùng khung).

Vsync/nhịp frame: embedder tự quyết khi `paint()` + `present()` theo
`notify_new_frame_ready`; gắn với frame clock GTK (`add_tick_callback`)
để khóa 75Hz màn hình, tránh vẽ thừa. Animation/rAF do Servo tự drive qua
refresh driver khi embedder spin event loop đều.

## 4. Input: chuột / phím / scroll

- Một cửa duy nhất `WebView::notify_input_event(InputEvent)` với các biến
  thể `MouseMove`, `MouseButton` (Down/Up — `Click` đã bị gỡ, click suy
  ra từ down+up), `Wheel` (scroll suy ra từ wheel, không còn
  `notify_scroll_event` riêng; 0.9.0 `WheelEvent::new` nhận modifiers,
  Shift+wheel cuộn ngang), `Keyboard` (kiểu `keyboard_types`: Key/Code/
  Modifiers), `Touch`, `Ime`, `EditingAction` (clipboard).
- So với hiện tại: bỏ được WebDriver `/actions` (mỗi click là 1 HTTP
  round-trip, comment code ghi ~24ms sau khi bỏ pause) và bỏ scroll giả
  bằng `window.scrollBy` — wheel thật cho scroll mượt + đúng trang có
  vùng cuộn lồng nhau, zoom Ctrl+wheel, v.v.
- Phím tắt shell: Servo echo lại phím không bị trang/Servo xử lý qua
  `WebViewDelegate::notify_keyboard_event` — đúng cơ chế để Ctrl+T/W/L
  không bị trang nuốt, thay hack hiện tại.
- Việc phải tự làm: map GDK keyval/keycode → `keyboard_types::Key/Code`
  (servo-gtk đã có bảng mapping đầy đủ kể cả F-key/Insert để tham khảo),
  tọa độ chuột theo device pixel + HiDPI scale, cursor shape từ delegate,
  focus (`WebView::set_focused`, bản mới tự throttle webview ẩn).

## 5. IME tiếng Việt

- API có sẵn: khi ô nhập trong trang focus, Servo gửi embedder control
  `InputMethodControl` (loại input, text hiện tại, insertion point, rect
  của ô, multiline, `allow_virtual_keyboard`) qua delegate
  show/hide embedder control. Embedder trả chữ bằng
  `InputEvent::Ime(ImeEvent::…)` gồm composition update/end; **0.9.0 thêm
  `ImeEvent::Commit`** gửi thẳng text đã commit (sửa IME OpenHarmony vỡ ở
  0.8.0) — đúng nhu cầu bộ gõ tiếng Việt commit từng cụm.
- Phía GTK3 phải tự nối `gtk::IMMulticontext`: `commit` → `ImeEvent::Commit`,
  `preedit-changed` → composition update, đặt `cursor_location` theo rect
  Servo báo để cửa sổ gợi ý Fcitx5/vietnamesekey hiện đúng chỗ. Hiện tại
  viewport không có IMContext nào nên đây là việc mới, nhưng là mẫu chuẩn
  GTK, cỡ 100–200 dòng.
- Rủi ro cần test tay trên PC: vietnamesekey (Fcitx5) gõ Telex trong
  `<input>`, `<textarea>`, contenteditable; preedit gạch chân; xóa lùi khi
  đang compose; chuyển focus omnibox ↔ trang không kẹt trạng thái IME.
  Đây là tiêu chí đạt/không đạt cứng của spike (mục 9), vì người dùng gõ
  tiếng Việt hằng ngày bằng chính bộ gõ của mình.

## 6. Cookie / storage / profile

- `Opts { config_dir, temporary_storage, .. }` qua `ServoBuilder::opts(...)`:
  trỏ `config_dir` vào `~/.local/share/shadowbrowser/servo` (hoặc thư mục
  profile hiện tại) là có profile bền: cookie, localStorage, IndexedDB,
  HSTS, HTTP auth. `temporary_storage: true` = phiên tạm không bền (hợp
  tab ẩn danh/test).
- **Cookie/HSTS/auth chỉ ghi đĩa lúc Servo shutdown sạch**; web storage ghi
  khi thay đổi. Bị SIGKILL/crash là mất cookie phiên đó (kinh nghiệm thực
  tế từ browser Skiff dùng Servo 0.7). Hệ quả trực tiếp cho ShadowBrowser:
  đường hiện tại giết process group bằng SIGKILL nên cookie không bền —
  nhúng embedded + shutdown sạch (drop Servo đúng trình tự) sửa được điểm
  này; nếu đi nấc 3 subprocess thì helper phải bắt SIGTERM → shutdown sạch
  → mới thoát, shell chờ có timeout rồi mới SIGKILL.
- API quản lý: `SiteDataManager` — liệt kê site có dữ liệu, xóa site data,
  clear cookies (cả public/private jar), xóa session cookie, get/set
  cookie theo URL. Đủ cho trang Cài đặt "xóa dữ liệu trang". HTTP cache
  nằm ở `NetworkManager`; cache đĩa là WIP sau pref
  `network_http_disk_cache` (0.9.0 servoshell đã ghi lúc thoát).
- Nhiều profile đồng thời (kiểu Chrome profile riêng) chưa phải API hạng
  nhất: 1 `Servo` instance = 1 config_dir. Muốn 2 profile phải 2 instance
  hoặc 2 process — thêm lý do nấc 3 hợp nếu sau này cần profile tách.
- Tab ẩn danh: private browsing có jar riêng trong cùng instance
  (SiteDataManager phân biệt public/private), cần kiểm chứng mức cách ly
  khi spike.

## 7. WebGL / WebGPU

- **WebGL1 bật mặc định** (nằm trong nhóm feature `default_web_features`
  từ 0.7.0). Chạy qua surfman context/adapter mà `RenderingContext` cung
  cấp (`connection()`/`adapter()` cho WebGL) — nấc 1 offscreen vẫn có
  WebGL GPU thật, khác hẳn headless software hiện tại.
- **WebGL2 sau pref `dom_webgl2_enabled`** (hoặc cờ experimental): 0.9.0
  three.js/Babylon/PlayCanvas render gần đúng trình duyệt khác, gồm
  lighting; vẫn ghi WIP trong changelog.
- **WebGPU sau pref `dom_webgpu_enabled`**/experimental: 0.9.0 demo cloth
  simulation chạy tốt trong servoshell. Backend là wgpu (Vulkan trên
  Linux) — R7 430 Vulkan 1.3/Mesa 26.3.2 đủ điều kiện, nhưng phải test
  thật vì driver AMD cũ + wgpu là tổ hợp dễ lộ lỗi; và WebGPU là bề mặt
  tấn công lớn, cân nhắc chỉ bật khi người dùng chủ động chọn nhân Servo.
- Media/MSE (YouTube) vẫn cần experimental features như hiện tại; video
  decode qua GStreamer (runtime dep `gst-plugins-*` ≥1.18) — bản nhúng
  thừa hưởng nguyên trạng, không tốt hơn servoshell ở điểm này.

## 8. Độ trưởng thành, giấy phép, dung lượng, rủi ro

### Trang thật chạy được tới đâu (0.9.0)

- Tốt: trang tĩnh/tin tức/docs (Wikipedia, HN đo thật trong repo), Google
  Docs **load** được với experimental (chưa có bằng chứng sửa văn bản
  dài ổn định), demo WebGPU/WebGL2, popover/dialog/form hiện đại.
- Chưa: Cloudflare challenge verify không qua (site sau Cloudflare coi như
  chặn), rich text contenteditable đang WIP, folder upload/accessibility/
  vertical writing sau cờ, HTTP cache đĩa WIP. Speedometer 3.1: 11,84
  (0.6.0: 7,66) — cải thiện nhanh nhưng vẫn xa Chrome/WebKit; RAM đỉnh
  benchmark 1.255MB (từ 4.883MB) cho thấy hướng đi đúng, chưa phải nhẹ.
- Kết luận vị trí: nhân cho trang nhẹ/đọc, **không** thay WebKit/CEF cho
  đăng nhập, ngân hàng, web app nặng. Trang download chính thức vẫn cảnh
  báo không đăng nhập ngân hàng bằng Servo.

### Giấy phép

- Servo: **MPL-2.0** (copyleft mức file: sửa file của Servo phải mở, app
  nhúng giữ giấy phép riêng — ShadowBrowser MIT không xung đột). Bundle
  kèm FreeType dual-license (ghi công hoặc chọn GPL cho phần đó).
  servo-gtk cũng MPL-2.0. Ship binary cần kèm license/notice của Servo +
  dependency (kiểm tra bằng cargo-deny khi đóng gói).

### Dung lượng / RAM / thời gian build

- Binary: servoshell 131MiB (137.655.448 B) + resources 2,3MiB là mốc
  trên cho phần Servo tĩnh trong binary shell; strip + tắt feature không
  dùng (multiprocess +~2MB nếu bật; web feature tắt được theo nhóm) giảm
  được một phần. Shell hiện 7,4MB → dự kiến ~120–140MB, nhưng bỏ bundle
  servoshell 133,5MiB nên **tổng gói servo gần như nguyên** (~138MiB
  giải nén theo `docs/PACKAGING.md`).
- RAM runtime: mốc đo thật 236MB trống/425MB sau 3 trang (process riêng).
  In-process 1 instance nhiều WebView chia sẻ font/cache/constellation nên
  rẻ hơn N process theo tab như hiện tại; nhưng RAM đó cộng thẳng vào
  shell và không trả lại OS khi đóng tab Servo cuối (trừ khi drop cả
  instance — thiết kế nên drop Servo khi không còn tab Servo nào).
- Build: repo Servo "pretty big", cần `./mach bootstrap` (clang, cmake,
  GStreamer dev, harfbuzz, llvm, vulkan loader…), build release bằng
  mach/cargo. Không có số chính thức cho thời gian/dung lượng target;
  ước lượng thận trọng cho máy trợ lý: clone shallow + build release lần
  đầu **hàng chục phút tới hơn 1 giờ, target nhiều GB (dự phòng ≥15–20GB
  trống)** — spike phải đo và ghi số thật. **PC đích ổ trống 9,7GB: cấm
  build tại chỗ**, chỉ nhận binary đóng gói. Dependency hệ thống lúc chạy:
  GStreamer ≥1.18 + plugins, libXcursor/Xrandr/Xi, libxkbcommon,
  vulkan-loader (PC đã chạy servoshell được nên đã đủ).

### Rủi ro API thay đổi / nightly

- Release tháng, **breaking change embedding API là chuyện thường**
  (0.7.0 gỡ `WebView::set_throttled`, thêm `clear_session_history`;
  0.9.0 đổi `WheelEvent::new` thêm modifiers, pref số đổi sang u64…).
  Dự án chưa chốt 1.0 nghĩa là gì; mỗi release tháng mang số breaking cho
  tới khi có semver check. Quy tắc sống còn: **pin đúng `servo = "=0.9.0"`**
  + Cargo.lock, chỉ nâng khi chủ động dành thời gian sửa API, không bám
  nightly/main.
- LTS: có chính sách nhánh LTS 6 tháng/lần, hỗ trợ ~9 tháng (0.1.x LTS
  patch tới 0.1.4) — nếu muốn ít vỡ hơn có thể bám LTS, đổi lại mất
  cải tiến compat hàng tháng. Với ShadowBrowser, pin bản tháng và nâng
  theo quý là hợp lý.
- Rủi ro kỹ thuật chính, xếp theo mức đau:
  1. Offscreen-only context không sạch trên Wayland/GTK3 (mục 3) — có thể
     buộc tự implement `RenderingContext` hoặc patch nhỏ.
  2. Crash/hang in-process sập cả shell; JS/layout nặng chạy trên main
     thread làm đơ chrome UI (multiprocess giảm nhưng thêm độ phức tạp
     re-exec + sandbox).
  3. IME tiếng Việt qua Fcitx5/vietnamesekey chưa ai test với Servo GTK3.
  4. EGL context của GTK và surfman tranh nhau trạng thái toàn cục
     (eglBindAPI GL vs GLES) — lỗi kinh điển khi 2 stack GL cùng thread,
     đã có báo cáo thực tế từ embedder SDL2.
  5. Nâng version Servo = sửa API + build lại toàn bộ (thời gian build ở
     trên) mỗi lần.

## 9. Spike nhỏ nhất đo fps thật

Nguyên tắc: crate độc lập ngoài workspace chính (không đụng code tính
năng), build trên máy trợ lý, chỉ mang binary sang PC đo. Ước lượng
1–3 ngày công tùy câu trả lời mục 3.

### Giai đoạn A — chứng minh đường render (máy trợ lý)

1. Crate `spikes/servo-gtk3-spike` (ngoài workspace), `servo = "=0.9.0"`,
   GTK3 tối thiểu: 1 cửa sổ, toolbar giả (URL entry + nút), `DrawingArea`
   viewport. `EventLoopWaker` qua glib channel; delegate tối thiểu
   (frame ready, title, IME control log).
2. Trả lời câu hỏi context: thử `OffscreenRenderingContext` với parent từ
   raw handle cửa sổ GTK (Wayland + X11/Xvfb). Nếu không được, thử tự
   implement `RenderingContext` bọc EGL context tự tạo trên cùng display.
   Ghi rõ đường nào chạy, đường nào vỡ, lỗi nguyên văn.
3. Nấc 1 trước: `paint()` → `read_to_image()` → Pixbuf → vẽ. Input:
   chuột, wheel, phím cơ bản, `IMMulticontext` commit → `ImeEvent::Commit`.
   `config_dir` trỏ thư mục tạm riêng.
4. Trang đo tự chứa (file local, không phụ thuộc mạng): rAF counter +
   animation transform/opacity toàn viewport, trang scroll dài, canvas
   2D, WebGL1 cube, ô input/textarea/contenteditable. Log mỗi giây:
   fps, frame time p50/p95/p99, thời gian `paint`/`read_to_image`/vẽ GTK
   tách riêng, RSS, CPU%.

### Giai đoạn B — đo trên PC đích (i3-4350/R7 430/màn 75Hz)

Chạy cùng binary đóng gói, viewport 1280×800 và 1920×1080, các trang:
trang đo local, Wikipedia/Rust, Hacker News, 1 trang tin Việt Nam,
YouTube (experimental, chỉ ghi nhận), Google Docs (experimental, chỉ ghi
nhận load). So trực tiếp với baseline `SERVO-LAG-2026-12-22.md`.
Test tay: gõ tiếng Việt vietnamesekey, cookie/localStorage sống qua
restart sạch, đóng tab Servo cuối thì RAM có trả không, resize cửa sổ
liên tục, chuyển tab WebKit↔Servo.

### Tiêu chí đạt / không đạt

Đạt (đi tiếp thiết kế tích hợp nấc 1, cân nhắc nấc 2/3 sau):

- Animation rAF trang local ≥ **30fps bền vững ở 1920×1080** (mục tiêu
  60, trần màn 75), frame time p95 ≤ 33ms; scroll Wikipedia/HN không
  khựng >100ms ở p95.
- Input→frame hiển thị p95 ≤ 50ms (click/gõ phím thấy phản hồi).
- CPU ≤ 150% một core khi animation, idle ≈ 0 khi trang tĩnh (không poll).
- RSS 1 tab ≤ 600MB; đóng hết tab Servo + drop instance trả phần lớn RAM.
- Tiếng Việt: gõ Telex đúng dấu trong input/textarea/contenteditable,
  preedit không nhân đôi/mất chữ, chuyển focus không kẹt IME.
- Cookie + localStorage sống qua restart sạch; shutdown sạch không treo.
- Số build ghi được: thời gian build release lần đầu + incremental,
  dung lượng target, binary sau strip — và quy trình đóng gói không cần
  build trên PC.

Không đạt (dừng, giữ WebDriver, chỉ tối ưu nhịp poll hiện tại):

- Không tạo được GPU context offscreen trên Wayland mà không fork sâu
  Servo, hoặc readback vẫn <20fps ở 1080p trên PC.
- IME tiếng Việt vỡ không sửa được trong phạm vi delegate/IMContext.
- Crash/hang lặp lại trên trang đo thường, hoặc main thread đơ chrome UI
  khi trang nặng tới mức không chấp nhận được và multiprocess không cứu.

### Fallback theo từng mức

1. Spike đạt nấc 1 nhưng fps chưa đủ đẹp → tích hợp nấc 1 sau cờ tính
   năng, giữ đường WebDriver làm fallback chọn trong Cài đặt; làm tiếp
   nấc 2b dma-buf như dự án riêng.
2. In-process ổn định kém → chuyển cùng code host sang **helper
   subprocess** (nấc 3): spike không phí, chỉ thêm IPC; frame đầu qua
   shared memory/readback, dma-buf sau.
3. Spike không đạt → giữ nguyên kiến trúc hiện tại, tối ưu tiếp nhịp
   screenshot (đã có EMA pacing), xét lại khi Servo ra bản mới hoặc khi
   shell lên GTK4 (lúc đó servo-gtk thành lựa chọn có sẵn).

## 10. Nguồn chính

Chính thức Servo:

- API crate `servo` (mô hình embedding, WebView/RenderingContext/delegate):
  http://doc.servo.org/servo/index.html?search=as_ref
- `WebView` (rendering model paint/present):
  https://doc.servo.org/servo/struct.WebView.html
- `OffscreenRenderingContext`:
  https://doc.servo.org/servo/struct.OffscreenRenderingContext.html
- Source `rendering_context.rs` (trait, surfman, read_to_image):
  https://doc.servo.org/src/paint_api/rendering_context.rs.html
- `InputEvent` (chuột/phím/wheel/IME):
  https://doc.servo.org/embedder_traits/input_events/enum.InputEvent.html
- `InputMethodControl`:
  https://doc.servo.org/servo/struct.InputMethodControl.html
- `SiteDataManager` (cookie/site data):
  https://doc.servo.org/servo/struct.SiteDataManager.html
- Servo 0.9.0 release (Google Docs, WebGPU, Speedometer, embedder):
  https://servo.org/blog/2026/12/11/servo-0.9.0-release/
- Embedding API mới + 3 RenderingContext dựng sẵn:
  https://Servo.org/blog/2025/03/10/this-month-in-servo/
- Breaking change input (wheel/click suy ra, echo phím):
  https://servo.org/blog/2025/11/14/october-in-servo/
- Lên crates.io, đổi tên libservo → servo:
  https://servo.org/blog/2026/04/30/march-in-servo/
- Servo Book (trạng thái webview library, servo-gtk, build Linux):
  https://book.servo.org/print.html và
  https://book.servo.org/building/linux.html

Bên thứ ba / cộng đồng (kinh nghiệm thực tế, không phải cam kết upstream):

- servo-gtk GTK4 + subprocess runner: https://github.com/nacho/servo-gtk
- dma-buf zero-copy Servo→compositor khác, fork offscreen-only:
  https://paski.dev/notes/two-renderers-one-window
- Hai GL context tranh EGL, SoftwareRenderingContext readback:
  https://mxmgorin.dev/blog/retsurf-servo-sdl2/
- Cookie chỉ ghi lúc shutdown sạch, config_dir profile:
  https://git.rupp.digital/brupp/skiff/src/branch/master/docs/DEVELOPMENT.md
- GTK dma-buf/EGLImage trên Wayland vs GLX:
  https://blog.gtk.org/2021/05/

Trong repo: `crates/shadowbrowser/src/engines/servo.rs`,
`crates/shadowbrowser/src/ui/servo_worker.rs`,
`crates/shadowbrowser/src/ui/viewport.rs`, `docs/SERVO-LAG-2026-12-22.md`,
`docs/PACKAGING.md`.
