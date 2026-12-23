# Servo embed API 0.9.0 — surface/GPU (rà riêng, swarm micro 4)

Ngày: 22/12/2026. Phạm vi: **chỉ** bề mặt render/GPU của API nhúng Servo
(`RenderingContext` và 3 bản dựng sẵn, đường lấy frame ra, khả thi zero-copy
với shell GTK3 hiện tại). Không sửa code chính, không build, không cài PC.
Doc tổng quát embedding/input/IME/cookie nằm ở
`docs/research-servo-embedding.md`; file này đào sâu riêng surface/GPU và
**sửa/bổ sung 3 điểm doc đó chưa có** (mục 4).

## 0. Mốc phiên bản và độ tin của nguồn — đọc trước

- Crate `servo` **0.9.0** có thật trên crates.io, published
  2026-12-10; blog release 0.9.0 đăng 2026-12-11 (585 commit từ 0.8.0).
  Phần embedder được blog nêu: C API tự quyết thời điểm vẽ frame,
  WebDriver chờ load, TLS provider tùy chọn — **không có thay đổi
  surface/GPU nào được nêu trong 0.9.0**.
- `doc.servo.org` là doc của nhánh đang phát triển (crawl 22/12/2026,
  ~11 ngày sau 0.9.0), **không ghim theo tag 0.9.0**. Chữ ký API dưới đây
  đọc từ doc/source đó; trước khi code spike phải đối chiếu lại với
  source crate `servo = "=0.9.0"` đã pin (registry source sau khi
  `cargo fetch` ở máy trợ lý), đặc biệt 2 API ở mục 4.2–4.3.
  `render_to_parent_callback` đã tồn tại trước 0.9.0 (PR servoshell
  #40128 dùng nó, crawl ~23 ngày trước 22/12); `surfman_details()` chưa
  xác định được mốc ra đời từ nguồn đã rà — coi là **cần kiểm chứng**.
- Hiện trạng ShadowBrowser đối chiếu: shell GTK3 (`gtk = "0.18.2"`,
  `webkit2gtk 2.0.1`), viewport Servo/CEF là `DrawingArea` + `Pixbuf`
  (`crates/shadowbrowser/src/ui/viewport.rs`), frame Servo hiện đi qua
  WebDriver screenshot PNG. Baseline lag: `docs/SERVO-LAG-2026-12-22.md`.

## 1. Kết luận ngắn

1. **API công khai không phơi frame GPU của trang.** Không có getter nào
   cho texture/FBO của `OffscreenRenderingContext` (trường `framebuffer`
   private, `texture_id` nằm trong struct `Framebuffer` private), không
   dma-buf fd, không EGLImage, không fence. Đường lấy frame chính thức
   duy nhất ra khỏi offscreen context là `read_to_image()` — readback
   RGBA về RAM.
2. **Có một đường GPU-GPU chính thức nhưng chỉ tới cửa sổ cha**:
   `OffscreenRenderingContext::render_to_parent_callback()` blit FBO
   offscreen sang framebuffer của `WindowRenderingContext` cha. Nó
   **không nhận target FBO tùy ý** nên không cắm thẳng vào `GtkGLArea`
   được; nó hợp với shell tự sở hữu cửa sổ GL (servoshell/egui, winit).
   Với GTK3, cửa sổ cha là `wl_surface` của GTK — chính là chỗ xung đột.
3. **Zero-copy thật cho ShadowBrowser = tự implement `RenderingContext`**
   (trait công khai, dyn-compatible) bọc EGL context của mình, hoặc
   fork/patch nhỏ. Đây là kết luận giữ nguyên từ doc tổng, nhưng lý do
   chặt hơn: cả 2 cửa "có sẵn" (readback, blit-to-parent) đều không tới
   được compositor của GTK.
4. **Offscreen vẫn cần cửa sổ thật**: `OffscreenRenderingContext` chỉ tạo
   được từ `WindowRenderingContext::offscreen_context(&Rc<Self>, size)`,
   mà parent cần `DisplayHandle` + `WindowHandle` (raw-window-handle)
   và surfman tạo **widget surface** trên cửa sổ đó ngay lúc khởi tạo,
   kể cả khi không bao giờ `present`. Upstream 0.9.0 không có
   `new_offscreen_only` — browser cộng đồng rumb phải fork thêm đúng
   hàm này. Đây vẫn là câu hỏi số 1 của spike trên Wayland/GTK3.
5. `SoftwareRenderingContext` là bản duy nhất **không cần cửa sổ**
   (generic surface + software adapter) — chắc chắn chạy để làm
   baseline/spike logic, nhưng raster CPU, không ship cho trang động.

## 2. Trait `RenderingContext` — toàn bộ bề mặt

Quản lý một OpenGL/GLES context; implementor tự lo tạo/hủy context và
tài nguyên kèm theo. Dyn-compatible (`Rc<dyn RenderingContext>`).

Method bắt buộc (7):

| Method | Ý nghĩa / hệ quả |
|---|---|
| `read_to_image(source_rectangle: DeviceIntRect) -> Option<RgbaImage>` | Đọc frame về RAM dạng RGBA; `None` nếu chưa render. Double-buffered thì đọc back buffer, dùng được **trước** `present()`. |
| `size() -> PhysicalSize<u32>` | Kích thước device pixel. |
| `resize(size)` | Đổi kích thước surface. |
| `present()` | Đưa frame ra màn hình; double-buffered = swap buffers. |
| `make_current() -> Result<(), surfman::Error>` | Context thành current trên thread gọi; sau đó mới gọi GL được. |
| `gleam_gl_api() -> Rc<dyn gleam::gl::Gl>` | API GL qua gleam (WebRender dùng). |
| `glow_gl_api() -> Arc<glow::Context>` | API GL qua glow (embedder/blit dùng). |

Method có mặc định (7) — mặc định đều là "không có":

| Method | Mặc định | Ghi chú |
|---|---|---|
| `prepare_for_rendering()` | no-op | Bind FBO trước khi Servo vẽ. |
| `size2d()` | suy ra từ `size()` | — |
| `create_texture(surface) -> Option<(SurfaceTexture, u32, Size2D<i32>)>` | `None` | **Cho WebGL**, không phải frame trang: biến surfman `Surface` của WebGL thành GL texture cho WebRender composite. |
| `destroy_texture(surface_texture) -> Option<Surface>` | `None` | Trả surface WebGL lại. |
| `connection() -> Option<surfman::Connection>` | `None` | Kết nối display server cho WebGL. |
| `adapter() -> Option<surfman::Adapter>` | `None` | Adapter GPU cho WebGL. |
| `refresh_driver() -> Option<Rc<dyn RefreshDriver>>` | `None` | `None` = refresh driver theo timer mặc định; có bản `new_with_refresh_driver` ở cả 3 context dựng sẵn để gắn nhịp vsync của embedder. |

Hệ quả khi tự implement: bỏ trống 4 method WebGL
(`create_texture`/`destroy_texture`/`connection`/`adapter`) thì trang
chạy nhưng **WebGL mất đường composite** — custom context phải nối đủ
bốn cái này qua surfman của chính mình, không chỉ lo frame trang.

Kiểu dữ liệu trong chữ ký (`PhysicalSize` của crate `dpi`, `DeviceIntRect`
của webrender_api, `surfman::{Surface, Connection, Adapter, Error}`,
`gleam`, `glow`) **không được crate `servo` re-export** (lib.rs chỉ
re-export 4 type context; `paint_api` chỉ `pub use surfman::Error`).
Embedder phải tự khai dependency `dpi`/`euclid`/`gleam`/`glow`/`surfman`
**đúng phiên bản Servo 0.9.0 dùng** — lệch version là lệch type, không
compile. Đây là chi phí bảo trì mỗi lần nâng Servo, cần ghi vào spike.

## 3. Ba context dựng sẵn (đọc từ source `rendering_context.rs`)

Cả ba dùng chung lõi private `SurfmanRenderingContext`: surfman
`Device` + `Context` trong `RefCell`, context GL yêu cầu
`ALPHA | DEPTH | STENCIL`, phiên bản **GLES 3.0 hoặc GL 3.2** tùy
`connection.gl_api()`, surface tạo với `SurfaceAccess::GPUOnly`.
`Rc`/`RefCell` khắp nơi ⇒ context sống trên **một thread** (main thread
GTK), `make_current` theo thread đó; hai stack GL (GTK/GDK và surfman)
cùng thread là rủi ro đã có báo cáo thực tế từ embedder SDL2 (lệch
GL/GLES làm context creation fail, phải ép cùng API trước khi init).

### 3.1 `WindowRenderingContext` — vẽ toàn bộ cửa sổ

- `new(display_handle, window_handle, size) -> Result<Self, Error>`:
  `Connection::from_display_handle` → adapter phần cứng → tạo
  **widget surface** từ window handle → bind → make_current.
  Panic (`expect`) nếu tạo native widget thất bại — lỗi này không trả
  `Result`, embedder không bắt được bằng `?`.
- `present()` = `present_bound_surface` (swap/đưa surface lên widget);
  `resize()` resize bound surface, lỗi chỉ log warn.
- `offscreen_context(self: &Rc<Self>, size) -> OffscreenRenderingContext`
  — cửa duy nhất tạo offscreen.
- `take_window()` / `set_window(window_handle, size)`: gỡ/đổi cửa sổ
  đang render (kèm TODO upstream: sẽ bỏ khi WebView thay được
  RenderingContext). Hữu ích nếu cửa sổ GTK bị unrealize/realize lại,
  nhưng `set_window` cũng `expect` khi tạo widget.
- Không hợp làm viewport trong shell GTK3: nó sơn **toàn bộ** cửa sổ,
  chrome UI của GTK cũng sơn lên cùng `wl_surface`.

### 3.2 `OffscreenRenderingContext` — FBO riêng, cha là window context

- Cấu trúc: `parent_context: Rc<WindowRenderingContext>`, `size: Cell`,
  `framebuffer: RefCell<Framebuffer>`. FBO gồm texture màu **RGBA8**
  (`TEXTURE_2D`, filter NEAREST) + renderbuffer **DEPTH24**, tạo bằng
  gleam GL của parent — tức **cùng GL context với parent**, không phải
  context riêng.
- `prepare_for_rendering()` bind FBO đó; Servo/WebRender vẽ vào texture.
- `present()` là **no-op** (đã bỏ double-buffering): frame nằm yên trong
  FBO cho tới khi embedder tự lấy ra bằng readback hoặc blit-to-parent.
- `resize()` tạo FBO mới rồi **blit GPU phần giao nhau** từ FBO cũ sang
  (giữ được hình khi kéo cửa sổ), assert kích thước ≥1×1 (panic nếu 0).
- `make_current`/`gleam_gl_api`/`glow_gl_api`/`create_texture`/
  `connection`/`adapter` đều ủy quyền cho parent.
- `parent_context()` getter công khai.

### 3.3 `SoftwareRenderingContext` — không cửa sổ, raster CPU

- `new(size)`: `Connection::new()` + `create_software_adapter()` +
  **generic surface** + swap chain gắn kèm. Không cần window handle.
- `present()` swap buffers của swap chain (`PreserveBuffer::No`).
- Doc chính thức tự ghi "generally have bad performance". Vai trò duy
  nhất trong ShadowBrowser: baseline đo/spike logic khi chưa giải được
  câu hỏi cửa sổ cha, và fallback QA Xvfb. Không phải đường ship.

## 4. Ba điểm doc tổng chưa có / cần sửa

### 4.1 `read_to_image` đắt hơn "một lần copy" — có lật dọc bằng CPU

Source `Framebuffer::read_framebuffer_to_image`: bind FBO →
`gl.read_pixels(RGBA, UNSIGNED_BYTE)` vào `Vec` mới cấp phát mỗi frame →
**lật dọc ảnh bằng CPU** (swap từng cặp hàng, chạm toàn bộ buffer) →
`RgbaImage::from_raw`. Tức mỗi frame tối thiểu: 1 readback GPU→RAM +
1 lượt CPU qua toàn bộ pixel + cấp phát 8,3MB (1920×1080×4B) +
upload lại phía GTK/cairo. Ở 60fps: ~500MB/s readback, chưa tính lật
dọc và composite. 1280×800: 4,1MB/frame. Spike nấc 1 phải đo tách
`paint` / `read_to_image` / vẽ GTK như doc tổng đã đề, và kỳ vọng
30–60fps trang thường là **giả thuyết cần số đo trên i3-4350**, không
phải tính chất của API.

### 4.2 `render_to_parent_callback` — blit GPU có sẵn, nhưng đích cố định

```rust
pub fn render_to_parent_callback(&self)
    -> Option<Box<dyn Fn(&glow::Context, Rect<i32>) + Send + Sync>>
```

- Callback chụp sẵn FBO offscreen (nguồn) và framebuffer của parent
  (đích) **tại thời điểm tạo**; khi gọi với `(gl, target_rect)` nó
  clear vùng đích (scissor) rồi `blit_framebuffer` COLOR, NEAREST.
  Đây là cách servoshell (egui) và các shell egui-glow composite
  WebView vào cửa sổ GL của mình — GPU-GPU, không readback.
- Giới hạn cứng cho ShadowBrowser: đích là framebuffer của **widget
  surface cha**, không phải FBO/texture của `GtkGLArea`. Muốn dùng
  phải để surfman sở hữu cửa sổ hiển thị — xung đột trực tiếp với GTK
  đang sở hữu `wl_surface` và tự composite chrome UI. Không có tham số
  nào để đổi đích.
- Callback `Send + Sync` nhưng FBO id chụp sẵn: resize tạo FBO mới thì
  callback cũ trỏ FBO đã hủy — phải tạo lại callback sau mỗi resize/
  mỗi frame như servoshell làm, không cache dài hạn.

### 4.3 `surfman_details()` — cửa thoát hiểm chưa ghi trong doc tổng

```rust
pub fn surfman_details(&self) -> (RefMut<'_, Device>, RefMut<'_, Context>)
```

- Chỉ có trên `WindowRenderingContext`; trả borrow mutable trực tiếp
  tới surfman `Device`/`Context` bên trong. Về lý thuyết embedder tạo
  được generic surface/texture riêng trên cùng device, hoặc can thiệp
  surface của parent.
- Ràng buộc: type `Device`/`Context` là của crate `surfman` (phải tự
  khai dep đúng version, mục 2); giữ `RefMut` là chặn mọi thao tác
  Servo cần borrow đó (paint/present/readback) — chỉ mượn ngắn, không
  giữ qua `spin_event_loop`. Và nó vẫn **không cho FBO/texture của
  frame trang** ở offscreen context.
- Mốc phiên bản chưa xác minh được (mục 0): không dựa kiến trúc vào nó
  cho tới khi đối chiếu source 0.9.0 đã pin.

## 5. Mô hình frame (phía embedder quyết nhịp)

Từ doc `WebView`: mỗi WebView có một RenderingContext; Servo gọi
`WebViewDelegate::notify_new_frame_ready` khi cần vẽ lại → embedder gọi
`WebView::paint()` (vẽ vào context) → nếu double-buffered thì
`RenderingContext::present()`. Với offscreen, `present` no-op nên bước
3 thay bằng readback/blit của embedder. Repaint do damage vẫn gọi
paint+present được kể cả khi không có notify. Gắn nhịp vào frame clock
GTK (`add_tick_callback`) để khóa 75Hz màn đích và tránh vẽ thừa;
`refresh_driver` tùy biến (mục 2) là cửa chính thức để Servo biết nhịp
vsync thay vì timer mặc định — spike nên thử cả hai và đo rAF.

## 6. Các đường lấy frame, xếp theo mức can thiệp

| # | Đường | Copy/frame | Điều kiện | Đánh giá cho ShadowBrowser |
|---|---|---|---|---|
| A | Hiện tại: servoshell headless + WebDriver screenshot PNG | software render + PNG encode/decode + base64 + HTTP | — | Trần đo 5–9fps (doc lag). Mốc so sánh. |
| B | `SoftwareRenderingContext` + `read_to_image` → Pixbuf | raster CPU + readback + lật dọc CPU | không cần cửa sổ | Chỉ baseline/spike logic. |
| C | `OffscreenRenderingContext` (GPU) + `read_to_image` → Pixbuf | WebRender GPU + readback 8,3MB@1080p + lật dọc + upload cairo | **giải được cửa sổ cha trên GTK3/Wayland** | Nấc 1 của doc tổng. Bỏ PNG/base64/HTTP; fps thật phải đo. |
| D | Offscreen + `render_to_parent_callback` | 1 blit GPU-GPU | surfman sở hữu cửa sổ hiển thị | Không dùng được với GTK sở hữu cửa sổ (mục 4.2). |
| E | Custom `RenderingContext`: EGL context riêng (share group với GDK hoặc surfaceless), FBO color = texture dma-buf/EGLImage, `present` = fence + export | 0 copy CPU; 1 blit GPU nếu cần đổi format | tự nối WebGL surface/adapter/connection; unsafe EGL; test Mesa R7 430 | Đường zero-copy duy nhất không fork. Rủi ro cao nhất, làm sau khi C đo xong. |
| F | Fork Servo thêm `new_offscreen_only` (kiểu rumb) + dma-buf export | như E | duy trì fork qua mỗi release tháng | Chỉ khi E chứng minh trait thiếu cửa thật sự. |
| G | Helper subprocess (như CEF helper) + dma-buf qua SCM_RIGHTS | như E + IPC | tự viết IPC frame/input/delegate | Giữ cách ly crash theo tab; servo-gtk GTK4 đã chọn mô hình này. |

Lưu ý đường E: trait không cấm `read_to_image` trả `None`/ảnh rỗng cho
đường chính (screenshot tính năng phụ mới cần), và `prepare_for_rendering`
là chỗ bind FBO dma-buf của mình trước mỗi paint. Điểm chưa biết phải
spike: Mesa trên R7 430 có cho EGL surfaceless context + export
`EGL_MESA_image_dma_buf_export` từ texture FBO và GTK3 import EGLImage
vào `GtkGLArea` trên Wayland hay không (GTK blog xác nhận đường
dma-buf→EGLImage chạy trên Wayland, GLX thì không; chưa ai đo tổ hợp
Servo+GTK3+R7 430 này). rumb đã làm Servo GL→dma-buf→wgpu Vulkan và
xóa readback, nhưng tự ghi **chưa benchmark** — bằng chứng khả thi,
không phải bằng chứng nhanh.

## 7. Câu hỏi spike phải trả lời (theo thứ tự chặn)

1. Tạo `WindowRenderingContext` từ handle cửa sổ GTK3 trên Wayland
   (GDK Wayland display/window handle → raw-window-handle) có thành
   công không, và việc surfman tạo widget surface trên `wl_surface`
   của GTK có phá composite của GTK nếu parent **không bao giờ**
   present không? Thử cả X11/Xvfb để tách lỗi. Nếu vỡ: đường C chết,
   nhảy thẳng E (custom context không cần cửa sổ) hoặc B làm baseline.
2. Đối chiếu chữ ký mục 2–4 với source crate `servo = "=0.9.0"` đã pin;
   ghi version chính xác của `surfman`/`gleam`/`glow`/`dpi`/`euclid`
   mà 0.9.0 kéo theo.
3. Đo tách `paint` / `read_to_image` (gồm lật dọc) / Pixbuf+cairo ở
   1280×800 và 1920×1080 trên PC đích; so baseline doc lag.
4. GL API của surfman trên máy đích là GL hay GLES, có xung đột với
   context của GDK/WebKitGTK cùng process không (bài học SDL2: ép cùng
   API trước mọi init GL).
5. Resize liên tục: FBO tạo mới + blit giữ hình có khựng/nháy không;
   callback blit (nếu thử D trong cửa sổ winit riêng) tạo lại mỗi frame.
6. WebGL1/2 trong offscreen context: `create_texture` ủy quyền parent
   có composite đúng không khi parent không present.

Tiêu chí đạt/không đạt và giai đoạn A/B giữ nguyên như mục 9 của
`docs/research-servo-embedding.md`.

## 8. Nguồn

Chính thức Servo (doc/source đọc 22/12/2026; lưu ý mốc phiên bản mục 0):

- Trait `RenderingContext` (14 method, dyn-compatible):
  https://doc.servo.org/servo/trait.RenderingContext.html
- Source `rendering_context.rs` (3 context, FBO, readback+lật dọc,
  `render_to_parent_callback`, `surfman_details`, GL 3.2/GLES 3.0):
  https://doc.servo.org/src/paint_api/rendering_context.rs.html
- `OffscreenRenderingContext`:
  https://doc.servo.org/servo/struct.OffscreenRenderingContext.html
- `WindowRenderingContext` (widget surface, `offscreen_context`):
  https://doc.servo.org/servo/struct.WindowRenderingContext.html?search=
- `SoftwareRenderingContext` (software GL, read_to_image):
  https://doc.servo.org/servo/struct.SoftwareRenderingContext.html
- `WebView` (rendering model paint/present, notify_new_frame_ready):
  https://doc.servo.org/servo/struct.WebView.html
- Crate `servo` (mô hình embedding, 3 context dựng sẵn hoặc custom):
  http://doc.servo.org/servo/index.html?search=as_ref
- Servo 0.9.0 release (11/12/2026, embedder changes):
  https://servo.org/blog/2026/12/11/servo-0.9.0-release/
- Crate `servo` 0.9.0 trên crates.io (published 2026-12-10):
  https://crates.io/crates/servo
- Ba RenderingContext dựng sẵn ra đời (blog 2025-03-10):
  https://Servo.org/blog/2025/03/10/this-month-in-servo/
- servoshell dùng `render_to_parent_callback` (PR #40128):
  https://github.com/servo/servo/pull/40128/files/19126c29d6d0fe612cffabe686be3483dff8ab6e

Bên thứ ba (kinh nghiệm thực tế, không phải cam kết upstream):

- rumb: fork `new_offscreen_only`, readback 3 lượt, dma-buf export,
  chưa benchmark zero-copy: https://paski.dev/notes/two-renderers-one-window
- retsurf/SDL2: hai GL context cùng thread, lệch GL/GLES,
  SoftwareRenderingContext + read_to_image:
  https://mxmgorin.dev/blog/retsurf-servo-sdl2/
- surfman Wayland surface (generic vs widget, SurfaceTexture):
  https://doc.servo.org/src/surfman/wayland/surface.rs.html

Trong repo: `docs/research-servo-embedding.md`,
`docs/SERVO-LAG-2026-12-22.md`, `Cargo.toml` (gtk 0.18.2),
`crates/shadowbrowser/src/ui/viewport.rs`.
