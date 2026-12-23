# Audit Servo cookie / profile / storage qua restart — 22/12/2026

Phạm vi micro 6: chỉ rà soát, viết docs riêng. Không sửa code chính, không
build nặng, không cài/chạm PC PhiShadow, không publish. Bằng chứng: đọc code
hiện tại + profile Servo đã có trên máy trợ lý + `docs/research-servo-embedding.md`
mục 6. Không chạy live servoshell trong micro này (binary bundle trên máy trợ
lý thiếu `libgstplay-1.0.so.0` khi gọi `--help`), nên mọi kết luận "mất/giữ"
dưới đây là suy ra từ đường code, cần test sống ở mục 7 để chốt.

## 1. Kết luận ngắn

| Dữ liệu | Sleep → wake (cùng phiên app) | Đóng tab / đổi nhân | Restart app | Crash / kill |
|---|---|---|---|---|
| Cookie HttpOnly (đăng nhập) | **Mất** (trừ khi Servo tự ghi đĩa trước đó — chưa chứng minh) | Mất | Mất | Mất |
| Cookie thường (JS đọc được) | Giữ nhờ snapshot trong RAM, nếu capture kịp 600ms | Đổi nhân: giữ qua snapshot; đóng tab: mất | Mất (snapshot không ghi đĩa) | Mất |
| localStorage / IndexedDB | Nhiều khả năng giữ (ghi khi thay đổi, nằm trong profile) | Giữ | Giữ | Giữ phần đã ghi; WAL chưa checkpoint là rủi ro nhỏ |
| HSTS / HTTP auth | Mất như cookie (ghi lúc shutdown sạch) | Mất | Mất | Mất |
| Session cookie (không Expires) | Mất | Mất | Mất (đúng chuẩn, nhưng phải test xem Servo có ghi cả session cookie lúc thoát sạch không) | Mất |

Nguyên nhân gốc không phải thiếu profile — profile đã trỏ đúng chỗ bền.
Nguyên nhân là **mọi đường tắt Servo trong GUI đều kết thúc bằng SIGKILL**,
trong khi Servo chỉ ghi cookie/HSTS/auth xuống đĩa lúc shutdown sạch
(research mục 6). Comment trong `engines/servo.rs` ("cookies are in-process
only… do not survive process death") ghi đúng triệu chứng nhưng gán cho
"giới hạn engine"; một phần lớn là do chính cách app giết process.

## 2. Profile nằm đâu, ai ghi gì

- `ServoSession::launch` (`crates/shadowbrowser/src/engines/servo.rs`) spawn
  `servoshell --headless --webdriver=<port>` cho **mỗi tab một process**, với:
  - `XDG_DATA_HOME=<profile>/engines/servo`
  - `XDG_CACHE_HOME=<cache>/servo`
  - `--config-dir=<profile>/engines/servo/config`
  - Profile mặc định `~/.local/share/shadowbrowser` (`shadow-core/src/paths.rs`,
    `servo_data_dir()`), cache mặc định `~/.cache/shadowbrowser`.
- Trên profile thật của máy trợ lý, dữ liệu nằm ở
  `engines/servo/servoshell/`: `cookie_jar.json`, `hsts_list.json`,
  `auth_cache.json`, `localstorage.json`, `webstorage/<uuid>/webstorage.sqlite`
  (+ `-wal`/`-shm`), `client-storage-v1/reg.sqlite`. Thư mục `config/` trống —
  tức `--config-dir` hiện gần như không chứa site data; chỗ bền thật là
  `XDG_DATA_HOME/servoshell`. Đừng xoá/di chuyển nhầm `config/` rồi tưởng đã
  xoá profile Servo.
- Migration legacy: mỗi lần launch, nếu `~/.local/share/servoshell` tồn tại và
  đích chưa có thì copy-only sang `engines/servo/servoshell`, nguồn giữ nguyên.
- `ShadowPaths::ensure()` chmod 0700 cho profile root, `engines/webkit`,
  `engines/cef` — **không có `engines/servo`**. Hiện vẫn được che bởi root
  0700, nhưng nếu sau này root nới quyền hoặc ai trỏ `SHADOW_HOME` lạ thì
  cookie jar Servo lộ theo umask (file trên máy trợ lý đang 0660). Nên thêm
  servo dir vào danh sách 0700 khi sửa.

## 3. Đường tắt: không đường nào shutdown sạch (P0)

1. GUI worker (`ui/servo_worker.rs`): nhận `ServoCmd::Shutdown` → `stop=true`,
   break vòng lặp, gửi `Exited`, rồi **drop session**. Drop gọi
   `kill_process_group` = `SIGKILL` cả process group + `wait`. Worker
   **không bao giờ gọi `ServoSession::shutdown()`**, tức không gửi cả
   WebDriver `DELETE /session`.
2. `ServoSession::shutdown()` (chỉ đường probe/CLI trong `main.rs` dùng):
   gửi `DELETE /session` timeout 800ms rồi **SIGKILL ngay**, không chờ
   process tự thoát. DELETE session WebDriver không đồng nghĩa servoshell
   thoát và flush cookie; giết ngay sau đó vẫn cắt flush.
3. Mọi sự kiện đời tab đều đổ về cùng một chỗ: đóng tab, đổi nhân, sleep
   (`release_engine` → `ServoCmd::Shutdown`), tab Ready nhưng đã stale
   (`servo_cef.rs`), và thoát app (`App::shutdown` gửi Shutdown cho mọi tab,
   chờ tối đa 2,2s cho pid chết — chờ cái chết bằng SIGKILL, không chờ flush).
4. Hệ quả: cookie/HSTS/auth tạo trong phiên Servo không có cơ hội ghi đĩa ở
   bất kỳ restart nào. Đăng nhập bằng Servo rồi sleep/đóng/restart là văng,
   kể cả cookie persistent có Expires dài.

Hướng sửa tối thiểu (chưa làm, để patch sau quyết): một trình tự tắt dùng
chung cho worker — `DELETE /session` → chờ process tự thoát có timeout ngắn
→ SIGTERM → chờ → SIGKILL là nấc cuối. Nhưng **chưa biết servoshell headless
+ WebDriver có tự thoát/flush khi DELETE session hay khi nhận SIGTERM không**;
phải test sống (mục 7) trước khi hứa. Nếu cả hai đều không flush thì đường
bền duy nhất là embedded/helper bắt tín hiệu rồi shutdown Servo sạch
(research mục 6, nấc 3), hoặc chấp nhận Servo là nhân "không đăng nhập".

## 4. Nhiều tab Servo dùng chung một profile (P0/P1)

- Mỗi tab một servoshell, nhưng **tất cả trỏ cùng** `engines/servo`,
  `engines/servo/config`, cache Servo. ShadowBrowser không có khóa, không
  tách profile theo tab.
- Cookie jar mỗi process giữ trong RAM riêng: tab A đăng nhập, tab B đang mở
  sẵn **không thấy** cookie đó; B ghi đè lúc thoát (khi nào flush được) có
  thể xoá mất cookie A vừa tạo — last-writer-wins.
- `webstorage.sqlite` + WAL dùng chung cho nhiều process: SQLite tự khóa
  được phần nào, nhưng `cookie_jar.json`/`localstorage.json` dạng file JSON
  ghi nguyên cục thì hai process ghi cùng lúc là đua nhau, file rách là mất
  cả jar. Hiện tại SIGKILL che bớt vụ này vì ít khi ghi; **sửa shutdown sạch
  xong mà không xử lý đa process thì vụ đua này mới lộ**.
- Migration legacy cũng đua: `copy_dir_if_absent` dùng tmp
  `migrating-<pid>` — hai tab launch cùng lúc trong cùng app có **cùng pid**,
  cùng tên tmp, `remove_migration_temp` của thread này xoá tmp của thread kia.
  Chỉ xảy ra ở lần launch đầu tiên khi còn legacy dir, nhưng đúng lúc profile
  đang được dựng.

Lựa chọn kiến trúc khi sửa (cần PhiShadow chốt, không tự quyết trong micro
này): (a) một process Servo dùng chung nhiều tab/session như CEF helper —
cookie chia sẻ đúng nghĩa browser, nhưng mất tính "tab ngủ giải phóng RAM
hoàn toàn"; (b) profile riêng theo tab — cách ly tốt nhưng đăng nhập không
chia sẻ, trái kỳ vọng Chrome; (c) giữ mỗi tab một process + khóa ghi/flush
tuần tự — vá tạm, cookie vẫn không đồng bộ live giữa tab.

## 5. Snapshot cookie của shell: cứu được một phần, chỉ trong RAM

- Trước sleep và trước navigate/đổi nhân, shell capture `document.cookie`
  (chỉ cookie **không** HttpOnly) + scroll/form vào `PageSnapshot`
  (`shadow-core/src/tab.rs`), timeout 600ms thì bỏ qua. Wake/đổi nhân xong
  inject lại cookie còn thiếu rồi reload một lần.
- Giới hạn cứng: HttpOnly login cookie không bao giờ qua được đường này;
  snapshot **không ghi đĩa** nên restart app là mất; đóng tab và thoát app
  không capture; capture trễ hơn 600ms (Servo bận screenshot) là mất lặng lẽ.
- Đây là cơ chế chuyển nhân/sleep tốt, nhưng không thay được cookie jar bền
  của chính Servo. Đừng quảng bá "Servo giữ đăng nhập" dựa trên snapshot.

## 6. Cài đặt riêng tư chưa chạm tới Servo

- "Chặn cookie bên thứ ba": chỉ lưu vào prefs; chính UI ghi rõ các nhân chưa
  đọc cài đặt này. Servo launch không nhận cờ/pref nào liên quan.
- "Xoá dữ liệu duyệt web": chỉ xoá lịch sử/tải xuống/phiên đã lưu; UI ghi rõ
  cookie/cache của nhân chưa xoá được từ đây. Muốn xoá site data Servo hiện
  tại chỉ có xoá tay `engines/servo/servoshell/` khi app đã đóng — và phải
  đóng hết tab Servo trước, nếu không process đang chạy ghi lại.
- Không có tab ẩn danh/profile riêng cho Servo; mọi tab Servo là một danh
  tính chung (và như mục 4, còn không đồng bộ với nhau).

## 7. Test sống cần chạy trước khi sửa (trên máy trợ lý, profile tạm)

Dùng `SHADOW_HOME` tạm + fixture local tự host đặt: cookie persistent
HttpOnly, cookie persistent thường, session cookie, localStorage, IndexedDB.
Mỗi kịch bản đọc lại sau restart bằng chính Servo (trang fixture echo trạng
thái), không đọc file jar bằng tay làm bằng chứng duy nhất:

1. Baseline hiện tại: mở Servo → set đủ 5 loại → đóng tab → mở lại.
   Kỳ vọng theo audit: chỉ localStorage/IndexedDB còn.
2. Sleep → wake; đổi nhân Servo→WebKit→Servo; restart app; kill -9 app.
3. Thử tắt sạch bằng tay ngoài app: servoshell headless + WebDriver, set
   cookie, rồi lần lượt (a) DELETE session và chờ process tự thoát,
   (b) SIGTERM, (c) SIGINT — xem đường nào process tự thoát và
   `cookie_jar.json` có cookie mới. Đây là câu hỏi quyết định hướng sửa mục 3.
4. Hai tab Servo cùng lúc set cookie khác nhau trên cùng origin, đóng lần
   lượt, mở lại xem còn cookie nào (kiểm chứng last-writer-wins mục 4).
5. Session cookie có bị ghi đĩa và sống qua restart sau tắt sạch không
   (nếu có, đó là lệch chuẩn cần biết, không phải tính năng).
6. Legacy migration: dựng `~/.local/share/servoshell` giả trong HOME tạm,
   mở 2 tab Servo cùng lúc lần đầu, kiểm tra đích nguyên vẹn.

Tiêu chí đạt cho patch sửa sau này: kịch bản 1–2 giữ cookie persistent
HttpOnly + localStorage + IndexedDB; session cookie mất sau restart app;
hai tab không xoá cookie của nhau; xoá dữ liệu trong Cài đặt xoá thật site
data Servo.

## 8. Điểm nhỏ khác

- `launch()` tự `ShadowPaths::discover()` từ env thay vì nhận paths của App:
  ai dựng App với root tùy biến (test `with_root`) thì Servo vẫn ghi vào
  profile thật theo env. Probe CLI cũng dùng chung profile thật — chạy probe
  một URL lạ là ghi cookie/storage vào profile người dùng.
- Log Servo nằm ở cache (`servo-<pid>-<port>.log`), không chứa cookie; ổn.
- Cache Servo tách ở cache root là đúng: xoá cache không đăng xuất. Chỉ cần
  nhớ `engines/servo` trong profile mới là dữ liệu bền, đừng dọn nhầm khi
  dọn ổ.
