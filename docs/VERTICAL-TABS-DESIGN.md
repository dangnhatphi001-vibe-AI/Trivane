# Vertical tabs / split / tab group — thiết kế (agent K)

Trạng thái: **logic thuần đã xong** ở `crates/shadow-core/src/workspace.rs`
(15 unit test xanh, clippy sạch). UI chưa nối — tài liệu này là bản đồ để
coordinator tích hợp theo patch v0.2.2 → v0.2.5, mỗi patch một cụm thay
đổi, test/build xanh + screenshot khi chạm UI như luật trong
`docs/CHANGELOG-OVERNIGHT.md`.

## 1. Quyết định kiến trúc cốt lõi

**`Workspace` là lớp metadata overlay theo `TabId`, không sở hữu tab.**
`tab.rs::TabManager` vẫn là chủ duy nhất của danh sách tab phẳng
(url/title/status/timer ngủ). `Workspace` chỉ ghi: tab thuộc space nào,
nhóm nào, ghim kiểu gì, keep-awake không, split với ai, thứ tự sidebar.
Lý do: không nhân đôi vòng đời tab, không sửa `tab.rs`, UI chỉ cần đồng bộ
2 điểm (mở tab → `register_tab`, đóng tab → `unregister_tab`) và render
sidebar từ `sidebar_rows()` thay vì tự chế luật sắp xếp trong widget.

Hệ quả: module này dùng lại `palette::SplitLayout` (đã có sẵn cho command
palette) và `tab::SessionSnapshot::is_restorable_url`, không định nghĩa
trùng khái niệm.

### Dòng cần thêm vào `lib.rs` (coordinator thêm, agent K không sửa để tránh xung đột)

```rust
pub mod workspace;
```

Tuỳ chọn re-export cho UI đỡ dài dòng:

```rust
pub use workspace::{GroupColor, PinKind, SidebarRow, Space, SplitPair, TabGroup, Workspace};
```

## 2. Mô hình dữ liệu

| Khái niệm | Kiểu | Ghi chú |
|---|---|---|
| Space | `Space { id, name, color, icon }` | Bucket tab kiểu Arc, xem 1 space tại một thời điểm. Chung profile/history — **không** phải cookie jar riêng. Tối đa 16. |
| Nhóm tab | `TabGroup { id, space_id, name, color, collapsed }` | Thuộc đúng 1 space, tối đa 32/space. |
| Màu | `GroupColor` (9 màu Chrome) | `hex()` / `label()` tiếng Việt / `parse()` EN+VI+hex / `next()`. Tạo nhóm không chỉ màu → màu ít dùng nhất trong space. |
| Ghim | `PinKind::{None, Pinned, Essential}` | `Pinned` = ghim trong space. `Essential` = ghim toàn cục kiểu Arc, hiện trên đầu **mọi** space, tối đa 8. Cả hai đều không vào nhóm được (luật Chrome) và miễn ngủ. |
| Placement | `TabPlacement { tab_id, space_id, group_id, pin, keep_awake, last_accessed_at }` | `space_id` là *home space*: essential hiện khắp nơi nhưng bỏ ghim thì về home. |
| Split | `SplitPair { primary, secondary, layout, ratio_permille, focused }` | Ratio 200–800‰ (không kéo pane thành vô hình). Pane `focused` là tab mà UI báo là `TabManager::active_id`. |
| Sidebar prefs | `SidebarPrefs { width_px, mode, density }` | Width 180–360 (mặc định 240), rail 56px, row 36/28px. |

### Bất biến (mọi mutator đều giữ, load snapshot kiểm lại)

1. Luôn có ≥1 space; active space luôn tồn tại; không xoá được space cuối.
2. Xoá space **không đóng tab**: tab chuyển sang space kề, nhóm của space
   bị xoá, split sống sót vì cả hai pane chuyển cùng nhau.
3. Tab ghim/essential không ở trong nhóm; ghim một tab đang trong nhóm
   thì tự rời nhóm.
4. Một tab ở tối đa 1 split; hai pane khác nhau, cùng space (trừ khi một
   bên là essential — essential toàn cục nên split xuyên space được).
5. Chuyển tab sang space khác: xoá nhóm, huỷ split (trừ essential) và
   **báo partner bị bỏ lại** qua `MoveOutcome` để UI thu pane.
6. Trần tài nguyên khớp `settings.rs` (ngủ ≤300s, ≤4 tab nền thức, ≤2 CEF
   renderer): essential ≤8, keep-awake thủ công ≤4.

## 3. Sidebar projection — UI render nguyên văn

`sidebar_rows(space, active) -> Vec<SidebarRow>` trả danh sách phẳng:

```
Section(Essentials) → essential (mọi space, thứ tự sidebar)
Section(Pinned)     → tab ghim của space này
Section(Tabs)       → tab thường; nhóm neo tại thành viên đầu tiên,
                      render liền khối, indent=1, header có màu + count
```

- Section rỗng bị bỏ; section "Tabs" chỉ hiện khi đã có section trên.
- Nhóm collapsed: chỉ header — **trừ** tab active và split partner của nó
  nếu nằm trong nhóm (không để user mất dấu mình đang ở đâu). Header vẫn
  báo `has_active` + `tab_count`.
- `visible_tab_ids()` = đúng thứ tự nhìn thấy, dùng cho điều hướng phím
  (Ctrl+Tab trong space, mũi tên lên/xuống khi focus sidebar).
- Kéo-thả đổi thứ tự: `move_tab_before(tab, target)` trên `tab_order`
  toàn cục; luật bucket vẫn thắng khi chiếu (kéo essential xuống giữa tab
  thường chỉ đổi thứ tự trong dải essential). Kéo tab vào header nhóm →
  `assign_tab_to_group`; kéo sang icon space → `move_tab_to_space`.

`SidebarPrefs::effective_mode(window_width)`: Auto = Expanded ≥1100px,
Rail khi hẹp hơn, Hidden <560px (trang thắng, sidebar thành overlay khi
gọi). Lựa chọn Expanded/Rail tường minh được tôn trọng tới 560px.

## 4. Keep-awake & ngủ tab

`keep_awake_reasons(tab, active, audible)` là **một chỗ duy nhất** quyết
định lý do không ngủ vì workspace: `Active`, `SplitVisible` (chỉ khi
partner đang active — split ở space nền không được miễn), `Essential`,
`Pinned`, `UserKeepAwake`, `Audible`.

Cách nối với `tab.rs` hiện tại (không sửa `tab.rs` ở v0.2.2–v0.2.4):

- UI đồng bộ `TabState::pinned = pin.is_pinned()` → `SleepPolicy` tự miễn
  pinned/essential/audible như cũ.
- `sleep_exempt_ids(tabs, active, audible)` cho phần còn lại
  (keep-awake + split partner): UI lọc danh sách `tabs_to_sleep()` qua
  tập này trước `apply_sleep`. Tab miễn ngủ **vẫn ăn ngân sách** tab nền
  thức, đúng như pinned hiện nay — keep-awake không phá trần 4.
- `discard_order(tabs, active, audible)`: thứ tự LRU để ngủ/thu hồi từ
  đầu danh sách — tab space khác trước, rồi tab thường của space active,
  cuối cùng bạn cùng nhóm với tab active; trong cùng tầng thì
  lâu-không-dùng trước. Tab miễn ngủ/không-ở-nền không bao giờ xuất hiện.

## 5. Lazy restore ordering

`restore_plan(candidates, active_index, max_prefetch) -> RestorePlan`
nói bằng **chỉ số vị trí trong session đã lưu**, nên dùng được cả trước
khi có persistence workspace (session phẳng hiện tại) lẫn sau.

Thứ tự đánh thức (`wake_order`):

1. tab active → 2. split partner của nó → 3. essentials (thứ tự sidebar)
→ 4. keep-awake → 5. pinned của space active → 6. bạn cùng nhóm
→ 7. tab còn lại của space active → 8. pinned space khác → 9. còn lại.
Trong tầng theo độ mới: `last_accessed_at` giảm dần, vị trí phá hoà —
deterministic. URL không khôi phục được (`javascript:`/`data:`) bị loại
qua `SessionSnapshot::is_restorable_url`.

- `initially_awake`: chỉ tab active (+ split partner) → **tối đa 2
  renderer** lúc mở, thường là 1. Không bao giờ spawn renderer cho mọi tab.
- `prefetch_order`: tối đa `max_prefetch` tab tiếp theo (truyền
  `max_awake_background` = 4) cho idle-prefetch; phần còn lại ngủ tới khi
  được chọn.

`Workspace::restore_candidates(&[TabState])` dựng candidate từ trạng thái
sống; khi restore từ snapshot thì UI dựng từ `WorkspaceSnapshot` + session.

## 6. Persistence

`WorkspaceSnapshot` (serde, `version = 1`) lưu cấu trúc theo **vị trí tab**
trong session (`tab_index`), không lưu runtime `TabId` vì id được cấp lại
khi restore:

- `to_snapshot(ordered_tab_ids, active_tab)` — tab chưa đăng ký bị bỏ qua.
- `from_snapshot(snapshot, new_tab_ids)` — map vị trí → id mới, **sanitise**
  thay vì fail cả phiên: space/nhóm/tab trùng hoặc treo bị loại, nhóm
  xuyên space bị gỡ, pinned mất nhóm, essential thừa trần hạ xuống pinned,
  keep-awake thừa trần bị tắt, split tự-chia/trùng/xuyên-space bị bỏ,
  active space treo → space đầu. Chỉ `version` tương lai mới là lỗi.
- Tab có trong session nhưng không có trong snapshot: caller tự
  `register_tab` vào active space (thứ tự restore tường minh, không đoán).
- Lưu trữ đề xuất: 1 key JSON trong bảng `settings` sẵn có
  (`workspace_snapshot`) ghi cùng nhịp `save_session()` hiện tại — không
  cần migration bảng mới ở v0.2.5; session cũ không có key này thì
  `Workspace::new()` + đăng ký mọi tab vào space mặc định, pinned lấy từ
  `SessionTab.pinned` (tương thích ngược hoàn toàn).

## 7. Kế hoạch patch v0.2.2 → v0.2.5

### v0.2.2 — Vertical tabs bản đầu

- **Phạm vi:** sidebar dọc thay tab strip ngang, 1 space mặc định, chưa
  nhóm/split. Thêm `pub mod workspace;` vào `lib.rs` ở patch này.
- **File chạm:** `crates/shadowbrowser/src/ui/app/mod.rs` (thêm
  `workspace: Workspace` + `sidebar` widget vào layout, `tab_box` dọc),
  `tabs.rs` (`build_tab_ui` hàng dọc: favicon/badge + title + close;
  `register_tab`/`unregister_tab`/`touch_tab` tại open/close/select),
  `chrome.rs` (`update_tab_visuals` render theo `sidebar_rows`),
  `style.rs` (class `.sidebar`, `.tab-row`, trạng thái active/asleep).
- **API dùng:** `Workspace::new/register_tab/unregister_tab/touch_tab/
  sidebar_rows/visible_tab_ids`, `SidebarPrefs::effective_mode`.
- **Kiểm chứng:** unit test core (đã có) + `cargo test` workspace xanh;
  screenshot GUI: sidebar 240px, thu cửa sổ <1100px thành rail 56px,
  tab ngủ vẫn hiện hàng mờ; mở/đóng/chuyển tab không lệch thứ tự.
- **Rủi ro:** `tab_root` đang là hàng ngang trong `tab_box`; đổi hướng
  container + width request có thể bóp viewport — đo lại
  `content_viewport_size()` và screenshot so với trước. Rollback: giữ
  đường render cũ sau cờ `SidebarMode::Hidden` trong 1 patch.

### v0.2.3 — Lazy restore / discard LRU

- **Phạm vi:** restore theo `restore_plan`, prefetch có trần, ngủ theo
  `discard_order`. Chưa persistence workspace (candidate dựng từ session
  phẳng + pinned).
- **File chạm:** `tabs.rs` (`restore_session` dùng plan: chỉ spawn
  `initially_awake`, hàng còn lại asleep; `sleep_tab`/vòng apply_sleep
  lọc `sleep_exempt_ids`, chọn nạn nhân theo `discard_order`),
  `mod.rs` (idle timer prefetch từng tab một trong `prefetch_order`).
- **API dùng:** `restore_plan`, `RestoreCandidate`, `discard_order`,
  `sleep_exempt_ids`.
- **Kiểm chứng:** test khôi phục session 10 tab → đúng 1 renderer;
  prefetch không vượt 4 tab nền thức; screenshot sidebar sau restore
  (tab ngủ có title, chọn vào mới load). Đo RAM/PSS trước-sau nếu kịp.
- **Rủi ro:** prefetch tranh renderer CEF (trần 2) với tab active —
  prefetch chỉ khi idle và dừng ngay khi user chuyển tab.

### v0.2.4 — Split view 2 pane

- **Phạm vi:** split 2 tab cạnh nhau/trên dưới, kéo divider, đổi focus
  pane, đóng split. Chỉ bật khi reparent page widget an toàn cho cả 3
  nhân; nhân nào không an toàn thì split của tab đó bị từ chối kèm toast.
- **Hiện trạng kiến trúc:** mỗi tab có `page: gtk::Overlay` nằm trong
  `gtk::Stack` (1 trang hiện). Split cần host riêng: `gtk::Paned` chứa 2
  `page` được reparent ra khỏi stack, đóng split thì trả về. WebKit
  widget reparent thường ổn; Servo/CEF là viewport headless đồng bộ kích
  thước (`content_viewport_size`) nên phải cấp size theo pane, không theo
  cửa sổ — đây là điểm rủi ro chính, test từng nhân riêng.
- **File chạm:** `mod.rs` (split host + trạng thái), `tabs.rs`
  (tạo/đóng/swap split, `select_tab` khi tab là pane), `input.rs`
  (phím tắt focus pane), `chrome.rs` (viền pane focused, badge split
  trên hàng sidebar), `style.rs`.
- **API dùng:** `create_split/close_split/set_split_ratio/swap_split/
  focus_split_pane/toggle_split_focus/split_partner`, `SplitLayout` từ
  palette (action `SplitTab` đã có sẵn trong command palette).
- **Kiểm chứng:** screenshot split WebKit+WebKit, WebKit+Servo,
  CEF+CEF (đúng trần 2 renderer); kéo divider 20–80%; đóng tab trong
  split → pane còn lại giãn full, không mất trang; tab split partner
  không bị ngủ khi đang hiện.
- **Rủi ro:** reparent làm engine widget mất focus/surface; nếu Servo/CEF
  vỡ thì giới hạn v0.2.4 ở WebKit+WebKit và ghi rõ, không cố.

### v0.2.5 — Tab group / màu / pin / keep-awake (+ spaces, persistence)

- **Phạm vi:** menu chuột phải hàng tab: ghim/essential/keep-awake/thêm
  vào nhóm/đổi màu/chuyển space; header nhóm thu/mở; thanh space
  (icon + màu) cuối sidebar; lưu/khôi phục `WorkspaceSnapshot`.
- **File chạm:** `tabs.rs` (context menu + hành động), `chrome.rs`
  (render section/header nhóm/space switcher từ `sidebar_rows`),
  `input.rs` (Ctrl+Alt+←/→ `cycle_space`), `style.rs` (chip màu nhóm
  theo `GroupColor::hex`), `storage.rs` **chỉ nếu** coordinator chọn
  bảng riêng — mặc định dùng key `settings` như mục 6, không sửa storage.
- **API dùng:** toàn bộ phần còn lại: `create_space/delete_space/
  cycle_space`, `create_group_with_tabs/assign_tab_to_group/
  set_group_collapsed/set_group_color`, `set_pin/toggle_pinned`,
  `set_keep_awake`, `to_snapshot/from_snapshot`.
- **Kiểm chứng:** screenshot đủ trạng thái (essential trên đầu mọi space,
  nhóm collapsed còn header + tab active, chip màu, keep-awake badge);
  đóng/mở lại trình duyệt khôi phục đúng space/nhóm/màu/split với 1–2
  renderer; session cũ (không có snapshot) mở lên bình thường.
- **Rủi ro:** ghi snapshot mỗi lần đổi metadata gây ghi DB thừa — ghi
  cùng nhịp `session_dirty` hiện có, không ghi riêng.

## 8. Phím tắt đề xuất (nối ở patch tương ứng, qua `input.rs`)

| Phím | Hành động | Patch |
|---|---|---|
| Ctrl+Shift+B / F9 | Ẩn/hiện sidebar (Expanded ⇄ Hidden) | v0.2.2 |
| Ctrl+Tab / Ctrl+Shift+Tab | Tab kế/trước trong `visible_tab_ids` | v0.2.2 |
| Alt+Shift+S | Split tab active với tab kế / đóng split | v0.2.4 |
| Alt+←/→ (khi split) | Chuyển focus pane | v0.2.4 |
| Ctrl+Alt+←/→ | Chuyển space (`cycle_space`) | v0.2.5 |
| Ctrl+Shift+G | Gom tab active vào nhóm mới | v0.2.5 |

## 9. Câu hỏi mở cho coordinator/PhiShadow

1. Essential có nên tự load lại (reset về URL gốc) khi bấm như Arc không,
   hay chỉ là ghim toàn cục? Logic hiện tại: chỉ ghim, không reset.
2. Space có cần profile/cookie riêng về sau không? Hiện tại thuần tổ
   chức; nếu cần, đó là thay đổi engine/storage lớn, không thuộc v0.2.x.
3. Split có cho phép cùng một tab ở cả hai pane (2 view 1 trang) không?
   Logic hiện tại cấm (`SplitSelf`) vì mỗi tab chỉ có 1 engine view.
