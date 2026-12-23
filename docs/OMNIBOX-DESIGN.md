# Omnibox suggestions — thiết kế (agent AV)

Trạng thái: **logic thuần đã xong** ở `crates/shadow-core/src/omnibox.rs`
(19 unit test xanh qua harness sao chép, xem mục 8; rustfmt sạch, clippy
không còn cảnh báo thuộc file này). **Chưa nối UI, chưa thêm vào `lib.rs`**
— agent AV không sửa `lib.rs`/`crates/shadowbrowser/src/ui/app/mod.rs` để
tránh xung đột với agent đang giữ các file đó. Tài liệu này là bản đồ tích
hợp cho coordinator.

## 1. Hiện trạng (điểm xuất phát)

- Thanh địa chỉ (`ui/app/mod.rs`, quanh dòng 547–590) dùng
  `gtk::EntryCompletion` 2 cột (URL, title), nạp từ
  `storage.history_suggestions(text, 8)` mỗi lần gõ. Chỉ có history,
  không tab/bookmark/search row, không icon, không inline completion;
  chọn gợi ý = điền URL vào entry rồi Enter mới đi.
- `url.rs::classify_user_input` đã phân loại typed-text kiểu Chrome
  (URL / internal / search, `javascript:` → search, `?` ép search,
  LAN/localhost dùng http). Omnibox **dùng lại nguyên**, không viết lại.
- `palette.rs` đã có DTO `PaletteTab/PaletteHistory/PaletteBookmark` và
  `fold_for_search` (bỏ dấu tiếng Việt). Omnibox dùng chung DTO + fold,
  nên UI snapshot một lần cho cả palette lẫn omnibox.

## 2. Quyết định kiến trúc

**`omnibox.rs` là logic thuần, UI chỉ render + dispatch** (cùng mẫu
`palette.rs`): UI snapshot tab/history/bookmark → gọi
`rank_suggestions(&OmniboxInput)` mỗi phím gõ → render `Vec<Suggestion>`
→ Enter/click thì thực thi `Suggestion.action`.

Khác palette ở 4 điểm có chủ đích:

| | Palette | Omnibox |
|---|---|---|
| Vai trò | Launcher lệnh (đóng tab, đổi nhân, split, RAM) | Điều hướng: đi đâu tiếp |
| Hàng đầu | Kết quả khớp nhất | **Default row** = đúng thứ Enter làm với text đã gõ (navigate/search), ghim đầu |
| Khớp mờ (fuzzy subsequence) | Có | **Không** — trong thanh địa chỉ là nhiễu |
| Query rỗng | Chuyển tab MRU | Zero-suggest: trang gần đây/thường xuyên, không hàng search |

Không có gợi ý tìm kiếm từ xa (remote search suggestions): query đã gõ
không rời máy trước khi Enter. Đây là quyết định riêng tư, không phải
thiếu sót — muốn thêm sau này phải là opt-in trong settings.

### Dòng cần thêm vào `lib.rs` (coordinator thêm)

```rust
pub mod omnibox;
```

Tuỳ chọn re-export:

```rust
pub use omnibox::{
    address_bar_icon, inline_completion, match_ranges, rank_suggestions,
    security_for_url, OmniboxAction, OmniboxIcon, OmniboxInput, OmniboxOptions,
    SecurityState, Suggestion, SuggestionKind, TlsVerdict,
};
```

## 3. API

```rust
pub struct OmniboxInput<'a> {
    pub query: &'a str,
    pub tabs: &'a [PaletteTab],          // DTO của palette
    pub history: &'a [PaletteHistory],
    pub bookmarks: &'a [PaletteBookmark],
    pub active_tab: Option<TabId>,       // tab chứa thanh địa chỉ này
    pub now: i64,                        // unix giây, tiêm vào để test được
    pub options: OmniboxOptions,         // limit (mặc định 8, trần 12),
                                         // search_template, zero_suggest
}

pub fn rank_suggestions(input: &OmniboxInput) -> Vec<Suggestion>;
pub fn inline_completion(input: &OmniboxInput) -> Option<String>;
pub fn match_ranges(text: &str, query: &str) -> Vec<(usize, usize)>;
pub fn security_for_url(url: &str, tls: TlsVerdict) -> SecurityState;
pub fn address_bar_icon(url: &str, tls: TlsVerdict) -> OmniboxIcon;
```

`Suggestion` đã tiền tính sẵn mọi thứ UI cần: `kind`, `title`, `subtitle`,
`url`, `tab_id`, `icon`, `security` (badge khóa/cảnh báo nhỏ), `score`
(debug), `is_default`, `is_bookmarked`, `is_open_tab` (cờ gộp khi dedupe),
`fill_text` (text điền vào entry khi hàng được highlight) và `action`:

```rust
pub enum OmniboxAction {
    SwitchToTab { tab_id: TabId },
    Navigate { url: String },
    Search { query: String, url: String },
}
```

## 4. Luật xếp hạng

1. **Default row luôn đầu tiên** (`is_default = true`): typed-text là URL
   → hàng `TypedUrl` (icon khóa/trang theo `security`), là search → hàng
   `Search`. Enter không bao giờ làm khác thứ đã gõ; muốn chọn gợi ý
   phải mũi tên xuống/click. Hàng ứng viên trùng URL với default row bị
   loại (trùng một lần Enter).
2. **Ứng viên** tab/bookmark/history khớp query: mọi token phải khớp ở
   đâu đó (AND), không dấu tiếng Việt (`tim kiem` → `Tìm kiếm`,
   `dong` → `Đóng`). Điểm token: title nguyên văn > title prefix >
   host prefix > word prefix trong title > host chứa > title chứa >
   URL chứa > folder bookmark. Gõ đúng tiền tố host được cộng mạnh nhất
   (+250) — tín hiệu omnibox mạnh nhất. Cụm nguyên văn trong title +200.
3. **Cộng theo nguồn**: tab đang mở +180 (chuyển tab thắng mở lại),
   bookmark +140, history theo frecency = log(visit_count) chặn trần
   + độ mới (bucket <1h/<1ngày/<7ngày/<30ngày). Tab ghim +30, tab ngủ
   −40 (chuyển tới phải đánh thức — vẫn gợi ý, subtitle ghi "đang ngủ").
4. **Dedupe theo URL chuẩn hoá** (scheme/host thường hoá, bỏ slash cuối
   và port mặc định): ưu tiên tab > bookmark > history giữ action/icon,
   cờ `is_bookmarked`/`is_open_tab` OR lại, điểm lấy max +25. Một URL
   chỉ một hàng, nhưng UI vẫn biết nó vừa là bookmark vừa đang mở.
5. **Quota theo loại** khi cắt về `limit`: tab ≤2, bookmark ≤3,
   history ≤4 ở vòng đầu, sau đó backfill theo điểm — profile chỉ có
   history vẫn đầy popup, profile nhiều history không nuốt hết chỗ của
   bookmark/tab.
6. **Loại trừ**: tab active không gợi ý lại chính nó; tab nội bộ
   (`shadow://`) không phải đích đến; ứng viên scheme nguy hiểm
   (`javascript:`/`data:`/`blob:` từ dữ liệu import) bị loại thẳng —
   chỉ `http/https/file/shadow/about:blank` được gợi ý.
7. **Query rỗng** = zero-suggest (nếu `options.zero_suggest`): ứng viên
   xếp theo frecency/độ mới + cộng nguồn, không default row.
8. **Deterministic**: hoà điểm phá bằng ưu tiên loại → title đã fold →
   URL → tab id. Popup không nhảy hàng giữa các phím gõ hay thứ tự input.

`limit = 0` hiểu là mặc định 8 (setting hỏng không làm trắng popup),
trần cứng 12.

## 5. Icon khóa / trang (security)

`security_for_url(url, tls)` là hàm thuần; `TlsVerdict::{Valid, Invalid,
Unknown}` do nhân báo (hiện chưa nhân nào báo → `Unknown`). Nguyên tắc:
**không khẳng định hơn thứ nhân đã chứng minh** — HTTPS chưa rõ chứng
chỉ thì icon khóa nhưng nhãn là "Kết nối HTTPS", tooltip nói rõ nhân
chưa báo thông tin chứng chỉ; chỉ `Valid` mới được ghi "đã xác thực".

| URL / verdict | `SecurityState` | Icon | Nhãn |
|---|---|---|---|
| https + Valid | `Verified` | khóa | Kết nối bảo mật |
| https + Unknown | `Https` | khóa | Kết nối HTTPS |
| https + Invalid | `CertificateError` | khóa vỡ ⚠ | Chứng chỉ không hợp lệ |
| http host công cộng | `Insecure` | cảnh báo ⚠ | Không bảo mật |
| http localhost/LAN/`.local` | `Local` | trang | Trang cục bộ |
| `shadow://`, `about:blank` | `Internal` | nội bộ | Trang nội bộ |
| `file://` | `File` | tệp | Tệp cục bộ |
| còn lại/rỗng | `Neutral` | trang | Trang |

HTTPS tới host LAN vẫn là `Https` (mã hoá là thật), chỉ HTTP mới được
hưởng diện "trang cục bộ" thay vì cảnh báo. `is_warning()` cho UI tô màu.

`OmniboxIcon` có `as_str()` (CSS class ổn định), `gtk_icon_name()`
(Adwaita symbolic: `channel-secure-symbolic`, `dialog-warning-symbolic`,
`system-search-symbolic`, `starred-symbolic`,
`document-open-recent-symbolic`, `tab-new-symbolic`,
`emblem-web-symbolic`, `web-browser-symbolic`, `go-home-symbolic`,
`document-open-symbolic`) và `label()` tiếng Việt. UI **phải** kiểm tra
icon theme lúc chạy (`IconTheme::has_icon`) và fallback letter-avatar
kiểu `dialogs/data.rs` khi thiếu tên — đừng để ô trống.

Icon chính của hàng gợi ý theo loại (tab/bookmark/history/search);
hàng typed dùng icon security (khóa/trang/cảnh báo); `Suggestion.security`
là badge nhỏ riêng cho mọi hàng có URL.

## 6. Inline completion + highlight

- `inline_completion(&input)`: gõ tiền tố host/path → text hoàn thiện
  (bỏ scheme, kiểu Chrome): `git` → `github.com`,
  `github.com/ph` → `github.com/phishadow`. Nguồn: tab > bookmark >
  history theo visit_count, hoà thì ngắn hơn thắng. Không hoàn thiện
  khi query là search (có khoảng trắng, `?` đầu), khi đã gõ đúng nguyên
  host (`github.com` Enter phải về root, không bị kéo vào path — gõ thêm
  `/` mới hoàn thiện path), hay khi không gì bắt đầu bằng query.
  UI hiển thị phần đuôi dạng selected/grey; phím gõ tiếp/Backspace/Delete
  phải xoá phần đuôi trước (luật Chrome), Enter chấp nhận cả đuôi.
- `match_ranges(text, query)`: khoảng byte trong text gốc khớp token,
  không dấu (`dong` tô đậm `Đóng`), đã gộp chồng lấn — UI bọc `<b>`
  khi dựng markup title/subtitle (nhớ escape Pango phần còn lại).

## 7. Tích hợp UI (cho agent giữ `ui/app/mod.rs`)

`EntryCompletion` không render được icon + title/subtitle + action theo
hàng, nên thay bằng popover tự dựng (cùng họ với palette overlay sẵn có):

1. Thêm `pub mod omnibox;` vào `lib.rs` (mục 2).
2. Snapshot nguồn khi entry nhận focus / mỗi lần gõ (rẻ, dữ liệu local):
   tab từ `TabManager` + engine map → `PaletteTab::from_tab_state`;
   `storage.history(200, None)` → `PaletteHistory`;
   `storage.list_bookmarks(None)` → `PaletteBookmark`.
   (Không dùng `history_suggestions` nữa cho omnibox — nó lọc SQL
   `LIKE` không dấu không được và không có frecency/tab/bookmark.
   Giữ nguyên hàm đó cho nơi khác nếu còn dùng.)
3. `connect_changed`: nếu entry đang focus và text do người dùng gõ
   (không phải do highlight điền `fill_text` — dùng cờ suppress như
   palette UI), gọi `rank_suggestions` + `inline_completion`, render
   popover neo dưới entry: mỗi hàng icon + title (bold theo
   `match_ranges`) + subtitle mờ + badge security/bookmark/tab.
   Hàng `is_default` highlight sẵn.
4. Phím: ↑/↓ di chuyển highlight (điền `fill_text`, giữ query gốc để
   Esc khôi phục), Enter thực thi `action` của hàng highlight
   (`SwitchToTab` → kích hoạt tab, `Navigate/Search` → `OpenUrl` tab
   hiện tại, Ctrl+Enter → tab mới), Tab chấp nhận inline completion,
   Esc đóng popup + khôi phục địa chỉ trang hiện tại. Click hàng =
   Enter hàng đó; click giữa = tab mới.
5. Icon đầu thanh địa chỉ: `address_bar_icon(&tab.url, TlsVerdict::Unknown)`
   cập nhật mỗi lần điều hướng; click mở popover thông tin trang dùng
   `security_for_url(...).label()/tooltip()`. Khi nhân nào báo được
   verdict chứng chỉ thì truyền `Valid/Invalid` thay `Unknown`.
6. A11y: popover `role=listbox`, hàng `role=option` + `aria-selected`,
   entry `aria-activedescendant` — hoặc tối thiểu accessible name cho
   icon security (dùng `label()`), đừng để icon câm với screen reader.
7. Screenshot kiểm chứng theo luật repo khi chạm UI (popup mở với đủ
   4 loại hàng, icon khóa https, cảnh báo http, inline completion).

Thứ tự patch gợi ý: (a) `lib.rs` + nối popover thay EntryCompletion,
(b) icon security + popover thông tin trang, (c) inline completion +
highlight. Mỗi patch test/build xanh riêng.

## 8. Test harness

19 unit test trong `omnibox.rs` phủ: default row search/URL,
`javascript:` thành search, dedupe tab>bookmark>history + cờ gộp,
loại tab active, fold tiếng Việt + token AND, frecency, quota/backfill,
zero-suggest, loại scheme nguy hiểm, trùng default row, inline
completion (host/path/host-nguyên-văn/search), ma trận security,
icon/cảnh báo, `match_ranges` byte gốc, clamp limit + deterministic,
template search tuỳ chỉnh, tab ngủ.

Vì file chưa vào `lib.rs`, agent AV kiểm chứng bằng bản sao harness
ngoài repo (thêm `pub mod omnibox;` vào bản sao, thu workspace còn
`shadow-core`; **không** stage ở `/tmp` — tmpfs 512MB, build tràn đĩa,
kể cả file tạm của `cc` nên phải đặt `TMPDIR` vào workspace; cũng đừng
dùng chung `target/` với workspace thật — cùng tên package/version làm
cargo nhặt nhầm test binary cũ không có module mới):

```bash
export PATH="$HOME/.cargo/bin:$PATH"
H=~/workspace/agents/<session>/omnibox-harness
mkdir -p "$H/crates"
cp Cargo.toml Cargo.lock "$H/"
cp -r crates/shadow-core "$H/crates/"
# sửa bản sao: members còn ["crates/shadow-core"],
# lib.rs thêm "pub mod omnibox;"
mkdir -p "$H/tmp"
cd "$H" && TMPDIR="$H/tmp" CARGO_TARGET_DIR="$H/target" \
  cargo test -p shadow-core omnibox::
# => 19 passed
```

Sau khi coordinator thêm `pub mod omnibox;` vào `lib.rs` thật, harness
chính thức chỉ còn:

```bash
cargo test -p shadow-core omnibox::
cargo clippy -p shadow-core --all-targets
```

## 9. Việc để sau (không làm trong đợt này)

- Remote search suggestions (opt-in, xem mục 2).
- Favicon thật cho hàng gợi ý (cần cache favicon theo host; hiện icon
  loại + letter-avatar là đủ và không lộ request).
- Verdict chứng chỉ thật từ WebKit/CEF để `Verified/CertificateError`
  sống dậy; hiện mọi HTTPS là `Https` trung thực.
- Xoá một hàng history ngay trong popup (nút × kiểu Chrome) — cần
  action mới + `storage.delete_history_url` đã có sẵn.
- Nhóm hàng theo loại có tiêu đề mục (Chrome mới) — quota hiện tại đã
  giữ popup cân bằng mà không cần nhóm.
