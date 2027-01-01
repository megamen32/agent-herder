#!/usr/bin/env python3
"""Promote a dev build that has worked on server-100 for two hours to a stable version.

Pure rules (next_version, candidate_decision, scan_hits, scan_public_package, repair_error) and a thin edge.
The workflow `stable-release` runs `tick` every minute; it creates one tag `vX.Y.Z` at the exact commit that ran,
scans the public package before the first stable release, holds the daily two-hour soak and notifies the owner once.

    stable_release.py tick                    -> observe, decide, tag, record; prints one JSON status
    stable_release.py status                  -> what it sees now, changes nothing
    stable_release.py scan-bundle <file> <sha> -> package scan
    stable_release.py repair-check <base-tag> <base-sha> <head-sha> -> repairs only since a released commit
"""
import argparse
import contextlib
import datetime
import fcntl
import hashlib
import http.client
import json
import os
import re
import sqlite3
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import release_channel  # noqa: E402
import release_reliability as rr  # noqa: E402
from herder_version import Commit, notes_from, patch_error, promotion_tag, resolve_pr_titles  # noqa: E402
from stable_release_scan import (  # noqa: E402, F401
    ALLOWED_HOME_NAMES, SECRET_PATTERNS, changes, fetch_ci_bundle, fetch_dev_bundle,
    scan_notes, scan_public_package,
)

TWO_HOURS_MS = 2 * 60 * 60 * 1000
MAX_SOAK_MS = 4 * 60 * 60 * 1000
TAIL_BYTES = 160 * 1024 * 1024
CACHE_MS = 5 * 60 * 1000
REFUSAL = re.compile(r"refus|trusted device|archived|unsupported|not found", re.I)
REPAIR = re.compile(r"^(?:fix|fixes|fixed|repair|hotfix|revert|bugfix)(?:\([^)]*\))?[!:]?\s", re.I)


def utc(ms):
    return datetime.datetime.fromtimestamp(ms / 1000, datetime.timezone.utc)


def iso(ms):
    return utc(ms).strftime("%Y-%m-%dT%H:%M:%SZ")


def utc_day(ms):
    return utc(ms).strftime("%Y-%m-%d")


def next_version(published, base=None):
    """Next stable tag: repair bumps the patch of `base`, else patch after stable, final of a trial, or 0.1.0."""
    if base is not None:
        version = release_channel.parse_version(base)
        if version is None or version[3] != float("inf"):
            raise ValueError(f"{base}: expected a stable vX.Y.Z")
        return f"v{version[0]}.{version[1]}.{version[2] + 1}"
    known = [(release_channel.parse_version(t), t) for t in published if release_channel.parse_version(t)]
    stable = [v for v, _ in known if v[3] == float("inf")]
    if stable:
        x, y, z, _ = max(stable)
        return f"v{x}.{y}.{z + 1}"
    trials = [v for v, _ in known if v[3] != float("inf")]
    if trials:
        x, y, z, _ = max(trials)
        return f"v{x}.{y}.{z}"
    return "v0.1.0"


def repair_error(subjects, descendant):
    """Error when commits since the released commit are not repair-only, or None."""
    if not descendant:
        return "the candidate is not built on the released commit"
    if not subjects:
        return "no repair commits since the released commit"
    bad = [s for s in subjects if not REPAIR.match(s)]
    if bad:
        return f"not repairs only: {bad[0][:100]}"
    return None


def candidate_decision(facts):
    """(verdict, reason) for one running candidate: release, wait, reject, already or blocked."""
    if facts.get("rejected"):
        return "reject", f"candidate rejected earlier: {facts['rejected']}"
    if facts.get("restarts", 0) > 0:
        return "reject", "systemd restarted the service"
    if facts.get("faults"):
        return "reject", f"new fault: {facts['faults'][0]}"
    if facts.get("already_stable"):
        return "already", "this commit is already a stable release"
    if not facts.get("full_ci"):
        return "wait", "full CI of the running commit has not passed"
    if reason := facts.get("version_error"):
        return "wait", reason
    scan = facts.get("scan_errors", [])
    if scan:
        return "blocked", f"public package check: {scan[0]}"
    if facts.get("elapsed_ms", 0) < TWO_HOURS_MS:
        left = (TWO_HOURS_MS - facts.get("elapsed_ms", 0) + 59999) // 60000
        return "wait", f"only {facts.get('elapsed_ms', 0) // 60000} min of the two hours passed ({left} min left)"
    if not facts.get("health_ok") or facts.get("health_failed", 0) > 0:
        return "reject", "health check failed"
    chat = facts.get("chat", {})
    if chat.get("faults", 0):
        return "reject", "chat fault: unresolved intents"
    if not (chat.get("assistant_messages", 0) and chat.get("completed_tasks", 0) and chat.get("confirmed_intents", 0)):
        return "wait", "no real chat work in the two hours"
    delivery = facts.get("delivery", {})
    if delivery.get("faults", 0):
        return "reject", "delivery fault"
    if not delivery.get("delivered", 0):
        return "wait", "no delivery in the two hours"
    handout = facts.get("hand_out", {})
    if handout.get("failed", 0):
        return "reject", "hand-out fault"
    if not handout.get("worked", 0):
        return "wait", "no hand-out work in the two hours"
    return "release", "two hours of real work passed"


def gh(args):
    done = subprocess.run(["gh", *args], capture_output=True, text=True, timeout=60)
    if done.returncode:
        raise RuntimeError(f"gh {' '.join(args[:3])}: {done.stderr.strip()[:300]}")
    return done.stdout


def gh_json(args):
    return json.loads(gh(args) or "null")


def systemctl_show(unit):
    env = dict(os.environ, XDG_RUNTIME_DIR=f"/run/user/{os.getuid()}")
    keys = ["MainPID", "NRestarts", "ActiveState", "SubState", "InvocationID",
            "ActiveEnterTimestamp", "ExecMainStartTimestamp"]
    cmd = ["systemctl", "--user", "show", unit]
    for key in keys:
        cmd += ["-p", key]
    done = subprocess.run(cmd, capture_output=True, text=True, env=env, timeout=10)
    if done.returncode:
        return None
    return dict(line.split("=", 1) for line in done.stdout.splitlines() if "=" in line)


def timestamp_ms(value):
    if not value:
        return None
    done = subprocess.run(["date", "-d", value, "+%s"], capture_output=True, text=True)
    return int(done.stdout.strip()) * 1000 if done.returncode == 0 and done.stdout.strip() else None


def running_build(catalog, unit):
    """(candidate dict, error text or None) for the service on this server."""
    props = systemctl_show(unit)
    if not props:
        return None, "systemd unit not readable"
    if props.get("ActiveState") != "active" or props.get("SubState") != "running":
        return None, "unit is not running"
    try:
        pid = int(props.get("MainPID") or 0)
    except ValueError:
        pid = 0
    if pid <= 0:
        return None, "no main pid"
    try:
        exe = os.readlink(f"/proc/{pid}/exe")
    except OSError:
        return None, "process executable unavailable"
    match = re.search(r"/releases/([0-9a-f]{40})/herder-http$", exe)
    if not match:
        return None, "running binary is not from a release directory"
    sha = match.group(1)
    catalog = Path(catalog)
    receipt_file = catalog / "ci-receipts" / f"{sha}.rust.json"
    try:
        receipt = json.loads(receipt_file.read_text())
    except (OSError, ValueError):
        return None, "rollout receipt missing or unreadable"
    if (receipt.get("sha") != sha or receipt.get("runtime") != "rust-http"
            or receipt.get("state") != "completed" or receipt.get("mcpReady") is not True):
        return None, "rollout receipt does not describe this build"
    current = (catalog / "current").resolve()
    if current != (catalog / "releases" / sha).resolve():
        return None, "current release link differs from the running process"
    start_ms = timestamp_ms(props.get("ActiveEnterTimestamp") or props.get("ExecMainStartTimestamp"))
    if start_ms is None:
        start_ms = int(receipt_file.stat().st_mtime * 1000)
    faults = []
    if int(props.get("NRestarts") or 0) > 0:
        faults.append("systemd restarts > 0")
    if (catalog / "ci-receipts" / f"{sha}.post-check.json").exists():
        faults.append("post-rollout check rolled this build back")
    for post in (catalog / "ci-receipts").glob("*.post-check.json"):
        if int(post.stat().st_mtime * 1000) > start_ms:
            faults.append(f"rollback of {post.name.split('.')[0][:8]} after this start")
            break
    binary = catalog / "releases" / sha / "herder-http"
    return {
        "sha": sha, "pid": pid, "start_ms": start_ms, "binary": str(binary),
        "binary_sha256": receipt.get("binary_sha256", ""), "faults": faults,
    }, None


def probe_health(port):
    connection = http.client.HTTPConnection("127.0.0.1", port, timeout=3)
    try:
        connection.request("GET", "/health")
        response = connection.getresponse()
        body = response.read(1024)
        report = json.loads(body.decode() or "{}")
        version = report.get("version")
        return response.status == 200 and report.get("ok") is True, version if isinstance(version, str) else None
    except (OSError, http.client.HTTPException, ValueError, AttributeError):
        return False, None
    finally:
        connection.close()


def verify_binary(candidate):
    path = Path(candidate["binary"])
    if not candidate.get("binary_sha256") or not path.is_file():
        return False
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest() == candidate["binary_sha256"]


def published_releases(args, journal, now, force=False):
    cache = journal.setdefault("cache", {}).get("releases") or {}
    if not force and now - cache.get("at_ms", 0) < CACHE_MS and isinstance(cache.get("rows"), list):
        return cache["rows"]
    rows = gh_json(["api", f"repos/{args.repo}/releases?per_page=100"]) or []
    slim = [{"tag_name": r["tag_name"], "name": r.get("name"), "draft": r.get("draft", False),
             "target_commitish": r.get("target_commitish"), "prerelease": r.get("prerelease", False)}
            for r in rows]
    journal["cache"]["releases"] = {"at_ms": now, "rows": slim}
    return slim


def full_check(args, journal, sha, now, force=False):
    cache = journal.setdefault("cache", {}).get("full_check", {})
    known = cache.get(sha)
    if not force and known and known.get("ok") is not None:
        return known
    info = {"ok": False, "run_id": None, "at_ms": now}
    try:
        data = gh_json(["api", f"repos/{args.repo}/actions/workflows/fleet-session.yml/runs?head_sha={sha}&event=push&per_page=20"])
        for run in (data or {}).get("workflow_runs", []):
            if run.get("head_sha") == sha and run.get("event") == "push" and run.get("conclusion") == "success":
                info = {"ok": True, "run_id": run.get("id"), "at_ms": now}
                break
    except (RuntimeError, ValueError):
        pass
    cache[sha] = info
    return info


def chat_activity(db, start_ms, now_ms):
    empty = {"assistant_messages": 0, "completed_tasks": 0, "confirmed_intents": 0, "faults": 0}
    try:
        connection = sqlite3.connect(f"file:{db}?mode=ro", uri=True, timeout=10)
        try:
            start, now = iso(start_ms), iso(now_ms)
            assistant = connection.execute(
                "SELECT count(*) FROM session_search_messages WHERE role='assistant' AND timestamp_ms BETWEEN ? AND ?",
                (start_ms, now_ms)).fetchone()[0]
            tasks = connection.execute(
                "SELECT count(*) FROM tasks WHERE status='completed' AND updated_at BETWEEN ? AND ?", (start, now)).fetchone()[0]
            confirmed = connection.execute(
                "SELECT count(*) FROM intents WHERE state='confirmed' AND updated_at BETWEEN ? AND ?", (start, now)).fetchone()[0]
            unknown = connection.execute(
                "SELECT count(*) FROM intents WHERE state='unknown' AND updated_at BETWEEN ? AND ?", (start, now)).fetchone()[0]
            return {"assistant_messages": assistant, "completed_tasks": tasks,
                    "confirmed_intents": confirmed, "faults": unknown}
        finally:
            connection.close()
    except sqlite3.Error:
        return empty


def is_refusal(reason):
    return bool(reason and REFUSAL.search(reason))


def delivery_activity(db, topics, start_ms, now_ms):
    try:
        facts = rr.read_facts(str(db), Path(topics), now_ms)
    except (OSError, sqlite3.Error):
        return {"delivered": 0, "faults": 0}
    chosen = [f for f in facts if start_ms <= f.at <= now_ms and f.what in ("callback", "message", "wake", "offer")]
    delivered = sum(f.state == "delivered" for f in chosen)
    faults = [f for f in chosen if f.state != "delivered" and not is_refusal(f.reason)]
    return {"delivered": delivered, "faults": len(faults)}


def update_hand_out(history, journal, start_ms):
    history = Path(history)
    aggregate = journal.setdefault("candidate", {}).setdefault("hand_out", {"runs": 0, "worked": 0, "failed": 0})
    try:
        size = history.stat().st_size
    except OSError:
        return
    cursor = journal.get("jobs_cursor")
    fresh_tail = not isinstance(cursor, int) or cursor < 0 or cursor > size
    start = max(0, size - TAIL_BYTES) if fresh_tail else cursor
    if size == 0:
        journal["jobs_cursor"] = 0
        return
    with history.open("rb") as stream:
        stream.seek(start)
        if fresh_tail and start > 0:
            stream.readline()
        position = stream.tell()
        for raw in stream:
            if not raw.endswith(b"\n"):
                break
            position += len(raw)
            entry = rr.read_json(raw.decode("utf-8", "replace"))
            if not entry or entry.get("updated_at_ms", 0) < start_ms:
                continue
            if not str(entry.get("request_key", "")).startswith("hand-out:"):
                continue
            aggregate["runs"] += 1
            if entry.get("state") == "completed":
                result = entry.get("result")
                worked = bool(result) and not (isinstance(result, list) and not result)
                if worked:
                    aggregate["worked"] += 1
            else:
                aggregate["failed"] += 1
        journal["jobs_cursor"] = position


def scan_first_stable(args, journal, sha, run_id, now):
    cache = journal.setdefault("cache", {}).setdefault("scan", {})
    if sha in cache:
        return cache[sha]
    with tempfile.TemporaryDirectory(prefix="stable-release-") as tmp:
        folder = Path(tmp)
        errors = []
        bundle = fetch_dev_bundle(args, sha, folder)
        if bundle is None:
            if not run_id:
                return ["no public package or full CI run available"]
            bundle = fetch_ci_bundle(args, sha, run_id, folder)
        if isinstance(bundle, str):
            errors = [bundle]
        else:
            errors = scan_public_package(bundle, sha)
        notes = "First published version.\n" + rr.unmeasured(
            f"https://github.com/{args.repo}/actions/runs/{run_id}") + "\n"
        errors += [f"notes: {category} x{count}" for category, count in scan_notes(notes).items()]
    cache[sha] = sorted(set(errors))
    return cache[sha]


def tag_sha(args, tag):
    try:
        data = gh_json(["api", f"repos/{args.repo}/git/ref/tags/{tag}"])
    except RuntimeError:
        return None
    return (data or {}).get("object", {}).get("sha")


def create_tag(args, tag, sha):
    try:
        gh(["api", f"repos/{args.repo}/git/refs", "-X", "POST", "-f", f"ref={tag_ref(tag)}", "-f", f"sha={sha}"])
        return True
    except RuntimeError:
        return tag_sha(args, tag) == sha


def tag_ref(tag):
    return f"refs/tags/{tag}"


def notify_owner(args, tag, sha, when_ms):
    values = {}
    env_file = Path(args.env_file)
    try:
        for line in env_file.read_text().splitlines():
            if "=" in line and not line.lstrip().startswith("#"):
                key, value = line.split("=", 1)
                values[key.strip()] = value.strip().strip("\"'")
    except OSError:
        pass
    token = values.get("NOTIFY_CENTER_TOKEN", "")
    project = values.get("NOTIFY_CENTER_PROJECT", "agent-herder")
    binary = Path(args.notify_bin)
    if not token or not binary.is_file():
        return False
    env = dict(os.environ, NOTIFY_CENTER_TOKEN=token,
               NOTIFY_CENTER_EVENT_URL=values.get("NOTIFY_CENTER_EVENT_URL") or "https://notify.bezrabotnyi.com/v1/events")
    body = (f"agent-herder {tag} is stable: {sha[:8]} ran for two hours of real work on server-100 "
            f"({utc(when_ms).strftime('%d.%m %H:%M')} MSK). Install: install.sh --channel stable.")
    done = subprocess.run(
        [str(binary), "--project", project, "--recipient", "me", "--severity", "info",
         "--title", f"agent-herder {tag} stable", "--body", body,
         "--dedupe-key", f"agent-herder-stable-{tag}", "--idempotency-key", f"agent-herder-stable-{tag}"],
        capture_output=True, text=True, env=env, timeout=30)
    return done.returncode == 0


def set_rollout(args, enable):
    """Pause or resume the linux-dev-rollout workflow automation over the local MCP door."""
    try:
        token = Path(args.mcp_token).read_text().strip()
    except OSError:
        return False
    meta = {"io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientCapabilities": {},
            "io.modelcontextprotocol/clientInfo": {"name": "stable-release", "version": "1"}}
    state = {"n": 0, "session": None}

    def rpc(method, params=None, tool=None, notice=False):
        headers = {"Content-Type": "application/json", "Accept": "application/json, text/event-stream",
                   "Mcp-Method": method, "MCP-Protocol-Version": meta["io.modelcontextprotocol/protocolVersion"],
                   "Authorization": "Bearer " + token}
        if tool:
            headers["Mcp-Name"] = tool
        if state["session"]:
            headers["Mcp-Session-Id"] = state["session"]
        message = {"jsonrpc": "2.0", "method": method, "params": dict(params or {}, _meta=meta)}
        if not notice:
            state["n"] += 1
            message["id"] = state["n"]
        request = urllib.request.Request(args.mcp_url, data=json.dumps(message).encode(), headers=headers, method="POST")
        try:
            with urllib.request.urlopen(request, timeout=60) as response:
                session = response.headers.get("Mcp-Session-Id")
                if session:
                    state["session"] = session
                kind = response.headers.get("Content-Type", "")
                raw = response.read().decode()
        except (OSError, urllib.error.HTTPError):
            return None
        if not raw.strip():
            return None
        if "text/event-stream" in kind:
            events = [json.loads(line[5:].strip()) for line in raw.splitlines() if line.startswith("data:")]
            return next((event for event in events if event.get("id") == state["n"]), events[-1])
        return json.loads(raw)

    def tool(name, arguments):
        answer = rpc("tools/call", {"name": name, "arguments": arguments}, tool=name) or {}
        result = answer.get("result", {})
        if result.get("structuredContent") is not None:
            return result["structuredContent"]
        text = "".join(part.get("text", "") for part in result.get("content", []) if part.get("type") == "text")
        try:
            return json.loads(text)
        except ValueError:
            return {"text": text, "isError": result.get("isError")}

    rpc("initialize", {"protocolVersion": meta["io.modelcontextprotocol/protocolVersion"],
                       "capabilities": {}, "clientInfo": meta["io.modelcontextprotocol/clientInfo"]})
    rpc("notifications/initialized", notice=True)
    try:
        rows = tool("workflow_get", {"instance_ref": args.instance, "name": "linux-dev-rollout", "show": "automations"})
        automations = rows.get("automations") if isinstance(rows, dict) else None
        row = next((item for item in automations or [] if item.get("workflow") == "linux-dev-rollout"), None)
        if not row or row.get("enabled") == enable:
            return True
        result = tool("workflow_automation_update", {
            "instance_ref": args.instance, "automation_ref": row["automation_ref"],
            "revision": row["revision"], "enabled": enable})
        return isinstance(result, dict) and not result.get("code") and not result.get("error")
    except (KeyError, ValueError, OSError):
        return False


def default_journal():
    return {"version": 1, "candidate": None, "jobs_cursor": None, "soak": None,
            "pushed": {}, "notified": {}, "rejected": {}, "cache": {}}


def load_journal(path):
    try:
        data = json.loads(Path(path).read_text())
        if isinstance(data, dict) and data.get("version") == 1:
            return data
    except (OSError, ValueError):
        pass
    return default_journal()


def save_journal(path, journal):
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
    tmp = path.with_name(path.name + f".{os.getpid()}.tmp")
    tmp.write_text(json.dumps(journal, indent=2, sort_keys=True) + "\n")
    os.replace(tmp, path)


@contextlib.contextmanager
def locked(path):
    lock = Path(str(path) + ".lock")
    lock.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
    with lock.open("w") as handle:
        fcntl.flock(handle, fcntl.LOCK_EX)
        yield


def compact_candidate(candidate, running):
    if not running:
        return candidate if candidate and candidate.get("sha") else None
    if (not candidate or candidate.get("sha") != running["sha"] or candidate.get("pid") != running["pid"]
            or candidate.get("start_ms") != running["start_ms"]):
        return {"sha": running["sha"], "pid": running["pid"], "start_ms": running["start_ms"],
                "health": {"checks": 0, "failed": 0, "last_ok_ms": None},
                "hand_out": {"runs": 0, "worked": 0, "failed": 0}}
    return candidate


def patch_changes(args, base, tag, sha):
    # No network or tag mutation for an ordinary minor/major release.
    if not base or release_channel.parse_version(base)[:2] != release_channel.parse_version(tag)[:2]:
        return None
    diff = gh_json(["api", f"repos/{args.repo}/compare/{base}...{sha}"])
    rows = (diff or {}).get("commits", [])
    if len(rows) != (diff or {}).get("total_commits"):
        return "Cannot verify the whole patch range; no tag was created."
    commits = {}
    for row in rows:
        subject, _, body = row["commit"]["message"].partition("\n")
        commits[row["sha"]] = Commit(row["sha"], tuple(p["sha"] for p in row["parents"]), subject, body)
    notes = resolve_pr_titles(notes_from(commits, sha), args.repo)
    return patch_error(tag, base, notes, diff.get("status") == "ahead")


def tick(args, journal_path=None):
    now = args.now or int(time.time() * 1000)
    journal_path = Path(journal_path or args.journal)
    with locked(journal_path):
        journal = load_journal(journal_path)
        running, error = running_build(args.catalog, args.unit)
        candidate = compact_candidate(journal.get("candidate"), running)
        journal["candidate"] = candidate
        soak = journal.get("soak")
        if soak and soak.get("date") != utc_day(now):
            journal["soak"] = soak = None
        health_ok, version = False, None
        if running:
            health_ok, version = probe_health(args.port)
            health = candidate.setdefault("health", {"checks": 0, "failed": 0, "last_ok_ms": None})
            if "binary_verified" not in candidate:
                candidate["binary_verified"] = verify_binary(running)
            health["checks"] += 1
            if health_ok:
                health["last_ok_ms"] = now
            else:
                health["failed"] += 1
                journal.setdefault("rejected", {})[running["sha"]] = "health check failed"
            for fault in running.get("faults", []):
                journal.setdefault("rejected", {})[running["sha"]] = fault
            if not candidate.get("binary_verified"):
                journal.setdefault("rejected", {})[running["sha"]] = "binary hash differs from the rollout receipt"
            update_hand_out(args.history, journal, running["start_ms"])

        releases = published_releases(args, journal, now)
        stable_tags = [r["tag_name"] for r in releases
                       if not r.get("draft") and release_channel.parse_version(r["tag_name"])
                       and release_channel.parse_version(r["tag_name"])[3] == float("inf")]
        released_tags = [r["tag_name"] for r in releases if not r.get("draft")]
        latest_stable = release_channel.last_numbered(stable_tags)
        pushed = journal.setdefault("pushed", {})
        notified = journal.setdefault("notified", {})

        for tag, record in list(pushed.items()):
            if tag in released_tags and tag not in notified:
                if notify_owner(args, tag, record["sha"], now):
                    notified[tag] = now
                if soak and soak.get("sha") == record["sha"]:
                    soak["completed"] = True

        decision = {"action": "wait", "reason": error or "no running build", "sha": None, "tag": None,
                    "rollout": "enable", "summary": ""}
        if running:
            sha = running["sha"]
            already = any(record.get("sha") == sha for record in pushed.values()) or any(
                r.get("target_commitish") == sha and r["tag_name"] in stable_tags for r in releases)
            ci = full_check(args, journal, sha, now)
            tag = promotion_tag(version, sha)
            version_error = None
            if tag is None:
                version_error = "running Herder has not reported its numbered dev build for this commit"
            elif latest_stable and release_channel.parse_version(tag) <= release_channel.parse_version(latest_stable):
                version_error = f"{tag} is not newer than {latest_stable}; bump the product version on main"
            facts = {
                "sha": sha, "elapsed_ms": now - running["start_ms"], "restarts": 0,
                "faults": [], "rejected": journal.get("rejected", {}).get(sha),
                "already_stable": already, "full_ci": ci.get("ok", False), "version_error": version_error,
                "health_ok": health_ok, "health_failed": candidate["health"]["failed"],
                "chat": chat_activity(args.db, running["start_ms"], now),
                "delivery": delivery_activity(args.db, args.topics, running["start_ms"], now),
                "hand_out": candidate.setdefault("hand_out", {"runs": 0, "worked": 0, "failed": 0}),
            }
            if not stable_tags and facts["full_ci"] and not already and not facts["rejected"] and not version_error:
                facts["scan_errors"] = scan_first_stable(args, journal, sha, ci.get("run_id"), now)
            verdict, reason = candidate_decision(facts)
            decision.update({"sha": sha, "reason": reason})
            if verdict == "release":
                try:
                    patch_problem = patch_changes(args, latest_stable, tag, sha)
                except (RuntimeError, ValueError, KeyError, OSError, subprocess.TimeoutExpired) as error:
                    patch_problem = f"Cannot verify the patch range: {error}"
                existing = tag_sha(args, tag) if patch_problem is None else None
                if patch_problem:
                    verdict = "blocked"
                    decision.update({"action": "blocked", "reason": patch_problem})
                elif existing and existing != sha:
                    verdict, reason = "blocked", f"{tag} already points to {existing[:8]}"
                    decision.update({"action": "blocked", "reason": reason})
                elif not existing and not create_tag(args, tag, sha):
                    verdict, reason = "wait", f"could not create {tag}"
                    decision.update({"action": "wait", "reason": reason})
                else:
                    pushed[tag] = {"sha": sha, "at_ms": now}
                    if soak and soak.get("sha") == sha:
                        soak["completed"] = True
                    decision.update({"action": "release", "tag": tag,
                                     "reason": f"tagged {tag} at {sha[:8]}"})
            elif verdict == "already":
                decision.update({"action": "already", "reason": reason})
            elif verdict == "reject":
                journal.setdefault("rejected", {}).setdefault(sha, reason)
                decision.update({"action": "rejected", "reason": reason})
            elif verdict == "blocked":
                journal.setdefault("rejected", {})[sha] = f"package check: {facts['scan_errors'][0]}"
                decision.update({"action": "blocked", "reason": reason})

            today = utc_day(now)
            if verdict in ("release", "already"):
                if soak is None or soak.get("date") != today:
                    soak = {"date": today, "sha": sha, "completed": True}
                    journal["soak"] = soak
                else:
                    soak["completed"] = True
                    soak["sha"] = sha
            elif verdict == "wait" and facts["full_ci"] and not version_error:
                if soak is None or (not soak.get("completed") and soak.get("sha") != sha):
                    soak = {"date": today, "sha": sha, "completed": False}
                    journal["soak"] = soak
            elif soak and soak.get("sha") == sha:
                journal["soak"] = soak = None

        soak = journal.get("soak")
        today = utc_day(now)
        hold = bool(
            soak and not soak.get("completed") and soak.get("date") == today and running
            and soak.get("sha") == running["sha"]
            and soak["sha"] not in journal.get("rejected", {})
            and now - running["start_ms"] < MAX_SOAK_MS
        )
        if soak and not soak.get("completed") and running and soak.get("sha") == running["sha"] \
                and now - running["start_ms"] >= MAX_SOAK_MS:
            journal["soak"] = soak = None
        decision["rollout"] = "disable" if hold else "enable"
        decision["soak"] = bool(hold)
        if getattr(args, "apply_rollout", False):
            decision["rollout_applied"] = set_rollout(args, decision["rollout"] == "enable")
        decision["summary"] = (f"{decision['action']}: {decision['reason']} "
                               f"(rollout {decision['rollout']})")
        save_journal(journal_path, journal)
        return decision


def status(args):
    journal_path = Path(args.journal)
    journal = load_journal(journal_path)
    now = args.now or int(time.time() * 1000)
    running, error = running_build(args.catalog, args.unit)
    return {"running": running, "error": error, "soak": journal.get("soak"),
            "pushed": journal.get("pushed"), "notified": journal.get("notified"),
            "rejected": journal.get("rejected"), "now": now}


def repair_check(args):
    try:
        compare = gh_json(["api", f"repos/{args.repo}/compare/{args.base_sha}...{args.head_sha}"])
    except RuntimeError as error:
        return {"ok": False, "error": str(error)}
    status_value = (compare or {}).get("status")
    subjects = [((c.get("commit") or {}).get("message") or "").splitlines()[0]
                for c in (compare or {}).get("commits", [])]
    error = repair_error(subjects, status_value == "ahead")
    return {"ok": error is None, "error": error, "tag": next_version([args.base_tag], base=args.base_tag),
            "subjects": subjects}


def main(argv):
    home = Path.home()
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--journal", type=Path, default=home / ".local/state/agent-herder/stable-release.json")
    parser.add_argument("--catalog", type=Path, default=home / "agents-projects/.fleet-candidate")
    parser.add_argument("--db", type=Path, default=home / "herder-artifacts/installed-v1/herder-owner-home/authority/state.db")
    parser.add_argument("--history", type=Path,
                        default=home / "herder-artifacts/installed-v1/herder-owner-home/authority/state.workflow-jobs.history.jsonl")
    parser.add_argument("--topics", type=Path, default=home / ".local/state/agent-herder/channels/topics")
    parser.add_argument("--env-file", type=Path, default=home / ".config/agent-herder/herder.env")
    parser.add_argument("--notify-bin", default="/opt/noticeplace/bin/notify-producer")
    parser.add_argument("--unit", default="agent-herder.service")
    parser.add_argument("--port", type=int, default=18787)
    parser.add_argument("--repo", default="megamen32/agent-herder")
    parser.add_argument("--instance", default="opencode-noticeplace-local")
    parser.add_argument("--mcp-url", default="https://agent.bezrabotnyi.com/mcp")
    parser.add_argument("--mcp-token", type=Path, default=home / ".config/agent-herder/mcp-token")
    parser.add_argument("--no-rollout", dest="apply_rollout", action="store_false")
    parser.add_argument("--now", type=int, default=0)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("tick")
    commands.add_parser("status")
    scan = commands.add_parser("scan-bundle")
    scan.add_argument("bundle", type=Path)
    scan.add_argument("sha")
    repair = commands.add_parser("repair-check")
    repair.add_argument("base_tag")
    repair.add_argument("base_sha")
    repair.add_argument("head_sha")
    args = parser.parse_args(argv)
    if args.command == "tick":
        print(json.dumps(tick(args), ensure_ascii=False))
    elif args.command == "status":
        print(json.dumps(status(args), indent=2, ensure_ascii=False, default=str))
    elif args.command == "scan-bundle":
        errors = scan_public_package(args.bundle, args.sha)
        print(json.dumps({"ok": not errors, "errors": errors}, ensure_ascii=False))
        raise SystemExit(0 if not errors else 1)
    else:
        print(json.dumps(repair_check(args), ensure_ascii=False))


if __name__ == "__main__":
    main(sys.argv[1:])
