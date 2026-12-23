# CEF sandbox: điều kiện bật an toàn (kiểm chứng 2026-12-22)

Phạm vi đợt này: **chỉ kiểm chứng + docs/test riêng**. Không sửa code
chính (`native/cef/shadow_cef.cc`, Rust, script đóng gói), không cài
gì lên PC. Kết luận để đợt sau bật sandbox trong một patch nhỏ có
bằng chứng, thay vì bỏ `no-sandbox` rồi cầu may.

Checker đi kèm: `scripts/cef-sandbox-check.sh` (read-only, không sudo,
chạy bằng user thường trên máy đích trước khi bật).

## 1. Hiện trạng: sandbox tắt cứng ở hai chỗ

`native/cef/shadow_cef.cc`:

- dòng ~1083: `command_line->AppendSwitch("no-sandbox")` trong
  `OnBeforeCommandLineProcessing` (chỉ browser process).
- dòng ~1200: `settings.no_sandbox = true`.

Header CEF 158 (`include/internal/cef_types.h`): `no_sandbox` =
"Set to true (1) to disable the sandbox for sub-processes… Also
configurable using the `no-sandbox` command-line switch." Bật lại =
gỡ **cả hai**. Chỉ gỡ một chỗ thì chỗ còn lại vẫn tắt.

Hệ quả hiện tại (đã ghi ở `SECURITY-AUDIT-OVERNIGHT.md` R4 và
`research-multi-engine-architecture.md` §2.3): renderer chạy JS của
web với quyền user đầy đủ; `--process-per-site` + trần renderer 2
nghĩa là sandbox là hàng rào cô lập chính còn lại, mà nó đang tắt.

Những thứ **đã đúng sẵn** cho sandbox, không cần sửa:

- `CefExecuteProcess(main_args, app, nullptr)` chạy trước
  `CefInitialize`, đúng mẫu CEF; tham số sandbox-info `nullptr` là
  đúng trên Linux (chỉ Windows/macOS cần `cef_sandbox` lib/bootstrap
  — CEF Sandbox setup doc, mục Linux chỉ trỏ sang cơ chế kernel).
- Subprocess là chính helper: `browser_subprocess_path` =
  `/proc/self/exe`, nên zygote/renderer/GPU/network đều là
  `shadow-cef --type=...`. Không có executable lạ nào cần profile
  riêng.
- OSR windowless, `disable-dev-shm-usage` đã bật (đỡ phụ thuộc
  `/dev/shm` khi sandbox siết mount namespace).
- Cache/profile nằm trong thư mục user sở hữu
  (`cef_profile_root()`), canonicalize trước khi truyền — browser
  process (không sandbox) ghi profile, renderer không cần ghi trực
  tiếp.

## 2. Hai backend trên Linux, và điều kiện của từng cái

Chromium Linux sandbox hai lớp: Layer-1 (namespace/setuid: PID +
network namespace, chroot rỗng) và Layer-2 (seccomp-BPF). Layer-1
có hai cách dựng:

| | Namespace sandbox (ưu tiên) | Setuid sandbox (fallback) |
|---|---|---|
| Cơ chế | unprivileged user namespace, không cần đặc quyền | helper `chrome-sandbox` setuid root tạo namespace hộ |
| Điều kiện | kernel cho user thường tạo userns; AppArmor không chặn binary này | `chrome-sandbox` là **file thật**, owner root, mode **4755**, mount không `nosuid`, cây thư mục user thường không ghi được |
| Khi thiếu | Chromium rơi xuống setuid | helper sai cấu hình → **abort** `FATAL:setuid_sandbox_host.cc … not configured correctly. Rather than run without sandboxing I'm aborting now` |

Điểm mấu chốt: thiếu cả hai thì Chromium **fail-closed** (abort),
không tự chạy unsandboxed. Nên rủi ro của việc bật sandbox không
phải "âm thầm mất bảo vệ" mà là "CEF không khởi động được trên máy
thiếu backend" — phải kiểm chứng backend trước, và đường lui phải
là quyết định tường minh của user, không phải tự động retry
`--no-sandbox`.

### Điều kiện namespace sandbox

1. `kernel.unprivileged_userns_clone=1` (hoặc sysctl vắng mặt trên
   kernel mainline) và `user.max_user_namespaces > 0`.
2. Ubuntu 23.10+ mặc định `kernel.apparmor_restrict_unprivileged_userns=1`:
   app unconfined bị **cấm** tạo userns, trừ khi có AppArmor profile
   gắn đúng đường dẫn executable và cấp quyền `userns,`. Profile
   gắn theo path nên `unshare --user` chạy được **không** chứng
   minh `shadow-cef` chạy được nếu sysctl này = 1 — checker đã xử
   lý điểm này (hạ verdict xuống chưa chắc, đòi profile đúng path
   hoặc test helper thật).
3. Chạy bằng user thường. Root thì Chromium không sandbox (và mọi
   test userns bằng root đều vô nghĩa — checker trả exit 2).

### Điều kiện setuid sandbox

1. `chrome-sandbox` owner root, mode 4755, mount không `nosuid`.
2. **Tuyệt đối không** `chmod 4755` file user ghi được hoặc nằm
   trong cây thư mục user ghi được (vd symlink trỏ vào
   `~/rescue-hdd-.../engines/...` như layout hiện tại): ai sửa được
   file đó là có root. Setuid chỉ an toàn khi file là bản copy thật
   trong gói `.deb`, root sở hữu, trong `/usr/lib/shadowbrowser/...`
   (dpkg giữ mode 4755 nếu script đóng gói đặt đúng; hiện
   `scripts/build-deb.sh` chỉ tạo symlink sang cây CEF trong home,
   mode đích 755 user sở hữu — không dùng làm setuid được).
3. Tarball giải nén trong home không bao giờ có setuid root đúng
   nghĩa → bản tarball phải dựa vào namespace sandbox, hoặc chấp
   nhận CEF abort kèm hướng dẫn (fail-closed), không lén
   `--no-sandbox`.

## 3. Số đo thật

### PC của PhiShadow (Ubuntu 26.10, XanMod 7.3.10, đo read-only qua SSH 22/12/2026)

- `kernel.unprivileged_userns_clone=1`, `user.max_user_namespaces=36958`.
- `kernel.apparmor_restrict_unprivileged_userns`: **không tồn tại**;
  LSM active = `capability,landlock,lockdown,yama,bpf` — AppArmor
  không active trên kernel XanMod này, nên không có rào profile.
- `unshare --user --map-root-user --pid --fork` bằng user
  `dang-nhat-phi`: **chạy được**.
- `chrome-sandbox` đã cài: symlink
  `/usr/lib/shadowbrowser/dist/cef/chrome-sandbox` → cây CEF trong
  home, file đích mode **755**, owner `dang-nhat-phi` — setuid
  backend không dùng được (và không được chmod 4755 file này).
- `/dev/shm` tmpfs 4,6GB, không phải nút thắt.

→ **Trên PC, namespace sandbox đủ điều kiện.** Bật sandbox trong
code (gỡ hai chỗ tắt) là an toàn cho máy này, không cần setuid,
không cần AppArmor profile. Điều chưa chứng minh được từ số đo
này: GPU process (ANGLE/radeonsi + VA-API) và audio sống sót trong
sandbox trên R7 430 — đó là test chạy thật ở mục 5, không suy từ
sysctl được.

### Máy VM của trợ lý (kernel 7.0.0-58-generic, Ubuntu, AppArmor restrict=1)

- `kernel.apparmor_restrict_unprivileged_userns=1`; `unshare --user`
  bằng `nobody`: **bị chặn**. Checker verdict: NEITHER (exit 1) —
  đúng kỳ vọng cho máy Ubuntu mặc định chưa có profile.
- Đây là hình mẫu của máy đích Ubuntu stock: namespace bị AppArmor
  chặn, setuid chưa cài → bật sandbox là CEF abort. Muốn phát hành
  cho máy như vậy phải đóng gói một trong hai: AppArmor profile
  cấp `userns` cho `/usr/lib/shadowbrowser/dist/cef/shadow-cef`
  (đường chuẩn Ubuntu, không setuid), hoặc `chrome-sandbox` thật
  root:4755 trong `.deb`. Ưu tiên profile: không thêm binary setuid
  root vào máy user.

## 4. Patch bật sandbox đề xuất (đợt sau, chưa làm ở đây)

1. `shadow_cef.cc`: gỡ `AppendSwitch("no-sandbox")`,
   `settings.no_sandbox = false`.
2. Đường lui tường minh, mặc định tắt: env
   `SHADOW_CEF_NO_SANDBOX=1` (shell truyền `--shadow-no-sandbox`
   khi user bật setting) → helper mới append switch + log cảnh báo
   rõ "sandbox OFF by user setting". Không tự retry khi
   `CefInitialize`/renderer chết vì sandbox: báo lỗi lên UI kèm
   gợi ý chạy `scripts/cef-sandbox-check.sh`. Tự retry = biến
   fail-closed của Chromium thành fail-open của mình.
3. `doctor` thêm một check sandbox backend (gọi logic tương đương
   checker: sysctl + restrict + mode `chrome-sandbox`) để user máy
   lạ biết trước CEF có chạy được không.
4. Đóng gói: `.deb` kèm AppArmor profile
   `/etc/apparmor.d/shadowbrowser` (abi 4.0, profile gắn
   `/usr/lib/shadowbrowser/dist/cef/shadow-cef`, `flags=(unconfined)`,
   cấp `userns,`) + postinst reload profile nếu AppArmor active.
   Không setuid `chrome-sandbox` trong home/symlink. Tarball: ghi
   rõ trong `docs/INSTALL.md` là cần userns mở hoặc profile, CEF
   abort là fail-closed chứ không phải lỗi cài đặt. (Hai doc
   `PACKAGING.md`/`INSTALL.md` hiện nói "chrome-sandbox giữ nguyên
   mode, không setuid, sandbox không chạy là cấu hình hệ thống" —
   câu đó chỉ còn đúng sau khi có profile trong gói; sửa doc cùng
   patch đóng gói.)
5. Extension (`--load-extension`): file extension do browser
   process nạp, renderer chỉ chạy content script trong sandbox —
   vẫn phải test extension thật sau khi bật (mục 5), vì đường dẫn
   extension nằm trong home user.

## 5. Test chạy thật bắt buộc trước khi coi là xong

Chạy trên PC (user thường, bản đã bật sandbox), mỗi mục có bằng
chứng quan sát được, không chỉ "trang mở được":

1. **Sandbox thật sự engaged**, không phải chỉ hết switch: renderer
   process có `--type=renderer`, **không** có `--no-sandbox` trong
   cmdline; `/proc/<renderer>/status`: `Seccomp: 2`,
   `NoNewPrivs: 1`, `CapEff: 0000000000000000`;
   `readlink /proc/<renderer>/ns/user` khác browser process;
   có zygote (`--type=zygote`) hoặc renderer sinh từ namespace.
2. Trang thường + YouTube (GPU on): video phát, có tiếng, WebGL
   renderer vẫn ANGLE/Mesa, GPU process sống (`--type=gpu-process`
   không crash loop), VA-API như trước.
3. GPU off (`--shadow-gpu=off`): trang render, không crash.
4. Download/permission vẫn fail-closed như
   `CEF-PERMISSION-DOWNLOAD.md` (sandbox không đổi các handler ở
   browser process, nhưng phải regression-test).
5. Extension đã cài nạp được, content script chạy.
6. Đóng/mở lại: cookie/profile bền, không lỗi quyền cache.
7. Máy thiếu backend (VM AppArmor restrict, hoặc giả lập bằng
   profile sai): CEF abort fail-closed, UI báo lỗi rõ + gợi ý
   checker, **không** tự chạy lại với `--no-sandbox`; bật setting
   đường lui tường minh thì chạy và log ghi rõ sandbox OFF.

## 6. Probe thực nghiệm đợt này (bản tách biệt, không đụng code chính)

Probe tối thiểu dùng CEF C API trực tiếp (không wrapper, compile vài
giây; `settings.no_sandbox=0`, không switch `no-sandbox`, windowless,
tạo browser thật) chạy bằng user `nobody` + Xvfb trên VM trợ lý.
Code chính không bị đụng; probe nằm ngoài repo.

**Test âm 1 — thiếu cả hai backend (hình mẫu Ubuntu stock):**
AppArmor restrict=1 chặn userns, `chrome-sandbox` symlink tới file
755. Kết quả đúng fail-closed như tài liệu:

```
PROBE initializing sandbox=on pid=18118
FATAL:sandbox/linux/suid/client/setuid_sandbox_host.cc:172] The SUID
sandbox helper binary was found, but is not configured correctly.
Rather than run without sandboxing I'm aborting now. You need to
make sure that .../chrome-sandbox is owned by root and has mode 4755.
exit=133
```

**Test âm 2 — setuid đúng mode nhưng môi trường chặn:** thay symlink
bằng bản copy thật root:4755 trong `/tmp` của VM. Vẫn abort, vì
`/tmp` mount `nosuid` và process cha có `NoNewPrivs=1` (lớp sandbox
của chính VM trợ lý):

```
The setuid sandbox is not running as root. Common causes: … a parent
process set prctl(PR_SET_NO_NEW_PRIVS, ...)
FATAL:content/browser/zygote_host/zygote_host_impl_linux.cc:242]
Zygote process exited prematurely with exit code 82
```

Bài học rút vào checker: phải kiểm cả `NoNewPrivs` của process cha
và `nosuid` trên mount, không chỉ owner/mode. Checker chạy trên VM
(nobody) verdict NEITHER/exit 1 và chỉ đúng cả hai nguyên nhân —
dự đoán khớp hành vi thật của CEF.

**Chưa chứng minh được trong đợt này:** sandbox *engaged* thật
(renderer Seccomp/NoNewPrivs/namespace khác browser, GPU/audio sống)
— VM trợ lý chặn cả hai backend theo thiết kế, còn PC thì đợt này
cấm cài/chạy bản mới. Bằng chứng hiện có cho PC là điều kiện
namespace đầy đủ (mục 3) + checker verdict exit 0 chạy read-only
trên PC. Test engaged thật là mục 5.1, làm ngay trong patch bật
sandbox trên PC; nếu GPU/audio vỡ thì đường lui là setting tường
minh ở mục 4.2, không phải quay lại `no-sandbox` cứng.

## Nguồn

- CEF Sandbox setup (Linux: cơ chế kernel, Windows/macOS mới cần
  cef_sandbox): https://chromiumembedded.github.io/cef/sandbox_setup.html
- Chromium Linux Sandboxing (Layer-1 namespace/setuid, Layer-2
  seccomp-BPF): https://chromium.googlesource.com/chromium/src/+/refs/tags/57.0.2956.2/docs/linux_sandboxing.md
- Ubuntu AppArmor userns restriction + profile cấp `userns`:
  https://trylle.com/chromium/chromium/blob/main/docs/security/apparmor-userns-restrictions.md
- Header CEF 158 trong repo: `engines/chromium/cef_binary_*/include/internal/cef_types.h` (`no_sandbox`)
- Nội bộ: `docs/SECURITY-AUDIT-OVERNIGHT.md` R4,
  `docs/research-multi-engine-architecture.md` §2.3,
  `docs/PACKAGING.md`, `docs/INSTALL.md`
