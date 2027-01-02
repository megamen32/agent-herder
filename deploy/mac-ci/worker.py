#!/usr/bin/env python3
"""Native noninteractive build adapter, reached only via the authenticated SSH broker."""
import fcntl
import json
import os
from pathlib import Path
import platform
import re
import select
import shutil
import signal
import subprocess
import sys
import time
import provenance

ROOT = Path(__file__).resolve().parent
MOUNT = ROOT / "work"
IMAGE = ROOT / "work.sparseimage"
GIB = 1024 ** 3
CAP_GIB = 12
FLOOR_GIB = 20
FALLBACK = 75
BUILD_FAILURE = 76
SYSTEM_PATH = "/usr/bin:/bin:/usr/sbin:/sbin"
# npm can report success after dropping an optional native package on a fetch failure.
# Vite needs Rolldown here; retry the locked install once, then use the hosted leg.
CHECK_COMMAND = f"""
install() {{
    npm ci --include=optional --no-audit --no-fund &&
        node -e 'require("rolldown")'
}}
if ! install; then
    echo "Retrying the locked npm install after missing build prerequisites" >&2
    install || exit {FALLBACK}
fi
npm run build:core &&
    bash scripts/macos-native-check.sh build &&
    bash scripts/macos-native-check.sh test ||
    exit {BUILD_FAILURE}
"""
TARGETS = {"arm64": "aarch64-apple-darwin", "x86_64": "x86_64-apple-darwin"}


def eligible(native, target, free, enabled):
    return enabled and TARGETS.get(native) == target and free >= (FLOOR_GIB + CAP_GIB) * GIB


def valid_job(source, target, expected, expires, flags, now):
    return (len(flags) == 2 and re.fullmatch(r"[a-f0-9]{40}", source) is not None
            and target == expected and 0 <= expires - now <= 120
            and all(flag in ("true", "false") for flag in flags))


def run(*args, **kwargs):
    return subprocess.run(args, check=True, **kwargs)


def policy(owner_home, work, rust, node, npm):
    paths = [json.dumps(str(path)) for path in (owner_home, work, rust, node, npm)]
    owner, area, toolchain, binary, npm_tree = paths
    return f"""(version 1)
(allow default)
(deny file-read* (subpath {owner}))
(allow file-read-metadata (subpath {owner}))
(allow file-read* (subpath {area}) (subpath {toolchain}) (literal {binary}) (subpath {npm_tree}))
(deny file-write*)
(allow file-write* (subpath {area}) (literal "/dev/null"))
(deny mach-lookup (global-name "com.apple.securityd") (global-name "com.apple.SecurityServer"))
"""


def tools(node):
    # Expose only executables and npm's own module tree, not the owner's bin directory.
    return tuple((Path(node) / name).resolve(strict=True) for name in ("node", "npm", "npx"))


def clean():
    if os.path.ismount(MOUNT):
        run("/usr/bin/hdiutil", "detach", str(MOUNT), timeout=30, stdout=subprocess.DEVNULL)
    IMAGE.unlink(missing_ok=True)
    if MOUNT.exists():
        MOUNT.rmdir()


def build(source, target, jobs, tool_paths, herder, watch, owner_home, batch=None):
    MOUNT.mkdir(mode=0o700)
    run("/usr/bin/hdiutil", "create", "-size", f"{CAP_GIB}g", "-fs", "APFS", "-type",
        "SPARSE", "-volname", "Herder CI", str(IMAGE), timeout=40, stdout=subprocess.DEVNULL)
    run("/usr/bin/hdiutil", "attach", "-nobrowse", "-noverify", "-mountpoint", str(MOUNT),
        str(IMAGE), timeout=40, stdout=subprocess.DEVNULL)
    repo, tmp, home, bin_dir = (MOUNT / name for name in ("source", "tmp", "home", "bin"))
    for directory in (repo, tmp, home, bin_dir):
        directory.mkdir(mode=0o700)
    node, npm, _ = tool_paths
    for name, tool in zip(("node", "npm", "npx"), tool_paths):
        (bin_dir / name).symlink_to(tool)
    env = {
        "HOME": str(home), "PATH": f"{bin_dir}:{SYSTEM_PATH}", "LANG": "en_US.UTF-8",
        "TMPDIR": str(tmp), "RUNNER_TEMP": str(tmp), "CARGO_HOME": str(home / "cargo"),
        "npm_config_globalconfig": "/dev/null",
        "GIT_CONFIG_NOSYSTEM": "1", "GIT_TERMINAL_PROMPT": "0", "GIT_CONFIG_GLOBAL": "/dev/null",
        "GIT_CONFIG_COUNT": "1", "GIT_CONFIG_KEY_0": "url.https://github.com/.insteadOf",
        "GIT_CONFIG_VALUE_0": "ssh://git@github.com/",
        "EXPECTED_SHA": source, "TARGET": target, "ARCHIVE": "false", "PROFILE": "dev",
        "NATIVE_HERDER": herder, "NATIVE_WATCH": watch, "CARGO_BUILD_JOBS": jobs,
        "CARGO_INCREMENTAL": "0", "CARGO_TARGET_DIR": str(repo / "target-rust-core"),
    }
    options = dict(cwd=repo, env=env, timeout=60, stdin=subprocess.DEVNULL)
    run("/usr/bin/git", "init", "-q", **options)
    run("/usr/bin/git", "fetch", "--no-tags", "--depth=128" if batch else "--depth=1",
        "https://github.com/megamen32/agent-herder.git", source, **options)
    if batch:
        run_id, attempt, proof = batch

        def merge_tree(previous, head):
            result = subprocess.run(["/usr/bin/git", "merge-tree", "--write-tree", previous, head],
                                    text=True, capture_output=True, **options)
            return result.stdout.strip() if result.returncode == 0 else None

        # No checkout or candidate script before independently replaying every
        # joined tree. Missing ancestry, conflict or older Git falls back.
        if (not provenance.replay(proof, merge_tree)
                or not provenance.verify_run(run_id, attempt, source, watch)):
            return FALLBACK
    run("/usr/bin/git", "-c", "core.hooksPath=/dev/null", "checkout", "--detach", "FETCH_HEAD", **options)
    if subprocess.check_output(["/usr/bin/git", "rev-parse", "HEAD"], text=True, **options).strip() != source:
        return FALLBACK
    channel = re.search(r'^channel\s*=\s*"([0-9]+\.[0-9]+\.[0-9]+)"',
                        (repo / "rust-toolchain.toml").read_text(), re.M)
    if not channel:
        return FALLBACK
    # Use the already-installed distribution directly, not the owner's rustup or cargo config.
    rust = owner_home / ".rustup" / "toolchains" / (channel[1] + "-" + target) / "bin"
    if not (rust / "cargo").is_file():
        return FALLBACK
    env["PATH"] = f"{rust}:{env['PATH']}"
    profile = MOUNT / "build.sb"
    profile.write_text(policy(owner_home, MOUNT, rust.parent, node, npm.parent.parent))
    sandbox = ["/usr/bin/sandbox-exec", "-f", str(profile)]
    run(*sandbox, "npm", "--version", **options)
    run(*sandbox, "rustc", "--version", **options)
    print(f"Native check started: {source} {target}", flush=True)
    # No sleep assertion; all subprocesses are nice 15 and their build state is inside the image.
    proc = subprocess.Popen(
        ["/usr/bin/nice", "-n", "15", *sandbox, "/bin/bash", "-ec", CHECK_COMMAND],
        cwd=repo, env=env, stdin=subprocess.DEVNULL, start_new_session=True,
    )
    end = time.monotonic() + (6900 if target.startswith("x86_64") else 3500)
    try:
        while proc.poll() is None:
            readable, _, _ = select.select([sys.stdin], [], [], 2)
            if readable and not os.read(sys.stdin.fileno(), 1):
                return FALLBACK
            if time.monotonic() > end:
                return FALLBACK
        if proc.returncode and shutil.disk_usage(MOUNT).free < GIB:
            print("Work image is full; use GitHub", flush=True)
            return FALLBACK
        return proc.returncode if proc.returncode in (0, BUILD_FAILURE) else FALLBACK
    finally:
        # Keep cleanup outside the process group that owns the build, including on loss of SSH.
        try:
            os.killpg(proc.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        proc.wait()


def main(argv):
    os.umask(0o077)
    owner_home = Path(os.environ["HOME"])
    with (ROOT / "lock").open("a") as lock:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            return FALLBACK
        if argv == ["uninstall"]:
            clean()
            print(f"Worker disabled and workspace cleaned; retained scripts in {ROOT}")
            return 0
        name, configured, jobs, node = (ROOT / "settings").read_text().splitlines()
        free = shutil.disk_usage(ROOT).free
        if not eligible(platform.machine(), configured, free, not (ROOT / "disabled").exists()):
            return FALLBACK
        tool_paths = tools(node)
        version = subprocess.check_output([tool_paths[0], "--version"], env={"PATH": SYSTEM_PATH},
                                          text=True, timeout=5)
        if not re.fullmatch(r"v22\.\d+\.\d+\s*", version):
            return FALLBACK
        if argv == ["probe"]:
            print(f"{name} {configured} {free // GIB} GiB free")
            return 0
        if len(argv) not in (6, 8) or argv[0] != "run":
            return FALLBACK
        _, source, target, expires, herder, watch, *batch = argv
        if not valid_job(source, target, configured, int(expires), (herder, watch), time.time()):
            return FALLBACK
        proof = None
        if batch:
            if target != "aarch64-apple-darwin" or herder != "false":
                return FALLBACK
            run_id, attempt = map(int, batch)
            evidence = provenance.verify_run(run_id, attempt, source, watch, fresh=True)
            if (not evidence
                    or not valid_job(source, target, configured, int(expires), (herder, watch), time.time())):
                return FALLBACK
            proof = (run_id, attempt, evidence)
        clean()
        try:
            return build(source, target, jobs, tool_paths, herder, watch, owner_home, proof)
        finally:
            clean()


if __name__ == "__main__":
    try:
        sys.exit(main(sys.argv[1:]))
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        print(f"Personal Mac unavailable: {error}", file=sys.stderr)
        sys.exit(FALLBACK)
