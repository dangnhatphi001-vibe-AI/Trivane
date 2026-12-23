# Trivane

<p align="center"><img src="assets/logo.svg" alt="Trivane logo" width="160"></p>

Trình duyệt lai nhiều nhân cho Linux, viết bằng Rust: một vỏ giao diện
duy nhất điều phối **ba nhân render** và tự chọn nhân nhẹ nhất mà trang
vẫn chạy được — thay vì bắt mọi tab gánh một nhân Chromium nặng.

> Đổi tên hiển thị từ ShadowBrowser (tên cũ) sang **Trivane** ngày 23/12/2026. Tên gói/binary/profile nội bộ vẫn là `shadowbrowser` để giữ nguyên dữ liệu và đăng nhập cũ.

> **Trạng thái: alpha (0.4.20), đang phát triển tích cực.**
> Chưa có bản tải về chính thức. Dùng hằng
> ngày được ở mức thử nghiệm, nhưng hãy kỳ vọng lỗi và thay đổi phá vỡ
> tương thích giữa các bản.

## Ba nhân, một trình duyệt

| Nhân | Dùng cho | Nguồn |
|---|---|---|
| **Servo** | Trang nhẹ: đọc báo, tài liệu, trang tĩnh | Đóng gói kèm (`engines/servo/`) |
| **WebKitGTK** | Trang thường trên Linux | Thư viện hệ thống, không đóng gói kèm |
| **Chromium (CEF)** | Trang cần tương thích cao, extension Chrome | Đóng gói kèm (`engines/chromium/` + `dist/cef/`) |

Nguyên tắc vận hành:

- **Nhân không dùng thì không nạp vào RAM.** Mở trình duyệt không có
  nghĩa là cả ba nhân cùng khởi động.
- **Router tự chọn nhân** theo URL và luật host; trang lỗi hoặc treo ở
  nhân nhẹ thì **tự mở lại bằng nhân nặng hơn** (chuỗi dự phòng), kèm
  thông báo chuyển nhân. Người dùng vẫn ép được nhân cho từng tab.
- **Tab nền tự ngủ** sau thời gian không dùng, có trần cứng cho số
  renderer thức cùng lúc; tab Chromium dùng chung một nhân CEF với giới
  hạn renderer riêng.
- **Khôi phục phiên**: mở lại trình duyệt thì tab cũ trở về dạng ngủ,
  chỉ tab đang xem mới spawn renderer — không bùng nổ tiến trình.

Nhân thứ tư (Gecko) **chưa có** — nhúng Gecko khó, để giai đoạn sau.

## Tính năng

- **Ẩn danh thật (Ctrl+Shift+N)**: cửa sổ riêng với hồ sơ tạm trên
  tmpfs — lịch sử, cookie, cache và phiên của cả ba nhân
  Servo/WebKit/Chromium đều nằm trong hồ sơ tạm và bị xoá sạch khi
  đóng cửa sổ; không ghi lịch sử/phiên, extension tắt như Chrome.
  File chủ động tải xuống vẫn nằm trong thư mục Downloads.
- **Cuộn chuột ngang Chrome**: 120px mỗi nấc bánh xe ở mức 100%
  (trước đây 90px/70px), Chromium cuộn có đà animate, chỉnh được
  50–300% trong Cài đặt → Hiệu suất → Tốc độ cuộn chuột.

- **Giao diện kiểu Chrome**: tab pill, omnibox pill có gợi ý lịch sử /
  dấu trang / tìm kiếm, trang chủ (NTP) với ô tìm kiếm và lối tắt.
- **Bảng lệnh** (`Ctrl+K`): tìm tab, dấu trang, lịch sử và lệnh trong
  một ô; gõ tiếng Việt không dấu vẫn khớp; badge cho biết tab đang chạy
  nhân nào hoặc đang ngủ.
- **Tab dọc** (`Ctrl+Alt+V`) và **chia đôi màn hình** (`Ctrl+Alt+S`)
  hai pane cạnh nhau.
- **Thư viện**: lịch sử, dấu trang (kèm thanh dấu trang), quản lý tải
  xuống, kho mật khẩu mã hoá (AES-256-GCM) — mở bằng `Ctrl+H`,
  `Ctrl+Shift+O`, `Ctrl+J` hoặc menu ⋮.
- **Nhập từ Chrome** (dấu trang / lịch sử / mật khẩu): chỉ đọc, và
  **phải đồng ý riêng từng loại dữ liệu**, mặc định tắt hết — không
  nhập lén.
- **Giao diện sáng / tối / theo hệ thống**, trang cài đặt (nhân mặc
  định, luật host, thời gian ngủ tab, trần renderer, extension).
- **Extension Chromium**: nạp được từ thư mục người dùng chỉ định,
  **mặc định tắt** và chỉ bật khi người dùng đồng ý rõ ràng.
- **Tìm trong trang** (`Ctrl+F`) và **phóng to/thu nhỏ** theo từng tab
  (`Ctrl++` / `Ctrl+-` / `Ctrl+0`).
- **CLI kiểm chứng**: `doctor` (kiểm tra nhân, helper, runtime, kho dữ
  liệu), `resolve <url>` (xem router sẽ chọn nhân nào và chuỗi dự
  phòng ra sao), `probe servo|cef <url>` (chụp nhanh một trang qua một
  nhân cụ thể), `import chrome …` (nhập có đồng ý từ dòng lệnh).

## Phím tắt

| Phím | Hành động |
|---|---|
| `Ctrl+T` / `Ctrl+W` | Tab mới / đóng tab đang xem |
| `Ctrl+L` | Nhảy tới thanh địa chỉ, chọn hết |
| `Ctrl+R` hoặc `F5` | Tải lại trang |
| `Alt+←` / `Alt+→` | Quay lại / tiến tới |
| `Ctrl+K` | Bảng lệnh |
| `Ctrl+H` / `Ctrl+J` / `Ctrl+Shift+O` | Lịch sử / tải xuống / dấu trang |
| `Ctrl+F` | Tìm trong trang |
| `Ctrl++` / `Ctrl+-` / `Ctrl+0` | Phóng to / thu nhỏ / về 100% |
| `Ctrl+Alt+V` | Bật/tắt tab dọc |
| `Ctrl+Alt+S` | Bật/tắt chia đôi màn hình |
| `Ctrl+Alt+←` / `Ctrl+Alt+→` | Chuyển focus giữa hai pane split |

Lưu ý thật: một số tổ hợp phím có thể chưa tới được trình duyệt khi
focus đang nằm sâu trong trang Servo/CEF — đây là lỗi đã biết và đang
được sửa, chưa hứa là mọi phím tắt chạy ở mọi trạng thái focus.

## Build từ source

Yêu cầu: Linux x86_64, Rust (cargo), và thư viện phát triển
GTK3/WebKitGTK. Hai đường:

**Đường chuẩn — cài gói hệ thống** (Debian/Ubuntu):

```sh
sudo apt install libgtk-3-dev libwebkit2gtk-4.1-dev libsoup-3.0-dev \
                 libdbus-1-dev pkg-config build-essential
cargo build --release -p shadowbrowser --locked
cargo test --workspace
```

**Đường không sudo — `scripts/dev-env.sh`** (máy mượn, CI, container):

```sh
. scripts/dev-env.sh        # dựng sysroot trong target/sysroot/, export biến môi trường
cargo test --workspace      # máy không màn hình: thêm xvfb-run -a ở đầu
```

Script tải các gói `-dev` còn thiếu vào `target/sysroot/` (đã
gitignore), không đụng hệ thống, không cần root; máy đã cài sẵn gói hệ
thống thì nó là no-op. Chi tiết: [docs/BUILD.md](docs/BUILD.md).

Lưu ý: build ra binary mới chỉ là **vỏ trình duyệt + nhân WebKitGTK hệ
thống**. Nhân Servo và CEF nằm ở `engines/` và `dist/cef/` trong cây
làm việc (binary lớn, không nằm trong gói source); thiếu nhân nào thì
nhân đó không dùng được, các nhân còn lại vẫn chạy. Kiểm tra nhanh
bằng `shadowbrowser doctor`.

## Cài đặt (user-local, không sudo)

```sh
scripts/install.sh --check         # chỉ kiểm tra binary/WebKit/Servo/CEF
scripts/install.sh --dry-run       # in kế hoạch + dung lượng, không ghi gì
scripts/install.sh                 # cài vào ~/.local (nhân nào có sẵn thì cài)
scripts/install.sh --engines none  # chỉ WebKitGTK hệ thống, nhẹ nhất (~6 MiB)
~/.local/bin/shadowbrowser doctor  # kiểm tra nhân sau khi cài
scripts/install.sh --uninstall     # gỡ đúng file đã cài, giữ dữ liệu người dùng
```

- Cài vào `~/.local` (đổi bằng `--prefix`, phải nằm trong `$HOME`),
  kèm desktop entry và icon; không ghi vào `/usr` hay `/etc`.
- Payload tham khảo: chỉ WebKit ~6 MiB · +Servo ~140 MiB · +CEF
  ~1,5 GiB · full Servo+CEF ~1,7 GiB. Installer kiểm tra dung lượng
  trống trước khi copy.
- WebKitGTK 4.1 + GTK3 lấy từ hệ thống, bắt buộc phải có:
  `sudo apt install libwebkit2gtk-4.1-0 libgtk-3-0`.
- Gỡ cài đặt theo manifest, chỉ xoá file installer đã ghi; dữ liệu
  duyệt web (`~/.local/share/shadowbrowser`) và cache không bị đụng.

Chi tiết: [docs/INSTALL.md](docs/INSTALL.md) ·
đóng gói tarball: [docs/PACKAGING.md](docs/PACKAGING.md).

## Giới hạn — nói thẳng

- **Chỉ Linux x86_64.** Windows/macOS/ARM chưa hỗ trợ, installer từ
  chối hệ điều hành khác.
- **Alpha thật**: chưa đủ ổn định để thay trình duyệt chính cho công
  việc quan trọng. Chưa có chế độ ẩn danh/private.
- **YouTube và giải mã video phần cứng (VA-API) chưa được kiểm chứng
  trên máy thật** — không hứa phát video mượt hay tăng tốc phần cứng
  ở bản này. Trang nặng chạy qua CEF về lý thuyết như Chromium, nhưng
  số đo thật chưa có thì không khẳng định.
- **Servo còn hạn chế tương thích web**: nhiều trang hiện đại sẽ lỗi
  hoặc hiển thị sai trên Servo; router sẽ dự phòng sang nhân nặng hơn,
  nhưng đừng kỳ vọng Servo thay được Chromium.
- **CEF rất nặng** (~1,5 GiB payload, `libcef.so` một mình ~1,4 GiB) —
  đó là cái giá của nhân Chromium đầy đủ, không giấu được.
- Quyền trang (camera/micro/thông báo…) mới chắc ở phía WebKitGTK;
  phía CEF/Servo đang được rà soát thêm. Extension chạy code với quyền
  rộng trong Chromium — chỉ bật thư mục bạn tin tưởng.
- Accessibility (nhãn ATK cho screen reader, điều hướng chỉ bằng bàn
  phím) còn thiếu, đang làm.

## Tài liệu thêm

- [docs/BUILD.md](docs/BUILD.md) — build & test, sysroot không sudo
- [docs/INSTALL.md](docs/INSTALL.md) — cài đặt user-local, gỡ cài đặt
- [docs/PACKAGING.md](docs/PACKAGING.md) — đóng gói source/binary + checksum
- [docs/QA.md](docs/QA.md) — kiểm thử tự động

## Giấy phép

Trivane được phát hành theo **PolyForm Noncommercial License 1.0.0**
(xem [LICENSE.md](LICENSE.md)): mở mã nguồn cho học tập, nghiên cứu
và dùng phi thương mại; **không được bán hay dùng thương mại** nếu
chưa được chủ sở hữu cho phép riêng. Các thành phần bên thứ ba
(Servo, Chromium/CEF, WebKitGTK hệ thống) giữ nguyên giấy phép gốc
của chúng.
