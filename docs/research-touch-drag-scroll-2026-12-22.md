# Touch drag/scroll GTK3/Wayland — tab strip + trang (nghiên cứu 22/12/2026)

Phạm vi: chỉ nghiên cứu + prototype logic riêng
([`prototypes/touch-drag-scroll/touch_drag_scroll.rs`](prototypes/touch-drag-scroll/touch_drag_scroll.rs),
9 test pass bằng `rustc --test`). Không sửa code chính trong đợt này.

## 1. Hiện trạng (đọc code v0.4.12)

| Vùng | Hiện có | Thiếu / rủi ro |
|---|---|---|
| Tab strip | `ScrolledWindow(Automatic, Never)` + `tab_box` (`ui/app/mod.rs:1654`), mỗi tab là `tab_root(Box 200px) > main_btn(Button) + close_btn` (`ui/app/tabs.rs:1185`), click = `SelectTab` qua `connect_clicked` | Không drag-reorder (core đã có `TabManager::move_tab` `shadow-core/tab.rs:789` + `Workspace::move_tab_before` `workspace.rs:824` nhưng UI không gọi), không set kinetic tường minh |
| Sidebar tab dọc | `sidebar_scroll` ScrolledWindow dọc (`mod.rs:2077`), cùng `tab_root` được reparent | Như trên, trục dọc |
| Trang WebKitGTK | Widget native, chỉ chặn phím tắt (`webkit_engine.rs:951`) | Touch/scroll/kinetic/pinch do WebKitGTK tự xử — **đừng gắn gesture của shell lên trên**, sẽ giành sequence với nó |
| Trang Servo/CEF | `DrawingArea` (`ui/viewport.rs:129`): `button-press` = click ngay, `motion` throttle 50ms, `scroll` wheel/touchpad | **Không có button-release, không touch-event, không gesture nào.** Kéo chuột chọn text / kéo scrollbar / HTML5 drag đều gãy; chạm-kéo cuộn trang sẽ click trúng link dưới ngón trước |
| CEF helper | Native đã hỗ trợ `down`/`up` riêng (`native/cef/shadow_cef.cc:929`) nhưng Rust chỉ gửi `click`/`move` (`ui/app/input.rs:952,977`); chưa có lệnh touch | `SendTouchEvent` của CEF (windowless) chưa được nối |
| Servo worker | `Click/Move/Scroll` (`ui/servo_worker.rs:19`); scroll = JS `window.scrollBy` vì WebDriver không có wheel; click = actions pointerMove+Down+Up (`engines/servo.rs:504`) | Không touch; scrollBy không chạm được vùng cuộn lồng nhau/`touch-action` của trang |
| Trang nội bộ | `internal_scroll` ScrolledWindow (`tabs.rs:1235`) | Kinetic touch có sẵn theo mặc định GTK, chưa set tường minh |

## 2. Cơ chế GTK3/Wayland cần nắm

- **Wayland**: compositor gửi `wl_touch` riêng với `wl_pointer`; GDK3 biến thành
  `GdkEventTouch` (BEGIN/UPDATE/END/CANCEL, mỗi ngón một `GdkEventSequence`)
  và *có thể* emulate thêm button/motion cho ngón đầu tiên
  (`emulating_pointer`). Ai tự xử touch-event mà không claim/stop thì sẽ bị
  **click đúp** từ pointer emulation. Kiểm tra bằng
  `event.is_pointer_emulated()` (gdk-rs) trong handler button-press.
- **GtkGesture** (gtk-rs 0.18 đã có đủ: `GestureDrag/Pan/Swipe/Zoom/LongPress`,
  `EventControllerScroll`): gắn lên widget, chọn
  `set_propagation_phase(Capture|Target|Bubble)`. Sequence có 3 trạng thái:
  `None` (nghe nhưng không chặn) → `Claimed` (giành, widget dưới bị cancel) /
  `Denied` (nhường). Đây là cơ chế phân xử duy nhất đúng khi nhiều widget
  cùng muốn một cú vuốt (tab button vs scrolled window vs trang).
  `GestureSingle::set_touch_only(true)` = chỉ ngón tay, `set_button(1)` =
  chuột trái (touch tự khớp button 1).
- **GtkScrolledWindow có kinetic touch sẵn**: vuốt = cuộn + quán tính +
  overshoot, tắt bằng property `kinetic-scrolling`. Bên trong nó là
  GestureDrag+Swipe+LongPress. Vấn đề thực tế: cú vuốt bắt đầu **trên một
  GtkButton con** (tab) có bị button giành không — phải test trên máy thật;
  nếu bị giành, `set_capture_button_press(true)` cho scrolled window bắt
  press trước rồi *replay* cho child nếu hóa ra là tap.
- **Touchpad ≠ touchscreen**: touchpad 2 ngón ra scroll-event (smooth delta),
  pinch ra `EventTouchpadPinch`; code hiện tại đã xử scroll-event. Đừng trộn
  đường touch vào đường wheel.
- Tọa độ GDK là **logical px**; viewport đang map widget→engine qua
  `widget_to_engine` (letterbox, làm tròn + clamp). Touch-move cần bản float,
  không clamp cứng (ngón kéo ra ngoài mép vẫn phải gửi move cho CEF).
  CEF helper đang khai `device_scale_factor = 1.0` cứng
  (`shadow_cef.cc:297`) — touch cũng gửi DIP như mouse hiện tại, nhất quán;
  sửa scale là việc riêng của HiDPI.

## 3. Thiết kế tab strip (chuột + chạm không giẫm nhau)

Cùng một cú kéo ngang trên tab có 2 nghĩa: **cuộn strip** và **đổi thứ tự**.
Phân xử theo loại pointer (logic đã prototype + test):

| Input | Hành vi |
|---|---|
| Chuột/pen kéo ngang > 5px | Reorder ngay (chuột đã có wheel cuộn strip) |
| Chạm vuốt ngang, strip đang tràn | Cuộn strip (kinetic của ScrolledWindow), không reorder |
| Chạm giữ ~350ms rồi kéo | "Nhấc" tab lên → reorder (kiểu Chrome Android) |
| Chạm kéo, strip vừa khít (không tràn) | Reorder luôn, không cần giữ |
| Chuột kéo dọc ra khỏi strip > 28px | Cancel sạch (để dành tear-off sau), nuốt click |
| Tap/click thường | Select tab như cũ, gesture không claim |

Wiring dự kiến (khi được giao sửa code chính):

1. Gắn `GestureDrag` + `GestureLongPress` (group với nhau) lên `main_btn`
   của từng tab — **không** gắn lên `close_btn`. Pha `Capture` để thấy
   sequence trước button; chỉ `set_state(Claimed)` khi arbiter chốt
   `Reorder`, `Denied` khi chốt `StripScroll` (nhường ScrolledWindow).
2. Suppress click: cờ `Rc<Cell<bool>>` dùng chung với closure
   `connect_clicked` hiện tại; arbiter khác `Pending` thì clicked bị nuốt
   đúng một lần. (Giữ GtkButton để không mất accessibility/focus.)
3. Hình ảnh khi kéo: v1 rẻ mà đúng — `tab_box.reorder_child()` live khi tâm
   tab kéo qua tâm tab kề (hàm `insertion_index` trong prototype), tab kéo
   opacity ~0.85. GtkBox không FLIP-slide được (đã ghi trong
   `sync_tab_layout`), đừng cố margin-animation gây relayout từng frame.
   Ghost snapshot qua Overlay là nâng cấp sau.
4. Commit khi thả: gọi **cả hai** `tabs.move_tab(id, idx)` và
   `workspace.move_tab_before(id, target)` rồi `save_session()` +
   `sync_tab_layout()` một lần. Trong lúc kéo chỉ reorder widget, không ghi
   core/session từng bước. Cancel (Esc/sequence cancel/kéo ra ngoài) =
   reorder widget về vị trí cũ, không đụng core.
5. Auto-scroll mép strip: `add_tick_callback` khi pointer trong 32px mép,
   vận tốc ramp theo `edge_autoscroll` (prototype), clamp theo
   `hadjustment`. Nhớ dừng tick khi drag-end/cancel.
6. Sidebar dọc: cùng arbiter, đổi trục (vuốt dọc = cuộn sidebar, giữ-kéo =
   reorder dọc). Prototype hiện viết trục ngang; tham số hoá trục khi nối.
7. Set tường minh `tab_scroll.set_kinetic_scrolling(true)` +
   cân nhắc `set_capture_button_press(true)` sau khi test vuốt-trên-tab.

## 4. Thiết kế trang theo engine (3 đường khác nhau, đừng gộp)

### WebKitGTK — để yên
Native widget tự xử touch, kinetic, pinch, `touch-action`. Việc của shell
chỉ là **không** phủ gesture/overlay chặn lên nó và test thật: vuốt cuộn,
pinch zoom, tap link, kéo chọn text bằng chuột. Lưu ý hành vi phụ thuộc
phiên bản WebKitGTK (gesture chạy trước khi trang trả lời handled hay không
là điểm yếu đã biết của port GTK) — ghi phiên bản khi test.

### CEF (Chromium OSR) — forward touch thô, Chromium tự cuộn
Đúng đường: thêm lệnh `{"cmd":"touch", tab, id, type, x, y, radius, pressure}`
qua helper, native gọi `host->SendTouchEvent(CefTouchEvent)` với
`CEF_TET_PRESSED/MOVED/RELEASED/CANCELLED`. Chromium tự làm scroll,
kinetic, pinch-zoom, `touch-action`, nested scroller — shell **không**
synthesize wheel/mouse song song (sẽ cuộn đúp). Cần:
- `add_events(TOUCH_MASK)` + `connect_touch_event` trên DrawingArea,
  map `GdkEventSequence` → id nguyên ổn định trong suốt sequence
  (HashMap con trỏ sequence → id, xoá khi END/CANCEL).
- Tọa độ float qua letterbox-map; radius/pressure lấy từ axes nếu có, không
  thì 0 (CEF chấp nhận).
- Khi đã forward touch thì nuốt pointer-emulated button/motion tương ứng.
- Kèm việc sửa chuột cho đúng trước: press→`down`, motion kèm buttons-mask,
  release→`up` (native đã có sẵn `down/up`, chỉ thiếu nối Rust). Đây là
  điều kiện để chọn text/kéo scrollbar chạy, độc lập với touch.

### Servo — fallback cuộn bằng shell (giới hạn rõ)
WebDriver không có touch thật; đường khả thi: `GestureDrag` touch-only trên
DrawingArea + `PageTouchScroller` (prototype): tap chỉ click **khi thả**
(hết cảnh click trúng link trước khi cuộn), kéo = `ServoCmd::Scroll{-dx,-dy}`
đã có sẵn (coalesce trong worker), thả nhanh = inertia tick decay mũ.
Giới hạn phải ghi rõ cho người dùng: chỉ cuộn viewport chính qua
`window.scrollBy`, không nested-scroll/`touch-action`/pinch; trang canvas/
game cần touch thật sẽ không chạy trên Servo — đó là lý do CEF/WebKit là
đường chính cho touch.

### Trang nội bộ / palette / sidebar
ScrolledWindow kinetic sẵn; chỉ set tường minh + test vuốt bắt đầu trên
button/list row. Không viết scroller tay.

## 5. Thứ tự làm khi được giao (mỗi bước test được độc lập)

1. **P0 chuột**: pointer down/move(mask)/up cho CEF + Servo actions tách
   down/up; drag-reorder tab bằng chuột. Không cần màn cảm ứng để test.
2. **P1 chạm strip**: arbiter + long-press pick-up + kinetic tường minh.
3. **P2 chạm trang CEF**: lệnh touch qua helper + sequence-id map.
4. **P3 Servo fallback**: tap-on-release + drag-scroll + inertia; pinch
   (GestureZoom → zoom level) nếu còn nhu cầu.

## 6. Test matrix (cần máy thật / thiết bị giả)

Máy dev hiện tại không có touchscreen thì chưa kết luận được phần chạm.
Cách giả lập: `GTK_TEST_TOUCHSCREEN=1` (gesture coi chuột như touch — chỉ
test được đường gesture, không test được wl_touch thật), hoặc uinput
virtual touchscreen, hoặc máy/điện thoại thật qua Wayland.

- Strip: tap chọn tab; vuốt nhanh khi tràn (cuộn, không đổi thứ tự, không
  select nhầm); giữ-kéo đổi thứ tự khi tràn; kéo đổi thứ tự khi không tràn;
  kéo tới mép (auto-scroll); thả ngoài strip (rollback); đóng tab bằng chạm
  (close không bị gesture nuốt); thứ tự còn nguyên sau restart (session).
- Trang CEF: vuốt cuộn + quán tính; tap link đúng 1 lần (không click đúp);
  pinch zoom; trang `touch-action:none` (canvas) nhận touchmove, không cuộn;
  vùng cuộn lồng nhau.
- Trang WebKit: như CEF, ghi phiên bản webkit2gtk.
- Trang Servo: kéo cuộn không click nhầm link; tap click; fling quán tính;
  chạm lại giữa quán tính thì dừng.
- Chuột regression: chọn text, kéo scrollbar trang, kéo tab reorder,
  wheel/touchpad scroll không đổi cảm giác.

## Nguồn

- GTK3 ScrolledWindow touch/kinetic/capture-button-press:
  https://docs.gtk.org/gtk3/class.ScrolledWindow.html
- GTK3 input handling, pha capture/target/bubble, sequence states:
  https://docs.gtk.org/gtk3/input-handling.html
- GdkEventTouch / sequence / emulating_pointer:
  https://docs.gtk.org/gdk3/struct.EventTouch.html
- CEF `SendTouchEvent` cho windowless browser:
  https://cef-builds.spotifycdn.com/docs/138.0/classCefBrowserHost.html
- API gtk-rs 0.18.2/gdk-rs 0.18.2 đọc trực tiếp từ registry cache trên máy
  (GestureDrag/Pan/Swipe/Zoom/LongPress, `set_touch_only`, `set_state`,
  `set_kinetic_scrolling`, `is_pointer_emulated` đều có sẵn — không cần
  thêm dependency).
