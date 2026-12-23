# SERVO IME TELEX + INPUT LATENCY — rà soát 2026-12-22 (swarm micro 5)

Phạm vi: chỉ rà + docs/prototype riêng. Không sửa code chính, không build
nặng, không đụng PC. Prototype mô hình:
`docs/prototypes/servo-ime-telex/ime_latency_model.py` (chạy được, assert pass).
Bổ sung cho `docs/research-servo-embedding.md` mục 5 (IME ở đường embed)
bằng hiện trạng đường WebDriver đang chạy thật ở v0.4.12.

## 1. Kết luận ngắn

1. **Trang Servo hiện không có IME.** Viewport là `DrawingArea` nhận
   `key_press` thô, không có `IMContext` nào trong toàn bộ `crates/`
   (grep `IMContext|im_context|set_client_window` = 0). Telex vì vậy
   hoặc lọt nguyên chữ thô vào trang (`tieengs`), hoặc phụ thuộc
   fallback của Fcitx5 — chưa ai test tay trên PC, đây là lỗ hổng
   chức năng thật với người dùng gõ vietnamesekey hằng ngày, không
   chỉ là chuyện độ trễ.
2. **Sửa được ngay trên đường WebDriver hiện tại**, không cần chờ
   embed M2/M3: nối `gtk::IMMulticontext` vào `Viewport`, map
   commit/preedit/delete_surrounding sang `KeyInput` sẵn có. Ước
   100–200 dòng, và CEF dùng chung `Viewport` nên được lợi ké.
3. **Độ trễ phím→chữ hiện**: ~97ms (1280×800) tới ~164ms (1080p) khi
   trang yên; xấu nhất khi phím xếp sau screenshot đang bay ~162ms /
   ~296ms (mô hình mục 4). Preedit vẽ overlay tại shell cho phản hồi
   cảm nhận <16ms — đòn bẩy cảm nhận lớn nhất trước khi có embed.

## 2. Hiện trạng đường phím (đọc code 22/12)

| Chặng | Code | Hệ quả với Telex |
|---|---|---|
| Nhận phím | `viewport.rs:291` chỉ `connect_key_press_event`, không key-release, không IMContext | Bộ gõ không có cửa compose; phím dấu `s/f/r/x/j/z/w` và phím đôi `aa/ee/oo/dd` đi thẳng vào trang |
| Chuẩn hóa | `viewport.rs:406-415` `keyval.to_unicode()` đúng 1 ký tự → `KeyInput::Text(ch)` | Ký tự precomposed (ấ, ệ…) qua được **nếu** tới được dạng keyval unicode; chuỗi commit nhiều ký tự không có đường vào, dù `KeyInput::Text(String)` đã nhận String (`input.rs:1024`) |
| Shortcut | `viewport.rs:310-329` registry xét trước khi forward | Ctrl/Alt đúng ý; nhưng khi có IME phải giữ thứ tự này chỉ cho tổ hợp có Ctrl/Alt/Meta, phím thường phải qua IM trước (mục 3) |
| Focus | `viewport.rs:424` chỉ `focus_in`, không `focus_out` | Chưa có chỗ gọi `im.focus_out()/reset()`; chuyển omnibox↔trang, đổi tab giữa lúc compose dễ kẹt trạng thái IME |
| Worker | `servo_worker.rs:416-465` gom `key_buf`, `flush_keys` cuối mỗi drain (`:653`) → 1 POST `/actions` cho cả batch; thứ tự FIFO giữ nguyên | Tin tốt: delete_surrounding + commit lại nằm cùng batch, không screenshot chen giữa → sửa dấu không nháy hình |
| Gửi phím | `engines/servo.rs:544-554` keyDown+keyUp từng ký tự, value là ký tự unicode nguyên văn (`webdriver_key_for_char:611`) | Chữ Việt precomposed gửi được; combining mark (NFD) gửi dạng ký tự rời — Servo chèn hay bỏ chưa kiểm chứng |
| Omnibox/find | `GtkEntry` có IMContext tích hợp sẵn | Telex ở thanh địa chỉ nhiều khả năng đã chạy; lỗ hổng chỉ ở **trang** Servo/CEF. Cần test tay xác nhận cả hai |

Hai kịch bản trên PC thật (chưa phân định được từ VM, phải test tay):

- **A. vietnamesekey ở chế độ preedit** (mặc định nhiều bộ gõ VN):
  compose không tới được app không-IMContext → trang nhận `tieengs
  Vieetj` nguyên văn. Hỏng hẳn.
- **B. Chế độ commit/surrounding hoặc Fcitx5 fallback virtual-keyboard**:
  phím tổng hợp Backspace + keyval unicode có thể tới `key_press`,
  `to_unicode()` vớt được chữ có dấu. Chạy được nhưng mỗi lần sửa dấu
  là nhiều `ServoCmd` + chờ screenshot mới thấy kết quả (mục 4),
  và surrounding-text thật thì app không cung cấp được vì không biết
  nội dung ô nhập trong trang.

Câu hỏi spike số 1 trên PC: GTK3 + Wayland/GNOME + vietnamesekey
(Fcitx5) — `GtkIMMulticontext` có nhận được preedit/commit không,
với `GTK_IM_MODULE` hiện tại của máy? GTK4 có text-input-v3 native;
GTK3 phụ thuộc IM module/compositor. Nếu GTK3 không qua được,
phương án dự phòng là ép `GTK_IM_MODULE=fcitx` cho tiến trình app
(đường DBus của Fcitx5) — phải đo, không đoán.

## 3. Thiết kế nối IME vào Viewport (đường hiện tại, trước embed)

Thứ tự xét phím trong `key_press` (sửa `viewport.rs:291`):

1. Tổ hợp có Ctrl/Alt/Meta → shortcut registry như hiện tại
   (IME hiếm khi nuốt các tổ hợp này; riêng phím tắt đổi bộ gõ của
   Fcitx5 do compositor/Fcitx5 xử lý trước app).
2. Phím thường → `im.filter_keypress(event)`; trả `true` (đã nuốt
   vào compose) thì `Propagation::Stop`, không forward.
3. Không bị nuốt → đường Special/Text hiện tại nguyên vẹn.

Callback map (prototype đã mô hình + assert cả 2 chế độ):

| Callback GTK | Map sang | Ghi chú |
|---|---|---|
| `commit(text)` | `KeyInput::Text(text)` | Nhiều ký tự một lần; worker tách char vào cùng `key_buf`, 1 POST `/actions` |
| `preedit-changed` | Vẽ overlay tại shell (label nổi gần điểm click cuối / góc dưới viewport), gạch chân | Không gửi Servo; phản hồi <1 frame GTK. Chưa có caret rect từ Servo nên vị trí là xấp xỉ — chấp nhận ở đường WebDriver, embed M2 có rect thật |
| `delete-surrounding(offset, n)` | `n × KeyInput::Special("Backspace")` | Chỉ hỗ trợ xóa trước caret; offset dương (sau caret) trả `false` |
| `retrieve-surrounding` | Trả `false` | App không biết text trong trang; engine cần surrounding sẽ tự rơi về preedit |
| `focus_in` / `focus_out` (thêm mới) | `im.focus_in()` / `im.reset()` + `im.focus_out()`, xóa overlay | Đổi tab/chuyển omnibox giữa compose không kẹt; reset khi tab bị fallback engine |
| Khởi tạo | `IMMulticontext::new()`, `set_client_window(area.window())` khi realize, `set_use_preedit(true)`, `set_cursor_location(rect)` theo điểm click cuối | Tên API gtk-rs 0.18 cần xác nhận lúc compile spike |

Khi embed Servo (M2/M3, `research-servo-embedding.md` mục 5): giữ
nguyên phía GTK, chỉ thay đích map — commit → `ImeEvent::Commit`,
preedit → composition update để Servo vẽ gạch chân trong trang,
`InputMethodControl` cho rect thật để đặt `cursor_location`, show/hide
control → focus_in/out. Việc làm bây giờ không bỏ đi.

Rủi ro riêng cần để ý: ô password trong trang — preedit overlay tại
shell sẽ hiện chữ đang compose ngoài trang; nên tắt overlay (vẫn
commit bình thường) khi chưa biết loại ô nhập, hoặc chỉ hiện dấu
gạch chân không hiện chữ. Quyết định UX để coordinator/PhiShadow chốt.

## 4. Ngân sách độ trễ phím → chữ hiện

Số đầu vào đo thật trên PC (`SERVO-LAG-2026-12-22.md` mục 2):
screenshot 49–80ms @1280×800, ~125–140ms @1080p; `/actions` ~24ms
(research-servo-embedding mục 4). Lưu ý doc lag cũ ghi
`SHOT_BASE=520ms` — code hiện tại đã là 160ms + adaptive
(`servo_worker.rs:814,843-853`), nhịp frame không còn là thủ phạm
chính như trước.

| Kịch bản | 1280×800 | 1920×1080 | Thành phần |
|---|---|---|---|
| Trang yên, gõ 1 phím | ~97ms | ~164ms | `/actions` 24 + screenshot 65/132 + decode ~8 |
| Phím tới lúc screenshot đang bay | ~162ms | ~296ms | Chờ shot cũ xong (worker đơn luồng) + `/actions` + urgent shot bị pacing `urgent_shot_gap=clamp(shot_cost,33,120)` từ lúc shot trước bắt đầu + shot mới |
| Preedit overlay tại shell (đề xuất) | <16ms | <16ms | Vẽ GTK ngay khi `preedit-changed`, không qua Servo |

Hệ quả cảm nhận: gõ nhanh liên tục, chữ trong trang hiện theo cụm
batch (worker gom phím trong lúc chụp) — đúng chữ nhưng "đuổi theo"
tay gõ ~0,1–0,3s. Với Telex, nếu không có preedit overlay thì người
gõ không thấy dấu đang compose ở đâu cho tới khi commit + screenshot
xong; đây là chỗ khó chịu nhất, hơn cả con số ms tuyệt đối.

Tối ưu xếp theo đòn bẩy (đều là đề xuất, chưa sửa code):

1. **Preedit overlay** (mục 3): cảm nhận tức thì, rẻ nhất.
2. **Meta poll không chặn phím**: worker đơn luồng, `current_url` +
   `title` là 2 HTTP round-trip (`servo_worker.rs:683-707`); phím tới
   trong lúc poll phải chờ. Hoãn meta khi `key_buf` vừa có phím
   (đã có `META_AFTER_INPUT=300ms` cho sau input, nhưng poll đang bay
   thì không hủy được).
3. **Urgent shot sau phím**: cho phép chụp ngay khi shot trước vừa
   xong và có phím chờ, thay vì chờ đủ `urgent_shot_gap` từ lúc bắt
   đầu — đổi CPU lấy độ trễ echo; cần đo A/B, trần CPU giữ nguyên
   bằng `adaptive_shot_base`.
4. Embed Servo (M2) xóa hẳn screenshot khỏi đường echo: cổng M2 đã
   chốt input→frame p95 ≤50ms + Telex đúng
   (`KE-HOACH-DAP-KIEN-TRUC-2026-12-22.md:106`).

Mục tiêu đo khi làm thật: gắn timestamp (env trace riêng) ở
key_press → commit → `/actions` xong → frame chứa chữ lên màn hình;
báo p50/p95. Mục tiêu đường hiện tại: preedit <16ms, echo trang
p95 ≤150ms @1280×800, ≤300ms @1080p. Đường embed: p95 ≤50ms.

## 5. Checklist test tay trên PC (khi coordinator cho phép)

Chuẩn bị: trang fixture local có `<input>`, `<textarea>`,
contenteditable, ô password; vietnamesekey bật Telex; ghi lại
`GTK_IM_MODULE` và chế độ preedit/surrounding của bộ gõ.

- [ ] Gõ `tieengs Vieetj`, `dduowcj`, `nguowif` trong từng loại ô:
      đúng dấu, không chữ thô, không nhân đôi/mất chữ.
- [ ] Sửa dấu tại chỗ: `aa→â`, `aas→ấ`, `aw→ă`, `ow→ơ`, `uw→ư`,
      `dd→đ`, `z` xóa dấu, gõ tiếp sau khi đã có dấu không vỡ cụm.
- [ ] Backspace khi đang preedit: sửa preedit, không xóa chữ đã
      commit trong trang; Backspace sau commit xóa đúng 1 ký tự.
- [ ] Chuyển focus omnibox ↔ trang, đổi tab Servo ↔ WebKit giữa lúc
      đang compose dở: không kẹt IME, không commit nhầm sang tab khác.
- [ ] Ctrl+L/T/W khi đang compose: shortcut chạy, preedit không
      commit lậu vào trang.
- [ ] Ô password: preedit không lộ chữ trên overlay (theo quyết định
      mục 3), commit vẫn đúng.
- [ ] Gõ nhanh một câu dài (~100 ký tự) không nghỉ: không mất phím,
      thứ tự đúng; cảm nhận echo có đuổi kịp tay không.
- [ ] Tắt bộ gõ (US) gõ lại: phím thường, shortcut, Ctrl+A/C/V/X
      trong trang không hồi quy.
- [ ] Cùng bộ test trên tab CEF (chung Viewport) và WebKit (đối chứng).

## 6. Giới hạn đợt rà này

- Không chạy GUI/IME thật: VM không có vietnamesekey/Fcitx5 + màn
  hình; kịch bản A/B mục 2 và câu hỏi GTK3 text-input phải trả lời
  bằng test tay trên PC của PhiShadow.
- Số latency là mô hình từ số đo PC đã có + code pacing hiện tại,
  chưa đo key→visible trực tiếp trong app; decode PNG ~8ms là ước
  lượng. Prototype ghi rõ giả định trong docstring.
- Tên API gtk-rs 0.18 trong mục 3 theo trí nhớ API GTK3 chuẩn,
  xác nhận khi compile spike (không build trong đợt này theo phạm vi).
