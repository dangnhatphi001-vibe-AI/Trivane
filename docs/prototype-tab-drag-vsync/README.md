# Prototype kéo tab GTK3 vsync — transform/overlay, không layout mỗi frame

Ngày: 22/12/2026. Phạm vi: **nghiên cứu + prototype riêng**, không sửa code
chính (agent khác đang làm), không cài PC, không publish.
Căn cứ: `docs/KE-HOACH-DAP-KIEN-TRUC-2026-12-22.md` (M1: kéo tab GTK3,
≥70fps, p95 ≤14,5ms, dropped <2%, thả đúng 20/20) +
`docs/research-ui-shell-vsync.md` §2/§3.2/§6/§7.
Source đọc trực tiếp: v0.4.12, `ui/app/tabs.rs` (3.707 dòng),
`ui/app/mod.rs`, `ui/app/chrome.rs`, `shadow-core/src/tab.rs`.

## 0. Kết luận trước

1. **Đường thắng cho GTK3 là overlay snapshot, không phải GtkFixed thường
   trực và không phải DrawingArea tự vẽ toàn strip.** Giữ nguyên
   `tab_box: GtkBox` + tab widget thật (nút/ATK/tooltip/menu chuột phải/
   reparent sang sidebar dọc không đổi). Chỉ trong lúc kéo (và FLIP
   mở/đóng/dời phím): chụp mỗi tab một lần thành `cairo::ImageSurface`,
   vẽ các surface đó trong một `DrawingArea` overlay phủ dải tab tại
   offset x — đó là "transform của layer đã raster" kiểu Chrome, giả lập
   trên GTK3. Layout chạy **một lần lúc thả** (repack), không chạy mỗi
   frame. Số đo mục 5.
2. **Đính chính research §3.2A:** `GtkFixed::move()` trong GTK3 gọi
   `gtk_widget_queue_resize(fixed)` — không phải "chỉ queue draw vùng
   cũ+mới". Tức GtkFixed vẫn relayout mỗi frame, chỉ là relayout rẻ
   (allocate lại các con của fixed). Đo thật ở mục 5 để quyết, đừng tin
   chữ "không relayout".
3. **Ngưỡng đổi index 0,53 phải hiểu theo tâm slot, không theo bề rộng
   tab kề.** Hiểu sai tạo dead-zone >200px khi kéo ngược lại (unit test
   prototype bắt được). Mô hình đúng ở mục 3.
4. Touch dùng chung một đường với chuột qua `GtkGestureDrag`
   (`touch_only=false`, capture phase, claim sequence khi vượt ngưỡng,
   deny khi vuốt dọc để kinetic scroll của ScrolledWindow thắng).
   Chưa test được trên màn cảm ứng thật — PC đích không có touchscreen,
   đây là tương thích tương lai, ghi rõ chưa kiểm chứng.
5. Ngân sách 75Hz = 13,33ms: tick+paint dải tab phải ≤2ms CPU, layout
   0ms trong lúc kéo. Prototype đo CPU layout+paint đồng bộ trên máy
   trợ lý/Xvfb (không có compositor 75Hz) — **chưa phải số present trên
   PC thật**, cổng M1 vẫn cần đo trên i3-4350/R7 430/màn 75Hz bằng hook
   stats ở mục 6.

## 1. Hiện trạng (v0.4.12, đọc code)

- Dải tab ngang: `tab_box: gtk::Box` spacing 2 (`app/mod.rs:917,1530`),
  trong `ScrolledWindow` propagate-natural-width, `tab_bar` là custom
  title của HeaderBar (`mod.rs:1655-1672`). Tab rộng cố định 200px
  (`tabs.rs:704,1190`, `TAB_STRIP_WIDTH`).
- Tab = `tab_root: gtk::Box` chứa `main_btn` (badge+title, hexpand) +
  `close_btn` (`tabs.rs:1185-1229`). Click chọn tab ở `connect_clicked`
  của main_btn (nhả chuột mới chọn); chuột phải menu + chuột giữa đóng
  gắn ở `chrome.rs:564-598` (`ensure_tab_context_menu`, idempotent bằng
  class `CTX_READY_CLASS`).
- Animation: `animate_widget()` tick callback frame clock, ease-out
  cubic, tự gỡ khi xong (`tabs.rs:157-180`) — đúng vsync, idle 0.
  Nhưng thuộc tính animate là layout: tab mới `set_size_request`
  28→200 (`tabs.rs:1399-1404`), tab dọc `set_margin_start`, ghost đóng
  tab co `set_size_request` (`tabs.rs:1464-1482`), reorder chỉ fade
  opacity 0,35→1 vì "FLIP slide is not possible in a GtkBox"
  (`tabs.rs:896-950`). CSS transition màu/opacity 60-80ms (`style.rs`).
- **Chưa có kéo tab bằng chuột/cảm ứng.** Core đã có sẵn
  `TabManager::move_tab(id, new_index)` clamp + giữ active
  (`shadow-core/src/tab.rs:789-800`, có test) nhưng UI không có
  `Action::MoveTab` và không ai gọi từ chuột.
- Pinned: tab pinned vẫn rộng 200px, chỉ thêm 📌 vào title
  (`chrome.rs:484-489`); dải ngang **không** sort pinned lên đầu.
  PinKind/Essential là chuyện sidebar dọc. → clamp kéo theo "run"
  pinned liên tục chứa tab đang kéo, không tự invent thứ tự mới.
- Reduced motion: key `ui.reduced_motion`, `motion_enabled()`
  (`tabs.rs:128-145`).

## 2. Ba đường đã cân nhắc

### A. GtkFixed + widget thật (research §3.2A)

Thay `tab_box` bằng `GtkFixed`, `move()` từng tab mỗi frame.
Giữ nút/ATK/tooltip. Nhưng:

- `move()` queue_resize → relayout mỗi frame (đính chính ở trên).
  Rẻ hay không là chuyện số đo, nhưng "layout = 0" không đạt theo
  nghĩa đen; allocate chạy cho fixed + mọi con của nó.
- Phải tự quản bề rộng strip (natural width của Fixed = max x+w của
  con; tab kéo ra xa làm strip phình, đẩy nút "+" và nút cửa sổ) →
  `set_size_request` đóng băng bề rộng, cập nhật khi mở/đóng/resize.
- Z-order/focus/ATK order = thứ tự con của Fixed; GtkFixed không có
  reorder API → thả tab xong phải remove+put lại toàn bộ một lần.
  Kéo tab lên trên cùng cũng là remove+put lúc bắt đầu kéo.
- Reparent sang sidebar dọc: `sync_tab_layout` hiện repack tab_root
  giữa `tab_box` và `sidebar_box`; đổi sang Fixed phải sửa cả nhánh
  ngang của hàm đó (đang là chỗ nhạy: ghost, order check, class dọn).
- Vẫn repaint widget thật (CSS nền + label Pango) mỗi frame cho tab
  đang trượt, không phải blit surface.

### B. DrawingArea tự vẽ toàn strip (research §3.2B)

Mượt nhất về paint, nhưng tự làm hit-test/hover/nút đóng/tooltip/
ATK/roving focus vĩnh viễn — mất parity sẵn có, đổi nhiều nhất,
không đáng khi chỉ cần mượt lúc kéo.

### C. Overlay snapshot trên GtkBox hiện tại (prototype này) ★

`GtkOverlay { tab_scroll (như cũ), DrawingArea pass-through }`.
Idle: overlay không vẽ gì, không nhận event, chi phí 0.
Lúc kéo:

1. Vượt ngưỡng → chụp snapshot từng tab (`widget.draw(cr)` vào
   ImageSurface, scale-factor aware), đóng băng widths/gap/slot.
2. Tick callback duy nhất cho cả strip (frame clock): tab kéo x theo
   chuột 1:1, tab khác spring về slot mới, overlay vẽ nền strip +
   blit surface tại offset, damage = union rect cũ/mới
   (`queue_draw_area`), cairo clip bỏ surface ngoài vùng damage.
3. Thả → tab kéo spring về slot đích 120-160ms; trong lúc đó repack
   widget thật theo thứ tự mới **dưới** overlay (layout một lần),
   spring xong ẩn overlay cùng frame → không nháy.
4. Esc → spring về slot gốc, thứ tự model không đổi, không repack.

Ưu: `sync_tab_layout`/sidebar/ATK/menu/focus không đổi; commit dùng
lại đúng đường repack hiện có; FLIP mở/đóng/dời-phím dùng lại cùng
lớp overlay (mục 7). Nhược: snapshot đông cứng trong lúc kéo (title/
favicon/spinner không cập nhật — chấp nhận được, Chrome cũng vậy với
layer), nền overlay phải khớp nền tab_bar (vẽ bằng
`gtk::render_background` với style context của tab_bar, không hardcode
màu), widget thật bên dưới vẫn bị damage redraw — đo ở mục 5, có
biến thể opacity-0 để so.

## 3. Hình học + máy trạng thái (pure core, đã test)

Code: `prototype/src/drag_core.rs` — không GTK, 13 unit test chạy
bằng `rustc --test` không cần display. Đề xuất đưa vào `shadow-core`
(hoặc module thuần trong `ui/app/`) khi tích hợp.

```
Idle → Pressed (ghi tab, điểm nhấn, grab offset trong tab)
Pressed → Dragging khi vượt ngưỡng + axis-lock (claim sequence)
Pressed → Idle khi nhả (click thường, clicked vẫn bắn)
Dragging → Dropping (nhả: spring về slot, commit move_tab 1 lần)
Dragging → Cancelling (Esc / sequence cancel: spring về nhà)
Dropping/Cancelling → Idle khi spring settle (gỡ tick, idle = 0)
```

- Ngưỡng: chuột |dx|>4px; cảm ứng |dx|>6px và |dx|>|dy| mới claim,
  |dy|>10px và |dy|>|dx| thì deny vĩnh viễn (nhường scroll).
  Chuột không bao giờ deny (kéo xuống rồi ngang vẫn là kéo; tách
  cửa sổ là giai đoạn sau).
- Tab kéo: `x = clamp(pointer_content_x − grab_offset, slot[lo],
  slot[hi]+w[hi]−w[drag])`, theo chuột 1:1, **không easing**.
  Motion event gom qua `MotionCoalescer` (chỉ giữ điểm mới nhất),
  tick tiêu thụ 1 điểm/frame → trễ input→paint ≤1 frame.
- Đổi index: tâm tab kéo vượt `centre[slot] + 0,53×(centre[kề] −
  centre[slot]) + 2px` thì swap; ngược lại đối xứng. Dead-zone
  ~16px. (Bản đầu prototype dùng 0,53×bề-rộng-tab-kề: dead-zone
  214px, kéo về nhà không flip lại được — test bắt, đã sửa.)
- Tab né: spring critically-damped ω=42, substep ≤1/120s (hitch
  30Hz không dao động), settle nhìn thấy <200ms, retarget giữ vận
  tốc (flip index qua lại không giật). Reduced motion: snap thẳng,
  nhưng tab kéo vẫn 1:1 (thao tác trực tiếp, không phải trang trí).
- Pinned clamp: `pinned_run_bounds()` — run pinned liên tục chứa
  tab; tab thường không kéo vào run pinned và ngược lại.
- Autoscroll: pointer trong 24px mép viewport → vận tốc ramp
  bậc hai tới 900px/s, cộng vào content coords trong cùng tick.
- Stats: `FrameStats` p50/p95/p99 interval, % frame >20ms
  (rớt nhịp 75Hz), CPU tick p50/p95 — cổng M1 đọc số này, không
  đọc fps trung bình.

## 4. Touch drag

- `GtkGestureDrag` trên `main_btn` từng tab: `set_touch_only(false)`,
  `set_button(1)`, propagation phase **Capture**. Gesture này nhận
  cả chuột lẫn cảm ứng, sequence riêng cho từng ngón.
- Claim khi vượt ngưỡng (`set_state(Claimed)`): click của button bị
  hủy (không bắn `clicked` khi nhả), kinetic-scroll gesture của
  ScrolledWindow thua sequence. Deny khi vuốt dọc: scroll thắng.
- Toạ độ: `drag-begin(start_x, _)` tương đối main_btn = grab offset
  trong tab; pointer tuyệt đối lấy từ `last_event(sequence).
  root_coords()` (sub-pixel, cả chuột lẫn touch) — không dùng
  `translate_coordinates` (i32, mất sub-pixel, giật 1px).
- Ngón thứ hai chạm vào lúc đang kéo: GestureSingle chỉ theo một
  sequence; sequence lạ bị deny — cần verify trên máy cảm ứng thật.
- Long-press để kéo (kiểu mobile) **không** làm: strip ngang kéo
  ngang ngay như Chrome desktop; long-press xung đột menu chuột phải
  giả lập. Ghi nhận là quyết định, không phải thiếu sót.
- Chưa kiểm chứng: touchscreen thật, stylus, touchpad swipe
  (GestureDrag tự lọc touchpad swipe — cuộn strip bằng touchpad
  vẫn qua ScrolledWindow như cũ).

## 5. Đo đạc (máy trợ lý, Xvfb — CPU đồng bộ, không phải present)

Prototype: `prototype/` (crate độc lập, `[workspace]` rỗng để không
lọt vào build chính; target riêng trong workspace).
Bench: 12 tab 200×36, 600 frame + 60 warmup; mỗi frame mutate →
`size_allocate` cả cửa sổ → vẽ strip vào surface ngoài màn hình;
đếm signal size-allocate/draw. Đây là trần CPU layout+paint của
shell, cố tình vẽ full-width strip (viewport thật hẹp hơn → rẻ hơn).

| Mode | process-CPU/frame | size-allocate/frame (window/strip/tab0) | tab0 draw/frame |
|---|---|---|---|
| bench-box-size (hiện tại, vẽ full strip) | 1,45–1,84 ms | 1,00 / 1,00 / 1,00 | 1,00 |
| bench-fixed (GtkFixed move, full) | 1,50–1,52 ms | 1,00 / 1,00 / 1,00 | 1,00 |
| bench-overlay (snapshot blit, full, gồm vẽ box bên dưới) | 1,44–1,45 ms | **0 / 0 / 0** | 1,00 |
| bench-overlay0 (tab thật opacity 0) | 1,51 ms | **0 / 0 / 0** | 1,00 |
| bench-fixed-damage (clip ~3 tab) | 0,46–0,63 ms | 1,00 / 1,00 / 1,00 | 1,00 |
| bench-overlay-damage (clip ~3 tab) | 0,37–0,53 ms | **0 / 0 / 0** | 0,18 |

Mỗi mode 1.200 frame × 2 lượt (overlay-damage 3 lượt), 12 tab.
CPU là **process CPU time** (`/proc/self/stat`), không phải
wall-clock: máy trợ lý đang chia CPU cho swarm, wall p95 ~60ms ở
mọi mode là scheduler throttle, không phải chi phí frame.
Binary bench build opt-level=2, link rlib gtk/cairo có sẵn trong
target chính (chỉ đọc); build cargo độc lập của prototype chưa
chạy xong trong đợt này vì tranh CPU + `/tmp` tmpfs 512M đầy —
target phải để trong workspace, không để `/tmp`.

Đọc số, nói thẳng:

- **Chứng minh được: overlay = 0 layout/frame.** Box-size và
  GtkFixed đều allocate lại window+strip+tab mỗi frame (Fixed
  `move()` queue_resize thật, đúng đính chính mục 0). Overlay
  không queue resize nên layout phase bỏ qua hoàn toàn.
- **Không chứng minh được: overlay rẻ CPU hơn hẳn.** Vẽ full
  strip thì paint nuốt hết chênh lệch layout (~1,5ms mọi mode,
  trong nhiễu). Damage-clipped (~3 tab, đúng vùng GTK thật sự
  vẽ lại khi kéo) cả fixed lẫn overlay ~0,5ms/frame — đều dưới
  trần paint 2ms của ngân sách 13,33ms trên máy này. Overlay
  còn phải vẽ box thật bên dưới trong vùng damage (vẽ đôi) mà
  vẫn ngang fixed; opacity-0 **không** bỏ được draw (tab0 vẫn
  draw 1,00/frame, CPU không giảm) → bỏ biến thể opacity-0.
- Vậy lý do chọn overlay là kiến trúc (0 layout, không đập
  `sync_tab_layout`/sidebar/ATK, FLIP dùng lại) + damage nhỏ,
  không phải thắng CPU đo được. GtkFixed là phương án dự phòng
  khả thi nếu snapshot/nền overlay lệch theme không sửa được.
- Interactive prototype khởi động ổn dưới Xvfb; thao tác kéo
  thật (claim hủy click, Esc, autoscroll) chưa tự động hoá
  kiểm chứng được trong đợt này (không xdotool/touchscreen).

Giới hạn đo: Xvfb không vsync, CPU máy trợ lý ≠ i3-4350, chưa gồm
Mutter composite + WebKit/CEF chạy song song. Số này chỉ để xếp hạng
ba đường và chứng minh layout/frame; cổng M1 (p95 interval ≤14,5ms,
dropped <2% trên màn 75Hz thật) phải đo lại trên PC bằng hook mục 6.

## 6. Patch đề xuất (khi PhiShadow gật M1 — chưa áp)

Thứ tự patch nhỏ, mỗi patch test được riêng:

1. **Pure core vào shadow-core**: `drag_core.rs` → module mới
   (vd `shadow-core/src/tab_drag.rs`), giữ nguyên 13 test.
   Không đổi hành vi UI.
2. **`Action::MoveTab { tab, index }`** (`app/mod.rs` enum Action +
   `perform`): gọi `tabs.move_tab()`, `save_session()`,
   `sync_tab_layout()` + `sync_chrome()`. Kèm phím dời tab
   Ctrl+Shift+PageUp/Down (accessibility) dùng cùng action.
   Lưu ý: `sync_tab_layout` nhánh ngang hiện fade tab bị dời —
   thêm cờ `suppress_reorder_fade` khi commit từ drag/FLIP để
   không fade chồng lên overlay.
3. **Overlay host** (`app/mod.rs` build_ui, quanh `tab_scroll`
   dòng 1655-1672): bọc `GtkOverlay`, thêm `DrawingArea`
   pass-through, lưu vào App (`tab_drag_area`). Idle không vẽ.
4. **Gesture attach** (`app/chrome.rs`, cạnh
   `ensure_tab_context_menu`): gắn `GtkGestureDrag` một lần cho
   main_btn (idempotent bằng class riêng), lưu gesture vào `TabUi`
   (prototype `mem::forget` chỉ là tạm). Chỉ bật ở chế độ tab
   ngang; sidebar dọc giai đoạn sau (trục y, cùng core đổi trục).
5. **Drag controller** (`app/tabs.rs`, thay dần `animate_*`):
   state trong App, một tick callback cho strip, snapshot khi
   claim, chọn tab ngay khi claim (như Chrome) kèm class
   `dragging { transition: none }` trên tab_root trước khi
   snapshot để không chụp màu active giữa chừng transition 70ms;
   cursor `grabbing` trên cửa sổ strip lúc kéo, khôi phục khi thả;
   ẩn tooltip lúc kéo. Commit: `Action::MoveTab` một lần lúc thả,
   repack dưới overlay, ẩn overlay khi spring settle.
6. **Stats hook sau env** `SHADOW_TAB_DRAG_STATS=1`: ghi interval
   frame clock + CPU tick/paint vào `FrameStats`, in p95/dropped
   khi thả. Đây là thước đo cổng M1 trên PC thật; mặc định tắt,
   chi phí 0.
7. **FLIP mở/đóng/dời-phím bằng overlay** (thay animation layout):
   - Mở tab: layout một lần với slot đầy đủ; tab mới slide/fade
     trong overlay, tab cũ FLIP từ x cũ → x mới. Bỏ
     `set_size_request` 28→200 mỗi frame.
   - Đóng tab: snapshot ghost trong overlay fade+trượt, tab còn
     lại FLIP về slot mới; bỏ ghost co size_request.
   - Dời bằng phím/reorder từ palette: FLIP thay fade opacity.
   Mỗi cái một patch, đo lại stats sau từng patch.

Không làm trong đợt này: tách cửa sổ khi kéo dọc, kéo giữa hai
strip/sidebar, kéo tab vào nhóm/space, scale tab khi strip chật
(hiện tab cố định 200px + scroll — giữ nguyên).

## 7. Rủi ro / câu hỏi mở

- Nền overlay khớp gradient/theme tab_bar: dùng `render_background`
  với style context thật của headerbar (mặc định phẳng `#35363a`,
  theme glass có gradient — `style.rs:38-44,912`), truyền rect có
  offset âm tương đối gốc headerbar để gradient không lệch pha;
  theme A/B/C + customize đổi màu phải test cả ba. Nếu lệch,
  phương án dự phòng: snapshot cả vùng tab_bar rồi vẽ lại phần
  nền ngoài các slot.
- Geometry thật không phải 200/2 cứng: `.tab` có
  `margin: 6px 1px 0 1px` (`style.rs:96-105`), allocation của
  widget không gồm margin. Lúc claim phải **đo** allocation +
  margin từng tab_root để dựng widths/pitch đóng băng cho core,
  snapshot vẽ tại slot + margin; prototype dùng tab không margin
  nên chưa chứng minh phần này.
- Widget thật dưới overlay vẫn redraw khi damage: nếu số đo mục 5
  cho thấy đắt, biến thể opacity-0 (`.tab { opacity: 0 }` lúc kéo,
  bỏ transition opacity) — nhưng phải chắc draw bị skip thật và
  không nháy khi khôi phục.
- Snapshot lúc tab đang loading spinner/badge đổi: đông cứng tới
  khi thả; thả xong `sync_chrome` vẽ lại đúng. Chấp nhận.
- Claim sequence có thật sự hủy `clicked` của GtkButton trên
  GTK 3.24/Wayland không: prototype interactive cần test tay
  (click thường chọn tab, kéo xong không chọn lại/nháy). Tương tự
  tooltip/cursor/grab khi pointer ra ngoài cửa sổ rồi nhả.
- ScrolledWindow kinetic scroll vs claim race trên touch thật:
  chưa có máy cảm ứng để verify; ngưỡng 6px/axis-lock là suy luận.
- HiDPI scale 2: snapshot ×scale, blit đúng; PC đích scale 1.
- Kéo khi split view/vertical tabs: tắt drag ở sidebar dọc đợt
  đầu; split không ảnh hưởng strip ngang.

## 8. Cách chạy prototype

```sh
# Unit test pure core (không cần display):
rustc --edition 2021 --test prototype/src/drag_core.rs -o /tmp/drag_core_test
/tmp/drag_core_test

# Bench + interactive (cần dev-env của repo cho GTK3 sysroot):
cd ~/workspace/projects/ShadowBrowser
. scripts/dev-env.sh
cd docs/prototype-tab-drag-vsync/prototype
CARGO_TARGET_DIR=$HOME/workspace/.cache-tab-drag-target cargo build --release --offline
xvfb-run -a -s "-screen 0 2560x1440x24" $HOME/workspace/.cache-tab-drag-target/release/tab-drag-prototype bench-overlay
$HOME/workspace/.cache-tab-drag-target/release/tab-drag-prototype  # interactive, cần display thật
```

Đường dẫn file prototype này:
`docs/prototype-tab-drag-vsync/README.md` (file này),
`docs/prototype-tab-drag-vsync/prototype/Cargo.toml`,
`docs/prototype-tab-drag-vsync/prototype/src/drag_core.rs`,
`docs/prototype-tab-drag-vsync/prototype/src/main.rs`.
Không file chính nào bị sửa.
