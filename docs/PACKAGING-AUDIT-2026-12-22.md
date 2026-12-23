# Audit packaging / .deb / rollback / changelog / version — 2026-12-22

Phạm vi: chỉ rà soát tĩnh trên máy trợ lý (`Cargo.toml`, `scripts/build-deb.sh`,
`scripts/package.sh`, `scripts/install.sh`, `docs/PACKAGING.md`,
`docs/INSTALL.md`, `docs/CHANGELOG-OVERNIGHT.md`, `docs/QA-ICON-THEMES.md`,
`docs/research-operating-costs.md`, `README.md`) + đọc metadata 3 file `.deb`
bằng `dpkg-deb -I/-c` và `readelf -d`. Không cài, không build, không xoá,
không publish, không đụng PC PhiShadow.

## Trạng thái hiện tại (số thật)

- **Version nguồn duy nhất, khớp nhau**: `Cargo.toml [workspace.package]
  version = "0.4.12"`, hai crate `version.workspace = true`, file
  `dist/packages/shadowbrowser_0.4.12_amd64.deb` có `Version: 0.4.12`,
  `Architecture: amd64`, `Installed-Size: 144120` (KiB, ≈140,7 MiB).
- Ba bản `.deb` đang giữ trên máy trợ lý (tổng 112 MiB):
  - `shadowbrowser_0.4.10_amd64.deb` — 39.006.804 B —
    sha256 `cddfb5f25bc7865c3b2b23130dd0264d4de11a0f1524ff5e27720f9083bfe7d9`
  - `shadowbrowser_0.4.11_amd64.deb` — 39.025.432 B —
    sha256 `827fc0be10bd6bf4c0f7e18baa70e0c237c138a66aa9a1947c49cf70aece59de`
  - `shadowbrowser_0.4.12_amd64.deb` — 39.162.492 B —
    sha256 `d0bf6448f994138e76a3bebe3c23a6abd70915e320d6f29cd3070431494e58ac`
- Symlink CEF trong `.deb` 0.4.12 **đúng đích PC PhiShadow**
  (`/home/dang-nhat-phi/rescue-hdd-20261107/Project/ShadowBrowser/engines/chromium/cef_binary_158.0.7+g8900448+chromium-158.0.8127.108_linux64_minimal/...`),
  không còn `/home/hatch/...` nào. `shadow-cef` có `RUNPATH=$ORIGIN`,
  `NEEDED libcef.so` — khớp layout symlink phẳng trong `dist/cef/`.
- Layout `.deb`: wrapper `/usr/bin/shadowbrowser` đặt `SHADOW_ROOT`,
  binary + Servo đóng thật trong `/usr/lib/shadowbrowser/`, CEF symlink ra
  cây có sẵn trên PC (không nhân đôi ≈1,6 GiB), WebKitGTK từ hệ thống qua
  `Depends`. Đây là thiết kế đúng cho máy cá nhân, **không publish được**
  nguyên trạng (symlink nướng đường dẫn cá nhân).

## P1 — Quyền file trong .deb bị umask 0007 làm hỏng (cả 3 bản)

`dpkg-deb -c` cho thấy trong cả 0.4.10/0.4.11/0.4.12:

- `drwxrwx--- root/root ./usr/lib/shadowbrowser/` (và `dist/`, `dist/cef/`,
  `engines/`, `engines/servo/`, `./usr/`, `./usr/share/`…) — thư mục **770**.
- `-rw-rw---- root/root ./usr/share/applications/shadowbrowser.desktop`
  và icon PNG — file **660**.
- Ngược lại cây Servo copy bằng `cp -a` giữ quyền gốc `drwxrwxr-x` (777).

Nguyên nhân: `scripts/build-deb.sh` chỉ `chmod 755 "$stage" "$stage/DEBIAN"`
(kèm comment "dpkg-deb rejects 770 (umask 0007)") nhưng không chuẩn hoá
các thư mục/file tạo sau đó bằng `mkdir -p`/`cat >`/Python icon. Nếu dpkg
giữ nguyên quyền này khi cài, user thường không traverse được
`/usr/lib/shadowbrowser/` và desktop entry không đọc được — app chỉ chạy
nếu trên PC đã có sẵn thư mục với quyền khác, user thuộc group `root`,
hoặc đã chmod tay sau cài. **Cần kiểm chứng trên PC thật** trước khi kết
luận: `ls -ld /usr/lib/shadowbrowser /usr/share/applications/shadowbrowser.desktop`
và `id`. Dù PC hiện chạy được, đây vẫn là lỗi đóng gói phải sửa ở script,
không sửa tay từng máy:

```sh
umask 022   # đầu build-deb.sh
# và/hoặc trước dpkg-deb --build:
find "$stage" -type d -exec chmod 755 {} +
find "$stage" -type f -exec chmod a+r {} +   # giữ bit x của binary/helper/servoshell
chmod 644 "$stage/usr/share/applications/shadowbrowser.desktop" \
          "$stage/usr/share/icons/hicolor/256x256/apps/shadowbrowser.png"
```

Kèm kiểm tra rẻ sau khi đóng: `dpkg-deb -c <deb> | grep -E '^-....--'`
phải rỗng (không còn file/thư mục thiếu quyền đọc cho other).

## P1 — Depends thiếu thư viện Servo (và mỏng so với NEEDED thật)

`Depends` hiện tại chỉ phủ WebKitGTK/GTK/glib/libc/libstdc++.
Đối chiếu `readelf -d`:

- Binary chính còn `NEEDED`: `libgdk-3.so.0`, `libatk-1.0.so.0`,
  `libcairo.so.2`, `libgdk_pixbuf-2.0.so.0`, `libdbus-1.so.3` — hiện
  được kéo gián tiếp qua `libgtk-3-0t64`/`libwebkit2gtk-4.1-0`, chạy
  được nhưng mong manh nếu cây phụ thuộc upstream đổi. Chuẩn Debian là
  sinh bằng `dpkg-shlibdeps`, không viết tay.
- `servoshell` cần `libgstreamer-1.0.so.0`, `libgstplay/video/base/audio/
  app/gl-1.0.so.0`, `libudev.so.1`, `libfontconfig.so.1` — **không có
  mục nào trong Depends**. Trên máy sạch, cài `.deb` xong nhân Servo
  chết im lặng (WebKit vẫn chạy nên dễ tưởng ngon). Trên PC PhiShadow
  các thư viện này đã có sẵn nên chưa lộ.
- CEF (qua symlink) cần NSS/NSPR… nhưng CEF nằm ngoài gói nên không khai
  Depends cho nó là chấp nhận được ở bản cá nhân; ghi rõ trong docs là
  đủ.

Đề xuất: bổ sung tối thiểu `libgstreamer1.0-0, libgstreamer-plugins-base1.0-0,
libgstreamer-plugins-bad1.0-0` (kiểm tra tên gói chứa `libgstplay` trên
Ubuntu 26.10 trước khi chốt), `libudev1`, `libfontconfig1`; dài hạn dùng
`dpkg-shlibdeps` cho binary chính + helper.

## P1 — Rollback: lệnh trong docs có thể bị apt chặn downgrade + rủi ro profile

Docs hiện tại (`QA-ICON-THEMES.md`, `research-operating-costs.md`) ghi
rollback bằng `sudo apt install ./shadowbrowser_<bản cũ>_amd64.deb`.
Hai điểm chưa được ghi/kiểm chứng:

1. **apt có thể từ chối hạ cấp** nếu không có `--allow-downgrades`
   (hành vi tuỳ phiên bản apt/cách gọi). Lệnh rollback an toàn nên ghi
   sẵn: `sudo apt install --allow-downgrades ./shadowbrowser_<bản cũ>_amd64.deb`,
   hoặc dự phòng `sudo dpkg -i <deb cũ>` rồi `sudo apt -f install`.
   Cần test thật một lần trên PC (ngoài phạm vi audit này) rồi chốt docs
   theo kết quả.
2. **Profile không rollback theo .deb**: v0.4.12 chuyển profile sang
   `~/.local/share/shadowbrowser` (migration copy-only) và thêm trường
   settings/shortcut mới. Hạ về 0.4.11 thì binary cũ có thể không đọc
   profile/settings mới → trông như "mất dữ liệu" dù dữ liệu vẫn còn.
   Docs rollback cần thêm: trước khi cài bản mới, sao lưu nhanh thư mục
   profile (copy, không xoá bản gốc); rollback binary xong mà profile
   trông trống thì kiểm tra cả vị trí cũ lẫn mới trước khi kết luận mất.

Điểm tốt đã có: giữ `.deb` bản trước để rollback, không gỡ sạch, giữ đúng
1 bản rollback trên PC (≤70 MB), canh `df`, sàn trống 3 GB, không stage
`/tmp`. Nhưng máy trợ lý đang giữ **3 bản/112 MiB**, vượt ngân sách tự đặt
trong `research-operating-costs.md` ("`dist/` giữ tối đa 2 .deb mới nhất")
— việc xoá bản cũ nhất chờ PhiShadow duyệt, audit này không xoá.

## P2 — build-deb.sh: các điểm mong manh còn lại

- **Đọc version mong manh**: `grep -m1 '^version' Cargo.toml` lấy dòng
  `version` đầu tiên trong file, không theo section `[workspace.package]`
  như `package.sh`/`install.sh` đã làm đúng bằng awk. Hiện tại khớp vì
  workspace.package nằm trước dependencies; ai chèn `[package]`/đổi thứ
  tự là `.deb` mang version sai mà không ai biết. Nên dùng chung đoạn awk
  section-aware của `package.sh` + kiểm tra chuỗi version an toàn.
- **Mặc định `SHADOW_DEB_CEF_LINK=$ROOT/engines/chromium` vẫn là bẫy**:
  script đã fail-closed với đường dẫn tương đối và thiếu cây local để
  liệt kê file (tốt hơn hẳn mô tả cũ trong `QA-ICON-THEMES.md`), nhưng
  nếu quên set env trên máy trợ lý thì symlink nướng `/home/hatch/...`
  vào gói và script không cảnh báo. Nên bắt buộc set env tường minh
  (`SHADOW_DEB_CEF_LINK=<đích>` hoặc `=none`) hoặc từ chối khi đích nằm
  trong `$ROOT` mà `$ROOT` không phải cây trên máy đích.
- **Parse `--out` lỏng**: chỉ nhìn `$1`, thiếu giá trị thì `set -u` làm
  script chết với lỗi khó hiểu; cờ lạ bị bỏ qua im lặng. Thêm vòng parse
  + `usage` như `package.sh`.
- **Không reproducible, không sidecar checksum**: `package.sh` có
  `SOURCE_DATE_EPOCH` + `.sha256` kèm archive; `build-deb.sh` chỉ in
  sha256 ra stdout, không ghi file, timestamp trong gói là giờ build.
  Ít nhất ghi `dist/packages/<deb>.sha256` để bước verify trước khi cài
  lên PC (đã ghi trong quy trình test) có cái mà đối chiếu.
- **Không có maintainer script/trigger**: không `postinst`, không
  `DEBIAN/triggers` cho desktop/icon cache. Thường desktop environment
  tự quét lại, nhưng khai trigger `interest-noawait` cho
  `/usr/share/applications` + icon theme là cách chuẩn và rẻ.
- `cleanup() { rm -rf "$stage"; }` với `stage` từ `mktemp -d` trong
  `target/` — chấp nhận được (không chứa mountpoint), nhưng nên giữ
  nguyên tắc này khi sửa script: không bao giờ mở rộng biến xoá ra ngoài
  thư mục stage vừa tạo.

## P2 — Docs/changelog lệch trạng thái thật

- `README.md` vẫn ghi "alpha (0.4.0)" trong khi version thật 0.4.12.
- `docs/PACKAGING.md` số đo dừng ở 0.2.2 + mục "Release 0.4.0", và
  **không có chương nào về `.deb`**; `docs/INSTALL.md` chỉ mô tả cài
  user-local từ tarball. Kênh cài thật hiện nay (`.deb` + symlink CEF)
  chỉ nằm trong `QA-ICON-THEMES.md` và `research-operating-costs.md` —
  người đọc PACKAGING/INSTALL sẽ không biết `.deb` tồn tại. Nên thêm mục
  ".deb cá nhân" vào PACKAGING.md: lệnh đóng kèm `SHADOW_DEB_CEF_LINK`,
  kiểm tra symlink/quyền file, cài/rollback, cảnh báo không publish.
- `docs/QA-ICON-THEMES.md` đã lỗi thời ở đoạn build-deb: ghi script "chỉ
  tạo symlink khi `[ -d "$cef_link" ]`, coordinator cần sửa" — script
  hiện tại đã sửa fail-closed đúng hướng đề xuất; ước lượng gói
  55–65 MiB cũng cao hơn số thật 38 MiB. Cần cập nhật hoặc đánh dấu đoạn
  đó là lịch sử.
- `docs/CHANGELOG-OVERNIGHT.md`: mục v0.4.12 dùng heading `###` (các mục
  0.4.10/0.4.11 dùng `##`) và **thiếu biên lai** mà hai mục trước có:
  số test, file `.deb` + kích thước/sha256, đã cài PC hay chưa. Danh
  sách kế hoạch ở đầu file (v0.5.0 → v1.0.0) cũng đã lệch nhịp patch
  0.4.x thực tế. Bổ sung biên lai 0.4.12 khi có số thật, đừng đoán.
- **Chưa có `LICENSE` ở gốc repo** dù `Cargo.toml` khai MIT —
  PACKAGING.md và `package.sh` đã cảnh báo đúng; đây là điều kiện chặn
  publish, không chặn cài cá nhân. `.deb` cũng không chứa
  `usr/share/doc/shadowbrowser/copyright` hay changelog Debian.
- Cây trên máy trợ lý **không phải git repo** → không có tag version,
  changelog hoàn toàn thủ công; bump version là sửa tay `Cargo.toml`.
  Chấp nhận được ở giai đoạn này nhưng là lý do docs dễ lệch như trên.

## Thứ tự sửa đề xuất (khi PhiShadow duyệt, ngoài audit này)

1. `build-deb.sh`: `umask 022` + chuẩn hoá quyền + kiểm tra quyền sau đóng.
2. Bổ sung Depends cho Servo; kiểm chứng tên gói GStreamer trên Ubuntu 26.10.
3. Bắt buộc `SHADOW_DEB_CEF_LINK` tường minh; đọc version section-aware;
   ghi sidecar `.sha256`.
4. Cập nhật PACKAGING.md (chương .deb + rollback có `--allow-downgrades`
   + sao lưu profile), README version, biên lai changelog v0.4.12,
   đánh dấu đoạn lỗi thời trong QA-ICON-THEMES.md.
5. Thêm `LICENSE` gốc trước bất kỳ lần publish nào.
