# Servo embed 0.9.0 — đào sâu cho cổng M2 (ShadowBrowser)

Ngày: 22/12/2026. Phạm vi: chỉ nghiên cứu + prototype logic riêng trong
`spikes/servo-embed-m2/`. **Không sửa app chính, không build nặng, không
cài/publish lên PC PhiShadow.** Đọc kèm `docs/research-servo-embedding.md`
và `docs/KE-HOACH-DAP-KIEN-TRUC-2026-12-22.md` (mốc M2 ở mục 6).

Trạng thái máy trợ lý lúc viết: `df` còn **138–139GB trống / 150GB**,
`target/` của repo đã **18GB**, `engines/` 1,7GB. Prototype này 0 dependency
nên build vài giây; build Servo thật là việc riêng phải được gật (mục 8).

---

## 0. Kết luận + 3 sửa sai so với research trước

Kết luận cũ vẫn đứng: crate `servo = "=0.9.0"`, spike nấc 1 readback RGBA
trước, đạt cổng M2 mới tích hợp sau feature flag, đích tích hợp là
**helper subprocess** chứ không in-process vào shell. Ba điểm research
trước nói chưa đúng/chưa đủ, đã đối chiếu lại nguồn 22/12/2026:

1. **`temporary_storage` KHÔNG phải ẩn danh.** Servo blog (April in Servo):
   bật `Opts::temporary_storage` thì storage ghi vào thư mục riêng cho
   phiên, nhưng *"these unique directories currently persist after Servo
   exits, so it's an isolation feature, not a privacy feature"*. Muốn tab
   ẩn danh thật: helper tự tạo thư mục tạm, tự xóa sau khi Servo shutdown
   sạch, hoặc dùng private jar trong cùng instance và kiểm chứng cách ly.
   Không được hứa "temporary = không để lại dấu".
2. **IME 0.9.0 không có composition-end.** `ImeEvent` chỉ có
   `Update(String, Option<(usize, usize)>)`, `Commit(String)`,
   `DeleteSurrounding { before, after }`, `Dismissed` (byte UTF-8).
   Embedder thật (Skiff trên Servo 0.9) ghi: Servo bỏ qua text của
   composition-end và giữ preedit nguyên trạng — commit khác preedit mà
   gửi kiểu cũ là mất phần chênh (vd dấu cách sau từ). Telex phải đi
   `preedit → Update`, `commit → Commit` thẳng, không `Update("")` đệm.
   Logic này đã prototype + test ở `src/ime.rs`.
3. **Drop Servo để trả RAM / đổi profile trong cùng process là ngõ cụt.**
   `Opts` là global, khởi tạo một lần, không đổi runtime được
   (doc.servo.org `opts` module); embedder cộng đồng (godot-servo,
   servo-scraper) đều ghi Servo chỉ init **một lần/process**, instance
   sống tới khi process thoát. Hệ quả: in-process thì đóng tab Servo cuối
   cũng không chắc trả RAM và không đổi `config_dir` được; helper
   subprocess giải quyết cả hai bằng cách giết/restart helper. Đây là lý
   do kiến trúc đích phải là helper, không phải lựa chọn thẩm mỹ.

---

## 1. Hiện trạng repo (bằng chứng đọc code 22/12/2026)

| Hạng mục | Hiện trạng | Hệ quả cho M2 |
|---|---|---|
| Đường Servo | `engines/servo.rs` (678 dòng): spawn `servoshell --headless --enable-experimental-web-platform-features --window-size --webdriver=<port>`, mỗi tab 1 process group | Frame = screenshot PNG base64 qua HTTP; trần kiến trúc |
| Nhịp frame | `ui/servo_worker.rs` (1.333 dòng): poll screenshot, EMA pacing; baseline PC screenshot 49–138ms @1280×800, RSS 236MB trống → ~425MB/3 trang, idle CPU 0,33%/core (`docs/SERVO-LAG-2026-12-22.md`) | Lag là nhịp poll + PNG, không phải Servo tự chậm |
| Viewport | `ui/viewport.rs`: `DrawingArea` + `Pixbuf`, **không có `GtkIMContext`/`GtkGLArea`** | IME và GLArea đều là việc mới |
| Profile | Đã trỏ `--config-dir` + `XDG_DATA_HOME/CACHE_HOME` vào `~/.local/share/shadowbrowser/engines/servo/{,config}` (`paths.rs:139-149`) | Đường dẫn profile đã đúng chỗ; còn thiếu shutdown sạch |
| Shutdown | `servo.rs::shutdown()` DELETE session rồi **SIGKILL process group ngay** | Cookie/HSTS/auth chỉ ghi lúc shutdown sạch → bị giết cứng là mất; comment trong code tự ghi cookie không sống qua process death |
| CEF helper | `engines/cef.rs`: 1 helper chung, JSON command stdin, frame length-prefixed stdout, `shutdown` chờ 1.500ms rồi SIGKILL | Khung IPC tái dùng được cho Servo helper; grace phải dài hơn (mục 6) |
| Toolchain máy trợ lý | rustc/cargo **1.100.0**, GTK3/WebKitGTK qua sysroot `target/sysroot` (`scripts/dev-env.sh`), repo không phải git checkout | MSRV Servo 1.88 không phải rào; rào là dependency hệ thống + thời gian/đĩa build |

---

## 2. API surface embedding 0.9.0

Nguồn chính: doc.servo.org crate `servo` (crawl 22/12/2026), Servo blog
0.9.0 (11/12/2026, 585 commit từ 0.8.0).

### 2.1. Trình tự khởi tạo bắt buộc

1. Implement `EventLoopWaker` — `wake()` phải bảo đảm
   `Servo::spin_event_loop()` được gọi. Với GTK3: channel/`glib::idle_add`
   về main loop; **không** spin từ thread worker như `servo_worker` hiện tại.
2. `ServoBuilder` + `Opts` (global, một lần/process: `config_dir`,
   `temporary_storage`, `multiprocess`, `sandbox`…) + `Preferences`
   (đổi runtime được: experimental features, `dom_webgl2_enabled`,
   `dom_webgpu_enabled`, user agent…) + `ServoDelegate` tùy chọn.
3. Tạo `RenderingContext` (3 bản dựng sẵn mục 3, hoặc tự implement trait).
4. `WebViewBuilder` (Servo + RenderingContext + `WebViewDelegate`) →
   `WebView`/tab. Delegate tối thiểu: `notify_new_frame_ready` →
   `WebView::paint()` → `RenderingContext::present()`.
5. `WebView::load/load_request`, `notify_input_event`, `set_focused`,
   `evaluate_javascript`, `take_screenshot` (async, chờ load xong — chỉ
   hợp thumbnail, không phải đường frame), `clear_session_history`…

### 2.2. Ràng buộc cứng

- `WebView(Rc<RefCell<WebViewInner>>)`, `Servo(Rc<ServoInner>)`: clone =
  thêm handle, drop handle cuối = đóng. **Không `Send`** → sống trên
  thread tạo ra nó = main thread GTK nếu in-process, hoặc main thread
  của helper nếu subprocess. Delegate callback cũng về thread đó.
- Ẩn/hiện: 0.7.0 gỡ `set_throttled`, webview ẩn tự throttle;
  `set_focused(false)` là việc embedder phải gọi khi tab mất focus
  (mặc định mọi WebView có system focus).
- Delegate 32 method (`WebViewDelegate`): navigation/title/favicon/status,
  dialog, context menu, file picker, HTTP auth, permission, popup
  (`CreateNewWebViewRequest`), embedder control (`<select>`, IME, tooltip),
  `load_web_resource` intercept subresource (đủ cho adblock; fork
  servo-gtk của Kestrel đã làm), `notify_keyboard_event` echo phím trang
  không xử lý (đường đúng cho Ctrl+T/W/L không bị trang nuốt),
  `notify_input_event_handled` + `InputEventId` (đo input latency thật).
- `UserContentManager::add_script/add_stylesheet`: user script/style.
  Giới hạn đã biết: chưa có isolated world/message channel kiểu
  extension — đừng hứa extension Servo.
- C API 0.9.0 cho embedder tự quyết nhịp vẽ frame: không cần, shell là Rust.
- Feature build: `multiprocess` là Cargo feature opt-out (~2MB binary),
  `default_web_features` gồm WebGL1 từ 0.7.0, TLS provider chọn được
  (tắt `aws-lc-rs` feature ở 0.9.0), resources bake qua
  `servo-default-resources` hoặc `ResourceReader` tự cấp. Tên feature
  chính xác phải đọc từ metadata crate 0.9.0 lúc spike, không đoán.

### 2.3. servo-gtk — tham chiếu, không dùng thẳng

`nacho/servo-gtk`: widget **GTK4**, OpenGL, HiDPI, keyboard mapping đầy đủ,
dialog/file/auth/permission/context menu/popup native, C ABI + GIR.
Kiến trúc: **subprocess re-exec chính binary**
(`run_as_runner_if_requested()` gọi đầu `main()`), IPC protobuf
(`proto/ipc.proto`) — JSON bị loại vì chậm với dữ liệu pixel.
Tác giả kết luận Servo chưa sẵn sàng production cho nhu cầu của họ, nhưng
nhúng thử mất vài ngày. ShadowBrowser là GTK3 (`gtk 0.18.2`,
`webkit2gtk 2.0.1`) nên chỉ học: nối GL, mapping phím, IME, IPC shape.
Lên GTK4 = viết lại shell + WebKitGTK 6.0, ngoài M2.

---

## 3. GPU texture / đường frame — 3 nấc, rủi ro từng nấc

Servo render WebRender trên OpenGL/GLES qua surfman. Không có đường wgpu
cho trình bày trang (wgpu chỉ trong WebGPU của trang). R7 430/Mesa:
GL/EGL là đường chín; Vulkan 1.3 không giúp WebRender hiện tại.

`RenderingContext` trait: `prepare_for_rendering`, `read_to_image(rect)
-> Option<RgbaImage>`, `size/resize`, `present`, `make_current`,
`create_texture/destroy_texture` (texture cho WebGL surface, **không**
phơi texture frame trang), `connection/adapter` cho WebGL.

| Context | Cơ chế | Dùng cho |
|---|---|---|
| `WindowRenderingContext` | surfman GL context + surface từ raw-window-handle, vẽ toàn cửa sổ; `offscreen_context()` sinh bản offscreen con | Parent bắt buộc của nấc 1 |
| `OffscreenRenderingContext` | `parent_context: Rc<WindowRenderingContext>` + FBO; `read_to_image()` RGBA về RAM | **Nấc 1 M2** |
| `SoftwareRenderingContext` | llvmpipe CPU | Chỉ test; đốt i3-4350, không ship |

**Câu hỏi mở số một của spike:** offscreen cần parent window context từ
raw handle cửa sổ GTK. Trên Wayland, surfman tạo EGL surface trên
`wl_surface` GTK đang sở hữu — parent không bao giờ `present` có an toàn
không? Bằng chứng cộng đồng cho thấy chưa trơn: rumb/GPUI phải **fork
Servo** thêm `WindowRenderingContext::new_offscreen_only` (GPU context
thật, surface Generic không ai present). Embedder SDL2 (retsurf) kết luận
ngược lại: tự implement `RenderingContext` bọc context GL duy nhất của
host, WebRender vẽ vào FBO đang bind sau `prepare_for_rendering()`, kèm
cảnh báo hai stack GL tranh `eglBindAPI` GL/GLES và surfman panic nếu
context drop không destroy tường minh. Ba đường thử theo thứ tự rẻ→đắt:
(a) parent từ handle GTK, không present; (b) tự implement context bọc
EGL context tự tạo trên cùng display; (c) patch/fork nhỏ kiểu rumb.
Spike phải ghi đường nào chạy/vỡ + lỗi nguyên văn — đây là điều kiện
cổng, không phải chi tiết.

Chi phí frame (đã tính + test ở `src/frame.rs`):

- Hiện tại: PNG 150–354KB + base64 + HTTP + decode, poll nửa giây → 5–9fps.
- **Nấc 1 readback:** 1920×1080 RGBA = 8.294.400 B/frame. 30fps × 3 lượt
  CPU (GPU→RAM, RAM→Pixbuf/cairo, RAM→GPU composite) ≈ **746 MB/s**;
  60fps ≈ 1,49 GB/s. i3-4350 gánh được mức cổng 30fps trang nhẹ–vừa là
  giả thuyết phải đo, không phải kết luận. 1280×800 nhẹ hơn nửa.
- **Nấc 2 texture chia sẻ in-process:** `GtkGLArea` GTK3 (có từ 3.16, tự
  giữ `GdkGLContext` + FBO) sample texture của Servo nếu share EGL
  context/group. API không phơi sẵn → tự blit FBO sang texture của mình
  sau `paint()`. Chạm unsafe EGL, dễ vỡ khi Servo đổi nội bộ paint.
- **Nấc 2b/3 dma-buf:** blit GPU→GPU sang texture riêng, export
  `EGL_MESA_image_dma_buf_export` + fence sync fd, phía GTK import
  EGLImage vào `GtkGLArea` vẽ 1 quad. GTK blog xác nhận đường này chạy
  trên Wayland (EGL); X11 backend GLX không import được dma-buf.
  Browser cộng đồng (rumb Servo→dma-buf→wgpu; webby GTK3+GtkGLArea
  59fps so với 37fps readback trên máy của họ) đã chứng minh cơ chế,
  nhưng **chưa ai benchmark trên R7 430** — số của họ không chuyển giao.
  X11/Xvfb QA giữ fallback readback. Sync bắt buộc: fence/release
  backing store sau khi frame thay thế đã vẽ, tránh tearing/đọc frame
  đang ghi. Pool 2–3 buffer xoay vòng, không cấp phát mỗi frame.
- Nhịp: embedder quyết `paint/present` theo `notify_new_frame_ready` +
  frame clock GTK (`add_tick_callback`) khóa 75Hz (budget 13,33ms),
  trang tĩnh idle ≈ 0, không poll. `has_animating_content` cho biết khi
  nào cần spin đều cho rAF.

---

## 4. Helper subprocess — kiến trúc đích

```text
Shell GTK3 (main thread)
  ├─ WebKitGTK in-process (mặc định)
  ├─ CEF helper (đã có)
  └─ Servo helper (mới): 1 process, N WebView, trần 1 tab thức
       stdin:  JSON command (navigate/input/ime/resize/shutdown…)
       stdout: length-prefixed packet [len][kind][tab][payload]
       fd:     SCM_RIGHTS cho dma-buf (nấc 3, sau M2)
```

- Vì sao 1 helper chung, không 1 process/tab như hiện tại: 1 instance
  Servo chia sẻ font/cache/constellation, RSS nền 236MB trả một lần;
  tab ngủ = drop WebView + throttle, đóng hết tab Servo = shutdown
  helper trả RAM thật cho OS. Crash helper = mất làn Servo, shell sống,
  router chuyển tab sang WebKit/CEF.
- Multiprocess nội bộ Servo (`Opts.multiprocess` + feature): content
  process re-exec chính binary helper, sandbox tùy chọn. Bật hay không
  là quyết định M3 sau khi đo RAM/startup; M2 spike đo cả hai nếu rẻ.
  Lưu ý re-exec: helper phải nhận diện cờ content-process ở đầu `main()`
  trước khi init GTK — mẫu servo-gtk `run_as_runner_if_requested()`.
- IPC: tái dùng shape CEF (JSON in, length-prefixed binary out, cap
  64MiB). Prototype framing + shutdown state machine ở `src/helper.rs`
  (test round-trip, incomplete vs garbage, grace). JSON cho pixel bị
  servo-gtk loại vì chậm — frame RGBA/dma-buf đi binary/fd, JSON chỉ
  cho event/command nhỏ. Input chuột/phím tần suất cao: cân nhắc binary
  hoặc gộp motion event theo frame clock, tránh 1 JSON/mousemove.
- Vòng đời: spawn lười khi tab Servo đầu tiên mở; idle shutdown như CEF
  (`maybe_shutdown_idle_cef` là mẫu); watchdog EOF/protocol-error →
  đánh dấu engine unhealthy, không respawn vòng lặp vô hạn.
- Bảo mật: helper chạy quyền user thường, không sandbox thì phải ghi rõ
  là chưa sandbox (kế hoạch tổng thể đã xếp bật sandbox P0). Servo chưa
  qua audit như Chromium — làn trang nhẹ, không đăng nhập ngân hàng.

---

## 5. Input + IME Telex

### 5.1. Input thường

Một cửa `WebView::notify_input_event(InputEvent)`:
`MouseMove`, `MouseButton` (Down/Up, click suy ra), `MouseLeftViewport`,
`Wheel` (0.9.0 `WheelEvent::new` nhận modifiers, Shift+wheel cuộn
ngang), `Keyboard` (`keyboard_types` Key/Code/Modifiers), `Touch`,
`Ime`, `EditingAction(ClipboardAction)`, `Gamepad` (feature).
Bỏ được: WebDriver `/actions` mỗi click 1 HTTP round-trip, scroll giả
`window.scrollBy`. Việc tự làm: map GDK keyval/keycode →
`keyboard_types::Key/Code` (tham khảo bảng servo-gtk), tọa độ device
pixel + HiDPI scale, cursor shape từ delegate, focus, phím tắt shell
qua `notify_keyboard_event` echo. Đo latency bằng `InputEventId` +
`notify_input_event_handled`, không đo cảm tính.

### 5.2. IME tiếng Việt (tiêu chí cứng)

- Servo → embedder: `show_embedder_control(EmbedderControl::InputMethod)`
  với `InputMethodControl { type, text, insertion_point, position:
  DeviceIntRect, multiline, allow_virtual_keyboard }`; ẩn bằng
  `hide_embedder_control(id)`. Rect 0.9.0 là **device pixel** (Skiff sửa
  từ CSS pixel) — đặt `cursor_location` cho Fcitx5 phải chia scale đúng,
  sai là cửa sổ gợi ý lệch chỗ.
- GTK3 → Servo: `IMMulticontext` nối `commit → ImeEvent::Commit`,
  `preedit-changed → ImeEvent::Update(text, cursor byte offsets)`,
  `delete-surrounding` (GTK đếm ký tự → đổi sang byte UTF-8 trên
  surrounding text Servo báo), `retrieve-surrounding` trả text +
  insertion point từ `InputMethodControl`. Không có retrieve-surrounding
  đúng thì Telex sửa dấu ngược vào âm tiết đã commit sẽ hỏng.
- Đã prototype state machine ở `src/ime.rs` + 7 test: commit=preedit chỉ
  gửi Commit, commit không preedit (ô email/password), empty commit/
  preedit trùng bị drop, focus-out commit preedit sống rồi reset GTK,
  Servo ẩn control thì Dismissed không commit vào hư không,
  delete-surrounding đếm byte (`ế` = 3 byte) và clamp biên.
- Test tay bắt buộc trên PC (không thay bằng unit test): vietnamesekey
  Telex trong `<input>`, `<textarea>`, contenteditable; preedit gạch
  chân; backspace khi đang compose; sửa dấu sau khi commit; chuyển
  focus omnibox ↔ trang ↔ tab khác không kẹt/trùng/mất chữ; gõ nhanh
  câu dài có dấu. Fixture sẵn ở `fixtures/m2-fixture.html`.

---

## 6. Cookie / profile

- `Opts.config_dir` trỏ `~/.local/share/shadowbrowser/engines/servo/config`
  (đường đã có) = profile bền: cookie, localStorage, IndexedDB, HSTS,
  HTTP auth. Một instance = một `config_dir`; hai profile = hai helper.
- **Cookie/HSTS/auth chỉ ghi đĩa lúc shutdown sạch, không API lưu sớm**
  (Skiff 0.9; research cũ cùng kết luận). Web storage ghi khi thay đổi.
  Hệ quả: helper bắt `shutdown` → drop WebView → drop Servo đúng thứ tự
  → báo `shutdown_complete` → thoát; shell chờ grace **3.000ms**
  (prototype `SERVO_SHUTDOWN_GRACE_MS`, dài hơn CEF 1.500ms vì flush nằm
  trong đó) rồi mới SIGKILL process group. M2 phải đo thời gian shutdown
  thật với profile nhiều cookie và chỉnh grace từ số đo.
- `SiteDataManager`: list site data (public+private), `clear_site_data`,
  `clear_cookies(callback)`, `clear_session_cookies(callback)`,
  `cookies_for_url[_async]`, `set_cookie_for_url` — đủ cho Cài đặt
  "xóa dữ liệu trang". HTTP cache ở `NetworkManager`; cache đĩa sau pref
  `network_http_disk_cache`, còn WIP ở 0.9.0.
- Ẩn danh: xem sửa sai số 1 mục 0. `temporary_storage` chỉ cách ly,
  thư mục còn lại sau thoát → helper tự xóa thư mục tạm sau shutdown
  sạch, crash thì shell dọn lúc khởi động sau. Private jar cùng instance
  phải kiểm chứng cách ly cookie/storage trước khi hứa.
- Không đồng bộ cookie liên tục sang WebKit/CEF (kế hoạch tổng thể):
  sticky engine theo host đã đăng nhập + nhập cookie một lần theo origin
  có đồng ý, dùng `cookies_for_url/set_cookie_for_url` nếu cần.

---

## 7. Rủi ro build / RAM / API breaking

| Rủi ro | Bằng chứng | Giảm thiểu |
|---|---|---|
| Build nặng, đĩa | servoshell bundle 137.655.448 B; target repo đã 18GB; build Servo cần clang/cmake/GStreamer dev/harfbuzz/llvm/vulkan loader (`./mach bootstrap`); GitHub hosted 14GB SSD là nút thắt CI | Build máy trợ lý/CI, **cấm build PC** (ổ 9,7GB, sàn trống 3GB); dự phòng ≥15–20GB trống + canh `df` trước/trong/sau; tách job Servo manual/weekly, sccache |
| Binary phình | Shell 7,4MB → ~120–140MB khi link Servo tĩnh, nhưng bỏ bundle servoshell 133,5MiB nên tổng gói gần nguyên; multiprocess feature ~2MB; tắt web feature theo nhóm giảm thêm | Strip, feature tối thiểu, đo binary sau strip trong M2; kèm license MPL-2.0 + notice dependency (cargo-deny) |
| RAM runtime | Đo thật process riêng: 236MB trống, ~425MB sau 3 trang; Speedometer peak 1.255MB (0.9, từ 4.883MB ở 0.6) — cải thiện nhanh, chưa nhẹ | 1 helper chung, trần 1 tab thức, idle shutdown helper, cổng RSS ≤600MB/tab; GC threshold pref cho máy ít RAM (0.7.0) |
| API breaking hằng tháng | 0.7 gỡ `set_throttled`; 0.9 đổi `WheelEvent::new` thêm modifiers, `ImeEvent::Commit` mới, pref số → u64; chưa chốt 1.0 nghĩa là gì; changelog curated kèm release | Pin `servo = "=0.9.0"` + lockfile riêng cho spike/helper; nâng theo quý, đọc changelog embedding trước; không bám nightly/main |
| Toolchain | MSRV 1.88 (từ 0.3.0); workspace Servo từng tránh Rust 1.90 vì miscompilation; máy trợ lý đang 1.100.0 | Spike ghi rustc version vào báo cáo; nếu build vỡ lạ, thử toolchain Servo pin trong `rust-toolchain` của họ trước khi kết luận API hỏng |
| Crash/hang | In-process crash sập shell; JS/layout nặng trên main thread đơ chrome UI; panic CSP opaque origin đã thấy ở embedder 0.9 | Helper subprocess (mục 4); watchdog + fallback engine; fixture trang nặng trong M2 |
| GL context tranh nhau | surfman vs GTK EGL, `eglBindAPI` GL/GLES, surfman panic drop không destroy (retsurf) | Thứ tự thử (a)(b)(c) mục 3; ghi lỗi nguyên văn; không fork sâu để qua cổng |
| Tương thích trang | Google Docs load sau experimental flag; Cloudflare widget hiện nhưng verify không qua; WebGL2/WebGPU/contenteditable giàu tính năng còn WIP sau pref; trang download cảnh báo đừng đăng nhập ngân hàng | Servo = làn trang nhẹ/thử nghiệm; WebKit/CEF nhân chính kể cả khi M2 đạt |
| Media | MSE/YouTube cần experimental; decode GStreamer runtime `gst-plugins-*`; VM thiếu `libgstplay` là exit 127 nếu không sysroot | Đóng gói khai dependency; M2 chỉ ghi nhận YouTube/Docs load, không cổng cứng |

---

## 8. Spike M2 — trình tự chạy khi được gật build nặng

Prototype logic trong thư mục này chạy ngay, không cần gật:

```sh
cd spikes/servo-embed-m2
cargo test            # 0 dependency, vài giây, target riêng của spike
```

Spike Servo thật (crate riêng ngoài workspace chính, vd
`spikes/servo-gtk3-spike`, `servo = "=0.9.0"`, GTK3 tối thiểu: cửa sổ +
toolbar giả + `DrawingArea`/`GtkGLArea`):

1. **Pre-flight đĩa:** `df` máy trợ lý, dự phòng ≥20GB trống cho target
   spike; ghi số trước. Không build trên PC. Không stage `/tmp` tmpfs.
2. Trả lời câu hỏi context mục 3 theo thứ tự (a)→(b)→(c), Wayland +
   X11/Xvfb. Ghi lỗi nguyên văn.
3. Nấc 1: `paint → read_to_image → Pixbuf → vẽ`; input chuột/wheel/phím;
   `IMMulticontext` theo `src/ime.rs`; `config_dir` thư mục tạm riêng.
4. Fixture local `fixtures/m2-fixture.html` (rAF, scroll dài, canvas 2D,
   WebGL1, input/textarea/contenteditable, cookie/localStorage probe).
   Log mỗi giây: fps, frame p50/p95/p99, tách `paint`/`read_to_image`/
   vẽ GTK, input latency p95, RSS, CPU%.
5. Đo trên PC đích bằng binary đóng gói (chỉ khi PhiShadow gật cài/đo):
   1280×800 + 1920×1080, fixture + Wikipedia/Rust + Hacker News + 1 trang
   tin Việt; YouTube/Google Docs chỉ ghi nhận. Test tay Telex, cookie qua
   restart sạch, đóng tab Servo cuối RAM có trả, resize liên tục,
   chuyển tab WebKit↔Servo. So baseline `SERVO-LAG-2026-12-22.md`.
6. Ghi số build: thời gian cold/incremental, dung lượng target, binary
   sau strip, rustc version, feature set đã dùng.

## 9. Điều kiện cổng M2 (đạt hết mới tích hợp)

Từ kế hoạch tổng thể mục 6 + research mục 9, đã đóng băng thành dữ liệu
ở `src/frame.rs::M2_GATE` để harness và báo cáo không lệch nhau:

| Điều kiện | Ngưỡng | Cách đo |
|---|---|---|
| rAF fixture local 1920×1080 | ≥30fps bền (mục tiêu 60, trần màn 75), frame p95 ≤33ms | Log harness ≥60s, PC thật |
| Scroll Wikipedia/HN | Không khựng >100ms ở p95 | Frame time khi scroll thật |
| Input → frame hiển thị | p95 ≤50ms | `InputEventId` handled + frame present |
| CPU animation | ≤150% một core; idle trang tĩnh ≈0 | `/proc` stat, không poll |
| RSS 1 tab | ≤600MB; đóng hết tab Servo + shutdown helper trả phần lớn RAM | PSS/RSS trước–sau |
| Telex vietnamesekey | Đúng dấu input/textarea/contenteditable, không trùng/mất/kẹt IME khi chuyển focus | Test tay PC, mục 5.2 |
| Cookie + localStorage | Sống qua restart sạch; shutdown sạch không treo, trong grace | Fixture probe + đo shutdown |
| Build/đóng gói | Có số cold/incremental/target/binary strip; không cần build PC | Báo cáo spike mục 8.6 |
| Context | Tạo được GPU context offscreen trên Wayland **không fork sâu** Servo | Mục 3 (a)/(b) chạy, hoặc (c) patch nhỏ có ghi rõ |

**Không đạt** (bất kỳ điều kiện cứng nào rớt): dừng tích hợp, giữ
WebDriver + tối ưu nhịp poll, hoặc chuyển cùng code host sang helper
subprocess nếu chỉ rớt vì crash/RAM in-process. Readback <20fps ở 1080p
trên PC, IME vỡ không sửa được trong delegate/IMContext, crash lặp trên
trang thường = đóng hướng Servo mượt, phương án B (Servo trang siêu nhẹ,
đầu tư vỏ + WebKit/CEF). Đạt nấc 1 nhưng fps chưa đẹp: tích hợp sau cờ
tính năng, giữ WebDriver fallback trong Cài đặt, dma-buf làm dự án riêng.

---

## 10. Nguồn

Chính thức Servo / GTK:

- Crate `servo` API + trình tự embed: https://doc.servo.org/servo/?search=
- `WebView` (`Rc<RefCell>`, rendering model): https://doc.servo.org/servo/struct.WebView.html
- `OffscreenRenderingContext` (parent bắt buộc): https://doc.servo.org/servo/struct.OffscreenRenderingContext.html
- `WindowRenderingContext` / `offscreen_context`: https://doc.servo.org/servo/struct.WindowRenderingContext.html?search=
- `RenderingContext` trait source: https://doc.servo.org/src/paint_api/rendering_context.rs.html
- `InputEvent`: https://doc.servo.org/servo/input_events/enum.InputEvent.html
- `ImeEvent` 0.9.0: https://doc.servo.org/servo/enum.ImeEvent.html
- `InputMethodControl`: https://doc.servo.org/servo/webview_delegate/struct.InputMethodControl.html
- `WebViewDelegate` (32 method): https://doc.servo.org/servo/trait.WebViewDelegate.html
- `SiteDataManager`: https://doc.servo.org/servo/struct.SiteDataManager.html
- `Opts` global một lần: https://doc.servo.org/src/servo_config/opts.rs.html
- Servo 0.9.0 release: https://servo.org/blog/2026/12/11/servo-0.9.0-release/
- `temporary_storage` không phải privacy: https://servo.org/blog/2026/05/31/april-in-servo/
- MSRV 1.88 + breaking cookie/pref: https://servo.org/blog/2026/06/30/may-in-servo/
- 3 RenderingContext dựng sẵn: https://Servo.org/blog/2025/03/10/this-month-in-servo/
- GTK dma-buf/EGLImage Wayland vs GLX: https://blog.gtk.org/2021/05/
- `GtkGLArea` GTK3: https://docs.gtk.org/gtk3/class.GLArea.html

Cộng đồng/embedder thật (kinh nghiệm, không phải cam kết upstream):

- servo-gtk GTK4 + subprocess runner: https://github.com/nacho/servo-gtk
- rumb fork `new_offscreen_only` + dma-buf zero-copy: https://paski.dev/notes/two-renderers-one-window
- retsurf SDL2: hai GL context, tự implement RenderingContext, surfman drop panic: https://mxmgorin.dev/blog/retsurf-servo-sdl2/
- Skiff Servo 0.9: cookie chỉ ghi lúc shutdown sạch, IME Commit sửa composition-end: https://git.rupp.digital/brupp/skiff/compare/v0.2.0...master
- godot-servo: Servo init một lần/process, GPU texture: https://github.com/shiena/godot-servo
- webby GTK3 GtkGLArea dma-buf 59 vs 37fps (máy của họ): https://git.site.latha.org/nandi/webby/pulls/54

Trong repo: `crates/shadowbrowser/src/engines/servo.rs`,
`crates/shadowbrowser/src/engines/cef.rs`,
`crates/shadowbrowser/src/ui/servo_worker.rs`,
`crates/shadowbrowser/src/ui/viewport.rs`,
`crates/shadow-core/src/paths.rs`, `docs/SERVO-LAG-2026-12-22.md`,
`docs/research-servo-embedding.md`,
`docs/KE-HOACH-DAP-KIEN-TRUC-2026-12-22.md`.
