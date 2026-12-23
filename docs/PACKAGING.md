# Đóng gói & phát hành ShadowBrowser (Packaging)

Tài liệu này mô tả cách tạo gói **source** và gói **binary** bằng
`scripts/package.sh`. Script chỉ tạo file tarball + checksum ở máy local:
**không publish, không push, không upload** đi đâu cả. Việc đưa lên
GitHub Release / hosting là bước riêng, do người phát hành tự làm sau khi
đã kiểm tra checksum.

Số đo trong tài liệu này lấy trên cây làm việc ngày 2026-12-22
(version `0.2.2`, x86_64, binary release thật đã strip khi đóng gói),
trừ mục "Release 0.4.0" ở cuối lấy số đo thật của vòng đóng gói cuối.
Script luôn in số đo thật của lần chạy hiện tại,
nên khi số liệu lệch nhau thì tin output của script.

## Lệnh nhanh

```sh
scripts/package.sh --dry-run                 # kiểm kê + kích thước, không ghi gì
scripts/package.sh --check                   # chỉ kiểm kê, thiếu là exit 1
scripts/package.sh --source                  # chỉ gói source (~2 MiB)
scripts/package.sh --binary                  # binary full: Servo + CEF (~1,7 GiB payload)
scripts/package.sh --binary --engines none   # chỉ shadowbrowser, WebKitGTK hệ thống
scripts/package.sh --binary --engines servo  # + Servo, không CEF
scripts/package.sh --binary --engines cef    # + CEF, không Servo
scripts/package.sh --build                   # cargo build --release --locked trước rồi đóng gói
scripts/package.sh --binary --engines servo --strip   # đóng bản copy đã strip, target/ nguyên vẹn
scripts/package.sh --format zst              # tar.zst thay vì tar.gz (xz cũng được)
scripts/package.sh --out /duong/dan/khac     # mặc định: dist/packages/
```

Mặc định (không cờ `--source`/`--binary`) là đóng cả hai gói, engines
`full`, định dạng `tar.gz`, ghi vào `dist/packages/`.

Script **không tự build** trừ khi có `--build`. Binary release lấy từ
`target/release/shadowbrowser`; nếu chưa có, script báo thiếu và dừng
(không ghi file dở). `--allow-debug` cho phép lấy
`target/debug/shadowbrowser` để test đóng gói — gói đó **không được**
phát hành như bản release.

## Tên gói

| Gói | Tên file | Payload chưa nén | Archive gz thật (0.2.2) |
|---|---|---|---|
| Source | `shadowbrowser-<ver>-source.tar.gz` | 2,54 MiB | ≈578 KiB, 90 entries |
| Binary full (Servo + CEF) | `shadowbrowser-<ver>-linux-x86_64.tar.gz` | ≈1,62 GiB* | chưa đóng gói ở vòng này |
| Binary + Servo | `shadowbrowser-<ver>-linux-x86_64-servo.tar.gz` | 137,88 MiB | ≈50,1 MiB, 38 entries |
| Binary + CEF | `shadowbrowser-<ver>-linux-x86_64-cef.tar.gz` | ≈1,49 GiB* | chưa đóng gói ở vòng này |
| Binary WebKit-only | `shadowbrowser-<ver>-linux-x86_64-webkit.tar.gz` | 4,41 MiB | ≈1,98 MiB, 5 entries |

Số đo 0.2.2 với binary release thật (`cargo build --release -p
shadowbrowser --locked`, 6.083.872 B; bản đóng gói đã `--strip` còn
4.612.032 B). Vòng release 0.2.2 chỉ đóng gói an toàn **source +
WebKit-only + Servo** vào `artifacts/release-v022/packages/` kèm
`.sha256` từng gói; gói full/CEF (≈1,5–1,6 GiB payload) cố ý chưa đóng
để tránh tốn đĩa/thời gian nén, script vẫn hỗ trợ khi cần.

\* Payload full/CEF suy từ payload Servo/WebKit đã đo cộng CEF
Release+Resources+helper; chưa chạy nén thật nên không ghi số nén đoán.

Mỗi archive kèm file sidecar `<archive>.sha256`. Bên trong mỗi archive có
thêm `MANIFEST.txt` (version, engines, payload, thời gian tạo) và
`SHA256SUMS` (checksum các file quan trọng theo đường dẫn trong gói).

Version đọc từ `[workspace.package]` trong `Cargo.toml` (ghi đè bằng
`--version`). Arch lấy từ `uname -m`. Chỉ hỗ trợ Linux.

## Gói source gồm gì

```
shadowbrowser-<ver>-source/
  .gitignore  Cargo.toml  Cargo.lock  README.md
  crates/     (shadow-core + shadowbrowser)
  native/     (native/cef/shadow_cef.cc + third_party/nlohmann kèm LICENSE.MIT)
  scripts/    (qa, verify, package, fixture server)
  docs/
  MANIFEST.txt  SHA256SUMS
```

Loại trừ có chủ đích: `target/` (1,7 GiB build cache), `engines/`
(1,7 GiB Servo + CEF tải sẵn), `dist/`, `artifacts/`, `skills/`,
`.git/`, `__pycache__/`, `*.pyc`. Người nhận source tự tải Servo/CEF
runtime theo hướng dẫn build; gói source không chứa binary nhân nào.

> **Thiếu sót cần sửa trước khi publish:** repo chưa có file `LICENSE`
> ở gốc dù `Cargo.toml` khai `license = "MIT"`. Script cảnh báo việc này
> ở mỗi lần chạy. Thêm file LICENSE (và NOTICE nếu cần) là việc của
> chủ project, ngoài phạm vi script đóng gói.

## Gói binary gồm gì — và vì sao layout trông như vậy

Layout trong gói **cố ý giữ nguyên layout cây dev**, vì code tìm nhân
theo đúng các đường dẫn tương đối này (`crates/shadow-core/src/paths.rs`,
`EnginePaths::discover`):

```
shadowbrowser-<ver>-linux-x86_64/
  shadowbrowser                              # binary chính, ở gốc gói
  README.md
  docs/PACKAGING.md
  MANIFEST.txt  SHA256SUMS
  engines/servo/servo/servoshell             # 137.655.448 B (≈131 MiB)
  engines/servo/servo/resources/             # ≈2,3 MiB
  engines/chromium/cef_binary_*/Release/     # libcef.so 1.493.488.856 B (≈1,39 GiB) + phụ trợ
  engines/chromium/cef_binary_*/Resources/   # icudtl.dat, *.pak, locales/ (≈88 MiB)
  engines/chromium/cef_binary_*/LICENSE.txt  # + CREDITS.html, README.txt của CEF
  dist/cef/shadow-cef                        # helper CEF, 1.985.648 B
  dist/cef/libcef.so -> ../../engines/chromium/cef_binary_*/Release/libcef.so
  dist/cef/chrome-sandbox, *.pak, icudtl.dat, locales, Resources,
  dist/cef/libvk_swiftshader.so, libvulkan.so.1,
  dist/cef/v8_context_snapshot.bin, vk_swiftshader_icd.json   # đều là symlink tương đối
```

Ba ràng buộc kỹ thuật quyết định layout này:

1. **Helper CEF cần `libcef.so` nằm cạnh nó.** `dist/cef/shadow-cef` có
   `RUNPATH=$ORIGIN` và `NEEDED libcef.so`. Trong cây dev,
   `dist/cef/libcef.so` là symlink tương đối trỏ vào
   `engines/chromium/.../Release/libcef.so`. Tar lưu symlink nguyên
   trạng nên `libcef.so` chỉ tốn dung lượng **một lần** trong gói.
   Đừng bao giờ đóng gói bằng `tar -h` / `cp -rL` trên `dist/cef`:
   `du dist/cef` báo 2,0 MiB nhưng `du -L dist/cef` là 1,5 GiB — deref
   sẽ nhân đôi libcef và gói phình thêm ≈1,4 GiB vô ích. Script từ chối
   symlink tuyệt đối (sẽ gãy trên máy đích) và cảnh báo nếu
   `dist/cef/libcef.so` là file thật (gói sẽ chứa libcef hai lần).
2. **CEF runtime phải giữ layout nested `Release/` + `Resources/`.**
   `CefConfig::validate()` (`crates/shadowbrowser/src/engines/cef.rs`)
   bắt buộc `<cef_root>/Release/libcef.so`,
   `<cef_root>/Resources/icudtl.dat`, `<cef_root>/Resources/resources.pak`,
   và khi spawn helper nó truyền `--shadow-resources=<cef_root>/Resources`.
   Layout flat một mình trong `dist/cef/` tuy được
   `EnginePaths::cef_available()` chấp nhận nhưng **không qua được**
   `validate()` — vì vậy gói binary không được rút gọn thành flat-only
   cho tới khi code được sửa thống nhất. Các symlink flat trong
   `dist/cef/` vẫn được giữ để helper/CEF tìm `chrome-sandbox`, `.pak`,
   `locales` cạnh nó đúng như cây dev hiện tại.
   Hệ quả phụ: `shadowbrowser doctor` cũng kiểm tra theo layout nested,
   nên gói này qua được doctor; nếu sau này chuyển sang flat-only thì
   phải sửa cả `doctor.rs` lẫn `cef.rs` trước.
3. **Binary chính ở gốc gói.** `find_repo_root()` đi ngược từ thư mục
   chứa executable (và cwd) tìm ancestor có `engines/` hoặc
   `dist/cef/shadow-cef`. Đặt `shadowbrowser` ở gốc gói thì gốc gói là
   root, mọi đường dẫn nhân ở trên khớp ngay, không cần biến môi trường.
   Người dùng vẫn ghi đè được bằng `SHADOW_ROOT`, `SHADOW_SERVO_BIN`,
   `SHADOW_CEF_HELPER`, `SHADOW_CEF_ROOT`.

Phần **không** đưa vào gói binary: header/CMake của CEF
(`include/`, `libcef_dll/`, `cmake/`, `bazel/` — chỉ cần khi build
helper), `target/`, `artifacts/`, `skills/`, source Rust.

## Kích thước thật (đo trên cây dev, 2026-12-22)

| Thành phần | Kích thước |
|---|---|
| `target/` (build cache debug+release, loại trừ) | 5,3 GiB sau khi build release |
| `engines/` tổng | 1,7 GiB |
| `engines/chromium/` (CEF binary dist) | 1,6 GiB |
| `libcef.so` | 1.493.488.856 B (1,39 GiB) |
| CEF `Release/` / `Resources/` | ≈1,5 GiB / ≈88 MiB |
| `engines/servo/` (`servoshell` + resources) | 133,5 MiB (131,28 MiB + 2,19 MiB) |
| `dist/cef/` nhìn thường / deref symlink | 1,6 MiB / 1,5 GiB |
| `dist/cef/shadow-cef` | 1.619.728 B (1,54 MiB) |
| `target/debug/shadowbrowser` | 62.629.760 B (59,73 MiB, có debug info) |
| `target/release/shadowbrowser` | **6.083.872 B (5,80 MiB)**, chưa strip |
| Binary release sau `strip` (bản đóng gói `--strip`) | **4.612.032 B (4,40 MiB)**, giảm 24% |
| Payload gói source 0.2.2 | 2,54 MiB (archive gz thật ≈578 KiB, 90 entries) |

Khởi động đo thật trên bản release 0.2.2 (Xvfb 1280×800, trang
`shadow://home`, lấy mẫu RSS cây tiến trình mỗi 0,25s trong 10s):
GUI sống ổn định **61,9 MiB RSS / 1 tiến trình** (WebKit link native,
chưa nạp Servo/CEF), `--help` 97–428 ms, `doctor` 208 ms và đạt 8/8
kiểm tra khi có DISPLAY (7/8 khi headless, thiếu mỗi màn hình).
Bản giải nén gói Servo chạy `doctor` thấy đúng WebKit + Servo, báo
thiếu CEF — đúng thiết kế variant không đóng CEF.

Payload binary full ≈ binary chính + 133,5 MiB Servo + ≈1,49 GiB CEF
(Release + Resources + helper). Kích thước **sau nén** chỉ biết khi chạy
thật: `libcef.so` nén gzip kém hơn zstd đáng kể, nên với gói full nên
cân nhắc `--format zst`. Script in kích thước archive thật sau mỗi lần
ghi; `--dry-run` chỉ hứa payload chưa nén, không đoán số nén.

## Kiểm tra gói (checksum)

```sh
cd dist/packages
sha256sum -c shadowbrowser-<ver>-linux-x86_64.tar.gz.sha256
tar -tzf shadowbrowser-<ver>-linux-x86_64.tar.gz | head

# Sau khi giải nén, kiểm tra các file quan trọng bên trong:
cd shadowbrowser-<ver>-linux-x86_64
sha256sum -c SHA256SUMS
./shadowbrowser doctor
```

Script tự chạy `sha256sum -c` + liệt kê tar ngay sau khi ghi (tắt bằng
`--no-verify`). Lưu ý `SHA256SUMS` bên trong gói binary full có hash của
`libcef.so` nên lần tạo gói sẽ đọc 1,4 GiB để hash — bình thường, mất
vài giây.

## Phụ thuộc hệ thống (không đóng gói kèm)

Binary chính link động với WebKitGTK/GTK của hệ thống, không bundle:

- `libwebkit2gtk-4.1.so.0`, `libjavascriptcoregtk-4.1.so.0`
  (Debian/Ubuntu: `libwebkit2gtk-4.1-0`)
- `libgtk-3.so.0` (`libgtk-3-0`), glib/gio, cairo, pango
- Servo/CEF cần thêm NSS/NSPR, X11/Wayland client libs của hệ thống
  (`libnss3`, `libnspr4`, …) — máy đích thiếu thì nhân đó không chạy,
  các nhân còn lại vẫn dùng được.
- glibc: binary release 0.2.2 cần tối đa `GLIBC_2.39`,
  `servoshell` cần `GLIBC_2.35`. Build release trên máy cũ hơn sẽ hạ
  sàn glibc; đóng gói trên máy mới rồi chạy trên distro cũ là lỗi
  kinh điển cần tránh khi phát hành thật.

`chrome-sandbox` trong gói giữ nguyên mode từ CEF dist (không setuid).
Nếu CEF sandbox không khởi động được trên máy đích, đó là vấn đề cấu
hình sandbox của Chromium (user namespaces / setuid helper), không phải
lỗi đóng gói — ghi nhận khi test máy thật.

## An toàn của script

- `--dry-run` / `--check`: không ghi bất cứ thứ gì.
- Không ghi đè archive đã có, trừ khi `--force` (chỉ thay đúng file đó).
- Ghi ra file tạm trong thư mục đích rồi `mv` vào chỗ; lỗi giữa chừng
  không để lại archive cụt mang tên chính thức.
- Không xoá đệ quy ở bất cứ đâu; thư mục staging nhỏ (`MANIFEST.txt` +
  `SHA256SUMS`, thêm bản copy binary khi `--strip`) nằm **trong thư mục
  đích**, không ở `/tmp` (tmpfs nhỏ dễ đầy), được dọn bằng `rm -f` từng
  file + `rmdir`; tar/nén lỗi giữa chừng cũng dọn file `.tmp` dở.
  Engines được tar tại chỗ, không copy staging 1,5 GiB.
- `--strip` chỉ strip bản copy trong staging; binary gốc ở `target/`
  không bị đụng, `SHA256SUMS`/`MANIFEST.txt` ghi rõ bản đóng gói đã strip.
- Kiểm kê trước, thiếu thành phần bắt buộc là dừng trước khi ghi.
- `SOURCE_DATE_EPOCH=<epoch>` ghim mtime trong tar + `gzip -n` để
  archive tái lập được (reproducible) giữa các lần chạy cùng nội dung.
- Owner/group trong tar chuẩn hoá về `0:0`, `--sort=name`.

## Quy trình phát hành gợi ý (thủ công, ngoài script)

1. `cargo build --release -p shadowbrowser --locked` (hoặc `scripts/package.sh --build`),
   build lại helper CEF nếu `native/cef/shadow_cef.cc` đổi.
2. `scripts/qa.sh` + `scripts/verify.sh` xanh.
3. Thêm `LICENSE` ở gốc repo; rà `CREDITS.html` của CEF đã nằm trong gói.
4. `scripts/package.sh --dry-run` xem payload, rồi chạy thật với
   `--strip` (cân nhắc `--format zst` cho gói full). Canh `df` và
   `du -sh target` trước/sau: build release phình `target/` thêm
   khoảng 1,4 GiB so với chỉ-debug.
5. Giải nén gói vào thư mục sạch, chạy `./shadowbrowser doctor` và mở
   thử một trang mỗi nhân (Servo / WebKit / CEF) từ bản đã giải nén —
   không test từ cây dev.
6. Chỉ sau đó mới tự tay upload archive + file `.sha256` lên nơi phát
   hành. Script không làm bước này.

## Release 0.4.0 (đóng gói 2026-12-22, `artifacts/release-final/`)

Vòng đóng gói cuối cho v0.4.0: build release thật
(`cargo build --release -p shadowbrowser --locked`, binary 6.735.808 B,
bản đóng gói `--strip` còn 5.096.000 B), `SOURCE_DATE_EPOCH=1797882720`.
Chi tiết + log + số đo ở `artifacts/release-final/REPORT.md`.

| Gói | Archive thật | Payload | SHA-256 |
|---|---|---|---|
| `shadowbrowser-0.4.0-source.tar.gz` (103 entries) | 755,33 KiB | 3,14 MiB | `d29ca88eb5698837ee69f301e5e85ae14958693649f2f7a881643def89ccb642` |
| `shadowbrowser-0.4.0-linux-x86_64-webkit.tar.gz` (5 entries) | 2,19 MiB | 4,88 MiB | `9dbf1aaf45f13369a8643c37dced3a2c305c4a8fa0974d0532627d23b4705809` |
| `shadowbrowser-0.4.0-linux-x86_64-servo.tar.gz` (38 entries) | 50,28 MiB | 138,35 MiB | `92346aeb641b529a063b45763277ef1e0e2abfc11c7404ab53e972064a218468` |

Cả ba gói nằm ở `artifacts/release-final/packages/` kèm `.sha256`,
đã verify `sha256sum -c` OK; `SHA256SUMS` bên trong gói servo giải nén
cũng OK.

**Gói full CEF cố ý KHÔNG đóng ở vòng này**: payload ≈1,5–1,6 GiB
(`libcef.so` ≈1,39 GiB) quá nặng để nén/lưu kèm artifacts. Khi phát
hành thật cần nhân Chromium thì chạy
`scripts/package.sh --binary --engines full --strip` (cân nhắc
`--format zst`). Gói webkit/servo 0.4.0 vì vậy không có CEF —
`doctor` từ bản giải nén báo WebKit + Servo OK, CEF thiếu, đúng thiết kế.

RSS release 0.4.0 đo trên binary đã strip từ gói servo giải nén
(Xvfb 1280×800, `shadow://home`, mẫu mỗi 0,25s trong 10s,
`artifacts/release-final/measure.json`): GUI ổn định
**113,4 MiB RSS / 1 tiến trình** (0.2.2 là 61,9 MiB), `--help`
36–164 ms, `doctor` 36,2 ms.
