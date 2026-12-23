# ShadowBrowser — Thiết kế theme sáng/tối (Chrome light/dark)

> Trạng thái: **đề xuất, chưa nạp vào code.** CSS đi kèm: [`theme-proposal.css`](theme-proposal.css).
> File này viết để tránh xung đột với agent V (vertical tabs) đang sửa
> `crates/shadowbrowser/src/ui/style.rs` — không dòng code nào bị đụng.

## 1. Hiện trạng (đã rà 22/12/2026)

- GTK3, một stylesheet dark hard-code hex trong `style.rs` (`pub const CSS`, 531 dòng),
  nạp 1 lần ở `ui/mod.rs` với `STYLE_PROVIDER_PRIORITY_APPLICATION`.
- Hai sheet dark phụ, cũng hard-code hex:
  `PALETTE_CSS` trong `ui/app/palette_ui.rs` (priority **+10**, nạp lười khi mở palette),
  `LOCAL_CSS` (`sbset-*`) trong `ui/dialogs/settings.rs` (priority **+1**, chỉ khi modal mở).
- Chưa có bất kỳ xử lý theme/`gtk-enable-animations`/`prefer-dark` nào trong `crates/shadowbrowser/src/`.
- Motion hiện tại đã đúng chuẩn: transition 120–180ms chỉ paint, `:active` 0ms;
  toast dùng `GtkRevealer` 160ms (`ui/app/mod.rs:511-512`).

## 2. Quyết định cốt lõi

**Phase 1 — light là một override sheet cộng thêm, dark không sửa một byte.**
`theme-proposal.css` ghi đè *chỉ thuộc tính màu* cho mọi selector có màu của cả 3 sheet
(style + palette + settings + class sidebar của agent V). Kiểm chứng bằng script:
151 selector dark, 11 selector không cần override vì chỉ `transparent`/inherit/transition
(`.tabbar`, `.tab-scroll`, `.tab`, `menuitem`, `.pill`, `.link-row`, scrollbar trough…).

- Bật Light: nạp sheet ở priority `APPLICATION + 20` (trên palette +10) bằng một
  `CssProvider` riêng giữ trong `App`. Về Dark: `remove_provider_for_screen`. Tức thì, không restart.
- **Không dùng class `.theme-light` trên window**: popover/menu/tooltip/dialog là toplevel
  riêng, class không lan tới → menu sẽ vẫn tối. Provider theo screen thì phủ tất cả.
- **Không dùng CSS variable `var(--x)`**: GTK3 không hỗ trợ custom property
  (đó là GTK4). Cơ chế biến của GTK3 là `@define-color` + `@tên` — để dành phase 2 (§6).
- Layout/radius/padding/transition không đổi giữa hai theme → không reflow, không vỡ
  cảm giác Chrome hiện tại; dark mặc định giữ nguyên pixel.

**Phase 2 (sau, khi hết đợt song song):** refactor 3 sheet sang `@define-color sb-*`
với giá trị dark = hex hiện tại, light = bảng §3; đổi theme = `load_from_data` lại
cùng provider với block token khác. Đẹp hơn nhưng đụng mọi dòng → không làm lúc này.

## 3. Bảng màu (token → dark hiện tại → light đề xuất)

Light bám Chrome light: frame xám `#dee1e6`, toolbar trắng, omnibox `#f0f4f9`.

| Token | Dark (hiện tại) | Light (đề xuất) | Dùng ở |
|---|---|---|---|
| frame / tab-strip | `#131722` | `#dee1e6` | headerbar, statusbar |
| surface / toolbar / tab active | `#242b3b` | `#ffffff` | toolbar, `.tab.active`, card, popover |
| page bg | `#0d1017` | `#ffffff` | window, home |
| omnibox | `#171c28` | `#f0f4f9` (focus `#ffffff`) | `.addr-entry`, `.home-search` |
| text | `#e8eaed` | `#1f1f1f` | chữ chính |
| text-2 | `#c4c9d1` | `#444746` | tab thường, tool-btn |
| text-3 / placeholder | `#8b94a7` | `#5f6368` | placeholder, muted |
| accent | `#8ab4f8` | `#0b57d0` | caret, focus ring, link, loading |
| hover / active | `rgba(255,255,255,.06–.09/.10–.16)` | `rgba(0,0,0,.05–.08/.09–.16)` | mọi nút |
| hairline | `rgba(255,255,255,.05–.10)` | `rgba(0,0,0,.08–.12)` | border |
| shadow | `rgba(0,0,0,.30–.50)` | `rgba(60,64,67,.25–.40)` | popover, card, toast |
| toast/tooltip | `#2a3040` | `#303134` (giữ tối như Chrome) | `.toast`, tooltip |
| badge/pill | nền đậm + chữ sáng | nền pastel + chữ đậm cùng họ | servo `#e6f4ea/#137333`, webkit `#e1f5fe/#00639b`, cef `#f3e8fd/#681da8`, asleep `#fef7e0/#7a4a00`, error `#fce8e6/#b3261e` |
| primary btn | `#3f6fe0` | `#0b57d0` (hover `#0842a0`) | `.btn-primary`, checkbox, switch |

Contrast light (đo bằng công thức WCAG, script 22/12): text/trắng **16.5:1**,
text-2/trắng 9.4:1, placeholder/omnibox 5.5:1, accent/trắng 6.4:1,
tab thường/frame 7.2:1, badge thấp nhất 5.2:1 (servo) — tất cả ≥ 4.5:1 cho chữ nhỏ.
Nút disabled `#bdc1c6` cố ý mờ (WCAG miễn trừ trạng thái disabled, giống Chrome).

## 4. Tôn trọng `gtk-enable-animations`

GTK3 **không có** `@media (prefers-reduced-motion)` và không tự tắt CSS transition
theo setting này một cách đáng tin — phải đọc setting trong code:

```rust
// ui/mod.rs hoặc App::build_ui — phác thảo, chưa code
let settings = gtk::Settings::default().expect("GtkSettings");
let apply_motion = |s: &gtk::Settings| {
    let on = s.property::<bool>("gtk-enable-animations");
    // on=false → nạp NO-MOTION sheet (cuối theme-proposal.css) ở priority +30
    // on=true  → remove provider đó
    // đồng thời: toast_revealer.set_transition_duration(if on {160} else {0})
};
apply_motion(&settings);
settings.connect_notify_local(Some("gtk-enable-animations"),
    move |s, _| apply_motion(s));
```

- NO-MOTION sheet chỉ một rule: `* { transition-duration: 0ms; transition-delay: 0ms; }`
  — phủ cả palette/settings vì priority +30 cao nhất. `:active` vốn 0ms nên bấm không đổi cảm giác.
- Animation **ngoài CSS** phải tắt tay theo cùng cờ: toast revealer 160ms (đã nêu),
  và bất kỳ revealer/spinner nào thêm sau (sidebar collapse của agent V nếu có).
- Tôn trọng cả hai chiều: user bật lại animation trong GNOME Settings thì app theo ngay
  qua `notify`, không cần restart.

## 5. Chọn theme: pref + phát hiện hệ thống

- Pref mới trong settings: `theme: System | Light | Dark`. **Đề xuất mặc định `Dark`**
  cho bản đầu (user hiện tại đang quen dark, không tự lật sáng khi update);
  cân nhắc đổi mặc định `System` sau khi light đã qua QA. ← cần PhiShadow chốt.
- `System` phát hiện theo thứ tự:
  1. XDG portal `org.freedesktop.portal.Settings` → `org.freedesktop.appearance`
     `color-scheme` (1 = dark, 2 = light, 0 = không rõ) — đúng chuẩn GNOME/KDE,
     nghe `SettingChanged` để đổi live. (Cần zbus/ashpd — kiểm tra dependency sẵn có trước khi thêm.)
  2. Fallback không portal: `gtk-theme-name` kết thúc `-dark`/`-Dark` → Dark, còn lại Light;
     nghe `notify::gtk-theme-name`.
- Đặt luôn `gtk-application-prefer-dark-theme` theo theme đang áp để widget GTK gốc
  (file chooser, menu hệ thống) khớp màu chrome.
- Ngoài phạm vi phase 1: `prefers-color-scheme` cho **nội dung web** trong Servo/WebKit/CEF
  và trang nội bộ dạng HTML nếu có — chrome GTK sáng mà web vẫn theo hệ thống là chấp nhận
  được (Chrome cũng tách hai lớp này), ghi nhận làm follow-up riêng từng engine.

## 6. Việc còn lại để nạp thật (khi hết xung đột style.rs)

1. Đưa nội dung `theme-proposal.css` thành `pub const CSS_LIGHT` trong `style.rs`
   (+ `CSS_NO_MOTION`), provider light giữ trong `App`, hàm `apply_theme()`.
2. Pref `theme` trong shadow-core settings + hàng chọn trong dialog Cài đặt + mục menu.
3. Cờ animations theo §4. Env override cho QA: `SHADOW_THEME=light|dark` (chỉ debug).
4. Agent V: CSS dark cho `.sidebar-section/.sidebar-group/.sidebar-row` xong thì
   đối chiếu 5 rule sidebar trong sheet light (đã viết theo tên class trong `chrome.rs:596-632`).
5. Phase 2 `@define-color` chỉ làm khi có đợt refactor riêng, kèm screenshot diff dark
   trước/sau phải giống hệt.

## 7. QA / screenshot (chưa chạy — không sửa code nên chưa chụp được)

Chưa chụp screenshot light vì sheet chưa được nạp bởi code nào; chụp lúc này sẽ là
ảnh dark cũ, không có giá trị. Khi nạp thật, checklist chụp tối thiểu (cả 2 theme):
home/NTP, tab strip nhiều tab + badge đủ 6 loại, omnibox focus, menu popover,
command palette, dialog Cài đặt, toast, error page, sidebar dọc (nếu V xong),
và một vòng `gtk-enable-animations=false` (hover đổi màu tức thì, toast không trượt).
Tiêu chí đạt: dark giống hệt bản hiện tại; light không còn mảng tối sót
(đặc biệt popover/menu/dialog — chỗ class-based hay sót), chữ ≥ 4.5:1.

Lưu ý kiểm chứng CSS: máy này không có PyGObject nên chưa parse thử bằng
`Gtk.CssProvider` thật; sheet chỉ dùng cú pháp GTK3 đã có trong 3 sheet hiện tại
(hex/rgba/box-shadow/border) nên rủi ro thấp, nhưng bước nạp thật phải log lỗi
`load_from_data` thay vì `let _ =` như palette/settings đang làm.
