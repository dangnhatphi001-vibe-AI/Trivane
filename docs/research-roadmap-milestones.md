# ShadowBrowser — lộ trình đập kiến trúc theo mốc nhỏ kiểm chứng được

> Trạng thái: **kế hoạch nghiên cứu, chưa chốt làm**. Tài liệu này không sửa
> code tính năng, không cài lên PC. Mọi con số thời gian/token là khoảng ước
> lượng kèm giả định, không phải cam kết.
>
> Bối cảnh chốt 22/12/2026: v0.4.12 Rust/GTK3, Servo qua chụp frame
> ~5–9 fps, vỏ UI chưa mượt bằng Chrome, màn 75 Hz, PC i3-4350 / R7 430 /
> 10 GB RAM / ổ hệ thống còn ~9,7 GB. PhiShadow sẵn sàng đầu tư AI xịn,
> muốn kế hoạch chi tiết trước khi quyết.

---

## 0. Kết luận trước (đọc 1 phút)

1. **Servo lag là trần kiến trúc, không phải lỗi tuning.** Đường hiện tại:
   `servoshell --headless --webdriver` → screenshot PNG → base64 → GTK decode
   → repaint (`crates/shadowbrowser/src/ui/servo_worker.rs`,
   `ui/viewport.rs`). Đo trên PC thật 22/12: một screenshot 1280×800 tốn
   49–138 ms (`docs/SERVO-LAG-2026-12-22.md`) → trần lý thuyết ~7–20 fps
   trước khi trừ decode/repaint/input xếp hàng; thực tế 5–9 fps sau khi
   pacing adaptive ở v0.4.12. **Không có patch pacing nào đưa đường này
   lên 30–60 fps.** Muốn Servo mượt thật chỉ có hai cửa: nhúng Servo trực
   tiếp (crate `servo` trên crates.io, API WebView/delegate) hoặc tiến
   trình embedder riêng trình bày frame qua texture/shared memory. Cả hai
   đều là spike phải đo trước, không đập thẳng vào app.
2. **Kéo tab 75 fps là việc của vỏ GTK, tách độc lập khỏi Servo** và rẻ
   hơn nhiều: GTK3 frame clock đã đồng bộ refresh rate của màn hình
   (tick callback chạy theo frame rate thiết bị), app đã có sẵn
   `add_tick_callback` ở `ui/app/tabs.rs:168`. Vấn đề là layout/repaint
   mỗi frame khi kéo, không phải thiếu vsync. Làm trước, thắng nhanh,
   rủi ro thấp.
3. **Không đập cả vỏ + Servo cùng lúc.** Thứ tự an toàn: đóng băng
   baseline v0.4.12 → dựng thước đo → spike kéo tab (tích hợp luôn nếu
   đạt) → spike Servo embed ngoài app → chỉ khi spike đạt số mới tích
   hợp từng phần sau feature flag. Mỗi mốc có tiêu chí đạt/không đạt đo
   được và điểm quay lui về v0.4.12 dùng hằng ngày.
4. **Rủi ro số một không phải code mà là ổ đĩa + build Servo.** Ổ PC còn
   ~9,7 GB; build Servo từ source (SpiderMonkey C++ + WebRender) ngốn
   chục GB target và rất lâu trên i3-4350. Spike Servo phải build trên
   máy trợ lý/VM hoặc tải artifact, **không build Servo trên PC**, và
   phải kiểm tra dung lượng trước mọi bước tải/clone (bài học carve
   45 GB, rclone node_modules — xem AGENTS.md).
5. **AI xịn chỉ cần ở 3 chỗ**: thiết kế spike Servo embed (FFI/GPU/frame
   pacing), gỡ deadlock/race khi tích hợp, và review kiến trúc ở các
   cổng quyết định. Đo đạc, fixture, CSS, test, đóng gói: AI thường đủ.

---

## 1. Lịch sử/tốc độ patch — bài học rút ra cho lộ trình

Đọc từ `docs/CHANGELOG-OVERNIGHT.md` + cấu trúc repo hiện tại:

| Hạng mục | Số thật |
|---|---|
| Nhịp version | v0.1.0 → v0.4.12 trong ~1 ngày (đêm 21–22/12/2026), patch nhỏ nối tiếp, mỗi patch một cụm thay đổi |
| Quy mô code | ~58.800 dòng Rust, 2 crate (`shadow-core` logic thuần + `shadowbrowser` GTK/engines), ~406 test |
| Cách làm đã thắng | 5+ agent song song theo phạm vi file riêng, coordinator hợp nhất + test độc lập, screenshot/QA từng patch |
| Số đo đã có | Idle CPU ~0,20%/core (Xvfb), RSS vỏ ~115 MB, Servo PSS peak ~314 MB, screenshot PC 49–138 ms |
| Điểm yếu lộ rõ | Tính năng rộng nhanh hơn độ sâu: Servo vẫn screenshot-poll từ bản nền; nhiều mục "chưa nối/chưa test máy thật" ghi trong changelog; số Xvfb ≠ Wayland+R7 430 |

Bài học áp cho đợt đập kiến trúc:

- **Giữ nguyên kỷ luật patch nhỏ + test/screenshot**, nhưng đổi đơn vị
  tiến độ: đợt này tiến độ tính bằng **số đo frame**, không tính bằng
  số version. Một spike không đạt số thì dừng, không "cố thêm vài patch
  nữa là mượt".
- **Song song hoá có giới hạn**: đêm 21/12 song song thắng vì các mảng
  độc lập (palette, downloads, settings…). Spike Servo embed là bài
  toán một đầu mối (một embedder, một đường trình bày frame) — chia
  5 agent vào cùng một spike sẽ giẫm chân; chỉ song song hoá phần đo
  đạc/fixture/docs quanh nó.
- **Mọi số quyết định phải đo trên PC thật** (Wayland + R7 430 + màn
  75 Hz). Số VM/Xvfb chỉ để so tương đối trước/sau trên cùng máy —
  changelog đã ghi rõ giới hạn này nhiều lần.

Cấu trúc repo liên quan trực tiếp tới kế hoạch:

```
crates/shadow-core/        logic thuần, test nhanh — KHÔNG đụng trong đợt này
crates/shadowbrowser/src/
  engines/servo.rs         spawn servoshell + WebDriver (đường cũ)
  ui/servo_worker.rs       pacing screenshot 160ms→3s backoff, dedupe
  ui/viewport.rs           vẽ frame Servo/CEF lên GTK
  ui/app/tabs.rs           tab strip, reorder, tick callback sẵn có
  ui/app/servo_cef.rs      nối Servo/CEF vào tab
  ui/style.rs              CSS, transition 45–85ms sau v0.4.10/11
engines/servo/             servoshell 0.9.0 đóng sẵn (~134 MB)
engines/chromium/          CEF ~1,6 GB (symlink về bản rescue trên PC — đừng dời/xóa)
scripts/perf-servo.py      thước đo Servo hiện có
scripts/perf-ui.sh         thước đo vỏ UI hiện có
```

---

## 2. Nguyên tắc bất biến của đợt này

1. **v0.4.12 là bản dùng hằng ngày, không được phá.** Mọi việc đập kiến
   trúc nằm ở nhánh/thư mục spike riêng hoặc sau feature flag tắt mặc
   định. Bản cài trên PC chỉ thay khi một mốc tích hợp đã đạt tiêu chí
   trên máy thật và PhiShadow gật.
2. **Đo trước, đập sau.** Không mốc nào bắt đầu bằng viết code tính
   năng; bắt đầu bằng fixture + script đo cho ra số baseline.
3. **Một biến số mỗi mốc.** Kéo tab và Servo embed không trộn; đổi vỏ
   (GTK4/libadwaita) là dự án riêng, không nằm trong lộ trình này.
4. **Trần tài nguyên cứng**: không build Servo/CEF trên PC; kiểm tra
   `df` trước/sau mọi bước tải >500 MB; target spike nằm trên máy trợ
   lý; PC chỉ nhận binary/.deb đã đóng và chạy đo.
5. **Dừng được ở mọi cổng.** Mỗi cổng quyết định (G0–G4, mục 6) đều có
   phương án "dừng, giữ v0.4.12 + phần đã thắng" mà không mất gì.

---

## 3. Thước đo chuẩn (dùng cho mọi mốc)

Định nghĩa một lần, dùng xuyên suốt để số so được với nhau:

| Chỉ số | Cách đo | Ghi chú |
|---|---|---|
| fps trình bày | Đếm frame thật sự present trong cửa sổ đo 10 s (frame clock tick / callback trình bày của embedder), không đếm frame "đã vẽ xong trong bộ nhớ" | Tách fps lúc scroll/animation và lúc tĩnh |
| Frame time p50/p95/p99 | Khoảng cách giữa hai lần present liên tiếp | Màn 75 Hz → ngân sách 13,33 ms/frame |
| Dropped frames | Tỉ lệ frame time > 20 ms (1,5× ngân sách 75 Hz) khi đang tương tác | >26,6 ms (2×) tính là "khựng thấy rõ", đếm riêng |
| Input latency | Từ sự kiện chuột/phím tới frame đầu tiên phản ánh nó (fixture tự đo bằng timestamp trong trang + mốc present) | Chỉ số cảm nhận chính của Servo |
| CPU | % của 1 core (utime+stime), tách vỏ / engine / tổng cây tiến trình | Idle và lúc tương tác đo riêng |
| RAM | PSS tổng cây tiến trình (không dùng RSS cộng dồn — đếm trùng trang dùng chung) | So với baseline v0.4.12 cùng fixture |
| Ổ đĩa | `df` trước/sau; kích thước binary + dữ liệu spike | Trần cứng mục 2.4 |

Fixture chuẩn (local, không phụ thuộc mạng — mạng là biến nhiễu đã thấy
ở HN 1,0–2,3 s giữa các run):

- **F1 trang tĩnh nhẹ**: văn bản + ảnh local (kiểu example.org/HN).
- **F2 scroll dài**: trang dài cuộn liên tục bằng script, đo fps khi cuộn.
- **F3 animation**: canvas/CSS animation 60 fps danh định + bộ đếm rAF
  trong trang để đối chiếu fps engine tự báo vs fps present thật.
- **F4 input**: ô nhập + nút, đo độ trễ gõ/click → hình đổi.
- **F5 trang thật nhẹ**: Wikipedia/HN qua mạng, chỉ để kiểm chứng cảm
  nhận, không dùng làm số cổng (mạng nhiễu).

Mọi phép đo cổng chạy **trên PC thật**, 3 run, lấy trung vị; ghi kèm
load máy và trạng thái sạc/nhiệt nếu có. Số VM chỉ dùng trong lúc phát
triển spike.

---

## 4. Các mốc

Ước lượng theo **phiên agent** (một phiên = một agent làm trọn một cụm
việc có test/báo cáo, cỡ các patch đêm 21/12) và khoảng token tương đối:
S ≈ dưới 0,5 triệu, M ≈ 0,5–2 triệu, L ≈ 2–6 triệu, XL ≈ trên 6 triệu
token cho cả mốc gồm vòng sửa. Đây là phong bì lập kế hoạch suy từ nhịp
đêm 21–22/12 (nhiều agent song song, patch nhỏ), không phải số đo chính
xác — token thật phụ thuộc số vòng fail/build lại. Thời gian lịch giả
định làm theo buổi (sau giờ học/thi), không cày xuyên đêm trừ khi
PhiShadow ra lệnh chơi mạnh như đêm 21/12.

### M0 — Đóng băng baseline + dựng thước đo (làm trước mọi thứ)

- **Việc**: gắn tag/nhánh `v0.4.12-daily`, lưu .deb v0.4.12 + profile
  backup mẫu; viết fixture F1–F4 + script đo frame (fps/p95/dropped/
  input latency/CPU/PSS) cho cả vỏ lẫn Servo đường cũ; đo baseline trên
  PC thật, ghi vào `docs/perf-baseline-v0412.md`.
- **Đạt khi**: script chạy lặp lại được, 3 run trên PC cho số dao động
  <15% ở fps/p95 cùng fixture; baseline Servo (kỳ vọng ~5–9 fps F2/F3)
  và baseline kéo tab hiện tại có số thật thay vì cảm nhận.
- **Không đạt →**: sửa thước đo, chưa động vào kiến trúc. Thước đo sai
  thì mọi cổng sau vô nghĩa.
- **Quay lui**: không có gì để quay — mốc này chỉ thêm script/docs.
- **Ước lượng**: 2–3 phiên, token M. **AI thường đủ** (script đo +
  fixture là việc cơ học; chỉ cần AI xịn soát định nghĩa chỉ số một
  lượt).

### M1 — Spike kéo tab 75 fps (vỏ GTK, độc lập Servo)

- **Giả thuyết**: kéo tab khựng vì mỗi motion event kéo theo relayout/
  repaint toàn strip + CSS transition/shadow, không phải vì thiếu
  vsync. Hướng: khi kéo, vẽ tab đang kéo như một lớp nổi (snapshot/
  cairo surface) di chuyển theo chuột trong tick callback của frame
  clock, các tab còn lại chỉ dịch chỗ bằng transform/offset rẻ; thả
  chuột mới commit thứ tự thật vào model. Không animate box-shadow,
  không repack widget mỗi frame.
- **Phạm vi spike**: prototype trong nhánh riêng, chỉ tab ngang, 8–12
  tab, chưa cần vertical tabs/split/group.
- **Đạt khi** (PC thật, màn 75 Hz, kéo qua lại liên tục 10 s):
  - fps present ≥ 70 trung bình, frame time p95 ≤ 14,5 ms, p99 ≤ 26,6 ms;
  - dropped (>20 ms) < 2% số frame;
  - CPU vỏ lúc kéo ≤ 60% của 1 core, idle sau kéo về ≤ 1%/core;
  - thả tab đúng vị trí 20/20 lần thử, không mất tab/không đổi active
    sai, Esc hủy kéo khôi phục thứ tự cũ.
- **Không đạt →**: nếu p95 vẫn >20 ms sau 2 vòng tối ưu (bỏ shadow,
  giảm repaint vùng), dừng hướng lớp nổi, ghi số và chuyển sang phương
  án rẻ hơn: kéo kiểu Chrome rút gọn (tab thật di chuyển nhưng strip
  đóng băng layout, chỉ vẽ vạch chèn) — chấp nhận kém mượt hơn nhưng
  không khựng. Không kéo dài spike quá 2 vòng sửa.
- **Tích hợp**: đạt số ở spike mới nối vào app sau flag
  `SHADOW_TAB_DRAG_V2=1`, chạy song song đường cũ 1 bản, mặc định bật
  khi PhiShadow dùng thử trên PC và gật.
- **Ước lượng**: spike 2–4 phiên, tích hợp 2–3 phiên; token M–L.
  **AI thường làm chính, AI xịn review** thiết kế lớp nổi + race với
  reorder/session save (chỗ dễ sinh bug mất tab).

### M2 — Spike Servo embed ngoài app (cổng sống còn của cả kế hoạch)

Ba cửa, thử theo thứ tự rẻ → đắt, dừng ở cửa đầu tiên đạt số:

- **Cửa A — nhúng crate `servo` vào tiến trình vỏ** (API WebView +
  delegate, `cargo add servo`; Servo đã phát hành crates.io từ bản
  0.1.0 và tiếp tục mở rộng embedding API — nguồn: servo.org blog
  30/04/2026 và 30/06/2026). Trình bày: WebRender vẽ vào surface của
  embedder; spike cần chứng minh lấy được frame lên GTK (GLArea/texture
  dùng chung) trên R7 430/Mesa mà không copy qua CPU mỗi frame.
  Rủi ro: API còn trẻ, breaking change giữa các bản; build nặng
  (SpiderMonkey); Servo trong cùng tiến trình = crash engine kéo sập
  vỏ, mất tính cô lập hiện tại.
- **Cửa B — tiến trình embedder Servo riêng** (viết shell tối thiểu
  quanh crate `servo`, thay `servoshell`), trình bày frame cho vỏ qua
  shared memory/dmabuf + IPC input. Giữ cô lập crash như hiện tại,
  vỏ GTK gần như không đổi. Rủi ro: đường dmabuf/GL interop trên
  Wayland+Mutter+R7 430 là phần khó nhất; fallback shared-memory RGBA
  copy qua CPU vẫn phải đo (1280×800×4 B ≈ 4 MB/frame; 60 fps ≈
  240 MB/s copy — khả thi trên RAM bus nhưng ăn CPU i3, phải có số).
- **Cửa C — giữ servoshell, bỏ PNG**: chỉ khả thi nếu servoshell/
  WebDriver có đường lấy frame thô nhanh hơn screenshot PNG. Bằng
  chứng hiện có nói không (screenshot là kênh duy nhất, 49–138 ms).
  Cửa này chỉ tốn 1 phiên kiểm chứng tài liệu/flag rồi đóng, không
  đầu tư code.

- **Phạm vi spike** (mỗi cửa): chương trình tối thiểu mở F1–F4, cuộn/
  gõ được, đo đủ thước mục 3. Không tab, không profile, không cookie,
  không tích hợp vỏ chính.
- **Đạt khi** (PC thật, viewport thật của PhiShadow, F2/F3):
  - fps present ≥ 30 (sàn chấp nhận) và có đường rõ tới ≥ 55–60
    (đích); frame time p95 ≤ 33 ms ở sàn, ≤ 16,7 ms ở đích;
  - input latency F4 p95 ≤ 50 ms (đường cũ hiện tại: hàng trăm ms);
  - CPU tổng lúc cuộn ≤ 150% của 1 core (i3-4350 có 4 luồng — chừa
    chỗ cho vỏ + hệ thống), idle ≤ 2%/core;
  - PSS một tab Servo ≤ baseline cũ +15% (~314 MB peak đã đo);
  - chạy 10 phút liên tục không crash/leak tăng dần (PSS cuối ≤ đầu
    +10% sau khi ổn định).
- **Không đạt →**: cả A và B đều dưới sàn 30 fps hoặc CPU/PSS vượt
  trần → **đóng hướng Servo mượt**, chuyển M5-phương-án-B (Servo giữ
  vai trang siêu nhẹ, đầu tư mượt vào WebKit/CEF + vỏ). Đây là kết quả
  hợp lệ của spike, không phải thất bại phải cứu bằng thêm token.
- **Trần cứng spike**: build trên máy trợ lý; nếu artifact + target
  spike vượt khả năng chứa của máy trợ lý hoặc binary phình quá mức
  đóng .deb khả thi trên ổ PC 9,7 GB → dừng, báo số, chờ PhiShadow
  quyết (không tự xóa dữ liệu để lấy chỗ).
- **Ước lượng**: cửa C 1 phiên; cửa A hoặc B mỗi cửa 4–10 phiên gồm
  vòng build/fail; token L–XL cho cửa thắng. **Đây là chỗ đáng tiền
  AI xịn nhất**: thiết kế đường trình bày frame, FFI/GL/dmabuf, frame
  pacing và gỡ lỗi build Servo. AI thường phụ fixture/đo/docs.

### M3 — Tích hợp Servo embed từng phần (chỉ khi M2 đạt)

Chia nhỏ, mỗi bước một patch có flag và số đo lại:

1. **M3.1** Engine Servo mới chạy cạnh đường cũ, chọn bằng env/flag,
   một tab, chưa cookie/profile bền. Đạt: số F2/F3 trong app ≥ 90%
   số spike; chuyển tab/đóng tab không leak tiến trình.
2. **M3.2** Input đầy đủ: chuột, phím, IME tiếng Việt (vietnamesekey),
   cuộn, zoom, find. Đạt: gõ tiếng Việt trong F4 đúng dấu, phím tắt
   vỏ (Ctrl+T/W/L…) không bị trang nuốt — lỗ hổng cũ đã biết.
3. **M3.3** Profile/cookie/storage bền trong thư mục profile
   ShadowBrowser, tách khỏi `~/.config/servo` mặc định. Đạt: checklist
   cookie/localStorage đóng-mở lại trong `SERVO-LAG-2026-12-22.md`
   mục 6 xanh cho nhân Servo mới.
4. **M3.4** Vòng đời tab: ngủ/thức, trần renderer, watchdog, fallback
   sang WebKit khi Servo chết (giữ nguyên triết lý router hiện tại).
   Đạt: giết tiến trình Servo giữa chừng → tab báo lỗi/fallback trong
   ≤2 s, vỏ không sập, session không mất.
5. **M3.5** Bật mặc định cho trang nhẹ theo router, đường screenshot
   cũ giữ làm dự phòng một bản rồi mới gỡ.

- **Quay lui từng bước**: tắt flag = về đúng hành vi v0.4.12; profile
  của nhân mới nằm thư mục riêng, không ghi đè dữ liệu bản daily cho
  tới M3.3 đạt.
- **Ước lượng**: 6–12 phiên trải dài, token L–XL. AI xịn ở M3.2/M3.4
  (IME, vòng đời/race), AI thường ở M3.1/M3.3/M3.5 và test.

### M4 — Vỏ mượt tổng thể (sau M1, song song được với M3)

- **Việc**: áp cùng kỷ luật frame cho mở/đóng/chuyển tab, omnibox
  popover, palette, resize cửa sổ, cuộn sidebar/bookmark bar. Mọi
  animation chạy bằng frame clock, ngân sách 13,33 ms; bỏ nốt
  transition/shadow đắt còn sót (palette blur 48 px đã ghi trong
  `PERF-UI-2026-12-22.md`).
- **Đạt khi**: mỗi thao tác đo bằng thước mục 3 — p95 frame ≤ 14,5 ms
  trong lúc animation, không frame nào >26,6 ms ngoài frame đầu;
  idle CPU giữ ≤0,5%/core (baseline v0.4.11/12 ~0,20% Xvfb, đo lại
  trên PC ở M0).
- **Ước lượng**: 3–6 phiên, token M. **AI thường đủ**, AI xịn chỉ
  soát khi một thao tác không xuống được dưới ngân sách.

### M5 — Chốt bản daily mới / phương án B

- **Phương án A (M2 đạt)**: đóng .deb bản mới, cài đè PC sau khi
  PhiShadow gật, giữ .deb v0.4.12 + hướng dẫn quay lui một lệnh;
  dùng thử 3–7 ngày mới gỡ đường cũ.
- **Phương án B (M2 không đạt)**: Servo giữ vai hiện tại (router chỉ
  giao trang thật nhẹ, đã làm ở v0.4.12), đầu tư phần còn lại vào
  M1+M4 (vỏ mượt) và tối ưu WebKit/CEF; ghi rõ trong README giới hạn
  Servo ~5–9 fps là trần kiến trúc screenshot. Không treo hy vọng
  "patch sau Servo sẽ mượt" nữa.
- **Ước lượng**: 1–3 phiên, token S–M. AI thường.

---

## 5. Bảng tổng hợp ước lượng

| Mốc | Phiên agent | Token (phong bì) | AI xịn? | Phụ thuộc |
|---|---|---|---|---|
| M0 thước đo + baseline | 2–3 | M (0,5–2 tr) | soát 1 lượt | — |
| M1 kéo tab 75 fps | 4–7 | M–L (0,5–6 tr) | review thiết kế | M0 |
| M2 spike Servo embed | 5–11 | L–XL (2–>6 tr) | **chính** | M0 |
| M3 tích hợp Servo | 6–12 | L–XL | M3.2/M3.4 | M2 đạt |
| M4 vỏ mượt tổng thể | 3–6 | M | khi kẹt | M1 |
| M5 chốt daily / phương án B | 1–3 | S–M | không | M1 (+M3 nếu A) |

Tổng phong bì: phương án A ≈ 21–42 phiên; phương án B (dừng sau M2
không đạt) ≈ 13–27 phiên nhưng vẫn thu được M1+M4. Lịch thật phụ thuộc
nhịp buổi học/thi và số vòng build Servo fail — không hứa ngày xong.
Giả định nền: làm trên máy trợ lý, PC chỉ đo/cài khi được gật; không
đổi vỏ GTK4; không thêm tính năng mới ngoài phạm vi mượt.

---

## 6. Cổng quyết định và điểm dừng/quay lui

| Cổng | Sau mốc | Câu hỏi | Dừng thì còn gì |
|---|---|---|---|
| G0 | M0 | Baseline có số thật chưa? | v0.4.12 nguyên vẹn + thước đo dùng mãi |
| G1 | M1 spike | Kéo tab đạt ≥70 fps/p95 ≤14,5 ms? | Chưa đạt → phương án vạch chèn rẻ hơn, không đào sâu |
| G2 | M2 | Servo embed đạt sàn 30 fps + trần CPU/PSS? | Không → phương án B, đóng hướng Servo mượt |
| G3 | M3.1 | Trong app giữ ≥90% số spike? | Không → tắt flag, spike giữ làm nghiên cứu |
| G4 | M5 | PhiShadow dùng thử gật bản mới? | Không → cài lại .deb v0.4.12 một lệnh |

Quy tắc quay lui cứng: profile daily không bị bản spike ghi; mọi tích
hợp sau flag tắt mặc định cho tới cổng của nó; .deb v0.4.12 và tag
`v0.4.12-daily` giữ tới khi bản mới dùng ổn 3–7 ngày.

---

## 7. Rủi ro lớn nhất và cách giảm

| Rủi ro | Mức | Giảm thiểu |
|---|---|---|
| Build Servo ngốn ổ/thời gian, i3-4350 + ổ 9,7 GB không chứa nổi | **Cao** | Build máy trợ lý, `df` trước/sau, trần cứng M2, không clone/build trên PC, CEF 1,6 GB không nhân bản |
| API embedding Servo còn trẻ, breaking change, thiếu tính năng (media/DRM/extension) | Cao | Spike đo trước khi cam kết; router giữ WebKit/CEF cho trang nặng/YouTube như hiện tại; ghim phiên bản crate, nâng cấp có chủ đích |
| Đường trình bày frame (GL/dmabuf) không chạy trên R7 430/Mesa/Wayland | Cao | Cửa B có fallback shared-memory đo số thật; sàn 30 fps quyết định, không cố 60 bằng mọi giá |
| Servo trong tiến trình kéo sập vỏ (cửa A) | Trung bình | Ưu tiên cửa B nếu số gần nhau; cửa A chỉ thắng khi nhanh hơn rõ rệt và có watchdog khởi động lại vỏ+session |
| Kéo tab sinh bug mất/đổi thứ tự tab, vỡ session | Trung bình | Commit thứ tự chỉ khi thả chuột, Esc hủy, test 20/20 + session restore trong tiêu chí đạt |
| Đập kiến trúc làm hỏng bản daily đang dùng học/thi | Trung bình | Nhánh/flag/profile riêng, cổng G4 mới cài đè, .deb quay lui sẵn |
| Token cháy vào vòng build/fail Servo không hồi kết | Trung bình | Trần phiên cho M2, cổng G2 cứng, AI xịn chỉ ở điểm nghẽn, báo số sau mỗi vòng fail thay vì im lặng cày |
| Số đo VM đẹp, PC thật xấu (đã xảy ra nhiều lần) | Trung bình | Mọi cổng đo PC thật 3 run trung vị; VM chỉ so tương đối |

---

## 8. Thứ tự đề xuất khi PhiShadow gật làm

1. M0 (thước đo + baseline PC) — rẻ, mở khóa mọi quyết định sau.
2. M1 kéo tab — thắng cảm nhận rõ nhất trên mỗi token, độc lập Servo.
3. M2 spike Servo (cửa C kiểm chứng nhanh → A/B theo kết quả M0/M1) —
   chỉ mở khi đã có thước và baseline, với trần phiên/token chốt trước.
4. Theo cổng G2: M3→M5 phương án A, hoặc M4+M5 phương án B.

Không làm trong lộ trình này: đổi GTK4, viết lại vỏ, thêm tính năng
mới, tối ưu CEF/WebKit sâu (ngoài M4), build Servo trên PC.

## Nguồn tham khảo ngoài repo

- Servo embedding API / crates.io: https://servo.org/blog/2026/04/30/march-in-servo/
  và https://servo.org/blog/2026/06/30/may-in-servo/ (crate `servo`,
  WebView/delegate, breaking change còn diễn ra).
- GTK3 frame clock/tick callback đồng bộ refresh rate:
  https://docs.gtk.org/gtk3/method.Widget.add_tick_callback.html và
  https://docs.gtk.org/gtk3/drawing-model.html
- Số đo nội bộ: `docs/CHANGELOG-OVERNIGHT.md`,
  `docs/SERVO-LAG-2026-12-22.md`, `docs/PERF-UI-2026-12-22.md`.
