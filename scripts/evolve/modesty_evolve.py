#!/usr/bin/env python3
"""modesty-evolve: how Modesty changes its own harness or engine, with a way back.

    modesty-evolve new harness|engine <slug> --why "..."   a worktree at the commit that is live
    modesty-evolve check <id> [-m "message"] [--wait]      commit, test, build, try the build
    modesty-evolve status [<id>]                           where every change stands
    modesty-evolve wait <id> [--timeout 1500]              wait for a check or a switch
    modesty-evolve log <id>                                everything that ran
    modesty-evolve switch <id>                             make it live (needs the owner's yes)
    modesty-evolve rollback harness|engine                 put the build before the last switch back
    modesty-evolve discard <id>                            remove the worktree, keep the branch

It runs outside of what it replaces: the installed copy is not part of any build, and a switch
runs in its own systemd unit, so it outlives the gateway it restarts. Every phase is written to
disk before it starts. A switch that is killed, or cut by a reboot, continues from there, and
goes back to the old build unless the new one proves to be healthy.

Nothing here pushes to a remote.
"""

import argparse
import fcntl
import hashlib
import json
import os
import re
import shlex
import shutil
import signal
import socket
import sqlite3
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

HOME = Path.home()
SELF = Path(__file__).resolve()
RECORD = threading.RLock()   # checks run side by side and write to one record

DEFAULTS = {
    "state": "~/.local/state/modesty-evolve",
    "harness": {
        "unit": "modesty.service",
        "url": "http://127.0.0.1:8790",
        "health": "/api/health",
        "data": "~/.modesty",
        "binary": "~/.local/bin/modesty",
        "repo": "~/modesty",
        "worktrees": "~/modesty-worktrees",
        "releases": "~/.local/share/modesty/releases",
        "start_s": 30, "idle_s": 1200, "watch_s": 600, "poll_s": 5, "answer_s": 5,
        "protected": [
            "crates/modesty-effects/", "crates/modesty-secrets/", "scripts/evolve/",
            "crates/modesty-gateways/src/auth.rs", "crates/modesty-core/src/scopes.rs",
        ],
    },
    "engine": {
        "unit": "glimmer-chat.service",
        "url": "http://127.0.0.1:8019",
        "health": "/health",
        "repo": "~/barbatos",
        "worktrees": "~/worktrees",
        "releases": "~/.local/share/barbatos/releases",
        "units": "~/.config/systemd/user",
        "gpu_lock": "~/model-tests/cuda-oxide-port/gpu.lock",
        "trial_port": 8029, "max_c": 74, "spare_mib": 4096,
        "start_s": 120, "idle_s": 1200, "watch_s": 600, "poll_s": 5, "answer_s": 5,
        "protected": ["deploy/"],
    },
}

# Phases in which the live service may already run the new build.
OPEN = ("switching", "watching")
BUSY = ("checking", "waiting", *OPEN)


class Problem(Exception):
    """A failure that is reported in one sentence."""


# ---- small helpers ---------------------------------------------------------

def config():
    cfg = json.loads(json.dumps(DEFAULTS))
    path = os.environ.get("MODESTY_EVOLVE_CONFIG")
    if path:
        for key, value in json.loads(Path(path).read_text()).items():
            cfg[key] = {**cfg[key], **value} if isinstance(value, dict) else value
    return cfg


CFG = config()
STATE = Path(CFG["state"]).expanduser()


def run(*cmd, cwd=None, env=None, timeout=120, check=True):
    done = subprocess.run([str(c) for c in cmd], cwd=cwd, env=env, timeout=timeout,
                          capture_output=True, text=True)
    if check and done.returncode:
        tail = (done.stderr.strip() or done.stdout.strip())[-600:]
        raise Problem(f"{' '.join(map(str, cmd))[:120]} failed: {tail}")
    return done.stdout.strip()


def git(tree, *args, **kw):
    return run("git", "-C", tree, *args, **kw)


def userctl(*args, check=True, timeout=150):
    return run("systemctl", "--user", *args, check=check, timeout=timeout)


def http(url, body=None, token=None, timeout=5):
    headers = {"Content-Type": "application/json"}
    if token:
        headers["Authorization"] = f"Bearer {token}"
    request = urllib.request.Request(url, json.dumps(body).encode() if body is not None else None,
                                     headers)
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    with opener.open(request, timeout=timeout) as reply:
        data = reply.read().decode(errors="replace")
        if "json" in reply.headers.get("Content-Type", "json"):
            return json.loads(data or "null")
        return data   # a turn: its event stream, whole, when the turn has ended


def span(seconds):
    return f"{seconds // 60} minutes" if seconds >= 120 else f"{seconds} seconds"


def same(a, b):
    """Two commit ids, either of them shortened."""
    a, b = str(a or ""), str(b or "")
    return min(len(a), len(b)) >= 7 and (a.startswith(b) or b.startswith(a))


def place(src, dst, mode=0o755):
    """Put a file in place in one step: a reader sees the old file or the new one."""
    tmp = dst.with_name(f".{dst.name}.evolve-{os.getpid()}")
    shutil.copyfile(src, tmp)
    tmp.chmod(mode)
    with open(tmp, "rb") as f:
        os.fsync(f.fileno())
    os.replace(tmp, dst)


def sha256(path):
    with open(path, "rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def seal(folder):
    lines = [f"{sha256(p)}  {p.relative_to(folder)}" for p in sorted(folder.rglob("*"))
             if p.is_file() and p.name != "SHA256SUMS" and "__pycache__" not in p.parts]
    (folder / "SHA256SUMS").write_text("\n".join(lines) + "\n")


def check_seal(folder):
    for line in (folder / "SHA256SUMS").read_text().splitlines():
        want, name = line.split("  ", 1)
        if sha256(folder / name) != want:
            raise Problem(f"{folder / name} is not the file that was checked")


# ---- the record of a change ------------------------------------------------

class Change(dict):
    def save(self, **fields):
        path = STATE / f"{self['id']}.json"
        tmp = path.with_suffix(f".tmp{os.getpid()}")
        with RECORD:
            self.update(fields)
            self["updated"] = time.strftime("%F %T")
            with open(tmp, "w") as f:
                json.dump(self, f, indent=1)
                f.flush()
                os.fsync(f.fileno())
            os.replace(tmp, path)

    @property
    def dir(self):
        folder = STATE / self["id"]
        folder.mkdir(parents=True, exist_ok=True, mode=0o700)
        return folder

    def say(self, text):
        line = f"{time.strftime('%F %T')} {text}"
        print(line, flush=True)
        with open(self.dir / "log", "a") as f:
            f.write(line + "\n")

    def passed(self, name, detail=""):
        with RECORD:
            self.setdefault("checks", []).append({"name": name, "detail": detail})
            self.save()
        self.say(f"PASS {name}{': ' + detail if detail else ''}")


def load(change_id):
    try:
        return Change(json.loads((STATE / f"{change_id}.json").read_text()))
    except FileNotFoundError:
        raise Problem(f"no change named {change_id}; see `modesty-evolve status`") from None


def everything():
    found = [Change(json.loads(p.read_text())) for p in STATE.glob("*.json")]
    return sorted(found, key=lambda c: c.get("created", 0))


# ---- the two things that can change ----------------------------------------

class Target:
    def __init__(self, name):
        self.name, self.cfg = name, CFG[name]
        self.unit, self.url = self.cfg["unit"], self.cfg["url"]

    def path(self, key):
        return Path(self.cfg[key]).expanduser()

    def health(self):
        try:
            return http(self.url + self.cfg["health"], token=self.token(),
                        timeout=self.cfg["answer_s"]) or {}
        except (OSError, ValueError):
            return {}

    def token(self):
        return None

    def live(self):
        return self.health().get("build_git_sha") or ""

    def prop(self, name):
        return userctl("show", self.unit, "-p", name, "--value", check=False)

    def restarts(self):
        return int(self.prop("NRestarts") or 0)

    def restart(self):
        userctl("daemon-reload")
        userctl("reset-failed", self.unit, check=False)
        userctl("restart", self.unit)

    def wait_idle(self, change):
        """Wait until nothing runs that a restart would cut."""
        end, quiet, told = time.time() + self.cfg["idle_s"], 0, None
        while time.time() < end:
            busy = self.busy()
            quiet = 0 if busy else quiet + 1
            if quiet >= 3:
                return
            if busy and busy != told:
                change.say(f"waiting for {busy}")
                told = busy
            time.sleep(0.5)
        raise Problem(f"still busy after {span(self.cfg['idle_s'])} ({told}); "
                      "nothing was changed")

    def verify(self, commit):
        """Raise unless the running service is this build and does its work."""
        end, last = time.time() + self.cfg["start_s"], "no answer"
        while time.time() < end:
            health = self.health()
            if health:
                last = self.unwell(health) or ""
                if not same(health.get("build_git_sha"), commit):
                    last = f"it reports build {health.get('build_git_sha')}, not {commit[:7]}"
                if not last:
                    try:
                        return self.probe(self.url)
                    except (OSError, ValueError, KeyError) as e:
                        raise Problem(f"no answer to a short question: {e}") from e
            if self.prop("ActiveState") == "failed":
                raise Problem("it does not start")
            time.sleep(0.5)
        raise Problem(f"not healthy after {self.cfg['start_s']} s: {last}")

    def unwell(self, _health):
        return None

    def stopped_by_hand(self, since):
        """An owner's `systemctl stop` is respected; a program that ends by itself is a failure."""
        if self.prop("ActiveState") != "inactive":
            return False
        log = run("journalctl", "--user", "-u", self.unit, "--since", f"@{int(since)}", "-o", "cat",
                  "--no-pager", check=False)
        steps = [l for l in log.splitlines() if l.startswith(("Started ", "Stopping "))]
        return bool(steps) and steps[-1].startswith("Stopping ")

    def watch(self, change):
        """Watch the new build. Returns None, or why it has to go."""
        end, misses, count = change["switched_at"] + self.cfg["watch_s"], 0, change["restarts"]
        # Time alone does not pass a build: while it gives no good answer, the watch goes on.
        while time.time() < end or misses:
            time.sleep(self.cfg["poll_s"])
            health = self.health()
            build = health.get("build_git_sha")
            if build and not same(build, change["commit"]):
                raise Superseded(f"{build} was put live by somebody else")
            if self.stopped_by_hand(change["switched_at"]):
                raise Superseded(f"{self.unit} was stopped by hand")
            if self.restarts() > count:
                return "it crashed"
            trouble = "no answer" if not health else self.unwell(health) or self.trouble(change)
            misses = misses + 1 if trouble else 0
            if misses >= 6:
                return trouble
        return None

    def trouble(self, _change):
        return None


class Superseded(Exception):
    """The live service is no longer ours to judge."""


class Harness(Target):
    def token(self):
        try:
            return (self.path("data") / "gateway_token").read_text().strip()
        except OSError:
            return None

    def busy(self):
        what = []
        try:
            health = self.health()
            if not health:
                return "the gateway to answer"
            what += [f"chat {s[:8]}" for s in health.get("active_sessions") or []]
            subs = http(self.url + "/api/subagents", token=self.token())
            what += [f"subagent {s['id']}" for s in subs.get("subagents", [])
                     if s.get("status") in ("running", "queued", "starting")]   # paused ones keep
            tasks = http(self.url + "/api/tasks", token=self.token())
            what += [f"background task {t['id']}" for t in tasks.get("tasks", []) if t.get("running")]
        except (OSError, ValueError) as e:
            return f"the gateway to answer ({type(e).__name__})"
        return ", ".join(what)

    def probe(self, url, token=None):
        engine = Engine("engine")
        if not engine.health() and not self.model_reachable(url, token):
            print("the model engine itself does not answer, so no question was asked", flush=True)
            return
        reply = http(url + "/api/oneshot", token=token or self.token(), timeout=90, body={
            "prompt": "What is 37 plus 5? Reply with only the number.", "max_tokens": 256})
        if "42" not in json.dumps(reply):
            raise Problem(f"wrong answer to a short question: {json.dumps(reply)[:160]}")

    def model_reachable(self, url, token):
        health = http(url + self.cfg["health"], token=token or self.token())
        return bool((health.get("basalt") or {}).get("reachable"))

    # -- new and check

    def prepare(self, _tree, _base):
        pass

    def check(self, change):
        tree = Path(change["worktree"])
        gates = ["python3", "scripts/ci_local.py", "--offline", "--gates"]
        side_by_side(
            [(change, "quick gates", [*gates, "fmt,hygiene,scripts,desktop,licenses"], tree, 1800)],
            [(change, "Rust tests and Clippy", [*gates, "rust-test,clippy"], tree, 3600)],
            [(change, "release build", ["cargo", "build", "--release", "--offline", "--locked",
                                        "-p", "modesty-cli"], tree, 3600)])
        folder = self.path("releases") / change["commit"][:12]
        folder.mkdir(parents=True, exist_ok=True)
        place(tree / "target/release/modesty", folder / "modesty")
        seal(folder)
        change.save(release=str(folder))
        self.trial(change, folder / "modesty", self.path("binary"))

    def trial(self, change, new, old):
        """Run the new build on a copy of the data, then the old one on what the new one left."""
        room = Path(change.dir / "trial")
        shutil.rmtree(room, ignore_errors=True)
        data = room / "data"
        data.mkdir(parents=True, mode=0o700)
        try:
            self.copy_data(data)
            token = (data / "gateway_token").read_text().strip()
            word = f"walnut-{uuid.uuid4().hex[:8]}"
            (room / "probe.txt").write_text(f"The word is {word}.\n")
            with TrialGateway(new, room, "new") as gateway:
                url, health = gateway.url, gateway.wait(token)
                if not same(health.get("build_git_sha"), change["commit"]):
                    raise Problem(f"the build says it is {health.get('build_git_sha')}, "
                                  f"not {change['commit'][:7]}")
                before = count_rows(data)
                change.passed("starts on a copy of the data", f"{before} messages")
                self.probe(url, token)
                self.turn(url, token, room, word)
                change.passed("a real turn with a tool")
            change.passed("stops when asked")
            with TrialGateway(old, room, "old") as gateway:
                gateway.wait(token)
                if count_rows(data) < before:
                    raise Problem("the old build lost messages on the new data")
            change.passed("the old build opens the new data")
        finally:
            shutil.rmtree(room, ignore_errors=True)

    def turn(self, url, token, room, word):
        ask = (f"Use the read_file tool to read {room}/probe.txt. "
               "Then reply with only the word that it names.")
        for _ in range(2):   # the model may miss once
            stream = http(url + "/api/chat", token=token, timeout=240, body={"message": ask})
            events = [json.loads(line[6:]) for line in stream.splitlines()
                      if line.startswith("data: {")]
            answer = "".join(e["text"] for e in events if e.get("event") == "content_delta")
            ran = any(e.get("event") == "tool_executed" and e["outcome"]["ok"] for e in events)
            if ran and word in answer:
                return
        raise Problem(f"a turn with a tool gave no right answer (tool ran: {ran}): {answer[-200:]!r}")

    def copy_data(self, dest):
        """What a gateway needs to start, without keys, bots, plugins, jobs or the relay."""
        src = self.path("data")
        for name in ("SOUL.md", "USER.md", "MEMORY.md"):
            if (src / name).is_file():
                shutil.copy(src / name, dest / name)
        for name in ("sessions.db", "audit.db", "rsi.db"):
            if (src / name).is_file():
                copy_db(src / name, dest / name)
        (dest / "gateway_token").write_text(uuid.uuid4().hex)
        (dest / "gateway_token").chmod(0o600)
        (dest / "config.toml").write_text(trial_config((src / "config.toml").read_text(), dest))

    # -- switch and fall back

    def before_switch(self, change):
        check_seal(Path(change["release"]))
        keep = self.path("releases") / f"live-{change['base'][:12]}"
        if not (keep / "SHA256SUMS").is_file():
            keep.mkdir(parents=True, exist_ok=True)
            place(self.path("binary"), keep / "modesty")
            seal(keep)
        check_seal(keep)
        change.save(previous=str(keep))

    def install(self, change):
        place(Path(change["release"]) / "modesty", self.path("binary"))
        self.restart()

    def swap(self, change):
        snap = change.dir / "data-before"
        snap.mkdir(exist_ok=True, mode=0o700)
        while True:
            for db in self.path("data").glob("*.db"):
                if db.stat().st_size:
                    copy_db(db, snap / db.name)
            if not self.busy():
                break
            self.wait_idle(change)   # a turn began meanwhile: let it end and copy again
        # From here on the live service may run the new build.
        change.save(phase="switching", switched_at=time.time(), restarts=0)
        self.install(change)

    def put_back(self, change):
        place(Path(change["previous"]) / "modesty", self.path("binary"))
        self.restart()
        try:
            self.verify(change["base"])
        except Problem as e:
            # The old build cannot work with what the new one left: give it its own data. Never
            # when taken back later on request: that would drop every chat since the switch.
            snap = change.dir / "data-before"
            if change.get("rollback") or not any(snap.glob("*.db")):
                raise
            change.say(f"the old build is not healthy on this data ({e}); restoring the copy from "
                       "just before the switch")
            userctl("stop", self.unit)
            aside = change.dir / "data-after"
            aside.mkdir(exist_ok=True, mode=0o700)
            for db in snap.glob("*.db"):
                for part in self.path("data").glob(db.name + "*"):
                    if part.name in (db.name, db.name + "-wal", db.name + "-shm"):
                        shutil.move(part, aside / part.name)
                place(db, self.path("data") / db.name, 0o600)
            self.restart()
            self.verify(change["base"])
            change.save(data_restored=str(aside))
            change.say(f"chats written since the switch are in {aside}")


class Engine(Target):
    def busy(self):
        health = self.health()
        if not health:
            return "the engine to answer"
        turns = (health.get("active_turns") or 0) + (health.get("waiting_turns") or 0)
        return f"{turns} running turns" if turns else ""

    def unwell(self, health):
        if health.get("ok") is not True:
            return "health is not ok"
        if health.get("tir_worker_connected") is False:
            return "the tool worker is not connected"
        return None

    def trouble(self, change):
        log = run("journalctl", "--user", "-u", self.unit, "--since",
                  f"@{int(change['switched_at'])}", "-o", "cat", "--no-pager", check=False)
        bad = re.search(r"^.*(panicked at|CUDA error|out of memory).*$", log, re.M)
        return bad.group(0)[:160] if bad else None

    def ask(self, url, text, n=48, **extra):
        body = {"model": self.model, "temperature": 0, "reasoning_effort": "none", "max_tokens": n,
                "messages": [{"role": "user", "content": text}], **extra}
        reply = http(url + "/v1/chat/completions", body, timeout=120)
        return reply["choices"][0]["message"]

    @property
    def model(self):
        return self.health().get("model") or "glimmer-1.5-abliterated"

    def probe(self, url):
        answer = self.ask(url, "What is 37 plus 5? Reply with only the number.").get("content")
        if "42" not in (answer or ""):
            raise Problem(f"wrong answer to a short question: {answer!r}")

    def dropin(self):
        """The drop-in that decides which binary runs: the last one that sets ExecStart."""
        folder = self.path("units") / f"{self.unit}.d"
        setters = [p for p in sorted(folder.glob("*.conf")) if "\nExecStart=/" in p.read_text()]
        if not setters:
            raise Problem(f"no drop-in in {folder} sets ExecStart")
        return setters[-1]

    def live_release(self):
        found = re.search(re.escape(str(self.path("releases"))) + r"/([^/\s]+)/",
                          self.dropin().read_text())
        if not found:
            raise Problem(f"{self.dropin()} does not start a release from {self.path('releases')}")
        return self.path("releases") / found.group(1)

    # -- new and check

    def prepare(self, tree, base):
        """The compiled Rust kernels are not in git: take them from a tree with the same source."""
        want = git(tree, "rev-parse", f"{base}:rust-kernels", check=False)
        if not want:
            return
        for line in git(tree, "worktree", "list", "--porcelain").splitlines():
            other = Path(line.removeprefix("worktree "))
            art = other / "rust-kernels/artifacts"
            if (line.startswith("worktree ") and other != tree and any(art.glob("*.cubin"))
                    and git(other, "rev-parse", "HEAD:rust-kernels", check=False) == want
                    and not git(other, "status", "--porcelain", "--", "rust-kernels")):
                shutil.copytree(art, tree / "rust-kernels/artifacts", dirs_exist_ok=True)
                return

    def check(self, change):
        tree = Path(change["worktree"])
        changed = git(tree, "diff", "--name-only", change["base"], "HEAD").splitlines()
        stub = ["--features", "barbatos-cuda-sys/cpu-stub"]
        cargo = ["cargo", "--offline"]
        kernels = any((tree / "rust-kernels/artifacts").glob("*.cubin"))
        build = [(change, "release build", [*cargo, "build", "--release", "--locked", "-p",
                  "barbatos-server", "--features", "rust-kernels"], tree, 3600)]
        if (tree / "rust-kernels/build.sh").is_file() and (
                not kernels or any(f.startswith("rust-kernels/") for f in changed)):
            build.insert(0, (change, "GPU kernels", ["rust-kernels/build.sh"], tree, 3600))
        tests = [(change, "server tests", [*cargo, "test", "--locked", "-p", "barbatos-server",
                  "--bins", *stub], tree, 3600, "target/stub"),
                 (change, "library tests", [*cargo, "test", "--locked", "-p", "barbatos-kv", "-p",
                  "barbatos-rsi", "--lib", *stub], tree, 3600, "target/stub")]
        side_by_side(tests, build)
        change.save(release=str(self.pack(change, tree / "target/release/barbatos")))
        change.say("the build is tried beside the live engine after the owner's yes, before the "
                   "switch: a trial takes GPU time from running chats")

    def pack(self, change, binary):
        old = self.live_release()
        name = change["id"].replace("engine-", "evolve-", 1)
        folder = self.path("releases") / f"{name}-{change['commit'][:7]}"
        if folder == old:
            raise Problem(f"{folder} is live")
        shutil.rmtree(folder, ignore_errors=True)
        folder.mkdir(parents=True)
        place(binary, folder / "barbatos")
        if (old / "kernel").is_dir():   # the tool worker is not in this repo
            shutil.copytree(old / "kernel", folder / "kernel",
                            ignore=shutil.ignore_patterns("__pycache__"))
        conf = [l for l in self.dropin().read_text().splitlines() if not l.startswith("#")]
        note = (f"# Build {change['commit'][:7]} ({change['branch']}), put here by modesty-evolve. "
                f"Way back: modesty-evolve rollback engine")
        text = "\n".join([note, *conf]) + "\n"
        (folder / "service.conf").write_text(text.replace(str(old) + "/", str(folder) + "/"))
        seal(folder)
        return folder

    # -- switch and fall back

    def before_switch(self, change):
        folder = Path(change["release"])
        check_seal(folder)
        conf = self.dropin()
        (change.dir / "previous.conf").write_text(conf.read_text())
        # A second try starts with the checks of the build, not with those of the last trial.
        change.save(previous=str(self.live_release()), dropin=str(conf),
                    checks=change["checks"][:change["build_checks"]])
        self.trial(change, folder)

    def swap(self, change):
        lock = open(self.path("gpu_lock"), "w") if self.path("gpu_lock").parent.is_dir() else None
        if lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
        self.wait_idle(change)
        change.save(phase="switching", switched_at=time.time(), restarts=0)
        self.install(change)

    def install(self, change):
        place(Path(change["release"]) / "service.conf", Path(change["dropin"]), 0o644)
        self.restart()

    def put_back(self, change):
        place(change.dir / "previous.conf", Path(change["dropin"]), 0o644)
        self.restart()
        self.verify(change["base"])

    def command(self, conf):
        """The service's command and settings as `conf` gives them, moved to the trial port."""
        text = conf.read_text().replace("\\\n", " ")
        line = [l for l in text.splitlines() if l.startswith("ExecStart=/")][-1]
        runtime = os.environ.get("XDG_RUNTIME_DIR", f"/run/user/{os.getuid()}")
        line = line.removeprefix("ExecStart=").replace("%t", runtime).replace("%h", str(HOME))
        argv = shlex.split(line)
        port = urllib.parse.urlparse(self.url).port
        sock = str(STATE / "trial-worker.sock")
        argv = [a.replace(f":{port}", f":{self.cfg['trial_port']}") for a in argv]
        argv = [sock if before == "--tir-worker-socket" else a for before, a in zip(["", *argv], argv)]
        env = {k: v for k, v in os.environ.items() if k in ("PATH", "HOME", "USER", "LANG",
                                                            "XDG_RUNTIME_DIR")}
        env.update(x.split("=", 1) for x in shlex.split(self.prop("Environment")) if "=" in x)
        for setting in re.findall(r"^Environment=(.+)$", text, re.M):
            env.update(x.split("=", 1) for x in shlex.split(setting))
        env.pop("BARBATOS_GLIMMER_KEEP_CHATS_DIR", None)   # those are the live engine's chats
        return argv, env

    def trial(self, change, folder):
        """Run the new build as a second engine beside the live one."""
        lock = None
        if self.path("gpu_lock").parent.is_dir():
            lock = open(self.path("gpu_lock"), "w")
            change.say("waiting for the GPU lock")
            fcntl.flock(lock, fcntl.LOCK_EX)
        self.wait_idle(change)
        room, need = gpu("memory.free"), self.memory() + self.cfg["spare_mib"]
        if room is not None and room < need:
            raise Problem(f"the GPU has {room} MiB free and a trial needs about {need}")
        (STATE / "trial-worker.sock").unlink(missing_ok=True)
        argv, env = self.command(folder / "service.conf")
        url = f"http://127.0.0.1:{self.cfg['trial_port']}"
        hot = []
        with open(change.dir / "trial-engine.log", "w") as out:
            proc = subprocess.Popen(argv, env=env, stdout=out, stderr=out, start_new_session=True)
        # If memory runs short, the trial goes first and not somebody's work.
        run("choom", "-n", "1000", "-p", proc.pid, check=False)
        stop = threading.Event()

        def guard():
            while not stop.wait(2):
                if (gpu("temperature.gpu") or 0) >= self.cfg["max_c"]:
                    hot.append(gpu("temperature.gpu"))
                    return kill_group(proc)
        threading.Thread(target=guard, daemon=True).start()
        try:
            self.examine(change, proc, url)
        except (OSError, ValueError, KeyError, Problem) as e:
            if hot:
                raise Problem(f"the GPU reached {hot[0]} °C, so the trial was stopped") from e
            raise Problem(f"trial: {e}; see {change.dir}/trial-engine.log") from e
        finally:
            stop.set()
            kill_group(proc)
            if lock:
                lock.close()

    def examine(self, change, proc, url):
        end = time.time() + self.cfg["start_s"]
        while True:
            try:
                health = http(url + "/health")
                if not self.unwell(health):
                    break
            except (OSError, ValueError):
                health = None
            if proc.poll() is not None:
                raise Problem(f"the engine ended with {proc.returncode}")
            if time.time() > end:
                raise Problem(f"the engine was not ready after {self.cfg['start_s']} s ({health})")
            time.sleep(0.5)
        if not same(health.get("build_git_sha"), change["commit"]):
            raise Problem(f"the build says it is {health.get('build_git_sha')}")
        change.passed("starts beside the live engine")
        self.probe(url)
        code = str(4000 + os.getpid() % 5000)
        log = "\n".join(f"Pump {i * 7 % 91} ran at {i * 13 % 997} rpm for {i % 59} minutes."
                        for i in range(900))
        text = f"{log}\nThe access code is {code}.\n{log}\nWhat is the access code? Only the code."
        for turn in ("read", "read again from memory"):
            if code not in (self.ask(url, text).get("content") or ""):
                raise Problem(f"a long text was not {turn} right")
        change.passed("long text, fresh and from memory")
        tool = {"type": "function", "function": {
            "name": "read_file", "description": "Read a file.",
            "parameters": {"type": "object", "required": ["path"],
                           "properties": {"path": {"type": "string"}}}}}
        call = self.ask(url, "Read the file /etc/hostname with your tool.", 400, tools=[tool])
        args = [json.loads(c["function"]["arguments"]) for c in call.get("tool_calls") or []]
        if not any("hostname" in str(a.get("path")) for a in args):
            raise Problem("no tool call when one was needed")
        change.passed("tool call")
        asked = ["Why is the sky blue?", "What is 37 * 48? Show the steps.",
                 "Translate to French: The meeting moved to Thursday afternoon."]
        new, old = ([self.ask(u, q, seed=7).get("content") for q in asked] for u in (url, self.url))
        equal = sum(a == b for a, b in zip(new, old))
        change.passed("compared with the live engine", f"{equal} of {len(asked)} answers identical")
        script = Path(change.get("worktree") or "/nonexistent") / "scripts/check_release.py"
        if script.is_file():
            step(change, "release checks", ["python3", script, "--port", self.cfg["trial_port"]],
                 script.parent, 900)

    def memory(self):
        pid = self.prop("MainPID")
        for line in run("nvidia-smi", "--query-compute-apps=pid,used_memory",
                        "--format=csv,noheader,nounits", check=False).splitlines():
            if line.split(",")[0].strip() == pid:
                return int(line.split(",")[1])
        return 0


TARGETS = {"harness": Harness, "engine": Engine}


def gpu(field):
    try:
        return int(run("nvidia-smi", f"--query-gpu={field}", "--format=csv,noheader,nounits").split()[0])
    except (Problem, OSError, ValueError, IndexError):
        return None


def kill_group(proc, wait=20):
    for sig in (signal.SIGTERM, signal.SIGKILL):
        try:
            os.killpg(proc.pid, sig)
            proc.wait(wait)
        except ProcessLookupError:
            return
        except subprocess.TimeoutExpired:
            continue


# ---- the trial gateway -----------------------------------------------------

def copy_db(src, dst):
    dst.unlink(missing_ok=True)
    old, new = sqlite3.connect(f"file:{src}?mode=ro", uri=True), sqlite3.connect(dst)
    try:
        old.backup(new)
    finally:
        old.close()
        new.close()
    dst.chmod(0o600)


def count_rows(data):
    if not (data / "sessions.db").is_file():
        return 0
    db = sqlite3.connect(f"file:{data / 'sessions.db'}?mode=ro", uri=True)
    try:
        return db.execute("select count(*) from messages").fetchone()[0]
    finally:
        db.close()


def trial_config(text, data):
    """The live config with everything off that acts on the outside world."""
    top = {"data_dir": f'"{data}"', "cwd": f'"{data.parent}"', "rsi_enabled": "false",
           "hindsight_url": '"http://127.0.0.1:9"', "hindsight_auto_retain": "false",
           "telegram_allowed_chat_ids": "[]"}
    controls = {"sites_enabled": "false", "peers_enabled": "false", "proactivity_enabled": "false",
                "self_modify_enabled": "false"}
    drop = re.compile(r"^\s*(telegram|discord|sms|eager_plugins|"
                      + "|".join([*top, *controls]) + r")\w*\s*=")
    out, skip, section = [f"{k} = {v}" for k, v in top.items()], False, None
    for line in text.splitlines():
        if skip:   # inside a list that spans lines
            skip = "]" not in line
            continue
        header = re.match(r"^\s*\[\[?([^\]]+)\]", line)
        if header:
            section = header.group(1).strip()
        if section in ("extension_controls", "tunnel") or (section or "").startswith("plugins"):
            continue
        if drop.match(line):
            skip = "[" in line and "]" not in line
            continue
        out.append(line)
    out += ["", "[extension_controls]", *(f"{k} = {v}" for k, v in controls.items())]
    return "\n".join(out) + "\n"


class TrialGateway:
    """A gateway that sees the disk read-only, except for its own room, and not the real data."""

    def __init__(self, binary, room, label):
        self.binary, self.room, self.label = Path(binary), Path(room), label

    def __enter__(self):
        with socket.socket() as s:
            s.bind(("127.0.0.1", 0))
            port = s.getsockname()[1]
        hide = [p for p in (HOME / ".modesty", HOME / ".ssh", Path(f"/run/user/{os.getuid()}"))
                if p.is_dir()]
        exe = self.room / f"modesty-{self.label}"
        shutil.copy(self.binary, exe)
        exe.chmod(0o755)
        cmd = ["bwrap", "--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc", "--tmpfs", "/tmp"]
        for path in hide:
            cmd += ["--tmpfs", path]
        cmd += ["--bind", self.room, self.room, "--unshare-pid", "--die-with-parent",
                "--chdir", self.room, exe, "serve", "--bind", f"127.0.0.1:{port}",
                "--config", self.room / "data/config.toml", "--data-dir", self.room / "data"]
        env = {"PATH": os.environ.get("PATH", "/usr/bin"), "HOME": str(self.room), "RUST_LOG": "info",
               "LANG": "C.UTF-8", "MODESTY_OFFLINE": "1", "MODESTY_TUNNEL_PROVIDER": "direct"}
        self.log = open(self.room.parent / f"trial-{self.label}.log", "w+")
        self.proc = subprocess.Popen([str(c) for c in cmd], env=env, stdout=self.log,
                                     stderr=self.log, start_new_session=True)
        self.url = f"http://127.0.0.1:{port}"
        return self

    def wait(self, token):
        """Its health, as soon as it gives one."""
        end, last = time.time() + 45, None
        while time.time() < end and self.proc.poll() is None:
            try:
                return http(self.url + "/api/health", token=token)
            except (OSError, ValueError) as e:
                last = e
                time.sleep(0.3)
        self.log.seek(0)
        said = " ".join(self.log.read()[-500:].split())
        raise Problem(f"the {self.label} build does not run on a copy of the data ({last}): {said}")

    def __exit__(self, kind, _value, _tb):
        started = time.time()
        # bwrap does not pass signals on: ask the gateway itself.
        run("pkill", "-TERM", "-f", f"^{re.escape(str(self.room))}/modesty-{self.label} ", check=False)
        try:
            self.proc.wait(20)
        except subprocess.TimeoutExpired:
            pass
        slow = time.time() - started > 19
        kill_group(self.proc)
        self.log.close()
        if slow and kind is None:
            raise Problem("it did not stop within 20 s when asked")
        return False


# ---- check -----------------------------------------------------------------

def step(change, name, cmd, cwd, timeout, target=None):
    change.say(f"RUN  {name}: {' '.join(map(str, cmd))}")
    log = change.dir / f"{name.replace(' ', '-').lower()}.log"
    env = {**os.environ, "CARGO_TERM_COLOR": "never", "CARGO_BUILD_JOBS": os.environ.get(
        "CARGO_BUILD_JOBS", str(max(2, (os.cpu_count() or 4) // 2)))}
    env["PATH"] = f"{HOME}/.cargo/bin:{env.get('PATH', '')}"
    env["CARGO_TARGET_DIR"] = str(Path(cwd) / (target or "target"))
    started = time.time()
    with open(log, "w") as out:
        try:
            code = subprocess.run(["nice", "-n", "15", *map(str, cmd)], cwd=cwd, env=env, stdout=out,
                                  stderr=subprocess.STDOUT, timeout=timeout).returncode
        except subprocess.TimeoutExpired:
            raise Problem(f"{name}: not done after {timeout} s; see {log}") from None
    if code:
        tail = "\n".join(log.read_text(errors="replace").splitlines()[-25:])
        raise Problem(f"{name} failed; the end of {log}:\n{tail}")
    change.passed(name, f"{time.time() - started:.0f} s")


def side_by_side(*lanes):
    """Run lanes of steps at the same time. Every lane ends before a failure is reported."""
    def lane(steps):
        for one in steps:
            step(*one)
    with ThreadPoolExecutor(len(lanes)) as pool:
        runs = [pool.submit(lane, steps) for steps in lanes]
    problems = [str(e) for e in (run.exception() for run in runs) if e]
    if problems:
        raise Problem("\n".join(problems))


def do_check(change):
    target = TARGETS[change["target"]](change["target"])
    tree = Path(change["worktree"])
    change.save(phase="checking", checks=[], problem=None, release=None)
    try:
        if git(tree, "status", "--porcelain"):
            git(tree, "add", "-A")
            git(tree, "commit", "-q", "-m", change.get("message") or change["why"])
        commit = git(tree, "rev-parse", "HEAD")
        if commit == change["base"]:
            raise Problem("nothing was changed yet")
        if not same(target.live(), change["base"]):
            raise Problem(f"live is {target.live() or 'not answering'} now, and this change starts "
                          f"from {change['base'][:7]}. Run `git -C {tree} rebase --onto <live> "
                          f"{change['base'][:7]}` and then `modesty-evolve rebase {change['id']}`")
        files = git(tree, "diff", "--name-only", change["base"], commit).splitlines()
        change.save(commit=commit, files=files,
                    size=git(tree, "diff", "--shortstat", change["base"], commit),
                    protected=[f for f in files if f.startswith(tuple(target.cfg["protected"]))])
        if shutil.which("gitleaks"):
            step(change, "no secrets", ["gitleaks", "detect", "--no-banner", "--redact", "--source",
                                        ".", "--log-opts", f"{change['base']}..{commit}"], tree, 300)
        target.check(change)
        if git(tree, "status", "--porcelain", "--untracked-files=no"):
            raise Problem("the checks changed files in the worktree; run check again")
        change.save(phase="checked", build_checks=len(change["checks"]))
        change.say(f"RESULT checked: {change['commit'][:7]} is ready to go live")
    except Exception as e:
        change.save(phase="failed", problem=str(e))
        change.say(f"RESULT not ready: {e}")
        if not isinstance(e, Problem):
            raise


# ---- switch ----------------------------------------------------------------

def tell(change, text):
    """Continue the chat that asked for the switch, in the background."""
    if not change.get("session"):
        return None
    harness = Harness("harness")
    body = {"session_id": change["session"], "message":
            f"[From modesty-evolve, not typed by the user] {text}\n"
            f"Log: modesty-evolve log {change['id']}. Go on with your task."}

    def post():
        for _ in range(20):
            try:
                http(harness.url + "/api/chat", body, harness.token(), timeout=1800)
                return
            except urllib.error.HTTPError as e:
                change.say(f"could not continue chat {change['session'][:8]}: {e}")
                return
            except ConnectionRefusedError:
                time.sleep(3)
            except (OSError, ValueError) as e:
                if isinstance(getattr(e, "reason", None), ConnectionRefusedError):
                    time.sleep(3)
                    continue
                return   # the turn runs; its answer is stored in the chat
    thread = threading.Thread(target=post, daemon=True)
    thread.start()
    return thread


def fall_back(change, target, why):
    change.say(f"GOING BACK to {change['base'][:7]}: {why}")
    # From here an interruption means: look at the build that runs, and finish going back.
    change.save(problem=why, phase="switching")
    try:
        target.put_back(change)
    except Exception as e:
        if change.get("rollback"):
            change.say(f"the old build is not healthy ({e}); staying on {change['commit'][:7]}")
            target.install(change)
            target.verify(change["commit"])
            change.save(phase="live", rollback=False, problem=f"could not be taken back: {e}")
            return tell(change, f"Going back failed ({e}), so {change['commit'][:7]} stays live.")
        change.save(phase="down", problem=f"{why}; and going back failed: {e}")
        change.say(f"RESULT DOWN: the old build is not healthy either: {e}")
        run("notify-send", "-u", "critical", f"Modesty {change['target']} is down", str(e), check=False)
        raise SystemExit(3) from e
    change.save(phase="rolled_back", rollback=False)
    change.say(f"RESULT rolled back: {change['base'][:7]} is live and healthy again")
    return tell(change, f"The {change['target']} build {change['commit'][:7]} was taken back: {why}. "
                        f"The build before it, {change['base'][:7]}, is live again and healthy. If it "
                        "failed, find the cause before you try again.")


def do_switch(change):
    """Runs in its own unit. Started again after a kill or a reboot, it continues here."""
    target = TARGETS[change["target"]](change["target"])
    lock = open(STATE / "switch.lock", "w")   # one at a time: each probe needs the other service
    fcntl.flock(lock, fcntl.LOCK_EX)
    change.update(load(change["id"]))
    told = None
    if change["phase"] == "waiting":
        try:
            if not same(target.live(), change["base"]):
                raise Problem(f"live is {target.live() or 'not answering'}, not "
                              f"{change['base'][:7]}; somebody else changed it")
            target.before_switch(change)
            target.wait_idle(change)
            change.say(f"switching {change['base'][:7]} -> {change['commit'][:7]}")
            target.swap(change)
        except Exception as e:
            if change["phase"] == "switching":
                if (thread := fall_back(change, target, str(e))):
                    thread.join(1800)
                return
            change.save(phase="checked", problem=str(e))
            change.say(f"RESULT not switched, live is unchanged: {e}")
            if (thread := tell(change, f"Nothing was switched, live is unchanged: {e}")):
                thread.join(1800)
            if not isinstance(e, Problem):
                raise
            return
    elif change["phase"] in OPEN:
        change.say(f"continuing after an interruption, phase {change['phase']}")
    else:
        return
    if change["phase"] == "switching":
        try:
            target.verify(change["commit"])
        except Exception as e:
            thread = fall_back(change, target, str(e))
            if thread:
                thread.join(1800)
            return
        took = time.time() - change["switched_at"]
        change.save(phase="watching")
        change.say(f"live and healthy after {took:.0f} s; watching for "
                   f"{span(target.cfg['watch_s'])}")
        told = tell(change, f"The new {change['target']} ({change['commit'][:7]}) is live and "
                            f"healthy. It is watched for {span(target.cfg['watch_s'])} and "
                            "goes back by itself if it fails.")
    try:
        why = target.watch(change)
    except Superseded as e:
        change.save(phase="superseded", problem=str(e))
        change.say(f"RESULT stopped watching, nothing touched: {e}")
        return
    if why:
        told = fall_back(change, target, why)
    else:
        change.save(phase="live")
        change.say(f"RESULT live: {change['commit'][:7]} passed its watch")
        if change.get("worktree"):
            shutil.rmtree(Path(change["worktree"]) / "target", ignore_errors=True)
        shutil.rmtree(change.dir / "data-before", ignore_errors=True)
    if told:
        told.join(1800)


def detach(change, verb):
    """Run a verb in a unit of its own, so that no restart of ours can end it."""
    unit = f"modesty-evolve-{verb.strip('_')}-{change['id']}"
    if userctl("is-active", unit, check=False) in ("active", "activating"):
        raise Problem(f"{unit} is already running")
    cmd = ["systemd-run", "--user", "--collect", "--quiet", f"--unit={unit}",
           "-p", "KillMode=mixed", f"--setenv=PATH={os.environ.get('PATH', '/usr/bin:/bin')}"]
    if verb == "_check":
        cmd += ["-p", "OOMScoreAdjust=500"]   # when memory runs short, a build goes first
    else:
        cmd += ["-p", "Restart=on-failure", "-p", "RestartSec=1", "-p", "RestartPreventExitStatus=3"]
    if os.environ.get("MODESTY_EVOLVE_CONFIG"):
        cmd.append(f"--setenv=MODESTY_EVOLVE_CONFIG={os.environ['MODESTY_EVOLVE_CONFIG']}")
    run(*cmd, "python3", SELF, verb, change["id"])


# ---- commands --------------------------------------------------------------

def cmd_new(args):
    slug = re.sub(r"[^a-z0-9]+", "-", args.slug.lower()).strip("-")[:40]
    change_id = f"{args.target}-{slug}"
    if not slug or (STATE / f"{change_id}.json").exists():
        raise Problem(f"{change_id} exists already; pick another name")
    target = TARGETS[args.target](args.target)
    live = target.live()
    if not live:
        raise Problem(f"{target.unit} does not answer, so its commit is not known")
    base = git(target.path("repo"), "rev-parse", "--verify", f"{live}^{{commit}}", check=False)
    if not base:
        raise Problem(f"the live commit {live} is not in {target.path('repo')}; fetch it first")
    tree, branch = target.path("worktrees") / f"evolve-{slug}", f"evolve/{slug}"
    git(target.path("repo"), "worktree", "add", "-q", "--no-track", "-b", branch, tree, base,
        timeout=600)
    target.prepare(tree, base)
    change = Change(id=change_id, target=args.target, why=args.why, base=base, branch=branch,
                    worktree=str(tree), phase="editing", created=time.time())
    change.save()
    change.say(f"new change from live {live}: {args.why}")
    print(f"\nEdit files only in {tree}\nThen run: modesty-evolve check {change_id} --wait")


def cmd_rebase(args):
    change = load(args.id)
    target = TARGETS[change["target"]](change["target"])
    base = git(change["worktree"], "rev-parse", f"{target.live()}^{{commit}}")
    git(change["worktree"], "merge-base", "--is-ancestor", base, "HEAD")
    change.save(base=base, phase="editing")
    print(f"{change['id']} now starts from the live build {base[:7]}; run check again")


def cmd_check(args):
    change = load(args.id)
    if change["phase"] in BUSY:
        raise Problem(f"{args.id} is {change['phase']} right now")
    if change["phase"] == "live":
        raise Problem(f"{args.id} is live already; start a new change")
    change.save(message=args.message, phase="checking", problem=None)
    try:
        detach(change, "_check")
    except Problem:
        change.save(phase="editing")
        raise
    if args.wait:
        args.timeout = 1700
        return cmd_wait(args)
    print(f"checking {args.id} in the background; see `modesty-evolve wait {args.id}`")
    return 0


def cmd_wait(args):
    end = time.time() + args.timeout
    while (change := load(args.id))["phase"] in ("checking", "waiting", "switching"):
        if change["phase"] == "waiting" and change.get("session"):
            print("It waits for your turn to end. End it now; you are told here how it went.")
            return 0
        if time.time() > end:
            print(f"still {change['phase']}; run `modesty-evolve wait {args.id}` again")
            return 0
        time.sleep(1)
    show(change)
    return 1 if change["phase"] in ("failed", "rolled_back", "down") else 0


def card(change):
    """What the owner reads before saying yes."""
    if change["phase"] != "checked":
        raise Problem(f"{change['id']} is '{change['phase']}'; only a checked change can go live"
                      + (f" ({change['problem']})" if change.get("problem") else ""))
    lines = [f"Make the {change['target']} change live: {change['why']}",
             f"{change['base'][:7]} -> {change['commit'][:7]}, {(change.get('size') or 'size unknown').strip()}",
             "Passed: " + ", ".join(c["name"] for c in change.get("checks", []))]
    if change["target"] == "engine":
        lines.append("First it runs beside the live engine for a few minutes, which slows chats")
    if any(f.startswith("desktop/") for f in change.get("files", [])):
        lines.append("Not included: files in desktop/, which are installed when main is merged")
    if change.get("protected"):
        lines.append("CAREFUL, it touches safety code: " + ", ".join(change["protected"][:6]))
    lines.append(f"It waits until nothing runs, and goes back to {change['base'][:7]} by itself if "
                 "it fails")
    return "\n".join(lines)


def last_switch(target_name):
    target = TARGETS[target_name](target_name)
    live = target.live()
    for change in reversed(everything()):
        if change["target"] == target_name and change["phase"] in ("live", "watching"):
            if live and not same(live, change["commit"]):
                raise Problem(f"live is {live}, not {change['commit'][:7]} from {change['id']}: "
                              "somebody else changed it since")
            return change, target
    raise Problem(f"modesty-evolve made no {target_name} build live that it could take back")


def card_for(name):
    if name in TARGETS:
        change, _ = last_switch(name)
        return (f"Put the {name} back from {change['commit'][:7]} to {change['base'][:7]}, the build "
                f"before '{change['why']}'\nChats and settings stay as they are")
    return card(load(name))


def cmd_card(args):
    print(card_for(args.id))


def need_yes(name):
    """The gateway passes on what the owner approved. Stops mistakes, not a hostile program."""
    if os.environ.get("MODESTY_EVOLVE_APPROVED") == name:
        if os.environ.get("MODESTY_EVOLVE_CARD", "").strip() != card_for(name).strip():
            raise Problem(f"{name} is not what was approved any more; ask again")
        return
    if sys.stdin.isatty() and input(f"Go on with {name}? [y/N] ").strip().lower() == "y":
        return
    raise Problem("this needs the owner's yes: call the self_rebuild tool, which asks for it")


def cmd_switch(args):
    change = load(args.id)
    card(change)
    need_yes(args.id)
    for other in everything():
        if other["phase"] in ("waiting", *OPEN):
            raise Problem(f"{other['id']} is {other['phase']} right now")
    check_seal(Path(change["release"]))
    change.save(phase="waiting", session=args.session, problem=None)
    try:
        detach(change, "_switch")
    except Problem:
        change.save(phase="checked")
        raise
    print(f"Scheduled. {change['id']} goes live as soon as nothing runs, this chat included, so end "
          "your turn now. You are told here how it went.")


def cmd_rollback(args):
    change, target = last_switch(args.target)
    need_yes(args.target)
    change.save(phase="switching", session=args.session, rollback=True)
    detach(change, "_rollback")
    print("Scheduled. The old build goes back in as soon as nothing runs, so end your turn now.")


def do_rollback(change):
    target = TARGETS[change["target"]](change["target"])
    with open(STATE / "switch.lock", "w") as lock:
        # A watch that still runs has to let go first.
        userctl("stop", f"modesty-evolve-switch-{change['id']}", check=False)
        fcntl.flock(lock, fcntl.LOCK_EX)
        try:
            target.wait_idle(change)
        except Problem as e:
            change.say(f"going back anyway: {e}")
        thread = fall_back(change, target, "taken back on request")
    if thread:
        thread.join(1800)


def cmd_recover(_args):
    """At login or boot: continue every switch that was cut."""
    for change in everything():
        if change["phase"] in ("waiting", *OPEN):
            verb = "_rollback" if change.get("rollback") else "_switch"
            try:
                detach(change, verb)
                print(f"continuing {change['id']} ({change['phase']})")
            except Problem as e:
                print(e)
        elif change["phase"] == "checking" and userctl(
                "is-active", f"modesty-evolve-check-{change['id']}", check=False) != "active":
            change.save(phase="failed", problem="the check was cut by a restart; run it again")


def cmd_discard(args):
    change = load(args.id)
    if change["phase"] in BUSY:
        raise Problem(f"{args.id} is {change['phase']} right now")
    if Path(change["worktree"]).exists():
        git(TARGETS[change["target"]](change["target"]).path("repo"), "worktree", "remove", "--force",
            change["worktree"], timeout=600)
    release = Path(change.get("release") or "/")
    if (change["phase"] in ("editing", "failed", "checked")   # it was never live
            and release.parent == TARGETS[change["target"]](change["target"]).path("releases")
            and not any(o.get("release") == str(release) for o in everything() if o["id"] != args.id)):
        shutil.rmtree(release, ignore_errors=True)
        change.save(release=None)
    if change["phase"] not in ("live", "rolled_back", "superseded"):
        change.save(phase="discarded")
    print(f"removed {change['worktree']}; its commits stay on {change['branch']}")


def show(change):
    print(f"{change['id']}: {change['phase']}  ({change['updated']})\n  {change['why']}")
    print(f"  {change['base'][:7]} -> {(change.get('commit') or 'not committed')[:13]}  "
          f"{change['branch']}  {change['worktree']}")
    for c in change.get("checks", []):
        print(f"  PASS {c['name']}{': ' + c['detail'] if c['detail'] else ''}")
    if change.get("problem"):
        print("  PROBLEM " + change["problem"].replace("\n", "\n    "))
    if change["phase"] == "checked":
        print(f"  Next: the self_rebuild tool with change=\"{change['id']}\"")


def cmd_status(args):
    if args.id:
        return show(load(args.id))
    for name in TARGETS:
        target = TARGETS[name](name)
        print(f"{name}: live build {target.live() or 'NOT ANSWERING'} ({target.unit})")
    for change in everything():
        print(f"  {change['id']}: {change['phase']}  {change['why'][:80]}")


def cmd_log(args):
    print((load(args.id).dir / "log").read_text(), end="")


def main():
    parser = argparse.ArgumentParser(prog="modesty-evolve", description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = parser.add_subparsers(dest="verb", required=True, metavar="command")

    def add(name, func, *names, **extra):
        p = sub.add_parser(name, **extra)
        for n in names:
            p.add_argument(n)
        p.set_defaults(func=func)
        return p
    p = add("new", cmd_new)
    p.add_argument("target", choices=TARGETS)
    p.add_argument("slug")
    p.add_argument("--why", required=True, help="one sentence, shown to the owner")
    p = add("check", cmd_check, "id")
    p.add_argument("-m", "--message")
    p.add_argument("--wait", action="store_true")
    add("rebase", cmd_rebase, "id")
    p = add("wait", cmd_wait, "id")
    p.add_argument("--timeout", type=int, default=1500)
    p = add("status", cmd_status)
    p.add_argument("id", nargs="?")
    add("log", cmd_log, "id")
    add("card", cmd_card, "id")
    p = add("switch", cmd_switch, "id")
    p.add_argument("--session")
    p = add("rollback", cmd_rollback)
    p.add_argument("target", choices=TARGETS)
    p.add_argument("--session")
    add("discard", cmd_discard, "id")
    add("recover", cmd_recover)
    for name, func in (("_check", do_check), ("_switch", do_switch), ("_rollback", do_rollback)):
        add(name, lambda a, f=func: f(load(a.id)), "id")
    args = parser.parse_args()
    STATE.mkdir(parents=True, exist_ok=True, mode=0o700)
    try:
        return args.func(args) or 0
    except Problem as e:
        print(f"modesty-evolve: {e}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
