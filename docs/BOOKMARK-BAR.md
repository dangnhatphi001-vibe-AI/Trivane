# Bookmark bar (thanh dấu trang) — widget + cách nối

Trạng thái: **widget xong, bước 1 mục 3 đã xong, chưa nối vào app**
(agent BG tạo `crates/shadowbrowser/src/ui/bookmark_bar.rs` + tài liệu
này; `pub mod bookmark_bar;` đã có ở `ui/mod.rs:4` nên widget đã biên
dịch cùng crate — agent BL kiểm chứng 22/12/2026:
`cargo test -p shadowbrowser bookmark_bar` **13/13 pass**). BL **không
wiring bước 2–3** vì chúng bắt buộc sửa `ui/app/mod.rs` + `ui/app/tabs.rs`,
đúng file agent BJ đang sửa song song — tránh xung đột theo lệnh
coordinator. API widget đã đủ cho việc nối, không cần sửa
`bookmark_bar.rs`. Coordinator nối theo mục 3 (patch đã đối chiếu anchor
thật ngày 22/12/2026) sau khi BJ xong, mỗi bước build + screenshot như
luật UI hiện hành.

## 1. Widget làm gì

Thanh ngang kiểu Chrome đặt dưới toolbar, dữ liệu từ storage
(`Storage::list_bookmarks(None)`):

- **Dấu trang gốc** (`folder = ""`, tức bấm ☆/Ctrl+D) thành nút
  favicon-chữ-cái + tiêu đề (ellipsize 24 ký tự), tooltip tiêu đề + URL.
- **Thư mục** thành nút `📁 Tên` mở menu; thư mục lồng nhau thành submenu
  đệ quy. Đầu menu thư mục có **“Mở tất cả (N dấu trang)”** khi N ≥ 2,
  trần 25 tab/lần (`MAX_OPEN_ALL`), nhãn nói rõ khi bị cắt.
- **Overflow `»`** ở cuối phải: mục không vừa chiều rộng hiện tại chuyển
  vào menu `»` theo đúng thứ tự; thư mục tràn vẫn giữ submenu. Kéo cửa
  sổ rộng ra thì mục tự quay lại thanh — chỉ bật/tắt visibility, không
  dựng lại widget. Chiều rộng nút `»` chỉ bị trừ khi thật sự có mục tràn.
- **Chuột**: click trái mở tab hiện tại; click giữa hoặc Ctrl+click mở
  tab mới; click phải dấu trang mở menu Mở / Mở tab mới / Chép liên kết
  / Bỏ dấu trang.
- **Rỗng**: hiện gợi ý mờ “Chưa có dấu trang — bấm ☆ … (Ctrl+D) để thêm”
  thay vì thanh trống khó hiểu.
- **Bàn phím/a11y**: nút focus được (focus ring sẵn có), accessible
  name/description tiếng Việt cho nút dấu trang/thư mục/`»`.
- **Theme**: mượn class `toolbar`/`tool-btn`/`muted` đã có cả bản tối +
  sáng (`docs/theme-proposal.css`); CSS local trong module (tiền tố
  `sbb-`, priority +5, dưới light +20 và no-motion +30) **chỉ chỉnh
  layout**, không đặt màu chữ/nền — thanh tự theo theme, không cần sửa
  `style.rs`.

### Luật chiếu dữ liệu (`bar_model`, thuần)

Storage không có cột vị trí trên thanh hay cờ “thuộc thanh”, nên chiếu
theo luật cố định, test được:

1. **Giữ thứ tự đầu vào** (`list_bookmarks` = mới nhất trước). Vừa bấm ☆
   là dấu trang nằm trái nhất, không bao giờ sinh ra đã bị giấu trong
   `»`. Thư mục đứng tại vị trí hậu duệ mới nhất của nó; trong menu cũng
   vậy. (Trang quản lý dấu trang vẫn giữ cây alphabet — thanh là dải
   “gần đây”, quản lý là thư mục tra cứu.)
2. **Bóc gốc thanh của Chrome**: segment đầu `Bookmarks bar` /
   `Thanh dấu trang` (so khớp bỏ dấu + thường hoá, danh sách
   `BAR_ROOT_ALIASES`) bị gỡ, vì import Chrome lưu
   `folder = "Thanh dấu trang/Tài liệu"` — thanh hiện `Tài liệu` là thư
   mục cấp 1, không hiện một thư mục gốc khổng lồ. Gốc khác (`Other`,
   `Synced`, thư mục người dùng) giữ thành nút thư mục. Segment trùng
   tên ở cấp lồng trong **không** bị bóc.
3. **Chỉ `http(s)`** không chứa khoảng trắng/ký tự điều khiển mới thành
   nút bấm; `javascript:`/`data:`/`file:` (chỉ có thể lọt qua DB sửa
   tay, import đã lọc) bị đếm vào `skipped_unsafe` và bỏ. Trùng URL tuyệt
   đối gộp về dòng mới nhất (`duplicates`).
4. **Trần dựng widget**: tối đa 160 nút gốc (`MAX_ROOT_ITEMS`) và 120
   dòng/menu (`MAX_MENU_ITEMS`), thư mục sâu quá 16 cấp (`MAX_FOLDER_DEPTH`)
   bị làm phẳng vào cấp 16 — import Chrome cho phép 50 000 dòng,
   không được dựng 50 000 widget. Phần bị cắt đếm rõ trong menu `»`
   (“… và N mục nữa”) kèm lối “Quản lý dấu trang…”.

### Luật overflow (`overflow_split`, thuần)

`overflow_split(widths, available, gap, overflow_width, force)` trả số
mục đầu tiên ở lại thanh: vừa khít thì ở lại hết và không trừ chỗ cho
`»`; tràn dù 1px thì trừ `overflow_width + gap` trước rồi lấy tiền tố
dài nhất vừa ngân sách. Mục rộng hơn ngân sách còn lại thì tràn luôn,
kể cả mục đầu — thanh không bao giờ cắt đôi một nút. `force = true` khi
có mục bị trần dựng cắt, để `»` luôn hiện làm lối vào quản lý.
Widget đo `preferred_width` thật của từng nút (kẹp 40–232px), bọc
`items_box` trong `ScrolledWindow` policy Never/Never +
`propagate_natural_width(false)` như tab strip, nên natural width của
160 nút không ép cửa sổ rộng ra; re-split chạy ở idle sau
`size-allocate`, gộp bão resize thành một lần.

## 2. API

```rust
use crate::ui::bookmark_bar::{BookmarkBar, BookmarkBarAction};

let bar = BookmarkBar::new(|action| { /* map sang app::Action, mục 3 */ });
root.pack_start(bar.widget(), false, false, 0); // dưới toolbar
bar.refresh(&storage)?;                          // đọc list_bookmarks(None)
bar.set_bookmarks(&bookmarks);                   // hoặc đưa slice sẵn có
bar.set_bar_visible(false);                      // Ctrl+Shift+B / settings
bar.visible_count(); bar.overflow_count(); bar.is_empty();
```

`BookmarkBar` clone rẻ (handle GTK + `Rc`), app giữ một field.
Widget tự sở hữu visibility của nó và mọi con (`no_show_all`), nên
`window.show_all()` trong `build_ui` không làm hiện lại mục đã tràn
hay thanh đã tắt.

Action phát ra (widget **không** phụ thuộc `ui::app::App`):

| `BookmarkBarAction` | Coordinator map sang |
|---|---|
| `Open { url, new_tab }` | `Action::OpenUrl { url, new_tab }` |
| `OpenAll { urls }` (≤ 25) | mở tab mới cho từng URL (tab cuối active, như Chrome) |
| `ShowAll` | `Action::ShowBookmarks` |
| `Delete { id }` | `with_app(.., \|app\| { app.delete_bookmark(id); app.toast("Đã bỏ dấu trang") })` — refresh thanh nằm trong `delete_bookmark` (mục 3.3) |

## 3. Cách nối (coordinator làm sau khi BJ xong `ui/app/mod.rs`)

Anchor dưới đây đối chiếu code thật 22/12/2026 (số dòng có thể trôi sau
khi BJ merge — bám tên hàm/biến).

1. ✅ **Đã xong**: `crates/shadowbrowser/src/ui/mod.rs:4` đã có
   `pub mod bookmark_bar;`
2. `ui/app/mod.rs` — cách ít chạm nhất là field `Option`, tạo bar trong
   `build_ui` nơi đã có `weak` (`self.me`, dòng ~803):
   - import cạnh `use super::dialogs;` (~44):
     `use super::bookmark_bar::{BookmarkBar, BookmarkBarAction};`
   - field trong `struct App` (sau `vertical_tabs`, ~480):
     `pub(super) bookmark_bar: Option<BookmarkBar>,` và khởi tạo
     `bookmark_bar: None,` trong `Ok(Self { … })` của `App::new` (~736).
   - helper cạnh `delete_bookmark` (~2256):
     ```rust
     pub(super) fn refresh_bookmark_bar(&mut self) {
         if let Some(bar) = &self.bookmark_bar {
             let _ = bar.refresh(&self.storage);
         }
     }
     ```
   - trong `build_ui`, tại chỗ lắp `root` (~1170, hiện là
     `root.pack_start(&toolbar, …)` rồi `root.pack_start(&content_row, …)`),
     chèn giữa hai dòng đó:
     ```rust
     let bar = {
         let w = weak.clone();
         BookmarkBar::new(move |action| match action {
             BookmarkBarAction::Open { url, new_tab } => {
                 send(&w, Action::OpenUrl { url, new_tab })
             }
             BookmarkBarAction::OpenAll { urls } => {
                 for url in urls {
                     send(&w, Action::OpenUrl { url, new_tab: true });
                 }
             }
             BookmarkBarAction::ShowAll => send(&w, Action::ShowBookmarks),
             BookmarkBarAction::Delete { id } => {
                 with_app(&w, |app| {
                     app.delete_bookmark(id);
                     app.toast("Đã bỏ dấu trang");
                 });
             }
         })
     };
     root.pack_start(bar.widget(), false, false, 0);
     self.bookmark_bar = Some(bar);
     self.refresh_bookmark_bar();
     ```
     Ghi chú: `send`/`with_app` (mod.rs ~561/572) dùng `try_borrow_mut`
     nên callback không panic khi `App` đang bị mượn; `OpenAll` mở từng
     tab qua `action_open_url(new_tab=true)` → `open_new_tab(url, true)`
     (tabs.rs ~702) nên tab cuối active như Chrome; `Delete` không có
     biến thể `Action` tương ứng nên đi qua `with_app` +
     `App::delete_bookmark` (đã có `refresh_home_pages` + `sync_chrome`,
     và refresh thanh ở bước 3 dưới đây).
3. Refresh ở đúng các điểm dữ liệu đổi, không poll — mỗi chỗ thêm một
   dòng `self.refresh_bookmark_bar();`:
   - `tabs.rs::toggle_bookmark` (~1751) cạnh `self.refresh_home_pages();`
     cuối hàm (~1787);
   - `App::delete_bookmark` (mod.rs ~2256) — dialog quản lý xoá và nút
     “Bỏ dấu trang” trên thanh đều đi qua đây;
   - `tabs.rs::handle_import_complete` (~1863), nhánh `Ok(report)`.
4. Tuỳ chọn, tách patch riêng: phím **Ctrl+Shift+B** + setting
   `show_bookmark_bar` (mặc định bật; tắt thì `set_bar_visible(false)`),
   mục menu ⋮ “Hiện thanh dấu trang” có dấu ✓ như theme. Widget đã sẵn
   `set_bar_visible`, chưa có setting/shortcut trong shadow-core.

Kiểm chứng khi nối: `cargo test -p shadowbrowser bookmark_bar` (13 test
thuần, không cần display), build app, screenshot 3 trạng thái — rỗng /
có thư mục lồng nhau / cửa sổ hẹp tới mức hiện `»` rồi kéo rộng lại —
cả theme tối và sáng.

## 4. Giới hạn đã biết / việc sau

- **Chưa có vị trí kéo-thả**: storage thiếu cột `position` nên thứ tự là
  mới-nhất-trước (mục 1). Thêm cột + migration thì chỉ đổi thứ tự đầu
  vào của `bar_model`, widget không đổi.
- **Nhận diện gốc thanh theo tên** (`BAR_ROOT_ALIASES`, EN+VI): Chrome
  locale khác sẽ hiện thư mục gốc nguyên vẹn thay vì bóc — vẫn dùng
  được, chỉ thêm một cú click. Cách đúng lâu dài là import lưu thêm
  loại gốc (`bar`/`other`/`synced`) vào storage; lúc đó bỏ alias.
- **Favicon là chữ cái đầu host** (như panel dấu trang), chưa có cache
  favicon thật trong storage.
- **Chưa sửa tên/di chuyển thư mục trên thanh**; quản lý đầy đủ vẫn ở
  panel Ctrl+Shift+O. Click phải hiện chỉ có mở/chép/bỏ.
- Mục bị trần 160/120 cắt chỉ tới được qua panel quản lý — cố ý, để
  import khổng lồ không treo UI; nhãn trong menu `»` nói rõ số bị cắt.
