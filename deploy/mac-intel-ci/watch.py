#!/usr/bin/env python3
# Broker for macOS CI. Run one instance; credentials stay on this server.
from datetime import datetime, timezone
import json
import os
import re
import subprocess

PUBLIC = "megamen32/agent-herder"
PRIVATE = "megamen32/agent-herder-intel-ci"
VARIABLE = "MAC_INTEL_RUNNER"
LABEL = "herder-private-intel"
REQUEST = re.compile(r"Intel request ([0-9]+) ([0-9a-f]{40}) (true|false) (true|false)")
KEY = re.compile(r"mac-intel/[0-9]+/[0-9]+")
QUEUE_SECONDS = 120
DISPATCH_SECONDS = 60
SENT = "Intel dispatch requested"
RUNNING = "Intel running"
PASSED = "Intel passed"
FAILED = "Intel failed"
FALLBACK = "Use GitHub"


def candidate(run, job, pr, repo_id, now):
    # A name from PR YAML is not proof; resolve both repositories and merge SHA.
    match = REQUEST.fullmatch(job["name"])
    if not match or job["status"] != "in_progress" or run["event"] != "pull_request":
        return None
    number, source, herder, watch = match.groups()
    if not job["started_at"] or not 0 <= age(now, job["started_at"]) <= DISPATCH_SECONDS:
        return None
    if not (
        pr["number"] == int(number)
        and pr["state"] == "open"
        and (pr.get("head", {}).get("repo") or {}).get("id") == repo_id
        and (pr.get("base", {}).get("repo") or {}).get("id") == repo_id
        and (run.get("head_repository") or {}).get("id") == repo_id
        and pr["head"]["sha"] == run["head_sha"]
        and pr["merge_commit_sha"] == source
    ):
        return None
    return {"key": f"mac-intel/{run['id']}/{run['run_attempt']}",
            "source": source, "herder": herder == "true", "watch": watch == "true"}


def age(now, timestamp):
    return (now - datetime.fromisoformat(timestamp.replace("Z", "+00:00"))).total_seconds()


def offer(runners, active):
    return not active and any(
        runner["status"] == "online" and not runner["busy"]
        and LABEL in {label["name"] for label in runner["labels"]}
        for runner in runners
    )


def progress(run, jobs, now):
    if run["status"] == "completed":
        if run["conclusion"] == "success":
            return PASSED
        if run["conclusion"] == "failure":
            return FAILED
        return FALLBACK
    if any(job["status"] == "in_progress" for job in jobs):
        return RUNNING
    if age(now, run["created_at"]) > QUEUE_SECONDS:
        return FALLBACK
    return SENT


def api(repo, path="", *, method="GET", data=None):
    target = f"repos/{repo}" + (f"/{path}" if path else "")
    cmd = ["gh", "api", "--method", method, target]
    if data is not None:
        cmd += ["--input", "-"]
    credential = "GH_TOKEN_PRIVATE" if repo == PRIVATE else "GH_TOKEN_PUBLIC"
    env = {**os.environ, "GH_TOKEN": os.environ[credential]}
    response = subprocess.run(cmd, env=env, input=json.dumps(data) if data is not None else None,
                              capture_output=True, text=True, timeout=15, check=False)
    if response.returncode:
        raise RuntimeError(f"GitHub API {method} {target} failed (gh exit {response.returncode})")
    return json.loads(response.stdout) if response.stdout else None


def pages(repo, path, field):
    page = 1
    while True:
        sep = "&" if "?" in path else "?"
        rows = api(repo, f"{path}{sep}per_page=100&page={page}")
        rows = rows[field] if field else rows
        yield from rows
        if len(rows) < 100:
            return
        page += 1


def set_offer(enabled):
    exists = any(row["name"] == VARIABLE for row in pages(PUBLIC, "actions/variables", "variables"))
    if enabled and not exists:
        api(PUBLIC, "actions/variables", method="POST", data={"name": VARIABLE, "value": "1"})
    if not enabled and exists:
        api(PUBLIC, f"actions/variables/{VARIABLE}", method="DELETE")


def existing(head, key):
    return next((row["description"] for row in pages(PUBLIC, f"commits/{head}/statuses", None)
                 if row["context"] == key), None)


def publish(head, key, description, url=None):
    data = {"context": key, "state": "success", "description": description}
    if url:
        data["target_url"] = url
    api(PUBLIC, f"statuses/{head}", method="POST", data=data)


def tick(now):
    if not api(PRIVATE)["private"]:
        raise RuntimeError("Intel execution repository must be private")
    active = False
    # Reconcile recent runs even when the runner is offline. The previous hour
    # of completed attempts is enough for the final poll after job completion.
    for run in api(PRIVATE, "actions/workflows/intel.yml/runs?event=workflow_dispatch&per_page=100")["workflow_runs"]:
        if run["status"] != "completed":
            active = True
        if run["status"] == "completed" and age(now, run["updated_at"]) > 3600:
            continue
        key = run["display_title"]
        if not KEY.fullmatch(key):
            continue
        _, public_id, attempt = key.split("/")
        parent = api(PUBLIC, f"actions/runs/{public_id}")
        head = parent["head_sha"]
        status = existing(head, key)
        if status not in (SENT, RUNNING, FALLBACK):
            continue
        parent_waiting = parent["status"] == "in_progress" and parent["run_attempt"] == int(attempt)
        if not parent_waiting and run["status"] == "completed":
            continue
        jobs = list(pages(PRIVATE, f"actions/runs/{run['id']}/jobs", "jobs"))
        state = progress(run, jobs, now) if parent_waiting and status != FALLBACK else FALLBACK
        if state != status:
            publish(head, key, state, run["html_url"])
        if state == FALLBACK and run["status"] != "completed":
            api(PRIVATE, f"actions/runs/{run['id']}/cancel", method="POST")

    capacity = offer(pages(PRIVATE, "actions/runners", "runners"), active)
    set_offer(capacity)
    if not capacity:
        return
    for run in pages(PUBLIC, "actions/workflows/macos.yml/runs?event=pull_request&status=in_progress",
                     "workflow_runs"):
        if (run.get("head_repository") or {}).get("id") != run["repository"]["id"]:
            continue
        for job in pages(PUBLIC, f"actions/runs/{run['id']}/jobs", "jobs"):
            match = REQUEST.fullmatch(job["name"])
            if not match or job["status"] != "in_progress":
                continue
            pr = api(PUBLIC, f"pulls/{match[1]}")
            inputs = candidate(run, job, pr, run["repository"]["id"], now)
            if not inputs or existing(run["head_sha"], inputs["key"]):
                continue
            # Durable intent first: an ambiguous dispatch is never sent twice.
            # The next tick reads private runs; no receipt by 180s falls back.
            publish(run["head_sha"], inputs["key"], SENT)
            set_offer(False)
            api(PRIVATE, "actions/workflows/intel.yml/dispatches", method="POST",
                data={"ref": "main", "inputs": inputs})
            return


def main():
    try:
        tick(datetime.now(timezone.utc))
    except (RuntimeError, subprocess.TimeoutExpired) as error:
        # If GitHub itself is unreachable the public job has a bounded fallback.
        set_offer(False)
        raise SystemExit(str(error)) from None


if __name__ == "__main__":
    main()
