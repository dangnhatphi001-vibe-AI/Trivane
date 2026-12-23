# QA 3 bộ nút A/B/C (icon themes) + đóng .deb cài đè

Bối cảnh: ShadowBrowser có 3 bộ nút giao diện, chọn trong Settings,
**B là mặc định**:

| Bộ | Tên | `SHADOW_ICON_THEME` | Ghi chú |
|---|---|---|---|
| A | Chrome Material | `chrome` | |
| B | Outline trắng đen | `outline` | **mặc định** cho profile mới |
| C | Shadow Glass | `glass` | |

`SHADOW_ICON_THEME=chrome|outline|glass` là override theo lần chạy
(phục vụ QA chụp ảnh), không ghi đè lựa chọn đã lưu trong Settings.

## Chụp QA tự động: `scripts/qa-icon-themes.sh`

```sh
scripts/qa-icon-themes.sh                 # cả 3 bộ, binary mới hơn trong target/{release,debug}
scripts/qa-icon-themes.sh --bin target/release/shadowbrowser
scripts/qa-icon-themes.sh --sets "outline" --wait 12   # một bộ, chờ lâu hơn
scripts/qa-icon-themes.sh --fresh         # profile tạm sạch (bản cũ đổi tên .bak-<epoch>, không xoá)
```

Mỗi bộ chạy tiến trình riêng dưới Xvfb riêng (1280×800, `shadow://home`),
HOME/profile tạm riêng, chụp bằng ImageMagick `import -window root`,
đo RSS tiến trình chính (3 mẫu, lấy mẫu cuối), kill đúng process group
của chính script. Trần cứng mặc định 45s/bộ (`--timeout`). Thiếu
Xvfb/`import`/binary là báo lỗi rõ và thoát 2 trước khi chạy gì.

Output trong `artifacts/icon-themes/`:

- `home-a-chrome.png`, `home-b-outline.png`, `home-c-glass.png`
- `report.txt` (binary, version, RSS, trạng thái từng bộ)
- `app-<a|b|c>-<set>.log`, `xvfb-<set>.log`
- `tmp-home-<set>/` — profile tạm, **script không tự xoá** (không
  `rm -rf`); coordinator dọn tay khi xem xong. Chạy lại được nhiều lần:
  ảnh/report ghi đè, profile tái dùng (env override vẫn đúng bộ).

Tiêu chí đạt: 3 ảnh **khác nhau đúng ở icon** (toolbar/tab/menu), RSS
3 bộ xấp xỉ nhau (chênh vài MiB là nhiễu, chênh hàng chục MiB là có
vấn đề), không bộ nào ảnh trắng/một màu (script tự cảnh báo qua
stddev). Kiểm nhanh độ khác bằng pixel:

```sh
cd artifacts/icon-themes
compare -metric AE home-a-chrome.png home-b-outline.png null:   # phải > 0 rõ rệt
compare -metric AE home-b-outline.png home-c-glass.png null:    # phải > 0 rõ rệt
```

### Baseline trước icon-theme (đo thật 2026-12-22, máy trợ lý)

Binary debug 0.4.9 (build 00:13 UTC, chưa có bộ nút mới trên UI):

| Bộ | Ảnh | RSS tiến trình chính |
|---|---|---|
| A chrome | 36.916 B | 114,2 MiB |
| B outline | 36.921 B | 114,6 MiB |
| C glass | 36.921 B | 114,6 MiB |

B và C **giống hệt từng byte** (cùng md5), A khác B đúng 20 pixel
(AE=20) — tức env chưa đổi gì trên UI ở bản này. Đây là mốc đối chứng:
sau khi hợp nhất code 3 bộ nút và build lại, chạy lại script phải thấy
3 ảnh khác nhau rõ ở icon; nếu vẫn giống hệt thì env/CSS class chưa ăn,
đừng đóng .deb vội.

## Checklist QA tay (sau khi chụp tự động đạt)

Chụp tự động chỉ phủ trang home. Các mục dưới kiểm tay trên máy trợ lý
(Xvfb + tương tác) hoặc trên PC PhiShadow sau khi cài .deb:

- [ ] **Toolbar**: back / forward / reload (và nút stop khi đang tải) /
      home / star bookmark / chọn engine (Auto) / bookmark bar /
      sidebar / downloads / avatar-profile / menu ⋮ — đủ 3 bộ, không
      nút nào sót icon bộ cũ, không icon vỡ/mất.
- [ ] **Tab strip**: favicon, nút đóng tab, nút tab mới (+), tab đang
      chọn vs tab nền; nếu bật vertical tabs thì kiểm cả cột dọc.
- [ ] **Menu ⋮**: mọi mục có icon đều đổi theo bộ; hover không làm
      icon nhảy kích thước.
- [ ] **Omnibox**: icon khoá/trang, icon tìm kiếm trên home, gợi ý
      dropdown.
- [ ] **Panels**: downloads, history/bookmarks, settings — icon trong
      panel đổi theo bộ.
- [ ] **Settings**: có mục chọn bộ nút A/B/C, nhãn rõ bộ nào đang chọn;
      profile mới mở lần đầu là **B outline**.
- [ ] **Đổi live**: đổi bộ trong Settings là UI đổi ngay, **không cần
      khởi động lại**, không mất tab/địa chỉ đang mở.
- [ ] **Lưu bền**: chọn C, đóng app, mở lại (không env) vẫn C; chọn A
      cũng vậy. Đổi qua lại nhiều lần không kẹt.
- [ ] **Env override thắng setting đã lưu**: đang lưu C, chạy
      `SHADOW_ICON_THEME=chrome` thì thấy A; chạy lại không env thì về
      C (env không ghi đè lựa chọn đã lưu).
- [ ] **Env sai** (`SHADOW_ICON_THEME=bogus`): không crash, rơi về bộ
      đã lưu hoặc mặc định B.
- [ ] **Trạng thái nút**: disabled (back khi chưa có lịch sử), hover,
      active/pressed — cả 3 bộ vẫn phân biệt được, B trắng đen không
      bị chìm vào nền tối/sáng.
- [ ] **Cửa sổ**: minimize/maximize/close đổi theo bộ (nếu thuộc phạm
      vi thiết kế) hoặc giữ nguyên có chủ đích; fullscreen (F11) ẩn
      toolbar như cũ.
- [ ] **Hiệu năng**: RSS 3 bộ từ `report.txt` xấp xỉ baseline
      (~114 MiB debug / thấp hơn ở release); đổi bộ live không rò RAM
      tăng dần sau ~20 lần đổi.

## Đóng .deb trên máy trợ lý (`scripts/build-deb.sh`)

Script đóng gói cài cá nhân: binary + Servo đóng thật vào gói, CEF
**không** đóng (1,6 GiB) mà symlink tới cây CEF đã có trên máy đích.
WebKitGTK lấy từ hệ thống (`Depends` trong control).

Yêu cầu trước khi chạy (thiếu là script dừng, báo rõ file thiếu):

- `target/release/shadowbrowser` — build release trước:
  `cargo build --release -p shadowbrowser --locked`
  (trên máy trợ lý nhớ môi trường sysroot: `. scripts/dev-env.sh`,
  xem `docs/BUILD.md`). **Tăng version trong `Cargo.toml` lên 0.4.10+
  trước khi build** — version .deb đọc từ đó; giữ nguyên 0.4.9 thì
  gói mới trùng version gói đã cài trên PC, khó phân biệt/rollback.
- `dist/cef/shadow-cef` — helper CEF (build lại nếu `native/cef/` đổi,
  xem `docs/CEF-HELPER-BUILD.md`).
- `engines/servo/servo/servoshell` — Servo runtime đóng kèm.
- `dpkg-deb` trên máy build.

Layout trong gói: `/usr/bin/shadowbrowser` (wrapper đặt `SHADOW_ROOT`),
`/usr/lib/shadowbrowser/{shadowbrowser, engines/servo/, dist/cef/,
engines/chromium -> <CEF trên máy đích>}`, desktop entry + icon.

### ⚠️ `SHADOW_DEB_CEF_LINK` — bẫy đường dẫn máy build

Mặc định `cef_link=$ROOT/engines/chromium`, tức trên máy trợ lý là
`/home/hatch/workspace/projects/ShadowBrowser/engines/chromium`.
Đường dẫn tuyệt đối này bị **nướng vào symlink trong .deb**
(`engines/chromium` và toàn bộ symlink phẳng trong `dist/cef/` như
`libcef.so`, `chrome-sandbox`, `*.pak`…). Cài gói đó lên PC PhiShadow
thì mọi symlink CEF đều trỏ vào đường dẫn không tồn tại → nhân
Chromium chết (WebKit/Servo vẫn chạy nên dễ tưởng "cài ngon").

Giá trị đúng cho máy PhiShadow (cây project trong bản cứu trên SSD):

```sh
SHADOW_DEB_CEF_LINK=/home/dang-nhat-phi/rescue-hdd-20261107/Project/ShadowBrowser/engines/chromium \
  scripts/build-deb.sh
# -> dist/packages/shadowbrowser_<version>_amd64.deb
```

**Nhưng lưu ý**: `build-deb.sh` hiện chỉ tạo symlink khi
`[ -d "$cef_link" ]` — kiểm tra trên **máy build**. Đường dẫn PC không
tồn tại trên máy trợ lý nên script sẽ **âm thầm bỏ qua toàn bộ symlink
CEF** (gói không có `engines/chromium`, `dist/cef/` chỉ còn helper
trơ). Coordinator cần sửa `build-deb.sh` trước khi đóng bản cài đè,
theo hướng: tách "thư mục CEF local để liệt kê file" khỏi "đường dẫn
đích nướng vào gói" — liệt kê `cef_binary_*/Release|Resources` từ cây
local (`engines/chromium/cef_binary_158.0.7+g8900448+chromium-158.0.8127.108_linux64_minimal`
ở thời điểm viết), nhưng tạo symlink trỏ tới
`$SHADOW_DEB_CEF_LINK/cef_binary_*/...`. Cách gọn hơn cho `dist/cef/`:
dùng symlink **tương đối** `../../engines/chromium/cef_binary_*/...`
như cây dev hiện tại, khi đó chỉ còn đúng một symlink
`engines/chromium` cần đường dẫn PC. Giả định đi kèm: cây CEF trên PC
cùng tên thư mục `cef_binary_*` như máy trợ lý — kiểm chứng khi cài
(`ls` thư mục đó trên PC) trước khi tin.

`SHADOW_DEB_CEF_LINK=none` đóng gói không CEF (chỉ WebKit + Servo) —
chỉ dùng khi cố ý bỏ nhân Chromium.

Kiểm tra gói trước khi đem cài (bắt buộc, rẻ):

```sh
dpkg-deb -I dist/packages/shadowbrowser_<version>_amd64.deb
dpkg-deb --fsys-tarfile dist/packages/shadowbrowser_<version>_amd64.deb \
  | tar -tv | grep -E 'chromium|libcef'
# Mọi đích symlink phải là /home/dang-nhat-phi/... hoặc tương đối,
# TUYỆT ĐỐI không còn /home/hatch/... nào.
```

### Rủi ro dung lượng

- **File .deb**: binary release ~6,5 MiB (strip còn ~5 MiB) + Servo
  ~134 MiB + helper CEF 1,6 MiB, nén xz — ước lượng gói ~55–65 MiB
  (Servo nén còn ~50 MiB như gói tar servo ở `docs/PACKAGING.md`).
  Đây là ước lượng, số thật lấy từ `ls -lh` script in ra sau khi đóng.
  CEF không nằm trong gói nhờ symlink — nếu ai đó "sửa" script thành
  copy thật thì gói phình thêm ~1,6 GiB, đừng.
- **Cài lên PC**: `/usr/lib/shadowbrowser` thêm ~140 MiB (Servo đóng
  kèm **trùng** với `engines/servo` đã có trong cây project trên PC —
  chấp nhận được, đổi lấy gói tự chứa). Ổ chính PC đang chật
  (~9,8 GiB trống đo trưa 22/12/2026) nên vẫn vừa, nhưng canh `df`
  trước/sau khi cài, và **không xoá/di chuyển** thư mục
  `~/rescue-hdd-20261107/Project/ShadowBrowser/engines/chromium`
  (1,6 GiB) — .deb sống nhờ symlink vào đó; mất thư mục là mất nhân
  Chromium và mất luôn bản cứu duy nhất.
- **glibc**: binary build trên máy trợ lý cần sàn glibc như ghi ở
  `docs/PACKAGING.md` (release 0.2.2 cần tối đa GLIBC_2.39, servoshell
  2.35); PC chạy Ubuntu 26.10 mới hơn nên chiều này an toàn, nhưng
  đừng đem .deb này cài lên distro cũ hơn máy build.

### Cài đè + kiểm chứng trên PC (khi PhiShadow bật máy, ngoài phạm vi QA này)

```sh
sudo apt install ./shadowbrowser_<version>_amd64.deb   # tự kéo Depends WebKitGTK
shadowbrowser doctor                                   # phải thấy đủ WebKit + Servo + CEF
```

Rồi mở thử: trang nhẹ (Servo), trang thường (WebKit), YouTube (CEF —
bằng chứng symlink CEF đúng), đổi bộ nút A/B/C trong Settings theo
checklist trên, đóng/mở lại kiểm tra lưu bền. Giữ file .deb bản trước
để rollback bằng `sudo apt install ./shadowbrowser_<bản cũ>_amd64.deb`
nếu bản mới lỗi. Không publish gói này đi đâu — symlink CEF nướng
đường dẫn cá nhân của PhiShadow, gói chỉ dùng cài máy cậu ấy.
