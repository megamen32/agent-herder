#!/usr/bin/env python3
"""Apply one green main revision to every configured dev target.

The target file is private and contains the existing release command and the
read-only live-revision probe for each target. A failed target is rolled back
by its own existing rollback command; other targets and the batch receipt stay
intact.
"""
from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import subprocess
import tempfile
import time
from typing import Any


def atomic_json(path: Path, value: Any) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile("w", dir=path.parent, prefix=f".{path.name}.", delete=False) as handle:
        os.chmod(handle.name, 0o600)
        json.dump(value, handle, indent=2, sort_keys=True)
        handle.write("\n")
        handle.flush()
        os.fsync(handle.fileno())
        temporary = handle.name
    os.replace(temporary, path)


def valid_revision(value: Any) -> bool:
    return isinstance(value, str) and len(value) == 40 and all(
        char in "0123456789abcdef" for char in value
    )


def observed_revision(result: dict[str, Any]) -> str | None:
    if result.get("returncode") != 0:
        return None
    try:
        revision = json.loads(result["stdout"].strip().splitlines()[-1]).get("revision")
    except (KeyError, IndexError, AttributeError, json.JSONDecodeError):
        return None
    return revision if valid_revision(revision) else None


def recovery_action(previous: str, candidate: str, observed: str | None) -> str:
    """Never use a stale rollback receipt against an unowned revision."""
    if observed == previous:
        return "verify_previous"
    if observed == candidate:
        return "rollback"
    return "not_attempted"


def validate_targets(document: Any) -> list[dict[str, Any]]:
    targets = document.get("targets") if isinstance(document, dict) else None
    if not isinstance(targets, list) or not targets:
        raise ValueError("dev_rollout_targets_missing")
    names = set()
    for target in targets:
        if not isinstance(target, dict) or not isinstance(target.get("name"), str) or not target["name"]:
            raise ValueError("dev_rollout_target_invalid")
        if target["name"] in names:
            raise ValueError("dev_rollout_target_duplicate")
        names.add(target["name"])
        for key in ("observe", "promote", "rollback", "verify"):
            command = target.get(key)
            if not isinstance(command, list) or not command or not all(isinstance(part, str) for part in command):
                raise ValueError(f"dev_rollout_target_{key}_command_missing_or_invalid")
            if key == "observe" and "{sha}" in command:
                raise ValueError("dev_rollout_observe_must_read_current_revision")
            if key in ("promote", "verify", "rollback") and "{sha}" not in command:
                raise ValueError(f"dev_rollout_{key}_command_missing_revision_placeholder")
    return targets


def run(command: list[str], sha: str, require_revision: bool = True) -> dict[str, Any]:
    if require_revision and "{sha}" not in command:
        raise ValueError("dev_rollout_command_missing_revision_placeholder")
    try:
        result = subprocess.run([sha if part == "{sha}" else part for part in command],
                                text=True, capture_output=True, check=False)
    except OSError:
        # A missing executable is a failure of this target, not a reason to
        # abandon the other targets. Do not copy its argv or error text.
        return {"returncode": None, "stdout": "", "stderr": "",
                "error": "dev_rollout_command_unavailable"}
    return {"returncode": result.returncode, "stdout": result.stdout[-4000:], "stderr": result.stderr[-4000:]}


def probe(command: list[str], sha: str, *, require_revision: bool = True) -> dict[str, Any]:
    result = run(command, sha, require_revision=require_revision)
    # These probes are read-only; persist only the revision evidence, not
    # their raw stdout (which may contain private user-path diagnostics).
    return {"returncode": result["returncode"], "revision": observed_revision(result)}


def rollout(config: Path, sha: str, receipt_dir: Path) -> int:
    # Validate the entire configuration before any promotion. In particular,
    # an old target file without the read-only observer is unsafe, not a
    # reason to guess the old revision or invoke its current rollback receipt.
    targets = validate_targets(json.loads(config.read_text()))
    if not valid_revision(sha):
        raise ValueError("dev_rollout_revision_invalid")
    batch = {"revision": sha, "startedAt": int(time.time()), "state": "running", "targets": []}
    receipt = receipt_dir / f"{sha}.json"
    atomic_json(receipt, batch)
    failed = False
    for target in targets:
        promote, rollback, verify, observe = (target[key] for key in ("promote", "rollback", "verify", "observe"))
        entry: dict[str, Any] = {"name": target["name"], "state": "observing"}
        batch["targets"].append(entry)
        entry["previousObserve"] = probe(observe, sha, require_revision=False)
        previous = entry["previousObserve"]["revision"]
        if previous is not None:
            entry["previousRevision"] = previous
            entry["previousVerify"] = probe(verify, previous)
        if previous is None or entry.get("previousVerify", {}).get("revision") != previous:
            failed = True
            entry.update(state="failed", reason="previous_revision_unverified",
                         rollbackState="not_attempted")
            atomic_json(receipt, batch)
            continue

        entry["state"] = "promoting"
        # Save the verified prior revision before allowing the target to change.
        atomic_json(receipt, batch)
        entry["promote"] = run(promote, sha)
        if entry["promote"]["returncode"] == 0:
            entry["verify"] = run(verify, sha)
        if observed_revision(entry.get("verify", {})) == sha:
            entry.update(state="completed", runningRevision=sha)
        else:
            failed = True
            entry["state"] = "failed"
            entry["failedObserve"] = probe(observe, sha, require_revision=False)
            observed = entry["failedObserve"]["revision"]
            action = recovery_action(previous, sha, observed)
            if action == "verify_previous":
                # A failed preflight or an inner automatic rollback can
                # leave the old release running; do not roll it back again.
                entry["rollbackVerify"] = probe(verify, previous)
                if entry["rollbackVerify"]["revision"] == previous:
                    entry.update(rollbackState="not_needed", runningRevision=previous)
                else:
                    entry.update(rollbackState="failed", rollbackReason="previous_unverified")
            elif action == "rollback":
                # Only this candidate is ours to return. Retain the failed
                # attempt before invoking the target's existing rollback.
                entry["rollbackState"] = "restoring"
                atomic_json(receipt, batch)
                entry["rollback"] = run(rollback, sha)
                entry["rollbackObserve"] = probe(observe, sha, require_revision=False)
                if entry["rollbackObserve"]["revision"] == previous:
                    entry["rollbackVerify"] = probe(verify, previous)
                if (entry["rollback"]["returncode"] == 0
                        and entry.get("rollbackVerify", {}).get("revision") == previous):
                    entry.update(rollbackState="completed", runningRevision=previous)
                else:
                    entry.update(rollbackState="failed", rollbackReason="restore_unverified")
            else:
                entry.update(rollbackState="not_attempted",
                             rollbackReason="running_revision_unknown" if observed is None
                             else "unexpected_running_revision")
        atomic_json(receipt, batch)
    batch["state"] = "failed" if failed else "completed"
    batch["finishedAt"] = int(time.time())
    atomic_json(receipt, batch)
    print(json.dumps({"state": batch["state"], "revision": sha, "receipt": str(receipt),
                      "targets": [{"name": item["name"], "state": item["state"]} for item in batch["targets"]]}))
    return 1 if failed else 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--config", type=Path, default=Path(os.environ.get("AGENT_HERDER_DEV_ROLLOUT_CONFIG", "")))
    parser.add_argument("--sha", required=True)
    parser.add_argument("--receipt-dir", type=Path, default=Path(os.environ.get("AGENT_HERDER_DEV_ROLLOUT_RECEIPTS", "receipts/dev-rollouts")))
    args = parser.parse_args(argv)
    if not args.config or not args.config.is_file():
        raise SystemExit("dev rollout config is missing")
    return rollout(args.config, args.sha, args.receipt_dir)


if __name__ == "__main__":
    raise SystemExit(main())
