#!/usr/bin/env python3
"""Mô hình đường IME Telex -> Servo (prototype riêng, không phải code app).

Mục đích: chứng minh bằng số/sequence, trước khi sửa code chính, rằng
  1. đường hiện tại (DrawingArea key_press -> to_unicode từng ký tự,
     không IMContext) biến Telex thành chữ thô trong trang;
  2. nối GtkIMMulticontext (commit/preedit/delete_surrounding) map sạch
     sang KeyInput::Text/Special sẵn có, giữ nguyên thứ tự trong một
     batch key_buf của servo_worker;
  3. ngân sách độ trễ phím -> chữ hiện trên trang ở đường WebDriver
     screenshot hiện tại, với số đo PC trong docs/SERVO-LAG-2026-12-22.md.

Đây là mô hình callback của bộ gõ (vietnamesekey/Fcitx5), KHÔNG phải
bộ gõ Telex: chuỗi preedit/commit dưới đây là ví dụ callback điển hình,
engine thật có thể chia cụm khác. Chạy: python3 ime_latency_model.py
"""

from dataclasses import dataclass, field


# ---------- 1. Đường hiện tại: raw keyval -> từng ký tự ----------
def current_path(raw_keys: list[str]) -> str:
    """viewport.rs:406-415: to_unicode() từng phím, KeyInput::Text(1 ký tự).

    Không IMContext nên bộ gõ không có cửa compose: phím Telex đi thẳng
    vào trang. (Nếu Fcitx5 rơi vào fallback virtual-keyboard thì phím
    tổng hợp Backspace+unicode có thể tới được — cần test tay trên PC,
    xem doc mục 2.)
    """
    return "".join(raw_keys)


# ---------- 2. Đường đề xuất: IM callback -> ServoCmd ----------
@dataclass
class ImEvent:
    kind: str            # preedit | commit | delete_surrounding | key
    text: str = ""
    n_chars: int = 0     # cho delete_surrounding (âm = trước caret)


@dataclass
class Mapped:
    cmds: list[str] = field(default_factory=list)      # ServoCmd theo thứ tự
    local_preedit: str = ""                            # overlay vẽ ngay tại shell


def proposed_path(events: list[ImEvent]) -> Mapped:
    """Map callback IM sang đúng enum sẵn có của app.

    commit            -> KeyInput::Text(commit)   (Text đã nhận String nhiều ký tự,
                                                   input.rs:1024, worker tách char
                                                   vào cùng key_buf)
    delete_surrounding-> n x KeyInput::Special("Backspace")
    preedit           -> KHÔNG gửi Servo; shell vẽ overlay ngay (<1 frame GTK)
    key (không bị IM nuốt) -> đường phím thường hiện tại
    Thứ tự FIFO: mpsc 1 worker + flush_keys cuối mỗi drain
    (servo_worker.rs:653) nên delete rồi commit trong cùng drain nằm
    cùng một POST /actions, không có screenshot chen giữa -> không nháy.
    """
    out = Mapped()
    for e in events:
        if e.kind == "commit" and e.text:
            out.cmds.append(f'Text("{e.text}")')
            out.local_preedit = ""
        elif e.kind == "delete_surrounding" and e.n_chars:
            out.cmds += ['Special("Backspace")'] * abs(e.n_chars)
        elif e.kind == "preedit":
            out.local_preedit = e.text
        elif e.kind == "key":
            out.cmds.append(f'Text("{e.text}")')
    return out


def apply_cmds_to_page(cmds: list[str], page: str = "") -> str:
    """Giả lập ô nhập trong trang nhận các ServoCmd trên."""
    for c in cmds:
        if c.startswith('Text("'):
            page += c[len('Text("'):-2]
        elif c == 'Special("Backspace")':
            page = page[:-1]
    return page


# Ví dụ callback khi gõ "tiếng" (tieengs) ở 2 chế độ bộ gõ hay gặp.
PREEDIT_MODE = [  # compose trong preedit, commit một cụm khi xong từ
    ImEvent("preedit", "t"), ImEvent("preedit", "ti"),
    ImEvent("preedit", "tiê"), ImEvent("preedit", "tiế"),
    ImEvent("preedit", "tiến"), ImEvent("commit", "tiếng"),
]
SURROUNDING_MODE = [  # commit từng chữ, sửa dấu bằng delete+commit lại
    ImEvent("commit", "t"), ImEvent("commit", "i"), ImEvent("commit", "e"),
    ImEvent("delete_surrounding", n_chars=-1), ImEvent("commit", "ê"),
    ImEvent("delete_surrounding", n_chars=-1), ImEvent("commit", "ế"),
    ImEvent("commit", "n"), ImEvent("commit", "g"),
]


# ---------- 3. Ngân sách độ trễ phím -> chữ hiện ----------
@dataclass
class Latency:
    actions_rtt_ms: float     # POST /actions (research doc: click ~24ms)
    shot_ms: float            # screenshot_png: PC 50-80 @1280x800, 125-140 @1080p
    png_decode_ms: float = 8  # GTK decode+repaint, ước lượng
    shot_in_flight: bool = False  # phím tới lúc worker đang chụp frame trước

    def key_to_visible_ms(self) -> tuple[float, float]:
        """(trường hợp trang đang yên, trường hợp xấu nhất xếp sau screenshot).

        Worker đơn luồng: phím chờ screenshot đang bay (tới shot_ms),
        rồi urgent shot bị pacing urgent_shot_gap=clamp(shot_cost,33,120)ms
        tính từ lúc shot trước BẮT ĐẦU (servo_worker.rs:713-721,851-853).
        """
        idle = self.actions_rtt_ms + self.shot_ms + self.png_decode_ms
        gap = min(max(self.shot_ms, 33), 120)
        worst = self.shot_ms + self.actions_rtt_ms + max(gap - self.shot_ms, 0) \
            + self.shot_ms + self.png_decode_ms
        return idle, worst


def main() -> None:
    # 1) Hiện tại: Telex thô lọt vào trang
    raw = current_path(list("tieengs Vieetj"))
    assert raw == "tieengs Vieetj", raw
    print(f"[hiện tại]  gõ Telex 'tieengs Vieetj' -> trang nhận: {raw!r}  (sai dấu)")

    # 2) Đề xuất: cả 2 chế độ đều ra đúng chữ, preedit không tốn round-trip
    for name, events in [("preedit", PREEDIT_MODE), ("surrounding", SURROUNDING_MODE)]:
        m = proposed_path(events)
        page = apply_cmds_to_page(m.cmds)
        assert page == "tiếng", (name, page, m.cmds)
        print(f"[đề xuất:{name:11s}] cmds={m.cmds} -> trang: {page!r}")

    # Backspace khi đang preedit: IM tự sửa preedit, trang không bị đụng
    m = proposed_path([ImEvent("preedit", "tiế"), ImEvent("preedit", "tiê")])
    assert m.cmds == [] and m.local_preedit == "tiê"
    print("[đề xuất]   Backspace trong preedit: 0 cmd gửi Servo, overlay tự sửa")

    # 3) Độ trễ với số đo PC (SERVO-LAG-2026-12-22.md mục 2)
    for label, shot in [("1280x800", 65), ("1920x1080", 132)]:
        idle, worst = Latency(actions_rtt_ms=24, shot_ms=shot).key_to_visible_ms()
        print(f"[latency {label}] phím->chữ hiện: yên ~{idle:.0f}ms, "
              f"xếp sau screenshot ~{worst:.0f}ms "
              f"(preedit overlay tại shell: <16ms cảm nhận)")
        assert idle < worst
    print("OK: mọi assert pass")


if __name__ == "__main__":
    main()
