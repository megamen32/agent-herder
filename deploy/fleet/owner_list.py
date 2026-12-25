"""The owner-profile list (`--owner-profile-list`): pure rules, then the thin file edges.

The merge mirrors crates/herder/src/bin/herder_native_stdio/owner_refresh/merge.rs: a listed profile
replaces the argument profile of the same instance in place, the first listed entry of an instance
wins, and the other listed profiles follow in list order. Rollouts and the adapter tool share it.
"""
from __future__ import annotations

import datetime
import fcntl
import json
import os
from pathlib import Path
import re

FLAG = "--owner-profile-list"
KEEP_BACKUPS = 20
# Rows of profiles herder could not read, by path; an instance name has no colon. The reason is reload.rs's.
UNREAD = "unread:"
GATE_BUSY = "profile gate is busy"
BACKUP_NAME = re.compile(r"(.+)\.([0-9]{8}T[0-9]{6}Z)\.bak")


# ---- pure rules -----------------------------------------------------------------------------

def render_list(profiles: list[str]) -> bytes:
    return (json.dumps({"version": 1, "profiles": profiles}, separators=(",", ":")) + "\n").encode()


def parse_list(data: bytes) -> list[str]:
    try:
        raw = json.loads(data)
    except ValueError as error:
        raise ValueError("owner_list_invalid: not JSON") from error
    if (not isinstance(raw, dict) or set(raw) != {"version", "profiles"} or raw["version"] != 1
            or not isinstance(raw["profiles"], list)
            or not all(isinstance(p, str) and p.startswith("/") for p in raw["profiles"])):
        raise ValueError("owner_list_invalid")
    return raw["profiles"]


def flag_value(tokens: list[str]) -> str | None:
    """The list path given to herder, or None; a repeated or valueless flag is refused."""
    if tokens.count(FLAG) > 1 or (FLAG in tokens and tokens.index(FLAG) + 1 >= len(tokens)):
        raise ValueError("owner_list_flag_invalid")
    return tokens[tokens.index(FLAG) + 1] if FLAG in tokens else None


def list_path_for(live: str | None, requested: str | None) -> tuple[str | None, bool]:
    """(path, introduced): the list the running herder reads, or the requested one when none is read yet."""
    if requested is not None and not requested.startswith("/"):
        raise ValueError("owner_list_path_invalid")
    if live is None:
        return requested, requested is not None
    if requested not in (None, live):
        raise ValueError("owner_list_differs_from_running")
    return live, False


def merge(base: list[str], listed: list[str], instance_of: dict[str, str]) -> list[str]:
    """Effective profile paths of one herder process: the listed profile replaces its instance in place."""
    pending, names = [], set()
    for path in listed:
        if instance_of[path] not in names:
            names.add(instance_of[path])
            pending.append(path)
    out = []
    for path in base:
        match = next((p for p in pending if instance_of[p] == instance_of[path]), None)
        if match is None:
            out.append(path)
        else:
            pending.remove(match)
            out.append(match)
    return out + pending


def replace_instances(listed: list[str], instance_of: dict[str, str], replacement: dict[str, str]) -> list[str]:
    """The list after the named instances move to new profiles: in place when listed, else appended."""
    out, done = [], set()
    for path in listed:
        name = instance_of[path]
        if name not in replacement:
            out.append(path)
        elif name not in done:
            done.add(name)
            out.append(replacement[name])
    return out + [path for name, path in replacement.items() if name not in done]


def without_instances(listed: list[str], instance_of: dict[str, str], instances: set[str]) -> list[str]:
    return [path for path in listed if instance_of[path] not in instances]


def compose_args(live: list[str], instance_of: dict[str, str], targets: dict[str, str]) -> list[str]:
    """The command-line profiles after a promotion: each targeted instance points at its new profile."""
    served = {instance_of[path] for path in live}
    return ([targets.get(instance_of[path], path) for path in live]
            + [path for name, path in targets.items() if name not in served])


def backups_to_prune(names: list[str], keep: int = KEEP_BACKUPS) -> list[str]:
    """Backup names beyond the newest `keep`; the UTC stamp in the name sorts by age."""
    backups = sorted(name for name in names if BACKUP_NAME.fullmatch(name))
    return backups[:-keep] if keep and len(backups) > keep else []


def status_verdict(rows: dict[str, dict], expected: dict[str, str], since_ms: int = 0,
                   profiles: tuple[str, ...] = ()) -> tuple[str, str | None]:
    """'done' once every expected instance is current on its expected executable; 'failed' at once on a
    failed or needs_restart row written after `since_ms` (an older one is left from before the change);
    otherwise 'wait' (updating, waiting, or the old executable still). A profile of `profiles` that herder
    could not read fails too, unless only its gate is busy."""
    for path in profiles:
        reason = rows.get(UNREAD + path, {}).get("reason")
        if reason not in (None, GATE_BUSY):
            return "failed", f"{path}: not read: {reason}"
    for name in sorted(expected):
        row = rows.get(name)
        if row is not None and row.get("state") in ("failed", "needs_restart") and row.get("at_ms", 0) > since_ms:
            return "failed", f"{name}: {row['state']}: {row.get('reason', '')}".rstrip(": ")
    if all(rows.get(name, {}).get("state") == "current" and rows[name].get("executable") == executable
           for name, executable in expected.items()):
        return "done", None
    return "wait", None


def parse_status(data: bytes) -> dict[str, dict]:
    raw = json.loads(data)
    return ({row["instance"]: row for row in raw["instances"]}
            | {UNREAD + row["profile"]: row for row in raw.get("unread", [])})


# ---- file edges -------------------------------------------------------------------------------

def read_optional(path: Path) -> bytes | None:
    try:
        return path.read_bytes()
    except FileNotFoundError:
        return None


def write_private(path: Path, data: bytes) -> None:
    """Atomic replace with mode 0600: a temporary file beside the target, then rename."""
    temporary = path.with_name(f".{path.name}.tmp-{os.getpid()}")
    temporary.unlink(missing_ok=True)
    fd = os.open(temporary, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(fd, "wb") as stream:
        stream.write(data)
    os.replace(temporary, path)


def restore(path: Path, data: bytes | None) -> None:
    if data is None:
        path.unlink(missing_ok=True)
    else:
        write_private(path, data)


def dropin_list(dropin: bytes | None) -> str | None:
    """The list path a service drop-in passes to herder, or None."""
    return None if dropin is None else flag_value(dropin.decode().split())


def introduce(dropin: bytes | None, requested: str | None,
              change: tuple | None) -> tuple[str | None, tuple | None]:
    """(path, change): the list the new drop-in names. A list that is not yet there is created empty,
    and the change records that it was absent before, so a restore removes it."""
    path, introduced = list_path_for(dropin_list(dropin), requested)
    if change is None and introduced and read_optional(Path(path)) is None:
        return path, (Path(path), None, render_list([]))
    return path, change


def write_change(change: tuple | None) -> None:
    """Write the promoted list; the one it replaces stays as a backup for `adapter_refresh.py rollback`."""
    if change is not None:
        if change[1] is not None:
            save_backup(change[0], datetime.datetime.now(datetime.timezone.utc).strftime("%Y%m%dT%H%M%SZ"))
        write_private(change[0], change[2])


def restore_change(change: tuple | None) -> None:
    if change is not None:
        restore(change[0], change[1])


def save_backup(path: Path, stamp: str) -> Path:
    """Copy the current list to `<name>.<stamp>.bak` and drop backups beyond the newest 20."""
    backup = path.with_name(f"{path.name}.{stamp}.bak")
    write_private(backup, path.read_bytes())
    for name in backups_to_prune([entry.name for entry in path.parent.iterdir()
                                  if entry.name.startswith(path.name + ".")]):
        (path.parent / name).unlink(missing_ok=True)
    return backup


class ListLock:
    """Exclusive flock on `<list>.lock`, so two runs cannot interleave on one list."""

    def __init__(self, path: Path) -> None:
        self.path = path.with_name(path.name + ".lock")
        self.handle = None

    def __enter__(self):
        handle = os.fdopen(os.open(self.path, os.O_RDWR | os.O_CREAT, 0o600), "a+")
        try:
            fcntl.flock(handle, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except OSError as error:
            handle.close()
            raise ValueError("owner_list_busy") from error
        self.handle = handle
        return self

    def __exit__(self, *exception):
        fcntl.flock(self.handle, fcntl.LOCK_UN)
        self.handle.close()
        return None
