#!/usr/bin/env python3
"""Guarded promotion and rollback-aware installation of a Rust Herder runtime."""

from __future__ import annotations

import argparse
from collections.abc import Callable
import hashlib
import http.client
import json
from pathlib import Path
import os
import shlex
import re
import runpy
import subprocess
import time
from urllib.parse import urlsplit

ROOT = Path(__file__).resolve().parents[2]
import sys
sys.path.insert(0, str(ROOT / "deploy/fleet"))
from resource_lease import ResourceLease
import main_guard
import http_process_pair as pair
CHECK = runpy.run_path(str(Path(__file__).with_name("check-rust-http.py")))

DEFAULT_PUBLIC_ORIGIN = "https://agent.bezrabotnyi.com"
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
    if not re.fullmatch(r"[a-f0-9]{40}", sha):
        raise ValueError("rust_candidate_revision_invalid")
    release = (catalog / "releases" / sha).resolve(strict=True)
    manifest = json.loads((release / "rust-runtime.json").read_text())
    binary = release / "herder-http"
    if (manifest.get("runtime") != "rust-http" or manifest.get("source_sha") != sha
            or digest(binary) != manifest.get("binary_sha256")):
        raise ValueError("rust_candidate_invalid")
    if manifest.get("catalog", "legacy") not in ("legacy", "flat"):
        raise ValueError("rust_candidate_catalog_invalid")
    CHECK["check_process_runtime"](manifest, release)
    return release, manifest


def write_atomic(path: Path, value: bytes, mode: int = 0o600) -> None:
    temporary = path.with_name(f".{path.name}.rust-rollout-{os.getpid()}")
    temporary.write_bytes(value)
    temporary.chmod(mode)
    os.replace(temporary, path)


def process_binary(pid: str) -> str:
    return str(Path(f"/proc/{pid}/exe").resolve())


def process_digest(pid: int) -> str:
    return digest(Path(f"/proc/{pid}/exe"))


def render_service_command(
    binary: Path,
    port: int,
    profiles: list[Path],
    web_root: Path,
    public_origin: str,
    auth_config: Path | None = None,
    process_runtime: dict | None = None,
) -> bytes:
    return (
        "[Service]\n"
        "ExecStartPre=\n"
        "ExecStart=\n"
        f"ExecStart={pair.command_prefix(process_runtime)}{binary} --listen 127.0.0.1:{port} "
        + " ".join(f"--trusted-owner-profile {profile}" for profile in profiles)
        # An explicit auth file keeps the built-in OAuth door from switching itself on.
        + (f" --auth-config {auth_config}" if auth_config is not None else "")
        + f" --web-root {web_root} --public-origin {public_origin}\n"
    ).encode()


def launch_endpoint(command: bytes, binary: Path, process_runtime: dict | None = None) -> tuple[int, str]:
    # Only restore the exact drop-in shape emitted by this coordinator.
    launch = pair.parse_launch(command, str(binary))
    pair.validate_launch_selection(process_runtime, launch)
    return launch["port"], canonical_origin(launch["public_origin"])


def process_config_selection(pid: int) -> str | None:
    # Read only this typed selection; never serialize the rest of the environment.
    with Path(f"/proc/{pid}/environ").open("rb") as stream:
        raw = stream.read(1024 * 1024 + 1)
    pair.require(len(raw) <= 1024 * 1024, "process_environment_incomplete")
    values = [entry.split(b"=", 1)[1] for entry in raw.split(b"\0")
              if entry.startswith(b"HERDER_PROCESS_CONFIG=")]
    pair.require(len(values) <= 1, "duplicate_process_selection")
    return values[0].decode() if values else None


def verify_process_selection(manifest: dict, release: Path, generation: tuple[int, str]) -> dict | None:
    runtime = pair.manifest_pair(manifest, str(release))
    expected = runtime["config"] if runtime is not None else None
    pair.require(process_config_selection(generation[0]) == expected, "live_selection_mismatch")
    pair.require(process_digest(generation[0]) == manifest["binary_sha256"], "live_binary_changed")
    return CHECK["check_process_runtime"](manifest, release)


def workflow_stores(command: bytes, binary: Path) -> list[Path]:
    launch_endpoint(command, binary)
    stores = []
    for profile in re.findall(r" --trusted-owner-profile ([^\s]+)", command.decode()):
        database = Path(json.loads(Path(profile).read_text())["database"])
        if not database.is_absolute():
            raise ValueError("workflow_store_rollback_database_invalid")
        stores.append(database.with_suffix(".workflows.json"))
    return stores


def legacy_workflow_store(environment: bytes, cwd: Path) -> Path:
    """Use the TypeScript store selection rule on an observed process snapshot."""
    if len(environment) > 1024 * 1024 or not cwd.is_absolute():
        raise ValueError("legacy_workflow_store_unverifiable")
    prefix = b"AGENT_HERDER_WORKFLOW_STATE="
    values = [entry[len(prefix):] for entry in environment.split(b"\0")
              if entry.startswith(prefix)]
    if len(values) > 1:
        raise ValueError("legacy_workflow_store_unverifiable")
    root = Path(os.fsdecode(values[0])) if values and values[0] else Path(".herder-workflows")
    if not root.is_absolute():
        root = cwd / root
    return Path(os.path.normpath(root / "workflows.json"))


def legacy_generation(status: dict[str, str]) -> tuple[int, str] | None:
    pid, invocation = status.get("MainPID", ""), status.get("InvocationID", "")
    if (status.get("LoadState") == "loaded" and status.get("ActiveState") == "active"
            and pid.isdecimal() and int(pid) > 0 and invocation):
        return int(pid), invocation
    return None


def legacy_workflow_stores(unit: str, proc: Path = Path("/proc")) -> tuple[list[Path], tuple[int, str]]:
    before = legacy_generation(unit_status(unit))
    if before is None:
        raise ValueError("legacy_workflow_store_unverifiable")
    process = proc / str(before[0])
    with (process / "environ").open("rb") as stream:
        environment = stream.read(1024 * 1024 + 1)
    store = legacy_workflow_store(environment, (process / "cwd").readlink())
    # Keep the previous runtime's selected path, including a possible alias.
    # A missing file is valid; a different process generation is not evidence.
    if legacy_generation(unit_status(unit)) != before:
        raise ValueError("legacy_workflow_store_unverifiable")
    return [store], before


def check_rollback_workflows(stores: list[Path], binary: Path | None) -> None:
    for store in stores:
        try:
            value = json.loads(store.read_bytes())
        except FileNotFoundError:
            continue
        if isinstance(value, list) and all(
            isinstance(row, dict) and row.keys() == {"name", "source", "updatedAt"}
            and all(isinstance(field, str) for field in row.values()) for row in value
        ):
            continue
        if (binary is not None and isinstance(value, dict) and value.keys() == {"workflows"}
                and isinstance(value["workflows"], list)
                and all(isinstance(row, dict) and {"name", "source"} <= row.keys()
                        and row.keys() <= {"name", "source", "triggers", "builtin"}
                        for row in value["workflows"])):
            continue
        if binary is None or subprocess.run(
            [str(binary), "--check-workflow-store", str(store)],
            capture_output=True, timeout=10, check=False,
        ).returncode:
            raise ValueError("workflow_store_rollback_incompatible")


def unit_may_be_stopped(status: dict[str, str], cgroup_v2: bool) -> bool:
    """Decide from observed fields; stopping and post-stop proof stay in the adapter."""
    return (
        cgroup_v2
        and status.get("LoadState") == "loaded"
        and status.get("TriggeredBy") == ""
        and (
            bool(status.get("ControlGroup", ""))
            or (status.get("ActiveState"), status.get("MainPID"))
            in {("inactive", "0"), ("failed", "0")}
        )
    )


def unit_status(unit: str) -> dict[str, str]:
    result = subprocess.run(
        ["systemctl", "--user", "show", unit, "-p", "LoadState", "-p", "ActiveState",
         "-p", "MainPID", "-p", "ControlGroup", "-p", "TriggeredBy", "-p", "InvocationID"],
        capture_output=True, text=True, check=True, timeout=10,
    )
    return dict(line.split("=", 1) for line in result.stdout.splitlines())


def unit_is_stopped(status: dict[str, str], cgroup_v2: bool) -> bool:
    return (unit_may_be_stopped(status, cgroup_v2)
            and (status.get("ActiveState"), status.get("MainPID")) == ("inactive", "0"))


def confirm_unit_stopped(unit: str, previous_group: str, cgroup_root: Path = Path("/sys/fs/cgroup")) -> None:
    after = unit_status(unit)
    if not unit_is_stopped(after, (cgroup_root / "cgroup.controllers").is_file()):
        raise ValueError("workflow_writers_not_quiescent")
    for name in {previous_group, after.get("ControlGroup", "")} - {""}:
        path = cgroup_root / name.lstrip("/") / "cgroup.events"
        try:
            events = path.read_text().splitlines()
        except FileNotFoundError:
            # A removed cgroup cannot contain descendants.
            if path.parent.exists():
                raise ValueError("workflow_writers_not_quiescent")
        else:
            if "populated 0" not in events:
                raise ValueError("workflow_writers_not_quiescent")


def quiesce_unit(unit: str, cgroup_root: Path = Path("/sys/fs/cgroup"), *,
                 stores: tuple[Path, ...] = (), proc: Path = Path("/proc"),
                 on_stop: Callable[[str], None] | None = None,
                 expected_generation: tuple[int, str] | None = None) -> None:
    before = unit_status(unit)
    group = before.get("ControlGroup", "")
    if not unit_may_be_stopped(before, (cgroup_root / "cgroup.controllers").is_file()):
        raise ValueError("workflow_writers_not_quiescent")
    if expected_generation is not None and legacy_generation(before) != expected_generation:
        raise ValueError("legacy_workflow_store_unverifiable")
    if stores:
        verify_external_workflow_writers(stores, proc, managed_group=group)
    if on_stop is not None:
        on_stop(group)
    subprocess.run(["systemctl", "--user", "stop", unit], check=True)
    confirm_unit_stopped(unit, group, cgroup_root)


def rollback_quiescence_action(quiesced: bool, stop_attempted: bool, candidate_started: bool) -> str:
    if candidate_started:
        return "stop_candidate"
    if quiesced:
        return "restore"
    if stop_attempted:
        return "confirm_previous_stop"
    return "unchanged"


def verify_external_workflow_writers(stores: list[Path] | tuple[Path, ...], proc: Path = Path("/proc"),
                                     *, managed_group: str = "") -> None:
    targets = {store.resolve() for store in stores}
    identities = set()
    for target in targets:
        try:
            stat = target.stat()
        except FileNotFoundError:
            continue
        identities.add((stat.st_dev, stat.st_ino))
    for process in proc.iterdir():
        if not process.name.isdecimal():
            continue
        try:
            if process.stat().st_uid != os.geteuid():
                continue
            if managed_group:
                groups = (process / "cgroup").read_text().splitlines()
                managed = f"0::{managed_group}"
                if any(group == managed or group.startswith(managed + "/") for group in groups):
                    continue
            environment = (process / "environ").read_bytes().split(b"\0")
            prefix = b"AGENT_HERDER_WORKFLOW_STATE="
            override = next((entry[len(prefix):] for entry in environment if entry.startswith(prefix)), b"")
            root = Path(os.fsdecode(override)) if override else Path(".herder-workflows")
            if not root.is_absolute():
                root = (process / "cwd").readlink() / root
            legacy = root / "workflows.json"
            if legacy.resolve() in targets:
                raise ValueError("workflow_writers_not_quiescent")
            stat = legacy.stat()
            if (stat.st_dev, stat.st_ino) in identities:
                raise ValueError("workflow_writers_not_quiescent")
        # An unreadable process (dumpable=0, e.g. sd-pam) is not evidence of a writer.
        except (FileNotFoundError, ProcessLookupError, PermissionError):
            continue


def canonical_origin(value: str) -> str:
    origin = urlsplit(value)
    if (origin.scheme not in ("http", "https") or not origin.hostname
            or origin.username is not None or origin.password is not None
            or origin.path not in ("", "/") or origin.query or origin.fragment
            or any(c.isspace() for c in value)):
        raise ValueError("rust_public_origin_invalid")
    host = origin.hostname.encode("idna").decode("ascii")
    if ":" in host:
        host = f"[{host}]"
    if origin.port is not None and origin.port != (443 if origin.scheme == "https" else 80):
        host = f"{host}:{origin.port}"
    return f"{origin.scheme}://{host}"


def catalog_tools(catalog: str) -> set[str]:
    return {"discover_instances", "session_list"} if catalog == "flat" else {"discover", "sessions"}


def mcp_ready(port: int, origin: str, timeout: float, catalog: str = "flat") -> bool:
    # Connect to this listener only, but exercise the canonical Host/Origin.
    # Don't mint or forward a token. An HTTPS origin turns the built-in OAuth
    # door on, so that door's own RFC 9728 challenge is the readiness proof.
    connection = http.client.HTTPConnection("127.0.0.1", port, timeout=timeout)
    try:
        protocol = "2026-07-28"
        method = "tools/list"
        connection.request("POST", "/mcp", json.dumps({
            "jsonrpc": "2.0", "id": 1, "method": method,
            "params": {"_meta": {
                "io.modelcontextprotocol/protocolVersion": protocol,
                "io.modelcontextprotocol/clientCapabilities": {},
                "io.modelcontextprotocol/clientInfo": {
                    "name": "herder-rollout-readiness", "version": "1",
                },
            }},
        }), {"Host": urlsplit(origin).netloc, "Origin": origin,
             "MCP-Protocol-Version": protocol, "Mcp-Method": method,
             "Content-Type": "application/json", "Accept": "application/json, text/event-stream"})
        response = connection.getresponse()
        if response.status == http.client.UNAUTHORIZED:
            return response.getheader("WWW-Authenticate") == (
                f'Bearer resource_metadata="{origin}/.well-known/oauth-protected-resource/mcp"'
            )
        if response.status != 200:
            return False
        body = response.read(262145)
        if len(body) > 262144:
            return False
        result = json.loads(body)
        payload = result.get("result") if isinstance(result, dict) else None
        tools = payload.get("tools") if isinstance(payload, dict) else None
        return (isinstance(tools, list) and result.get("id") == 1
                and result.get("jsonrpc") == "2.0" and "error" not in result
                and catalog_tools(catalog) <= {
                    tool["name"] for tool in tools
                    if isinstance(tool, dict) and isinstance(tool.get("name"), str)
                })
    except (OSError, ValueError, http.client.HTTPException):
        return False
    finally:
        connection.close()


def active_generation(unit: str, binary: Path) -> tuple[int, str] | None:
    result = subprocess.run(
        ["systemctl", "--user", "show", unit, "-p", "ActiveState", "-p", "MainPID",
         "-p", "InvocationID"], capture_output=True, text=True, check=False, timeout=3,
    )
    fields = dict(line.split("=", 1) for line in result.stdout.splitlines() if "=" in line)
    pid, invocation = fields.get("MainPID", ""), fields.get("InvocationID", "")
    if (result.returncode == 0 and fields.get("ActiveState") == "active"
            and pid.isdecimal() and int(pid) > 0 and invocation
            and process_binary(pid) == str(binary.resolve())):
        return int(pid), invocation
    return None


def restoration_snapshot(catalog: Path, unit: str, previous: str, sha: str,
                         binary: Path, binary_digest: str) -> tuple[bytes, bytes, int, str]:
    receipt = json.loads((catalog / "ci-receipts" / f"{previous}.rust.json").read_text())
    backup = catalog / "rollback" / f"{sha}-before-{previous[:8]}"
    if (receipt.get("state") != "completed" or receipt.get("sha") != previous
            or receipt.get("backup") != str(backup)):
        raise ValueError("rollback_snapshot_invalid")
    config = (backup / "node-config.json").read_bytes()
    parsed = json.loads(config)
    if (parsed.get("sourceSha") != sha or parsed.get("runtime") != "rust-http"
            or parsed.get("unit") != unit or parsed.get("binary") != str(binary)
            or parsed.get("binarySha256") != binary_digest
            or (backup / "current-target").read_text().rstrip("\n") != str(binary.parent)):
        raise ValueError("rollback_snapshot_invalid")
    command = (backup / "zzzz-rust-runtime.conf").read_bytes()
    release, manifest = candidate(catalog, sha)
    port, origin = launch_endpoint(command, binary, pair.manifest_pair(manifest, str(release)))
    if port != parsed.get("port"):
        raise ValueError("rollback_snapshot_invalid")
    return config, command, port, origin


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


def bytes_digest(value: bytes) -> str:
    return hashlib.sha256(value).hexdigest()


def same_revision(args: argparse.Namespace, lease: ResourceLease) -> dict[str, object]:
    validate_same_revision(args)
    catalog = args.fleet_dir.expanduser().resolve(strict=True)
    state = paths(catalog, args.unit)
    release, manifest = candidate(catalog, args.sha)
    binary = release / "herder-http"
    runtime = pair.manifest_pair(manifest, str(release))
    backup = catalog / "rollback" / ("config-" + args.operation_id)
    receipt_path = backup / "receipt.json"

    def read_state():
        if not state["current"].is_symlink():
            raise ValueError("rust_current_link_invalid")
        return (state["config"].read_bytes(), state["dropin"].read_bytes(),
                os.readlink(state["current"]).encode())

    def hashes(values):
        return [bytes_digest(value) for value in values]

    def check_generation(values):
        config = json.loads(values[0])
        if (config.get("sourceSha") != args.sha or config.get("runtime") != "rust-http"
                or config.get("unit") != args.unit or config.get("binary") != str(binary)
                or config.get("binarySha256") != manifest["binary_sha256"]
                or state["current"].resolve() != release
                or digest(binary) != args.expected_binary_sha256
                or manifest["binary_sha256"] != args.expected_binary_sha256):
            raise ValueError("same_revision_identity_changed")
        port, origin = launch_endpoint(values[1], binary, runtime)
        if config.get("port") != port:
            raise ValueError("same_revision_identity_changed")
        return port, origin

    def ready(port, origin, previous_generation):
        deadline = time.monotonic() + 30
        while time.monotonic() < deadline:
            generation = active_generation(args.unit, binary)
            if (generation and generation != previous_generation
                    and mcp_ready(port, origin, min(3., max(.1, deadline - time.monotonic())),
                                  manifest.get("catalog", "legacy"))
                    and active_generation(args.unit, binary) == generation):
                if runtime is not None:
                    verify_process_selection(manifest, release, generation)
                    pair.require(active_generation(args.unit, binary) == generation, "live_generation_changed")
                return generation
            time.sleep(.5)
        raise RuntimeError("same_revision_readback_timeout")

    lease.assert_healthy()
    before = read_state()
    old_port, old_origin = check_generation(before)
    generation = active_generation(args.unit, binary)
    expected = [args.expected_config_sha256, args.expected_dropin_sha256, args.expected_link_sha256]
    if (hashes(before) != expected or not generation or generation[1] != args.expected_invocation
            or process_digest(generation[0]) != args.expected_binary_sha256):
        raise ValueError("same_revision_cas_changed")
    if runtime is not None:
        verify_process_selection(manifest, release, generation)
    if args.restore_config:
        receipt = json.loads(receipt_path.read_text())
        if (receipt.get("state") != "completed" or receipt.get("sha") != args.sha
                or receipt.get("afterHashes") != expected):
            raise ValueError("same_revision_restore_receipt_invalid")
        target = tuple((backup / name).read_bytes() for name in ("node-config.json", "dropin", "current-target"))
        if hashes(target) != receipt.get("beforeHashes"):
            raise ValueError("same_revision_restore_backup_invalid")
        target_port, target_origin = launch_endpoint(target[1], binary, runtime)
    else:
        if (not args.owner_profiles or args.public_origin is None or args.auth_config is None
                or args.port is None or args.web_root is None):
            raise ValueError("same_revision_explicit_config_required")
        if not args.auth_config.is_absolute():
            raise ValueError("rust_auth_config_invalid")
        target_port, target_origin = args.port, canonical_origin(args.public_origin)
        command = render_service_command(binary, target_port, args.owner_profiles, args.web_root,
                                         target_origin, args.auth_config, runtime)
        launch_endpoint(command, binary, runtime)
        config = dict(json.loads(before[0]), port=target_port)
        target = ((json.dumps(config, sort_keys=True) + "\n").encode(), command, before[2])
        backup.mkdir(parents=True, mode=0o700, exist_ok=False)
        for name, value in zip(("node-config.json", "dropin", "current-target"), before):
            write_atomic(backup / name, value)
    if (read_state() != before or active_generation(args.unit, binary) != generation
            or digest(binary) != args.expected_binary_sha256
            or process_digest(generation[0]) != args.expected_binary_sha256):
        raise ValueError("same_revision_cas_changed")

    owned_generation = generation
    def ownership_guard():
        lease.assert_healthy()
        lease._call("renew")
        lease.assert_healthy()
        observed = read_state()
        if (any(value not in (old, new) for value, old, new in zip(observed, before, target))
                or not owned_generation
                or active_generation(args.unit, binary) != owned_generation
                or digest(binary) != args.expected_binary_sha256
                or process_digest(owned_generation[0]) != args.expected_binary_sha256):
            raise RuntimeError("cleanup_ownership_or_state_changed")
    def install(values, guard=lambda: None):
        nonlocal owned_generation
        guard()
        write_atomic(state["dropin"], values[1])
        guard()
        write_atomic(state["config"], values[0])
        if os.readlink(state["current"]).encode() != values[2]:
            guard()
            link = catalog / (".current-config-" + args.operation_id)
            link.symlink_to(os.fsdecode(values[2]))
            os.replace(link, state["current"])
        guard()
        subprocess.run(["systemctl", "--user", "daemon-reload"], check=True)
        guard()
        subprocess.run(shlex.split(args.restart_cmd), check=True)
        owned_generation = active_generation(args.unit, binary)

    try:
        lease.assert_healthy()
        install(target, ownership_guard)
        new_generation = ready(target_port, target_origin, generation)
        lease.assert_healthy()
        if (read_state() != target or digest(binary) != args.expected_binary_sha256
                or active_generation(args.unit, binary) != new_generation
                or process_digest(new_generation[0]) != args.expected_binary_sha256):
            raise ValueError("same_revision_cas_changed")
        result = {"state": "restored" if args.restore_config else "completed", "sha": args.sha,
                  "operationId": args.operation_id, "beforeHashes": hashes(before),
                  "afterHashes": hashes(target), "beforeGeneration": generation,
                  "afterGeneration": new_generation, "binarySha256": args.expected_binary_sha256,
                  "mcpReady": True, "backup": str(backup)}
        write_atomic(backup / ("restore-receipt.json" if args.restore_config else "receipt.json"),
                     (json.dumps(result, sort_keys=True) + "\n").encode())
        return result
    except Exception as error:
        def cleanup_guard():
            try:
                ownership_guard()
            except Exception as guard_error:
                try:
                    observed = read_state()
                    receipt = {"state": "cleanup_incomplete", "sha": args.sha,
                               "operationId": args.operation_id, "observedHashes": hashes(observed),
                               "observedGeneration": active_generation(args.unit, binary),
                               "error": str(guard_error), "originalError": str(error)}
                    write_atomic(backup / "cleanup-receipt.json",
                                 (json.dumps(receipt, sort_keys=True) + "\n").encode())
                except Exception as receipt_error:
                    raise RuntimeError(f"same_revision_cleanup_incomplete: {guard_error}; receipt: {receipt_error}") from error
                raise RuntimeError(f"same_revision_cleanup_incomplete: {guard_error}") from error
        try:
            cleanup_guard()
            previous = owned_generation
            install(before, cleanup_guard)
            restored = ready(old_port, old_origin, previous)
            if (read_state() != before or digest(binary) != args.expected_binary_sha256
                    or active_generation(args.unit, binary) != restored
                    or process_digest(restored[0]) != args.expected_binary_sha256):
                raise RuntimeError("same_revision_cleanup_readback_changed")
        except Exception as cleanup_error:
            if "same_revision_cleanup_incomplete" in str(cleanup_error):
                raise
            raise RuntimeError(f"same_revision_cleanup_failed: {cleanup_error}; original: {error}") from error
        raise


def apply(args: argparse.Namespace, lease: ResourceLease) -> dict[str, object]:
    lease.assert_healthy()
    catalog = args.fleet_dir.expanduser().resolve(strict=True)
    state = paths(catalog, args.unit)
    old_config = state["config"].read_bytes()
    current = json.loads(old_config)
    if (not re.fullmatch(r"[a-f0-9]{40}", args.previous_sha)
            or current.get("sourceSha") != args.previous_sha):
        raise ValueError("current_release_changed")
    if args.sha == args.previous_sha:
        raise ValueError("rust_candidate_already_current")
    release, manifest = candidate(catalog, args.sha)
    binary = release / "herder-http"
    runtime = pair.manifest_pair(manifest, str(release))
    old_dropin = state["dropin"].read_bytes() if state["dropin"].exists() else None
    old_link = os.readlink(state["current"]) if state["current"].is_symlink() else None
    if old_link is None and state["current"].exists():
        raise ValueError("rust_current_link_invalid")
    old_runtime, old_manifest, old_release = None, None, None
    if current.get("runtime") == "rust-http":
        old_release, old_manifest = candidate(catalog, args.previous_sha)
        old_runtime = pair.manifest_pair(old_manifest, str(old_release))
    paired_transition = runtime is not None or old_runtime is not None
    old_generation, previous_process = None, None
    if paired_transition:
        pair.require(old_manifest is not None and old_dropin is not None, "current_runtime_unverifiable")
        old_binary = old_release / "herder-http"
        pair.require(current.get("binary") == str(old_binary)
                     and current.get("binarySha256") == old_manifest["binary_sha256"]
                     and state["current"].resolve() == old_release, "current_runtime_identity_changed")
        launch_endpoint(old_dropin, old_binary, old_runtime)
        old_generation = active_generation(args.unit, old_binary)
        pair.require(old_generation is not None, "current_generation_unverifiable")
        previous_process = verify_process_selection(old_manifest, old_release, old_generation)
        pair.require(active_generation(args.unit, old_binary) == old_generation, "live_generation_changed")
    if args.rollback:
        config, command, port, public_origin = restoration_snapshot(
            catalog, args.unit, args.previous_sha, args.sha, binary, manifest["binary_sha256"],
        )
    else:
        public_origin = args.public_origin
        if public_origin is None and current.get("runtime") == "rust-http":
            if old_dropin is None or not isinstance(current.get("binary"), str):
                raise ValueError("rust_launch_snapshot_invalid")
            _, public_origin = launch_endpoint(old_dropin, Path(current["binary"]), old_runtime)
        port = args.port
        # The public origin keeps the built-in OAuth door on; a loopback
        # origin would leave the door unlocked.
        public_origin = canonical_origin(public_origin or DEFAULT_PUBLIC_ORIGIN)
        auth_config = args.auth_config
        if auth_config is not None and not auth_config.is_absolute():
            raise ValueError("rust_auth_config_invalid")
        command = render_service_command(
            binary, port, args.owner_profiles or DEFAULT_OWNER_PROFILES, args.web_root, public_origin,
            auth_config, runtime,
        )
        launch_endpoint(command, binary, runtime)
        if paired_transition:
            pair.require(bool(args.owner_profiles), "explicit_profiles_required")
            pair.preserve_launch_settings(pair.parse_launch(old_dropin, str(old_binary)),
                                          pair.parse_launch(command, str(binary)))
        config = (json.dumps({
            "sourceSha": args.sha, "runtime": "rust-http", "binary": str(binary),
            "binarySha256": manifest["binary_sha256"], "unit": args.unit, "port": port,
        }, sort_keys=True) + "\n").encode()
    if paired_transition:
        selected_process = CHECK["check_process_runtime"](manifest, release)
        pair.preserve_authority(previous_process, selected_process, restoring=args.rollback)
    state["dropin"].parent.mkdir(parents=True, exist_ok=True)
    backup = catalog / "rollback" / f"{args.previous_sha}-before-{args.sha[:8]}"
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
            write_atomic(path, value)
    if json.loads(state["config"].read_text()).get("sourceSha") != args.previous_sha:
        raise ValueError("current_release_changed")
    if state["config"].read_bytes() != old_config:
        raise ValueError("current_release_changed")
    if paired_transition:
        pair.require(state["dropin"].read_bytes() == old_dropin
                     and os.readlink(state["current"]) == old_link
                     and active_generation(args.unit, old_binary) == old_generation, "current_generation_changed")
        observed_previous = verify_process_selection(old_manifest, old_release, old_generation)
        observed_selected = CHECK["check_process_runtime"](manifest, release)
        pair.require(observed_previous == previous_process and observed_selected == selected_process,
                     "process_configuration_changed")
    stores = workflow_stores(command, binary)
    previous_binary = Path(current["binary"]) if current.get("runtime") == "rust-http" else None
    previous_generation = None
    if previous_binary is not None:
        if old_dropin is None:
            raise ValueError("rust_launch_snapshot_invalid")
        previous_stores = workflow_stores(old_dropin, previous_binary)
    else:
        previous_stores, previous_generation = legacy_workflow_stores(args.unit)
    affected_stores = stores + previous_stores
    # Refuse known-incompatible targets without taking the running service down.
    check_rollback_workflows(stores, binary)
    candidate_started = False
    stop_attempted = False
    quiesced = False
    previous_group = ""

    def record_stop(group: str) -> None:
        nonlocal stop_attempted, previous_group
        stop_attempted, previous_group = True, group

    try:
        quiesce_unit(args.unit, stores=tuple(affected_stores), on_stop=record_stop,
                     expected_generation=previous_generation)
        quiesced = True
        verify_external_workflow_writers(affected_stores)
        lease.assert_healthy()
        check_rollback_workflows(stores, binary)
        write_atomic(state["dropin"], command, 0o600)
        write_atomic(state["config"], config)
        temporary_link = catalog / f".current-rust-{os.getpid()}"
        temporary_link.symlink_to(release)
        os.replace(temporary_link, state["current"])
        subprocess.run(["systemctl", "--user", "daemon-reload"], check=True)
        verify_external_workflow_writers(affected_stores)
        candidate_started = True  # A failed start may still have launched the candidate.
        subprocess.run(["systemctl", "--user", "start", args.unit], check=True)
        deadline = time.monotonic() + 30
        while time.monotonic() < deadline:
            lease.assert_healthy()
            generation = active_generation(args.unit, binary)
            if (generation and mcp_ready(port, public_origin, min(3., max(.1, deadline - time.monotonic())), manifest.get("catalog", "legacy"))
                    and active_generation(args.unit, binary) == generation):
                if paired_transition:
                    pair.require(verify_process_selection(manifest, release, generation) == selected_process,
                                 "process_configuration_changed")
                if state["config"].read_bytes() != config or state["current"].resolve() != release:
                    raise ValueError("current_release_changed")
                if json.loads(state["config"].read_text()).get("sourceSha") != args.sha:
                    raise ValueError("current_release_changed")
                if (active_generation(args.unit, binary) != generation
                        or state["dropin"].read_bytes() != command
                        or state["config"].read_bytes() != config or state["current"].resolve() != release):
                    raise ValueError("rust_runtime_generation_changed")
                result = {"state": "completed", "runtime": "rust-http", "sha": args.sha,
                          "pid": generation[0], "invocation": generation[1], "mcpReady": True,
                           "binary_sha256": manifest["binary_sha256"], "backup": str(backup),
                           "lease_client": {"sha": lease.client_sha, "path": lease.bridge, "sha256": lease.digest}}
                if runtime is not None:
                    result["process_runtime"] = runtime
                (catalog / "ci-receipts").mkdir(exist_ok=True)
                write_atomic(catalog / "ci-receipts" / f"{args.sha}.rust.json",
                             (json.dumps(result, indent=2, sort_keys=True) + "\n").encode())
                return result
            time.sleep(.5)
        raise ValueError("rust_runtime_readback_timeout")
    except Exception:
        recovery = rollback_quiescence_action(quiesced, stop_attempted, candidate_started)
        if recovery == "unchanged":
            raise
        if json.loads(state["config"].read_text()).get("sourceSha") not in (args.previous_sha, args.sha):
            raise RuntimeError("release_cleanup_revision_changed")
        observed_dropin = state["dropin"].read_bytes() if state["dropin"].exists() else None
        observed_link = os.readlink(state["current"]) if state["current"].is_symlink() else None
        if (state["config"].read_bytes() not in (old_config, config)
                or observed_dropin not in (old_dropin, command)
                or observed_link not in (old_link, str(release))
                or (observed_link is None and state["current"].exists())):
            raise RuntimeError("rust_rollback_state_changed")
        if recovery == "stop_candidate":
            quiesce_unit(args.unit)
            verify_external_workflow_writers(affected_stores)
        elif recovery == "confirm_previous_stop":
            confirm_unit_stopped(args.unit, previous_group)
            verify_external_workflow_writers(affected_stores)
            lease.assert_healthy()
        check_rollback_workflows(previous_stores, previous_binary)
        if old_dropin is None:
            state["dropin"].unlink(missing_ok=True)
        else:
            write_atomic(state["dropin"], old_dropin, 0o600)
        write_atomic(state["config"], old_config)
        if old_link is not None:
            temporary_link = catalog / f".current-rollback-{os.getpid()}"
            temporary_link.symlink_to(old_link)
            os.replace(temporary_link, state["current"])
        else:
            state["current"].unlink(missing_ok=True)
        subprocess.run(["systemctl", "--user", "daemon-reload"], check=True)
        subprocess.run(["systemctl", "--user", "start", args.unit], check=True)
        raise


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--resource", default="agent-herder.service")
    parser.add_argument("--fleet-dir", type=Path, required=True)
    parser.add_argument("--unit", default="agent-herder.service")
    parser.add_argument("--sha", required=True)
    parser.add_argument("--previous-sha", required=True)
    parser.add_argument("--port", type=int)
    parser.add_argument("--public-origin")
    parser.add_argument("--auth-config", type=Path,
                        help="auth configuration file passed to herder-http; {\"mode\":\"none\"} keeps the built-in OAuth door off")
    parser.add_argument("--restart-cmd")
    parser.add_argument("--lease-client", type=Path, required=True)
    parser.add_argument("--lease-client-sha", required=True)
    parser.add_argument("--lease-client-sha256", required=True)
    parser.add_argument("--trusted-owner-profile", dest="owner_profiles", action="append")
    parser.add_argument("--web-root", type=Path)
    parser.add_argument("--rollback", action="store_true")
    parser.add_argument("--same-revision-config", action="store_true")
    parser.add_argument("--restore-config", action="store_true")
    parser.add_argument("--operation-id")
    parser.add_argument("--expected-config-sha256")
    parser.add_argument("--expected-dropin-sha256")
    parser.add_argument("--expected-link-sha256")
    parser.add_argument("--expected-binary-sha256")
    parser.add_argument("--expected-invocation")
    parser.add_argument("--apply", action="store_true")
    args = parser.parse_args()
    if args.restart_cmd is None:
        args.restart_cmd = f"systemctl --user restart {args.unit}"
    if shlex.split(args.restart_cmd) != ["systemctl", "--user", "restart", args.unit]:
        raise ValueError("rust_restart_must_use_managed_unit")
    if args.resource != args.unit:
        raise ValueError("resource_unit_mismatch")
    if args.restore_config and not args.same_revision_config:
        raise ValueError("same_revision_opt_in_required")
    if args.same_revision_config:
        validate_same_revision(args)
    else:
        args.port = args.port or 18787
        args.web_root = args.web_root or ROOT / "dist/web-static"
    if not args.apply:
        print(json.dumps({"state": "planned", "runtime": "rust-http", "sha": args.sha, "previous_sha": args.previous_sha}))
        return 0
    catalog = args.fleet_dir.expanduser().resolve(strict=True)
    if not re.fullmatch(r"[a-f0-9]{40}", args.lease_client_sha):
        raise ValueError("lease_client_revision_invalid")
    if not re.fullmatch(r"[a-f0-9]{64}", args.lease_client_sha256):
        raise ValueError("lease_client_digest_invalid")
    if not args.rollback:
        main_guard.check_deployable(["git", "-C", str(ROOT)], args.previous_sha, args.sha)
    binary = str(args.lease_client.expanduser().resolve(strict=True))
    with ResourceLease(args.resource, binary, digest=args.lease_client_sha256) as lease:
        lease.client_sha = args.lease_client_sha
        result = same_revision(args, lease) if args.same_revision_config else apply(args, lease)
        result["resourceLease"] = lease.evidence
        print(json.dumps(result, sort_keys=True))
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except (OSError, ValueError, RuntimeError, subprocess.SubprocessError) as error:
        print(json.dumps({"state": "failed", "error": str(error)}))
        raise SystemExit(1)
