#!/usr/bin/env python3
"""ShadowBrowser QA / performance runner (stdlib only, no network).

Stages (each PASS / FAIL / BLOCKED / SKIP / WARN, with a log file):
  env            toolchain, Xvfb, pkg-config deps, disk/RAM, engine binaries
                 (+ missing shared libs via ldd), source completeness
  fixture        scripts/dev-fixture-server.py --self-test (all routes)
  core-tests     cargo test -p shadow-core
  build          cargo build -p shadowbrowser (debug; --release for release)
  engines-tests  cargo test -p shadowbrowser --test engines
  cli-smoke      --help / doctor / resolve against the fixture server,
                 with cold-start timings (median of 3)
  probe          `probe servo /light` + `probe cef /heavy` screenshots
                 (only when the engine binary + its libs are present)
  gui            launch the GUI under Xvfb once per engine (Servo /light,
                 WebKitGTK /light, CEF /heavy; --gui-engines to subset),
                 screenshot via ffmpeg x11grab, fail if any engine's page
                 viewport is flat (1x1-overlay regression guard), sample
                 the whole process tree (RSS/PSS sum, CPU) per engine and
                 time-to-first-viewport-frame
  gui-long       long interactive WebKit session(s) under Xvfb, keys
                 injected via XTest (ctypes libXtst, no xdotool needed):
                 tab 2 (Ctrl+T + navigate /second), tab switching
                 (Ctrl+1/Ctrl+2), window resize (XResizeWindow),
                 vertical tabs (Ctrl+Alt+V), split (Ctrl+Alt+S),
                 command palette (Ctrl+Shift+P), home (Ctrl+L +
                 shadow://home), main menu (XTest click on the ⋮
                 MenuButton; Alt+F/F10 are bound but not wired yet),
                 omnibox suggestions (Ctrl+L + type), and a second session
                 for tab sleep/wake (SHADOW_MAX_AWAKE_BG=0 +
                 SHADOW_TAB_SLEEP_SECS=15, wake with Ctrl+1). Every step
                 is screenshotted (gui-long-*.png), image-diffed against
                 the previous step, and RAM/CPU is sampled per phase

BLOCKED means "this machine cannot run it" (missing system -dev packages,
engine libs, incomplete source tree) — the report says exactly what to
install. FAIL means it ran and broke. Exit code is 1 on any FAIL or
BLOCKED unless --allow-blocked is given.

Usage:
  python3 scripts/qa.py                 # full run
  python3 scripts/qa.py --quick         # env + fixture + CLI if binary exists
  python3 scripts/qa.py --skip-gui --release --out artifacts/qa/manual
  scripts/qa.sh --quick                 # same, via wrapper

Output: <out>/report.md, <out>/summary.json, <out>/logs/*.log, screenshots.
Default <out> is artifacts/qa/<timestamp> (gitignored). Nothing is deleted;
if target/ grows past --target-cap-gb the build stage is BLOCKED instead
of cleaning anything.
"""
import argparse
import ctypes
import ctypes.util
import json
import os
import re
import shutil
import signal
import struct
import subprocess
import sys
import time
import urllib.request
from datetime import datetime
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PASS, FAIL, BLOCKED, SKIP, WARN = "PASS", "FAIL", "BLOCKED", "SKIP", "WARN"

APT_HINT = (". scripts/dev-env.sh  # no-sudo sysroot in target/sysroot, "
            "see docs/BUILD.md; or: sudo apt install libgtk-3-dev "
            "libwebkit2gtk-4.1-dev libsoup-3.0-dev libdbus-1-dev pkg-config")


# ------------------------------------------------------------------ helpers

def apply_sysroot_env():
    """Prepend target/sysroot (scripts/dev-env.sh) to the build env.

    Returns the sysroot Path when one was built, else None. Mutating
    os.environ makes every subprocess (pkg-config checks, cargo, the
    GUI binary) inherit PKG_CONFIG_PATH / LIBRARY_PATH /
    LD_LIBRARY_PATH, so QA works even when dev-env.sh was not sourced
    in the calling shell. Already-present entries are not duplicated.
    """
    sysroot = Path(os.environ.get("SHADOW_SYSROOT") or ROOT / "target/sysroot")
    pc_dirs = sorted(sysroot.glob("usr/lib/*/pkgconfig"))
    if not any((d / "webkit2gtk-4.1.pc").is_file() for d in pc_dirs):
        return None
    lib_dirs = [d.parent for d in pc_dirs]
    if (sysroot / "usr/share/pkgconfig").is_dir():
        pc_dirs.append(sysroot / "usr/share/pkgconfig")

    def prepend(var, paths):
        cur = [p for p in os.environ.get(var, "").split(":") if p]
        for p in reversed([str(p) for p in paths]):
            if p not in cur:
                cur.insert(0, p)
        os.environ[var] = ":".join(cur)

    prepend("PKG_CONFIG_PATH", pc_dirs)
    prepend("LIBRARY_PATH", lib_dirs)
    prepend("LD_LIBRARY_PATH", lib_dirs)
    for lib_dir in lib_dirs:
        helpers = lib_dir / "webkit2gtk-4.1"
        if helpers.is_dir():
            os.environ.setdefault("WEBKIT_EXEC_PATH", str(helpers))
    # servoshell loads libEGL from the sysroot, but glvnd only searches
    # /usr/share/glvnd/egl_vendor.d for the Mesa vendor JSON; without
    # system libegl-mesa0 EGL finds no platform and surfman panics
    # (exit 101) under Xvfb. Point glvnd at the sysroot copy.
    egl_vendor = sysroot / "usr/share/glvnd/egl_vendor.d"
    if egl_vendor.is_dir():
        prepend("__EGL_VENDOR_LIBRARY_DIRS", [egl_vendor])
    os.environ.setdefault("SHADOW_SYSROOT", str(sysroot))
    return sysroot


def find_cargo():
    for cand in (os.environ.get("CARGO"), shutil.which("cargo"),
                 str(Path.home() / ".cargo/bin/cargo")):
        if cand and Path(cand).is_file() and os.access(cand, os.X_OK):
            return cand
    return None


def run(cmd, timeout=120, env=None, cwd=ROOT):
    """Run a command, return (returncode, combined_output, seconds)."""
    t0 = time.monotonic()
    try:
        proc = subprocess.run(cmd, cwd=cwd, env=env, timeout=timeout,
                              stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                              text=True, errors="replace")
        return proc.returncode, proc.stdout, time.monotonic() - t0
    except subprocess.TimeoutExpired as e:
        out = (e.stdout or b"")
        if isinstance(out, bytes):
            out = out.decode("utf-8", "replace")
        return 124, out + f"\n[qa] TIMEOUT after {timeout}s: {cmd}\n", time.monotonic() - t0
    except OSError as e:
        return 127, f"[qa] cannot run {cmd}: {e}\n", time.monotonic() - t0


def dir_size(path):
    total = 0
    if not path.exists():
        return 0
    for p in path.rglob("*"):
        try:
            if p.is_file() and not p.is_symlink():
                total += p.stat().st_size
        except OSError:
            pass
    return total


def fmt_bytes(n):
    for unit in ("B", "KiB", "MiB", "GiB"):
        if n < 1024 or unit == "GiB":
            return f"{n:.1f} {unit}" if unit != "B" else f"{n} B"
        n /= 1024.0


def missing_libs(binary):
    """Shared libraries ldd reports as 'not found' (empty list = runnable)."""
    if not Path(binary).exists():
        return None
    rc, out, _ = run(["ldd", str(binary)], timeout=30)
    libs = []
    for line in out.splitlines():
        m = re.match(r"\s*(\S+)\s+=>\s+not found", line)
        if m:
            libs.append(m.group(1))
    return libs


def png_info(path):
    """(width, height, size) or None if not a PNG."""
    try:
        data = Path(path).read_bytes()[:33]
        size = Path(path).stat().st_size
    except OSError:
        return None
    if len(data) < 24 or data[:8] != b"\x89PNG\r\n\x1a\n":
        return None
    w, h = struct.unpack(">II", data[16:24])
    return w, h, size


def png_nonblank(path):
    """True/False via PIL if available, else file-size heuristic."""
    try:
        from PIL import Image
        with Image.open(path) as img:
            small = img.convert("RGB").resize((64, 40))
            colors = small.getcolors(maxcolors=64 * 40)
            return colors is not None and len(colors) > 8
    except Exception:
        info = png_info(path)
        return bool(info and info[2] > 8000)


def png_viewport_stats(path):
    """Colour stats of the page area (below the chrome, y>=20%).

    Returns {"colors": n, "dominant_pct": float, "dominant_rgb": "#rrggbb",
    "blank": bool} or None when PIL is unavailable. The whole-window
    non-blank check passes on chrome UI alone even when the engine
    viewport renders nothing (observed 2026-12-21: Servo, CEF and
    WebKitGTK pages all black under Xvfb while titles loaded and probe
    PNGs were fine; root cause was a GtkOverlay main child hidden before
    first allocation, pinning every engine widget at 1x1). This is the
    regression guard for that bug: a real page has many colours and no
    single colour covering >99.5% of the viewport.
    """
    try:
        from PIL import Image
        with Image.open(path) as img:
            rgb = img.convert("RGB")
            w, h = rgb.size
            region = rgb.crop((0, int(h * 0.2), w, h))
            colors = region.getcolors(maxcolors=w * h)
            total = region.size[0] * region.size[1]
            if colors is None:  # more colours than pixels asked for: rich
                return {"colors": None, "dominant_pct": None,
                        "dominant_rgb": None, "blank": False}
            count, rgb_val = max(colors)
            pct = 100.0 * count / total
            return {"colors": len(colors),
                    "dominant_pct": round(pct, 2),
                    "dominant_rgb": "#%02x%02x%02x" % rgb_val,
                    "blank": len(colors) <= 8 or pct > 99.5}
    except Exception:
        return None


def png_viewport_blank(path):
    """True if the page viewport is one flat colour (see stats above)."""
    stats = png_viewport_stats(path)
    return None if stats is None else stats["blank"]


def _app_background_viewport(stats):
    """Fixture pages are white; a viewport dominated by the app
    background #0d1017 means the engine widget never presented, even
    when chrome anti-aliasing pushes the colour count past the flat
    check (observed 2026-12-22: sleep session tab 1, #0d1017 81%)."""
    return bool(stats and stats.get("dominant_rgb") == "#0d1017"
                and (stats.get("dominant_pct") or 0) > 50)


def png_diff_pct(path_a, path_b):
    """% of pixels that changed between two screenshots (None w/o PIL).

    Both frames are downscaled to 320x200 first so a blinking caret or
    clock does not dominate, while a tab switch / sidebar / split /
    palette overlay changes whole regions. A pixel counts as changed
    when any channel moves by >12/255.
    """
    try:
        from PIL import Image, ImageChops
        with Image.open(path_a) as a, Image.open(path_b) as b:
            size = (320, 200)
            diff = ImageChops.difference(a.convert("RGB").resize(size),
                                         b.convert("RGB").resize(size))
            px = list(diff.getdata())
            changed = sum(1 for r, g, bl in px if max(r, g, bl) > 12)
            return round(100.0 * changed / len(px), 3)
    except Exception:
        return None


class X11Driver:
    """Minimal X11/XTest driver (ctypes, stdlib only) for gui-long.

    No xdotool/wmctrl dependency: libX11 + libXtst ship with the X
    client stack GTK already needs. Under bare Xvfb there is no window
    manager, so the app window is the largest mapped child of root;
    focus is set explicitly with XSetInputFocus before injecting keys.
    """

    def __init__(self, display):
        self.display = display
        x11_name = ctypes.util.find_library("X11") or "libX11.so.6"
        xtst_name = ctypes.util.find_library("Xtst") or "libXtst.so.6"
        self.x11 = ctypes.CDLL(x11_name)
        self.xtst = ctypes.CDLL(xtst_name)
        x = self.x11
        x.XOpenDisplay.restype = ctypes.c_void_p
        x.XOpenDisplay.argtypes = [ctypes.c_char_p]
        x.XDefaultRootWindow.restype = ctypes.c_ulong
        x.XDefaultRootWindow.argtypes = [ctypes.c_void_p]
        x.XStringToKeysym.restype = ctypes.c_ulong
        x.XStringToKeysym.argtypes = [ctypes.c_char_p]
        x.XKeysymToKeycode.restype = ctypes.c_ubyte
        x.XKeysymToKeycode.argtypes = [ctypes.c_void_p, ctypes.c_ulong]
        self.xtst.XTestFakeKeyEvent.argtypes = [
            ctypes.c_void_p, ctypes.c_uint, ctypes.c_int, ctypes.c_ulong]
        self.xtst.XTestFakeMotionEvent.argtypes = [
            ctypes.c_void_p, ctypes.c_int, ctypes.c_int, ctypes.c_int,
            ctypes.c_ulong]
        self.xtst.XTestFakeButtonEvent.argtypes = [
            ctypes.c_void_p, ctypes.c_uint, ctypes.c_int, ctypes.c_ulong]
        self.dpy = x.XOpenDisplay(f":{display}".encode())
        if not self.dpy:
            raise RuntimeError(f"XOpenDisplay :{display} failed")
        # Default X error handler exits the whole QA process on e.g.
        # BadMatch from XSetInputFocus on a not-yet-viewable window
        # (observed 2026-12-22). Swallow X errors; step diffs are the
        # real assertion.
        self._err_handler = ctypes.CFUNCTYPE(
            ctypes.c_int, ctypes.c_void_p, ctypes.c_void_p)(
            lambda dpy, err: 0)
        x.XSetErrorHandler(self._err_handler)
        self.root = x.XDefaultRootWindow(self.dpy)
        self.window = None

    def close(self):
        if getattr(self, "dpy", None):
            self.x11.XCloseDisplay(ctypes.c_void_p(self.dpy))
            self.dpy = None

    def _geometry(self, win):
        """(x, y, w, h, map_state) or None. XWindowAttributes starts
        with int x, y, width, height; map_state sits at offset 92 on
        LP64 (after pointers) — read generously and only trust w/h."""
        buf = ctypes.create_string_buffer(256)
        ok = self.x11.XGetWindowAttributes(
            ctypes.c_void_p(self.dpy), ctypes.c_ulong(win), buf)
        if not ok:
            return None
        vals = struct.unpack_from("<4i", buf.raw, 0)
        map_state = struct.unpack_from("<i", buf.raw, 92)[0]
        return (*vals, map_state)  # x, y, width, height, map_state

    def find_window(self, min_w=400, min_h=300):
        """Largest root child big enough to be the app window."""
        root_ret = ctypes.c_ulong()
        parent_ret = ctypes.c_ulong()
        children = ctypes.POINTER(ctypes.c_ulong)()
        n = ctypes.c_uint()
        ok = self.x11.XQueryTree(
            ctypes.c_void_p(self.dpy), ctypes.c_ulong(self.root),
            ctypes.byref(root_ret), ctypes.byref(parent_ret),
            ctypes.byref(children), ctypes.byref(n))
        if not ok:
            return None
        best, best_area = None, 0
        try:
            for i in range(n.value):
                win = children[i]
                geo = self._geometry(win)
                # map_state 2 = IsViewable; focusing an unmapped
                # window is BadMatch.
                if geo and geo[4] == 2 and geo[2] >= min_w and geo[3] >= min_h:
                    area = geo[2] * geo[3]
                    if area > best_area:
                        best, best_area = win, area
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
        # RevertToParent=2, CurrentTime=0
        self.x11.XSetInputFocus(ctypes.c_void_p(self.dpy),
                                ctypes.c_ulong(self.window), 2, 0)
        self.x11.XSync(ctypes.c_void_p(self.dpy), 0)
        return True

    def geometry(self):
        if not self.window:
            self.find_window()
        return self._geometry(self.window) if self.window else None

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
        if not keysym:
            raise RuntimeError(f"unknown keysym {name!r}")
        code = self.x11.XKeysymToKeycode(ctypes.c_void_p(self.dpy), keysym)
        if not code:
            raise RuntimeError(f"no keycode for {name!r}")
        return code

    def _fake(self, name, press):
        self.xtst.XTestFakeKeyEvent(ctypes.c_void_p(self.dpy),
                                    self._keycode(name),
                                    1 if press else 0, 0)
        self.x11.XFlush(ctypes.c_void_p(self.dpy))

    def chord(self, *names):
        """Press keys in order, release in reverse (e.g. Control_L, t)."""
        self.focus()
        for name in names:
            self._fake(name, True)
            time.sleep(0.03)
        for name in reversed(names):
            self._fake(name, False)
            time.sleep(0.03)

    def click(self, x, y):
        """Real pointer click at root coordinates via XTest."""
        self.focus()
        self.xtst.XTestFakeMotionEvent(
            ctypes.c_void_p(self.dpy), -1, int(x), int(y), 0)
        self.x11.XFlush(ctypes.c_void_p(self.dpy))
        time.sleep(0.15)
        for press in (1, 0):
            self.xtst.XTestFakeButtonEvent(
                ctypes.c_void_p(self.dpy), 1, press, 0)
            self.x11.XFlush(ctypes.c_void_p(self.dpy))
            time.sleep(0.1)
        return True

    def click_menu_button(self):
        """Click the ⋮ main-menu MenuButton in the headerbar.

        It is packed at the headerbar's end, left of the window
        controls (- □ ×): ~172 px from the window's right edge and
        ~28 px below its top at the gui-long window size (1240×830,
        verified against the 2026-12-21/22 screenshots). Alt+F/F10
        (OpenMenu) are bound in the shortcut registry but return
        false in viewport_shortcut, so a real click is the only
        honest way to open the menu today.
        """
        geo = self.geometry()
        if not geo:
            return False
        x, y, w, _h, _map = geo
        return self.click(x + w - 172, y + 28)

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
                raise RuntimeError(f"cannot type {ch!r} via XTest map")
            if shift:
                self._fake(shift, True)
            self._fake(name, True)
            time.sleep(0.015)
            self._fake(name, False)
            if shift:
                self._fake(shift, False)
            time.sleep(0.015)


class Stage:
    def __init__(self, name):
        self.name = name
        self.status = SKIP
        self.seconds = 0.0
        self.summary = ""
        self.details = []
        self.metrics = {}

    def to_dict(self):
        return {"name": self.name, "status": self.status,
                "seconds": round(self.seconds, 2), "summary": self.summary,
                "details": self.details, "metrics": self.metrics}


class QA:
    def __init__(self, args):
        self.args = args
        self.stages = []
        self.sysroot = apply_sysroot_env()
        self.cargo = find_cargo()
        self.binary = self._find_binary()
        self.fixture_proc = None
        self.fixture_base = None
        stamp = datetime.now().strftime("%Y%m%d-%H%M%S")
        self.out = Path(args.out) if args.out else ROOT / "artifacts/qa" / stamp
        if not self.out.is_absolute():
            self.out = ROOT / self.out
        (self.out / "logs").mkdir(parents=True, exist_ok=True)

    def _find_binary(self):
        if self.args.bin:
            return Path(self.args.bin)
        if os.environ.get("SHADOW_BIN"):
            return Path(os.environ["SHADOW_BIN"])
        profile = "release" if self.args.release else "debug"
        cand = ROOT / "target" / profile / "shadowbrowser"
        if cand.is_file():
            return cand
        other = ROOT / "target" / ("debug" if profile == "release" else "release") / "shadowbrowser"
        return other if other.is_file() else cand

    def log(self, stage, text):
        (self.out / "logs" / f"{stage.name}.log").write_text(text, encoding="utf-8")

    def add(self, stage):
        self.stages.append(stage)
        print(f"[{stage.status:7}] {stage.name:14} {stage.seconds:6.1f}s  {stage.summary}")
        for d in stage.details:
            print(f"           {d}")
        return stage

    # ------------------------------------------------------------- fixture
    def start_fixture(self):
        cmd = [sys.executable, str(ROOT / "scripts/dev-fixture-server.py"),
               str(self.args.fixture_port), "--quiet"]
        self.fixture_proc = subprocess.Popen(
            cmd, cwd=ROOT, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
            text=True, start_new_session=True)
        # Port 0 => server prints the real one; fixed port => use it directly.
        port = self.args.fixture_port
        if port == 0:
            line = self.fixture_proc.stdout.readline()
            m = re.search(r":(\d+)/", line or "")
            if not m:
                raise RuntimeError(f"fixture server did not report a port: {line!r}")
            port = int(m.group(1))
        self.fixture_base = f"http://127.0.0.1:{port}"
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            try:
                with urllib.request.urlopen(self.fixture_base + "/health", timeout=2) as r:
                    if r.status == 200:
                        return self.fixture_base
            except OSError:
                time.sleep(0.1)
        raise RuntimeError("fixture server did not become healthy")

    def stop_fixture(self):
        if self.fixture_proc and self.fixture_proc.poll() is None:
            try:
                os.killpg(self.fixture_proc.pid, signal.SIGTERM)
                self.fixture_proc.wait(timeout=5)
            except (ProcessLookupError, subprocess.TimeoutExpired):
                try:
                    os.killpg(self.fixture_proc.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
        self.fixture_proc = None

    # --------------------------------------------------------------- stages
    def stage_env(self):
        st = Stage("env")
        t0 = time.monotonic()
        lines = []
        blockers = []

        def note(label, value):
            lines.append(f"{label}: {value}")
            st.details.append(f"{label}: {value}")

        note("python", sys.version.split()[0])
        note("sysroot", str(self.sysroot) if self.sysroot
             else "none (system dev packages or scripts/dev-env.sh)")
        if self.cargo:
            rc, out, _ = run([self.cargo, "--version"], timeout=30)
            note("cargo", f"{out.strip()} ({self.cargo})")
        else:
            note("cargo", "NOT FOUND")
            blockers.append("cargo not found (install rustup or set CARGO)")
        for tool in ("Xvfb", "ffmpeg", "pkg-config", "curl"):
            note(tool, shutil.which(tool) or "NOT FOUND")
        if not shutil.which("Xvfb"):
            blockers.append("Xvfb missing (GUI stage): sudo apt install xvfb")
        for mod in ("gtk+-3.0", "webkit2gtk-4.1", "dbus-1"):
            rc, out, _ = run(["pkg-config", "--modversion", mod], timeout=30)
            note(f"pkg-config {mod}", out.strip() if rc == 0 else "MISSING")
            if rc != 0:
                blockers.append(f"{mod} dev package missing -> {APT_HINT}")
        # Source completeness: every `pub mod x;` in lib.rs must exist.
        lib_rs = ROOT / "crates/shadowbrowser/src/lib.rs"
        if lib_rs.is_file():
            for mod in re.findall(r"pub mod (\w+);", lib_rs.read_text()):
                src = ROOT / "crates/shadowbrowser/src"
                if not (src / f"{mod}.rs").is_file() and not (src / mod / "mod.rs").is_file():
                    note(f"module {mod}", "MISSING SOURCE")
                    blockers.append(
                        f"crates/shadowbrowser/src/{mod}.rs (or {mod}/mod.rs) does not "
                        f"exist yet — lib.rs declares `pub mod {mod};`")
        servo = ROOT / "engines/servo/servo/servoshell"
        cef = ROOT / "dist/cef/shadow-cef"
        for label, path in (("servoshell", servo), ("shadow-cef", cef)):
            if path.is_file():
                libs = missing_libs(path) or []
                note(label, f"{fmt_bytes(path.stat().st_size)}"
                            + (f", missing libs: {', '.join(libs)}" if libs else ", libs OK"))
                if libs:
                    blockers.append(f"{label} cannot start here, missing: {', '.join(libs)}")
            else:
                note(label, "NOT PRESENT")
                blockers.append(f"{label} not present at {path.relative_to(ROOT)}")
        cef_lib = ROOT / "dist/cef/libcef.so"
        note("libcef.so", "resolves" if cef_lib.exists() else
             "BROKEN/absent (symlink target not on this machine?)")
        if not cef_lib.exists():
            blockers.append("dist/cef/libcef.so does not resolve on this machine")
        disk = shutil.disk_usage(ROOT)
        note("disk free", fmt_bytes(disk.free))
        note("target/", fmt_bytes(dir_size(ROOT / "target")))
        try:
            mem = {}
            for line in Path("/proc/meminfo").read_text().splitlines():
                k, _, v = line.partition(":")
                mem[k] = int(v.split()[0]) * 1024
            note("RAM total/avail",
                 f"{fmt_bytes(mem.get('MemTotal', 0))} / {fmt_bytes(mem.get('MemAvailable', 0))}")
            st.metrics["ram_total_bytes"] = mem.get("MemTotal")
            st.metrics["ram_available_bytes"] = mem.get("MemAvailable")
        except (OSError, ValueError, IndexError):
            pass
        note("cpus", str(os.cpu_count()))
        st.metrics["blockers"] = blockers
        st.status = WARN if blockers else PASS
        st.summary = (f"{len(blockers)} blocker(s) on this machine" if blockers
                      else "toolchain + engines look complete")
        st.seconds = time.monotonic() - t0
        self.log(st, "\n".join(lines) + "\n\nBlockers:\n" +
                 "\n".join(f"- {b}" for b in blockers) + "\n")
        return self.add(st)

    def stage_fixture(self):
        st = Stage("fixture")
        rc, out, secs = run([sys.executable,
                             str(ROOT / "scripts/dev-fixture-server.py"), "--self-test"],
                            timeout=120)
        st.seconds = secs
        self.log(st, out)
        m = re.search(r"(\d+)/(\d+) PASS", out)
        st.status = PASS if rc == 0 else FAIL
        st.summary = f"route self-test {m.group(0) if m else 'failed'}"
        return self.add(st)

    def _display_env(self):
        """Env extra giving CEF a display, plus the Xvfb proc to stop.

        CefInitialize fails headless ("CefInitialize failed" fatal from the
        helper), so probe/engines-tests need DISPLAY just like the GUI
        stage. Reuse a real display when present; otherwise start Xvfb.
        Returns ({}, None) when neither is available (stage then reports
        the engine's own failure, unchanged)."""
        if os.environ.get("DISPLAY") or os.environ.get("WAYLAND_DISPLAY"):
            return {}, None
        if not shutil.which("Xvfb"):
            return {}, None
        proc, display = start_xvfb(1280, 800)
        if display is None:
            stop_proc(proc)
            return {}, None
        return {"DISPLAY": f":{display}", "LIBGL_ALWAYS_SOFTWARE": "1"}, proc

    def _cargo_stage(self, name, cmd, timeout, defer_add=False, env_extra=None):
        st = Stage(name)
        if not self.cargo:
            st.status, st.summary = BLOCKED, "cargo not found"
            return st if defer_add else self.add(st)
        env = dict(os.environ, **(env_extra or {}))
        if self.args.require_engines:
            env["SHADOW_REQUIRE_ENGINES"] = "1"
        rc, out, secs = run(cmd, timeout=timeout, env=env)
        st.seconds = secs
        self.log(st, out)
        if rc == 0:
            st.status, st.summary = PASS, "ok"
            return st if defer_add else self.add(st)
        blocker = classify_build_failure(out)
        if blocker:
            st.status, st.summary = BLOCKED, blocker
        else:
            st.status = FAIL
            tail = [l for l in out.splitlines() if "error" in l.lower()][:3]
            st.summary = "; ".join(tail) or f"exit {rc} (see logs/{name}.log)"
        return st if defer_add else self.add(st)

    def stage_core_tests(self):
        cmd = [self.cargo, "test", "-p", "shadow-core", "-j", str(self.args.jobs)]
        st = self._cargo_stage("core-tests", cmd, timeout=1200, defer_add=True)
        self._count_tests(st)
        return self.add(st)

    def stage_build(self):
        st = Stage("build")
        target = ROOT / "target"
        size = dir_size(target)
        cap = int(self.args.target_cap_gb * 1024 ** 3)
        if size > cap:
            st.status = BLOCKED
            st.summary = (f"target/ is {fmt_bytes(size)} > cap "
                          f"{self.args.target_cap_gb} GiB — not building, "
                          f"nothing deleted; clean manually or raise --target-cap-gb")
            return self.add(st)
        cmd = [self.cargo, "build", "-p", "shadowbrowser", "-j", str(self.args.jobs)]
        if self.args.release:
            cmd.append("--release")
        st = self._cargo_stage("build", cmd, timeout=1800, defer_add=True)
        st.metrics["target_bytes_after"] = dir_size(target)
        st.details.append(f"target/ now {fmt_bytes(st.metrics['target_bytes_after'])}")
        if st.status == PASS:
            self.binary = self._find_binary()
            if self.binary.is_file():
                st.details.append(f"binary {self.binary} ({fmt_bytes(self.binary.stat().st_size)})")
                st.metrics["binary_bytes"] = self.binary.stat().st_size
            else:
                st.status, st.summary = FAIL, "cargo ok but binary not found"
        return self.add(st)

    def stage_engines_tests(self):
        cmd = [self.cargo, "test", "-p", "shadowbrowser", "--test", "engines",
               "-j", str(self.args.jobs), "--", "--nocapture"]
        env_extra, xvfb = self._display_env()  # CEF test needs a display
        try:
            st = self._cargo_stage("engines-tests", cmd, timeout=1800,
                                   defer_add=True, env_extra=env_extra)
        finally:
            stop_proc(xvfb)
        self._count_tests(st)
        return self.add(st)

    def _count_tests(self, st):
        log = (self.out / "logs" / f"{st.name}.log")
        if not log.is_file():
            return
        text = log.read_text(encoding="utf-8", errors="replace")
        passed = sum(int(n) for n in re.findall(r"(\d+) passed", text))
        failed = sum(int(n) for n in re.findall(r"(\d+) failed", text))
        st.metrics["tests_passed"] = passed
        st.metrics["tests_failed"] = failed
        failed_names = sorted(set(re.findall(r"^test (\S+) \.\.\. FAILED", text, re.M)))
        if failed_names:
            st.metrics["failed_tests"] = failed_names
            st.details.append("failed: " + ", ".join(failed_names))
        if st.status in (PASS, FAIL) and (passed or failed):
            st.summary = f"{passed} passed, {failed} failed" + (
                f" ({', '.join(failed_names)})" if failed_names else "")

    def stage_cli(self):
        st = Stage("cli-smoke")
        if not self.binary.is_file():
            st.status = BLOCKED
            st.summary = f"no binary at {self.binary} (build stage must pass first)"
            return self.add(st)
        t0 = time.monotonic()
        env = dict(os.environ, SHADOW_HOME=str(self.out / "shadow-home"),
                   SHADOW_ROOT=str(ROOT))
        cases = [
            ("--help", [str(self.binary), "--help"]),
            ("doctor", [str(self.binary), "doctor"]),
            ("resolve light", [str(self.binary), "resolve", self.fixture_base + "/light"]),
            ("resolve heavy", [str(self.binary), "resolve", self.fixture_base + "/heavy"]),
            ("resolve youtube", [str(self.binary), "resolve", "https://www.youtube.com/"]),
        ]
        log_parts, failures, timings = [], [], {}
        for label, cmd in cases:
            times, rc, out = [], None, ""
            for _ in range(3):
                rc, out, secs = run(cmd, timeout=60, env=env)
                times.append(secs * 1000)
            times.sort()
            timings[label] = round(times[1], 1)  # median ms
            log_parts.append(f"$ {' '.join(cmd)}\n[exit {rc}, median {timings[label]} ms]\n{out}")
            # doctor exits 1 when an engine check fails — that is a report,
            # not a crash; only treat missing output as failure there.
            ok = rc == 0 or (label == "doctor" and out.strip())
            if not ok:
                failures.append(f"{label} exit {rc}")
            st.details.append(f"{label}: exit {rc}, median {timings[label]} ms")
        st.metrics["cli_median_ms"] = timings
        st.seconds = time.monotonic() - t0
        self.log(st, "\n".join(log_parts))
        st.status = FAIL if failures else PASS
        st.summary = ("; ".join(failures) if failures else
                      f"help/doctor/resolve ok; doctor median {timings.get('doctor')} ms")
        return self.add(st)

    def stage_probe(self):
        st = Stage("probe")
        if not self.binary.is_file():
            st.status, st.summary = BLOCKED, "no binary (build stage must pass first)"
            return self.add(st)
        t0 = time.monotonic()
        env_extra, xvfb = self._display_env()  # CEF probe needs a display
        env = dict(os.environ, SHADOW_HOME=str(self.out / "shadow-home"),
                   SHADOW_ROOT=str(ROOT), **env_extra)
        jobs = [("servo", "/light", ROOT / "engines/servo/servo/servoshell"),
                ("cef", "/heavy", ROOT / "dist/cef/shadow-cef")]
        log_parts, results = [], []
        try:
            for engine, route, helper in jobs:
                libs = missing_libs(helper)
                if libs is None:
                    results.append(f"{engine}: SKIP (helper absent)")
                    continue
                if libs:
                    results.append(f"{engine}: BLOCKED missing {', '.join(libs)}")
                    continue
                if engine == "cef" and not (ROOT / "dist/cef/libcef.so").exists():
                    results.append("cef: BLOCKED libcef.so does not resolve")
                    continue
                png = self.out / f"probe-{engine}.png"
                rc, out, secs = run([str(self.binary), "probe", engine,
                                     self.fixture_base + route, "--out", str(png),
                                     "--timeout", "60"], timeout=120, env=env)
                log_parts.append(f"$ probe {engine} {route}\n[exit {rc}, {secs:.1f}s]\n{out}")
                info = png_info(png)
                if rc == 0 and info and info[2] > 2000 and png_nonblank(png):
                    results.append(f"{engine}: PASS {info[0]}x{info[1]} "
                                   f"{fmt_bytes(info[2])} in {secs:.1f}s")
                    st.metrics[f"probe_{engine}_seconds"] = round(secs, 2)
                    st.metrics[f"probe_{engine}_png_bytes"] = info[2]
                else:
                    results.append(f"{engine}: FAIL exit {rc} png={info}")
        finally:
            stop_proc(xvfb)
        st.details = results
        st.seconds = time.monotonic() - t0
        self.log(st, "\n".join(log_parts) or "no probe ran\n")
        if any(": FAIL" in r for r in results):
            st.status = FAIL
        elif all(": PASS" in r for r in results):
            st.status = PASS
        elif any(": PASS" in r for r in results):
            st.status = WARN
        else:
            st.status = BLOCKED
        st.summary = "; ".join(results)
        return self.add(st)

    # (engine label, SHADOW_DEFAULT_ENGINE value, fixture route)
    GUI_SCENARIOS = {
        "servo": ("servo", "/light"),
        "webkit": ("webkit", "/light"),
        "chromium": ("chromium", "/heavy?nodes=300"),
        "cef": ("chromium", "/heavy?nodes=300"),
    }

    def _gui_one_engine(self, label, pref, route, width, height):
        """Run the GUI for one forced engine; return a result dict."""
        xvfb, display = start_xvfb(width, height)
        app = None
        shot = self.out / f"gui-{label}.png"
        result = {"engine": label, "route": route, "status": FAIL,
                  "summary": "", "metrics": {}}
        try:
            if display is None:
                result["summary"] = "Xvfb gave no display number"
                return result
            env = dict(os.environ, DISPLAY=f":{display}",
                       SHADOW_HOME=str(self.out / f"shadow-home-{label}"),
                       SHADOW_ROOT=str(ROOT),
                       SHADOW_DEFAULT_ENGINE=pref,
                       LIBGL_ALWAYS_SOFTWARE="1")
            url = self.fixture_base + route
            result["url"] = url
            spawn_t = time.monotonic()
            app_log = open(self.out / "logs" / f"gui-{label}-app.log", "w",
                           encoding="utf-8")
            app = subprocess.Popen([str(self.binary), url], cwd=ROOT, env=env,
                                   stdout=app_log, stderr=subprocess.STDOUT,
                                   start_new_session=True)
            samples = []
            first_frame_s = None
            deadline = spawn_t + self.args.gui_seconds
            next_shot = spawn_t + 0.5
            have_ffmpeg = bool(shutil.which("ffmpeg"))
            while time.monotonic() < deadline:
                if app.poll() is not None:
                    break
                samples.append(sample_tree(app.pid))
                now = time.monotonic()
                # First frame counts only when the *viewport* (not just
                # the chrome) shows a page -- that is the regression.
                if first_frame_s is None and now >= next_shot and have_ffmpeg:
                    if grab_frame(display, width, height, shot):
                        stats = png_viewport_stats(shot)
                        if stats is not None and not stats["blank"]:
                            first_frame_s = now - spawn_t
                    next_shot = now + 0.5
                time.sleep(0.25)
            exited = app.poll()
            have_shot = have_ffmpeg and grab_frame(display, width, height, shot)
            info = png_info(shot) if have_shot else None
            stats = png_viewport_stats(shot) if have_shot else None
            m = result["metrics"]
            m["viewport"] = stats
            m["screenshot"] = shot.name if info else None
            if samples:
                peak_rss = max(s["rss"] for s in samples)
                peak_pss = max(s["pss"] for s in samples)
                last = samples[-12:]  # ~last 3 s = idle-ish
                idle_rss = sum(s["rss"] for s in last) / len(last)
                idle_pss = sum(s["pss"] for s in last) / len(last)
                m.update({
                    "peak_rss_bytes": peak_rss,
                    "peak_pss_bytes": peak_pss or None,
                    "idle_rss_bytes": int(idle_rss),
                    "idle_pss_bytes": int(idle_pss) or None,
                    "avg_cpu_pct_one_core": round(max(0.0, cpu_percent(samples)), 1),
                    "idle_cpu_pct_one_core": round(max(0.0, cpu_percent(last)), 1),
                    "max_processes": max(s["procs"] for s in samples),
                    "first_viewport_frame_seconds":
                        round(first_frame_s, 2) if first_frame_s else None,
                    "samples": len(samples),
                })
            if exited is not None:
                result["summary"] = f"exited early rc={exited} (logs/gui-{label}-app.log)"
            elif not samples:
                result["summary"] = "no process samples collected"
            elif have_shot and stats is not None and stats["blank"]:
                result["summary"] = (
                    f"viewport BLANK: {stats['colors']} colours, dominant "
                    f"{stats['dominant_rgb']} {stats['dominant_pct']}% "
                    f"(see gui-{label}.png)")
            elif have_shot and stats is None:
                result["status"] = WARN
                result["summary"] = "screenshot taken but PIL missing, viewport unchecked"
            elif have_shot:
                result["status"] = PASS
                result["summary"] = (
                    f"viewport OK: {stats['colors']} colours, dominant "
                    f"{stats['dominant_rgb']} {stats['dominant_pct']}%, "
                    f"shot {info[0]}x{info[1]} {fmt_bytes(info[2])}")
            else:
                result["status"] = WARN
                result["summary"] = "alive, but no screenshot tool (ffmpeg)"
            return result
        finally:
            stop_proc(app)
            stop_proc(xvfb)

    def stage_gui(self):
        st = Stage("gui")
        if not self.binary.is_file():
            st.status, st.summary = BLOCKED, "no binary (build stage must pass first)"
            return self.add(st)
        if not shutil.which("Xvfb"):
            st.status, st.summary = BLOCKED, "Xvfb missing: sudo apt install xvfb"
            return self.add(st)
        labels = [s.strip().lower() for s in
                  self.args.gui_engines.split(",") if s.strip()]
        unknown = [l for l in labels if l not in self.GUI_SCENARIOS]
        if unknown or not labels:
            st.status = FAIL
            st.summary = f"unknown --gui-engines {unknown or labels} (servo,webkit,chromium)"
            return self.add(st)
        t0 = time.monotonic()
        width, height = 1280, 800
        results = []
        for label in labels:
            pref, route = self.GUI_SCENARIOS[label]
            r = self._gui_one_engine(label, pref, route, width, height)
            results.append(r)
            m = r["metrics"]
            for key, val in m.items():
                st.metrics[f"gui_{label}_{key}"] = val
            line = f"{label} {route}: {r['status']} {r['summary']}"
            if m.get("peak_rss_bytes"):
                line += (f" | peak RSS {fmt_bytes(m['peak_rss_bytes'])}"
                         + (f", peak PSS {fmt_bytes(m['peak_pss_bytes'])}"
                            if m.get("peak_pss_bytes") else "")
                         + f", idle RSS ~{fmt_bytes(m['idle_rss_bytes'])}"
                         + (f"/PSS ~{fmt_bytes(m['idle_pss_bytes'])}"
                            if m.get("idle_pss_bytes") else "")
                         + f", CPU avg {m['avg_cpu_pct_one_core']}%"
                           f" idle {m['idle_cpu_pct_one_core']}% of 1 core"
                         + f", {m['max_processes']} proc(s)"
                         + (f", first viewport frame {m['first_viewport_frame_seconds']}s"
                            if m.get("first_viewport_frame_seconds") else
                            ", no viewport frame timed"))
            st.details.append(line)
            print(f"           {line}")
        # Back-compat name for the Servo shot.
        servo_shot = self.out / "gui-servo.png"
        if servo_shot.is_file():
            shutil.copyfile(servo_shot, self.out / "gui-light.png")
        statuses = [r["status"] for r in results]
        if FAIL in statuses:
            st.status = FAIL
        elif WARN in statuses:
            st.status = WARN
        else:
            st.status = PASS
        st.summary = "; ".join(f"{r['engine']}={r['status']}" for r in results)
        self.log(st, json.dumps(results, indent=2) + "\n")
        st.seconds = time.monotonic() - t0
        return self.add(st)

    # ------------------------------------------------------------- gui-long
    def _gui_long_session(self, label, env_extra, script):
        """One Xvfb + WebKit session driven by `script(ctx)`.

        ctx: shot(name)->path, wait(secs, phase), wait_viewport(phase),
        key(*names), type(text), resize(w,h), sample(phase), step(...)
        Steps record screenshot + viewport stats + diff vs previous
        shot; samples are tagged by phase for RAM/CPU accounting.
        Split refuses Servo/CEF tabs, so gui-long always forces WebKit.
        """
        width, height = 1440, 900
        xvfb, display = start_xvfb(width, height)
        app = None
        driver = None
        steps, samples = [], []
        result = {"session": label, "steps": steps, "error": None}
        prev_shot = [None]
        try:
            if display is None:
                result["error"] = "Xvfb gave no display number"
                return result, samples
            env = dict(os.environ, DISPLAY=f":{display}",
                       SHADOW_HOME=str(self.out / f"shadow-home-gui-long-{label}"),
                       SHADOW_ROOT=str(ROOT),
                       SHADOW_DEFAULT_ENGINE="webkit",
                       LIBGL_ALWAYS_SOFTWARE="1", **env_extra)
            app_log = open(self.out / "logs" / f"gui-long-{label}-app.log",
                           "w", encoding="utf-8")
            app = subprocess.Popen(
                [str(self.binary), self.fixture_base + "/light"],
                cwd=ROOT, env=env, stdout=app_log,
                stderr=subprocess.STDOUT, start_new_session=True)
            driver = X11Driver(display)

            def sample(phase):
                if app.poll() is None:
                    s = sample_tree(app.pid)
                    s["phase"] = phase
                    samples.append(s)

            def wait(secs, phase):
                end = time.monotonic() + secs
                while time.monotonic() < end:
                    if app.poll() is not None:
                        raise RuntimeError(f"app exited rc={app.poll()}")
                    sample(phase)
                    time.sleep(0.25)

            def shot(name):
                path = self.out / f"gui-long-{name}.png"
                if not grab_frame(display, width, height, path):
                    raise RuntimeError(f"screenshot failed: {name}")
                return path

            def wait_viewport(phase, timeout=25):
                probe = self.out / "logs" / f"gui-long-{label}-probe.png"
                end = time.monotonic() + timeout
                while time.monotonic() < end:
                    if app.poll() is not None:
                        raise RuntimeError(f"app exited rc={app.poll()}")
                    sample(phase)
                    if grab_frame(display, width, height, probe):
                        stats = png_viewport_stats(probe)
                        if stats is not None and not stats["blank"] \
                                and not _app_background_viewport(stats):
                            return True
                    time.sleep(0.5)
                return False

            def step(name, phase, min_diff=0.05, check_viewport=True):
                path = shot(name)
                stats = png_viewport_stats(path)
                diff = (png_diff_pct(prev_shot[0], path)
                        if prev_shot[0] else None)
                ok = png_info(path) is not None
                notes = []
                if check_viewport:
                    if stats is None:
                        notes.append("viewport unchecked (no PIL)")
                    elif stats["blank"] or _app_background_viewport(stats):
                        ok = False
                        notes.append(f"viewport BLANK/app-background {stats}")
                if prev_shot[0] is not None:
                    if diff is None:
                        notes.append("diff unchecked (no PIL)")
                    elif diff < min_diff:
                        ok = False
                        notes.append(f"diff {diff}% < {min_diff}% vs prev "
                                     "(step had no visible effect?)")
                steps.append({"name": name, "phase": phase, "ok": ok,
                              "screenshot": path.name,
                              "diff_pct_vs_prev": diff,
                              "viewport": stats, "notes": notes})
                prev_shot[0] = path
                sample(phase)
                print(f"           gui-long/{label} {name}: "
                      f"{'OK' if ok else 'FAIL'} diff={diff}% "
                      + "; ".join(notes))
                return ok

            ctx = {"driver": driver, "wait": wait, "shot": shot,
                   "wait_viewport": wait_viewport, "step": step,
                   "sample": sample,
                   "key": lambda *n: driver.chord(*n),
                   "type": driver.type_text,
                   "click_menu": driver.click_menu_button,
                   "resize": driver.resize,
                   "geometry": driver.geometry,
                   "fixture": self.fixture_base}
            # Window must exist + take focus before any key injection.
            end = time.monotonic() + 20
            while time.monotonic() < end and not driver.focus():
                if app.poll() is not None:
                    raise RuntimeError(f"app exited rc={app.poll()}")
                sample("startup")
                time.sleep(0.25)
            script(ctx)
            result["alive_at_end"] = app.poll() is None
            if not result["alive_at_end"]:
                result["error"] = f"app exited rc={app.poll()}"
            return result, samples
        except Exception as e:  # step failure must not kill the report
            result["error"] = f"{type(e).__name__}: {e}"
            return result, samples
        finally:
            if driver:
                driver.close()
            stop_proc(app)
            stop_proc(xvfb)

    @staticmethod
    def _phase_metrics(samples):
        phases = {}
        for s in samples:
            phases.setdefault(s["phase"], []).append(s)
        out = {}
        for phase, ss in phases.items():
            out[phase] = {
                "samples": len(ss),
                "peak_rss_bytes": max(s["rss"] for s in ss),
                "peak_pss_bytes": max(s["pss"] for s in ss) or None,
                "last_rss_bytes": ss[-1]["rss"],
                "last_pss_bytes": ss[-1]["pss"] or None,
                "max_processes": max(s["procs"] for s in ss),
                "cpu_pct_one_core": round(max(0.0, cpu_percent(ss)), 1),
            }
        return out

    def stage_gui_long(self):
        st = Stage("gui-long")
        if not self.binary.is_file():
            st.status, st.summary = BLOCKED, "no binary (build stage first)"
            return self.add(st)
        if not shutil.which("Xvfb") or not shutil.which("ffmpeg"):
            st.status, st.summary = BLOCKED, "Xvfb/ffmpeg missing"
            return self.add(st)
        try:
            ctypes.CDLL(ctypes.util.find_library("Xtst") or "libXtst.so.6")
        except OSError as e:
            st.status, st.summary = BLOCKED, f"libXtst unavailable: {e}"
            return self.add(st)
        t0 = time.monotonic()

        def main_script(c):
            if not c["wait_viewport"]("tab1-load"):
                raise RuntimeError("tab1 /light viewport never presented")
            c["wait"](2, "tab1-idle")
            c["step"]("01-tab1-light", "tab1-idle")
            c["key"]("Control_L", "t")            # tab 2 (home)
            c["wait"](1.5, "tab2-open")
            c["key"]("Control_L", "l")
            c["wait"](0.4, "tab2-open")
            c["type"](c["fixture"] + "/second")
            c["key"]("Return")
            if not c["wait_viewport"]("tab2-load"):
                raise RuntimeError("tab2 /second viewport never presented")
            c["wait"](1, "tab2-idle")
            c["step"]("02-tab2-second", "tab2-idle")
            c["key"]("Control_L", "1")            # switch to tab 1
            c["wait"](1.5, "switch-tab1")
            c["step"]("03-switch-tab1", "switch-tab1")
            c["key"]("Control_L", "2")            # switch back to tab 2
            c["wait"](1.5, "switch-tab2")
            c["step"]("04-switch-tab2", "switch-tab2")
            if not c["resize"](900, 640):         # resize small
                raise RuntimeError("XResizeWindow failed")
            c["wait"](1.5, "resize-small")
            geo = c["geometry"]()
            c["step"]("05-resize-900x640", "resize-small")
            if not geo or abs(geo[2] - 900) > 4 or abs(geo[3] - 640) > 4:
                raise RuntimeError(f"window geometry after resize: {geo}")
            c["resize"](1240, 830)                # resize back
            c["wait"](1.5, "resize-back")
            c["step"]("06-resize-back-1240x830", "resize-back")
            c["key"]("Control_L", "Alt_L", "v")   # vertical tabs on
            c["wait"](1.5, "vertical-on")
            c["step"]("07-vertical-tabs", "vertical-on")
            c["key"]("Control_L", "Alt_L", "v")   # vertical off
            c["wait"](1.2, "vertical-off")
            c["step"]("08-horizontal-again", "vertical-off")
            c["key"]("Control_L", "Alt_L", "s")   # split on (2 tabs)
            c["wait"](2, "split-on")
            c["step"]("09-split", "split-on")
            c["key"]("Control_L", "Alt_L", "s")   # split off
            c["wait"](1.2, "split-off")
            c["step"]("10-split-closed", "split-off")
            c["key"]("Control_L", "Shift_L", "p")  # command palette
            c["wait"](1.5, "palette-open")
            c["step"]("11-palette", "palette-open", check_viewport=False)
            c["key"]("Escape")
            c["wait"](1, "palette-closed")
            # Home via the omnibox (Alt+Home only dispatches from a
            # page viewport; Ctrl+L works wherever focus landed after
            # the palette closed). Internal page: dark app background
            # dominates the viewport by design, so no viewport check —
            # the diff vs the palette shot is the assertion.
            c["key"]("Control_L", "l")
            c["wait"](0.4, "home-open")
            c["type"]("shadow://home")
            c["key"]("Return")
            c["wait"](2, "home-idle")
            c["step"]("12-home", "home-idle", check_viewport=False)
            if not c["click_menu"]():             # ⋮ main menu
                raise RuntimeError("menu button click failed (no window)")
            c["wait"](1.5, "menu-open")
            c["step"]("13-menu", "menu-open", check_viewport=False)
            c["key"]("Escape")                    # close menu popover
            c["wait"](1, "menu-closed")
            c["key"]("Control_L", "l")            # omnibox suggestions
            c["wait"](0.4, "omnibox-open")
            c["type"]("second")                   # history: /second tab
            c["wait"](1.5, "omnibox-open")
            c["step"]("14-omnibox", "omnibox-open", check_viewport=False)
            c["key"]("Escape")
            c["wait"](3, "idle-end")

        def sleep_script(c):
            # SHADOW_MAX_AWAKE_BG=0: background tab sleeps on the 1s
            # tick regardless of the 15s idle floor; wake reloads it.
            if not c["wait_viewport"]("sleep-tab1-load"):
                raise RuntimeError("sleep session tab1 never presented")
            c["wait"](2, "sleep-1tab-awake")
            c["step"]("sleep-01-tab1-light", "sleep-1tab-awake")
            c["key"]("Control_L", "t")
            c["wait"](0.6, "sleep-tab2-open")
            c["key"]("Control_L", "l")
            c["wait"](0.4, "sleep-tab2-open")
            c["type"](c["fixture"] + "/second")
            c["key"]("Return")
            if not c["wait_viewport"]("sleep-tab2-load"):
                raise RuntimeError("sleep session tab2 never presented")
            c["wait"](2.5, "sleep-tab1-asleep")   # toast "đã ngủ" ~4s
            c["step"]("sleep-02-tab2-tab1-asleep", "sleep-tab1-asleep")
            c["wait"](2, "sleep-asleep-idle")
            c["key"]("Control_L", "1")            # wake tab 1
            if not c["wait_viewport"]("sleep-wake-load"):
                raise RuntimeError("woken tab1 viewport never presented")
            c["wait"](1.5, "sleep-woken")
            c["step"]("sleep-03-tab1-woken", "sleep-woken")
            c["wait"](3, "sleep-idle-end")

        sessions, all_samples = [], []
        for label, env_extra, script in (
                ("main", {}, main_script),
                ("sleep", {"SHADOW_MAX_AWAKE_BG": "0",
                           "SHADOW_TAB_SLEEP_SECS": "15"}, sleep_script)):
            result, samples = self._gui_long_session(label, env_extra, script)
            result["phases"] = self._phase_metrics(samples)
            sessions.append(result)
            all_samples.extend(samples)
            for s in result["steps"]:
                st.details.append(
                    f"{label}/{s['name']}: {'OK' if s['ok'] else 'FAIL'} "
                    f"diff={s['diff_pct_vs_prev']}% shot={s['screenshot']}"
                    + (f" ({'; '.join(s['notes'])})" if s["notes"] else ""))
            if result["error"]:
                st.details.append(f"{label}: ERROR {result['error']} "
                                  f"(logs/gui-long-{label}-app.log)")
            for phase, m in result["phases"].items():
                st.details.append(
                    f"{label}/{phase}: peak RSS {fmt_bytes(m['peak_rss_bytes'])}"
                    + (f"/PSS {fmt_bytes(m['peak_pss_bytes'])}"
                       if m["peak_pss_bytes"] else "")
                    + f", last RSS {fmt_bytes(m['last_rss_bytes'])}"
                    + (f"/PSS {fmt_bytes(m['last_pss_bytes'])}"
                       if m["last_pss_bytes"] else "")
                    + f", CPU {m['cpu_pct_one_core']}% of 1 core"
                    + f", {m['max_processes']} proc(s), {m['samples']} samples")
        st.metrics["sessions"] = sessions
        if all_samples:
            st.metrics["peak_rss_bytes"] = max(s["rss"] for s in all_samples)
            st.metrics["peak_pss_bytes"] = \
                max(s["pss"] for s in all_samples) or None
            st.metrics["max_processes"] = max(s["procs"] for s in all_samples)
        steps = [s for r in sessions for s in r["steps"]]
        failed = [s["name"] for s in steps if not s["ok"]]
        errors = [r["error"] for r in sessions if r["error"]]
        st.seconds = time.monotonic() - t0
        self.log(st, json.dumps(sessions, indent=2, ensure_ascii=False) + "\n")
        if failed or errors or len(steps) < 17:
            st.status = FAIL
            st.summary = (f"{len(steps) - len(failed)}/{len(steps)} steps OK"
                          + (f", failed: {', '.join(failed)}" if failed else "")
                          + (f", errors: {'; '.join(errors)}" if errors else ""))
        else:
            st.status = PASS
            st.summary = (f"{len(steps)}/{len(steps)} steps OK "
                          "(tab2/switch/resize/vertical/split/palette/"
                          "home/menu/omnibox/sleep-wake), peak RSS "
                          f"{fmt_bytes(st.metrics['peak_rss_bytes'])}")
        return self.add(st)

    # ----------------------------------------------------------------- main
    def run_all(self):
        args = self.args
        only = ({s.strip() for s in args.only.split(",") if s.strip()}
                if args.only else None)

        def wanted(name):
            return only is None or name in only

        print(f"ShadowBrowser QA -> {self.out}")
        if wanted("env"):
            self.stage_env()
        if wanted("fixture"):
            self.stage_fixture()
        need_fixture = (wanted("cli-smoke") or wanted("probe") or wanted("gui")
                        or wanted("gui-long")) \
            and not (args.quick and not self.binary.is_file())
        try:
            if need_fixture:
                self.start_fixture()
                print(f"fixture: {self.fixture_base}")
            if args.quick:
                if wanted("cli-smoke"):
                    if self.binary.is_file():
                        self.stage_cli()
                    else:
                        st = Stage("cli-smoke")
                        st.status, st.summary = SKIP, "quick mode, no binary yet"
                        self.add(st)
            else:
                if not args.skip_tests and wanted("core-tests"):
                    self.stage_core_tests()
                if not args.skip_build and wanted("build"):
                    self.stage_build()
                if not args.skip_tests and wanted("engines-tests"):
                    if self.binary.is_file():
                        self.stage_engines_tests()
                    else:
                        st = Stage("engines-tests")
                        st.status, st.summary = BLOCKED, "no binary (build did not pass)"
                        self.add(st)
                if wanted("cli-smoke"):
                    self.stage_cli()
                if not args.skip_probe and wanted("probe"):
                    self.stage_probe()
                if not args.skip_gui and wanted("gui"):
                    self.stage_gui()
                if not args.skip_gui_long and wanted("gui-long"):
                    self.stage_gui_long()
        finally:
            self.stop_fixture()
        return self.report()

    def report(self):
        counts = {}
        for st in self.stages:
            counts[st.status] = counts.get(st.status, 0) + 1
        summary = {
            "generated": datetime.now().isoformat(timespec="seconds"),
            "root": str(ROOT),
            "binary": str(self.binary),
            "counts": counts,
            "stages": [s.to_dict() for s in self.stages],
        }
        (self.out / "summary.json").write_text(
            json.dumps(summary, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
        lines = ["# ShadowBrowser QA report", "",
                 f"- Generated: {summary['generated']}",
                 f"- Binary: `{self.binary}`",
                 f"- Result: " + ", ".join(f"{k} {v}" for k, v in sorted(counts.items())),
                 "", "| Stage | Status | Time | Summary |", "|---|---|---|---|"]
        for st in self.stages:
            lines.append(f"| {st.name} | {st.status} | {st.seconds:.1f}s | {st.summary} |")
        lines += ["", "## Details", ""]
        for st in self.stages:
            lines.append(f"### {st.name} — {st.status}")
            for d in st.details:
                lines.append(f"- {d}")
            if st.metrics:
                lines.append(f"- metrics: `{json.dumps(st.metrics, ensure_ascii=False)}`")
            lines.append(f"- log: `logs/{st.name}.log`")
            lines.append("")
        (self.out / "report.md").write_text("\n".join(lines), encoding="utf-8")
        print(f"\nreport: {self.out / 'report.md'}")
        print("result: " + ", ".join(f"{k} {v}" for k, v in sorted(counts.items())))
        bad = counts.get(FAIL, 0) + (0 if self.args.allow_blocked else counts.get(BLOCKED, 0))
        return 1 if bad else 0


def classify_build_failure(out):
    """Return a BLOCKED reason if the failure is environmental, else None."""
    if "file not found for module" in out or "couldn't read" in out and "engines" in out:
        m = re.search(r"file not found for module `([^`]+)`", out) or \
            re.search(r"couldn't read `([^`]+)`", out)
        what = f"module `{m.group(1)}`" if m else "missing module file"
        return f"source incomplete: {what} has no source file yet"
    missing = re.findall(r"Package `([^`]+)`", out) + \
        re.findall(r"Package '([^']+)', required by", out)
    if missing or "pkg-config" in out and "not found" in out:
        pkgs = ", ".join(sorted(set(missing))) or "system libs"
        return f"missing system dev packages ({pkgs}) -> {APT_HINT}"
    cannot_find = re.findall(r"cannot find -l(\S+)", out)
    if cannot_find:
        libs = ", ".join(sorted(set(cannot_find)))
        return f"linker cannot find -l{libs} (dev symlinks missing) -> {APT_HINT}"
    if "error while loading shared libraries" in out:
        return f"runtime library missing at load time -> {APT_HINT}"
    if "linker" in out and "not found" in out:
        return "linker missing -> sudo apt install build-essential"
    return None


# ------------------------------------------------------- process tree sampling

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
    """RSS/PSS/CPU-ticks summed over root_pid and all its descendants."""
    kids = _children_map()
    stack, pids = [root_pid], []
    while stack:
        pid = stack.pop()
        pids.append(pid)
        stack.extend(kids.get(pid, []))
    rss = pss = ticks = 0
    alive = 0
    page = os.sysconf("SC_PAGE_SIZE")
    for pid in pids:
        try:
            stat = Path(f"/proc/{pid}/stat").read_text()
            fields = stat[stat.rindex(")") + 2:].split()
            ticks += int(fields[11]) + int(fields[12])  # utime + stime
            rss += int(fields[21]) * page               # rss pages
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
    """Start Xvfb on a free display; return (proc, display_str_or_None).

    -displayfd writes the chosen display number to stdout, but xkbcomp
    warnings can share that stream, so keep stderr separate and read
    lines until one is purely the number.
    """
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
    """SIGTERM a process group started with start_new_session, then SIGKILL."""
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


def grab_frame(display, width, height, out_png):
    rc, _, _ = run(["ffmpeg", "-y", "-loglevel", "error",
                    "-f", "x11grab", "-video_size", f"{width}x{height}",
                    "-i", f":{display}", "-frames:v", "1", str(out_png)],
                   timeout=30)
    return rc == 0 and Path(out_png).is_file()


def main(argv=None):
    p = argparse.ArgumentParser(description="ShadowBrowser QA / performance runner")
    p.add_argument("--quick", action="store_true",
                   help="env + fixture + CLI smoke only (no build/tests/GUI)")
    p.add_argument("--only", metavar="STAGES",
                   help="comma list: env,fixture,core-tests,build,"
                        "engines-tests,cli-smoke,probe,gui,gui-long")
    p.add_argument("--skip-build", action="store_true")
    p.add_argument("--skip-tests", action="store_true")
    p.add_argument("--skip-probe", action="store_true")
    p.add_argument("--skip-gui", action="store_true")
    p.add_argument("--skip-gui-long", action="store_true",
                   help="skip the long interactive gui-long stage "
                        "(tab2/switch/resize/vertical/split/palette/"
                        "home/menu/omnibox/sleep)")
    p.add_argument("--release", action="store_true", help="build/run release profile")
    p.add_argument("--require-engines", action="store_true",
                   help="SHADOW_REQUIRE_ENGINES=1 (engine tests fail instead of skip)")
    p.add_argument("--allow-blocked", action="store_true",
                   help="exit 0 even if stages are BLOCKED on this machine")
    p.add_argument("--out", help="output dir (default artifacts/qa/<timestamp>)")
    p.add_argument("--bin", help="path to shadowbrowser binary")
    p.add_argument("--jobs", type=int, default=2, help="cargo -j (default 2)")
    p.add_argument("--gui-seconds", type=float, default=8,
                   help="seconds per engine to keep the GUI up while "
                        "sampling (default 8)")
    p.add_argument("--gui-engines", default="servo,webkit,chromium",
                   help="comma list of engines for the gui stage "
                        "(default servo,webkit,chromium)")
    p.add_argument("--fixture-port", type=int, default=0,
                   help="fixture port (default 0 = ephemeral)")
    p.add_argument("--target-cap-gb", type=float, default=10,
                   help="refuse to build if target/ exceeds this (default 10 GiB)")
    args = p.parse_args(argv)
    return QA(args).run_all()


if __name__ == "__main__":
    raise SystemExit(main())
