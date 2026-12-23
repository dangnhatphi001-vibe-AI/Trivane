# WebKitGTK GPU / DMA-BUF / VA-API trên R7 430 — rà soát (swarm micro 7, 22/12/2026)

Phạm vi: chỉ đọc code + tài liệu upstream, viết file này. Không sửa code chính,
không cài/chạy gì trên PC của PhiShadow. Mọi mục "cần đo" là việc để vòng sau
chạy trên máy thật; số nào chưa đo ghi rõ chưa đo.

Máy đích: i3-4350 (iGPU Intel HD 4600) + AMD Radeon R7 430 (Oland, GCN1,
PCI `0x1002:0x6611`, VRAM 2048MB — fixture trong `doctor.rs`), Mesa hệ thống
26.3.2 Kisak, Wayland/GNOME, 2 màn hình ép 75Hz. Stack: GTK3 (`gtk 0.18.2`) +
`webkit2gtk 2.0.1` (API `webkit2gtk-4.1`), WebKitGTK lấy từ hệ thống, không bundle.

## 1. Hiện trạng trong code — phần đúng

- `crates/shadowbrowser/src/ui/app/webkit_engine.rs:892-906` (`start_webkit`):
  công tắc `gpu_acceleration_enabled` (mặc định BẬT, ghi đè tạm bằng
  `SHADOW_GPU_ACCELERATION`, đọc tươi mỗi WebView — `engines/mod.rs:37-79`)
  map thẳng sang `HardwareAccelerationPolicy::Always` + `enable_webgl(true)`,
  tắt thì `Never` + WebGL tắt. Đây là fallback phần mềm thật cho compositing,
  không phải nhãn.
- Không nơi nào set `WEBKIT_DISABLE_DMABUF_RENDERER` / `WEBKIT_DISABLE_COMPOSITING_MODE`
  trong code, script hay `.desktop` (grep toàn repo: chỉ `doctor.rs` đọc để báo,
  và `docs/VIEWPORT-BLACK-INVESTIGATION.md` từng thử tay dưới Xvfb). Đúng hướng:
  ở chế độ accelerated, WebKitGTK luôn chuyển frame composited từ web process
  sang UI process bằng DMA-BUF/GBM, import một lần, không copy pixel qua CPU
  [1] — shell không cần (và không nên) tự chế đường frame cho nhân này.
- Media bật đủ: `enable_media`, `enable_media_stream`, `enable_mediasource`,
  `enable_webaudio` (`webkit_engine.rs:888-891`) — điều kiện cần cho YouTube/MSE.
  Codec thật chạy được hay không là chuyện GStreamer hệ thống, xem mục 3.
- `doctor.rs:538-562` báo trạng thái nhân WebKit theo công tắc + biến
  `WEBKIT_DISABLE_DMABUF_RENDERER`; cách đọc `!= "0"` khớp upstream
  (`getenv(...) && strcmp(..., "0")` [2]) — `=0` không tắt DMA-BUF, doctor
  không sai ở điểm này. Lệch duy nhất: giá trị rỗng `""` upstream coi là tắt,
  doctor coi là không tắt (vặt, nhưng sửa một dòng khi tiện).

## 2. Lỗ hổng chẩn đoán: shadow://gpu chưa chứng minh được DMA-BUF đang chạy

Dòng "GPU · Nhân WebKitGTK" luôn `ok=true` và chỉ khẳng định *cờ đã áp khi mở
tab* + *biến tắt không có mặt*. Nó không biết:

- phiên đang là Wayland native hay XWayland (`GDK_BACKEND`, `WAYLAND_DISPLAY`,
  `XDG_SESSION_TYPE` không được probe) — comment ở `webkit_engine.rs:896` nói
  "DMA-BUF renderer on Wayland is its own default", nhưng upstream dùng DMA-BUF
  cho accelerated mode cả trên X11 [1]; dưới GTK3 đường import cũng kém hơn
  GTK4 (`GdkDmabufTextureBuilder` chỉ khi GTK đủ mới + GDK dùng EGL/Vulkan [1]).
  Không biết backend thì không kết luận được chi phí present thật.
- phiên bản WebKitGTK runtime (`webkit_get_*_version` — `docs/webkit-audit-d/probe.c`
  in được, doctor thì không). Version quyết định hành vi env/bug, xem mục 5.
- renderer thật của WebKitWebProcess (radeonsi hay llvmpipe): `glxinfo`/`eglinfo`
  trong doctor đo stack hệ thống của tiến trình doctor, không phải của web
  process. Máy này có **hai GPU** (HD 4600 + R7 430) và repo không pin thiết bị
  ở đâu cả (không `DRI_PRIME`, không `LIBVA_DRIVER_NAME`, không chọn render
  node): WebKit chọn DRM device theo GDK display, plugin `va` của GStreamer
  mặc định lấy DRM device đầu tiên nó thấy [3]. Decode trên Intel rồi composite
  trên AMD (hoặc ngược lại) là copy chéo thiết bị âm thầm — doctor liệt kê
  `card*` nhưng không đối chiếu được ai đang decode/composite cho WebKit.

Đề xuất (vòng code sau, không làm ở đây): doctor thêm 4 dòng rẻ — backend GDK +
loại phiên, version WebKitGTK, `vainfo` driver string + render node tương ứng,
mô tả thiết bị của element `vah264dec` (gst-inspect ghi sẵn tên GPU [4]).
Và hạ `ok` của dòng WebKit xuống phụ thuộc renderer không phải llvmpipe.

## 3. VA-API: trần codec của Oland + chuỗi phụ thuộc không được đóng gói

- Trần cứng phần cứng: VA-API của Oland chỉ **H.264 + MPEG2** (fixture
  `doctor.rs` từ máy thật + `docs/CHANGELOG-OVERNIGHT.md:374`). Không VP9,
  không AV1, không HEVC, không VP8. Hệ quả trực tiếp: YouTube mặc định phục vụ
  VP9/AV1 ⇒ nhân WebKit **giải mã bằng CPU i3-4350**, bất kể công tắc GPU bật.
  "YouTube 4K VP9 0 dropped frames" đã đo trên máy thật là thành tích CPU +
  compositing GPU, **không phải** bằng chứng HW decode. Muốn VA-API ăn thì
  phải ép YouTube về H.264 (kiểu h264ify / lọc codec MSE) và chấp nhận trần
  1080p — đánh đổi chất lượng lấy CPU, là quyết định sản phẩm của PhiShadow,
  không tự bật. Đáng làm A/B đo CPU% WebKitWebProcess: VP9 1080p/4K hiện tại
  vs H.264 1080p ép codec.
- Chuỗi phụ thuộc không nằm trong gói: `scripts/build-deb.sh:117` Depends chỉ có
  GTK/WebKit/Soup/glib/libc. Đường VA-API cần thêm, theo thứ tự: driver VA của
  Mesa (`mesa-va-drivers`, cho `radeonsi_drv_video.so`), plugin `va` mới
  (`vah264dec`, nằm trong `gstreamer1.0-plugins-bad` [5]), và decoder H.264
  phần mềm dự phòng (`gstreamer1.0-plugins-ugly`/`gstreamer1.0-libav`/
  openh264) cho máy không có VA. `libwebkit2gtk-4.1-0` kéo theo một phần
  GStreamer base/good qua Depends của nó, nhưng `plugins-bad`/`mesa-va-drivers`
  thì không được bảo đảm — máy sạch cài .deb có thể mất HW decode (hoặc mất
  H.264 hẳn) mà doctor chỉ báo "video giải mã bằng CPU" chứ install không
  gợi ý gói. Nên đưa các gói này vào `Recommends` của .deb + dòng gợi ý trong
  `install.sh --check`/doctor khi thiếu.
- Legacy vs mới: WebKitGTK từ 2.36.3 tránh plugin VA-API legacy
  (`vaapih264dec` của `gstreamer1.0-vaapi`) vì hay gây lỗi render, chỉ bật lại
  bằng `WEBKIT_GST_ENABLE_LEGACY_VAAPI=1` [6]. Đừng cài/gợi ý
  `gstreamer1.0-vaapi`, đừng set biến đó — đường đúng là plugin `va`.
  Doctor probe `gst-inspect-1.0 va` là đúng plugin; tốt.
- Công tắc GPU tắt không tắt VA-API: `Never` + WebGL tắt chỉ giết compositing/
  WebGL; GStreamer vẫn có thể decode H.264 bằng VA-API. Nhãn Settings/doctor
  "TẮT — chạy phần mềm" (`doctor.rs:363`) nói quá một nửa. Hoặc sửa chữ, hoặc
  khi tắt thật sự muốn phần mềm thì phải thêm `GST_PLUGIN_FEATURE_RANK` hạ rank
  `vah264dec` lúc spawn — chưa cần, sửa chữ rẻ hơn và trung thực hơn.
- Tương tự, `enable_accelerated_2d_canvas` / smooth scrolling / media
  capabilities / encrypted media: code không đụng, ăn mặc định upstream
  (`probe.c` in các mặc định này nhưng repo chưa lưu kết quả chạy trên PC).
  Canvas 2D tăng tốc trên Oland có thể là lợi (game/đồ thị) hoặc hại
  (VRAM 2GB, 2 màn 75Hz, nhiều WebView) — chưa có số, đừng đoán.

## 4. Always vs OnDemand — chưa ai đo

`Always` ép compositing GPU cả cho trang chữ tĩnh: mỗi tab WebKit giữ buffer
GBM + context GL trên card 2GB. `OnDemand` chỉ composite khi trang thật sự cần
(transform/animation/video/WebGL), đổi lại có thể khựng nhịp đầu khi cuộn.
Upstream mặc định `Always` từ lâu, code hiện tại theo upstream — hợp lý, nhưng
trên đúng máy yếu này thì đây là A/B đáng đo nhất của nhân WebKit.
`docs/webkit-audit-d/probe.c` đã có sẵn núm `PROBE_HW=always|never|ondemand` +
đo rAF p50/p95/p99 khi cuộn + transform; repo chưa có kết quả chạy trên PC.
Đo kèm RSS WebKitWebProcess và VRAM (`amdgpu_top`/`radeontop`) cho 3 chế độ
trên cùng trang nặng + trang chữ, rồi mới chốt.

## 5. Thang fallback khi DMA-BUF gãy — thứ tự đúng

Nếu sau này gặp trắng trang/flicker/crash render trên một tổ hợp Mesa/compositor
nào đó, thử theo thứ tự này (mỗi bước chỉ một biến, ghi version WebKitGTK kèm):

1. `WEBKIT_DMABUF_RENDERER_FORCE_SHM=1` — vẫn accelerated compositing, chỉ đổi
   transport frame sang shared memory.
2. `WEBKIT_DISABLE_DMABUF_RENDERER=1` — lưu ý bug upstream đã báo trên
   WebKitGTK 2.52.3: biến này làm crash khi trang gọi
   `document.startViewTransition()` (transport set rỗng, backing store null),
   trong khi `FORCE_SHM` thì sống [2]. Đây là lý do FORCE_SHM đứng trước.
3. `WEBKIT_DISABLE_COMPOSITING_MODE=1` — tắt accelerated compositing hẳn,
   tương đương phía env của policy `Never`.

Không set cứng biến nào trong `.desktop`/launcher: trên R7 430 + Mesa 26.3.2
hiện tại DMA-BUF đang chạy thật (YouTube 4K mượt), set cứng là tự chặt đường
frame không-copy duy nhất của nhân mặc định. Các biến này cũng rò sang tiến
trình con (CEF helper, Servo, xdg-open) nếu set ở shell — chỉ set khi debug.

## 6. Giao cắt sandbox (việc tương lai, ghi để khỏi quên)

`docs/research-multi-engine-architecture.md` xếp bật sandbox WebKitGTK là việc
bảo mật số một. Khi bật, phải cấp quyền `/dev/dri/renderD*` cho web process
(`add_path_to_sandbox` hoặc cơ chế tương đương của bản đang dùng), nếu không
DMA-BUF/VA-API sẽ lặng lẽ rơi về phần mềm và shadow://gpu vẫn báo "BẬT" theo
cờ. Test chấp nhận của vòng sandbox phải gồm: WebGL renderer vẫn radeonsi +
video H.264 vẫn ăn VA, không chỉ "trang load được".

## 7. Ma trận đo trên PC thật (vòng sau chạy, vòng này không chạy)

```bash
# Bối cảnh: backend, version, thiết bị
echo "$XDG_SESSION_TYPE $WAYLAND_DISPLAY $GDK_BACKEND"
vainfo; gst-inspect-1.0 va | head -30
ls -l /dev/dri/   # render node của AMD vs Intel
vainfo --display drm --device /dev/dri/renderD128  # lặp cho từng render node

# A/B compositing (probe có sẵn, xem docs/webkit-audit-d/)
PROBE_HW=always   ./probe; PROBE_HW=ondemand ./probe; PROBE_HW=never ./probe
WEBKIT_DMABUF_RENDERER_FORCE_SHM=1 PROBE_HW=always ./probe

# Video: cùng một clip H.264 1080p và VP9 1080p/4K trong nhân WebKit,
# ghi CPU% + RSS của WebKitWebProcess, dropped frames (YouTube stats for nerds
# ghi codec thật), và cột decode trong amdgpu_top / intel_gpu_top.
```

Tiêu chí chốt: giữ `Always` trừ khi OnDemand thắng rõ RSS/VRAM mà p95 rAF
không tệ hơn; chỉ bàn ép H.264 cho YouTube nếu CPU decode VP9 là nút thắt đo
được; mọi kết luận ghi kèm version WebKitGTK + Mesa + backend phiên.

## Nguồn

[1] WebKit Documentation — Graphics (DMA-BUF/GBM, accelerated vs non-accelerated):
https://docs.webkit.org/Ports/WebKitGTK%20and%20WPE%20WebKit/Graphics.html
[2] WebKit bug 324730 — `WEBKIT_DISABLE_DMABUF_RENDERER` crash với
startViewTransition, kèm đoạn code `strcmp(disableDMABuf, "0")`:
https://bugs.webkit.org/show_bug.cgi?format=multiple&id=324730
[3] Plugin `va` dùng DRM connection, mặc định thiết bị đầu tiên:
https://vjaquez.pages.igalia.com/blog/new-va-api-h-264-decoder-in-gst-plugins-bad/
[4] `gst-inspect va` ghi tên GPU trong mô tả element:
https://gitlab.freedesktop.org/gstreamer/gstreamer/-/merge_requests/4204
[5] `va`/`vah264dec` nằm trong gst-plugins-bad, driver AMD là mesa-va-drivers:
https://gstreamer.freedesktop.org/documentation/tutorials/playback/hardware-accelerated-video-decoding.html
[6] WebKitGTK 2.36.3 tránh legacy VA-API, `WEBKIT_GST_ENABLE_LEGACY_VAAPI=1`:
https://www.webkitgtk.org/2022/05/28/webkitgtk2.36.3-released.html
