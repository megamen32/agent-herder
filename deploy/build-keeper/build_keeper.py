#!/usr/bin/env python3
"""Lets only a few cargo builds run at once on a server, each on a few cores.

Agents start builds from many places (shells, containers, services), so nothing
they call is wrapped: the keeper looks at the processes. A build over the number,
or any build while the disk is stalled, is frozen (SIGSTOP, or `docker pause` for
a container) and goes on by itself later. Nothing is ever killed. Builds of k3s pods are
left alone. Only the user's own processes and docker containers are touched.
"""
import argparse, json, os, re, signal, subprocess, sys, time

COMPILERS = {"rustc", "cc1", "cc1plus", "ld", "ld.lld", "lld", "rust-lld", "ld.mold", "mold", "clang"}
TEST_BINARY = re.compile(r"/deps/[^/]+-[0-9a-f]{16}$")
CONTAINER = re.compile(r"docker[-/]([0-9a-f]{64})")
LONG = 45 * 60  # a build older than this lets the others go first


# ---- pure ----

def builds(procs):
    """{key: {start, pids, working, cargo, stopped}}; key is ("docker", id) or ("host", pid of the outermost cargo).

    procs: {pid: {ppid, comm, exe, state, start, cgroup}}"""
    found = {}
    for pid, p in procs.items():
        if "kubepods" in p["cgroup"]:
            continue
        box = CONTAINER.search(p["cgroup"])
        if box:
            key = ("docker", box[1])
        else:
            top, seen, at = None, set(), pid
            while at in procs and at not in seen:
                seen.add(at)
                if procs[at]["comm"] == "cargo":
                    top = at
                at = procs[at]["ppid"]
            if top is None:
                continue
            key = ("host", top)
        b = found.setdefault(key, {"start": p["start"], "pids": [], "working": False, "cargo": False, "stopped": False})
        b["start"] = min(b["start"], p["start"])
        b["pids"].append(pid)
        b["cargo"] |= p["comm"] in ("cargo", "rustc")
        b["working"] |= p["comm"] in COMPILERS or bool(TEST_BINARY.search(p["exe"]))
        b["stopped"] |= p["state"] == "T"
    return {k: b for k, b in found.items() if b["cargo"]}


def stalled(io, before, high, low):
    """The disk counts as stalled from `high` until it is back under `low`."""
    return io >= (low if before else high)


def decide(found, number, stall, now, held):
    """{key: "run" | "freeze"} for builds that work or are held; a waiting cargo or a served app is no build."""
    active = [k for k, b in found.items() if b["working"] or k in held]
    active.sort(key=lambda k: (now - found[k]["start"] > LONG, found[k]["start"], k))
    allowed = set() if stall else set(active[:number])
    return {k: "run" if k in allowed else "freeze" for k in active}


def cores(slot, each, total):
    """The cores of one build, taken from the end so that core 0 stays with the system."""
    each = min(each, total)
    blocks = max(1, total // each)
    end = total - (slot % blocks) * each
    return set(range(end - each, end))


# ---- edges ----

def read(path):
    with open(path) as f:
        return f.read()


def processes(uid):
    out = {}
    for name in os.listdir("/proc"):
        if not name.isdigit():
            continue
        try:
            stat = read(f"/proc/{name}/stat")
            comm, rest = stat[stat.index("(") + 1:stat.rindex(")")], stat[stat.rindex(")") + 2:].split()
            cgroup = read(f"/proc/{name}/cgroup")
            box = CONTAINER.search(cgroup)
            if not box and os.stat(f"/proc/{name}").st_uid != uid:
                continue
            exe = ""
            try:
                exe = os.readlink(f"/proc/{name}/exe").removesuffix(" (deleted)")
            except OSError:
                pass
            out[int(name)] = {"ppid": int(rest[1]), "comm": comm, "state": rest[0], "exe": exe,
                              "start": int(rest[19]) / os.sysconf("SC_CLK_TCK"), "cgroup": cgroup}
        except (OSError, ValueError, IndexError):
            continue
    return out


def disk_stall():
    full = read("/proc/pressure/io").splitlines()[-1]
    return float(re.search(r"avg10=([\d.]+)", full)[1])


def docker(*args):
    done = subprocess.run(["docker", *args], capture_output=True, text=True, timeout=60)
    return done.returncode == 0


def send(pids, sig):
    for pid in pids:
        try:
            os.kill(pid, sig)
        except OSError:
            pass


def pin(pids, wanted):
    for pid in pids:
        try:
            for tid in os.listdir(f"/proc/{pid}/task"):
                if not os.sched_getaffinity(int(tid)) <= wanted:
                    os.sched_setaffinity(int(tid), wanted)
        except OSError:
            pass


class Keeper:
    def __init__(self, args):
        self.args, self.held, self.stall, self.slots, self.capped = args, {}, False, {}, set()

    def note(self, what, key, **more):
        print(json.dumps({"build": what, "kind": key[0], "id": str(key[1])[:12], **more}), flush=True)

    def freeze(self, key, b, io):
        if key[0] == "docker":
            if key in self.held or not docker("pause", key[1]):
                return
        else:
            send(b["pids"], signal.SIGSTOP)
        if key not in self.held:
            self.note("wait", key, disk=io)
        self.held[key] = b["pids"]

    def thaw(self, key):
        pids = self.held.pop(key, [])
        docker("unpause", key[1]) if key[0] == "docker" else send(pids, signal.SIGCONT)
        self.note("go", key)

    def cap(self, key, b):
        used = {s for k, s in self.slots.items() if k != key}
        slot = self.slots.setdefault(key, next(n for n in range(10**6) if n not in used))
        if key[0] == "docker":
            if key not in self.capped:
                self.capped.add(key)
                self.note("cap", key, ok=docker("update", "--cpus", str(self.args.cores), key[1]))
        else:
            pin(b["pids"], cores(slot, self.args.cores, os.cpu_count()))

    def tick(self):
        found = builds(processes(os.getuid()))
        io = disk_stall()
        self.stall = stalled(io, self.stall, self.args.stall, self.args.calm)
        now = time.clock_gettime(time.CLOCK_BOOTTIME)
        for gone in [k for k in self.held if k not in found]:
            self.held.pop(gone)
        self.slots = {k: s for k, s in self.slots.items() if k in found}
        self.capped &= set(found)
        for key, move in decide(found, self.args.number, self.stall, now, self.held).items():
            self.cap(key, found[key])
            if move == "freeze":
                self.freeze(key, found[key], io)
            elif key in self.held:
                self.held[key] = found[key]["pids"]
                self.thaw(key)

    def release(self):
        for key in list(self.held):
            self.thaw(key)


def any_stopped(b, key):
    return key[0] == "docker" or b["stopped"]


def release_all():
    """After a crash of the keeper: whatever stands still goes on."""
    for key, b in builds(processes(os.getuid())).items():
        if any_stopped(b, key):
            docker("unpause", key[1]) if key[0] == "docker" else send(b["pids"], signal.SIGCONT)


def main():
    p = argparse.ArgumentParser()
    p.add_argument("--number", type=int, default=1, help="builds at once")
    p.add_argument("--cores", type=int, default=4, help="cores of one build")
    p.add_argument("--stall", type=float, default=25, help="io pressure (full avg10) from which all builds wait")
    p.add_argument("--calm", type=float, default=10, help="io pressure under which they go on")
    p.add_argument("--every", type=float, default=3)
    p.add_argument("--release", action="store_true", help="let everything go on and end")
    args = p.parse_args()
    if args.release:
        return release_all()
    keeper = Keeper(args)
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))
    try:
        while True:
            try:
                keeper.tick()
            except (OSError, subprocess.SubprocessError) as error:
                print(json.dumps({"error": str(error)}), flush=True)
            time.sleep(args.every)
    finally:
        keeper.release()


if __name__ == "__main__":
    main()
