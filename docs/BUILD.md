# ShadowBrowser — build & test

## TL;DR

```sh
. scripts/dev-env.sh        # chuẩn bị môi trường (không cần sudo)
cargo test --workspace      # máy không màn hình: thêm xvfb-run -a ở đầu
                            # (test CEF cần display, Servo cần libgstplay)
```

Máy đã cài sẵn gói `-dev` của hệ thống thì bước đầu là no-op.
Chưa có thì script dựng một sysroot trong `target/sysroot/` (đã
gitignore) rồi export `PKG_CONFIG_PATH` / `LIBRARY_PATH` /
`LD_LIBRARY_PATH` trỏ vào đó. Xem chi tiết ở dưới.

## Vì sao build hay fail ở bước link

Crate `shadowbrowser` link thư viện hệ thống GTK3/WebKitGTK qua các
crate `gtk`/`webkit2gtk`/`soup3`/`libdbus-sys`. Build script của chúng
cần hai thứ mà máy chỉ có runtime (hoặc không có WebKitGTK chút nào,
như VM của agent) không có:

1. **Metadata pkg-config**: `gtk+-3.0.pc`, `webkit2gtk-4.1.pc`,
   `javascriptcoregtk-4.1.pc`, `libsoup-3.0.pc`, `dbus-1.pc`,
   `atk.pc`, `gdk-pixbuf-2.0.pc`. Thiếu là build script chết với
   `Package 'webkit2gtk-4.1', required by 'virtual:world', not found`.
2. **Dev symlink không version**: linker cần `-lwebkit2gtk-4.1`,
   `-lgtk-3`, `-lsoup-3.0`, `-ldbus-1`… tức file `libwebkit2gtk-4.1.so`,
   `libgtk-3.so`… Runtime chỉ có `libgtk-3.so.0`, và WebKitGTK/Soup
   có khi không có cả runtime. Thiếu là fail ở link:
   `/usr/bin/ld: cannot find -lwebkit2gtk-4.1: No such file or directory`.

Bindings Rust là pre-generated nên không cần header C thật; chỉ cần
đúng `.pc` (kèm kiểm tra version) + `.so` cho linker và `.so.0` cho
loader lúc chạy test.

## Cách 1: cài gói hệ thống (máy cá nhân)

```sh
sudo apt install libgtk-3-dev libwebkit2gtk-4.1-dev libsoup-3.0-dev \
                 libdbus-1-dev pkg-config build-essential
cargo test --workspace
```

Đây là đường chuẩn trên PC của PhiShadow (Ubuntu + WebKitGTK hệ thống,
đúng thiết kế "WebKitGTK lấy từ hệ thống, không đóng gói kèm").

## Cách 2: sysroot trong repo, không sudo (`scripts/dev-env.sh`)

Dùng khi không có quyền root / không muốn đụng hệ thống (VM agent,
CI container, máy mượn). Script source được, chạy trực tiếp cũng được:

```sh
. scripts/dev-env.sh            # source: export thẳng vào shell hiện tại
eval "$(scripts/dev-env.sh)"    # tương đương, qua stdout
scripts/dev-env.sh --check      # chỉ kiểm chứng, không tải gì
scripts/dev-env.sh --force      # resolve + tải + extract lại từ đầu
cargo test --workspace
```

Source từ thư mục gốc repo (bash thì từ đâu cũng được; `sh` thuần thì
script tự leo lên tìm gốc workspace, hoặc đặt `SHADOW_ROOT`).

### Script làm gì

1. `apt-get update` với `Dir::State::lists`/`Dir::Cache` trỏ vào
   `target/sysroot/apt/` — không đụng `/var/lib/apt`, không cần root
   (`Acquire::Languages=none` cho nhẹ; chạy bằng root thì thêm
   `APT::Sandbox::User=root` để apt khỏi drop xuống `_apt` rồi không
   ghi được vào repo).
2. Tính closure phụ thuộc của
   `libwebkit2gtk-4.1-dev libgtk-3-dev libsoup-3.0-dev libdbus-1-dev`
   cộng `libgstreamer-plugins-bad1.0-0` (runtime-only: `servoshell`
   link `libgstplay-1.0.so.0`, thiếu là test engines thoát 127)
   bằng `apt-get install --simulate --no-install-recommends`. Gói đã
   cài sẵn trên máy bị loại khỏi closure, nên sysroot chỉ chứa phần
   còn thiếu (trên VM agent: khoảng 120 gói, ~54 MiB tải về — gồm cả
   runtime WebKitGTK/JavaScriptCore/Soup/GStreamer mà loader cần;
   số gói chính xác tùy máy đã cài sẵn gì).
3. `apt-get download` các `.deb` vào `target/sysroot/debs/`. File đã
   có đúng kích thước thì bỏ qua, nên chạy lại sau khi đứt mạng là
   tải tiếp chứ không tải lại từ đầu.
4. `dpkg-deb -x` từng `.deb` vào `target/sysroot/`. Không chạy
   maintainer script, không cài gì vào hệ thống, không `rm -rf`.
5. Sửa `prefix=/usr` trong các file `.pc` đã extract thành
   `prefix=<repo>/target/sysroot/usr`, và nối lại dev symlink bị treo
   (vd `libgtk-3.so -> libgtk-3.so.0` mà runtime GTK đã cài sẵn nên
   không nằm trong sysroot) trỏ sang thư viện hệ thống.
6. Export:
   - `PKG_CONFIG_PATH=<sysroot>/usr/lib/<multiarch>/pkgconfig:<sysroot>/usr/share/pkgconfig:...`
   - `LIBRARY_PATH=<sysroot>/usr/lib/<multiarch>` (linker tìm `-l...`)
   - `LD_LIBRARY_PATH=<sysroot>/usr/lib/<multiarch>` (loader lúc chạy)
   - `WEBKIT_EXEC_PATH=<sysroot>/usr/lib/<multiarch>/webkit2gtk-4.1`
     (helper process WebKitWebProcess khớp version thư viện sysroot)
   - thêm `~/.cargo/bin` vào `PATH` nếu cargo nằm ở đó
7. Tự kiểm chứng: `pkg-config --modversion` cho gtk/webkit/soup/dbus
   và biên dịch + chạy một link-probe với đúng các cờ
   `-lwebkit2gtk-4.1 -lgtk-3 -lsoup-3.0 -ldbus-1 ...` từng fail.

Chạy lại khi sysroot đã xong thì script chỉ export + kiểm chứng,
không tải lại. Ép dựng sysroot kể cả khi hệ thống đã đủ:
`SHADOW_DEV_ENV_FORCE_SYSROOT=1 . scripts/dev-env.sh`.
Đổi chỗ sysroot: `SHADOW_SYSROOT=/duong/dan . scripts/dev-env.sh`.
Dùng lại apt lists cũ, khỏi update: `SHADOW_DEV_ENV_SKIP_UPDATE=1`.

### Layout

```
target/sysroot/
  .dev-env-done     # mốc đã dựng xong (ngày, số gói)
  packages.txt      # closure đã resolve
  apt/              # lists + cache apt cô lập
  debs/             # .deb đã tải (giữ để resume/re-extract)
  usr/lib/x86_64-linux-gnu/pkgconfig/*.pc
  usr/lib/x86_64-linux-gnu/libwebkit2gtk-4.1.so -> .so.0 ...
  usr/include/...   # header thật từ gói -dev
  link-probe        # binary kiểm chứng link/run
```

Toàn bộ nằm trong `target/` (gitignore). Muốn lấy lại đĩa thì xóa tay
thư mục `target/sysroot/`; script không tự xóa gì. Lưu ý sysroot tính
vào trần `--target-cap-gb` của QA (mặc định 10 GiB).

## QA

`scripts/qa.py` tự nhận `target/sysroot` nếu đã dựng (prepend
`PKG_CONFIG_PATH`/`LIBRARY_PATH`/`LD_LIBRARY_PATH` cho mọi subprocess,
stage `env` in dòng `sysroot: ...`), nên không source trước vẫn chạy:

```sh
. scripts/dev-env.sh   # một lần đầu để dựng sysroot
scripts/qa.sh --quick
scripts/qa.sh
```

Lỗi link thiếu dev symlink / thiếu runtime lúc load được QA xếp
BLOCKED kèm gợi ý chạy `scripts/dev-env.sh`, không tính là FAIL code.

## Kiểm chứng đã chạy

Trên VM agent (Ubuntu 24.04 noble, amd64; ban đầu không có
`libwebkit2gtk-4.1-dev`/`libgtk-3-dev` hệ thống, không có cả runtime
WebKitGTK/Soup, apt lists hệ thống trống), ngày 22/12/2026:

```sh
. scripts/dev-env.sh
xvfb-run -a -s "-screen 0 1280x800x24" cargo test --workspace -j 2
```

- Script tải 120 gói (~55 MB) vào `target/sysroot/debs/`, extract
  xong `pkg-config` báo gtk 3.24.41, webkit2gtk/javascriptcoregtk
  2.52.6, libsoup 3.4.4, dbus 1.14.10; link-probe với
  `-lwebkit2gtk-4.1 -lgtk-3 -lsoup-3.0 -ldbus-1 ...` OK.
  Thêm `libgstreamer-plugins-bad1.0-0` (+7 gói) để `servoshell` hết
  thiếu `libgstplay-1.0.so.0`.
- `cargo test --workspace` xanh toàn bộ, exit 0:
  shadow-core 216 passed, shadowbrowser lib 88 passed,
  engines (Servo + CEF thật) 2 passed, fixture_routes 1 passed —
  tổng 307 passed, 0 failed. Không có Xvfb thì test CEF fail
  `CefInitialize failed` (thiếu display, không phải lỗi link);
  máy có màn hình thật thì bỏ `xvfb-run`.
- `python3 scripts/qa.py --quick` PASS cả 3 stage (env/fixture/
  cli-smoke), stage env nhận sysroot và báo servoshell/shadow-cef
  "libs OK".
- Sysroot sau khi dựng: khoảng 600 MB trong `target/sysroot/`
  (gồm apt lists + `.deb` giữ lại để resume).

## Giới hạn & lỗi hay gặp

- Chỉ Debian/Ubuntu (apt/dpkg). Máy khác dùng Cách 1 với gói tương
  đương của distro đó.
- Không chạy maintainer script nên không có `ldconfig`, không biên
  dịch GSettings schema/icon cache trong sysroot. Đủ cho build + test;
  chạy GUI WebKitGTK từ sysroot có thể thiếu schema/plugin so với bản
  cài hệ thống — máy cá nhân vẫn nên cài Cách 1.
- Đường dẫn sysroot được ghi cứng vào `.pc` (`prefix=`). Di chuyển
  repo sang chỗ khác thì chạy `scripts/dev-env.sh --force` để
  re-extract + sửa lại prefix.
- `apt-get download` báo 404: lists cũ, version đã bị thay trên
  mirror. Chạy `--force` để update lists rồi resolve lại.
- `Package 'webkit2gtk-4.1' ... not found` dù đã source: shell chưa
  nhận export (source trong subshell?) — kiểm tra
  `echo $PKG_CONFIG_PATH`, hoặc dùng `eval "$(scripts/dev-env.sh)"`.
- `cannot find -lwebkit2gtk-4.1`: thiếu `LIBRARY_PATH` — cùng cách
  kiểm tra như trên với `echo $LIBRARY_PATH`.
- `error while loading shared libraries: libwebkit2gtk-4.1.so.0`:
  thiếu `LD_LIBRARY_PATH` khi chạy binary/test ngoài cargo.
- `cargo: command not found`: script đã thêm `~/.cargo/bin` vào
  `PATH` khi source; chạy trực tiếp thì dùng bản `eval "$(...)"`.
