# ShadowBrowser — Audit bảo mật import / vault / storage (overnight)

- **Ngày audit:** 2026-12-21 (đêm). Chỉ đọc code, **không sửa code**, **không đọc dữ liệu
  Chrome thật / credential thật**; mọi nhận định từ source + test fixture tổng hợp trong repo.
- **Phạm vi đọc:** `crates/shadow-core/src/{chrome_import,crypto,storage,settings,paths}.rs`,
  `crates/shadowbrowser/src/ui/dialogs/{import,data,settings}.rs`, và các đoạn nối trực tiếp
  (`run_import`, `copy_password_clipboard`, permission handler WebKit) để kiểm tra luồng dữ liệu.
- **Lưu ý snapshot:** các file core đang được agent khác sửa song song trong lúc audit
  (số dòng thay đổi giữa chừng). Số dòng dưới đây là tại thời điểm kiểm chứng cuối;
  nếu lệch vài dòng, tìm theo tên hàm được nêu.
- **Mô hình đe doạ giả định:** máy cá nhân một người dùng Linux. Kẻ tấn công xét tới:
  (a) user local khác / file bị lộ riêng lẻ (backup, sync, chia sẻ nhầm DB),
  (b) tiến trình cùng user (malware/extension/app khác đọc clipboard, env, keyring),
  (c) hồ sơ Chrome độc hại/hỏng do người dùng trỏ nhầm vào,
  (d) trang web xin quyền. Root / kernel compromise nằm ngoài phạm vi.

## Kết luận ngắn

Nền tảng **khá tốt cho bản alpha**: consent từng loại mặc định tắt, mật khẩu chỉ giải mã
trong RAM rồi mã hoá lại AES-256-GCM trước khi chạm DB, không thấy plaintext credential
trong report/log/UI list, SQL toàn bộ parameterized, WebKit từ chối mọi permission request.
**Không có lỗ hổng Critical kiểu "import lén / lưu plaintext".**

Rủi ro còn lại tập trung ở **biên tin cậy cùng-user** (vault key nằm cạnh DB, clipboard
không hết hạn, secret trong env), **race/symlink ở thư mục tạm**, và vài điểm
**consent chưa gắn chặt với lựa chọn cuối + import ghi đè âm thầm**.

| # | Mức | Vấn đề | Patch nhỏ? |
|---|-----|--------|-----------|
| F1 | Cao (cùng-user) | Vault key plaintext cùng thư mục với DB; copy mật khẩu không xác thực lại, clipboard lưu vĩnh viễn | Một phần |
| F2 | Trung bình | Thư mục tạm import đoán được + `create_dir_all`/`fs::copy` theo symlink; crash để lại bản sao Login Data | Có |
| F3 | Trung bình | Consent không reset khi đổi profile/thêm loại dữ liệu sau khi đã tick đồng ý | Có |
| F4 | Trung bình | Re-import ghi đè mật khẩu cũ âm thầm nhưng báo là "skipped" | Có |
| F5 | Trung bình | Secret Chrome trong env + plaintext/candidate không zeroize | Có |
| F6 | Trung bình | Quyền trang: WebKit deny-all tốt, nhưng CEF/Servo không thấy handler; extension/env tự bật | Cần kiểm chứng |
| F7 | Thấp–TB | Path/DB: mode DB/WAL phụ thuộc `ensure()`, symlink vault key, URL chứa `user:pass@` được lưu/hiển thị | Có |
| F8 | Thấp | DoS từ profile độc hại: Bookmarks/password rows không trần kích thước; SQLite snapshot mở read-write | Có |
| F9 | Thấp | Crypto thiếu AAD/version/rotation; CBC Chrome không xác thực; xoá dữ liệu chưa `secure_delete` | Một phần |
| F10 | Thấp | Env override có thể bị persist khi lưu Settings; import không transaction | Có |

---

## 1. Điểm đã làm đúng (giữ nguyên, có test đỡ)

### 1.1 Đồng ý từng loại import — đạt

- `ImportOptions::default()` cả ba loại `false` (`chrome_import.rs`, struct đầu file);
  dialog import (`dialogs/import.rs`) ba checkbox + checkbox đồng ý riêng đều tắt mặc định,
  nút **Nhập** bị disable tới khi có ≥1 loại + đồng ý + profile không rỗng, và kiểm tra lại
  cả ba điều kiện sau `dialog.run()` trước khi gửi `Action::RunImport`.
- Core kiểm tra `options.any()` **trước** cả kiểm tra profile tồn tại → không chọn gì thì
  không chạm filesystem. Mỗi loại chỉ chạy khi được tick; keyring chỉ bị probe khi tick
  mật khẩu **và** có file `Login Data`.
- Test `unconsented_categories_are_never_read` dùng file hỏng ở loại không tick để chứng minh
  không bị mở; `no_selection_reads_nothing`, `selecting_one_category_only_imports_that_category`.
- Không thấy đường tự động import lúc khởi động trong phạm vi đọc; `run_import` còn chặn
  chạy song song (`import_running`) và loại rỗng lần nữa ở tầng app.

### 1.2 Không plaintext credential ở trạng thái nghỉ / log / report — đạt (trừ F1/F5)

- Luồng mật khẩu: đọc blob `v10/v11` từ bản sao tạm → `decrypt_chrome_linux_blob` trong RAM →
  `vault.encrypt(...)` → `storage.upsert_password(..., &encrypted, ...)`
  (`chrome_import.rs:512` `import_passwords`). Plaintext không vào DB, report, warning hay toast.
- `ImportReport` chỉ có số đếm + warning tĩnh; test serialize report và assert không chứa
  mật khẩu fixture. Trong phạm vi audit không thấy `eprintln!/println!/dbg!` nào in credential;
  lỗi `CryptoError`/`ImportError` không nhúng blob/plaintext (chỉ đường dẫn profile trong
  `ProfileNotFound` — chấp nhận được, là path người dùng tự nhập).
- `PasswordRecord` (list UI) không có ciphertext; test assert JSON list không lộ `password_enc`.
  Dialog mật khẩu (`dialogs/data.rs`) hiện `••••••••`, chỉ có nút Chép/Xoá, không hiện plaintext.
- Bookmarks/history chỉ nhận `http(s)://` (loại `javascript:`, `chrome:`, `file:` khi import),
  mật khẩu bỏ qua bản ghi `blacklisted_by_user` và origin không http(s).

### 1.3 Crypto vault — thuật toán đúng

- AES-256-GCM, nonce ngẫu nhiên 96-bit từ `OsRng` mỗi lần mã hoá, blob `nonce || ciphertext+tag`
  base64 (`crypto.rs:136` `encrypt`, `:151` `decrypt`). Test: roundtrip, hai lần mã hoá khác nhau,
  sửa 1 bit bị GCM từ chối, sai khoá bị từ chối.
- Khoá vault 32 byte sinh từ `OsRng`, tạo bằng `create_new` + mode `0600`, file khoá có sẵn phải
  đúng 32 byte (không truncate lặng lẽ) và bị siết lại `0600`; `Vault` cố tình không derive
  `Debug`, `Drop` xoá khoá best-effort. Thư mục dữ liệu được `ensure()` siết `0700` (`paths.rs`).
- Chrome Linux: PBKDF2-HMAC-SHA1, salt `saltysalt`, 1 vòng, IV 16 khoảng trắng, AES-128-CBC —
  đúng định dạng legacy của Chrome (yếu là do Chrome, không phải lựa chọn của ShadowBrowser);
  blob không phải `v10/v11` hoặc độ dài không chia hết 16 bị từ chối, không log nội dung blob.

### 1.4 SQL — không thấy injection

- Mọi truy vấn trong `storage.rs`/`chrome_import.rs` dùng `params![]`/`?1`, không ghép chuỗi
  SQL từ input. Tìm kiếm LIKE có `like_pattern` escape `% _ \` kèm `ESCAPE '\'` và có test.
- History import có `LIMIT 20_000`, bookmarks có trần depth 64 / 50.000 entries chống đệ quy sâu.
- Settings có trần cứng (`sanitize`): sleep ≤300s, tab nền thức ≤4, CEF renderer ≤2,
  timeout 1–600s; giá trị hỏng trong DB rơi về mặc định; lưu settings/session bằng transaction.
  Extension mặc định tắt và tự tắt nếu không còn thư mục nào.

### 1.5 Quyền trang (WebKit) — fail-closed

- `webkit_engine.rs:315`: `connect_permission_request` **deny mọi request** (camera/mic/
  geolocation/notification…) và trả `true` (đã xử lý). Trang không tự xin được quyền nhạy cảm
  qua WebKit. `javascript_can_open_windows_automatically=false`, developer extras tắt,
  popup chỉ mở tab mới nếu là web URL. Xem thêm F6 cho CEF/Servo và mặt trái deny-all.

### 1.6 Bản sao tạm khi import — ý tưởng đúng

- History/Login Data được copy ra thư mục tạm riêng (mode thư mục `0700`, file `0600`, gồm cả
  `-wal`/`-shm`) rồi mới mở SQLite → không khoá/sửa file Chrome đang chạy; `Drop` xoá thư mục.
  Điểm yếu race/symlink/crash ở F2.

---

## 2. Phát hiện chi tiết + patch nhỏ đề xuất

### F1 — Cao (cùng-user): vault key cạnh DB + clipboard không hết hạn

**Bằng chứng.** `paths.rs`: `db_path()` và `vault_key_path()` cùng nằm trong `root`
(`shadowbrowser.db` + `vault.key`). Khoá là 32 byte thô trong file `0600`, không passphrase,
không bọc bằng keyring hệ thống (dù crate `keyring` đã là dependency cho phía Chrome).
`copy_password_clipboard` (`ui/app/mod.rs:812`) giải mã rồi `clipboard.set_text(&plain)` +
`clipboard.store()` (`:825-826`): `store()` yêu cầu clipboard manager **lưu bền** nội dung,
không có hẹn giờ xoá, không xác thực lại (PIN/mật khẩu hệ thống) trước khi chép.
Dialog còn ghi "xoá khỏi bộ nhớ của hộp thoại này" (`dialogs/data.rs`) — không đúng với thực tế:
plaintext sống trong clipboard vô thời hạn và mọi app cùng session đọc được.

**Tác động.** Mã hoá at-rest hiện chỉ chống: lộ riêng file DB, user local khác (nhờ `0700/0600`).
Ai/tiến trình nào đọc được cả thư mục dữ liệu (backup/sync cả thư mục, malware cùng user,
máy bị lấy khi đã đăng nhập) thì giải mã được toàn bộ. Đây là mức bảo vệ tương đương
Chrome "basic" trên Linux, nhưng UI/chữ trong dialog đang hứa cao hơn thực tế.

**Patch nhỏ (theo thứ tự):**
1. Bỏ `clipboard.store()`; hẹn giờ ~30s xoá clipboard **nếu nội dung vẫn là mật khẩu vừa chép**
   (so sánh trước khi xoá để không xoá thứ người dùng vừa copy khác). Sửa chữ trong dialog
   thành đúng sự thật ("clipboard tự xoá sau 30 giây").
2. Đưa vault key vào Secret Service qua `keyring` (service `shadowbrowser`, user `vault-key`,
   lưu base64), file `vault.key` chỉ còn là fallback khi không có keyring kèm cảnh báo trong
   dialog mật khẩu; khi migrate thành công thì xoá file khoá cũ. (Patch vừa, làm sau bước 1.)
3. Tuỳ chọn dài hạn: passphrase mở khoá (Argon2id/PBKDF2 mạnh bọc vault key) + nút "Khoá kho".

**Test:** unit cho logic "chỉ xoá nếu clipboard chưa đổi" (tách hàm thuần quyết định);
test migrate key file→keyring bằng mock/fake store; test fallback khi keyring vắng mặt.

### F2 — Trung bình: thư mục tạm đoán được, theo symlink, crash để lại Login Data

**Bằng chứng.** `TempImportDir::new` (`chrome_import.rs:202`): tên
`shadowbrowser-import-{pid}-{nanos}` trong `std::env::temp_dir()` (thường `/tmp` dùng chung),
tạo bằng `create_dir_all` — nếu thư mục/symlink đã được kẻ khác **dựng sẵn** đúng tên,
`create_dir_all` vẫn thành công và code `set_permissions(0700)` lên đích của symlink;
`copy_sqlite_to_temp` dùng `fs::copy` (theo symlink ở đích) và chỉ `let _ =` khi siết `0600`.
`Drop` xoá thư mục chỉ chạy khi thoát bình thường: crash/`kill -9`/mất điện để lại bản sao
`Login Data` (dù đã mã hoá kiểu Chrome) + History trong `/tmp` vô thời hạn.

**Patch nhỏ:** tạo thư mục bằng vòng lặp hậu tố ngẫu nhiên từ `OsRng` + `create_dir` (không
`_all`, lỗi `AlreadyExists` thì thử tên khác); copy bằng `OpenOptions::create_new(true).mode(0o600)`
và `io::copy` thay `fs::copy`; lỗi siết quyền thì trả `Err` thay vì `let _ =`.
Cân nhắc đặt thư mục tạm **trong** data root `0700` thay `/tmp`, và dọn thư mục
`shadowbrowser-import-*` quá cũ lúc khởi động (chỉ thư mục thuộc user + đúng prefix).

**Test:** dựng sẵn symlink tại tên sẽ dùng (inject tên qua tham số nội bộ) → import phải lỗi
hoặc chọn tên khác, không ghi qua symlink; file đích có sẵn → lỗi; mode thư mục/file đúng
`0700/0600` kể cả khi umask lỏng.

### F3 — Trung bình: consent không gắn với lựa chọn cuối cùng

**Bằng chứng.** Trong `dialogs/import.rs`, tick đồng ý xong người dùng vẫn sửa được đường dẫn
profile hoặc tick thêm loại dữ liệu (kể cả **mật khẩu**) mà checkbox đồng ý không bị reset;
câu đồng ý cũng không nêu cụ thể profile/loại nào. Về mặt UX-pháp lý nội bộ, đồng ý đã cho
không còn khớp thứ sắp đọc. (Nút Nhập vẫn cần đủ điều kiện, nên đây là lỗi chất lượng consent,
không phải đường vòng qua consent.) Ngoài ra cờ `running` chỉ hiện dòng trạng thái,
không disable nút Nhập — `run_import` chặn ở tầng dưới nên chỉ gây toast khó hiểu.

**Patch nhỏ:** mọi thay đổi ở profile entry / ba checkbox đều `consent.set_active(false)`;
nhãn đồng ý cập nhật động: "Tôi đồng ý đọc {danh sách loại} từ {profile}"; khi `running`
thì disable Accept trong `update_sensitivity`.

**Test:** tách logic trạng thái dialog thành hàm thuần (input: profile, options, consent,
running → accept_enabled + nhãn) và unit-test các chuyển trạng thái, gồm "đổi profile sau
khi đồng ý → mất đồng ý".

### F4 — Trung bình: re-import ghi đè mật khẩu cũ nhưng báo "skipped"

**Bằng chứng.** `storage.rs:434` `upsert_password`: `ON CONFLICT(origin_url, username)
DO UPDATE SET password_enc = excluded...`. `import_passwords` đếm bản ghi đã tồn tại là
`passwords_skipped` — nhưng thực tế mật khẩu trong kho **đã bị thay** bằng bản từ profile
Chrome (có thể cũ hơn). Import nhầm profile cũ = rollback mật khẩu đã đổi, không cảnh báo,
report còn nói là bỏ qua. Test hiện tại chỉ assert số đếm, không assert ciphertext giữ nguyên.

**Patch nhỏ:** mặc định **không ghi đè**: đổi thành `INSERT ... ON CONFLICT DO NOTHING`
(hoặc kiểm tra tồn tại trước), đếm đúng là skipped; nếu muốn cập nhật thì thêm checkbox
riêng "Ghi đè mật khẩu đã có" (mặc định tắt) và đếm `passwords_updated` riêng trong report.

**Test:** import hai lần với mật khẩu khác nhau cùng origin/username → lần hai
`passwords_skipped=1` và `vault.decrypt(ciphertext)` vẫn là mật khẩu lần một;
bật ghi đè → updated=1 và plaintext mới.

### F5 — Trung bình: secret trong env + plaintext không zeroize

**Bằng chứng.** `chrome_key_candidates` (`chrome_import.rs:174`) đọc
`SHADOW_CHROME_SAFE_STORAGE_KEY` từ env: secret nằm trong `/proc/<pid>/environ` (cùng user
đọc được), bị **kế thừa bởi mọi tiến trình con** (engine CEF/Servo, extension host) và dễ
lọt vào log/script khởi động. Candidate keys + mật khẩu giải mã đều là `String` thường,
không zeroize; `decrypt_chrome_linux_blob` còn copy thêm `plain.to_vec()`. Vault key có
scrub ở `Drop` nhưng các bản copy trung gian (cipher object, `from_key` truyền theo giá trị)
thì không. `encrypt_chrome_linux_blob` là `pub` trong bản production dù chỉ cần cho fixture.

**Patch nhỏ:** sau khi đọc env thì `std::env::remove_var(...)` ngay (và cân nhắc chỉ nhận env
này khi có cờ debug); bọc secret bằng `zeroize::Zeroizing<String>`/`Vec` cho candidates,
buffer giải mã và plaintext (thêm dependency `zeroize`); gate `encrypt_chrome_linux_blob`
bằng `#[cfg(any(test, feature = "test-fixtures"))]`.

**Test:** sau `chrome_key_candidates()`, env var không còn trong process con spawn thử;
compile test chứng minh helper mã hoá Chrome không còn trong API public mặc định.

### F6 — Trung bình: quyền trang mới chắc ở WebKit; extension là bề mặt quyền lớn nhất

**Bằng chứng.** Chỉ tìm thấy permission handler ở WebKit (deny-all, mục 1.5). Trong phạm vi
đọc **không thấy** handler tương đương cho CEF/Servo (helper CEF nằm ngoài phạm vi/`native/`
gần như trống) → chưa rõ trang trên hai nhân kia xin camera/mic/geo/notification thì bị từ
chối, tự cho, hay hỏi người dùng. WebKit còn bật `enable_media_stream`, WebGL, webaudio và
`media_playback_requires_user_gesture=false` (`webkit_engine.rs:122-126`) — deny permission
vẫn đỡ được getUserMedia, nhưng autoplay/fingerprinting thì mở sẵn, không có setting tắt.
Phía extension: `SHADOW_EXTENSION_DIRS` trong env tự **bật** extensions
(`settings.rs:150`), thư mục extension không được kiểm tra tồn tại/chủ sở hữu/manifest,
dialog settings không cảnh báo extension chạy code với quyền rộng trong Chromium.
Chưa có mô hình quyền theo origin (allow/deny nhớ theo site) ở bất kỳ đâu.

**Patch nhỏ:** (1) kiểm chứng + ghi rõ hành vi permission của CEF (`OnRequestMediaAccessPermission`
/ `OnShowPermissionPrompt` → từ chối mặc định) và Servo, thêm handler deny-all tương đương
trước khi có UI hỏi quyền; (2) env chỉ đặt thư mục, **không** tự bật `extensions_enabled`;
(3) dialog settings thêm dòng cảnh báo + validate thư mục tồn tại khi lưu;
(4) cân nhắc autoplay cần gesture = `true` mặc định.

**Test:** trang fixture gọi `getUserMedia`/`geolocation`/`Notification.requestPermission`
trên từng nhân → đều bị từ chối, không treo; test settings: env dirs không làm
`extensions_enabled=true` sau `load`.

### F7 — Thấp–TB: mode file DB, symlink khoá, URL chứa mật khẩu

**Bằng chứng.**
- `Storage::open` (`storage.rs:72`) `create_dir_all(parent)` bỏ qua lỗi, không siết mode
  file DB/`-wal`/`-shm`; an toàn hiện dựa vào `paths.ensure()` chạy trước và siết root `0700`
  (mà chính `ensure` cũng `let _ =` lỗi siết quyền). Nếu `SHADOW_HOME` trỏ vào thư mục có sẵn
  mode lỏng, DB (history/bookmark/username/origin plaintext + ciphertext) có thể đọc được
  bởi user khác. `Vault::open_or_create` tạo parent không đặt mode, mở file khoá có sẵn
  **theo symlink**, không kiểm tra owner/file thường, và có khe TOCTOU giữa kiểm tra độ dài
  và đọc.
- `is_http_url` chỉ kiểm tra prefix: URL dạng `https://user:password@host/` trong
  bookmarks/history/origin được lưu nguyên văn và `display_url` chỉ cắt scheme → mật khẩu
  trong URL hiện trên dialog lịch sử/dấu trang và nằm plaintext trong DB. Title/URL cũng
  chưa lọc ký tự điều khiển/bidi (GTK label không dùng markup nên không có injection,
  nhưng có thể gây spoof hiển thị).

**Patch nhỏ:** `Storage::open` siết `0600` cho DB + wal/shm sau khi mở và trả lỗi nếu
`ensure` siết quyền thất bại; vault key mở bằng `O_NOFOLLOW` + `fstat` kiểm tra file thường,
owner = euid, mode `0600`; khi import/record, strip phần userinfo khỏi URL (hoặc từ chối URL
có password) và loại ký tự điều khiển khỏi title/username/origin trước khi lưu.

**Test:** DB tạo trong thư mục `0755` vẫn ra file `0600`; vault.key là symlink → lỗi;
bookmark `https://u:p@host/` import xong không còn `:p@` trong DB và dialog.

### F8 — Thấp: trần kích thước + SQLite snapshot read-write

**Bằng chứng.** `import_bookmarks` `read_to_string` toàn bộ file Bookmarks không trần
(file vài GB → OOM trước khi trần entries có tác dụng). `import_passwords` không `LIMIT`,
nạp **toàn bộ** rows + blob vào `Vec`, không trần độ dài origin/username/blob; history có
LIMIT nhưng title/url từng dòng không trần. `open_snapshot` mở bản sao bằng
`SQLITE_OPEN_READ_WRITE` không `PRAGMA query_only/trusted_schema=OFF`/giới hạn
`sqlite3_limit` → DB Chrome độc hại (profile tải từ mạng, máy người khác) được parse bởi
SQLite với bề mặt tối đa; copy main+wal tuần tự khi Chrome đang ghi cũng có thể cho snapshot
lệch nhau (import thiếu/cũ, không phải lỗ hổng). Dòng lỗi khi `query_map` bị
`filter_map(|r| r.ok())` nuốt lặng lẽ — dữ liệu hỏng biến mất không dấu vết trong report.

**Patch nhỏ:** kiểm tra `metadata.len()` trước khi đọc (Bookmarks ≤ 64MiB, Login Data/History
≤ 512MiB chẳng hạn), `LIMIT 10_000` cho logins, bỏ qua + đếm failed cho field > 8KiB/blob
> 64KiB, stream từng dòng thay vì collect hết; snapshot đặt
`PRAGMA query_only=ON; PRAGMA trusted_schema=OFF;` và cân nhắc `integrity_check` nhanh;
đếm số dòng lỗi vào warning.

**Test:** fixture Bookmarks quá trần → lỗi/warning gọn, không OOM; logins 10.001 dòng →
chỉ nhập 10.000 + warning; blob khổng lồ bị đếm failed.

### F9 — Thấp: AAD/version/rotation, CBC không xác thực, xoá chưa sạch

**Bằng chứng.** GCM không dùng AAD → ciphertext hoán đổi giữa các hàng DB (kẻ có quyền ghi
DB) sẽ giải mã thành mật khẩu của site khác mà không bị phát hiện. Blob vault không có
byte version/KDF-id và không có đường rotate khoá/re-encrypt. Phía Chrome CBC không xác thực:
khoá sai hiếm khi vẫn cho padding + UTF-8 hợp lệ → mật khẩu rác được nhập như thật
(xác suất thấp, tăng theo số candidate thử). Xoá mật khẩu/lịch sử chỉ `DELETE`:
không `PRAGMA secure_delete`, không checkpoint/VACUUM → ciphertext và metadata plaintext
còn trong freelist/WAL tới khi bị ghi đè.

**Patch nhỏ:** blob v2 = `0x02 || nonce || ct` với AAD = `origin_url + '\0' + username`
(đọc tương thích v1 không AAD); thêm hàm rotate: giải mã bằng khoá cũ, mã hoá lại khoá mới
trong một transaction. Lọc plaintext Chrome: từ chối nếu chứa ký tự điều khiển.
`PRAGMA secure_delete=ON` lúc init storage; sau clear history/delete password chạy
`wal_checkpoint(TRUNCATE)` (VACUUM chỉ khi người dùng bấm "dọn sạch" riêng vì tốn IO).

**Test:** hoán đổi ciphertext giữa hai hàng → decrypt lỗi; blob v1 cũ vẫn đọc được;
rotate xong mật khẩu cũ vẫn chép được bằng khoá mới, khoá cũ giải mã thất bại.

### F10 — Thấp: env bị persist + import không atomic

**Bằng chứng.** `Settings::load` áp env override lên struct, dialog settings clone struct đó
làm "original" và `save()` ghi toàn bộ — comment trong `apply_env` đã tự cảnh báo "callers
must not save an env-overridden copy", nhưng luồng dialog hiện tại làm đúng điều đó:
`SHADOW_CHROME_PROFILE`/`SHADOW_EXTENSION_DIRS` tạm thời có thể thành vĩnh viễn chỉ vì người
dùng lưu một setting khác. Import chạy tuần tự từng loại, không transaction: lỗi giữa chừng
(ví dụ vault encrypt fail ở mật khẩu thứ 100) để lại phần đã nhập mà report bị mất theo `Err`.

**Patch nhỏ:** dialog settings nạp từ `load_persisted` (env chỉ áp lúc chạy, hiện badge
"đang bị env ghi đè" nếu khác); bọc mỗi loại import trong một transaction của storage đích,
lỗi thì rollback loại đó và report ghi rõ loại nào đã/không nhập.

**Test:** đặt env profile khác DB, mở-lưu settings không đổi gì → DB vẫn giữ profile cũ;
fixture gây lỗi giữa import mật khẩu → không hàng nào của loại đó bị ghi dở.

---

## 3. Thứ tự patch đề xuất (nhỏ → lớn)

**P0 — một buổi, không đổi format:**
1. F1.1 clipboard: bỏ `store()`, tự xoá sau 30s nếu chưa đổi, sửa chữ dialog.
2. F3 consent reset khi đổi lựa chọn/profile + nhãn động; disable khi đang chạy.
3. F4 không ghi đè mật khẩu mặc định + đếm đúng.
4. F2 thư mục tạm `create_dir` ngẫu nhiên + `create_new 0600`, lỗi quyền không nuốt.
5. F5 `remove_var` secret env sau khi đọc; gate helper mã hoá Chrome khỏi API public.
6. F7 strip userinfo URL + siết mode DB/wal/shm + `O_NOFOLLOW` cho vault key.

**P1 — vài buổi:**
7. F6 kiểm chứng/chặn permission CEF + Servo; env không tự bật extension; cảnh báo extension.
8. F8 trần kích thước + `query_only/trusted_schema=OFF` + LIMIT logins.
9. F10 dialog settings dùng persisted; transaction theo loại import.
10. F9 `secure_delete=ON` + checkpoint sau xoá; lọc ký tự điều khiển plaintext Chrome.

**P2 — đổi thiết kế/format, cần migration:**
11. F1.2 vault key vào keyring hệ thống (fallback file + cảnh báo), sau đó passphrase tuỳ chọn.
12. F9 blob v2 có AAD + version + rotate khoá; zeroize toàn tuyến (F5 phần còn lại).
13. Mô hình quyền theo origin (hỏi một lần, nhớ allow/deny) thay deny-all khi đã có UI.

## 4. Ngoài phạm vi / chưa kiểm chứng

- Hành vi permission thật của helper CEF và Servo (chỉ kết luận "không thấy handler trong
  phạm vi đọc" — cần test trang fixture trên từng nhân, xem F6).
- Extension loading phía CEF (chữ ký .crx, sandbox) — chỉ audit phía settings/dialog.
- Đồng bộ/backup thư mục dữ liệu, đóng gói `.deb`/quyền file khi cài, cập nhật phần mềm.
- Không chạy import trên profile thật; mọi fixture đều tổng hợp như test sẵn có trong repo.

---

## 5. Re-audit 2026-12-22 (Agent BQ) — P0 còn lại sau đêm

- **Phạm vi:** chỉ đọc lại code hiện tại ở các mặt clipboard / vault / permission
  (WebKit + CEF + Servo) / extension / import, grep plaintext toàn `crates/` +
  `native/cef/shadow_cef.cc` + `scripts/`. Không sửa code, không đọc credential thật
  (chỉ `stat` mode thư mục dữ liệu). Số dòng là tại thời điểm rà; file đang được
  agent khác sửa song song nên tìm theo tên hàm nếu lệch.
- **Kiểm chứng chạy thật:** `cargo test -p shadow-core --lib` → **216 passed, 0 failed**
  (gồm test temp-symlink, re-import không ghi đè, consent extension, fingerprint clipboard).
- **Kết luận:** 4/6 mục P0 ở mục 3 đã vá thật (clipboard TTL, consent reset, không ghi đè
  mật khẩu, temp import chống symlink) và F6 phía CEF/extension đã vá phần lớn.
  **P0 còn lại thật sự: F5 (secret trong env + zeroize) và F7 (userinfo URL + mode DB /
  symlink vault key)** — hai mục này code chưa đụng. Cộng thêm 2 phát hiện mới ngoài
  danh sách cũ: log `[dbg]` in URL/title vô điều kiện, và CEF chạy `no-sandbox` +
  autoplay không cần gesture + JS dialog tự bấm OK.

### 5.1 Trạng thái từng mục P0/P1 cũ

| Mục cũ | Trạng thái | Bằng chứng hiện tại |
|--------|-----------|---------------------|
| P0.1 Clipboard (F1.1) | **Đã vá phần lớn** | `copy_password_clipboard` (`ui/app/mod.rs:2274`) bỏ `clipboard.store()`, toast + dialog nói đúng sự thật (kể cả lịch sử clipboard hệ thống, đóng app trước hạn thì hẹn xoá không chạy); `arm_password_clipboard_expiry` (`dialogs/data.rs:1226`) fingerprint muối+SHA1 (`crypto.rs:41`, không giữ plaintext, có scrub ở `Drop`), tự xoá sau 30s chỉ khi clipboard chưa đổi, generation counter chống timer cũ. Còn lại: R3/R9 |
| P0.2 Consent reset (F3) | **Đã vá** | `dialogs/import.rs`: đổi profile/loại dữ liệu → `consent.set_active(false)`, nhãn đồng ý nêu cụ thể loại + profile, `accept_enabled` chặn khi `running`, kiểm tra lại sau `dialog.run()`; có unit test nhãn + accept. CLI `import` vẫn bắt `--consent` + ≥1 loại |
| P0.3 Không ghi đè mật khẩu (F4) | **Đã vá ở tầng import** | `import_passwords` (`chrome_import.rs:672`) nạp sẵn tập (origin, username) đã có, skip **trước khi giải mã** (plaintext không materialise), warning "giữ nguyên, không ghi đè", test `reimport_never_overwrites_existing_password`. Còn lại: R7 (`storage.upsert_password` vẫn `DO UPDATE`) |
| P0.4 Temp import (F2) | **Đã vá** | `TempImportDir::new_in` (`chrome_import.rs:211`): tên ngẫu nhiên 16 byte OsRng, `DirBuilder::create` (không `_all`) mode `0700`, retry khi `AlreadyExists`, verify không phải symlink; `copy_file_create_new` `create_new` + `0600`, lỗi siết quyền trả `Err` và xoá file; `Drop` chỉ unlink nếu bị tráo symlink; `sweep_stale_import_dirs` dọn leftover crash theo đúng prefix + uid + tuổi/pid. Có test symlink dựng sẵn, sweep. Còn lại nhỏ: vẫn ở `/tmp` dùng chung, sweep chỉ chạy khi import lần sau, pid còn sống (kể cả pid tái dùng) thì chờ tới 24h mới dọn |
| P0.5 Secret env (F5) | **Chưa vá** | `chrome_key_candidates` (`chrome_import.rs:174`) vẫn đọc `SHADOW_CHROME_SAFE_STORAGE_KEY` không `remove_var`; grep `zeroize/Zeroizing` toàn repo = 0; `encrypt_chrome_linux_blob` (`crypto.rs:284`) vẫn `pub` trong bản production |
| P0.6 Userinfo/mode/`O_NOFOLLOW` (F7) | **Chưa vá** | `is_http_url` (`chrome_import.rs:494`) vẫn chỉ kiểm tra prefix; `display_url` (`ui/mod.rs:322`) chỉ cắt scheme; `Storage::open` (`storage.rs:243`) không siết mode DB/WAL/SHM; `Vault::open_or_create` (`crypto.rs:161`) vẫn theo symlink, `let _ =` khi siết `0600`, parent `create_dir_all` không mode. Quan sát máy này: root dữ liệu `0700` (đỡ được), nhưng file DB/WAL/SHM là `0640` — an toàn hoàn toàn nhờ mode thư mục cha |
| P1.7 Permission CEF (F6) | **Đã vá phía CEF** | `native/cef/shadow_cef.cc:475/493`: `OnRequestMediaAccessPermission` → `Cancel()`, `OnShowPermissionPrompt` → `Continue(CEF_PERMISSION_RESULT_DENY)`, cả hai phát event `permission_denied`; download fail-closed (`CanDownload=false`, `OnBeforeDownload` không execute callback, `OnDownloadUpdated` cancel). Helper tự `unsetenv("SHADOW_CEF_EXTENSIONS")` khi không có extension nên env thừa từ tiến trình cha không lọt qua. **Nhưng** phía Rust chưa xử lý event `permission_denied`/`download_blocked` (grep `crates/` = 0) → người dùng không biết trang vừa xin quyền / download bị chặn. WebKit giữ deny-all (`webkit_engine.rs:1161`). Servo: R5 |
| P1.7 Extension env (F6) | **Đã vá phần lớn** | `Settings::apply_env` (`settings.rs:325`): `SHADOW_EXTENSION_DIRS` chỉ *nêu tên*, dir chưa có trong persisted settings thì giữ TẮT + warning, chỉ bật khi `SHADOW_EXTENSIONS_ENABLED=1` hoặc đúng tập đã consent; `check_extension_dir` (`paths.rs:396`) bắt đường dẫn tuyệt đối, tồn tại, owner = uid hiện tại, không world-writable, manifest ≤1MiB, `manifest_version` 2/3, báo quyền rộng; dialog settings render report trực tiếp khi gõ. Còn lại: R6 |
| P1.8–P1.10, P2 (F8/F9/F10, keyring, AAD) | **Chưa vá** | Bookmarks vẫn `read_to_string` không trần (`chrome_import.rs:511`), logins không `LIMIT`, `open_snapshot` vẫn `READ_WRITE` không `query_only/trusted_schema=OFF`, không `secure_delete`, GCM không AAD/version/rotation, vault key vẫn file cạnh DB. Chi tiết R3/R7 |

### 5.2 Grep plaintext (kết quả)

- **Không thấy** credential plaintext trong log/report/toast/UI list: mọi
  `eprintln!/println!/dbg!` chạm `pass/secret/plain/credential/vault/key/token` đều là
  thông báo lỗi tĩnh hoặc fixture test (`hunter2`, `s3cr3t-p@ss`, `rolled-back-password`
  chỉ trong `#[cfg(test)]`). Không hardcode API key/token/private key trong
  `crates/`, `native/`, `scripts/`. `ImportReport`, `PasswordRecord`, dialog mật khẩu
  vẫn không chứa ciphertext/plaintext như audit cũ.
- **Có thấy** rò rỉ dạng khác (R2): 7 dòng `[dbg] eprintln!` in nguyên URL (kèm title ở
  WebKit) vô điều kiện trong bản production — `tabs.rs:701,994`,
  `webkit_engine.rs:939,975,1001,1006,1030,1229` — cộng `servo_cef.rs:737` in nguyên
  kết quả Servo eval. URL có thể chứa `user:pass@`, token trong query/fragment; stderr
  khi chạy từ desktop thường vào journal, tức lịch sử duyệt web bị nhân bản ra ngoài DB.
  Đây là regression so với kết luận "không plaintext trong log" của audit cũ (lúc đó
  phạm vi đọc hẹp hơn), không phải credential vault bị lộ.

### 5.3 Phát hiện còn lại, xếp theo ưu tiên vá

**R1 — Trung bình (P0 còn lại, = F5): secret Chrome trong env, không zeroize.**
`SHADOW_CHROME_SAFE_STORAGE_KEY` nằm trong `/proc/<pid>/environ` suốt đời tiến trình và
kế thừa xuống mọi tiến trình con (CEF helper, servoshell, extension host) vì không chỗ
nào `remove_var` hay `env_remove` khi spawn. Candidate keys, plaintext giải mã
(`decrypt_chrome_linux_blob` còn `plain.to_vec()` copy thêm), `plain` trong
`copy_password_clipboard` đều là `String` thường. Patch nhỏ như audit cũ: `remove_var`
ngay sau khi đọc (tốt hơn: đọc + xoá lúc khởi động, trước khi spawn engine),
`Zeroizing` cho candidate/plaintext, gate `encrypt_chrome_linux_blob` khỏi API public.

**R2 — Trung bình (P0 còn lại, = F7 + log mới): URL chứa mật khẩu/token được lưu, hiển thị,
chép bền và in log.** Import bookmarks/history/password-origin, `record_visit`, session,
downloads đều lưu URL nguyên văn; `https://user:pass@host/` nằm plaintext trong DB, hiện
trên dialog lịch sử/dấu trang qua `display_url`, và nút chép URL (`chrome.rs:883`,
`dialogs/data.rs:460`) còn `clipboard.store()` → clipboard manager giữ bền. Cộng log
`[dbg]` ở 5.2. Patch nhỏ: strip userinfo tại mọi điểm ghi storage + khi hiển thị/chép
(hoặc từ chối URL có password khi import), bỏ/gate sau `SHADOW_DEBUG` các `eprintln!`
in URL/title/eval-result, cân nhắc bỏ `store()` cho chép URL.

**R3 — Trung bình (phần còn của F1): vault key vẫn là file thô cạnh DB, chép mật khẩu
không xác thực lại.** Chưa keyring wrapping, chưa passphrase, chưa nút khoá kho; dialog
đã nói đúng sự thật này nên rủi ro là "bảo vệ tương đương Chrome basic" chứ không còn
hứa lố. Kèm F7: mở key theo symlink, không `O_NOFOLLOW`/`fstat` owner, lỗi siết quyền
bị nuốt (`let _ =`), TOCTOU giữa kiểm tra độ dài và đọc. Patch nhỏ trước mắt:
`O_NOFOLLOW` + kiểm tra file thường/owner/mode và trả lỗi khi siết quyền thất bại;
keyring/passphrase vẫn là P2 như cũ.

**R4 — Trung bình (mới ghi nhận): CEF `no-sandbox` + autoplay + JS dialog tự OK.**
`shadow_cef.cc:1078,1088,1163`: `no-sandbox` switch + `settings.no_sandbox=true`
(renderer bị khai thác = quyền user, không còn lớp sandbox Chromium — cần ghi rõ đây là
đánh đổi có chủ đích hay nợ kỹ thuật, và thử bật lại sandbox khi đóng gói);
`autoplay-policy=no-user-gesture-required` (WebKit cũng
`media_playback_requires_user_gesture=false`, `webkit_engine.rs:807`) mở sẵn
autoplay/fingerprinting; `OnJSDialog` luôn `Continue(true, default_prompt_text)` →
`confirm()` của trang luôn trả true, `prompt()` trả giá trị mặc định, `beforeunload`
luôn cho rời trang — trang độc hại có thể tự xác nhận hành động mà UI chưa hề hỏi.
Patch nhỏ: autoplay cần gesture mặc định cả hai nhân; JS dialog trả `false`/rỗng cho
confirm/prompt tới khi có UI thật (alert vẫn toast như hiện tại).

**R5 — Thấp–TB (phần còn của F6): Servo chưa có bằng chứng permission; WebDriver loopback
không xác thực.** Không thấy handler/pref permission nào phía Servo (`engines/servo.rs`
chỉ `--headless --webdriver=<port>`, không truyền pref) → chưa rõ getUserMedia/geo/
notification trên Servo bị từ chối hay tự cho; cần probe fixture như đã làm cho CEF.
Cổng WebDriver nghe loopback không auth: tiến trình local khác (kể cả user khác) đoán/
quét được port là lái được session Servo (navigate, execute script); `find_free_port`
còn race đóng-rồi-mở lại. Cùng-user thì đã nằm trong mô hình đe doạ, khác-user thì đây
là bề mặt mới. Patch nhỏ: probe + ghi kết quả vào docs; nếu servoshell hỗ trợ, tắt
WebDriver khi không cần hoặc thêm token; tối thiểu ghi rõ giới hạn.

**R6 — Thấp–TB (phần còn của extension + F10):**
(a) Helper nối extension dirs bằng dấu phẩy thành `--load-extension` (`shadow_cef.cc`
`setenv("SHADOW_CEF_EXTENSIONS", joined)`) mà `sanitize` không cấm dấu phẩy trong đường
dẫn → một dir chứa `,` tách thành hai extension, dir thứ hai chưa qua validate/consent.
(b) Validate kiểm tra bản canonical (`resolved`) nhưng lúc load lại truyền chuỗi gốc
(`extension_dirs` nguyên văn, kể cả `~/…` và symlink) → TOCTOU tráo đích symlink giữa
lúc load settings và lúc spawn helper; nên truyền `resolved`.
(c) Chỉ kiểm tra thư mục + `manifest.json`: file JS/subdir world-writable, symlink bên
trong, `optional_permissions`, `content_scripts.matches`, host pattern dạng
`*://*.example/*` đều không quét; danh sách quyền rộng thiếu `scripting`, `downloads`,
`bookmarks`, `clipboardRead`, `management`, `geolocation`…
(d) Dialog ghi nhận cả `.crx` nhưng validator loại mọi thứ không phải thư mục — chữ
trong UI hứa hơn code.
(e) F10 còn nguyên: app nạp `Settings::load` (đã áp env, `app/mod.rs:708`), dialog clone
làm `original` rồi lưu toàn bộ → env tạm thời (chrome profile, extension dirs, theme)
thành persisted chỉ vì lưu một setting khác; riêng extension dirs từ env chưa consent
mà bị persist thì lần chạy sau thành "đã có trong persisted settings". Dialog nên nạp
từ `load_persisted` như audit cũ đề xuất.

**R7 — Thấp (nợ cũ chưa vá, gom một chỗ):** `storage.upsert_password` vẫn `DO UPDATE`
(`storage.rs:869`) — guard không-ghi-đè nằm ở import nên caller tương lai/CLI chạy song
song hai tiến trình vẫn ghi đè được, và check-then-upsert không atomic; import không
transaction theo loại (F10); F8 trần kích thước + snapshot `query_only/trusted_schema`;
F9 AAD/version/rotation + `secure_delete`/checkpoint sau xoá; lọc ký tự điều khiển khỏi
title/username/origin và plaintext Chrome (CBC không xác thực).

**R8 — Thấp: mode cache/CEF profile/WebKit storage không được siết.** `paths.ensure()`
chỉ chmod `0700` cho data root, không đụng `cache_root`/`cef_cache_dir`/`logs_dir`;
CEF profile (cookie/session Chromium) nằm trong cache, WebKit default context ghi
`storage/`, `hsts-storage.sqlite` cạnh DB. Mode thực tế phụ thuộc umask của phiên
(máy này cache là `2770` do setgid của môi trường, DB `0640` nhưng root `0700` đỡ).
Patch nhỏ: chmod `0700` cache root + cef dir trong `ensure()`, `0600` cho DB/WAL/SHM
sau khi mở (gộp R2/F7).

**R9 — Thấp: clipboard expiry phụ thuộc caller + race đọc-lại.** `copy_password_clipboard`
không tự arm hẹn xoá — caller duy nhất hiện tại (`dialogs/data.rs:1359`) có arm, nhưng
caller tương lai quên là mật khẩu nằm vô hạn mà toast vẫn hứa tự xoá; nên arm ngay trong
hàm copy. Race hẹp: fingerprint lấy từ lần đọc-lại clipboard sau khi chép — nếu người
dùng/app khác chép nội dung khác chen vào trước callback đó, fingerprint là của nội
dung kia và timer sẽ xoá đúng nội dung kia sau 30s. Đóng app trước hạn và lịch sử
clipboard hệ thống đã được dialog nói rõ, chấp nhận được.

### 5.4 Thứ tự vá đề xuất từ re-audit này

1. R2 (strip userinfo + tắt log URL/title) và R1 (`remove_var` + zeroize + gate helper
   mã hoá) — đóng nốt hai P0 cũ, không đổi format.
2. R4 autoplay/JS-dialog fail-closed; ghi quyết định `no-sandbox` thành văn bản.
3. R6a/R6b (cấm dấu phẩy, load bằng đường dẫn resolved) + R6e (dialog dùng persisted).
4. R3 `O_NOFOLLOW`/mode vault key + R8 chmod cache/DB; R9 arm expiry trong hàm copy.
5. R5 probe permission Servo; R7 gom theo P1/P2 cũ (transaction, trần kích thước,
   `secure_delete`, AAD/keyring).
