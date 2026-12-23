# WebKitGTK + CEF/Chromium — P0 kiểm chứng & đường frame (22/12/2026)

Phạm vi: agent 3/5, worktree `ShadowBrowser-wt-cef-webkit` (không đụng cây
chính, không cài PC). Máy đo: VM trợ lý (Xvfb, không GPU R7 430, load cao do
5 agent song song) — số fps tuyệt đối ở đây **không** đại diện PC
i3-4350/R7 430/75Hz; số dùng được là A/B tương đối, byte/frame, và
microbench conversion. Mọi kết luận cần PC đều ghi rõ bước kiểm chứng.

## 1. Extension CEF: CHẠY THẬT (ngược giả thuyết research)

Research dự đoán `--load-extension` trong OSR Alloy "rất có thể không nạp".
Kiểm chứng bằng helper v0.4.12 thật + extension MV3 unpacked tối thiểu
(content script khớp `http://127.0.0.1/*`, background service worker,
quyền `storage`), trang local qua HTTP, đọc kết quả bằng eval của helper:

- Content script chạy: `dataset.shadowExt = "ran:mingefeacepbicbbhkjccccbfamemobn"`
  (có `chrome.runtime.id` thật).
- Service worker sống: `sendMessage({ping})` → `pong`.
- `chrome.storage.local` set/get: xem kết quả chạy lại ở mục 5.
- Thêm 1 renderer process khi bật extension (3 thay vì 2 cho 1 tab) —
  service worker có process riêng, tính vào ngân sách RAM.

Chưa kiểm chứng (không hứa): popup/options/action UI (OSR không có bề mặt
Chrome để hiện), `declarativeNetRequest`, `webRequest`, side panel, MV2
(Chrome 158 đã bỏ). Router "extension bật → Chromium" giữ được cho
content-script/service-worker/storage; UI cài đặt nên ghi đúng phạm vi này.

## 2. Đường frame CEF: bỏ swap + copy, dirty-rect, 60fps

Hiện trạng cũ mỗi frame 1280×800 (4,096,000 byte):

| Bước | Chi phí đo |
|---|---|
| Helper BGRA→RGBA scalar swap từng pixel | **~11,0 ms/frame** (microbench VM này) |
| Helper copy vào vector frame | ~0,53 ms |
| Pipe full frame | 4,1 MB/frame; 20fps = ~82 MB/s |
| Shell copy payload → rgba `to_vec` | ~0,95 ms |
| Shell tạo Pixbuf + cairo paint toàn khung | toàn khung mỗi frame |

Ở 20fps riêng swap đã ăn ~22% một core; lên 60fps là ~66% — trần thật của
CEF không phải GPU mà là vòng swap này. `windowless_frame_rate = 20` cứng
cũng là trần cảm nhận scroll/video.

Patch (helper + shell đổi giao thức cùng lúc):

- Helper gửi **BGRA dirty-rect**: header JSON `{format:"bgra",dirty:[[x,y,w,h]…]}`,
  payload chỉ hàng của vùng bẩn, ghi thẳng từ buffer `OnPaint` (không swap,
  không copy trung gian). Vùng bẩn ≥90% khung / >32 rect / paint đầu /
  sau resize / sau khi tab hiện lại → một rect full-frame.
- Shell đọc packet streaming (không copy payload), giữ **buffer BGRA bền**
  mỗi viewport, copy chỉ hàng bẩn (~0,66 ms worst-case full-frame,
  ~0,32 ms ở 10% diện tích), vẽ bằng cairo ARGB32 (little-endian = BGRA
  trong bộ nhớ) + `queue_draw_area` đúng vùng bẩn, filter Nearest khi
  scale 1:1.
- `windowless_frame_rate` 20 → **60** (chỉ tab foreground paint; tab nền
  `WasHidden`). Override A/B: `SHADOW_CEF_FRAME_RATE` / `--shadow-frame-rate=`.
- Alpha: helper đặt `background_color` trắng đục nên frame đục; cairo
  ARGB32 premultiplied khớp. Nếu sau này trang trong suốt thật, phải xét lại.
- Helper cũ + shell mới (hoặc ngược lại) → lỗi giao thức rõ ràng
  ("helper CEF cũ… build lại helper"), không vẽ sai màu âm thầm.

Chưa làm (spike sau, có tiêu chí dừng): shared texture DMA-BUF
(`OnAcceleratedPaint` — header 158 ghi `shared_texture_enabled` "currently
only supported on Windows (D3D11)" dù struct plane DMA-BUF Linux đã có;
cần đếm callback trên PC R7 430 trước khi viết đường import GTK3),
shm/memfd ring, external BeginFrame nhịp 75Hz.

## 3. Scroll chuột / cảm ứng

- CEF: wheel giữ nguyên (đo thật: 6 burst −360 → `scrollY=2160`, đúng 1:1).
  Thêm **bộ tích lũy phần lẻ** cho smooth-scroll touchpad (trước đây
  `round()` nuốt mất delta nhỏ, cuộn chậm bị dính). Motion throttle
  50ms → 16ms (hover/drag hết trần 20Hz).
- CEF touch: **mới** — GDK touch event → `SendTouchEvent` (pressed/moved/
  released/cancelled, tối đa 16 contact, bỏ pointer-emulated). Chromium
  tự nhận diện gesture: cuộn cảm ứng + momentum + pinch trong trang.
  Chưa test được trên màn cảm ứng thật (VM không có); cần test tay trên PC
  nếu có touch, hoặc máy cảm ứng bất kỳ.
- WebKit: bật `enable-smooth-scrolling` (compositor của WebKit lái,
  shell không tốn CPU). Touch drag là native của WebView widget.
- Servo: không có đường touch injection (WebDriver actions để sau);
  viewport bỏ qua touch trên Servo thay vì giả lập kéo chuột.

## 4. Sandbox P0: CEF bật mặc định, WebKit opt-in

Cả hai nhân đang tắt sandbox cứng (CEF `no_sandbox=true` + switch;
WebKit API 4.1 mặc định tắt, code không gọi `set_sandbox_enabled`).

- **CEF: BẬT mặc định.** Điều kiện namespace sandbox đã kiểm chứng
  read-only trên PC PhiShadow (userns mở, AppArmor không active trên
  XanMod — `docs/CEF-SANDBOX-VERIFICATION.md` của agent song song), và
  Chromium abort fail-closed khi thiếu backend chứ không chạy trần.
  Opt-out tường minh duy nhất: `SHADOW_CEF_NO_SANDBOX=1` (shell truyền
  `--shadow-sandbox=off`, helper log WARNING). Không tự retry
  no-sandbox. Helper báo `sandbox` + `frame_rate` trong sự kiện
  `ready`. Trên VM trợ lý (chạy root) helper mới từ chối khởi động
  đúng kỳ vọng: "Running as root without --no-sandbox is not
  supported" — bằng chứng mặc định đã lật thật trong binary.
  **Rủi ro đóng gói:** Ubuntu stock (AppArmor restrict userns) cần
  AppArmor profile cấp `userns` trong .deb, thiếu là CEF abort
  fail-closed; tuyệt đối không chmod 4755 `chrome-sandbox` symlink
  trong home (chi tiết doc trên). Đây là việc packaging đi kèm,
  coordinator không được ship .deb cho máy lạ trước khi có profile.
- **WebKit: opt-in** `SHADOW_WEBKIT_SANDBOX=1` →
  `set_sandbox_enabled(true)` trước web process đầu tiên + bind ghi
  profile/cache/Downloads. Chưa có kiểm chứng điều kiện trên PC như
  CEF; bật thử trên PC (tải file, YouTube, WebRTC) rồi đổi mặc định
  1 dòng trong `webkit_sandbox_enabled()`.
- Doctor thêm 3 dòng: Sandbox CEF, Sandbox WebKitGTK, Extension CEF
  (phạm vi thật đã kiểm chứng, gồm DNR/storage theo
  `docs/CEF-EXTENSION-VERDICT-2026-12-22.md`).

**Test PC bắt buộc sau hợp nhất** (chưa chạy được ở đợt này — cấm cài
PC): renderer không `--no-sandbox` trong cmdline, `/proc/<renderer>/
status` Seccomp=2/NoNewPrivs=1, YouTube CEF có tiếng + WebGL ANGLE,
extension nạp, cookie bền qua restart; WebKit sandbox opt-in tải file
+ phát video. Kịch bản đầy đủ: `CEF-SANDBOX-VERIFICATION.md` mục 5.

## 5. Số đo

Baseline helper v0.4.12, Xvfb, GPU off, trang animation 1280×800,
6 giây + wheel burst (VM load ~13/4 core — chỉ đọc tương đối):

- 42 frame/6,02s ≈ 7,0 fps, gap p50 85ms p95 682ms, 28,6 MB/s qua pipe,
  CPU cây process ~8% một core, RSS cây ~807MB (cộng RSS thô, trang chia
  sẻ bị đếm trùng). GPU on (SwiftShader/GL phần mềm ở VM): 9,5 fps.
  rAF trong trang ~14–17/s trong khi OnPaint ~5,5–9,5/s: máy đo bị
  tranh CPU nặng, không kết luận trần CEF từ số này.
- Process 1 tab CEF: browser + network + storage + 2 zygote + GPU +
  2 renderer (3 khi bật extension). `--renderer-process-limit=2` +
  `--process-per-site` giữ nguyên.

Sau patch (helper build mới trong worktree, cùng driver, GPU off,
extension bật, `SHADOW_CEF_NO_SANDBOX=1` vì VM chạy root; load VM lúc
này còn cao hơn baseline):

- `ready` báo `frame_rate: 60, sandbox: false` (opt-out tường minh).
- 37 frame/6,01s ≈ 6,2 fps trên VM tranh CPU — **không** so fps tuyệt
  đối với baseline được; byte/frame trung bình 2,86 MB (dirty-rect,
  frame scroll là full-dirty) so 4,10 MB baseline = **−30% byte qua
  pipe** dù trang animation + scroll. CPU cây ~10% một core.
- Extension vẫn chạy trên helper mới: content script + SW pong +
  `storage.local` = 42. Wheel vẫn đúng `scrollY=2160`.
- Microbench conversion: swap cũ 11,0 ms/frame → 0 (BGRA thẳng);
  copy đóng gói 0,53 + shell to_vec 0,95 ms → dirty apply 0,66 ms
  worst-case full-frame / 0,32 ms ở 10% diện tích. Tổng chi phí
  CPU/frame phía shell+helper giảm từ ~12,5 ms xuống <1 ms ở
  1280×800 — đó là ngân sách cho 60fps trên i3, cần đo lại trên PC.
- `cargo check -p shadowbrowser --tests`: pass (1 warning có sẵn ở
  `ui/home.rs`, không liên quan). Unit test mới: `apply_dirty`,
  packet BGRA dirty-rect.

## 6. WebKitGTK hiện trạng (không sửa ngoài mục 3–4)

- Nhúng đúng: WebView native trong shell, 1 WebContext dùng chung,
  WebsiteDataManager bền + cookie SQLite, `HardwareAccelerationPolicy::
  Always` + WebGL khi công tắc GPU bật, không đặt
  `WEBKIT_DISABLE_DMABUF_RENDERER` → đường DMA-BUF upstream mặc định
  trên Wayland. Doctor đã báo nếu biến môi trường tắt DMA-BUF lọt vào.
- Chưa xác minh được trên VM: DMA-BUF thật sự chạy với R7 430 +
  Xwayland/Wayland (cần PC; dấu hiệu: `WEBKIT_DEBUG` / log WebKit hoặc
  đo CPU khi phát video — CPU thấp bất thường = DMA-BUF sống).
- Process: web process theo view/site + network process chung do
  upstream spawn; không bóp số process bằng API được (deprecated/no-op)
  — đòn bẩy là ngủ tab, đã có.

## 7. File sửa & cách hợp nhất

Xem báo cáo agent kèm patch. Helper và shell **phải ship cùng nhau**
(giao thức frame đổi). Thứ tự hợp nhất an toàn: helper → engines/cef.rs →
viewport → servo_cef/input → webkit_engine → main/doctor → tests.
