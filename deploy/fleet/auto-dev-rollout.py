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


def run(command: list[str], sha: str, require_revision: bool = True) -> dict[str, Any]:
    if require_revision and not any(part == "{sha}" for part in command):
        raise ValueError("dev_rollout_command_missing_revision_placeholder")
    result = subprocess.run([sha if part == "{sha}" else part for part in command],
                            text=True, capture_output=True, check=False)
    return {"returncode": result.returncode, "stdout": result.stdout[-4000:], "stderr": result.stderr[-4000:]}


def rollout(config: Path, sha: str, receipt_dir: Path) -> int:
    document = json.loads(config.read_text())
    targets = document.get("targets")
    if not isinstance(targets, list) or not targets:
        raise ValueError("dev_rollout_targets_missing")
    if not isinstance(sha, str) or len(sha) != 40 or any(char not in "0123456789abcdef" for char in sha):
        raise ValueError("dev_rollout_revision_invalid")
    batch = {"revision": sha, "startedAt": int(time.time()), "state": "running", "targets": []}
    receipt = receipt_dir / f"{sha}.json"
    atomic_json(receipt, batch)
    failed = False
    for target in targets:
        if not isinstance(target, dict) or not isinstance(target.get("name"), str):
            raise ValueError("dev_rollout_target_invalid")
        promote, rollback, verify = target.get("promote"), target.get("rollback"), target.get("verify")
        if not all(isinstance(command, list) and command and all(isinstance(part, str) for part in command)
                   for command in (promote, rollback, verify)):
            raise ValueError("dev_rollout_target_commands_invalid")
        entry: dict[str, Any] = {"name": target["name"], "state": "promoting"}
        batch["targets"].append(entry)
        entry["promote"] = run(promote, sha)
        if entry["promote"]["returncode"] == 0:
            entry["verify"] = run(verify, sha)
        observed = None
        if entry.get("verify", {}).get("returncode") == 0:
            try:
                observed = json.loads(entry["verify"]["stdout"].strip().splitlines()[-1]).get("revision")
            except (IndexError, AttributeError, json.JSONDecodeError):
                observed = None
        if observed == sha:
            entry["state"] = "completed"
            entry["runningRevision"] = observed
        else:
            failed = True
            entry["state"] = "failed"
            entry["rollback"] = run(rollback, sha, require_revision=False)
            entry["rollbackState"] = "completed" if entry["rollback"]["returncode"] == 0 else "failed"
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
