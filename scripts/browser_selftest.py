#!/usr/bin/env python3
"""End-to-end self-test for the Modesty browser MCP (scripts/browser_mcp.py).

Starts a local fixture site (main page + cross-origin iframe + nested iframe),
spawns the real MCP server over stdio against a throwaway profile and drives
every browser tool through JSON-RPC. Requires the bundled Electron binary and a
usable display (BrowserDaemon falls back to xvfb-run when available); exits 0
with SKIP when Electron is absent. Not part of the fast `--gates scripts` suite.

Run: /usr/bin/python3 scripts/browser_selftest.py
"""
from __future__ import annotations

import http.server
import json
import os
import pathlib
import select
import socketserver
import subprocess
import sys
import tempfile
import threading
import time

SCRIPTS = pathlib.Path(__file__).resolve().parent
if str(SCRIPTS) not in sys.path:
    sys.path.insert(0, str(SCRIPTS))

MAIN_PORT = 18931
FRAME_PORT = 18932

MAIN_HTML = """<!doctype html><html><head><title>Modesty Browser Test</title>
<style>
 body{font:16px sans-serif;margin:20px}
 #hover-target{display:inline-block;padding:4px;border:1px solid #888}
 #drag-source{width:80px;height:40px;background:#48f;display:inline-block}
 #drag-target{width:160px;height:60px;border:2px dashed #333;display:inline-block;margin-left:40px}
 #spacer{height:2400px}
</style></head><body>
<h1 id="h1">Modesty Browser Test</h1>
<label>Name <input id="name" placeholder="Your name"></label>
<textarea id="notes"></textarea>
<select id="color"><option value="red">Red</option><option value="blue">Blue</option><option value="green">Green</option></select>
<button id="go" onclick="document.getElementById('out').textContent=document.getElementById('name').value + '|' + document.getElementById('color').value">Go</button>
<p id="out">idle</p>
<button id="alert-btn" onclick="alert('hello from alert'); document.getElementById('alerted').textContent='yes'">Alert</button>
<p id="alerted">no</p>
<a id="dl" href="/file" download="report.txt">Download report</a>
<button id="popup-btn" onclick="window.open('/popup')">Popup</button>
<div id="hover-state">not hovered</div>
<div id="hover-target" onmouseenter="document.getElementById('hover-state').textContent='hovered'" onmouseleave="document.getElementById('hover-state').textContent='not hovered'">Hover me</div>
<div><div id="drag-source"></div><div id="drag-target"></div></div>
<p id="drag-state">not dragged</p>
<input type="file" id="file"><p id="file-out">no file</p>
<my-widget></my-widget>
<button id="fetch-btn" onclick="fetch('/api/data').then(r=>r.json()).then(j=>document.getElementById('fetch-out').textContent=j.answer)">Fetch data</button>
<p id="fetch-out">none</p>
<iframe id="frame" src="http://127.0.0.1:FRAME_PORT/frame" width="500" height="300" style="display:block;margin-top:10px"></iframe>
<div id="spacer">spacer</div>
<iframe id="frame2" src="http://127.0.0.1:FRAME_PORT/frame2" width="500" height="160" style="display:block"></iframe>
<p id="bottom">bottom reached</p>
<script>
  let dragging = false;
  document.getElementById('drag-source').addEventListener('mousedown', () => { dragging = true; });
  document.getElementById('drag-target').addEventListener('mouseup', () => {
    if (dragging) document.getElementById('drag-state').textContent = 'dragged';
    dragging = false;
  });
  document.getElementById('file').addEventListener('change', (e) => {
    const f = e.target.files[0];
    document.getElementById('file-out').textContent = f ? (f.name + ':' + f.size) : 'no file';
  });
  customElements.define('my-widget', class extends HTMLElement {
    constructor() {
      super();
      const root = this.attachShadow({mode: 'open'});
      root.innerHTML = '<input id="shadow-input" placeholder="shadow"><button id="shadow-btn">Shadow</button><p id="shadow-out">idle</p>';
      root.getElementById('shadow-btn').addEventListener('click', () => {
        root.getElementById('shadow-out').textContent = 'shadow:' + root.getElementById('shadow-input').value;
      });
    }
  });
</script>
</body></html>""".replace("FRAME_PORT", str(FRAME_PORT))

FRAME_HTML = """<!doctype html><html><head><title>Child Frame</title></head><body>
<h2 id="frame-title">Cross-origin child frame</h2>
<input id="frame-input" placeholder="frame input">
<button id="frame-btn" onclick="document.getElementById('frame-out').textContent='frame:' + document.getElementById('frame-input').value">Frame Go</button>
<p id="frame-out">idle</p>
<iframe id="inner" src="http://127.0.0.1:INNER_PORT/inner" width="400" height="120"></iframe>
</body></html>""".replace("INNER_PORT", str(MAIN_PORT))

FRAME2_HTML = """<!doctype html><html><head><title>Frame Two</title></head><body>
<input id="frame2-input" placeholder="frame2 input">
<button id="frame2-btn" onclick="document.getElementById('frame2-out').textContent='frame2:' + document.getElementById('frame2-input').value">Frame2 Go</button>
<p id="frame2-out">idle</p>
</body></html>"""

INNER_HTML = """<!doctype html><html><head><title>Inner Frame</title></head><body>
<input id="inner-input" placeholder="inner input">
<button id="inner-btn" onclick="document.getElementById('inner-out').textContent='inner:' + document.getElementById('inner-input').value">Inner Go</button>
<p id="inner-out">idle</p>
</body></html>"""

POPUP_HTML = "<!doctype html><title>Popup Page</title><h1 id='popup'>Popup Page</h1>"


class Handler(http.server.BaseHTTPRequestHandler):
    def log_message(self, *a):
        pass

    def _send(self, body: bytes, ctype: str, extra: dict[str, str] | None = None):
        self.send_response(200)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(body)))
        for k, v in (extra or {}).items():
            self.send_header(k, v)
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        port = self.server.server_address[1]
        pages = {"/": MAIN_HTML, "/popup": POPUP_HTML, "/inner": INNER_HTML} if port == MAIN_PORT else {"/frame": FRAME_HTML, "/frame2": FRAME2_HTML}
        if self.path in pages:
            self._send(pages[self.path].encode(), "text/html; charset=utf-8")
        elif self.path == "/api/data":
            self._send(json.dumps({"answer": 42, "source": "fixture"}).encode(), "application/json")
        elif self.path == "/file":
            self._send(b"modesty download payload\n", "text/plain", {"Content-Disposition": 'attachment; filename="report.txt"'})
        else:
            self.send_response(404)
            self.end_headers()


class Server(socketserver.ThreadingTCPServer):
    allow_reuse_address = True
    daemon_threads = True


def main() -> int:
    try:
        import browser_mcp  # noqa: F401
    except Exception as exc:  # pragma: no cover - missing script deps
        print(f"SKIP: cannot import browser_mcp: {exc}")
        return 0
    if not browser_mcp.ELECTRON_BIN.exists():
        print(f"SKIP: Electron binary not found at {browser_mcp.ELECTRON_BIN}")
        return 0

    a = Server(("127.0.0.1", MAIN_PORT), Handler)
    b = Server(("127.0.0.1", FRAME_PORT), Handler)
    for srv in (a, b):
        threading.Thread(target=srv.serve_forever, daemon=True).start()

    profile = tempfile.mkdtemp(prefix="modesty-browser-test-")
    scratch = tempfile.mkdtemp(prefix="modesty-browser-scratch-")
    env = os.environ.copy()
    env["MODESTY_BROWSER_PROFILE_DIR"] = profile
    env["MODESTY_SCRATCH_DIR"] = scratch
    proc = subprocess.Popen(
        [sys.executable, str(SCRIPTS / "browser_mcp.py")],
        stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        text=True, env=env,
    )
    req_id = 0
    failures = 0

    def rpc(method, params=None, timeout=90):
        nonlocal req_id
        req_id += 1
        msg = {"jsonrpc": "2.0", "id": req_id, "method": method}
        if params is not None:
            msg["params"] = params
        proc.stdin.write(json.dumps(msg) + "\n")
        proc.stdin.flush()
        ready, _, _ = select.select([proc.stdout], [], [], timeout)
        if not ready:
            raise TimeoutError(f"timeout on {method}")
        line = proc.stdout.readline()
        if not line:
            raise RuntimeError("MCP exited: " + proc.stderr.read()[-1500:])
        return json.loads(line)

    def call(name, **args):
        resp = rpc("tools/call", {"name": name, "arguments": args})
        if "error" in resp:
            return {"_error": resp["error"].get("message", str(resp["error"]))}
        return json.loads(resp["result"]["content"][0]["text"])

    def check(label, cond, detail=""):
        nonlocal failures
        print(("PASS " if cond else "FAIL ") + label + ("" if cond else f" :: {detail}"))
        if not cond:
            failures += 1

    try:
        info = rpc("initialize", {"protocolVersion": "2024-11-05", "capabilities": {}, "clientInfo": {"name": "selftest", "version": "1"}})
        check("initialize", info["result"]["serverInfo"]["name"] == "modesty-browser", info)
        names = [t["name"] for t in rpc("tools/list")["result"]["tools"]]
        for n in ["browser_hover", "browser_drag", "browser_upload", "browser_network", "browser_downloads"]:
            check(f"schema {n}", n in names)

        base = f"http://127.0.0.1:{MAIN_PORT}"
        r = call("browser_open", url=base + "/", allow_localhost=True, wait_ms=600)
        check("open title", r.get("title") == "Modesty Browser Test", r)
        check("shadow + main elements", any("Your name" in e for e in r.get("interactive_elements", [])) and any("shadow" in e for e in r.get("interactive_elements", [])), r.get("interactive_elements"))
        check("frames reported", bool(r.get("frames")), r.get("frames"))
        check("frame_text in snapshot", "Cross-origin child frame" in (r.get("frame_text") or ""), r.get("frame_text"))

        r = call("browser_type", selector="#name", text="Ada Lovelace", human=True, wait_ms=200)
        check("human type", 'val="Ada Lovelace"' in "\n".join(r.get("interactive_elements", [])), r.get("interactive_elements"))
        call("browser_select", selector="#color", value="Blue", wait_ms=100)
        r = call("browser_click", selector="#go", wait_ms=200)
        check("go output", "Ada Lovelace|blue" in r.get("markdown", ""), r.get("markdown"))

        r = call("browser_hover", selector="#hover-target", wait_ms=350)
        check("hover", "hovered" in r.get("markdown", "") and "not hovered" not in r.get("markdown", ""), r.get("markdown"))

        r = call("browser_click", selector="#alert-btn", wait_ms=300)
        check("dialog captured", any(d.get("message") == "hello from alert" for d in (r.get("dialogs") or [])), r.get("dialogs"))
        check("dialog auto-accepted", "yes" in r.get("markdown", ""), r.get("markdown"))

        r = call("browser_drag", from_selector="#drag-source", to_selector="#drag-target", wait_ms=200)
        check("drag", "dragged" in r.get("markdown", "") and "not dragged" not in r.get("markdown", ""), r.get("markdown"))

        upfile = pathlib.Path(scratch) / "upload-sample.txt"
        upfile.write_text("hello upload " * 10)
        r = call("browser_upload", selector="#file", paths=[str(upfile)], wait_ms=300)
        check("upload attached", "upload-sample.txt:" in r.get("markdown", ""), r.get("markdown"))
        r = call("browser_upload", selector="#file", paths=["/etc/passwd"], wait_ms=100)
        check("upload rejects /etc", "_error" in r and "home directory" in r.get("_error", ""), r)

        call("browser_type", selector="#shadow-input", text="shade", human=False, clear=True, wait_ms=100)
        r = call("browser_click", selector="#shadow-btn", wait_ms=200)
        check("shadow dom", "shadow:shade" in r.get("markdown", ""), r.get("markdown"))

        call("browser_type", selector="#frame-input", text="hey", human=False, clear=True, wait_ms=100)
        call("browser_click", selector="#frame-btn", wait_ms=250)
        r = call("browser_extract", selector="#frame-out")
        check("iframe interaction", "frame:hey" in (r.get("text") or ""), r)

        call("browser_click", selector="#fetch-btn", wait_ms=500)
        r = call("browser_network", filter="/api/data")
        check("network capture", any("42" in (q.get("body") or "") for q in r.get("requests", [])), r)

        call("browser_click", selector="#dl", wait_ms=600)
        r = call("browser_downloads", action="list")
        dls = r.get("downloads", [])
        check("download saved", any(d.get("filename") == "report.txt" for d in dls), dls)
        if dls:
            p = pathlib.Path(dls[0]["path"])
            check("download content", p.exists() and "modesty download payload" in p.read_text(), p)

        r = call("browser_scroll", direction="down", amount=900, human=True, wait_ms=200)
        check("human wheel scroll", (r.get("scroll") or {}).get("y", 0) > 300, r.get("scroll"))
        r = call("browser_scroll", direction="bottom", human=False, wait_ms=200)
        sc = r.get("scroll") or {}
        check("scroll bottom", sc.get("y", 0) + sc.get("viewport_h", 0) >= sc.get("scroll_h", 0) - 5, sc)
        r = call("browser_wait", text="bottom reached", timeout_ms=3000)
        check("wait text", r.get("matched") is True, r)

        call("browser_type", selector="#frame2-input", text="deep", human=False, clear=True, wait_ms=100)
        call("browser_click", selector="#frame2-btn", wait_ms=250)
        r = call("browser_extract", selector="#frame2-out")
        check("offscreen iframe interaction", "frame2:deep" in (r.get("text") or ""), r)

        call("browser_scroll", direction="top", human=False, wait_ms=150)
        call("browser_type", selector="#inner-input", text="deep2", human=False, clear=True, wait_ms=100)
        call("browser_click", selector="#inner-btn", wait_ms=250)
        r = call("browser_extract", selector="#inner-out")
        check("nested iframe interaction", "inner:deep2" in (r.get("text") or ""), r)

        call("browser_scroll", direction="top", human=False, wait_ms=100)
        r = call("browser_click", x=10, y=10, wait_ms=100)
        check("xy click", str(r.get("clicked", "")).startswith("xy:"), r.get("clicked"))

        r = call("browser_eval", expression="JSON.stringify({wd:navigator.webdriver,plugs:navigator.plugins.length,ua:navigator.userAgent,chrome:!!window.chrome,screen:[screen.width,screen.height]})")
        val = json.loads(r.get("result") or "{}")
        check("stealth", val.get("wd") is False and val.get("plugs") == 5 and "Chrome/134" in (val.get("ua") or "") and "Electron" not in (val.get("ua") or "") and val.get("chrome") is True and val.get("screen") == [1920, 1080], val)

        call("browser_click", selector="#popup-btn", wait_ms=800)
        tabs = call("browser_tabs", action="list").get("tabs", [])
        pop = next((t for t in tabs if t.get("title") == "Popup Page"), None)
        check("popup tab opened", pop is not None, tabs)
        if pop:
            r = call("browser_tabs", action="switch", tab_id=pop["tab_id"], wait_ms=100)
            check("switch tab", r.get("title") == "Popup Page", r.get("title"))
            r = call("browser_tabs", action="close", tab_id=pop["tab_id"])
            check("close tab", len(r.get("tabs", [])) == 1, r.get("tabs"))
    finally:
        try:
            proc.stdin.close()
        except Exception:
            pass
        time.sleep(1)
        proc.terminate()
        for srv in (a, b):
            srv.shutdown()
    print(f"failures: {failures}")
    return 1 if failures else 0


if __name__ == "__main__":
    raise SystemExit(main())
