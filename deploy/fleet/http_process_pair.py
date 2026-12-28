"""Pure admission rules for an optional immutable HTTP process-runtime pair.

Filesystem, profile and process observations are supplied by the deployment
adapters. This module does not read files, environment, time or authority state.
"""
from __future__ import annotations

from pathlib import PurePosixPath
import re
from typing import NamedTuple


def group_empty(events: list[str] | None, directory_exists: bool) -> bool:
    if events is None:
        return not directory_exists
    return [line for line in events if line.startswith("populated")] == ["populated 0"]


def port_ready(port: int, available: bool) -> bool:
    return type(port) is int and 1 <= port <= 65535 and available


def recoverable(phase: str, observed: tuple, previous: tuple, candidate: tuple) -> bool:
    if phase == "stop_candidate":
        return observed == candidate
    if phase == "confirm_previous_stop":
        return observed == previous
    # Install order is drop-in, config, symlink. Reject unrelated combinations.
    return phase == "restore" and observed in (
        previous, (previous[0], candidate[1], previous[2]),
        (candidate[0], candidate[1], previous[2]), candidate,
    )


def require(condition: bool, reason: str) -> None:
    if not condition:
        raise ValueError("process_pair_" + reason)


def fields(value: object, required: tuple[str, ...], optional: tuple[str, ...] = ()) -> None:
    require(isinstance(value, dict), "object_required")
    require(set(required) <= set(value) <= set(required) | set(optional), "unknown_or_missing_field")


def text(value: object, maximum: int = 4096) -> None:
    require(isinstance(value, str) and 0 < len(value) <= maximum
            and all(ord(c) >= 32 for c in value), "invalid_text")


def number(value: object, minimum: int = 0, maximum: int = 2 ** 64 - 1) -> None:
    require(type(value) is int and minimum <= value <= maximum, "invalid_number")


def absolute(value: object) -> str:
    text(value)
    path = PurePosixPath(value)
    require(path.is_absolute() and str(path) == value and ".." not in path.parts
            and not any(c.isspace() or c in "\\\"'%$" for c in value), "unsafe_path")
    return value


def digest(value: object) -> None:
    require(isinstance(value, str) and re.fullmatch(r"[a-f0-9]{64}", value) is not None, "invalid_digest")


def overlaps(left: str, right: str) -> bool:
    a, b = PurePosixPath(left), PurePosixPath(right)
    return a == b or a in b.parents or b in a.parents


def directory_identity(value: object) -> None:
    fields(value, ("path", "device", "inode"))
    absolute(value["path"]); number(value["device"]); number(value["inode"], 1)


def private_object(path: str, observations: dict, uid: int, kind: str, *, root_owner: bool = False) -> dict:
    observed = observations.get(path, {})
    require(observed.get("kind") == kind and observed.get("canonical") == path, "noncanonical_or_missing_object")
    require(observed.get("uid") in ({0, uid} if root_owner else {uid}), "foreign_owner")
    mode = observed.get("mode")
    require(type(mode) is int and mode & 0o022 == 0, "writable_by_others")
    return observed


def pinned_file(path: str, expected: str, observations: dict, uid: int, *, executable: bool = False,
                root_owner: bool = False) -> None:
    digest(expected)
    observed = private_object(path, observations, uid, "file", root_owner=root_owner)
    require(observed.get("sha256") == expected, "file_digest_changed")
    require(not executable or observed["mode"] & 0o111 != 0, "worker_not_executable")


def captured_roots(config: dict, observations: dict, uid: int) -> dict:
    result = {}
    for label, path in (("execution_root", config["execution_root"]),
                        ("resources_root", config["resources"]["root"])):
        observed = private_object(path, observations, uid, "directory")
        result[label] = {"path": path, "device": observed["device"], "inode": observed["inode"]}
        directory_identity(result[label])
    return result


def profile_binding(binding: dict) -> None:
    fields(binding, ("path", "resolved_path", "device", "inode", "uid", "mode", "size",
                     "mtime_ns", "ctime_ns", "sha256", "links"))
    absolute(binding["path"]); absolute(binding["resolved_path"]); digest(binding["sha256"])
    for key in ("device", "inode", "uid", "mode", "size"):
        number(binding[key], 1 if key == "inode" else 0)
    for key in ("mtime_ns", "ctime_ns"):
        require(isinstance(binding[key], str) and re.fullmatch(r"[0-9]{1,20}", binding[key]) is not None,
                "invalid_profile_timestamp")
    require(isinstance(binding["links"], list) and len(binding["links"]) <= 40, "invalid_profile_links")
    for link in binding["links"]:
        fields(link, ("path", "target", "device", "inode", "uid", "ctime_ns"))
        absolute(link["path"]); text(link["target"])
        for key in ("device", "inode", "uid"):
            number(link[key], 1 if key == "inode" else 0)
        require(isinstance(link["ctime_ns"], str) and re.fullmatch(r"[0-9]{1,20}", link["ctime_ns"]) is not None,
                "invalid_profile_timestamp")


def lasting(binding: dict) -> dict:
    """What makes a profile the same one: its path, where the links lead, mode and content.

    Owners, inodes and times change with a chown, a copy or a restored backup that changes nothing else, and must
    not stand between a running release and its next rollout or its way back. Who may own them now is asked by
    validate_profile.
    """
    return {**{key: binding[key] for key in ("path", "resolved_path", "mode", "size", "sha256")},
            "links": [{key: link[key] for key in ("path", "target")} for link in binding["links"]]}


def same_manifest(left: dict, right: dict) -> bool:
    def comparable(manifest):
        runtime = manifest.get("process_runtime")
        if runtime is None:
            return manifest
        return {**manifest, "process_runtime": {**runtime, "owner_profiles": [lasting(b) for b in runtime["owner_profiles"]]}}
    return comparable(left) == comparable(right)


def validate_profile(profile: dict, observations: dict, uid: int) -> None:
    binding = profile.get("binding")
    profile_binding(binding)
    require((profile["path"], profile["sha256"]) == (binding["path"], binding["sha256"]), "profile_binding_changed")
    observed = observations.get(profile["path"], {})
    require(observed.get("profile_binding") == binding, "profile_binding_changed")
    target = binding["resolved_path"]
    pinned_file(target, binding["sha256"], {target: observed}, uid, root_owner=True)
    require(all(observed.get(key) == binding[key] for key in
                ("device", "inode", "uid", "mode", "size", "mtime_ns", "ctime_ns")), "profile_identity_changed")
    require(all(link["uid"] in (0, uid) for link in binding["links"]), "foreign_profile_link_owner")


def validate_remote(executor: dict, node: str) -> None:
    fields(executor, ("executor_ref", "node_ref", "transport", "worker", "worker_sha256",
                      "endpoint_config", "endpoint_config_sha256", "execution_root", "root_device",
                      "root_inode", "max_runtime_ms", "deadline_capability"))
    text(executor["executor_ref"], 128); text(executor["node_ref"], 256)
    require(executor["node_ref"] != node, "remote_is_local")
    number(executor["root_device"]); number(executor["root_inode"], 1)
    number(executor["max_runtime_ms"], 1000, 86_400_000)
    require(executor["deadline_capability"] in ("linux_boot_watchdog_v1", "unsupported"), "unknown_deadline_capability")
    for key in ("worker", "endpoint_config", "execution_root"):
        absolute(executor[key])
    for key in ("worker_sha256", "endpoint_config_sha256"):
        digest(executor[key])
    transport = executor["transport"]
    fields(transport, ("node_binary", "node_sha256", "bridge", "bridge_sha256", "fleet_mesh_config",
                       "credential_pin", "target"))
    text(transport["target"], 256)
    for key in ("node_binary", "bridge", "fleet_mesh_config"):
        absolute(transport[key])
    for key in ("node_sha256", "bridge_sha256", "credential_pin"):
        digest(transport[key])


def validate_shape(config: dict) -> None:
    fields(config, ("version", "node_ref", "worker", "execution_root", "resources", "administrators"),
           ("remote_executors", "scratch_policy"))
    number(config["version"], 1, 1); text(config["node_ref"], 256)
    absolute(config["worker"]); absolute(config["execution_root"])
    authority = config["resources"]
    fields(authority, ("storage_id", "authority_node", "root", "schema", "route"))
    for key in ("storage_id", "authority_node", "schema"):
        text(authority[key])
    absolute(authority["root"])
    require(authority["route"] == {"type": "local"}, "unsupported_resource_route")
    require(authority["authority_node"] == config["node_ref"], "resource_node_mismatch")
    require(not overlaps(config["execution_root"], authority["root"]), "state_roots_overlap")
    admins = config["administrators"]
    require(isinstance(admins, list) and bool(admins), "administrators_required")
    for admin in admins:
        text(admin)
    require(len(admins) == len(set(admins)), "duplicate_administrator")
    executors = config.get("remote_executors", [])
    require(isinstance(executors, list), "invalid_remote_executors")
    for executor in executors:
        validate_remote(executor, config["node_ref"])
    require(len({e["executor_ref"] for e in executors}) == len(executors)
            and len({(e["node_ref"], e["execution_root"]) for e in executors}) == len(executors), "duplicate_remote_executor")
    policy = config.get("scratch_policy")
    if policy is None:
        return
    fields(policy, ("version", "policy_ref", "execution_store", "scratch_root", "minimum_available_bytes",
                    "max_task_bytes", "max_reserved_bytes", "retention_hours", "marker_program", "marker_sha256"))
    number(policy["version"], 1, 1); text(policy["policy_ref"], 128)
    directory_identity(policy["execution_store"]); directory_identity(policy["scratch_root"])
    require(policy["execution_store"]["path"] == config["execution_root"], "execution_store_mismatch")
    root = policy["scratch_root"]["path"]
    require(PurePosixPath(root).parts[-2:] == (".tmp", "expiring"), "scratch_root_suffix")
    require(not overlaps(root, config["execution_root"]) and not overlaps(root, authority["root"]), "scratch_overlaps_state")
    require(policy["scratch_root"]["device"] == policy["execution_store"]["device"], "scratch_device_mismatch")
    number(policy["minimum_available_bytes"]); number(policy["max_task_bytes"], 1)
    number(policy["max_reserved_bytes"], policy["max_task_bytes"]); number(policy["retention_hours"], 0, 168)
    absolute(policy["marker_program"]); digest(policy["marker_sha256"])
    require(not overlaps(root, policy["marker_program"]), "marker_in_scratch")


def validate_config(config: dict, profiles: list[dict], observations: dict, uid: int,
                    release: str | None = None) -> dict:
    validate_shape(config)
    require(bool(profiles) and len({p["path"] for p in profiles}) == len(profiles), "profiles_required")
    principals = {p["principal"] for p in profiles if p["node_ref"] == config["node_ref"]}
    require(set(config["administrators"]) <= principals, "administrator_not_selected")
    for profile in profiles:
        validate_profile(profile, observations, uid)
    roots = captured_roots(config, observations, uid)
    if release is not None:
        absolute(release)
        require(all(not overlaps(release, root["path"]) for root in roots.values()), "release_overlaps_state")
    store_path = config["execution_root"] + "/store.json"
    store = observations.get(store_path, {"kind": "missing"})
    if store["kind"] == "missing":
        require(observations[config["execution_root"]].get("empty") is True, "unidentified_execution_store")
    else:
        private_object(store_path, observations, uid, "file")
        fields(store.get("json"), ("schema_version", "node_ref"))
        number(store["json"]["schema_version"], 1, 1)
        require(store.get("json") == {"schema_version": 1, "node_ref": config["node_ref"]}, "execution_store_node_changed")
    authority = config["resources"]
    marker_path = authority["root"] + "/storage.json"
    marker = observations.get(marker_path, {"kind": "missing"})
    require(marker["kind"] != "missing", "resource_authority_unprovisioned")
    private_object(marker_path, observations, uid, "file")
    require(marker.get("json") == {"schema": authority["schema"], "storage_id": authority["storage_id"]}, "resource_authority_changed")
    policy = config.get("scratch_policy")
    existing_path = config["execution_root"] + "/scratch-policy.json"
    existing = observations.get(existing_path, {"kind": "missing"})
    if existing["kind"] != "missing":
        private_object(existing_path, observations, uid, "file")
        validate_shape(dict(config, scratch_policy=existing.get("json")))
        require(policy is not None and existing.get("json") == policy, "enrolled_policy_changed")
    if policy is not None:
        for identity in (policy["execution_store"], policy["scratch_root"]):
            observed = private_object(identity["path"], observations, uid, "directory")
            require((observed.get("device"), observed.get("inode")) == (identity["device"], identity["inode"]), "directory_identity_changed")
        if release is not None:
            require(not overlaps(release, policy["scratch_root"]["path"]), "release_in_scratch")
        pinned_file(policy["marker_program"], policy["marker_sha256"], observations, uid, root_owner=True)
    for executor in config.get("remote_executors", []):
        transport = executor["transport"]
        pinned_file(transport["node_binary"], transport["node_sha256"], observations, uid, root_owner=True)
        pinned_file(transport["bridge"], transport["bridge_sha256"], observations, uid, root_owner=True)
        private_object(transport["fleet_mesh_config"], observations, uid, "file")
    return config


def manifest_pair(manifest: dict, release: str) -> dict | None:
    if "process_runtime" not in manifest:
        return None
    runtime = manifest["process_runtime"]
    fields(runtime, ("version", "source_sha", "worker", "worker_sha256", "config", "config_sha256",
                     "owner_profiles", "root_identities"))
    number(runtime["version"], 1, 1)
    require(isinstance(runtime["source_sha"], str) and re.fullmatch(r"[a-f0-9]{40}", runtime["source_sha"]) is not None
            and runtime["source_sha"] == manifest.get("source_sha"), "source_revision_mismatch")
    absolute(release)
    require(runtime["worker"] == release + "/herder_process_worker"
            and runtime["config"] == release + "/process-config.json", "artifact_outside_release")
    digest(runtime["worker_sha256"]); digest(runtime["config_sha256"])
    require(isinstance(runtime["owner_profiles"], list) and bool(runtime["owner_profiles"]), "profiles_required")
    for profile in runtime["owner_profiles"]:
        profile_binding(profile)
    fields(runtime["root_identities"], ("execution_root", "resources_root"))
    for identity in runtime["root_identities"].values():
        directory_identity(identity)
    return runtime


def validate_pair(manifest: dict, release: str, config: dict | None, profiles: list[dict],
                  observations: dict, uid: int) -> dict | None:
    runtime = manifest_pair(manifest, release)
    if runtime is None:
        require(config is None, "undeclared_configuration")
        return None
    require(isinstance(config, dict) and config.get("worker") == runtime["worker"], "config_worker_mismatch")
    require([lasting(b) for b in runtime["owner_profiles"]] == [lasting(p["binding"]) for p in profiles],
            "profile_binding_changed")
    pinned_file(runtime["worker"], runtime["worker_sha256"], observations, uid, executable=True)
    pinned_file(runtime["config"], runtime["config_sha256"], observations, uid)
    validate_config(config, profiles, observations, uid, release)
    require(captured_roots(config, observations, uid) == runtime["root_identities"], "authority_root_identity_changed")
    return config


def preserve_authority(previous: dict | None, selected: dict | None, *, restoring: bool = False) -> None:
    # Only an exact previously completed rollback snapshot may restore absence.
    if previous is None or restoring:
        return
    require(selected is not None, "enrollment_would_be_dropped")
    for key in ("version", "node_ref", "execution_root", "resources", "administrators", "remote_executors"):
        default = [] if key == "remote_executors" else None
        require(previous.get(key, default) == selected.get(key, default), "existing_authority_changed")
    if previous.get("scratch_policy") is not None:
        require(previous["scratch_policy"] == selected.get("scratch_policy"), "existing_scratch_policy_changed")


def command_prefix(runtime: dict | None) -> str:
    return "" if runtime is None else "/usr/bin/env HERDER_PROCESS_CONFIG=" + absolute(runtime["config"]) + " "


def parse_launch(command: bytes, binary: str) -> dict:
    lines = command.decode().splitlines()
    if len(lines) != 4 or lines[:3] != ["[Service]", "ExecStartPre=", "ExecStart="]:
        raise ValueError("rust_launch_snapshot_invalid")
    line = lines[-1]; selected = None
    if line.startswith("ExecStart=/usr/bin/env "):
        match = re.fullmatch(r"ExecStart=/usr/bin/env HERDER_PROCESS_CONFIG=([^\s]+) (.+)", line)
        if match is None:
            raise ValueError("rust_launch_snapshot_invalid")
        selected = absolute(match[1]); line = "ExecStart=" + match[2]
    match = re.fullmatch(re.escape("ExecStart=" + binary + " --listen 127.0.0.1:")
                         + r"([0-9]+) ((?:--trusted-owner-profile [^\s]+ )*) *"
                         r"(?:--owner-profile-list ([^\s]+) )?"
                         r"(?:--auth-config ([^\s]+) )?--web-root ([^\s]+) --public-origin ([^\s]+)", line)
    if match is None or not 0 < int(match[1]) <= 65535:
        raise ValueError("rust_launch_snapshot_invalid")
    return {"port": int(match[1]), "profiles": re.findall(r"--trusted-owner-profile ([^\s]+)", match[2]),
            "owner_list": match[3], "auth_config": match[4], "web_root": match[5], "public_origin": match[6],
            "process_config": selected}


def validate_launch_selection(runtime: dict | None, launch: dict) -> None:
    require(launch["process_config"] == (runtime["config"] if runtime else None), "launch_selection_mismatch")
    if runtime is not None:
        require(launch["profiles"] == [p["path"] for p in runtime["owner_profiles"]], "launch_profiles_mismatch")


RUNNER_PROFILE = re.compile(r"(.*/profile-chatgpt-[a-z0-9]+-srv)-[0-9a-f]{64}\.json")


def only_runner_profile_swap(previous: list[str], selected: list[str]) -> bool:
    """Pure: the lists differ only in content-addressed ChatGPT runner profiles of the same instance."""
    if len(previous) != len(selected):
        return False
    for old, new in zip(previous, selected):
        if old == new:
            continue
        a, b = RUNNER_PROFILE.fullmatch(old), RUNNER_PROFILE.fullmatch(new)
        if not (a and b and a[1] == b[1]):
            return False
    return True


def appended_profiles_only(previous: list[str], selected: list[str], added: list[str]) -> bool:
    """Pure: selected is previous (runner swaps allowed) followed by exactly the explicitly named new profiles."""
    if not added or len(set(added)) != len(added) or not all(p.startswith("/") for p in added):
        return False
    if set(added) & set(previous) or len(selected) != len(previous) + len(added):
        return False
    return selected[len(previous):] == list(added) and only_runner_profile_swap(previous, selected[:len(previous)])


def named_additions(args) -> list[str]:
    """Pure: owner profiles the operator explicitly allowed to be appended (--add-owner-profile)."""
    return [str(p) for p in getattr(args, "add_owner_profiles", None) or []]


class ProfileSwap(NamedTuple):
    """One operator-named replacement of an owner profile, with the facts the edge verified."""
    old: str
    new: str
    name_matches_content: bool
    same_instance: bool


def parse_swaps(values: list[str] | None) -> list[tuple[str, str]]:
    """Pure: ``OLD=NEW`` operands, both absolute and different, each old path named once."""
    pairs = []
    for value in values or []:
        old, separator, new = value.partition("=")
        if not (separator and old.startswith("/") and new.startswith("/") and old != new):
            raise ValueError("process_pair_swap_argument_invalid")
        pairs.append((old, new))
    if len({old for old, _ in pairs}) != len(pairs) or len({new for _, new in pairs}) != len(pairs):
        raise ValueError("process_pair_swap_argument_invalid")
    return pairs


def swapped_profiles_only(previous: list[str], selected: list[str], swaps: list[ProfileSwap]) -> bool:
    """Pure: same list, only the named verified pairs (and content-addressed runner swaps) differ; every pair is used."""
    if len(previous) != len(selected) or not swaps:
        return False
    named = {(swap.old, swap.new): swap for swap in swaps}
    used = set()
    for old, new in zip(previous, selected):
        swap = named.get((old, new))
        if swap is None and only_runner_profile_swap([old], [new]):
            continue
        if swap is None or not (swap.name_matches_content and swap.same_instance):
            return False
        used.add((old, new))
    return used == set(named)


def preserve_launch_settings(previous: dict, selected: dict, added: list[str] | tuple = (),
                             swaps: list[ProfileSwap] | tuple = (), dropped: list[str] | tuple = ()) -> None:
    for key in ("port", "auth_config", "web_root", "public_origin"):
        require(previous[key] == selected[key], "public_configuration_changed")
    require(not (added and swaps), "public_configuration_changed")
    # A profile leaves the start only when the operator names it (--drop-owner-profile).
    before = [p for p in previous["profiles"] if p not in dropped]
    require(len(before) + len(dropped) == len(previous["profiles"]), "public_configuration_changed")
    require(not set(dropped) & set(selected["profiles"]), "public_configuration_changed")
    if swaps:
        allowed = swapped_profiles_only(before, selected["profiles"], list(swaps))
    elif added:
        allowed = appended_profiles_only(before, selected["profiles"], list(added))
    else:
        allowed = only_runner_profile_swap(before, selected["profiles"])
    require(allowed, "public_configuration_changed")
