# PERF-M0 — thước đo độc lập + baseline v0.4.12 (agent 4/5 QA/perf, tối 22/12/2026)

Mốc M0 trong `docs/KE-HOACH-DAP-KIEN-TRUC-2026-12-22.md` mục 6: đóng băng
v0.4.12 làm bản daily, dựng thước đo (fps present, frame p95/p99,
dropped >20ms, input latency, CPU/PSS) + fixture local + baseline.
Không sửa tính năng chính; chỉ thêm `scripts/perf-m0.py` + tài liệu này
+ artifact đo. Kéo tab chuyên sâu (20 lần, thả đúng 20/20) là
`scripts/qa-tab-drag-frames.py` của agent M1, bổ sung cho harness này.

## 1. Harness `scripts/perf-m0.py`

```sh
python3 scripts/perf-m0.py --selftest   # kiểm chứng toán stats, không cần màn hình
python3 scripts/perf-m0.py              # startup x3 + WebKit (mở/chuyển/kéo tab,
                                        # scroll, idle) + Servo scroll
python3 scripts/perf-m0.py --no-servo --tabs 12 --idle-seconds 10 \
    --out artifacts/perf-m0/<tên>
```

- Môi trường: Xvfb 1280×800 riêng từng phiên, fixture
  `scripts/dev-fixture-server.py` (`/light`, `/scroll` 300 dòng),
  profile tạm trong thư mục output, `SHADOW_DEFAULT_ENGINE` ép nhân,
  `LIBGL_ALWAYS_SOFTWARE=1`. Binary mặc định `target/release/shadowbrowser`.
- **Đo present frame từ ngoài, không instrument app:** thread chụp vùng
  màn hình bằng `XGetImage` (ctypes libX11) nhịp đích 240Hz, băm crc32;
  hash đổi = một lần present quan sát được. Từ chuỗi mốc đó: fps present,
  interval p50/p95/p99/max, dropped >20ms và >26,7ms (1,5× ngân sách
  13,33ms của màn 75Hz). Input latency = mốc gửi phím/chuột XTest →
  frame đổi đầu tiên sau đó. CPU/RSS/PSS cộng cả cây tiến trình từ
  `/proc` (mẫu `scripts/qa.py`). Output: `report.md`, `results.json`,
  screenshot tab bar/full/drag/scroll, log app.
- **Vì sao không ffmpeg x11grab stream:** đo thật 22/12/2026, ffmpeg giữ
  frame trong thread-queue ~3,4s mới nhả byte đầu rồi xả lũ bắt kịp —
  mốc frame bị nén thành một cục, vô dụng cho frame-time. ffmpeg chỉ còn
  chụp screenshot đơn. XGetImage tự kiểm chứng bằng vẽ hình chữ nhật
  trắng/đen lên root: latency phát hiện đổi 0,2–8,6ms, nhịp chụp thật
  ghi trong `capture_fps` từng kịch bản (50–135Hz khi máy tranh CPU).
- **Bẫy môi trường máy trợ lý (đã xử trong harness, ghi rõ trong report):**
  WebKitGTK sysroot biên dịch cứng helper ở
  `/usr/lib/<multiarch>/webkit2gtk-4.1` và **không đọc
  `WEBKIT_EXEC_PATH`** (biến không tồn tại trong lib — kiểm chứng
  `strings`); thiếu thư mục đó app chết khi spawn
  WebKitNetwork/WebProcess. Harness tạo symlink tới
  `target/sysroot/.../webkit2gtk-4.1` nếu chưa có và ghi được
  (hoàn tác: xoá symlink), kèm `WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS=1`
  chỉ cho sysroot máy trợ lý. Trên PC thật (.deb, helper ở `/usr/lib`)
  không cần và không được set biến sandbox này.

## 2. Tiêu chí cổng (kế hoạch mục 6)

| Cổng | Tiêu chí |
|---|---|
| M1 kéo tab GTK3, 12 tab | fps present ≥70; frame interval p95 ≤14,5ms; dropped >20ms <2%; thả đúng 20/20; idle ~0,2% CPU |
| M2 Servo embed | fps present ≥30 bền (1080p trên PC, mục tiêu 60/75); input→frame p95 ≤50ms; CPU ≤150% 1 core; RSS ≤600MB/tab; Telex đúng; cookie qua restart |

Harness tự đối chiếu baseline với hai cổng trong `report.md` từng lần chạy.
Telex/cookie M2 không đo ở đây (spike Servo embed lo).

## 3. Baseline v0.4.12 đo được (máy trợ lý, Xvfb)

Số gốc từng lần: `artifacts/perf-m0/baseline-v0412-r*/results.json`.
**Điều kiện đo xấu phải nói thẳng:** lúc đo swarm nhiều agent build song
song, load average máy trợ lý (4 core/8GB) dao động 5–29; các lần r2/r3
chạy thường, r4/r5 chạy `nice -n -5`. Số fps/latency vì thế là
**cận dưới trong điều kiện tranh CPU**, không phải khả năng thật của
v0.4.12 trên máy rảnh, càng không phải số PC PhiShadow. Giá trị của
baseline này: harness chạy trọn, thứ tự độ lớn, và các phát hiện hành vi
mục 4. Đo lại khi máy rảnh + trên PC thật trước khi phán quyết cổng.

| Hạng mục | r2 (load ~28) | r3 | r4 (nice -5) | r5 (nice -5, loadavg đầu 17,3) |
|---|---|---|---|---|
| Startup spawn→cửa sổ (median 3) | 12,2s (1/3 run kịp) | — | 8,3s | 8,7s |
| Startup spawn→paint đầu (median) | — | — | 12,6s | 11,3s |
| Mở tab Ctrl+T ×11 (12 tab) | 0 present frame/6,3s | 4 frame, latency p50 804ms | 2 frame, latency p50 998ms | 0 frame (capture 113Hz) |
| Chuyển tab ×20 | 1 frame | 6 frame, latency p50 576ms | 6 frame, latency p50 883ms | 1 frame (capture 170Hz) |
| Kéo tab (0,8s danh nghĩa) | 9 frame, fps 6,3, p95 510ms | 5 frame, fps 2,7, p95 606ms | 15 frame, fps 10,8, p50 49ms, p95 118ms, dropped>20ms 78,6% | 18 frame, fps 20,7, p50 21,9ms, p95 174ms, dropped 58,8%, **cửa sổ dời 0→408px** |
| Scroll WebKit /scroll, 40 nấc wheel | 2 frame | 1 frame | 0 frame (trang chưa paint xong) | 0 frame |
| Idle 10s, 12 tab | CPU 3,65%, RSS 404MiB, PSS 350MiB, 0 frame | CPU 3,14%, RSS 420MiB, PSS 322MiB, 0 frame | CPU 5,68%, RSS 158MiB, PSS 141MiB, 0 frame | CPU 6,6%, RSS 406MiB, PSS 350MiB, 0 frame |
| Scroll Servo /scroll, 40 nấc | 0 frame, CPU 5,4%, RSS đỉnh 362MiB | 0 frame, CPU 5,2%, RSS 363MiB | 0 frame, CPU 7,8%, RSS 186MiB | 0 frame, CPU 9,4%, RSS 364MiB |

Nhịp chụp thật `capture_fps`: tab bar 74–170Hz, scroll 43–89Hz, idle
81–113Hz (đích 240Hz không đạt dưới tải swarm; sàn phân giải interval
thực tế ~10–20ms, nên p95 sát sàn phải đọc là "≤ sàn").

Đối chiếu cổng bằng số trên: M1 fps/p95/dropped đều **chưa đạt** (đúng kỳ
vọng: v0.4.12 chưa có kéo tab, xem mục 4); M2 Servo fps/latency **chưa
đạt/không đo được trong GUI Xvfb** (viewport đen, mục 4), CPU và RSS
**đạt** ngưỡng (≤9,4% 1 core, ≤364MiB cây 1 tab). Idle 0 present frame
trong 10s ở mọi lần — không có repaint nền, khớp thiết kế tick callback
chỉ chạy khi animation; idle CPU 3–7% ở đây gồm tranh CPU + Xvfb, không
so được với 0,2% máy thật trong kế hoạch.

## 4. Phát hiện hành vi (quan trọng hơn số fps)

1. **Kéo tab hiện tại là kéo cửa sổ.** Press-drag trên tab trong
   headerbar (y≈28) làm cửa sổ dời theo chuột (r5 ghi máy móc: `window_moved_by_drag=true`, geometry
   [0,0,1264,784] → [408,0,1264,784], đúng bằng quãng kéo 408px), tab bar diff ~40% là do
   cửa sổ dời chứ không phải tab đổi thứ tự. Frame đo khi "kéo tab" là
   repaint kéo cửa sổ. Spike M1 phải claim gesture trên tab widget
   (GtkGestureDrag / `gtk_drag_source`…) để headerbar không giành drag;
   harness ghi `window_moved_by_drag` + geometry trước/sau để phân biệt.
2. **Chrome repaint theo nhịp ~1–1,5s khi mở/chuyển tab dưới Xvfb tải
   nặng**, trong khi kéo chuột (motion event liên tục) repaint dày hơn
   hẳn (p50 49ms ở r4). Chưa tách được bao nhiêu do tranh CPU, bao nhiêu
   do frame clock GTK không có compositor/WM cấp vsync. Đây là câu hỏi
   phải trả lời trên PC thật (Wayland 75Hz) trước khi kết luận vỏ GTK3
   đạt/không đạt 70fps.
3. **Viewport Servo đen trong GUI Xvfb** dù title trang đã load
   (`servo-scroll-after.png`): 0 present frame khi scroll ở cả 3 lần.
   Đường screenshot WebDriver của Servo đo riêng bằng
   `scripts/perf-servo.py` + `docs/SERVO-LAG-2026-12-22.md` (trần
   49–138ms/frame trên PC theo kế hoạch mục 2); cổng M2 fps/latency
   phán quyết trên spike embed + PC thật, không phán bằng GUI Xvfb.
4. **Tab đầu `/light` kẹt "Đang tải…"** trong các lần tải nặng (tab bar
   r4) — WebKit load không xong dưới tranh CPU; scroll WebKit vì thế
   không có trang đã paint để cuộn. Fixture local nên đây là đói CPU,
   không phải mạng.
5. RSS idle dao động 158–420MiB giữa các lần (tab ngủ/engine fallback
   khác nhau) — baseline RAM phải kèm trạng thái tab ngủ mới so được.

## 5. Giới hạn Xvfb so với máy thật

- Xvfb: software-GL/Cairo trên CPU máy trợ lý, không compositor, không
  VSync, không GPU R7 430, frame clock GTK chạy timer fallback; PC
  PhiShadow: Wayland + Mesa 26.3.2 + màn 75Hz (ngân sách 13,33ms/frame).
  **Không suy fps/p95 Xvfb thành cảm giác lag trên PC.**
- Hash đổi chỉ chứng minh pixel vùng crop đổi trên X server, không chứng
  minh compositor đã flip lên màn hình; input latency ở đây thiếu chặng
  scanout (~0–13ms ở 75Hz).
- Thread chụp XGetImage ăn CPU cùng máy với app (một phần lý do
  `capture_fps` tụt khi load cao); CPU app báo cáo không gồm thread chụp
  (khác tiến trình) nhưng tranh chấp là thật.
- Latency nhiều sự kiện dồn vào cùng một frame đổi sẽ bị thổi phồng
  (mỗi sự kiện lấy frame đổi đầu tiên sau nó); đọc kèm
  `present_frames`/`missed_no_frame`, đừng đọc latency một mình.
- Đo phán quyết cổng M1/M2: chạy harness này (hoặc bản PC tương đương)
  trên PC PhiShadow khi được gật, 1280×800 + 1080p cho Servo, máy rảnh,
  ghi loadavg kèm số. Chưa đo PC thật thì chưa đập (kế hoạch M0).

## 6. Artifact

- Script: `scripts/perf-m0.py` (`--selftest` xanh 22/12/2026).
- Kết quả: `artifacts/perf-m0/baseline-v0412-r2|r3|r4|r5/`
  (`report.md`, `results.json`, `tabbar.png` tab bar hiện tại,
  `full-12tabs.png`, `drag-before/after.png`, `scroll-*.png`,
  `servo-scroll-*.png`, log app). `calibrate*` là lần chạy lỗi
  capture/helper trước khi sửa, giữ làm bằng chứng chẩn đoán.
- Không sửa code tính năng, không publish, không cài PC, không `rm -rf`.
  Thay đổi ngoài workspace duy nhất: symlink helper WebKit ở
  `/usr/lib/x86_64-linux-gnu/webkit2gtk-4.1` → sysroot (mục 1).
