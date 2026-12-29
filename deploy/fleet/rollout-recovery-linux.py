#!/usr/bin/env python3
"""Inspect or switch an existing Linux Codex recovery binding under RemoteReleaseGate."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shlex
import socket
import sys
import uuid
import subprocess
import tempfile
import time

UNIT = "agent-herder-fleet.service"
HOSTS = {"server-44": "44", "roomhacker-server-88": "88"}
PREFIX = "AGENT_HERDER_LOCAL_RECOVERY_"


def require(condition, reason):
    if not condition:
        raise RuntimeError(reason)


def digest(data):
    return hashlib.sha256(data).hexdigest()


def file_digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest() if hasattr(hashlib, "file_digest") else digest(stream.read())


def systemctl(*args):
    return subprocess.check_output(["systemctl", "--user", *args], text=True, timeout=45).strip()


def pid():
    value = int(systemctl("show", UNIT, "-p", "MainPID", "--value"))
    require(value > 0, "fleet_unit_inactive")
    return value


def start_ticks(process):
    return (process / "stat").read_text().rsplit(")", 1)[1].split()[19]


def parse_binding(dropin, root):
    match = re.fullmatch(rb"\[Service\]\nEnvironmentFile=([^\n]+)\n", dropin)
    require(match is not None, "unrecognized_recovery_dropin")
    env = Path(os.fsdecode(match[1]))
    require(env.resolve() == env and env.parent.parent == root / "versions"
            and re.fullmatch(r"[0-9a-f]{40}", env.parent.name)
            and env.name == "owner.env", "unexpected_owner_env")
    return env


def snapshot(host):
    require(host in HOSTS and os.uname().nodename == host, "wrong_host")
    home = Path.home()
    root = home / ".config/agent-herder" / ("host-local-recovery-" + HOSTS[host])
    dropin = home / ".config/systemd/user" / (UNIT + ".d") / "80-host-local-recovery.conf"
    require(dropin.resolve() == dropin, "untrusted_dropin_path")
    raw = dropin.read_bytes()
    env = parse_binding(raw, root)
    scheduler = pid()
    process = Path("/proc") / str(scheduler)
    generation = start_ticks(process)
    running = dict(entry.split(b"=", 1) for entry in (process / "environ").read_bytes().split(b"\0")
                   if entry.startswith(PREFIX.encode()))
    def setting(name):
        return os.fsdecode(running[(PREFIX + name).encode()])
    core = Path(setting("CORE"))
    profile = Path(setting("PROFILE"))
    core_sha = setting("CORE_SHA256")
    profile_sha = setting("PROFILE_SHA256")
    for name in ("CORE", "CORE_SHA256", "PROFILE", "PROFILE_SHA256"):
        require(f'{PREFIX}{name}={json.dumps(setting(name))}\n'.encode() in env.read_bytes().splitlines(keepends=True),
                "systemd_environment_drift")
    require(core == env.parent / "herder_native_stdio" and file_digest(core) == core_sha, "core_pin_mismatch")
    require(profile.is_relative_to(root / "herder-owner-home/authority") and file_digest(profile) == profile_sha,
            "profile_pin_mismatch")
    owner = json.loads(profile.read_bytes())["owner"]
    recovery = owner["codex_recovery"]
    handoff = recovery["legacy_handoff"]
    activation = Path(handoff["activation_file"])
    require(owner["kind"] == "codex" and recovery.get("runner", "mcp") == "mcp"
            and handoff["instance_wide"] is True and activation.is_relative_to(root)
            and json.loads(activation.read_bytes()) is True, "existing_codex_owner_unverified")
    children = set()
    for path in (process / "task").glob("*/children"):
        children.update(path.read_text().split())
    native = []
    for child in children:
        proc = Path("/proc") / child
        try:
            if (proc / "exe").resolve(strict=True) != core:
                continue
            args = (proc / "cmdline").read_bytes().split(b"\0")
            require(any(args[i:i+2] == [b"--trusted-owner-profile", os.fsencode(profile)]
                        for i in range(len(args))), "child_profile_mismatch")
            require(file_digest(proc / "exe") == core_sha, "child_image_mismatch")
            native.append(int(child))
        except FileNotFoundError:
            continue
    require(len(native) == 1 and scheduler == pid() and generation == start_ticks(process)
            and raw == dropin.read_bytes(), "unstable_codex_owner")
    return {"host": host, "unit": UNIT, "schedulerPid": scheduler, "schedulerStart": generation,
            "rustPid": native[0], "core": str(core), "coreSha256": core_sha, "profile": str(profile),
            "profileSha256": profile_sha, "activation": True, "dropinSha256": digest(raw),
            "dropin": str(dropin), "ownerEnv": str(env), "ownerEnvSha256": file_digest(env)}


def successor_env(raw, before, core, sha):
    for name, old, new in (("CORE", before["core"], str(core)),
                           ("CORE_SHA256", before["coreSha256"], sha)):
        key = (PREFIX + name + "=").encode()
        expected = key + json.dumps(old).encode()
        lines = raw.splitlines()
        require([line for line in lines if line.startswith(key)] == [expected], "owner_env_cas_mismatch")
        raw = raw.replace(expected + b"\n", key + json.dumps(new).encode() + b"\n", 1)
    return raw


def durable_write(path, data, mode):
    with path.open("xb") as stream:
        os.fchmod(stream.fileno(), mode)
        stream.write(data)
        stream.flush()
        os.fsync(stream.fileno())


def publish_dropin(path, expected, data):
    with tempfile.TemporaryDirectory(dir=path.parent) as temporary:
        staged = Path(temporary) / "dropin"
        durable_write(staged, data, 0o600)
        require(path.resolve() == path and digest(path.read_bytes()) == expected, "dropin_cas_mismatch")
        os.replace(staged, path)
        descriptor = os.open(path.parent, os.O_DIRECTORY)
        try:
            os.fsync(descriptor)
        finally:
            os.close(descriptor)


def apply(gate, plan, packet):
    contract = gate.contract
    host = contract["hostId"]
    require(contract["unit"] == UNIT and host in HOSTS, "unsupported_recovery_target")
    source = plan["sourceSha"]
    fleet_source = contract["previousSha"]
    require(re.fullmatch(r"[0-9a-f]{40}", source) is not None and
            contract["candidateSha"] == source, "candidate_revision_mismatch")
    gate.candidate_descends_from(fleet_source, source)
    before = snapshot(host)
    require(before == plan["before"], "owner_generation_cas_mismatch")
    core = Path(before["core"])
    version = core.parent.parent / source
    require(not os.path.lexists(version), "candidate_already_staged_reconcile_first")
    binary = (packet / "herder_native_stdio").read_bytes()
    sha = digest(binary)
    require(sha == plan["candidateCoreSha256"] and sha != before["coreSha256"], "candidate_image_mismatch")
    old_env = Path(before["ownerEnv"]).read_bytes()
    require(digest(old_env) == before["ownerEnvSha256"], "owner_env_cas_mismatch")
    data = successor_env(old_env, before, version / core.name, sha)
    path = Path(before["dropin"])
    old = path.read_bytes()
    require(digest(old) == before["dropinSha256"], "dropin_cas_mismatch")
    gate.compare_revision(gate.config_path, fleet_source)
    version.mkdir(mode=0o700)
    durable_write(version / core.name, binary, 0o500)
    durable_write(version / "owner.env", data, 0o600)
    durable_write(version / "rollback.dropin", old, 0o600)
    durable_write(version / "before.json", json.dumps(before).encode(), 0o600)
    candidate = f"[Service]\nEnvironmentFile={version / 'owner.env'}\n".encode()
    require(snapshot(host) == before, "owner_generation_cas_mismatch")
    gate.compare_revision(gate.config_path, fleet_source)
    publish_dropin(path, before["dropinSha256"], candidate)
    try:
        systemctl("daemon-reload")
        gate.compare_revision(gate.config_path, fleet_source)
        require(pid() == before["schedulerPid"] and
                start_ticks(Path("/proc") / str(pid())) == before["schedulerStart"] and
                digest(path.read_bytes()) == digest(candidate), "owner_changed_before_restart")
    except Exception:
        gate.compare_cleanup_revision(gate.config_path, [fleet_source, source])
        require(pid() == before["schedulerPid"] and
                start_ticks(Path("/proc") / str(pid())) == before["schedulerStart"], "reconcile_required")
        publish_dropin(path, digest(candidate), old)
        systemctl("daemon-reload")
        require(snapshot(host) == before, "rollback_readback_failed")
        gate.finish(1)
        raise
    durable_write(version / "restart-intent.json", b'{"restart":"submitted-once"}\n', 0o600)
    systemctl("restart", UNIT)
    deadline = time.monotonic() + 20
    while time.monotonic() < deadline:
        try:
            after = snapshot(host)
            require(after["coreSha256"] == sha and after["profileSha256"] == before["profileSha256"]
                    and after["schedulerStart"] != before["schedulerStart"], "candidate_not_observed")
        except (OSError, RuntimeError, ValueError, subprocess.SubprocessError):
            time.sleep(0.5)
            continue
        gate.compare_revision(gate.config_path, fleet_source)
        durable_write(version / "installed.json", json.dumps(after).encode(), 0o600)
        gate.finish(0)
        return after
    raise RuntimeError("reconcile_required_after_restart")


def controller(args):
    from deployment_config import load_config, descriptor_digest
    from release_gate import ReleaseGate, release_occupancy_enabled
    from remote_release_gate import deployment_target, run_authorized_ssh

    require(socket.gethostname() == "roomhacker-server-100", "wrong_authority_host")
    require(release_occupancy_enabled(), "lease_enforcement_disabled")
    node, = (n for n in load_config(str(args.config))["nodes"] if n["id"] == args.node)
    pins = json.loads(args.registration.read_bytes())["controller"]["descriptor_sha256"]
    pin = descriptor_digest(node)
    require(pins[args.node] == pin and node["unit"] == UNIT and node["hostId"] in HOSTS,
            "unregistered_recovery_target")
    ssh_options = ["-o", "BatchMode=yes", "-o", "StrictHostKeyChecking=yes", "-o", "ConnectTimeout=5"]
    address = node["sshUser"] + "@" + node["address"]
    port = str(node["sshPort"])
    ssh = ["ssh", "-T", *ssh_options, "-p", port, address]
    driver = Path(__file__).resolve()
    inspect_cmd = shlex.join([node["pythonBin"], "-B", "-", "inspect", "--host", node["hostId"]])
    before = json.loads(subprocess.check_output(ssh + [inspect_cmd], input=driver.read_bytes(), timeout=20))
    require(Path(before["core"]).parent.name == args.previous, "wrong_existing_core_revision")
    candidate = args.binary.read_bytes()
    require(digest(candidate) == args.binary_sha256, "candidate_image_mismatch")
    contract = {"run": uuid.uuid4().hex, "hostId": node["hostId"], "unit": UNIT,
                "fleetDir": node["fleetDir"], "previousSha": args.fleet_revision,
                "candidateSha": args.source, "descriptor": node, "descriptorDigest": pin}
    target = deployment_target(node)
    require(not os.environ.get("AGENT_HERDER_EMERGENCY_UNMERGED_ROLLOUT"), "emergency_override_refused")
    with ReleaseGate(str(args.proof), state_path=str(args.ledger), target=target,
                     require_target_lease=True) as gate:
        require(not (gate.check() or {}).get("disabled"), "lease_enforcement_disabled")
        gate.candidate_descends_from(args.fleet_revision, args.source)
        stage = subprocess.check_output(ssh + ["umask 077; mktemp -d /tmp/herder-release.XXXXXXXX"],
                                        text=True, timeout=15).strip()
        require(re.fullmatch(r"/tmp/herder-release\.[A-Za-z0-9]{8}", stage), "invalid_remote_stage")
        args.receipt_dir.mkdir(mode=0o700)
        durable_write(args.receipt_dir / "intent.json",
                      json.dumps({"node": args.node, "stage": stage, "before": before,
                                  "source": args.source, "candidateCoreSha256": args.binary_sha256}).encode(), 0o600)
        with tempfile.TemporaryDirectory() as directory:
            packet = Path(directory)
            durable_write(packet / "contract.json", json.dumps(contract).encode(), 0o600)
            durable_write(packet / "plan.json", json.dumps({"sourceSha": args.source, "before": before,
                          "candidateCoreSha256": args.binary_sha256}).encode(), 0o600)
            durable_write(packet / "herder_native_stdio", candidate, 0o500)
            modules = [driver.with_name(name) for name in
                       ("remote_release_gate.py", "main_guard.py", "deployment_config.py")]
            subprocess.run(["scp", "-q", *ssh_options, "-P", port, *map(str, modules),
                            str(driver), *map(str, packet.iterdir()), address + ":" + stage + "/"],
                           check=True, timeout=90)
        remote = shlex.join([node["pythonBin"], "-B", stage + "/" + driver.name, "remote-apply",
                             "--contract", stage + "/contract.json", "--packet", stage])
        rc = run_authorized_ssh(ssh + [remote], gate, contract)
        require(rc == 0, "remote_apply_refused_or_rolled_back")
        after = json.loads(subprocess.check_output(ssh + [inspect_cmd], input=driver.read_bytes(), timeout=20))
        require(after["coreSha256"] == args.binary_sha256 and after["profileSha256"] == before["profileSha256"]
                and after["schedulerStart"] != before["schedulerStart"], "post_cutover_readback_mismatch")
        durable_write(args.receipt_dir / "installed.json", json.dumps(after).encode(), 0o600)
        print(json.dumps(after, sort_keys=True))



def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)
    inspect = sub.add_parser("inspect")
    inspect.add_argument("--host", required=True, choices=HOSTS)
    remote = sub.add_parser("remote-apply")
    remote.add_argument("--contract", type=Path, required=True)
    remote.add_argument("--packet", type=Path, required=True)
    deploy = sub.add_parser("apply")
    deploy.add_argument("--node", required=True, choices=("server-44", "server-88"))
    for name in ("config", "registration", "proof", "ledger", "binary", "receipt-dir"):
        deploy.add_argument("--" + name, required=True, type=Path)
    for name in ("source", "previous", "fleet-revision", "binary-sha256"):
        deploy.add_argument("--" + name, required=True)
    args = parser.parse_args()
    if args.command == "apply":
        controller(args)
        return
    if args.command == "inspect":
        print(json.dumps(snapshot(args.host), sort_keys=True), flush=True)
        return
    from remote_release_gate import RemoteReleaseGate, remote_frames
    contract = json.loads(args.contract.read_bytes())
    plan = json.loads((args.packet / "plan.json").read_bytes())
    with RemoteReleaseGate(contract, remote_frames()) as gate:
        print(json.dumps(apply(gate, plan, args.packet), sort_keys=True), flush=True)


if __name__ == "__main__":
    os.umask(0o077)
    main()
