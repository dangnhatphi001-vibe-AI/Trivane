# Rà soát WebKitGTK (agent D) — 22/12/2026

Phạm vi: chỉ WebKitGTK GPU/DMA-BUF/VA-API/WebGL/scroll chuột-cảm ứng/sandbox
trên source v0.4.12, đích PC R7 430 + Mesa 26.3.2 + màn 75Hz.
Không sửa code app, không cài PC, không publish. File trong thư mục này:
`README.md` (báo cáo) + `probe.c` (prototype đo độc lập).

## 1. Hiện trạng code (đọc trực tiếp)

- `crates/shadowbrowser/src/ui/app/webkit_engine.rs:879-912` — một
  `WebContext` dùng chung + `WebsiteDataManager` bền vững; settings đặt tay:
  JS/localStorage/IndexedDB/media/media-stream/MSE/WebAudio bật,
  `HardwareAccelerationPolicy::Always` + WebGL theo công tắc GPU
  (`engines/mod.rs`, mặc định ON, `SHADOW_GPU_ACCELERATION` override),
  autoplay không cần gesture, JS không tự mở cửa sổ, developer extras tắt.
- **Sandbox: chưa bật.** Không có lời gọi `set_sandbox_enabled` ở đâu trong
  `crates/`; đo thật mặc định `sandbox_default=0` (API 4.1 mặc định tắt,
  GTK4/webkitgtk-6.0 mới bắt buộc). Crate `webkit2gtk 2.0.1` feature `v2_40`
  đã có `WebContextExt::set_sandbox_enabled/is_sandbox_enabled/
  add_path_to_sandbox` (docs.rs) — không cần nâng crate.
- Không đặt biến môi trường WebKit nào trong code (chỉ comment). Doctor
  (`doctor.rs:539`) chỉ *báo* nếu `WEBKIT_DISABLE_DMABUF_RENDERER` lọt vào.
- Scroll/cảm ứng: WebView native tự xử lý; shell không gắn handler
  scroll/touch lên WebView (handler scroll ở `ui/viewport.rs` là của
  Servo/CEF). Smooth scrolling không đặt tay → theo mặc định upstream.
- `.deb` (`scripts/build-deb.sh:117`) Depends chỉ GTK/WebKit/soup/glib —
  không khai GStreamer plugins, VA driver, bubblewrap (dựa vào Recommends
  của libwebkit2gtk; cài `--no-install-recommends` là mất codec/VA/sandbox).

## 2. Số đo baseline (máy trợ lý, KHÔNG phải PC đích)

Probe C độc lập (`probe.c`, mirror đúng settings của `start_webkit`),
WebKitGTK **2.52.6** trong sysroot, GTK 3.24.41, Xvfb 1280×800, trang local
200 hàng gradient + hộp transform, scroll tổng hợp + rAF 3–5s.
VM chia 1,5 CPU, không DRI3, renderer ảo "Apple GPU" → **fps tuyệt đối
không dùng được** (cùng cấu hình Always chạy 24,7fps rồi 8,9–10fps khi máy
bận agent khác). Số còn ý nghĩa là mặc định upstream + RSS + hành vi env:

| Cấu hình | WebGL | WebProcess RSS | Ghi chú |
|---|---|---|---|
| Always (mặc định app) | WebGL 2.0 | ~328–338 MB | chỉ có Web+Network process, không GPUProcess dưới X11/Xvfb |
| Never (GPU tắt) | tắt hẳn | ~156 MB | nhẹ RAM hơn ~170MB/tab nhưng mất WebGL + composite CPU |
| `WEBKIT_DISABLE_DMABUF_RENDERER=1` | WebGL 2.0 còn | ~201 MB | **policy bị ép xuống NEVER (2) dù code set Always** |
| Sandbox bật | — | — | crash trong VM: `bwrap: loopback: Failed RTM_NEWADDR` (VM thiếu netns) — chưa kết luận được cho PC |

Mặc định upstream đo được (2.52.6): `hw_policy=Always` sẵn,
`smooth_scrolling=1`, `2d_canvas_acceleration=1`, `page_cache=1`,
`cache_model=WEB_BROWSER`, `process_model=MULTIPLE_SECONDARY`,
`back_forward_navigation_gestures=0`, `encrypted_media=0`, `webrtc=0`,
`media_capabilities=1`, `file_access_from_file=0`,
`universal_access_from_file=0`, `js_clipboard=0`, `fullscreen=1`.
Codec trong sysroot VM: VP9 `probably`, **H.264/AV1/HEVC rỗng** (sysroot
thiếu gst-libav/va plugin) — minh chứng sống cho rủi ro Depends ở mục 1.

## 3. Cấu hình tối ưu an toàn đề xuất (R7 430 / Mesa 26.3.2)

Giữ nguyên trục đúng hiện tại, chỉ bổ sung chỗ trống:

1. **GPU/DMA-BUF:** giữ `Always` + WebGL bật; **không** đặt
   `WEBKIT_DISABLE_DMABUF_RENDERER` (nó ép policy NEVER — đo ở trên — và
   chỉ là workaround NVIDIA). Trên Wayland/Mesa radeonsi, DMA-BUF renderer
   là mặc định upstream, frame không copy qua CPU. Nếu sau này gặp đen
   hình trên XWayland, nấc dự phòng đúng là
   `WEBKIT_DMABUF_RENDERER_FORCE_SHM=1` (giữ policy Always, frame qua shm),
   không phải DISABLE. Thêm cảnh báo doctor khi env này lọt vào từ session.
2. **VA-API:** R7 430 (GCN1) chỉ decode cứng H.264/MPEG2 — VP9/AV1 của
   YouTube vẫn CPU, đừng hứa. Đường WebKit là GStreamer `va` plugin
   (gst-plugins-bad) + `mesa-va-drivers` (radeonsi_drv_video). Khai
   Recommends trong .deb: `gstreamer1.0-plugins-good,
   gstreamer1.0-plugins-bad, gstreamer1.0-libav, mesa-va-drivers,
   bubblewrap`. Không đặt `WEBKIT_GST_ENABLE_LEGACY_VAAPI` (legacy
   vaapidecode cũ, dễ vỡ). Kiểm chứng PC: `vainfo` + phát H.264 1080p,
   xem CPU; YouTube ép H.264 (enhanced-h264ify kiểu) mới ăn VA-API.
3. **WebGL:** giữ bật theo công tắc GPU; tắt GPU thì WebGL tắt là đúng
   (fallback thật). Không cần pref thêm; WebGL2 có sẵn (đo được).
4. **Scroll chuột/cảm ứng:** smooth scrolling mặc định đã bật — đặt tay
   `set_enable_smooth_scrolling(true)` để khóa hành vi qua các bản
   WebKit. Bật `set_enable_back_forward_navigation_gestures(true)` cho
   vuốt 2 ngón/touchpad (hiện mặc định tắt; cần test không xung đột
   gesture của GNOME). Không gắn handler scroll tay lên WebView.
5. **Sandbox (P0 bảo mật):** gọi `context.set_sandbox_enabled(true)`
   ngay trong `shared_webkit_context()` trước WebView đầu tiên (gọi muộn
   là fatal error theo upstream), `add_path_to_sandbox` cho thư mục
   download nếu web process cần ghi, giữ env thoát hiểm
   `SHADOW_WEBKIT_SANDBOX=0` cho vòng test đầu. Rủi ro đã biết: WebRTC
   ICE khi libnice cũ (`--unshare-net`), đường dẫn ngoài profile.
   **Phải test trên PC thật** (VM này bwrap chết vì netns, không suy ra
   PC): mở trang thường + YouTube + download + đăng nhập còn bền.
6. **Settings khóa tay thêm (chống upstream đổi mặc định):**
   `enable_page_cache(true)`, `enable_2d_canvas_acceleration(true)`,
   `enable_media_capabilities(true)`; giữ `encrypted_media`/`webrtc`
   theo mặc định tắt cho tới khi permission broker xong (hiện deny-all).
   Cân nhắc `media_playback_requires_user_gesture=true` (hiện false =
   autoplay có tiếng; Chrome mặc định chặn) — quyết định UX của PhiShadow.

## 4. Patch đề xuất (chưa áp, chờ chốt)

```rust
// webkit_engine.rs — trong shared_webkit_context(), trước khi trả context
let context = WebContext::with_website_data_manager(&manager);
if std::env::var("SHADOW_WEBKIT_SANDBOX").map_or(true, |v| v != "0") {
    context.set_sandbox_enabled(true);
    context.add_path_to_sandbox(download_dir(), false);
}
```
```rust
// start_webkit() — bổ sung cạnh block settings hiện tại
settings.set_enable_smooth_scrolling(true);
settings.set_enable_back_forward_navigation_gestures(true);
settings.set_enable_page_cache(true);
settings.set_enable_2d_canvas_acceleration(true);
```
Kèm: doctor thêm dòng sandbox on/off + cảnh báo
`WEBKIT_DISABLE_DMABUF_RENDERER` đang ép policy NEVER; build-deb.sh thêm
Recommends ở mục 3.2. Kiểm tra tên method chính xác trên crate 2.0.1 khi
áp (gir-generated, có thể là `set_enable_smooth_scrolling` đúng như
SettingsExt hiện dùng).

## 5. Chạy lại probe

```sh
. scripts/dev-env.sh   # sysroot WebKit 2.52.6
cc -O2 -o /tmp/wk-probe docs/webkit-audit-d/probe.c \
  $(pkg-config --cflags --libs webkit2gtk-4.1 gtk+-3.0)
# VM không có /usr/lib/.../webkit2gtk-4.1 (WEBKIT_EXEC_PATH đã bị upstream
# bỏ ở 2.52 — comment trong dev-env.sh về biến này đã cũ): cần symlink
# thư mục helper của sysroot vào đúng đường dẫn compiled-in, chạy xong gỡ.
PROBE_HW=always|never|ondemand PROBE_SANDBOX=1 PROBE_SECONDS=5 \
  xvfb-run -a -s "-screen 0 1280x800x24" /tmp/wk-probe
```
Trên PC thật nên chạy probe này trong session Wayland thật (không Xvfb)
để đo DMA-BUF/radeonsi/VA-API đúng nghĩa, so Always vs FORCE_SHM vs Never
ở 75Hz: đích p95 frame ≤13,3ms khi scroll trang nặng.
