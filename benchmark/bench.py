#!/usr/bin/env python3
"""Quark vs ejabberd vs Prosody: the benchmark orchestrator.

    ./bench.py setup              build the load generator and Quark, create every server's
                                  starting state (users, contacts, message archives)
    ./bench.py run                run the suite (default profile: standard) and write a report
    ./bench.py run --profile quick --variants quark,prosody --scenarios latency,rate
    ./bench.py report results/<run>
    ./bench.py compare results/<run1> results/<run2> ...   how much independent runs agree
    ./bench.py clean              remove every container, volume and network this created

Each server runs alone in Docker on its own CPU cores, the load generator runs natively on the
other cores, and before every round each server is put back to the same starting state, so
earlier rounds (a growing archive, say) can't make later ones slower. Needs Docker, Rust and
Python 3.10+. See README.md.
"""
from __future__ import annotations

import argparse
import json
import os
import platform
import re
import shutil
import statistics
import subprocess
import sys
import tempfile
import threading
import time
from dataclasses import dataclass, field
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parent
BUILD = HERE / ".build"
NET = "xmppbench"
USERS = 5000
PASSWORD = "benchpass"

# User ranges, so scenarios never share accounts (and their rosters or archives).
R_MSG = 1          # 1..1000: one-to-one messaging, pings, resumption, mixed load
R_MUC = 2201       # 2201..4200: group chats (100 rooms of 20)
R_PRESENCE = 1501  # 1501..1710: groups of 21 people who all have each other as contacts
R_MAM = 2001       # 2001..2040: 20 people with 1,000 archived messages each, and their partners
R_OFFLINE = 2101   # 2101..2200: offline messages
PRESENCE_USERS, CONTACTS = 210, 20
MAM_QUERIERS, MAM_ARCHIVE = 20, 1000

IMAGES = {
    "ejabberd": os.environ.get("EJABBERD_IMAGE", "ghcr.io/processone/ejabberd:26.09"),
    "prosody": os.environ.get("PROSODY_IMAGE", "prosodyim/prosody:13.0"),
    # Built by `setup` from this checkout (the published image with this checkout's binary),
    # unless QUARK_IMAGE names another.
    "quark": os.environ.get("QUARK_IMAGE", "quark-bench:local"),
}


def log(msg: str) -> None:
    print(f"[{time.strftime('%H:%M:%S')}] {msg}", file=sys.stderr, flush=True)


def sh(*args: str, check: bool = True, capture: bool = True, input: str | None = None,
       timeout: float | None = None) -> str:
    try:
        p = subprocess.run(args, capture_output=capture, text=True, input=input, timeout=timeout)
    except subprocess.TimeoutExpired:
        if check:
            raise
        return ""
    if check and p.returncode != 0:
        raise RuntimeError(f"{' '.join(args[:6])}... failed ({p.returncode}): {(p.stderr or '')[-2000:]}")
    return (p.stdout or "").strip()


def docker(*args: str, **kw) -> str:
    return sh("docker", *args, **kw)


def ensure_image(img: str) -> None:
    """Pull an image only when it isn't here yet (Docker Hub rate-limits anonymous pulls)."""
    if subprocess.run(["docker", "image", "inspect", img], capture_output=True).returncode != 0:
        docker("pull", "-q", img)


# ---------------------------------------------------------------------------------------------
# Servers


@dataclass
class Variant:
    name: str
    server: str          # quark | ejabberd | prosody
    domain: str
    muc: str
    archive: bool        # message history (XEP-0313) on
    note: str
    volumes: dict[str, str] = field(default_factory=dict)  # volume suffix -> mount point
    extra: dict = field(default_factory=dict)

    @property
    def container(self) -> str:
        return f"bench-{self.name}"

    def vol(self, suffix: str, golden: bool = False) -> str:
        return f"bench-{self.name}-{suffix}" + ("-golden" if golden else "")


VARIANTS = {v.name: v for v in [
    Variant("quark", "quark", "quark.bench", "rooms.quark.bench", True,
            "Default settings: history kept 3 months (SQLite).",
            {"data": "/var/lib/quark", "cfg": "/etc/quark"}, {"history": "3m"}),
    Variant("quark-nohistory", "quark", "quark.bench", "rooms.quark.bench", False,
            "History off: routing only.",
            {"data": "/var/lib/quark", "cfg": "/etc/quark"}, {"history": "off"}),
    Variant("ejabberd", "ejabberd", "ejabberd.bench", "conference.ejabberd.bench", True,
            "Stock ejabberd.yml: Mnesia, message archive (mod_mam) on.",
            {"db": "/opt/ejabberd/database"}, {"conf": "ejabberd.yml"}),
    Variant("ejabberd-sqlite", "ejabberd", "ejabberd.bench", "conference.ejabberd.bench", True,
            "Everything in SQLite, as the stock config suggests for the archive.",
            {"db": "/opt/ejabberd/database"}, {"conf": "ejabberd-sqlite.yml", "sqlite": True}),
    Variant("ejabberd-nohistory", "ejabberd", "ejabberd.bench", "conference.ejabberd.bench", False,
            "Stock config with mod_mam removed: routing only.",
            {"db": "/opt/ejabberd/database"}, {"conf": "ejabberd-noarchive.yml"}),
    Variant("prosody", "prosody", "prosody.bench", "conference.prosody.bench", True,
            "Official image, internal file storage, archive (mod_mam, mod_muc_mam) on.",
            {"data": "/var/lib/prosody", "certs": "/etc/prosody/certs"}, {}),
    Variant("prosody-nohistory", "prosody", "prosody.bench", "conference.prosody.bench", False,
            "Official image, no archive: routing only.",
            {"data": "/var/lib/prosody", "certs": "/etc/prosody/certs"}, {}),
]}


@dataclass
class Host:
    server_cpus: str
    loadgen_cpus: str
    memory: str


def default_cpus() -> tuple[str, str]:
    n = os.cpu_count() or 4
    if n >= 12:
        return "0-3", f"4-{n - 1}"
    if n >= 8:
        return "0-3", f"4-{n - 1}"
    half = max(1, n // 2)
    return f"0-{half - 1}", f"{half}-{n - 1}"


def run_args(v: Variant, host: Host) -> list[str]:
    import resource
    nofile = min(200000, resource.getrlimit(resource.RLIMIT_NOFILE)[1])
    args = ["run", "-d", "--name", v.container, "--network", NET, "--cpuset-cpus", host.server_cpus,
            "--memory", host.memory, "--ulimit", f"nofile={nofile}:{nofile}"]
    for suffix, mount in v.volumes.items():
        args += ["-v", f"{v.vol(suffix)}:{mount}"]
    if v.server == "quark":
        args += ["-e", "QUARK_INSTALL=container", IMAGES["quark"]]
    elif v.server == "ejabberd":
        args += ["--tmpfs", "/opt/ejabberd/sockets:uid=9000,gid=9000,mode=0700",
                 "-v", f"{HERE / 'servers/ejabberd' / v.extra['conf']}:/opt/ejabberd/conf/ejabberd.yml:ro",
                 IMAGES["ejabberd"]]
    else:
        env = ["PROSODY_VIRTUAL_HOSTS=prosody.bench", "PROSODY_C2S_RATE_LIMIT=100mb/s",
               "PROSODY_COMPONENTS=conference.prosody.bench:muc"]
        if v.archive:
            # Setting a retention period is what turns mod_mam on in the official image.
            env += ["PROSODY_RETENTION_DAYS=7", "PROSODY_MUC_MODULES=muc_mam"]
        for e in env:
            args += ["-e", e]
        # Started directly as its user: the image's entrypoint goes through runuser, whose PAM
        # limits cut the open-files limit to 1024, and stock Prosody then fails past ~1,000 clients.
        args += ["--user", "100:102", "--entrypoint", "/usr/bin/tini", IMAGES["prosody"], "--", "prosody", "-F"]
    return args


def wait_ready(v: Variant, timeout: float = 600) -> None:
    deadline = time.time() + timeout
    while time.time() < deadline:
        state = docker("inspect", "-f", "{{.State.Status}}", v.container, check=False)
        if state not in ("running", "created"):
            raise RuntimeError(f"{v.container} is {state}\n{container_log(v, 40)}")
        ok = False
        if v.server == "quark":
            ok = '"ok":true' in docker("exec", "-i", v.container, "quark", "ctl", input='{"cmd":"status"}', check=False)
        elif v.server == "ejabberd":
            ok = "is running" in docker("exec", v.container, "ejabberdctl", "status", check=False)
        else:
            ok = "administration console" in docker("exec", "-i", v.container, "prosodyctl", "shell",
                                                     input="server:version()", check=False)
        if ok:
            return
        if v.server == "ejabberd" and "Application ejabberd exited" in container_log(v, 50):
            raise RuntimeError(f"{v.container}: ejabberd stopped while starting")
        time.sleep(1)
    raise RuntimeError(f"{v.container} did not become ready")


def container_log(v: Variant, lines: int) -> str:
    p = subprocess.run(["docker", "logs", "--tail", str(lines), v.container], capture_output=True, text=True)
    return p.stdout + p.stderr


def container_ip(v: Variant) -> str:
    return docker("inspect", "-f", "{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}", v.container)


def piefxis(domain: str, n: int) -> str:
    users = "".join(f"<user name='bench{i}' password='{PASSWORD}'/>" for i in range(1, n + 1))
    return f"<?xml version='1.0' encoding='UTF-8'?><server-data xmlns='urn:xmpp:pie:0'><host jid='{domain}'>{users}</host></server-data>"


def prepare_volumes(v: Variant) -> None:
    for suffix in v.volumes:
        docker("volume", "rm", "-f", v.vol(suffix), check=False)
        docker("volume", "create", v.vol(suffix))
    if v.server == "quark":
        docker("run", "--rm", "-v", f"{v.vol('cfg')}:/c", "-v", f"{HERE / 'servers/quark/quark.toml'}:/src.toml:ro",
               "alpine", "cp", "/src.toml", "/c/quark.toml")
    elif v.server == "ejabberd":
        if v.extra.get("sqlite"):
            # journal_mode=WAL is stored in the file, so create it before ejabberd does.
            with tempfile.TemporaryDirectory() as d:
                import sqlite3
                db = sqlite3.connect(Path(d) / "ejabberd.db")
                db.execute("PRAGMA journal_mode=WAL")
                db.close()
                docker("run", "--rm", "-v", f"{v.vol('db')}:/d", "-v", f"{d}:/src:ro", "alpine",
                       "cp", "/src/ejabberd.db", "/d/")
        docker("run", "--rm", "-v", f"{v.vol('db')}:/d", "alpine", "chown", "-R", "9000:9000", "/d")
    else:
        # A self-signed certificate, made with the image's own openssl.
        docker("run", "--rm", "--user", "0", "--entrypoint", "sh", "-v", f"{v.vol('certs')}:/c", IMAGES["prosody"], "-c",
               "openssl req -x509 -newkey rsa:2048 -nodes -days 3650 "
               "-subj /CN=prosody.bench -addext subjectAltName=DNS:prosody.bench "
               "-keyout /c/prosody.bench.key -out /c/prosody.bench.crt 2>/dev/null && "
               "chown 100:102 /c/* && chmod 640 /c/prosody.bench.key")
        docker("run", "--rm", "-v", f"{v.vol('data')}:/d", "alpine", "chown", "100:102", "/d")


def create_users(v: Variant, n: int) -> None:
    xml = piefxis(v.domain, n)
    if v.server == "quark":
        settings = json.loads(docker("exec", "-i", v.container, "quark", "ctl",
                                     input=json.dumps({"cmd": "settings.get", "args": {"host": v.domain}})))["value"]
        settings["history"] = v.extra["history"]
        out = docker("exec", "-i", v.container, "quark", "ctl", input=json.dumps(
            {"cmd": "settings.set", "args": {"host": v.domain, "settings": settings}}))
        if '"ok":true' not in out:
            raise RuntimeError(out)
        out = json.loads(docker("exec", "-i", v.container, "quark", "ctl",
                                input=json.dumps({"cmd": "account.import", "args": {"xml": xml}})))
        if not out.get("ok"):
            raise RuntimeError(out)
    elif v.server == "ejabberd":
        with tempfile.NamedTemporaryFile("w", suffix=".xml", delete=False) as f:
            f.write(xml)
        os.chmod(f.name, 0o644)  # ejabberd runs as its own user
        docker("cp", f.name, f"{v.container}:/tmp/users.xml")
        os.unlink(f.name)
        docker("exec", v.container, "ejabberdctl", "import_piefxis", "/tmp/users.xml")
    else:
        script = "".join(f'user:create("bench{i}@{v.domain}","{PASSWORD}")\n' for i in range(1, n + 1))
        docker("exec", "-i", v.container, "prosodyctl", "shell", input=script, timeout=1800)


def server_version(v: Variant) -> str:
    if v.server == "quark":
        return docker("exec", v.container, "quark", "--version", check=False)
    if v.server == "ejabberd":
        m = re.search(r"ejabberd (\S+) is running", docker("exec", v.container, "ejabberdctl", "status", check=False))
        return f"ejabberd {m.group(1)}" if m else "ejabberd ?"
    out = docker("exec", v.container, "prosodyctl", "about", check=False)
    m = re.search(r"Prosody (\S+)", out)
    return f"Prosody {m.group(1)}" if m else "Prosody ?"


def copy_volume(src: str, dst: str) -> None:
    docker("volume", "create", dst)
    docker("run", "--rm", "-v", f"{src}:/from:ro", "-v", f"{dst}:/to", "alpine", "sh", "-c",
           "find /to -mindepth 1 -delete && cp -a /from/. /to/")


def stop(v: Variant) -> None:
    """Shuts the server down cleanly before removing it. Killing it would skip its last writes:
    ejabberd's Mnesia archive, for one, comes back empty and has to repair its files on the
    next start."""
    if docker("ps", "-q", "--filter", f"name=^{v.container}$", check=False):
        if v.server == "ejabberd":
            docker("exec", v.container, "ejabberdctl", "stop", check=False, timeout=120)
            docker("exec", v.container, "ejabberdctl", "stopped", check=False, timeout=60)
        docker("stop", "-t", "120", v.container, check=False, timeout=180)
    docker("rm", "-f", v.container, check=False)


def launch(v: Variant, host: Host) -> None:
    """Starts the container and waits for it. ejabberd sometimes restarts its listeners right
    after starting while the old socket still holds the port, and its supervisor then stops the
    whole application ("address already in use", then "Application ejabberd exited"). It's a
    startup race, not load: another start works."""
    attempts = 6
    for attempt in range(attempts):
        stop(v)
        docker(*run_args(v, host))
        try:
            wait_ready(v)
            return
        except RuntimeError as e:
            if attempt == attempts - 1:
                raise
            log(f"{v.container} didn't start ({str(e).splitlines()[0]}); trying again")


def start(v: Variant, host: Host) -> str:
    launch(v, host)
    ip = container_ip(v)
    # One real sign-in proves the server takes clients, not just admin commands.
    for _ in range(60):
        p = subprocess.run([str(loadgen_bin()), "--addr", f"{ip}:5222", "--domain", v.domain, "--scenario", "login",
                            "--users", "1", "--concurrency", "1", "--label", "ready"], capture_output=True, text=True)
        if p.returncode == 0 and '"failures":0' in p.stdout:
            return ip
        time.sleep(1)
    raise RuntimeError(f"{v.container}: no client could sign in:\n{p.stderr[-1000:]}")


# ---------------------------------------------------------------------------------------------
# Building


def loadgen_bin() -> Path:
    return BUILD / "xmppbench"


def build_loadgen() -> None:
    """The load generator is a crate in this workspace (benchmark/loadgen)."""
    BUILD.mkdir(exist_ok=True)
    env = dict(os.environ, CARGO_TARGET_DIR=str(BUILD / "target"))
    subprocess.run(["cargo", "build", "--release", "--locked", "-p", "xmppbench"], cwd=REPO, env=env, check=True)
    shutil.copy2(BUILD / "target/release/xmppbench", loadgen_bin())


def build_quark() -> None:
    """The published image with this checkout's binary in it: building the whole image needs the
    dashboard's npm packages, which the benchmark doesn't use."""
    if os.environ.get("QUARK_IMAGE"):
        ensure_image(IMAGES["quark"])
        return
    log("building Quark from this checkout (cargo build --release)")
    target = BUILD / "target"
    env = dict(os.environ, CARGO_TARGET_DIR=str(target))
    commit = sh("git", "-C", str(REPO), "rev-parse", "HEAD", check=False)
    if commit:
        env["QUARK_COMMIT"] = commit
    subprocess.run(["cargo", "build", "--release", "--locked", "-p", "quark", "--bin", "quark"],
                   cwd=REPO, env=env, check=True)
    ctx = BUILD / "quark-image"
    ctx.mkdir(exist_ok=True)
    shutil.copy2(target / "release/quark", ctx / "quark")
    base = os.environ.get("QUARK_BASE_IMAGE", "ghcr.io/slukedev/quark:edge")
    (ctx / "Dockerfile").write_text(f"FROM {base}\nCOPY quark /usr/local/bin/quark\n")
    ensure_image(base)
    docker("build", "-q", "-t", IMAGES["quark"], str(ctx))


# ---------------------------------------------------------------------------------------------
# Measuring the server


class Sampler:
    """Samples a container's CPU time and resident memory four times a second, straight from
    its cgroup and /proc (cheaper and finer than `docker stats`)."""

    def __init__(self, container: str, extra_pid: int | None = None):
        pid = int(docker("inspect", "-f", "{{.State.Pid}}", container))
        self.cpu_file, self.procs_file = self._paths(pid)
        self.samples: list[tuple[float, float, float]] = []  # (time, cpu seconds, rss MiB)
        self.loadgen: list[tuple[float, float]] = []          # (time, loadgen cpu seconds)
        self.extra_pid = extra_pid
        self._stop = threading.Event()
        self._t = threading.Thread(target=self._loop, daemon=True)
        self._t.start()

    @staticmethod
    def _paths(pid: int) -> tuple[Path, Path]:
        for line in Path(f"/proc/{pid}/cgroup").read_text().splitlines():
            hid, ctrls, path = line.split(":", 2)
            if hid == "0" and ctrls == "":
                for root in (Path("/sys/fs/cgroup"), Path("/sys/fs/cgroup/unified")):
                    d = root / path.lstrip("/")
                    if (d / "cpu.stat").exists() and (d / "cgroup.procs").exists():
                        return d / "cpu.stat", d / "cgroup.procs"
            if "cpuacct" in ctrls.split(","):
                for name in ("cpuacct", "cpu,cpuacct", ctrls):
                    d = Path("/sys/fs/cgroup") / name / path.lstrip("/")
                    if (d / "cpuacct.usage").exists():
                        return d / "cpuacct.usage", d / "cgroup.procs"
        raise RuntimeError("can't find the container's cgroup")

    def _cpu(self) -> float:
        t = self.cpu_file.read_text()
        if self.cpu_file.name == "cpuacct.usage":
            return int(t) / 1e9
        m = re.search(r"usage_usec (\d+)", t)
        return int(m.group(1)) / 1e6 if m else 0.0

    def _rss(self) -> float:
        total = 0
        for p in self.procs_file.read_text().split():
            try:
                for line in Path(f"/proc/{p}/status").read_text().splitlines():
                    if line.startswith("VmRSS:"):
                        total += int(line.split()[1])
                        break
            except OSError:
                pass
        return total / 1024

    def _loop(self) -> None:
        tick = os.sysconf("SC_CLK_TCK")
        while not self._stop.is_set():
            now = time.time()
            try:
                self.samples.append((now, self._cpu(), self._rss()))
            except OSError:
                pass
            if self.extra_pid:
                try:
                    f = Path(f"/proc/{self.extra_pid}/stat").read_text().rsplit(")", 1)[1].split()
                    self.loadgen.append((now, (int(f[11]) + int(f[12])) / tick))
                except (OSError, IndexError):
                    pass
            self._stop.wait(0.25)

    def stop(self) -> None:
        self._stop.set()
        self._t.join()

    def wait_idle(self, below_pct: float = 5.0, quiet_s: float = 2.0, limit_s: float = 60.0) -> float:
        """Waits until the server has used under `below_pct` of a core for `quiet_s` seconds, so
        work left over from one test (an archive still being written, say) doesn't land on the
        next. Returns how long it waited."""
        start = time.time()
        while time.time() - start < limit_s:
            time.sleep(quiet_s)
            s = [x for x in self.samples if x[0] >= time.time() - quiet_s]
            if len(s) >= 2 and 100 * (s[-1][1] - s[0][1]) / max(1e-9, s[-1][0] - s[0][0]) < below_pct:
                break
        return time.time() - start

    def rss_now(self) -> float:
        return self._rss()

    def window(self, start: float, end: float) -> dict:
        """CPU use (100 = one core) and memory between two times."""
        # The samples inside the window plus one on each side, so short windows still get two.
        allx = list(self.samples)
        i = max(0, next((k for k, x in enumerate(allx) if x[0] >= start), len(allx)) - 1)
        j = next((k for k, x in enumerate(allx) if x[0] > end), len(allx) - 1)
        s = allx[i:j + 1]
        out: dict = {}
        if len(s) >= 2:
            out["cpu_pct"] = round(100 * (s[-1][1] - s[0][1]) / (s[-1][0] - s[0][0]), 1)
            out["cpu_seconds"] = round(s[-1][1] - s[0][1], 3)
            out["rss_mib_median"] = round(statistics.median(x[2] for x in s), 1)
            out["rss_mib_max"] = round(max(x[2] for x in s), 1)
            peaks = [100 * (b[1] - a[1]) / (b[0] - a[0]) for a, b in zip(s, s[1:]) if b[0] > a[0]]
            out["cpu_pct_peak"] = round(max(peaks), 1) if peaks else None
        lg = [x for x in self.loadgen if start - 0.3 <= x[0] <= end + 0.3]
        if len(lg) >= 2:
            out["loadgen_cpu_pct"] = round(100 * (lg[-1][1] - lg[0][1]) / (lg[-1][0] - lg[0][0]), 1)
        return out


# ---------------------------------------------------------------------------------------------
# The suite


@dataclass
class Scenario:
    id: str
    title: str
    args: list[str]
    applies: str = "all"      # all | base (one per server) | history (history on) | base+sqlite
    profiles: tuple = ("quick", "standard", "full")


def scenarios(profile: str) -> list[Scenario]:
    q = profile == "quick"
    f = profile == "full"
    dur = "5s" if q else ("30s" if f else "15s")
    step = "4s" if q else ("10s" if f else "6s")
    warm = "1s" if q else "2s"
    # Saturation tests need the pipeline full before measuring: a slow server's round trip
    # can be several seconds with 5,000 messages in flight.
    sat_warm = "3s" if q else "8s"
    sat_dur = "8s" if q else ("40s" if f else "20s")
    sweep = ["--step", step, "--warmup", warm, "--slo", "100"]
    login_users = "500" if q else "2000"
    s = [
        Scenario("login-plain", "Sign-ins, password sent as is (SASL PLAIN), 100 at once",
                 ["--scenario", "login", "--mech", "PLAIN", "--users", login_users, "--concurrency", "100"], "base+sqlite"),
        Scenario("login-scram", "Sign-ins, strongest SCRAM each server offers, 100 at once",
                 ["--scenario", "login", "--mech", "auto", "--users", login_users, "--concurrency", "100"], "base+sqlite"),
        Scenario("latency", "Message round trip at light load: 10 conversations, 1 message in flight each",
                 ["--scenario", "pingpong", "--first", str(R_MSG), "--pairs", "10", "--window", "1", "--duration", dur, "--warmup", warm]),
        Scenario("throughput-100", "Messages/s: 100 conversations, 10 in flight each",
                 ["--scenario", "pingpong", "--first", str(R_MSG), "--pairs", "100", "--window", "10", "--duration", sat_dur, "--warmup", sat_warm]),
        Scenario("throughput-500", "Messages/s: 500 conversations, 10 in flight each",
                 ["--scenario", "pingpong", "--first", str(R_MSG), "--pairs", "500", "--window", "10", "--duration", sat_dur, "--warmup", sat_warm]),
        Scenario("throughput-4k", "Messages/s with 4 KB messages: 50 conversations, 10 in flight each",
                 ["--scenario", "pingpong", "--first", str(R_MSG), "--pairs", "50", "--window", "10", "--body", "4096", "--duration", sat_dur, "--warmup", sat_warm]),
        Scenario("rate", "Fixed-rate one-to-one messaging: highest rate with p99 under 100 ms and nothing lost",
                 ["--scenario", "rate", "--first", str(R_MSG), "--pairs", "100",
                  "--rates", "250,500,1000,2000,4000,8000,16000,32000,64000,128000"] + sweep),
        # 2,000 people, so even the top step is 3.2 posts a second each: Quark limits a group chat
        # member to 4 a second (a flood protection that can't be turned off), and a test that
        # crossed it would measure the limit, not the server.
        Scenario("muc", "Group chats: 100 rooms of 20 people, every post delivered to all 20",
                 ["--scenario", "muc", "--first", str(R_MUC), "--rooms", "100", "--members", "20", "--concurrency", "100",
                  "--rates", "10,25,50,100,200,400,800,1600,3200,6400"] + sweep),
        Scenario("presence", "Presence: a status change reaches 20 contacts",
                 ["--scenario", "presence", "--first", str(R_PRESENCE), "--users", str(PRESENCE_USERS), "--contacts", str(CONTACTS),
                  "--rates", "25,50,100,200,400,800,1600,3200,6400"] + sweep, "base"),
        Scenario("iq", "Server pings (XEP-0199): 50 clients, 10 in flight each",
                 ["--scenario", "iq", "--first", str(R_MSG), "--users", "50", "--window", "10", "--duration", dur, "--warmup", warm], "base"),
        Scenario("history", "History catch-up (XEP-0313): 20 people page back 50 messages at a time",
                 ["--scenario", "mam", "--first", str(R_MAM), "--queriers", str(MAM_QUERIERS), "--archive", str(MAM_ARCHIVE),
                  "--page", "50", "--fill", "never", "--duration", dur, "--warmup", warm], "history"),
        Scenario("offline", "Offline messages: 50 people sign in to 50 waiting messages each",
                 ["--scenario", "offline", "--first", str(R_OFFLINE), "--queriers", "50", "--offline", "50", "--rounds", "1" if q else "3"],
                 "base+sqlite"),
        Scenario("resume", "Reconnecting phones: stream resumption (XEP-0198), 200 at a time",
                 ["--scenario", "resume", "--first", str(R_MSG), "--users", "200", "--concurrency", "50", "--rounds", "2" if q else "3"], "base"),
        Scenario("mixed", "A day on a community server: 1,000 people online, 200 messages/s, 50 pings/s",
                 ["--scenario", "mixed", "--first", str(R_MSG), "--users", "1000", "--rate", "200", "--iq-rate", "50",
                  "--duration", "20s" if q else ("60s" if f else "40s"), "--warmup", warm]),
        Scenario("idle", "Memory: 5,000 people signed in and idle",
                 ["--scenario", "idle", "--users", "2000" if q else str(USERS), "--concurrency", "200",
                  "--duration", "15s" if q else "30s"], "base"),
    ]
    return s


def applies(sc: Scenario, v: Variant) -> bool:
    base = v.name in ("quark", "ejabberd", "prosody")
    return {
        "all": True,
        "base": base,
        "history": v.archive,
        "base+sqlite": base or v.name == "ejabberd-sqlite",
    }[sc.applies]


def run_loadgen(v: Variant, ip: str, sc: Scenario, host: Host, sampler_box: list, logf) -> list[dict]:
    cmd = ["taskset", "-c", host.loadgen_cpus, str(loadgen_bin()), "--addr", f"{ip}:5222", "--domain", v.domain,
           "--label", f"{v.name}/{sc.id}", "--muc-domain", v.muc] + sc.args
    logf.write(f"$ {' '.join(cmd)}\n")
    logf.flush()
    p = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=logf, text=True)
    sampler_box[0].extra_pid = p.pid
    lines = []
    assert p.stdout
    for line in p.stdout:
        line = line.strip()
        if line.startswith("{"):
            lines.append(json.loads(line))
    p.wait()
    sampler_box[0].extra_pid = None
    if p.returncode != 0:
        lines.append({"error": f"load generator exited with {p.returncode}", "scenario": sc.id})
    return lines


def setup(args) -> None:
    BUILD.mkdir(exist_ok=True)
    log("building the load generator")
    build_loadgen()
    if not args.skip_build:
        build_quark()
    for name in ("ejabberd", "prosody"):
        ensure_image(IMAGES[name])
    ensure_image("alpine")
    docker("network", "create", NET, check=False)
    host = host_from(args)
    for name in selected(args.variants):
        v = VARIANTS[name]
        log(f"{name}: creating {USERS} users, contacts and archives")
        prepare_volumes(v)
        launch(v, host)
        create_users(v, USERS)
        ip = start(v, host)  # restart, so settings and users are loaded the normal way
        lg = [str(loadgen_bin()), "--addr", f"{ip}:5222", "--domain", v.domain, "--label", f"{v.name}/setup"]
        sh(*lg, "--scenario", "presence-setup", "--first", str(R_PRESENCE), "--users", str(PRESENCE_USERS),
           "--contacts", str(CONTACTS), capture=False)
        if v.archive:
            sh(*lg, "--scenario", "mam", "--first", str(R_MAM), "--queriers", str(MAM_QUERIERS), "--archive",
               str(MAM_ARCHIVE), "--fill", "always", "--duration", "1s", "--warmup", "0s", capture=False)
        stop(v)
        for suffix in v.volumes:
            copy_volume(v.vol(suffix), v.vol(suffix, golden=True))
        check_state(v, host)
        log(f"{name}: ready ({server_version_from_image(v, host)})")
    log("setup done")


def check_state(v: Variant, host: Host) -> None:
    """Restores the saved state into a fresh container and checks the archives survived."""
    if not v.archive:
        return
    restore(v)
    ip = start(v, host)
    out = sh(str(loadgen_bin()), "--addr", f"{ip}:5222", "--domain", v.domain, "--label", f"{v.name}/check",
             "--scenario", "mam", "--first", str(R_MAM), "--queriers", str(MAM_QUERIERS), "--archive", str(MAM_ARCHIVE),
             "--fill", "never", "--duration", "1s", "--warmup", "0s")
    stop(v)
    r = json.loads(out.splitlines()[-1])
    seen = r.get("archive_seen", -1)
    # Prosody doesn't report a count (-1); full pages show its archive is there.
    if (seen >= 0 and seen < MAM_ARCHIVE) or r.get("short_pages", 0) > 0:
        raise RuntimeError(f"{v.name}: saved archive is incomplete ({seen} messages, {r.get('short_pages')} short pages)")


def server_version_from_image(v: Variant, host: Host) -> str:
    start(v, host)
    out = server_version(v)
    stop(v)
    return out


def restore(v: Variant) -> None:
    for suffix in v.volumes:
        copy_volume(v.vol(suffix, golden=True), v.vol(suffix))


def selected(names: str | None) -> list[str]:
    if not names:
        return list(VARIANTS)
    out = [n.strip() for n in names.split(",") if n.strip()]
    for n in out:
        if n not in VARIANTS:
            sys.exit(f"unknown variant {n}; known: {', '.join(VARIANTS)}")
    return out


def host_from(args) -> Host:
    sc, lc = default_cpus()
    return Host(args.server_cpus or sc, args.loadgen_cpus or lc, args.memory)


def environment(host: Host, variants: list[str], profile: str) -> dict:
    cpu = ""
    try:
        cpu = next(l.split(":", 1)[1].strip() for l in Path("/proc/cpuinfo").read_text().splitlines() if l.startswith("model name"))
    except (OSError, StopIteration):
        pass
    mem = 0
    try:
        mem = int(next(l.split()[1] for l in Path("/proc/meminfo").read_text().splitlines() if l.startswith("MemTotal"))) // 1024
    except (OSError, StopIteration):
        pass
    images = {}
    for name, img in IMAGES.items():
        images[name] = {"image": img,
                        "id": docker("image", "inspect", "-f", "{{.Id}}", img, check=False),
                        "digest": docker("image", "inspect", "-f", "{{join .RepoDigests \",\"}}", img, check=False)}
    return {
        "date": time.strftime("%Y-%m-%d %H:%M:%S %Z"),
        "profile": profile,
        "cpu_model": cpu, "cpus": os.cpu_count(), "memory_mib": mem,
        "kernel": platform.release(), "docker": docker("version", "-f", "{{.Server.Version}}", check=False),
        "server_cpus": host.server_cpus, "loadgen_cpus": host.loadgen_cpus, "server_memory": host.memory,
        "quark_commit": sh("git", "-C", str(REPO), "rev-parse", "--short", "HEAD", check=False),
        "images": images, "variants": {n: VARIANTS[n].note for n in variants},
    }


def run(args) -> None:
    host = host_from(args)
    names = selected(args.variants)
    for n in names:
        if not docker("volume", "ls", "-q", "--filter", f"name=^{VARIANTS[n].vol(next(iter(VARIANTS[n].volumes)), True)}$"):
            sys.exit(f"{n} has no starting state; run ./bench.py setup first")
    if not loadgen_bin().exists():
        build_loadgen()
    suite = [s for s in scenarios(args.profile) if not args.scenarios or s.id in args.scenarios.split(",")]
    out_dir = Path(args.out) if args.out else HERE / "results" / time.strftime("%Y-%m-%d-%H%M%S")
    out_dir.mkdir(parents=True, exist_ok=True)
    env = environment(host, names, args.profile)
    env["repeat"] = args.repeat
    env["scenarios"] = {s.id: s.title for s in suite}
    env["versions"] = {}
    raw = open(out_dir / "raw.jsonl", "a")
    logf = open(out_dir / "loadgen.log", "a")
    log(f"results: {out_dir}")
    log(f"server on CPUs {host.server_cpus}, load generator on CPUs {host.loadgen_cpus}")
    t_start = time.time()
    try:
        for rnd in range(args.repeat):
            # Rotate the order so no server always goes first or last.
            order = names[rnd % len(names):] + names[:rnd % len(names)]
            for name in order:
                v = VARIANTS[name]
                log(f"round {rnd + 1}/{args.repeat}: {name}")
                restore(v)
                ip = start(v, host)
                env["versions"][name] = server_version(v)
                sampler = Sampler(v.container)
                box = [sampler]
                time.sleep(3)
                for sc in suite:
                    if not applies(sc, v):
                        continue
                    rss_before = sampler.rss_now()
                    t0 = time.time()
                    lines = run_loadgen(v, ip, sc, host, box, logf)
                    for r in lines:
                        r.update(variant=name, server=v.server, round=rnd + 1, scenario_id=sc.id)
                        ws, we = r.get("window_start_ns"), r.get("window_end_ns")
                        if ws and we:
                            r["resources"] = sampler.window(ws / 1e9, we / 1e9)
                        else:
                            r["resources"] = sampler.window(t0, time.time())
                        r["resources"]["rss_mib_before"] = round(rss_before, 1)
                        raw.write(json.dumps(r) + "\n")
                    raw.flush()
                    summary = next((x for x in lines if x.get("kind") == "summary"), lines[-1] if lines else {})
                    waited = sampler.wait_idle()
                    log(f"  {sc.id}: {short(summary)}" + (f" (server busy {waited:.0f}s after)" if waited > 5 else ""))
                sampler.stop()
                stop(v)
    finally:
        env["seconds"] = round(time.time() - t_start)
        (out_dir / "environment.json").write_text(json.dumps(env, indent=2))
        raw.close()
        logf.close()
        for name in names:
            stop(VARIANTS[name])
    report_dir(out_dir)


def short(r: dict) -> str:
    for k in ("max_rate_per_s", "messages_per_s", "logins_per_s", "queries_per_s", "iq_per_s"):
        if k in r:
            return f"{k}={r[k]}"
    if "error" in r:
        return r["error"]
    return ""


def report_dir(out_dir: Path) -> None:
    sys.path.insert(0, str(HERE / "report"))
    import report  # noqa: E402
    report.main(out_dir)
    log(f"report: {out_dir / 'report.md'}")


def clean(_args) -> None:
    for c in docker("ps", "-aq", "--filter", "name=bench-").split():
        docker("rm", "-f", c, check=False)
    for vname in docker("volume", "ls", "-q", "--filter", "name=bench-").split():
        docker("volume", "rm", "-f", vname, check=False)
    docker("network", "rm", NET, check=False)
    log("removed the benchmark containers, volumes and network")


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", required=True)
    for name in ("setup", "run"):
        p = sub.add_parser(name)
        p.add_argument("--variants", help=f"comma separated (default: all of {', '.join(VARIANTS)})")
        p.add_argument("--server-cpus", help="CPUs for the server (default: half the machine, at most 4)")
        p.add_argument("--loadgen-cpus", help="CPUs for the load generator (default: the rest)")
        p.add_argument("--memory", default="4g", help="server memory cap (default 4g)")
    sub.choices["setup"].add_argument("--skip-build", action="store_true", help="reuse the Quark image already built")
    r = sub.choices["run"]
    r.add_argument("--profile", choices=("quick", "standard", "full"), default="standard")
    r.add_argument("--scenarios", help="comma separated scenario ids (default: all)")
    r.add_argument("--repeat", type=int, default=3, help="rounds; the report shows the median (default 3)")
    r.add_argument("--out", help="results folder (default results/<date>)")
    p = sub.add_parser("report")
    p.add_argument("dir")
    p = sub.add_parser("compare", help="compare independent runs (writes results/COMPARISON.md)")
    p.add_argument("dirs", nargs="+")
    sub.add_parser("clean")
    a = ap.parse_args()
    if a.cmd == "setup":
        setup(a)
    elif a.cmd == "run":
        run(a)
    elif a.cmd == "report":
        report_dir(Path(a.dir))
    elif a.cmd == "compare":
        sys.path.insert(0, str(HERE / "report"))
        import contextlib
        import io
        import compare  # noqa: E402
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            compare.main([Path(d) for d in a.dirs])
        (HERE / "results" / "COMPARISON.md").write_text(buf.getvalue())
        log(f"wrote {HERE / 'results' / 'COMPARISON.md'}")
    else:
        clean(a)


if __name__ == "__main__":
    main()
