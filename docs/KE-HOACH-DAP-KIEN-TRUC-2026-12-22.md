# Kế hoạch đập kiến trúc ShadowBrowser — 22/12/2026

> Trạng thái: **chờ PhiShadow chốt, chưa triển khai code tính năng.**
> Căn cứ: 5 nghiên cứu song song cùng ngày, mỗi file có nguồn chính thức đầy đủ:
> - `research-servo-embedding.md` (472 dòng)
> - `research-ui-shell-vsync.md` (432 dòng)
> - `research-multi-engine-architecture.md` (546 dòng)
> - `research-roadmap-milestones.md` (377 dòng)
> - `research-operating-costs.md` (208 dòng)

Hiện trạng v0.4.12: Rust/GTK3, Servo qua servoshell chụp frame PNG/base64 trần ~5–9fps,
WebKitGTK + CEF/Chromium là nhân chính, profile `~/.local/share/shadowbrowser`,
PC i3-4350 / R7 430 Vulkan 1.3 / Mesa 26.3.2 / màn 75Hz / ổ trống 9,7GB.

---

## 1. Phương án đề xuất (một câu)

**Không đập toàn bộ một phát.** Giữ v0.4.12 làm bản dùng hằng ngày, chạy hai spike đo được
trước — (1) kéo tab mượt 75fps trên GTK3 hiện tại, (2) nhúng Servo trực tiếp bằng crate
`servo` chính thức — cổng nào đạt mới tích hợp tiếp sau feature flag, cổng nào rớt thì
dừng ở đó và giữ phần đã thắng. GTK4 là đích dài hạn, quyết định sau khi có số đo spike.

## 2. Vì sao Servo lỏ và vỏ chưa mượt — chẩn đoán gốc

- **Servo 5–9fps là trần kiến trúc, không phải tuning.** Đường hiện tại chụp frame
  PNG + base64 qua WebDriver: 49–138ms/frame trên PC thật. Chỉnh pacing không lên
  30–60fps được. Muốn mượt phải bỏ chụp frame.
- **Vỏ GTK3 chưa mượt vì animation đổi layout mỗi frame**, không phải thiếu vsync
  (tick callback frame clock đã đúng, idle CPU 0,2%). Tab mới animate
  `set_size_request`, ghost đóng tab co size → relayout toàn dải tab + repaint Cairo
  mỗi frame. Chrome chỉ dịch transform của tab đã raster sẵn. Chưa có kéo tab chuột.
- Ngân sách frame màn 75Hz = **13,3ms**; mục tiêu paint dải tab ≤2ms, layout = 0 khi kéo.
  120fps nội bộ không hiện đủ trên màn 75Hz — đích đúng là **75fps đều + trễ chuột thấp**.

## 3. Servo embedding — cửa chính thức đã có

- Crate **`servo` 0.9.0** trên crates.io (11/12/2026, đúng bản servoshell đang bundle;
  trước là `libservo`). Mô hình: `ServoBuilder` → `RenderingContext` →
  `WebView` + delegate `notify_new_frame_ready` → `paint()`/`present()`,
  input thật qua `notify_input_event` (bỏ scroll giả `window.scrollBy`).
- Pin cứng `servo = "=0.9.0"`: release hằng tháng, breaking change embedding API là
  thường, chưa 1.0. Giấy phép MPL-2.0, không xung đột MIT.
- **3 nấc trình bày frame:**
  1. `OffscreenRenderingContext::read_to_image()` RGBA thô → Pixbuf: bỏ PNG/base64,
     còn copy 8,3MB/frame ở 1080p. Spike làm nấc này trước.
  2. Texture chia sẻ GtkGLArea/dma-buf EGLImage: API công khai chưa phơi sẵn, tự làm.
  3. Helper subprocess + dma-buf SCM_RIGHTS như CEF helper: cách ly crash tốt nhất.
- Ràng buộc cứng: `WebView` là `Rc<RefCell>` không Send → main thread GTK;
  nhúng in-process thì crash Servo sập cả shell. `servo-gtk` tham chiếu là GTK4 +
  subprocess IPC, không dùng thẳng cho GTK3.
- Câu hỏi mở lớn nhất của spike: offscreen context cần parent window context từ
  raw handle GTK — cộng đồng từng phải fork `new_offscreen_only`. Trả lời đầu tiên.
- IME: có `InputMethodControl` + `ImeEvent::Commit` (0.9); nối GtkIMMulticontext
  cho Fcitx5/vietnamesekey là việc mới, tiêu chí cứng.
- Cookie: `Opts.config_dir` + `SiteDataManager`; cookie chỉ ghi khi shutdown sạch —
  đường SIGKILL hiện tại là nguyên nhân cookie Servo không bền, nhúng sửa được.
- WebGL1 mặc định, WebGL2/WebGPU sau pref; vẫn cảnh báo đừng đăng nhập ngân hàng,
  Cloudflare verify chưa qua → **WebKit/CEF vẫn nhân chính**, Servo làn trang nhẹ.
- Binary phình ~7,4MB → ~130MB nhưng bỏ bundle servoshell 133,5MiB, tổng gói gần nguyên.
  **Cấm build Servo trên PC** (ổ 9,7GB, i3/10GB): build máy trợ lý/CI, target lạnh
  ước tính 8–20GB, 30–90 phút.

## 4. Vỏ giao diện — GTK3 trước, GTK4 quyết sau số đo

| Phương án | Kết luận |
|---|---|
| GTK3 + GtkFixed tự quản offset tab | **Làm trước.** Giữ nút/ATK/tooltip/menu, bỏ relayout khi animation/kéo. Trần: không GPU composite cho chrome, GTK3 đóng băng 3.24. |
| GTK4/GSK + WebKitGTK 6.0 | **Đích dài hạn đúng**: render node GPU, transform không relayout, IME text-input-v3 native. Giá: viết lại phần lớn ~23k dòng UI; phải đo GSK vulkan/ngl/cairo trên R7 430 thật. |
| Slint / Iced / egui / wgpu | **Loại vì kiến trúc**: WebKitGTK là widget GTK, không nhúng vào cửa sổ winit/wgpu → mất nhân WebKit. Thêm IME/accessibility/giấy phép. |

Kiến trúc kéo tab (dùng chung GTK3→GTK4): threshold 4px, đóng băng bề rộng khi kéo,
tab theo chuột 1:1 không easing, ngưỡng đổi index ~0,53× bề rộng + hysteresis kiểu
Chromium, tab né 120–160ms retarget, khoảng trống làm drop indicator, Esc hủy,
reduced-motion vẫn kéo 1:1, phím dời tab cho accessibility.

## 5. Kiến trúc đa nhân đích — 3 làn lệch vai, không ngang hàng

- **WebKitGTK = mặc định**, trong shell, frame DMA-BUF upstream đã có — xác minh
  không bị tắt trên R7 430.
- **CEF = làn tương thích**, 1 helper chung + renderer trần 2; tối ưu frame CPU
  (dirty-rect, bỏ đổi BGRA→RGBA, shm ring, frame-rate thích ứng thay trần 20fps).
  Shared texture DMA-BUF Linux chưa phải nền móng (header ghi Windows-only) → spike đếm.
- **Servo = làn thử nghiệm trang nhẹ**, trần 1 tab thức; đích helper nhúng libservo
  sau spike đạt.
- **Phát hiện phải kiểm chứng trước mọi lời hứa:**
  1. Extension CEF hiện tại rất có thể không chạy thật (API Alloy gỡ từ M128,
     OSR luôn Alloy). Kiểm chứng bằng extension test; đường khả thi là subset
     content-script/filter xuyên nhân.
  2. **Sandbox đang tắt cả CEF lẫn WebKitGTK** — bật sandbox là việc bảo mật số một.
  3. Profile: một profile logic, ba kho vật lý riêng (hiện tại đúng). Không đồng bộ
     cookie liên tục; thay bằng sticky engine theo host đã đăng nhập + nhập cookie
     một lần theo origin có đồng ý.
  4. Private/permission: broker chung ở shell (WebKit ephemeral, CEF incognito
     context, Servo temporary-storage; prompt qua signal/callback giữ qua protocol).
  5. Vault: chuyển khóa AES-GCM sang Secret Service, autofill bấm-mới-điền.
  6. Router: giữ deterministic + health, thêm sticky host, nhu cầu tính năng,
     áp lực RAM xuyên nhân, bảng capability theo phiên bản.

## 6. Lộ trình mốc + cổng quyết định

| Mốc | Việc | Đạt khi | Không đạt thì |
|---|---|---|---|
| M0 | Đóng băng v0.4.12 daily + thước đo (fps present, frame p95/p99, dropped >20ms, input latency, CPU/PSS) + fixture local + baseline PC thật | Có số baseline tin được | Chưa đo thì chưa đập |
| M1 | Spike kéo tab GTK3 GtkFixed 12 tab | ≥70fps, p95 ≤14,5ms, dropped <2%, thả đúng 20/20, idle ~0,2% | Vạch chèn rẻ hơn; hoặc spike GTK4 so sánh |
| M2 | Spike Servo embed crate độc lập, nấc RGBA thô, trang đo local, PC 1280×800 + 1080p | ≥30fps bền 1080p (mục tiêu 60/75), input→frame p95 ≤50ms, CPU ≤150% core, RSS ≤600MB/tab, Telex đúng, cookie qua restart | Đóng hướng Servo mượt → phương án B |
| M3 | Tích hợp Servo 5 bước sau feature flag (engine cạnh đường cũ → input/IME → profile/cookie → vòng đời/fallback → mặc định) | Tắt flag về đúng v0.4.12 | Giữ flag tắt, daily không ảnh hưởng |
| M4 | Vỏ mượt tổng thể ngân sách 13,33ms/frame | p95 ≤14,5ms toàn chrome | Cắt hiệu ứng theo số đo |
| M5 | Chốt daily mới hoặc phương án B | Ổn 3–7 ngày mới bỏ .deb quay lui | Phương án B: Servo trang siêu nhẹ, đầu tư vỏ + WebKit/CEF |

Song song rẻ và nên làm sớm (P0/P1 kiến trúc): kiểm chứng extension/sandbox/DMA-BUF,
bật sandbox, private mode, permission prompt, vault key — không chờ Servo.

Ước lượng (khoảng + giả định, không hứa cứng): phương án Servo đạt ~21–42 phiên agent,
phương án B ~13–27 phiên. **AI xịn đáng tiền ở:** spike Servo embed (FFI/GL/frame
pacing), IME/vòng đời khi tích hợp, review ở cổng quyết định. Đo đạc/fixture/CSS/
test/đóng gói AI thường đủ.

## 7. Chi phí vận hành — ngân sách cứng

- Số đo hiện tại: repo 20G (`target/` 18G — đã vượt ngân sách, cần prune khi duyệt),
  engines 1,7G, artifacts 297M, .deb 38M cài ~141MiB không gồm CEF.
- Máy trợ lý: repo ≤25GB, `target/` ≤15GB, artifacts ≤500MB, giữ ≤2 .deb, sccache ≤5GB.
- PC PhiShadow: cài ≤250MB không CEF, 1 .deb rollback ≤70MB, cache trình duyệt cap 1GB,
  **sàn trống 3GB không xâm phạm**; không build Servo trên PC; CEF giữ symlink bản cứu.
- CI: GitHub hosted 14GB SSD là nút thắt build Servo → tách job shell <15 phút/push,
  job Servo manual/weekly timeout 120 phút, sccache thay cache target, artifact chỉ .deb.
- Đóng gói: **.deb kênh chính**; AppImage 80–160M/bản không chia sẻ; Flatpak để sau v1.0.
  Không bundle Mesa; R7 430 GCN1 RADV Vulkan 1.3 trên amdgpu, verify `vulkaninfo` khi test.
- Test PC an toàn: `df` trước/sau, dừng nếu trống <3GB, scp .deb vào home cùng filesystem
  (không stage `/tmp` tmpfs), verify sha256, giữ bản cũ rollback, không `rm -rf` chứa mountpoint.

## 8. Rủi ro lớn nhất

1. **Servo embed không đạt fps/IME trên R7 430** → đã có cổng M2 đóng hướng, phương án B.
2. **Ổ PC 9,7GB + build Servo nặng** → build máy trợ lý/CI, PC chỉ cài/đo khi được gật.
3. **API Servo breaking hằng tháng** → pin `=0.9.0`, nâng cấp có chủ đích + test.
4. **GTK4/GSK lag trên GPU cũ** → spike đo vulkan/ngl/cairo trước khi viết lại 23k dòng.
5. **Crash Servo in-process sập shell** → ưu tiên helper subprocess ở bước tích hợp.
6. Sandbox/extension hiện trạng yếu hơn tưởng → P0 kiểm chứng trước, không hứa láo.

## 9. Cần PhiShadow chốt

1. **Thứ tự:** kéo tab/vỏ mượt trước (thắng nhanh, rẻ) rồi spike Servo — hay Servo trước?
2. **Mức đầu tư AI xịn:** chỉ spike Servo + cổng review, hay toàn bộ đợt?
3. **GTK4:** đồng ý spike đo GSK trên máy thật để quyết, hay ở GTK3 dài hạn?
4. **Servo vai trò:** chấp nhận Servo là làn trang nhẹ thử nghiệm, WebKit/CEF nhân chính
   kể cả khi nhúng đạt — hay muốn Servo thành nhân chính?
5. Cho phép prune `target/` máy trợ lý (debug 16G + icons-check 1,1G) để lấy chỗ build spike?
