# ShadowBrowser — Outline trắng–đen (bộ B, mặc định) + spec glass (bộ C)

> Gu PhiShadow chốt 15:09 22/12/2026: đẹp gọn như outline tối giản 2 màu
> trắng đen, **bộ B là phong cách chủ đạo/mặc định**, vẫn giữ A/C để chọn.
> File này là spec cho coordinator áp vào `crates/shadowbrowser/src/ui/style.rs`
> (agent viết spec không sửa `style.rs`). Phần trang chủ đã áp sẵn trong
> `ui/home.rs` (`ensure_home_css`, provider `APPLICATION + 5`, scoped
> `.home`/`.error-box`) theo đúng bảng màu §2.

## 1. Nguyên tắc bộ B

1. **Hai màu + xám trung tính.** Mọi hex phải có R = G = B (`#101010`,
   `#f5f5f5`…), hoặc trắng/đen alpha. Không xanh xám kiểu `#202124`/`#e8eaed`
   nữa — nhìn cạnh nhau là thấy lệch tông.
2. **Outline, không fill màu.** Bề mặt phân biệt bằng viền mảnh trắng alpha
   thấp (hairline) + chênh lệch độ sáng nhỏ, không bằng mảng màu. Nút thường
   trong suốt; hover = trắng 6%, active = trắng 12%.
3. **Trạng thái bằng cường độ + chữ, không bằng hue.** "Sẵn sàng" = viền
   trắng rõ; "chưa có/lỗi cần chú ý" = đảo ngược (nền trắng, chữ đen);
   tab active = sáng hơn + chữ trắng; disabled = xám đậm. Nhãn chữ luôn
   mang nghĩa, màu không bao giờ là tín hiệu duy nhất.
4. **Một ngoại lệ màu chức năng duy nhất: đỏ trầm** (§3). Ngoài ra không
   xanh lá/xanh dương/vàng/tím ở bất cứ đâu trong chrome.
5. Motion giữ nguyên luật hiện tại của `style.rs`: transition 60–80ms chỉ
   paint (background/color/border), `:active` 0ms, không animate box-shadow.

## 2. Bảng màu bộ B (chính xác)

| Token | Giá trị | Dùng ở |
|---|---|---|
| `bg-page` | `#101010` | window, trang chủ/NTP, error/asleep |
| `bg-frame` | `#141414` | headerbar (tab strip), statusbar, sidebar |
| `bg-toolbar` | `#1e1e1e` | toolbar, tab active (gộp liền toolbar), bookmark bar |
| `bg-raised` | `#1c1c1c` | popover, menu, tooltip, toast |
| `bg-card` | `#161616` | card dashboard, list-frame, error-code |
| `bg-inset` | `#121212` | omnibox/addr-entry, combo button, entry (lõm xuống) |
| `bg-inset-hover` | `#1a1a1a` | omnibox hover |
| `bg-search-home` | `#1a1a1a` (hover `#202020`, focus `#141414`) | search pill NTP |
| `text` | `#f5f5f5` | chữ chính, wordmark, tab active, icon active |
| `text-2` | `#bdbdbd` | tab thường, tool-btn, menu-item, hero-sub |
| `text-3` | `#8a8a8a` | placeholder, muted, kicker, shortcut-sub |
| `text-disabled` | `#5c5c5c` | disabled (miễn trừ contrast như Chrome) |
| `hairline` | `rgba(255,255,255,0.08)` | border card/popover/menu, separator |
| `hairline-strong` | `rgba(255,255,255,0.16)` | border omnibox nghỉ, badge, icon disc |
| `hairline-focus` | `rgba(255,255,255,0.50)` | border omnibox/entry khi focus |
| `hover` | `rgba(255,255,255,0.06)` | mọi nút/menu-item/tab thường |
| `active` | `rgba(255,255,255,0.12)` | `:active` mọi nút |
| `selected` | `rgba(255,255,255,0.14)` | tab/row được chọn trong sidebar, menu checked |
| `focus-ring` | `0 0 0 2px rgba(255,255,255,0.40)` | `button:focus`, shortcut-tile:focus |
| `selection` | `rgba(255,255,255,0.28)`, chữ `#ffffff` | text selection mọi entry |
| `caret` | `#ffffff` | omnibox, home-search, entry |
| `primary` | nền `#f5f5f5`, chữ `#111111`; hover `#ffffff`; active `#d9d9d9` | `.btn-primary`, checkbox checked, switch on |
| `ghost-border` | `rgba(255,255,255,0.22)` (hover `0.38`) | `.btn-ghost` |
| `shadow-pop` | `0 10px 28px rgba(0,0,0,0.55)` | popover/menu |
| `scrollbar` | slider `rgba(255,255,255,0.18)` → hover `0.32` → active `0.45` | giữ nguyên alpha hiện tại |
| `danger` (ngoại lệ §3) | chữ `#e06666`; nền close-hover `#b3261e`, active `#8c1d18` | chỉ 4 chỗ ở §3 |

Contrast trên `bg-page #101010`: `text` ≈ 17:1, `text-2` ≈ 10:1,
`text-3` ≈ 5.9:1 — đều qua WCAG AA cho chữ nhỏ. Pill đảo ngược
`#111111` trên `#f5f5f5` ≈ 16:1.

Phân tầng độ sáng để mắt đọc được cấu trúc mà không cần màu:
frame `#141414` (tối) → toolbar/tab-active `#1e1e1e` (sáng hơn, gộp liền)
→ omnibox `#121212` lõm xuống trong toolbar với viền `0.16` → popover
`#1c1c1c` nổi lên bằng shadow đen + hairline. Tab thường trong suốt,
chữ `text-2`; hover trắng 6%.

## 3. Màu chức năng: giữ tối thiểu — đúng một hue đỏ trầm

| Chỗ | Hiện tại | Bộ B | Lý do |
|---|---|---|---|
| Sao dấu trang `.tool-btn.starred` | vàng `#ffd166` | **bỏ vàng**: ★ trắng `#f5f5f5` đặc; chưa sao ☆ `text-2` | Hình sao đặc/rỗng đã mang trạng thái; vàng là accent thừa |
| Khóa HTTPS | (xanh nếu có) | **bỏ xanh**: khóa `text-2`/trắng | HTTPS là trạng thái bình thường, không cần màu "tốt" |
| Cảnh báo không an toàn / nguy hiểm | — | **giữ đỏ** `#e06666` | An toàn: người dùng phải thấy ngay, đây là ngoại lệ đáng giá |
| Nút đóng cửa sổ hover | đỏ `#b3261e` | **giữ nguyên** | Quy ước hệ điều hành, ai cũng quen |
| `.tool-btn.danger`, `.btn-danger`, `.danger-text` | hồng/đỏ | **giữ** nhưng trầm hoá `#e06666` | Hành động phá huỷ |
| Badge lỗi tab `.tab-badge.error` | nền hồng `#4a1f2c` | nền trong suốt, viền `rgba(224,102,102,0.55)`, chữ `#e06666` | Lỗi thật, nhưng outline chứ không mảng màu |
| Badge nhân servo/webkit/cef | xanh lá/xanh dương/tím | **bỏ hết**: một kiểu outline xám, phân biệt bằng chữ badge | Ba hue này là nguồn "lạc tông" lớn nhất trên tab strip + dashboard |
| Badge asleep / keep-awake / pinned | vàng | **bỏ vàng**: xám outline; keep-awake/pinned = thanh inset trắng + glyph | Trạng thái phụ, chữ/glyph đủ |
| Pill ok/missing/weight/soft (dashboard) | xanh lá/hồng/xanh dương | ok = viền trắng `0.30` chữ trắng; missing = **đảo ngược** nền trắng chữ đen; weight/soft = outline xám | Đã áp trong `home.rs` |
| Card ok/missing | viền xanh lá/hồng | ok = hairline thường; missing = viền trắng `0.30` | Đã áp trong `home.rs` |
| `.btn-primary`, checkbox, loading-bar, caret, focus ring, selection, brand-btn | xanh dương `#3f6fe0`/`#8ab4f8` | trắng/đen theo §2 (primary đảo ngược) | Accent xanh là thứ phá gu trắng–đen rõ nhất |
| Nhóm tab sidebar (`.sidebar-group.blue/red/…`) | 8 màu | **giữ** — chỉ thanh inset 3px | Đây là màu người dùng tự gán cho nhóm của họ (dữ liệu, như favicon), không phải theme; xoá là mất thông tin họ đặt |
| Favicon, nội dung web, ảnh | — | không đụng | Ngoài chrome |

Trang chủ/error/asleep trong `home.rs` còn **chặt hơn**: không dùng cả đỏ —
⚠/tiêu đề lỗi trắng, "CHƯA CÓ" đảo ngược trắng–đen. Đỏ chỉ sống ở chrome
(close/danger/insecure/error-badge) nơi nó là tín hiệu an toàn.

## 4. CSS bộ B cho `style.rs` (`.icon-theme-outline`)

Cách nạp đề xuất (quan trọng, tránh bẫy popover):

- **B là mặc định → ghi thẳng giá trị §2 vào stylesheet gốc của `style.rs`**
  (thay hex cũ), không cần provider riêng, không cần class. A/C là provider
  override nạp ở priority `APPLICATION + 8` — trên sheet home `+5` (để A/C
  thắng được override trắng–đen của trang chủ) và dưới palette `+10`.
- Nếu coordinator vẫn muốn B qua class `.icon-theme-outline` trên window:
  class **không lan tới popover/menu/tooltip** (toplevel riêng), nên block
  dưới có kèm phần "toplevel companion" không scoped — hai phần phải đi
  cùng một provider sheet, bật/tắt cùng lúc.

```css
/* ===== Bộ B: outline trắng–đen (mặc định) ===== */
.icon-theme-outline window,
.icon-theme-outline .home-scroll,
.icon-theme-outline .home-scroll viewport { background-color: #101010; color: #f5f5f5; }
.icon-theme-outline headerbar { background-color: #141414; background-image: none; box-shadow: none; }
.icon-theme-outline headerbar .title { color: #f5f5f5; }
.icon-theme-outline headerbar button.titlebutton { color: #bdbdbd; }
.icon-theme-outline headerbar button.titlebutton:hover { background-color: rgba(255,255,255,0.09); color: #ffffff; }
.icon-theme-outline headerbar button.titlebutton:active { background-color: rgba(255,255,255,0.16); }
.icon-theme-outline headerbar button.titlebutton.close:hover { background-color: #b3261e; color: #ffffff; }
.icon-theme-outline headerbar button.titlebutton.close:active { background-color: #8c1d18; }
.icon-theme-outline .brand-btn { color: #f5f5f5; }

/* Tab strip */
.icon-theme-outline .tab { background-color: transparent; color: #bdbdbd; }
.icon-theme-outline .tab:hover { background-color: rgba(255,255,255,0.06); }
.icon-theme-outline .tab.active { background-color: #1e1e1e; color: #f5f5f5; box-shadow: inset 0 0 0 1px rgba(255,255,255,0.08); }
.icon-theme-outline .tab-main { color: #bdbdbd; }
.icon-theme-outline .tab.active .tab-main,
.icon-theme-outline .tab-main.active { color: #f5f5f5; }
.icon-theme-outline .tab-title { color: inherit; }
.icon-theme-outline .tab-close { color: #8a8a8a; }
.icon-theme-outline .tab-close:hover { background-color: rgba(255,255,255,0.14); color: #ffffff; }
.icon-theme-outline .tab-close:active { background-color: rgba(255,255,255,0.22); }
.icon-theme-outline .tab-add { color: #bdbdbd; }
.icon-theme-outline .tab-add:hover { background-color: rgba(255,255,255,0.09); color: #ffffff; }
.icon-theme-outline .tab-add:active { background-color: rgba(255,255,255,0.16); }
/* Badge nhân: một kiểu outline cho mọi nhân, chữ badge mang danh tính */
.icon-theme-outline .tab-badge { background-color: transparent; color: #bdbdbd; box-shadow: inset 0 0 0 1px rgba(255,255,255,0.16); }
.icon-theme-outline .tab-badge.servo,
.icon-theme-outline .tab-badge.webkit,
.icon-theme-outline .tab-badge.cef,
.icon-theme-outline .tab-badge.asleep { background-color: transparent; color: #bdbdbd; }
.icon-theme-outline .tab-badge.internal { background-color: transparent; color: #8a8a8a; box-shadow: none; }
.icon-theme-outline .tab-badge.error { background-color: transparent; color: #e06666; box-shadow: inset 0 0 0 1px rgba(224,102,102,0.55); }
/* Pinned / keep-awake: thanh trắng thay vàng */
.icon-theme-outline .tab.pinned,
.icon-theme-outline .sidebar-row.keep-awake { box-shadow: inset 0 0 0 1px rgba(255,255,255,0.22); }
.icon-theme-outline .sidebar-row.keep-awake .tab-title { color: #f5f5f5; }
.icon-theme-outline .sidebar-panel { background-color: #141414; border-right: 1px solid rgba(255,255,255,0.06); }
.icon-theme-outline .sidebar-row:hover { background-color: rgba(255,255,255,0.05); }
.icon-theme-outline .sidebar-row.active { background-color: #1e1e1e; box-shadow: inset 0 0 0 1px rgba(255,255,255,0.08), inset 3px 0 0 #f5f5f5; }
.icon-theme-outline .sidebar-add { color: #bdbdbd; }
.icon-theme-outline .sidebar-add:hover { background-color: rgba(255,255,255,0.09); color: #ffffff; }
/* .sidebar-group.* giữ màu người dùng gán — không override (§3) */

/* Toolbar + omnibox */
.icon-theme-outline .toolbar { background-color: #1e1e1e; }
.icon-theme-outline .tool-btn { background-color: transparent; color: #e8e8e8; }
.icon-theme-outline .tool-btn:hover { background-color: rgba(255,255,255,0.09); color: #ffffff; }
.icon-theme-outline .tool-btn:active { background-color: rgba(255,255,255,0.16); }
.icon-theme-outline .tool-btn:disabled { color: #5c5c5c; background-color: transparent; opacity: 0.45; }
.icon-theme-outline .tool-btn.starred { color: #f5f5f5; }        /* ★ trắng, bỏ vàng */
.icon-theme-outline .tool-btn.danger { color: #e06666; }         /* ngoại lệ đỏ */
.icon-theme-outline .addr-entry { background-color: #121212; background-image: none; border: 1px solid rgba(255,255,255,0.16); color: #f5f5f5; caret-color: #ffffff; box-shadow: none; }
.icon-theme-outline .addr-entry:hover { background-color: #1a1a1a; border-color: rgba(255,255,255,0.24); }
.icon-theme-outline .addr-entry:focus { background-color: #101010; border-color: rgba(255,255,255,0.50); box-shadow: 0 0 0 2px rgba(255,255,255,0.10); }
.icon-theme-outline .addr-entry image { color: #8a8a8a; }        /* khóa xám, bỏ xanh */
.icon-theme-outline .addr-entry placeholder { color: #8a8a8a; }
.icon-theme-outline .combo { background-color: transparent; color: #f5f5f5; }
.icon-theme-outline .combo button { background-color: #121212; background-image: none; border: 1px solid rgba(255,255,255,0.16); color: #bdbdbd; box-shadow: none; }
.icon-theme-outline .combo button:hover { background-color: rgba(255,255,255,0.09); color: #ffffff; }
.icon-theme-outline .combo button:active { background-color: rgba(255,255,255,0.16); }
.icon-theme-outline .combo arrow { color: #bdbdbd; }

/* Menu / popover trong cây window (phần toplevel ở block companion) */
.icon-theme-outline .menu-item { background-color: transparent; color: #e8e8e8; }
.icon-theme-outline .menu-item:hover { background-color: rgba(255,255,255,0.08); color: #ffffff; }
.icon-theme-outline .menu-item:active { background-color: rgba(255,255,255,0.14); }
.icon-theme-outline .menu-item:disabled { color: #5c5c5c; }

/* Statusbar, loading, entry, nút, checkbox */
.icon-theme-outline .statusbar { background-color: #141414; border-top: 1px solid rgba(255,255,255,0.06); }
.icon-theme-outline .status-label { color: #bdbdbd; }
.icon-theme-outline .status-right { color: #8a8a8a; }
.icon-theme-outline .loading-bar progress { background-color: #f5f5f5; }
.icon-theme-outline .entry { background-color: #161616; border: 1px solid rgba(255,255,255,0.16); color: #f5f5f5; caret-color: #ffffff; }
.icon-theme-outline .entry:focus { border-color: rgba(255,255,255,0.50); box-shadow: 0 0 0 2px rgba(255,255,255,0.10); }
.icon-theme-outline .entry placeholder { color: #8a8a8a; }
.icon-theme-outline .btn-primary { background-color: #f5f5f5; background-image: none; border: 1px solid #f5f5f5; color: #111111; box-shadow: none; }
.icon-theme-outline .btn-primary:hover { background-color: #ffffff; border-color: #ffffff; box-shadow: none; }
.icon-theme-outline .btn-primary:active { background-color: #d9d9d9; border-color: #d9d9d9; }
.icon-theme-outline .btn-primary:disabled { background-color: #2a2a2a; border-color: #2a2a2a; color: #777777; }
.icon-theme-outline .btn-ghost { background-color: transparent; border: 1px solid rgba(255,255,255,0.22); color: #f0f0f0; box-shadow: none; }
.icon-theme-outline .btn-ghost:hover { background-color: rgba(255,255,255,0.06); border-color: rgba(255,255,255,0.38); }
.icon-theme-outline .btn-ghost:active { background-color: rgba(255,255,255,0.12); }
.icon-theme-outline .btn-danger { color: #e06666; border-color: rgba(224,102,102,0.45); }
.icon-theme-outline .check { color: #f5f5f5; }
.icon-theme-outline .check check { background-color: #121212; border: 1px solid rgba(255,255,255,0.30); color: #111111; }
.icon-theme-outline .check check:checked { background-color: #f5f5f5; border-color: #f5f5f5; }
.icon-theme-outline .dialog-title { color: #f5f5f5; }
.icon-theme-outline .dialog-sub, .icon-theme-outline .field-label { color: #bdbdbd; }
.icon-theme-outline .warn-text, .icon-theme-outline .danger-text { color: #e06666; }
.icon-theme-outline .ok-text { color: #f5f5f5; }
.icon-theme-outline button:focus { box-shadow: 0 0 0 2px rgba(255,255,255,0.40); }
.icon-theme-outline selection { background-color: rgba(255,255,255,0.28); color: #ffffff; }
.icon-theme-outline scrollbar slider { background-color: rgba(255,255,255,0.18); }
.icon-theme-outline scrollbar slider:hover { background-color: rgba(255,255,255,0.32); }
.icon-theme-outline scrollbar slider:active { background-color: rgba(255,255,255,0.45); }

/* --- Toplevel companion (popover/menu/tooltip là cửa sổ riêng,
       class trên window không tới được — nạp cùng provider, không scoped) --- */
popover, menu { background-color: #1c1c1c; border: 1px solid rgba(255,255,255,0.10); color: #e8e8e8; box-shadow: 0 10px 28px rgba(0,0,0,0.55); }
popover .menu-item, popover modelbutton { color: #e8e8e8; }
popover .menu-item:hover, popover modelbutton:hover, menuitem:hover { background-color: rgba(255,255,255,0.08); color: #ffffff; }
popover .menu-item:active, menuitem:active { background-color: rgba(255,255,255,0.14); }
menuitem:disabled, .tab-context-menu menuitem:disabled { color: #5c5c5c; }
popover separator, menu separator { background-color: rgba(255,255,255,0.08); }
.tab-context-menu { background-color: #1c1c1c; border: 1px solid rgba(255,255,255,0.10); }
.tab-context-menu menuitem { color: #e8e8e8; }
.tab-context-menu menuitem:hover { background-color: rgba(255,255,255,0.08); color: #ffffff; }
tooltip { background-color: #242424; border: 1px solid rgba(255,255,255,0.12); color: #f5f5f5; box-shadow: 0 4px 14px rgba(0,0,0,0.50); }
```

Lưu ý khi áp: một số selector gốc có `border: none` (`.tool-btn`,
`.combo button`, `.tab-badge` dùng box-shadow inset làm viền) — block trên
chỉ đổi màu, không đổi padding/radius/layout, nên không reflow. `.combo
button` và `.addr-entry` thêm border 1px: nếu bản gốc đang `border: none`
thì cộng 2px chiều cao — coordinator trừ 1px padding dọc hoặc dùng
`box-shadow: inset 0 0 0 1px …` thay border để giữ nguyên kích thước.

## 5. CSS bộ C — glass tím–cyan (để chọn, không mặc định)

Kính giả lập không blur: GTK3 không có backdrop-filter, blur thật phải
vẽ lại mỗi frame — đắt trên iGPU yếu (luật motion của `style.rs` đã cấm
animate shadow). Thay bằng: nền gradient tím→cyan rất tối + lớp trắng
alpha thấp chồng lên (cảm giác kính), viền sáng tím/cyan alpha, glow
**tĩnh** (box-shadow không transition). Nạp như provider override
`APPLICATION + 8` (§4), class `.icon-theme-glass` + companion toplevel
không scoped trong cùng sheet; tắt C = remove provider, về B nguyên vẹn.

Bảng màu C: nền sâu `#14102a`, gradient `135deg #1b1440 → #0d1b33`,
kính `rgba(255,255,255,0.06)`, viền `rgba(167,139,250,0.35)`, accent
tím `#a78bfa`, accent cyan `#67e8f9`, chữ `#f2f0ff`, chữ phụ `#c4b5fd`
pha xám `#b8b3d9`, placeholder `#8b85b8`, glow
`0 0 14px rgba(103,232,249,0.16)`. Bộ C được giữ màu chức năng đầy đủ
(sao vàng `#ffd166`, badge nhân 3 màu như hiện tại) vì nó là bộ "màu mè"
để chọn — chỉ B mới kỷ luật trắng–đen.

```css
/* ===== Bộ C: glass tím–cyan (provider override, không blur) ===== */
.icon-theme-glass window,
.icon-theme-glass .home-scroll,
.icon-theme-glass .home-scroll viewport {
  background-color: #14102a;
  background-image: linear-gradient(135deg, #1b1440 0%, #14102a 45%, #0d1b33 100%);
  color: #f2f0ff;
}
.icon-theme-glass headerbar {
  background-color: rgba(27,20,64,0.55);
  background-image: linear-gradient(90deg, rgba(124,58,237,0.18), rgba(8,145,178,0.14));
  box-shadow: inset 0 -1px 0 rgba(167,139,250,0.22);
}
.icon-theme-glass headerbar .title { color: #f2f0ff; }
.icon-theme-glass headerbar button.titlebutton { color: #c4b5fd; }
.icon-theme-glass headerbar button.titlebutton:hover { background-color: rgba(167,139,250,0.20); color: #ffffff; }
.icon-theme-glass headerbar button.titlebutton.close:hover { background-color: #b3261e; color: #ffffff; }
.icon-theme-glass .brand-btn { color: #a5f3fc; }
.icon-theme-glass .tab { background-color: transparent; color: #b8b3d9; }
.icon-theme-glass .tab:hover { background-color: rgba(167,139,250,0.14); }
.icon-theme-glass .tab.active {
  background-color: rgba(255,255,255,0.08);
  background-image: linear-gradient(180deg, rgba(255,255,255,0.10), rgba(255,255,255,0.03));
  color: #ffffff;
  box-shadow: inset 0 0 0 1px rgba(103,232,249,0.35), 0 0 14px rgba(103,232,249,0.16);
}
.icon-theme-glass .tab-main { color: #b8b3d9; }
.icon-theme-glass .tab.active .tab-main, .icon-theme-glass .tab-main.active { color: #ffffff; }
.icon-theme-glass .tab-close { color: #8b85b8; }
.icon-theme-glass .tab-close:hover { background-color: rgba(167,139,250,0.25); color: #ffffff; }
.icon-theme-glass .tab-add { color: #c4b5fd; }
.icon-theme-glass .tab-add:hover { background-color: rgba(167,139,250,0.20); color: #ffffff; }
.icon-theme-glass .sidebar-panel { background-color: rgba(20,16,42,0.60); border-right: 1px solid rgba(167,139,250,0.20); }
.icon-theme-glass .sidebar-row:hover { background-color: rgba(167,139,250,0.12); }
.icon-theme-glass .sidebar-row.active { background-color: rgba(255,255,255,0.08); box-shadow: inset 0 0 0 1px rgba(103,232,249,0.35), inset 3px 0 0 #67e8f9; }
.icon-theme-glass .toolbar {
  background-color: rgba(255,255,255,0.05);
  background-image: linear-gradient(90deg, rgba(124,58,237,0.14), rgba(8,145,178,0.10));
  box-shadow: inset 0 -1px 0 rgba(167,139,250,0.18);
}
.icon-theme-glass .tool-btn { background-color: transparent; color: #e6e2ff; }
.icon-theme-glass .tool-btn:hover { background-color: rgba(167,139,250,0.20); color: #ffffff; box-shadow: 0 0 10px rgba(167,139,250,0.25); }
.icon-theme-glass .tool-btn:active { background-color: rgba(103,232,249,0.22); }
.icon-theme-glass .tool-btn:disabled { color: #6d6794; opacity: 0.45; }
.icon-theme-glass .tool-btn.starred { color: #ffd166; }
.icon-theme-glass .tool-btn.danger { color: #fda4af; }
.icon-theme-glass .addr-entry {
  background-color: rgba(13,10,32,0.55);
  background-image: linear-gradient(180deg, rgba(255,255,255,0.06), rgba(255,255,255,0.02));
  border: 1px solid rgba(167,139,250,0.35);
  color: #f2f0ff; caret-color: #67e8f9; box-shadow: none;
}
.icon-theme-glass .addr-entry:hover { border-color: rgba(103,232,249,0.45); }
.icon-theme-glass .addr-entry:focus { background-color: rgba(13,10,32,0.75); border-color: rgba(103,232,249,0.70); box-shadow: 0 0 0 2px rgba(103,232,249,0.18), 0 0 16px rgba(103,232,249,0.20); }
.icon-theme-glass .addr-entry image { color: #a5f3fc; }
.icon-theme-glass .addr-entry placeholder { color: #8b85b8; }
.icon-theme-glass .combo button { background-color: rgba(13,10,32,0.55); background-image: none; border: 1px solid rgba(167,139,250,0.35); color: #c4b5fd; box-shadow: none; }
.icon-theme-glass .combo button:hover { background-color: rgba(167,139,250,0.20); color: #ffffff; }
.icon-theme-glass .combo arrow { color: #c4b5fd; }
.icon-theme-glass .menu-item { background-color: transparent; color: #e6e2ff; }
.icon-theme-glass .menu-item:hover { background-color: rgba(167,139,250,0.18); color: #ffffff; }
.icon-theme-glass .menu-item:active { background-color: rgba(103,232,249,0.22); }
.icon-theme-glass .statusbar { background-color: rgba(20,16,42,0.60); border-top: 1px solid rgba(167,139,250,0.18); }
.icon-theme-glass .status-label { color: #c4b5fd; }
.icon-theme-glass .status-right { color: #8b85b8; }
.icon-theme-glass .loading-bar progress { background-color: #67e8f9; box-shadow: 0 0 8px rgba(103,232,249,0.55); }
.icon-theme-glass .entry { background-color: rgba(13,10,32,0.55); border: 1px solid rgba(167,139,250,0.35); color: #f2f0ff; caret-color: #67e8f9; }
.icon-theme-glass .entry:focus { border-color: rgba(103,232,249,0.70); box-shadow: 0 0 0 2px rgba(103,232,249,0.18); }
.icon-theme-glass .btn-primary { background-color: #7c3aed; background-image: linear-gradient(135deg, #8b5cf6, #0891b2); border: 1px solid rgba(167,139,250,0.55); color: #ffffff; box-shadow: 0 0 14px rgba(124,58,237,0.35); }
.icon-theme-glass .btn-primary:hover { background-image: linear-gradient(135deg, #a78bfa, #06b6d4); box-shadow: 0 0 18px rgba(103,232,249,0.35); }
.icon-theme-glass .btn-ghost { background-color: rgba(255,255,255,0.05); border: 1px solid rgba(167,139,250,0.40); color: #e6e2ff; }
.icon-theme-glass .btn-ghost:hover { background-color: rgba(167,139,250,0.18); border-color: rgba(103,232,249,0.55); }
.icon-theme-glass .check check { background-color: rgba(13,10,32,0.55); border: 1px solid rgba(167,139,250,0.45); color: #ffffff; }
.icon-theme-glass .check check:checked { background-color: #7c3aed; border-color: #a78bfa; }
.icon-theme-glass button:focus { box-shadow: 0 0 0 2px rgba(103,232,249,0.45); }
.icon-theme-glass selection { background-color: rgba(124,58,237,0.55); color: #ffffff; }
.icon-theme-glass scrollbar slider { background-color: rgba(167,139,250,0.35); }
.icon-theme-glass scrollbar slider:hover { background-color: rgba(103,232,249,0.50); }
/* Trang chủ dưới glass (thắng sheet home +5 nhờ provider +8) */
.icon-theme-glass .home, .icon-theme-glass .error-box { background-color: transparent; color: #f2f0ff; }
.icon-theme-glass .home .hero-title, .icon-theme-glass .home .ntp-wordmark { color: #ffffff; }
.icon-theme-glass .home .hero-kicker { color: #a5f3fc; }
.icon-theme-glass .home .hero-sub { color: #c4b5fd; }
.icon-theme-glass .home .home-search { background-color: rgba(13,10,32,0.55); border: 1px solid rgba(167,139,250,0.40); color: #f2f0ff; caret-color: #67e8f9; box-shadow: 0 0 18px rgba(124,58,237,0.22); }
.icon-theme-glass .home .home-search:hover { border-color: rgba(103,232,249,0.50); }
.icon-theme-glass .home .home-search:focus { background-color: rgba(13,10,32,0.75); border-color: rgba(103,232,249,0.75); box-shadow: 0 0 0 2px rgba(103,232,249,0.18), 0 0 20px rgba(103,232,249,0.25); }
.icon-theme-glass .home .shortcut-icon { background-color: rgba(255,255,255,0.07); color: #ffffff; box-shadow: inset 0 0 0 1px rgba(167,139,250,0.40); }
.icon-theme-glass .home .shortcut-tile:hover { background-color: rgba(167,139,250,0.14); }
.icon-theme-glass .home .card { background-color: rgba(255,255,255,0.05); border: 1px solid rgba(167,139,250,0.28); box-shadow: 0 8px 24px rgba(0,0,0,0.35); }
.icon-theme-glass .home .btn-primary { background-color: #7c3aed; background-image: linear-gradient(135deg, #8b5cf6, #0891b2); border-color: rgba(167,139,250,0.55); color: #ffffff; }

/* --- Toplevel companion cho C (không scoped, cùng provider) --- */
popover, menu { background-color: rgba(24,18,52,0.96); background-image: linear-gradient(160deg, rgba(124,58,237,0.22), rgba(8,145,178,0.16)); border: 1px solid rgba(167,139,250,0.40); color: #e6e2ff; box-shadow: 0 12px 32px rgba(0,0,0,0.55), 0 0 18px rgba(124,58,237,0.25); }
popover .menu-item, popover modelbutton { color: #e6e2ff; }
popover .menu-item:hover, popover modelbutton:hover, menuitem:hover { background-color: rgba(167,139,250,0.20); color: #ffffff; }
menuitem:disabled { color: #6d6794; }
popover separator, menu separator { background-color: rgba(167,139,250,0.25); }
.tab-context-menu { background-color: rgba(24,18,52,0.96); border: 1px solid rgba(167,139,250,0.40); }
.tab-context-menu menuitem { color: #e6e2ff; }
.tab-context-menu menuitem:hover { background-color: rgba(167,139,250,0.20); color: #ffffff; }
tooltip { background-color: rgba(24,18,52,0.97); border: 1px solid rgba(103,232,249,0.40); color: #f2f0ff; box-shadow: 0 4px 16px rgba(0,0,0,0.50); }
```

Cảnh báo hiệu năng C: gradient + glow là paint tĩnh, chỉ tốn khi vẽ lại
vùng đó; không thêm `transition: box-shadow` và không đặt gradient lên
vùng cuộn lớn (trang web) — chỉ chrome. Nếu máy yếu giật khi resize,
bỏ `box-shadow` glow của `.tab.active`/`.tool-btn:hover` trước, giữ
gradient + viền là vẫn ra chất kính.

## 6. Đã áp ở đâu / còn lại cho coordinator

- ✅ `ui/home.rs`: block outline B scoped `.home`/`.error-box` trong
  `ensure_home_css()` — wordmark, search pill, shortcut tile/icon, card,
  pill, badge nhân, link-row, btn-primary/ghost, error/asleep. Chức năng,
  shortcut, engine routing không đổi.
- ⏳ `ui/style.rs` (coordinator): áp §4 (ghi giá trị B vào stylesheet gốc
  là đường sạch nhất), nạp A/C ở `APPLICATION + 8`, companion toplevel
  cho từng bộ. Kiểm tra lại selector `.tab.pinned`/`.sidebar-row`/
  `.brand-btn` theo tên class thật lúc merge (agent khác đang sửa song song).
- ⏳ Settings/menu chọn bộ A/B/C + lưu pref: ngoài phạm vi spec này;
  mặc định khi chưa có pref = B.
