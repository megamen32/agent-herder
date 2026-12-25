#!/usr/bin/env python3
"""Change the adapters of a running herder-http without restarting it.

update: a new herder_native_stdio runner for running instances; add: a new profile served from the list;
rollback: put a saved list copy back. The default is a dry plan; --apply acts. Every apply saves the
previous list as `<list>.<utc>.bak` and waits for `<list>.status.json`; failed or needs_restart puts the
previous list back (unless --keep-on-failure). The herder must already run with --owner-profile-list.
"""
from __future__ import annotations

import argparse
from dataclasses import dataclass
import datetime
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import time
from typing import Callable

sys.path.insert(0, str(Path(__file__).resolve().parent))
import browser_runner_rollout as runners
import owner_list as lists

DEFAULT_UNIT = "agent-herder.service"
NO_LIST = ("the running herder has no --owner-profile-list; restart it once with the flag first "
           "(see deploy/systemd/agent-herder-http.md)")
MAX_PROFILE_BYTES = 65536


# ---- pure decisions -------------------------------------------------------------------------------

def owner_fields(data: bytes) -> dict:
    """instance, executable and whether the profile names an AHAP script (the runner lives outside)."""
    profile = json.loads(data)
    owner = profile.get("owner") if isinstance(profile, dict) else None
    if not isinstance(owner, dict) or not isinstance(owner.get("instance"), str):
        raise ValueError("owner_profile_invalid")
    return {"instance": owner["instance"], "executable": owner.get("executable"),
            "ahap": bool(owner.get("ahap_script"))}


def retarget(data: bytes, executable: str) -> bytes:
    """The same profile with only owner.executable changed; the rest is kept as parsed."""
    profile = json.loads(data)
    profile["owner"]["executable"] = executable
    rendered = json.dumps(profile, separators=(",", ":"), ensure_ascii=False).encode()
    if len(rendered) > MAX_PROFILE_BYTES:
        raise ValueError("owner_profile_oversized")
    return rendered


def snapshot_name(instance: str, data: bytes) -> str:
    """Content-addressed: the same bytes always get the same name, different bytes never collide."""
    return f"profile-{instance}-{hashlib.sha256(data).hexdigest()}.json"


def select_instances(served: list[tuple[str, str | None, bool]], runner_of: dict[str, str], runner_name: str,
                     requested: list[str] | None) -> list[str]:
    """served: (instance, executable, has AHAP script) per effective profile; runner_of: what herder says of
    each runner (swappable, leased, none). Automatic selection takes the swappable instances whose
    executable has the new runner's file name."""
    if requested is None:
        return [name for name, executable, ahap in served
                if runner_of.get(name) == "swappable" and not ahap and executable and Path(executable).name == runner_name]
    known = {name: ahap for name, _, ahap in served}
    for name in requested:
        if name not in known:
            raise ValueError(f"instance_not_served: {name}")
        if known[name]:
            raise ValueError(f"instance_has_ahap_script: {name}")
        if runner_of.get(name) != "swappable":
            raise ValueError(f"instance_needs_restart: {name}: runner is {runner_of.get(name, 'unknown')}")
    return list(dict.fromkeys(requested))


def add_plan(listed: list[str], served: dict[str, str], path: str, instance: str) -> list[str] | None:
    """The list with `path` appended; None when it is already listed. Refuses an instance another path serves."""
    if instance in served and served[instance] != path:
        raise ValueError(f"instance_served_by_other_path: {instance}")
    if path in listed:
        return None
    return listed + [path]


def verify_children(pid_before: int, pid_now: int, children: dict[str, tuple[int, str]],
                    expected: dict[str, str], required: bool) -> str | None:
    """None when MainPID is unchanged and every expected runner child runs the expected sha256.
    A missing child is a failure only when `required` (update targets are always running)."""
    if pid_now != pid_before:
        return "herder MainPID changed"
    for name, sha in sorted(expected.items()):
        if name not in children:
            if required:
                return f"{name}: no live runner child"
            continue
        if children[name][1] != sha:
            return f"{name}: runner sha256 differs"
    return None


def rollback_expected(current: dict[str, str], desired: dict[str, str]) -> dict[str, str]:
    """Instance -> executable the herder must report after a rollback: the desired ones that differ now."""
    return {name: executable for name, executable in desired.items() if current.get(name) != executable}


# ---- edges ----------------------------------------------------------------------------------------

def file_digest(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


@dataclass(frozen=True)
class Env:
    main_pid: Callable[[str], int]
    tokens: Callable[[int], list[str]]
    children: Callable[[int], dict[str, tuple[int, str]]]
    read_status: Callable[[Path], dict[str, dict]]
    sleep: Callable[[float], None]
    now: Callable[[], float]
    wall_ms: Callable[[], int]
    stamp: Callable[[], str]


def real_main_pid(unit: str) -> int:
    result = subprocess.run(["systemctl", "--user", "show", unit, "-p", "MainPID", "--value"],
                            capture_output=True, text=True, check=True, timeout=10)
    pid = int(result.stdout.strip() or 0)
    if pid <= 0:
        raise ValueError(f"unit_not_running: {unit}")
    return pid


def real_tokens(pid: int) -> list[str]:
    return [item.decode() for item in Path(f"/proc/{pid}/cmdline").read_bytes().split(b"\0") if item]


def real_children(pid: int) -> dict[str, tuple[int, str]]:
    """Live children of herder that carry `--instance NAME`: name -> (pid, sha256 of their executable)."""
    found: dict[str, tuple[int, str]] = {}
    for task in Path(f"/proc/{pid}/task").iterdir():
        try:
            child_pids = (task / "children").read_text().split()
        except FileNotFoundError:
            continue
        for child in child_pids:
            try:
                args = [item.decode() for item in Path(f"/proc/{child}/cmdline").read_bytes().split(b"\0")]
                if "--instance" not in args:
                    continue
                name = args[args.index("--instance") + 1]
                found.setdefault(name, (int(child), file_digest(Path(f"/proc/{child}/exe"))))
            except (FileNotFoundError, IndexError, ProcessLookupError):
                continue
    return found


def real_read_status(path: Path) -> dict[str, dict]:
    try:
        return lists.parse_status(path.read_bytes())
    except (OSError, ValueError, KeyError, TypeError):
        return {}


def real_env() -> Env:
    return Env(real_main_pid, real_tokens, real_children, real_read_status, time.sleep, time.monotonic,
               lambda: int(time.time() * 1000),
               lambda: datetime.datetime.now(datetime.timezone.utc).strftime("%Y%m%dT%H%M%SZ"))


def read_profile(path: Path) -> bytes:
    runners.trusted(path, private=True)
    return path.read_bytes()


def real_path(path: Path) -> Path:
    """The same file name in the directory behind any links."""
    return path.parent.resolve(strict=True) / path.name


def read_served(path: Path) -> bytes:
    """A profile herder already serves. Its directory may be reached through a link, as herder allows;
    the file itself may not be one. The checks run on the real path."""
    return read_profile(real_path(path))


@dataclass(frozen=True)
class Loaded:
    pid: int
    list_path: Path
    listed_bytes: bytes
    listed: list[str]
    args: list[str]
    docs: dict[str, bytes]
    instance_of: dict[str, str]
    effective: list[str]


def load(env: Env, unit: str) -> Loaded:
    pid = env.main_pid(unit)
    tokens = env.tokens(pid)
    list_text = lists.flag_value(tokens)
    if list_text is None:
        raise ValueError(NO_LIST)
    list_path = Path(list_text)
    runners.trusted(list_path, private=True)
    listed_bytes = list_path.read_bytes()
    listed = lists.parse_list(listed_bytes)
    args = [tokens[i + 1] for i, token in enumerate(tokens[:-1]) if token == "--trusted-owner-profile"]
    docs = {path: read_served(Path(path)) for path in dict.fromkeys(args + listed)}
    instance_of = {path: owner_fields(data)["instance"] for path, data in docs.items()}
    return Loaded(pid, list_path, listed_bytes, listed, args, docs, instance_of,
                  lists.merge(args, listed, instance_of))


def status_path(list_path: Path) -> Path:
    return list_path.with_name(list_path.name + ".status.json")


def require_same_list(loaded: Loaded) -> None:
    """Under the lock: the plan was made for the list as it was read."""
    if loaded.list_path.read_bytes() != loaded.listed_bytes:
        raise ValueError("owner_list_changed")


def await_status(env: Env, status: Path, expected: dict[str, str], timeout: float,
                 since_ms: int, profiles: tuple[str, ...] = ()) -> tuple[str, str | None]:
    started = env.now()
    while True:
        verdict, reason = lists.status_verdict(env.read_status(status), expected, since_ms, profiles)
        if verdict != "wait":
            return verdict, reason
        if env.now() - started >= timeout:
            return "timeout", "no current status before the timeout"
        env.sleep(1.0)


def settle(env: Env, unit: str, loaded: Loaded, new_list: bytes, expected_new: dict[str, str],
           expected_old: dict[str, str], expected_sha: dict[str, str], required: bool,
           timeout: float, keep: bool, backup: Path, rollback: str,
           profiles: tuple[str, ...]) -> dict:
    """Write the new list, wait for the status and the live children, restore the old list on any failure."""
    status = status_path(loaded.list_path)
    since = env.wall_ms()
    lists.write_private(loaded.list_path, new_list)
    verdict, reason = await_status(env, status, expected_new, timeout, since, profiles)
    if verdict == "done":
        reason = verify_children(loaded.pid, env.main_pid(unit), env.children(loaded.pid),
                                 expected_sha, required)
        verdict = "done" if reason is None else "failed"
    if verdict == "done":
        return {"state": "completed", "mainpid": loaded.pid, "backup": str(backup), "rollback": rollback}
    result = {"state": "failed", "reason": reason, "mainpid": loaded.pid, "backup": str(backup),
              "rollback": rollback}
    if keep:
        return {**result, "state": "failed_kept"}
    since = env.wall_ms()
    lists.write_private(loaded.list_path, loaded.listed_bytes)
    restored, why = await_status(env, status, expected_old, timeout, since)
    return {**result, "state": "restored" if restored == "done" else "restore_failed",
            "restore": why or restored}


def rollback_command(script: str, backup: Path) -> str:
    return f"python3 {script} rollback --to {backup} --apply"


def update(env: Env, unit: str, runner: Path, new_sha: str, requested: list[str] | None, apply: bool,
           timeout: float, keep: bool) -> dict:
    runners.trusted(runner)
    if file_digest(runner) != new_sha:
        raise ValueError("runner_digest_mismatch")
    loaded = load(env, unit)
    rows = env.read_status(status_path(loaded.list_path))
    if not rows:
        raise ValueError("owner_status_missing: herder has not written the status of its list yet")
    served = [(loaded.instance_of[p], owner_fields(loaded.docs[p])["executable"],
               owner_fields(loaded.docs[p])["ahap"]) for p in loaded.effective]
    names = select_instances(served, {name: row.get("runner", "unknown") for name, row in rows.items()}, runner.name, requested)
    targets, old_exec, changes = {}, {}, {}
    for name in names:
        path = next(p for p in loaded.effective if loaded.instance_of[p] == name)
        old_exec[name] = owner_fields(loaded.docs[path])["executable"]
        if old_exec[name] == str(runner):
            continue
        data = retarget(loaded.docs[path], str(runner))
        targets[name] = str(Path(path).with_name(snapshot_name(name, data)))
        changes[name] = data
    if not targets:
        return {"state": "unchanged", "mainpid": loaded.pid, "instances": names}
    new_list = lists.render_list(lists.replace_instances(loaded.listed, loaded.instance_of, targets))
    plan = {"unit": unit, "list": str(loaded.list_path), "mainpid": loaded.pid,
            "instances": {n: {"from": old_exec[n], "to": str(runner), "profile": str(targets[n])} for n in targets}}
    if not apply:
        return {"state": "planned", **plan}
    with lists.ListLock(loaded.list_path):
        require_same_list(loaded)
        for name, path in targets.items():
            # Written and checked behind a link; the list keeps the name that `database` and `gate` use.
            runners.snapshot(real_path(Path(path)), changes[name], lists.write_private)
        backup = lists.save_backup(loaded.list_path, env.stamp())
        script = str(Path(__file__).resolve())
        return {**plan, **settle(
            env, unit, loaded, new_list,
            expected_new={n: str(runner) for n in targets},
            expected_old={n: old_exec[n] for n in targets},
            expected_sha={n: new_sha for n in targets},
            required=True, timeout=timeout, keep=keep, backup=backup,
            rollback=rollback_command(script, backup), profiles=tuple(targets.values()))}


def add(env: Env, unit: str, profile: Path, apply: bool, timeout: float, keep: bool) -> dict:
    data = read_profile(profile)
    fields = owner_fields(data)
    executable = Path(fields["executable"] or "")
    loaded = load(env, unit)
    served = {loaded.instance_of[p]: p for p in loaded.effective}
    new_list = add_plan(loaded.listed, served, str(profile), fields["instance"])
    if new_list is None:
        return {"state": "unchanged", "mainpid": loaded.pid, "list": str(loaded.list_path)}
    plan = {"unit": unit, "list": str(loaded.list_path), "mainpid": loaded.pid,
            "instances": {fields["instance"]: {"executable": fields["executable"], "profile": str(profile)}}}
    if not apply:
        return {"state": "planned", **plan}
    with lists.ListLock(loaded.list_path):
        require_same_list(loaded)
        backup = lists.save_backup(loaded.list_path, env.stamp())
        sha = file_digest(executable) if executable.is_file() else None
        return {**plan, **settle(
            env, unit, loaded, lists.render_list(new_list),
            expected_new={fields["instance"]: fields["executable"]},
            expected_old={}, expected_sha={fields["instance"]: sha} if sha else {},
            required=False, timeout=timeout, keep=keep, backup=backup,
            rollback=rollback_command(str(Path(__file__).resolve()), backup), profiles=(str(profile),))}


def rollback(env: Env, unit: str, backup: Path, apply: bool, timeout: float) -> dict:
    match = lists.BACKUP_NAME.fullmatch(backup.name)
    if match is None:
        raise ValueError("backup_name_invalid")
    list_path = backup.with_name(match[1])
    desired_listed = lists.parse_list(backup.read_bytes())
    loaded = load(env, unit)
    if loaded.list_path != list_path:
        raise ValueError("backup_is_not_the_running_list")
    desired_docs = {p: read_served(Path(p)) for p in dict.fromkeys(loaded.args + desired_listed)}
    desired_of = {p: owner_fields(d)["instance"] for p, d in desired_docs.items()}
    desired_effective = lists.merge(loaded.args, desired_listed, desired_of)
    current = {loaded.instance_of[p]: owner_fields(loaded.docs[p])["executable"] for p in loaded.effective}
    expected = rollback_expected(
        current, {desired_of[p]: owner_fields(desired_docs[p])["executable"] for p in desired_effective})
    plan = {"unit": unit, "list": str(list_path), "mainpid": loaded.pid, "backup": str(backup),
            "instances": expected}
    if not apply:
        return {"state": "planned", **plan}
    with lists.ListLock(list_path):
        require_same_list(loaded)
        saved = lists.save_backup(list_path, env.stamp())
        since = env.wall_ms()
        lists.write_private(list_path, backup.read_bytes())
        verdict, reason = await_status(env, status_path(list_path), expected, timeout, since)
        if verdict == "done":
            reason = verify_children(loaded.pid, env.main_pid(unit), env.children(loaded.pid), {}, False)
        return {**plan, "state": "completed" if verdict == "done" and reason is None else "failed",
                "reason": reason or (verdict if verdict != "done" else None), "rollback_backup": str(saved)}


def main(argv: list[str] | None = None, env: Env | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = parser.add_subparsers(dest="command", required=True)

    def common(p):
        p.add_argument("--unit", default=DEFAULT_UNIT)
        p.add_argument("--apply", action="store_true", help="act; without it only the plan is printed")
        p.add_argument("--timeout", type=float, default=900.0)
        p.add_argument("--keep-on-failure", action="store_true", help="keep the new list when it fails")

    update_p = sub.add_parser("update")
    common(update_p)
    update_p.add_argument("--runner", type=Path, required=True)
    update_p.add_argument("new_sha256")
    update_p.add_argument("--instance", action="append", default=None)
    add_p = sub.add_parser("add")
    common(add_p)
    add_p.add_argument("--profile", type=Path, required=True)
    rollback_p = sub.add_parser("rollback")
    common(rollback_p)
    rollback_p.add_argument("--to", type=Path, required=True)
    args = parser.parse_args(argv)
    env = env or real_env()
    try:
        if args.command == "update":
            result = update(env, args.unit, args.runner, args.new_sha256, args.instance, args.apply,
                            args.timeout, args.keep_on_failure)
        elif args.command == "add":
            result = add(env, args.unit, args.profile, args.apply, args.timeout, args.keep_on_failure)
        else:
            result = rollback(env, args.unit, args.to, args.apply, args.timeout)
    except (OSError, ValueError, RuntimeError, KeyError, subprocess.SubprocessError) as error:
        print(json.dumps({"state": "failed", "error": str(error)}, sort_keys=True))
        return 1
    print(json.dumps(result, sort_keys=True))
    return 0 if result["state"] in ("planned", "unchanged", "completed") else 1


if __name__ == "__main__":
    raise SystemExit(main())
