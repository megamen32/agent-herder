#!/usr/bin/env python3
"""Short guarded development release loop for Agent Herder.

Blue is the installed release. Green is a staged release after the candidate
gate passes. This wrapper composes the existing guarded scripts and never
writes current or a systemd drop-in directly.
"""

from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import runpy
import subprocess
import sys
import time
from typing import Any

ROOT = Path(__file__).resolve().parents[2]
RUST_BUILD = ROOT / "deploy/fleet/build-rust-http.py"
RUST_CHECK = ROOT / "deploy/fleet/check-rust-http.py"
RUST_ROLLOUT = ROOT / "deploy/fleet/rollout-rust-http.py"
DEFAULT_CATALOG = Path(os.environ.get("AGENT_HERDER_DEV_FLEET_DIR", str(Path.home() / "agents-projects/.fleet-candidate"))).expanduser()
DEFAULT_STATE = Path(os.environ.get("AGENT_HERDER_DEV_RELEASE_STATE", str(Path.home() / ".local/state/agent-herder/dev-releases"))).expanduser()
DEFAULT_OWNER_PROFILES = [
    Path.home() / "herder-artifacts/installed-v1/herder-owner-home/authority/profile-process-leases-native-3b1169868914-d16539f44e0e9f35af4f.json",
    Path.home() / "herder-artifacts/ci-runs/resume-browser-20261110-01a1c551/zcode-install13/herder-owner-home/authority/profile-process-leases-dbfdf4cdac41-eecbbdaaca3f87bf34c8.json",
    Path.home() / "herder-artifacts/ci-runs/resume-browser-20261110-01a1c551/browser-profile-stage/herder-owner-home/authority/profile-browser-diagnostic-a7fbc548-chatgpt.json",
]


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
    if not args.rust_binary:
        raise RuntimeError("--rust-binary is required for rust-http build")
    command = [sys.executable, str(RUST_BUILD), "--binary", str(args.rust_binary),
               "--catalog", str(args.catalog), "--source-sha", sha, "--port", str(args.port)]
    process_inputs = (getattr(args, "process_worker", None), getattr(args, "process_config", None),
                      getattr(args, "process_source_sha", None))
    if any(value is not None for value in process_inputs):
        for flag, value in zip(("--process-worker", "--process-config", "--process-source-sha"), process_inputs):
            if value is not None:
                command.extend((flag, str(value)))
        for profile in args.owner_profiles:
            command.extend(("--trusted-owner-profile", str(profile)))
    return command


def green_command(args: argparse.Namespace, sha: str) -> list[str]:
    return [sys.executable, str(RUST_CHECK), str(candidate_path(args.catalog, sha))]


def promote_command(args: argparse.Namespace, sha: str, previous: str) -> list[str]:
    public_origin_args = ["--public-origin", args.public_origin] if args.public_origin else []
    auth_config_args = ["--auth-config", str(args.auth_config)] if args.auth_config else []
    web_root_args = ["--web-root", str(args.web_root)] if getattr(args, "web_root", None) else []
    command = [sys.executable, str(RUST_ROLLOUT), "--resource", args.resource,
            "--fleet-dir", str(args.catalog), "--unit", args.unit, "--sha", sha,
            "--previous-sha", previous, "--port", str(args.port),
            "--lease-client", str(args.lease_client),
            "--lease-client-sha", args.lease_client_sha,
            "--lease-client-sha256", args.lease_client_sha256,
            *public_origin_args, *auth_config_args, *web_root_args,
            "--restart-cmd", args.restart_cmd,
            *sum((["--trusted-owner-profile", str(profile)] for profile in (args.owner_profiles or DEFAULT_OWNER_PROFILES)), []),
            "--apply"]
    return command


def rollback_plan(args: argparse.Namespace) -> dict[str, Any]:
    blue = config_sha(args.catalog) or current_sha(args.catalog)
    if not blue or len(blue) != 40:
        raise RuntimeError("rollback_current_revision_unknown")
    receipt_path = args.catalog / "ci-receipts" / f"{blue}.rust.json"
    if not receipt_path.is_file():
        raise RuntimeError("rust_rollout_receipt_missing")
    receipt = json.loads(receipt_path.read_text())
    if receipt.get("state") != "completed" or receipt.get("sha") != blue:
        raise RuntimeError("rust_rollout_receipt_invalid")
    backup = Path(receipt["backup"]) / "node-config.json"
    document = json.loads(backup.read_text())
    target = document.get("sourceSha")
    if (document.get("runtime") != "rust-http" or not isinstance(target, str)
            or len(target) != 40 or target == blue or any(c not in "0123456789abcdef" for c in target)
            or backup.parent != args.catalog / "rollback" / f"{target}-before-{blue[:8]}"):
        raise RuntimeError("rollback_snapshot_invalid")
    release = candidate_path(args.catalog, target)
    if not release.is_dir():
        raise RuntimeError(f"rollback_release_missing:{target[:8]}")
    return {"blue": blue, "rollbackTo": target, "configBackup": str(backup), "release": str(release), "unit": args.unit}


def apply_rollback(args: argparse.Namespace, plan: dict[str, Any]) -> int:
    command = [*promote_command(args, plan["rollbackTo"], plan["blue"]), "--rollback"]
    return run_command(command, "rollback", args.state_dir, True)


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
    result: dict[str, Any] = {"runtime": args.runtime,
                              "blue": {"sha": blue, "release": str(candidate_path(args.catalog, blue)) if blue else None},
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
    root.add_argument("--runtime", choices=("rust-http",), default="rust-http")
    root.add_argument("--rust-binary", type=Path)
    root.add_argument("--process-worker", type=Path)
    root.add_argument("--process-config", type=Path)
    root.add_argument("--process-source-sha")
    root.add_argument("--state-dir", type=Path, default=DEFAULT_STATE)
    root.add_argument("--unit", default="agent-herder.service")
    root.add_argument("--port", type=int, default=18787)
    root.add_argument("--public-origin")
    root.add_argument("--auth-config", type=Path)
    root.add_argument("--web-root", type=Path)
    root.add_argument("--restart-cmd", default="systemctl --user restart agent-herder.service")
    root.add_argument("--resource", default="agent-herder.service")
    root.add_argument("--lease-client", type=Path)
    root.add_argument("--lease-client-sha")
    root.add_argument("--lease-client-sha256")
    root.add_argument("--codex-bin", default="")
    root.add_argument("--opencode-bin", default="")
    root.add_argument("--apply", action="store_true")
    root.add_argument("--skip-zcode", action="store_true")
    root.add_argument("--trusted-owner-profile", dest="owner_profiles", action="append", default=[])
    sub = root.add_subparsers(dest="action", required=True)
    sub.add_parser("status")
    smoke = sub.add_parser("public-mcp-smoke", help="Read-only HTTPS smoke; never uses live credentials")
    smoke.add_argument("--sha", required=True, help="Installed source SHA")
    smoke.add_argument("--run-id", required=True, help="Unique label for the smoke receipt and request IDs")
    smoke.add_argument("--public-ip", required=True, help="Current public DNS answer for agent.bezrabotnyi.com")
    build = sub.add_parser("build"); build.add_argument("--sha"); build.add_argument("--skip-build", action="store_true")
    green = sub.add_parser("green"); green.add_argument("--sha", required=True); green.add_argument("--apply", action="store_true", default=argparse.SUPPRESS)
    promote = sub.add_parser("promote"); promote.add_argument("--sha", required=True); promote.add_argument("--apply", action="store_true", default=argparse.SUPPRESS)
    rollback = sub.add_parser("rollback"); rollback.add_argument("--apply", action="store_true", default=argparse.SUPPRESS)
    stop = sub.add_parser("stop"); stop.add_argument("--apply", action="store_true", default=argparse.SUPPRESS)
    return root


def main(argv: list[str] | None = None) -> int:
    args = parser().parse_args(argv)
    args.catalog = args.catalog.expanduser().resolve(); args.state_dir = args.state_dir.expanduser().resolve()
    if args.action == "status": return status(args)
    if args.action in {"promote", "rollback"} and not all((args.lease_client, args.lease_client_sha, args.lease_client_sha256)):
        raise RuntimeError("lease_client_required")
    if args.action == "public-mcp-smoke":
        return runpy.run_path(str(Path(__file__).with_name("public-mcp-smoke.py")))["main"](args)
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
    if args.action == "stop": return run_command(["systemctl", "--user", "stop", args.unit], "stop", args.state_dir, args.apply)
    raise SystemExit("unknown action")


if __name__ == "__main__":
    try: raise SystemExit(main())
    except (OSError, ValueError, RuntimeError, json.JSONDecodeError) as error:
        print(json.dumps({"state": "failed", "error": str(error)})); raise SystemExit(1)
