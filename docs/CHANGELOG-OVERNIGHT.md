## v0.4.22 — 24/12/2026

- **Extension không còn ép Chromium cho mọi trang**: trước đây bật extension (Adblock Plus) là router bắt mọi trang đi Chromium và chuyển nhân thủ công cũng bị ghi đè — mất sạch ý nghĩa đa nhân. Nay trang route theo trọng lượng như thường (nhẹ Servo, thường WebKit, nặng/YouTube/mạng xã hội Chromium), extension chỉ chạy trên trang Chromium, chuyển nhân thủ công luôn thắng và lý do route ghi rõ trang không có extension khi ép nhân nhẹ. Đánh đổi: trang WebKit/Servo không được Adblock Plus chặn quảng cáo.

## v0.4.21 — 23/12/2026

- **Hết icon "Chromium-browser" riêng trên dock**: ghim danh tính cửa sổ cả ba lớp — shell GTK đặt prgname/app_id `shadowbrowser` trước khi tạo cửa sổ, helper CEF truyền `--class=shadowbrowser --name=Trivane` cho Chromium và nuốt relaunch singleton (`OnAlreadyRunningAppRelaunch`) để Chromium không tự tạo cửa sổ top-level khi mở lại app, `scripts/install.sh` bổ sung `StartupWMClass=shadowbrowser` còn thiếu (bản .deb đã có). Mọi cửa sổ nhân/CEF giờ gom dưới một icon Trivane.

## v0.4.20 — 23/12/2026

- **Ẩn danh thật**: Ctrl+Shift+N / menu ⋮ / `shadowbrowser --private [url]` mở tiến trình riêng, hồ sơ + cache tạm dưới `XDG_RUNTIME_DIR` (tmpfs, 0700) xoá sạch khi đóng; cả ba nhân Servo/WebKit/CEF dùng hồ sơ tạm, không ghi lịch sử/phiên, extension tắt, badge "🕶 Ẩn danh" + title "Trivane Ẩn danh". Chặn copy dữ liệu Servo legacy vào cửa sổ ẩn danh.
- **Tốc độ cuộn ngang Chrome**: GNOME/Wayland không có cài đặt tốc độ cuộn chuột để kế thừa (tốc độ con trỏ không ảnh hưởng bánh xe). Chuẩn hoá 120px/nấc ở 100% (cũ: CEF/Servo 90px, smooth 70px, WebKit ~81px native + bù delta phụ), CEF chuyển sang `SendWheelEvent` PIXEL granularity để Chromium animate đà cuộn + Ctrl+wheel zoom/Shift+wheel ngang, touchpad PRECISE + phase. Cài đặt mới "Tốc độ cuộn chuột" 50–300% (Hiệu suất), lưu bền; sửa luôn download_connections/download_max_connections/doh_cloudflare trước đây không được lưu.

## v0.4.19 — 23/12/2026

- Đổi tên hiển thị ShadowBrowser → **Trivane** (desktop Name, title cửa sổ, trang chủ, About/Cài đặt, README). Giữ nguyên package/binary/profile `shadowbrowser` (`~/.local/share/shadowbrowser`) để không mất dữ liệu/đăng nhập; logo mẫu C ba lớp giữ nguyên.

# ShadowBrowser — changelog cày liên tục đêm 21–22/12/2026

Nguyên tắc PhiShadow chốt 23:54: **patch nhỏ nối tiếp** v0.1.1 → v0.1.2 → v0.1.3 → v0.1.4..., không nhảy version lớn cho đẹp số. Mỗi patch chỉ chứa một cụm thay đổi mạch lạc. Trước mỗi patch ghi suy luận sâu ngắn gọn: vấn đề hiện tại, bằng chứng, thay đổi nhỏ nhất hiệu quả nhất, rủi ro hồi quy, cách kiểm chứng. Mỗi patch phải test/build xanh; chạm UI/engine phải có screenshot hoặc bằng chứng chạy thật. Chỉ lên v1.0.0 khi chất lượng thật sự xứng đáng.

## Roadmap patch dự kiến (điều chỉnh theo bằng chứng code)
- v0.1.1 — session restore/save nối UI: tab nền ngủ, tối đa 1 renderer khi khôi phục.
- v0.1.2 — apply_sleep + settings trần cứng 300/4/2 khớp UI.
- v0.1.3 — history_suggestions vào omnibox.
- v0.1.4 — focus viewport Servo/CEF khi chuyển tab.
- v0.1.5 — watchdog Servo không gia hạn vô hạn.
- v0.1.6 — polish Chrome shell/NTP vòng 1 + screenshot so sánh.
- v0.1.7 — QA baseline RAM/CPU/PSS + fixture mở rộng.
- v0.1.8 — lõi command palette (logic + test).
- v0.1.9 — UI command palette Ctrl+K mở/đóng/tìm tab.
- v0.2.0 — palette badge nhân/RAM + switch-to-tab hoàn chỉnh.
- v0.2.1 — toast chuyển nhân khi fallback + rule host.
- v0.2.2 — vertical tabs bản đầu.
- v0.2.3 — vertical tabs lazy restore/discard LRU.
- v0.2.4 — split view 2 pane nếu kiến trúc cho phép an toàn.
- v0.2.5 — tab group/màu/pin/keep-awake.
- v0.3.0 — omnibox gợi ý history/bookmark/search hoàn chỉnh.
- v0.3.1 — find in page + zoom + menu trang.
- v0.3.2 — downloads manager.
- v0.3.3 — bookmark bar/folder.
- v0.3.4 — history page.
- v0.4.0 — settings Chrome-like + theme sáng/tối.
- v0.4.1 — hiệu ứng mở/đóng/chuyển tab <300ms.
- v0.5.0 — hiệu năng từng nhân, renderer budget, release đo số.
- v0.6.0 — import Chrome/extension/vault/quyền trang hoàn thiện luồng an toàn.
- v0.7.0 — polish/accessibility/phím tắt.
- v0.8.0 — đóng gói/installer/README.
- v0.9.0 — hardening, sửa lỗi thị giác, kiểm chứng dài.
- v1.0.0 — chỉ khi đủ dùng hằng ngày ổn định.

## Suy luận + kết quả từng patch

### v0.1.1 — Session restore/save
- Vấn đề: core đã có snapshot/restore nhưng báo cáo qua đêm ghi UI chưa nối; mở lại trình duyệt có nguy cơ mất phiên hoặc spawn nhiều renderer.
- Bằng chứng: `docs/OVERNIGHT-2026-12-21.md` mục còn lại #1; core `storage.rs` có save/load session, `tab.rs` restore tab nền asleep.
- Thay đổi nhỏ nhất: nối đúng luồng load lúc khởi động + save khi tab/URL/active thay đổi và khi đóng; tab nền khôi phục dạng ngủ.
- Rủi ro: ghi DB quá thường xuyên, khôi phục URL nội bộ/trang lỗi, spawn renderer hàng loạt.
- Kiểm chứng: unit/integration test session, cargo test/build, GUI screenshot nếu chạm UI, kiểm tra số renderer sau restore.
- Trạng thái: đang làm (agent A). Các agent B–E làm chuẩn bị độc lập cho patch sau, không gộp bừa vào v0.1.1 khi tích hợp.

### Tăng song song 23:56
PhiShadow yêu cầu chia mạnh, không tiết kiệm token đêm nay. Đã thêm agent F performance, G research Chrome UI, H bảo mật/import/vault, I accessibility/phím tắt, J downloads/bookmarks/history core, K vertical tabs/split/workspace. Mỗi agent phạm vi file riêng; coordinator hợp nhất từng patch và kiểm chứng độc lập.

### v0.1.8 — Lõi command palette (agent C hoàn thành, chờ tích hợp UI ở patch sau)
- Vấn đề: dữ liệu tab/history/bookmark/lệnh rải rác, UI tự xếp hạng sẽ không test được.
- Thay đổi: `crates/shadow-core/src/palette.rs` thuần logic, xếp hạng tab > bookmark > history > lệnh > URL/search, switch-to-tab dedupe, badge Servo/WebKit/CEF/Internal/Asleep, RAM Option, tìm tiếng Việt không dấu, prefix `>`/`@`, action enum đóng/ghim/đổi nhân/split.
- Rủi ro: engine chưa được UI cấp thì badge tạm WebKit; tab ngủ badge Asleep thắng engine; split chưa có hạ tầng pane.
- Kiểm chứng agent C: palette 17/17, toàn shadow-core 84/84. Coordinator sẽ test độc lập khi chốt patch.

### v0.1.4 — Focus viewport khi chuyển tab (agent B)
- Vấn đề/bằng chứng: select_tab chỉ grab WebKit; Servo/CEF đã load chọn lại thì phím không vào trang, thêm race Ready/idle chụp trạng thái cũ.
- Thay đổi: API focus_viewport_tab/focus_webkit_tab retry 16ms×10 có guard active/seq/address-bar; Ready đồng bộ trạng thái hiện tại. Điểm nối còn cần ở tabs.rs select_tab/focus_page_of.
- Kiểm chứng: cargo check xanh; shadowbrowser lib test 10/10. Chưa GUI test Wayland thật.

### v0.1.5 — Watchdog Servo (agent B)
- Vấn đề/bằng chứng: tick gia hạn deadline Servo 25s vô hạn, tab treo Loading không fallback.
- Thay đổi: trần cứng độc lập ~69s mặc định + API servo_watchdog_overdue grace một lần rồi fail; điểm nối còn cần ở mod.rs tick.
- Kiểm chứng: unit test grace/seq/deadline trong 10/10 lib test; chưa test Servo treo thật.

### v0.1.6 — Polish Chrome shell/NTP (agent E)
- Vấn đề/bằng chứng: screenshot tab chưa pill thật, omnibox focus quá gắt, menu chưa style, shortcut card ngang hover reflow, card engine viền xanh đặc.
- Thay đổi: style.rs/home.rs pill tab, focus ring mỏng, menu/tooltip, NTP tile dọc icon tròn không reflow, badge nhân trên card, motion paint-only 120–180ms, active không animate.
- Rủi ro: CSS GTK3 chưa validate bằng screenshot; cửa sổ hẹp tile có thể clip; popup menu góc bo.
- Kiểm chứng: cargo check -p shadowbrowser xanh; cần screenshot 5 trạng thái ở patch QA.

### Audit bảo mật/import/vault (agent H)
- Không Critical import lén/plaintext; consent từng loại mặc định tắt, mật khẩu AES-256-GCM trước DB, SQL parameterized, WebKit deny permission.
- P0 cần patch nhỏ: clipboard tự xoá/xác thực lại, temp import an toàn chống symlink, reset consent khi đổi profile/loại dữ liệu, không ghi đè mật khẩu âm thầm, strip userinfo URL, permission CEF/Servo, extension env validate.
- Chi tiết: docs/SECURITY-AUDIT-OVERNIGHT.md.

### Research Chrome UI (agent G)
- Chrome cuối 2026: Material shell + split view + vertical tabs; ShadowBrowser đã đúng lớp vỏ, thiếu hành vi: tab context menu, downloads, omnibox bookmark/tab suggestions, menu icon/nhóm/phím tắt, settings 2 cột, NTP gọn.
- Vertical/split rủi ro kiến trúc cao: tách tab-strip host trước, split spike active_pane, bản đầu internal+WebKit.
- Chi tiết 14 patch ưu tiên: docs/CHROME-UI-RESEARCH.md.

### v0.1.1–v0.1.3 — Session/sleep/suggestions (agent A)
- v0.1.1: UI nối save/load/restore session; tab nền placeholder asleep, chỉ active spawn renderer; lưu theo sự kiện + shutdown, title debounce qua tick.
- v0.1.2: tick/apply_settings dùng apply_sleep, sleep_tab idempotent release engine; settings spin lấy trần core 300/4/2.
- v0.1.3: EntryCompletion history_suggestions tối đa 8, inline tắt, chỉ refill khi focus.
- Kiểm chứng agent A: cargo check xanh, shadowbrowser lib 10/10; CEF integration fail môi trường và 1 palette test fail tại thời điểm song song cần coordinator kiểm lại.
- Coordinator đã nối điểm focus v0.1.4 vào select_tab/focus_page_of và watchdog v0.1.5 vào tick.

### Accessibility/phím tắt (agent I)
- Phát hiện: viewport nuốt Ctrl/Alt và Stop propagation nên Ctrl+T/W/L/R không chạy khi focus trong trang; toolbar/tab can_focus=false, chưa nhãn ATK.
- Tạo shortcuts.rs registry 35 action, parse/GDK normalize, scope/context, remap/conflict; test tạm 11/11, chờ coordinator thêm pub mod.
- Docs: docs/ACCESSIBILITY-SHORTCUTS.md.

### Lõi library downloads/bookmarks/history (agent J)
- library.rs thuần logic: download state/progress/EWMA speed/ETA/sanitize+unique filename, bookmark tree/search/folder rebase, history bucket/search/top sites.
- Test harness tạm 25/25, clippy sạch; chờ pub mod + test repo thật.

### Lõi workspace/vertical tabs/split (agent K)
- workspace.rs overlay metadata: space, group 9 màu, pin/essential, split ratio/focus, keep-awake, discard LRU, lazy restore plan tối đa 2 renderer, sidebar rows/prefs, snapshot v1.
- Test harness tạm 15/15 clippy sạch; chờ pub mod + test repo thật. Thiết kế: docs/VERTICAL-TABS-DESIGN.md.

### Lõi performance (agent F)
- perf.rs: parse smaps/status/stat/meminfo/PSI, RAM tab đo/ước tính có RamSource, renderer budget trần cứng 5/4/2, pressure/spawn decision, discard LRU 2 pha bảo vệ pinned/audible/form/keep-awake.
- Test bản copy crate 110/110 (84 cũ + 26 perf), clippy sạch. Prior RAM chưa hiệu chuẩn máy PhiShadow.

### v0.1.7 — QA baseline thật (agent D)
- Sửa QA headless thiếu DISPLAY cho CEF; qa-full-v2 PASS 8/8, verify exit 0, fixture 26/26.
- Phát hiện GUI viewport đen cả 3 nhân dưới Xvfb dù probe từng nhân tốt; thêm blank detection nên qa-final PASS 7 FAIL 1 đúng sự thật. Chưa phân định present-frame thật hay giới hạn Xvfb/GL.
- Số đo debug 12s: Home RSS 112,3/PSS 76,2 MiB; Servo 400,2/281,0 CPU idle 9,7%; WebKit 428,2/247,5 CPU idle 0,0%; CEF heavy 783,2/362,4 CPU idle 3,9%.
- Screenshot đẹp nhất: artifacts/overnight-v011/gui-home-hidpi.png.

### Chốt tích hợp v0.1.8
- Coordinator thêm pub mod library/perf/shortcuts/workspace, nối focus/watchdog.
- Kiểm chứng độc lập: shadow-core 161/161; workspace gồm lib UI 10/10, engines 2/2, fixture 1/1 (tổng 174 test).
- Workspace version nâng 0.1.0 → 0.1.8 theo các patch nhỏ đã ghi.

### Packaging (agent U)
- scripts/package.sh + docs/PACKAGING.md: source/binary variants servo/cef/webkit/full, manifest/SHA256, reproducible, không ghi đè thiếu --force.
- Kích thước v0.1.8: source payload 2,12MiB, archive thật 463,60KiB; full payload 1,68GiB, servo 188,60MiB, webkit debug 55,13MiB; chưa release binary.
- Cờ đỏ: thiếu LICENSE gốc dù Cargo MIT; CEF nested bắt buộc; glibc/WebKit hệ thống.

### Security P0 import (agent N)
- Temp import random 16 byte, create 0700 không theo symlink, copy create_new 0600, sweep leftover an toàn theo uid/pid/tuổi.
- Re-import không ghi đè mật khẩu đã có, skipped/warning đúng sự thật.
- Consent reset khi đổi profile/loại dữ liệu, nhãn nêu cụ thể, nút import khóa khi đang chạy.
- Test chrome_import 10/10. Còn atomic upsert ở storage, clipboard/vault, permission CEF/Servo.

### Shortcuts dispatch trong trang (agent M)
- Viewport hỏi registry trước forward Servo/CEF, giữ phím soạn thảo; dispatch New/Close/Next/Prev/Select/FocusAddress/Reload/Stop/Back/Forward/Home/Bookmark/History/Settings/Palette.
- Test mới 4/4, core shortcuts 11/11, cargo check xanh.
- Quyết định coordinator: Ctrl+K thuộc command palette; cần gỡ FocusAddress Ctrl+K khỏi registry. Còn WebKit key handler, window handler dùng chung, remap settings, reopen/find/zoom/fullscreen.

### Tab context menu/RAM/sidebar renderer (agent T)
- Chuột phải tab: nhân bản, ghim, sao chép URL, đổi nhân, đóng khác/phải giữ pinned, đóng tab; click giữa đóng.
- Tooltip/badge RAM trung thực: Servo RSS thật theo pid, WebKit/CEF prior có dấu ~, ngủ/nội bộ 0 renderer; status tổng ~RAM.
- render_sidebar_rows/workspace/flat + prefs sẵn sàng; còn nối App workspace/sidebar_box, tabs register, CSS sidebar.
- Test chrome 5/5, cargo check xanh.

### Servo idle CPU (agent P)
- Nguyên nhân: screenshot vô điều kiện 520ms tốn 366–619ms/lần; cadence cũ đo servoshell 12,5%/core.
- Deadline-driven loop, background 0 wakeup, screenshot/meta backoff trần 3s khi settled, dedupe frame, coalesce move/scroll, hover debounce 150ms.
- Mô phỏng settled 2,9%/core; kỳ vọng QA 9,7% → ~2–3%, chưa đo app GTK thật. Đánh đổi trang tự đổi trễ tối đa 3s.
- Test 4/4 + Servo integration pass.

### v0.1.9/v0.2.0 — Command palette UI (agent L)
- Ctrl+K mở switcher, Ctrl+Shift+P chế độ lệnh; card nổi Chrome, badge nhân, RAM ước tính có dấu ~, footer tổng RAM, phím điều hướng đầy đủ, mở tức thì không animation.
- Dispatch switch/open/search/new/close/pin/switch-engine; split toast chưa hỗ trợ.
- Capture-phase FFI để viewport không nuốt Ctrl+K; focus guard khi load xong dưới palette.
- Kiểm chứng Xvfb+XTest phím thật, screenshot artifacts/palette/palette-open.png và palette-rust.png; cargo check sạch, core palette 17/17.

### CEF no such tab race (agent Q)
- Nguyên nhân CreateBrowser async nhưng focus/navigate sớm bị coi lỗi, navigate mất; close sớm tạo zombie.
- Helper stateful focus/pending_url, closing flag, drop unknown/closing im lặng, eval tab chết trả lỗi, shutdown một lần.
- Probe protocol 5 error → 0, CEF integration pass với helper mới ở /tmp. Cần rebuild dist/cef/shadow-cef từ native source.

### NTP Gọn/Dashboard (agent S)
- Mặc định Gọn kiểu Chrome: wordmark, search pill, action chips thật, shortcut/top sites 5×2 dedupe host, stats 6 pill.
- Dashboard giữ nguyên, toggle segmented chuyển thật; mode chưa persist settings.
- Screenshot artifacts/ntp-compact.png, artifacts/ntp-dashboard.png; cargo check/build xanh.

### Settings Chrome-like 2 cột (agent R)
- Dialog 960×680, nav 4 nhóm, card/row kiểu chrome://settings, search không dấu live, pill trần 300/4/2, ATK name/description.
- Test 3/3, cargo check/clippy sạch, screenshot artifacts/settings/.

### Viewport đen nguyên nhân gốc + fix (agent O, coordinator áp diff)
- GtkOverlay main child internal_scroll bị ẩn trước allocate đầu nên kẹt 1×1, engine overlay 1×1 vĩnh viễn; không phải Xvfb/GL.
- Fix dummy main child luôn visible + internal_scroll thành overlay; scratch verify Servo/WebKit/CEF/home alloc 1240×738 và render thật.
- Ctrl+K chốt thuộc command palette, gỡ FocusAddress Ctrl+K khỏi registry.

### Theme design (agent AD)
- Light override sheet priority +20, dark giữ nguyên; palette Chrome light contrast ≥4.5:1; no-motion sheet theo gtk-enable-animations.
- docs/THEME-DESIGN.md + docs/theme-proposal.css, chưa nạp code/screenshot.

### Reopen closed tab core (agent AA)
- ClosedTab stack LIFO tối đa 25, reopen đúng index/pinned/id mới/active, URL unsafe không lưu, is_restorable_url siết whitespace/scheme rỗng.
- Test tab 18/18. UI Ctrl+Shift+T còn nối.

### WebKit shortcut/permission điều tra (agent Z)
- Ctrl+K đã chạy nhờ capture palette; lỗ thật Ctrl+T/W/L/R chết trong WebView, diff registry Page đề xuất trong docs/WEBKIT-SHORTCUT-PERMISSION.md.
- Permission WebKit deny-all fail-closed gồm camera/mic/geo/notification/pointer lock/DRM; CEF/Servo chưa rõ handler.

### Clipboard mật khẩu tự xoá (agent Y)
- Fingerprint muối+SHA1 không giữ plaintext, tự xoá sau 30s chỉ khi clipboard chưa đổi, generation counter, dialog nói đúng thực tế vault/clipboard.
- Test crypto 6/6, cargo check pass. Còn bỏ clipboard.store() ở app/mod.rs và keyring wrapping vault.

### Downloads storage (agent W)
- Bảng downloads + index, CRUD/replace transaction/progress SQL monotonic/mark interrupted/counts/clear finished, unknown state về Failed.
- Test storage 14/14. Toàn core lúc đó 184 pass, 1 fail settings của agent song song cần kiểm lại.

### Extension consent/validate (agent AB)
- SHADOW_EXTENSION_DIRS không tự bật dir lạ; chỉ bật khi set persisted đã consent hoặc SHADOW_EXTENSIONS_ENABLED rõ ràng.
- Validate manifest/uid/world-writable/relative, warning quyền rộng/symlink, report cho doctor/dialog.
- Test settings+paths 17/17. Còn main.rs resolve và dialog save env F10.

### CEF helper rebuild script (agent AE)
- scripts/build-cef-helper.sh build native helper an toàn nguyên tử, checksum, RUNPATH $ORIGIN, preflight CEF.
- Chạy thật 213 TU, helper mới 1.619.728B, probe CEF OK, integration test pass. Đồng bộ PC nên rebuild theo toolchain máy thật.

### Find/zoom (agent X)
- Find bar live, Enter/Shift+Enter, Esc xoá highlight; zoom thang Chrome 25–500% nhớ theo tab.
- WebKit FindController + zoom thật; CEF window.find + CSS zoom re-apply; Servo toast chưa hỗ trợ vì thiếu ServoCmd Eval/Zoom.
- Test lib 28/28. Còn claim Ctrl+F/zoom khi focus address bar và find bar inline.

### QA sau fix viewport (agent AC)
- QA PASS thật 8/8, verify exit 0, fixture 26/26, core-tests 172 tại thời điểm chạy, engines 2/2.
- GUI Servo/WebKit/CEF đều render; PSS peak Servo 314,2/WebKit 301,2/CEF 376,0 MiB; CPU idle Servo 1,3/WebKit 0,0/CEF 4,4%.
- Cờ đỏ: Servo render kéo giãn ngang/bẹp dọc; chưa test tab2/chuyển/resize/sleep-wake.

### v0.2.2 — Vertical tabs nối UI (agent V)
- Mặc định tab ngang; bật bằng nút/menu/Ctrl+Alt+V/SHADOW_VERTICAL_TABS=1. Workspace register/unregister/touch, sidebar render, reconcile pin ≤1s, widget reparent giữ engine/context menu.
- Screenshot artifacts/vertical-tabs-v022/, session DB nguyên vẹn sau toggle, lib 28/28.
- Giới hạn: spaces/groups/essentials chưa UI/persist; NTP bị cắt phải khi sidebar mở.

### WebKit shortcut apply (agent AM)
- Registry Page trong WebView, giữ soạn thảo, Ctrl+Shift+T/W nuốt đúng, permission deny-all comment.
- Test webkit 4/4; cargo check lúc đó fail data.rs song song, cần kiểm lại.

### Workspace persist (agent AN)
- Snapshot JSON 1 key settings, trần 1MiB, sanitise/prune, legacy session synthesis, corrupt/future fallback không xoá raw, save session+workspace 1 transaction.
- Test core 195/195. UI wiring còn nối.

### Toast fallback + rule host (agent AJ)
- Toast nêu host/nhân lỗi/lý do/nhân kế tiếp, thanh nút luôn ưu tiên nhân cho host 15s, rule KV host_engine_rule:<host>.
- Test mới 2/2, cargo check xanh. Còn nối navigate_tab đọc rule, WebKit gọi toast, UI xoá rule.

### Servo stretch fix (agent AF)
- Nguyên nhân draw scale không đều + engine size sai/resize rớt/rect fail bị nuốt.
- Uniform scale letterbox, mouse mapping đảo đúng, worker desired_size/retry/verify aspect PNG.
- Vòng tròn đo ratio 1.000, test 9/9. Còn gửi Resize ở Servo Ready trong servo_cef.rs để hết letterbox lớn.

### Downloads panel (agent AH)
- Panel Chrome-like search không dấu, nhóm ngày, state/progress thật từ storage, speed/ETA từ delta byte, clear finished/delete record, mở thư mục an toàn không shell.
- Test downloads 4/4, screenshot artifacts/downloads-panel/downloads-panel.png. Còn gắn Action/menu và engine download event.

### History/Bookmarks panel (agent AI)
- Panel Chrome 980px, nav bucket/folder, card nhóm ngày/folder, search không dấu, mở tab mới/chép/xoá, duplicate warning, empty states, ATK/tooltip.
- Clipboard expiry giữ nguyên. Screenshot artifacts/history-bookmarks/. Chưa test tay DB thật.

### Theme load System/Light/Dark (agent AL)
- ThemePreference mặc định Dark, persist/env, light sheet +20, no-motion +30, poll settings 500ms áp live.
- Screenshot artifacts/theme-load/ light/dark/persisted/system/pinned; settings test 13/13.
- Còn hàng chọn theme trong Settings/menu, QA GNOME live-switch.

### Split view 2 pane (agent AG)
- Ctrl+Alt+S/nút/menu/context, Paned ngang, focus pane Ctrl+Alt+←/→, ratio lưu SplitPair, chỉ internal/WebKit an toàn, Servo/CEF toast từ chối.
- Screenshot artifacts/qa/split-view/, session restore không vỡ. Palette SplitTab còn nối dispatch.

### Release build/package v0.2.2 (agent AO)
- Release binary 5,82MiB, strip gói 4,41MiB; home RSS ổn định 61,9MiB; doctor 8/8 có DISPLAY.
- Gói source 592.823B, webkit 2.080.052B, servo 52.510.838B, checksum verify sạch. Full/CEF chưa đóng.
- Còn LICENSE gốc.

### NTP responsive (agent AK)
- Tier Narrow/Medium/Wide/Xl theo content viewport, layout natural không vượt tier, compact/dashboard không cắt phải, toggle luôn thấy.
- Test lib 41/41, screenshot artifacts/qa/ntp-responsive/. Cờ đỏ sidebar panel cấp 755px thay vì 240px cần sửa chrome/tabs/style.

## v0.2.4 → v0.3.0 — menu/downloads/sidebar/perf/omnibox
- Menu ⋮ Chrome nhóm/icon/phím tắt, Downloads Ctrl+J, theme live, bỏ clipboard.store mật khẩu.
- Sidebar dọc đúng 240px/rail 56px (trước phình 755px), NTP không cắt.
- Servo Ready resize, find TreeWalker thật, zoom window-rect; coordinator nối input find/zoom Servo.
- Palette split thật, Ctrl+Shift+T reopen, find/zoom từ address bar.
- Settings theme/host rules/extension report; WebKit downloads thật vào storage, fixture attachment traversal an toàn.
- Core omnibox 19 test, perf_sampler 18 test tích hợp module.
- QA dài PASS 9/9, gui-long 14/14; cờ đỏ toast sleep hộp đen.

## v0.3.0 → v0.4.0 — omnibox/ATK/CEF permission/installer/build env
- Omnibox popover thật: tab/bookmark/history/search, inline completion, icon khóa/site-info, phím Chrome.
- ATK name/role/state tab/toolbar/split/status, roving focus.
- CEF permission/download fail-closed tường minh, helper rebuild probe denied thật.
- Toast sleep hộp đen sửa wrap/revealer; storage list/delete settings; bookmark bar widget 13 test tích hợp module.
- Installer user-local manifest/uninstall an toàn; dev-env sysroot không sudo, workspace 307 test xanh tại mốc AZ.

## v0.4.0 → v0.4.1 — workspace persist/perf/bookmark bar/security/toast
- Workspace persist pha 1: session+snapshot một transaction, reindex bẫy URL không restorable, guard khởi động, split restore.
- Perf sampler nối UI: RAM tab đo PSS/pool/prior có nhãn, palette RAM thật, status toàn cây.
- Bookmark bar nối app: folder/overflow/menu, refresh sau toggle/delete/import.
- Security R1/R2: env safe-storage consume+remove, strip userinfo mọi điểm ghi/đọc, DB 0600, vault symlink refuse.
- Toast hộp đen fix triệt để mọi toast, gui-long 17/17 hai lần; dbg log gate SHADOW_DEBUG.
- QA full rerun PASS 9/9 trước fix toast vòng 2; gui-long sau fix PASS 17/17 x2.

## v0.4.1 → v0.4.2 — spaces/groups UI + strip hiển thị
- Space switcher, group header/menu, essential/keep-awake/nhóm/chuyển space trong context menu, set_pin_kind duy nhất.
- display_url + chép URL strip userinfo; bookmark bar fix gốc show_all/overflow đo width.

## v0.4.3 → v0.4.4 — Chrome-fidelity UI (PhiShadow chê giao diện xấu, không giống ảnh Chrome)
- Suy luận: bản v0.4.2 lệch Chrome ở 5 điểm nhìn thấy ngay — palette xanh navy (#0d1017/#242b3b) thay vì xám Chrome, tab pill nổi có shadow thay vì tab active nối liền toolbar, brand + nút layout chen thanh tab, combo nhân dài "WebKitGTK" chiếm toolbar, NTP rối badge/chip/stats. Sửa đúng 5 điểm đó, không đụng engine/core.
- v0.4.3: palette Chrome dark thật — frame/NTP #202124, toolbar + tab active #35363a, omnibox #202124, chữ #e8eaed/#9aa0a6, font Roboto/system. Tab active bo góc trên 10px, vuông đáy, không shadow/border, nối liền toolbar; tab inactive hover #292a2d. Bỏ brand "◆ Shadow" khỏi thanh tab; nút tab dọc/split chuyển xuống toolbar phải; menu ⋮ chuyển từ thanh tab xuống cuối toolbar như Chrome; thêm nút tải xuống + hồ sơ/cài đặt thật (Action::ShowDownloads/ShowSettings); sao dấu trang sát omnibox; combo nhân rút gọn Auto/Servo/WebKit/CEF dạng pill tối.
- v0.4.4 (polish vòng 2 sau screenshot): bookmark bar trống thì ẩn hẳn (không còn dòng chữ cụt), NTP gọn bỏ badge nhân/chip hành động/stats/badge dưới tile, tab-scroll thu 420→260px để nút + sát tab hơn, popover omnibox đổi navy → #35363a, dòng chọn xám trắng thay xanh.
- Kiểm chứng: cargo build xanh; cargo test core 222 + lib UI 114 pass; engines test 2/2 pass dưới Xvfb (không DISPLAY thì CEF CefInitialize fail — đặc thù môi trường, không phải hồi quy UI). Screenshot artifacts/v043/ home/menu/omnibox.
- Còn lệch Chrome: icon vẫn glyph Unicode chưa phải icon vector Chrome; nút + còn cách tab một khoảng do tab-scroll cố định 260px; status bar dưới cùng Chrome không có; toggle Gọn/Dashboard trên NTP là của ShadowBrowser; chưa có avatar profile thật/extension puzzle icon đúng nghĩa.

## v0.4.5 → v0.4.6 — đại tu mặt tiền Chrome (PhiShadow chê v0.4.4 vẫn hơi xấu)
- Suy luận: screenshot v0.4.4 xấu ở bằng chứng nhìn thấy ngay — omnibox popover tự mở che NTP, tooltip che shortcut, nút Gọn/Dashboard xanh lạc tông, status bar Chrome không có, tab nhỏ + nút + cách xa, icon glyph thô, shortcut chữ bị cắt, khoảng trống lệch. Sửa đúng các điểm đó, không đụng engine/core.
- v0.4.5 (chrome): ẩn status bar mặc định (`SHADOW_STATUS_BAR=1` bật lại debug); tab ~200px chuẩn Chrome, nút + sát tab; icon symbolic vector Adwaita (back/forward/reload/home/star/download/profile/menu/+/close) thay glyph, fallback glyph khi theme thiếu; omnibox popover chỉ mở khi user chủ động gõ/click, không tự mở lúc khởi động/set_text chương trình.
- v0.4.6 (NTP + menu): bỏ Gọn/Dashboard khỏi mặt tiền, chuyển vào menu ⋮ "Trang chủ dạng dashboard" có dấu check; NTP chỉ còn wordmark căn giữa, search pill xám bo tròn icon search, 6 shortcut tròn một hàng tên ngắn không cắt, bỏ tagline/sublabel/tooltip tile.
- Kiểm chứng độc lập: cargo build xanh; core 222 pass, lib UI 114 pass; screenshot sạch không popover/tooltip artifacts/v046/home-v046.png (Xvfb, profile sạch). Không cần v0.4.7.
- Còn lệch Chrome: shortcut icon vẫn chữ cái đầu chưa favicon thật; combo nhân Auto vẫn hiện trên toolbar (Chrome không có); chưa avatar profile thật/extension puzzle; cửa sổ Xvfb có viền trắng là khung chụp, không phải UI.

## v0.4.7 — sửa nhân Chromium/CEF trên PC thật (trưa 22/12/2026)
- Vấn đề/bằng chứng: WebKit chạy YouTube 4K VP9 0 dropped frames nhưng nhân Chromium lỗi; log cef-stderr trên PC PhiShadow: `Authorization required` + `Missing X server or $DISPLAY` + `CefInitialize failed`. Probe CEF chạy ngon khi cấp đúng DISPLAY=:0 + XAUTHORITY của Mutter Xwayland.
- Nguyên nhân: CEF Ozone là X11, vỏ GTK chạy Wayland nên khi app khởi động thiếu DISPLAY/XAUTHORITY trong môi trường thì helper chết ngay, router fallback WebKit. Thêm cảnh báo cache_path invalid do ~/.cache là symlink sang ssd15.
- Thay đổi nhỏ nhất: `apply_x11_env` trong engines/cef.rs tự dò socket /tmp/.X11-unix/Xn và file .mutter-Xwaylandauth.* trong XDG_RUNTIME_DIR khi biến chưa có, không ghi đè giá trị session đã đặt; canonicalize cache_dir trước khi truyền --shadow-cache.
- Kiểm chứng: build release + .deb trên PC, cài đè, ép nhân Chromium mở YouTube trên GUI GNOME/Wayland, đo RAM/CPU.

## v0.4.8 — fullscreen thật + UX lần đầu giống Chrome (trưa 22/12/2026)
- Phản hồi PhiShadow: trình duyệt tốt hơn tưởng, mượt ổn; UX lần đầu khó thao tác; lỗi cụ thể mở fullscreen YouTube thì thanh địa chỉ không mất.
- Fullscreen: WebKit connect_enter/leave_fullscreen, CEF OnFullscreenModeChange gửi event fullscreen; vỏ set_html_fullscreen ẩn headerbar/tab strip + toolbar/omnibox + bookmark bar + sidebar và window.fullscreen(), thoát thì khôi phục. F11 bật/tắt toàn màn hình như Chrome.
- UX: tooltip rõ nghĩa kèm phím tắt Chrome (Alt+←/→, Esc dừng tải, Ctrl+D dấu trang, tab dọc Ctrl+Alt+V), menu ⋮ tooltip "Tùy chỉnh và điều khiển", combo nhân giải thích Auto tự chọn/dự phòng.

## v0.4.9 — sửa âm thanh Servo + Chromium/CEF (trưa 22/12/2026)
- Phản hồi PhiShadow: nhân nào cũng lỗi âm thanh trừ WebKit.
- Nguyên nhân CEF: helper `native/cef/shadow_cef.cc` có switch `mute-audio` từ bản nền — mọi tab Chromium bị tắt tiếng cứng. Bỏ switch, giữ autoplay-policy no-user-gesture-required.
- Nguyên nhân Servo: servoshell chạy headless không bật experimental web platform features nên đường media/MSE (YouTube) không ra tiếng; file audio thường vẫn tạo stream PipeWire. Thêm `--enable-experimental-web-platform-features`.
- Cả hai nhân: thêm `apply_session_audio_env` tự dò XDG_RUNTIME_DIR/DBUS/PULSE_SERVER từ socket session PipeWire khi shell khởi động thiếu biến môi trường, không ghi đè giá trị session đã đặt.
- Kiểm chứng: build release + .deb trên PC, cài đè, ép từng nhân phát audio/YouTube, kiểm tra stream PipeWire bằng pactl.

## v0.4.10 — 22/12/2026 chiều: 3 bộ nút A/B/C + perf UI (5 agent song song)

PhiShadow chốt cả 3 bộ, gu chủ đạo outline trắng–đen:
- **A Chrome Material** filled #e8eaed; **B Outline** nét mảnh trắng–đen
  thuần (R=G=B, không xanh xám), **mặc định**; **C Shadow Glass** tím/cyan
  kính giả gradient+glow tĩnh, không backdrop blur (GTK3 không có, blur
  vẽ lại mỗi frame giết iGPU yếu).
- Icon vẽ vector Cairo thật 27 glyph × 3 bộ (`ui/icons.rs`, cache pixbuf),
  không dùng ảnh AI. Áp toàn bộ nút toolbar/tab/menu/combo nhân.
- Chọn live: menu ⋮ "Bộ nút: A/B/C" hoặc Cài đặt → Bộ nút bấm; lưu bền
  `icon_theme` trong settings; env `SHADOW_ICON_THEME=chrome|outline|glass`.
- Perf: transition 120–170ms → 60–80ms, bỏ animate box-shadow (6 chỗ),
  blur shadow lớn nhất 48/40/28px → 16/14/12px, toast hết animation
  (None/0, khớp harden_toast). Đo Xvfb máy trợ lý (`scripts/perf-ui.sh`):
  trước cửa sổ hiện 1069–1808ms, idle CPU 1,0–1,39% 1 core, RSS 115–118MB;
  sau 733–767ms, idle CPU 0,2–0,6%, RSS ~115MB. Lưu ý số "trước" gồm
  cache lạnh/import nên chênh startup không quy hết cho patch; idle CPU
  giảm là thật cùng môi trường. Xvfb software-GL ≠ Wayland+R7 430 máy thật.
- Test: core 223 + UI 119 + engines 2 (Xvfb) xanh. Screenshot 3 bộ ở
  `artifacts/icon-themes/home-{a-chrome,b-outline,c-glass}.png`.
- .deb đóng sẵn `dist/packages/shadowbrowser_0.4.10_amd64.deb` (~39MB),
  symlink CEF trỏ đường dẫn PC PhiShadow
  (`/home/dang-nhat-phi/rescue-hdd-20261107/Project/ShadowBrowser/engines/chromium`)
  — đừng dời/xóa thư mục đó. Chưa cài lên PC (máy đang tắt đi học).

## v0.4.11 — 22/12/2026 16:02: "mượt điên" + P0 phím tắt (5 agent song song)
- Timeline: 16:02 PhiShadow mở máy lệnh tối ưu hơn + cài luôn; 5 agent song
  song CSS/tick/shortcut/icon-tab/QA; patch xong ~16:14; coordinator build
  release + test + đo + đóng .deb, rồi cài đè PC thật.
- CSS còn sót: transition palette/omnibox/dialogs/settings 100–160ms →
  45–60ms, bỏ animate box-shadow ở settings spin, blur lớn nhất còn 8px.
- Idle/tick: tick 1s cố định + poll theme 500ms → one-shot theo deadline
  (trần 1s Loading/2s focus/5s còn lại), perf sample 3s→10s khi status bar
  ẩn và chỉ sync_chrome khi số RAM đổi, bỏ harden_toast queue mỗi tick,
  session save fail backoff 5s, theme push thay poll.
- Icon/tab/omnibox: sửa bug tint phá cache icon, omnibox icon qua cache
  A/B/C thay rasterise SVG mỗi keystroke, paint_tab bỏ qua khi chữ ký
  không đổi, strip chỉ repack khi thứ tự/parent đổi, guard setter/hover/
  size-request/viewport queue_draw.
- P0 phím tắt: một capture dispatch duy nhất mọi focus/mọi nhân;
  Ctrl+J, F11, Ctrl+Alt+S/V/←/→, Ctrl+D, Esc, Alt+Home, Ctrl+, chạy cả
  khi trang Servo/CEF focus lẫn omnibox/chrome focus; không cướp phím gõ
  chữ/editing/Esc-omnibox/Alt+Enter; palette mở thì không claim.
- Đo máy trợ lý Xvfb: baseline v0.4.10 RSS 112.9–113.8MB, idle CPU
  0,2–0,4% 1 core; v0.4.11 RSS 115.3–115.9MB, idle CPU 0,20% cả 3 run,
  cửa sổ hiện 689/738/1433ms. RSS nhỉnh hơn trong nhiễu/profile, CPU idle
  chạm sàn đo 0,2%; cải thiện chính ở frame hover/tick/sync không hiện
  hết qua idle 5s. Xvfb ≠ Wayland+R7 430 máy thật.
- Test workspace 349 test liệt kê, chạy xanh toàn bộ (UI lib 122,
  engines 2, fixture 1, còn lại core). Screenshot B
  artifacts/v0411/home-b-outline.png. perf-ui.sh vá sysroot-env.

### v0.4.12 — Shortcut sửa được, profile bền vững, Servo đỡ lag, Chrome UX/GPU (22/12/2026 chiều)
- Suy luận: PhiShadow báo shortcut trang chủ không sửa được, Servo quá lag, chuyển nhân mất dữ liệu, không có profile như Chrome, giao diện đen quá, omnibox shadow://home khó chịu, muốn menu/cài đặt/tùy chỉnh/ảnh nền/GPU/motion như Chrome. Bằng chứng đo Servo trên PC: nhịp frame cố định 520ms là lag chính; WebKit cookie chỉ RAM, CEF profile nằm cache, session không lưu preference/back stack.
- Shortcut: store JSON trong profile, thêm/sửa/xóa/chuột phải/⋯, tối đa 20, chữ cái đầu tự cập nhật.
- Profile XDG ~/.local/share/shadowbrowser (DB, vault, WebKit/CEF/Servo data), cache tách ~/.cache/shadowbrowser, migration copy-only, chuyển nhân giữ URL/back-forward/scroll/form/cookie non-HttpOnly; HttpOnly chỉ bền trong profile nhân sở hữu, Servo cookie vẫn mất khi process chết (giới hạn servoshell).
- Servo: pacing adaptive ~5-9fps thay ~2fps, bỏ pause click, raw screenshot parse, dedupe hash; router Auto chỉ Servo-first trang thật nhẹ, Wikipedia/docs.rs/HN sang WebKit trước, ép thủ công vẫn được.
- Giao diện xám Chrome #35363a/#3c4043/#303134, ảnh nền/hiện-ẩn lối tắt, panel Tùy chỉnh, menu ⋮ Chrome VN, Cài đặt sidebar 16 mục, mục chưa backend ghi rõ chưa hỗ trợ.
- Omnibox placeholder, click/Ctrl+L chọn hết, Esc khôi phục, Google tìm kiếm mặc định, đổi DuckDuckGo/Bing lưu profile.
- GPU: CEF bỏ disable-gpu cứng, ANGLE/radeonsi Mesa hệ thống 26.3.2, WebKit hardware policy theo công tắc gpu_acceleration_enabled, shadow://gpu chẩn đoán thật; VA-API Oland chỉ H.264/MPEG2, CEF thiếu codec độc quyền nên YouTube VP9 vẫn CPU.
- Motion tab 70-85ms fade/slide/scale, blur giả lập, ui.reduced_motion tắt thật, idle ~0,20% một core Xvfb.

## v0.4.13 — swarm kiến trúc M1/CEF (22/12/2026 tối)
- Thanh tab thu nhỏ: chrome 104px -> 75px (frame 39 + toolbar 36), tab kéo chuột/cảm ứng 1:1, hàng xóm trượt né FLIP, Esc hủy, auto-scroll mép, Ctrl+Shift+PageUp/Down dời tab. Cổng fps 75Hz phải đo PC thật bằng SHADOW_TABSTRIP_PERF=1.
- CEF: bỏ trần 20fps -> 60, frame BGRA dirty-rect bỏ swap màu/copy thừa, sandbox bật mặc định (opt-out SHADOW_CEF_NO_SANDBOX=1), touch SendTouchEvent, scroll accumulator.
- WebKit: smooth scrolling, sandbox opt-in SHADOW_WEBKIT_SANDBOX=1.
- Extension MV3 unpacked kiểm chứng chạy thật; MV2/.crx không nạp.
- Servo embed spike riêng đạt 40fps 1080p llvmpipe máy trợ lý, chưa tích hợp vì cổng PC R7 430 chưa đo.

## v0.4.14 — Servo cookie/auth guard, chuyển nhân giữ dữ liệu, frame pacing tự do, QUIC/BBR (đêm 22/12/2026)

- PhiShadow test: WebKit ok, Servo mở đăng nhập Google bị `accounts.google.com/CookieMismatch`. Nguyên nhân: cookie Servo in-process, mọi đường tắt đều SIGKILL nên không flush đĩa; ép Servo/redirect trong tab Servo vào trang auth không có hàng rào.
- Router: `is_sensitive_auth_url` (accounts/login/auth/oauth/sso/signin, ngân hàng VN, path /login|/oauth2|/sso gần gốc) — Auto tuyệt đối không Servo (Chromium → WebKit, sticky health), ép Servo thủ công cảnh báo rõ CookieMismatch/mất phiên; tab Servo Auto redirect vào auth tự chuyển Chromium/WebKit.
- Servo tắt sạch: DELETE session → chờ 700ms → SIGTERM → chờ 700ms → SIGKILL cuối, worker dùng `shutdown()` thay drop SIGKILL, cho cookie jar cơ hội flush profile.
- Chuyển nhân: snapshot mang thêm localStorage/sessionStorage (same-origin, có trần), ngoài form/scroll/cookie thường sẵn có; cảnh báo trước khi chuyển nhân rằng HttpOnly ở lại nhân cũ, quay lại còn nguyên phiên. Giới hạn thẳng: HttpOnly không mang qua nhân khác được.
- Frame pacing tự do 60–1000Hz: cài đặt Hiệu suất Tự do/Tự động theo màn hình/Tiết kiệm pin (`ui.frame_pacing`), vỏ đọc refresh rate GDK thật của màn chứa cửa sổ + màn nhanh nhất, CEF nhận `--shadow-frame-rate` theo Hz đó (trần native 240 → 1000), shadow://gpu hiện Hz phát hiện. Màn 75Hz hiển thị tối đa 75fps, code không khóa 60/75.
- Mạng: CEF bật QUIC/HTTP3 (`enable-quic`, congestion control BBR trong QUIC stack Chromium); doctor hiện TCP congestion control kernel thật. PC PhiShadow: kernel 7.3.10-x64v3-xanmod2, `bbr` + qdisc `fq` (available: reno bbr — BBR kernel, không phải BBRv3 đóng gói; trình duyệt không tự đóng gói kernel module, không tự sửa sysctl).
- Đồng bộ: kéo source PC về máy trợ lý 23:0x 22/12/2026 vào `ShadowBrowser-pc-pull-20261222` (bản 0.4.13, diff chỉ là sửa mới trên máy trợ lý), profile backup PC `~/shadowbrowser-profile-backup-0.4.12.tgz` 11MB còn nguyên.
- Kiểm chứng: core 256 + UI 155 test xanh, engines 2/2 xanh với `SHADOW_CEF_NO_SANDBOX=1` trên VM root (sandbox fail-closed trên root là đúng), CEF helper rebuild checksum verified, .deb 0.4.14 sha256 `23e778683ee6fe84ff6967073b7fcb31c980e347f7538ac43af05c86199ebc0c`, symlink CEF trỏ đúng bản cứu PC, đã cài đè PC 0.4.13 → 0.4.14, doctor 18/21 qua SSH (3 thiếu: DISPLAY, WebKit sandbox tắt, glxinfo), ổ PC còn 8,3GB.

## v0.4.15 — 23:37 ngày 22/12/2026 (đóng .deb sẵn, PC đã tắt, sáng 23/12 cài)

- QA đêm lái tay Xvfb (agent con) lòi: trang lỗi trắng trơn, menu ⋮ cắt đáy, Esc không đóng menu, `shadow://bogus` im lặng, log `[dbg]` lộ URL bản release, CLI thiếu `--version`.
- Sửa: trang lỗi `internal_scroll`/`internal_box` Fill (hiện đủ chữ + nút Thử lại); menu popover trần 560px cuộn được + Esc đóng; trang nội bộ không tồn tại có toast chỉ đường; log dbg chỉ khi `SHADOW_DEBUG`; `--version`/`-V`.
- Mạng/BBR: doctor thêm kiểm tra TCP congestion control/qdisc hiện trạng thật + hướng dẫn; CEF native bật `enable-quic` (QUIC/HTTP3, congestion BBR trong QUIC stack). PC PhiShadow kernel XanMod đã BBR + fq sẵn (kiểm chứng tối 22/12), app không tự sửa sysctl/kernel. BBRv3 không đóng gói trong app được — phụ thuộc kernel.
- Test: workspace Xvfb 256+155+engines 2/2 (+probe/fixture) xanh; CEF helper rebuild checksum verified.
- .deb `shadowbrowser_0.4.15_amd64.deb` sha256 `b8e0e2a5c10c470a3da3612263ea58a6474de8683d1acc616db79bb9908e277b`, symlink CEF trỏ bản cứu PC. PC tắt lúc 23:37 (SSH closed) nên chưa cài — v0.4.14 đang trên PC, sáng 23/12 cài đè 0.4.15 + đồng bộ source + doctor.

## v0.4.16 — khuya 22/12/2026 (đóng .deb sẵn, PC tắt, sáng 23/12 cài đè 0.4.14)

Hợp nhất đủ 12 báo cáo agent con lòi thêm P0, sửa ngay vòng này:
- Servo nguồn mất snapshot: WebDriver script là thân hàm, IIFE snapshot thiếu `return` → Servo trả null. Worker tự thêm `return` cho script IIFE.
- Cắt chuỗi Unicode panic: cap theo char boundary thay `String::truncate` byte.
- Snapshot cookie không inject lên host auth (tránh trùng tên host-only gây CookieMismatch đầu độc jar nhân đích); cookie/storage nguồn thắng giá trị stale ở đích.
- Chaos: DB hỏng nặng từng làm app chết cứng → quarantine `shadowbrowser.db.corrupt-<ts>` (không xóa) + DB mới; `ui.startup` lạ coi là restore (trước vứt session); cache path hỏng không còn giết GUI.
- `refresh_home_pages` nuốt shadow://gpu/settings → chỉ refresh shadow://home. Theme sáng trang chủ chữ tối nền tối → `.home` nền trắng. Toast ép Servo rút ≤90 ký tự.
- Test workspace Xvfb 10 suite ok; .deb sha256 `d646e11693b7743a307e93cdb654a4af7cf5a18a0373e76795de1c783f6642b0`.
- P0 còn lại chưa sửa đêm nay (ghi thẳng): tab phát nhạc nền ngủ sau 300s (audible chưa nối), CEF không H.264/AAC mà FB/IG/TikTok route CEF, kéo chuột trong trang CEF/Servo gãy + motion trần 62,5Hz, Esc/F11 lệch fullscreen DOM, host rule chưa nối navigate, doctor báo OK chưa đo. Ưu tiên vòng sau theo thứ tự đó.

## v0.4.17 — sáng 23/12/2026 (download manager đa luồng + verify checksum)

PhiShadow lệnh: tải đa luồng/file, file nguyên vẹn tuyệt đối (lỗi 1 bit nạp ISO/kernel là chết); tứ luồng mặc định, song song trong song song phát huy BBR/Cloudflare; BBR2 Windows tối ưu phần khả thi.
- Core mới `shadow-core::download` (ureq+rustls, portable Linux/Windows): probe Range thật 1 byte → segment song song, không Range thì fallback 1 luồng; mặc định 4 luồng, thích ứng AIMD 1–8 theo tốc độ/lỗi/429; chunk 512KiB–4MiB chống đuôi chậm; pause/resume/cancel/retry; resume sau tắt app qua sidecar `.part.json`.
- Toàn vẹn: ghi `.part`, hash SHA-256 từng chunk ghi sidecar, resume re-hash chunk đã xong (hỏng trên đĩa → tải lại riêng chunk đó); tự tìm checksum chính thức cạnh file (`.sha512`/`.sha256`/`SHA512SUMS`/`SHA256SUMS`), mismatch → repair pass thay chunk lệch, vẫn lệch thì FAIL và tuyệt đối không rename; khớp mới atomic rename. Không có checksum nguồn: tính SHA-256 local, badge "CHỈ TÍNH LOCAL"; ISO/kernel/firmware chưa verify nguồn → cảnh báo đỏ đừng nạp/flash. ETag/Last-Modified/Content-Length pin + If-Range: file nguồn đổi → bỏ partial tải lại, không ghép hai bản.
- Manager: tối đa 3 file đồng thời, 2 file/host, hàng đợi FIFO; WebKit download bị chặn sang manager kèm cookie phiên (chỉ gửi về host gốc); panel có badge verify + SHA-256 + nút tạm dừng/tiếp tục/hủy/thử lại + dán link tải đa luồng; CLI `shadowbrowser download <url> [--connections N] [--sha256/--sha512] [--doh-cloudflare]`.
- Cài đặt: số luồng + trần thích ứng + DNS-over-HTTPS Cloudflare 1.1.1.1 (tắt mặc định, ghi rõ đổi DNS; không tự bật WARP/Argo). Cloudflare CDN hưởng HTTP/3/QUIC/Brotli qua nhân Chromium/WebKit; manager HTTP/1.1 nhiều kết nối kiểu IDM.
- BBR/BBR2: doctor hiện congestion control theo OS; Windows 11 22H2+ có BBR/BBR2 trong kernel (mặc định CUBIC, bật bằng netsh cần admin, có bug loopback một số bản 23H2/24H2) — chỉ hướng dẫn, không tự sửa registry/netsh; chưa test máy Windows thật, chưa có bản Windows chính thức.
- Test: integration server local thật 8/8 (Range song song verify nguồn, no-Range fallback, local-only + cảnh báo nhạy cảm, pause/resume, hỏng 1 bit mạng repair, checksum sai không rename, hỏng chunk trên đĩa refetch, cancel/retry) + unit parse checksum/adaptive/sensitive.
- Đo tốc độ file thật 10MB (proof.ovh.net, qua proxy máy trợ lý): 1 luồng 26,3s · 4 luồng 13,0s · 8 luồng 10,9s · 16 luồng 8,9s; SHA-256 4 bản giống hệt nhau. Lợi ích giảm dần rõ sau 4–8 luồng → mặc định 4 thích ứng trần 8 là đúng, không hứa nhân băng thông vô hạn.
- .deb v0.4.17 sha256 `39c50e709b526e6e1695812c56b52972f382088041de95f6c8077bbba48362d5`; PC PhiShadow offline sáng 23/12 (đi học) nên chưa cài đè/doctor, mở máy thì cài.
- Test workspace: core 261 + download integration 8 + UI 155 xanh; CEF engine test fail do helper thoát ngay trong môi trường máy trợ lý (execlp, cả dưới Xvfb), Servo engine test xanh — không liên quan thay đổi download, ghi thẳng.

## v0.4.18 — 23/12/2026 (PhiShadow báo 11:11–11:12)
- Shortcut trang chủ không xóa được: nút ⋯ opacity 0 chỉ hiện khi hover, menu Xóa không ăn trên máy thật. Thêm nút × xóa trực tiếp góc phải tile, ⋯ chuyển góc trái, cả hai luôn thấy mờ 0.55, hover/focus rõ 1.0. Xóa bền qua `home-shortcuts.json`, shortcut mặc định xóa được, thêm lại bằng ô +.
- Google CookieMismatch cả WebKit lẫn CEF: snapshot chuyển nhân inject `document.cookie` (lột Domain/Secure/SameSite) tạo cookie host-only trùng tên cạnh cookie domain thật trong profile → Google thấy bộ cookie không nhất quán. Tắt hẳn capture/inject cookie snapshot; storage restore cũng bỏ qua trang auth/Google. Cookie đăng nhập chỉ thuộc profile từng nhân.
- Dọn một lần cookie google/youtube hỏng khỏi cả hai cookie store (WebKit `cookies.sqlite`, CEF `Default/Cookies`), backup DB vào `<profile>/backups/google-cookies-<ts>/` trước, marker `google-cookie-cleanup-v1.done` chống chạy lại để phiên đăng nhập mới không bị xóa.
