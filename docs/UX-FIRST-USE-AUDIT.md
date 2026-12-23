# UX lần đầu — rà tooltip / nhãn / phím tắt (22/12/2026)

Phạm vi rà: `crates/shadowbrowser/src/ui/app/chrome.rs`,
`crates/shadowbrowser/src/ui/app/input.rs` (đã sửa trực tiếp chỗ rõ ràng
sai/thiếu), đối chiếu `crates/shadow-core/src/shortcuts.rs` (chỉ đọc).
Các file ngoài phạm vi (`app/mod.rs`, `palette_ui.rs`, `webkit_engine.rs`,
`ui/viewport.rs`, settings) chỉ đọc để đối chiếu — mọi đề xuất đụng tới
chúng nằm ở mục "cần coordinator/user quyết", chưa tự sửa.

Bối cảnh: PhiShadow từng chê UX lần đầu khó thao tác, muốn giống Chrome;
gu hiện tại là bộ nút **B · Outline trắng đen gọn** (mặc định). Nguyên tắc
suy ra: nút lạ (tab dọc, chia đôi, nhân, space) phải tự giải thích ngay ở
tooltip đầu tiên, còn phím tắt phải đúng thói quen Chrome và **chạy bất kể
đang focus ở đâu / tab đang chạy nhân nào**.

## 1. Phát hiện quan trọng nhất: phím tắt phụ thuộc focus + nhân

Hiện có **bốn** đường dispatch phím khác nhau, không đường nào phủ hết:

| Đường | Ở đâu | Phủ |
|---|---|---|
| Registry `chrome_defaults()` | `shadow-core/shortcuts.rs`, gọi từ `ui/viewport.rs` (Servo/CEF) + `webkit_engine.rs` (WebKit) | Chỉ khi **trang** có focus |
| Window handler viết tay | `app/mod.rs` `window.connect_key_press_event` | Focus chrome/thanh địa chỉ; WebKit bubble lên được; **Servo/CEF viewport nuốt phím (`Propagation::Stop`) nên không tới** |
| Capture controller bảng lệnh | `palette_ui.rs` | Mọi focus: `Ctrl+K`, `Ctrl+Shift+P`, `Ctrl+Shift+T`, find/zoom khi thanh địa chỉ focus |
| Omnibox handler | `app/mod.rs` | Thanh địa chỉ: Enter / Alt+Ctrl+Enter / Esc đóng gợi ý |

Hệ quả người dùng lần đầu gặp (tooltip/menu hứa một đằng, bấm không ăn):

### P0 — tooltip/menu hứa nhưng chết trong tình huống thường gặp

1. **`Ctrl+J` Tải xuống** (tooltip nút ⬇ + menu ⋮): chỉ có ở window
   handler, **không có trong registry**. Trang Servo/CEF đang focus →
   phím bị forward vào trang, không mở Tải xuống. WebKit/chrome focus thì
   chạy. Đây là lỗi "lúc được lúc không" khó hiểu nhất vì phụ thuộc nhân
   mà người dùng không nhìn thấy.
2. **`Ctrl+Alt+S` chia đôi / `Ctrl+Alt+V` tab dọc / `Ctrl+Alt+←/→` chuyển
   nửa màn hình** (tooltip nút + menu ⋮ + tooltip tab): cùng cơ chế trên —
   chết khi trang Servo/CEF focus, đúng lúc người dùng đang đọc trang và
   muốn chia đôi. Hai tính năng "lạ" nhất lại là hai tính năng phím tắt
   không đáng tin nhất.
3. **`F11` toàn màn hình**: registry có bind nhưng `viewport_shortcut`
   (`input.rs`) trả `false` (chưa implement) → Servo/CEF forward vào trang
   và nuốt; chỉ WebKit/chrome focus mới tới window handler để toggle.
   Người dùng bấm F11 trên tab CEF (YouTube!) là tình huống dễ gặp nhất.
4. **`Ctrl+D` dấu trang** (tooltip ☆), **`Esc` dừng tải** (tooltip ✕),
   **`Alt+Home` trang chủ** (tooltip ⌂): chỉ chạy khi trang focus
   (registry). Vừa bấm `Ctrl+L` gõ địa chỉ xong bấm `Ctrl+D` — thói quen
   Chrome — thì không có gì xảy ra.

### P1 — registry bind nhưng app chưa implement (bấm = im lặng/forward vào trang)

`viewport_shortcut` trả `false` cho: `Ctrl+N` cửa sổ mới,
`Ctrl+Shift+W` đóng cửa sổ, `F6`/`Shift+F6` chuyển vùng focus,
`Ctrl+P` in, `Ctrl+U` xem nguồn, `Ctrl+Shift+Delete` xoá dữ liệu,
`Alt+F`/`F10` mở menu ⋮. Trên WebKit phím proceed xuống trang/native
(Ctrl+P/U có thể ăn nhờ WebKit), trên Servo/CEF bị forward vào trang.
Không tooltip nào hứa các phím này (tốt), nhưng người dùng Chrome sẽ bấm
theo thói quen và thấy "trình duyệt đơ". Ưu tiên nối trước: `Alt+F`/`F10`
mở menu (đường vào mọi tính năng bằng bàn phím), `Ctrl+P`, `F6`.
`Ctrl+Shift+R` "tải lại bỏ cache" hiện chỉ là tải lại thường — không nơi
nào hứa khác nên chấp nhận được, nhưng đừng thêm nhãn "bỏ qua bộ nhớ đệm"
vào menu cho tới khi có bypass-cache thật.

### P1 — phím Chrome chuẩn thiếu hẳn trong registry

- `Ctrl+E` (tìm kiếm từ thanh địa chỉ) — Chrome user bấm rất thường.
  Đề xuất: bind như `Ctrl+L` (focus + chọn hết) hoặc focus kèm tiền tố
  tìm kiếm; cần user quyết vì `Ctrl+K` hiện đang là bảng lệnh (Chrome:
  `Ctrl+K` cũng là tìm kiếm — ShadowBrowser đã chiếm phím này, menu ⋮ ghi
  `Ctrl+K` cho Bảng lệnh; `Ctrl+Shift+P` cũng mở bảng lệnh nhưng không
  nơi nào ghi). Giữ `Ctrl+K` = bảng lệnh là bản sắc riêng, nhưng khi đó
  `Ctrl+E` càng nên có để bù đường tìm kiếm kiểu Chrome.
- `Ctrl+J` (xem P0-1: có ở window handler, thiếu ở registry),
  `Ctrl+Shift+N` ẩn danh (chưa có tính năng — đừng bind giả),
  `Ctrl+Shift+B` hiện/ẩn thanh dấu trang, `Ctrl+S` lưu trang,
  `Ctrl+,` cài đặt (`ShowSettings` có action + dispatch nhưng **không có
  binding nào** — bind `Ctrl+,` là một dòng trong registry),
  `Ctrl+Shift+J`/`F12` DevTools (tuỳ nhân, để sau).

### P2 — chỉ chạy khi trang focus (ít gặp hơn, vẫn nên thống nhất)

`Ctrl+Tab`/`Ctrl+Shift+Tab`, `Ctrl+PageUp/Down`, `Ctrl+1..9`,
`Ctrl+F/G`, zoom `Ctrl+±/0` (find/zoom có thêm đường thanh-địa-chỉ qua
capture controller, nhưng focus ở toolbar/tab thì chết). `Alt+D` =
`Ctrl+L` có trong registry nhưng không tooltip nào nhắc — không cần nhắc,
chỉ cần chạy mọi focus.

### Đề xuất gốc rễ (cần coordinator quyết, ngoài phạm vi file này)

Một dispatch duy nhất: capture-phase controller ở window (như
`palette_ui.rs` đã làm cho `Ctrl+K`) tra **một** registry cho mọi focus,
thay vì 4 đường. Registry bổ sung `Ctrl+J`, `Ctrl+Alt+S/V/←/→`, `Ctrl+E`,
`Ctrl+,`; `viewport_shortcut` implement `Fullscreen` (đã có
`set_html_fullscreen`), `OpenMenu`, `Print`. Khi đó tooltip mới được phép
hứa phím tắt vô điều kiện. Trước khi làm xong, **không** thêm tooltip hứa
phím mới.

## 2. Menu ⋮: thiếu mục người dùng Chrome tìm đầu tiên

Menu hiện tại (`main_menu_entries` trong `app/mod.rs`, chỉ đọc): Tab mới,
Bảng lệnh, Trang chủ, Lịch sử, Tệp đã tải xuống, Dấu trang, Mật khẩu,
3 dòng Giao diện, tab dọc, dashboard, chia đôi, Nhập từ Chrome, Cài đặt,
Kiểm tra môi trường. Thiếu so với Chrome và so với chính tính năng đã có:

- **Tìm trong trang `Ctrl+F`**, **Phóng to/thu nhỏ `Ctrl+±`** (kèm % hiện
  tại), **Toàn màn hình `F11`** — ba mục Chrome để ngay trong menu, và là
  đường khám phá duy nhất cho người không biết phím tắt.
- **Mở lại tab vừa đóng `Ctrl+Shift+T`** (đã chạy thật qua capture
  controller + `reopen_closed_tab`, nhưng không có mặt ở đâu ngoài trí
  nhớ người dùng), **Đóng tab `Ctrl+W`**, **Thêm dấu trang `Ctrl+D`**.
- **Xoá dữ liệu duyệt web** (action có, phím `Ctrl+Shift+Delete` đã bind
  registry nhưng chưa nối — nối menu trước, phím sau cũng được).
- Nhãn chưa đều tay: "Tệp đã tải xuống" (Chrome VN: "Tệp đã tải xuống" ✓
  nhưng tooltip nút ghi "Tải xuống" — thống nhất một tên), "Bảng lệnh"
  không giải thích (thêm phụ đề/tooltip "Tìm tab, dấu trang, lệnh…
  (Ctrl+K)"), "Kiểm tra môi trường" + "Trang chủ dạng dashboard" là thuật
  ngữ nội bộ — cân nhắc dời xuống nhóm cuối hoặc đổi tên plain hơn
  ("Chẩn đoán hệ thống"? vẫn lạ; giữ nhưng để sau Cài đặt như hiện tại là
  ổn).

## 3. Bộ nút A/B/C: đặt ở đâu

Hiện tại: Settings → Giao diện → combo "Bộ nút bấm" (A Chrome Material /
B Outline trắng đen mặc định / C Shadow Glass tím), áp dụng khi Lưu.
Người dùng lần đầu sẽ không vào Settings để tìm thứ họ chưa biết tồn tại.

Đề xuất (theo đúng mẫu 3 dòng "Giao diện: hệ thống/sáng/tối" đã có trong
menu ⋮, không phát minh pattern mới):

1. **Menu ⋮, ngay dưới 3 dòng Giao diện**: thêm 3 dòng checked
   "Bộ nút: A Chrome Material / B Outline trắng đen / C Shadow Glass tím".
   Một chạm, thấy ngay trên toolbar phía sau menu, không cần Lưu. Đây là
   chỗ chính để khám phá; B vẫn là mặc định và được tick sẵn.
2. **Settings → Giao diện** giữ nguyên vị trí đầu tiên (đã đúng: nhóm 1,
   nav đầu tiên) nhưng đổi combo thành **3 thẻ radio có hàng icon mẫu**
   (← → ⟳ ☆ ⋮ vẽ bằng chính bộ nút đó) + tên plain; chọn là áp dụng ngay
   tại chỗ (preview sống), bỏ bước "Lưu" riêng cho mục này — combo chữ
   thuần bắt người dùng tưởng tượng icon, đúng lỗi UX lần đầu. Nếu chưa
   làm thẻ được thì tối thiểu: đưa "Bộ nút bấm" lên **trên** "Giao diện
   (theme)" vì đó là thứ nhìn thấy khác biệt rõ nhất, và ghi "(mặc định)"
   ở B như hiện tại (đã có ✓).
3. Không thêm nút chuyển nhanh trên toolbar — toolbar đã có 2 nút lạ
   (tab dọc, chia đôi) + combo nhân; thêm nữa là loạn lần đầu.

## 4. Onboarding hint: có, nhưng tối thiểu và tự tắt

Không làm tour/wizard/modal chào mừng (Chrome không có, và PhiShadow ghét
bị làm phiền). Đề xuất duy nhất: **một dòng gợi ý trên trang chủ nội bộ
lần đầu** (shadow://home, không phải popup): "Mẹo: Ctrl+T tab mới ·
Ctrl+L địa chỉ · Ctrl+K bảng lệnh · ⋮ để đổi bộ nút/giao diện", kèm nút
✕; đóng một lần là nhớ vĩnh viễn (setting `onboarding_hint_dismissed`),
không hiện lại, không đếm lần mở. Lý do chỉ 4 phím này: đó là 4 phím
chạy đáng tin ở mọi focus hiện tại (Ctrl+T/L qua window+registry, Ctrl+K
capture) — đừng dạy phím đang chết theo nhân (Ctrl+J, Ctrl+Alt+S) cho
tới khi dispatch thống nhất ở mục 1 xong. Tooltip tự giải thích (đã sửa
ở mục 5) gánh phần còn lại.

## 5. Đã sửa trực tiếp trong phạm vi (chrome.rs + input.rs)

Nhãn/tooltip/a11y, không đổi hành vi:

- **a11y name bổ sung phím tắt đã nối thật** (`sync_toolbar_a11y`):
  nút dừng "Dừng tải trang (Esc)", thanh địa chỉ "…(Ctrl+L)" + mô tả
  "Alt+Enter mở tab mới", tab dọc "Tab dọc (Ctrl+Alt+V)", sao
  "Thêm/bỏ dấu trang cho trang này (Ctrl+D)". Trước đó comment ghi
  "không hứa phím chưa nối" — nay Esc/Ctrl+D đã nối qua registry nên
  a11y mới khớp tooltip chuột (screen reader trước đây không được nghe
  phím tắt nào ở các nút này). Lưu ý P0-4: các phím này vẫn phụ thuộc
  focus trang — sửa gốc ở dispatch, không sửa bằng cách giấu phím.
- **Bỏ thuật ngữ Anh không giải thích**: "split/pane" → "chia đôi màn
  hình / nửa màn hình" (tooltip tab, nút chia đôi, menu tab, status bar,
  a11y pane); "Ghim toàn cục (Essential)" → "Ghim mọi space (Essential)";
  "Giữ tab luôn thức (keep-awake)" → "(không tự ngủ)"; "Đổi nhân" →
  "Đổi nhân trình duyệt cho tab này"; thanh dự phòng nhân: "rule/host" →
  "nhớ lựa chọn này / trang này".
- **Space tự giải thích lần đầu**: tooltip chấm space "Space “X” — nhóm
  tab riêng, bấm để chuyển · Chuột phải: đổi tên/màu", nút + "Space mới
  — tạo nhóm tab riêng (vd Học / Giải trí)"; header nhóm "Nhóm tab — bấm:
  thu gọn/mở rộng · Chuột phải: đổi tên/màu, bỏ nhóm".
- **Thanh tìm trong trang** (`input.rs`): ô nhập có tooltip + a11y name
  "Tìm trong trang" (trước chỉ có placeholder); nút ▲/▼/✕ có a11y name
  (trước screen reader đọc glyph); tooltip ▲/▼ thêm `Ctrl+Shift+G`/
  `Ctrl+G`. Nút ✕ thanh dự phòng nhân cũng có a11y name.

Còn lại ngoài phạm vi, chưa sửa: tooltip toolbar chính nằm ở `app/mod.rs`
(◀ ▶ ⟳ ⌂ ☆ ⬇ ◉ ⋮, combo nhân "Auto/Servo/WebKit/CEF" — chữ trên combo là
tên nhân trần, lần đầu không hiểu; đề xuất nhãn "Nhân: Tự động" và
tooltip đã tốt), nút đóng tab "Đóng tab" thiếu `(Ctrl+W)` ở `tabs.rs`,
menu ⋮ mục 2–3 ở trên.

## 6. Thứ tự ưu tiên đề xuất

1. **P0 dispatch thống nhất** (mục 1) — một registry, mọi focus, mọi nhân;
   bổ sung `Ctrl+J`, `Ctrl+Alt+S/V`, nối `F11`/`Alt+F`. Đây là sửa UX
   lớn nhất, mọi tooltip sau đó mới đáng tin.
2. **P1 menu ⋮** thêm Tìm trong trang / Zoom / Toàn màn hình / Mở lại tab
   vừa đóng + 3 dòng Bộ nút A/B/C dưới Giao diện.
3. **P1 registry** thêm `Ctrl+E`, `Ctrl+,`; nối `Ctrl+P`, `F6`.
4. **P2** thẻ preview A/B/C trong Settings, dòng mẹo trang chủ tự tắt,
   thống nhất tên "Tải xuống".
