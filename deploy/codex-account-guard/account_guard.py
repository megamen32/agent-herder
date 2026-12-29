#!/usr/bin/env python3
"""Codex hook: refuse a prompt in a project that does not take this account.

herder refuses such sessions itself; this covers Codex started without it. The
setting is the same `worker-models.json` (`accountPlaces`, `onlyAccounts`), read
from herder's folder, else from a copy beside this file on a machine without
herder. The rules are those of `worker_models/allowed.rs`.

`refused` decides, `main` does the I/O. In doubt the prompt passes.
"""
import json
import os
import re
import subprocess
import sys
from pathlib import Path


def topic(name):
    return re.sub(r"[^a-z0-9_.]+", "-", name.lower()).strip("-.")[:64]


def repo_name(url):
    """The last part of a git remote, without `.git`."""
    return url.strip().rstrip("/").replace(":", "/").rsplit("/", 1)[-1].removesuffix(".git")


def inside(path, folder):
    return path == folder or path.startswith(folder.rstrip("/") + "/")


def account_of(models, place):
    """The account of an instance such as `codex-local`, or None."""
    places = models.get("accountPlaces", {}).items()
    return next((account for account, known in places if place in known), None)


def permits(allowed, account):
    service = account.split("/")[0]
    return account in allowed or all(name.split("/")[0] != service for name in allowed)


def refused(models, place, cwd, remote):
    """(project, account, allowed accounts) if the prompt must not run, or None."""
    account = account_of(models, place)
    if account is None:
        return None
    names = {topic(part) for part in [*cwd.split("/"), repo_name(remote)]} - {""}
    for name, project in models.get("projects", {}).items():
        only, folder = project.get("onlyAccounts", []), project.get("folder")
        own = {topic(part) for part in [name, *project.get("parts", [])]}
        if not permits(only, account) and (names & own or (folder and inside(cwd, folder))):
            return name, account, [item for item in only if item.split("/")[0] == account.split("/")[0]]
    return None


def refusal(project, account, allowed):
    allowed = ", ".join(allowed)
    return (
        f"Проект «{project}» работает только с аккаунтом {allowed}, а здесь {account}. "
        "Запустите эту задачу там, где работает разрешённый аккаунт, например в OpenCode. "
        f"(account_not_allowed: this project takes only {allowed}, Codex is signed in to {account}. "
        "Run it where an allowed account works, e.g. in OpenCode.)"
    )


def settings():
    folder = os.environ.get("AGENT_HERDER_CHANNEL_DIR") or Path.home() / ".local/state/agent-herder/channels"
    live = Path(folder) / "worker-models.json"
    return live if live.is_file() else Path(__file__).with_name("worker-models.json")


def remote_of(cwd):
    result = subprocess.run(
        ["git", "-C", cwd, "remote", "get-url", "origin"],
        capture_output=True, text=True, timeout=3, check=False,
    )
    return result.stdout if result.returncode == 0 else ""


def session_key(payload):
    """Stable per-session key; missing identity keeps the hook fail-open."""
    return payload.get("session_id") or payload.get("thread_id") or ""


def state_file(root, session_id):
    if not session_id:
        return None
    digest = hashlib.sha256(str(session_id).encode("utf-8")).hexdigest()
    return Path(root) / f"{digest}.json"


def read_session_cwd(root, session_id):
    path = state_file(root, session_id)
    if path is None:
        return ""
    try:
        payload = json.loads(path.read_text(encoding="utf-8"))
        return payload.get("cwd", "") if isinstance(payload, dict) else ""
    except (OSError, ValueError, TypeError):
        return ""


def write_session_cwd(root, session_id, cwd):
    path = state_file(root, session_id)
    if path is None or not cwd:
        return
    root = Path(root)
    root.mkdir(mode=0o700, parents=True, exist_ok=True)
    temporary = path.with_suffix(".tmp")
    temporary.write_text(json.dumps({"cwd": str(Path(cwd).resolve())}), encoding="utf-8")
    temporary.chmod(0o600)
    os.replace(temporary, path)


def effective_cwd(root, session_id, event_cwd, *, update):
    """Keep cwd isolated per session; command events update, prompts read it."""
    if update and session_id and event_cwd:
        write_session_cwd(root, session_id, event_cwd)
        return str(Path(event_cwd).resolve())
    remembered = read_session_cwd(root, session_id)
    return remembered or (str(Path(event_cwd).resolve()) if event_cwd else "")


def main():
    try:
        models = json.loads(settings().read_text())
        payload = json.load(sys.stdin)
        session = session_key(payload)
        hook = payload.get("hook_event_name", "UserPromptSubmit")
        state_root = os.environ.get("CODEX_ACCOUNT_GUARD_STATE_DIR", str(Path.home() / ".codex/account-guard/state"))
        cwd = effective_cwd(state_root, session, payload.get("cwd", ""), update=hook == "CommandExecution")
        found = refused(models, "codex-local", cwd, remote_of(cwd))
    except Exception as error:  # noqa: BLE001  fail open: a broken guard must not stop Codex
        print(f"account guard skipped: {error}", file=sys.stderr)
        return 0
    if found:
        print(json.dumps({"decision": "block", "reason": refusal(*found)}, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    sys.exit(main())
