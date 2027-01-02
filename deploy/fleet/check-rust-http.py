#!/usr/bin/env python3
"""Validate the immutable Rust runtime candidate before promote."""

from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path
import os
import re
import socket
import stat
import subprocess
import time
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
import http_process_pair as pair
import workflow_compiler
import main_guard


def backup_release(backup, previous, write):
    old_config, old_dropin, old_link = previous
    backup.mkdir(parents=True, exist_ok=True, mode=0o700)
    for name, value in {
        "node-config.json": old_config, "zzzz-rust-runtime.conf": old_dropin,
        "current-target": (old_link + "\n").encode() if old_link is not None else None,
    }.items():
        path = backup / name
        if path.exists():
            if value is None or path.read_bytes() != value:
                raise ValueError("rollback_backup_conflict")
        elif value is not None:
            write(path, value)


def validate_same_revision(args: argparse.Namespace) -> None:
    hashes = (args.expected_config_sha256, args.expected_dropin_sha256,
              args.expected_link_sha256, args.expected_binary_sha256)
    if (args.rollback or args.sha != args.previous_sha
            or not re.fullmatch(r"[a-f0-9]{40}", args.sha)
            or not re.fullmatch(r"[A-Za-z0-9_-]{1,80}", args.operation_id or "")
            or not all(re.fullmatch(r"[a-f0-9]{64}", h or "") for h in hashes)
            or not re.fullmatch(r"[a-fA-F0-9]{32}", args.expected_invocation or "")):
        raise ValueError("same_revision_guard_invalid")
    if os.environ.get(main_guard.EMERGENCY_ENV):
        raise ValueError("same_revision_emergency_forbidden")


def digest(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def observe_path(path: str, *, document: bool = False, empty: bool = False) -> dict:
    """Read one declared object, never follow a link or walk a state tree."""
    pair.absolute(path)
    target = Path(path)
    try:
        before = target.lstat()
    except FileNotFoundError:
        return {"kind": "missing"}
    if target.resolve(strict=True) != target:
        raise ValueError("process_pair_noncanonical_path")
    flags = os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK
    if stat.S_ISDIR(before.st_mode):
        flags |= os.O_DIRECTORY
    fd = os.open(path, flags)
    try:
        opened = os.fstat(fd)
        def identity(s):
            base = s.st_dev, s.st_ino, s.st_mode, s.st_uid
            return base + ((s.st_size, s.st_mtime_ns, s.st_ctime_ns)
                           if stat.S_ISREG(s.st_mode) or empty else ())
        if identity(opened) != identity(before):
            raise ValueError("process_pair_object_changed")
        value = {"canonical": path, "uid": opened.st_uid, "mode": stat.S_IMODE(opened.st_mode),
                 "device": opened.st_dev, "inode": opened.st_ino, "size": opened.st_size,
                 "mtime_ns": str(opened.st_mtime_ns), "ctime_ns": str(opened.st_ctime_ns)}
        if stat.S_ISDIR(opened.st_mode):
            value["kind"] = "directory"
            if empty:
                with os.scandir(fd) as entries:
                    value["empty"] = next(entries, None) is None
        elif stat.S_ISREG(opened.st_mode):
            value["kind"] = "file"
            if document and opened.st_size > 1024 * 1024:
                raise ValueError("process_pair_document_too_large")
            hasher, chunks, total = hashlib.sha256(), [], 0
            while True:
                chunk = os.read(fd, 1024 * 1024)
                if not chunk:
                    break
                hasher.update(chunk); total += len(chunk)
                if document:
                    if total > 1024 * 1024:
                        raise ValueError("process_pair_document_too_large")
                    chunks.append(chunk)
            value["sha256"] = hasher.hexdigest()
            if document:
                def unique_fields(items):
                    result = {}
                    for key, item in items:
                        if key in result:
                            raise ValueError("process_pair_duplicate_json_field")
                        result[key] = item
                    return result
                def invalid_constant(_):
                    raise ValueError("process_pair_invalid_json_number")
                value["json"] = json.loads(b"".join(chunks), object_pairs_hook=unique_fields,
                                           parse_constant=invalid_constant)
        else:
            raise ValueError("process_pair_special_file")
        if (identity(os.fstat(fd)) != identity(before) or identity(target.lstat()) != identity(before)
                or target.resolve(strict=True) != target):
            raise ValueError("process_pair_object_changed")
        return value
    finally:
        os.close(fd)


def profile_resolution(path: str) -> dict:
    """Trace only this trusted profile's ancestors, retaining every link witness."""
    pair.absolute(path)
    leaf = Path(path).lstat()
    pair.require(stat.S_ISREG(leaf.st_mode), "profile_leaf_must_be_regular")
    cursor, pending, links = Path("/"), list(Path(path).parts[1:]), []
    while pending:
        part = pending.pop(0)
        if part in ("", "."):
            continue
        if part == "..":
            cursor = cursor.parent
            continue
        entry = cursor / part
        before = entry.lstat()
        if stat.S_ISLNK(before.st_mode):
            pair.require(bool(pending) and len(links) < 40, "invalid_profile_link_chain")
            target = os.readlink(entry)
            after = entry.lstat()
            signature = lambda st: (st.st_dev, st.st_ino, st.st_uid, st.st_ctime_ns)
            pair.require(signature(before) == signature(after), "profile_link_changed")
            links.append({"path": str(entry), "target": target, "device": before.st_dev,
                          "inode": before.st_ino, "uid": before.st_uid, "ctime_ns": str(before.st_ctime_ns)})
            target_path = Path(target)
            if target_path.is_absolute():
                cursor = Path("/")
                pending = list(target_path.parts[1:]) + pending
            else:
                pending = list(target_path.parts) + pending
        else:
            cursor = entry
    pair.require(cursor == Path(path).resolve(strict=True), "profile_resolution_changed")
    return {"resolved_path": str(cursor), "links": links,
            "device": leaf.st_dev, "inode": leaf.st_ino, "uid": leaf.st_uid,
            "mode": stat.S_IMODE(leaf.st_mode), "size": leaf.st_size,
            "mtime_ns": str(leaf.st_mtime_ns), "ctime_ns": str(leaf.st_ctime_ns)}


def observe_profile(path: str) -> dict:
    # Ancestor aliases are supported only here; generic observe_path remains strict.
    before = profile_resolution(path)
    observed = observe_path(before["resolved_path"], document=True)
    after = profile_resolution(path)
    pair.require(before == after and all(observed.get(k) == before[k] for k in
                 ("device", "inode", "uid", "mode", "size", "mtime_ns", "ctime_ns")), "profile_changed_during_read")
    observed["profile_binding"] = {"path": path, **before, "sha256": observed["sha256"]}
    return observed


def observe_config(config: dict, profile_paths: list[str]) -> tuple[list[dict], dict]:
    pair.validate_shape(config)
    observations = {}
    def observe(path, **kwargs):
        observations[path] = observe_path(path, **kwargs)
        return observations[path]
    for root in (config["execution_root"], config["resources"]["root"]):
        observe(root, empty=True)
    for path in (config["execution_root"] + "/store.json",
                 config["execution_root"] + "/scratch-policy.json",
                 config["resources"]["root"] + "/storage.json"):
        observe(path, document=True)
    profiles = []
    for path in profile_paths:
        observed = observe_profile(path)
        observations[path] = observed
        document = observed.get("json")
        pair.require(isinstance(document, dict) and isinstance(document.get("owner"), dict), "invalid_owner_profile")
        owner = document["owner"]
        pair.text(owner.get("principal")); pair.text(owner.get("node"))
        profiles.append({"path": path, "sha256": observed["sha256"],
                         "principal": owner["principal"], "node_ref": owner["node"],
                         "binding": observed["profile_binding"]})
    policy = config.get("scratch_policy")
    if policy is not None:
        observe(policy["scratch_root"]["path"])
        observe(policy["marker_program"])
    for executor in config.get("remote_executors", []):
        for key in ("node_binary", "bridge", "fleet_mesh_config"):
            observe(executor["transport"][key])
    return profiles, observations


def check_process_runtime(manifest: dict, release: Path) -> dict | None:
    runtime = pair.manifest_pair(manifest, str(release))
    if runtime is None:
        return None
    config_observed = observe_path(runtime["config"], document=True)
    config = config_observed.get("json")
    profiles, observations = observe_config(config, [p["path"] for p in runtime["owner_profiles"]])
    observations[runtime["config"]] = config_observed
    observations[runtime["worker"]] = observe_path(runtime["worker"])
    return pair.validate_pair(manifest, str(release), config, profiles, observations, os.geteuid())


def check_candidate(release: Path) -> dict[str, object]:
    manifest_path = release / "rust-runtime.json"
    manifest = json.loads(manifest_path.read_text())
    workflow_compiler.check_compiler(release, manifest.get("workflow_compiler"))
    binary = Path(manifest["binary"])
    if binary != (release / "herder-http").resolve():
        raise ValueError("rust candidate binary path mismatch")
    if digest(binary) != manifest["binary_sha256"]:
        raise ValueError("rust candidate binary digest mismatch")
    if manifest["runtime"] != "rust-http":
        raise ValueError("unexpected candidate runtime")
    if not isinstance(manifest["source_sha"], str) or len(manifest["source_sha"]) != 40:
        raise ValueError("invalid candidate source SHA")
    check_process_runtime(manifest, release)
    return manifest


def unit_may_be_stopped(status: dict[str, str], cgroup_v2: bool) -> bool:
    idle = status.get("MainPID") == "0" and (status.get("ActiveState") in ("inactive", "failed")
                                              or (status.get("ActiveState"), status.get("SubState")) == ("activating", "auto-restart"))
    return (cgroup_v2 and status.get("LoadState") == "loaded" and status.get("TriggeredBy") == ""
            and (bool(status.get("ControlGroup")) or idle))


def unit_status(unit: str) -> dict[str, str]:
    result = subprocess.run(
        ["systemctl", "--user", "show", unit, "-p", "LoadState", "-p", "ActiveState",
         "-p", "SubState", "-p", "MainPID", "-p", "ControlGroup", "-p", "TriggeredBy", "-p", "InvocationID", "-p", "Result"],
        capture_output=True, text=True, check=True, timeout=10,
    )
    return dict(line.split("=", 1) for line in result.stdout.splitlines())


def unit_is_stopped(status: dict[str, str], cgroup_v2: bool, timeout_proof: bool = False) -> bool:
    timed_out = (status.get("ActiveState"), status.get("Result")) == ("failed", "timeout")
    return (unit_may_be_stopped(status, cgroup_v2) and status.get("MainPID") == "0"
            and (status.get("ActiveState") == "inactive" or (timed_out and timeout_proof)))


def stop_verdict(status: dict[str, str]) -> str:
    """Pure: what to do next while a stopped unit settles: settled, wait, stop_again, reset_failed or refuse."""
    state, alive = status.get("ActiveState"), status.get("MainPID") != "0"
    if state == "active":
        return "refuse"  # something started it again; never fight another launcher
    if alive or state in ("deactivating", "reloading"):
        return "wait"  # a process may still be leaving, even past TimeoutStopSec (disk wait)
    if state == "activating":
        return "stop_again" if status.get("SubState") == "auto-restart" else "wait"
    return {"failed": "reset_failed", "inactive": "settled"}.get(state, "wait")


def stop_wait_limit(timeout_stop_s: float | None) -> float:
    """Pure: how long to await the end of a stop, well past TimeoutStopSec."""
    return 240.0 if timeout_stop_s is None else max(240.0, min(300.0, 3 * timeout_stop_s))


def settle_stop(poll, run, sleep, clock, unit, limit):
    """Await the end of a stop; clear a failed unit and cancel an auto-restart. Effects are injected."""
    deadline, commands = clock() + limit, 0
    while True:
        status = poll()
        verdict = stop_verdict(status)
        if verdict == "settled":
            return status
        if verdict == "refuse":
            raise ValueError(f"unit_not_stoppable: {status}")
        if verdict in ("reset_failed", "stop_again") and commands < 4:
            run(["systemctl", "--user", "reset-failed" if verdict == "reset_failed" else "stop", unit])
            commands += 1
            continue
        if clock() >= deadline:
            raise ValueError(f"unit_not_stoppable: {status}")
        sleep(2)


SETTLE_CLOCK = {"sleep": time.sleep, "now": time.monotonic}  # bound at import; tests replace the entries


def settle_unit_stop(unit: str) -> dict[str, str]:
    """Edge: await the real end of a stop (see settle_stop) and return the settled status."""
    return settle_stop(lambda: unit_status(unit), lambda cmd: subprocess.run(cmd, check=True),
                       lambda seconds: SETTLE_CLOCK["sleep"](seconds), lambda: SETTLE_CLOCK["now"](),
                       unit, stop_wait_limit(None))


class StopDecision(ValueError):
    pass


def request_stop_decision(unit, port, error, action):
    reason = str(error)
    question = f"Остановка {unit} не подтверждена: {reason}. Перепроверить и {action} (порт {port})? yes/no"
    print(json.dumps({"state": "input_required", "reason": reason,
                      "human_request": {"question": question, "choices": ["yes", "no"]}},
                     ensure_ascii=False), file=sys.stderr, flush=True)
    try:
        answer = sys.stdin.readline().strip().lower()
    except (OSError, EOFError):
        answer = ""
    if answer not in ("yes", "да"):
        raise StopDecision(reason, "cancelled" if answer in ("no", "нет") else "input_required")


GROUP_WAIT_S = 90.0  # systemd does not wait for children it has just killed; the kernel removes them later


def group_is_empty(path: Path) -> bool:
    try:
        events = path.read_text().splitlines()
    except FileNotFoundError:
        events = None
    return pair.group_empty(events, path.parent.exists())


def only_foreign(owners: list[int | None], own: int) -> bool:
    """Pure: every process left belongs to another user. The user's systemd cannot kill those,
    so waiting for them never ends and they must not leave the unit stopped."""
    return bool(owners) and all(owner is not None and owner != own for owner in owners)


def process_owner(pid: int) -> int | None:
    try:
        return os.stat(f"/proc/{pid}").st_uid
    except OSError:
        return None  # gone or unreadable: look again


PROCESS_OWNER = {"own": os.getuid, "of": process_owner}  # bound at import; tests replace the entries


def group_owners(group: Path) -> list[int | None]:
    """Edge: the owners of the processes in the group and in its subgroups."""
    try:
        pids = [int(line) for procs in group.rglob("cgroup.procs") for line in procs.read_text().split()]
    except OSError:
        return []
    return [PROCESS_OWNER["of"](pid) for pid in pids]


def confirm_quiescence(groups: set[str], cgroup_root: Path, ports: tuple[int, ...]) -> None:
    deadline = SETTLE_CLOCK["now"]() + GROUP_WAIT_S
    for name in groups:
        path = cgroup_root / name.lstrip("/") / "cgroup.events"
        while not group_is_empty(path):
            if only_foreign(group_owners(path.parent), PROCESS_OWNER["own"]()):
                print(f"warning: processes of another user stay in {name}; they are left alone",
                      file=sys.stderr, flush=True)
                break
            if SETTLE_CLOCK["now"]() >= deadline:
                raise ValueError("unit_not_stoppable")
            SETTLE_CLOCK["sleep"](.5)
    for port in set(ports):
        if not pair.port_ready(port, True):
            raise ValueError("unit_port_invalid")
        # Match the loopback listener. TIME_WAIT alone must not block a restart.
        with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as probe:
            probe.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
            try:
                probe.bind(("127.0.0.1", port))
                probe.listen(1)
                available = True
            except OSError:
                available = False
        if not pair.port_ready(port, available):
            raise ValueError("unit_port_unavailable")


def release_state(paths: dict[str, Path]) -> tuple[bytes, bytes | None, str | None]:
    link = paths["current"]
    if not link.is_symlink() and link.exists():
        raise ValueError("rust_current_link_invalid")
    dropin = paths["dropin"]
    return (paths["config"].read_bytes(), dropin.read_bytes() if dropin.exists() else None,
            os.readlink(link) if link.is_symlink() else None)


def require_unchanged(paths, expected) -> None:
    if release_state(paths) != expected:
        raise RuntimeError("current_release_changed")


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("release", type=Path)
    args = parser.parse_args()
    print(json.dumps(check_candidate(args.release.resolve(strict=True)), sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
