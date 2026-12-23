#!/usr/bin/env python3
"""Local fixture server for ShadowBrowser verification (no external network).

Serves deterministic HTML pages on 127.0.0.1:<port> (default 8765).
Stdlib only. Used by scripts/qa.py, scripts/verify.sh and manual checks.

Usage:
  python3 scripts/dev-fixture-server.py [port] [--host 127.0.0.1] [--quiet]
  python3 scripts/dev-fixture-server.py --self-test   # spin up, check, exit

Routes (ids/titles of the original routes are stable — tests rely on them):
  /                 index of every route
  /light            light page: link (#go), input (#name), JS button (#btn -> #out)
  /second           second page for link navigation / popups (#second-ok)
  /heavy            canvas + JS workload page for Chromium/CEF (#cv, #heavy-name)
                    ?nodes=N (default 300) ?spin=ms busy-work on load
  /form             GET + POST form; POST echoes fields into #form-result
  /links            link zoo: internal, anchor, mailto:, tel:, target=_blank,
                    download, javascript: (must be handled safely by the shell)
  /popup            link opening /second in a new window (target=_blank)
  /redirect         302 -> /second
  /redirect-301     301 -> /light
  /redirect-chain   ?n=3 -> 302 chain ending at /second (n capped at 10)
  /redirect-loop    302 -> itself (loop detection)
  /delay3           responds after ~3.2 s (load-timeout fallback tests)
  /slow             responds after ~8 s
  /delay/<ms>       responds after <ms> (capped at 30000)
  /drip             slow body: 5 chunks, ~0.4 s apart
  /missing          404
  /status/<code>    responds with that HTTP status (100..599)
  /echo             JSON echo of method/path/query/headers/body
  /api/json         small JSON payload (fetch/XHR tests)
  /cookie           sets fixture=1 cookie; /cookie/read echoes Cookie header
  /storage          localStorage + sessionStorage round-trip page
  /scroll           very tall page (scroll / tab-sleep restore tests)
  /img.svg          inline SVG image
  /download         text attachment (Content-Disposition)
  /blank            empty page, title "Blank Page"
  /unicode          Vietnamese + emoji title/body (encoding tests)
  /js-error         page that throws on load and logs to console
  /health           "ok" text/plain (readiness probe for scripts)
"""
import argparse
import html
import json
import sys
import threading
import time
import urllib.parse
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

LIGHT = """<!doctype html><html><head><meta charset="utf-8"><title>Light Fixture</title>
<style>
body{font-family:sans-serif;padding:28px;background:#fff;color:#111}
a{display:inline-block;padding:10px 20px;background:#2563eb;color:#fff;border-radius:8px;text-decoration:none}
input{display:block;margin:16px 0;padding:10px;font-size:16px;width:280px}
button{padding:10px 18px;font-size:15px}
#out{margin-top:12px;font-weight:600;color:#0b6b3a}
</style></head><body>
<h1>Trang nhẹ — Light Fixture</h1>
<p id="hello">Xin chào từ fixture nội bộ (Servo → WebKit → Chromium).</p>
<a id="go" href="/second">Sang trang 2</a>
<input id="name" placeholder="Nhập tên của bạn">
<button id="btn" onclick="document.getElementById('out').textContent='Chào '+document.getElementById('name').value">Gửi</button>
<div id="out"></div>
</body></html>"""

SECOND = """<!doctype html><html><head><meta charset="utf-8"><title>Second Page</title>
<style>body{font-family:sans-serif;padding:28px}h1{color:#7c3aed}</style></head>
<body><h1>Trang thứ hai</h1><p id="second-ok">Bạn đã đi tới trang thứ hai.</p>
<p><a href="/light">Quay lại trang nhẹ</a></p></body></html>"""

HEAVY_TEMPLATE = """<!doctype html><html><head><meta charset="utf-8"><title>Heavy Fixture</title>
<style>
body{font-family:sans-serif;padding:26px;background:#0f172a;color:#e2e8f0}
canvas{background:#1e293b;border-radius:10px;display:block;margin:14px 0}
input,button{font-size:15px;padding:8px 12px;border-radius:8px;border:1px solid #334155}
button{background:#3b82f6;color:#fff;border:0}
#heavy-out{color:#86efac;font-weight:600}
.node{display:inline-block;width:14px;height:14px;margin:2px;background:#334155;border-radius:3px}
</style></head><body>
<h1>Heavy Fixture — Chromium/CEF</h1>
<canvas id="cv" width="420" height="150"></canvas>
<input id="heavy-name" placeholder="Nhập tên">
<button id="heavy-btn" onclick="document.getElementById('heavy-out').textContent='CEF chào '+document.getElementById('heavy-name').value">Gửi CEF</button>
<div id="heavy-out"></div>
<div id="fps">fps: …</div>
<div id="nodes"></div>
<script>
const ctx = document.getElementById('cv').getContext('2d');
const g = ctx.createLinearGradient(0, 0, 420, 150);
g.addColorStop(0, '#2563eb'); g.addColorStop(1, '#db2777');
ctx.fillStyle = g; ctx.fillRect(0, 0, 420, 150);
ctx.fillStyle = '#fff'; ctx.font = 'bold 26px sans-serif';
ctx.fillText('ShadowBrowser · CEF', 56, 86);
// Deterministic DOM weight so RAM/CPU numbers are comparable between runs.
const nodes = document.getElementById('nodes');
for (let i = 0; i < __NODES__; i++) {
  const d = document.createElement('div');
  d.className = 'node'; d.textContent = '';
  nodes.appendChild(d);
}
document.title = 'Heavy Fixture';
// Optional busy work on load (main-thread jank / fallback timing tests).
const spinMs = __SPIN__;
if (spinMs > 0) { const t0 = performance.now(); while (performance.now() - t0 < spinMs) {} }
// Rolling FPS meter (rAF); read via #fps text or window.__fps.
let frames = 0, last = performance.now();
function tick(now) {
  frames++;
  if (now - last >= 1000) {
    window.__fps = frames;
    document.getElementById('fps').textContent = 'fps: ' + frames;
    frames = 0; last = now;
  }
  requestAnimationFrame(tick);
}
requestAnimationFrame(tick);
window.__heavyReady = true;
</script></body></html>"""

POPUP = """<!doctype html><html><head><meta charset="utf-8"><title>Popup Fixture</title></head>
<body><h1>Popup Fixture</h1>
<p><a id="pop" href="/second" target="_blank">Mở tab mới (target=_blank)</a></p></body></html>"""

FORM_TEMPLATE = """<!doctype html><html><head><meta charset="utf-8"><title>Form Fixture</title>
<style>body{font-family:sans-serif;padding:28px}label{display:block;margin:12px 0}
input,select,textarea{padding:9px;font-size:15px;width:300px}
#form-result{margin-top:16px;font-weight:600;color:#0b6b3a;white-space:pre-wrap}</style>
</head><body>
<h1>Form Fixture</h1>
<form id="fixture-form" method="post" action="/form">
<label>Tên <input id="f-name" name="name" placeholder="Nhập tên"></label>
<label>Email <input id="f-email" name="email" type="email" placeholder="a@b.c"></label>
<label>Mật khẩu <input id="f-pass" name="password" type="password"></label>
<label>Nhân yêu thích
<select id="f-engine" name="engine">
<option value="servo">Servo</option><option value="webkit">WebKit</option>
<option value="chromium">Chromium</option></select></label>
<label>Ghi chú <textarea id="f-note" name="note" rows="3"></textarea></label>
<label><input id="f-agree" name="agree" type="checkbox" value="yes" style="width:auto"> Đồng ý</label>
<button id="f-submit" type="submit">Gửi form (POST)</button>
</form>
<form id="fixture-form-get" method="get" action="/form">
<label>Tìm kiếm <input id="f-q" name="q" placeholder="Từ khóa"></label>
<button id="f-search" type="submit">Tìm (GET)</button>
</form>
<div id="form-result">__RESULT__</div>
</body></html>"""

LINKS = """<!doctype html><html><head><meta charset="utf-8"><title>Links Fixture</title>
<style>body{font-family:sans-serif;padding:28px}a{display:block;margin:10px 0}</style>
</head><body>
<h1>Links Fixture</h1>
<a id="link-internal" href="/second">Nội bộ: /second</a>
<a id="link-light" href="/light">Nội bộ: /light</a>
<a id="link-anchor" href="#bottom">Neo trong trang (#bottom)</a>
<a id="link-blank" href="/second" target="_blank">target=_blank: /second</a>
<a id="link-mailto" href="mailto:test@example.com">mailto:test@example.com</a>
<a id="link-tel" href="tel:+84000000000">tel:+84000000000</a>
<a id="link-download" href="/download" download>Tải file /download</a>
<a id="link-js" href="javascript:document.getElementById('js-out').textContent='js-link-ok'">javascript: link</a>
<a id="link-redirect" href="/redirect">Qua /redirect (302)</a>
<a id="link-missing" href="/missing">Trang 404</a>
<div id="js-out"></div>
<div style="height:1200px"></div>
<p id="bottom">Đáy trang — neo #bottom tới đây.</p>
</body></html>"""

STORAGE = """<!doctype html><html><head><meta charset="utf-8"><title>Storage Fixture</title></head>
<body><h1>Storage Fixture</h1>
<input id="s-value" placeholder="Giá trị">
<button id="s-save" onclick="localStorage.setItem('fixture',document.getElementById('s-value').value);sessionStorage.setItem('fixture',document.getElementById('s-value').value);show()">Lưu</button>
<div id="s-out"></div>
<script>
function show(){document.getElementById('s-out').textContent=
 'local='+(localStorage.getItem('fixture')||'')+' session='+(sessionStorage.getItem('fixture')||'');}
show();
</script></body></html>"""

SCROLL = """<!doctype html><html><head><meta charset="utf-8"><title>Scroll Fixture</title></head>
<body><h1>Scroll Fixture</h1><p id="scroll-top">Đầu trang</p>
""" + "".join(f"<p>Dòng {i}</p>" for i in range(1, 301)) + """
<p id="scroll-bottom">Cuối trang</p></body></html>"""

UNICODE = """<!doctype html><html><head><meta charset="utf-8">
<title>Trang tiếng Việt — Cái Đôi Vàm 🐉</title></head>
<body><h1 id="unicode-ok">Xin chào Cà Mau — ă â đ ê ô ơ ư á à ả ã ạ 🐉</h1></body></html>"""

JS_ERROR = """<!doctype html><html><head><meta charset="utf-8"><title>JS Error Fixture</title></head>
<body><h1>JS Error Fixture</h1><p id="before-error">Trang vẫn phải hiện dù JS lỗi.</p>
<script>console.log('fixture console log'); console.warn('fixture console warn');
throw new Error('fixture intentional error');</script></body></html>"""

BLANK = """<!doctype html><html><head><meta charset="utf-8"><title>Blank Page</title></head>
<body></body></html>"""

SVG = """<svg xmlns="http://www.w3.org/2000/svg" width="240" height="120">
<rect width="240" height="120" fill="#2563eb"/>
<text x="20" y="68" font-family="sans-serif" font-size="22" fill="#fff">ShadowBrowser</text>
</svg>"""

ROUTES = [
    "/", "/light", "/second", "/heavy", "/form", "/links", "/popup",
    "/redirect", "/redirect-301", "/redirect-chain?n=3", "/redirect-loop",
    "/delay3", "/slow", "/delay/500", "/drip", "/missing", "/status/418",
    "/echo", "/api/json", "/cookie", "/cookie/read", "/storage", "/scroll",
    "/img.svg", "/download", "/blank", "/unicode", "/js-error", "/health",
]

INDEX = """<!doctype html><html><head><meta charset="utf-8"><title>ShadowBrowser Fixtures</title>
<style>body{font-family:sans-serif;padding:28px}a{display:block;margin:6px 0}</style></head>
<body><h1>ShadowBrowser Fixtures</h1>
""" + "".join(f'<a href="{r}">{r}</a>' for r in ROUTES[1:]) + """
</body></html>"""


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    quiet = False

    # -- helpers ---------------------------------------------------------
    def _send(self, status, body, ctype="text/html; charset=utf-8", extra=None):
        data = body.encode("utf-8") if isinstance(body, str) else body
        self.send_response(status)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(data)))
        self.send_header("Cache-Control", "no-store")
        self.send_header("X-Fixture", "shadowbrowser")
        for k, v in (extra or {}).items():
            self.send_header(k, v)
        self.end_headers()
        if self.command != "HEAD":
            try:
                self.wfile.write(data)
            except (BrokenPipeError, ConnectionResetError):
                pass

    def _redirect(self, status, location):
        self._send(status, f'<h1>{status}</h1><p><a href="{html.escape(location)}">'
                           f'{html.escape(location)}</a></p>',
                   extra={"Location": location})

    def _read_body(self):
        length = int(self.headers.get("Content-Length") or 0)
        return self.rfile.read(length) if length > 0 else b""

    # -- routing ---------------------------------------------------------
    def do_GET(self):
        self._route()

    def do_HEAD(self):
        self._route()

    def do_POST(self):
        self._route()

    def _route(self):
        parsed = urllib.parse.urlsplit(self.path)
        path = parsed.path
        query = urllib.parse.parse_qs(parsed.query)

        if path == "/health":
            self._send(200, "ok\n", "text/plain; charset=utf-8")
        elif path in ("/", "/index"):
            self._send(200, INDEX)
        elif path == "/light":
            self._send(200, LIGHT)
        elif path == "/second":
            self._send(200, SECOND)
        elif path == "/heavy":
            nodes = _clamp_int(query.get("nodes", ["300"])[0], 0, 20000, 300)
            spin = _clamp_int(query.get("spin", ["0"])[0], 0, 10000, 0)
            self._send(200, HEAVY_TEMPLATE.replace("__NODES__", str(nodes))
                                           .replace("__SPIN__", str(spin)))
        elif path == "/form":
            self._form(query)
        elif path == "/links":
            self._send(200, LINKS)
        elif path == "/popup":
            self._send(200, POPUP)
        elif path == "/redirect":
            self._redirect(302, "/second")
        elif path == "/redirect-301":
            self._redirect(301, "/light")
        elif path == "/redirect-chain":
            n = _clamp_int(query.get("n", ["3"])[0], 0, 10, 3)
            self._redirect(302, f"/redirect-chain?n={n - 1}" if n > 0 else "/second")
        elif path == "/redirect-loop":
            self._redirect(302, "/redirect-loop")
        elif path == "/slow":
            time.sleep(8)
            self._send(200, "<!doctype html><title>Slow Page</title><h1>Slow page</h1>")
        elif path == "/delay3":
            time.sleep(3.2)
            self._send(200, "<!doctype html><title>Delayed Page</title><h1>Delayed but loaded</h1>")
        elif path.startswith("/delay/"):
            ms = _clamp_int(path[len("/delay/"):], 0, 30000, 0)
            time.sleep(ms / 1000.0)
            self._send(200, f"<!doctype html><title>Delay {ms}</title><h1>Delayed {ms} ms</h1>")
        elif path == "/drip":
            self._drip()
        elif path == "/missing":
            self._send(404, "<!doctype html><title>Not Found</title><h1>Not found</h1>")
        elif path.startswith("/status/"):
            code = _clamp_int(path[len("/status/"):], 100, 599, 200)
            self._send(code, f"<!doctype html><title>Status {code}</title><h1>Status {code}</h1>")
        elif path == "/echo":
            body = self._read_body()
            payload = {
                "method": self.command,
                "path": path,
                "query": {k: v[0] if len(v) == 1 else v for k, v in query.items()},
                "headers": dict(self.headers.items()),
                "body": body.decode("utf-8", "replace"),
            }
            self._send(200, json.dumps(payload, ensure_ascii=False),
                       "application/json; charset=utf-8")
        elif path == "/api/json":
            self._send(200, json.dumps({"ok": True, "fixture": "shadowbrowser",
                                        "items": [1, 2, 3]}),
                       "application/json; charset=utf-8")
        elif path == "/cookie":
            self._send(200, "<!doctype html><title>Cookie Fixture</title>"
                            "<h1>Cookie đã đặt: fixture=1</h1>"
                            '<p><a href="/cookie/read">Đọc cookie</a></p>',
                       extra={"Set-Cookie": "fixture=1; Path=/; SameSite=Lax"})
        elif path == "/cookie/read":
            cookie = html.escape(self.headers.get("Cookie") or "(không có)")
            self._send(200, f"<!doctype html><title>Cookie Read</title>"
                            f'<h1>Cookie:</h1><p id="cookie-value">{cookie}</p>')
        elif path == "/storage":
            self._send(200, STORAGE)
        elif path == "/scroll":
            self._send(200, SCROLL)
        elif path == "/img.svg":
            self._send(200, SVG, "image/svg+xml; charset=utf-8")
        elif path == "/download":
            self._send(200, "ShadowBrowser fixture download\n",
                       "text/plain; charset=utf-8",
                       extra={"Content-Disposition": 'attachment; filename="fixture.txt"'})
        elif path == "/blank":
            self._send(200, BLANK)
        elif path == "/unicode":
            self._send(200, UNICODE)
        elif path == "/js-error":
            self._send(200, JS_ERROR)
        else:
            self._send(404, "<!doctype html><title>404</title><h1>404</h1>")

    def _form(self, query):
        result = ""
        if self.command == "POST":
            raw = self._read_body().decode("utf-8", "replace")
            fields = urllib.parse.parse_qs(raw)
            shown = {k: v[0] if len(v) == 1 else v for k, v in fields.items()}
            # Never echo a password back in clear text, even in a fixture.
            if "password" in shown:
                shown["password"] = "***" if shown["password"] else ""
            result = "POST nhận được: " + json.dumps(shown, ensure_ascii=False)
        elif query:
            shown = {k: v[0] if len(v) == 1 else v for k, v in query.items()}
            result = "GET nhận được: " + json.dumps(shown, ensure_ascii=False)
        self._send(200, FORM_TEMPLATE.replace("__RESULT__", html.escape(result)))

    def _drip(self):
        chunks = [b"<!doctype html><title>Drip Fixture</title><h1>Drip</h1>",
                  b"<p>chunk 2</p>", b"<p>chunk 3</p>", b"<p>chunk 4</p>",
                  b"<p id='drip-done'>done</p>"]
        self.send_response(200)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Cache-Control", "no-store")
        self.send_header("X-Fixture", "shadowbrowser")
        self.send_header("Transfer-Encoding", "chunked")
        self.end_headers()
        try:
            for chunk in chunks:
                if self.command != "HEAD":
                    self.wfile.write(b"%x\r\n%s\r\n" % (len(chunk), chunk))
                    self.wfile.flush()
                time.sleep(0.4)
            if self.command != "HEAD":
                self.wfile.write(b"0\r\n\r\n")
        except (BrokenPipeError, ConnectionResetError):
            pass

    def log_message(self, fmt, *args):
        if not self.quiet:
            sys.stderr.write("fixture %s - %s\n" % (self.address_string(), fmt % args))


def _clamp_int(value, lo, hi, default):
    try:
        return max(lo, min(hi, int(value)))
    except (TypeError, ValueError):
        return default


def make_server(host, port):
    return ThreadingHTTPServer((host, port), Handler)


# ---------------------------------------------------------------- self-test

def self_test():
    """Start on an ephemeral port and verify every route contract."""
    Handler.quiet = True
    server = make_server("127.0.0.1", 0)
    port = server.server_address[1]
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    base = f"http://127.0.0.1:{port}"
    checks = []

    def get(path, follow=True):
        opener = urllib.request.build_opener(
            urllib.request.HTTPRedirectHandler() if follow else _NoRedirect())
        req = urllib.request.Request(base + path, headers={"User-Agent": "fixture-self-test"})
        try:
            with opener.open(req, timeout=15) as resp:
                return resp.status, resp.headers, resp.read().decode("utf-8", "replace")
        except urllib.error.HTTPError as e:
            return e.code, e.headers, e.read().decode("utf-8", "replace")

    def check(name, cond, detail=""):
        checks.append((name, bool(cond), detail))
        print(f"{'PASS' if cond else 'FAIL'}  {name}" + (f"  ({detail})" if detail and not cond else ""))

    try:
        status, _, body = get("/health")
        check("GET /health", status == 200 and body.strip() == "ok")
        status, _, body = get("/light")
        check("GET /light ids", status == 200 and 'id="go"' in body
              and 'id="name"' in body and 'id="btn"' in body and "Light Fixture" in body)
        status, _, body = get("/second")
        check("GET /second", status == 200 and 'id="second-ok"' in body)
        status, _, body = get("/heavy?nodes=5")
        check("GET /heavy", status == 200 and 'id="cv"' in body and "__heavyReady" in body)
        status, _, body = get("/form")
        check("GET /form", status == 200 and 'id="fixture-form"' in body)
        data = urllib.parse.urlencode(
            {"name": "PhiShadow", "engine": "servo", "password": "secret"}).encode()
        req = urllib.request.Request(base + "/form", data=data, method="POST")
        with urllib.request.urlopen(req, timeout=10) as resp:
            body = resp.read().decode("utf-8", "replace")
        check("POST /form echo, password masked",
              "PhiShadow" in body and "secret" not in body and "***" in body)
        status, _, body = get("/form?q=abc")
        check("GET /form?q=", status == 200 and "abc" in body)
        status, _, body = get("/links")
        check("GET /links", status == 200 and 'id="link-mailto"' in body
              and 'id="link-blank"' in body)
        status, headers, _ = get("/redirect", follow=False)
        check("GET /redirect 302", status == 302 and headers.get("Location") == "/second")
        status, headers, _ = get("/redirect-301", follow=False)
        check("GET /redirect-301", status == 301 and headers.get("Location") == "/light")
        status, _, body = get("/redirect-chain?n=3")
        check("GET /redirect-chain ends /second", status == 200 and 'id="second-ok"' in body)
        status, headers, _ = get("/redirect-loop", follow=False)
        check("GET /redirect-loop", status == 302
              and headers.get("Location") == "/redirect-loop")
        status, _, _ = get("/missing")
        check("GET /missing 404", status == 404)
        status, _, body = get("/status/418")
        check("GET /status/418", status == 418 and "418" in body)
        status, _, body = get("/api/json")
        check("GET /api/json", status == 200 and json.loads(body)["ok"] is True)
        status, _, body = get("/echo?x=1")
        check("GET /echo", status == 200 and json.loads(body)["query"]["x"] == "1")
        status, headers, _ = get("/cookie")
        check("GET /cookie sets cookie", status == 200
              and "fixture=1" in (headers.get("Set-Cookie") or ""))
        status, _, body = get("/storage")
        check("GET /storage", status == 200 and "localStorage" in body)
        status, _, body = get("/scroll")
        check("GET /scroll", status == 200 and 'id="scroll-bottom"' in body)
        status, headers, body = get("/img.svg")
        check("GET /img.svg", status == 200 and "svg" in (headers.get("Content-Type") or ""))
        status, headers, _ = get("/download")
        check("GET /download attachment", status == 200
              and "attachment" in (headers.get("Content-Disposition") or ""))
        status, _, body = get("/unicode")
        check("GET /unicode", status == 200 and "Cái Đôi Vàm" in body)
        status, _, body = get("/blank")
        check("GET /blank", status == 200 and "Blank Page" in body)
        t0 = time.monotonic()
        status, _, body = get("/delay/300")
        check("GET /delay/300 waits", status == 200 and time.monotonic() - t0 >= 0.28)
        t0 = time.monotonic()
        status, _, body = get("/drip")
        check("GET /drip completes", status == 200 and "drip-done" in body
              and time.monotonic() - t0 >= 1.5)
        status, _, body = get("/")
        check("GET / index", status == 200 and "/light" in body and "/heavy" in body)
    finally:
        server.shutdown()
        server.server_close()
    failed = [c for c in checks if not c[1]]
    print(f"fixture self-test: {len(checks) - len(failed)}/{len(checks)} PASS")
    return 1 if failed else 0


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


def main(argv=None):
    parser = argparse.ArgumentParser(description="ShadowBrowser fixture server")
    parser.add_argument("port", nargs="?", type=int, default=8765,
                        help="port (default 8765; 0 = ephemeral)")
    parser.add_argument("--host", default="127.0.0.1")
    parser.add_argument("--quiet", action="store_true", help="suppress request log")
    parser.add_argument("--self-test", action="store_true",
                        help="verify all routes on an ephemeral port and exit")
    args = parser.parse_args(argv)
    if args.self_test:
        return self_test()
    Handler.quiet = args.quiet
    server = make_server(args.host, args.port)
    actual = server.server_address[1]
    print(f"fixture server: http://{args.host}:{actual}/light", flush=True)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
