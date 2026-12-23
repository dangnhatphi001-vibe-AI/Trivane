# ShadowBrowser — perf sampler: đo PSS/RSS cây tiến trình, RAM từng tab (agent AX, đêm 21–22/12/2026)

Phạm vi agent AX: chỉ thêm `crates/shadowbrowser/src/perf_sampler.rs` (tầng IO
đọc `/proc`) + tài liệu này. **Không sửa `lib.rs`/`mod.rs`, không sửa UI/engine.**
`shadow_core::perf` (agent F) giữ logic thuần: parser text, ước tính, budget,
discard planner. Sampler là nửa còn lại mà `perf.rs` cố ý không làm: đi cây
tiến trình thật, đọc số đo, gán RAM cho tab.

## 1. Tích hợp

`pub mod perf_sampler;` đã có trong `crates/shadowbrowser/src/lib.rs`.
Không cần dependency mới: sampler chỉ dùng `serde`, `libc` và `shadow-core`
(đều đã có trong `crates/shadowbrowser/Cargo.toml`).

Nối UI: **mục 8** là patch chính xác từng file/hàm (agent BI thiết kế,
chưa áp vào UI vì `chrome.rs` đang có agent khác sửa). Tóm tắt: `App` giữ
một `PerfUiCache`, `tick()` 1 giây sẵn có gọi `refresh_if_due` (gate 3 giây
trong cache), chrome chỉ đọc `tab_note`/`total_note` đã format sẵn và rơi
về `ram_note` prior cũ khi cache trả `None`.

- `TabRamSample.estimate` + `TabPerfSample` nuôi `evaluate_budget` /
  `plan_discard` của core; `TreeSample.totals.pss_bytes` là số QA đối chiếu.

## 2. API chính

| API | Việc |
|---|---|
| `PerfSampler::sample(roots, hints, learn) -> PerfSnapshot` | Một chạm: sample cây + (tuỳ chọn) học prior + gán RAM tab |
| `PerfSampler::sample_tree(roots) -> TreeSample` | Cây tiến trình dưới các root PID (thường là PID shell) |
| `PerfSampler::sample_self_tree()` | Cây dưới chính tiến trình gọi |
| `attribute_tabs(tree, hints, estimator) -> AttributionReport` | Gán RAM thuần theo cây đã sample (test được trên cây giả) |
| `PerfSampler::learn_from(tree) -> usize` | Nạp PSS renderer đo được vào `RamEstimator` (EWMA của core) |
| `classify_process(comm, argv) -> ProcessRole` | Phân loại shell/Servo/WebKit/CEF theo tên + `--type=` |
| `parse_cmdline(bytes)`, `parse_stat_state(text)` | Parser phụ của sampler (parser `smaps_rollup`/`status`/`stat` dùng lại của core, không viết trùng) |
| `SamplerConfig { proc_root, page_size_bytes, max_tree_processes, max_scanned_processes }` | `proc_root` tiêm được để test bằng cây `/proc` giả; trần chống sampler tự thành gánh nặng |
| `PerfUiCache` | Lớp UI dùng: gate nhịp 3s (`PERF_SAMPLE_INTERVAL`), snapshot quá 10s tự rút số (`PERF_STALE_AFTER`), nhớ `starttime` renderer theo tab, `invalidate()` khi tab/nhân đổi |
| `PerfUiCache::refresh_if_due(hints, now) -> bool` | Sample cây của chính shell nếu tới hạn/bị invalidate; `true` = có snapshot mới, repaint chrome. Học prior đúng 1 lần/sample |
| `PerfUiCache::tab_note(id, now)` / `total_note(now)` | Chuỗi tiếng Việt đã format trung thực theo nguồn; `None` = chưa có snapshot / snapshot cũ / tab không trong snapshot → UI dùng fallback prior có nhãn |
| `format_tab_ram_note(sample)`, `format_tree_ram_note(tree)` | Formatter thuần của hai chuỗi trên (test được, chrome render nguyên văn, không tự suy nhãn) |

Mọi struct kết quả (`TreeSample`, `ProcessSample`, `AttributionReport`,
`TabRamSample`, …) đều `Serialize` để QA/log xuất JSON.

## 3. Cách đo cây tiến trình

1. Đọc `/proc/<pid>/stat` của **mọi** tiến trình trên máy (rẻ) để dựng bản đồ
   cha–con; BFS từ root, con sắp theo PID cho xác định. Tiến trình chết giữa
   chừng (race readdir→read) bị bỏ qua lặng lẽ ở bước quét, nhưng root thiếu
   thì ghi vào `missing_root_pids`.
2. Chỉ thành viên của cây mới đọc `cmdline` (phân loại vai) và
   `smaps_rollup` (PSS/RSS/USS/swap qua parser core). Thiếu PSS thì đọc thêm
   `status` lấp RSS. Zombie = 0 byte thật (`MemoryReadSource::ZombieZero`),
   không làm hỏng tổng PSS.
3. Phân loại vai (`ProcessRole`): `servoshell` → Servo renderer;
   `WebKitWebProcess` → WebKit web (khớp tiền tố vì `comm` bị kernel cắt 15
   ký tự: `WebKitWebProces`); `WebKitNetworkProcess`/`WebKitGPUProcess` →
   overhead dùng chung; `shadow-cef` không `--type=` → CEF browser (overhead),
   `--type=renderer` → CEF renderer, `--type=gpu-process` → CEF GPU,
   `--type=` lạ (`utility`, `crashpad-handler`, `zygote`…) → CEF utility
   (overhead). `--type=renderer` được nhận diện cả khi helper bị đổi tên.
   Vai lạ → `Other`: tính vào tổng cây + overhead, **không bao giờ** gán cho tab.
4. Không giữ cmdline: argv có thể chứa URL, chỉ `exe_name` (basename) và vai
   sống sót sau phân loại.

### Trung thực về tổng số

- **PSS trước, RSS có nhãn.** Tổng RSS cộng trùng trang dùng chung
  (`libcef.so` map vào mọi CEF renderer) nên chỉ là cận trên. Mọi số đều kèm
  `RamSource`/`MemoryReadSource`.
- **Tổng thiếu không phải tổng.** Bất kỳ tiến trình nào trong cây thiếu PSS
  → `totals.pss_bytes = None` (core `total_memory` ép), `complete = false`,
  kèm `pss_known_processes`/`unreadable_processes`/`truncated` để UI nói
  "chưa đo đủ" thay vì hiện số thấp hơn thật. Đây là điểm QA Python hiện tại
  yếu (PID đọc hỏng bị bỏ lặng lẽ) mà sampler sửa.
- Trần an toàn: `max_tree_processes` (mặc định 512) và
  `max_scanned_processes` (16 384); chạm trần → `truncated = true`,
  `complete = false`.

## 4. Gán RAM từng tab — thứ tự ưu tiên và nhãn

`TabProcessHint { tab_id, engine, status, renderer_pid,
renderer_starttime_ticks, page_weight }` → `TabRamSample { estimate,
attribution, renderer_pid, pool_processes, hint_problem }`.

| Thứ tự | Điều kiện | `AttributionKind` | Nhãn UI |
|---|---|---|---|
| 0 | Tab ngủ / trang nội bộ | `Discarded` / `Internal` | `0` thật, plain |
| 1 | Có `renderer_pid`, PID nằm trong cây, đúng vai renderer của nhân, `starttime` khớp (nếu cấp) | `MeasuredRenderer` (1 tab) / `SharedRenderer` (nhiều tab chung PID, chia đều, tổng phần = số đo gốc) | plain nếu sole-owner; `~` nếu chia |
| 2 | Không có PID dùng được, nhưng nhân có renderer trong cây chưa bị tab khác claim | `EnginePoolShare`: chia đều **pool PSS đo được** của nhân (thiếu PSS toàn pool thì pool RSS, không trộn PSS+RSS trong một tổng) | luôn `~`: tổng pool là số đo, phần từng tab là trung bình |
| 3 | Không có renderer nào để đo | `Prior`: prior nhân của core (Servo 48MiB / WebKit 96MiB / Chromium 160MiB, nhân `PageWeight`), đã học thì `LearnedPrior` | `~`, nguồn `EnginePrior`/`LearnedPrior` |

Theo nhân, hiện trạng thật của ShadowBrowser:

- **Servo**: 1 `servoshell`/tab và UI đã có `servo_pid` → mức 1, đo PSS từng
  tab chính xác ngay. Lưu ý số này gồm cả phần shell/WebDriver của servoshell.
- **WebKitGTK**: mỗi WebView một `WebKitWebProcess` nhưng binding chưa cấp PID
  cho UI → mức 2, pool WebKitWeb chia đều cho tab WebKit đang sống;
  `WebKitNetworkProcess` là overhead, không chia vào tab. Khi binding lộ
  process identifier thì chỉ cần điền hint, tự lên mức 1.
- **CEF/Chromium**: 1 helper `shadow-cef` dùng chung, renderer là tiến trình
  con `--type=renderer`, helper chưa báo tab→renderer PID → mức 2. Tab nặng
  (YouTube) và tab nhẹ hiện cùng một số trung bình — đó là giới hạn thật,
  nhãn `EnginePoolShare` + `~` nói rõ, không bịa độ chính xác. CEF browser/
  GPU/utility là overhead. Khi native helper báo PID renderer từng browser
  (khuyến nghị v0.5.0 trong `PERF-OVERNIGHT.md` mục 5) thì điền hint là xong,
  không đổi sampler.

### Hint bị từ chối — báo, không im lặng

PID hint sai không bao giờ được gán bừa; tab rơi xuống mức pool/prior và
`hint_problem` ghi lý do: `PidNotInTree` (renderer đã chết),
`PidReused` (cùng PID khác `starttime` — PID đã bị tái sử dụng),
`PidRoleMismatch` (trỏ vào CEF browser process hoặc nhân khác),
`MemoryUnavailable` (thấy renderer nhưng không đọc được bộ nhớ).
UI nên xoá/làm mới hint khi thấy các lỗi này lặp lại.

Renderer đã bị claim bởi hint bị loại khỏi pool, nên RAM không bị tính hai
lần (tab biết PID + tab chia pool cùng nhân vẫn cộng đúng tổng renderer).

### Đối soát (reconciliation)

`AttributionReport` tách ba phần và cộng khớp khi PSS đầy đủ:

```
overhead_totals.pss + attributed_pss_bytes + unattributed_renderer_pss_bytes
    == tree.totals.pss_bytes
```

- `overhead_totals`: shell + CEF browser/GPU/utility + WebKit network/GPU +
  `Other` — chi phí cố định, discard tab không giải phóng cho tới khi tab
  cuối của nhân đóng. Watermark budget phải trừ phần này (xem
  `PERF-OVERNIGHT.md` mục 6), nếu không planner discard tab để bù overhead
  không discard được.
- `unattributed_renderer_pss_bytes`: PSS renderer không thuộc tab sống nào
  (renderer của tab vừa đóng, pool thừa khi không còn tab nhân đó). `None`
  khi PSS renderer thiếu — không tuyên bố phần dư khi chưa đo đủ.

## 5. Học prior — có chủ đích, không tự động

`learn_from` nạp PSS từng renderer vào `RamEstimator` của core (EWMA
α=0,25, co về prior). Tách khỏi `sample_tree` vì nạp cùng một renderer mỗi
tick sẽ overweight tab sống lâu. Gọi tối đa 1 lần/tick sample
(`sample(..., learn: true)`), hoặc chỉ khi renderer mới xuất hiện.
Prior chỉ còn ý nghĩa cho tab chưa có renderer để đo; nó là số đặt tạm chờ
hiệu chuẩn trên máy đích (i3-4350/10GB), không phải số đo — nhãn
`EnginePrior` giữ nguyên cho tới khi có mẫu thật.

## 6. Giới hạn đã biết

- **Pool share là trung bình**: không phân biệt tab nặng/nhẹ trong cùng nhân
  khi chưa có PID từng tab (CEF, WebKit hiện tại). Đừng dùng số pool để chọn
  tab discard "nặng nhất" — planner của core đã tính theo renderer dùng chung.
- **Prior cộng dồn có thể vượt thật**: nhiều tab CEF cùng lúc rơi xuống prior
  (helper chết/chưa spawn) thì mỗi tab nhận prior đầy đủ dù ngoài đời chúng
  chia renderer. Pool đo được gần như luôn tồn tại khi helper sống nên đây là
  đường hiếm; nhãn prior cho biết không phải số đo.
- **Race cố hữu của `/proc`**: tiến trình fork/chết trong lúc sample làm cây
  lệch một nhịp; sample sau tự đúng. `starttime` guard chỉ chắc khi caller
  cấp `renderer_starttime_ticks` — UI nên lưu kèm PID từ mẫu đầu tiên thấy nó.
- **Quyền đọc**: `smaps_rollup` của tiến trình cùng uid đọc được bình thường;
  `hidepid`/uid khác → `Unavailable` + `complete = false`, không bịa 0.
- **Chi phí quét**: đọc `stat` toàn hệ mỗi sample (vài trăm file nhỏ) +
  `smaps_rollup` cho ≤512 tiến trình cây. Đủ rẻ ở nhịp 2–5 giây; nếu máy
  nhiều tiến trình bất thường, `scanned_processes` trong kết quả cho thấy
  chi phí thật để chỉnh nhịp/trần.
- Chưa persist estimator qua phiên; sampler không tự spawn thread
  (sample đồng bộ trên thread gọi, chi phí đo bằng `last_sample_took()`).
  Nối UI theo mục 8.

## 7. Kiểm chứng

Unit test nằm trong chính `perf_sampler.rs` (parser `cmdline`/`stat_state`,
phân loại vai gồm `comm` bị cắt và `--type=` lạ, cây `/proc` giả tiêm qua
`proc_root`: tổng PSS/overhead/renderer, thiếu PSS → tổng `None`, fallback
`status`, zombie, hint Servo đo thật, pool CEF chia khớp tổng + đối soát,
claim loại khỏi pool, hai tab chung PID, hint hỏng 3 loại, prior có nhãn,
tab ngủ/nội bộ = 0, học estimator, gate/stale/starttime của `PerfUiCache`,
nhãn RAM không giả đo, và smoke test `/proc` thật của chính tiến trình
test).

Chạy bằng:

```bash
cargo test -p shadowbrowser perf_sampler::
```

## 8. Wiring UI chính xác (patch cho agent cầm `chrome.rs`/`mod.rs` — BI không sửa UI)

Nguyên tắc: **chỉ `tick()` được sample**. `sync_chrome()`/`paint_tab()` chạy
theo sự kiện/phím, tuyệt đối không gọi sampler trong đó — chúng chỉ đọc
chuỗi đã format từ `PerfUiCache`. Số cũ hơn `PERF_STALE_AFTER` (10s) tự rút
(`tab_note`/`total_note` trả `None`) để UI rơi về prior có nhãn thay vì
trình số cũ như số hiện tại.

### 8.1 `crates/shadowbrowser/src/ui/app/mod.rs` — state + hint + tick

Import (cạnh `use crate::engines::cef::…`):

```rust
use crate::perf_sampler::{PerfUiCache, TabProcessHint};
```

Field trong `App` (cạnh `servo_pids`), init trong `App::new` cạnh
`servo_pids: HashSet::new(),`:

```rust
pub(super) perf: PerfUiCache,
// init:
perf: PerfUiCache::new(),
```

Hint builder — hàm mới trong `impl App` (đặt gần `tick`). Ánh xạ mode là
phần dễ sai nhất, giữ đúng bảng này: `Failed` và `Loading` chưa chọn nhân
**không** vào hint (không renderer để gán; `tab_note` trả `None` → fallback
giữ đúng chữ "không renderer"/"chưa rõ"), `Internal` ép `engine: None`,
`Asleep` ép `status: Asleep` + bỏ PID, PID chỉ hint khi nhân là Servo
(CEF/WebKit chưa có PID từng tab → pool share):

```rust
fn perf_hints(&self) -> Vec<TabProcessHint> {
    self.tabs
        .tabs()
        .iter()
        .filter_map(|state| {
            let ui = self.tab_uis.get(&state.id)?;
            let (engine, status, pid) = match ui.mode {
                TabMode::Asleep => (ui.active_engine, TabStatus::Asleep, None),
                TabMode::Internal => (None, state.status, None),
                TabMode::Failed => return None,
                TabMode::Loading if ui.active_engine.is_none() => return None,
                _ => (
                    ui.active_engine,
                    state.status,
                    ui.servo_pid
                        .filter(|_| ui.active_engine == Some(EngineKind::Servo)),
                ),
            };
            let mut hint = TabProcessHint::new(state.id, engine, status);
            if let Some(pid) = pid {
                hint = hint.with_renderer_pid(pid, self.perf.renderer_starttime(state.id, pid));
            }
            Some(hint)
        })
        .collect()
}
```

(`TabStatus` đã import sẵn trong `mod.rs`. `page_weight` để `Normal` ở v1 —
không suy từ URL; khi có tín hiệu media/heavy thật mới điền.)

Trong `tick()`, chèn **sau** bước 2 (sleep policy, để tab vừa ngủ hint đúng
`Asleep`) và trước bước 2b:

```rust
// 2a. Perf sample (gate 3s trong cache; tick chạy 1s).
let hints = self.perf_hints();
if self.perf.refresh_if_due(&hints, now) {
    self.sync_chrome();
}
```

`now: Instant` đã có sẵn đầu `tick()`. Sample đầu tiên chạy ngay tick đầu
(cache khởi tạo `dirty`). Chi phí sample đồng bộ trên GTK main loop: đo
bằng `perf.last_sample_took()`; chỉ khi số đo thật trên máy đích vượt
~16ms thường xuyên mới chuyển sang thread + `UiEvent::Perf(PerfSnapshot)`
(snapshot là dữ liệu thuần, `Send`) — không làm trước khi có số.

`invalidate()` — một dòng `self.perf.invalidate();` ở cuối các hàm đổi
tập tab/nhân: `tabs.rs::{open_new_tab, close_tab, sleep_tab, wake_tab,
handle_engine_failure}` và chỗ gán `tab.servo_pid = Some(pid)` trong
`servo_cef.rs`. Không có nó UI vẫn đúng, chỉ chậm tối đa 3s mới thấy số
mới; có nó thì tick kế (≤1s) sample lại. Tab mới mở chưa vào snapshot →
tooltip hiện fallback prior có nhãn, không hiện số của tab khác.

### 8.2 `crates/shadowbrowser/src/ui/app/chrome.rs` — chỉ đọc, không đo

Ba chỗ tiêu thụ, thay nguồn số, giữ nguyên fallback cũ:

1. **Tooltip tab + badge** (`paint_tab`, `tab_tooltip`, header menu chuột
   phải trong `show_tab_context_menu`): tính chuỗi RAM **trước** vòng
   `tab_uis.iter_mut()` trong `update_tab_visuals`/`refresh_tab_chrome`
   (tránh mượn chồng `self.perf` với `tab_uis`), truyền `ram: &str` vào
   `paint_tab`/`tab_tooltip` thay cặp `(mode, engine, servo_pid)`:

   ```rust
   let now = std::time::Instant::now();
   let ram_notes: std::collections::HashMap<TabId, String> = self
       .tab_uis
       .values()
       .map(|t| {
           let note = self
               .perf
               .tab_note(t.id, now)
               .unwrap_or_else(|| ram_note(t.mode, t.active_engine, t.servo_pid));
           (t.id, note)
       })
       .collect();
   ```

   `ram_note`/`ram_estimate`/`servo_rss_bytes` **giữ lại làm fallback**
   (chưa có snapshot, snapshot cũ, tab Failed/Loading-chưa-nhân). Đừng xoá
   trong patch wiring; xoá là việc riêng sau khi số sampler đã chạy thật.
2. **Status bar** (`total_ram_note`): số mới là **toàn cây tiến trình**
   (shell + overhead + renderer), khác tổng prior từng tab cũ — nhãn đã
   nằm trong chuỗi, không tự thêm `~RAM` nữa:

   ```rust
   fn total_ram_note(&self) -> String {
       if let Some(note) = self.perf.total_note(std::time::Instant::now()) {
           return note;
       }
       // … thân cũ giữ nguyên làm fallback …
   }
   ```
3. **Palette** (`palette_ui.rs::snapshot_palette_tabs`, tuỳ chọn cùng
   patch hoặc patch sau): `estimate_ram(mode, engine)` đang hard-code
   Chromium 192MiB (lệch prior core 160MiB). Thay bằng
   `self.perf.tab_sample(state.id, now)` → `Some(bytes)` trừ
   `Discarded`/`Internal` → `None`; `None` từ cache thì fallback
   `estimate_ram` cũ. Footer palette đổi chữ "(ước tính theo nhân)" →
   "(đo/ước tính theo tab)" vì số lúc đó trộn đo thật + pool + prior.

### 8.3 Kiểm chứng sau wiring

- `cargo test -p shadowbrowser perf_sampler::` + test chrome hiện có
  (`ram_note_never_fakes_a_measurement`, `tooltip_carries_engine_ram_and_pin`)
  phải xanh nguyên — fallback không đổi chữ.
- Chạy app thật: mở 1 tab Servo (tooltip `RAM: … MB (PSS đo từ renderer
  Servo)`, không `~`), 2 tab CEF (cả hai `~… chia đều PSS pool N renderer
  Chromium (CEF) đã đo`), 1 tab ngủ (`RAM: 0`), status bar
  `RAM cây tiến trình … (PSS)`. Đóng tab CEF → ≤1s sau pool chia lại.
- Đối chiếu QA: tổng PSS status bar khớp `ps`/`smem` của cây trong sai số
  một nhịp sample; `perf.last_sample_took()` ghi vào báo cáo nếu >16ms.
