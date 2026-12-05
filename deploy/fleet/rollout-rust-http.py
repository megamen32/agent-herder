#!/usr/bin/env python3
"""Guarded promotion and rollback-aware installation of a Rust Herder runtime."""

from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path
import os
import shlex
import shutil
import subprocess
import time

ROOT = Path(__file__).resolve().parents[2]
import sys
sys.path.insert(0, str(ROOT / "deploy/fleet"))
from release_gate import ReleaseGate

DEFAULT_OWNER_PROFILES = [
    Path.home() / "herder-artifacts/installed-v1/herder-owner-home/authority/profile-process-leases-native-3b1169868914-d16539f44e0e9f35af4f.json",
    Path.home() / "herder-artifacts/ci-runs/resume-browser-20261110-01a1c551/zcode-install13/herder-owner-home/authority/profile-process-leases-dbfdf4cdac41-eecbbdaaca3f87bf34c8.json",
    Path.home() / "herder-artifacts/ci-runs/resume-browser-20261110-01a1c551/browser-profile-stage/herder-owner-home/authority/profile-browser-diagnostic-a7fbc548-chatgpt.json",
]


def digest(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def paths(catalog: Path, unit: str) -> dict[str, Path]:
    dropin = Path.home() / ".config/systemd/user" / f"{unit}.d/zzzz-rust-runtime.conf"
    return {
        "catalog": catalog,
        "config": catalog / "node-config.json",
        "current": catalog / "current",
        "dropin": dropin,
    }


def candidate(catalog: Path, sha: str) -> tuple[Path, dict[str, object]]:
    release = (catalog / "releases" / sha).resolve(strict=True)
    manifest = json.loads((release / "rust-runtime.json").read_text())
    binary = release / "herder-http"
    if manifest.get("runtime") != "rust-http" or digest(binary) != manifest.get("binary_sha256"):
        raise ValueError("rust_candidate_invalid")
    return release, manifest


def read_config(path: Path, expected: str) -> dict[str, object]:
    value = json.loads(path.read_text())
    if value.get("sourceSha") != expected:
        raise ValueError("current_release_changed")
    return value


def write_atomic(path: Path, value: bytes, mode: int = 0o600) -> None:
    temporary = path.with_name(f".{path.name}.rust-rollout-{os.getpid()}")
    temporary.write_bytes(value)
    temporary.chmod(mode)
    os.replace(temporary, path)


def process_binary(pid: str) -> str:
    return str(Path(f"/proc/{pid}/exe").resolve())


def render_service_command(
    binary: Path,
    port: int,
    profiles: list[Path],
    web_root: Path,
    public_origin: str,
) -> bytes:
    return (
        "[Service]\n"
        "ExecStartPre=\n"
        "ExecStart=\n"
        f"ExecStart={binary} --listen 127.0.0.1:{port} "
        + " ".join(f"--trusted-owner-profile {profile}" for profile in profiles)
        + f" --web-root {web_root} --public-origin {public_origin}\n"
    ).encode()


def apply(args: argparse.Namespace) -> dict[str, object]:
    catalog = args.fleet_dir.expanduser().resolve(strict=True)
    current = json.loads((catalog / "node-config.json").read_text()).get("sourceSha")
    if current != args.previous_sha:
        raise ValueError("current_release_changed")
    release, manifest = candidate(catalog, args.sha)
    state = paths(catalog, args.unit)
    state["dropin"].parent.mkdir(parents=True, exist_ok=True)
    old_config = state["config"].read_bytes()
    old_dropin = state["dropin"].read_bytes() if state["dropin"].exists() else None
    old_link = os.readlink(state["current"]) if state["current"].is_symlink() else None
    backup = catalog / "rollback" / f"{args.previous_sha}-before-{args.sha[:8]}"
    backup.mkdir(parents=True, exist_ok=True)
    (backup / "node-config.json").write_bytes(old_config)
    if old_dropin is not None:
        (backup / "zzzz-rust-runtime.conf").write_bytes(old_dropin)
    if old_link is not None:
        (backup / "current-target").write_text(old_link + "\n")
    profiles = args.owner_profiles or DEFAULT_OWNER_PROFILES
    public_origin = args.public_origin or f"http://127.0.0.1:{args.port}"
    command = render_service_command(
        release / "herder-http", args.port, profiles, args.web_root, public_origin
    )
    new_config = {
        "sourceSha": args.sha,
        "runtime": "rust-http",
        "binary": str(release / "herder-http"),
        "binarySha256": manifest["binary_sha256"],
        "unit": args.unit,
        "port": args.port,
    }
    try:
        write_atomic(state["dropin"], command, 0o600)
        write_atomic(state["config"], (json.dumps(new_config, sort_keys=True) + "\n").encode())
        temporary_link = catalog / f".current-rust-{os.getpid()}"
        temporary_link.symlink_to(release)
        os.replace(temporary_link, state["current"])
        subprocess.run(["systemctl", "--user", "daemon-reload"], check=True)
        subprocess.run(shlex.split(args.restart_cmd), check=True)
        deadline = time.monotonic() + 30
        while time.monotonic() < deadline:
            active = subprocess.run(["systemctl", "--user", "show", args.unit, "-p", "ActiveState", "--value"], capture_output=True, text=True, check=False)
            pid = subprocess.run(["systemctl", "--user", "show", args.unit, "-p", "MainPID", "--value"], capture_output=True, text=True, check=False).stdout.strip()
            if active.stdout.strip() == "active" and pid and process_binary(pid) == str((release / "herder-http").resolve()):
                result = {"state": "completed", "runtime": "rust-http", "sha": args.sha, "pid": int(pid), "binary_sha256": manifest["binary_sha256"], "backup": str(backup)}
                (catalog / "ci-receipts").mkdir(exist_ok=True)
                (catalog / "ci-receipts" / f"{args.sha}.rust.json").write_text(json.dumps(result, indent=2, sort_keys=True) + "\n")
                return result
            time.sleep(.5)
        raise ValueError("rust_runtime_readback_timeout")
    except Exception:
        if old_dropin is None:
            state["dropin"].unlink(missing_ok=True)
        else:
            write_atomic(state["dropin"], old_dropin, 0o600)
        write_atomic(state["config"], old_config)
        if old_link is not None:
            temporary_link = catalog / f".current-rollback-{os.getpid()}"
            temporary_link.symlink_to(old_link)
            os.replace(temporary_link, state["current"])
        subprocess.run(["systemctl", "--user", "daemon-reload"], check=False)
        subprocess.run(shlex.split(args.restart_cmd), check=False)
        raise


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--release-proof", type=Path, required=True)
    parser.add_argument("--fleet-dir", type=Path, required=True)
    parser.add_argument("--unit", default="agent-herder.service")
    parser.add_argument("--sha", required=True)
    parser.add_argument("--previous-sha", required=True)
    parser.add_argument("--port", type=int, default=18787)
    parser.add_argument("--public-origin")
    parser.add_argument("--restart-cmd", default="systemctl --user restart agent-herder.service")
    parser.add_argument("--trusted-owner-profile", dest="owner_profiles", action="append")
    parser.add_argument("--web-root", type=Path, default=ROOT / "dist/web-static")
    parser.add_argument("--apply", action="store_true")
    args = parser.parse_args()
    if not args.apply:
        print(json.dumps({"state": "planned", "runtime": "rust-http", "sha": args.sha, "previous_sha": args.previous_sha}))
        return 0
    target = {"fleetDir": str(args.fleet_dir.expanduser().resolve()), "unit": args.unit}
    with ReleaseGate(str(args.release_proof), target=target):
        print(json.dumps(apply(args), sort_keys=True))
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except (OSError, ValueError, RuntimeError, json.JSONDecodeError) as error:
        print(json.dumps({"state": "failed", "error": str(error)}))
        raise SystemExit(1)
