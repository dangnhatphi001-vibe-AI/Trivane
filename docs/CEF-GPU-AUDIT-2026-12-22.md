# Rà CEF GPU / ANGLE / Vulkan / texture / scroll — 22/12/2026

Phạm vi: chỉ rà soát, không sửa code. CEF 158.0.7 (Chromium 158.0.8127.108),
helper `native/cef/shadow_cef.cc`, shell GTK3 (`gtk 0.18`), viewport Cairo +
`GdkPixbuf`. Máy đích: i3-4350, R7 430 (Oland, RADV Vulkan 1.3, VA-API chỉ
H.264/MPEG2), màn 75Hz.

## Kết luận ngắn

GPU process đang bật thật (ANGLE gl-egl + GPU raster + VA-API), nhưng **khung
hình cuối vẫn đi đường CPU toàn phần và bị trần cứng 20fps**. Đó là nút thắt
scroll/animation lớn nhất, không phải ANGLE hay Vulkan. Thứ tự đáng làm:
(1) nâng frame rate, (2) cắt copy CPU, (3) probe shared-texture dmabuf,
(4) mới thử ANGLE-Vulkan. Đổi ANGLE backend trước khi sửa 20fps là tối ưu sai chỗ.

## 1. Hiện trạng đường khung hình

```
GPU process (ANGLE gl-egl/radeonsi, raster, WebGL, VA-API decode)
  -> OnPaint: buffer BGRA CPU, TOÀN khung (dirtyRects bị bỏ qua)
  -> vòng lặp scalar BGRA->RGBA, alloc vector mới mỗi khung (shadow_cef.cc:275-294)
  -> SendFrame: copy lần nữa vào vector đóng gói (shadow_cef.cc:105-123)
  -> pipe stdout (length-prefixed) sang Rust
  -> Vec<u8> -> glib::Bytes -> GdkPixbuf (servo_cef.rs:1129-1178)
  -> Cairo set_source_pixbuf + paint toàn viewport (viewport.rs:166-196)
```

Số đo suy ra: khung 1920×1080×4 = 8,29MB. Ở 20fps = 166MB/s qua pipe, cộng
~4 lượt copy CPU (swap kênh, đóng gói, đọc pipe, Cairo blit) ≈ 660MB/s lưu
lượng bộ nhớ chỉ để hiện khung — trên i3-4350 là đáng kể nhưng chưa phải trần;
trần thật là mục 2.

Điểm tốt sẵn có: tab nền chỉ vẽ khung đầu (`servo_cef.rs:1151-1155`),
`WasHidden` dừng paint, GPU tắt được qua `gpu_acceleration_enabled`
(`--shadow-gpu=off` -> `--disable-gpu --disable-gpu-compositing`), danh sách
switch Rust/C++ khớp nhau (`cef_gpu_switches()` trong `engines/mod.rs:83-94`
và `shadow_cef.cc:1094-1106`), `shadow://gpu` + doctor probe Mesa/Vulkan/VA-API thật.

## 2. P0 — `windowless_frame_rate = 20` (shadow_cef.cc:872)

Đây là trần fps của `OnPaint`, cứng 20 cho mọi tab, mọi lúc. Màn 75Hz mà
scroll/animation/video CEF tối đa 20fps — cảm giác giật là chắc chắn, GPU có
nhanh cũng vô ích. Mặc định CEF là 30; header `cef_browser.h` cho phép
`SetWindowlessFrameRate()` đổi động lúc chạy (chỉ UI thread).

Đề xuất theo nấc, đo từng nấc trên máy thật:

1. Nâng thẳng lên 60 khi tab active/visible, hạ 5–10 khi nền (dù tab nền đã
   `WasHidden` nên gần như không paint). 60fps = 497MB/s qua pipe ở 1080p —
   phải kèm mục 3 nếu CPU đuối, nếu không khung đến muộn và xếp hàng.
2. Tốt hơn: lấy refresh rate thật của monitor GTK (75Hz) làm trần, và dùng
   `external_begin_frame_enabled` + `SendExternalBeginFrame()` đồng bộ theo
   frame clock của GTK shell — khung sinh đúng nhịp vsync, không thừa không
   thiếu, scroll khớp chuyển động. Đây là đường đúng dài hạn cho OSR nhúng
   trong compositor của shell.
3. Kèm cơ chế **bỏ khung cũ**: nếu Rust chưa xử lý xong khung trước, khung mới
   ghi đè thay vì xếp hàng qua channel (hiện channel không có coalescing —
   khung stale vẫn được vẽ tuần tự, cộng độ trễ scroll). Chỉ giữ khung mới
   nhất mỗi tab.

Rủi ro: nâng fps mà không cắt copy sẽ đổi giật-20fps thành nóng CPU + trễ
hàng đợi. Đo bằng `frames_sent_` (đã có counter, `shadow_cef.cc:681`) + perf
sampler trước/sau.

## 3. P1 — Cắt copy CPU trên đường OnPaint

Theo thứ tự rẻ -> đắt:

1. **Bỏ vòng swap BGRA->RGBA**: Cairo `ARGB32` trên little-endian chính là
   BGRA trong bộ nhớ. Vẽ bằng `cairo::ImageSurface` format `ARgb32` trực tiếp
   từ buffer CEF thì mất hẳn 1 lượt copy + vòng lặp scalar từng pixel. Pixbuf
   chỉ còn cần cho Servo (PNG). Lưu ý alpha: hiện code ép alpha=255; với
   `background_color` opaque thì giữ nguyên hành vi đó.
2. **Dùng `dirtyRects`**: scroll thường chỉ bẩn một phần (dù scroll toàn trang
   thì bẩn gần hết). Gửi rect + chỉ copy vùng bẩn vào surface bền của shell,
   `queue_draw_area` đúng vùng. Lợi nhất khi gõ chữ, hover, animation nhỏ.
3. **Tái dùng buffer**: alloc `vector` mới mỗi khung ở cả hai phía; chuyển
   sang pool 2–3 buffer luân phiên theo kích thước.
4. **Bỏ pipe, dùng shared memory**: `memfd` + ring buffer (fd truyền qua
   socket `SCM_RIGHTS` lúc khởi động helper), pipe chỉ còn gửi header nhỏ
   (tab, seq, rect). Mất 1 lượt copy qua kernel + hết giới hạn băng thông pipe.
   Đây là bước đệm trước shared-texture, làm được ngay không phụ thuộc CEF.

## 4. P2 — Shared texture / OnAcceleratedPaint (dmabuf): probe trước, đừng tin comment

Hiện trạng: `shared_texture_enabled` không được set, không có
`OnAcceleratedPaint`. Header trong bản CEF đang dùng tự mâu thuẫn:
`internal/cef_types_linux.h:130-133` ghi "Currently only supported on Windows
(D3D11)", nhưng `cef_render_handler.h:150-173` mô tả Linux trả dmabuf planes
(fd/stride/offset/modifier) và struct `cef_accelerated_paint_info_t` Linux
đầy đủ. Upstream: hỗ trợ Linux vào CEF từ 2024 (commit "osr: Implement shared
texture support", ghi chú lúc đó là Linux chưa verify qua cefclient); có dự án
thật đang dùng dmabuf OSR trên Linux với CEF 150. Điều kiện tiên quyết là GPU
process khởi được — helper hiện chạy Ozone X11 qua Xwayland
(`engines/cef.rs:150-184` tự dò DISPLAY/XAUTHORITY) nên có display thật, khác
trường hợp headless bị rơi về OnPaint.

Probe rẻ (nửa buổi): bật `shared_texture_enabled=1`, implement
`OnAcceleratedPaint` chỉ để log (plane_count, format, modifier) + đếm tỉ lệ
accelerated vs OnPaint trên YouTube/trang scroll nặng, trên đúng R7 430.
Ba kết cục: (a) dmabuf về đều -> làm tiếp; (b) chỉ OnPaint -> đóng hướng này,
dồn sức mục 3.4; (c) crash GPU process -> fallback tự động về CPU path theo
công tắc sẵn có.

Nếu (a): đường import trong GTK3 là `GtkGLArea` + EGLImage từ dmabuf
(`EGL_LINUX_DMA_BUF_EXT`, kèm modifier) -> texture GL, vẽ quad. Handle chỉ
sống trong callback và thuộc pool của CEF: phải copy GPU->texture của shell
ngay trong callback (hoặc dup fd + giữ fence), không cache handle. Vì helper
là process riêng, fd phải qua `SCM_RIGHTS` trên Unix socket — giao thức hiện
tại là pipe stdout nên cần thêm socket điều khiển, đây là phần việc lớn nhất,
không phải phần GL. GTK4/`GdkTexture`+dmabuf sẽ gọn hơn nhưng shell đang GTK3,
đừng nâng GTK chỉ vì việc này.

## 5. P3 — ANGLE: gl-egl hiện tại đúng, Vulkan là thử nghiệm có điều kiện

Hiện tại `--use-angle=gl-egl` + `--enable-gpu-rasterization` + VA-API GL
(`VaapiVideoDecoder/Encoder, AcceleratedVideoDecodeLinuxGL/ZeroCopyGL`) —
đã verify trên R7 430/Mesa 26.3.2: WebGL renderer ANGLE/Mesa, không crash GPU
process. Đây là cấu hình an toàn, giữ làm mặc định.

`--use-angle=vulkan` (+ `Vulkan,VulkanFromANGLE,DefaultANGLEVulkan`) trên
RADV/Oland: khả thi về mặt driver (Vulkan 1.3), lợi ích kỳ vọng là raster/
compositing qua Vulkan và WebGPU. Nhưng: (i) VA-API zero-copy trên đường
Vulkan khác đường GL — có thể mất decode H.264 phần cứng hoặc thêm copy,
phải đo lại YouTube; (ii) Oland là GCN1, RADV hỗ trợ nhưng không phải ưu tiên
tối ưu; (iii) khi khung cuối vẫn qua OnPaint CPU, đổi backend gần như không
thấy khác biệt ở scroll. Chỉ thử sau mục 2+3, sau một công tắc riêng
(`--shadow-angle=vulkan|gl-egl`, mặc định gl-egl), tiêu chí giữ: WebGL
renderer string đúng, không crash GPU process trong 30 phút YouTube+scroll,
decode H.264 vẫn hardware, fps khung không thấp hơn gl-egl. Không thêm
`--ignore-gpu-blocklist` bừa — chỉ khi doctor/`chrome://gpu` tương đương cho
thấy tính năng bị blocklist chặn cụ thể trên Oland.

Thiếu sót nhỏ đáng bổ sung vào `shadow://gpu`: renderer string thật từ trong
CEF (eval `WEBGL_debug_renderer_info` hoặc trang GPU nội bộ của Chromium qua
DevTools protocol đã có observer), trạng thái VA-API decode thực tế theo
codec, fps OnPaint đo được + frame rate đang set. Hiện doctor probe từ hệ
thống (glxinfo/eglinfo/vulkaninfo) — đúng về máy, chưa chắc đúng về cái CEF
thực sự đang dùng.

## 6. Scroll

Đường đi: GTK `connect_scroll_event` (viewport.rs:261-288) -> notch rời rạc
±90px, touchpad delta ×70 -> `viewport_scroll` (input.rs:985-1012) đảo dấu,
**làm tròn về i32** -> JSON qua stdin -> `SendMouseWheelEvent` (int).
Vấn đề:

1. Trần 20fps (mục 2) là nguyên nhân giật chính; scroll mượt nội bộ của
   Chromium bị lấy mẫu lại ở 20Hz.
2. Làm tròn từng sự kiện giết delta nhỏ của touchpad: cuộn chậm <0,5px/sự
   kiện thành 0, cuộn vừa bị lượng tử hoá — cảm giác khựng bậc thang. Cần
   bộ tích luỹ phần dư (accumulator f64 mỗi tab, chỉ gửi phần nguyên, giữ
   phần lẻ) — sửa rẻ, hiệu quả rõ trên touchpad.
3. Notch 90px cố định: không theo cài đặt hệ thống, không phân biệt chuột
   thường/touchpad ngoài hệ số 70. Chromium tự làm smooth-scroll animation
   cho wheel rời rạc; gửi delta đều và để nó animate là đúng, đừng tự thêm
   quán tính phía shell (hai lớp smooth chồng nhau gây trôi).
4. Mỗi sự kiện scroll là 1 dòng JSON qua pipe stdin — tần suất touchpad cao
   (hàng trăm/giây) thì nên gộp delta theo frame clock của shell rồi gửi 1
   lần/frame, khớp luôn với external begin frame ở mục 2.2.

## Thứ tự làm đề xuất

| Nấc | Việc | Kỳ vọng | Rủi ro |
|---|---|---|---|
| 1 | Frame rate 60/active + bỏ khung cũ (coalescing) | Hết trần 20fps | CPU/pipe nóng — đo |
| 2 | Accumulator delta scroll + gộp theo frame | Touchpad hết khựng | Thấp |
| 3 | Cairo ARGB32 bỏ swap kênh + dirty rects | -1..2 lượt copy/khung | Trung bình (đổi đường vẽ CEF) |
| 4 | memfd ring thay pipe khung | Hết copy qua kernel | Trung bình (giao thức mới) |
| 5 | Probe shared-texture dmabuf trên R7 430 | Biết chắc có đường zero-copy không | Thấp (chỉ log) |
| 6 | GtkGLArea + EGLImage dmabuf (nếu 5 xanh) | Zero-copy thật, 75fps rẻ | Cao (socket fd, sync/fence) |
| 7 | Thử ANGLE-Vulkan sau công tắc | WebGPU/raster Vulkan | Trung bình (VA-API, ổn định Oland) |

Mỗi nấc đo bằng cùng một kịch bản: trang dài scroll liên tục + YouTube
1080p, ghi fps khung thực, CPU helper+shell, dropped/stale frame count.
Không nấc nào cần publish/cài PC để rà tiếp; nấc 5–7 cần máy thật có R7 430
mới kết luận được.
