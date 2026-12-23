# ShadowBrowser — hiệu năng: RAM tab, renderer budget, discard LRU (agent F, đêm 21–22/12/2026)

Phạm vi agent F: chỉ thêm `crates/shadow-core/src/perf.rs` (logic thuần, không IO,
không GTK/engine) + tài liệu này. **Không sửa `lib.rs`, không sửa UI/engine.**
Coordinator khi tích hợp thêm đúng các dòng ở mục 1.

## 1. Tích hợp (coordinator làm, 1 patch nhỏ)

Trong `crates/shadow-core/src/lib.rs`, thêm sau `pub mod palette;`:

```rust
pub mod perf;
```

và (tuỳ chọn, để UI import ngắn) thêm vào khối `pub use`:

```rust
pub use perf::{
    estimate_all_tabs, evaluate_budget, parse_meminfo, parse_memory_psi, parse_proc_stat,
    parse_proc_status, parse_smaps_rollup, plan_discard, pressure_level, spawn_decision,
    DiscardPlan, DiscardPolicy, PressureLevel, RamEstimator, RendererBudget, TabPerfSample,
};
```

Không cần dependency mới: `perf.rs` chỉ dùng `serde` + `crate::{engine, settings, tab}`.
Kiểm chứng sau khi thêm dòng trên: `cargo test -p shadow-core perf::` phải ra
**26 test pass** (đã chạy thật trên bản copy của crate có thêm đúng dòng
`pub mod perf;` — xem mục 7; bản trong repo cố ý chưa khai module để tránh
xung đột `lib.rs` giữa các agent chạy song song).

## 2. Vấn đề hiện tại (bằng chứng trong code)

- Trần cứng đã có ở tầng settings: ngủ ≤300s, ≤4 tab nền thức, ≤2 renderer CEF
  (`settings.rs`: `MAX_TAB_SLEEP_SECS/MAX_AWAKE_BACKGROUND/MAX_CEF_RENDERER_LIMIT`),
  và `TabManager::tabs_to_sleep` đã thực thi ngủ theo idle + ngân sách tab nền.
  Nhưng đó là trần **theo số tab và thời gian**, chưa có trần **theo RAM thật**:
  4 tab nền Chromium nặng (YouTube, Docs) vẫn có thể ăn vài GB trên máy 10GB.
- Palette đã nhận `ram_bytes: Option<u64>` từng tab (`palette.rs`) nhưng chưa có
  nguồn số nào nuôi nó: không parser `/proc`, không ước tính khi chưa đo được.
- QA (`scripts/qa.py`) đã đo RSS/PSS cả cây tiến trình cho baseline, nhưng logic
  parse nằm trong Python của QA, app không dùng lại được; và tổng PSS ở đó cộng
  những PID đọc được — PID đọc hỏng bị bỏ qua lặng lẽ nên tổng có thể thấp hơn
  thật mà không ai biết.
- Mô hình tiến trình hiện tại quyết định cách đo từng nhân:
  - **Servo**: 1 tiến trình `servoshell` cho mỗi tab (`engines/mod.rs`), UI đã
    lưu `servo_pid` từng tab (`ui/app/mod.rs`, `servo_cef.rs`) → đo PSS từng tab
    trực tiếp được ngay.
  - **CEF**: 1 helper dùng chung cho mọi tab Chromium (`engines/mod.rs`,
    `native/cef/shadow_cef.cc`); renderer là tiến trình con của helper, hiện
    chưa có báo cáo tab→renderer PID từ native → chưa gán RAM từng tab CEF
    chính xác được (xem mục 5).
  - **WebKitGTK**: mỗi WebView có WebProcess riêng; cần kiểm tra binding
    `webkit2gtk` có lộ process identifier không, chưa có thì dùng prior.

## 3. API đã triển khai (`perf.rs`, ~1.940 dòng gồm test)

### 3.1. Parse `/proc` từ text (caller tự đọc file)

| Hàm | Nguồn | Ghi chú |
|---|---|---|
| `parse_smaps_rollup(text) -> ProcMemory` | `/proc/<pid>/smaps_rollup` | Rss/Pss/Pss_Anon/File/Shmem/Shared/Private/Swap/SwapPss; `uss_bytes()` = Private_Clean+Dirty; `best_bytes()` ưu tiên PSS |
| `parse_proc_status(text) -> ProcStatus` | `/proc/<pid>/status` | VmRSS/VmHWM/RssAnon/File/Shmem/VmSwap/Threads; rẻ hơn smaps nhưng chỉ RSS |
| `parse_proc_stat(text, page_size) -> Option<ProcStat>` | `/proc/<pid>/stat` | `comm` có dấu cách/ngoặc vẫn parse đúng (cắt sau `)` cuối); ppid, utime/stime, starttime (chống PID reuse), rss pages→bytes |
| `parse_meminfo(text) -> MemInfo` | `/proc/meminfo` | `available_fraction()` từ MemAvailable (không dùng MemFree) |
| `parse_memory_psi(text) -> MemoryPsi` | `/proc/pressure/memory` | some/full avg10/60/300 + total |
| `total_memory(&[ProcMemory]) -> MemoryTotals` | — | PSS tổng là `None` nếu **bất kỳ** tiến trình nào thiếu PSS — không trình bày tổng thiếu thành tổng thật |
| `cpu_percent(prev, now, elapsed_ms, hz) -> f64` | tick CPU | % của 1 core, khớp định nghĩa QA |

Nguyên tắc: thiếu/hỏng → `None`, không bịa 0. Đơn vị lạ (không phải kB) bị từ chối.

### 3.2. Ước tính RAM từng tab

- `TabPerfSample`: DTO UI điền vào — engine, status, pinned/audible/keep_awake/
  visible (split pane)/has_unsaved_form, `last_active_at`, `renderer_pid`,
  PSS/RSS đã đo (nếu có), `PageWeight` (Light/Normal/Heavy/Media).
- `estimate_tab_ram(sample, shared_with, estimator) -> TabRamEstimate { bytes, source, shared_with }`,
  `estimate_all_tabs(...)` tự tính `shared_with` theo PID trùng nhau.
  Thứ tự ưu tiên: asleep → 0 (`Discarded`), internal → 0 (`Internal`),
  PSS đo được (chia đều nếu renderer dùng chung, nguồn `SharedPssShare`),
  RSS đo được, cuối cùng prior theo nhân × trọng số trang (`EnginePrior`).
  Mọi số đều kèm `RamSource` để UI hiển thị `~160 MB` cho ước tính và
  `163 MB` cho số đo — không bao giờ trộn lẫn.
- `attribute_shared(total, tab_ids)`: chia phần dư xác định, tổng các phần
  luôn bằng đúng số đo gốc.
- `RamEstimator`: học kích thước renderer từng nhân từ PSS quan sát được
  (EWMA α=0,25, co về prior với trọng số 3 mẫu giả). Prior khởi đầu
  Servo 48MiB / WebKit 96MiB / Chromium 160MiB là **số đặt tạm để hiệu chuẩn**
  ở v0.5.0, không phải số đo. Mẫu 0 hoặc >8GiB bị loại (PID chết/nhầm tiến trình).

### 3.3. Renderer budget

- `RendererBudget::default()`: live ≤5 (1 visible + 4 nền), nền ≤4, CEF ≤2,
  WebKit/Servo ≤5, watermark RAM soft 1280MiB / hard 1792MiB (cỡ máy 10GiB).
  Lưu ý đã bắt bằng test: trần WebKit/Servo phải là 5 chứ không phải 4, vì
  1 active + 4 nền cùng một nhân = 5 renderer hoàn toàn hợp lệ; để 4 là
  planner discard oan một tab.
- `for_system_ram(total)`: máy ≤4GiB → nền ≤2, CEF ≤1; ≤8GiB → nền ≤3;
  watermark ≈ RAM/8 (soft) và RAM/6 (hard), kẹp trong [384MiB, 1536MiB] /
  [512MiB, 2048MiB]. **Máy to không được nới trần đếm**: 32GiB vẫn 5/4/2 —
  trần cứng là cam kết sản phẩm, không phải gợi ý theo phần cứng.
- `from_settings(max_awake_background, cef_renderer_limit, total_ram)`:
  settings người dùng chỉ siết thêm, không nới qua tầng máy/trần cứng.
- `count_renderers(tabs, engine)`: PID trùng tính 1; tab live không có PID
  tính là renderer riêng (thận trọng — UI phải cấp PID cho tab CEF).
- `evaluate_budget(...) -> BudgetReport`: live/nền/renderer từng nhân,
  RAM ước tính, số tab đo thật vs ước tính, mức pressure, phần vượt từng trần.
- `pressure_level(report, meminfo, psi)`: gộp tín hiệu hệ thống —
  MemAvailable <5% hoặc PSI full avg10 ≥1% → Hard; <12% hoặc PSI some
  avg10 ≥5% → Soft. Máy bị app khác ăn RAM thì vẫn discard dù ước tính
  của mình trông ổn.
- `spawn_decision(engine, background, tabs, budget, estimator)`:
  `Allow` / `DiscardFirst{reason}` / `DenyProtected{reason}` — hỏi trước khi
  spawn renderer (khôi phục phiên, đánh thức tab) để restore không bao giờ
  spawn renderer cho từng tab.

### 3.4. Planner discard LRU

`plan_discard(tabs, budget, policy, pressure, now, estimator) -> DiscardPlan`

- **Bảo vệ tuyệt đối, mọi mức pressure**: tab active/visible (pane split),
  pinned, audible, keep-awake, form chưa lưu. Nếu riêng tab bảo vệ đã vượt
  trần cứng, plan báo `still_over_hard_ram/live_cap/renderer_cap` thay vì
  phá cam kết lặng lẽ — UI nên hiện cảnh báo đó.
- **Pha 1 (lịch)**: tab nền không bảo vệ idle ≥ `policy.idle_secs`
  (mặc định 300s, `sanitize` kẹp ≤300) — LRU trước. Khớp `tabs_to_sleep`
  nhưng thêm keep-awake/form/split mà TabManager chưa biết.
- **Pha 2 (ngân sách/pressure)**: còn vượt trần live/nền/renderer, hard RAM,
  hoặc — chỉ khi có pressure Soft/Hard thật — soft RAM, thì discard tab
  LRU nhất đủ điều kiện, **dừng ngay khi đạt mục tiêu**, không discard thừa
  một tab nào. Min-idle: 60s ở pressure mềm, 15s ở tình huống cứng; trần
  cứng không đạt được thì nới min-idle về 0 (nhưng không bao giờ đụng tab
  bảo vệ).
- **Hysteresis**: vượt soft watermark mà không có pressure hệ thống thì
  không discard — tránh vòng discard/restore quanh một ngưỡng.
- **Renderer dùng chung**: discard 1 trong 3 tab chung renderer CEF giải
  phóng ~0 byte và không giảm số renderer; `est_freed_bytes` chỉ ghi nhận
  toàn bộ renderer ở action discard tab cuối cùng của renderer đó. Khi
  trần renderer là vi phạm, planner ưu tiên tab sole-owner (discard là
  giảm renderer thật) hơn tab cũ hơn nhưng chung renderer, và chỉ xét tab
  thuộc nhân đang vượt trần.
- Mỗi action kèm `DiscardReason` (IdleTimeout/LiveTabBudget/BackgroundBudget/
  RendererLimit/RamSoftWatermark/RamHardWatermark) để UI toast/log giải
  thích được vì sao tab bị discard.

### 3.5. Thống kê mẫu cho QA/baseline

`summarize_bytes` (min/max/mean/median/p95 nearest-rank) và
`summarize_memory_samples(samples, idle_window_ms)` (peak RSS/PSS, idle mean
cửa sổ cuối — khớp định nghĩa stage `gui` trong `docs/QA.md`, để số trong
app và số QA đối chiếu được với nhau).

## 4. Suy luận patch v0.2.3 — vertical tabs lazy restore/discard LRU

- **Vấn đề**: vertical tabs (v0.2.2) làm số tab tăng dễ dàng; restore mà
  spawn renderer theo tab là chết RAM ngay lúc mở. `tab.rs` đã restore tab
  nền dạng asleep (tối đa 1 renderer), nhưng chưa có cơ chế discard theo
  RAM khi tab nền thức tích lũy, và UI chưa có số RAM từng tab để hiện badge.
- **Thay đổi nhỏ nhất hiệu quả nhất** (chỉ nối dây, logic đã có ở đây):
  1. UI dựng `Vec<TabPerfSample>` từ tab state + `servo_pid` đã có; CEF để
     `renderer_pid: None` tạm thời (thận trọng: mỗi tab CEF tính 1 renderer
     → trần 2 chặn tab CEF live thứ 3; xem đánh đổi mục 5).
  2. Timer 5s (hoặc khi mở palette/vertical tabs) đọc `smaps_rollup` cho
     các PID đã biết, điền `measured_pss_bytes`, gọi `plan_discard` với
     `RendererBudget::from_settings(...)` + `pressure_level` từ
     meminfo/PSI, thực thi action qua đường `set_asleep` + giải phóng
     engine view sẵn có. Đọc `smaps_rollup` đi qua page table nên **không
     đọc mỗi frame/mỗi giây cho mọi PID**: 5s/lần hoặc theo sự kiện là đủ,
     `status` (VmRSS) dùng khi cần số rẻ giữa hai lần đo PSS.
  3. Trước khi đánh thức tab asleep (click vertical tab), hỏi
     `spawn_decision`; `DiscardFirst` thì chạy planner trước rồi mới wake.
  4. Badge RAM ở vertical tab/palette lấy từ `estimate_all_tabs`, hiện `~`
     khi `source` không phải measured.
- **Rủi ro hồi quy**: discard tab đang có form/media chưa báo lên
  `has_unsaved_form/audible` → mất dữ liệu người dùng. Giảm thiểu: mặc định
  hai cờ này phải được UI set thận trọng (chưa chắc thì coi như có form),
  và discard chỉ bỏ engine view, giữ URL/title/scroll như sleep hiện tại.
  Rủi ro thứ hai: PID reuse gán RAM nhầm tab — lưu kèm `starttime_ticks`
  từ `parse_proc_stat` khi ghi nhận PID, đối chiếu trước mỗi lần đo.
- **Kiểm chứng**: unit test planner đã có (26 test); khi nối UI cần thêm
  test tích hợp: mở 8 tab (trộn nhân), assert live ≤5, CEF renderer ≤2,
  tab pinned/audible/form không bị discard, screenshot vertical tabs có
  badge RAM, và đo PSS cây tiến trình trước/sau discard bằng QA stage gui.

## 5. Đánh đổi CEF chưa có tab→renderer PID

Helper CEF dùng chung: nếu gán `renderer_pid = pid helper` cho mọi tab
Chromium thì `count_renderers` luôn =1, trần 2 renderer không bao giờ kích
hoạt ở tầng planner (chỉ còn switch giới hạn của CEF tự enforce), và PSS
của cả cây helper chia đều cho tab — số RAM từng tab chỉ là trung bình.
Nếu để `None`, planner thận trọng quá mức: 3 tab CEF cùng site dùng chung
1 renderer thật vẫn bị discard 1 tab. **Khuyến nghị v0.2.3: để `None`**
(cam kết RAM thắng tiện ích), **v0.5.0: native helper báo cáo** mỗi browser
instance thuộc renderer PID nào (CEF có `CefBrowserHost`/process info ở phía
native) rồi mới gán PID thật. Tương tự WebKit: kiểm tra binding có
web-process identifier không trước khi hứa số đo từng tab; chưa có thì
prior + `~` là trung thực hơn số bịa.

## 6. Suy luận patch v0.5.0 — hiệu năng từng nhân, renderer budget, release đo số

- **Hiệu chuẩn prior**: chạy QA baseline (v0.1.7) trên máy đích i3-4350/10GB
  với fixture `/light`, `/heavy`, YouTube thật: ghi PSS renderer từng nhân
  theo loại trang, nạp vào `RamEstimator::observe` lúc runtime và/hoặc sửa
  hằng số `*_PRIOR_BYTES` + `PageWeight::permille` theo số đo. Trước khi có
  số đó, mọi watermark soft/hard ở đây là cỡ ước lượng, chưa phải cam kết.
- **Chi phí cố định tách khỏi chi phí tab**: browser/GPU/network process của
  CEF và WebKitNetworkProcess là overhead dùng chung, không thuộc tab nào.
  Ngân sách đúng phải là `overhead cố định + Σ tab`; hiện `evaluate_budget`
  mới cộng phần tab, nên watermark cần trừ overhead đo được khi hiệu chuẩn,
  nếu không sẽ discard tab để bù cho overhead không discard được.
- **Servo**: 1 process/tab nên PSS từng tab đo trực tiếp; nhưng servoshell
  gồm cả phần shell/WebDriver — so sánh công bằng với WebKit/CEF phải đo
  cùng fixture và ghi rõ gồm những gì.
- **Đo để release**: bảng milestone kiểu Mica — PSS tổng cây tiến trình ở
  các mốc: mở app (NTP), 1 tab nhẹ, 5 tab live trần, sau discard về 1 tab,
  restore 20 tab. Dùng `summarize_memory_samples` cho peak/idle để số app
  tự báo và số QA khớp định nghĩa. Chỉ tuyên bố "nhẹ hơn X" khi cùng máy,
  cùng profile release, cùng fixture.
- **Rủi ro**: tối ưu theo PSS có thể đẩy trang sang nhân nhẹ nhưng chậm/
  lỗi (health/routing đã có cơ chế fallback — budget không được ghi đè
  quyết định routing, chỉ discard/spawn). Discard quá tay gây restore chậm
  và tốn CPU/mạng tải lại: min-idle + hysteresis + trần 4 tab nền là hàng
  rào, đừng hạ min-idle xuống 0 mặc định.
- **Ngoài phạm vi cố ý**: không tự đọc `/proc` trong core (giữ core thuần,
  test được không cần máy thật), không quyết định routing nhân, không
  persist estimator (học lại mỗi phiên; persist là việc của patch sau nếu
  số đo cho thấy prior lạnh gây discard sai trong phút đầu).

## 7. Kiểm chứng đã chạy thật

- `cargo test -p shadow-core` trên bản copy của crate + đúng dòng
  `pub mod perf;` (repo chính không sửa `lib.rs` theo lệnh tránh xung đột),
  target dùng chung `target/` của project, `-j 2 --offline`:
  **110 passed, 0 failed** (84 test cũ + 26 test `perf::` mới).
- Lần chạy đầu **fail 2 test** và bắt được lỗi thiết kế thật: trần renderer
  WebKit/Servo =4 thấp hơn trần live 5 → planner discard thừa 1 tab hợp lệ.
  Đã sửa trần thành 5 kèm comment giải thích, chạy lại xanh toàn bộ.
- `cargo clippy -p shadow-core --all-targets`: `perf.rs` còn 1 cảnh báo
  `identity_op` trong test (`1 * GIB`), đã sửa. Các cảnh báo còn lại thuộc
  file/manifest có sẵn, không thuộc phạm vi agent F.
- Chưa kiểm chứng: số RAM thật trên máy PhiShadow (prior/watermark chưa
  hiệu chuẩn), nối UI (v0.2.3), tab→renderer PID của CEF (v0.5.0). Không
  tuyên bố các số prior là số đo.
