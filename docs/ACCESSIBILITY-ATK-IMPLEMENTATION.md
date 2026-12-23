# ShadowBrowser — ATK implementation plan cho `chrome.rs` (Agent AW)

Trạng thái: **tài liệu triển khai, chưa sửa code.** Phạm vi cố ý hẹp để không
đụng agent AQ đang sửa sidebar width trong cùng file:

- File code duy nhất được sửa khi implement:
  `crates/shadowbrowser/src/ui/app/chrome.rs`.
- **Không** chạm `apply_sidebar_prefs()` (khoảng dòng 776, width/visibility
  của sidebar — phần của AQ), không đổi layout, không đổi CSS.
- Tài liệu này bổ sung cho `docs/ACCESSIBILITY-SHORTCUTS.md` (phím tắt +
  focus vùng F6 + bảng nhãn toàn UI). Ở đây chỉ chốt phần làm được ngay
  trong `chrome.rs`: accessible name/role/state cho tab, badge, toolbar,
  split, status bar, menu ngữ cảnh tab; và thứ tự focus đề xuất dưới dạng
  code comment để dán vào file.

## 1. Hiện trạng đã kiểm chứng trong `chrome.rs` (22/12/2026)

- Chưa có một lần gọi `.accessible()` nào trong `chrome.rs` (grep toàn file:
  0 kết quả). Mọi thông tin cho người dùng hiện chỉ nằm ở tooltip
  (`paint_tab()` dòng ~220, `sync_chrome()` dòng ~803) — tooltip không phải
  accessible name, Orca sẽ đọc glyph (◀ ▶ ⟳ ☆ W/S/C/z) hoặc không đọc gì.
- Điểm đồng bộ duy nhất đã có sẵn, đúng chỗ cần gắn ATK:
  - `paint_tab(tab, is_active, pinned, in_split)` — vẽ badge/title/tooltip
    từng tab; được gọi từ `update_tab_visuals()` và `refresh_tab_chrome()`.
  - `sync_chrome()` — sensitivity của back/forward/reload/stop (dòng
    ~840–843), glyph ☆/★ của `btn_star` (~857), `engine_combo` (~881),
    `status_left`/`status_right` (~917/~936).
  - `sync_split_chrome()` (dòng ~348) — tooltip/label nút split + hai nút
    pane header (●/○ + tiêu đề).
  - `show_tab_context_menu()` (dòng ~396) — menu chuột phải của tab, dựng
    mới mỗi lần mở.
  - `render_sidebar_rows()` (dòng ~687) — label section/group của sidebar
    dọc (chỉ nhãn, không liên quan width).
- `TabUi` (định nghĩa ở `mod.rs`) **không giữ handle** nút chính/nút đóng
  của tab — chỉ có `tab_root: gtk::Box`, `tab_title: gtk::Label`,
  `tab_badge: gtk::Label`. Nút chính (class `tab-main`) và nút × (class
  `tab-close`) là con trực tiếp của `tab_root` (dựng ở `tabs.rs`), nên
  `chrome.rs` phải tìm chúng qua `tab_root.children()` + style class —
  đúng mẫu `ensure_tab_context_menu()` đã dùng để duyệt con của `tab_root`.
- Widget toolbar là field của `App` nên `chrome.rs` với tới được:
  `btn_back`, `btn_forward`, `btn_reload`, `btn_stop`, `btn_star`,
  `engine_combo`, `addr`, `status_left`, `status_right`,
  `btn_split_toggle`, `btn_sidebar_toggle`, `split_primary_btn`,
  `split_secondary_btn`. Ngược lại nút home ⌂, nút menu ☰, nút `+` tab mới
  là biến local trong `build_ui` (`mod.rs`) — **ngoài tầm `chrome.rs`**,
  cần patch riêng ở `mod.rs` (đã có trong bảng mục 5 của
  `ACCESSIBILITY-SHORTCUTS.md`), không giả vờ làm được ở đây.
- `set_can_focus(false)` hiện nằm ở `mod.rs`/`tabs.rs` cho gần như mọi nút
  chrome và nút tab. `chrome.rs` không sửa được các dòng đó, nhưng ghi đè
  được tại runtime trong `paint_tab()`/`sync_chrome()` (mục 4) — coi là
  bước đệm; cách sạch lâu dài vẫn là bỏ `set_can_focus(false)` ở nơi dựng
  widget khi có patch `mod.rs`/`tabs.rs` riêng.
- API đã kiểm chứng với bản đang dùng (gtk 0.18.2, atk 0.18.2 trong
  `~/.cargo/registry`): `gtk::atk` được re-export sẵn (`pub use atk` trong
  gtk), không thêm dependency. `widget.accessible() -> Option<atk::Object>`
  (trait `WidgetExt`, đã có qua `gtk::prelude::*`); trên `atk::Object` có
  `set_name()`, `set_description()`, `set_role()`,
  `notify_state_change(state, bool)`, `add_relationship(...)` và getter
  `name()`/`description()`/`role()` để so sánh trước khi ghi. Role cần dùng
  đều tồn tại: `PageTab`, `PushButton`, `ToggleButton`, `Statusbar`;
  state: `Selected`, `Pressed`, `Busy`.

## 2. Helper dùng chung (đặt đầu `chrome.rs`, sau `badge_for`)

```rust
use gtk::atk;
use gtk::atk::prelude::*; // ObjectExt: set_name/set_role/notify_state_change

/// Ghi accessible name/description/role, chỉ ghi khi thật sự đổi để
/// paint_tab/sync_chrome (gọi rất thường) không spam sự kiện ATK.
fn set_a11y(
    widget: &impl IsA<gtk::Widget>,
    name: &str,
    description: Option<&str>,
    role: Option<atk::Role>,
) {
    let Some(acc) = widget.accessible() else { return };
    if acc.name().as_deref() != Some(name) {
        acc.set_name(name);
    }
    if let Some(desc) = description {
        if acc.description().as_deref() != Some(desc) {
            acc.set_description(desc);
        }
    }
    if let Some(role) = role {
        if acc.role() != role {
            acc.set_role(role);
        }
    }
}

/// Báo state ATK (Selected/Pressed/Busy). Chỉ gọi khi giá trị đổi —
/// caller tự so với trạng thái trước (vd glyph ☆/★, class "active").
fn set_a11y_state(widget: &impl IsA<gtk::Widget>, state: atk::State, on: bool) {
    if let Some(acc) = widget.accessible() {
        acc.notify_state_change(state, on);
    }
}

/// Nút con của tab_root theo style class ("tab-main" / "tab-close").
/// TabUi không giữ handle hai nút này; class là hợp đồng với tabs.rs.
fn tab_child_button(tab: &TabUi, class: &str) -> Option<gtk::Button> {
    tab.tab_root
        .children()
        .into_iter()
        .find(|w| w.style_context().has_class(class))
        .and_downcast::<gtk::Button>()
}
```

Lưu ý: `and_downcast` cần `gtk::glib::Cast` — `chrome.rs` đã
`use gtk::glib::Cast;` sẵn. Nếu helper này làm clippy kêu về
`impl IsA` + generic, đổi tham số thành `&gtk::Widget` và gọi với
`widget.upcast_ref()` cũng được; giữ một kiểu thống nhất trong file.

Nguyên tắc đặt tên (thống nhất với `ACCESSIBILITY-SHORTCUTS.md` mục 5):
**accessible name = hành động/trạng thái + phím tắt nếu có**, tiếng Việt,
không chứa glyph trang trí (◀ ☆ 📌 ◫ ●) vì screen reader đọc glyph thành
tên ký tự Unicode vô nghĩa. Tooltip giữ nguyên cho chuột.

## 3. Bảng name/role/state theo widget — và điểm cập nhật trong `chrome.rs`

### 3.1 Tab + badge (trong `paint_tab()`, dòng ~220)

`paint_tab` đã có đủ `is_active`, `pinned`, `in_split`, `tab.mode`,
`tab.active_engine`, `tab.title`, `tab.url`, `tab.loading` — không cần
thêm dữ liệu. Tên tab dựng từ cùng nguồn với `tab_tooltip()` để hai kênh
không lệch nhau.

| Widget | Role | Accessible name | Description / state |
|---|---|---|---|
| Nút chính tab (`tab-main`, tìm qua `tab_child_button`) | `PageTab` | `"{tiêu đề} — {display_url(url)}"` + hậu tố trạng thái: `", đang chọn"` nếu active; `", đang ngủ để tiết kiệm RAM"` nếu `TabMode::Asleep`; `", lỗi tải trang"` nếu `Failed`; `", đang tải"` nếu `Loading`; `", đã ghim"` nếu pinned; `", trong split hai pane"` nếu in_split. Tiêu đề rỗng → `"Tab mới"` (hoặc `"Tab đang ngủ"` khi Asleep, khớp `base_title` hiện tại) | Description = nguyên văn `tab_tooltip(...)` đã dựng cho tooltip (nhân + RAM + ghim/split). State `Selected` = `is_active`; `Busy` = `tab.loading` |
| Badge nhân (`tab.tab_badge`, Label chữ ⌂/…/W/S/C/z/!) | giữ mặc định (Label) | **rỗng** (`""`) — badge là trang trí, thông tin nhân đã nằm trong name/description của tab; để Orca không đọc rời "W" trước tên tab | Không description. Tooltip badge giữ nguyên cho chuột |
| Title label (`tab.tab_title`) | giữ mặc định | **rỗng** — tiêu đề đã nằm trong name của nút tab; tránh đọc trùng hai lần (kể cả tiền tố 📌/◫ mà `paint_tab` đang ghép vào text) | — |
| Nút đóng tab (`tab-close`, chữ ×) | `PushButton` (mặc định, vẫn set tường minh) | `"Đóng tab {tiêu đề}"` (tiêu đề rỗng → `"Đóng tab mới"`) | Không focusable (mục 4) nhưng vẫn có name cho điều hướng ATK theo cây |

Điểm cần kiểm chứng khi implement: đặt name rỗng cho Label có thật sự
khiến Orca bỏ qua badge/title không (một số bản ATK vẫn fallback về text
của label). Test bằng accerciser/Orca; nếu vẫn bị đọc rời, phương án dự
phòng là cho badge name có nghĩa (`"Nhân WebKitGTK"`, `"Tab đang ngủ"`,
`"Lỗi tải trang"` theo `badge_for`) thay vì rỗng — vẫn tốt hơn glyph trần.
Không tự khẳng định hành vi này khi chưa test trên máy thật.

`Selected`/`Busy` chỉ `notify_state_change` khi đổi: so với class
`active` cũ trên `tab_root` trước khi `paint_tab` ghi đè (đọc
`root_ctx.has_class("active")` ở đầu hàm), hoặc đơn giản là luôn notify
trong `paint_tab` nhưng chấp nhận sự kiện thừa mỗi lần repaint — khuyến
nghị cách so class, rẻ và đúng.

### 3.2 Toolbar + thanh địa chỉ (trong `sync_chrome()`, dòng ~803)

Tên tĩnh đặt qua `set_a11y` ngay trong `sync_chrome` (helper tự bỏ qua
khi không đổi nên gọi mỗi lần sync là an toàn):

| Widget | Role | Accessible name | Ghi chú |
|---|---|---|---|
| `btn_back` (◀) | `PushButton` | `"Quay lại (Alt+Mũi tên trái)"` | Sensitivity đã set ở ~840; ATK tự báo disabled, không cần state riêng |
| `btn_forward` (▶) | `PushButton` | `"Tiến tới (Alt+Mũi tên phải)"` | idem |
| `btn_reload` (⟳) | `PushButton` | `"Tải lại trang (Ctrl+R)"` | |
| `btn_stop` (✕) | `PushButton` | `"Dừng tải trang"` | Chỉ sensitive khi đang tải (~843). Không ghi "(Escape)" vào name cho tới khi Escape→Stop thật sự được nối (xem `ACCESSIBILITY-SHORTCUTS.md` mục 2.3, đang 🟡) — name không được hứa phím chưa chạy |
| `addr` (Entry) | mặc định (Entry) | `"Thanh địa chỉ và tìm kiếm"` | Description: `"Nhập địa chỉ hoặc từ khoá, Enter để mở"`. Placeholder không thay được name |
| `engine_combo` | mặc định (ComboBox) | `"Nhân trình duyệt cho tab hiện tại"` | Description giữ nguyên nội dung tooltip hiện tại của combo |
| `btn_star` (☆/★) | `ToggleButton` | `"Dấu trang cho trang này"` | Description động theo `starred` (~857): `"Đã thêm dấu trang"` / `"Chưa thêm dấu trang"`; state `Pressed` = `starred`, chỉ notify khi glyph đổi (so label cũ trước khi `set_label`). Không ghi "(Ctrl+D)" cho tới khi phím được nối thật |
| `btn_sidebar_toggle` (▤, headerbar) | `ToggleButton` | `"Tab dọc"` | Description động: `"Đang bật tab dọc"` / `"Đang tắt tab dọc"` theo `self.vertical_tabs`; state `Pressed` = `vertical_tabs`. Field có sẵn trong `App` nên làm được trong `chrome.rs` dù nút dựng ở `mod.rs` |

### 3.3 Split (trong `sync_split_chrome()`, dòng ~348)

| Widget | Role | Accessible name | State/description |
|---|---|---|---|
| `btn_split_toggle` (◫) | `ToggleButton` | `"Chia đôi màn hình (Ctrl+Alt+S)"` | `Pressed` = split đang mở; description đổi theo hai tooltip hiện tại của hàm này. Ctrl+Alt+S đã chạy thật (tooltip hiện tại đã ghi) nên được đưa vào name |
| `split_primary_btn` / `split_secondary_btn` (pane header ●/○) | `PushButton` | `"Pane trái: {tiêu đề}"` / `"Pane phải: {tiêu đề}"` + `", đang focus"` khi là tab active | Bỏ glyph ●/○/◫ khỏi name; label hiển thị giữ nguyên. Cập nhật cùng chỗ hàm đang `set_label` |

### 3.4 Status bar (cuối `sync_chrome()`, dòng ~917/~936)

| Widget | Role | Name |
|---|---|---|
| `status_left`, `status_right` | `Statusbar` | Không set name riêng — text của Label là nội dung; chỉ set role một lần qua `set_a11y(&label, &text_hiện_tại, None, Some(atk::Role::Statusbar))` hoặc helper role-only. Không focusable, không tự chen vào luồng đọc; Orca đọc khi người dùng điều hướng tới |

Toast (`toast_label`, role `Alert`) nằm ngoài `chrome.rs` (hàm `toast()`
ở module khác) — không thuộc phạm vi này, đã ghi ở
`ACCESSIBILITY-SHORTCUTS.md` mục 5.

### 3.5 Menu ngữ cảnh tab (`show_tab_context_menu()`, dòng ~396)

`gtk::MenuItem::with_label` đã có text thật nên role/name mặc định dùng
được; chỉ cần vá các chỗ label chứa ký tự trang trí hoặc trạng thái ẩn:

- Dòng header (insensitive, chứa 📌 + RAM): set name bỏ 📌, giữ
  `"{tiêu đề} — {ram_note}"` như label hiện tại trừ glyph.
- Mục split `"◫ …"`: name bỏ `◫` (`"Chia đôi với tab đang mở
  (Ctrl+Alt+S)"`, `"Tập trung pane này"`, `"Đóng split (giữ cả hai tab)"`).
- Submenu "Đổi nhân": label đang dùng `✓ `/khoảng trắng để đánh dấu
  preference hiện tại — set name `"Đổi nhân sang {pref}"` +
  description `"Đang dùng"` cho mục đang chọn, để trạng thái không chỉ
  nằm ở dấu ✓. Mục insensitive (chưa sẵn sàng / đang là preference) giữ
  nguyên sensitivity, ATK tự báo disabled.
- Các mục còn lại ("Nhân bản tab", "Ghim tab"/"Bỏ ghim tab", "Sao chép
  URL", "Đóng tab khác (n, giữ tab ghim)", …) giữ nguyên label làm name.

Menu dựng mới mỗi lần popup nên set name ngay trong closure `add(...)`
hiện có (thêm tham số name tùy chọn) hoặc set sau khi tạo item — không
cần state, không cần dọn dẹp.

### 3.6 Sidebar section/group label (`render_sidebar_rows()`, dòng ~687)

Chỉ nhãn, **không đụng width/container** (phần AQ):

- Label section (`"{kind} · {count}"`): text đã rõ, giữ nguyên.
- Label group header: text markup chứa `▸/▾`, chấm màu `●`, hậu tố
  `" · đang mở"` — set accessible name dạng chữ thuần:
  `"Nhóm {name}, {tab_count} tab"` + `", đang thu gọn"`/`", đang mở rộng"`
  theo `collapsed` + `", chứa tab đang mở"` nếu `has_active`. Màu nhóm
  không đưa vào name (màu không phải thông tin duy nhất; tên nhóm đã đủ).

## 4. Thứ tự focus đề xuất + code comment để dán vào `chrome.rs`

Hiện trạng: toolbar/tab/combo đều `set_can_focus(false)` (ở
`mod.rs`/`tabs.rs`), chỉ `addr`, nút `+`, menu ☰, trang là focusable —
bàn phím không tới được tab/toolbar (chi tiết:
`ACCESSIBILITY-SHORTCUTS.md` mục 1.3/4). Trong phạm vi chỉ sửa
`chrome.rs`, làm được hai việc tại runtime:

1. **Roving focus cho tab strip** trong `paint_tab()`:
   `tab_child_button(tab, "tab-main").set_can_focus(is_active)` — chỉ tab
   active nhận Tab focus; nút × giữ `can_focus(false)` vĩnh viễn.
   Chuyển tab bằng Ctrl+Tab/Ctrl+1..9 (registry phím tắt) hoặc click;
   ←/→ trong tab strip cần handler phím riêng (ngoài phạm vi file này,
   thuộc patch input). Lưu ý cạnh: nếu focus đang ở nút tab sắp thành
   inactive (vd đóng tab bằng Ctrl+W khi đang focus tab đó), GTK sẽ trả
   focus về cửa sổ — sau khi chọn tab mới, nếu focus bị mất thì
   `grab_focus()` vào nút tab active mới. Chỉ grab khi focus thật sự mất,
   không cướp focus khỏi thanh địa chỉ/trang.
2. **Bật focus cho toolbar** một lần trong `sync_chrome()` (helper tự
   kiểm tra, hoặc cờ `Once`-style bằng cách so `can_focus()`):
   `btn_back/btn_forward/btn_reload/btn_stop/btn_star/engine_combo/
   btn_split_toggle/btn_sidebar_toggle.set_can_focus(true)`.
   Nút insensitive tự bị Tab bỏ qua. Đây là ghi đè runtime lên
   `set_can_focus(false)` của `mod.rs` — ghi rõ trong comment là bước đệm
   chờ patch `mod.rs` bỏ dòng gốc, để người sau không tưởng hai nơi mâu
   thuẫn là lỗi.

Thứ tự Tab kỳ vọng sau hai việc trên (theo thứ tự pack hiện tại trong
`mod.rs`: headerbar → toolbar → trang; chưa có `set_focus_chain`):

```text
1. Headerbar: btn_sidebar_toggle → btn_split_toggle → tab active (roving)
              → nút + tab mới → menu ☰        (nút +/☰ focusable sẵn ở mod.rs)
2. Toolbar:   back → forward → reload → stop (chỉ nút sensitive)
              → home ⌂ (cần patch mod.rs mới focusable) → addr
              → engine_combo → btn_star
3. Split pane header (chỉ khi split mở): pane trái → pane phải
4. Trang:     viewport / WebView / ô tìm kiếm trang chủ
5. Status bar + toast: không bao giờ focusable (chỉ đọc qua ATK)
```

Đánh đổi đã biết: Tab từ `addr` sẽ sang `engine_combo` thay vì xuống
trang như Chrome. Chấp nhận ở bước này; bản đẹp (focus-chain đặt trang
ngay sau `addr`, combo/star sau trang + F6 nhảy vùng) cần
`set_focus_chain` trên root box ở `mod.rs` — đã đề xuất ở
`ACCESSIBILITY-SHORTCUTS.md` mục 4, không làm trong `chrome.rs`.

Code comment dán nguyên văn lên đầu `sync_chrome()` (hoặc đầu file, dưới
doc comment hiện tại) khi implement:

```rust
// Accessibility (ATK) + focus order — xem docs/ACCESSIBILITY-ATK-IMPLEMENTATION.md
//
// Accessible name/role/state được ghi tại đúng điểm đồng bộ chrome:
//   paint_tab()        -> tab (PageTab + Selected/Busy), badge/title rỗng
//                         (trang trí), nút đóng tab có name riêng;
//   sync_chrome()      -> toolbar, addr, engine_combo, btn_star
//                         (ToggleButton + Pressed), status bar (Statusbar);
//   sync_split_chrome()-> split toggle (ToggleButton + Pressed), pane header;
//   show_tab_context_menu() / render_sidebar_rows() -> name bỏ glyph trang trí.
// Tooltip giữ cho chuột; name không chứa glyph (◀ ☆ 📌 ◫ ●) và không hứa
// phím tắt chưa nối thật.
//
// Focus order kỳ vọng (Tab từ đầu cửa sổ, theo thứ tự pack ở mod.rs):
//   headerbar (sidebar toggle -> split toggle -> tab active [roving]
//              -> tab mới -> menu)
//   -> toolbar (back -> forward -> reload -> stop -> home -> addr
//               -> engine_combo -> star; nút insensitive tự bị bỏ qua)
//   -> pane header split (nếu mở) -> trang.
// Status bar/toast không focusable. Roving focus + bật can_focus cho
// toolbar được ghi đè tại runtime ở đây/paint_tab vì set_can_focus(false)
// gốc nằm ở mod.rs/tabs.rs — bỏ ghi đè khi hai file đó được patch riêng.
// F6 nhảy vùng + focus-chain (trang ngay sau addr) thuộc patch mod.rs,
// xem docs/ACCESSIBILITY-SHORTCUTS.md mục 4.
```

## 5. Thứ tự implement gợi ý (mỗi bước build được độc lập)

1. Helper `set_a11y`/`set_a11y_state`/`tab_child_button` + comment mục 4.
2. `paint_tab()`: name/role/state cho tab, badge/title rỗng, nút đóng,
   roving `set_can_focus(is_active)`.
3. `sync_chrome()`: toolbar/addr/combo/star/sidebar-toggle + status bar
   role + bật `can_focus` toolbar.
4. `sync_split_chrome()`: split toggle + pane header.
5. Menu ngữ cảnh + sidebar group label (name bỏ glyph).
6. Test tay mục 6, chỉnh name rỗng của badge/title nếu Orca vẫn đọc rời.

Không bước nào chạm `apply_sidebar_prefs()`/width, layout hay CSS. Nếu
vòng focus `button:focus` trong CSS chưa hiện trên `.tab-main`/`.combo`
thì đó là patch style riêng, ghi nhận chứ không sửa lấn trong vòng này.

## 6. Kiểm chứng

- `cargo check -p shadowbrowser` và `cargo test -p shadowbrowser` (test
  hiện có trong `chrome.rs`: `close_victims`, `ram_note`, `tab_tooltip`,
  `workspace_from_tabs` — không test nào phụ thuộc ATK; helper thuần
  GTK nên không thêm unit test, trừ khi tách hàm dựng tên tab thành hàm
  thuần `tab_a11y_name(...)` thì thêm test cho hậu tố trạng thái — khuyến
  nghị tách, rẻ và khóa được định dạng tên).
- Chạy app với Orca + accerciser (cây ATK): Tab vòng hết chrome thấy
  vòng focus và thứ tự đúng mục 4; Orca đọc đúng tên từng nút/tab, không
  đọc glyph rời; tab active báo "selected", sao báo pressed/unpressed,
  split toggle báo pressed khi mở; badge/title không bị đọc trùng.
- Bàn phím thuần: Tab tới được tab active + mọi nút toolbar sensitive;
  Shift+Tab ngược lại không kẹt; đóng tab đang focus không làm mất focus
  xuống hư không; Ctrl+L vẫn focus + chọn hết thanh địa chỉ
  (`focus_address()` không đổi).
- Chuột: tooltip/click/context menu/middle-click đóng tab không đổi hành
  vi; sidebar dọc mở/đóng và width không đổi (xác nhận không đụng phần AQ).

## 7. Ngoài phạm vi (ghi để không ai tưởng đã xong)

- Nút home ⌂, menu ☰, nút `+`, tile/ô tìm kiếm trang chủ, dialog, toast
  `Alert`, viewport `DocumentWeb`: widget dựng ở `mod.rs`/`home.rs`/
  `dialogs/*`/`viewport.rs` — bảng nhãn đã có ở
  `ACCESSIBILITY-SHORTCUTS.md` mục 5.
- F6/Shift+F6 nhảy vùng, ←/→ trong tab strip, `set_focus_chain`, bỏ
  `set_can_focus(false)` gốc ở `mod.rs`/`tabs.rs`, CSS `:focus` cho
  `.tab-main`/`.combo`/viewport.
- Nối phím tắt còn thiếu (Ctrl+D, Escape→Stop, Ctrl+Tab…) để name được
  phép ghi thêm phím — registry ở `shadow-core::shortcuts`, xem
  `ACCESSIBILITY-SHORTCUTS.md` mục 6.
