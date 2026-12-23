# QA tab drag frames — p95/dropped (micro 11, 22/12/2026)

Harness: `scripts/qa-tab-drag-frames.py`. Chỉ QA/script/docs — không sửa
tính năng chính, không cài PC, không publish.

## Vì sao tách khỏi perf-m0

`scripts/perf-m0.py` đo tổng thể (startup/mở/chuyển/kéo tab 1 lần/scroll/
idle) cho baseline M0. Harness này chỉ chuyên **kéo tab lặp N lần** để
phán cổng M1 trong `docs/KE-HOACH-DAP-KIEN-TRUC-2026-12-22.md` mục 6:

- fps present khi kéo ≥ 70
- frame interval p95 ≤ 14,5 ms
- dropped (interval > 20 ms) < 2 %
- thả đúng 20/20 (mặc định `--reps 20`, kéo qua lại hai chiều)

Driver X11/capture/launch tái dùng từ `perf-m0.py` (import lúc chạy),
không nhân bản. `--selftest`/`--analyze` chạy độc lập, không cần màn hình
hay perf-m0.

## Ba chế độ

```sh
# 1. Kiểm chứng toán harness bằng trace tổng hợp xác định (chạy trước
#    khi tin bất kỳ số live nào)
python3 scripts/qa-tab-drag-frames.py --selftest

# 2. Live: Xvfb riêng + fixture + app WebKit, mở 8 tab, kéo 20 lần
python3 scripts/qa-tab-drag-frames.py --reps 20 --tabs 8
#    -> artifacts/qa-tab-drag/<timestamp>/{trace,results}.json,
#       report.md, drag-NN-before/after.png, app-*.log, profile-*/

# 3. Tính lại stats/verdict từ trace đã ghi (mốc frame thô)
python3 scripts/qa-tab-drag-frames.py --analyze artifacts/qa-tab-drag/<ts>/trace.json
```

Exit code: `0` PASS/selftest xanh, `1` FAIL/NO-DRAG, `2` lỗi chạy
(app không lên, thiếu binary/trace hỏng) — lỗi chạy không bao giờ bị
báo thành verdict hiệu năng.

## Định nghĩa số

| Khái niệm | Định nghĩa |
|---|---|
| budget | `1000/--refresh` ms, mặc định 75 Hz → 13,333 ms (màn PhiShadow ép 75 Hz) |
| percentile | nearest-rank trên mẫu đã sắp xếp (cùng quy ước `shadow-core/src/perf.rs`) |
| fps present | `(frame-1)/(mốc cuối-mốc đầu)` trong cửa sổ press→release; gộp nhiều lần kéo thì `1000/mean(interval)` — không chia cho thời lượng kéo để pha tĩnh đầu/cuối không tụt fps giả |
| dropped >20 ms | định nghĩa cổng M1 |
| dropped >1,5× / >2× budget | lỡ ≥1 / ≥2 vsync ở refresh đích |
| missed_vsyncs | `sum(max(0, round(interval/budget)-1))` |
| jank buckets | interval theo ≤1×, ≤1,5×, ≤2×, ≤4×, >4× budget |
| thả đúng | tab bar trước/sau thả diff > 0,05 % **và cửa sổ không dời** |

Gộp aggregate nối interval của mọi lần kéo nhưng chèn đệm đúng 1 budget
giữa các lần, nên không sinh dropped giả ở mối nối.

## Verdict

- **PASS** — đủ frame, đạt cả ba cổng fps/p95/dropped, thả đúng mọi lần.
- **FAIL** — có drag thật nhưng trượt ≥1 cổng.
- **NO-DRAG** — <8 frame trong lúc kéo ở bất kỳ lần nào, **hoặc cửa sổ
  dời vị trí >2 px khi kéo** (kéo tab đang là kéo headerbar/cửa sổ),
  hoặc thả xong tab bar không đổi. p95/dropped lúc này vô nghĩa và
  không được đọc là PASS.
- **INSUFFICIENT** — trace thiếu mốc frame thô hoặc <20 interval.
  File chỉ có số gộp sẵn (vd `results.json` của perf-m0) không tính
  lại được và bị báo rõ thay vì đoán.

## Selftest (15/15 xanh, 22/12/2026)

Trace tổng hợp xác định, seed cố định:

- 75 Hz hoàn hảo → PASS, p95 = 13,33 ms, dropped 0 %, missed 0, fps 75.
- Jitter ±15 % → p95 trong [13,33; 15,34] ms, dropped >20 ms vẫn 0 %.
- Rớt 2 vsync mỗi 20 frame (interval 40 ms) → FAIL, dropped ≈3,5 %,
  max 40 ms, missed = 2/lần rớt, p95 vẫn 13,33 ms (rớt ít không kéo p95).
- Tĩnh (chỉ frame press/release) → NO-DRAG, không PASS giả.
- Frame hoàn hảo nhưng cửa sổ dời 360 px → NO-DRAG.
- Percentile 1..100 → p50/p95/p99 = 50/95/99.

## Baseline live v0.4.12 (smoke 4 reps, `artifacts/qa-tab-drag/smoke-4reps/`)

Chạy thật trên Xvfb 1280×800, 6 tab, kéo tab đầu qua lại 2 bề rộng tab,
0,8 s/lần:

- **0 frame present trong lúc kéo ở cả 4/4 lần** (capture ~171 fps).
- Screenshot trước/sau cho thấy **cửa sổ dời vị trí** theo chuột và
  tab không đổi thứ tự: v0.4.12 chưa có drag-reorder, kéo tab = kéo
  headerbar. Diff tab bar ~40 % là do cửa sổ dời + title load, không
  phải reorder — lý do harness có cổng `window_moved_px`.
- Verdict đúng kỳ vọng: **NO-DRAG** (bản smoke đầu báo INSUFFICIENT;
  harness đã sửa thứ tự phán để NO-DRAG ưu tiên, kèm fail-fast khi app
  không lên và offset toạ độ theo gốc cửa sổ).

Đây là baseline "chưa có tính năng", không phải số hiệu năng. Khi spike
M1 có drag thật, chạy `--reps 20` và đọc p95/dropped/fps trong
`report.md`; cổng cuối vẫn phải đo lại trên PC thật (Wayland 75 Hz,
i3-4350/R7 430) vì Xvfb không có compositor/VSync/GPU thật và x11grab
240 fps lượng tử hoá mốc frame ~4,2 ms.

## Blocker launch trên máy trợ lý (ghi nhận 22/12/2026 ~19:13 VN)

Sau lượt smoke thành công lúc 19:12, các lượt live tiếp theo app chết
ngay khi spawn WebKit helper:

```
ERROR: Unable to spawn a new child process:
"/usr/lib/x86_64-linux-gnu/webkit2gtk-4.1/WebKitNetworkProcess"
(No such file or directory)
```

Helper chỉ có trong `target/sysroot/.../webkit2gtk-4.1/`, đường dẫn
compiled-in là `/usr/lib/...`, và `WEBKIT_EXEC_PATH` (đã set đúng tới
sysroot) không được bản lib này tôn trọng — MiniBrowser của chính
sysroot cũng chết y hệt. `WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS=1`
(perf-m0 đã thêm) không cứu được ca này. Harness hiện retry launch
1 lần rồi exit 2 kèm log, không phán verdict giả. Việc sửa sysroot/
helper path thuộc micro perf-m0/QA hạ tầng, ngoài phạm vi micro 11;
khi launch chạy lại được, chỉ cần chạy lại lệnh live ở trên.

## Hiệu chuẩn toạ độ

Mặc định `--tab-y 24 --tab-x0 8 --tab-w 180` (theo perf-m0), cộng offset
gốc cửa sổ đọc từ X11. Geometry tab đổi (tab thu nhỏ, vertical tabs)
thì chỉnh ba tham số này theo screenshot `drag-01-before.png`; harness
ghi `window_geometry` + toạ độ từng lần kéo vào trace để đối chiếu.
