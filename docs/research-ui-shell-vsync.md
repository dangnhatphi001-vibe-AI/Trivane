# Nghiên cứu vỏ giao diện mượt vsync / kéo tab — ShadowBrowser

Ngày: 22/12/2026. Phạm vi: **chỉ nghiên cứu**, không sửa code tính năng,
không cài lên PC. Máy đích: i3-4350 / Radeon R7 430 / màn 75 Hz /
Wayland GNOME / Fcitx5 (bộ gõ vietnamesekey). Đích khung hình:
75 fps, ngân sách **13,3 ms/frame**.

## 0. Kết luận trước

1. **Vấn đề hiện tại không phải thiếu vsync.** GTK3 đã có frame clock
   đồng bộ refresh của compositor, và code hiện tại đã dùng tick
   callback đúng cách. Cái làm chưa mượt là **animation đang đổi
   kích thước/margin mỗi frame** (`set_size_request`, `set_margin_start`)
   trong một `GtkBox` — mỗi frame là một vòng relayout toàn dải tab +
   repaint, cộng CSS transition màu sơn lại widget. Chrome mượt vì nó
   chỉ **dịch chuyển (transform) các tab đã vẽ sẵn**, không layout lại.
2. **GTK3 không có `transform` cho widget** (chỉ `-gtk-icon-transform`
   cho icon). Muốn kéo tab theo chuột + tab né mượt trên GTK3 thì phải
   tự quản vị trí: container tự allocate con theo offset X, hoặc vẽ
   toàn bộ dải tab trong một `DrawingArea` với surface cache. Cả hai
   đều làm được và rẻ vì dải tab chỉ cao ~40 px.
3. **GTK4/GSK là đích dài hạn đúng**: render node GPU (ngl/Vulkan),
   node transform/opacity không relayout, CSS `transform` transition
   được, `GtkFixedLayout` đặt con tự do kèm transform, WebKitGTK 6.0
   là API GTK4 chính thức, IME text-input-v3 native. Nhưng đây là
   viết lại phần lớn ~23.000 dòng UI (event controller thay signal
   chuột, bỏ `pack_start`/child properties, CSS đổi) — không phải
   patch vài ngày.
4. **Slint/Iced/egui/wgpu tự vẽ đều gãy ở một điểm cứng: WebKitGTK là
   widget GTK.** Không nhúng được `WebKitWebView` vào cửa sổ
   winit/wgpu/Slint. CEF (OSR) và Servo (pixbuf) thì đưa vào texture
   được, nhưng mất engine WebKit — hoặc phải chạy cửa sổ GTK riêng
   đè lên (focus/IME/accessibility/popover vỡ hết). Trừ khi bỏ hẳn
   WebKitGTK, các toolkit này bị loại vì lý do kiến trúc, không phải
   vì chúng vẽ chậm.
5. Đề xuất: **giai đoạn 1 giữ GTK3, thay dải tab bằng strip tự quản
   vị trí + FLIP animation + cache surface** (đo được 75 fps bằng
   spike ở mục 7); **giai đoạn 2 port GTK4** khi có thời gian dài,
   dùng chính kiến trúc strip đó (offset/transform) nên không bỏ phí.
   Quyết định cuối dựa trên số đo spike, không dựa cảm giác.

## 1. Hiện trạng code (v0.4.12, đọc trực tiếp)

Stack: `gtk = 0.18.2` (GTK3), `cairo-rs 0.18`,
`webkit2gtk 2.0.1` (API GTK3), binary release 7,4 MB, RSS idle
~115–118 MB, CPU idle ~1,0–1,4%/core trên máy trợ lý Xvfb
(`docs/PERF-UI-2026-12-22.md`); trên máy thật idle ~0,2% theo báo cáo
trước. UI ~23.000 dòng trong `crates/shadowbrowser/src/ui/`
(app/mod.rs 4.431, tabs.rs 3.707, chrome.rs 2.587, style.rs 999…).

### 1.1 Animation hiện tại

- `animate_widget()` (`ui/app/tabs.rs:152-180`): tick callback trên
  frame clock của widget, ease-out cubic, tự gỡ khi xong → idle = 0.
  Đây là phần **đúng chuẩn vsync** rồi.
- Thời lượng 60–90 ms: tab mới 85 ms, đóng 70 ms, chuyển tab 70 ms,
  popover 70 ms; CSS transition màu 60–80 ms trong `style.rs`
  (đã giảm từ 120–170 ms và bỏ animate `box-shadow` ngày 22/12).
- **Nhưng thuộc tính được animate là thuộc tính layout:**
  - Tab mới (ngang): `set_size_request(width)` từ 28→200 px mỗi tick
    (`tabs.rs:1399-1404`) → relayout cả `tab_box` mỗi frame, các tab
    khác bị đẩy giật theo từng bước nguyên pixel.
  - Tab mới (dọc): `set_margin_start` 12→0 mỗi tick — cũng layout.
  - Ghost đóng tab: `set_size_request` co dần — layout.
  - Reorder: code tự ghi chú *"A real FLIP slide is not possible in a
    GtkBox without pushing neighbours via margins"* nên chỉ fade
    opacity 0,35→1 (`tabs.rs:896-950`). Tức là đổi vị trí tab hiện
    **nhảy cóc + mờ dần**, không trượt.
- Opacity trên GTK3: widget có cửa sổ riêng hoặc group opacity đều
  kéo theo repaint vùng đó bằng Cairo CPU; không có compositor
  riêng của app như Chrome (Chrome composite tab strip bằng GPU
  quad). Vùng nhỏ nên chưa chết, nhưng cộng với relayout thì frame
  time phình, nhất là khi `sync_chrome()` sơn lại mọi tab
  (đã ghi trong PERF-UI mục 3: ~40 điểm gọi, `paint_tab` từng tab,
  icon symbolic lookup không cache).

### 1.2 Kéo tab: chưa có

Không có drag/reorder bằng chuột trong `tabs.rs`/`chrome.rs`
(chỉ có divider split view kéo được). Tab là `gtk::Box` chứa nút
main + nút đóng, xếp trong `tab_box: gtk::Box` ngang spacing 2
(`app/mod.rs:1530`), cuộn bằng `ScrolledWindow`. Muốn kéo theo
chuột phải thêm toàn bộ máy trạng thái drag (mục 6).

### 1.3 Nhúng engine hiện tại

- WebKit: `WebView` widget GTK thật, `tab.page.add_overlay(&view)`
  (`webkit_engine.rs:1324`) — IME, accessibility, popover, scroll
  đều của GTK/WebKit lo. Đây là tài sản lớn nhất của vỏ GTK.
- Servo/CEF: `DrawingArea` vẽ `Pixbuf` bằng Cairo
  (`ui/viewport.rs:166-196`, `set_source_pixbuf` + `paint` mỗi
  frame) — copy CPU toàn khung hình, đã biết là lag (SERVO-LAG doc).
  Vỏ mới không tự sửa được phần này; muốn hết phải texture GPU
  (CEF `OnAcceleratedPaint` shared texture / Servo WebRender
  surface), là việc riêng ngoài phạm vi vỏ.

### 1.4 Accessibility / IME hiện tại

ATK đã gắn name/role/state cho tab/toolbar (`chrome.rs`, role
`PageTab`…), chỉ notify khi đổi. IME: entry GTK + WebView dùng
text-input-v3 native của GTK3/4 trên Wayland (Fcitx5 xác nhận
Gtk3/Gtk4 hỗ trợ text-input-v3 natively) — gõ tiếng Việt trong
omnibox/trang web không cần code riêng.

## 2. Frame budget 75 Hz = 13,3 ms

Ngân sách cho một frame kéo tab (chỉ dải tab + toolbar, trang web
không repaint):

| Khâu | Trần mục tiêu | Ghi chú |
|---|---|---|
| Input → cập nhật trạng thái drag | ≤ 0,5 ms | chỉ số học offset, không allocation |
| Layout | **0 ms** | bề rộng tab đóng băng lúc bắt đầu drag; vị trí tính sẵn |
| Paint dải tab | ≤ 2 ms CPU | blit surface cache đã vẽ sẵn, chỉ tab đổi trạng thái mới vẽ lại |
| Composite (Mutter) | phần còn lại | 1 surface cửa sổ, vùng damage nhỏ |
| Dự phòng | ≥ 5 ms | chừa cho WebKit/CEF chạy song song trên i3 2 nhân |

Nguyên tắc rút ra: **trong lúc drag/animation, cấm mọi thao tác
gây relayout** (size_request, margin, thêm/bớt widget, đổi label).
Chỉ được đổi offset vẽ. Đây chính là điều Chrome làm: tab là layer
đã raster, drag = đổi transform của layer, tab khác animate
transform về slot mới.

Đo "mượt" phải đo bằng **khoảng cách giữa các frame trình chiếu**
(frame interval) và số frame trễ (interval > 20 ms ≈ rớt 1 nhịp
75 Hz), không đo FPS trung bình — 75 fps trung bình vẫn giật nếu
frame time dao động 5/22/5/22 ms.

## 3. GTK3 sửa tới đâu

### 3.1 Cái GTK3 có sẵn

- **Frame clock**: `GdkFrameClock` đồng bộ refresh qua compositor
  (Wayland `frame.done`), các pha Events→Update→Layout→Paint;
  `gtk_widget_add_tick_callback` gọi ở pha Update "usually at the
  frame rate of the output device". Code hiện tại đã dùng đúng.
  → vsync không phải thứ thiếu.
- **CSS transition** cho màu/opacity/box-shadow… nhưng **không có
  `transform` cho widget**: danh sách CSS properties GTK3 chỉ có
  `-gtk-icon-transform` (cho icon). Không transition được vị trí.
- `GtkFixed`/`GtkLayout`: đặt con ở tọa độ tuyệt đối, `move()` đổi
  vị trí không relayout anh em (chỉ queue draw vùng cũ+mới). Đủ để
  làm strip tự quản, nhưng vẫn là widget thật từng tab (nút bấm,
  ATK, tooltip giữ nguyên).
- Cairo: vẽ CPU. Dải tab 1600×40 ≈ 64k pixel — blit vài chục
  surface cache là việc dưới 1–2 ms trên i3-4350. Cairo chỉ đuối
  khi vẽ toàn cửa sổ/blur lớn (đã cắt shadow).

### 3.2 Kiến trúc strip GTK3 đạt 75 fps

Hai biến thể, chọn theo spike:

**A. GtkFixed + widget tab thật (ít đổi nhất).** Thay `tab_box`
(GtkBox) bằng `GtkFixed` trong ScrolledWindow. Mỗi tab giữ nguyên
`tab_root` (nút, ATK, menu chuột phải, tooltip). Vị trí x của từng
tab do một `TabStripLayout` tính: `slot_x[i]`, bề rộng cố định
trong lúc drag/animation. Animation = tick callback nội suy
`x[i]` rồi `fixed.move(tab, x, 0)`; không size/margin. Tab đang
kéo nằm trên cùng (raise), x theo chuột 1:1 không easing.
Nhược: `move()` vẫn invalidate vùng cũ/mới và GTK vẽ lại widget
(CSS nền, label) mỗi frame cho tab đang trượt — số tab trượt cùng
lúc thường ≤ 3–5, vùng mỗi tab 200×36, chấp nhận được; đo ở spike.

**B. DrawingArea tự vẽ toàn strip (mượt nhất, đổi nhiều nhất).**
Một widget duy nhất; mỗi tab raster một lần vào `cairo::ImageSurface`
cache (nền, favicon, tiêu đề đã shaping bằng Pango, nút ×), frame
chỉ `set_source_surface` + `paint` tại offset. Hit-test, hover,
nút đóng, kéo-thả, tooltip, ATK (tự dựng cây accessible) đều phải
tự làm. Đây là cách Chrome/Firefox làm tab strip, và là cách duy
nhất trên GTK3 để frame paint gần như miễn phí. Chi phí: mất sẵn
nút/ATK/focus của GTK, phải tự giữ parity (roving focus, role
PageTab, tên accessible — đã có sẵn dữ liệu trong `paint_tab`).

Khuyến nghị: **làm A trước trong spike**; nếu p95 frame interval
vẫn rớt nhịp do repaint widget, mới xuống B. A giữ được toàn bộ
hành vi hiện có và port sang GTK4 gần như nguyên vẹn (GtkFixed →
GtkFixedLayout + transform).

### 3.3 Trần của GTK3

- Không GPU composite cho chrome: opacity/transform giả lập bằng
  repaint CPU. Đủ cho strip, không đủ cho hiệu ứng toàn cửa sổ
  (blur, cross-fade trang).
- GTK3 đã đóng băng tính năng (3.24 là bản cuối); WebKitGTK API
  GTK3 (webkit2gtk-4.1) còn được duy trì nhưng không có tính năng
  mới của 6.0 (network session API, sandbox bắt buộc…).
- Viewport Servo/CEF vẫn copy pixbuf CPU — vỏ không cứu được.

## 4. GTK4 / GSK

### 4.1 Vì sao mượt hơn về kiến trúc

- **Scene graph + GPU renderer**: widget không vẽ pixel, chúng
  `snapshot()` thành cây `GskRenderNode` (color, text, texture,
  border, shadow, **transform, opacity, clip**…); GSK renderer
  OpenGL/Vulkan (từ 4.14 là framework GPU chung: `ngl` + `vulkan`,
  chọn bằng `GSK_RENDERER=ngl|vulkan|cairo`) biến node thành lệnh
  GPU. Node được cache theo widget và diff giữa hai frame để tính
  damage — widget không đổi thì không vẽ lại.
- **Transform là node**: dịch tab = đổi transform node, GPU composite,
  không relayout, không repaint nội dung tab. CSS `transform:
  translateX(...)` + `transition: transform 120ms` chạy trên cùng
  cơ chế. `GtkFixedLayout` đặt con tự do kèm `GskTransform` qua
  `gtk_widget_allocate`.
- **Animation API**: ngoài CSS transition và tick callback (vẫn có),
  libadwaita có `AdwTimedAnimation`/`AdwSpringAnimation` (easing,
  spring vật lý — hợp cho tab né/drop), crate Rust `libadwaita`.
  Không bắt buộc dùng libadwaita nếu không muốn phụ thuộc thêm;
  tick callback + nội suy tự viết vẫn đủ và kiểm soát được.
- **WebKitGTK 6.0**: API GTK4 chính thức, ổn định từ 2.40; migration
  guide chính thức có sẵn. Crate Rust phía gtk-rs cho GTK4 là
  `gtk4` (rename thành `gtk`), feature theo phiên bản `v4_14`…;
  phía WebKit cần kiểm chứng crate `webkit6` tương ứng khi spike
  (chưa xác minh độ phủ API so với `webkit2gtk` đang dùng — đây là
  rủi ro cần đo, xem mục 7).
- **IME/a11y**: GTK4 text-input-v3 native như GTK3; accessibility
  tích hợp sẵn qua AT-SPI (không còn ATK rời), role/name gắn qua
  `GtkAccessible`. WebKitGTK 6.0 từng thiếu a11y ở 2.40, đã có kế
  hoạch bổ sung — phải kiểm chứng trên bản đóng gói của Ubuntu
  hiện tại khi spike.

### 4.2 Giá phải trả

- Viết lại UI: bỏ `pack_start`/child properties, signal chuột/phím
  → `GtkGestureClick`/`GtkEventControllerMotion`/`GtkDropController`,
  `connect_draw` Cairo → `snapshot()`, CSS selector/property đổi,
  `show_all` biến mất, ScrolledWindow/Stack API đổi… Ước lượng
  chạm gần như mọi file trong `ui/` (~23k dòng), logic core
  (`shadow-core`) giữ nguyên.
- R7 430 + Mesa: GSK Vulkan/ngl trên card cũ phải đo thật; có
  trường hợp Vulkan renderer lag nặng trên GPU/driver yếu, fallback
  `GSK_RENDERER=cairo` thì mất lợi thế GPU (vẫn còn transform node
  nhưng vẽ CPU). Spike phải chạy trên đúng máy đích, thử cả
  `vulkan`, `ngl`, `cairo`.
- Dung lượng/RAM: thêm libgtk-4 + libwebkitgtk-6.0 (hệ thống đã có
  sẵn trên Ubuntu GNOME hiện đại), binary Rust tương đương; RAM
  idle kỳ vọng ngang hoặc hơn nhẹ do GPU cache — đo ở spike, không
  đoán.

## 5. Toolkit Rust khác

Điểm chung: Slint/Iced/egui đều qua **winit** (Wayland native,
IME qua `WindowEvent::Ime` → text-input-v3; Fcitx5 ghi nhận app
winit native dùng text-input-v3). IME tiếng Việt vì vậy *có đường*,
nhưng phải tự nối preedit/commit vào từng ô nhập (omnibox, find,
settings) và tự test với vietnamesekey — GTK cho sẵn.

| Tiêu chí | Slint | Iced | egui/eframe | wgpu tự vẽ |
|---|---|---|---|---|
| Vẽ/animation | Declarative, `animate x { duration }`, renderer FemtoVG (GL)/Skia/software | Elm, wgpu + tiny-skia fallback, animation tự viết bằng subscription | Immediate-mode, wgpu mặc định/glow, drag/animation tự nhiên theo frame | Tự viết hết: quad, text shaping (cosmic-text/parley), atlas |
| Kéo tab | TouchArea + đổi x, dễ | Canvas/widget tự chế | Dễ nhất (immediate) | Dễ về vẽ, khó mọi thứ còn lại |
| **Nhúng WebKitGTK** | **Không** | **Không** | **Không** | **Không** |
| Nhúng CEF OSR/Servo | Texture được | Texture được | Texture được | Texture được (tốt nhất) |
| IME Fcitx5 | Qua winit, preedit có | Qua winit (từ 0.14) | Qua winit | Tự nối winit IME |
| Accessibility | AccessKit mặc định (winit desktop) | **Chưa có** (AccessKit chưa tích hợp bản stable) | AccessKit mặc định trong eframe; adapter Linux AT-SPI còn caveat Orca | Tự dựng cây AccessKit |
| Wayland | winit | winit | winit | winit |
| Giấy phép | GPLv3 / royalty-free (ghi attribution, desktop) / thương mại | MIT | MIT/Apache | MIT/Apache |
| Trưởng thành desktop | Khá, nhưng widget desktop còn thiếu (menu, popover tự chế) | Trung bình, API còn đổi | Tốt cho tool, khó ra dáng trình duyệt native | Không có widget nào |
| Dung lượng/RAM | Binary + renderer Skia/GL; đo khi spike | wgpu kéo theo nhiều crate | wgpu mặc định nặng, glow nhẹ hơn | Nhẹ nhất nếu làm tối thiểu, nhưng code nhiều nhất |

Kết luận mục này: cả bốn chỉ khả thi nếu **bỏ WebKitGTK** (chỉ còn
CEF+Servo) hoặc chấp nhận cửa sổ GTK riêng cho trang web — phương
án sau phá focus/IME/popover/accessibility và cảm giác một cửa sổ,
không đáng. Nếu một ngày ShadowBrowser bỏ WebKit, Slint là ứng viên
cân bằng nhất (animation declarative + AccessKit + IME qua winit),
egui là ứng viên nhanh nhất để prototype cảm giác kéo tab. Hiện tại:
loại cả bốn.

## 6. Kiến trúc kéo tab theo chuột (áp cho cả GTK3-A/B và GTK4)

Máy trạng thái, tách khỏi toolkit (đặt ở `shadow-core` hoặc module
thuần để test không cần GUI):

```
Idle → Pressed (ghi tab, điểm nhấn, offset trong tab)
Pressed → Dragging khi |dx| > 4 px (drag threshold; click thường
           không bị nuốt, nút đóng vẫn bấm được)
Dragging → Dropping (thả chuột: animate về slot đích 120–160 ms)
Dragging → Cancelled (Esc: animate về slot gốc)
```

Quy tắc hình học (theo mô hình Chromium tab drag):

- Lúc bắt đầu drag: đóng băng bề rộng mọi tab và `slot_x[]`; tab
  kéo **không đổi bề rộng** kể cả khi strip thiếu chỗ (Chrome giữ
  nguyên width trong lúc kéo, chỉ co khi thả).
- Tab kéo: `x = clamp(pointer_x - grab_offset, strip_left,
  strip_right - tab_w)`, theo chuột 1:1, **không easing, không
  trễ một frame** — cập nhật trong cùng tick với sự kiện motion
  gần nhất (gom motion events, chỉ giữ điểm cuối mỗi frame).
- Chỉ số đích: tab đích đổi khi tâm tab kéo vượt ngưỡng của tab kề
  (Chromium dùng ngưỡng phụ thuộc bề rộng tab, cỡ ~0,53 × bề rộng
  hiệu dụng). Dùng hysteresis: chỉ đổi index khi vượt ngưỡng thêm
  2 px để tránh rung qua lại ở biên.
- Tab né: các tab còn lại animate `x` về slot mới trong
  **120–160 ms ease-out** (dài hơn animation hover 60–90 ms vì
  quãng đường lớn; Chrome dùng ~150–200 ms cho tab move). Nhiều
  lần đổi index liên tiếp: retarget animation từ vị trí hiện tại,
  không nhảy về đầu (spring hoặc nội suy có vận tốc).
- Ghost/placeholder: slot đích để trống (tab kéo đang bay trên
  cùng, đổ bóng nhẹ, hơi nâng y −1 px và scale/opacity không đổi —
  tránh hiệu ứng lòe). Drop indicator riêng chỉ cần khi kéo giữa
  hai strip/sidebar; trong một strip, khoảng trống chính là
  indicator.
- Kéo dọc vượt ngưỡng (~30 px) hoặc ra ngoài strip: giai đoạn sau
  mới tính tách cửa sổ; bản đầu chỉ reorder ngang + Esc hủy.
- Pinned tab: chỉ reorder trong vùng pinned; tab thường không kéo
  vào vùng pinned (clamp biên).
- Cuộn strip: khi kéo gần mép (< 24 px) và strip tràn, tự cuộn
  với tốc độ tỉ lệ độ sâu vào mép, vẫn trong cùng tick.
- Reduced motion (`ui.reduced_motion` đã có): bỏ animation né/drop
  (nhảy thẳng), nhưng tab kéo vẫn theo chuột 1:1 — đó là thao tác
  trực tiếp, không phải animation trang trí.
- Bàn phím: Ctrl+Shift+PageUp/Down hoặc Alt+mũi tên để dời tab
  (accessibility + không chuột), dùng cùng đường reorder + FLIP.

FLIP cho reorder không do kéo (đóng/mở/dời bằng phím): ghi x cũ,
đổi thứ tự model, đặt x mới làm đích, animate x cũ→mới. Thay thế
hẳn fade opacity hiện tại.

## 7. Spike đo frame time (làm trước khi quyết định đập kiến trúc)

Hai spike độc lập, mỗi spike là binary/example riêng, **không đụng
code chính**, chạy trên máy đích thật (i3-4350/R7 430/màn 75 Hz,
Wayland GNOME) — số trên Xvfb/máy trợ lý không có giá trị vsync.

### Spike A — GTK3 strip tự quản (phương án 3.2A, fallback 3.2B)

- Dựng cửa sổ GTK3: toolbar giả + strip 12 tab (favicon + tiêu đề
  thật, bề rộng 200, tràn thì cuộn) + vùng trang tĩnh.
- Cài drag theo mục 6 bằng `GtkFixed` + tick callback; ghi log mỗi
  frame: `frame_time` từ frame clock, frame counter, thời gian CPU
  trong tick+paint (đo quanh callback), index đích.
- Kịch bản đo lặp 5 lần: kéo tab 1→12 chậm, kéo nhanh qua lại
  10 giây, mở/đóng 10 tab liên tiếp, hover quét qua strip.
- Nếu A rớt tiêu chí: thử B (DrawingArea + surface cache) cùng
  kịch bản để so.

### Spike B — GTK4/GSK + WebKit6

- Cửa sổ GTK4: strip tương tự bằng `GtkFixedLayout` + transform
  (hoặc CSS transform transition), một `WebKitWebView` (webkitgtk-6.0)
  mở trang thật, omnibox entry gõ tiếng Việt bằng Fcitx5/vietnamesekey.
- Chạy 3 lượt `GSK_RENDERER=vulkan|ngl|cairo`, cùng kịch bản kéo.
- Kiểm chứng kèm: crate Rust WebKit6 phủ đủ API đang dùng không
  (context, cookie, download, permission, run_javascript…), IME
  trong entry + trong trang, Orca đọc được tab không, RAM idle,
  thời gian khởi động.

### Tiêu chí đạt / không đạt (chốt trước khi đo)

| Chỉ số | Đạt | Không đạt |
|---|---|---|
| Frame interval khi kéo (p95) | ≤ 14,5 ms | > 16,7 ms |
| Frame rớt nhịp (interval > 20 ms) | < 1% số frame | ≥ 3% |
| CPU tick+paint mỗi frame (p95) | ≤ 4 ms | > 8 ms |
| Độ trễ chuột→tab (motion tới frame trình chiếu) | ≤ 1 frame (13,3 ms) | ≥ 2 frame thường xuyên |
| Idle CPU sau khi thả tab | về ~0,2% như hiện tại | tick chạy nền |
| RAM idle spike B so với bản hiện tại | ≤ +30 MB | > +80 MB |
| IME tiếng Việt (spike B) | gõ đúng trong entry + trang | mất dấu/preedit vỡ |
| Accessibility (spike B) | Orca đọc tên tab + trạng thái chọn | không đọc được |

Cách đọc kết quả:

- **A đạt** → giai đoạn 1 làm A (hoặc B nếu cần) ngay trên GTK3,
  người dùng có kéo tab mượt sớm; GTK4 port để sau, không gấp.
- **A không đạt, B đạt** → lý do kỹ thuật đủ mạnh để đập sang GTK4,
  chấp nhận chi phí viết lại UI.
- **Cả hai không đạt trên R7 430** → vấn đề nằm ở driver/compositor,
  phải điều tra Mesa/Mutter trước khi đổi toolkit (đổi toolkit
  không cứu được).

## 8. Đề xuất lộ trình

1. **Spike A + B** (mỗi cái vài ngày công, đo trên máy thật) →
   quyết định bằng số ở mục 7.
2. Giai đoạn 1 (kỳ vọng): strip tự quản vị trí trên GTK3, FLIP cho
   mở/đóng/reorder, bỏ animation size/margin, giữ nguyên mọi thứ
   còn lại. Kèm guard `sync_chrome`/cache icon đã liệt kê trong
   PERF-UI để frame paint không bị sơn lại thừa.
3. Giai đoạn 2: port GTK4 + WebKitGTK 6.0 theo từng mảng
   (strip/toolbar → dialogs → settings), tái dùng máy trạng thái
   drag thuần ở mục 6. Chỉ bắt đầu khi spike B đạt và có quỹ thời
   gian dài; không port dở dang giữa mùa thi.
4. Việc riêng, không trộn vào vỏ: viewport CEF/Servo lên texture
   GPU (CEF accelerated paint / dmabuf), vì đó là lag trang web,
   không phải lag chrome.

## Nguồn

Code nội bộ: `crates/shadowbrowser/src/ui/app/tabs.rs` (motion,
reorder fade), `ui/app/mod.rs` (tab_box), `ui/style.rs`
(transition), `ui/viewport.rs` (Cairo pixbuf),
`ui/app/webkit_engine.rs` (WebView overlay), `docs/PERF-UI-2026-12-22.md`.

Tài liệu ngoài (truy cập 22/12/2026):

- GTK3 drawing model / frame clock:
  https://docs.gtk.org/gtk3/drawing-model.html
- GTK3 Widget (tick callback):
  https://docs.gtk.org/gtk3/class.Widget.html
- GTK3 CSS properties (chỉ `-gtk-icon-transform`, không có
  `transform` cho widget): https://docs.gtk.org/gtk3/css-properties.html
- GTK4 drawing model (scene graph, render node, renderer
  OpenGL/Vulkan/cairo, cache node): https://docs.gtk.org/gtk4/drawing-model.html
- GTK4 running (GSK_RENDERER=ngl/vulkan/cairo):
  https://docs.gtk.org/gtk4/running.html
- GTK4 layout manager / GtkFixedLayout / transform:
  https://blog.gtk.org/tag/gtk4/page/3/
- Migrating GTK3→GTK4 (bỏ child properties, GtkFixed thay GtkLayout):
  https://chromium.googlesource.com/external/github.com/GNOME/gtk/+/620787e56b68ab1f25dbcca6044c86a1a462e4cd/docs/reference/gtk/migrating-3to4.md
- WebKitGTK migration GTK4 / webkitgtk-6.0:
  https://webkitgtk.org/reference/webkit2gtk/2.39.90/migrating-to-webkitgtk-6.0.html
- WebKitGTK API versions (6.0 = GTK4, 4.1 = GTK3):
  https://blogs.gnome.org/mcatanzaro/2025/04/28/
- Crate gtk4 (gtk-rs): https://docs.rs/crate/gtk4/latest/source/README.md
- libadwaita TimedAnimation (crate Rust):
  https://docs.rs/crate/libadwaita/0.2.1/source/src/auto/timed_animation.rs
- Fcitx5 trên Wayland (Gtk3/Gtk4 text-input-v3 native, app winit):
  https://fcitx-im.org/index.php?title=Using_Fcitx_5_on_Wayland&oldid=46087
- Slint licensing (GPLv3 / royalty-free / thương mại):
  https://github.com/slint-ui/slint/blob/master/LICENSE.md
- Hệ sinh thái Rust GUI 2026 — Iced (wgpu, chưa AccessKit, IME winit):
  https://github.com/goldstrikearch/rust-gui-desktop-ecosystem-state/blob/HEAD/report/01-iced.md
- Hệ sinh thái Rust GUI 2026 — egui (wgpu mặc định, AccessKit mặc định):
  https://github.com/goldstrikearch/rust-gui-desktop-ecosystem-state/blob/HEAD/report/02-egui.md
- AccessKit Unix adapter (AT-SPI, caveat Orca):
  https://docs.rs/crate/accesskit/0.25.2/source/README.md
- Chromium tab drag (threshold theo bề rộng, insertion index):
  https://chromium.googlesource.com/chromium/src/+/4a8573cb240df29b0e4d9820303538fb28e31d84/chrome/browser/ui/views/tabs/tab_drag_context.h
- CEF offscreen accelerated paint (shared texture):
  https://cefsharp.github.io/api/130.1.x/html/T_CefSharp_OffScreen_IRenderHandler.htm
