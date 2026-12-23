# ShadowBrowser — Phím tắt & Accessibility (GTK3/ATK)

Trạng thái: **đề xuất + logic lõi đã có** (`crates/shadow-core/src/shortcuts.rs`,
11 unit test xanh). Tài liệu này **chưa** thay đổi UI; mục 6 là patch đề xuất
để agent phụ trách UI áp dụng.

Để bật module lõi, thêm đúng một dòng vào `crates/shadow-core/src/lib.rs`
(theo thứ tự alphabet hiện tại, giữa `settings` và `storage`):

```rust
pub mod shortcuts;
```

Không cần thêm dependency: `shadow-core` đã có `serde` (derive) sẵn.

---

## 1. Hiện trạng (đọc code ngày 21/12/2026)

### 1.1 Phím tắt đang hardcode

Toàn bộ phím tắt toàn cục nằm trong một handler duy nhất
`window.connect_key_press_event` ở `crates/shadowbrowser/src/ui/app/mod.rs`
(phần "global shortcuts" cuối `build_ui`):

| Phím | Hành động |
|---|---|
| Ctrl+T | Tab mới |
| Ctrl+W | Đóng tab đang active |
| Ctrl+L | Focus thanh địa chỉ + chọn hết (`focus_address()` trong `chrome.rs`) |
| Ctrl+R / F5 | Tải lại |
| Alt+← / Alt+→ | Quay lại / Tiến tới |

Tooltip đã ghi sẵn hai phím (nút `+`: "Tab mới (Ctrl+T)", nút ⟳: "Tải lại
(Ctrl+R)"), các nút còn lại chỉ có tên hành động.

### 1.2 Lỗ hổng: phím tắt chết khi trang đang focus (Servo/CEF)

Handler của viewport (`crates/shadowbrowser/src/ui/viewport.rs`,
`connect_key_press_event`) **nuốt mọi tổ hợp Ctrl/Alt** rồi chuyển thẳng
xuống engine (`KeyInput::Combo`) và trả `Propagation::Stop`. Sự kiện phím
trong GTK3 bubble từ widget đang focus lên cửa sổ, nên handler toàn cục ở
`window` **không bao giờ nhận được** Ctrl+T/W/L/R khi người dùng đang click
vào trang Servo/CEF — phím đi vào trang web thay vì trình duyệt. Tương tự,
WebView của WebKitGTK tự xử lý phím và cũng không nhả các tổ hợp này lên
handler của cửa sổ.

Hệ quả thực tế: Ctrl+T chỉ chạy khi focus đang ở thanh địa chỉ hoặc chrome,
không chạy khi đang đọc trang — ngược hẳn Chrome. Đây là việc phải sửa đầu
tiên khi nối registry vào UI (mục 6.1): hỏi registry **trước** khi forward
xuống engine.

### 1.3 Focus hiện tại

- `set_can_focus(false)` ở: 4 nút điều hướng (◀ ▶ ⟳ ✕), nút ⌂, nút ☆,
  `engine_combo` (`app/mod.rs`), nút chính + nút × của từng tab
  (`app/tabs.rs`), label placeholder của viewport (`viewport.rs`).
  Comment trong `ui/style.rs` cũng ghi rõ điều này: vòng focus
  `button:focus` chỉ hiện cho control thật sự focusable (tile trang chủ,
  dialog).
- Focusable mặc định: thanh địa chỉ (`addr`), nút `+`, nút menu ☰,
  ô tìm kiếm + tile ở trang chủ (`home.rs`), mọi control trong dialog,
  DrawingArea của viewport (`set_can_focus(true)` + `set_focus_on_click(true)`),
  WebView WebKit.
- Nghĩa là người dùng chỉ-bàn-phím hiện **không** Tab tới được: từng tab
  (chọn/đóng tab), nút back/forward/reload/stop/home/star, bộ chọn nhân.
  Đường duy nhất là 5 phím tắt ở mục 1.1 — thiếu chọn tab theo số,
  chuyển tab kế/trước, dấu trang, lịch sử…
- Chưa có nhãn ATK nào trong toàn bộ UI (không một chỗ nào gọi
  `.accessible()`), chưa có mnemonic, chưa có `set_focus_chain`.
  Nút icon-only (◀ ▶ ⟳ ✕ ⌂ ☆ ☰ + ×) chỉ có tooltip — tooltip không phải
  accessible name, screen reader (Orca) sẽ đọc ký tự glyph hoặc không đọc gì.
- Thanh địa chỉ còn handler debug `eprintln!("[dbg] addr key …")` trong
  `app/mod.rs` — nên gỡ khi làm vòng phím tắt.

---

## 2. Bảng phím tắt Chrome-like (mặc định trong `shortcuts.rs`)

Cột **Trạng thái**: ✅ đã chạy · 🟡 `Action`/hàm UI đã có, chỉ thiếu bind ·
🔴 cần action/tính năng mới ở UI (core chỉ khai báo tên hành động).

### 2.1 Tab & cửa sổ

| Phím | Hành động (`ShortcutAction`) | Trạng thái |
|---|---|---|
| Ctrl+T | `NewTab` | ✅ (nhưng xem lỗ hổng 1.2) |
| Ctrl+W | `CloseTab` | ✅ (idem) |
| Ctrl+Shift+T | `ReopenClosedTab` | 🔴 cần stack tab vừa đóng (URL+title+preference) trong `App` |
| Ctrl+Tab / Ctrl+PageDown | `NextTab` | 🟡 `TabManager::tabs()` + `Action::SelectTab(id)` đã có, cần helper lấy tab kế (quấn vòng) |
| Ctrl+Shift+Tab / Ctrl+PageUp | `PrevTab` | 🟡 như trên |
| Ctrl+1 … Ctrl+8 | `SelectTab(1..=8)` | 🟡 map chỉ số → `TabId` theo thứ tự `tabs()` |
| Ctrl+9 | `SelectTab(9)` = tab **cuối** (ngữ nghĩa Chrome, không phải tab thứ 9) | 🟡 |
| Ctrl+N | `NewWindow` | 🔴 hiện chỉ một cửa sổ/`App` |
| Ctrl+Shift+W | `CloseWindow` | 🔴 như trên (tạm map = đóng cửa sổ chính qua `window.close()`) |

Cố ý **không** bind Ctrl+Shift+N (cửa sổ ẩn danh của Chrome): ShadowBrowser
chưa có chế độ private, bind một phím không làm gì còn tệ hơn không bind.

### 2.2 Thanh địa chỉ & focus

| Phím | Hành động | Trạng thái |
|---|---|---|
| Ctrl+L / Alt+D / Ctrl+K | `FocusAddress` | ✅ Ctrl+L; 🟡 thêm Alt+D, Ctrl+K cùng handler `focus_address()` |
| F6 / Shift+F6 | `FocusNextPane` / `FocusPrevPane` | 🔴 cần logic vòng focus mục 4 |
| Alt+Enter (trong thanh địa chỉ) | `AddressOpenNewTab` | 🟡 `Action::OpenUrl { new_tab: true }` đã có; cần bắt phím trước `connect_activate` |
| Escape (trong thanh địa chỉ) | `AddressRestore` — khôi phục URL hiện tại, trả focus về trang | 🔴 nhỏ: `sync_chrome()` đã có logic không ghi đè khi đang gõ; cần thêm nhánh Escape |

Lưu ý Ctrl+K: Chrome dành cho omnibox nên trang web không giành được;
ShadowBrowser theo đúng vậy. Bảng lệnh dùng Ctrl+Shift+P (kiểu VS Code) vì
core đã có `palette.rs` (xếp hạng tab/lịch sử/dấu trang/lệnh) nhưng UI chưa
nối — xem 2.4.

### 2.3 Điều hướng & trang

| Phím | Hành động | Trạng thái |
|---|---|---|
| Ctrl+R / F5 | `Reload` | ✅ |
| Ctrl+Shift+R / Shift+F5 | `HardReload` (bỏ qua cache) | 🔴 `reload_active()` chưa có cờ bypass-cache cho cả 3 nhân |
| Escape | `StopLoading` | 🟡 `Action::Stop`/`stop_active()` đã có (Servo tự báo chưa hỗ trợ dừng giữa chừng) |
| Alt+← / Alt+→ | `Back` / `Forward` | ✅ |
| Alt+Home | `Home` | 🟡 `Action::OpenUrl { url: "shadow://home", .. }` đã dùng cho nút ⌂/menu |
| Ctrl+D | `ToggleBookmark` | 🟡 `Action::ToggleBookmark` đã có (nút ☆) |
| Ctrl+H | `ShowHistory` | 🟡 `Action::ShowHistory` đã có (menu ☰) |
| Ctrl+Shift+O | `ShowBookmarks` | 🟡 `Action::ShowBookmarks` đã có |
| Ctrl+F | `FindInPage` | 🔴 chưa có find bar; WebKit có `FindController`, Servo/CEF cần lệnh qua worker/helper |
| Ctrl+G / Ctrl+Shift+G | `FindNext` / `FindPrev` | 🔴 đi cùng find bar |
| Ctrl+Plus (Ctrl+= / Ctrl++) | `ZoomIn` | 🔴 chưa có zoom; WebKit `set_zoom_level`, CEF/Servo cần API riêng |
| Ctrl+Minus | `ZoomOut` | 🔴 |
| Ctrl+0 | `ZoomReset` | 🔴 |
| F11 | `Fullscreen` | 🟡 GTK có `window.fullscreen()`/`unfullscreen()`, cần cờ trạng thái + ẩn chrome |
| Ctrl+P | `Print` | 🔴 |
| Ctrl+U | `ViewSource` | 🔴 (mở `view-source:` trong tab mới; nhân nào hỗ trợ thì dùng) |
| Ctrl+Shift+Delete | `ClearBrowsingData` | 🔴 cần dialog xác nhận; `clear_history()` đã có một phần |
| Alt+F / F10 | `OpenMenu` | 🟡 popover menu ☰ đã có, cần giữ handle để `popup()` bằng phím |

`ShowSettings` có trong enum (để remap/persist) nhưng **không** bind mặc
định — Chrome cũng không có phím tắt cố định cho Settings.

### 2.4 Bảng lệnh

| Phím | Hành động | Trạng thái |
|---|---|---|
| Ctrl+Shift+P | `CommandPalette` | 🔴 UI palette chưa tồn tại; logic xếp hạng đã xong ở `shadow-core::palette` |

---

## 3. Quy tắc dispatch (registry quyết định, UI thi hành)

`ShortcutRegistry::lookup(context, shortcut) -> Option<ShortcutAction>`:

- `Some(action)` → trình duyệt xử lý, **không** forward xuống trang,
  trả `Propagation::Stop`.
- `None` → để nguyên cho widget/trang: gõ chữ, phím soạn thảo
  (Ctrl+A/C/V/X/Z/Y, Ctrl+←/→/Home/End, Ctrl+Backspace/Delete — cố ý
  không nằm trong registry; `Shortcut::is_text_editing()` để UI kiểm tra
  thêm trước khi chặn một binding do người dùng remap), phím tắt riêng
  của trang web.
- Ngữ cảnh (`FocusContext`): `Chrome` (tab strip/toolbar), `AddressBar`,
  `Page`, `Modal`. Binding theo scope (`AddressBar`/`Page`) thắng binding
  `Global` cùng phím — ví dụ Escape: trong thanh địa chỉ là
  `AddressRestore`, trên trang là `StopLoading`.
- `Modal` (dialog lịch sử/dấu trang/mật khẩu/cài đặt/nhập Chrome, popover
  menu): registry trả `None` cho mọi phím — không để Ctrl+T chạy sau lưng
  dialog modal; Escape/mũi tên trong dialog do GTK tự xử lý. UI xác định
  ngữ cảnh này bằng `window.modal` của dialog đang mở / popover đang hiện,
  hoặc đơn giản hơn: handler toàn cục chỉ gắn trên cửa sổ chính và dialog
  modal tự chặn sự kiện tới cửa sổ chính — nhưng viewport thì không, nên
  vẫn phải truyền context tường minh.
- Popup gợi ý của `EntryCompletion` (thanh địa chỉ): ↑/↓/Enter/Escape do
  GTK xử lý; Escape lần đầu đóng popup, lần hai mới tới `AddressRestore`
  — đúng hành vi Chrome, không cần code riêng nếu không chặn Escape ở
  handler của entry trước khi completion kịp xử lý.
- Chuẩn hoá phím: `Shortcut::from_gdk_name(name, modifiers)` nhận tên
  keyval GDK (`"T"`, `"ISO_Left_Tab"`, `"Left"`, `"F5"`, `"equal"`,
  `"KP_1"`…) và trả về dạng canonical; `Ctrl+=` (`equal`, không Shift) và
  `Ctrl++` (`plus`, có Shift) đều thành `Ctrl+Plus`. Phím không nhận ra
  (phím media, dead key, bấm riêng phím bổ trợ) → `None`, cho qua nguyên vẹn.
- Remap của người dùng: `apply_overrides([("new_tab", "Ctrl+Shift+N"), …])`
  — id hành động ổn định (`ShortcutAction::id()`/`from_id()`), chuỗi rỗng =
  gỡ bind, dòng hỏng bị bỏ qua kèm thông báo lỗi chứ không làm sập app.
  Chỗ lưu đề xuất: bảng settings sẵn có qua `Storage` (key
  `shortcut.<action_id>`), nạp lúc khởi động sau `Settings::load`.
  `bind()` trả về hành động bị chiếm chỗ để UI cài đặt cảnh báo trùng phím;
  `conflicts()` để kiểm tra toàn vẹn.

---

## 4. Thứ tự focus đề xuất

Hiện trạng mục 1.3 khiến bàn phím không tới được tab/toolbar. Đề xuất hai
tầng, đúng kiểu Chrome:

**F6 / Shift+F6** nhảy giữa các *vùng* (pane), theo vòng:
`tab strip → toolbar → thanh địa chỉ → trang → (quay lại tab strip)`.
Trong mỗi vùng, Tab/Shift+Tab (toolbar) hoặc ←/→ (tab strip) di chuyển
giữa các control; Escape từ toolbar/tab strip trả focus về trang.

**Tab order khi Tab liên tục từ đầu cửa sổ:**

1. Tab đang active trong tab strip (chỉ tab active focusable — roving
   tabindex; ←/→/Home/End chuyển tab và focus đi theo, Enter/Space chọn,
   Ctrl+W đóng; nút × không focus riêng).
2. Nút `+` (tab mới), nút menu ☰.
3. Toolbar: ◀ ▶ ⟳/✕ (chỉ nút đang sensitive) ⌂ → thanh địa chỉ →
   bộ chọn nhân → ☆.
4. Trang (viewport DrawingArea / WebView / ô tìm kiếm trang chủ).
5. Status bar và toast: **không** focusable (chỉ đọc qua ATK, mục 5).

Thay đổi UI tương ứng (mục 6.3): bỏ `set_can_focus(false)` ở toolbar +
`engine_combo` + nút chính của tab active; giữ `false` cho nút ×, badge,
title label, status/toast. Vì Tab từ thanh địa chỉ khi đó sẽ sang bộ chọn
nhân thay vì xuống trang như Chrome — chấp nhận được nếu F6 xuống trang
một phím; hoặc đặt `set_focus_chain` trên root box theo đúng thứ tự trên
và để trang đứng ngay sau thanh địa chỉ, bộ chọn nhân + ☆ nằm sau trang
trong chain (vẫn tới được bằng Tab vòng tiếp / Shift+Tab). Khuyến nghị
phương án focus-chain này: giữ thói quen "Ctrl+L → gõ → Tab xuống trang".

CSS: `button:focus` đã có vòng sáng; cần bổ sung `:focus` cho
`.tab-main`, `.combo`, viewport (`.viewport:focus` / DrawingArea) và
`menu-item`, đảm bảo vòng focus nhìn thấy trên nền tối ở mọi control
focusable mới. Không dùng màu làm tín hiệu duy nhất cho tab active/ngủ/lỗi
(badge chữ ⌂/W/S/C/z/! đã là tín hiệu chữ — giữ nguyên, và đưa vào
accessible name, mục 5).

---

## 5. Nhãn accessibility GTK3/ATK

GTK3 qua gtk-rs 0.18: `widget.accessible()` (trait `WidgetExt`) trả
`Option<atk::Object>`; `gtk::atk` được re-export sẵn, không cần thêm crate.
Đặt nhãn bằng `atk::prelude::*` → `set_name()`, `set_description()`,
`set_role()`, `add_relationship(atk::RelationType::LabelledBy, …)`.
Nguyên tắc: **accessible name = hành động + phím tắt** (thay tooltip hiện
tại, tooltip giữ nguyên cho chuột), mô tả bổ sung khi trạng thái động.

| Widget (file) | Role | Accessible name đề xuất | Ghi chú |
|---|---|---|---|
| Nút ◀ `btn_back` (app/mod.rs) | PushButton (mặc định) | "Quay lại (Alt+←)" | Cập nhật `sensitive` đã có; ATK tự báo disabled |
| Nút ▶ `btn_forward` | PushButton | "Tiến tới (Alt+→)" | |
| Nút ⟳ `btn_reload` | PushButton | "Tải lại trang (Ctrl+R)" | |
| Nút ✕ `btn_stop` | PushButton | "Dừng tải trang (Escape)" | Chỉ sensitive khi đang tải |
| Nút ⌂ home | PushButton | "Về trang chủ (Alt+Home)" | |
| Thanh địa chỉ `addr` | Entry (mặc định) | "Thanh địa chỉ và tìm kiếm" | Description: "Nhập địa chỉ hoặc từ khoá, Enter để mở, Alt+Enter mở trong tab mới". Placeholder hiện tại không thay được name |
| Bộ chọn nhân `engine_combo` | ComboBox (mặc định) | "Nhân trình duyệt cho tab hiện tại" | Description giữ nội dung tooltip hiện tại |
| Nút ☆/★ `btn_star` | **ToggleButton** + trạng thái Pressed | "Dấu trang cho trang này (Ctrl+D)" | `sync_chrome()` đã đổi glyph ☆/★ — đổi luôn name/description: "Đã thêm dấu trang"/"Chưa thêm dấu trang", và `notify_state_change` khi đổi. Glyph một mình screen reader đọc thành "black star" vô nghĩa |
| Nút `+` add tab | PushButton | "Tab mới (Ctrl+T)" | Tooltip đã đúng nội dung này |
| Nút ☰ menu | PushButton (GTK tự thêm trạng thái mở popover) | "Menu chính (Alt+F)" | Các `ModelButton` trong popover đã có text thật — thêm phím tắt vào text/description: "Tab mới (Ctrl+T)", "Lịch sử (Ctrl+H)", "Dấu trang (Ctrl+Shift+O)"… |
| Nút chính từng tab `main_btn` (app/tabs.rs) | **PageTab** + Selected khi active | "{tiêu đề} — {URL}, nhân {Servo/WebKitGTK/Chromium/nội bộ}" + ", đang chọn" / ", đang ngủ để tiết kiệm RAM" / ", lỗi tải trang" theo `TabMode` | Cập nhật trong `update_tab_visuals()`/`refresh_tab_chrome()` (chrome.rs) — chỗ đã dựng tooltip cùng nội dung. Badge (⌂/W/S/C/z/!) và title label là trang trí: đặt accessible name rỗng cho chúng để Orca không đọc rời "W" rồi mới tới tên tab; kiểm chứng lại bằng accerciser/Orca khi implement |
| Nút × đóng tab | PushButton | "Đóng tab {tiêu đề} (Ctrl+W)" | Không focusable (mục 4) nhưng vẫn cần name cho điều hướng ATK |
| Viewport Servo/CEF (viewport.rs) | **DocumentWeb** | "Nội dung trang: {tiêu đề}" | DrawingArea trần không có cây ATK của trang — screen reader không đọc được nội dung Servo/CEF; name + description "Trang vẽ bởi nhân …, nội dung chưa hỗ trợ đọc màn hình" là mức trung thực tối đa hiện nay. WebKitGTK có cây ATK thật, không can thiệp |
| Label placeholder viewport | Label | (giữ nguyên text) | Đang tải/lỗi đã có text; gắn `LabelledBy` từ viewport tới label này khi placeholder hiện |
| `status_left` / `status_right` | **Statusbar** | (text hiện tại) | Không focusable; role Statusbar để Orca đọc khi người dùng hỏi, không tự chen |
| Toast (`toast_label` trong Revealer) | **Alert** | (text toast) | Role Alert để thông báo "Đã chép mật khẩu…", "Servo chưa hỗ trợ dừng tải" được đọc lên mà không cần focus |
| Ô tìm kiếm trang chủ (home.rs) | Entry | "Tìm kiếm hoặc nhập địa chỉ" | Tile shortcut: name = "{tiêu đề} — {URL}" (tooltip đã có sẵn dạng này) |
| Dialog (dialogs/*) | Dialog (mặc định) | Tiêu đề dialog đã có qua `make_dialog` | Mỗi `field_label` gắn `LabelledBy`/`set_mnemonic_widget` cho entry/spin/combo đi kèm (cài đặt, nhập Chrome); hàng lịch sử/dấu trang/mật khẩu: name gồm tiêu đề + URL + hành động của nút trong hàng |

Mnemonic (Alt+chữ gạch chân) cho menu/dialog: chỉ thêm khi không đụng
phím tắt toàn cục (Alt+F đã là menu chính, Alt+D thanh địa chỉ, Alt+Home
trang chủ). Trong dialog modal, mnemonic của dialog thắng vì registry
không chạy ở ngữ cảnh Modal.

Kiểm chứng accessibility: chạy với Orca + `accerciser` (cây ATK), và
`GTK_A11Y=atspi` mặc định trên GNOME; test tối thiểu: Tab vòng hết chrome
thấy vòng focus, Orca đọc đúng tên từng nút/tab, toast được đọc, F6 vòng
đủ 4 vùng, Ctrl+T chạy khi đang focus trong trang cả 3 nhân.

---

## 6. Patch đề xuất cho UI (không nằm trong phạm vi tài liệu này)

### 6.1 Nối registry vào dispatch — sửa lỗ hổng 1.2 trước

- `App` giữ `shortcuts: ShortcutRegistry` (khởi tạo
  `chrome_defaults()` + `apply_overrides(...)` từ settings).
- Một hàm dùng chung, ví dụ trong `app/input.rs`:
  `fn dispatch_shortcut(&mut self, context, ev: &gdk::EventKey) -> bool`
  — trích `ctrl/alt/shift/meta` từ `ev.state()` (`CONTROL_MASK`,
  `MOD1_MASK`, `SHIFT_MASK`, `SUPER_MASK|META_MASK`), tên phím từ
  `ev.keyval().name()`, gọi `registry.lookup_gdk(context, name, modifiers)`,
  map `ShortcutAction` → `Action`/hàm sẵn có, trả `true` nếu đã xử lý.
- Gọi hàm này ở **ba** điểm, trước mọi forward:
  1. đầu handler phím của viewport (`viewport.rs`) với context `Page` —
     cần đường gọi ngược vào `App` như `viewport_key` hiện tại;
  2. handler phím gắn thêm lên WebView WebKit (`webkit_engine.rs`) với
     context `Page`;
  3. handler `window` hiện tại (thay match hardcode) với context suy từ
     widget đang focus (`addr.is_focus()` → `AddressBar`, còn lại `Chrome`).
- Handler debug `eprintln!` trên `addr` gỡ bỏ trong cùng patch.

### 6.2 Action mới cần thêm vào `app::Action` (theo thứ tự ưu tiên)

1. `NextTab`/`PrevTab`/`SelectTabIndex(u8)` — chỉ là map sang
   `SelectTab(id)` sẵn có.
2. `ReopenClosedTab` — stack `Vec<(url, title, preference)>` trong `App`,
   đẩy vào ở `close_tab()`, pop ở action này (giới hạn ~25).
3. `AddressOpenNewTab`, `AddressRestore`, `OpenMenu`, `Fullscreen`.
4. `HardReload` — thêm cờ vào `reload_active()`; WebKit:
   `reload_bypass_cache()`, CEF/Servo: kiểm tra helper/worker có lệnh
   tương ứng không, chưa có thì fallback reload thường + toast trung thực.
5. `FindInPage`/`FindNext`/`FindPrev`, `ZoomIn/Out/Reset`, `Print`,
   `ViewSource`, `ClearBrowsingData`, `CommandPalette` (nối
   `shadow-core::palette`), `NewWindow`/`CloseWindow` — tính năng riêng,
   registry đã khai báo sẵn tên để bind không phải sửa core.

### 6.3 Focus + ATK

- Bỏ `set_can_focus(false)` theo mục 4, thêm `set_focus_chain` cho root,
  roving focus cho tab strip (chỉ tab active `can_focus(true)`, cập nhật
  trong `update_tab_visuals()`), handler ←/→/Home/End trên tab strip,
  F6/Shift+F6 vòng vùng.
- Đặt accessible name/role theo bảng mục 5 ngay tại chỗ dựng widget;
  phần động (sao dấu trang, tên tab, trạng thái chọn/ngủ/lỗi) cập nhật
  trong `sync_chrome()`/`update_tab_visuals()` — hai hàm đã là điểm đồng
  bộ chrome duy nhất.
- CSS `:focus` bổ sung cho `.tab-main`, `.combo`, viewport, `.menu-item`.

### 6.4 API của `shortcuts.rs` (đã có, core thuần, không GTK)

```rust
use shadow_core::shortcuts::{
    FocusContext, Modifiers, Shortcut, ShortcutAction, ShortcutRegistry, ShortcutScope,
};

let mut registry = ShortcutRegistry::chrome_defaults();
let errors = registry.apply_overrides([("new_tab", "Ctrl+Shift+N")]); // Vec<String>, rỗng = OK

// Trong handler phím GTK:
let modifiers = Modifiers::new(ctrl, alt, shift, meta);
if let Some(action) = registry.lookup_gdk(FocusContext::Page, &keyval_name, modifiers) {
    // xử lý action, Propagation::Stop
}
// Tooltip/menu: registry.shortcuts_for(ShortcutAction::Reload) -> [Ctrl+R, F5]
// Nhãn tiếng Việt: action.label_vi(); id lưu trữ: action.id()
```

Parse/hiển thị: `Shortcut::parse("ctrl+shift+t")` ⇄ `"Ctrl+Shift+T"`;
lỗi parse có kiểu riêng `ParseError` với thông điệp tiếng Việt.
`Shortcut`/`Binding`/`ShortcutAction` đều derive `Serialize`/`Deserialize`
nếu muốn lưu thẳng JSON thay vì cặp (id, chuỗi).
