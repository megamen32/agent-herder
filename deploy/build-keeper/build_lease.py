#!/usr/bin/env python3
"""Ordinary build commands take their share of the machine by themselves.

Installed under the names in TOOLS, before the real programs in PATH (`install.sh`).
The agent only says `cargo test`. A light command passes at once. A heavy one starts
as soon as what it needs is free, beside others: how much memory and how many cores
it needs is learned from its earlier runs in this project. No room: it waits, small
ones may overtake it for a while. Eligible checks may overflow to an enrolled
worker; otherwise, no room in time: CI builds it where the project has CI.
A busy or unknown output disk limits admission to one build at a time.
An operator can hold all builds with a reason in the file `quiet` beside the book. No build has a limit of its own: only when the
server itself runs out of memory
the youngest build is paused, and if that does not help ended and put back into the
queue. Herder's list of shared resources (`resource_status`) shows what runs. Whatever
fails in here is said and the command runs.
"""
import contextlib, ctypes, fcntl, json, os, re, signal, subprocess, sys, time

from pathlib import Path

import build_lease_cargo as cargo_scratch
import build_lease_disk as io_disk
import build_lease_remote as remote

SCRIPT = re.compile(r"^(build|test|check|typecheck|e2e|bench|coverage)([:.-]|$)")
NODE = {"gb": 3, "cores": 4, "words": {"test", "t", "tst", "build"}, "script": True}
# gb and cores: the guess for a command not seen before; words: the heavy commands (None: all).
TOOLS = {
    "cargo": {"kind": "cargo", "gb": 8, "cores": 8, "with_value": {"-C", "-Z", "--config", "--color"},
              "words": {"build", "b", "check", "c", "test", "t", "run", "r", "clippy", "bench", "install", "doc", "d", "rustc", "nextest", "miri"}},
    "go": {"kind": "go", "gb": 4, "cores": 8, "with_value": {"-C"}, "words": {"build", "test", "install", "vet"}},
    "npm": {**NODE, "kind": "node", "with_value": {"--prefix", "-w", "--workspace"}},
    "pnpm": {**NODE, "kind": "node", "with_value": {"-C", "--dir", "--filter", "-F"}},
    "yarn": {**NODE, "kind": "node", "with_value": {"--cwd"}},
    "npx": {**NODE, "kind": "node", "with_value": {"-p", "--package"}, "script": False, "words": {"vitest", "jest", "tsc", "webpack", "playwright"}},
    "pytest": {"kind": "python", "gb": 2, "cores": 2, "with_value": set(), "words": None},
}
QUESTIONS = {"--help", "-h", "--version", "-V", "--collect-only"}
HELD = "BUILD_LEASE_HELD"
WITH_CI, WITHOUT_CI = 600, 3600  # seconds until "no room in time"
OVERTAKEN = 300  # so long others may start before one that waits
RESERVE = 0.12  # share of memory and cores that stays with K3s, databases and the system
DISK_UTIL, DISK_LATENCY = 80, 20  # % busy and ms per I/O: wait beside existing builds
SHORT, CALM, STALL = 0.04, 0.08, 20  # free share of memory from which the server is short, until it is calm again; or % of time all wait for memory
PATIENT = 30  # seconds a paused build waits for the server to recover before it is ended
RUNS = 10  # so many earlier runs are remembered


# ---- pure ----

def command(tool, args):
    """Index of the tool's own command, or None: `+stable --locked test` gives 2."""
    skip = False
    for at, arg in enumerate(args):
        if skip:
            skip = False
        elif arg in tool["with_value"]:
            skip = True
        elif not arg.startswith(("-", "+")):
            return at
    return None


def own(args):
    """The arguments of the tool itself, without those of the program it runs."""
    return args[:args.index("--")] if "--" in args else args


def heavy(tool, args):
    if QUESTIONS & set(own(args)):
        return False
    if tool["words"] is None:
        return True
    at = command(tool, args)
    if at is None:
        return False
    if tool.get("script") and args[at] in ("run", "run-script"):
        return bool(SCRIPT.match(next(iter(args[at + 1:]), "")))
    return args[at] in tool["words"]


def build_of_run(name, tool, args):
    """What `cargo run` compiles, or None. The app itself must not hold the lease."""
    at = command(tool, args)
    if name != "cargo" or at is None or args[at] not in ("run", "r"):
        return None
    return own(args)[:at] + ["build"] + own(args)[at + 1:]


def project(folder, dot_git):
    """Its name, the same for every worktree and temporary copy. `dot_git`: the text of a worktree's .git file, or None."""
    found = re.match(r"gitdir: (.+)/\.git/worktrees/", dot_git or "")
    name = os.path.basename(found[1] if found else folder)
    return re.sub(r"\.(?=\w*[A-Z0-9])\w{6,}$", "", name)  # the random end of a mktemp folder


def key(name, tool, args, project):
    """What is learned together: `herder cargo test`."""
    at = command(tool, args)
    word = "" if at is None or tool["words"] is None else args[at + 1] if args[at] in ("run", "run-script") and len(args) > at + 1 and tool.get("script") else args[at]
    return " ".join(part for part in (project, tool["kind"], word) if part)


def need(learned, key, tool, cores):
    """Expected {gb, cores}: the most of the earlier runs with a margin, else of this project, else the guess.
    Never more cores than builds may have on this machine, or it would wait for ever."""
    most = (1 - RESERVE) * cores
    runs = learned.get(key) or [run for name, runs in learned.items() if name.startswith(" ".join(key.split(" ")[:2]) + " ") for run in runs]
    if not runs:
        return {"gb": tool["gb"], "cores": min(most, tool["cores"])}
    return {"gb": round(max(0.3, 1.2 * max(run["gb"] for run in runs)), 1), "cores": min(most, max(0.5, max(run["cores"] for run in runs)))}


def learn(learned, key, run):
    return {**learned, key: [*learned.get(key, []), run][-RUNS:]}


def room(free, total, cores, running):
    """What a new build may take: the free memory less the reserve and what the running ones will still grow by."""
    growth = sum(max(0, one["gb"] - one.get("used", 0)) for one in running)
    return {"gb": free - RESERVE * total - growth, "cores": (1 - RESERVE) * cores - sum(one["cores"] for one in running)}


def fits(need, room):
    return need["gb"] <= room["gb"] and need["cores"] <= room["cores"]


def hold(readings, quiet, running=0):
    """The operator can stop admissions; I/O alone must never keep the running set empty."""
    if quiet or not running:
        return quiet
    if not readings or None in readings:
        return "build output disk load is unknown; allowing one build at a time"
    if any(util >= DISK_UTIL and (latency is None or latency >= DISK_LATENCY)
           for util, latency in readings):
        return "a build output disk is overloaded"
    return None


def step(me, waiting, room, now, patience, held=None, running=0, legacy_disk=False):
    """"run", "wait" or "late" for `me` in `waiting` (oldest first)."""
    waited = now - me["since"]
    # An unrelated disk must not block a healthy build through queue ordering.
    before = [one for one in waiting if (one["since"], one["pid"]) < (me["since"], me["pid"])
              and (not running or not one.get("disk_wait"))
              # Wrappers already waiting at install time still use the old global hold.
              and not (legacy_disk and "disk_wait" not in one)]
    held_back = any(fits(one, room) or (running and now - one["since"] >= OVERTAKEN) for one in before)
    if fits(me, room) and not held_back and not held:
        return "run"
    return "late" if waited >= patience else "wait"


def place(taken):
    """The lowest free number, for the name in herder's list."""
    return next(n for n in range(1, len(taken) + 2) if n not in taken)


def reason(me, room, running, held=None):
    if held:
        return held
    beside = ", ".join(one["what"] for one in running) or "nothing of ours"
    return f"needs about {me['gb']:g} GB and {me['cores']:g} cores, free for builds {max(0, room['gb']):.0f} GB and {max(0, room['cores']):.0f} cores; running: {beside}"


def short(free, total, stall, before):
    """Whether the server itself lacks memory; once short, until there is clearly enough again."""
    return free < (CALM if before else SHORT) * total or stall >= (STALL / 2 if before else STALL)


def relief(is_short, youngest, short_for, gb):
    """What a running build does for the server: "go" on, "pause", or "end" and queue again. Only the youngest gives way."""
    if not is_short or not youngest:
        return "go"
    return "end" if short_for >= PATIENT and gb >= 1 else "pause"


def memory(meminfo):
    """(free, total) in GB."""
    rows = {line.split(":")[0]: int(line.split()[1]) / 1024 ** 2 for line in meminfo.splitlines() if line}
    return rows["MemAvailable"], rows["MemTotal"]


def field(text, name):
    """A number of a cgroup file with lines `name number`."""
    return next((int(line.split()[1]) for line in text.splitlines() if line.startswith(name + " ")), 0)


def grouped(argv):
    """In a group of its own, so that what it takes can be read."""
    return ["systemd-run", "--user", "--scope", "--quiet", "--collect", "--", *argv]


# ---- edges ----

def say(text):
    print(f"build lease: {text}", file=sys.stderr, flush=True)


def setting(name, default):
    return float(os.environ.get("BUILD_LEASE_" + name) or default)


def real(name):
    """The next program of that name in PATH after this one."""
    here = os.path.realpath(__file__)
    for folder in os.environ.get("PATH", "").split(os.pathsep):
        path = os.path.join(folder, name)
        if os.access(path, os.X_OK) and os.path.realpath(path) != here:
            return path
    sys.exit(f"build lease: no {name} in PATH")


def repository(folder):
    """(the folder of the repository, text of a worktree's .git file or None, has CI)"""
    at = folder
    while True:
        dot = os.path.join(at, ".git")
        if os.path.exists(dot):
            text = None
            if os.path.isfile(dot):
                with open(dot) as f:
                    text = f.read()
            return at, text, os.path.isdir(os.path.join(at, ".github", "workflows"))
        if at == os.path.dirname(at):
            return folder, None, False
        at = os.path.dirname(at)


class Book:
    """Who runs, who waits and what earlier runs took: one file, changed under a lock. Who no longer lives is dropped."""

    def __init__(self, path):
        self.path = path

    @contextlib.contextmanager
    def open(self):
        os.makedirs(os.path.dirname(self.path), exist_ok=True)
        with open(self.path + ".lock", "w") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            try:
                with open(self.path) as f:
                    book = json.load(f)
            except (OSError, ValueError):
                book = {}
            book = {"running": [], "waiting": [], "learned": {}, **book}
            for part in ("running", "waiting"):
                book[part] = [one for one in book[part] if born(one["pid"]) == one["born"]]
            yield book
            with open(self.path + ".new", "w") as f:
                json.dump(book, f)
            os.replace(self.path + ".new", self.path)


def born(pid):
    """The start of a process, so that a number used again is not taken for it."""
    try:
        with open(f"/proc/{pid}/stat") as f:
            return f.read().rsplit(")", 1)[1].split()[19]
    except OSError:
        return None


def announce(action, me, host):
    """Shows the build in herder's list of shared resources. Only for the eye: nothing depends on it."""
    herder = os.environ.get("BUILD_LEASE_HERDER") or os.path.expanduser("~/agents-projects/.fleet-candidate/current/herder-http")
    body = {"resource": f"build:{host}/{me['place']}", "action": action, "session": f"build-{host}-{me['pid']}", "ttl": 180, "now": int(time.time()),
            "id": f"build-{me['pid']}", "announce": False, "info": {"purpose": me["what"], "host": host, "pid": me["pid"]}}
    with contextlib.suppress(OSError, subprocess.SubprocessError):
        subprocess.run([herder, "--named-lease"], input=json.dumps(body), text=True, capture_output=True, timeout=5)


def wait(book, me, patience, ci, devices, offer=None):
    """(run locally, remote exit code). Only local starts enter the running book."""
    said = None
    before = io_disk.sample(devices or ())
    if before:
        time.sleep(0.25)  # First counter interval, outside the queue lock.
    while True:
        after = io_disk.sample(devices or ())
        readings = [(0, 0)] if devices is None else [
            io_disk.load(before.get(dev), after.get(dev)) for dev in devices
        ]
        before = after
        with book.open() as b:
            free, total, _ = server()
            space = room(free, total, os.cpu_count(), b["running"])
            now = time.time()
            still = quiet(os.path.join(os.path.dirname(book.path), "quiet"))
            running = len(b["running"])
            held = hold(readings, still, running)
            me["disk_wait"] = bool(held and not still)
            # With CI there is no point in waiting for an operator.
            move = step(me, b["waiting"], space, now, 0 if still and ci else patience,
                        held, running, legacy_disk=b.get("disk", False))
            b["waiting"] = [one for one in b["waiting"] if one["pid"] != me["pid"]] + ([me] if move == "wait" else [])
            if move == "run":
                me["place"] = place({one["place"] for one in b["running"]})
                b["running"].append({**me, "started": now})
            text = reason(me, space, b["running"], held)
        if move == "run":
            return True, None
        if offer is not None:
            def leave_local_queue():
                with book.open() as b:
                    b["waiting"] = [one for one in b["waiting"] if one["pid"] != me["pid"]]
            if (code := offer(leave_local_queue)) is not None:
                return False, code
        if move == "late":
            say(f"no room: {text}")
            return False, None
        if said is None or now - said >= 60:
            say(f"no room yet: {text}. Waited {(now - me['since']) / 60:.0f} of up to {patience / 60:.0f} min; it starts by itself, leave this command running.")
            said = now
        time.sleep(2)


def group(pid):
    with open(f"/proc/{pid}/cgroup") as f:
        return "/sys/fs/cgroup" + f.read().strip().rsplit("::", 1)[1]


def measure(folder):
    """{gb, cpu seconds} of a group now, or None. Files in the page cache are not counted: the kernel can take them back."""
    try:
        texts = [open(os.path.join(folder, name)).read() for name in ("memory.stat", "cpu.stat")]
    except OSError:
        return None
    return {"gb": field(texts[0], "anon") / 1024 ** 3, "cpu": field(texts[1], "usage_usec") / 1e6}


def end_with_parent():
    """A build whose lease is gone would run unseen: the kernel ends it with this process."""
    ctypes.CDLL(None).prctl(1, signal.SIGTERM)


def signal_all(folder, sig):
    with contextlib.suppress(OSError), open(os.path.join(folder, "cgroup.procs")) as f:
        for pid in f.read().split():
            with contextlib.suppress(OSError):
                os.kill(int(pid), sig)


def quiet(path):
    """The reason in the file by which an operator holds all new builds, or None. Whoever holds renews the file:
    one left behind counts for half an hour."""
    try:
        with open(path) as f:
            return f.read().strip() if time.time() - os.stat(path).st_mtime < 1800 else None
    except OSError:
        return None


def server():
    """(free GB, total GB, % of the last 10 s in which everything waited for memory)"""
    with open("/proc/meminfo") as f:
        free, total = memory(f.read())
    try:
        with open("/proc/pressure/memory") as f:
            stall = float(re.search(r"full avg10=([\d.]+)", f.read())[1])
    except (OSError, TypeError):
        stall = 0
    return free * setting("MEMORY", 1), total, stall


def run(argv, env, book, me, host):
    """(exit code or None when it gave way to the server, what it took or None)"""
    own_group = subprocess.run(grouped(["true"]), env=env, capture_output=True).returncode == 0
    child, started = subprocess.Popen(grouped(argv) if own_group else argv, env=env, preexec_fn=end_with_parent), time.monotonic()
    announce("acquire", me, host)
    told, shown, most, last, folder, mine = started, started, 0, None, None, group("self")
    lacks, since, paused, ended = False, None, False, False
    while True:
        try:
            code = child.wait(timeout=0.5)
            break
        except subprocess.TimeoutExpired:
            now = time.monotonic()
        if own_group and folder in (None, mine):
            with contextlib.suppress(OSError):
                folder = group(child.pid)
        apart = own_group and folder not in (None, mine)
        if apart and (taken := measure(folder)):
            last, most = taken, max(most, taken["gb"])
        lacks = short(*server(), lacks)
        if lacks or now - told >= 10:
            told = now
            with book.open() as b:
                for one in b["running"]:
                    if one["pid"] == me["pid"]:
                        one["used"] = most
                youngest = max(b["running"], key=lambda one: one["started"], default=me)["pid"] == me["pid"]
            since = (since or now) if lacks and youngest else None
            move = relief(lacks, youngest, now - since if since else 0, last["gb"] if last else 0) if apart else "go"
            if move == "end":
                ended = True
                signal_all(folder, signal.SIGKILL)
            elif (move == "pause") != paused:
                paused = move == "pause"
                signal_all(folder, signal.SIGSTOP if paused else signal.SIGCONT)
                say("the server is out of memory, this build pauses" if paused else "the build goes on")
        if now - shown >= 60:
            shown = now
            announce("renew", me, host)
    took = {"gb": round(most, 2), "cores": round(last["cpu"] / max(1, time.monotonic() - started), 1)} if last else None
    return None if ended else code if code >= 0 else 128 - code, took


def main(name, args, *, worker=None):
    tool, program = TOOLS[name], real(name)
    if os.environ.get(HELD) or not heavy(tool, args):
        os.execv(program, [program, *args])
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
    signal.signal(signal.SIGHUP, lambda *_: sys.exit(129))
    folder, dot_git, ci = repository(os.getcwd())
    what, host = key(name, tool, args, worker or project(folder, dot_git)), os.uname().nodename
    book = Book(os.path.expanduser(os.environ.get("BUILD_LEASE_BOOK") or "~/.local/state/build-lease/book.json"))
    env = {"XDG_RUNTIME_DIR": f"/run/user/{os.getuid()}", "CARGO_BUILD_JOBS": "8", "GOMAXPROCS": "8", **os.environ, HELD: "1"}
    compiled, code = build_of_run(name, tool, args), None
    me = {"pid": os.getpid(), "born": born(os.getpid()), "since": time.time(), "what": what, "host": host}
    started = False
    offer = remote.lazy_offer(folder, name, args, say) if not worker else None
    at = command(tool, args)
    scratch = (cargo_scratch.configured_root(folder, env) if
               cargo_scratch.eligible(name, args[at] if at is not None else None, own(args), env, sys.platform)
               else None)
    if scratch:
        try:
            cargo_scratch.private_dir(Path(scratch), os.getuid())
        except (OSError, ValueError) as exc:
            say(f"using regular Cargo paths; disposable output is unavailable: {exc}")
            scratch = None
    build = [program, *(compiled or args)]
    if scratch:
        build = [sys.executable, cargo_scratch.__file__, scratch, *build]
    try:
        devices = None if setting("IO", 1) == 0 else {
            io_disk.device(path) for path in io_disk.outputs(name, program, compiled or args, os.getcwd(), env)
        }
        while code is None:
            with book.open() as b:
                me.update(need(b["learned"], what, tool, os.cpu_count()))
            admitted, exit_code = wait(book, me, 0 if worker else setting("WAIT", WITH_CI if ci else WITHOUT_CI),
                                       ci, devices, None if started else offer)
            if exit_code is not None:
                return exit_code
            if not admitted:
                if worker:
                    return 75 if started else None  # Decline only if no build was started.
                say("no room on this machine in time. " + (
                    "Commit, push your branch, leave its PR a draft, say that nothing was compiled, and go on with your work."
                    if ci else "This project has no CI: do other work and run the same command again later."))
                return 75
            build_env = env
            if scratch:
                try:
                    build_env = cargo_scratch.cache_env(Path(scratch), env)
                except (OSError, ValueError, subprocess.SubprocessError) as exc:
                    say(f"shared sccache unavailable; still using disposable output: {exc}")
            started = True
            code, took = run(build, build_env, book, me, host)
            with book.open() as b:
                b["running"] = [one for one in b["running"] if one["pid"] != me["pid"]]
                b["learned"] = learn(b["learned"], what, took) if took else b["learned"]
            announce("release", me, host)
            if code is None:
                say("ended for lack of memory on the server, not a fault of the build; it is in the queue again")
    except KeyboardInterrupt:
        return 130
    finally:
        with book.open() as b:
            for part in ("running", "waiting"):
                b[part] = [one for one in b[part] if one["pid"] != me["pid"]]
    if compiled:
        os.execv(program, [program, *args])
    return code


if __name__ == "__main__":
    sys.exit(main(os.path.basename(sys.argv[0]), sys.argv[1:]))
