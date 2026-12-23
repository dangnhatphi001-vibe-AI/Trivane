# Kéo tab bằng chuột trên GTK3: lớp bay GtkOverlay + "transform" giả lập

Nghiên cứu riêng (swarm micro 2, 22/12/2026) + prototype chạy được ở
`prototype/`. **Không sửa code chính, không cài lên PC.** Bổ sung cho
`docs/research-ui-shell-vsync.md` (đã chốt máy trạng thái drag ở mục 6
và hai biến thể strip: A = GtkFixed, B = DrawingArea tự vẽ). Tài liệu
này trả lời phần còn thiếu: **dùng GtkOverlay làm lớp bay cho tab đang
kéo thì được gì, mất gì, và "transform" trên GTK3 thực chất là gì.**

## 0. Kết luận ngắn

1. **GTK3 không có transform cho widget.** CSS GTK3 chỉ có
   `-gtk-icon-transform` (icon), không có `transform: translateX()`,
   không transition được vị trí. Mọi "transform" trên GTK3 là một trong
   ba cơ chế: (a) đổi allocation qua container (GtkFixed.move,
   GtkOverlay get-child-position, margin), (b) `cairo_translate` khi tự
   vẽ trong DrawingArea, (c) opacity. Chỉ (b) là transform thật ở tầng
   vẽ — không relayout. (a) luôn kéo theo size-allocate ít nhất cho
   container chứa.
2. **GtkOverlay là lớp bay đúng việc, không phải strip.** Giá trị duy
   nhất của overlay: tab đang kéo nổi trên toolbar/trang, kéo được
   giữa strip ngang ↔ sidebar dọc, preview tách cửa sổ sau này — mà
   không phải đập cấu trúc strip hiện tại. Nó **không** giải quyết
   tab anh em né mượt: anh em vẫn nằm trong GtkBox, muốn trượt phải
   FLIP bằng margin (relayout mỗi frame) hoặc đổi strip sang GtkFixed
   như biến thể A của doc vsync.
3. **Khuyến nghị:** giai đoạn 1 = **overlay drag layer (window-level)
   + wrapper-placeholder + paint-offset FLIP cho anh em**, giữ nguyên
   `tab_box` GtkBox. Ít xâm lấn nhất, đo được ngay: slide của anh em
   là draw-only, layout chỉ chạy khi placeholder đổi slot. Margin-FLIP
   (ý tưởng đầu tiên, cũng là gợi ý trong comment `sync_tab_layout`)
   **đã bị prototype chứng minh là hỏng** trong GtkBox — mục 3. Nếu
   p95 frame interval trên máy thật vẫn rớt nhịp → chuyển nền strip
   sang GtkFixed (biến thể A) hoặc lớp bay sang snapshot (O2), **giữ
   nguyên máy trạng thái + logic thuần**.
4. Prototype chứng minh cơ chế end-to-end (kéo/đổi chỗ/click chọn/nút
   đóng/Esc hủy/autoscroll) và đếm số lần layout thật sự chạy; số
   vsync phải đo trên máy đích 75 Hz, Xvfb không có giá trị đó.

## 1. Hiện trạng code (điểm neo tích hợp)

- `gtk = 0.18.2` = GTK3 (workspace `Cargo.toml`). `OverlaySignals::
  connect_get_child_position` và `GestureDrag` đều có sẵn trong
  gtk-rs 0.18.2 (kiểm chứng trong source crate), không cần FFI tay.
- Strip ngang: `tab_box: gtk::Box` (spacing 2) trong
  `ScrolledWindow` (propagate-natural-width, min-content 140) trong
  `tab_bar: gtk::Box`, gắn làm **custom title của HeaderBar**
  (`ui/app/mod.rs` build_ui). Tab rộng cố định 200
  (`TAB_STRIP_WIDTH`, `sync_tab_layout` trong `ui/app/tabs.rs`).
- `tab_root: gtk::Box` = `[main_btn (tab-main), close_btn]`;
  `main_btn.connect_clicked → Action::SelectTab`,
  `close_btn → Action::CloseTab` (`build_tab_ui`). Chưa có drag nào;
  reorder hiện tại chỉ fade opacity 0,35→1 trong 70 ms vì "FLIP thật
  không làm được trong GtkBox nếu không đẩy anh em bằng margin"
  (comment trong `sync_tab_layout`) — nghiên cứu này thử đúng đường
  margin đó, thấy hỏng (mục 3), và thay bằng paint-offset.
- Model đã sẵn: `TabManager::move_tab(id, new_index)` (clamp, giữ
  active, có test) và `Workspace::move_tab_before` cho sidebar.
  Drag chỉ cần chốt insertion index rồi gọi hai hàm này + persist
  session như các đường reorder khác.
- Motion sẵn có: `animate_widget()` tick callback trên frame clock,
  ease-out cubic, `ui.reduced_motion` tắt animation. Drag dùng lại
  đúng nhịp này; tab kéo theo chuột 1:1 không easing kể cả khi
  reduced-motion (thao tác trực tiếp, không phải trang trí).

## 2. Ba biến thể overlay

### O1 — Widget thật bay trong overlay (prototype này)

Tab đang kéo: `tab_box.remove(tab_root)` → chèn placeholder cùng kích
thước vào đúng slot → `overlay.add_overlay(tab_root)` +
`set_overlay_pass_through(true)`. Vị trí mỗi frame do signal
`get-child-position` trả rect; đổi rect = `overlay.queue_resize()`.

- Ưu: tab bay là widget thật — CSS `.tab.active`, favicon/badge, tiêu
  đề ellipsize, tooltip, ATK giữ nguyên 100%, không snapshot, không
  lệch HiDPI. Thả xuống là reparent về `tab_box` + `reorder_child`.
- Nhược: mỗi frame kéo là một vòng size-allocate của overlay (main
  child giữ nguyên allocation, chỉ overlay child được đặt lại — rẻ
  hơn relayout strip nhưng không bằng 0; prototype đếm số này).
  Reparent giữa lúc đang grab là điểm rủi ro (mục 4).
- Overlay đặt ở đâu quyết định tầm bay:
  - Trong strip (bọc `tab_box` trong ScrolledWindow): bị clip theo
    viewport cuộn, tọa độ dính hadjustment — tệ nhất.
  - Bọc `tab_bar`/HeaderBar: bay hết chiều ngang header, vẫn clip
    dọc trong header.
  - **Window-level (bọc toàn bộ cột header+toolbar+page): bay tự do
    trên trang, kéo strip↔sidebar được, preview tear-off được.**
    Prototype chọn mức này. Tọa độ quy đổi bằng
    `translate_coordinates` từ tab sang overlay lúc bắt đầu kéo.

### O2 — Snapshot Cairo bay trong DrawingArea overlay

Vẽ tab một lần vào `cairo::ImageSurface` (`widget.draw(cr)`), một
DrawingArea phủ overlay vẽ lại surface tại offset bằng
`cr.translate()` + `set_source_surface` + `paint`. Tab gốc ẩn đi,
placeholder giữ slot.

- Ưu: **transform thật** — frame kéo chỉ queue_draw vùng cũ/mới,
  không size-allocate nào. Đây là cơ chế gần Chrome nhất trên GTK3.
- Nhược: snapshot đóng băng (badge loading/spinner đứng hình — chấp
  nhận được trong <1 s kéo), phải tự nhân scale factor HiDPI, bóng đổ
  phải tự vẽ trong surface có padding, ATK/tooltip của tab bay biến
  mất trong lúc kéo (không ai đọc màn hình giữa lúc kéo chuột, rủi ro
  thấp). Thêm code snapshot + quản lý surface.
- Khi nào cần: nếu đo trên máy thật cho thấy O1 rớt nhịp vì
  size-allocate overlay, hoặc muốn hiệu ứng nâng/scale/shadow mượt.
  Chuyển O1→O2 chỉ thay lớp bay, placeholder/paint-FLIP/logic giữ nguyên.

### O3 — GtkDragSource/GtkDragDest (DnD của GTK)

Loại. Drag icon theo chuột nhưng không có sibling-slide trực tiếp,
drop indicator thô, không kiểm soát được ngưỡng đổi chỗ kiểu Chrome,
và xung đột với kéo cửa sổ của HeaderBar. DnD chỉ hợp cho kéo tab ra
ngoài ứng dụng (mở URL ở trình duyệt khác) — việc của giai đoạn sau,
không phải reorder trong strip.

### So với A (GtkFixed) / B (DrawingArea strip) của doc vsync

| | Anh em né | Tab bay | Xâm lấn | Rủi ro chính |
|---|---|---|---|---|
| O1 overlay+Box+paint-FLIP | cairo translate, draw-only | widget thật, size-alloc overlay/frame | thấp: overlay bọc cửa sổ + wrapper mỗi tab | repaint strip mỗi frame FLIP |
| O2 overlay snapshot+Box | như O1 | cairo translate, 0 layout | thấp-trung | snapshot/HiDPI |
| A GtkFixed strip | `fixed.move`, không relayout anh em | widget thật trong Fixed, raise lên trên | trung: thay tab_box, tự quản x mọi lúc (kể cả không kéo) | scroll/overflow tự lo |
| B DrawingArea strip | blit surface | blit surface | cao: hit-test/ATK/hover tự làm hết | parity hành vi |

O1/O2 và A **không loại trừ nhau**: overlay là lớp bay, Fixed/Box là
nền strip. Lộ trình ít rủi ro: O1 trước (đo), cần thì A cho nền,
O2 cho lớp bay — mỗi bước giữ nguyên logic thuần + máy trạng thái.
Margin-FLIP không nằm trong bảng: đã loại bằng thực nghiệm (mục 3).

## 3. Anh em né trong GtkBox: margin-FLIP hỏng, paint-offset FLIP chạy

### 3.1 Margin-FLIP: hỏng, đã chứng minh bằng prototype

Ý tưởng: trong GtkBox ngang, x thị giác của con i = x tự nhiên + tổng
`margin_start` của chính nó và anh em đứng trước, nên đặt
`margin_start[i] = off[i] − off[i−1]` rồi animate margin về 0 là trượt
được. Vấn đề: placeholder cần offset 0 trong khi anh em bị đẩy có
offset ±202 (một slot = 200 + spacing 2), nên margin bù trừ là **−202
trên placeholder** (kéo phải) hoặc **−202 trên tab đầu tiên bị đẩy**
(kéo trái). Margin âm lớn hơn bề rộng tab (200) làm natural size của
con thành −2: GTK clamp allocation (placeholder bị ép còn ~2 px), phun
`Gtk-WARNING adjust_size_allocation must keep allocation inside
original bounds`, và tab phía sau nhảy vị trí. Prototype bản đầu chạy
ra đúng chuỗi warning này. Chia margin âm cho nhiều tab thì tab bị
squeeze/clip nội dung. Kết luận: **margin không dùng làm transform
trong GtkBox khi quãng trượt ≥ bề rộng widget** — mà trượt một slot
thì luôn vậy. (Margin vẫn ổn cho dịch nhỏ như enter dọc 12 px hiện
tại.)

### 3.2 Paint-offset FLIP: transform thật, draw-only

Mỗi `tab_root` nằm trong một **wrapper Box** trong `tab_box`. Wrapper
có draw handler: nếu paint offset ≠ 0 thì `cr.reset_clip()` +
`cr.translate(offset, 0)` + `propagate_draw(tab_root)` và chặn draw
mặc định; offset = 0 thì vẽ thường. Khi placeholder đổi slot:

1. Chụp x thị giác của mọi wrapper (allocation.x + offset hiện tại)
   — FLIP đang chạy dở retarget từ vị trí đang thấy, không nhảy.
2. `reorder_child` wrapper của tab đang kéo (wrapper rỗng = placeholder,
   giữ size request 200) tới slot đích. Layout chạy **một lần**.
3. Offset của từng anh em = x thị giác cũ − x tự nhiên mới; animate
   offset → 0 trong 140 ms ease-out trong tick; mỗi frame chỉ
   `tab_box.queue_draw()`.

Không margin, không relayout trong lúc trượt; tab vẽ tràn ra ngoài
allocation của wrapper được nhờ reset_clip (damage tính theo vùng
queue_draw của cả strip — strip ~1600×40 repaint CSS/label mỗi frame
FLIP là chi phí còn lại, đo ở máy thật). Đánh đổi: hit-test/hover
theo allocation chứ không theo hình vẽ trong 140 ms trượt — lúc đó
chuột đang bị gesture kéo giữ, anh em không nhận click, nên không
thấy được. Wrapper cũng là placeholder tự nhiên: tab_root rời đi bay
trong overlay, wrapper ở lại giữ slot, thả xuống thì root về wrapper.

Số đo prototype (Xvfb, chỉ chứng minh cơ chế): một lượt kéo qua 3 slot
+ click + kéo-Esc cho `tab_box_allocations=9` (bản margin-FLIP là 21
kèm warning), `overlay_allocations=38`, `child_position_calls=29`,
`tick_frames=48`, `placeholder_moves=4`. Tức layout strip chỉ chạy ở
các mốc đổi slot/bắt đầu/kết thúc, không chạy theo frame trượt; phần
theo frame là size-allocate overlay cho tab bay (O1) — đó là lý do O2
snapshot tồn tại nếu đo thật thấy cần.

Lưu ý tích hợp: `sync_tab_layout` đang sở hữu geometry của tab_root
(size_request 200, margin sidebar) và repack strip theo order — chạy
giữa lúc kéo sẽ quét mất trạng thái drag. Phải guard bằng cờ
`dragging` (hoãn sync tới khi thả) — cùng họ lỗi với motion ghost đóng
tab đã phải né bằng class `motion-ghost`. Wrapper thêm một tầng widget
mỗi tab: `sync_tab_layout`/`paint_tab` đang giả định `tab_root` là con
trực tiếp của `tab_box`/`sidebar_box` và `tab_root.children()[0/1]` là
main/close — tích hợp phải rà các giả định đó, và sidebar dọc dùng
chung wrapper hay không là quyết định lúc làm (mục 5).

## 4. Đầu vào: gesture, grab, HeaderBar, nút đóng

- **Một `GestureDrag` capture-phase trên overlay tổ tiên**, hit-test
  tay theo allocation của từng tab. Capture chạy trước nút bấm:
  press trúng thân tab → `Claimed` (cướp sequence khỏi main_btn,
  click chọn tab do mình tự phát khi thả mà chưa qua ngưỡng 4 px);
  trúng nút đóng hoặc ngoài tab → `Denied`, nút đóng giữ nguyên
  click. Prototype kiểm chứng cả ba đường trong selftest.
- Vì sao không gắn gesture lên chính tab/main_btn: lúc bắt đầu kéo ta
  **reparent tab_root** sang overlay; widget bị unmap/map giữa
  sequence đang active có thể làm gesture/grab bị hủy và mất motion
  (chưa kiểm chứng thực nghiệm — thiết kế né sẵn bằng gesture trên
  tổ tiên không bao giờ bị reparent). Cùng lý do: không dùng
  `gtk_grab_add(tab_root)`.
- **HeaderBar kéo cửa sổ:** `tab_bar` là custom title; vùng trống của
  headerbar kéo là dời cửa sổ. Press trên tab phải được claim trước
  khi headerbar xử lý — gesture capture trên overlay tổ tiên của cả
  cửa sổ đứng trên headerbar trong cây widget nên thắng. Điểm này
  **phải test trên Wayland thật** (prototype dùng HeaderBar làm widget
  thường trong cột, không phải titlebar thật, và chạy Xvfb): nếu
  Mutter/GTK vẫn giành drag cửa sổ khi press bắt đầu trên tab, phương
  án dự phòng là `connect_button_press_event` trên tab_root trả
  `Propagation::Stop` + tự theo dõi motion trên cửa sổ.
- **Bẫy re-entrant đã dính thật trong prototype:** `add_overlay` phát
  signal `get-child-position` **đồng bộ** ngay trong lúc handler press
  đang giữ `borrow_mut()` của App — handler get-child-position mà
  mượn App là panic `RefCell already borrowed` (selftest chạy đầu tiên
  bắt được). Quy tắc: trạng thái lớp bay (rect tab bay) nằm ngoài
  RefCell của App (Cell riêng, cập nhật trước khi `add_overlay`), và
  mọi signal handler có thể bị gọi đồng bộ từ code đang giữ borrow
  (get-child-position, size-allocate) chỉ đọc Cell/`try_borrow`.
  Code chính dùng `Rc<RefCell<App>>` + `with_app` nên bẫy này áp
  nguyên vẹn khi tích hợp.
- Motion gom theo frame: handler chỉ lưu mẫu chuột mới nhất, tick
  callback áp dụng 1 lần/frame (rect overlay, autoscroll, insertion
  index, FLIP). Motion event có thể nhiều hơn frame; áp dụng từng
  event là relayout thừa.
- Esc hủy: key-press trên cửa sổ trong lúc kéo → settle về slot gốc,
  không gọi move_tab. Mất focus cửa sổ giữa lúc kéo cũng nên hủy
  tương tự (chưa làm trong prototype).
- Chọn tab khi press hay release: Chrome chọn ngay khi press xuống
  tab chưa active rồi kéo luôn tab đó. Code hiện tại chọn ở
  `clicked` (release). Khi tích hợp nên chọn ở press (qua ngưỡng hay
  không cũng đã active) để cảm giác kéo đúng Chrome; prototype giữ
  release-select để chứng minh click không bị gesture nuốt — quyết
  định này để lúc tích hợp chốt.
- Chuột phải/menu ngữ cảnh, kéo bằng nút giữa (đóng tab kiểu Chrome):
  gesture chỉ nhận nút 1 (`set_button(1)`), các đường kia không đụng.

## 5. Hình học kéo (logic thuần, đã có test)

`prototype/src/logic.rs` — không phụ thuộc GTK, bê nguyên vào
shadow-core được:

- Ngưỡng drag 4 px; tab kéo bám chuột 1:1, clamp trong dải nội dung
  strip; y nâng nhẹ theo dy (hệ số 0,35, clamp −2..+18) — chưa
  tear-off.
- Insertion index theo tâm tab kéo vượt tâm tab kề (mô hình
  Chromium), hysteresis 2 px chống rung ở biên, flick nhanh nhảy
  nhiều slot được. Tâm anh em **đóng băng lúc bắt đầu kéo** ở tọa độ
  nội dung strip (đã cộng hadjustment) — bề rộng tab không đổi trong
  lúc kéo kể cả khi strip tràn, đúng hành vi Chrome.
- Pinned: tab ghim chỉ reorder trong vùng ghim, tab thường không vào
  vùng ghim (`clamp_insertion`). Code hiện tại chưa ép thứ tự pinned
  ở đầu strip trong mọi đường (pin chỉ là cờ + class CSS) — khi tích
  hợp cần chốt: hoặc ép pinned về đầu khi pin, hoặc bỏ clamp này.
  Ghi nhận là câu hỏi mở, không tự quyết trong spike.
- Autoscroll: chuột trong 24 px mép viewport thì cuộn strip, tốc độ
  ramp tới 900 px/s ở mép; chạy trong tick nên giữ chuột yên ở mép
  vẫn cuộn tiếp và insertion index cập nhật theo hadjustment mới.
  Production phải nhân dt thật từ frame clock (prototype xấp xỉ /75).
- Settle khi thả/hủy: animate rect.x về x của placeholder trong
  120 ms rồi mới reparent — tab "đáp" vào slot thay vì teleport.
  Reduced-motion: bỏ settle/FLIP, nhảy thẳng; tab kéo vẫn 1:1.
- Sidebar dọc: cùng máy trạng thái, trục y, placeholder trong
  `sidebar_box` — nhưng sidebar có header section/group chen giữa và
  reorder ở đó là `Workspace::move_tab_before` (đổi cả group/space
  được). Để giai đoạn 2; lớp overlay window-level đã sẵn đường bay
  ngang↔dọc.

## 6. Prototype

`prototype/` — crate độc lập (`[workspace]` rỗng để tách khỏi
workspace chính), gtk 0.18.2 đúng bản chính, hình học strip sao chép
từ code thật (200 px, spacing 2, ScrolledWindow, HeaderBar custom
title, tab_root = main+close).

```sh
. scripts/dev-env.sh   # từ gốc repo, nếu máy thiếu gtk dev
cd docs/research-tab-drag-overlay/prototype
cargo test --offline
cargo run --offline -- --selftest   # cần display hoặc xvfb-run -a
cargo run --offline                 # cửa sổ thật để kéo tay
```

Selftest lái press/drag/release qua đúng handler gesture dùng, assert:
kéo tab 1 qua tab 4 → order `[0,2,3,4,1,5,6,7]`; click chọn không đổi
order; press nút đóng bị deny; kéo + Esc khôi phục order. In counters:
motion updates, tick frames, số size-allocate của tab_box/overlay, số
lần get-child-position, số lần placeholder dời — bằng chứng cơ chế,
không phải số vsync.

## 7. Kế hoạch tích hợp (khi được giao làm thật)

1. Bọc cột chính (header+toolbar+content) trong `GtkOverlay`
   window-level; overlay chỉ có con khi đang kéo. Kiểm tra không phá
   fullscreen HTML5 (ẩn chrome), palette/toast overlay hiện có (chúng
   nằm trong content_overlay riêng — lớp bay phải nằm trên cả hai).
2. Logic thuần → `shadow-core` (hoặc module thuần trong ui) kèm test;
   trạng thái drag trong `App` cạnh `tab_uis`, cờ guard cho
   `sync_tab_layout`/`sync_chrome` trong lúc kéo.
3. Gesture capture trên overlay + hit-test `tab_uis`; chốt chọn-tab-
   khi-press; thả → `tabs.move_tab` + `workspace.move_tab_before`
   đồng bộ + `save_session`; hủy → không đổi model.
4. Đo trên PC thật theo tiêu chí doc vsync mục 7: kéo 1→12 chậm, kéo
   nhanh qua lại 10 s, strip tràn + autoscroll, 75 Hz. Rớt nhịp vì
   repaint strip khi FLIP → nền GtkFixed (A); rớt vì size-allocate
   overlay → lớp bay snapshot (O2). Cả hai đều không đổi logic/máy
   trạng thái.
5. Test tay bắt buộc trên Wayland: HeaderBar không giành drag cửa sổ,
   kéo ra ngoài cửa sổ rồi thả, Esc, mất focus giữa kéo, tab ghim,
   reduced-motion, sidebar dọc đang bật thì strip ngang ẩn — drag
   ngang tắt hẳn.

## Câu hỏi mở

- Pinned có ép về đầu strip không (quyết định sản phẩm, mục 5)?
- Chọn tab ở press (Chrome) hay giữ release như hiện tại?
- Kéo tab giữa strip ngang và sidebar dọc / tách cửa sổ: giai đoạn
  nào, và tear-off trên Wayland cần cửa sổ mới tại vị trí chuột —
  compositor không cho đặt vị trí tuyệt đối, chỉ xdg-toplevel thường;
  cần spike riêng nếu muốn.
