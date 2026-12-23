#!/usr/bin/env python3
"""perf-servo.py — đo lag nhân Servo đúng đường ShadowBrowser đang dùng.

Mô phỏng `ServoSession::launch` (crates/shadowbrowser/src/engines/servo.rs):
  servoshell --headless --enable-experimental-web-platform-features
             --webdriver=<port>
rồi qua WebDriver HTTP: /status -> POST /session -> window/rect 1280x800
-> timeouts -> với mỗi URL: POST /url (navigate), GET /title, GET /source,
GET /screenshot x N (base64 PNG, đúng như screenshot_png()), execute/sync
lấy readyState + performance timing nếu trang cho phép.

Đo thêm: RSS + CPU ticks của cây tiến trình servoshell (/proc), CPU idle
sau trang cuối. Mỗi run = một tiến trình servoshell mới (cold), dọn bằng
SIGTERM/SIGKILL cả process group, chỉ giết tiến trình script tự tạo.

Khác app thật ở 1 điểm có chủ đích: --config-dir trỏ vào thư mục tạm
(app dùng ~/.config/servo mặc định) để phép đo không đụng profile thật
và mỗi run là cold-cache. Dùng --default-config để đo đúng y app
(cache ấm sau run đầu). App cũng không truyền --temporary-storage.

Ví dụ:
  python3 scripts/perf-servo.py                 # 2 run, 3 URL mặc định
  python3 scripts/perf-servo.py --runs 1 --urls https://example.org/
  python3 scripts/perf-servo.py --bin /path/servoshell --out /tmp/x.json

Kết quả: bảng tóm tắt ra stdout + JSON (mặc định
artifacts/servo-perf/perf-<thời gian>.json) + PNG screenshot run 1
(cùng thư mục, tắt bằng --no-save-shots). Mạng ảnh hưởng trực tiếp số
navigate/title/source — so sánh trước/sau phải cùng máy, cùng mạng,
chạy sát giờ nhau. Số screenshot/CPU mới là phần của Servo.
"""
import argparse
import base64
import json
import os
import signal
import socket
import struct
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DEFAULT_URLS = [
    "https://example.org/",
    "https://en.wikipedia.org/wiki/Rust_(programming_language)",
    "https://news.ycombinator.com/",
]
CLK = os.sysconf("SC_CLK_TCK")


def now_ms():
    return time.monotonic() * 1000.0


def apply_sysroot_env(env):
    """Máy trợ lý: servoshell cần libgstplay từ target/sysroot (dev-env.sh)."""
    sysroot = Path(env.get("SHADOW_SYSROOT") or ROOT / "target/sysroot")
    lib_dirs = sorted(sysroot.glob("usr/lib/*"))
    lib_dirs = [d for d in lib_dirs if (d / "libgstplay-1.0.so.0").exists()]
    if not lib_dirs:
        return None
    joined = ":".join(str(d) for d in lib_dirs)
    if joined not in env.get("LD_LIBRARY_PATH", ""):
        env["LD_LIBRARY_PATH"] = joined + (
            ":" + env["LD_LIBRARY_PATH"] if env.get("LD_LIBRARY_PATH") else ""
        )
    egl = sysroot / "usr/share/glvnd/egl_vendor.d"
    if egl.is_dir():
        env.setdefault("__EGL_VENDOR_LIBRARY_DIRS", str(egl))
    return str(sysroot)


def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


class Wd:
    def __init__(self, port):
        self.base = f"http://127.0.0.1:{port}"

    def call(self, method, path, body=None, timeout=10):
        data = json.dumps(body).encode() if body is not None else None
        req = urllib.request.Request(
            self.base + path,
            data=data,
            method=method,
            headers={"Content-Type": "application/json"},
        )
        t0 = now_ms()
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            payload = json.loads(resp.read().decode("utf-8", "replace"))
        return payload.get("value"), now_ms() - t0


def tree_pids(pid):
    out = [pid]
    try:
        children = subprocess.run(
            ["pgrep", "-P", str(pid)], capture_output=True, text=True, timeout=5
        ).stdout.split()
    except Exception:
        children = []
    for c in children:
        out.extend(tree_pids(int(c)))
    return out


def tree_rss_cpu(pid):
    rss_kb = 0
    ticks = 0
    for p in tree_pids(pid):
        try:
            for line in Path(f"/proc/{p}/status").read_text().splitlines():
                if line.startswith("VmRSS:"):
                    rss_kb += int(line.split()[1])
            stat = Path(f"/proc/{p}/stat").read_text().rsplit(") ", 1)[1].split()
            ticks += int(stat[11]) + int(stat[12])  # utime+stime sau comm
        except Exception:
            pass
    return rss_kb, ticks


def png_dims(png):
    if len(png) >= 24 and png[:8] == b"\x89PNG\r\n\x1a\n":
        w, h = struct.unpack(">II", png[16:24])
        return [w, h]
    return None


def slug(url):
    return "".join(c if c.isalnum() else "-" for c in url.split("//", 1)[-1])[:48].strip("-")


def run_once(args, run_idx, out_dir):
    result = {"run": run_idx, "urls": []}
    port = free_port()
    env = dict(os.environ)
    sysroot = apply_sysroot_env(env)
    result["sysroot"] = sysroot
    tmp = tempfile.mkdtemp(prefix="shadow-perf-servo.")
    cmd = [str(args.bin), "--headless",
           "--enable-experimental-web-platform-features",
           f"--webdriver={port}"]
    if not args.default_config:
        cmd.append(f"--config-dir={tmp}/config")
    result["cmd"] = cmd
    log_path = Path(tmp) / "servoshell.log"
    log = open(log_path, "wb")
    t_spawn = now_ms()
    proc = subprocess.Popen(
        cmd, stdin=subprocess.DEVNULL, stdout=log, stderr=log,
        env=env, start_new_session=True,
    )
    result["pid"] = proc.pid
    wd = Wd(port)
    try:
        # /status ready — app chờ tối đa 12s, poll 80ms.
        ready_ms = None
        while now_ms() - t_spawn < 12_000:
            if proc.poll() is not None:
                raise RuntimeError(f"servoshell thoát sớm rc={proc.returncode}")
            try:
                value, _ = wd.call("GET", "/status", timeout=1)
                if isinstance(value, dict) and value.get("ready"):
                    ready_ms = now_ms() - t_spawn
                    break
            except Exception:
                pass
            time.sleep(0.08)
        if ready_ms is None:
            raise RuntimeError("hết 12s chờ /status ready")
        result["spawn_to_status_ready_ms"] = round(ready_ms)

        value, ms = wd.call(
            "POST", "/session",
            {"capabilities": {"alwaysMatch": {"browserName": "servo"}}},
            timeout=30,
        )
        # Servo trả sessionId ở value.sessionId hoặc top-level tuỳ bản.
        sid = None
        if isinstance(value, dict):
            sid = value.get("sessionId")
        result["session_create_ms"] = round(ms)
        result["spawn_to_session_ms"] = round(now_ms() - t_spawn)
        if not sid:
            raise RuntimeError(f"không có sessionId: {str(value)[:200]}")
        result["session_id"] = sid
        _, ms = wd.call("POST", f"/session/{sid}/window/rect",
                        {"width": args.width, "height": args.height, "x": 0, "y": 0},
                        timeout=5)
        result["window_rect_ms"] = round(ms)
        wd.call("POST", f"/session/{sid}/timeouts",
                {"pageLoad": 45_000, "script": 10_000, "implicit": 0}, timeout=5)
        rss, ticks = tree_rss_cpu(proc.pid)
        result["rss_after_session_mb"] = round(rss / 1024, 1)
        result["cpu_ticks_after_session"] = ticks

        for url in args.urls:
            entry = {"url": url}
            t0 = now_ms()
            try:
                _, ms = wd.call("POST", f"/session/{sid}/url", {"url": url},
                                timeout=args.nav_timeout)
                entry["navigate_ms"] = round(ms)
            except Exception as e:
                entry["navigate_error"] = f"{type(e).__name__}: {e}"
                entry["navigate_ms"] = round(now_ms() - t0)
            try:
                value, ms = wd.call("GET", f"/session/{sid}/title", timeout=10)
                entry["title"] = value
                entry["title_ms"] = round(ms)
            except Exception as e:
                entry["title_error"] = f"{type(e).__name__}: {e}"
            try:
                value, ms = wd.call("GET", f"/session/{sid}/source", timeout=15)
                entry["source_ms"] = round(ms)
                entry["source_bytes"] = len((value or "").encode())
            except Exception as e:
                entry["source_error"] = f"{type(e).__name__}: {e}"
            try:
                value, ms = wd.call(
                    "POST", f"/session/{sid}/execute/sync",
                    {"script": "return {ready: document.readyState,"
                               " nav: performance.getEntriesByType('navigation')"
                               " .map(n=>({responseEnd:Math.round(n.responseEnd),"
                               " domContentLoaded:Math.round(n.domContentLoadedEventEnd),"
                               " load:Math.round(n.loadEventEnd)}))[0]||null,"
                               " resources: performance.getEntriesByType('resource').length}",
                     "args": []},
                    timeout=10)
                entry["page_timing"] = value
                entry["execute_ms"] = round(ms)
            except Exception as e:
                entry["page_timing_error"] = f"{type(e).__name__}: {e}"
            shots = []
            for i in range(args.shots):
                try:
                    value, ms = wd.call("GET", f"/session/{sid}/screenshot",
                                        timeout=15)
                    png = base64.b64decode(value)
                    shots.append({"ms": round(ms), "png_bytes": len(png),
                                  "b64_chars": len(value), "dims": png_dims(png)})
                    if run_idx == 1 and not args.no_save_shots and i == 0 and out_dir:
                        name = f"run1-{slug(url)}.png"
                        (out_dir / name).write_bytes(png)
                        entry["screenshot_file"] = name
                except Exception as e:
                    shots.append({"error": f"{type(e).__name__}: {e}"})
            entry["screenshots"] = shots
            rss, ticks = tree_rss_cpu(proc.pid)
            entry["rss_mb"] = round(rss / 1024, 1)
            entry["cpu_ticks_total"] = ticks
            result["urls"].append(entry)

        # CPU idle sau trang cuối: app poll screenshot 520ms->3s backoff;
        # ở đây không poll gì, đo nền của chính servoshell.
        _, t_before = tree_rss_cpu(proc.pid)
        time.sleep(args.idle)
        rss, t_after = tree_rss_cpu(proc.pid)
        result["idle_seconds"] = args.idle
        result["idle_cpu_pct_one_core"] = round(
            (t_after - t_before) / CLK / args.idle * 100, 2)
        result["rss_final_mb"] = round(rss / 1024, 1)
        try:
            wd.call("DELETE", f"/session/{sid}", timeout=5)
        except Exception:
            pass
    finally:
        result["total_wall_ms"] = round(now_ms() - t_spawn)
        try:
            os.killpg(proc.pid, signal.SIGTERM)
            proc.wait(timeout=5)
        except Exception:
            try:
                os.killpg(proc.pid, signal.SIGKILL)
            except Exception:
                pass
            try:
                proc.wait(timeout=5)
            except Exception:
                pass
        log.close()
        result["log_tail"] = log_path.read_text(errors="replace")[-2000:]
        result["log_path"] = str(log_path)
    return result


def net_probe():
    """Một GET example.org bằng urllib để biết mạng lúc đo nhanh/chậm."""
    t0 = now_ms()
    try:
        req = urllib.request.Request("https://example.org/",
                                     headers={"User-Agent": "perf-servo-probe"})
        with urllib.request.urlopen(req, timeout=15) as resp:
            body = resp.read()
        return {"url": "https://example.org/", "ms": round(now_ms() - t0),
                "bytes": len(body)}
    except Exception as e:
        return {"url": "https://example.org/", "error": f"{type(e).__name__}: {e}",
                "ms": round(now_ms() - t0)}


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--bin", default=str(ROOT / "engines/servo/servo/servoshell"))
    ap.add_argument("--runs", type=int, default=2)
    ap.add_argument("--urls", nargs="+", default=DEFAULT_URLS)
    ap.add_argument("--shots", type=int, default=3, help="screenshot mỗi URL")
    ap.add_argument("--width", type=int, default=1280)
    ap.add_argument("--height", type=int, default=800)
    ap.add_argument("--idle", type=float, default=3.0)
    ap.add_argument("--nav-timeout", type=float, default=60)
    ap.add_argument("--default-config", action="store_true",
                    help="không ép --config-dir tạm (đúng y app, cache ấm)")
    ap.add_argument("--no-save-shots", action="store_true")
    ap.add_argument("--no-net-probe", action="store_true")
    ap.add_argument("--out", default=None, help="file JSON kết quả")
    ap.add_argument("--label", default="", help="nhãn máy, vd assistant/pc-i3")
    args = ap.parse_args()

    if not Path(args.bin).is_file():
        print(f"LỖI: không thấy servoshell: {args.bin}", file=sys.stderr)
        return 1
    out_dir = None
    out_path = None
    if args.out:
        out_path = Path(args.out)
        out_dir = out_path.parent
    else:
        out_dir = ROOT / "artifacts/servo-perf"
        stamp = time.strftime("%Y%m%d-%H%M%S")
        out_path = out_dir / f"perf-{stamp}.json"
    out_dir.mkdir(parents=True, exist_ok=True)

    version = ""
    try:
        env = dict(os.environ)
        apply_sysroot_env(env)
        version = subprocess.run([args.bin, "--version"], capture_output=True,
                                 text=True, timeout=15, env=env).stdout.strip()
    except Exception as e:
        version = f"(không lấy được: {e})"

    report = {
        "tool": "scripts/perf-servo.py",
        "label": args.label,
        "host": os.uname().nodename,
        "when_local": time.strftime("%Y-%m-%d %H:%M:%S %z"),
        "servo_version": version,
        "bin": args.bin,
        "viewport": [args.width, args.height],
        "net_probe": None if args.no_net_probe else net_probe(),
        "runs": [],
    }
    print(f"servoshell: {version}  bin={args.bin}  host={report['host']}"
          f"  label={args.label or '-'}")
    if report["net_probe"]:
        print(f"net-probe example.org (urllib): {report['net_probe']}")
    for i in range(1, args.runs + 1):
        try:
            r = run_once(args, i, out_dir)
        except Exception as e:
            r = {"run": i, "fatal": f"{type(e).__name__}: {e}"}
            print(f"run {i}: LỖI {r['fatal']}")
            report["runs"].append(r)
            continue
        report["runs"].append(r)
        print(f"run {i}: status-ready {r.get('spawn_to_status_ready_ms')}ms,"
              f" session +{r.get('session_create_ms')}ms"
              f" (spawn->session {r.get('spawn_to_session_ms')}ms),"
              f" RSS sau session {r.get('rss_after_session_mb')}MB")
        for e in r["urls"]:
            shots = ", ".join(
                f"{s['ms']}ms/{s['png_bytes']//1024}KB" if "ms" in s else "LỖI"
                for s in e["screenshots"])
            print(f"  {e['url']}\n"
                  f"    navigate {e.get('navigate_ms')}ms"
                  f"{' (' + e['navigate_error'] + ')' if 'navigate_error' in e else ''}"
                  f" | title {e.get('title_ms')}ms {e.get('title')!r}"
                  f" | source {e.get('source_ms')}ms/{e.get('source_bytes')}B"
                  f" | shot [{shots}] | RSS {e.get('rss_mb')}MB")
        print(f"  idle {r.get('idle_seconds')}s: CPU"
              f" {r.get('idle_cpu_pct_one_core')}%/core,"
              f" RSS cuối {r.get('rss_final_mb')}MB,"
              f" tổng {r.get('total_wall_ms')}ms")
    out_path.write_text(json.dumps(report, ensure_ascii=False, indent=2))
    print(f"JSON: {out_path}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
