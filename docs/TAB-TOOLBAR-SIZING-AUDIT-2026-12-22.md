# Audit kích thước tab bar / tab pill / toolbar — đề xuất gọn như Chrome

> Swarm micro 1, 22/12/2026. Chỉ rà + đề xuất, **không sửa code**.
> Nguồn: `crates/shadowbrowser/src/ui/style.rs`, `ui/app/mod.rs`, `ui/app/tabs.rs`,
> đo pixel trên `artifacts/v0412/home-v0412.png` (1280×800, scale 1).
> Quy ước GTK3: chiều cao thật của widget ≈ `min-height + padding dọc + border`
> (min-height là content box), cộng margin khi tính container.

## 1. Hiện trạng đo thật (screenshot v0.4.12)

| Vùng | Đo trên ảnh | CSS danh nghĩa | Lệch |
|---|---|---|---|
| Headerbar (tab strip) | **52px** (y 4–55) | `min-height:40px`, padding dọc 0 (`style.rs:38`) | **+12px không rõ nguồn** |
| Tab active (pill) | **196×46px** (x 12–207, y 10–55) | rộng request 200 (`tabs.rs:134,1190`), `.tab-main` min-height 24 + padding 5+5 = **34px** (`style.rs:95,116`), margin-top 6 | cao **+12px** so với thiết kế 34 |
| Toolbar | **52px** (y 56–107) | padding 4+4 + omnibox cao nhất (xem dưới) | khớp tính toán |
| Omnibox | cao ~44px (y 60–105), rộng 699px ở cửa sổ 1280 | `.addr-entry` min-height 34 + padding 4+4 + border 1+1 = **44** (`style.rs:380`) | — |
| Nút toolbar | hộp ~40px | `.tool-btn` min 32×32 + padding 4 = **40×40**, icon 18 (`style.rs:362`) | — |
| **Tổng chrome (tab+toolbar)** | **104px** | danh nghĩa 40 + 52 = 92 | Chrome desktop ~84–88px |

Kết luận: toolbar phình vì cộng dồn min-height+padding (thiết kế tưởng 34/32
nhưng thật 44/40). Tab strip phình thêm 12px ngoài CSS — tab bị **kéo giãn
dọc** (valign Fill mặc định của con trong `GtkBox`) theo allocation 52px của
headerbar, nên pill cao 46 thay vì 34, chữ/badge nằm giữa khoảng trống thừa.
Đây là nguyên nhân chính cảm giác "tab to, thô" dù số CSS nhìn đã gọn.

Nghi phạm +12px của headerbar (cần verify bằng log allocation/GTK Inspector
trước khi sửa, chưa khẳng định): (a) `tab_scroll` policy ngang Automatic
(`mod.rs:1656`) giữ chỗ scrollbar ngang dù không hiện; (b) natural height của
custom-title/titlebutton theo theme. Cách kiểm chứng rẻ: log
`allocation().height()` của header/tab_scroll/tab_box/tab_root sau show, hoặc
thử `tab_scroll.set_overlay_scrolling(true)` + `tab_root.set_valign(End)` rồi
chụp lại đo y như bảng trên.

## 2. Đề xuất số px (mục tiêu: tổng 84px, tiết kiệm 20px dọc)

Giữ nguyên font (tab 13px, omnibox 14px), icon 18px, bo góc tab 10px trên —
chỉ cắt phần đệm thừa, mọi vùng bấm vẫn ≥28px.

| Hạng mục | Hiện tại (thật) | Đề xuất (thật) | Cách đạt trong GTK CSS/code |
|---|---|---|---|
| Headerbar/tab strip | 52 | **40** | giữ `min-height:40`; diệt +12 (overlay scrolling, valign End cho tab) |
| Tab pill | 196×46 | **200×34**, margin-top 6, flush đáy | `.tab-main` giữ min-height 24 + padding 5+5 (=34) — chỉ cần hết bị stretch |
| Tab close | 28×28 (min 24 + padding 2) | giữ **28×28**, margin-right 6→4 | `style.rs:139` |
| Nút `+` tab mới | hộp 32, margin 6 dọc | **28×28**, margin 6 dọc | `.tab-add` min 28→24 (24+padding 2+2=28) `style.rs:175` |
| Window controls | hộp 32, margin 6 | **28×28**, margin 6 | titlebutton min 28→24 (24+2+2) `style.rs:50` |
| Toolbar | 52 | **44** | padding 4px 8px giữ nguyên |
| Omnibox | 44 | **36** | `.addr-entry` min-height 34→26 (26+4+4+border 2=36), padding ngang 14 giữ |
| Nút toolbar | 40×40 | **32×32** | `.tool-btn` min 32→24 (24+4+4), icon 18 giữ — đúng tỉ lệ Chrome |
| Combo chọn nhân | cao 40 | **32** | `.combo button` min-height 32→24 `style.rs:404` |
| Spacing toolbar/tab | 2px | giữ 2px | `mod.rs:1530,1653,1753` |

Hiệu quả ngang phụ: toolbar có ~11 nút tròn → mỗi nút hẹp đi 8px trả lại
~80–88px cho omnibox (699→~785px ở cửa sổ 1280), bớt cảm giác chật do combo
nhân + sidebar/split/downloads/profile/menu chen nhau.

## 3. Rộng tab: 200px cố định là điểm yếu thứ hai

Hiện tab luôn 200px (`TAB_STRIP_WIDTH`, `tabs.rs:134`) rồi strip cuộn ngang,
`tab_scroll` min-content 140px (`mod.rs:1666`). Chrome co tab theo số lượng
trước khi cuộn. Đề xuất khi chạm vào layout (ngoài patch CSS thuần):

- Rộng tab = `clamp(56, bề rộng strip khả dụng / số tab, 208)`.
- Dưới 72px: ẩn nút close (chỉ tab active giữ close); dưới 56px: chỉ còn
  badge nhân (lợi thế riêng của ShadowBrowser thay favicon).
- Pinned: 40px cố định. Animation enter (`tabs.rs:1402`) đích đến đổi từ
  hằng 200 sang rộng tính được ở trên.

## 4. Vùng liên quan (ngoài tab/toolbar, ghi để khỏi lệch nhịp)

- Bookmark bar: danh nghĩa item 32 + padding bar 7 = **39px** → đề xuất
  **32px** (bar padding 2+2, item min-height 26→22 + padding 3+3 = 28).
- Sidebar tab dọc: row = `.tab-main` min 30 + padding 6+6 = **42px**/row
  (`style.rs:288`) → **36px** (min 26 + padding 5+5); panel 240/rail 56 giữ.
- Statusbar ~23px: Chrome không có — cân nhắc ẩn mặc định, hiện khi hover
  link như Chrome, trả thêm ~23px cho trang. (Quyết định sản phẩm, không
  nằm trong patch sizing.)

## 5. Thứ tự patch gợi ý (nhỏ, đo lại bằng screenshot sau mỗi bước)

1. **Chẩn đoán +12px headerbar** (log allocation) rồi fix stretch/scrollbar —
   tab về 34px, strip về 40px. Không đổi số CSS nào khác.
2. **CSS thuần toolbar**: addr-entry 26, tool-btn/combo min 24, tab-add/
   titlebutton min 24 → toolbar 44px. Chụp 1280×800 đo lại: đích tab strip
   40 + toolbar 44 = **84px**, omnibox cao 36.
3. Bookmark bar 32 + sidebar row 36 (CSS thuần, cùng đợt 2 được).
4. Rộng tab co giãn (chạm `tabs.rs`) — patch riêng, test nhiều tab/pinned/
   animation enter-close.
