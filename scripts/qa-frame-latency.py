#!/usr/bin/env python3
"""ShadowBrowser frame / input-latency / tab-drag QA harness (independent).

Baseline target: v0.4.12 release binary under Xvfb. This harness does NOT
modify app code; it drives the real GUI from outside:

  * XTest (ctypes libXtst) injects keys / pointer motion / button events.
  * XGetImage (ctypes libX11) polls the tab-bar region directly from the
    X server, so "latency" = time from input flush to the first changed
    pixels being present in the root window. Poll cost is measured and
    reported; numbers are an upper bound that includes one poll interval.
  * A sampler thread on its own X connection records distinct tab-bar
    frames (hash changes) during hover sweep / tab drag -> frame pacing.
  * Tab order after a drag is read objectively from the persisted
    session (sqlite `session_tabs.position`), not eyeballed.
  * Touch: XI2 devices are enumerated via libXi. Bare Xvfb exposes only
    core pointer/keyboard and XTest has no touch-injection API, so a
    true touch drag is reported BLOCKED; the pointer drag is a proxy
    for the same GtkGesture path, labelled as such.

Xvfb limits (read before quoting numbers): software-GL, no compositor,
no VSync, no real refresh rate (75 Hz panel on the real PC), synthetic
XTest events skip evdev/libinput/Wayland entirely, and CPU is the
assistant VM, not the i3-4350. Use for relative before/after on this
machine and for functional verdicts (does drag reorder? does input
produce a frame at all?), never as real-hardware latency.

Usage:
  python3 scripts/qa-frame-latency.py                 # release binary
  python3 scripts/qa-frame-latency.py --runs 8 --out artifacts/qa-frame-latency/manual

Output: <out>/report.md, summary.json, full screenshots, tab-bar crops
(with marker overlay showing the exact click/drag coordinates used),
app.log, and the throwaway profile under <out>/shadow-home (kept;
nothing is deleted).
"""
import argparse
import ctypes
import ctypes.util
import hashlib
import json
import os
import re
import signal
import sqlite3
import statistics
import struct
import subprocess
import sys
import threading
import time
from datetime import datetime
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

PAGES = {  # distinct title + viewport colour per tab (order is checkable)
    "/a": ("Tab Alpha", "#c0392b"),
    "/b": ("Tab Bravo", "#2471a3"),
    "/c": ("Tab Charlie", "#229954"),
}


# ------------------------------------------------------------------ env
def apply_sysroot_env():
    """Same sysroot wiring as scripts/qa.py / perf-ui.sh (WebKitGTK)."""
    sysroot = Path(os.environ.get("SHADOW_SYSROOT") or ROOT / "target/sysroot")
    pc_dirs = sorted(sysroot.glob("usr/lib/*/pkgconfig"))
    if not any((d / "webkit2gtk-4.1.pc").is_file() for d in pc_dirs):
        return None
    lib_dirs = [d.parent for d in pc_dirs]

    def prepend(var, paths):
        cur = [p for p in os.environ.get(var, "").split(":") if p]
        for p in reversed([str(p) for p in paths]):
            if p not in cur:
                cur.insert(0, p)
        os.environ[var] = ":".join(cur)

    prepend("LD_LIBRARY_PATH", lib_dirs)
    for lib_dir in lib_dirs:
        helpers = lib_dir / "webkit2gtk-4.1"
        if helpers.is_dir():
            os.environ.setdefault("WEBKIT_EXEC_PATH", str(helpers))
    egl = sysroot / "usr/share/glvnd/egl_vendor.d"
    if egl.is_dir():
        prepend("__EGL_VENDOR_LIBRARY_DIRS", [egl])
    os.environ.setdefault("SHADOW_SYSROOT", str(sysroot))
    return sysroot


def workspace_version():
    try:
        text = (ROOT / "Cargo.toml").read_text(encoding="utf-8")
        m = re.search(r'\[workspace\.package\][^\[]*version\s*=\s*"([^"]+)"',
                      text, re.S)
        return m.group(1) if m else "?"
    except OSError:
        return "?"


def stats(vals):
    if not vals:
        return None
    s = sorted(vals)
    p95 = s[min(len(s) - 1, int(round(0.95 * (len(s) - 1))))]
    return {"n": len(s), "min": round(s[0], 1), "median": round(statistics.median(s), 1),
            "p95": round(p95, 1), "max": round(s[-1], 1),
            "samples_ms": [round(v, 1) for v in vals[:60]]}


def load_lib(name):
    """CDLL by soname, falling back to the dev sysroot.

    libXtst exists only in target/sysroot on the assistant VM, and
    dlopen ignores LD_LIBRARY_PATH changes made after process start,
    so the sysroot copy must be opened by full path.
    """
    soname = ctypes.util.find_library(name) or f"lib{name}.so"
    try:
        return ctypes.CDLL(soname)
    except OSError:
        pass
    sysroot = Path(os.environ.get("SHADOW_SYSROOT") or ROOT / "target/sysroot")
    for cand in sorted(sysroot.glob(f"usr/lib/*/{soname}*")):
        try:
            return ctypes.CDLL(str(cand))
        except OSError:
            continue
    raise OSError(f"cannot load {soname} (system or {sysroot})")


# ------------------------------------------------------------------ X11
class X11:
    """One X connection: XTest injection + XGetImage region polling."""

    _threads_init = False

    def __init__(self, display):
        self.display = str(display)
        self.x11 = load_lib("X11")
        if not X11._threads_init:  # sampler thread uses its own connection
            self.x11.XInitThreads()
            X11._threads_init = True
        self.xtst = load_lib("Xtst")
        x = self.x11
        x.XOpenDisplay.restype = ctypes.c_void_p
        x.XOpenDisplay.argtypes = [ctypes.c_char_p]
        x.XDefaultRootWindow.restype = ctypes.c_ulong
        x.XDefaultRootWindow.argtypes = [ctypes.c_void_p]
        x.XStringToKeysym.restype = ctypes.c_ulong
        x.XStringToKeysym.argtypes = [ctypes.c_char_p]
        x.XKeysymToKeycode.restype = ctypes.c_ubyte
        x.XKeysymToKeycode.argtypes = [ctypes.c_void_p, ctypes.c_ulong]
        x.XGetImage.restype = ctypes.c_void_p
        x.XGetImage.argtypes = [ctypes.c_void_p, ctypes.c_ulong,
                                ctypes.c_int, ctypes.c_int,
                                ctypes.c_uint, ctypes.c_uint,
                                ctypes.c_ulong, ctypes.c_int]
        self.xtst.XTestFakeKeyEvent.argtypes = [ctypes.c_void_p, ctypes.c_uint,
                                                ctypes.c_int, ctypes.c_ulong]
        self.xtst.XTestFakeMotionEvent.argtypes = [ctypes.c_void_p, ctypes.c_int,
                                                   ctypes.c_int, ctypes.c_int,
                                                   ctypes.c_ulong]
        self.xtst.XTestFakeButtonEvent.argtypes = [ctypes.c_void_p, ctypes.c_uint,
                                                   ctypes.c_int, ctypes.c_ulong]
        self.dpy = x.XOpenDisplay(f":{display}".encode())
        if not self.dpy:
            raise RuntimeError(f"XOpenDisplay :{display} failed")
        self._err = ctypes.CFUNCTYPE(ctypes.c_int, ctypes.c_void_p,
                                     ctypes.c_void_p)(lambda d, e: 0)
        x.XSetErrorHandler(self._err)
        self.root = x.XDefaultRootWindow(self.dpy)
        self.window = None
        self.poll_costs_ms = []

    def close(self):
        if getattr(self, "dpy", None):
            self.x11.XCloseDisplay(ctypes.c_void_p(self.dpy))
            self.dpy = None

    def _geometry(self, win):
        buf = ctypes.create_string_buffer(256)
        if not self.x11.XGetWindowAttributes(ctypes.c_void_p(self.dpy),
                                             ctypes.c_ulong(win), buf):
            return None
        vals = struct.unpack_from("<4i", buf.raw, 0)
        return (*vals, struct.unpack_from("<i", buf.raw, 92)[0])

    def find_window(self, min_w=400, min_h=300):
        root_r, parent_r = ctypes.c_ulong(), ctypes.c_ulong()
        children, n = ctypes.POINTER(ctypes.c_ulong)(), ctypes.c_uint()
        if not self.x11.XQueryTree(ctypes.c_void_p(self.dpy),
                                   ctypes.c_ulong(self.root),
                                   ctypes.byref(root_r), ctypes.byref(parent_r),
                                   ctypes.byref(children), ctypes.byref(n)):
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

    def focus(self):
        geo = self._geometry(self.window) if self.window else None
        if not geo or geo[4] != 2:
            self.window = None
            self.find_window()
        if not self.window:
            return False
        self.x11.XRaiseWindow(ctypes.c_void_p(self.dpy),
                              ctypes.c_ulong(self.window))
        self.x11.XSetInputFocus(ctypes.c_void_p(self.dpy),
                                ctypes.c_ulong(self.window), 2, 0)
        self.x11.XSync(ctypes.c_void_p(self.dpy), 0)
        return True

    def geometry(self):
        if not self.window:
            self.find_window()
        return self._geometry(self.window) if self.window else None

    # -- injection (each flushes; caller timestamps around the flush)
    def _keycode(self, name):
        ks = self.x11.XStringToKeysym(name.encode())
        code = self.x11.XKeysymToKeycode(ctypes.c_void_p(self.dpy), ks)
        if not code:
            raise RuntimeError(f"no keycode for {name!r}")
        return code

    def key(self, name, press):
        self.xtst.XTestFakeKeyEvent(ctypes.c_void_p(self.dpy),
                                    self._keycode(name), 1 if press else 0, 0)
        self.x11.XFlush(ctypes.c_void_p(self.dpy))

    def chord(self, *names):
        self.focus()
        for name in names:
            self.key(name, True)
            time.sleep(0.03)
        for name in reversed(names):
            self.key(name, False)
            time.sleep(0.03)

    def motion(self, x, y):
        self.xtst.XTestFakeMotionEvent(ctypes.c_void_p(self.dpy), -1,
                                       int(x), int(y), 0)
        self.x11.XFlush(ctypes.c_void_p(self.dpy))

    def button(self, press, btn=1):
        self.xtst.XTestFakeButtonEvent(ctypes.c_void_p(self.dpy), btn,
                                       1 if press else 0, 0)
        self.x11.XFlush(ctypes.c_void_p(self.dpy))

    _TYPE = {":": ("Shift_L", "semicolon"), "/": (None, "slash"),
             ".": (None, "period"), "-": (None, "minus"),
             "_": ("Shift_L", "minus"), "?": ("Shift_L", "slash")}

    def type_text(self, text):
        self.focus()
        for ch in text:
            if ch.isalnum():
                shift, name = (("Shift_L", ch.lower()) if ch.isupper()
                               else (None, ch))
            elif ch in self._TYPE:
                shift, name = self._TYPE[ch]
            else:
                raise RuntimeError(f"cannot type {ch!r}")
            if shift:
                self.key(shift, True)
            self.key(name, True)
            time.sleep(0.015)
            self.key(name, False)
            if shift:
                self.key(shift, False)
            time.sleep(0.015)

    # -- frame observation
    def region_bytes(self, x, y, w, h):
        """Raw ZPixmap bytes of a root region (BGRA, 32bpp under Xvfb)."""
        t0 = time.monotonic()
        img = self.x11.XGetImage(ctypes.c_void_p(self.dpy),
                                 ctypes.c_ulong(self.root),
                                 int(x), int(y), int(w), int(h),
                                 ctypes.c_ulong(0xFFFFFFFF), 2)  # ZPixmap
        if not img:
            return None
        # XImage LP64: w,h,xoffset,format @0..15, data* @16,
        # depth @40, bytes_per_line @44, bits_per_pixel @48
        header = ctypes.string_at(img, 56)
        data_ptr = struct.unpack_from("<Q", header, 16)[0]
        bpl = struct.unpack_from("<i", header, 44)[0]
        bpp = struct.unpack_from("<i", header, 48)[0]
        raw = ctypes.string_at(data_ptr, bpl * h) if data_ptr else b""
        self.x11.XDestroyImage(ctypes.c_void_p(img))
        self.poll_costs_ms.append((time.monotonic() - t0) * 1000)
        if bpp != 32:
            return raw
        # Strip row padding so hashes/diffs compare pixels only.
        row = w * 4
        if bpl == row:
            return raw
        return b"".join(raw[i * bpl:i * bpl + row] for i in range(h))

    def region_hash(self, region):
        raw = self.region_bytes(*region)
        return (hashlib.blake2b(raw[::32], digest_size=8).hexdigest()
                if raw else None)

    def wait_change(self, region, baseline, timeout=3.0, min_frac=0.0005,
                    t0=None):
        """ms until region differs from baseline bytes, or None (timeout).

        Diff = fraction of sampled bytes differing by >12. Sampling every
        16th byte keeps the compare cheap; a tab pill appearing/switching
        changes far more than min_frac of the tab bar.
        """
        t0 = t0 if t0 is not None else time.monotonic()
        base = baseline[::16]
        while time.monotonic() - t0 < timeout:
            raw = self.region_bytes(*region)
            if raw and len(raw) == len(baseline):
                cur = raw[::16]
                diff = sum(1 for a, b in zip(base, cur) if abs(a - b) > 12)
                if diff / max(1, len(base)) > min_frac:
                    return (time.monotonic() - t0) * 1000
            time.sleep(0.001)
        return None

    def xi_devices(self):
        """XI2 device list via libXi: [{id,name,use,classes}] or error str."""
        try:
            xi = load_lib("Xi")
        except OSError as e:
            return f"libXi unavailable: {e}"
        xi.XIQueryDevice.restype = ctypes.c_void_p
        xi.XIQueryDevice.argtypes = [ctypes.c_void_p, ctypes.c_int,
                                     ctypes.POINTER(ctypes.c_int)]
        n = ctypes.c_int(0)
        ptr = xi.XIQueryDevice(ctypes.c_void_p(self.dpy), 0, ctypes.byref(n))
        if not ptr:
            return "XIQueryDevice returned NULL"
        uses = {1: "master-pointer", 2: "master-keyboard", 3: "slave-pointer",
                4: "slave-keyboard", 5: "floating-slave"}
        # XIDeviceInfo LP64: id@0, name*@8, use@16, attachment@20,
        # enabled@24, num_classes@28, classes**@32 ; size 40
        out = []
        for i in range(n.value):
            base = ptr + i * 40
            raw = ctypes.string_at(base, 40)
            dev_id, = struct.unpack_from("<i", raw, 0)
            name_ptr, = struct.unpack_from("<Q", raw, 8)
            use, = struct.unpack_from("<i", raw, 16)
            ncls, = struct.unpack_from("<i", raw, 28)
            cls_ptr, = struct.unpack_from("<Q", raw, 32)
            name = ctypes.cast(name_ptr, ctypes.c_char_p).value
            classes = []
            for j in range(ncls):  # XIAnyClassInfo: type@0, sourceid@4
                cptr, = struct.unpack_from(
                    "<Q", ctypes.string_at(cls_ptr + j * 8, 8), 0)
                ctype, = struct.unpack_from(
                    "<i", ctypes.string_at(cptr, 4), 0)
                classes.append(ctype)  # 8 = XITouchClass
            out.append({"id": dev_id,
                        "name": name.decode(errors="replace") if name else "?",
                        "use": uses.get(use, use), "class_types": classes})
        xi.XIFreeDeviceInfo(ctypes.c_void_p(ptr))
        return out


class FrameSampler(threading.Thread):
    """Polls a region on its own X connection; records hash-change times."""

    def __init__(self, display, region):
        super().__init__(daemon=True)
        self.display, self.region = display, region
        self.stop_flag = threading.Event()
        self.changes = []   # monotonic times of distinct frames
        self.polls = 0

    def run(self):
        drv = X11(self.display)
        last = None
        try:
            while not self.stop_flag.is_set():
                h = drv.region_hash(self.region)
                self.polls += 1
                if h is not None and last is not None and h != last:
                    self.changes.append(time.monotonic())
                if h is not None:
                    last = h
                time.sleep(0.001)
        finally:
            drv.close()

    def summary(self, t_start, t_end):
        ts = [t for t in self.changes if t_start <= t <= t_end]
        intervals = [(b - a) * 1000 for a, b in zip(ts, ts[1:])]
        dur = max(0.001, t_end - t_start)
        return {"distinct_frames": len(ts),
                "frames_per_s": round(len(ts) / dur, 1),
                "polls": self.polls,
                "interval_ms": stats(intervals)}


# ------------------------------------------------------------------ misc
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


def grab(display, width, height, out_png):
    rc = subprocess.run(
        ["ffmpeg", "-y", "-loglevel", "error", "-f", "x11grab",
         "-video_size", f"{width}x{height}", "-i", f":{display}",
         "-frames:v", "1", str(out_png)],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=30)
    return rc.returncode == 0 and Path(out_png).is_file()


def crop_tab_bar(png, out_png, bar_h=104, markers=()):
    """Crop top strip (tab bar + toolbar) and optionally draw markers."""
    try:
        from PIL import Image, ImageDraw
    except ImportError:
        return False
    with Image.open(png) as im:
        crop = im.convert("RGB").crop((0, 0, im.width, min(bar_h, im.height)))
        if markers:
            d = ImageDraw.Draw(crop)
            for (mx, my, label) in markers:
                d.ellipse([mx - 7, my - 7, mx + 7, my + 7],
                          outline=(255, 60, 60), width=2)
                d.line([mx - 10, my, mx + 10, my], fill=(255, 60, 60), width=1)
                d.text((mx + 10, my - 6), label, fill=(255, 60, 60))
        crop.save(out_png)
    return True


def session_order(home):
    """Persisted tab order [(position,url,title)] or error string."""
    db = Path(home) / "shadowbrowser.db"
    if not db.is_file():
        return f"no db at {db}"
    try:
        con = sqlite3.connect(f"file:{db}?mode=ro", uri=True, timeout=5)
        rows = con.execute(
            "SELECT position,url,title FROM session_tabs ORDER BY position"
        ).fetchall()
        con.close()
        return [{"position": p, "url": u, "title": t} for p, u, t in rows]
    except sqlite3.Error as e:
        return f"sqlite error: {e}"


class Fixture(BaseHTTPRequestHandler):
    def do_GET(self):
        title, color = PAGES.get(self.path, ("404", "#000000"))
        body = (f"<!doctype html><title>{title}</title>"
                f"<body style='background:{color};color:#fff;"
                f"font:48px sans-serif'>{title}</body>").encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/html")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *a):
        pass


# ------------------------------------------------------------------ main
def main(argv=None):
    sys.stdout.reconfigure(line_buffering=True)
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--bin", default=str(ROOT / "target/release/shadowbrowser"))
    ap.add_argument("--out", help="output dir (default artifacts/qa-frame-latency/<ts>)")
    ap.add_argument("--runs", type=int, default=6, help="samples per latency probe")
    ap.add_argument("--engine", default="webkit",
                    choices=["webkit", "servo", "chromium", "auto"],
                    help="forced engine (chrome UI under test is the same)")
    ap.add_argument("--width", type=int, default=1280)
    ap.add_argument("--height", type=int, default=800)
    ap.add_argument("--tab-y", type=int, default=24, help="tab centre y (window-relative)")
    ap.add_argument("--tab-x0", type=int, default=108, help="first tab centre x")
    ap.add_argument("--tab-pitch", type=int, default=204, help="tab centre spacing")
    args = ap.parse_args(argv)

    binary = Path(args.bin)
    if not binary.is_file():
        print(f"LỖI: không thấy binary {binary}", file=sys.stderr)
        return 1
    apply_sysroot_env()
    stamp = datetime.now().strftime("%Y%m%d-%H%M%S")
    out = Path(args.out) if args.out else ROOT / "artifacts/qa-frame-latency" / stamp
    if not out.is_absolute():
        out = ROOT / out
    out.mkdir(parents=True, exist_ok=True)
    home = out / "shadow-home"
    home.mkdir(exist_ok=True)

    server = ThreadingHTTPServer(("127.0.0.1", 0), Fixture)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    base = f"http://127.0.0.1:{server.server_address[1]}"

    result = {
        "baseline": {"workspace_version": workspace_version(),
                     "binary": str(binary),
                     "binary_bytes": binary.stat().st_size,
                     "binary_mtime": datetime.fromtimestamp(
                         binary.stat().st_mtime).isoformat()},
        "environment": {"xvfb": f"{args.width}x{args.height}x24",
                        "fixture": base, "engine": f"{args.engine} (forced)"},
        "probes": {}, "screenshots": [], "notes": [],
    }
    result["environment"]["loadavg_start"] = [round(v, 2) for v in os.getloadavg()]
    print(f"baseline v{result['baseline']['workspace_version']} bin={binary} "
          f"loadavg={result['environment']['loadavg_start']}")
    print(f"out={out}")

    xvfb, display = start_xvfb(args.width, args.height)
    app = None
    drv = None
    try:
        if display is None:
            raise RuntimeError("Xvfb gave no display")
        # WEBKIT_DISABLE_SANDBOX...: WebKit's bwrap sandbox cannot see
        # the dev sysroot (helper spawn ENOENT, observed 2026-12-22);
        # QA-only, throwaway profile + loopback fixture pages.
        env = dict(os.environ, DISPLAY=f":{display}", SHADOW_HOME=str(home),
                   SHADOW_ROOT=str(ROOT), SHADOW_DEFAULT_ENGINE=args.engine,
                   LIBGL_ALWAYS_SOFTWARE="1",
                   WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS="1")
        app_log = open(out / "app.log", "w", encoding="utf-8")
        t_launch = time.monotonic()
        app = subprocess.Popen([str(binary), base + "/a"], cwd=ROOT, env=env,
                               stdout=app_log, stderr=subprocess.STDOUT,
                               start_new_session=True)
        drv = X11(display)
        result["touch"] = {"xi_devices": drv.xi_devices()}

        # -- startup: window mapped + tab bar non-blank
        geo = None
        deadline = time.monotonic() + 25
        while time.monotonic() < deadline:
            if app.poll() is not None:
                raise RuntimeError(f"app exited rc={app.poll()}, xem app.log")
            if drv.focus():
                geo = drv.geometry()
                if geo:
                    break
            time.sleep(0.1)
        if not geo:
            raise RuntimeError("window never mapped/focusable in 25s")
        wx, wy, ww, wh = geo[0], geo[1], geo[2], geo[3]
        result["environment"]["window_geometry"] = [wx, wy, ww, wh]
        tab_bar = (wx, wy, min(ww, 760), 52)  # tabs area only: cheaper polls
        tab_y = wy + args.tab_y
        tab_x = lambda i: wx + args.tab_x0 + i * args.tab_pitch  # noqa: E731
        markers = [(tab_x(i), tab_y, f"tab{i+1}") for i in range(3)]

        def wait_viewport_color(hexcolor, timeout=20):
            want = tuple(int(hexcolor[i:i + 2], 16) for i in (1, 3, 5))
            cx, cy = wx + ww // 2, wy + wh // 2
            end = time.monotonic() + timeout
            while time.monotonic() < end:
                raw = drv.region_bytes(cx - 4, cy - 4, 8, 8)
                if raw and len(raw) >= 4:
                    b, g, r = raw[0], raw[1], raw[2]
                    if (abs(r - want[0]) + abs(g - want[1])
                            + abs(b - want[2])) < 90:
                        return True
                time.sleep(0.1)
            return False

        if not wait_viewport_color(PAGES["/a"][1]):
            result["notes"].append("viewport /a colour never seen (slow load?)")
        result["probes"]["startup_to_viewport_ms"] = round(
            (time.monotonic() - t_launch) * 1000, 1)
        time.sleep(1.0)  # settle first paint / transitions

        def shot(name, with_markers=False):
            png = out / f"{name}.png"
            if grab(display, args.width, args.height, png):
                result["screenshots"].append(png.name)
                crop = out / f"tab-bar-{name}.png"
                if crop_tab_bar(png, crop,
                                markers=markers if with_markers else ()):
                    result["screenshots"].append(crop.name)
                return png
            result["notes"].append(f"screenshot failed: {name}")
            return None

        shot("01-single-tab", with_markers=True)

        # -- build 3 distinct tabs: /a (open), Ctrl+T -> /b, Ctrl+T -> /c
        for path in ("/b", "/c"):
            drv.chord("Control_L", "t")
            time.sleep(0.6)
            drv.chord("Control_L", "l")
            time.sleep(0.3)
            drv.type_text(base + path)
            drv.chord("Return")
            if not wait_viewport_color(PAGES[path][1]):
                result["notes"].append(f"viewport {path} colour never seen")
            time.sleep(0.5)
        shot("02-three-tabs", with_markers=True)
        result["session_before_drag"] = session_order(home)

        # -- idle frame check: tab bar should be static for 2 s
        sampler = FrameSampler(display, tab_bar)
        sampler.start()
        t0 = time.monotonic()
        time.sleep(2.0)
        t1 = time.monotonic()
        sampler.stop_flag.set()
        sampler.join(timeout=3)
        result["probes"]["idle_tab_bar_2s"] = sampler.summary(t0, t1)

        # -- key latency: Ctrl+T (tab appears) then Ctrl+W (tab closes)
        open_ms, close_ms = [], []
        for _ in range(args.runs):
            base_bytes = drv.region_bytes(*tab_bar)
            drv.focus()
            drv.key("Control_L", True)
            t_in = time.monotonic()
            drv.key("t", True)
            drv.key("t", False)  # release now: holding = auto-repeat tabs
            drv.key("Control_L", False)
            lat = drv.wait_change(tab_bar, base_bytes, timeout=3, t0=t_in)
            if lat is not None:
                open_ms.append(lat)
            time.sleep(0.7)
            base_bytes = drv.region_bytes(*tab_bar)
            drv.focus()
            drv.key("Control_L", True)
            t_in = time.monotonic()
            drv.key("w", True)
            drv.key("w", False)
            drv.key("Control_L", False)
            lat = drv.wait_change(tab_bar, base_bytes, timeout=3, t0=t_in)
            if lat is not None:
                close_ms.append(lat)
            time.sleep(0.7)
        result["probes"]["key_ctrl_t_new_tab_latency_ms"] = stats(open_ms)
        result["probes"]["key_ctrl_w_close_tab_latency_ms"] = stats(close_ms)

        # -- click latency: switch tab1 <-> tab3 (active pill moves)
        click_ms = []
        for i in range(args.runs):
            target = tab_x(0) if i % 2 == 0 else tab_x(2)
            drv.focus()
            drv.motion(target, tab_y)
            time.sleep(0.25)  # hover settle excluded from latency
            base_bytes = drv.region_bytes(*tab_bar)
            t_in = time.monotonic()
            drv.button(True)
            drv.button(False)
            lat = drv.wait_change(tab_bar, base_bytes, timeout=3, t0=t_in)
            if lat is not None:
                click_ms.append(lat)
            time.sleep(0.6)
        result["probes"]["click_tab_switch_latency_ms"] = stats(click_ms)
        shot("03-after-click-switch", with_markers=True)

        # -- hover sweep frame pacing: pointer across the tab strip
        sampler = FrameSampler(display, tab_bar)
        sampler.start()
        drv.focus()
        t0 = time.monotonic()
        steps = 60
        for i in range(steps + 1):
            x = tab_x(0) - 60 + (tab_x(2) + 60 - (tab_x(0) - 60)) * i / steps
            drv.motion(x, tab_y)
            time.sleep(1 / 60)
        t1 = time.monotonic()
        time.sleep(0.3)
        sampler.stop_flag.set()
        sampler.join(timeout=3)
        hover = sampler.summary(t0, t1 + 0.3)
        hover["injected_motion_events"] = steps + 1
        hover["injected_rate_hz"] = 60
        result["probes"]["hover_sweep_frames"] = hover

        # -- tab drag: press tab1, drag past tab3, hold, release.
        #    Sampler records whether the tab bar repaints during the drag
        #    (following tab / gap / insertion marker) or stays frozen.
        order_before = session_order(home)
        geo_before_drag = drv.geometry()
        sampler = FrameSampler(display, tab_bar)
        sampler.start()
        drv.focus()
        drv.motion(tab_x(0), tab_y)
        time.sleep(0.3)
        drv.button(True)
        time.sleep(0.15)
        t_drag0 = time.monotonic()
        drag_steps = 40
        x_from, x_to = tab_x(0), tab_x(2) + 90
        for i in range(1, drag_steps + 1):
            drv.motion(x_from + (x_to - x_from) * i / drag_steps, tab_y)
            time.sleep(0.02)  # ~50 Hz synthetic motion, 800 ms drag
            if i == drag_steps // 2:
                shot("04-mid-drag")
        time.sleep(0.3)  # hold at drop point
        t_release = time.monotonic()
        drv.button(False)
        time.sleep(0.8)
        t_drag1 = time.monotonic()
        sampler.stop_flag.set()
        sampler.join(timeout=3)
        drag_frames = sampler.summary(t_drag0, t_release)
        drag_frames["injected_motion_events"] = drag_steps
        drag_frames["drag_duration_ms"] = round((t_release - t_drag0) * 1000, 1)
        drag_frames["frames_after_release_800ms"] = sampler.summary(
            t_release, t_drag1)["distinct_frames"]
        result["probes"]["tab_drag_frames"] = drag_frames
        shot("05-after-drag", with_markers=True)
        time.sleep(1.6)  # session save tick is 1 s
        order_after = session_order(home)
        result["session_after_drag"] = order_after
        urls = lambda o: [r["url"] for r in o] if isinstance(o, list) else o  # noqa: E731
        result["probes"]["tab_drag_reordered"] = (
            urls(order_before) != urls(order_after)
            if isinstance(order_before, list) and isinstance(order_after, list)
            else None)
        result["probes"]["tab_drag_order_before"] = urls(order_before)
        result["probes"]["tab_drag_order_after"] = urls(order_after)
        geo_after_drag = drv.geometry()
        # No tab-drag handler => the headerbar drag moves the whole
        # window (observed v0.4.12). Report it; do not hide it.
        result["probes"]["window_geometry_before_drag"] = (
            list(geo_before_drag[:4]) if geo_before_drag else None)
        result["probes"]["window_geometry_after_drag"] = (
            list(geo_after_drag[:4]) if geo_after_drag else None)
        if geo_before_drag and geo_after_drag:
            result["probes"]["window_moved_px"] = [
                geo_after_drag[0] - geo_before_drag[0],
                geo_after_drag[1] - geo_before_drag[1]]

        # -- touch verdict from XI enumeration
        devs = result["touch"]["xi_devices"]
        has_touch = isinstance(devs, list) and any(
            8 in d.get("class_types", []) for d in devs)
        result["touch"]["verdict"] = (
            "touch device present" if has_touch else
            "BLOCKED: no XI touch class under bare Xvfb and XTest has no "
            "touch injection API; pointer drag above is the proxy, true "
            "touch drag needs a real device / uinput+Wayland session")
        result["probes"]["xgetimage_poll_cost_ms"] = stats(drv.poll_costs_ms)
        result["alive_at_end"] = app.poll() is None
    except Exception as e:  # report, don't lose partial results
        result["error"] = f"{type(e).__name__}: {e}"
        print(f"LỖI: {result['error']}", file=sys.stderr)
    finally:
        if drv:
            drv.close()
        stop_proc(app)
        stop_proc(xvfb)
        server.shutdown()

    result["environment"]["loadavg_end"] = [round(v, 2) for v in os.getloadavg()]
    (out / "summary.json").write_text(
        json.dumps(result, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    (out / "report.md").write_text(render_report(result), encoding="utf-8")
    print(json.dumps(result["probes"], indent=2, ensure_ascii=False))
    print(f"touch: {result.get('touch', {}).get('verdict', '?')}")
    print(f"report: {out / 'report.md'}")
    return 1 if "error" in result else 0


def _fmt(s):
    if not s:
        return "n/a (no samples — input produced no visible change?)"
    return (f"median {s['median']} ms, p95 {s['p95']}, "
            f"min {s['min']}, max {s['max']}, n={s['n']}")


def render_report(r):
    p = r.get("probes", {})
    lines = [
        f"# QA frame/input/tab-drag — baseline v{r['baseline']['workspace_version']}",
        "",
        f"- Binary: `{r['baseline']['binary']}` "
        f"({r['baseline']['binary_bytes']} B, mtime {r['baseline']['binary_mtime']})",
        f"- Xvfb {r['environment']['xvfb']}, window "
        f"{r['environment'].get('window_geometry')}, engine {r['environment']['engine']}, "
        "fixture pages /a /b /c (distinct title+colour) on loopback.",
        f"- Loadavg máy trợ lý: start {r['environment'].get('loadavg_start')} "
        f"end {r['environment'].get('loadavg_end')} (swarm song song => số "
        "latency là cận trên trong điều kiện tranh CPU).",
        "- Latency = XTest flush → first changed tab-bar pixels via "
        "XGetImage polling (upper bound, includes ≤1 poll interval; "
        f"poll cost {_fmt(p.get('xgetimage_poll_cost_ms'))}).",
        "",
        "## Kết quả",
        "",
        f"- Startup → viewport frame: {p.get('startup_to_viewport_ms')} ms",
        f"- Ctrl+T new-tab latency: {_fmt(p.get('key_ctrl_t_new_tab_latency_ms'))}",
        f"- Ctrl+W close-tab latency: {_fmt(p.get('key_ctrl_w_close_tab_latency_ms'))}",
        f"- Click tab-switch latency: {_fmt(p.get('click_tab_switch_latency_ms'))}",
        f"- Idle tab bar 2 s: {p.get('idle_tab_bar_2s')}",
        f"- Hover sweep (60 Hz injected): {p.get('hover_sweep_frames')}",
        f"- Tab drag frames: {p.get('tab_drag_frames')}",
        f"- Tab drag reordered (session DB): **{p.get('tab_drag_reordered')}**",
        f"- Window moved by tab drag: {p.get('window_moved_px')} px "
        f"({p.get('window_geometry_before_drag')} -> "
        f"{p.get('window_geometry_after_drag')})",
        f"  - before: {p.get('tab_drag_order_before')}",
        f"  - after:  {p.get('tab_drag_order_after')}",
        f"- Touch drag: {r.get('touch', {}).get('verdict')}",
        f"  - XI devices: {r.get('touch', {}).get('xi_devices')}",
        "",
        "## Screenshots",
        "",
        *[f"- `{s}`" for s in r.get("screenshots", [])],
        "",
        "## Giới hạn Xvfb (không suy ra máy thật)",
        "",
        "- Software-GL, không compositor/VSync/refresh thật (màn PC 75 Hz); "
        "frame pacing ở đây là nhịp repaint của GTK dưới Xvfb, không phải "
        "nhịp trình bày trên Wayland + R7 430.",
        "- XTest bỏ qua evdev/libinput/Wayland: không có độ trễ thiết bị, "
        "không có touch thật, motion đều giả tạo 50–60 Hz.",
        "- CPU là VM trợ lý, không phải i3-4350; số tuyệt đối chỉ so "
        "trước/sau trên cùng máy này.",
        "- Latency gồm chi phí poll XGetImage (xem trên) nên là cận trên.",
    ]
    if r.get("notes"):
        lines += ["", "## Notes", "", *[f"- {n}" for n in r["notes"]]]
    if r.get("error"):
        lines += ["", f"## ERROR\n\n{r['error']}"]
    return "\n".join(lines) + "\n"


if __name__ == "__main__":
    sys.exit(main())
