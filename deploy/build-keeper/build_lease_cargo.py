"""Disposable Cargo output for an opted-in Linux build lease."""
import ctypes
import fcntl
import os
from pathlib import Path
import re
import shutil
import signal
import socket
import stat
import subprocess
import sys
import tempfile


DISPOSABLE = {"check", "c", "test", "t", "clippy"}
OUTPUT_OPTIONS = {"--target-dir", "--build-dir", "--out-dir", "--artifact-dir",
                  "--config", "--release", "-r", "--profile", "--no-run"}
OUTPUT_ENV = {"CARGO_TARGET_DIR", "CARGO_BUILD_TARGET_DIR", "CARGO_BUILD_BUILD_DIR",
              "CARGO_BUILD_RUSTC_WRAPPER", "CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER",
              "RUSTC_WRAPPER", "RUSTC_WORKSPACE_WRAPPER"}


def eligible(name, command, args, env, platform):
    """Only opt in for commands that do not promise reusable/persistent outputs."""
    return (platform == "linux" and name == "cargo" and command in DISPOSABLE
            and not OUTPUT_ENV.intersection(env)
            and not any(arg.split("=", 1)[0] in OUTPUT_OPTIONS or arg.startswith("-Z") for arg in args))


def configured_root(folder, env):
    """A local (not tracked) Git setting enrolls all worktrees of one checkout."""
    key = "BUILD_LEASE_CARGO_SCRATCH"
    if key in env:
        return env[key]
    try:
        result = subprocess.run(["git", "config", "--local", "--get", "buildlease.cargoscratch"],
                                cwd=folder, capture_output=True, timeout=2)
        return os.fsdecode(result.stdout.removesuffix(b"\n")) if result.returncode == 0 else None
    except (OSError, subprocess.SubprocessError) as exc:
        warn(f"cannot read Git opt-in for disposable output: {exc}")
        return None


def cache_settings(root):
    """Use one local cache per private scratch root."""
    return {
        "SCCACHE_CONF": "/dev/null",
        "SCCACHE_DIR": str(root / "sccache"),
        "SCCACHE_CACHE_SIZE": "20G",
        "SCCACHE_SERVER_UDS": str(root / "cache.sock"),
        "SCCACHE_IDLE_TIMEOUT": "15",
        "SCCACHE_CLIENT_SIDE": "1",
        "SCCACHE_BASEDIRS_GIT_ROOT": "1",
        "SCCACHE_IGNORE_SERVER_IO_ERROR": "1",
    }


def scratch_settings(scratch):
    return {"CARGO_TARGET_DIR": str(scratch / "target"),
            "CARGO_BUILD_BUILD_DIR": str(scratch / "build"),
            "CARGO_INCREMENTAL": "0", "TMPDIR": str(scratch / "tmp")}


def private_dir(path, uid):
    """Observe trusted placement without creating or adopting an arbitrary directory."""
    if not path.is_absolute() or path.resolve(strict=True) != path:
        raise ValueError(f"{path} is not a canonical absolute directory")
    info = path.stat()
    if not stat.S_ISDIR(info.st_mode) or info.st_uid != uid or info.st_mode & 0o077:
        raise ValueError(f"{path} must be a private directory owned by uid {uid}")
    return path


def cache_env(root, env):
    """Start the shared daemon outside the supervised build tree."""
    wrapper = shutil.which("sccache", path=env.get("PATH"))
    if not wrapper:
        raise ValueError("sccache 0.23 or newer is not on PATH")
    cache = root / "sccache"
    cache.mkdir(mode=0o700, exist_ok=True)
    private_dir(cache, os.getuid())
    local = {key: value for key, value in env.items() if not key.startswith("SCCACHE_")}
    local.update(cache_settings(root))
    # Do not let the persistent daemon inherit a disposable or checkout-relative cwd.
    version = subprocess.run([wrapper, "--version"], env=local, cwd=root,
                             capture_output=True, check=True, timeout=5).stdout.decode("ascii")
    match = re.fullmatch(r"sccache (\d+)\.(\d+)\.\d+\s*", version)
    if not match or tuple(map(int, match.groups())) < (0, 23):
        raise ValueError("sccache 0.23 or newer is required for client-side compilation")
    with (root / "cache-start.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        with socket.socket(socket.AF_UNIX) as connection:
            connection.settimeout(1)
            try:
                connection.connect(local["SCCACHE_SERVER_UDS"])
            except (FileNotFoundError, ConnectionRefusedError):
                subprocess.run([wrapper, "--start-server"], env=local, cwd=root,
                               stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                               stderr=subprocess.DEVNULL, check=True, timeout=15)
    return {**local, "RUSTC_WRAPPER": wrapper}


def mounts_below(path, mountinfo):
    """Mount paths use octal escapes; same-device bind mounts count too."""
    prefix = str(path)
    for line in mountinfo.splitlines():
        target = re.sub(r"\\([0-7]{3})", lambda m: chr(int(m[1], 8)), line.split()[4])
        if target == prefix or target.startswith(prefix + "/"):
            return True
    return False


def warn(text):
    print(f"build lease: {text}", file=sys.stderr, flush=True)


def discard(scratch, identity):
    try:
        info = scratch.lstat()
        if (info.st_dev, info.st_ino) != identity or not stat.S_ISDIR(info.st_mode):
            raise ValueError("scratch identity changed")
        if mounts_below(scratch, Path("/proc/self/mountinfo").read_text()):
            raise ValueError("mount at or inside scratch")
        shutil.rmtree(scratch)
    except (OSError, ValueError, IndexError) as exc:
        warn(f"retained Cargo scratch {scratch}: {exc}")


def drain():
    """The kernel reparents even detached grandchildren to this subreaper."""
    while True:
        try:
            os.waitpid(-1, 0)
        except ChildProcessError:
            return


def execute(root, argv):
    """Run one build with fresh output. Never remove scratch on uncertain lifetime."""
    try:
        # PR_SET_CHILD_SUBREAPER: kernel ownership survives setsid and double fork.
        libc = ctypes.CDLL(None, use_errno=True)
        if libc.prctl(36, 1, 0, 0, 0) != 0:
            raise OSError(os.strerror(ctypes.get_errno()))
        path = private_dir(Path(root), os.getuid())
        scratch = Path(tempfile.mkdtemp(prefix="cargo-", dir=path))
    except (OSError, ValueError) as exc:
        warn(f"could not place disposable Cargo output; using regular Cargo paths: {exc}")
        os.execv(argv[0], argv)
    info = scratch.lstat()
    identity = info.st_dev, info.st_ino
    (scratch / "tmp").mkdir(mode=0o700)
    # The helper stays to witness exit on group signals; exec resets the handlers
    # to default for Cargo. SIGKILL cannot be recovered here.
    for sig in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
        signal.signal(sig, lambda *_: None)
    try:
        code = subprocess.Popen(argv, env={**os.environ, **scratch_settings(scratch)}).wait()
    except OSError as exc:
        warn(f"Cargo did not start or could not be waited for; retained {scratch}: {exc}")
        return 126
    drain()
    discard(scratch, identity)
    return code if code >= 0 else 128 - code


if __name__ == "__main__":
    sys.exit(execute(sys.argv[1], sys.argv[2:]))
