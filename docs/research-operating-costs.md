# ShadowBrowser — chi phí vận hành khi đập kiến trúc (Servo nhúng + GTK4)

> Nghiên cứu 2026-12-22. Chỉ đo/tra cứu, không sửa code tính năng, không cài PC,
> không tải/build nặng. Số đo local là thật tại thời điểm đo; số upstream ghi rõ
> nguồn; số suy ra ghi **ước tính**.

## 1. Hiện trạng đo thật (máy trợ lý)

`~/workspace/projects/ShadowBrowser`, v0.4.12 Rust/GTK3, ổ máy trợ lý 150G còn 139G.

| Hạng mục | Dung lượng |
|---|---:|
| Toàn repo | **20G** |
| `target/` | **18G** — `debug/` 16G, `icons-check/` 1,1G, `release/` 724M, `sysroot/` 601M, `webkit-libs/` 141M |
| `engines/` | 1,7G — CEF 1,6G, Servo 134M |
| `artifacts/` | 297M |
| `dist/` | 114M — 3 bản `.deb` 0.4.10/0.4.11/0.4.12, mỗi bản 38M |
| `crates/` (source thật) | 2,3M |
| Binary `target/release/shadowbrowser` | 7,4M (debug 69M) |
| `.deb` 0.4.12 | 38M nén, `Installed-Size: 144120` KiB, payload giải nén ~147MB |
| `~/.cargo/registry` máy trợ lý | 150M |

Kết luận: **source rẻ, cache build đắt**. 90% ổ là `target/debug` tích lũy qua
nhiều vòng patch/agent. `.deb` hiện tại đã chứa Servo (134M chưa nén) nên mới
38M/141MiB cài đặt; CEF 1,6G không nằm trong `.deb` (trên PC user là symlink
về bản cứu — không dời/xóa).

Bối cảnh PC user: ổ chính còn **9,7GB**, i3-4350 (2C/4T)/10GB RAM,
Mesa Kisak 26.3.2, R7 430. Mọi ngân sách dưới đây lấy 9,7GB làm trần cứng.

## 2. Servo nhúng (thay chụp frame bằng vẽ trực tiếp)

### Số upstream

- Servo Book cảnh báo repo "pretty big", khuyên shallow clone khi ổ/mạng hạn
  chế; build bằng `./mach`, servoshell là browser demo winit+egui, embedding
  qua crate `servo` / `servo-gtk` (GTK4 widget) còn đang hoàn thiện
  (https://book.servo.org/print.html).
- Source vendored v0.9.0: **373.748.974 byte (~356MiB)** nén
  (https://arran4.github.io/gentoo-packages/repos/bentoo/categories/www-client/packages/servo/).
- Artifact CI Linux release của servo/servo: `linux-release` 62,4MB,
  `release-binary-linux` 63MB (nén)
  (https://github.com/servo/servo/actions/runs/19201420520).
- Binary servoshell giải nén ~129MB theo đo của bên thứ ba
  (https://www.fosslinux.com/160711/what-is-servo-rust-browser-guide.htm) —
  khớp `engines/servo` local 134M và gói servo tar.gz local ~51M.
- Thời gian build: Servo chuyển Linux CI sang self-hosted runner cắt build
  Linux điển hình từ **>30 phút xuống <8 phút**; crate `script` là nút thắt
  (>170k dòng viết tay + ~520k dòng generated)
  (https://servo.org/blog/2024/10/03/this-month-in-servo/).
- Runtime Linux cần GStreamer ≥1.18 + gst-plugins-base/good/bad/ugly, libXcursor/
  Xrandr/Xi, libxkbcommon, Vulkan loader (Servo Book, mục trên;
  https://servo.org/download/).

### Ước tính cho ShadowBrowser (ghi rõ là ước tính, chưa build thử)

| Hạng mục | Ước tính | Căn cứ |
|---|---|---|
| Checkout Servo shallow / vendored | 0,4–0,9GB | vendored 356MiB nén; checkout đầy đủ bên thứ ba đo ~788MB |
| `target/` build Servo release lạnh | **8–20GB** | crate script khổng lồ; target shell hiện tại (không Servo) đã 724M release + 16G debug tích lũy |
| Binary cuối (shell GTK4 + Servo tĩnh) | 90–140MB chưa nén, `.deb` 45–70MB | servoshell ~129MB; shell hiện 7,4M |
| Build lạnh máy trợ lý / CI public 4 vCPU | 30–90 phút | upstream >30 phút trên hosted runner cũ |
| Build lạnh PC user i3-4350/10GB | **không làm** — nhiều giờ, rủi ro OOM khi link crate script | 2C/4T, RAM 10GB |
| Incremental sửa shell (Servo đã cache) | 1–5 phút | chỉ relink; sửa code trong Servo thì đắt hơn nhiều |

Quy tắc: **không bao giờ build Servo trên PC user**. Build ở máy trợ lý hoặc CI,
PC user chỉ nhận `.deb`.

## 3. GTK4 shell

- gtk4-rs MSRV Rust 1.83; GSK trừu tượng hoá OpenGL/Vulkan; phụ thuộc thư viện
  hệ thống (GTK/GDK/GSK + glib/gio/pango/cairo/graphene)
  (https://github.com/gtk-rs/gtk4-rs).
- Chi phí ổ: shell GTK4 tự thân nhỏ (binary vài MB như hiện tại); cái đắt là
  WebKitGTK bản GTK4 (`webkitgtk-6.0`) nếu giữ nhân WebKit — thư viện hệ thống
  trên Ubuntu/GNOME mới thường đã có sẵn, `.deb` chỉ khai `Depends`, không bundle.
- Rủi ro tương thích: build trên máy trợ lý (Ubuntu mới) rồi cài PC user
  (Ubuntu 26.10/GNOME 51) — cùng thế hệ nên ổn, nhưng phải chốt feature flag
  GTK theo phiên bản thấp nhất hỗ trợ (`v4_xx`), tránh link symbol mới hơn máy đích.
- Test renderer: `GSK_RENDERER=ngl|vulkan|gl|cairo` để so sánh mượt/ổn định
  trên R7 430 trước khi chốt mặc định.

## 4. Mesa / driver R7 430

- R7 430 thuộc GCN1 (Southern Islands/Oland). RADV hỗ trợ mọi GCN từ GCN1;
  GFX6-7 đạt **Vulkan 1.3**; RADV chỉ chạy trên kernel driver `amdgpu`,
  không chạy trên `radeon` cũ; từ Linux 6.19 `amdgpu` là mặc định cho dGPU
  GCN1/2 (https://docs.mesa3d.org/drivers/radv.html).
- PC user chạy XanMod 7.3.9 + Mesa Kisak 26.3.2 → về lý thuyết đã ở nhánh
  `amdgpu`+RADV Vulkan 1.3, đủ cho GSK Vulkan và wgpu/WebRender của Servo.
  Vẫn phải verify trên máy thật (`vulkaninfo --summary`, `glxinfo -B`) trong
  checklist test, không suy đoán.
- Không bundle Mesa/driver vào gói: dùng Mesa hệ thống. Bundle driver vừa phình
  ổ vừa dễ vỡ với kernel/XanMod của user. Flatpak là ngoại lệ duy nhất (runtime
  mang Mesa riêng, xem mục 6).

## 5. CI GitHub Actions

Giới hạn chính thức (https://docs.github.com/en/actions/reference/runners/github-hosted-runners,
https://docs.github.com/en/actions/how-tos/write-workflows/choose-where-workflows-run/choose-the-runner-for-a-job):

| Hạng mục | Public repo | Private repo |
|---|---|---|
| Runner Linux standard | 4 vCPU / 16GB RAM / **14GB SSD** | 2 vCPU / 8GB / 14GB SSD |
| Job timeout | 6 giờ | 6 giờ |
| Cache | 10GB/repo | 10GB/repo |
| Artifact storage (Free) | 500MB | 500MB, 2.000 phút/tháng |

Hệ quả:

- **14GB SSD là nút thắt thật** cho build Servo: checkout 0,4–0,9GB + target
  ước tính 8–20GB + toolchain có thể vượt trần. Phải: shallow checkout, xóa
  bớt toolchain thừa trong image, `CARGO_INCREMENTAL=0`, strip debug info,
  dùng sccache (cache 10GB) thay vì cache nguyên `target/`.
- Tách 2 job: (a) shell GTK4 + test core — nhanh, chạy mọi push, mục tiêu
  <15 phút; (b) Servo nhúng — chỉ manual/weekly/tag, `timeout-minutes: 120`,
  không chạy mỗi commit.
- Artifact: chỉ upload `.deb` cuối (~45–70MB) + log nén, retention 7 ngày;
  không upload target/CEF. Trần 500MB Free vỡ ngay nếu upload 3 bản `.deb`
  + gói Servo tarball cùng lúc.
- Repo public thì phút CI miễn phí không giới hạn cho runner standard — nếu
  ShadowBrowser public, CI là nơi build Servo rẻ nhất; private thì 2 vCPU/8GB
  build Servo lạnh rất dễ OOM/timeout, ưu tiên máy trợ lý.
- Không tin "ổ runner thật lớn hơn 14GB" (có báo cáo đo được nhiều hơn) —
  ngân sách theo số chính thức 14GB.

## 6. Đóng gói: .deb vs AppImage vs Flatpak

| Tiêu chí | .deb (hiện tại) | AppImage | Flatpak |
|---|---|---|---|
| Kích thước tải | 38M hiện tại; ước tính 45–70M khi nhúng Servo | Ước tính 80–160M (bundle GTK/WebKit/Servo, không chia sẻ) | App nhỏ nhưng runtime GNOME lần đầu vài trăm MB–>1GB |
| Ổ trên PC user | ~141MiB hiện tại, thư viện hệ thống dùng chung | Mỗi bản một file, giữ 2 bản = 2× dung lượng | OSTree dedup: file trùng giữa app/runtime chỉ lưu một lần (https://docs.flatpak.org/en/latest/under-the-hood.html) |
| Cập nhật | apt, đè bản cũ, rollback bằng `.deb` cũ | Tự quản lý file, dễ tích lũy bản cũ | `flatpak update`, delta |
| Sandbox/GPU | Không sandbox, GPU/Mesa hệ thống trực tiếp — hợp CEF + Vulkan | Không sandbox mặc định | Sandbox bubblewrap: phải mở quyền GPU/portal; CEF sandbox lồng nhau dễ vỡ |
| Bảo trì | Thấp, đã có pipeline | Thêm linuxdeploy/appimagetool, FUSE | Manifest + runtime version, test portal |

Khuyến nghị: **.deb là kênh chính** (nhỏ nhất trên ổ 9,7GB, pipeline sẵn).
AppImage chỉ khi cần bản portable cho máy khác. Flatpak để sau v1.0, khi
sandbox/portal đã rõ — runtime lần đầu là khoản ổ lớn nhất trong 3 lựa chọn
với máy chỉ còn 9,7GB. CEF giữ dạng component tải riêng/symlink sẵn có,
không nhét vào bất kỳ gói nào (1,6G = 16% ổ trống của user).

## 7. Ngân sách đề xuất

### Máy trợ lý (build chính)

| Hạng mục | Trần | Hiện tại |
|---|---:|---:|
| Toàn repo ShadowBrowser | ≤25GB | 20G |
| `target/` | ≤15GB (prune debug/icons-check định kỳ, giữ release + 1 profile dev) | 18G — **đã vượt** |
| `artifacts/` | ≤500MB, xoay vòng xóa bản >7 ngày (chỉ khi user duyệt) | 297M |
| `dist/` | Giữ tối đa 2 `.deb` mới nhất | 3 bản/114M |
| sccache (nếu bật) | Cap 5GB | chưa bật |
| Checkout Servo (nếu nhúng) | Shallow, ≤1GB, ngoài cây repo chính hoặc gitignored | — |

### PC user (trần cứng 9,7GB trống)

| Hạng mục | Trần |
|---|---:|
| Cài đặt ShadowBrowser (không CEF) | ≤250MB |
| File `.deb` giữ để rollback | 1 bản ≤70MB, để ở `~/Downloads` cùng filesystem |
| Profile/cache trình duyệt | Cap mềm 1GB, có nút xóa cache |
| CEF | Symlink bản cứu hiện có — không copy thêm, không dời, không xóa |
| Sàn an toàn ổ trống | Dừng mọi cài đặt/test khi trống <3GB |

### CI

- Job shell: <15 phút/push. Job Servo: manual/weekly, timeout 120 phút.
- Cache ≤10GB (sccache), artifact ≤200MB/lần chạy, retention 7 ngày.

## 8. Quy trình test PC thật an toàn

1. Trước: `df -h /` ghi số; trống <3GB thì dừng, báo user, không tự dọn.
2. Chuyển `.deb` bằng scp/rsync vào thư mục nhà user (cùng filesystem),
   **không stage ở `/tmp`** (tmpfs 4,6GB trên PC user — bài học 2026-10-03).
3. Verify sha256 khớp bản build trước khi cài.
4. Cài bằng `sudo apt install ./shadowbrowser_<ver>_amd64.deb`; ghi lại
   `df` sau cài + dung lượng apt cache tăng thêm.
5. Test tay: mở app, YouTube, Servo tab, fullscreen, âm thanh; thu log ngắn
   (cap kích thước, không dump vô hạn).
6. Rollback: giữ `.deb` bản trước; lỗi thì cài đè bản cũ, không gỡ sạch.
7. Dọn dẹp: chỉ xóa file do chính vòng test tạo ra, liệt kê trước khi xóa;
   **không `rm -rf` đường dẫn chứa mountpoint**, verify `findmnt` trước mọi
   lệnh xóa đệ quy (sự cố 24/10/2026); ẩn thư mục nặng bằng rename dot-dir
   cùng filesystem thay vì copy sang nơi khác.
8. Không build, không clone Servo/CEF, không chạy carve/recovery trên PC user.

## 9. Cách tránh phình ổ user (tóm tắt)

- Build mọi thứ nặng ở máy trợ lý/CI; PC user chỉ nhận `.deb` ≤70MB.
- `.deb` dùng thư viện hệ thống (GTK4/WebKitGTK/Mesa/GStreamer), chỉ bundle
  Servo; CEF là component riêng dùng symlink sẵn có.
- Giữ đúng 1 bản rollback; xóa `.deb` cũ sau khi bản mới qua test (user duyệt).
- Cap cache trình duyệt + log; artifacts/screenshot test để ở máy trợ lý.
- Canh `df` trước/sau mỗi lần cài, sàn 3GB trống không xâm phạm.

## Nguồn

- Servo Book: https://book.servo.org/print.html
- Servo download/runtime deps: https://servo.org/download/
- Servo build time CI: https://servo.org/blog/2024/10/03/this-month-in-servo/
- Servo vendored source size: https://arran4.github.io/gentoo-packages/repos/bentoo/categories/www-client/packages/servo/
- Servo CI artifact size: https://github.com/servo/servo/actions/runs/19201420520
- gtk4-rs: https://github.com/gtk-rs/gtk4-rs
- Mesa RADV: https://docs.mesa3d.org/drivers/radv.html
- GitHub hosted runners: https://docs.github.com/en/actions/reference/runners/github-hosted-runners
- GitHub runner specs: https://docs.github.com/en/actions/how-tos/write-workflows/choose-where-workflows-run/choose-the-runner-for-a-job
- Flatpak OSTree dedup: https://docs.flatpak.org/en/latest/under-the-hood.html
