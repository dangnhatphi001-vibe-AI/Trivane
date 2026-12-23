# Build lại CEF helper (`dist/cef/shadow-cef`)

`shadow-cef` là tiến trình Chromium dùng chung cho mọi tab CEF: Rust điều
khiển nó qua JSON từng dòng trên stdin, nhận event/frame RGBA trên stdout
(giao thức mô tả ở đầu `native/cef/shadow_cef.cc`). Binary này **không**
được Cargo build — mỗi lần sửa `native/cef/shadow_cef.cc` hoặc nâng cấp
bản phân phối CEF trong `engines/chromium/` đều phải build lại bằng:

```sh
scripts/build-cef-helper.sh
```

Script biên dịch `native/cef/shadow_cef.cc` cùng toàn bộ wrapper
`libcef_dll/**/*.cc` của bản phân phối CEF (giống thư viện tĩnh
`libcef_dll_wrapper` của upstream; phần không dùng bị linker cắt bằng
`--gc-sections`), link với `Release/libcef.so`, rồi cài vào
`dist/cef/shadow-cef` kèm file checksum `dist/cef/shadow-cef.sha256`.

## Điều kiện

- Linux x86-64, `g++` hỗ trợ C++20 (hoặc đặt `CXX` / `--cxx`), `sha256sum`.
  `readelf`/`ldd` không bắt buộc nhưng nên có để script kiểm tra ELF.
- Bản phân phối CEF binary (bản *minimal* là đủ) nằm ở
  `engines/chromium/cef_binary_*/` với đủ ba phần:
  - `include/` — header CEF (`cef_app.h`, `cef_version.h`, `wrapper/…`),
  - `libcef_dll/` — source wrapper để biên dịch tĩnh vào helper,
  - `Release/libcef.so` + `Resources/` (`icudtl.dat`, `resources.pak`, …).
- `native/cef/third_party/nlohmann/json.hpp` (đã có trong repo).

Script tự tìm bản CEF theo đúng quy tắc của `shadow-core`
(`EnginePaths::find_cef_root`) và `scripts/package.sh`: thư mục
`engines/chromium/cef_binary_*` đầu tiên theo thứ tự sắp xếp có
`Release/libcef.so`. Muốn chỉ định khác: `--cef-root DIR` hoặc biến môi
trường `CEF_ROOT`. Khi có nhiều bản CEF cùng lúc, kiểm tra dòng
`cef root:` / `cef:` trong output để chắc chắn đang build với bản định dùng.

## Cách dùng

```sh
scripts/build-cef-helper.sh              # build + cài + checksum
scripts/build-cef-helper.sh --check      # chỉ kiểm tra điều kiện, không ghi gì
scripts/build-cef-helper.sh --dry-run    # in kế hoạch build, không ghi gì
scripts/build-cef-helper.sh --jobs 4     # số job biên dịch song song
scripts/build-cef-helper.sh --checksum-libcef   # hash luôn libcef.so (~1,4 GiB)
```

| Tuỳ chọn | Ý nghĩa |
|---|---|
| `--check` | Preflight: kiểm tra header/`libcef.so`/compiler, in checksum input, dừng. |
| `--dry-run` | Như `--check` cộng in kế hoạch compile/link/cài đặt. |
| `--jobs N` | Job song song (mặc định `nproc`, tối đa 8). Mỗi job `g++` tốn vài trăm MiB RAM. |
| `--cxx CMD` | Compiler (mặc định `$CXX` hoặc `g++`). Chỉ một lệnh, không kèm tham số. |
| `--cef-root DIR` | Thư mục phân phối CEF (mặc định `$CEF_ROOT` hoặc tự tìm). |
| `--out PATH` | Đường dẫn helper đầu ra, **phải nằm trong repo** (mặc định `dist/cef/shadow-cef`). |
| `--no-link-runtime` | Không tạo symlink runtime còn thiếu cạnh helper. |
| `--checksum-libcef` | Tính SHA-256 của `Release/libcef.so` và in ra. |
| `--no-checksum-file` | Không ghi `<out>.sha256`. |

Biến môi trường `SHADOW_CEF_LIBCEF_SHA256`: nếu đặt, script bắt buộc
`libcef.so` khớp đúng SHA-256 đó (ghim bản CEF), sai là dừng trước khi build.

## Script đảm bảo gì

- **Kiểm tra trước khi build**: thiếu header, thiếu `libcef.so`, thiếu
  `json.hpp` hay compiler là dừng ngay, liệt kê `MISSING …`, không ghi gì.
- **Không phá binary đang chạy được**: compile vào thư mục tạm mới trong
  `target/`, link ra file tạm ngay trong `dist/cef/`, kiểm tra xong mới
  `mv` đè (rename nguyên tử cùng filesystem). Build/link/kiểm tra fail thì
  helper cũ nguyên vẹn.
- **Kiểm tra binary mới trước khi cài**: `readelf` phải thấy
  `NEEDED libcef.so` và `RUNPATH $ORIGIN`; `ldd` không được có
  `not found` (file tạm nằm cùng thư mục đích nên `$ORIGIN` resolve đúng
  như khi chạy thật).
- **Checksum**: in SHA-256 của source, `include/cef_version.h`, helper cũ
  (nếu có) và helper mới; ghi `dist/cef/shadow-cef.sha256` rồi tự verify
  bằng `sha256sum -c`. Kiểm tra lại bất cứ lúc nào:

  ```sh
  cd dist/cef && sha256sum -c shadow-cef.sha256
  ```

  `libcef.so` nặng ~1,4 GiB nên chỉ hash khi `--checksum-libcef` hoặc khi
  ghim `SHADOW_CEF_LIBCEF_SHA256`.
- **Symlink runtime**: helper cần `libcef.so` nằm cạnh nó (`RUNPATH=$ORIGIN`).
  Trong cây dev, `dist/cef/libcef.so`, `icudtl.dat`, `locales/`, … là symlink
  tương đối trỏ vào `engines/chromium/cef_binary_*/…` để `libcef.so` chỉ tốn
  dung lượng một lần (xem `docs/PACKAGING.md`). Script chỉ **tạo symlink còn
  thiếu**, không bao giờ ghi đè entry đã có; gặp symlink treo (dangling) thì
  dừng và báo để sửa tay.
- **Không xoá đệ quy**: cleanup chỉ xoá file trong đúng thư mục tạm mà
  chính lần chạy đó tạo (có kiểm tra pattern đường dẫn) và file tạm của nó.
  `--out` bị giới hạn trong repo và bị từ chối nếu là symlink.

## Flag biên dịch

Theo `cmake/cef_variables.cmake` của CEF: C++20, `-O2`, `NDEBUG`,
`-DWRAPPING_CEF_SHARED`, `-fvisibility=hidden`, fortify + stack protector,
`-ffunction-sections`/`-fdata-sections` + `--gc-sections`,
`RUNPATH=$ORIGIN`, `-z relro -z now`. Hai điểm khác upstream có chủ đích:

- **Không** dùng `-fno-exceptions`/`-fno-rtti`: `shadow_cef.cc` dùng
  `try/catch` và nlohmann/json cần exceptions, nên toàn bộ helper build với
  exceptions bật (giống binary đã ship trước đây).
- **Không strip**: binary giữ symbol table để debug/crash dễ đọc, đổi lại
  nặng ~2 MiB. Đóng gói release xem `scripts/package.sh`.

## Kiểm chứng sau khi build (probe/test)

CEF cần display kể cả khi render off-screen; máy không có màn hình thì
bọc `xvfb-run`. Probe thật qua fixture server local:

```sh
python3 scripts/dev-fixture-server.py &          # hoặc fixture sẵn có
xvfb-run -a -s "-screen 0 1280x800x24" \
  target/debug/shadowbrowser probe cef http://127.0.0.1:<port>/heavy \
  --out /tmp/probe-cef.png --timeout 60
```

Probe đạt khi exit 0, in `probe cef OK: title 'Heavy Fixture' …` và PNG
không trắng. Test tích hợp CEF (load tab, render frame, input, eval):

```sh
xvfb-run -a -s "-screen 0 1280x800x24" \
  cargo test -p shadowbrowser --test engines \
  cef_shared_helper_loads_tabs_renders_frames_and_handles_input -- --nocapture
```

`scripts/verify.sh` chạy cả bộ engine test với `SHADOW_REQUIRE_ENGINES=1`
(không cho skip khi thiếu engine). Sau khi build lại helper, chạy ít nhất
probe CEF; sửa giao thức/state của helper thì chạy thêm test tích hợp trên.

## Khi nào phải build lại

- Sửa `native/cef/shadow_cef.cc` (Cargo không biết file này — binary cũ vẫn
  chạy với code cũ, rất dễ nhầm là sửa không có tác dụng).
- Thay/nâng cấp bản phân phối CEF trong `engines/chromium/`: header,
  wrapper và `libcef.so` phải cùng một bản; helper build với bản cũ chạy
  cạnh `libcef.so` bản mới là không được hỗ trợ.
- Đổi compiler lớn (vd. nâng GCC): không bắt buộc, nhưng build lại để
  checksum và binary khớp môi trường hiện tại.

`dist/` nằm trong `.gitignore`: helper và file `.sha256` là artifact build,
không commit. Gói binary (`scripts/package.sh`) lấy helper tại
`dist/cef/shadow-cef` và tự hash lại khi đóng gói.

## Xử lý sự cố

| Triệu chứng | Nguyên nhân / cách xử lý |
|---|---|
| `no CEF distribution found` | Chưa có `engines/chromium/cef_binary_*/Release/libcef.so`, hoặc đặt `CEF_ROOT`/`--cef-root` sai. |
| `MISSING CEF header include/…` | Bản CEF bị cắt cụt (chỉ có `Release/`+`Resources/`). Cần bản phân phối đầy đủ phần `include/` + `libcef_dll/` để build; runtime-only không build được. |
| `dangling symlink` ở `dist/cef/…` | Bản CEF cũ đã bị xoá/đổi tên. Xoá symlink treo đó bằng tay rồi chạy lại script để nó tạo symlink mới. |
| `ldd: not found` / helper không start | Thiếu symlink runtime cạnh helper (chạy lại không kèm `--no-link-runtime`) hoặc thiếu thư viện hệ thống của Chromium (NSS/NSPR/GTK… tuỳ distro). |
| `CefInitialize failed` khi probe | Thường do không có display: bọc `xvfb-run`, hoặc `DISPLAY`/`WAYLAND_DISPLAY` trỏ sai. |
| Build rất lâu / hết RAM | Giảm `--jobs`; wrapper có ~212 file `.cc`, lần đầu vài phút trên máy yếu là bình thường. |
| Sửa `.cc` mà hành vi không đổi | Chưa chạy script này, hoặc đang chạy helper ở đường dẫn khác (`SHADOW_ROOT`/bản đóng gói). Kiểm tra `sha256` script in ra so với `dist/cef/shadow-cef.sha256`. |
