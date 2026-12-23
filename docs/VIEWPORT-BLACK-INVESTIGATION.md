# Điều tra GUI viewport đen dưới Xvfb (cả 3 nhân, probe vẫn tốt)

Ngày: 2026-12-22 (Agent O). Phạm vi: chỉ điều tra + artifacts, **không sửa
`crates/shadowbrowser/src/ui/viewport.rs`** (agent M đang sở hữu file đó)
và không sửa engine/app files trong cây chung. Fix đã kiểm chứng trên bản
copy scratch; diff chính xác ở cuối file cho coordinator áp dụng.

Artifacts: `artifacts/overnight-v019/` — screenshot GUI thật trước/sau fix,
repro GTK3 tối thiểu (`repro.c`, `repro2.c`, `repro3.c` + png/log), bản
copy source instrumented + đã vá ở `scratch/` (đã xoá `scratch/target`).

## Kết luận (nguyên nhân gốc)

**GtkOverlay allocate overlay children theo allocation của main child.
Main child của page (`internal_scroll`) bị ẩn trước lần allocate đầu
tiên nên kẹt ở 1×1, và mọi widget nhân gắn bằng `add_overlay` bị
allocate 1×1 vĩnh viễn.** Trang load thật, title cập nhật, frame về đủ,
nhưng viewport chỉ có 1×1 px nên vùng trang hiện màu nền cửa sổ
`#0d1017` — trông như đen. Không liên quan Xvfb/GL/compositing: lỗi xảy
ra ở mọi tab mở ngay lúc khởi động (navigate trước khi window allocate
lần đầu), trên bất kỳ display nào; Xvfb chỉ là nơi QA chụp được nó.

Chuỗi sự kiện:

1. `build_ui`: `window.show_all()` khi chưa có tab nào, rồi
   `open_new_tab(url)` ngay trong cùng lượt main-loop, trước khi window
   được allocate/map lần đầu.
2. `build_tab_ui` (`tabs.rs`): page là `gtk::Overlay`,
   `internal_scroll` là **main child** (`page.add(&internal_scroll)`),
   `page.show_all()`.
3. `navigate_tab` → `internal_scroll.set_visible(false)` **trước** khi
   nhân gắn widget, vẫn chưa có allocation nào xảy ra.
4. `start_servo`/`start_cef`/`start_webkit`:
   `tab.page.add_overlay(engine_widget); show_all()`.
5. Khi window allocate thật: page được 1240×738, nhưng main child đang
   ẩn và chưa từng được allocate nên giữ 1×1; GtkOverlay cấp cho overlay
   children đúng kích thước main child → engine widget 1×1, mapped,
   visible, nhưng không bao giờ draw (Servo/CEF) hoặc draw 1×1 (WebKit).

Bằng chứng instrumented (copy scratch, eprintln ở draw/set_pixbuf/
size-allocate, chạy GUI thật dưới Xvfb):

```
[vp-set-pixbuf] 1240x744 alpha=true area_alloc=1x1 mapped=true
                overlay_alloc=1x1 mapped=true label_visible=false
[wk-alloc] 1x1@0,0 mapped=true visible=true
```

Không một dòng `[vp-draw]` nào trong toàn bộ phiên Servo. Frame pixbuf
đúng 1240×744, chỉ có chỗ vẽ là 1×1.

## Triệu chứng tái hiện (binary cây chung, Xvfb 1280×900, fixture local)

| Kịch bản | Vùng trang (y≥20%) |
|---|---|
| home | Render bình thường, 4152 màu (`gui-home-t3.png`) |
| `/light` Servo | Phẳng 99,6% `#0d1017` (`gui-light-servo-t13.png`) |
| `/light` WebKitGTK ép | Phẳng 99,6% `#0d1017` (`gui-light-webkit-t13.png`) |
| `/heavy` CEF ép | Phẳng 99,6% `#0d1017` (`gui-heavy-cef-t13.png`) |

`#0d1017` là `window { background-color }` — không phải backdrop của
Viewport (`#0b1020`), không phải nền trắng WebView, placeholder label và
thanh loading cũng không xuất hiện: toàn bộ subtree nhân không paint.
Env `WEBKIT_DISABLE_COMPOSITING_MODE=1`, `WEBKIT_DISABLE_DMABUF_RENDERER=1`,
`GTK_CSD=0`, `GDK_BACKEND=x11` đều **không** cứu được app thật
(`gui-webkit-nocomposite-t8.png` v.v.) — loại trừ present/GL.

## Repro tối thiểu (`repro3.c`, đúng trình tự app)

Dựng đúng cấu trúc window > content_overlay > stack > page(Overlay) >
internal_scroll(main) + engine(overlay), tab tạo + navigate trước main
loop:

| Biến thể | Alloc engine | Kết quả |
|---|---|---|
| `trueapp` (trình tự app) | **1×1** | Đen `#0d1017`, tái hiện đúng lỗi |
| `trueapp-webkit` | **1×1** | Đen |
| `fill` (halign/valign Fill) | 1×1 | Đen — Fill không cứu |
| `queueresize` | 1×1 | Đen — queue_resize không cứu |
| `keepmain` (không ẩn internal) | 1240×792 | Đỏ |
| `dummy` (main child dummy luôn visible, internal thành overlay) | 1240×792 | Đỏ |
| `defer` (ẩn + add sau allocation đầu, idle) | 1240×792 | Alloc đúng |
| `sizereq` (size_request 1100×700) | 1100×700 | Đỏ nhưng cố định, vỡ resize |

Repro đời đầu (`repro.c`) không tái hiện được vì internal đã được
allocate trước khi ẩn (add engine sau 500ms) — đó là lý do lỗi trông
như "chỉ dưới Xvfb": tab mở sau khi GUI đã hiện (người dùng bấm) thì
internal đã có allocation thật nên viewport bình thường; chỉ tab đầu
tiên mở từ dòng lệnh/session restore mới đen.

## Fix đã kiểm chứng trên scratch

Một thay đổi duy nhất ở `build_tab_ui` (`tabs.rs`): main child của page
là một `gtk::Box` rỗng luôn visible + expand; `internal_scroll` chuyển
thành overlay child (vẫn ẩn/hiện như cũ, nằm dưới engine widget vì được
add trước). Không đụng `viewport.rs`, không đụng engine.

Kết quả GUI thật dưới Xvfb sau fix (`fixed-*.png`, `fixed-*.log`):

```
[vp-set-pixbuf] 1240x744 area_alloc=1240x738 overlay_alloc=1240x738
[vp-draw] alloc=1240x738 pixbuf=Some((1240, 744))
[wk-alloc] 1240x738@0,0   [wk-draw] alloc=1240x738
```

| Kịch bản | Sau fix |
|---|---|
| home | Render bình thường (`fixed-home-t3.png`) |
| Servo `/light` | Trang trắng 97,5%, 3094 màu (`fixed-light-servo-t13.png`) |
| WebKit `/light` | Trang trắng 97,8%, 436 màu (`fixed-light-webkit-t13.png`) |
| CEF `/heavy` | 2921 màu, đúng palette trang heavy (`fixed-heavy-cef-t12.png`) |

Lưu ý phụ: WebKit t=2s vẫn đen, t=6s mới có trang — đó là thời gian load
thật dưới tải máy, không phải lỗi present. QA gui stage chờ 8s nên đủ.

## Diff đề xuất cho coordinator (áp vào cây chung)

File: `crates/shadowbrowser/src/ui/app/tabs.rs`, trong `build_tab_ui`,
thay dòng `page.add(&internal_scroll);`:

```diff
-        page.add(&internal_scroll);
+        // GtkOverlay allocates overlay children relative to its main
+        // child. If the main child (internal_scroll) is hidden before
+        // its first allocation -- exactly what navigate does for a tab
+        // opened at startup -- it stays 1x1 and every engine widget
+        // added as an overlay child is allocated 1x1 forever: page
+        // loads, title updates, viewport stays window-background black.
+        // Keep an always-visible dummy as the main child and put the
+        // internal layer in the overlay stack instead.
+        let page_base = gtk::Box::new(gtk::Orientation::Vertical, 0);
+        page_base.set_hexpand(true);
+        page_base.set_vexpand(true);
+        page.add(&page_base);
+        page.add_overlay(&internal_scroll);
```

Không cần sửa `viewport.rs`. Nếu M vẫn muốn hardening trong
`viewport.rs` thì chỉ nên thêm halign/valign Fill cho overlay + area
(tường minh, vô hại) — nhưng repro chứng minh Fill một mình không fix
được lỗi này, và `set_size_request` trong Viewport là workaround vỡ
resize, không nên dùng.

Sau khi áp diff: chạy lại QA gui stage, blank-detection trong
`scripts/qa.py` phải chuyển từ FAIL sang PASS bằng screenshot thật;
giữ nguyên cơ chế detection đó làm regression guard.

## Kiểm chứng còn thiếu / rủi ro

- Chưa test tab thứ hai mở lúc runtime, chuyển tab, sleep/wake, resize
  cửa sổ sau fix (scratch chỉ chạy tab đầu + home). Rủi ro thấp vì
  internal_scroll chỉ đổi vai main→overlay, thứ tự vẽ giữ nguyên
  (internal add trước engine), nhưng coordinator nên chụp thêm các
  trạng thái đó khi áp diff.
- `content_overlay` ở tầng trên cũng là GtkOverlay với main child là
  stack (luôn visible) nên không dính lỗi này; toast revealer là overlay
  child của nó, allocate theo stack — bình thường.
- Bản scratch snapshot lúc đầu build lỗi 22 errors vì copy trúng lúc các
  agent khác đang sửa dở cây chung; bản cuối copy lại + vá + build xanh
  (`cargo build -p shadowbrowser` Finished). Số dòng trong docs là tại
  thời điểm đọc, cây chung đang thay đổi song song.
