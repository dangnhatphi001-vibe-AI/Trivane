# ShadowBrowser QA / performance

Một lệnh chạy toàn bộ kiểm chứng: build, test, fixture, CLI, chụp màn hình
nhân (probe), mở GUI dưới Xvfb và đo RAM/CPU khởi động. Không cần mạng —
mọi trang test đều do fixture server nội bộ phục vụ.

## Chạy nhanh

```sh
scripts/qa.sh              # full: env, fixture, core-tests, build,
                           # engines-tests, cli-smoke, probe, gui, gui-long
scripts/qa.sh --quick      # env + fixture + CLI smoke (không build/test/GUI)
scripts/verify.sh          # chỉ test nhân thật, THIẾU nhân là FAIL (không skip)
scripts/verify.sh --full   # full QA + bắt buộc có nhân
```

Kết quả ghi vào `artifacts/qa/<timestamp>/` (đã gitignore):

- `report.md` — bảng tổng kết + chi tiết + metrics
- `summary.json` — cùng dữ liệu, dạng máy đọc
- `logs/<stage>.log` — log thô từng stage
- `probe-servo.png`, `probe-cef.png` — ảnh probe từng nhân
- `gui-servo.png`, `gui-webkit.png`, `gui-chromium.png` — ảnh GUI thật
  từng nhân (kèm `gui-light.png` = bản sao ảnh Servo, tên cũ)
- `gui-long-01-*.png` … `gui-long-14-omnibox.png`
  (07 vertical, 09 split, 11 palette, 12 home, 13 menu, 14 omnibox),
  `gui-long-sleep-0*.png` — ảnh từng bước tương tác của stage `gui-long`

Exit code: `0` khi không có stage FAIL/BLOCKED; `1` nếu có.
Thêm `--allow-blocked` nếu chỉ muốn xem báo cáo trên máy thiếu điều kiện.

## Đọc kết quả: PASS / FAIL / BLOCKED / SKIP / WARN

- **PASS** — chạy thật và đạt.
- **FAIL** — chạy thật và hỏng. Đây là lỗi cần sửa.
- **BLOCKED** — máy này không chạy được (thiếu gói `-dev`, thiếu thư viện
  nhân, source chưa đủ module…). Báo cáo ghi rõ thiếu gì + lệnh cài.
  BLOCKED không phải lỗi code, nhưng cũng không phải "đã kiểm chứng".
- **SKIP** — stage bị tắt bằng cờ, hoặc không áp dụng.
- **WARN** — chạy được một phần (vd một nhân probe được, nhân kia thiếu lib).

## Các stage

| Stage | Làm gì |
|---|---|
| `env` | cargo/rustc, Xvfb, ffmpeg, pkg-config (`gtk+-3.0`, `webkit2gtk-4.1`, `dbus-1`), đĩa/RAM, binary nhân + thư viện thiếu qua `ldd`, module khai trong `lib.rs` có file thật chưa |
| `fixture` | `dev-fixture-server.py --self-test`: kiểm tra hợp đồng mọi route |
| `core-tests` | `cargo test -p shadow-core` |
| `build` | `cargo build -p shadowbrowser` (thêm `--release` cho bản release). Nếu `target/` vượt `--target-cap-gb` (mặc định 10 GiB) thì BLOCKED và **không xóa gì** — tự dọn hoặc nâng trần |
| `engines-tests` | `cargo test -p shadowbrowser --test engines` (Servo WebDriver + CEF helper thật). Mặc định thiếu nhân thì test tự skip; `--require-engines` biến skip thành FAIL. CEF cần display (`CefInitialize` fail khi headless) nên QA tự cấp Xvfb nếu chưa có `DISPLAY`/`WAYLAND_DISPLAY`; `scripts/verify.sh` cũng vậy |
| `cli-smoke` | `--help`, `doctor`, `resolve` cho `/light`, `/heavy`, YouTube; mỗi lệnh chạy 3 lần lấy median ms. `doctor` exit 1 khi có check nhân fail là bình thường (nó là báo cáo), chỉ fail khi không in gì |
| `probe` | `probe servo /light` + `probe cef /heavy`, kiểm tra PNG thật, đúng kích thước, không trắng. Nhân thiếu lib thì BLOCKED kèm danh sách lib thiếu. Probe CEF cũng tự cấp Xvfb khi headless như trên |
| `gui` | Mở GUI dưới Xvfb (1280×800) **một lần cho mỗi nhân** — Servo `/light`, WebKitGTK `/light`, CEF `/heavy?nodes=300` — ép nhân bằng `SHADOW_DEFAULT_ENGINE`, mỗi nhân `SHADOW_HOME` riêng, chụp bằng ffmpeg x11grab, lấy mẫu cây tiến trình mỗi 250 ms trong `--gui-seconds` giây/nhân (mặc định 8; `--gui-engines servo` để chạy subset). Ảnh cuối bị kiểm tra riêng vùng trang (dưới thanh chrome, y≥20%): báo số màu + màu chiếm ưu thế; viewport phẳng một màu (>99,5% một màu hoặc ≤8 màu) là FAIL dù chrome UI hiện — regression guard cho lỗi GtkOverlay main-child ẩn trước lần allocate đầu khiến widget nhân kẹt 1×1, viewport đen `#0d1017` cả 3 nhân (21/12/2026, probe PNG vẫn tốt; xem `docs/VIEWPORT-BLACK-INVESTIGATION.md`). Chỉ cần một nhân FAIL là stage FAIL |

| `gui-long` | Phiên tương tác dài dưới Xvfb 1440×900, ép WebKitGTK (split từ chối tab Servo/CEF), bơm phím thật qua XTest (`ctypes` + `libXtst`, không cần xdotool; thiếu libXtst là BLOCKED). Phiên chính 14 bước: tab 1 `/light` → **tab 2** Ctrl+T + Ctrl+L gõ `/second` → **chuyển tab** Ctrl+1/Ctrl+2 → **resize** cửa sổ 900×640 rồi về 1240×830 bằng `XResizeWindow` (kiểm tra geometry thật) → **vertical tabs** Ctrl+Alt+V bật/tắt → **split** Ctrl+Alt+S bật/tắt → **command palette** Ctrl+Shift+P → **home** Ctrl+L gõ `shadow://home` (Alt+Home chỉ dispatch từ viewport trang) → **menu chính** click XTest thật vào nút ⋮ (Alt+F/F10 đã bind trong registry nhưng `OpenMenu` chưa wired, trả false) → **omnibox** Ctrl+L gõ `second` xem gợi ý lịch sử. Ba bước cuối không kiểm tra viewport (trang nội bộ nền tối chiếm ưu thế theo thiết kế; popover phủ lên trang) — diff ảnh là khẳng định. Phiên hai **sleep/wake**: `SHADOW_MAX_AWAKE_BG=0` + `SHADOW_TAB_SLEEP_SECS=15` (trần kẹp tối thiểu 15 s; ngân sách 0 tab nền thức khiến tab nền ngủ ngay tick 1 s), mở tab 2 `/second` cho tab 1 ngủ, Ctrl+1 đánh thức (tải lại `/light`). Mỗi bước chụp `gui-long-*.png`, kiểm tra viewport không phẳng và **diff ảnh so với bước trước** (thu nhỏ 320×200, pixel đổi >12/255; diff <0,05% là FAIL vì bước không có tác dụng nhìn thấy; viewport bị màu nền app `#0d1017` chiếm >50% cũng FAIL dù số màu qua ngưỡng phẳng). RAM/CPU (RSS/PSS cây tiến trình, CPU % 1 core, số process) lấy mẫu mỗi 250 ms và báo **theo từng phase** (`tab2-idle`, `split-on`, `home-idle`, `menu-open`, `omnibox-open`, `sleep-tab1-asleep`, `sleep-woken`…) trong report + `summary.json` (`gui-long` → `metrics.sessions[].phases`). Tắt bằng `--skip-gui-long`; chạy riêng: `--only gui-long --skip-build`. **Diff PASS không chứng minh layout đúng** — vẫn phải xem ảnh: rerun `artifacts/overnight-final/qa-full2` (22/12/2026, `--target-cap-gb 12`) PASS 9/9 stage, exit 0, nhưng `gui-long-sleep-02-tab2-tab1-asleep.png` vẫn còn toast sleep là hộp đen không chữ ở đáy viewport (ảnh `sleep-03` sau khi wake thì toast có chữ); vertical sidebar trong `gui-long-07-vertical-tabs.png` lần này đã sát mép trái |

## Số đo RAM/CPU (stage `gui`)

- **peak RSS**: tổng RSS của tiến trình chính + mọi tiến trình con
  (renderer/helper) tại thời điểm cao nhất. RSS cộng dồn đếm trùng trang
  dùng chung, nên đây là cận trên.
- **peak PSS**: tổng PSS từ `/proc/<pid>/smaps_rollup` — chia đều trang
  dùng chung, sát RAM thật hơn. Không đọc được thì báo trống.
- **idle RSS/PSS**: trung bình ~3 giây cuối, khi trang đã yên.
- **avg / idle CPU**: tổng tick CPU của cây tiến trình / thời gian
  (toàn phiên / ~3 giây cuối), tính theo % của 1 core
  (100% = 1 core chạy hết công suất).
- **first viewport frame**: giây từ lúc spawn tới ảnh chụp đầu tiên mà
  **vùng trang** không phẳng (quét mỗi 0,5 s) — chrome hiện mà trang
  chưa present thì chưa tính. Muốn số khởi động "lạnh" đáng tin: chạy
  QA ngay sau reboot, hoặc ít nhất đừng chạy build ngay trước
  (cache đĩa còn nóng).

Mọi số trên đo **riêng từng nhân**; metrics trong `summary.json` mang
tiền tố `gui_servo_*`, `gui_webkit_*`, `gui_chromium_*` (kèm
`gui_<nhân>_viewport` = số màu/màu ưu thế/blank).

So sánh giữa các lần chạy: cùng máy, cùng `--gui-seconds`, cùng profile
(debug/release). Số debug luôn nặng hơn release — đừng so chéo.

## Fixture server

```sh
python3 scripts/dev-fixture-server.py            # http://127.0.0.1:8765/light
python3 scripts/dev-fixture-server.py 9000 --quiet
python3 scripts/dev-fixture-server.py --self-test
```

Route chính (id/title ổn định, test dựa vào đó — đừng đổi):

| Route | Dùng để test |
|---|---|
| `/light` | trang nhẹ Servo: link `#go`, input `#name`, nút JS `#btn` → `#out` |
| `/second` | đích của link/redirect/popup (`#second-ok`) |
| `/heavy?nodes=300&spin=0` | canvas + DOM nặng + đo FPS (`#fps`, `window.__fps`, `window.__heavyReady`) cho CEF; `spin` = ms bận main-thread lúc load |
| `/form` | form GET + POST, POST echo field vào `#form-result` (mật khẩu bị che `***`) |
| `/links` | đủ loại link: nội bộ, neo, `target=_blank`, `mailto:`, `tel:`, download, `javascript:`, redirect, 404 |
| `/popup` | mở tab mới `target=_blank` |
| `/redirect`, `/redirect-301`, `/redirect-chain?n=3`, `/redirect-loop` | chuyển hướng 302/301, chuỗi, vòng lặp |
| `/delay3`, `/slow`, `/delay/<ms>`, `/drip` | trang chậm: fallback khi load timeout, body nhỏ giọt |
| `/missing`, `/status/<code>` | lỗi HTTP |
| `/echo`, `/api/json` | fetch/XHR, kiểm tra header/query/body |
| `/cookie`, `/cookie/read`, `/storage` | cookie + local/sessionStorage |
| `/scroll`, `/blank`, `/unicode`, `/js-error`, `/img.svg`, `/download` | cuộn dài, trang trống, tiếng Việt/emoji, JS lỗi, ảnh, tải file |
| `/health` | `ok` — script chờ server sẵn sàng bằng route này |
| `/` | mục lục mọi route |

Hợp đồng route được ghim ở hai nơi: `--self-test` trong chính server và
`crates/shadowbrowser/tests/fixture_routes.rs`.

## Điều kiện trên máy chạy QA

- Rust qua rustup (`cargo` trong PATH hoặc `~/.cargo/bin/cargo`, hoặc đặt `CARGO`).
- Gói hệ thống (Ubuntu/Debian):
  `sudo apt install libgtk-3-dev libwebkit2gtk-4.1-dev libdbus-1-dev pkg-config xvfb ffmpeg`
- Nhân Servo cần thư viện GStreamer của nó; CEF cần `dist/cef/libcef.so`
  resolve được trên máy đó (không phải symlink sang máy khác).
  Stage `env` liệt kê chính xác lib nào thiếu qua `ldd`.

## Tùy chọn hay dùng

```sh
scripts/qa.sh --release                 # đo bản release (số RAM/CPU thật hơn)
scripts/qa.sh --skip-gui --skip-probe   # chỉ build + test + CLI
scripts/qa.sh --only env,fixture,core-tests   # chạy đúng vài stage
scripts/qa.sh --gui-seconds 20          # lấy mẫu GUI lâu hơn (mỗi nhân)
scripts/qa.sh --only gui --skip-build --gui-engines servo,webkit
scripts/qa.sh --only gui-long --skip-build   # chỉ phiên tương tác dài
scripts/qa.sh --skip-gui-long                # full nhưng bỏ gui-long
                                        # chỉ regression viewport 2 nhân
scripts/qa.sh --out artifacts/qa/before # đặt tên thư mục kết quả để so sánh
scripts/qa.sh --bin target/release/shadowbrowser --skip-build
scripts/qa.sh --jobs 4                  # cargo -j (mặc định 2 cho máy ít RAM)
```

QA không xóa gì cả: không dọn `target/`, không đụng dữ liệu người dùng
(GUI/probe chạy với `SHADOW_HOME` nằm trong thư mục kết quả).
