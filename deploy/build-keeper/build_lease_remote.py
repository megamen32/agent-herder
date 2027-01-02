"""Optional SSH overflow for verification commands at a published Git revision.

Only admission decisions and receipts cross this interface; each worker still
takes its own local build lease. Configuration lives outside the repository.
"""
import contextlib
import json
import os
import re
import shlex
import shutil
import stat
import subprocess
import sys
import tempfile
import time
import uuid
from pathlib import Path

PROTOCOL = 1
ENTRY = 'python3 "$HOME/.local/share/agent-herder/build-lease/active/build_lease_remote.py"'
CARGO_FLAGS = {"--locked", "--offline", "--frozen", "--lib", "--all-targets",
               "--workspace", "--no-default-features"}
HOST = r"[A-Za-z0-9][A-Za-z0-9_.-]{0,127}"
NAME = r"[a-zA-Z0-9][a-zA-Z0-9_-]{0,63}"
SHA = r"[0-9a-f]{40}"
JOB = r"[0-9a-f]{32}"
HELD_HOSTS = {"44", "88", "server-44", "server-88", "roomhacker-server-44", "roomhacker-server-88"}
SSH_ERRORS = (OSError, ValueError, subprocess.SubprocessError)


# Decisions. Treat unknown command/environment semantics as local-only.
def portable(tool, args, environment):
    if any(key.startswith(("CARGO_", "RUST", "GO", "CGO_", "NPM_", "npm_", "NODE_", "PYTEST_", "GIT_"))
           or key in {"VIRTUAL_ENV", "CONDA_PREFIX", "PYTHONPATH", "CC", "CXX", "CFLAGS", "LDFLAGS"}
           for key in environment):
        return False
    if tool == "cargo":
        return args[:1] in (["check"], ["test"]) and set(args[1:]) <= CARGO_FLAGS
    if tool == "go":
        return args in (["test"], ["test", "./..."], ["vet"], ["vet", "./..."])
    # A fresh checkout has no node_modules; npm's download cache does not install them.
    return tool == "pytest" and not args


def worker_allowed(target, origin):
    host = target.lower().split(".")[0]
    return (re.fullmatch(HOST, target) is not None and host not in HELD_HOSTS
            and host != origin.lower().split(".")[0])


def candidates(entries, origin):
    return [entry for entry in entries[:4] if isinstance(entry, dict)
            and isinstance(entry.get("ssh"), str) and re.fullmatch(HOST, entry["ssh"])
            and isinstance(entry.get("host"), str) and worker_allowed(entry["host"], origin)]


def request_matches(request, actual_host, arch):
    return (isinstance(request, dict) and request.get("version") == PROTOCOL
            and request.get("arch") == arch and request.get("host") == actual_host
            and isinstance(request.get("origin"), str) and worker_allowed(actual_host, request["origin"])
            and isinstance(request.get("project"), str) and re.fullmatch(NAME, request["project"])
            and isinstance(request.get("sha"), str) and re.fullmatch(SHA, request["sha"])
            and isinstance(request.get("args"), list) and all(isinstance(arg, str) for arg in request["args"])
            and portable(request.get("tool"), request["args"], ()))


def checkout_eligible(status, refs):
    return not status and bool(refs)


def build_code(receipt):
    code = receipt.get("code")
    return code if receipt.get("state") == "done" and type(code) is int and 0 <= code <= 255 else None


def receipt_step(receipt, last_seen, now, observed):
    """Choose the next read-only action from a receipt and an observed clock.

    None means a lost reply or a transport failure. Only a pending status
    confirms a live worker and renews the reachability window; admission
    alone does not. The initial receipt is inspected before the first poll.
    """
    state = receipt.get("state") if receipt else None
    if not receipt or state in {"accepted", "pending", "missing"}:
        if not observed:
            return "poll", last_seen, None
        if state == "pending":
            last_seen = now
        action = "timeout" if now - last_seen >= 45 else "wait"
        return action, last_seen, None
    if state == "declined":
        return "declined", last_seen, None
    code = build_code(receipt)
    return ("download" if code is not None else "invalid"), last_seen, code

# Caller. There is deliberately no source upload or environment forwarding.
def config(name):
    path = Path.home() / ".config/agent-herder" / name
    try:
        # Check the opened file, not a path that can change between stat and read.
        with os.fdopen(os.open(path, os.O_RDONLY | os.O_NONBLOCK)) as stream:
            info = os.fstat(stream.fileno())
            if not stat.S_ISREG(info.st_mode) or info.st_uid != os.getuid() or info.st_mode & 0o077:
                raise ValueError(f"{path} must be a private, user-owned file (chmod 600)")
            data = json.load(stream)
            if not isinstance(data, dict):
                raise ValueError(f"{path} must contain a JSON object")
            return data
    except FileNotFoundError:
        return {}


def git(root, *args, timeout=8):
    result = subprocess.run(["git", "-C", str(root), *args], stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                            env={**os.environ, "GIT_TERMINAL_PROMPT": "0"}, timeout=timeout, check=True)
    return os.fsdecode(result.stdout).rstrip("\n")


def published(root, sha):
    return git(root, "for-each-ref", "--count=1", "--format=%(refname)",
               f"--contains={sha}", "refs/remotes/origin/").strip()


def ssh(alias, action, job=None, *, body=None, output=subprocess.PIPE):
    argv = ["ssh", "-T", "-oBatchMode=yes", "-oStrictHostKeyChecking=yes", "-oConnectTimeout=4",
            "-oServerAliveInterval=4", "-oServerAliveCountMax=2", "-oForwardAgent=no",
            "-oClearAllForwardings=yes", "-oPermitLocalCommand=no", "-oControlPath=none", "--", alias,
            ENTRY + " " + shlex.join([action, *([job] if job else [])])]
    # No PTY; build exit codes are in receipts, never inferred from SSH's exit.
    return subprocess.run(argv, input=json.dumps(body).encode() if body is not None else b"",
                          stdout=output, stderr=subprocess.PIPE,
                          timeout=60 if action in {"stdout", "stderr"} else 12, check=True).stdout


def exchange(alias, action, job=None, body=None):
    reply = json.loads(ssh(alias, action, job, body=body))
    if not isinstance(reply, dict):
        raise ValueError("invalid worker reply")
    return reply


def collect(alias, job, receipt=None):
    """Read only, including after a lost submit reply. Never resubmit the job."""
    last_seen = time.monotonic()
    observed = False
    while True:
        action, last_seen, code = receipt_step(receipt, last_seen, time.monotonic(), observed)
        if action == "declined":
            return None
        if action == "download":
            break
        if action == "timeout":
            raise ValueError("worker receipt not reachable")
        if action == "invalid":
            raise ValueError("the worker stopped without a build result; inspect its journal")
        if action == "wait":
            time.sleep(2)
        try:
            receipt = exchange(alias, "status", job)
        except SSH_ERRORS:
            receipt = None
        observed = True

    # Download both completely before exposing either (so a failed download
    # never prints a partial stream which a reconnect could print again).
    with tempfile.TemporaryFile() as out, tempfile.TemporaryFile() as err:
        for attempt in range(2):
            try:
                for action, stream in [("stdout", out), ("stderr", err)]:
                    stream.seek(0)
                    stream.truncate()
                    ssh(alias, action, job, output=stream)
                break
            except SSH_ERRORS:
                if attempt:
                    raise
        for saved, visible in [(out, sys.stdout), (err, sys.stderr)]:
            saved.seek(0)
            shutil.copyfileobj(saved, visible.buffer)
            visible.flush()
    return code


def lazy_offer(folder, tool, args, say):
    offer = None
    initialized = False

    def when_needed(leave_local_queue):
        nonlocal offer, initialized
        if not initialized:
            offer, initialized = overflow(folder, tool, args, say), True
        return offer(leave_local_queue) if offer else None

    return when_needed


def overflow(folder, tool, args, say):
    """Return a throttled offer function, or None for a local-only command."""
    if not portable(tool, args, os.environ) or Path.cwd() != Path(folder):
        return None
    try:
        settings = config("build-lease-remotes.json")
        origin, arch = os.uname().nodename, os.uname().machine
        targets = candidates(settings.get("workers", []), origin)
        if not targets:
            return None
        common = git(folder, "rev-parse", "--path-format=absolute", "--git-common-dir")
        project = settings.get("projects", {}).get(os.path.realpath(common))
        if not isinstance(project, str) or not re.fullmatch(NAME, project):
            return None
    except (OSError, ValueError, subprocess.SubprocessError, AttributeError, TypeError) as error:
        say(f"remote build configuration ignored: {error}")
        return None
    next_offer = 0.0

    def offer(leave_local_queue):
        nonlocal next_offer
        now = time.monotonic()
        if now < next_offer:
            return None
        next_offer = now + 30
        try:
            sha = git(folder, "rev-parse", "--verify", "HEAD")
            status = git(folder, "status", "--porcelain", "--untracked-files=all", "--ignore-submodules=none")
            if not checkout_eligible(status, "" if status else published(folder, sha)):
                return None
        except SSH_ERRORS:
            return None
        for target in targets:
            alias = target["ssh"]
            body = {"version": PROTOCOL, "origin": origin, "arch": arch, "host": target["host"],
                    "tool": tool, "args": args, "project": project, "sha": sha}
            try:
                if exchange(alias, "probe", body=body) != {"state": "ready"}:
                    continue
            except SSH_ERRORS:
                continue  # Probe has no execution side effect.
            leave_local_queue()
            job = uuid.uuid4().hex
            say(f"no local slot; offering {sha[:12]} to {target['host']} (job {job})")
            try:
                reply = exchange(alias, "submit", job, body)
            except SSH_ERRORS:
                reply = None  # The worker may already have it. Only read back this ID.
            try:
                code = collect(alias, job, reply)
            except SSH_ERRORS as error:
                say(f"{error}; read back with: python3 {shlex.quote(str(Path(__file__).resolve()))} "
                    f"recover {alias} {job}. Not starting a second build.")
                return 75
            if code is not None:
                say(f"{target['host']} returned exit code {code} (job {job})")
                return code
        return None

    return offer


# Executor. The files are private to the dedicated, trusted build account.
def atomic_json(path, value):
    pending = path.with_suffix(".new")
    pending.write_text(json.dumps(value))
    pending.replace(path)


def unit(job):
    return f"build-lease-overflow-{job}.service"


def worker_path(job):
    root = Path.home() / ".local/state/build-lease/remote"
    root.mkdir(mode=0o700, parents=True, exist_ok=True)
    return root / job


def mirror(request):
    name = config("build-lease-worker.json").get("mirrors", {}).get(request["project"])
    return name if isinstance(name, str) and Path(name).is_absolute() and Path(name).is_dir() else None


def admission_allowed(learned, what, tool, cores, free, total, running, quiet):
    """Pure worker admission policy over already-observed settings and resources."""
    import build_lease as lease
    need = lease.need(learned, what, tool, cores)
    room = lease.room(free, total, cores, running)
    return not quiet and lease.fits(need, room)


def ready(request):
    import build_lease as lease
    machine = os.uname()
    if sys.platform != "linux" or not request_matches(request, machine.nodename, machine.machine):
        return False
    if not mirror(request) or not shutil.which(request["tool"]):
        return False
    book = lease.Book(str(Path.home() / ".local/state/build-lease/book.json"))
    tool = lease.TOOLS[request["tool"]]
    what = lease.key(request["tool"], tool, request["args"], request["project"])
    with book.open() as state:
        free, total, _ = lease.server()
        quiet = lease.quiet(str(Path(book.path).with_name("quiet")))
        return admission_allowed(state["learned"], what, tool, os.cpu_count(),
                                 free, total, state["running"], quiet)


def submit(job, path, request):
    try:
        path.mkdir(mode=0o700)
    except FileExistsError:
        return {"state": "accepted"}  # The ID is already bound; read it, don't start it again.
    atomic_json(path / "request.json", request)
    result = subprocess.run(["systemd-run", "--user", "--quiet", f"--unit={unit(job)}",
                             "--property=Type=exec", "--property=RuntimeMaxSec=2h",
                             f"--setenv=PATH={os.environ.get('PATH', os.defpath)}",
                             f"--setenv=HOME={Path.home()}", sys.executable, str(Path(__file__).resolve()), "work", job],
                            capture_output=True)
    if result.returncode:
        # systemd may have accepted the request before the client failed.
        # Status consults the unit and the durable on-disk receipt.
        print(os.fsdecode(result.stderr).strip(), file=sys.stderr)
    return {"state": "accepted"}


def status(job, path):
    with contextlib.suppress(FileNotFoundError):
        return json.loads((path / "result.json").read_text())
    if not path.is_dir():
        return {"state": "missing"}
    if time.time() - path.stat().st_mtime < 20:
        return {"state": "pending"}
    state = subprocess.run(["systemctl", "--user", "is-active", unit(job)], capture_output=True, timeout=5)
    if state.stdout.strip() in {b"inactive", b"failed"}:
        # The worker may have finished between the first read and the unit check.
        with contextlib.suppress(FileNotFoundError):
            return json.loads((path / "result.json").read_text())
        return {"state": "failed"}
    if not state.stdout:
        raise OSError("worker systemd unavailable")
    return {"state": "pending"}


def work(path):
    import build_lease as lease
    try:
        (path / "started").mkdir()
    except FileExistsError:
        return
    request = json.loads((path / "request.json").read_text())
    result = {"state": "declined"}
    try:
        # The unit is noninteractive and must use the dedicated worker's local
        # lease book and toolchain, not any override from its login shell.
        for key in list(os.environ):
            if key.startswith("BUILD_LEASE_"):
                del os.environ[key]
        os.environ.setdefault("XDG_RUNTIME_DIR", f"/run/user/{os.getuid()}")
        if ready(request):
            repo, sha = mirror(request), request["sha"]
            try:
                # The worker only fetches the operator-configured origin. Local
                # tracking refs on the caller alone are not authorization.
                git(repo, "fetch", "--prune", "--no-tags", "origin", timeout=60)
                if not published(repo, sha):
                    return
            except SSH_ERRORS:
                return
            with tempfile.TemporaryDirectory(prefix="src-", dir=path) as tree:
                try:
                    git(path, "clone", "--quiet", "--shared", "--no-checkout", "--", repo, tree, timeout=90)
                    git(tree, "checkout", "--quiet", "--detach", sha, timeout=90)
                except SSH_ERRORS:
                    return  # Failed to prepare the published source; nothing built.
                with (path / "stdout").open("wb") as out, (path / "stderr").open("wb") as err:
                    old_cwd = Path.cwd()
                    os.chdir(tree)
                    try:
                        # systemd service owns these fds (and all child output).
                        sys.stdout.flush()
                        sys.stderr.flush()
                        saved = [os.dup(1), os.dup(2)]
                        try:
                            os.dup2(out.fileno(), 1)
                            os.dup2(err.fileno(), 2)
                            code = lease.main(request["tool"], request["args"], worker=request["project"])
                        finally:
                            for dest, old, stream in [(1, saved[0], sys.stdout), (2, saved[1], sys.stderr)]:
                                stream.flush()
                                os.dup2(old, dest)
                                os.close(old)
                    finally:
                        os.chdir(old_cwd)
                    if code is not None:
                        result = {"state": "done", "code": code}
    except BaseException:
        result = {"state": "failed"}
        raise
    finally:
        atomic_json(path / "result.json", result)


def cli(action, job=None):
    if action in {"probe", "submit"}:
        request = json.loads(sys.stdin.buffer.readline(8192))
        path = worker_path(job) if job else None
        if path is not None and path.is_dir():
            reply = {"state": "accepted"}
        elif not ready(request):
            reply = {"state": "declined"}
        elif action == "probe":
            reply = {"state": "ready"}
        else:
            reply = submit(job, path, request)
    else:
        path = worker_path(job)
        if action == "work":
            work(path)
            return
        reply = status(job, path)
        if action in {"stdout", "stderr"}:
            if build_code(reply) is None:
                sys.exit("build result not available")
            with (path / action).open("rb") as stream:
                shutil.copyfileobj(stream, sys.stdout.buffer)
            return
    print(json.dumps(reply), flush=True)


if __name__ == "__main__":
    args = sys.argv[1:]
    if (len(args) == 3 and args[0] == "recover" and re.fullmatch(HOST, args[1])
            and re.fullmatch(JOB, args[2])):
        try:
            code = collect(args[1], args[2])
        except SSH_ERRORS as error:
            sys.exit(str(error))
        sys.exit(75 if code is None else code)
    if args == ["probe"] or (len(args) == 2 and args[0] in {"submit", "status", "work", "stdout", "stderr"}
                             and re.fullmatch(JOB, args[1])):
        cli(*args)
    else:
        sys.exit("invalid build-lease worker operation")
