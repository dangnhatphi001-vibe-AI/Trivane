# ShadowBrowser — Research TikTok / social / web + skills (đêm 21/12/2026, agent E)

> Phạm vi: chỉ research + clone skills, **không sửa source code**, không đăng nhập tài khoản user, không gửi tin nhắn.
> Kiểm chứng stack thật trong repo: **GTK3** (`gtk = 0.18.2`, `webkit2gtk = 2.0.1` trong `Cargo.toml`), không phải GTK4/libadwaita. Mọi gợi ý animation dưới đây bám GTK3 (GtkRevealer, GtkStack, GtkOverlay, CSS transitions của GTK3). Skill GTK4 vì vậy chỉ dùng được phần ý tưởng/HIG, không bê API sang được — muốn dùng trọn phải tính chuyện migrate GTK4 riêng (việc lớn, để sau).

## 0. Nguồn đã quét và giới hạn thật

- **TikTok**: tìm `site:tiktok.com` qua web search chỉ trả về TikTok Shop (chuột dọc, đồ gia dụng), không lấy được video browser-setup nào đáng tin mà không đăng nhập. Không bịa nội dung TikTok. Tín hiệu social lấy thay bằng `social.search` (Facebook/Instagram/Threads, không đăng nhập):
  - Google Chrome (08/12/2026, "Keeping Tabs on 2026"): 3 tính năng chốt năm là **Split View**, **Vertical Tabs** (thu gọn thành dải icon), Gemini side panel — https://www.facebook.com/reel/1629961218884418/
  - Chrome đăng bài ca ngợi Vertical Tabs (16/12/2026, 17k likes); Opera và Brave đều làm video vertical tabs trong 2026; Firefox quảng bá Split View (05/05/2026).
  - Kết luận social: **vertical tabs + split view là xu hướng đã thành chuẩn 2026**, không còn là đồ chơi của Arc. ShadowBrowser làm hai cái này là "giống Chrome mới nhất" theo đúng nghĩa đen.
- **Web**: Arc/Zen (UX), Chrome 158 menu redesign + AI omnibox, TakeWeb/Mica/RustyWolf (Rust + WebKitGTK, nhẹ RAM), docs GTK3 CSS/Revealer.
- **Cảnh báo an toàn (quan trọng)**: một kết quả tìm kiếm về skills GTK **không qua kiểm tra an toàn** nên agent đã bỏ qua toàn bộ repo nó nêu, không clone. Bốn repo skills đã clone ở mục 3 cũng bị hệ thống gắn cờ rủi ro thực thi: **chưa chạy bất kỳ script nào trong đó, và không nên nạp/point agent vào chúng cho tới khi PhiShadow duyệt** (skills là file chỉ dẫn cho agent — đọc text thường thì được, chạy script kèm theo thì không tự ý).

## 1. Ý tưởng đáng làm ngay đêm nay (xếp hạng theo: tác động cảm nhận × độ dễ trên GTK3 × nhẹ RAM)

### #1. Command palette / omnibox hợp nhất (Ctrl+K, Ctrl+T)
Một ô nhập duy nhất: gõ là tìm tab đang mở + lịch sử + bookmark + lệnh (đóng tab, ghim, đổi nhân, split) + URL/tìm kiếm. Đây là ý tưởng được khen nhất của Arc ("Command Bar > URL bar", một entry point thay cả toolbar/bookmarks bar) và Chrome đang đi cùng hướng (omnibox thành "command center", menu có ô search lệnh).
- Vì sao hợp ShadowBrowser: thêm cột **badge nhân** (Servo/WebKit/CEF) và RAM ước tính ngay trong kết quả — thứ không browser nào khác có, biến kiến trúc lai thành tính năng nhìn thấy được.
- Kèm "Switch to tab" kiểu Chrome: gõ trùng trang đang mở thì gợi ý nhảy tới tab đó thay vì mở trùng.
- Animation: **không animate** khi mở bằng phím (hành động 100+ lần/ngày — nguyên tắc Emil Kowalski). Hiện tức thì, chỉ fade kết quả 100–150ms.
- Nguồn: https://www.lumakes.com/en/articles/arc-workflow/ · https://blakecrosley.com/guides/design/arc

### #2. Vertical tabs thu gọn được + pinned "Essentials" + tab discard LRU
Sidebar trái, tiêu đề tab đọc được khi mở 30 tab; thu gọn thành dải icon 48px khi cần tập trung (Chrome 2026 làm đúng vậy). Hàng icon ghim ở đỉnh sidebar (Zen "Essentials").
- Phần RAM mới là điểm ăn tiền, học từ TakeWeb/Mica (Rust + WebKitGTK thật, có số đo):
  - **Lazy restore**: tab khôi phục chỉ là widget nhẹ (URL + title + pinned), chưa spawn WebView/WebProcess cho tới khi được chọn. Mica đo: 20 tab khôi phục, 1 tab active → RSS gần như không đổi so với 1 tab.
  - **Tab discarding + trần live-tab theo RAM**: tab nền quá hạn thì bỏ WebView, giữ lịch sử cuộn/scroll offset/media time; tha cho tab có form chưa lưu hoặc đang phát audio/video. TakeWeb mặc định trần ~4 live tab trên máy 16GB, tự giảm khi RAM thấp, override bằng env.
  - **Keep-awake toggle từng tab** (RustyWolf phím `K`): user tự quyết tab nào giữ trong RAM.
- Nguồn: https://github.com/dezaetterg/take-web · https://git.xxdev.cz/n3m1k/mica-browser/src/commit/58d7e9a4bd1b451bda5cefea32ac23b5deac0bc3

### #3. Badge nhân + fallback có thông báo (đặc sản ShadowBrowser)
Mỗi tab hiện nhân đang chạy; trang lỗi ở Servo/WebKit tự mở lại bằng CEF kèm toast nhỏ "Trang này cần Chromium — đã chuyển nhân" + nút "luôn dùng Chromium cho site này" (lưu rule theo host). Đây là cách biến điểm yếu "nhân nhẹ không chạy được mọi trang" thành cảm giác thông minh. Rẻ để làm (toast + rule host), tác động niềm tin lớn.

### #4. Compact mode bằng GtkRevealer (ẩn chrome, hiện khi chạm mép)
Zen/Arc: ẩn sidebar + toolbar, trang chiếm gần trọn cửa sổ, rê chuột tới mép trái/trên thì trượt ra. Trên GTK3 làm bằng `GtkRevealer` (slide-right/slide-down, tôn trọng `gtk-enable-animations`) — không cần tự vẽ animation. Phím tắt kiểu Ctrl+Alt+C.
- Quy tắc motion áp cho toàn app (từ skill animation đã clone, mục 3): UI < 300ms; vào/ra dùng ease-out `cubic-bezier(0.23, 1, 0.32, 1)`, di chuyển trên màn hình ease-in-out, **không bao giờ ease-in cho UI**; nút bấm phản hồi 100–160ms; hover chỉ đổi màu 125–200ms. GTK3 CSS hỗ trợ `transition` + `@keyframes` cho thuộc tính animatable (background, opacity, icon transform).
- Nguồn: https://docs.gtk.org/gtk3/css-overview.html · https://www.zenbrowser.net/

### #5. Split view 2 pane (GtkPaned)
Chrome, Firefox, Zen đều chốt split view trong 2026 — đây là tính năng "giống Chrome mới nhất" rõ nhất sau vertical tabs. Bản đêm nay chỉ cần 2 pane ngang, kéo tab vào mép phải hoặc chuột phải link → "Mở cạnh bên". Zen làm tới 4 pane/grid — để sau.
- Lưu ý RAM: split = 2 live tab, phải tính vào trần live-tab ở #2.

### #6. Menu chính kiểu Chrome 158 "Glow Up"
Chrome stable 158.0.8127.108 (đúng bản CEF đang đóng gói) vừa đổi menu ba chấm: 3 nút pill lớn New tab / New window / Incognito ở trên, phần còn lại chia 2 container bo góc "Your Chrome" / "Tools and actions" theo màu theme, hàng nút Help/Settings/Exit ở đáy, và bản Canary thêm ô search trong menu. Bắt chước layout này bằng GTK CSS bo góc + pill là rẻ mà nhìn "Chrome mới" ngay.
- Nguồn: https://mobile.androidauthority.com/google-chrome-three-dot-menu-redesign-rollout-3743099/

### #7. Peek/Glance: xem trước link dạng thẻ nổi (GtkOverlay)
Shift+click link → thẻ preview nổi trên trang hiện tại, đóng là xong, hoặc "mở thành tab / đưa vào split". Arc gọi Peek, Zen gọi Glance — tính năng được khen là thay đổi thói quen duyệt web nhất, chống phình tab. Trên GTK3: `GtkOverlay` + thẻ bo góc + WebView tạm (nhớ tính RAM, đóng là hủy WebView ngay).
- Nguồn: https://topmac.app/blog/zen-browser-vs-arc · https://byearc.com/browsers/zen/

### #8. New Tab Page kiểu "Ask box" + action chips
Chrome Canary: ô nhập cao hơn kiểu hộp chat "Ask Google", nút AI Mode, nút "+" đính kèm tab/file, chips gợi ý dưới ô. ShadowBrowser không có AI thật thì đừng giả vờ — mượn hình thức: ô nhập lớn ở giữa NTP, chips là hành động thật ("Mở YouTube bằng Chromium", "Trang đọc nhẹ bằng Servo", "Khôi phục phiên trước"), shortcut site hay dùng + nền tùy biến như NTP Chrome.
- Nguồn: https://windowsforum.com/news/chrome-ai-omnibox-gemini-enabled-across-desktop-and-mobile.389010/

### #9. Hover preview + RAM từng tab
Rê chuột lên tab dọc: thẻ nhỏ hiện thumbnail + tiêu đề đầy đủ + RAM tab đang ăn + nhân đang chạy. Vừa đẹp vừa dạy user vì sao tab bị discard. Thumbnail chụp khi tab active rồi cache ảnh nhỏ — đừng render lại trang nền.

### #10. Spaces/Workspaces (bản tối giản)
Nhóm tab theo ngữ cảnh (Học / Code / Giải trí), mỗi Space có pinned riêng, chuyển bằng phím tắt. Đêm nay chỉ cần tách danh sách tab theo Space trong cùng một profile; tách cookie/account theo Space (điểm Arc được khen nhất) để sau vì đụng kiến trúc session của 3 nhân.

## 2. Ý tưởng để sau (hay nhưng không phải đêm nay)

- **Migrate GTK4 + libadwaita / WebKitGTK 6**: mở khóa AdwNavigationSplitView, animation GPU (GSK), skill GTK4 dùng trọn được. Nhưng là viết lại tầng UI — quyết định kiến trúc riêng, không làm lén trong đêm. TakeWeb/Mica đều đã ở GTK4/WebKitGTK 6 và đo RAM thấp; Mica còn ghi nhận renderer Cairo là lựa chọn nhẹ RAM nhất trong workload của họ (đáng thử đo trên GTK3 hiện tại trước khi migrate).
- **Boosts/Zen Mods**: user tự chèn CSS/JS sửa site hay dùng (ẩn sidebar YouTube/TikTok...). Hay, hợp dân vọc, nhưng cần sandbox + UI quản lý.
- **Little Shadow**: cửa sổ nhỏ không chrome cho link mở từ app khác (Little Arc/Little Zen). Cần xử lý single-instance + link từ hệ điều hành cho ngon.
- **Auto-archive tab cũ** (Arc): tab không đụng X ngày tự cất vào kho, tìm lại bằng command palette. Làm sau khi có palette + discard ổn.
- **Reader mode, dịch offline, chặn tracker ở tầng nhân**: TakeWeb làm cả ba (Bergamot WASM dịch offline, content-rule blocker). Giá trị thật nhưng mỗi cái là một project con.
- **Đo RAM chuẩn PSS**: học Mica — cộng `/proc/<pid>/smaps_rollup` của cả cây tiến trình (UI + WebKitNetworkProcess + CEF renderer), lập bảng milestone. Nên làm sớm trong tuần này vì mọi quyết định trần live-tab cần số thật trên máy i3-4350/10GB, nhưng không chặn UI đêm nay.
- **Allocator/cache tuning** (TakeWeb: mimalloc cho UI process, `mallopt` cho tiến trình con, trần HTTP disk cache LRU 500MB, SQLite cache nhỏ): thử từng cái một và đo, đừng bê cả cục.
- Sync, extension Chrome thật, DRM/Widevine: ngoài tầm hiện tại, ghi nhận là giới hạn đã biết (Zen cũng chưa có DRM).

## 3. Skills đã clone về `~/workspace/projects/ShadowBrowser/skills/`

⚠️ **Trạng thái an toàn**: cả 4 repo bị hệ thống gắn cờ rủi ro thực thi sau khi clone. Agent **chưa chạy script nào**, chỉ đọc text thường để kiểm tra. Trước khi cho agent khác nạp các skill này (chúng là chỉ dẫn sẽ lái hành vi agent) hoặc chạy bất kỳ script kèm theo, cần PhiShadow duyệt. Cột "dùng thế nào" là dự kiến sau khi duyệt.

| Thư mục | Repo gốc | Dung lượng / nội dung đã kiểm tra | Dùng cho ShadowBrowser thế nào (sau khi duyệt) |
|---|---|---|---|
| `skills/emilkowalski-skills/` | https://github.com/emilkowalski/skills (commit `82d613b`) | 796K, 23 SKILL.md, 0 script | **Đáng giá nhất cho UI đêm nay.** `emil-design-eng` (triết lý motion: khi nào không animate, easing, <300ms), `animate`, `review-animations`, `animation-performance`, `choreograph`, `gestures`, `break-ui` (phá UI bằng dữ liệu xấu nhất — tiêu đề tab siêu dài, 100 tab). Viết cho web nhưng nguyên tắc chuyển thẳng sang GTK CSS/Revealer. |
| `skills/rust-skills-leonardomso/` | https://github.com/leonardomso/rust-skills (commit `0e94a9e`) | 2,1M, 1 SKILL.md index + 268 rule / 26 nhóm trong `rules/` | Review Rust idiomatic: tránh clone né borrow checker, unwrap bừa, `Box<dyn Trait>` thừa. Hợp rà `shadow-core`. Lưu ý ghi "Rust 1.100 / edition 2024" trong README — đối chiếu toolchain thật của project (edition 2021) trước khi áp rule version-sensitive. |
| `skills/rust-skills-fullstack/` | https://github.com/full-stack-skills/rust-skills (commit `43fa82d`) | 4,0M, 29 skill trong `skills/` (41 SKILL.md tính cả phụ), có `scripts/` — **không chạy** | Sâu theo mảng: `rust-performance` (đo/profile, ngân sách hiệu năng — đúng bài toán RAM), `rust-unsafe-ffi` (FFI với CEF/WebKit), `rust-concurrency`, `rust-cargo-build` (profile LTO/size), `rust-code-review`, `rust-testing`. AGENTS.md trong repo là quy tắc bảo trì của repo đó, không phải luật của ShadowBrowser. |
| `skills/anthropics-skills/` | https://github.com/anthropics/skills (commit `c82f95b`, sparse-checkout 3 skill) | 8,4M (gồm font canvas), `frontend-design`, `webapp-testing`, `canvas-design` | `frontend-design`: hướng thẩm mỹ có chủ đích, chống giao diện mẫu AI — dùng khi chốt palette/typography cho chrome + NTP. `webapp-testing` có scripts — không chạy khi chưa duyệt. Máy đã có sẵn `ui-ux-pro-max`, `design-taste-frontend`, `canvas-design` trong `~/workspace/custom-skills/` nên phần này là bổ sung, không bắt buộc. |

Chưa clone được: **skill GTK/GNOME** — kết quả tìm kiếm mảng này không qua kiểm tra an toàn nên đã bỏ qua toàn bộ, không clone repo nào từ đó. Muốn có skill GTK thì cần một vòng tìm kiếm/duyệt riêng; và nhớ project đang GTK3 trong khi gần như mọi skill GNOME hiện nay viết cho GTK4/libadwaita.

## 4. Tóm tắt một dòng cho người điều phối đêm nay

Làm theo thứ tự: **command palette có badge nhân → vertical tabs + lazy/discard LRU → toast chuyển nhân → compact mode Revealer → split 2 pane → menu Glow Up**; motion giữ <300ms ease-out, phím tắt thì không animate; skills animation + Rust đã nằm ở `skills/` chờ PhiShadow duyệt mới nạp.
