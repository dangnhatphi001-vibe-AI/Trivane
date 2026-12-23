# Chrome UI 2026 — nghiên cứu đối chiếu ShadowBrowser (GTK3)

> Agent G, 21/12/2026. Chỉ nghiên cứu từ nguồn công khai, không đăng nhập, không sửa code.
> Phạm vi: vertical tabs, split view, menu, omnibox, New Tab Page (NTP), downloads, settings, motion.
> Mọi khẳng định về Chrome đều gắn nguồn ở cuối; chỗ nào nguồn thứ cấp hoặc chỉ áp dụng cho một nền tảng thì ghi rõ, không suy rộng.

## 0. Kết luận ngắn

1. **Chrome desktop cuối 2026 vẫn là shell Material You 2023** (góc bo tròn, icon outline, menu ba chấm có icon, omnibox dạng pill cao hơn) cộng hai thay đổi cấu trúc lớn trong 2026: **split view** (Chrome 145, tháng 2/2026) và **vertical tabs** (bắt đầu rollout 7/4/2026). [S2][S3][S5][S14]
2. **ShadowBrowser hiện tại đã bắt đúng lớp vỏ**: tab pill, omnibox pill, nút toolbar tròn, popover bo góc, NTP có ô tìm kiếm pill + shortcut tile tròn, motion hover/focus 120–180 ms chỉ animate thuộc tính paint. Phần này không cần làm lại ở v0.1.6; cần kiểm chứng bằng screenshot và bổ sung affordance còn thiếu.
3. **Khoảng cách thật nằm ở hành vi, không phải màu sắc**: chưa có tab context menu, chưa có downloads (grep `download` trong `crates/` cho 0 kết quả), omnibox mới gợi ý history, menu 8 mục phẳng không icon/phím tắt/nhóm, settings là dialog một cột, NTP là dashboard nặng thông tin thay vì trang bắt đầu tối giản.
4. **Vertical tabs và split view là hai patch rủi ro kiến trúc cao nhất** vì code hiện tại gắn cứng: một `tab_box` ngang trong `HeaderBar`, một `gtk::Stack` chỉ hiện một trang, một tab active duy nhất điều khiển toolbar/omnibox/focus/sleep. Làm hai tính năng này cần tách container trước, không nên "vẽ lại CSS".
5. Thứ tự đáng làm nhất từ v0.1.6: **menu + omnibox affordance → NTP gọn tùy chọn → tab context menu/phím tắt nền → vertical tabs (container abstraction trước) → split view giới hạn 2 pane → downloads bubble khi core có sự kiện tải → settings dạng trang có mục lục → motion token hóa**. Bảng ưu tiên chi tiết ở mục 10.

## 1. Mốc phiên bản và độ tin cậy nguồn

- Chrome 159 vào Stable ngày 8/12/2026; bản cập nhật Stable 15/12/2026 trên Chrome Releases ghi 159.0.8154.107/.108 cho Windows/Mac và 159.0.8154.107 cho Linux. [S1]
- Một nguồn tổng hợp thứ cấp ghi tiếp bản 159.0.8154.112 cho Linux ngày 17/12/2026. [S16] Tài liệu này chỉ cần mốc "Chrome 159 Stable, tháng 12/2026", không phụ thuộc số build lẻ.
- Ưu tiên nguồn: blog Google / Chrome Help / Material Design / GTK docs. Nguồn thứ cấp (9to5Google, Android Authority, gHacks, các guide 2026) chỉ dùng cho chi tiết mà trang chính thức không ghi (ví dụ phím tắt split view, hành vi download bubble), và được đánh dấu là thứ cấp.
- **Cảnh báo nền tảng**: một số chi tiết cuối 2026 đến từ Chrome cho Googlebook (ví dụ `Ctrl+Shift+L` mở/đóng vertical tabs, "Ask where to save files" trong Settings > Downloads) — đó là tính năng của bản Googlebook theo 9to5Google, **không** tự suy thành Chrome desktop Linux. [S15] Tương tự, Material 3 Expressive trên Chrome Android (menu ba chấm có hàng nút tròn) là cảm hứng thiết kế, không phải giao diện desktop. [S17]
- Settings Refresh 2026 (trang Home + mục General gộp On startup/Downloads/System) mới thấy trong Canary với flag tắt mặc định, chưa có lịch Stable — **không** lấy làm chuẩn để sao chép. [S13]

## 2. Ảnh chụp hiện trạng ShadowBrowser (đọc code, 21/12/2026)

| Bề mặt | Hiện trạng trong code | File |
|---|---|---|
| Cửa sổ/tab strip | `HeaderBar` chứa brand "◆ Shadow", `tab_box` ngang cuộn được (`ScrolledWindow`, min 420×40), nút `+`, nút menu `☰` ở cuối header | `crates/shadowbrowser/src/ui/app/mod.rs` (`build_ui`) |
| Tab | `tab_root` (Box ngang) = nút chính (badge nhân 1 ký tự + tiêu đề ellipsize, `width_chars 10`, `max 22`) + nút đóng `×`; không favicon, không context menu chuột phải, không pin/group | `ui/app/tabs.rs` (`build_tab_ui`), `ui/app/chrome.rs` (`badge_for`) |
| Nội dung | Một `gtk::Stack`, mỗi tab một `Overlay` (internal scroll + viewport nhân); `show_active_page()` chỉ đổi visible child; **không set transition type/duration tường minh** | `ui/app/tabs.rs`, `ui/app/mod.rs` |
| Toolbar/omnibox | Back/forward/reload/stop/home dạng ký tự Unicode, `gtk::Entry` pill có `EntryCompletion` gợi ý **history tối đa 8 dòng** (`history_suggestions`), combo chọn nhân, sao bookmark ngoài omnibox | `ui/app/mod.rs`, `ui/app/chrome.rs` |
| Menu chính | `MenuButton` + `Popover` 8 mục phẳng: Tab mới, Lịch sử, Dấu trang, Mật khẩu, Nhập từ Chrome…, Cài đặt, Kiểm tra môi trường, Về trang chủ; không icon, không phím tắt, không separator, không Downloads/Find/Zoom | `ui/app/mod.rs` |
| NTP (`shadow://home`) | Hero lớn + ô tìm kiếm pill 640px + 3 thẻ nhân + 6 shortcut tile cố định (148px, icon chữ cái tròn, badge nhân) + cột Lịch sử/Dấu trang + hàng pill thống kê; render bằng widget GTK native, không nạp nhân | `ui/home.rs` |
| Downloads | **Không có**: không core, không nút toolbar, không trang danh sách | grep toàn `crates/` |
| Settings | Dialog một cột: nhân mặc định, extension, spin sleep/awake/CEF renderer (trần cứng 300/4/2 ở core), profile Chrome, timeout | `ui/dialogs/settings.rs`, `crates/shadow-core/src/settings.rs` |
| Motion | CSS transition 120–180 ms ease-out cho hover/focus, `:active` tức thì (`transition-duration: 0ms`), toast `Revealer` SlideUp 160 ms; không animate layout | `ui/style.rs`, `ui/app/mod.rs` |
| Phím tắt hiện có | Ctrl+T/W/L/R, F5, Alt+Left/Right | `ui/app/mod.rs` |

Điểm mạnh cần giữ: badge nhân trên tab (S/W/C/z/!/⌂) là bản sắc riêng của trình duyệt đa nhân — Chrome không có tương đương; trạng thái ngủ hiện rõ trên tab, gần với "inactive tabs appearance" của Memory Saver. [S12] Đừng đánh đổi hai thứ này để giống Chrome hơn.

## 3. Vertical tabs

### Chrome 2026 làm gì

- Google công bố bắt đầu rollout 7/4/2026: chuột phải vào cửa sổ Chrome → "Show Tabs Vertically"; tab chuyển xuống cạnh bên để đọc **tiêu đề đầy đủ** và quản lý tab group dễ hơn khi số tab lên hai chữ số. [S2]
- Bố cục dọc nằm ở cạnh trái, có nút thu gọn thành **cột favicon hẹp** để trả lại chiều ngang cho trang. [S3]
- Các đường bật/tắt khác theo tổng hợp từ Chrome Help: chuột phải vào tab hoặc vùng trống tab strip, Settings → Appearance → Tab position = Vertical/Horizontal, menu More → More tools; kéo mép để **resize** độ rộng strip, cuộn danh sách, group thu/mở được trong danh sách dọc, hover ở chế độ thu gọn hiện tiêu đề đầy đủ. [S4]
- Vertical tabs giữ nguyên mô hình tab/group như ngang (không giới hạn cứng số tab ngoài phần cứng). [S2][S3]

### Đối chiếu GTK3 hiện tại

- `tab_box` là `Box` ngang nằm trong custom title của `HeaderBar`; mỗi `tab_root` chỉ có một parent. Chuyển dọc không phải đổi orientation: phải **reparent** toàn bộ `tab_root` sang container dọc cạnh trái, đồng thời headerbar mất tab strip (chỉ còn brand/menu/window controls) và vùng nội dung phải nhường chiều ngang.
- Tab hiện tại rộng cố định theo ký tự (10–22) + badge + nút đóng; ở cột dọc 220–280px tiêu đề đọc tốt hơn hẳn, nhưng ở rail thu gọn (~48px) badge nhân 1 ký tự lại thành lợi thế: rail có thể hiện badge thay favicon, giữ được thông tin nhân/ngủ mà Chrome rail không có.
- Chưa có favicon nên rail thu gọn thiếu nhận diện trang; icon chữ cái đầu (đã có ở NTP `initial_icon`) là phương án tạm rẻ.

### Đề xuất nhỏ

1. **Patch chuẩn bị (trước tính năng)**: tách "tab strip host" khỏi headerbar — một hàm gắn `tab_box` vào host ngang hoặc dọc, lưu `tab_position` + độ rộng + trạng thái thu gọn vào settings core. Chưa đổi hành vi mặc định.
2. **Bản đầu**: container dọc = `ScrolledWindow` + `Box` dọc trong `Paned` với vùng nội dung; tab dọc dùng lại nguyên `tab_root`, chỉ thêm class CSS `.tab.vertical` (rộng hết cột, tiêu đề không cắt 22 ký tự). Bật/tắt qua menu chính + chuột phải tab strip, đúng hai đường Chrome dùng. [S2][S4]
3. **Thu gọn rail**: ẩn tiêu đề + nút đóng, chỉ còn badge; hover tooltip đã có sẵn (tiêu đề — URL · nhân) nên không cần hover card mới.
4. Không làm drag-reorder/group/pin trong cùng patch; đó là cụm riêng (roadmap v0.2.5).

Rủi ro chính: reparent widget đang có signal, `tab_box` trong headerbar ảnh hưởng drag cửa sổ, và viewport nhân (Servo/CEF) phải resize theo chiều ngang mới — cần screenshot + kiểm tra resize nhân sau khi chuyển bố cục.

## 4. Split view

### Chrome 2026 làm gì

- Hai website hiển thị **đồng thời trong một cửa sổ**; đúng một view active (viền dày hơn), view còn lại inactive (viền nhạt, cuộn được mà không thành active, click vào thì thành active); toolbar/address bar và tính năng theo tab (Translate, Print, Reading mode) chỉ áp cho view active; có icon split view để đóng từng view, đổi chỗ, tách ra. [S5]
- Đường vào theo tổng hợp từ Chrome Help: chuột phải tab → "Add tab to new split view" / "New split view with current tab", chuột phải link → "Open link in split view", kéo tab tới mép trái/phải (mép dưới = xếp chồng), phím tắt Shift+Alt+N trên Windows/Linux; kéo-thả mép cửa sổ tắt được trong Settings → Appearance. [S6]
- Split view tới mọi người dùng máy tính với Chrome 145 tháng 2/2026 theo nguồn thứ cấp đối chiếu thông báo Google. [S6][S14]

### Đối chiếu GTK3 hiện tại — đây là chỗ kiến trúc cản nhất

- `gtk::Stack` chỉ hiện **một** child; split cần hai `page` cùng visible trong `Paned`. [S18]
- Toàn bộ shell giả định một active tab: `sync_chrome()` đọc active tab để set omnibox/sao/combo nhân/nút điều hướng; `set_tab_background/foreground` ẩn/hiện CEF và báo Servo Active(false/true); sleep policy tính tab nền theo active. Split phá cả ba giả định: hai tab cùng foreground, nhưng chỉ một tab "active cho toolbar".
- Viewport Servo/CEF nhận kích thước từ `stack` size-allocate; khi split, mỗi pane có allocation riêng, cần đường resize theo pane thay vì theo stack.

### Đề xuất nhỏ (giới hạn phạm vi có chủ đích)

1. **Spike kiến trúc trước khi hứa tính năng**: thêm khái niệm `active_pane` tách khỏi `visible_tabs` (1 hoặc 2); toolbar/omnibox bám `active_pane`, sleep policy coi cả hai pane là foreground. Viết test logic thuần ở core trước, chưa chạm widget.
2. **Bản đầu chỉ 2 pane ngang, chỉ tab internal + WebKitGTK** (widget GTK thật, resize/focus đơn giản); Servo/CEF (viewport vẽ ảnh, visibility qua helper) vào sau khi pane model ổn. Đây là cắt phạm vi an toàn, không phải thiếu sót.
3. Viền active/inactive bằng CSS class trên `page` (box-shadow inset), icon split trên toolbar mở popover: Tách hai view / Đổi chỗ / Đóng view phải. Không làm kéo tab tới mép cửa sổ ở bản đầu (gesture dễ xung đột drag cửa sổ GTK); đường vào là menu chuột phải tab + phím tắt.
4. Session restore phải lưu cặp split; nếu chưa lưu được thì khôi phục thành hai tab thường, ghi rõ trong changelog patch.

## 5. Menu chính và menu ngữ cảnh

### Chrome hiện tại

- Nền Material You 2023: menu ba chấm có **icon cạnh từng mục**, mục được sắp xếp lại, góc menu bo tròn hơn, icon outline dễ đọc. [S7]
- Nội dung menu desktop gồm các nhóm quen thuộc: New tab/window/incognito, History, Downloads, Bookmarks, Zoom, Print, Find, Settings, Help (tổng hợp thứ cấp; thứ tự chính xác thay đổi theo rollout). [S8]
- Chrome Android M3 Expressive đặt hàng nút tròn cho hành động chính (Forward, Bookmark, Download, Site info, Refresh) trên đầu menu — chỉ là cảm hứng, không phải desktop. [S17]

### Đối chiếu và đề xuất

- ShadowBrowser dùng `☰` thay `⋮`, 8 mục phẳng không icon/phím tắt/separator. Đổi sang `⋮` + icon ký tự/emoji hệ thống + nhãn phím tắt bên phải + separator theo nhóm là patch CSS/widget thuần, tác động nhận diện cao, rủi ro gần như không.
- Nhóm đề xuất: (Tab mới Ctrl+T) / (Lịch sử Ctrl+H, Dấu trang, Tải xuống Ctrl+J khi có downloads) / (Tìm trong trang Ctrl+F, Thu phóng − 100% +, khi có find/zoom) / (Mật khẩu, Nhập từ Chrome…) / (Cài đặt, Kiểm tra môi trường) / (Về trang chủ). Mục chưa có tính năng thì **không hiện**, không để mục xám giả.
- **Tab context menu** là thiếu hụt lớn hơn menu chính: Chrome đặt gần như mọi thao tác tab (split, pin, group, mute, đóng tab khác) vào chuột phải tab. [S5][S6] ShadowBrowser chưa có; thêm menu chuột phải tối thiểu (Đóng tab, Đóng các tab khác, Sao chép URL, Chọn nhân ▸, Hiện tab dọc/ngang) mở đường cho vertical/split sau này.
- Lưu ý phối hợp: phím tắt thuộc phạm vi agent I; patch menu chỉ hiển thị nhãn phím tắt cho phím đã thật sự hoạt động.

## 6. Omnibox

### Chrome hiện tại

- Omnibox là một ô cho cả URL lẫn tìm kiếm; gợi ý trộn history, bookmark, tab đang mở ("Switch to tab" thay vì mở trùng) và gợi ý tìm kiếm. [S9]
- Tiền tố `@tabs`, `@bookmarks`, `@history` + Space giới hạn nguồn gợi ý; Alt+Enter mở kết quả ở tab mới; Shift+Delete xóa gợi ý sai (tổng hợp thứ cấp, kiểm chứng tới 11/2026). [S9]
- Icon khóa cũ đã thay bằng icon site-controls từ refresh 2023; sao bookmark nằm trong omnibox. [S7]

### Đối chiếu và đề xuất

- ShadowBrowser: `EntryCompletion` chỉ history (8 dòng, cột URL + title), sao nằm ngoài ô, combo nhân chiếm chiều ngang toolbar, không icon site-info, không gợi ý bookmark/tab/search.
- Giới hạn GTK3: `EntryCompletion` khó tùy biến hai dòng/icon/badge; muốn dropdown kiểu Chrome (tiêu đề đậm, URL mờ, icon nguồn, dòng "Chuyển tới tab") cần popover tự dựng dưới Entry. Đó là patch vừa, nên tách: (a) thêm nguồn bookmark + tab đang mở vào model hiện tại trước (rẻ, dùng lại `EntryCompletion`), (b) popover tùy biến sau khi command palette (roadmap v0.1.8–v0.2.0) chốt logic xếp hạng — tránh hai hệ gợi ý lệch nhau.
- `@tabs/@bookmarks/@history` là tính năng logic thuần, test được ở core, hợp với palette; đề xuất đưa vào cùng cụm omnibox hoàn chỉnh (roadmap v0.3.0) thay vì làm lẻ.
- Icon đầu ô: dùng badge nhân hiện tại đặt trong omnibox (thay khóa/site-info) — vừa giống Chrome về bố cục, vừa giữ bản sắc đa nhân. Cần kiểm chứng `Entry` primary icon với CSS pill hiện tại.
- Combo chọn nhân: cân nhắc thu thành nút badge mở popover khi cửa sổ hẹp; không bỏ, vì chọn nhân là tính năng lõi.

## 7. New Tab Page

### Chrome hiện tại

- NTP tối giản: ô tìm kiếm ở giữa, dưới là shortcut/most-visited, nút **Customize Chrome** ở góc dưới phải mở panel tùy biến Appearance (theme/màu/light-dark-device), Shortcuts (My shortcuts / Most visited / ẩn), Cards, Footer; sửa/xóa từng shortcut qua nút More trên tile. [S10]
- Điều kiện tùy biến của Chrome (đăng nhập Google + Google làm search mặc định) là ràng buộc hệ sinh thái Google, ShadowBrowser không cần sao chép. [S10]

### Đối chiếu và đề xuất

- NTP ShadowBrowser là dashboard: hero 44px, thẻ nhân, shortcut cố định, lịch sử, dấu trang, thống kê. Giàu thông tin nhưng nặng cho thao tác "mở tab mới rồi gõ ngay" — và mỗi tab mới render lại toàn bộ widget.
- Đề xuất **hai chế độ**: "Gọn" (mặc định kiểu Chrome: logo nhỏ, ô tìm kiếm, hàng shortcut từ bookmark/most-visited, nút tùy biến góc dưới phải) và "Dashboard" (giữ nguyên hiện tại cho người thích xem trạng thái nhân). Chuyển chế độ lưu settings; không xóa dashboard.
- Shortcut sửa được: thêm/xóa/đổi tên tile, chọn nguồn My shortcuts vs Most visited — logic core đơn giản, dùng lại bảng bookmark/history sẵn có. Kéo sắp xếp lại để sau.
- Ô tìm kiếm NTP và omnibox nên dùng chung logic gợi ý khi omnibox hoàn chỉnh; hiện tại NTP search không có gợi ý.

## 8. Downloads

### Chrome hiện tại

- Downloads nằm ở **bubble trên toolbar** cạnh address bar (thay thanh tải xuống dưới đáy đã bỏ từ lâu): icon animate tiến trình, click mở panel file gần đây, mở file/thư mục, xử lý cảnh báo bảo mật, nhảy tới trang Downloads đầy đủ (Ctrl+J / `chrome://downloads` / menu). [S11]
- Có setting "Show downloads when they're done" quyết định bubble tự mở khi tải xong hay chỉ đổi icon. [S11]
- Pause/resume/cancel nằm ngay trên từng mục trong bubble và trang Downloads; resume phụ thuộc server hỗ trợ tiếp tục tải (tổng hợp thứ cấp). [S11]

### Đối chiếu và đề xuất

- ShadowBrowser chưa có bất kỳ tầng downloads nào, nên đây là tính năng core + UI, không phải polish. Thứ tự đúng: (1) core ghi nhận sự kiện tải từ từng nhân (WebKitGTK có download API riêng; Servo/CEF qua helper — cần agent J/core xác nhận đường sự kiện), (2) nút toolbar + badge trạng thái, (3) popover bubble danh sách gần đây, (4) trang/dialog danh sách đầy đủ + Ctrl+J.
- UI bubble dùng lại mẫu popover menu hiện tại (bo 16px, hàng file + trạng thái + nút mở thư mục); tiến trình dạng thanh mảnh trong hàng, không cần vòng tròn animate phức tạp trên GTK3 CSS.
- Không đặt nút Downloads giả trước khi core có dữ kiện; menu chính chỉ thêm mục khi tính năng chạy thật.

## 9. Settings và motion

### Settings

- Chrome Settings hiện tại là trang có sidebar trái dài: You and Google, Autofill and passwords, Privacy and security, Performance, AI in Chrome, Appearance, Search engine, Default browser, On startup, Languages, Downloads, Accessibility, System, Reset settings (theo mô tả thứ cấp khi so với bản Canary thử nghiệm). [S13]
- Các mục liên quan trực tiếp tới ShadowBrowser: Appearance (Tab position, split drag-and-drop, hiện RAM trên hover tab), Performance (Memory Saver + danh sách site luôn active), Downloads (thư mục lưu, hỏi nơi lưu, hiện khi xong), On startup (NTP / tiếp tục phiên / trang cụ thể). [S4][S6][S11][S12]
- ShadowBrowser settings là dialog một cột với spin số thô (sleep giây, awake, renderer). Đề xuất tiến hóa thành **dialog hai cột** (mục lục trái: Giao diện / Nhân & hiệu năng / Tải xuống / Khởi động / Dữ liệu & nhập Chrome) khi số setting tăng; nhãn người dùng thay số thô bằng mức (Tiết kiệm RAM / Cân bằng / Luôn sẵn sàng) ánh xạ xuống trần cứng 300/4/2 sẵn có ở core, giữ spin trong mục Nâng cao.
- Thêm ô tìm setting chỉ khi số mục đủ lớn; làm sớm là thừa.

### Motion

- Material 3: duration token short 50–200 ms, medium 250–400 ms, long 450–600 ms; cặp gợi ý: enter dùng decelerate, exit dùng accelerate ngắn hơn, chuyển tại chỗ dùng standard. [S19] Hệ motion physics/spring của M3 Expressive thay dần easing+duration trên Android/Compose, nhưng GTK3 CSS không có spring — chỉ lấy **nhịp** (nhanh, ít nảy cho UI utilitarian), không sao chép cơ chế. [S20]
- GTK3 hỗ trợ CSS transition cho thuộc tính animatable và `@keyframes`; `GtkStack`/`GtkRevealer` có transition slide/fade và tôn trọng `gtk-enable-animations` của hệ thống. [S18][S21]
- ShadowBrowser đã đúng hướng: 120–180 ms ease-out cho paint, `:active` tức thì, toast 160 ms. Việc còn lại là **token hóa** (đặt tên mức: hover 120, focus 160, popover/toast 160–200, chuyển bố cục 200–250) và tôn trọng giảm chuyển động: nếu `gtk-enable-animations` tắt thì duration về 0.
- Chuyển tab: không slide toàn trang (viewport nhân vẽ lại tốn, dễ lộ khung trống); nếu thêm thì crossfade 120–150 ms chỉ cho trang internal/NTP, tab web giữ cắt tức thì như Chrome cảm nhận. Đóng tab: Chrome có "delayed tab resizing" để tab kề không nhảy dưới con trỏ khi đóng liên tục (ghi nhận ở Chrome 158 Googlebook) — ý tưởng đáng mượn cho tab strip ngang: giữ nguyên bề rộng strip một nhịp ngắn sau khi đóng. [S22]

## 10. Bảng ưu tiên patch nhỏ từ v0.1.6

Thang 1–5: Tác động = lợi ích người dùng cảm nhận; Dễ = ít code/ít chạm kiến trúc; Rủi ro = khả năng hồi quy (5 = cao). Ưu tiên = tác động + dễ − rủi ro, chỉ để xếp thứ tự tương đối. Version bám roadmap trong `docs/CHANGELOG-OVERNIGHT.md`, điều chỉnh khi bằng chứng code đổi.

| # | Patch đề xuất | Version gợi ý | Tác động | Dễ | Rủi ro | Ghi chú kiểm chứng |
|---|---|---|---:|---:|---:|---|
| 1 | Menu chính: `⋮`, icon, separator theo nhóm, nhãn phím tắt thật | v0.1.6 | 4 | 5 | 1 | Screenshot menu mở |
| 2 | Omnibox: badge nhân trong ô, gợi ý thêm bookmark + tab đang mở vào model hiện tại | v0.1.6 | 4 | 4 | 2 | Test xếp hạng core + screenshot dropdown |
| 3 | NTP chế độ Gọn (search + shortcut) cạnh Dashboard, lưu lựa chọn | v0.1.6–v0.1.7 | 4 | 3 | 2 | Screenshot hai chế độ, đo thời gian mở tab mới |
| 4 | Tab context menu tối thiểu (đóng, đóng tab khác, sao chép URL, chọn nhân) | v0.1.7–v0.1.8 | 4 | 4 | 2 | Screenshot + test action dispatch |
| 5 | Motion token + tôn trọng `gtk-enable-animations`; giữ nguyên nhịp 120–180 ms | v0.1.7 | 2 | 5 | 1 | So sánh screenshot, không đổi layout |
| 6 | Shortcut NTP sửa được (thêm/xóa, My shortcuts vs Most visited) | v0.2.x | 3 | 3 | 2 | Test core lưu shortcut |
| 7 | Tách tab-strip host + setting `tab_position` (chuẩn bị, chưa bật dọc) | trước v0.2.2 | 2 | 3 | 3 | Test reparent không mất signal, screenshot ngang không đổi |
| 8 | Vertical tabs bản đầu + rail thu gọn badge nhân + resize | v0.2.2 | 5 | 2 | 4 | Screenshot dọc/rail/ngang, resize nhân Servo/CEF, restore bố cục |
| 9 | Omnibox popover tùy biến + `@tabs/@bookmarks/@history` + Switch-to-tab | v0.3.0 | 5 | 2 | 3 | Test logic gợi ý, phím mũi tên/Enter/Alt+Enter |
| 10 | Split view spike logic `active_pane` (core, test thuần) | trước v0.2.4 | 3 | 3 | 3 | Unit test sleep/focus/toolbar theo pane |
| 11 | Split view 2 pane internal + WebKitGTK, popover quản lý view | v0.2.4 | 5 | 1 | 5 | Screenshot split, resize pane, đóng/tách/đổi chỗ, session restore |
| 12 | Downloads: core sự kiện → nút toolbar + bubble → trang danh sách Ctrl+J | v0.3.2 | 5 | 1 | 4 | Tải file thật từng nhân, pause/resume/cancel, mở thư mục |
| 13 | Settings hai cột theo mục + mức RAM người dùng, spin vào Nâng cao | v0.4.0 | 3 | 3 | 2 | Screenshot từng mục, settings cũ đọc lại đúng |
| 14 | Split cho Servo/CEF + kéo tab tới mép tạo split | sau v0.2.4 | 4 | 1 | 5 | Chỉ khi pane model ổn định qua QA dài |

Không nên làm: sao chép Settings Refresh Canary chưa Stable [S13]; hàng nút tròn M3 Expressive của Android như thể là desktop [S17]; slide animation toàn trang khi chuyển tab; nút/mục menu cho tính năng chưa tồn tại.

## 11. Nguồn

- [S1] Chrome Releases — Stable Channel Update for Desktop (159.0.8154.107/.108, 15/12/2026): https://chromereleases.googleblog.com/2026/12/stable-channel-update-for-desktop_0515809033.html
- [S2] Google Blog — Get more done with new vertical tabs and immersive reading mode in Chrome (7/4/2026): https://blog.google/products-and-platforms/products/chrome/new-chrome-productivity-features/
- [S3] 9to5Google — Google Chrome rolling out vertical tabs, fullscreen reading mode (7/4/2026): https://9to5google.com/2026/04/07/google-chrome-vertical-tabs/
- [S4] TabOverview — Chrome vertical tabs: how to turn them on and off (tổng hợp Chrome Help, cập nhật 30/11/2026): https://taboverview.com/blog/vertical-tabs-in-chrome
- [S5] Google Chrome Help — Use split view for multitasking in Chrome: https://support.google.com/chrome/answer/16971124?hl=en-IO&ref_topic=7439636
- [S6] Tabsurface — Chrome Split View: how to use it, shortcuts and limits (tổng hợp Chrome Help, cập nhật 23/11/2026): https://tabsurface.com/blog/chrome-split-view
- [S7] 9to5Google — Chrome getting Material You redesign for its 15th birthday (7/9/2023): https://9to5google.com/2023/09/07/chrome-material-you-redesign/
- [S8] MiniTool — Chrome Menu Bar: Click the Three-Dot Icon to Find Everything: https://www.minitool.com/news/chrome-menu.html?amp
- [S9] ExtensionWise — Chrome Address Bar Shortcuts: @tabs, Site Search & Keys (kiểm chứng 11/2026): https://extensionwise.com/guides/chrome-address-bar-shortcuts-and-keyboard-tricks/
- [S10] Google Chrome Help — Customize your New Tab page in Chrome: https://support.google.com/chrome/answer/11032183?sjid=13110606153081608312-AP
- [S11] gHacks — Chrome Download Bubble: Show Downloads When They're Done (cập nhật 8/11/2026): https://www.ghacks.net/2023/08/03/chrome-displays-downloads-at-the-top-now-here-is-how-to-restore-the-old-behavior/
- [S12] Chrome Story — 52 Google Chrome Tips and Tricks (bản 2026, kiểm chứng Chrome 151): https://chromestory.com/2019/12/google-chrome-tips-and-tricks/
- [S13] Windows Forum — Google Chrome Tests Settings Redesign: New Home Page and General Menu in Canary: https://windowsforum.com/news/google-chrome-tests-settings-redesign-new-home-page-and-general-menu-in-canary.457176/
- [S14] TabOverview — When did Chrome add tab groups, split view and more? A timeline (cập nhật 20/11/2026): https://taboverview.com/research/chrome-tab-features-timeline
- [S15] 9to5Google — Chrome 159 for Googlebook brings 11 new features & improvements (15/12/2026): https://9to5google.com/2026/12/15/chrome-159-googlebook/
- [S16] JM TechPower — Update Chrome to 159.0.8154.112/.113 (17/12/2026): https://jmtechpower.com/article/312
- [S17] 9to5Google — Chrome for Android rolls out M3 Expressive redesign (26/10/2025): https://9to5google.com/2025/10/26/chrome-141-android-m3-expressive-redesign/
- [S18] gtk-rs — Stack in gtk (GTK3): https://gtk-rs.org/gtk3-rs/stable/0.18/docs/gtk/struct.Stack.html
- [S19] Material Design 3 — Easing and duration: https://m3.material.io/styles/motion/easing-and-duration
- [S20] Material Design 3 — Motion overview: https://m3.material.io/m3/pages/motion-overview/
- [S21] GTK 3.0 — CSS Overview: https://docs.gtk.org/gtk3/css-overview.html
- [S22] GbookHub — Chrome 158 Googlebook Release Notes: https://gbookhub.io/articles/googlebook-chrome-158-release-notes
