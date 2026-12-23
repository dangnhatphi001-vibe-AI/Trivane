# WebKit: phím tắt khi trang focus + permission deny-all

Điều tra + diff đề xuất cho `crates/shadowbrowser/src/ui/app/webkit_engine.rs`
(agent Z, 2026-12-22). File này **không** sửa code — agent đang giữ
`webkit_engine.rs` áp diff ở mục 4. Số dòng là ảnh chụp lúc điều tra, file
đang được sửa song song (find/zoom) nên hãy neo theo tên hàm/khối, đừng neo
theo số dòng.

## 1. Hiện trạng phím tắt

Ba đường phím hiện có, mỗi đường giữ một phần:

| Đường | Ở đâu | Giữ phím nào |
|---|---|---|
| Capture-phase `GtkEventControllerKey` trên window | `palette_ui.rs::install_palette_shortcuts` | **Ctrl+K** → `toggle_palette(false)`, **Ctrl+Shift+P** → `toggle_palette(true)`. Chạy trước widget focus nên ăn cả khi trang WebKit/Servo/CEF đang focus; trả `true` là dừng sự kiện |
| Handler bubble trên `window` (hardcode) | `app/mod.rs`, khối "global shortcuts" | Ctrl+T/W/L/R, F5, Alt+Left/Right, Ctrl+Alt+V — chỉ nhận được khi sự kiện bubble lên tới window, tức focus ở chrome/thanh địa chỉ. WebView WebKit tự xử lý phím và không nhả các tổ hợp này lên (đã ghi ở `docs/ACCESSIBILITY-SHORTCUTS.md` mục 1.2) |
| Registry `shadow_core::shortcuts`, context `Page` | `ui/viewport.rs::page_shortcut_action` + `input.rs::viewport_shortcut` | Servo/CEF: hỏi registry trước khi forward xuống engine, phím soạn thảo (`is_text_editing`) không bao giờ bị chặn, action chưa implement thì forward cho trang |

Riêng WebKit (`start_webkit`): đã có một `connect_key_press_event` trên
WebView nhưng **chỉ** map find/zoom (`webkit_find_zoom_action`: Ctrl+F/G,
Ctrl+Shift+G, Ctrl+Plus/Minus/0) + Escape đóng find bar. Ctrl+T/W/L/R rơi
vào `Propagation::Proceed` và chết trong WebView — đây là lỗ hổng cần vá.
Ctrl+K thì **đã chạy** khi focus WebKit nhờ capture controller của palette,
không cần thêm gì; registry cố tình không bind Ctrl+K (chỉ có comment ở
`shortcuts.rs` "Ctrl+K belongs to the command palette", binding thật là
Ctrl+Shift+P → `CommandPalette`). Đừng bind Ctrl+K vào registry:
`viewport_shortcut` map `CommandPalette` → `toggle_palette(true)` (chế độ
lệnh `"> "`), trong khi Ctrl+K phải mở palette thường
(`toggle_palette(false)`) — bind vào là sai chế độ và tranh với capture
controller.

## 2. Thiết kế diff đề xuất

Mở rộng **đúng handler sẵn có** trong `start_webkit`, không gắn handler thứ
hai (hai handler cùng widget chạy theo thứ tự connect, dễ Stop/Proceed
chồng nhau). Thứ tự xét phím:

1. **Escape + find bar đang mở** → đóng find bar, `Stop` (giữ nguyên của
   agent X). Escape khi find bar đóng: *không* return ngay nữa mà rơi
   xuống registry → `StopLoading`, khớp Servo/CEF và Chrome. Đánh đổi đã
   biết: Escape của trang (đóng modal của site) bị trình duyệt lấy trước —
   đây là quyết định sẵn của registry, không phải của diff này.
2. **`webkit_find_zoom_action`** (giữ nguyên, xét trước registry) — helper
   này map cả Ctrl+Shift+F → `FindInPage`, thứ registry không bind; xét
   registry trước sẽ làm mất hành vi đó.
3. **Registry context `Page`** cho phần còn lại: Ctrl+T/W/L/R, F5,
   Alt+Left/Right, Ctrl+Tab, Ctrl+1..9, Ctrl+D/H, Alt+D… qua
   `viewport_shortcut(tab_id, action)` — dùng chung dispatch với Servo/CEF,
   đóng đúng tab đang focus. `is_text_editing()` chặn trước: Ctrl+A/C/V/X/
   Z/Y, Ctrl+Left/Right/Home/End, Ctrl+Backspace/Delete luôn `Proceed`
   xuống trang; gõ chữ thường, Tab, Enter cũng `Proceed` (registry trả
   `None`).
4. Action registry có bind nhưng app chưa implement
   (`viewport_shortcut` trả `false`): mặc định `Proceed` cho trang/native
   WebKit (Ctrl+P, Ctrl+U, F11…), **trừ** `ReopenClosedTab` (Ctrl+Shift+T)
   và `CloseWindow` (Ctrl+Shift+W) phải `Stop` nuốt luôn: nếu `Proceed`,
   sự kiện bubble lên handler window hardcode — handler đó không kiểm tra
   Shift nên sẽ biến Ctrl+Shift+T thành NewTab và Ctrl+Shift+W thành
   CloseTab. (Fix gốc là thêm `!shift` vào handler window ở `app/mod.rs`,
   ngoài phạm vi file này; làm xong thì bỏ được ngoại lệ nuốt phím.)
5. `App` đang bị borrow (re-entry đồng bộ): `with_app` trả `None` →
   `Proceed`, sự kiện bubble lên window handler và Ctrl+T/W/L/R vẫn chạy
   theo đường cũ thay vì mất phím — mirror `viewport.rs`.

Giới hạn sẵn có, diff không giải quyết: registry là `chrome_defaults()`
trong `OnceLock` (nhân bản helper của `viewport.rs` vì hàm đó đang
private; dedupe bằng cách cho `page_shortcut_action` thành `pub(crate)`
là việc của patch chạm `viewport.rs`). `App` chưa giữ `ShortcutRegistry`
nên user remap (`apply_overrides`) chưa có chỗ sống — cả ba nhân đều vậy.

## 3. Permission: deny-all, fail-closed (đã đúng, chỉ cần ghi rõ)

`start_webkit` gắn cho **mọi** WebView mới tạo:

```rust
view.connect_permission_request(|_view, request| {
    request.deny();
    true
});
```

- Từ chối **mọi** `WebKitPermissionRequest`, không phân loại, không hỏi
  người dùng, không nhớ theo origin, không có đường `allow()` nào khác
  trong `crates/` (đã grep). Trả `true` = đã xử lý, WebKit không tự quyết.
- Các loại request của webkit2gtk 2.0.2 bị deny gồm: `UserMedia`
  (camera/mic — dù settings bật `enable_media_stream`, `getUserMedia` vẫn
  bị từ chối), `Geolocation`, `Notification`, `DeviceInfo` (liệt kê thiết
  bị media), `PointerLock` (game FPS web không khoá được chuột),
  `MediaKeySystem` (DRM/EME — Netflix/Spotify web có thể không phát),
  `InstallMissingMediaPlugins`. Deny lặng: trang chỉ thấy promise bị
  reject/`denied`, người dùng không thấy thông báo nào.
- Đây là tư thế đúng cho hiện tại (fail-closed, khớp
  `docs/SECURITY-AUDIT-OVERNIGHT.md` mục 1.5/F6) nhưng cần comment trong
  code ghi rõ đánh đổi pointer-lock/DRM ở trên, để sau này thêm UI hỏi
  quyền thì biết mình đang nới cái gì. Diff mục 4 thêm comment đó, không
  đổi hành vi.
- Ngoài permission-request: `javascript_can_open_windows_automatically =
  false`, developer extras tắt, popup (`decide-policy` NewWindowAction +
  `connect_create` trả `None`) chỉ mở tab mới nếu là web URL. Autoplay
  không cần gesture (`media_playback_requires_user_gesture = false`) là
  bề mặt riêng, không thuộc permission handler.
- CEF/Servo: không thấy permission handler tương đương trong `crates/` —
  chưa rõ trang xin camera/mic/geo trên hai nhân đó bị từ chối, tự cho hay
  hỏi (F6 trong security audit). Ngoài phạm vi diff này, đừng suy ra là
  deny-all như WebKit.

## 4. Diff đề xuất (chỉ `webkit_engine.rs`)

```diff
--- a/crates/shadowbrowser/src/ui/app/webkit_engine.rs
+++ b/crates/shadowbrowser/src/ui/app/webkit_engine.rs
@@
 use std::cell::Cell;
 use std::rc::Rc;
+use std::sync::OnceLock;
 use std::time::{Duration, Instant};
@@
 use shadow_core::engine::EngineKind;
 use shadow_core::health::FailureKind;
-use shadow_core::shortcuts::ShortcutAction;
+use shadow_core::shortcuts::{
+    FocusContext, Modifiers, Shortcut, ShortcutAction, ShortcutRegistry,
+};
 use shadow_core::tab::TabId;
@@
 fn webkit_find_zoom_action(...) -> Option<ShortcutAction> {
     ...
 }
+
+/// Browser action bound to this key press while a WebKit page has focus,
+/// via the shared shortcut registry in `Page` context — the same lookup
+/// the Servo/CEF viewport does (`ui/viewport.rs::page_shortcut_action`,
+/// duplicated here because that helper is private to its module).
+/// Text-editing chords are never intercepted, so Ctrl+A/C/V/X/Z and
+/// word-wise caret movement always reach the page. Ctrl+K is absent on
+/// purpose: the palette's capture-phase window controller claims it
+/// before the WebView ever sees the key.
+fn webkit_page_shortcut_action(name: &str, modifiers: Modifiers) -> Option<ShortcutAction> {
+    let shortcut = Shortcut::from_gdk_name(name, modifiers)?;
+    if shortcut.is_text_editing() {
+        return None;
+    }
+    static REGISTRY: OnceLock<ShortcutRegistry> = OnceLock::new();
+    REGISTRY
+        .get_or_init(ShortcutRegistry::chrome_defaults)
+        .lookup(FocusContext::Page, shortcut)
+}
@@
-        // ---- find/zoom shortcuts inside the page ----
+        // ---- browser shortcuts inside the page ----
         // Focus lives in the native WebView, so neither the window
-        // handler nor the Servo/CEF viewport handler sees these keys.
+        // handler nor the Servo/CEF viewport handler sees these keys:
+        // find/zoom first, then the shared registry in `Page` context
+        // (Ctrl+T/W/L/R, F5, Alt+Left, …). Editing chords and unbound
+        // keys proceed to the page untouched. Ctrl+K never reaches
+        // here — the palette's capture-phase controller claims it.
         {
             let weak = self.me.clone();
             view.connect_key_press_event(move |_view, ev| {
                 let state = ev.state();
                 let ctrl = state.contains(gdk::ModifierType::CONTROL_MASK);
                 let alt = state.contains(gdk::ModifierType::MOD1_MASK);
                 let shift = state.contains(gdk::ModifierType::SHIFT_MASK);
+                let meta = state.contains(gdk::ModifierType::SUPER_MASK)
+                    || state.contains(gdk::ModifierType::META_MASK);
                 let name = ev.keyval().name().map(|n| n.to_string()).unwrap_or_default();
                 if name == "Escape" && !ctrl && !alt {
                     // Esc in the page closes an open find bar (and its
-                    // highlight); otherwise the page keeps the key.
+                    // highlight); otherwise it falls through to the
+                    // registry (StopLoading), like Servo/CEF.
                     let handled = with_app(&weak, |app| {
                         if app.find_bar_open_for(tab_id) {
                             app.close_find_bar();
                             true
                         } else {
                             false
                         }
                     })
                     .unwrap_or(false);
-                    return if handled {
-                        glib::Propagation::Stop
-                    } else {
-                        glib::Propagation::Proceed
-                    };
+                    if handled {
+                        return glib::Propagation::Stop;
+                    }
                 }
-                let Some(action) = webkit_find_zoom_action(&name, ctrl, alt, shift) else {
+                let action = webkit_find_zoom_action(&name, ctrl, alt, shift).or_else(|| {
+                    webkit_page_shortcut_action(
+                        &name,
+                        Modifiers::new(ctrl, alt, shift, meta),
+                    )
+                });
+                let Some(action) = action else {
                     return glib::Propagation::Proceed;
                 };
                 // `None` means App was already borrowed (synchronous
                 // signal re-entry): let the key proceed rather than
-                // swallowing it.
+                // swallowing it — it bubbles to the window handler,
+                // which still covers Ctrl+T/W/L/R.
                 match with_app(&weak, |app| app.viewport_shortcut(tab_id, action)) {
                     Some(true) => glib::Propagation::Stop,
+                    // Bound but not implemented yet: normally proceed so
+                    // the page/native WebKit keeps the key (Ctrl+P/U,
+                    // F11). Ctrl+Shift+T/W are the exception — proceeding
+                    // bubbles to the window handler, which ignores Shift
+                    // and would turn them into NewTab/CloseTab.
+                    Some(false)
+                        if matches!(
+                            action,
+                            ShortcutAction::ReopenClosedTab | ShortcutAction::CloseWindow
+                        ) =>
+                    {
+                        glib::Propagation::Stop
+                    }
                     _ => glib::Propagation::Proceed,
                 }
             });
         }
@@
         view.connect_create(|_view, _action| None::<gtk::Widget>);
+        // Deny-all, fail-closed: every permission request (camera/mic,
+        // geolocation, notifications, device enumeration, pointer lock,
+        // DRM/EME, missing-plugin installs) is refused silently — no
+        // prompt, no per-origin memory, no allow path. Sites see a
+        // rejected promise; pointer-lock games and DRM video will not
+        // work until a permission UI exists. Returning `true` marks the
+        // request handled so WebKit never decides on its own. See
+        // docs/WEBKIT-SHORTCUT-PERMISSION.md.
         view.connect_permission_request(|_view, request| {
             request.deny();
             true
         });
@@
     #[test]
     fn webkit_keys_map_find_and_zoom_only_with_ctrl() {
         ...
     }
+
+    #[test]
+    fn webkit_page_shortcuts_use_registry_page_context() {
+        use ShortcutAction as S;
+        let ctrl = Modifiers::CTRL;
+        // The chords that used to die inside the WebView.
+        assert_eq!(webkit_page_shortcut_action("t", ctrl), Some(S::NewTab));
+        assert_eq!(webkit_page_shortcut_action("w", ctrl), Some(S::CloseTab));
+        assert_eq!(webkit_page_shortcut_action("l", ctrl), Some(S::FocusAddress));
+        assert_eq!(webkit_page_shortcut_action("r", ctrl), Some(S::Reload));
+        assert_eq!(
+            webkit_page_shortcut_action("Left", Modifiers::ALT),
+            Some(S::Back)
+        );
+        assert_eq!(
+            webkit_page_shortcut_action("Escape", Modifiers::NONE),
+            Some(S::StopLoading)
+        );
+        // Ctrl+K belongs to the palette capture controller, not here.
+        assert_eq!(webkit_page_shortcut_action("k", ctrl), None);
+        // Editing chords always reach the page.
+        for name in ["a", "c", "v", "x", "z"] {
+            assert_eq!(webkit_page_shortcut_action(name, ctrl), None, "{name}");
+        }
+        assert_eq!(webkit_page_shortcut_action("Left", ctrl), None);
+        // Plain typing is not a shortcut.
+        assert_eq!(webkit_page_shortcut_action("t", Modifiers::NONE), None);
+    }
 }
```

Lưu ý khi áp: `Modifiers::ALT`/`NONE`/`CTRL` là const sẵn trong
`shadow_core::shortcuts`; `with_app` và `ShortcutAction` đã được import
trong file. Không cần sửa `input.rs`/`mod.rs`/`shortcuts.rs`.

## 5. Kiểm chứng

Đã chạy (agent Z, không chạm `webkit_engine.rs`):
`cargo test -p shadow-core shortcuts::` — 11/11 pass (registry defaults,
context, editing chords, GDK name normalization). Chưa chạy
`cargo check -p shadowbrowser` vì file đang được agent khác sửa dở —
agent áp diff chạy:

```sh
cargo test -p shadowbrowser webkit
cargo check -p shadowbrowser
```

Test tay (focus click vào trang WebKit trước mỗi phím): Ctrl+T mở tab mới,
Ctrl+W đóng đúng tab đó, Ctrl+L nhảy thanh địa chỉ (text được chọn),
Ctrl+R/F5 tải lại, Ctrl+K mở palette thường (không có `"> "`),
Ctrl+Shift+P mở palette lệnh, Ctrl+F/G/zoom như cũ, Escape đóng find bar
trước rồi mới dừng tải; trong ô input của trang: gõ chữ, Ctrl+A/C/V/X/Z,
Ctrl+Left vẫn soạn thảo bình thường; Ctrl+Shift+T/W không mở/đóng tab;
trang gọi `getUserMedia`/`geolocation`/`Notification.requestPermission`
bị từ chối ngay, không treo, không popup.
