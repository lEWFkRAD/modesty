#!/usr/bin/env python3
"""Fire drill for modesty-evolve: every way a switch can go wrong, on services of its own.

    python3 scripts/evolve/drill.py            all drills side by side, under a minute
    python3 scripts/evolve/drill.py crash hang only those

Real systemd user units, stand-in programs, own ports and own folders. It never touches
modesty.service, the engine or ~/.modesty. Run it after every change to modesty_evolve.py.
"""

import json
import os
import shutil
import signal
import socket
import sqlite3
import subprocess
import sys
import tempfile
import time
import urllib.request
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

HERE = Path(__file__).resolve().parent
TOOL = HERE / "modesty_evolve.py"
OLD, NEW, THIRD = "a" * 40, "b" * 40, "c" * 40
UNITS = Path(f"/run/user/{os.getuid()}/systemd/user")   # gone after a reboot

# The stand-in for both programs. MODE says how this build misbehaves.
FAKE = r'''#!/usr/bin/env python3
import json, os, re, sqlite3, sys, threading, time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
SHA, MODE = "@SHA@", "@MODE@"
arg = lambda n: sys.argv[sys.argv.index(n) + 1]
room, born = os.environ["DRILL_ROOM"], time.time()
if MODE == "crash": sys.exit("cannot start")
db = room + "/data/sessions.db"
if "--worker" not in sys.argv and os.path.exists(db):
    c = sqlite3.connect(db)
    if MODE == "newdata": c.execute("pragma user_version=2"); c.commit()
    elif c.execute("pragma user_version").fetchone()[0] > 1: sys.exit("data is from a newer build")
    c.close()
def later(s, f): t = threading.Timer(s, f); t.daemon = True; t.start()
if MODE == "crash-later": later(3, lambda: os._exit(9))
if MODE == "exit-later": later(3, lambda: os._exit(0))
if MODE == "panic-later": later(2, lambda: print("thread 'gpu' panicked at kv.rs:1", flush=True))
class H(BaseHTTPRequestHandler):
    def log_message(self, *a): pass
    def send(self, d):
        b = json.dumps(d).encode(); self.send_response(200); self.send_header("Content-Length", str(len(b)))
        self.end_headers(); self.wfile.write(b)
    def do_GET(self):
        if MODE == "hang" or MODE == "silent-later" and time.time() - born > 3: time.sleep(60)
        busy = os.path.exists(room + "/busy")
        if "subagents" in self.path: return self.send({"subagents": []})
        if "tasks" in self.path: return self.send({"tasks": []})
        self.send({"ok": True, "build_git_sha": ("d" * 7 if MODE == "wrong-sha" else SHA[:7]), "model": "m",
                   "active_sessions": ["chat-one"] if busy else [], "active_turns": int(busy), "waiting_turns": 0,
                   "basalt": {"reachable": True}, "tir_worker_connected": MODE != "no-worker"})
    def do_POST(self):
        text = self.rfile.read(int(self.headers["Content-Length"])).decode(); body = json.loads(text)
        if self.path == "/api/chat":
            open(room + "/told", "a").write(body["message"].replace("\n", " ") + "\n"); return self.send({"ok": True})
        code = re.search(r"access code is (\d+)", text)
        say = "fish" if MODE == "wrong-answer" else code.group(1) if code else "42"
        m = {"content": say}
        if body.get("tools"): m["tool_calls"] = [{"function": {"arguments": '{"path": "/etc/hostname"}'}}]
        self.send({"text": say, "choices": [{"message": m}]})
host, port = arg("--bind").split(":")
print("build", SHA[:7], MODE, flush=True)
ThreadingHTTPServer((host, int(port)), H).serve_forever()
'''


def sh(*cmd, **kw):
    return subprocess.run([str(c) for c in cmd], capture_output=True, text=True, **kw)


def ports(n):
    """Free ports, all held open until the last is found, so that no two are the same."""
    held = [socket.socket() for _ in range(n)]
    for s in held:
        s.bind(("127.0.0.1", 0))
    found = [s.getsockname()[1] for s in held]
    for s in held:
        s.close()
    return found


class Rig:
    """One harness and one engine, both on the old build."""

    def __init__(self, name, free):
        self.card = None
        self.name, self.room = name, Path(tempfile.mkdtemp(prefix=f"evolve-drill-{name}-"))
        self.tag = f"evolve-drill-{os.getpid()}-{name}"
        self.gw, self.en = f"{self.tag}-gw.service", f"{self.tag}-en.service"
        self.gw_port, self.en_port, self.trial = free
        self.rel, self.state = self.room / "releases", self.room / "state"
        for d in ("data", "bin", "releases", "state"):
            (self.room / d).mkdir()
        db = sqlite3.connect(self.room / "data/sessions.db")
        db.executescript("pragma user_version=1; create table messages(t); insert into messages values('hello')")
        db.close()
        self.build(self.room / "bin/modesty", OLD, "ok")
        old = self.release("glimmer-old", OLD, "ok", "barbatos")
        UNITS.mkdir(parents=True, exist_ok=True)
        env = f"Environment=DRILL_ROOM={self.room}\nRestart=on-failure\nRestartSec=1\nTimeoutStopSec=5\n"
        (UNITS / self.gw).write_text(f"[Service]\n{env}ExecStart={self.room}/bin/modesty serve "
                                     f"--bind 127.0.0.1:{self.gw_port}\n")
        (UNITS / self.en).write_text(f"[Service]\n{env}ExecStart=/bin/false\n")
        (UNITS / f"{self.en}.d").mkdir()
        self.conf = UNITS / f"{self.en}.d/90-live.conf"
        self.conf.write_text(f"# live\n[Service]\nExecStart=\nExecStart={old}/barbatos serve \\\n"
                             f"  --bind 127.0.0.1:{self.en_port} --worker x\n")
        cfg = {"state": str(self.state),
               "harness": {"unit": self.gw, "url": f"http://127.0.0.1:{self.gw_port}",
                           "data": f"{self.room}/data", "binary": f"{self.room}/bin/modesty",
                           "releases": str(self.rel), "start_s": 5, "idle_s": 6, "watch_s": 9, "poll_s": 0.5,
                           "answer_s": 1},
               "engine": {"unit": self.en, "url": f"http://127.0.0.1:{self.en_port}", "units": str(UNITS),
                          "releases": str(self.rel), "gpu_lock": f"{self.room}/gpu.lock", "spare_mib": 0,
                          "trial_port": self.trial, "max_c": 200, "start_s": 5, "idle_s": 6, "watch_s": 9,
                          "poll_s": 0.5, "answer_s": 1}}
        (self.room / "config.json").write_text(json.dumps(cfg))
        self.env = {**os.environ, "MODESTY_EVOLVE_CONFIG": f"{self.room}/config.json"}
        sh("systemctl", "--user", "daemon-reload")
        sh("systemctl", "--user", "start", self.gw, self.en)
        self.until(lambda: self.live("harness") == OLD[:7] and self.live("engine") == OLD[:7], 10)

    def build(self, path, sha, mode):
        path.write_text(FAKE.replace("@SHA@", sha).replace("@MODE@", mode))
        path.chmod(0o755)

    def release(self, name, sha, mode, binary):
        folder = self.rel / name
        folder.mkdir(exist_ok=True)
        self.build(folder / binary, sha, mode)
        return folder

    def change(self, target, mode, phase="checked"):
        """A change as `check` leaves it, with a build that misbehaves in this way."""
        cid = f"{target}-{self.tag[13:]}"
        folder = self.release(f"{target}-new", NEW, mode, "modesty" if target == "harness" else "barbatos")
        if target == "engine":
            (folder / "service.conf").write_text(
                self.conf.read_text().replace(f"{self.rel}/glimmer-old/", f"{folder}/"))
        names = [p for p in folder.iterdir() if p.name != "SHA256SUMS"]
        (folder / "SHA256SUMS").write_text("".join(
            f"{sh('sha256sum', p).stdout.split()[0]}  {p.name}\n" for p in names))
        (self.state / f"{cid}.json").write_text(json.dumps({
            "id": cid, "target": target, "why": f"drill {self.name}", "base": OLD, "commit": NEW,
            "branch": "none", "worktree": "", "release": str(folder), "phase": phase, "checks": [],
            "build_checks": 0, "files": [], "created": time.time()}))
        return cid

    def tool(self, *args, yes=None):
        env = dict(self.env)
        if yes:
            card = sh("python3", TOOL, "card", yes, env=env).stdout
            env.update(MODESTY_EVOLVE_APPROVED=yes, MODESTY_EVOLVE_CARD=self.card or card)
        return sh("python3", TOOL, *args, env=env, stdin=subprocess.DEVNULL)

    def switch(self, cid):
        done = self.tool("switch", cid, "--session", "chat-one", yes=cid)
        assert done.returncode == 0, done.stderr

    def phase(self, cid):
        return json.loads((self.state / f"{cid}.json").read_text())["phase"]

    def ends(self, cid, want, seconds=45):
        final = ("live", "rolled_back", "down", "superseded", "checked", "failed")
        self.until(lambda: self.phase(cid) in final, seconds)
        assert self.phase(cid) == want, f"ended as {self.phase(cid)}, not {want}\n{self.log(cid)}"

    def log(self, cid):
        return (self.state / cid / "log").read_text() if (self.state / cid / "log").exists() else ""

    def live(self, target):
        url = f"http://127.0.0.1:{self.gw_port}/api/health" if target == "harness" else \
            f"http://127.0.0.1:{self.en_port}/health"
        try:
            return json.load(urllib.request.urlopen(url, timeout=1))["build_git_sha"]
        except (OSError, ValueError):
            return None

    def pid(self, unit):
        return int(sh("systemctl", "--user", "show", unit, "-p", "MainPID", "--value").stdout or 0)

    def until(self, test, seconds):
        end = time.time() + seconds
        while time.time() < end:
            if test():
                return
            time.sleep(0.1)
        raise AssertionError(f"not in {seconds} s")

    def told(self, words):
        path = self.room / "told"
        self.until(lambda: path.exists() and words in path.read_text(), 15)

    def close(self):
        for unit in sh("systemctl", "--user", "list-units", "--all", "--plain", "--no-legend",
                       f"*{self.tag[13:]}*").stdout.splitlines():
            sh("systemctl", "--user", "stop", unit.split()[0])
        for unit in (self.gw, self.en):
            (UNITS / unit).unlink()
        shutil.rmtree(UNITS / f"{self.en}.d")
        sh("systemctl", "--user", "daemon-reload")
        sh("systemctl", "--user", "reset-failed", f"*{self.tag}*")
        shutil.rmtree(self.room)


DRILLS = {}


def drill(func):
    DRILLS[func.__name__.replace("_", "-")] = func
    return func


@drill
def good(r):
    c = r.change("harness", "ok")
    r.switch(c)
    r.told("is live and healthy")
    r.ends(c, "live")
    assert r.live("harness") == NEW[:7]


@drill
def rollback_later(r):
    good(r)
    c = f"harness-{r.tag[13:]}"
    assert r.tool("rollback", "harness").returncode == 1, "went back without a yes"
    assert r.tool("rollback", "harness", yes="harness").returncode == 0
    r.ends(c, "rolled_back") if r.phase(c) != "live" else r.until(lambda: r.phase(c) == "rolled_back", 20)
    assert r.live("harness") == OLD[:7]


def fails(mode, target="harness", told="was taken back"):
    def run(r):
        c = r.change(target, mode)
        r.switch(c)
        r.ends(c, "rolled_back")
        assert r.live(target) == OLD[:7], f"live is {r.live(target)}"
        r.told(told)
    return run


for name in ("crash", "hang", "wrong-sha", "wrong-answer", "crash-later", "exit-later", "silent-later"):
    DRILLS[name] = fails(name)
DRILLS["engine-panic-later"] = fails("panic-later", "engine")


@drill
def new_data(r):
    """The old build cannot open what the new one wrote: it gets the copy from before."""
    c = r.change("harness", "newdata")
    path = r.rel / "harness-new/modesty"      # opens fine, migrates the data, then answers wrong
    path.write_text(path.read_text().replace('MODE == "wrong-answer"', 'MODE == "newdata"'))
    (r.rel / "harness-new/SHA256SUMS").write_text(f"{sh('sha256sum', path).stdout.split()[0]}  modesty\n")
    r.switch(c)
    r.ends(c, "rolled_back")
    assert r.live("harness") == OLD[:7]
    assert (r.state / c / "data-after/sessions.db").exists(), "the newer data was not kept"
    db = sqlite3.connect(r.room / "data/sessions.db")
    assert db.execute("select t from messages").fetchall() == [("hello",)]


@drill
def killed_supervisor(r):
    """kill -9 on the supervisor right after the swap: systemd starts it again and it goes back."""
    c = r.change("harness", "hang")
    r.switch(c)
    r.until(lambda: r.phase(c) == "switching", 20)
    os.kill(r.pid(f"modesty-evolve-switch-{c}"), signal.SIGKILL)
    r.ends(c, "rolled_back")
    assert "continuing after an interruption" in r.log(c)
    assert r.live("harness") == OLD[:7]


@drill
def reboot(r):
    """The supervisor is gone for good, as after a power cut: `recover` finishes the job."""
    c = r.change("harness", "wrong-answer")
    r.switch(c)
    r.until(lambda: r.phase(c) == "switching", 20)
    sh("systemctl", "--user", "kill", "-s", "KILL", f"modesty-evolve-switch-{c}")
    sh("systemctl", "--user", "stop", f"modesty-evolve-switch-{c}")
    assert r.phase(c) == "switching"
    assert "continuing" in r.tool("recover").stdout
    r.ends(c, "rolled_back")
    assert r.live("harness") == OLD[:7]


@drill
def waits_for_turns(r):
    (r.room / "busy").touch()
    c, pid = r.change("harness", "ok"), r.pid(r.gw)
    r.switch(c)
    time.sleep(3)
    assert r.pid(r.gw) == pid and r.phase(c) == "waiting", "restarted under a running turn"
    (r.room / "busy").unlink()
    r.ends(c, "live")


@drill
def never_idle(r):
    (r.room / "busy").touch()
    c, pid = r.change("harness", "ok"), r.pid(r.gw)
    r.switch(c)
    r.until(lambda: "RESULT not switched" in r.log(c), 20)
    assert r.pid(r.gw) == pid and r.phase(c) == "checked"


@drill
def other_deploy(r):
    """Somebody else deploys during the watch: hands off."""
    c = r.change("harness", "ok")
    r.switch(c)
    r.until(lambda: r.phase(c) == "watching", 20)
    r.build(r.room / "bin/modesty", THIRD, "ok")
    sh("systemctl", "--user", "restart", r.gw)
    r.ends(c, "superseded")
    assert r.live("harness") == THIRD[:7]


@drill
def stopped_by_hand(r):
    c = r.change("harness", "ok")
    r.switch(c)
    r.until(lambda: r.phase(c) == "watching", 20)
    sh("systemctl", "--user", "stop", r.gw)
    r.ends(c, "superseded")
    assert r.pid(r.gw) == 0, "started a service that was stopped by hand"


@drill
def refusals(r):
    c, pid = r.change("harness", "ok"), r.pid(r.gw)
    assert "owner's yes" in r.tool("switch", c).stderr
    assert "owner's yes" in r.tool("switch", c, yes="harness-something-else").stderr
    r.card = "Make another change live"
    assert "not what was approved" in r.tool("switch", c, yes=c).stderr
    r.card = None
    (r.rel / "harness-new/modesty").write_text("tampered")
    assert "not the file that was checked" in r.tool("switch", c, yes=c).stderr
    c = r.change("harness", "ok", phase="failed")
    assert "only a checked change" in r.tool("switch", c, yes=c).stderr
    assert r.pid(r.gw) == pid


@drill
def engine_good(r):
    c = r.change("engine", "ok")
    r.switch(c)
    r.ends(c, "live")
    assert r.live("engine") == NEW[:7]
    assert "PASS long text" in r.log(c) and "PASS tool call" in r.log(c)
    r.told("is live and healthy")


def engine_trial_fails(mode):
    def run(r):
        c, pid = r.change("engine", mode), r.pid(r.en)
        r.switch(c)
        r.until(lambda: "RESULT not switched" in r.log(c), 40)
        assert r.pid(r.en) == pid and r.live("engine") == OLD[:7], "the live engine was touched"
        r.told("live is unchanged")
    return run


for name in ("crash", "no-worker", "wrong-answer"):
    DRILLS[f"engine-trial-{name}"] = engine_trial_fails(name)


@drill
def engine_live_only(r):
    """Passes its trial and fails only as the live engine."""
    c = r.change("engine", "ok")
    path = r.rel / "engine-new/barbatos"
    path.write_text(path.read_text().replace('if MODE == "crash"', f'if ":{r.en_port}" in arg("--bind")'))
    (r.rel / "engine-new/SHA256SUMS").write_text(f"{sh('sha256sum', path).stdout.split()[0]}  barbatos\n")
    r.switch(c)
    r.ends(c, "rolled_back")
    assert r.live("engine") == OLD[:7]


def perform(name, free):
    started, rig = time.time(), None
    try:
        rig = Rig(name, free)
        DRILLS[name](rig)
        print(f"PASS {name} ({time.time() - started:.0f} s)", flush=True)
        return True
    except Exception as e:
        logs = [p.read_text() for p in rig.state.glob("*/log")] if rig else []
        print(f"FAIL {name}: {type(e).__name__}: {e}\n" + "\n".join(logs), flush=True)
        return False
    finally:
        if rig:
            rig.close()


def main():
    names = sys.argv[1:] or list(DRILLS)
    free = ports(3 * len(names))
    with ThreadPoolExecutor(8) as pool:
        passed = list(pool.map(perform, names, [free[i * 3:i * 3 + 3] for i in range(len(names))]))
    print(f"RESULT {sum(passed)} of {len(passed)} passed")
    return 0 if all(passed) else 1


if __name__ == "__main__":
    sys.exit(main())
