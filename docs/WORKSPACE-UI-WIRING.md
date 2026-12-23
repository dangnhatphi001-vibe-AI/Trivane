# Workspace UI wiring — snapshot / spaces / groups / essentials / keep-awake

Trạng thái: **thiết kế nối UI, chưa code** (agent BE). Tài liệu này là bản đồ
tích hợp duy nhất cho đợt nối workspace vào UI; logic thuần đã xong ở core
(`crates/shadow-core/src/workspace.rs`, xem `docs/VERTICAL-TABS-DESIGN.md`)
và persistence đã xong ở storage (agent AN,
`crates/shadow-core/src/storage.rs`). Việc còn lại thuần là UI:
`crates/shadowbrowser/src/ui/app/{mod,chrome,tabs,input,palette_ui}.rs` +
`crates/shadowbrowser/src/ui/style.rs`.

**Tránh xung đột:** BA đang sửa `ui/app/tabs.rs`. BE không chạm code.
Thứ tự thi công ở mục 11 giả định BA merge trước; mọi thay đổi trong
`tabs.rs` liệt kê ở đây phải chờ/đối chiếu bản của BA, không ghi đè.

## 1. Hiện trạng (đã kiểm chứng trên cây code)

| Mảng | Đã có | Còn thiếu |
|---|---|---|
| Core model | `Workspace` đầy đủ: spaces (≤16), groups (≤32/space, 9 màu), `PinKind::{None,Pinned,Essential}` (essential ≤8), keep-awake (≤4), split, `sidebar_rows()`/`visible_tab_ids()`, `keep_awake_reasons()`/`sleep_exempt_ids()`/`discard_order()`, `to_snapshot()`/`from_snapshot()`, `restore_plan()` | — |
| Persist (AN) | `Storage::save_session_with_workspace(session, Option<&WorkspaceSnapshot>)` ghi **một transaction**; `load_workspace_snapshot()` tự prune theo độ dài session, corrupt/future-version → fallback legacy `from_legacy_session`, không fail startup; `clear_workspace_snapshot()`; JSON 1 key `workspace_snapshot` trong bảng `settings`, trần 1 MiB, sanitise trước khi ghi | UI **chưa gọi bất kỳ hàm nào** trong ba hàm trên |
| App state | `App.workspace: Workspace` (`mod.rs`), `sidebar_prefs`, `vertical_tabs`, panel/box/label sidebar, toggle Ctrl+Alt+V | `workspace: Workspace::new()` rỗng mỗi lần khởi động; không có `pending_workspace` |
| Đăng ký tab | `workspace_register` khi open/restore, `unregister_tab` khi close, `touch_tab` khi select, `reconcile_workspace()` trước mỗi render sidebar | Restore đăng ký lại từ đầu (mất space/group/essential/keep-awake); duplicate/reopen-closed không thừa hưởng placement |
| Render sidebar | `render_workspace_sidebar` → `sidebar_rows(active_space, active)`; section/group header/row có class CSS `.sidebar-section/.sidebar-group(.màu)/.sidebar-row(.essential/.keep-awake/.split)`; rail 56px ẩn header/title/close | Group header là `gtk::Label` **không bấm được**; space chỉ là label tên; không có switcher, nút thêm space/group, menu ngữ cảnh workspace |
| Pin | Context menu + palette flip `TabState.pinned`; `reconcile_workspace` đồng bộ sang `PinKind`, giữ `Essential` nếu tab còn pinned | Không có đường nào *tạo* essential/group/space/keep-awake từ UI; hai writer pin (xem mục 3) |
| Session save | `save_session()` (`tabs.rs`) gọi ở mọi thay đổi tab-set + shutdown + flush `session_dirty` ở tick 1s | Vẫn gọi `storage.save_session()` phẳng — comment trong `tabs.rs` còn ghi "spaces/groups are runtime-only until storage grows workspace keys" (đã lỗi thời sau AN) |
| Sleep | Tick 1s: `tabs.apply_sleep(now)` → `sleep_tab`; `sleep_tab` tự cứu visible split partner | Keep-awake/essential chưa được lọc khỏi vòng ngủ (essential/pinned được cứu gián tiếp qua `TabState.pinned`, keep-awake thuần thì **không** — xem mục 8) |
| Split | `SplitPair` là nguồn sự thật, pane reparent thật, ratio lưu vào workspace | Ratio/split không persist; restore không dựng lại split UI |

## 2. Nguyên tắc nối

1. **`TabManager` vẫn chủ danh sách tab phẳng; `Workspace` là overlay.**
   Không nhân đôi vòng đời tab. UI chỉ thêm 3 việc: (a) nạp snapshot lúc
   khởi động, (b) ghi cặp session+workspace cùng nhịp `save_session()`
   hiện có, (c) thêm affordance UI gọi mutator core rồi commit.
2. **Một đường commit duy nhất.** Mọi hành động workspace từ UI (menu,
   phím tắt, palette, drag) đi qua helper `workspace_commit()`:
   `save_session()` → `sync_tab_layout()` → `sync_chrome()`.
   Không handler nào tự gọi lẻ `storage.*` hay tự render sidebar.
   Lỗi `WorkspaceError` → `toast(format!("{e}"))` (Display đã tiếng Việt:
   "tối đa 8 essential", "tab … đang ghim, không vào nhóm được", …),
   **không** commit, không đổi trạng thái UI lạc quan.
3. **Render nguyên văn `sidebar_rows()`.** UI không tự sắp xếp/lọc;
   luật bucket/collapsed/essential-toàn-cục nằm ở core và đã có test.
4. **Không ghi DB riêng cho workspace.** Ghi cùng transaction với session
   qua `save_session_with_workspace`; metadata đổi mà không đổi tab-set
   (đổi tên space, collapse group…) vẫn gọi `save_session()` như thường
   — rẻ (vài KB JSON) và tránh hai nhịp ghi lệch nhau.
5. **Chế độ tab ngang không mất dữ liệu.** Spaces/groups/essentials vẫn
   sửa được qua context menu khi đang tab ngang; sidebar chỉ là một
   projection. Chuyển ngang↔dọc không reset workspace.

## 3. Điểm nóng: hai writer của pin

`TabState.pinned: bool` (session, sleep policy) và `PinKind` (workspace)
là hai biểu diễn của cùng một sự thật. `reconcile_workspace()` hiện đồng
bộ **một chiều** manager → workspace trước mỗi render, với luật:
`(pinned, Essential) → Essential`, `(pinned, _) → Pinned`,
`(!pinned, _) → None`.

Hệ quả bắt buộc khi nối UI:

- Đặt essential bằng `workspace.set_pin(id, Essential)` mà quên
  `tabs.set_pinned(id, true)` thì lần reconcile kế tiếp **hạ essential
  xuống `None`** (vì `pinned == false`). Ngược lại bỏ ghim từ context
  menu/palette (flip `TabState.pinned`) tự hạ essential xuống `None` —
  đúng ý người dùng, giữ nguyên.
- Vì vậy mọi đường đổi pin phải qua **một helper duy nhất** trong
  `tabs.rs` (chờ BA merge), chữ ký đề xuất:

  ```rust
  // Đặt PinKind + mirror TabState.pinned + commit. Trả Err để toast.
  fn set_pin_kind(&mut self, id: TabId, pin: PinKind) -> WorkspaceResult<()>
  ```

  Bên trong: `workspace.set_pin(id, pin)?` trước (để lỗi trần essential
  chặn trước khi đổi manager), rồi `tabs.set_pinned(id, pin.is_pinned())`,
  rồi `workspace_commit()`. `toggle_pin_tab` (`chrome.rs`) và
  `PaletteAction::TogglePin` (`palette_ui.rs`) đổi sang gọi helper này
  với `Pinned ⇄ None` (essential bấm toggle → `None`, khớp
  `Workspace::toggle_pinned`). Xoá comment "Điểm nối workspace…" cũ ở
  `chrome.rs::toggle_pin_tab` khi làm.
- Sau restore (mục 4), chiều đồng bộ đảo lại một lần: workspace là
  nguồn sự thật, `TabState.pinned := placement.pin.is_pinned()` cho mọi
  tab đã đăng ký, **trước** lần `reconcile_workspace()` đầu tiên — nếu
  không, essential khôi phục từ snapshot nhưng session `pinned=false`
  (snapshot/session lệch nhau do bản cũ) sẽ bị reconcile xoá ngay.

## 4. Snapshot: nạp, ghi, và cái bẫy chỉ số

### 4.1 Bất biến chỉ số (quan trọng nhất của tài liệu này)

`WorkspaceSnapshot.tabs[].tab_index` / `splits[].*_index` /
`active_tab_index` là **vị trí trong `session_tabs` đã lưu**, không phải
`TabId` (id cấp lại khi restore). AN đã đảm bảo hai thứ được ghi cùng
transaction, nhưng vẫn còn một lệch pha ở phía UI:

> `TabManager::restore()` **loại bỏ** tab có URL không khôi phục được
> (`javascript:`/`data:`/rỗng — `SessionSnapshot::is_restorable_url`)
> và cấp id mới cho phần còn lại. `Workspace::from_snapshot(snap, tab_ids)`
> giả định `tab_ids` **cùng thứ tự, cùng độ dài** với session đã lưu.
> Truyền thẳng `self.tabs.tabs()` ids (đã bị lọc) vào sẽ dịch mọi
> placement phía sau tab bị loại sang tab kề — space/group/essential
> gắn nhầm tab một cách lặng lẽ.

Cách nối đúng, hai lớp:

- **Lớp ghi (bất biến mới):** `save_session()` chỉ persist tab khôi phục
  được. Dựng một danh sách duy nhất `kept: Vec<TabId>` = tab mà URL sau
  khi freshen từ `TabUi` qua `is_restorable_url`; session snapshot và
  `workspace.to_snapshot(&kept, active)` cùng dựng từ `kept`, cùng thứ
  tự; `active_index` tính lại trong `kept` (active bị lọc → tab kept
  gần nhất, hoặc 0). Từ đó cặp đã lưu luôn thẳng hàng chỉ số.
  Tab không khôi phục được vẫn sống bình thường trong phiên hiện tại,
  chỉ không qua được restart — đúng hành vi Chrome và đúng tiền lệ
  `TabManager::restore` hiện nay (hiện nay nó cũng mất các tab đó, chỉ
  là mất *sau* khi đã ghi; chuyển việc lọc lên lúc ghi không đổi kết
  quả nhìn thấy, chỉ làm chỉ số nhất quán).
- **Lớp đọc (phòng thủ cho profile cũ):** session ghi bởi bản trước có
  thể chứa URL không khôi phục được. Khi restore, dựng ánh xạ
  `old_index → new_position` bằng cách duyệt `pending_session.tabs`
  với cùng predicate `is_restorable_url`, rồi **reindex snapshot**
  (các field đều `pub`: `tabs[].tab_index`, `splits[]`,
  `active_tab_index`; entry trỏ vào tab bị loại thì bỏ) trước khi gọi
  `from_snapshot`. Viết hàm thuần `remap_snapshot_indices(snap, kept_mask)`
  trong `tabs.rs` kèm unit test — đây là chỗ duy nhất cần test mới phía
  UI, và là ứng viên chuyển xuống core nếu coordinator muốn
  (`WorkspaceSnapshot::retain_indices`).

Trường hợp biên: `kept` rỗng (mọi tab đều không khôi phục được) →
không ghi đè (giữ nguyên guard `tabs.is_empty()` hiện tại mở rộng cho
`kept.is_empty()`), tránh xoá session+workspace tốt bằng một phiên rỗng.

### 4.2 Khởi động (`mod.rs::App::new` + `tabs.rs::restore_session`)

1. `App::new`: cạnh `pending_session`, nạp
   `pending_workspace: Option<WorkspaceSnapshot>` bằng
   `storage.load_workspace_snapshot()` (lỗi IO → log + `None`, như
   session). Lưu ý hàm này tự đọc session bên trong để prune/fallback
   legacy — đọc hai lần lúc khởi động là chấp nhận được (đơn luồng,
   vài KB); không tự chế đường đọc khác.
   Profile cũ chưa có key → nhận snapshot tổng hợp từ session phẳng
   (1 space mặc định, pin giữ nguyên) — UI không cần nhánh riêng.
2. `restore_session`: sau `TabManager::restore`, thay vòng
   `workspace_register` hiện tại bằng:
   - reindex `pending_workspace` theo mục 4.1 (nếu có);
   - `self.workspace = Workspace::from_snapshot(&snap, &restored_ids)`
     — lỗi duy nhất có thể là future-version, nhưng AN đã chặn ở tầng
     load nên thực tế không xảy ra; vẫn phải có nhánh fallback
     `Workspace::new()` + đăng ký phẳng, **không** fail restore;
   - tab nào chưa có placement (snapshot thiếu entry) →
     `register_tab(id, None, now)` vào active space, pin theo
     `SessionTab.pinned` như hiện tại;
   - đồng bộ ngược pin (mục 3) và `touch_tab(active)`;
   - `active_space` lấy từ snapshot; tab active lấy từ **session**
     (`active_index`) — `active_tab_index` trong workspace snapshot là
     dự phòng, không tranh quyền với session.
3. **Split khôi phục:** snapshot có thể mang `SplitPair` mà UI chưa dựng
   pane. `visible_split()` hiện tự bỏ qua pair không nằm trong
   `split_secondary_host` (bookkeeping trơ), nhưng để vậy thì
   `create_split_pair` phải dọn stale (đã có) và sidebar vẫn vẽ class
   `split` cho pair không nhìn thấy. Quyết định: thử dựng lại bằng
   đường `create_split_pair(primary, secondary)` sẵn có **chỉ khi**
   pair chứa tab active và cả hai pane `split_eligible` (nội bộ/WebKit);
   còn lại `close_split` mọi pair khôi phục rồi commit. Không bao giờ
   spawn renderer thứ hai chỉ vì snapshot có split với tab nền asleep
   (trần `restore_plan.initially_awake ≤ 2` là trần, không phải mục tiêu).
4. `restore_plan`/`restore_candidates`: **chưa bắt buộc** cho đợt này —
   restore hiện tại đã lazy đúng (chỉ active spawn). Chỉ nối
   `restore_plan` khi làm prefetch idle (patch riêng, mục 11 pha 5);
   đừng trộn vào patch persist.

### 4.3 Ghi (`tabs.rs::save_session`)

Thay thân hàm, giữ nguyên mọi call-site:

1. Guard rỗng như cũ (+ `kept.is_empty()` mục 4.1).
2. `reconcile_workspace()` trước khi snapshot — đảm bảo placement đủ
   và pin khớp manager (essential được giữ theo luật mục 3).
3. Freshen URL/title từ `TabUi` như hiện tại, lọc `kept`, dựng
   `SessionSnapshot` + `workspace.to_snapshot(&kept, self.tabs.active_id())`.
4. `storage.save_session_with_workspace(&session, Some(&ws_snap))`;
   thành công → `session_dirty = false`; lỗi → log như cũ, giữ
   `session_dirty = true` để tick thử lại.
5. **Không bao giờ** truyền `None` ở đường ghi thường: `None` nghĩa là
   *xoá* snapshot workspace đã lưu (ngữ nghĩa của AN cho session ghi
   không kèm workspace). Chỉ dùng `None`/`clear_workspace_snapshot()`
   ở hành động xoá dữ liệu tường minh (mục 4.4).

Chống ghi đè lúc khởi động: `build_ui` gọi `save_session()` ngay sau
restore/open-tab-đầu. Nếu restore thất bại toàn bộ (session có nhưng
mọi URL đều bị lọc) rồi mở home và save, spaces/groups cũ bị thay bằng
workspace mặc định. Guard: thêm cờ `workspace_restored: bool` — chỉ
persist workspace khi đã restore thành công **hoặc** người dùng đã có
hành động workspace/tab tường minh sau khởi động; trước đó
`save_session` ghi session phẳng bằng `storage.save_session()` như cũ
(không đụng key workspace). Shutdown cũng theo guard này.

### 4.4 Xoá dữ liệu

Dialog xoá dữ liệu (`ui/dialogs/data.rs`) nếu có mục xoá session/lịch sử
phiên: kèm `clear_workspace_snapshot()` cùng lúc — xoá session mà giữ
workspace sẽ để placement trỏ vào session tương lai không liên quan
(AN prune theo độ dài nên không crash, nhưng space/group của phiên đã
xoá sống lại là sai kỳ vọng "xoá sạch"). Ngược lại xoá workspace không
xoá tab: lần load sau AN tự tổng hợp lại từ session.

`vertical_tabs` + `sidebar_prefs` hiện **không persist ở đâu cả**
(env `SHADOW_VERTICAL_TABS` + toggle runtime; `settings.rs` không có
key sidebar). Ngoài phạm vi snapshot workspace: đề xuất key settings
riêng (`vertical_tabs`, `sidebar_width_px/mode/density`) trong cùng pha
persist, nếu không người dùng bật tab dọc, restart về tab ngang và
tưởng workspace đã mất. Cần coordinator chốt; ghi ở mục 12.

## 5. Spaces UI

Hiện trạng: `sidebar_space_label` chỉ hiện "● Tên" của active space
(`tabs.rs::sync_tab_layout`), rail thì ẩn.

Thiết kế:

- **Switcher row** ở chân sidebar (trên scroll area hoặc dưới, chốt khi
  dựng widget trong `mod.rs::build_ui` cạnh `sidebar_header` hiện có):
  một nút tròn màu (`space.color.hex()`) + icon (nếu có) cho mỗi space
  trong `workspace.spaces()`, active có class `active`; nút `+` cuối
  hàng. Rail 56px: giữ hàng nút dọc, ẩn label — switcher là thứ duy
  nhất còn dùng được ở rail nên không ẩn.
- Bấm nút space → `switch_space(id)` (helper mới, `tabs.rs` hoặc
  `chrome.rs`): `workspace.set_active_space(id)?` rồi chọn tab đích:
  - tab active hiện tại là essential → giữ nguyên tab active (essential
    hiện ở mọi space), chỉ đổi projection;
  - ngược lại chọn tab dùng gần nhất của space đích
    (`tabs_in_space` + `last_accessed_at` lớn nhất; hoà → thứ tự
    sidebar), qua `select_tab` sẵn có (tự wake nếu asleep, tự touch);
  - space trống → mở `shadow://home` trong space đó
    (`open_new_tab` đăng ký vào active space — đúng vì đã set active
    trước), không để sidebar trống với tab active thuộc space khác.
  - Đang có visible split mà chuyển space: `close_split_ui(false)`
    trước, trừ khi cả hai pane đều essential/ thuộc space đích.
  Rồi `workspace_commit()`. Nếu đang tab ngang, switcher không hiện
  nhưng `switch_space` vẫn chạy được từ palette/phím tắt — tab strip
  ngang hiện **mọi** tab bất kể space (không lọc strip theo space ở
  đợt này; lọc strip là thay đổi hành vi lớn, để quyết định riêng).
- `+` → dialog tên (mục 10) → `create_space(name, None)` (core tự chọn
  màu kế tiếp) → `switch_space(id_mới)`. Trần 16 → toast lỗi core.
- Chuột phải nút space → menu: Đổi tên… / Màu ▸ (9 màu, `label()` +
  chấm `hex()`, tick màu hiện tại) / Icon… (text ≤4 ký tự, core tự cắt)
  / Chuyển tab đang mở vào đây / Xoá space. Xoá: `delete_space(id)`
  không đóng tab (tab re-home sang space kề, group của space bị xoá,
  split sống sót) — toast tóm tắt từ `DeleteSpaceOutcome`
  ("Đã xoá space X, N tab chuyển sang Y"); space cuối → toast
  `LastSpace`. Nếu active tab bị re-home, không đổi tab đang xem.
- Chuột phải hàng tab → submenu "Chuyển sang space ▸" liệt kê space
  khác home hiện tại → `move_tab_to_space(id, to)`; xử lý
  `MoveOutcome.split_dissolved_partner`: có partner bị bỏ lại và split
  đang visible → `close_split_ui(false)` trước/sau cho khớp pane.
  Tab essential chuyển space = đổi home space (vẫn hiện khắp nơi) —
  ghi rõ trong menu bằng hậu tố "(home)" ở space hiện tại.
- Phím tắt: **không** dùng Ctrl+Alt+←/→ (đã là focus split pane trong
  `mod.rs`, trái với đề xuất cũ trong `VERTICAL-TABS-DESIGN.md` mục 8).
  Đề xuất Ctrl+Alt+1…9 chọn space theo vị trí switcher và
  Ctrl+Alt+PageUp/PageDown `cycle_space(±1)`; nối trong `mod.rs`
  cạnh handler Ctrl+Alt+V/S hiện có, qua `Action` mới
  (`SwitchSpace(usize)`, `CycleSpace(i32)`) để menu/palette dùng chung.

## 6. Groups UI

Hiện trạng: `sidebar_rows` đã phát `GroupHeader` + row indent 1, CSS
màu đã có, nhưng header là label trơ.

Thiết kế:

- Header thành widget bấm được (`gtk::Button` hoặc `EventBox` bọc
  label, giữ class `sidebar-group` + class màu để CSS cũ áp nguyên):
  bấm trái → `toggle_group_collapsed(group_id)` + commit. Hành vi
  collapsed (chỉ header + tab active/split partner) đã nằm ở core.
  Rail: header ẩn như hiện tại (tab trong group collapsed vẫn hiện
  badge nếu là active — core đã đảm bảo row tồn tại).
- Chuột phải header → menu: Đổi tên… / Màu ▸ (9 màu) / Mở–Thu gọn /
  Thêm tab đang mở vào nhóm / Bỏ nhóm (xoá group, tab ở lại —
  `delete_group` trả danh sách member cho toast) / Đóng mọi tab trong
  nhóm (đi qua `close_tab` từng tab để engine/workspace dọn đúng;
  tab pinned không thể ở trong nhóm nên không cần ngoại lệ pinned).
- Chuột phải hàng tab → submenu "Nhóm ▸":
  - "Nhóm mới với tab này…" → dialog tên → `create_group_with_tabs`
    (atomic, core validate cùng space + unpinned);
  - danh sách group của home space của tab (tick group hiện tại) →
    `assign_tab_to_group(id, Some(gid))`;
  - "Rời nhóm" khi đang có group → `assign_tab_to_group(id, None)`.
  - Tab pinned/essential: toàn bộ submenu disable kèm lý do
    "Tab đang ghim không vào nhóm được" (đừng để người dùng bấm rồi
    mới toast `PinnedCannotGroup` — nhưng vẫn toast nếu core trả lỗi
    do race trạng thái).
- Ghim một tab đang trong nhóm tự rời nhóm (core `set_pin` xoá
  `group_id`) — toast của `set_pin_kind` nên nhắc khi việc này xảy ra:
  so `group_id` trước/sau, có mất group thì toast
  "Đã ghim tab (đã rời nhóm X)".
- Kéo-thả (drag row vào header/space, reorder `move_tab_before`):
  **ngoài đợt này**. GTK drag trên widget tab dùng chung hai orientation
  là việc riêng; menu ngữ cảnh phủ đủ chức năng. Ghi nhận là pha sau.

## 7. Essentials UI

- Chuột phải hàng tab: mục "Ghim toàn cục (Essential)" /
  "Bỏ Essential" cạnh mục Ghim hiện có → `set_pin_kind(id, Essential)`
  / `set_pin_kind(id, None)`. Phân biệt rõ ba trạng thái trong menu:
  tick ở đúng mục hiện tại (Không ghim / Ghim trong space / Essential),
  đừng để hai mục toggle độc lập gây trạng thái mâu thuẫn.
- Trần 8: menu disable mục Essential khi
  `workspace.essentials().len() >= MAX_ESSENTIALS` và tab chưa phải
  essential, nhãn kèm "(tối đa 8)"; core vẫn là chốt cuối
  (`EssentialLimit` → toast).
- Render: section Essentials trên đầu mọi space + class `.essential`
  đã có sẵn ở renderer/CSS — không sửa renderer. Tooltip hàng tab
  (`chrome.rs::tab_tooltip`) bổ sung dòng trạng thái: Essential /
  Đã ghim / Keep-awake / tên space+group khi khác active space, để
  tab ngang cũng đọc được placement.
- Essential không reset URL khi bấm (chỉ là ghim toàn cục) — giữ quyết
  định hiện tại của core, câu hỏi mở cũ trong VERTICAL-TABS-DESIGN
  mục 9 không chặn đợt này.
- Bulk-close ("Đóng tab khác/bên phải") hiện giữ tab pinned qua
  `close_victims(order, …)` dựa `TabState.pinned` — essential có
  `pinned=true` (mục 3) nên tự được giữ; thêm test/ kiểm chứng tay
  cho ca này, không sửa logic.

## 8. Keep-awake UI + vòng ngủ

Hiện trạng nguy hiểm nhất: tick gọi thẳng `tabs.apply_sleep(now)`.
`TabManager` chỉ miễn pinned/audible; tab keep-awake không ghim sẽ ngủ
đúng hạn như tab thường, và `apply_sleep` đã chuyển trạng thái trước
khi UI kịp lọc.

Thiết kế:

- Menu hàng tab: "Giữ tab luôn thức (keep-awake)" toggle →
  `workspace.set_keep_awake(id, on)`; trần 4 disable + nhãn
  "(tối đa 4)" như essential; class `.keep-awake` + màu title đã có
  ở CSS/renderer. Bật keep-awake cho tab đang asleep → `wake_tab(id)`
  ngay (ý định người dùng là tab phải thức; exempt một mình không
  đánh thức). Tắt keep-awake không ngủ ngay — để vòng ngủ tự xử.
- Vòng ngủ (tick `mod.rs` + `apply_settings` trong `tabs.rs`, hai chỗ
  gọi `apply_sleep`): thay bằng đường có lọc exempt:

  ```rust
  let audible: BTreeSet<TabId> = /* tab.audible từ TabManager */;
  let exempt = self.workspace.sleep_exempt_ids(self.tabs.tabs(), self.tabs.active_id(), &audible);
  let due: Vec<TabId> = self.tabs.tabs_to_sleep(now)
      .into_iter().filter(|id| !exempt.contains(id)).collect();
  for id in due { if self.tabs.set_asleep(id, true) { self.sleep_tab(id, true); } }
  ```

  (`sleep_tab` đã tự cứu visible split và tự `set_asleep` nếu chưa —
  giữ nguyên làm lớp phòng thủ thứ hai.) Lưu ý `audible` hiện không
  có writer phía UI (`set_audible` chưa được nối engine) nên tập rỗng
  là đúng hiện trạng; khi engine báo audible thì chỉ việc điền tập này.
- Sai số ngân sách đã biết của đường lọc-trên: `tabs_to_sleep` tính
  ngân sách tab nền thức (≤4) chỉ trừ pinned/audible exempt;
  keep-awake/split-partner exempt bị lọc sau nên có thể làm **một tab
  thường ngủ sớm hơn** mức ngân sách lý tưởng (exempt đáng lẽ ăn
  ngân sách như pinned). Chấp nhận ở đợt này (lệch tối đa bằng số
  keep-awake đang thức, hướng an toàn RAM); sửa triệt để cần core thêm
  `TabManager::apply_sleep_except(&BTreeSet<TabId>)` hoặc UI lái bằng
  `discard_order` + kiểm idle — ghi là follow-up core, không chặn UI.
- `discard_order` (LRU theo space/group) chưa nối: vòng ngủ hiện tại
  theo `last_active_at` phẳng. Nối discard_order là tối ưu chọn nạn
  nhân, tách pha riêng (mục 11 pha 5) để không trộn với persist.

## 9. Render & phát hiện thay đổi

- `tab_layout_signature()` hiện chỉ gồm
  `(id, pinned, is_active, vertical, in_split)` — đổi space/group/
  essential/keep-awake/collapsed **không** đổi signature, nên tick
  `sync_tab_layout_if_changed` sẽ không vẽ lại nếu handler quên commit.
  Hai lớp: (a) mọi handler workspace bắt buộc qua `workspace_commit()`
  (mục 2) — vẽ ngay, không chờ tick; (b) mở rộng signature làm lưới
  an toàn: thêm `active_space` + với mỗi tab
  `(space_id, group_id, pin, keep_awake)` + danh sách
  `(group_id, collapsed)` của active space. Chi phí tick 1s không đáng
  kể ở quy mô ≤ vài chục tab. Phần này nằm trong `tabs.rs` — chờ BA.
- `sync_tab_layout` clone `Workspace` để render (tránh borrow) — giữ
  nguyên; workspace nhỏ.
- Horizontal: strip hiện mọi tab theo thứ tự `TabManager`; thứ tự
  sidebar (`tab_order` workspace) và thứ tự manager có thể lệch nhau
  sau reorder/nhóm — đợt này **không** đồng bộ hai thứ tự (chưa có
  drag-reorder UI nên lệch chỉ do restore: `tab_order` theo snapshot,
  manager theo session). Ghi nhận: Ctrl+Tab hiện đi theo strip; khi
  vertical bật, đề xuất Ctrl+Tab đi theo `visible_tab_ids(active_space)`
  — thay đổi nhỏ ở `input.rs`, chốt cùng pha spaces.

## 10. Dialog, menu, palette, phím tắt — mẫu dùng chung

- **Dialog nhập tên** (space/group/icon): một helper dùng chung
  `prompt_text(title, initial, hint) -> Option<String>` dựng
  `gtk::Dialog` + `Entry` (Enter = OK, Esc = huỷ, chọn sẵn text cũ khi
  đổi tên). Tên rỗng không phải lỗi: core `clean_name` tự fallback
  ("Space mới"/"Nhóm mới", cắt 48 ký tự, gộp khoảng trắng) — dialog
  không tự validate thêm. Đặt helper ở `chrome.rs` cạnh context menu
  (nơi dùng nhiều nhất) hoặc `dialogs/` nếu coordinator muốn tách file.
- **Menu màu:** submenu 9 mục từ `GroupColor::all()`, nhãn
  `● {label()}` với màu chấm theo `hex()` (markup), tick màu hiện tại.
  Dùng chung cho space và group.
- **Context menu hàng tab** (`chrome.rs::show_tab_context_menu`, dựng
  tươi mỗi lần popup nên trạng thái không stale): thêm khối workspace
  sau mục Ghim, trước khối split: ba trạng thái pin (mục 7),
  keep-awake toggle, submenu Nhóm, submenu Chuyển sang space.
  Menu dài ra — dùng submenu cho nhóm/space/màu, không trải phẳng.
- **Palette** (`palette.rs` core + `palette_ui.rs`): đợt này chỉ cần
  badge space/group trên hàng tab khi khác active space (đọc placement
  ở phía UI khi dựng item) và action "Chuyển space: X" /
  "Tab dọc" đã có. Action palette cho group/essential/keep-awake là
  pha sau — tránh sửa `PaletteAction` core trong cùng patch persist.
- **Phím tắt mới:** Ctrl+Alt+1…9, Ctrl+Alt+PageUp/PageDown (mục 5).
  Không chiếm Ctrl+Alt+←/→ (split), Ctrl+Alt+V/S (đã có). Mọi phím
  tắt đi qua `Action` + `perform()` như hiện tại để menu dùng chung.

## 11. Kế hoạch thi công theo pha

Mỗi pha một patch, `cargo test` + clippy xanh, chạm UI thì screenshot
như luật repo. Pha 1 là điều kiện của mọi pha sau (không có persist thì
spaces/groups tạo ra sẽ mất khi restart — không ship UI tạo dữ liệu
trước đường lưu).

| Pha | Nội dung | File chạm | Kiểm chứng |
|---|---|---|---|
| 1. Persist | `pending_workspace` + restore qua `from_snapshot` + reindex mục 4.1 + `save_session_with_workspace` + guard khởi động + `set_pin_kind` + mở rộng signature | `mod.rs`, `tabs.rs` (sau BA), `chrome.rs`/`palette_ui.rs` (đổi toggle pin sang helper) | Unit test reindex; tay: tạo trạng thái bằng snapshot seed → restart khôi phục đúng space/group/essential/keep-awake/split; profile cũ (chỉ session) mở bình thường; session chứa URL `javascript:` không lệch placement |
| 2. Spaces | Switcher row + `switch_space` + menu space + submenu chuyển space + phím tắt | `mod.rs` (widget+Action+phím), `chrome.rs` (menu), `tabs.rs` (helper), `style.rs` (`.space-switcher/.space-dot`) | Screenshot expanded+rail; chuyển space chọn đúng tab gần nhất; space trống mở home; xoá space không đóng tab; restart giữ active space |
| 3. Groups | Header bấm được + menu group + submenu Nhóm ở hàng tab + dialog tên dùng chung | `chrome.rs`, `style.rs` (header button reset) | Screenshot collapsed/expanded/màu; ghim tab trong nhóm tự rời nhóm + toast; restart giữ group/màu/collapsed |
| 4. Essentials + keep-awake | Menu ba trạng thái pin, keep-awake toggle + wake, lọc exempt vòng ngủ (2 chỗ) | `chrome.rs`, `mod.rs` (tick), `tabs.rs` (`apply_settings`) | Essential hiện mọi space + qua restart; trần 8/4 disable+toast; keep-awake không ngủ sau hạn idle (hạ `tab_sleep_secs` để test), tắt thì ngủ lại; bulk-close giữ essential |
| 5. (Sau, tách riêng) | `restore_plan` prefetch idle, `discard_order` chọn nạn nhân, drag-reorder, palette actions workspace, persist `vertical_tabs/sidebar_prefs` | tuỳ mục | Đo renderer/RAM trước-sau như VERTICAL-TABS-DESIGN v0.2.3 |

Rollback từng pha: pha 1 rollback = quay lại `storage.save_session()`
(key workspace còn nguyên trong DB, bản cũ bỏ qua — vô hại); pha 2–4
rollback = ẩn affordance UI, dữ liệu đã lưu vẫn đọc được bởi pha 1.

## 12. Câu hỏi mở / follow-up core

1. Persist `vertical_tabs` + `sidebar_prefs` bằng key settings riêng
   (mục 4.4) — làm cùng pha 1 hay pha 5? Khuyến nghị pha 1, rẻ và
   tránh cảm giác "mất workspace" sau restart.
2. Core: `TabManager::apply_sleep_except(&BTreeSet<TabId>)` để ngân
   sách tab nền thức tính đúng exempt (mục 8); và
   `WorkspaceSnapshot::retain_indices` để reindex mục 4.1 xuống core
   có test dùng chung. Cả hai không chặn UI.
3. Tab strip ngang có lọc theo active space không (mục 5)? Hiện đề
   xuất không; nếu đổi ý là thay đổi hành vi cần PhiShadow chốt.
4. Duplicate tab / reopen-closed-tab có thừa hưởng placement
   (space/group/keep-awake) của tab gốc không? Hiện `open_new_tab`
   đăng ký vào active space, không group, không keep-awake; pin của
   reopen-closed được khôi phục qua `TabState.pinned` + reconcile.
   Khuyến nghị: duplicate thừa hưởng space+group (không essential/
   keep-awake — tránh nhân đôi trần), reopen thừa hưởng space nếu
   còn tồn tại. Cần chốt trước pha 3.
5. Essential có tự reset về URL gốc khi bấm như Arc không — giữ
   "không" như core hiện tại trừ khi PhiShadow đổi ý.
