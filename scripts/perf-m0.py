#!/usr/bin/env python3
"""ShadowBrowser M0 thước đo độc lập (QA/perf, 22/12/2026).

Đo frame time khi mở/chuyển/kéo tab, scroll, idle CPU/RAM, startup —
baseline v0.4.12 và cổng quyết định M1/M2 trong
docs/KE-HOACH-DAP-KIEN-TRUC-2026-12-22.md mục 6:

  M1 (kéo tab GTK3): >=70fps present, frame p95 <=14,5ms, dropped <2%
                     (interval >20ms), thả đúng 20/20, idle ~0,2% CPU.
  M2 (Servo embed):  >=30fps bền, input->frame p95 <=50ms,
                     CPU <=150% 1 core, RSS <=600MB/tab.

Cách đo frame (không sửa code chính, không cần instrument trong app):
XGetImage chụp vùng màn hình ở nhịp đích 240Hz, mỗi frame băm crc32
(ffmpeg x11grab stream bị thread-queue buffer ~3,4s trên máy này —
đo 22/12/2026 — nên không dùng cho frame-time, chỉ chụp screenshot). Frame trùng hash = màn hình chưa present frame mới;
thời điểm hash đổi = một lần present quan sát được từ ngoài. Từ chuỗi
thời điểm đó tính fps present, interval p50/p95/p99/max, dropped %.
Input latency = thời điểm gửi phím/chuột XTest -> frame đổi đầu tiên sau đó.

GIỚI HẠN (đọc trước khi tin số):
- Xvfb không có compositor/VSync/GPU thật: frame clock GTK chạy theo
  timer fallback, paint là Cairo/software-GL trên CPU máy trợ lý
  (4 core/8GB), KHÁC PC PhiShadow (i3-4350/R7 430/Wayland 75Hz).
  Số ở đây là baseline tương đối cùng môi trường + kiểm chứng harness;
  cổng M1/M2 phán quyết cuối phải đo lại trên PC thật.
- XGetImage poll: thời điểm frame đổi bị lượng tử hoá theo nhịp
  chụp đích 240Hz (~4,2ms); máy tranh CPU thì nhịp thật tụt
  (capture_fps trong results.json) và sàn phân giải thô hơn; interval nhỏ hơn ~4ms không
  phân giải được, p95 sát sàn đo phải hiểu là "<= sàn", không phải số thật.
- Hash đổi chỉ chứng minh pixel vùng crop đổi, không chứng minh
  compositor đã flip lên màn hình thật (Xvfb không có flip).
- CPU đo gồm cả ffmpeg chụp hình chạy cùng máy (báo riêng nếu tách được:
  cây tiến trình app không gồm ffmpeg/Xvfb).

Chạy:
  python3 scripts/perf-m0.py                 # full: startup x3 + webkit + servo
  python3 scripts/perf-m0.py --no-servo      # bỏ phiên Servo
  python3 scripts/perf-m0.py --startup-runs 1 --tabs 12 --out artifacts/perf-m0/manual

Output: <out>/report.md, results.json, screenshot tab bar + full +
drag before/after, log app. Mặc định artifacts/perf-m0/<timestamp>.
Không xoá gì; profile tạm nằm trong <out>/profile-*.
"""
import argparse
import ctypes
import ctypes.util
import json
import os
import platform
import re
import shutil
import signal
import struct
import subprocess
import sys
import threading
import time
import urllib.request
import zlib
from datetime import datetime
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CAPTURE_FPS = 240


# ------------------------------------------------------------------ env
def apply_sysroot_env():
    """Giống scripts/qa.py: WebKitGTK máy trợ lý nằm trong target/sysroot."""
    sysroot = Path(os.environ.get("SHADOW_SYSROOT") or ROOT / "target/sysroot")
    pc_dirs = sorted(sysroot.glob("usr/lib/*/pkgconfig"))
    if not any((d / "webkit2gtk-4.1.pc").is_file() for d in pc_dirs):
        return None
    lib_dirs = [d.parent for d in pc_dirs]
    for var, paths in (("LD_LIBRARY_PATH", lib_dirs),
                       ("PKG_CONFIG_PATH", pc_dirs)):
        cur = [p for p in os.environ.get(var, "").split(":") if p]
        for p in reversed([str(x) for x in paths]):
            if p not in cur:
                cur.insert(0, p)
        os.environ[var] = ":".join(cur)
    for lib in lib_dirs:
        wk = lib / "webkit2gtk-4.1"
        if wk.is_dir():
            os.environ.setdefault("WEBKIT_EXEC_PATH", str(wk))
    egl = sysroot / "usr/share/glvnd/egl_vendor.d"
    if egl.is_dir():
        os.environ.setdefault("__EGL_VENDOR_LIBRARY_DIRS", str(egl))
    os.environ.setdefault("SHADOW_SYSROOT", str(sysroot))
    return sysroot


def app_version():
    try:
        text = (ROOT / "Cargo.toml").read_text()
        m = re.search(r'\[workspace\.package\][^\[]*version\s*=\s*"([^"]+)"',
                      text, re.S)
        return m.group(1) if m else "?"
    except OSError:
        return "?"


# ------------------------------------------------------------------ X11
class X11Driver:
    """XTest driver tối thiểu (ctypes libX11/libXtst, mẫu từ scripts/qa.py,
    thêm wheel + drag + mốc thời gian sự kiện cho đo latency)."""

    @staticmethod
    def _load_lib(name):
        """libXtst trên máy trợ lý nằm trong target/sysroot; LD_LIBRARY_PATH
        set sau khi python đã chạy không tới được dlopen, nên tự tìm."""
        found = ctypes.util.find_library(name)
        candidates = [found] if found else []
        sysroot = Path(os.environ.get("SHADOW_SYSROOT")
                       or ROOT / "target/sysroot")
        candidates += [str(p) for p in sorted(
            sysroot.glob(f"usr/lib/*/lib{name}.so.*"))
            if p.suffix == ".6" or p.name.endswith(".so")]
        candidates.append(f"lib{name}.so.6")
        last_err = None
        for cand in candidates:
            try:
                return ctypes.CDLL(cand)
            except OSError as e:
                last_err = e
        raise last_err

    def __init__(self, display):
        self.display = str(display)
        x11 = self._load_lib("X11")
        xtst = self._load_lib("Xtst")
        self.x11, self.xtst = x11, xtst
        x11.XOpenDisplay.restype = ctypes.c_void_p
        x11.XOpenDisplay.argtypes = [ctypes.c_char_p]
        x11.XDefaultRootWindow.restype = ctypes.c_ulong
        x11.XDefaultRootWindow.argtypes = [ctypes.c_void_p]
        x11.XStringToKeysym.restype = ctypes.c_ulong
        x11.XStringToKeysym.argtypes = [ctypes.c_char_p]
        x11.XKeysymToKeycode.restype = ctypes.c_ubyte
        x11.XKeysymToKeycode.argtypes = [ctypes.c_void_p, ctypes.c_ulong]
        xtst.XTestFakeKeyEvent.argtypes = [ctypes.c_void_p, ctypes.c_uint,
                                           ctypes.c_int, ctypes.c_ulong]
        xtst.XTestFakeMotionEvent.argtypes = [ctypes.c_void_p, ctypes.c_int,
                                              ctypes.c_int, ctypes.c_int,
                                              ctypes.c_ulong]
        xtst.XTestFakeButtonEvent.argtypes = [ctypes.c_void_p, ctypes.c_uint,
                                              ctypes.c_int, ctypes.c_ulong]
        self.dpy = x11.XOpenDisplay(f":{display}".encode())
        if not self.dpy:
            raise RuntimeError(f"XOpenDisplay :{display} failed")
        self._err = ctypes.CFUNCTYPE(ctypes.c_int, ctypes.c_void_p,
                                     ctypes.c_void_p)(lambda d, e: 0)
        x11.XSetErrorHandler(self._err)
        self.root = x11.XDefaultRootWindow(self.dpy)
        self.window = None

    def close(self):
        if getattr(self, "dpy", None):
            self.x11.XCloseDisplay(ctypes.c_void_p(self.dpy))
            self.dpy = None

    def _geometry(self, win):
        buf = ctypes.create_string_buffer(256)
        if not self.x11.XGetWindowAttributes(ctypes.c_void_p(self.dpy),
                                             ctypes.c_ulong(win), buf):
            return None
        x, y, w, h = struct.unpack_from("<4i", buf.raw, 0)
        map_state = struct.unpack_from("<i", buf.raw, 92)[0]
        return x, y, w, h, map_state

    def find_window(self, min_w=400, min_h=300):
        root_ret, parent_ret = ctypes.c_ulong(), ctypes.c_ulong()
        children = ctypes.POINTER(ctypes.c_ulong)()
        n = ctypes.c_uint()
        ok = self.x11.XQueryTree(ctypes.c_void_p(self.dpy),
                                 ctypes.c_ulong(self.root),
                                 ctypes.byref(root_ret), ctypes.byref(parent_ret),
                                 ctypes.byref(children), ctypes.byref(n))
        if not ok:
            return None
        best, best_area = None, 0
        try:
            for i in range(n.value):
                geo = self._geometry(children[i])
                if geo and geo[4] == 2 and geo[2] >= min_w and geo[3] >= min_h:
                    if geo[2] * geo[3] > best_area:
                        best, best_area = children[i], geo[2] * geo[3]
        finally:
            if children:
                self.x11.XFree(children)
        self.window = best
        return best

    def geometry(self):
        if not self.window:
            self.find_window()
        return self._geometry(self.window) if self.window else None

    def focus(self):
        geo = self.geometry()
        if not geo or geo[4] != 2:
            self.window = None
            self.find_window()
            geo = self.geometry()
        if not self.window:
            return False
        self.x11.XRaiseWindow(ctypes.c_void_p(self.dpy),
                              ctypes.c_ulong(self.window))
        self.x11.XSetInputFocus(ctypes.c_void_p(self.dpy),
                                ctypes.c_ulong(self.window), 2, 0)
        self.x11.XSync(ctypes.c_void_p(self.dpy), 0)
        return True

    def move_resize(self, x, y, width, height):
        if not self.focus():
            return False
        self.x11.XMoveResizeWindow(ctypes.c_void_p(self.dpy),
                                   ctypes.c_ulong(self.window),
                                   ctypes.c_int(x), ctypes.c_int(y),
                                   ctypes.c_uint(width), ctypes.c_uint(height))
        self.x11.XFlush(ctypes.c_void_p(self.dpy))
        return True

    def resize(self, width, height):
        if not self.focus():
            return False
        self.x11.XResizeWindow(ctypes.c_void_p(self.dpy),
                               ctypes.c_ulong(self.window),
                               ctypes.c_uint(width), ctypes.c_uint(height))
        self.x11.XFlush(ctypes.c_void_p(self.dpy))
        return True

    def _keycode(self, name):
        keysym = self.x11.XStringToKeysym(name.encode())
        code = self.x11.XKeysymToKeycode(ctypes.c_void_p(self.dpy), keysym)
        if not keysym or not code:
            raise RuntimeError(f"no keycode for {name!r}")
        return code

    def _fake_key(self, name, press):
        self.xtst.XTestFakeKeyEvent(ctypes.c_void_p(self.dpy),
                                    self._keycode(name),
                                    1 if press else 0, 0)
        self.x11.XFlush(ctypes.c_void_p(self.dpy))

    def chord(self, *names):
        """Gửi tổ hợp phím; trả mốc monotonic ngay trước phím cuối nhấn
        xuống (phím kích hoạt hành động) để tính input latency."""
        self.focus()
        for name in names[:-1]:
            self._fake_key(name, True)
        t_event = time.monotonic()
        self._fake_key(names[-1], True)
        for name in reversed(names):
            self._fake_key(name, False)
        return t_event

    _TYPE_KEYS = {":": ("Shift_L", "semicolon"), "/": (None, "slash"),
                  ".": (None, "period"), "-": (None, "minus"),
                  "_": ("Shift_L", "minus"), "?": ("Shift_L", "slash"),
                  "=": (None, "equal"), "&": ("Shift_L", "7")}

    def type_text(self, text):
        self.focus()
        for ch in text:
            if ch.isalnum():
                shift, name = (("Shift_L", ch.lower()) if ch.isupper()
                               else (None, ch))
            elif ch in self._TYPE_KEYS:
                shift, name = self._TYPE_KEYS[ch]
            else:
                raise RuntimeError(f"cannot type {ch!r}")
            if shift:
                self._fake_key(shift, True)
            self._fake_key(name, True)
            time.sleep(0.012)
            self._fake_key(name, False)
            if shift:
                self._fake_key(shift, False)
            time.sleep(0.012)

    def motion(self, x, y):
        self.xtst.XTestFakeMotionEvent(ctypes.c_void_p(self.dpy), -1,
                                       int(x), int(y), 0)
        self.x11.XFlush(ctypes.c_void_p(self.dpy))

    def button(self, btn, press):
        self.xtst.XTestFakeButtonEvent(ctypes.c_void_p(self.dpy), btn,
                                       1 if press else 0, 0)
        self.x11.XFlush(ctypes.c_void_p(self.dpy))

    def click(self, x, y):
        self.focus()
        self.motion(x, y)
        time.sleep(0.08)
        t_event = time.monotonic()
        self.button(1, True)
        time.sleep(0.05)
        self.button(1, False)
        return t_event

    def wheel(self, x, y, down=True):
        """Một nấc cuộn (button 5 = xuống, 4 = lên); trả mốc sự kiện."""
        self.focus()
        self.motion(x, y)
        t_event = time.monotonic()
        self.button(5 if down else 4, True)
        self.button(5 if down else 4, False)
        return t_event

    def drag(self, x0, y0, x1, y1, duration_s=0.6, steps=36):
        """Kéo chuột trái x0,y0 -> x1,y1 đều trong duration_s.
        Trả (t_press, t_release)."""
        self.focus()
        self.motion(x0, y0)
        time.sleep(0.15)
        t_press = time.monotonic()
        self.button(1, True)
        for i in range(1, steps + 1):
            time.sleep(duration_s / steps)
            self.motion(x0 + (x1 - x0) * i / steps,
                        y0 + (y1 - y0) * i / steps)
        t_release = time.monotonic()
        self.button(1, False)
        return t_press, t_release


# ------------------------------------------------------------------ capture
class FrameCapture:
    """Chụp vùng màn hình bằng XGetImage (ctypes libX11) ở nhịp đích
    CAPTURE_FPS, băm crc32 từng frame; hash đổi = một lần present
    quan sát được.

    Vì sao không ffmpeg x11grab stream: đo 22/12/2026 trên máy trợ lý,
    ffmpeg giữ frame trong thread-queue ~3,4s mới nhả byte đầu rồi xả
    lũ bắt kịp — mốc thời gian frame bị nén thành một cục, vô dụng cho
    frame-time. XGetImage trực tiếp: mốc = lúc bắt đầu grab, không
    backlog (grab chậm thì nhịp chụp thật tụt và capture_fps báo rõ).
    """

    def __init__(self, display, width, height, crop=None, scale=None):
        self.display, self.width, self.height = display, width, height
        # scale chỉ còn là alias crop vùng giữa cho idle/startup:
        # chụp vùng 320x200 giữa màn thay vì toàn màn thu nhỏ.
        if crop:
            self.x, self.y, self.w, self.h = crop
        elif scale:
            self.w, self.h = scale
            self.x, self.y = (width - self.w) // 2, (height - self.h) // 2
        else:
            self.x, self.y, self.w, self.h = 0, 0, width, height
        self.changes = []
        self.frames = 0
        self.first_frame_t = None
        self.last_frame_t = None
        self._thread = None
        self._stop = False
        self._driver = None

    def start(self):
        self._driver = X11Driver(self.display)
        x = self._driver.x11
        x.XGetImage.restype = ctypes.c_void_p
        x.XGetImage.argtypes = [ctypes.c_void_p, ctypes.c_ulong,
                                ctypes.c_int, ctypes.c_int, ctypes.c_uint,
                                ctypes.c_uint, ctypes.c_ulong, ctypes.c_int]
        x.XDestroyImage.argtypes = [ctypes.c_void_p]
        self._thread = threading.Thread(target=self._reader, daemon=True)
        self._thread.start()
        deadline = time.monotonic() + 5
        while self.first_frame_t is None and time.monotonic() < deadline:
            time.sleep(0.005)
        return self.first_frame_t is not None

    def _grab_crc(self):
        """Một frame: crc32 trên buffer XImage tại chỗ (không copy).
        XImage LP64: data@16, bytes_per_line@44, bits_per_pixel@48."""
        d = self._driver
        img = d.x11.XGetImage(ctypes.c_void_p(d.dpy),
                              ctypes.c_ulong(d.root),
                              self.x, self.y, self.w, self.h,
                              0xFFFFFFFF, 2)  # AllPlanes, ZPixmap
        if not img:
            return None
        try:
            data = ctypes.cast(img + 16, ctypes.POINTER(ctypes.c_void_p))[0]
            bpl = ctypes.cast(img + 44, ctypes.POINTER(ctypes.c_int))[0]
            buf = (ctypes.c_char * (bpl * self.h)).from_address(data)
            return zlib.crc32(memoryview(buf))
        finally:
            d.x11.XDestroyImage(ctypes.c_void_p(img))

    def _reader(self):
        last_crc = None
        period = 1.0 / CAPTURE_FPS
        next_t = time.monotonic()
        while not self._stop:
            now = time.monotonic()
            if now < next_t:
                time.sleep(min(next_t - now, period))
                continue
            t_grab = time.monotonic()
            crc = self._grab_crc()
            if crc is None:
                time.sleep(0.01)
                continue
            if self.first_frame_t is None:
                self.first_frame_t = t_grab
            self.last_frame_t = t_grab
            self.frames += 1
            if last_crc is not None and crc != last_crc:
                self.changes.append(t_grab)
            last_crc = crc
            next_t = max(next_t + period, t_grab)

    def stop(self):
        self._stop = True
        if self._thread:
            self._thread.join(timeout=2)
        if self._driver:
            self._driver.close()
            self._driver = None

    def capture_fps(self):
        if self.first_frame_t and self.last_frame_t and self.frames > 1:
            span = self.last_frame_t - self.first_frame_t
            return round((self.frames - 1) / span, 1) if span > 0 else None
        return None


def percentile(values, q):
    if not values:
        return None
    s = sorted(values)
    idx = min(len(s) - 1, max(0, int(round(q / 100.0 * (len(s) - 1)))))
    return s[idx]


def frame_stats(changes, t0, t1):
    """Thống kê present trong cửa sổ [t0, t1] từ chuỗi mốc frame đổi."""
    win = [t for t in changes if t0 <= t <= t1]
    intervals_ms = [(b - a) * 1000 for a, b in zip(win, win[1:])]
    span = (win[-1] - win[0]) if len(win) > 1 else 0
    return {
        "present_frames": len(win),
        "window_s": round(t1 - t0, 3),
        "fps_present": round((len(win) - 1) / span, 1) if span > 0 else None,
        "interval_ms_p50": _r(percentile(intervals_ms, 50)),
        "interval_ms_p95": _r(percentile(intervals_ms, 95)),
        "interval_ms_p99": _r(percentile(intervals_ms, 99)),
        "interval_ms_max": _r(max(intervals_ms) if intervals_ms else None),
        "dropped_gt20ms_pct": (round(100.0 * sum(1 for v in intervals_ms
                                                 if v > 20) / len(intervals_ms), 2)
                               if intervals_ms else None),
        "dropped_gt26_7ms_pct": (round(100.0 * sum(1 for v in intervals_ms
                                                   if v > 26.7) / len(intervals_ms), 2)
                                 if intervals_ms else None),
    }


def _r(v, nd=2):
    return round(v, nd) if v is not None else None


def latency_stats(changes, event_times, timeout_s=2.0):
    """Mỗi sự kiện input -> frame đổi đầu tiên sau nó (ms)."""
    lat = []
    missed = 0
    for t_ev in event_times:
        nxt = next((t for t in changes if t_ev < t <= t_ev + timeout_s), None)
        if nxt is None:
            missed += 1
        else:
            lat.append((nxt - t_ev) * 1000)
    return {
        "events": len(event_times), "missed_no_frame": missed,
        "latency_ms_p50": _r(percentile(lat, 50)),
        "latency_ms_p95": _r(percentile(lat, 95)),
        "latency_ms_max": _r(max(lat) if lat else None),
        "latency_ms_all": [round(v, 1) for v in lat],
    }


# ------------------------------------------------------------------ proc
def _children_map():
    kids = {}
    for entry in Path("/proc").iterdir():
        if not entry.name.isdigit():
            continue
        try:
            stat = (entry / "stat").read_text()
            ppid = int(stat[stat.rindex(")") + 2:].split()[1])
        except (OSError, ValueError, IndexError):
            continue
        kids.setdefault(ppid, []).append(int(entry.name))
    return kids


def sample_tree(root_pid):
    """RSS/PSS/CPU-ticks cộng cả cây tiến trình (mẫu scripts/qa.py)."""
    kids = _children_map()
    stack, pids = [root_pid], []
    while stack:
        pid = stack.pop()
        pids.append(pid)
        stack.extend(kids.get(pid, []))
    rss = pss = ticks = alive = 0
    page = os.sysconf("SC_PAGE_SIZE")
    for pid in pids:
        try:
            stat = Path(f"/proc/{pid}/stat").read_text()
            fields = stat[stat.rindex(")") + 2:].split()
            ticks += int(fields[11]) + int(fields[12])
            rss += int(fields[21]) * page
            alive += 1
        except (OSError, ValueError, IndexError):
            continue
        try:
            for line in Path(f"/proc/{pid}/smaps_rollup").read_text().splitlines():
                if line.startswith("Pss:"):
                    pss += int(line.split()[1]) * 1024
                    break
        except (OSError, ValueError, IndexError):
            pass
    return {"t": time.monotonic(), "rss": rss, "pss": pss,
            "ticks": ticks, "procs": alive}


def cpu_percent(samples):
    if len(samples) < 2:
        return 0.0
    dt = samples[-1]["t"] - samples[0]["t"]
    if dt <= 0:
        return 0.0
    hz = os.sysconf("SC_CLK_TCK")
    return 100.0 * (samples[-1]["ticks"] - samples[0]["ticks"]) / hz / dt


def start_xvfb(width, height):
    proc = subprocess.Popen(
        ["Xvfb", "-displayfd", "1", "-screen", "0", f"{width}x{height}x24",
         "-nolisten", "tcp"],
        stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True,
        start_new_session=True)
    for _ in range(50):
        line = proc.stdout.readline()
        if not line:
            break
        if line.strip().isdigit():
            return proc, line.strip()
    return proc, None


def stop_proc(proc):
    if not proc or proc.poll() is not None:
        return
    try:
        os.killpg(proc.pid, signal.SIGTERM)
        proc.wait(timeout=5)
    except (ProcessLookupError, subprocess.TimeoutExpired):
        try:
            os.killpg(proc.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass


def grab_png(display, width, height, out_png, crop=None):
    cmd = ["ffmpeg", "-y", "-loglevel", "error", "-f", "x11grab",
           "-video_size", f"{width}x{height}", "-i", f":{display}"]
    if crop:
        x, y, w, h = crop
        cmd += ["-vf", f"crop={w}:{h}:{x}:{y}"]
    cmd += ["-frames:v", "1", str(out_png)]
    rc = subprocess.run(cmd, stdout=subprocess.DEVNULL,
                        stderr=subprocess.DEVNULL, timeout=30).returncode
    return rc == 0 and Path(out_png).is_file()


def png_diff_pct(path_a, path_b):
    try:
        from PIL import Image, ImageChops
        with Image.open(path_a) as a, Image.open(path_b) as b:
            size = (min(a.width, b.width), min(a.height, b.height))
            diff = ImageChops.difference(a.convert("RGB").resize(size),
                                         b.convert("RGB").resize(size))
            px = list(diff.getdata())
            changed = sum(1 for r, g, bl in px if max(r, g, bl) > 12)
            return round(100.0 * changed / len(px), 3)
    except Exception:
        return None


def start_fixture():
    proc = subprocess.Popen(
        [sys.executable, str(ROOT / "scripts/dev-fixture-server.py"),
         "0", "--quiet"],
        stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True,
        start_new_session=True)
    line = proc.stdout.readline()
    m = re.search(r"http://127\.0\.0\.1:(\d+)", line or "")
    if not m:
        stop_proc(proc)
        raise RuntimeError(f"fixture server không lên: {line!r}")
    base = f"http://127.0.0.1:{m.group(1)}"
    for _ in range(50):
        try:
            with urllib.request.urlopen(base + "/health", timeout=2) as r:
                if r.status == 200:
                    return proc, base
        except Exception:
            time.sleep(0.1)
    stop_proc(proc)
    raise RuntimeError("fixture /health không trả 200")


def ensure_webkit_helper():
    """WebKitGTK bản sysroot biên dịch cứng helper ở
    /usr/lib/<multiarch>/webkit2gtk-4.1 và KHÔNG đọc WEBKIT_EXEC_PATH
    (kiểm chứng strings 22/12/2026: biến không tồn tại trong lib).
    Thiếu thư mục đó app chết khi spawn WebKitNetwork/WebProcess.
    Nếu máy trợ lý chưa có và ghi được /usr/lib, tạo symlink tới
    sysroot (đảo ngược được: xoá symlink). Trả mô tả để ghi report."""
    sysroot = Path(os.environ.get("SHADOW_SYSROOT")
                   or ROOT / "target/sysroot")
    helpers = sorted(sysroot.glob("usr/lib/*/webkit2gtk-4.1"))
    if not helpers:
        return "không có helper sysroot (máy thật/.deb thì không cần)"
    src = helpers[0]
    multiarch = src.parent.name
    dst = Path(f"/usr/lib/{multiarch}/webkit2gtk-4.1")
    if dst.exists():
        return f"helper hệ thống đã có: {dst}"
    try:
        dst.symlink_to(src)
        return f"đã tạo symlink {dst} -> {src} (xoá symlink để hoàn tác)"
    except OSError as e:
        return f"KHÔNG tạo được symlink {dst}: {e} — WebKit sẽ chết khi spawn helper"


def launch_app(binary, display, profile, engine, url, log_path):
    env = dict(os.environ, DISPLAY=f":{display}",
               SHADOW_HOME=str(profile), SHADOW_ROOT=str(ROOT),
               SHADOW_DEFAULT_ENGINE=engine, LIBGL_ALWAYS_SOFTWARE="1",
               # Chỉ máy trợ lý: WebKitGTK trong target/sysroot, sandbox
               # bwrap che mất helper sysroot và app chết với
               # "Unable to spawn WebKitNetworkProcess" (đo 22/12/2026).
               # Trên PC thật (.deb, helper ở /usr/lib) KHÔNG set biến này.
               WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS="1")
    log = open(log_path, "w", encoding="utf-8")
    proc = subprocess.Popen([str(binary), url], cwd=ROOT, env=env,
                            stdout=log, stderr=subprocess.STDOUT,
                            start_new_session=True)
    return proc


def wait_window(driver, timeout_s=15):
    deadline = time.monotonic() + timeout_s
    while time.monotonic() < deadline:
        if driver.find_window():
            return time.monotonic()
        time.sleep(0.005)
    return None


# ------------------------------------------------------------------ scenarios
def scenario_startup(binary, out, width, height, runs, fixture_base):
    """Spawn -> cửa sổ mapped / frame paint đầu / paint ổn định (x runs)."""
    results = []
    for i in range(runs):
        xvfb, display = start_xvfb(width, height)
        app = None
        cap = None
        try:
            if display is None:
                results.append({"run": i + 1, "error": "Xvfb no display"})
                continue
            cap = FrameCapture(display, width, height, scale=(320, 200))
            cap.start()
            driver = X11Driver(display)
            profile = out / f"profile-startup-{i + 1}"
            t_spawn = time.monotonic()
            app = launch_app(binary, display, profile, "webkit",
                             fixture_base + "/light",
                             out / f"app-startup-{i + 1}.log")
            t_window = wait_window(driver, 40)
            # Chờ paint ổn định: không còn frame đổi trong 600ms, trần 8s.
            deadline = t_spawn + 25
            while time.monotonic() < deadline:
                recent = [t for t in cap.changes
                          if t > time.monotonic() - 0.6]
                if t_window and not recent and cap.changes:
                    break
                if app.poll() is not None:
                    break
                time.sleep(0.05)
            changes = [t for t in cap.changes if t >= t_spawn]
            results.append({
                "run": i + 1,
                "spawn_to_window_ms": _r((t_window - t_spawn) * 1000, 1)
                if t_window else None,
                "spawn_to_first_paint_ms": _r((changes[0] - t_spawn) * 1000, 1)
                if changes else None,
                "spawn_to_paint_settled_ms": _r((changes[-1] - t_spawn) * 1000, 1)
                if changes else None,
                "present_frames_during_startup": len(changes),
                "capture_fps": cap.capture_fps(),
                "app_alive": app.poll() is None,
            })
            driver.close()
        finally:
            if cap:
                cap.stop()
            stop_proc(app)
            stop_proc(xvfb)
    ok = [r for r in results if r.get("spawn_to_window_ms")]
    summary = {"runs": results}
    for key in ("spawn_to_window_ms", "spawn_to_first_paint_ms",
                "spawn_to_paint_settled_ms"):
        vals = [r[key] for r in ok if r.get(key) is not None]
        summary[key + "_median"] = _r(percentile(vals, 50), 1)
    return summary


def scenario_main(binary, out, width, height, tabs, fixture_base, args):
    """Phiên WebKit: mở tab, chuyển tab, kéo tab, scroll, idle."""
    xvfb, display = start_xvfb(width, height)
    app = None
    res = {}
    try:
        if display is None:
            return {"error": "Xvfb no display"}
        driver = X11Driver(display)
        app = launch_app(binary, display, out / "profile-main", "webkit",
                         fixture_base + "/light", out / "app-main.log")
        t_window = wait_window(driver, 40)
        if not t_window:
            return {"error": "window never mapped", "app_alive": app.poll() is None}
        driver.resize(width - 16, height - 16)
        time.sleep(2.5)  # trang đầu load + settle
        geo = driver.geometry()
        res["window_geometry"] = geo[:4] if geo else None
        grab_png(display, width, height, out / "full-1tab.png")
        grab_png(display, width, height, out / "tabbar-1tab.png",
                 crop=(0, 0, width, 64))

        tab_crop = (0, 0, width, 56)
        # ---- mở tab: Ctrl+T tới khi đủ `tabs` tab
        cap = FrameCapture(display, width, height, crop=tab_crop)
        cap.start()
        time.sleep(0.3)
        open_events = []
        t_open0 = time.monotonic()
        for _ in range(tabs - 1):
            open_events.append(driver.chord("Control_L", "t"))
            time.sleep(0.7)
        time.sleep(0.6)
        t_open1 = time.monotonic()
        res["open_tabs"] = {
            "tabs_total": tabs,
            **frame_stats(cap.changes, t_open0, t_open1),
            **latency_stats(cap.changes, open_events),
            "capture_fps": cap.capture_fps(),
        }
        grab_png(display, width, height, out / f"full-{tabs}tabs.png")
        grab_png(display, width, height, out / "tabbar.png", crop=tab_crop)

        # ---- chuyển tab: Ctrl+1..9 rồi Ctrl+Tab vòng
        switch_events = []
        t_sw0 = time.monotonic()
        for n in range(1, 10):
            switch_events.append(driver.chord("Control_L", str(n)))
            time.sleep(0.5)
        for _ in range(11):
            switch_events.append(driver.chord("Control_L", "Tab"))
            time.sleep(0.5)
        time.sleep(0.6)
        t_sw1 = time.monotonic()
        res["switch_tabs"] = {
            **frame_stats(cap.changes, t_sw0, t_sw1),
            **latency_stats(cap.changes, switch_events),
            "capture_fps": cap.capture_fps(),
        }

        # ---- kéo tab: tab đầu tiên kéo sang phải ~2 bề rộng tab.
        # Toạ độ hiệu chuẩn từ screenshot tabbar.png (xem report);
        # chỉnh bằng --tab-y/--tab-x0/--tab-w khi geometry đổi.
        driver.chord("Control_L", "1")
        time.sleep(0.5)
        geo_before = driver.geometry()
        grab_png(display, width, height, out / "drag-before.png", crop=tab_crop)
        x0 = args.tab_x0 + args.tab_w // 2
        x1 = x0 + args.tab_w * 2
        t_drag0 = time.monotonic()
        t_press, t_release = driver.drag(x0, args.tab_y, x1, args.tab_y,
                                         duration_s=0.8, steps=48)
        time.sleep(0.6)
        t_drag1 = time.monotonic()
        grab_png(display, width, height, out / "drag-after.png", crop=tab_crop)
        geo_after = driver.geometry()
        window_moved = bool(geo_before and geo_after
                            and geo_before[:2] != geo_after[:2])
        # Kéo tab trong headerbar có thể thành kéo cửa sổ (v0.4.12 chưa
        # có gesture kéo tab): đưa cửa sổ về (0,0) để scroll đo đúng vùng.
        driver.move_resize(0, 0, width - 16, height - 16)
        time.sleep(0.5)
        res["drag_tab"] = {
            "window_geometry_before": geo_before[:4] if geo_before else None,
            "window_geometry_after": geo_after[:4] if geo_after else None,
            "window_moved_by_drag": window_moved,
            "from_x": x0, "to_x": x1, "y": args.tab_y,
            "drag_duration_s": round(t_release - t_press, 3),
            **frame_stats(cap.changes, t_press, t_release),
            "frames_during_drag_window_incl_settle":
                frame_stats(cap.changes, t_drag0, t_drag1)["present_frames"],
            "tabbar_diff_pct_before_after": png_diff_pct(
                out / "drag-before.png", out / "drag-after.png"),
            "capture_fps": cap.capture_fps(),
            "note": "v0.4.12 chưa có kéo tab đổi thứ tự (kế hoạch mục 2); "
                    "nếu window_moved_by_drag=true thì frame đo được là "
                    "repaint kéo CỬA SỔ trong headerbar, không phải kéo "
                    "tab — spike M1 phải claim gesture trên tab widget",
        }
        cap.stop()

        # ---- scroll: tab hiện tại -> /scroll, wheel burst
        driver.chord("Control_L", "l")
        time.sleep(0.3)
        driver.type_text(fixture_base + "/scroll")
        driver.chord("Return")
        time.sleep(4.0)
        grab_png(display, width, height, out / "scroll-webkit-before.png")
        vp_crop = (320, 200, 640, 360)
        cap2 = FrameCapture(display, width, height, crop=vp_crop)
        cap2.start()
        time.sleep(0.3)
        wheel_events = []
        t_sc0 = time.monotonic()
        for _ in range(40):
            wheel_events.append(driver.wheel(width // 2, height // 2, down=True))
            time.sleep(0.05)
        time.sleep(0.8)
        t_sc1 = time.monotonic()
        res["scroll_webkit"] = {
            "wheel_notches": len(wheel_events),
            **frame_stats(cap2.changes, t_sc0, t_sc1),
            **latency_stats(cap2.changes, wheel_events),
            "capture_fps": cap2.capture_fps(),
        }
        grab_png(display, width, height, out / "scroll-webkit.png")
        cap2.stop()

        # ---- idle: CPU/RAM cây tiến trình + frame đổi khi không chạm
        cap3 = FrameCapture(display, width, height, scale=(320, 200))
        cap3.start()
        time.sleep(0.3)
        samples = []
        t_idle0 = time.monotonic()
        while time.monotonic() - t_idle0 < args.idle_seconds:
            samples.append(sample_tree(app.pid))
            time.sleep(0.25)
        t_idle1 = time.monotonic()
        idle_changes = [t for t in cap3.changes if t_idle0 <= t <= t_idle1]
        res["idle"] = {
            "seconds": round(t_idle1 - t_idle0, 2),
            "cpu_pct_one_core": round(cpu_percent(samples), 2),
            "rss_mib_avg": _r(sum(s["rss"] for s in samples) / len(samples)
                              / 1048576, 1),
            "pss_mib_avg": _r(sum(s["pss"] for s in samples) / len(samples)
                              / 1048576, 1),
            "procs": samples[-1]["procs"],
            "present_frames_while_idle": len(idle_changes),
            "capture_fps": cap3.capture_fps(),
            "tabs_open": tabs,
        }
        cap3.stop()
        res["app_alive_end"] = app.poll() is None
        driver.close()
        return res
    finally:
        stop_proc(app)
        stop_proc(xvfb)


def scenario_servo(binary, out, width, height, fixture_base):
    """Phiên Servo: scroll /scroll — baseline cho cổng M2."""
    xvfb, display = start_xvfb(width, height)
    app = None
    res = {}
    try:
        if display is None:
            return {"error": "Xvfb no display"}
        driver = X11Driver(display)
        app = launch_app(binary, display, out / "profile-servo", "servo",
                         fixture_base + "/scroll", out / "app-servo.log")
        t_window = wait_window(driver, 40)
        if not t_window:
            return {"error": "window never mapped", "app_alive": app.poll() is None}
        driver.resize(width - 16, height - 16)
        time.sleep(4.0)  # servoshell khởi động + load
        grab_png(display, width, height, out / "servo-scroll-before.png")
        vp_crop = (320, 200, 640, 360)
        cap = FrameCapture(display, width, height, crop=vp_crop)
        cap.start()
        time.sleep(0.3)
        samples = [sample_tree(app.pid)]
        wheel_events = []
        t0 = time.monotonic()
        for _ in range(40):
            wheel_events.append(driver.wheel(width // 2, height // 2, down=True))
            time.sleep(0.05)
            if len(wheel_events) % 10 == 0:
                samples.append(sample_tree(app.pid))
        time.sleep(1.0)
        t1 = time.monotonic()
        samples.append(sample_tree(app.pid))
        res["scroll_servo"] = {
            "wheel_notches": len(wheel_events),
            **frame_stats(cap.changes, t0, t1),
            **latency_stats(cap.changes, wheel_events),
            "capture_fps": cap.capture_fps(),
            "cpu_pct_one_core_during": round(cpu_percent(samples), 1),
            "rss_mib_peak": _r(max(s["rss"] for s in samples) / 1048576, 1),
            "pss_mib_peak": _r(max(s["pss"] for s in samples) / 1048576, 1),
            "procs": samples[-1]["procs"],
        }
        cap.stop()
        grab_png(display, width, height, out / "servo-scroll-after.png")
        res["app_alive_end"] = app.poll() is None
        driver.close()
        return res
    finally:
        stop_proc(app)
        stop_proc(xvfb)


# ------------------------------------------------------------------ report
def gate_rows(results):
    main = results.get("main", {})
    drag = main.get("drag_tab", {})
    idle = main.get("idle", {})
    servo = results.get("servo", {}).get("scroll_servo", {})

    def verdict(ok):
        return "ĐẠT" if ok else "CHƯA ĐẠT"

    rows = []
    fps = drag.get("fps_present")
    rows.append(("M1 fps present khi kéo tab", "≥70",
                 fps, verdict(fps is not None and fps >= 70)))
    p95 = drag.get("interval_ms_p95")
    rows.append(("M1 frame interval p95 khi kéo (ms)", "≤14,5",
                 p95, verdict(p95 is not None and p95 <= 14.5)))
    dropped = drag.get("dropped_gt20ms_pct")
    rows.append(("M1 dropped >20ms (%)", "<2",
                 dropped, verdict(dropped is not None and dropped < 2)))
    rows.append(("M1 thả đúng vị trí", "20/20",
                 "chưa có tính năng kéo (diff tabbar %s%%)"
                 % drag.get("tabbar_diff_pct_before_after"),
                 "N/A — chờ spike M1"))
    cpu = idle.get("cpu_pct_one_core")
    rows.append(("M1/M0 idle CPU (% 1 core)", "~0,2 (máy thật)",
                 cpu, "tham chiếu Xvfb"))
    sfps = servo.get("fps_present")
    rows.append(("M2 Servo fps present scroll", "≥30",
                 sfps, verdict(sfps is not None and sfps >= 30)))
    slat = servo.get("latency_ms_p95")
    rows.append(("M2 Servo input→frame p95 (ms)", "≤50",
                 slat, verdict(slat is not None and slat <= 50)))
    scpu = servo.get("cpu_pct_one_core_during")
    rows.append(("M2 Servo CPU (% 1 core)", "≤150",
                 scpu, verdict(scpu is not None and scpu <= 150)))
    srss = servo.get("rss_mib_peak")
    rows.append(("M2 Servo RSS cây (MiB, 1 tab)", "≤600",
                 srss, verdict(srss is not None and srss <= 600)))
    return rows


def write_report(out, results, env_info):
    lines = []
    lines.append(f"# M0 baseline ShadowBrowser v{env_info['version']} "
                 f"— {env_info['timestamp']}")
    lines.append("")
    lines.append("Harness: `scripts/perf-m0.py` (XGetImage 240Hz + crc32 "
                 "frame, XTest input, /proc cây tiến trình). "
                 "Kế hoạch: `docs/KE-HOACH-DAP-KIEN-TRUC-2026-12-22.md` mục 6.")
    lines.append("")
    lines.append("## Môi trường đo")
    for k, v in env_info.items():
        lines.append(f"- {k}: {v}")
    lines.append("")
    lines.append("> **Giới hạn:** Xvfb software-GL, không compositor/VSync/"
                 "GPU thật, CPU máy trợ lý ≠ i3-4350/R7 430/Wayland 75Hz "
                 "trên PC PhiShadow. Số là baseline tương đối cùng môi "
                 "trường; cổng M1/M2 phán quyết cuối đo lại trên PC thật. "
                 "Nhịp chụp đích 240Hz lượng tử hoá mốc frame ~4,2ms (capture_fps thật ghi trong results).")
    lines.append("")
    lines.append("## Cổng M1/M2 đối chiếu baseline")
    lines.append("")
    lines.append("| Tiêu chí | Ngưỡng | Baseline đo được | Kết luận |")
    lines.append("|---|---|---|---|")
    for name, thresh, val, verdict in gate_rows(results):
        lines.append(f"| {name} | {thresh} | {val} | {verdict} |")
    lines.append("")
    lines.append("## Số chi tiết")
    lines.append("")
    lines.append("```json")
    lines.append(json.dumps(results, ensure_ascii=False, indent=1))
    lines.append("```")
    lines.append("")
    lines.append("Screenshot: `tabbar.png` (tab bar hiện tại), "
                 "`full-*.png`, `drag-before/after.png`, "
                 "`scroll-webkit.png`, `servo-scroll-*.png`.")
    (out / "report.md").write_text("\n".join(lines) + "\n", encoding="utf-8")


def selftest():
    """Trace tổng hợp: 75Hz đều 2s + 1 khoảng 40ms; latency biết trước."""
    changes = [i / 75.0 for i in range(150)]
    changes.append(changes[-1] + 0.040)
    st = frame_stats(changes, 0, changes[-1])
    assert st["present_frames"] == 151, st
    assert abs(st["interval_ms_p50"] - 13.33) < 0.1, st
    assert st["dropped_gt20ms_pct"] == round(100 / 150, 2), st
    lat = latency_stats([1.0, 2.0], [0.99, 1.5, 5.0])
    assert lat["latency_ms_all"] == [10.0, 500.0], lat
    assert lat["missed_no_frame"] == 1, lat
    print("selftest OK:", st, lat)
    return 0


def main(argv=None):
    p = argparse.ArgumentParser(description="ShadowBrowser M0 perf harness")
    p.add_argument("--binary", default=str(ROOT / "target/release/shadowbrowser"))
    p.add_argument("--out", default=None,
                   help="thư mục output (mặc định artifacts/perf-m0/<ts>)")
    p.add_argument("--width", type=int, default=1280)
    p.add_argument("--height", type=int, default=800)
    p.add_argument("--tabs", type=int, default=12)
    p.add_argument("--startup-runs", type=int, default=3)
    p.add_argument("--idle-seconds", type=float, default=10)
    p.add_argument("--no-servo", action="store_true")
    p.add_argument("--selftest", action="store_true",
                   help="kiểm chứng toán frame_stats/latency bằng trace "
                        "tổng hợp rồi thoát (không cần màn hình)")
    p.add_argument("--tab-y", type=int, default=28,
                   help="y tâm tab đầu tiên (hiệu chuẩn từ tabbar.png)")
    p.add_argument("--tab-x0", type=int, default=4,
                   help="x mép trái tab đầu tiên")
    p.add_argument("--tab-w", type=int, default=204,
                   help="bề rộng một tab khi đủ --tabs tab")
    args = p.parse_args(argv)
    if args.selftest:
        return selftest()

    binary = Path(args.binary)
    if not binary.is_file():
        print(f"LỖI: không thấy binary {binary} (build release trước)",
              file=sys.stderr)
        return 1
    for tool in ("Xvfb", "ffmpeg"):
        if not shutil.which(tool):
            print(f"LỖI: thiếu {tool}", file=sys.stderr)
            return 1
    apply_sysroot_env()
    helper_note = ensure_webkit_helper()
    print(f"webkit-helper: {helper_note}")

    ts = datetime.now().strftime("%Y%m%d-%H%M%S")
    out = Path(args.out) if args.out else ROOT / "artifacts/perf-m0" / ts
    out.mkdir(parents=True, exist_ok=True)
    print(f"out={out} binary={binary} version={app_version()}")

    fixture, fixture_base = start_fixture()
    results = {}
    try:
        print("[1/3] startup x%d ..." % args.startup_runs)
        results["startup"] = scenario_startup(
            binary, out, args.width, args.height, args.startup_runs,
            fixture_base)
        print("     ", json.dumps(results["startup"], ensure_ascii=False))
        print("[2/3] phiên chính WebKit: mở/chuyển/kéo tab, scroll, idle ...")
        results["main"] = scenario_main(
            binary, out, args.width, args.height, args.tabs,
            fixture_base, args)
        print("     ", json.dumps(results["main"], ensure_ascii=False))
        if not args.no_servo:
            print("[3/3] phiên Servo scroll ...")
            results["servo"] = scenario_servo(
                binary, out, args.width, args.height, fixture_base)
            print("     ", json.dumps(results["servo"], ensure_ascii=False))
    finally:
        stop_proc(fixture)

    mem_total = None
    try:
        for line in Path("/proc/meminfo").read_text().splitlines():
            if line.startswith("MemTotal:"):
                mem_total = f"{int(line.split()[1]) // 1024} MiB"
    except OSError:
        pass
    env_info = {
        "timestamp": datetime.now().isoformat(timespec="seconds"),
        "version": app_version(),
        "binary": str(binary),
        "binary_mtime": datetime.fromtimestamp(
            binary.stat().st_mtime).isoformat(timespec="seconds"),
        "binary_bytes": binary.stat().st_size,
        "machine": f"{platform.machine()} {os.cpu_count()} CPU, RAM {mem_total}",
        "kernel": platform.release(),
        "display": f"Xvfb {args.width}x{args.height}x24, LIBGL_ALWAYS_SOFTWARE=1",
        "capture": f"XGetImage {CAPTURE_FPS}Hz + crc32 (ffmpeg stream bị buffer ~3,4s, đã bỏ)",
        "fixture": "scripts/dev-fixture-server.py (/light, /scroll)",
        "tabs": args.tabs,
        "webkit_helper": helper_note,
        "loadavg_start": os.getloadavg(),
    }
    (out / "results.json").write_text(
        json.dumps({"env": env_info, "results": results},
                   ensure_ascii=False, indent=1), encoding="utf-8")
    write_report(out, results, env_info)
    print(f"Xong: {out}/report.md")
    for name, thresh, val, verdict in gate_rows(results):
        print(f"  {name}: ngưỡng {thresh}, đo {val} -> {verdict}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
