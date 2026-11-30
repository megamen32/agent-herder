#!/usr/bin/env python3
"""Short guarded development release loop for Agent Herder.

Blue is the installed release. Green is a staged release after the candidate
gate passes. This wrapper composes the existing guarded scripts and never
writes current or a systemd drop-in directly.
"""

from __future__ import annotations

import argparse
import base64
from contextlib import nullcontext
import fcntl
import hashlib
import importlib
import importlib.util
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import stat
import subprocess
import sys
import time
from typing import Any

ROOT = Path(__file__).resolve().parents[2]
BUILD = ROOT / "deploy/fleet/build-release-candidate.py"
ROLLOUT = ROOT / "deploy/fleet/rollout-node.py"
CANDIDATE_GATE = ROOT / "tests/native/candidate_release_gate.py"
DEFAULT_CATALOG = Path(os.environ.get("AGENT_HERDER_DEV_FLEET_DIR", str(Path.home() / "agents-projects/.fleet-candidate"))).expanduser()
DEFAULT_STATE = Path(os.environ.get("AGENT_HERDER_DEV_RELEASE_STATE", str(Path.home() / ".local/state/agent-herder/dev-releases"))).expanduser()
PROC_ROOT = Path("/proc")


def full_sha(repo: Path, value: str | None) -> str:
    requested = value or "origin/main"
    result = subprocess.run(["git", "-C", str(repo), "rev-parse", requested], check=False, capture_output=True, text=True)
    if result.returncode or len(result.stdout.strip()) != 40:
        raise RuntimeError(f"cannot resolve release SHA: {requested}")
    return result.stdout.strip()


def current_sha(catalog: Path) -> str | None:
    link = catalog / "current"
    return Path(os.readlink(link)).name if link.is_symlink() else None


def config_sha(catalog: Path) -> str | None:
    path = catalog / "node-config.json"
    if not path.is_file():
        return None
    try:
        value = json.loads(path.read_text())
    except (OSError, ValueError):
        return None
    result = value.get("sourceSha") if isinstance(value, dict) else None
    return result if isinstance(result, str) else None


def candidate_path(catalog: Path, sha: str) -> Path:
    return catalog / "releases" / sha


def receipt_path(catalog: Path, sha: str) -> Path:
    return catalog / "ci-receipts" / f"{sha}.json"


def release_dropin(unit: str) -> Path:
    if not unit.endswith(".service") or "/" in unit or ".." in unit:
        raise ValueError("unit must be a plain systemd .service name")
    return Path.home() / ".config/systemd/user" / f"{unit}.d/10-release-exec.conf"


def load_rollout_node():
    sys.path.insert(0, str(ROLLOUT.parent))
    spec = importlib.util.spec_from_file_location("agent_herder_rollout_node", ROLLOUT)
    if spec is None or spec.loader is None:
        raise RuntimeError("rollout_node_import_unavailable")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def run_command(command: list[str], label: str, state_dir: Path, apply: bool) -> int:
    state_dir.mkdir(parents=True, exist_ok=True)
    log = state_dir / f"{int(time.time())}-{label}.log"
    if not apply:
        print(json.dumps({"state": "planned", "label": label, "command": command}, ensure_ascii=False))
        return 0
    result = subprocess.run(command, check=False, capture_output=True, text=True)
    log.write_text((result.stdout or "") + ("\n" + result.stderr if result.stderr else ""))
    lines = [line.strip() for line in (result.stdout + "\n" + result.stderr).splitlines() if line.strip()]
    print(json.dumps({"state": "green" if result.returncode == 0 else "failed", "label": label, "returncode": result.returncode, "log": str(log), "tail": lines[-4:]}, ensure_ascii=False))
    return result.returncode


def build_command(args: argparse.Namespace, sha: str) -> list[str]:
    command = [sys.executable, str(BUILD), "--sha", sha, "--catalog", str(args.catalog)]
    if args.skip_build:
        command.append("--skip-build")
    return command


def green_command(args: argparse.Namespace, sha: str) -> list[str]:
    codex = args.codex_bin or shutil.which("codex") or "codex"
    opencode = args.opencode_bin or str(Path.home() / ".npm-global/lib/node_modules/@opencode/cli/bin/opencode.exe")
    return [sys.executable, str(CANDIDATE_GATE), str(candidate_path(args.catalog, sha)), sha,
            str(Path(codex).resolve()) if Path(codex).exists() else codex,
            str(Path(opencode).resolve()) if Path(opencode).exists() else opencode,
            str(receipt_path(args.catalog, sha))]


def promote_command(args: argparse.Namespace, sha: str, previous: str) -> list[str]:
    if not args.release_proof:
        raise RuntimeError("--release-proof is required for promote")
    return [sys.executable, str(ROLLOUT), "--release-proof", str(args.release_proof), "--fleet-dir", str(args.catalog),
            "--unit", args.unit, "--kind", "owner", "--sha", sha, "--previous-sha", previous,
            "--port", str(args.port), "--restart-cmd", args.restart_cmd]


def rollback_candidates(catalog: Path, current: str) -> list[Path]:
    return sorted(catalog.glob(f"node-config-before-{current[:8]}*.json"), key=lambda path: path.stat().st_mtime_ns, reverse=True)


def restore_point_path(args: argparse.Namespace, sha: str) -> Path:
    return args.catalog / f"restore-point-{args.unit}-{sha}.json"


def latest_config_backup(catalog: Path, sha: str) -> Path | None:
    backups = rollback_candidates(catalog, sha)
    return backups[0] if backups else None


def systemd_snapshot_path(unit: str, sha: str) -> Path:
    dropin = release_dropin(unit)
    return dropin.with_name(f"{dropin.name}.rollback-{sha}.json")


def release_entrypoint(catalog: Path, sha: str) -> Path:
    release = candidate_path(catalog, sha)
    entrypoint = release / "dist/index.js"
    if not entrypoint.is_file() or entrypoint.resolve() != entrypoint:
        raise RuntimeError("restore_point_release_missing_or_aliased")
    if not (catalog / "current").is_symlink() or (catalog / "current").resolve() != release:
        raise RuntimeError("restore_point_selector_mismatch")
    return entrypoint


def read_snapshot_file(path: Path) -> tuple[bytes, int]:
    with os.fdopen(os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK), "rb") as handle:
        mode = os.fstat(handle.fileno()).st_mode
        if not stat.S_ISREG(mode):
            raise RuntimeError("restore_point_snapshot_file_not_regular")
        return handle.read(), stat.S_IMODE(mode)


def previous_rollback_pair(args: argparse.Namespace, sha: str) -> dict:
    backup = latest_config_backup(args.catalog, sha)
    if backup is None:
        raise RuntimeError("restore_point_previous_rollback_missing")
    config, config_mode = read_snapshot_file(backup)
    systemd, systemd_mode = read_snapshot_file(systemd_snapshot_path(args.unit, sha))
    old_config = json.loads(config)
    dropin = json.loads(systemd)
    target = old_config.get("sourceSha") if isinstance(old_config, dict) else None
    if (not isinstance(target, str) or not re.fullmatch(r"[a-f0-9]{40}", target) or target == sha
            or not isinstance(dropin, dict) or dropin.get("sourceSha") != sha or dropin.get("schemaVersion") != 1):
        raise RuntimeError("restore_point_previous_rollback_invalid")
    return {"target": target, "configBackup": backup.name,
            "configSha256": hashlib.sha256(config).hexdigest(), "configMode": config_mode,
            "systemdSha256": hashlib.sha256(systemd).hexdigest(), "systemdMode": systemd_mode}


def snapshot_bytes(snapshot: dict) -> bytes:
    return (json.dumps(snapshot, sort_keys=True) + "\n").encode()


def read_live_point(path: Path, unit: str, sha: str) -> dict:
    document, mode = read_snapshot_file(path)
    point = json.loads(document)
    if (not isinstance(point, dict) or mode != 0o600
            or point.get("version") != 1 or point.get("mode") != "live-noop"
            or point.get("sourceSha") != sha or point.get("unit") != unit or "supersedesConfigBackup" not in point
            or not isinstance(point.get("nodeConfig"), dict) or point["nodeConfig"].get("sourceSha") != sha
            or not isinstance(point.get("systemd"), dict) or not point["systemd"].get("contentBase64")):
        raise RuntimeError("rollback_restore_point_invalid")
    return point


def snapshot_dropin(path: Path, required: bool) -> dict | None:
    try:
        content, mode = read_snapshot_file(path)
    except FileNotFoundError:
        if required:
            raise
        return None
    return {"mode": mode, "contentBase64": base64.b64encode(content).decode("ascii")}


def live_restore_point(args: argparse.Namespace, rollout, owner, sha: str) -> dict:
    deadline = time.monotonic() + 20

    def remaining() -> float:
        seconds = deadline - time.monotonic()
        if seconds <= 0:
            raise RuntimeError("restore_point_live_unhealthy:deadline")
        return seconds

    def capture():
        entrypoint = release_entrypoint(args.catalog, sha)
        config, config_mode = read_snapshot_file(args.catalog / "node-config.json")
        node = json.loads(config)
        if not isinstance(node, dict) or node.get("sourceSha") != sha:
            raise RuntimeError("restore_point_config_revision_mismatch")
        dropin = release_dropin(args.unit)
        systemd = snapshot_dropin(dropin, required=True)
        canonical = snapshot_dropin(dropin.with_name(rollout.CANONICAL_DROPIN), required=False)
        exec_start = [line for line in base64.b64decode(systemd["contentBase64"]).decode().splitlines()
                      if line.startswith("ExecStart=")]
        expected = [node.get("nodeBin"), str(entrypoint)]
        identity = owner.owner_process_identity(args.unit, timeout=min(5, remaining()))
        if (not isinstance(expected[0], str) or not Path(expected[0]).is_absolute()
                or not identity or list(identity[2]) != expected
                or exec_start != ["ExecStart=", "ExecStart=" + " ".join(map(rollout.systemd_exec_argument, expected))]):
            raise RuntimeError("restore_point_systemd_process_mismatch")
        prior = previous_rollback_pair(args, sha)
        return identity, {"version": 1, "mode": "live-noop", "unit": args.unit, "sourceSha": sha,
                          "supersedesConfigBackup": prior["configBackup"], "previousRollback": prior,
                          "nodeConfig": node, "nodeConfigMode": config_mode,
                          "systemd": systemd, "canonicalRuntimeDropIn": canonical}

    identity, snapshot = capture()
    retryable_http = {0, 408, 425, 429, 500, 502, 503, 504}

    def confirm_generation():
        if capture() != (identity, snapshot):
            raise RuntimeError("restore_point_live_changed")

    for attempt in range(3):
        if attempt:
            time.sleep(min(0.5, remaining()))
            confirm_generation()
        reason = "main_pid_listener_missing"
        if not owner.owner_listens(identity[0], args.port):
            continue
        for endpoint in ("/api/sessions?quick=1&limit=1", "/api/automation/launch-policy"):
            status = rollout.http_status(f"http://127.0.0.1:{args.port}{endpoint}", timeout=min(5, remaining()))
            if status != 200:
                reason = f"http:{endpoint.split('?')[0]}:{status}"
                if status not in retryable_http:
                    raise RuntimeError(f"restore_point_live_unhealthy:{reason}")
                break
        else:
            confirm_generation()
            if owner.owner_listens(identity[0], args.port):
                remaining()
                return snapshot
    raise RuntimeError(f"restore_point_live_unhealthy:{reason}")


def owned_release_gate(args: argparse.Namespace):
    if not args.release_proof:
        raise RuntimeError("--release-proof is required to update or use a live restore point")
    gate_module = importlib.import_module("release_gate")
    return gate_module.ReleaseGate(str(args.release_proof),
                                   target={"fleetDir": str(args.catalog), "unit": args.unit},
                                   require_target_lease=True)


def require_unreferenced(args: argparse.Namespace, source: Path) -> None:
    if any(link.is_symlink() and link.resolve().is_relative_to(source) for link in args.catalog.iterdir()):
        raise RuntimeError("restore_point_archive_selector_reference")
    source_arg = os.fsencode(source)
    for process in PROC_ROOT.iterdir():
        if not process.name.isdigit():
            continue
        try:
            argv = (process / "cmdline").read_bytes()
        except (FileNotFoundError, ProcessLookupError):
            continue
        if any(arg == source_arg or arg.startswith(source_arg + b"/") for arg in argv.split(b"\0")):
            raise RuntimeError("restore_point_archive_running_release")


def sync_directory(path: Path) -> None:
    fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def check_release_move(source: Path, destination: Path) -> None:
    if (not source.is_dir() or source.resolve() != source or os.path.lexists(destination)
            or destination.parent.resolve() != destination.parent):
        raise RuntimeError("restore_point_archive_path_conflict")
    parent = next(path for path in destination.parents if path.exists())
    if not parent.is_dir() or source.stat().st_dev != parent.stat().st_dev:
        raise RuntimeError("restore_point_archive_requires_same_filesystem")


def move_release_directory(source: Path, destination: Path) -> None:
    check_release_move(source, destination)
    destination.parent.mkdir(exist_ok=True)
    sync_directory(destination.parent.parent)
    source.rename(destination)
    sync_directory(destination.parent)
    sync_directory(source.parent)


def archive_manifest(path: Path) -> dict:
    release_rules = importlib.import_module("release_rules")
    return {"sha": path.name, "bundleSha256": release_rules.bundle_fingerprint(release_rules.bundle_entries(path))}


def check_archive(path: Path, manifest: dict) -> None:
    if not path.is_dir() or path.resolve() != path or archive_manifest(path) != manifest:
        raise RuntimeError("restore_point_archive_hash_mismatch")


def archive_directory(args: argparse.Namespace, recorded: str | None = None) -> Path:
    releases = args.catalog / "releases"
    override = args.archive_dir.expanduser().absolute() if args.archive_dir else None
    directory = Path(recorded) if recorded is not None else override or args.catalog / "release-archive"
    if override is not None and override != directory:
        raise RuntimeError("restore_point_archive_directory_changed")
    if (not directory.is_absolute() or directory.resolve() != directory
            or directory.is_relative_to(releases) or releases.is_relative_to(directory)):
        raise RuntimeError("restore_point_archive_directory_overlaps_releases_or_is_aliased")
    owner = releases.stat()
    try:
        actual = directory.stat()
    except FileNotFoundError:
        if not directory.parent.is_dir():
            raise RuntimeError("restore_point_archive_parent_missing") from None
        actual = directory.parent.stat()
    else:
        if (not stat.S_ISDIR(actual.st_mode) or stat.S_IMODE(actual.st_mode) != 0o700
                or (actual.st_uid, actual.st_gid) != (owner.st_uid, owner.st_gid)):
            raise RuntimeError("restore_point_archive_directory_not_private_or_wrong_owner")
    if actual.st_dev != owner.st_dev:
        raise RuntimeError("restore_point_archive_requires_same_filesystem")
    return directory


def archive_previous(args: argparse.Namespace, snapshot: dict, rollout, gate=None) -> dict:
    """Move only the previous target superseded by the published live baseline."""
    sha, previous = args.expect_live, args.archive_previous
    if previous != snapshot["previousRollback"]["target"]:
        raise RuntimeError("restore_point_archive_not_previous_target")
    path = restore_point_path(args, sha)
    point = read_live_point(path, args.unit, sha)
    manifest = point.pop("archiveManifest", None)
    recorded = point.pop("archiveDir", None)
    if point != snapshot:
        raise RuntimeError("restore_point_archive_requires_current_snapshot")
    source = candidate_path(args.catalog, previous)
    # Records from the previous CLI used the fixed rollback/ path.
    if manifest is not None and recorded is None:
        directory = args.catalog / "rollback"
    else:
        directory = archive_directory(args, recorded)
    destination = directory / previous
    result = {"archivedSha": previous, "archive": str(destination)}
    if not os.path.lexists(source) and os.path.lexists(destination):
        check_archive(destination, manifest)
        return {"state": "already_archived", **result}
    check_release_move(source, destination)
    require_unreferenced(args, source)
    if gate is None:
        return {"state": "planned", **result}
    if manifest is None:
        manifest = archive_manifest(source)
    else:
        check_archive(source, manifest)
    gate.compare_revision(args.catalog / "node-config.json", sha)
    release_entrypoint(args.catalog, sha)
    directory.mkdir(mode=0o700, exist_ok=True)
    archive_directory(args, str(directory))
    rollout.atomic_write(path, snapshot_bytes({**point, "archiveManifest": manifest, "archiveDir": str(directory)}), 0o600)
    gate.compare_revision(args.catalog / "node-config.json", sha)
    move_release_directory(source, destination)
    return {"state": "archived", **result}


def undo_restore_point(args: argparse.Namespace, rollout, gate) -> dict:
    sha = args.expect_live
    config = args.catalog / "node-config.json"
    gate.compare_revision(config, sha)
    release_entrypoint(args.catalog, sha)
    prior = previous_rollback_pair(args, sha)
    previous = prior["target"]
    release = candidate_path(args.catalog, previous)
    path = restore_point_path(args, sha)
    result = {"rollbackTo": previous}
    if not os.path.lexists(path):
        if not (release / "dist/index.js").is_file() or release.resolve() != release:
            raise RuntimeError("restore_point_undo_previous_release_missing")
        return {"state": "unchanged", **result}

    point = read_live_point(path, args.unit, sha)
    if point.get("previousRollback") != prior:
        raise RuntimeError("restore_point_undo_previous_snapshot_changed")
    manifest = point.get("archiveManifest")
    recorded = point.get("archiveDir")
    if recorded is not None:
        archive = archive_directory(args, recorded) / previous
    elif manifest is not None:
        archive = args.catalog / "rollback" / previous
    else:
        archive = args.catalog / "release-archive" / previous
    archived = manifest is not None and os.path.lexists(archive)
    if archived or manifest is not None:
        check_archive(archive if archived else release, manifest)
    if archived:
        check_release_move(archive, release)
    if not archived and (not (release / "dist/index.js").is_file() or release.resolve() != release):
        raise RuntimeError("restore_point_undo_previous_release_missing")

    staged = None
    if archived:
        releases = {item.name for item in release.parent.iterdir() if item.is_dir() and not item.is_symlink()}
        if not rollout.release_budget_admitted(len(releases) + 1, 0):
            if releases - {sha} != {args.staged_candidate}:
                raise RuntimeError("restore_point_undo_staged_candidate_required")
            staged = candidate_path(args.catalog, args.staged_candidate)
            require_unreferenced(args, staged)
            held = args.catalog / "trash" / f"restore-point-undo-{time.time_ns()}" / staged.name
            check_release_move(staged, held)
            result["stagedCandidate"] = staged.name

    if not args.apply:
        return {"state": "planned", **result}
    gate.compare_revision(config, sha)
    release_entrypoint(args.catalog, sha)
    if staged is not None:
        held.parent.parent.mkdir(exist_ok=True)
        move_release_directory(staged, held)
        sync_directory(held.parent.parent)
        result["stagedArchive"] = str(held)
    if archived:
        move_release_directory(archive, release)
    elif manifest is not None:
        # A retry may find the directory already restored after an interrupted rename.
        sync_directory(release.parent)
        sync_directory(archive.parent)
    # The old node and systemd snapshots are already in place. Unpublish the override last.
    gate.compare_revision(config, sha)
    if previous_rollback_pair(args, sha) != prior:
        raise RuntimeError("restore_point_undo_previous_snapshot_changed")
    path.unlink()
    sync_directory(path.parent)
    return {"state": "undone", **result}


def restore_point(args: argparse.Namespace) -> int:
    sha = args.expect_live
    if not re.fullmatch(r"[a-f0-9]{40}", sha):
        raise RuntimeError("restore_point_full_live_sha_required")
    if args.staged_candidate and (not args.undo or not re.fullmatch(r"[a-f0-9]{40}", args.staged_candidate)):
        raise RuntimeError("restore_point_staged_candidate_requires_undo_and_full_sha")
    if args.archive_dir and not args.archive_previous:
        raise RuntimeError("restore_point_archive_dir_requires_archive_previous")
    rollout = load_rollout_node()
    owner = importlib.import_module("rollout-candidate")
    result = {"state": "planned", "live": sha, "restorePoint": str(restore_point_path(args, sha))}

    def observe(gate=None):
        snapshot = live_restore_point(args, rollout, owner, sha)
        if args.archive_previous:
            result.update(archive_previous(args, snapshot, rollout, gate))
            return
        path = restore_point_path(args, sha)
        if os.path.lexists(path):
            point = read_live_point(path, args.unit, sha)
            point.pop("archiveManifest", None)
            point.pop("archiveDir", None)
            if point != snapshot:
                raise RuntimeError("restore_point_already_recorded_with_different_snapshot")
            if gate is not None:
                result["state"] = "unchanged"
            return
        release = candidate_path(args.catalog, snapshot["previousRollback"]["target"])
        if not (release / "dist/index.js").is_file() or release.resolve() != release:
            raise RuntimeError("restore_point_previous_release_missing")
        if gate is not None:
            # One publication point for both snapshots, leaving the older pair intact.
            gate.compare_revision(args.catalog / "node-config.json", sha)
            rollout.atomic_write(path, snapshot_bytes(snapshot), 0o600)
            result["state"] = "recorded"

    if args.apply or args.undo:
        gate = owned_release_gate(args)
        lock_scope = (args.catalog / ".dev-release.lock").open("a+") if args.apply else nullcontext()
        with lock_scope as lock:
            if lock is not None:
                fcntl.flock(lock.fileno(), fcntl.LOCK_EX)
            with gate:
                if args.undo:
                    result.update(undo_restore_point(args, rollout, gate))
                else:
                    gate.compare_revision(args.catalog / "node-config.json", sha)
                    observe(gate)
    else:
        observe()
    print(json.dumps(result))
    return 0


def rollback_plan(args: argparse.Namespace) -> dict[str, Any]:
    blue = config_sha(args.catalog) or current_sha(args.catalog)
    if not blue or not re.fullmatch(r"[a-f0-9]{40}", blue):
        raise RuntimeError("rollback_current_revision_unknown")
    release_dropin(args.unit)
    backup = latest_config_backup(args.catalog, blue)
    restore_point = restore_point_path(args, blue)
    if os.path.lexists(restore_point):
        point = read_live_point(restore_point, args.unit, blue)
        # A later promotion of the same SHA writes a new backup with a distinct name.
        if point["supersedesConfigBackup"] == (backup.name if backup else None):
            release_entrypoint(args.catalog, blue)
            return {"blue": blue, "rollbackTo": blue, "mode": "live-noop",
                    "restorePoint": str(restore_point), "release": str(candidate_path(args.catalog, blue)),
                    "unit": args.unit,
                    "hint": f"To reactivate the previous rollback target, run restore-point --expect-live {blue} --undo with the release proof."}
    if backup is None:
        raise RuntimeError(f"rollback_snapshot_missing:{blue[:8]}")
    document = json.loads(backup.read_text())
    target = document.get("sourceSha")
    if not isinstance(target, str) or len(target) != 40 or target == blue:
        raise RuntimeError("rollback_snapshot_invalid")
    release = candidate_path(args.catalog, target)
    if not release.is_dir():
        raise RuntimeError(f"rollback_release_missing:{target[:8]}")
    snapshot = systemd_snapshot_path(args.unit, blue)
    return {"blue": blue, "rollbackTo": target, "configBackup": str(backup), "dropinSnapshot": str(snapshot) if snapshot.is_file() else None, "release": str(release), "unit": args.unit}


def apply_rollback(args: argparse.Namespace, plan: dict[str, Any]) -> int:
    if not args.release_proof:
        raise RuntimeError("--release-proof is required for rollback")
    rollout = load_rollout_node()
    gate_module = importlib.import_module("release_gate")
    lock_path = args.catalog / ".dev-release.lock"
    lock_path.parent.mkdir(parents=True, exist_ok=True)
    with lock_path.open("a+") as lock:
        fcntl.flock(lock.fileno(), fcntl.LOCK_EX)
        if (config_sha(args.catalog) or current_sha(args.catalog)) != plan["blue"]:
            raise RuntimeError("rollback_live_revision_changed")
        gate = (owned_release_gate(args) if plan.get("mode") == "live-noop" else
                gate_module.ReleaseGate(str(args.release_proof), target={"fleetDir": str(args.catalog.resolve()), "unit": args.unit}))
        with gate:
            if rollback_plan(args) != plan:
                raise RuntimeError("rollback_plan_changed")
            if plan.get("mode") == "live-noop":
                gate.compare_revision(args.catalog / "node-config.json", plan["blue"])
                print(json.dumps({"state": "rollback_noop", **plan}))
                return 0
            gate.compare_cleanup_revision(args.catalog / "node-config.json", [plan["blue"], plan["rollbackTo"]])
            rollout.restore_install(args.catalog, args.catalog / "node-config.json", Path(plan["configBackup"]), plan["blue"], plan["rollbackTo"],
                                    release_dropin(args.unit), Path(plan["dropinSnapshot"]) if plan["dropinSnapshot"] else None,
                                    shlex.split(args.restart_cmd))
            gate.compare_revision(args.catalog / "node-config.json", plan["rollbackTo"])
    after = config_sha(args.catalog) or current_sha(args.catalog)
    if after != plan["rollbackTo"]:
        raise RuntimeError("rollback_readback_mismatch")
    args.state_dir.mkdir(parents=True, exist_ok=True)
    receipt = args.state_dir / f"rollback-{int(time.time())}.json"
    receipt.write_text(json.dumps({**plan, "result": "rollback_green", "after": after}, indent=2) + "\n")
    print(json.dumps({"state": "rollback_green", "from": plan["blue"], "to": after, "receipt": str(receipt)}))
    return 0


def status(args: argparse.Namespace) -> int:
    blue = config_sha(args.catalog) or current_sha(args.catalog)
    rollback_target = None
    rollback_info: dict[str, Any] | None = None
    if blue:
        try:
            rollback_info = rollback_plan(args)
            rollback_target = rollback_info["rollbackTo"]
        except (OSError, ValueError, RuntimeError):
            rollback_info = None
    requested_green = getattr(args, "sha", None)
    green = requested_green if requested_green and requested_green not in {blue, rollback_target} and candidate_path(args.catalog, requested_green).is_dir() else None
    if green is None and (args.catalog / "releases").is_dir():
        staged = [path for path in (args.catalog / "releases").glob("*") if path.is_dir() and path.name not in {blue, rollback_target}]
        if staged:
            green = sorted(staged, key=lambda path: path.stat().st_mtime_ns, reverse=True)[0].name
    result: dict[str, Any] = {"blue": {"sha": blue, "release": str(candidate_path(args.catalog, blue)) if blue else None},
                              "green": {"sha": green, "release": str(candidate_path(args.catalog, green)) if green else None},
                              "unit": args.unit, "port": args.port}
    if blue:
        if rollback_info is not None:
            result["rollback"] = rollback_info
        else:
            result["rollback"] = {"state": "unavailable", "reason": "rollback_snapshot_missing_or_invalid"}
    print(json.dumps(result, ensure_ascii=False))
    return 0


def parser() -> argparse.ArgumentParser:
    root = argparse.ArgumentParser(description=__doc__)
    root.add_argument("--catalog", type=Path, default=DEFAULT_CATALOG)
    root.add_argument("--state-dir", type=Path, default=DEFAULT_STATE)
    root.add_argument("--unit", default="agent-herder.service")
    root.add_argument("--port", type=int, default=18787)
    root.add_argument("--restart-cmd", default="systemctl --user restart agent-herder.service")
    root.add_argument("--release-proof", type=Path)
    root.add_argument("--codex-bin", default="")
    root.add_argument("--opencode-bin", default="")
    root.add_argument("--apply", action="store_true")
    sub = root.add_subparsers(dest="action", required=True)
    sub.add_parser("status")
    build = sub.add_parser("build"); build.add_argument("--sha"); build.add_argument("--skip-build", action="store_true")
    green = sub.add_parser("green"); green.add_argument("--sha", required=True); green.add_argument("--apply", action="store_true", default=argparse.SUPPRESS)
    promote = sub.add_parser("promote"); promote.add_argument("--sha", required=True); promote.add_argument("--apply", action="store_true", default=argparse.SUPPRESS)
    rollback = sub.add_parser("rollback"); rollback.add_argument("--apply", action="store_true", default=argparse.SUPPRESS)
    restore = sub.add_parser("restore-point", help="record the healthy installed release as the pre-promote baseline")
    restore.add_argument("--expect-live", required=True, help="expected full SHA of the live release")
    operation = restore.add_mutually_exclusive_group()
    operation.add_argument("--archive-previous", metavar="SHA", help="archive the superseded target after recording the restore point")
    operation.add_argument("--undo", action="store_true", help="restore the archived target and reactivate the previous rollback pair")
    restore.add_argument("--archive-dir", type=Path, help="private archive directory on the same filesystem as releases/")
    restore.add_argument("--staged-candidate", metavar="SHA", help="with --undo, keep this staged release in trash/ if its slot is needed")
    restore.add_argument("--apply", action="store_true", default=argparse.SUPPRESS)
    stop = sub.add_parser("stop"); stop.add_argument("--apply", action="store_true", default=argparse.SUPPRESS)
    return root


def main(argv: list[str] | None = None) -> int:
    args = parser().parse_args(argv)
    args.catalog = args.catalog.expanduser().resolve(); args.state_dir = args.state_dir.expanduser().resolve()
    if args.action == "status": return status(args)
    if args.action == "build": return run_command(build_command(args, full_sha(ROOT, args.sha)), "build", args.state_dir, True)
    if args.action == "green":
        if not candidate_path(args.catalog, args.sha).is_dir(): raise SystemExit(f"green candidate missing: {candidate_path(args.catalog, args.sha)}")
        return run_command(green_command(args, args.sha), "green", args.state_dir, args.apply)
    if args.action == "promote":
        previous = config_sha(args.catalog) or current_sha(args.catalog)
        if not previous: raise SystemExit("blue current release is unknown")
        if not args.apply:
            print(json.dumps({"state": "planned", "blue": previous, "green": args.sha, "command": promote_command(args, args.sha, previous)})); return 0
        green_result = run_command(green_command(args, args.sha), "green", args.state_dir, True)
        return green_result or run_command(promote_command(args, args.sha, previous), "promote", args.state_dir, True)
    if args.action == "rollback":
        plan = rollback_plan(args)
        if not args.apply: print(json.dumps({"state": "planned", **plan}, ensure_ascii=False)); return 0
        return apply_rollback(args, plan)
    if args.action == "restore-point": return restore_point(args)
    if args.action == "stop": return run_command(["systemctl", "--user", "stop", args.unit], "stop", args.state_dir, args.apply)
    raise SystemExit("unknown action")


if __name__ == "__main__":
    try: raise SystemExit(main())
    except (OSError, ValueError, RuntimeError, json.JSONDecodeError) as error:
        print(json.dumps({"state": "failed", "error": str(error)})); raise SystemExit(1)
