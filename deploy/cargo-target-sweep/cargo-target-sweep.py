#!/usr/bin/env python3
"""Remove build output from Cargo target folders that nobody has touched for a while.

The default is preview; use apply only under an explicitly configured cleanup policy.

Runs as the user who owns the projects, never as root. `preview` is the default
and deletes nothing. Decisions are pure functions; I/O sits at the bottom.

Usage: cargo-target-sweep.py [preview|apply] [--idle-days N] [--root DIR] [--only FILE]
"""
import argparse
import fcntl
import importlib.util
import json
import os
import re
import shutil
import subprocess
import sys
import time
from dataclasses import dataclass, field
from fnmatch import fnmatchcase
from pathlib import Path

DAY = 86400
TAG = b"Signature: 8a477f597d28d172789f06886806bc55"
LOCKS = {".cargo-build-lock", ".cargo-lock", ".cargo-artifact-lock"}
# Cargo's own files at the top of a target. They go only together with the folder.
OWN_FILES = {"CACHEDIR.TAG", ".rustc_info.json", ".rustdoc_fingerprint.json",
             ".future-incompat-report.json"} | LOCKS
PROFILE_SIGNS = LOCKS | {".fingerprint", "deps", "incremental"}
# Agents leave their own scripts next to builds. Those are not build output.
HAND_WRITTEN = (".py", ".sh", ".md", ".sql", ".toml", ".patch", ".diff")
PRUNE = {".git", "node_modules", ".venv"}
PATH_TEXT = re.compile(r"/[^\s\0:\"'=,;]+")
# Files that start or point at programs. A build named here is a deployed one.
REFERENCES = ("/etc/systemd", "/run/systemd/transient", "/etc/cron.d", "/usr/local/bin",
              "/usr/local/sbin", "~/.config/systemd", "~/.local/bin", "~/bin", "~/.cargo/bin",
              "~/.config/agent-herder", "~/.config/opencode", "~/.codex/config.toml",
              "~/.claude.json", "~/.bashrc", "~/.profile")


# --- pure decisions ---------------------------------------------------------

@dataclass(frozen=True)
class Facts:
    path: str
    newest: float = 0.0
    bytes: int = 0
    parts: tuple = ()  # names inside the target that are build output
    problems: frozenset = field(default_factory=frozenset)


def is_cargo_target(tag):
    return tag.startswith(TAG) and b"created by cargo" in tag


def is_profile(names):
    """target/debug, target/release and the like, judged by what is inside."""
    return bool(PROFILE_SIGNS.intersection(names))


def mentioned(text):
    return {word.rstrip("/") for word in PATH_TEXT.findall(text)} - {""}


def is_agents_file(name, depth):
    """A report anywhere in the build output, or a script near its top.

    Deeper down scripts are normal: build scripts of crates unpack them there.
    """
    if re.match(r"(REPORT|REVIEW)[^/]*\.(md|txt|html|json)$", name, re.I):
        return True
    return 1 <= depth <= 2 and name.endswith(HAND_WRITTEN)


def in_use(path, used):
    return any(u == path or u.startswith(path + "/") for u in used)


def names_folder(text, path):
    """True when `path` itself or something inside it stands in the bytes."""
    return re.search(re.escape(path) + rb"(?![^/\\s\0:\"'=,;])", text) is not None


def decide(facts, idle_seconds, now):
    """("delete" | "keep", reason) for one target folder."""
    if facts.problems:
        return "keep", sorted(facts.problems)[0]
    if not facts.parts:
        return "keep", "no-build-output"
    if now - facts.newest < idle_seconds:
        return "keep", "recent"
    return "delete", "idle"


def io_pressure(text):
    """`full avg60` of /proc/pressure/io, or 0 when the kernel does not report it."""
    match = re.search(r"^full .*?avg60=([0-9.]+)", text, re.M)
    return float(match[1]) if match else 0.0


# --- observation and effects ------------------------------------------------

def project_rules():
    """The reader of project-files.toml that project-files-sweep.py already has."""
    source = Path(__file__).with_name("project-files-sweep.py")
    spec = importlib.util.spec_from_file_location("project_files_sweep", source)
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


def forbidden_by_project(path, rules):
    """True when a project-files.toml above lists the folder in never, or is broken."""
    for parent in Path(path).parents:
        try:
            data = (parent / rules.FILE_NAME).read_text()
        except FileNotFoundError:
            continue
        except OSError:
            return True
        try:
            never = rules.parse_rules(rules.tomllib.loads(data)).never
        except ValueError:
            return True
        if rules.protected(str(Path(path).relative_to(parent)), never):
            return True
    return False


def read(path, limit=300_000):
    try:
        with open(path, "rb") as fh:
            return fh.read(limit)
    except OSError:
        return b""


def marked(path):
    return not os.path.islink(path) and is_cargo_target(read(os.path.join(path, "CACHEDIR.TAG")))


def folders(path):
    return [entry for entry in os.scandir(path) if entry.is_dir(follow_symlinks=False)]


def build_parts(target):
    """Names of the folders in a target that Cargo filled: profiles, target/<triple>
    with profiles inside, and target folders nested in it. Everything else stays."""
    return tuple(sorted(
        entry.name for entry in folders(target)
        if marked(entry.path) or is_profile(os.listdir(entry.path))
        or any(is_profile(os.listdir(child.path)) for child in folders(entry.path))))


def find_targets(root, skip):
    """Target folders on the file system of `root`; does not look inside them."""
    device = os.lstat(root).st_dev
    for folder, names, files in os.walk(root):
        if "CACHEDIR.TAG" in files and marked(folder):
            names.clear()
            yield folder
            continue
        names[:] = [n for n in names if n not in PRUNE
                    and not any(fnmatchcase(n, pattern) for pattern in skip)
                    and same_device(os.path.join(folder, n), device)]


def same_device(path, device):
    try:
        return os.lstat(path).st_dev == device
    except OSError:
        return False


def referenced_paths(references=REFERENCES):
    """Mounts and paths in the files that start programs; read once per run.

    A linked file counts twice: as what it points to, and by its content, because
    units are often links into a project's deploy folder.
    """
    used = mentioned(read("/proc/mounts").decode(errors="replace"))
    for reference in map(os.path.expanduser, references):
        files = [reference] if os.path.isfile(reference) else [
            os.path.join(folder, name) for folder, _, names in os.walk(reference) for name in names]
        for file in files:
            if os.path.islink(file):
                used.add(os.path.realpath(file))
            used |= mentioned(read(file).decode(errors="replace"))
    return used


def running_in(path):
    """True when a process works in the folder, runs or holds a file of it, or names it.

    Another user's process shows only its command line; its unit file covers the rest.
    """
    needle = os.fsencode(path)
    for pid in filter(str.isdigit, os.listdir("/proc")):
        if pid == str(os.getpid()):
            continue
        for name in ("cmdline", "maps", "environ"):
            if names_folder(read(f"/proc/{pid}/{name}", 8_000_000), needle):
                return True
        links = [f"/proc/{pid}/cwd", f"/proc/{pid}/exe"]
        try:
            links += [entry.path for entry in os.scandir(f"/proc/{pid}/fd")]
        except OSError:
            pass
        for link in links:
            try:
                if in_use(path, {os.readlink(link).removesuffix(" (deleted)")}):
                    return True
            except OSError:
                pass
    return False


def tracked(path):
    """True when git tracks something inside, None when git could not answer."""
    for parent in Path(path).parents:
        if os.path.lexists(parent / ".git"):
            try:
                out = subprocess.run(
                    ["git", "-C", str(parent), "ls-files", "-z", "--", os.path.relpath(path, parent)],
                    capture_output=True, check=True, timeout=60).stdout
            except (OSError, subprocess.SubprocessError):
                return None
            return bool(out)
    return False


def observe(path, used, rules):
    problems, newest, size, seen = set(), 0.0, 0, set()
    if not marked(path):
        return Facts(path, problems=frozenset({"not-a-cargo-target"}))
    real = os.path.realpath(path)
    if any(in_use(p, used) or running_in(p) for p in {path, real}):
        problems.add("in-use")
    if forbidden_by_project(path, rules):
        problems.add("project-says-never")
    if problems:
        return Facts(path, problems=frozenset(problems))
    in_git = tracked(path)
    if in_git is None or in_git:
        problems.add("git-unknown" if in_git is None else "tracked")
    device, uid = os.lstat(path).st_dev, os.getuid()
    parts = build_parts(path)
    # A kept neighbour (a log, a script) still tells when the folder was last used.
    neighbours = [e.path for e in os.scandir(path) if e.name not in parts]
    newest = max((os.lstat(p).st_mtime for p in neighbours), default=0.0)
    pending = [(os.path.join(path, name), 0) for name in parts]
    while pending and not problems:
        current, depth = pending.pop()
        try:
            st = os.lstat(current)
            newest = max(newest, st.st_mtime)
            if (st.st_dev, st.st_ino) not in seen:
                seen.add((st.st_dev, st.st_ino))
                size += st.st_blocks * 512
            name = os.path.basename(current)
            if st.st_uid != uid:
                problems.add("foreign-owner")
            elif st.st_dev != device or os.path.ismount(current):
                problems.add("mount")
            elif name == ".git":
                problems.add("git-repository")
            elif is_agents_file(name, depth):
                problems.add("hand-written-file")
            elif os.path.isdir(current) and not os.path.islink(current):
                pending += [(entry.path, depth + 1) for entry in os.scandir(current)]
        except OSError:
            problems.add("unreadable")
    return Facts(path, newest, size, parts, frozenset(problems))


class Busy(Exception):
    pass


def hold_locks(path):
    """Cargo's own locks of every profile (target/debug, target/<triple>/release)."""
    held = []
    try:
        for folder, names, files in os.walk(path):
            if len(Path(folder).relative_to(path).parts) >= 2:
                names.clear()
            for name in LOCKS.intersection(files):
                held.append(os.open(os.path.join(folder, name), os.O_RDWR | os.O_NOFOLLOW))
                fcntl.flock(held[-1], fcntl.LOCK_EX | fcntl.LOCK_NB)
    except OSError as error:
        release(held)
        raise Busy from error
    return held


def release(held):
    for fd in held:
        os.close(fd)


def remove(path, parts):
    """Build output first; the folder itself only when nothing but Cargo's files is left."""
    for name in parts:
        shutil.rmtree(os.path.join(path, name))
    if OWN_FILES.issuperset(os.listdir(path)):
        shutil.rmtree(path)


def wait_for_quiet_disk(limit, deadline):
    while io_pressure(read("/proc/pressure/io").decode()) >= limit:
        if time.time() > deadline:
            return False
        time.sleep(15)
    return time.time() <= deadline


def sweep_one(path, idle_seconds, apply, used, rules):
    """In apply mode Cargo's locks come first, so no build can slip in after the check."""
    try:
        held = hold_locks(path) if apply else []
    except Busy:
        return Facts(path), "keep", "building"
    try:
        facts = observe(path, used, rules)
        action, reason = decide(facts, idle_seconds, time.time())
        if action == "delete" and apply:
            remove(path, facts.parts)
        return facts, action, reason
    except OSError as error:
        return Facts(path), "error", str(error)
    finally:
        release(held)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("mode", nargs="?", choices=("preview", "apply"), default="preview")
    parser.add_argument("--idle-days", type=float, default=7)
    parser.add_argument("--root", default="~")
    parser.add_argument("--only", help="file with one target folder per line instead of a search")
    parser.add_argument("--max-minutes", type=float, default=120)
    parser.add_argument("--max-io-pressure", type=float, default=25)
    args = parser.parse_args(argv)
    if os.geteuid() == 0:
        parser.error("run as the user who owns the projects, not as root")
    if args.idle_days < 1:
        parser.error("--idle-days must be at least 1")
    deadline = time.time() + args.max_minutes * 60
    skip = os.environ.get("CARGO_TARGET_SWEEP_SKIP", "").split()
    targets = (Path(args.only).read_text().splitlines() if args.only
               else sorted(find_targets(os.path.realpath(os.path.expanduser(args.root)), skip)))
    rules, used, count, freed, failed = project_rules(), referenced_paths(), 0, 0, False
    for path in targets:
        if not wait_for_quiet_disk(args.max_io_pressure, deadline):
            print(json.dumps({"stopped": "time is up or the disk stayed busy"}))
            break
        facts, action, reason = sweep_one(path, args.idle_days * DAY, args.mode == "apply",
                                          used, rules)
        failed = failed or action == "error"
        if action == "delete":
            count, freed = count + 1, freed + facts.bytes
        print(json.dumps({"path": path, "action": action, "reason": reason,
                          "parts": facts.parts,
                          "bytes": facts.bytes}, ensure_ascii=False), flush=True)
    print(json.dumps({"mode": args.mode, "targets": len(targets), "deleted": count,
                      "gb": round(freed / 1e9, 1)}))
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
