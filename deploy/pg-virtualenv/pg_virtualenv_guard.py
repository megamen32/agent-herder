#!/usr/bin/env python3
"""pg_virtualenv whose test database ends with the run that started it.

pg_virtualenv drops its server in a shell trap. An agent's command that runs
out of time is killed with SIGKILL, the trap never runs, and the server stays
for days. Linked as ~/.local/bin/pg_virtualenv this starts the real program
under a guard in a session of its own. The guard notices when the caller is
gone, or the run is older than PG_VIRTUALENV_MAX_SECONDS (6 hours), and ends
the run and its server. It touches only processes started below itself.
"""
import ctypes
import os
import re
import select
import shutil
import signal
import sys
import time

FOLDER = re.compile(r"(/.*/pg_virtualenv\.[A-Za-z0-9]{6})/")
MAX_SECONDS = 6 * 3600
GRACE = 15
PR_SET_CHILD_SUBREAPER = 36


def run_folder(argv):
    """The pg_virtualenv folder of a Postgres server, from its arguments."""
    if not argv or os.path.basename(argv[0]) != "postgres" or "-D" not in argv[:-1]:
        return None
    found = FOLDER.match(argv[argv.index("-D") + 1] + "/")
    return found and found.group(1)


def descendants(parents, root):
    found, level = set(), {root}
    while level:
        level = {pid for pid, parent in parents.items() if parent in level} - found
        found |= level
    return found


def must_end(caller_gone, age, limit):
    return caller_gone or age >= limit


def ending_signal(ending, asked_ago):
    """The signal a run gets now: asked once to end, killed when it does not."""
    if asked_ago is None:
        return signal.SIGTERM if ending else None
    return signal.SIGKILL if asked_ago > GRACE else None


def server_folders(arguments_of):
    """{pid: folder} of the Postgres servers among {pid: arguments}."""
    found = {pid: run_folder(argv) for pid, argv in arguments_of.items()}
    return {pid: folder for pid, folder in found.items() if folder}


def real_program():
    own = os.path.realpath(__file__)
    for folder in os.environ.get("PATH", os.defpath).split(os.pathsep) + ["/usr/bin"]:
        path = os.path.join(folder, "pg_virtualenv")
        if os.access(path, os.X_OK) and os.path.realpath(path) != own:
            return path
    return None


def parents_now():
    parents = {}
    for name in filter(str.isdigit, os.listdir("/proc")):
        try:
            with open(f"/proc/{name}/stat") as stat:
                parents[int(name)] = int(stat.read().rsplit(")", 1)[1].split()[1])
        except (OSError, IndexError, ValueError):
            pass
    return parents


def arguments(pid):
    try:
        with open(f"/proc/{pid}/cmdline", "rb") as file:
            return [part.decode(errors="replace") for part in file.read().split(b"\0")[:-1]]
    except OSError:
        return []


def send(pid, sig, group=False):
    try:
        (os.killpg if group else os.kill)(pid, sig)
    except (ProcessLookupError, PermissionError):
        pass


def servers():
    """{pid: folder} of the servers below this guard, not their helpers."""
    below = descendants(parents_now(), os.getpid())
    return server_folders({pid: arguments(pid) for pid in below})


def reap(child):
    """Collects ended processes; the exit code of child once it has ended."""
    code = None
    while True:
        try:
            pid, status = os.waitpid(-1, os.WNOHANG)
        except ChildProcessError:
            return code
        if pid == 0:
            return code
        if pid == child:
            code = os.waitstatus_to_exitcode(status)


def drop_servers():
    left = servers()
    for sig in (signal.SIGINT, signal.SIGQUIT, signal.SIGKILL):
        for pid in servers():
            send(pid, sig)
        end = time.monotonic() + 5
        while servers() and time.monotonic() < end:
            reap(0)
            time.sleep(0.1)
    for folder in set(left.values()):
        shutil.rmtree(folder, ignore_errors=True)


def guard(program, argv, caller, limit):
    os.setsid()
    ctypes.CDLL(None).prctl(PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0)
    child = os.fork()
    if child == 0:
        os.setpgid(0, 0)
        os.close(caller)
        os.execv(program, [program, *argv])
    try:
        os.setpgid(child, child)  # both sides set it: a signal may be due before the child runs
    except (PermissionError, ProcessLookupError):
        pass  # the child was first
    started = time.monotonic()
    gone, asked, code = False, None, None
    while code is None:
        if select.select([] if gone else [caller], [], [], 0.2)[0]:
            order = os.read(caller, 64)
            gone = gone or not order
            for sig in order:
                send(child, sig, group=True)
        now = time.monotonic()
        due = ending_signal(must_end(gone, now - started, limit), asked and now - asked)
        if due:
            asked = asked or now
            send(child, due, group=True)
        code = reap(child)
    drop_servers()
    return code if code >= 0 else 128 - code


def main():
    program = real_program()
    if program is None:
        sys.exit("pg_virtualenv is not installed (package postgresql-common)")
    # A person at a terminal, or a machine without /proc: nothing to guard.
    if sys.platform != "linux" or sys.stdin and sys.stdin.isatty():
        os.execv(program, [program, *sys.argv[1:]])
    limit = float(os.environ.get("PG_VIRTUALENV_MAX_SECONDS", MAX_SECONDS))
    caller, orders = os.pipe()
    pid = os.fork()
    if pid == 0:
        os.close(orders)
        os._exit(guard(program, sys.argv[1:], caller, limit))
    os.close(caller)
    for sig in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
        signal.signal(sig, lambda number, _: os.write(orders, bytes([number])))
    sys.exit(os.waitstatus_to_exitcode(os.waitpid(pid, 0)[1]))


if __name__ == "__main__":
    main()
