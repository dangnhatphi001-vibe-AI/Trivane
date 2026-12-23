# Cài đặt ShadowBrowser (user-local)

`scripts/install.sh` cài ShadowBrowser vào thư mục người dùng — mặc định
`~/.local` — **không sudo, không ghi vào thư mục hệ thống** (`/usr`,
`/etc`, …). Gỡ cài đặt cũng chỉ xoá đúng những file installer đã ghi,
dữ liệu duyệt web của bạn được giữ nguyên.

Script chạy được từ hai loại cây nguồn:

- **Cây dev**: binary ở `target/release/shadowbrowser`, nhân ở `engines/`
  và helper CEF ở `dist/cef/` (build trước, xem mục Yêu cầu).
- **Gói binary đã giải nén** (xem [PACKAGING.md](PACKAGING.md)):
  `./shadowbrowser` ở gốc gói kèm `engines/` + `dist/cef/` tuỳ variant.

## Lệnh nhanh

```sh
scripts/install.sh --check        # chỉ kiểm tra binary/WebKit/Servo/CEF
scripts/install.sh --dry-run      # in kế hoạch + dung lượng, không ghi gì
scripts/install.sh                # cài vào ~/.local (nhân nào có sẵn thì cài)
scripts/install.sh --engines none # chỉ WebKitGTK hệ thống, nhẹ nhất
~/.local/bin/shadowbrowser doctor # kiểm tra nhân sau khi cài
scripts/install.sh --uninstall --dry-run  # xem trước sẽ gỡ những gì
scripts/install.sh --uninstall    # gỡ cài đặt, giữ dữ liệu người dùng
```

Chạy lại `scripts/install.sh` khi đã có bản cài là **nâng cấp**: file
được thay tại chỗ, file của bản cũ không còn trong kế hoạch mới (ví dụ
hạ từ full xuống `--engines none`) được gỡ để trả lại dung lượng.

## Yêu cầu

| Thành phần | Bắt buộc? | Ghi chú |
|---|---|---|
| Linux x86_64 | Có | Installer từ chối hệ điều hành khác |
| Binary `shadowbrowser` | Có | `cargo build --release -p shadowbrowser --locked`, hoặc gói binary, hoặc `--binary PATH` |
| WebKitGTK 4.1 + GTK3 hệ thống | Có | Binary link động, không đóng gói kèm. Debian/Ubuntu: `sudo apt install libwebkit2gtk-4.1-0 libgtk-3-0` |
| Servo (`engines/servo/servo/servoshell`) | Tuỳ chọn | Thiếu thì nhân Servo không cài, các nhân còn lại vẫn chạy. Cần thêm thư viện hệ thống của Servo (GStreamer, NSS…) — `--check` liệt kê thư viện còn thiếu |
| CEF (`dist/cef/shadow-cef` + `engines/chromium/cef_binary_*/`) | Tuỳ chọn | Cần đủ helper, `Release/libcef.so`, `Resources/icudtl.dat`, `Resources/resources.pak` và symlink `dist/cef/libcef.so` resolve được |
| Dung lượng trống | Có | Installer kiểm tra trước khi copy; full Servo+CEF khoảng 1,7 GiB |

`--check` và `--dry-run` in từng mục `[OK]` / `[THIẾU]` / `[BỎ QUA]` /
`[CẢNH BÁO]` và thoát mã 1 nếu mục bắt buộc chưa đạt — cài thật cũng
dừng trước khi ghi bất cứ thứ gì trong trường hợp đó. Ngoại lệ duy
nhất là `--ignore-missing-deps`: vẫn cài khi thiếu WebKitGTK (binary sẽ
không chạy cho tới khi bạn cài `libwebkit2gtk-4.1-0`), dùng khi chuẩn bị
máy trước hoặc test installer.

Nhân được chọn bằng `--engines`:

| Mode | Cài gì | Payload tham khảo (0.3.0) |
|---|---|---|
| `auto` (mặc định) | Nhân nào có sẵn và đủ trong cây nguồn | tuỳ cây nguồn |
| `full` | Servo + CEF, thiếu nhân nào là dừng | ≈1,63 GiB, 281 file/symlink |
| `servo` | Chỉ Servo | ≈140 MiB |
| `cef` | Chỉ CEF/Chromium | ≈1,5 GiB |
| `none` | Chỉ binary, WebKitGTK hệ thống | ≈5,8 MiB |

## Cài vào đâu

```text
~/.local/
  bin/shadowbrowser                     # wrapper: đặt SHADOW_ROOT rồi exec app
  lib/shadowbrowser/
    shadowbrowser                       # binary chính
    engines/                            # luôn tồn tại (rỗng nếu WebKit-only)
      servo/servo/servoshell + resources/
      chromium/cef_binary_*/Release/ + Resources/ + LICENSE.txt…
    dist/cef/shadow-cef + symlink tương đối (libcef.so, *.pak, locales…)
    install-manifest.txt                # danh sách file đã cài, dùng khi gỡ
  share/applications/shadowbrowser.desktop
  share/icons/hicolor/scalable/apps/shadowbrowser.svg
```

Ba điểm đáng chú ý về layout:

1. **App tree nằm ở `lib/`, không phải `share/shadowbrowser/`.** Thư mục
   `~/.local/share/shadowbrowser` là nơi trình duyệt giữ database và
   khoá vault của bạn; installer không bao giờ đụng vào đó, nên gỡ/nâng
   cấp không thể làm mất dữ liệu. Cache ở `~/.cache/shadowbrowser` cũng
   vậy.
2. **Layout `engines/` + `dist/cef/` được giữ nguyên** như cây dev/gói
   binary, vì code tìm nhân theo đúng các đường dẫn tương đối này
   (`EnginePaths::discover`). Wrapper còn đặt `SHADOW_ROOT` trỏ vào app
   tree (trừ khi bạn đã tự đặt biến này) nên chạy từ thư mục nào, qua
   desktop entry hay terminal, đều tìm đúng nhân. `engines/` luôn được
   tạo kể cả bản WebKit-only vì cơ chế tìm root yêu cầu thư mục này tồn
   tại.
3. **Symlink trong `dist/cef/` được giữ nguyên dạng symlink tương đối**,
   nên `libcef.so` (≈1,4 GiB) chỉ tốn dung lượng một lần. Header/CMake
   của CEF dist (`include/`, `libcef_dll/`, `cmake/`, `bazel/`) là đầu
   vào lúc build helper, không phải runtime, nên không được cài.

Desktop entry đăng ký ShadowBrowser là trình duyệt (`Categories=
Network;WebBrowser;`, nhận `http`/`https` và file HTML qua `%u`), icon
SVG đi kèm. Nếu menu ứng dụng chưa thấy ngay, đăng nhập lại hoặc chờ
desktop environment quét lại `~/.local/share/applications`. Installer
không sửa file cấu hình shell: nếu `~/.local/bin` chưa có trong `PATH`,
nó chỉ in gợi ý `export PATH="$HOME/.local/bin:$PATH"` để bạn tự thêm.

Đổi prefix bằng `--prefix DIR` (ví dụ `--prefix ~/.local/opt-test` khi
test). Prefix phải nằm trong `$HOME`; prefix hệ thống hoặc ngoài
`$HOME` bị từ chối trừ khi thêm `--force` — installer này cố ý chỉ làm
việc user-local. Chạy bằng root/sudo sẽ bị cảnh báo vì file cài ra sẽ
thuộc root.

## An toàn của installer

- `--dry-run` / `--check`: không ghi bất cứ thứ gì, kể cả thư mục.
- File lạ đã tồn tại ở đường dẫn đích (không thuộc bản cài trước) thì
  **từ chối ghi đè** và liệt kê rõ; chỉ thay thế khi bạn thêm `--force`.
  Wrapper do chính installer sinh (có marker trong file) được nhận diện
  và thay thế bình thường kể cả khi manifest bị mất.
- Mỗi file được copy ra file tạm cạnh đích rồi `mv` vào chỗ: không ghi
  xuyên qua symlink ở đích, lỗi giữa chừng không để lại file cụt mang
  tên chính thức. Manifest được ghi **trước** khi copy, nên cài dở dang
  vẫn gỡ sạch được bằng `--uninstall`.
- Kiểm tra dung lượng trống trên filesystem chứa prefix trước khi copy
  (tính cả file tạm lớn nhất, thường là `libcef.so`, khi nâng cấp).
- Từ chối ghi qua thư mục symlink bên trong prefix, để một symlink lạ
  không lái installer ra ngoài thư mục đích.

## Gỡ cài đặt

```sh
scripts/install.sh --uninstall --dry-run   # xem trước
scripts/install.sh --uninstall             # gỡ thật
```

Gỡ cài đặt là **theo manifest**: chỉ xoá từng file/symlink đã ghi trong
`~/.local/lib/shadowbrowser/install-manifest.txt`, sau đó thử xoá các
thư mục đã ghi chỉ khi chúng rỗng (thư mục dùng chung như
`share/applications` thường ở lại vì còn app khác — bình thường). Script
không có lệnh xoá đệ quy ở bất cứ đâu. Mục manifest nào trỏ ra ngoài
prefix, chứa `..`, nằm ngoài phạm vi installer sở hữu (ví dụ trỏ vào
`share/shadowbrowser/shadowbrowser.db`) hoặc đi qua thư mục symlink đều
bị **từ chối xoá** và báo rõ, mã thoát 1.

Không có manifest thì uninstall từ chối đoán đường dẫn — kiểm tra lại
`--prefix` bạn đã dùng khi cài. Dữ liệu người dùng
(`~/.local/share/shadowbrowser`, `~/.cache/shadowbrowser`) luôn được giữ;
muốn xoá hẳn dữ liệu sau khi gỡ, tự xoá hai thư mục đó bằng trình quản
lý file khi chắc chắn không cần nữa.

## Kiểm tra sau khi cài

```sh
~/.local/bin/shadowbrowser doctor
```

`doctor` kiểm tra WebKitGTK, Servo, CEF helper/runtime, màn hình đồ hoạ
và thư mục dữ liệu theo đúng đường dẫn đã cài. Bản `--engines none` sẽ
báo thiếu Servo/CEF — đúng thiết kế, không phải lỗi. Biến môi trường ghi
đè đường dẫn nhân vẫn dùng được: `SHADOW_ROOT`, `SHADOW_SERVO_BIN`,
`SHADOW_CEF_HELPER`, `SHADOW_CEF_ROOT`.

## Sự cố thường gặp

- **`[THIẾU] WebKitGTK`** — cài `libwebkit2gtk-4.1-0` và `libgtk-3-0`
  (Debian/Ubuntu) rồi chạy lại. Đừng dùng `--ignore-missing-deps` để
  "cài cho xong" trên máy dùng thật: binary sẽ không khởi động được.
- **Không thấy binary** — build release trước
  (`cargo build --release -p shadowbrowser --locked`), giải nén gói
  binary rồi chạy installer từ trong gói, hoặc chỉ định `--binary PATH`.
  Bản debug chỉ được lấy khi có `--allow-debug` và không nên dùng hằng
  ngày.
- **Đĩa không đủ chỗ** — xem payload trong `--dry-run`; chọn
  `--engines servo` hoặc `none`, hoặc dọn đĩa. Nâng cấp full cần trống
  thêm khoảng kích thước `libcef.so` cho file tạm.
- **File đích đã tồn tại** — có thể là bản cài tay cũ hoặc app khác
  trùng tên. Đọc danh sách installer in ra; chắc chắn muốn thay thì
  thêm `--force`.
- **Menu ứng dụng không thấy ShadowBrowser** — kiểm tra file
  `~/.local/share/applications/shadowbrowser.desktop` có tồn tại, rồi
  đăng nhập lại. Nếu bạn đặt `XDG_DATA_HOME` khác mặc định, desktop
  environment quét thư mục đó thay vì `~/.local/share` — khi ấy cài với
  `--prefix` sao cho `share/applications` nằm đúng chỗ DE quét, hoặc
  bỏ ghi đè `XDG_DATA_HOME`.
- **CEF không khởi động / lỗi sandbox** — `chrome-sandbox` giữ nguyên
  mode từ CEF dist (không setuid). Nếu sandbox của Chromium không chạy
  được trên máy bạn (user namespaces bị tắt…), đó là cấu hình hệ thống,
  không phải lỗi installer; nhân WebKit/Servo vẫn dùng được.
- **glibc quá cũ** — binary và `servoshell` cần glibc tối thiểu theo máy
  đã build chúng (xem [PACKAGING.md](PACKAGING.md)). `--check` báo thư
  viện không resolve được qua `ldd`; build lại trên máy đích là cách sửa
  triệt để.
