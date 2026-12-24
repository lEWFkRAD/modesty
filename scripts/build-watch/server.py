#!/usr/bin/env python3
"""Build Watch: the local server behind Modesty's Preview pane.

Modesty's gateway forwards live HTML drafts here and proxies the page this
server hosts into the desktop Preview pane (`/api/build-watch/`).

  GET  /                      the pane page (page.html, next to this file)
  GET  /api/plugins           liveness probe used by the gateway
  POST /api/draft             store a live draft {session, path, html, streaming, ...}
  GET  /api/state?session=    file list, timeline events and revision counters
  GET  /api/file?session=&path=   one file: current HTML and the version before it
  GET  /view/raw?session=&path=   the raw file, for opening in a browser

Install by copying this directory to ~/build-watch (or point
MODESTY_BUILD_WATCH_DIR at it). Listens on 127.0.0.1:$BUILD_WATCH_PORT
(default 8777). State is kept in $BUILD_WATCH_CACHE (default
~/.cache/build-watch).
"""
import json
import os
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlparse

HERE = os.path.dirname(os.path.abspath(__file__))
PAGE_PATH = os.path.join(HERE, "page.html")

MAX_SESSIONS = 40
MAX_FILES_PER_SESSION = 24
MAX_EVENTS = 300
MAX_HTML_BYTES = 8 * 1024 * 1024
MAX_BODY_BYTES = 12 * 1024 * 1024
ALLOWED_HOSTS = {"127.0.0.1", "localhost", "[::1]"}


class Store:
    """Drafts grouped by session, then by file path."""

    def __init__(self, cache_dir):
        self.cache_dir = cache_dir
        self.state_file = os.path.join(cache_dir, "state.json")
        self.legacy_file = os.path.join(cache_dir, "drafts.jsonl")
        self.lock = threading.Lock()
        self.sessions = {}  # sid -> {"files": {path: file}, "touched": ts}
        self.events = []  # newest last
        self.latest = None  # (sid, path)
        self.rev = 0
        self._save_timer = None

    # ---- persistence -----------------------------------------------------
    def load(self):
        try:
            with open(self.state_file, encoding="utf-8") as f:
                data = json.load(f)
            self.sessions = data.get("sessions") or {}
            self.events = data.get("events") or []
            self.rev = int(data.get("rev") or 0)
            latest = data.get("latest")
            self.latest = tuple(latest) if latest else None
            for sess in self.sessions.values():
                for fobj in sess.get("files", {}).values():
                    fobj["streaming"] = False
            return
        except FileNotFoundError:
            pass
        except Exception as e:  # a corrupt state file must not stop the server
            print(f"build-watch: ignoring unreadable state file: {e}", file=sys.stderr)
        # First run after the single-draft server: keep the last draft per session.
        try:
            with open(self.legacy_file, encoding="utf-8") as f:
                for line in f:
                    try:
                        d = json.loads(line)
                    except ValueError:
                        continue
                    if d.get("session") and d.get("html"):
                        self._put(d["session"], d.get("path") or "live-preview.html",
                                  d["html"], d.get("tool") or "", False, quiet=True)
        except FileNotFoundError:
            pass
        except Exception as e:
            print(f"build-watch: could not read old drafts: {e}", file=sys.stderr)

    def _save_now(self):
        with self.lock:
            self._save_timer = None
            data = json.dumps({
                "sessions": self.sessions,
                "events": self.events,
                "latest": list(self.latest) if self.latest else None,
                "rev": self.rev,
            })
        try:
            os.makedirs(self.cache_dir, exist_ok=True)
            tmp = self.state_file + ".tmp"
            with open(tmp, "w", encoding="utf-8") as f:
                f.write(data)
            os.replace(tmp, self.state_file)
        except Exception as e:
            print(f"build-watch: could not save state: {e}", file=sys.stderr)

    def _schedule_save(self):
        # Called with the lock held. Streaming chunks do not reach here, so
        # the file is written once per finished write, not once per chunk.
        if self._save_timer is None:
            self._save_timer = threading.Timer(0.4, self._save_now)
            self._save_timer.daemon = True
            self._save_timer.start()

    # ---- mutation --------------------------------------------------------
    def _event(self, sid, path, kind, size):
        self.events.append({"t": time.time(), "session": sid, "path": path,
                            "kind": kind, "bytes": size})
        del self.events[:-MAX_EVENTS]

    def _put(self, sid, path, html, tool, streaming, quiet=False):
        now = time.time()
        sess = self.sessions.setdefault(sid, {"files": {}, "touched": now})
        sess["touched"] = now
        files = sess["files"]
        fobj = files.get(path)
        size = len(html.encode("utf-8", "replace"))
        if fobj is None:
            fobj = files[path] = {"path": path, "html": "", "prev": None, "bytes": 0,
                                  "tool": tool, "streaming": False, "updated": now,
                                  "rev": 0, "writes": 0}
            starting = True
        else:
            # A new write begins when the last one had finished. Keep what was
            # there so the Diff tab can show what this write changed.
            starting = not fobj["streaming"]
            if starting and not quiet and fobj["html"] and fobj["html"] != html:
                fobj["prev"] = fobj["html"]
        if starting:
            fobj["writes"] += 1
            if not quiet:
                self._event(sid, path, "start" if streaming else "write", size)
        if fobj["html"] != html or fobj["streaming"] != streaming:
            self.rev += 1
            fobj["rev"] = self.rev
        fobj.update(html=html, bytes=size, tool=tool or fobj["tool"],
                    streaming=streaming, updated=now)
        self.latest = (sid, path)
        while len(files) > MAX_FILES_PER_SESSION:
            oldest = min(files.values(), key=lambda x: x["updated"])
            del files[oldest["path"]]
        while len(self.sessions) > MAX_SESSIONS:
            oldest_sid = min(self.sessions, key=lambda s: self.sessions[s]["touched"])
            del self.sessions[oldest_sid]
        if not streaming:
            self._schedule_save()

    def _finish(self, sid):
        sess = self.sessions.get(sid)
        if not sess:
            return
        changed = False
        for fobj in sess["files"].values():
            if fobj["streaming"]:
                fobj["streaming"] = False
                self.rev += 1
                fobj["rev"] = self.rev
                self._event(sid, fobj["path"], "done", fobj["bytes"])
                changed = True
        if changed:
            self._schedule_save()

    def draft(self, data):
        sid = str(data.get("session") or "default")[:200]
        html = data.get("html")
        streaming = bool(data.get("streaming", False))
        with self.lock:
            if isinstance(html, str) and html:
                if len(html) > MAX_HTML_BYTES:
                    return False
                path = str(data.get("path") or "live-preview.html")[:500]
                self._put(sid, path, html, str(data.get("tool") or "")[:80], streaming)
            if not streaming:
                # "Done" payloads carry no HTML. They close whatever was open.
                self._finish(sid)
        return True

    # ---- reads -----------------------------------------------------------
    def _resolve(self, sid):
        """An explicit session shows only its own files. `auto` follows the newest."""
        if sid and sid != "auto":
            return sid
        return self.latest[0] if self.latest else ""

    def state(self, sid):
        with self.lock:
            real = self._resolve(sid)
            sess = self.sessions.get(real)
            files = []
            if sess:
                for fobj in sorted(sess["files"].values(), key=lambda x: -x["updated"]):
                    files.append({k: fobj[k] for k in
                                  ("path", "bytes", "tool", "streaming", "updated", "rev", "writes")}
                                 | {"hasPrev": fobj["prev"] is not None})
            events = [e for e in self.events if e["session"] == real][-80:]
            other = None
            if not files and self.latest and self.latest[0] != real:
                other = self.latest[0]
            return {"session": real, "rev": self.rev, "files": files, "events": events,
                    "otherSession": other, "now": time.time()}

    def file(self, sid, path):
        with self.lock:
            sess = self.sessions.get(self._resolve(sid))
            fobj = sess["files"].get(path) if sess else None
            if not fobj:
                return None
            return {k: fobj[k] for k in
                    ("path", "html", "prev", "bytes", "tool", "streaming", "updated", "rev")}


def make_handler(store):
    class Handler(BaseHTTPRequestHandler):
        server_version = "BuildWatch/2"

        def log_message(self, *a):
            pass

        def _host_ok(self):
            # Only answer when addressed as loopback. This stops a web page from
            # reaching the server through a hostname that resolves to 127.0.0.1.
            host = (self.headers.get("Host") or "").strip().lower()
            name = host.rsplit(":", 1)[0] if not host.endswith("]") else host
            if name in ALLOWED_HOSTS:
                return True
            self._send(403, b"forbidden", "text/plain")
            return False

        def _send(self, code, body, ctype):
            self.send_response(code)
            self.send_header("Content-Type", ctype)
            self.send_header("Content-Length", str(len(body)))
            self.send_header("Cache-Control", "no-store")
            self.send_header("X-Content-Type-Options", "nosniff")
            self.end_headers()
            self.wfile.write(body)

        def _json(self, obj, code=200):
            self._send(code, json.dumps(obj).encode(), "application/json")

        def do_GET(self):
            if not self._host_ok():
                return
            u = urlparse(self.path)
            q = parse_qs(u.query)
            sid = (q.get("session") or [""])[0]
            if u.path == "/api/plugins":
                self._json({"plugins": [{"id": "build-watch", "title": "Build Watch", "loaded": True,
                                         "views": [{"id": "build", "title": "Build"}]}]})
            elif u.path == "/api/state":
                self._json(store.state(sid))
            elif u.path == "/api/file":
                f = store.file(sid, (q.get("path") or [""])[0])
                self._json(f if f else {"error": "not found"}, 200 if f else 404)
            elif u.path.startswith("/view/"):
                # Session and path travel in the query. File paths contain
                # slashes, which the gateway would fold if they were in the URL path.
                f = store.file(sid, (q.get("path") or [""])[0])
                if not f:
                    self._send(404, b"No such draft.", "text/plain; charset=utf-8")
                    return
                # The draft is whatever the model wrote, so it must never run
                # with this server's origin. The gateway adds the same policy.
                body = f["html"].encode("utf-8", "replace")
                self.send_response(200)
                self.send_header("Content-Type", "text/html; charset=utf-8")
                self.send_header("Content-Length", str(len(body)))
                self.send_header("Cache-Control", "no-store")
                self.send_header("X-Content-Type-Options", "nosniff")
                self.send_header("Content-Security-Policy", "sandbox allow-scripts allow-forms")
                self.end_headers()
                self.wfile.write(body)
            elif u.path in ("/", "/index.html"):
                try:
                    with open(PAGE_PATH, "rb") as f:
                        body = f.read()
                except OSError:
                    self._send(500, b"page.html is missing next to server.py", "text/plain")
                    return
                self._send(200, body, "text/html; charset=utf-8")
            else:
                self._send(404, b"not found", "text/plain")

        def do_POST(self):
            if not self._host_ok():
                return
            u = urlparse(self.path)
            # Browsers cannot send JSON cross-site without a preflight, which this
            # server never answers, so a web page cannot plant a draft.
            ctype = (self.headers.get("Content-Type") or "").lower()
            if not ctype.startswith("application/json"):
                self._json({"ok": False, "error": "send application/json"}, 415)
                return
            try:
                n = int(self.headers.get("Content-Length") or 0)
            except ValueError:
                n = 0
            if n > MAX_BODY_BYTES:
                self._json({"ok": False, "error": "too large"}, 413)
                return
            raw = self.rfile.read(n) if n > 0 else b"{}"
            try:
                data = json.loads(raw or b"{}")
            except ValueError:
                self._json({"ok": False, "error": "bad json"}, 400)
                return
            if u.path == "/api/draft" and isinstance(data, dict):
                ok = store.draft(data)
                self._json({"ok": ok}, 200 if ok else 413)
            else:
                self._json({"ok": False, "error": "not found"}, 404)

    return Handler


def main():
    port = int(os.environ.get("BUILD_WATCH_PORT", "8777"))
    cache = os.environ.get("BUILD_WATCH_CACHE") or os.path.expanduser("~/.cache/build-watch")
    store = Store(cache)
    store.load()
    srv = ThreadingHTTPServer(("127.0.0.1", port), make_handler(store))
    srv.daemon_threads = True
    try:
        srv.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        store._save_now()


if __name__ == "__main__":
    main()
