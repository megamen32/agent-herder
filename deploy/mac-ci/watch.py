#!/usr/bin/env python3
# Broker only first-party, exact-SHA checks over an existing Mac SSH connection.
import argparse
from datetime import datetime, timezone
import json
import os
import re
import subprocess
import time
import provenance

PUBLIC = "megamen32/agent-herder"
TARGETS = {
    "aarch64-apple-darwin": "MAC_ARM64_SSH_RUNNER",
    "x86_64-apple-darwin": "MAC_X64_SSH_RUNNER",
}
REQUEST = re.compile(r"Mac request ([a-z0-9_-]+) ([1-9][0-9]*|batch) ([0-9a-f]{40}) (true|false) (true|false)")
SENT, RUNNING, PASS, FAIL, FALLBACK = "Mac dispatch requested", "Mac running", "Mac passed", "Mac failed", "Use GitHub"
WORKER = "/usr/bin/python3 ~/.herder-mac-ci/worker.py"


def age(now, timestamp):
    return (now - datetime.fromisoformat(timestamp.replace("Z", "+00:00"))).total_seconds()


def direct_pr_ready(pr):
    # Mirror the workflow's live draft/full-ci admission. The triggering event
    # is a snapshot and its job can remain in progress after the label changes.
    draft = pr.get("draft")
    labels = pr.get("labels")
    return draft is False or (
        draft is True and isinstance(labels, list)
        and any(isinstance(label, dict) and label.get("name") == "full-ci" for label in labels)
    )


def candidate(run, job, pr, repo_id, now):
    match = REQUEST.fullmatch(job["name"].rsplit(" / ", 1)[-1])
    if not match or job["status"] != "in_progress":
        return None
    target, number, source, herder, watch = match.groups()
    if not job["started_at"] or not 0 <= age(now, job["started_at"]) <= 90 or target not in TARGETS:
        return None
    if number == "batch":
        if target != "aarch64-apple-darwin" or herder != "false" or not provenance.valid(run, pr, repo_id, source):
            return None
        return {"key": f"mac-ci/{target}/{run['id']}/{run['run_attempt']}",
                "source": source, "target": target, "expires": str(int(now.timestamp()) + 75),
                "herder": herder, "watch": watch, "batch": True}
    if run["event"] != "pull_request":
        return None
    if not (
        pr["number"] == int(number)
        and any(link["number"] == int(number) for link in run.get("pull_requests", ()))
        and pr["state"] == "open"
        and direct_pr_ready(pr)
        and (pr.get("head", {}).get("repo") or {}).get("id") == repo_id
        and (pr.get("base", {}).get("repo") or {}).get("id") == repo_id
        and (run.get("head_repository") or {}).get("id") == repo_id
        and pr["head"]["sha"] == run["head_sha"]
        and pr["merge_commit_sha"] == source
    ):
        return None
    return {"key": f"mac-ci/{target}/{run['id']}/{run['run_attempt']}",
            "source": source, "target": target, "expires": str(int(now.timestamp()) + 75),
            "herder": herder, "watch": watch}


def capable(stdout, name, target):
    words = stdout.split()
    return (len(words) == 5 and words[:2] == [name, target]
            and words[2].isdigit() and words[3:] == ["GiB", "free"])


def disposition(code):
    return {0: PASS, 76: FAIL}.get(code, FALLBACK)  # 76 is reserved for native check failure


def api(path="", *, method="GET", data=None):
    target = f"repos/{PUBLIC}" + (f"/{path}" if path else "")
    cmd = ["gh", "api", "--method", method, target]
    if data is not None:
        cmd += ["--input", "-"]
    env = {**os.environ}
    if env.get("GH_TOKEN_PUBLIC"):
        env["GH_TOKEN"] = env["GH_TOKEN_PUBLIC"]
    response = subprocess.run(cmd, env=env, input=json.dumps(data) if data is not None else None,
                              capture_output=True, text=True, timeout=15, check=False)
    if response.returncode:
        raise RuntimeError(f"GitHub API {method} {target} failed (gh exit {response.returncode})")
    return json.loads(response.stdout) if response.stdout else None


def pages(path, field):
    page = 1
    while True:
        sep = "&" if "?" in path else "?"
        rows = api(f"{path}{sep}per_page=100&page={page}")
        rows = rows[field] if field else rows
        yield from rows
        if len(rows) < 100:
            return
        page += 1


def existing(head, key):
    return next((row["description"] for row in pages(f"commits/{head}/statuses", None)
                 if row["context"] == key), None)


def publish(head, key, description):
    state = {SENT: "pending", RUNNING: "pending", FAIL: "failure"}.get(description, "success")
    data = {"context": key, "state": state, "description": description}
    api(f"statuses/{head}", method="POST", data=data)


def set_offers(capacity):
    current = {row["name"]: row["value"] for row in pages("actions/variables", "variables")}
    for target, name in TARGETS.items():
        path = f"actions/variables/{name}"
        if target in capacity:
            if name not in current:
                api("actions/variables", method="POST", data={"name": name, "value": "1"})
            elif current[name] != "1":
                api(path, method="PATCH", data={"value": "1"})
        elif name in current:
            api(path, method="DELETE")


def ssh(host, *words):
    # Use the known host alias and existing authentication without forwarding it.
    return ["ssh", "-T", "-a", "-o", "BatchMode=yes", "-o", "StrictHostKeyChecking=yes",
            "-o", "ClearAllForwardings=yes", "-o", "ConnectTimeout=5",
            "-o", "ServerAliveInterval=10", "-o", "ServerAliveCountMax=2",
            "--", host, WORKER, *words]


def ssh_environment():
    return {key: os.environ[key] for key in ("HOME", "PATH", "USER", "LOGNAME") if key in os.environ}


def probe(host, name, target):
    if not re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9.-]*", host):
        return False
    try:
        result = subprocess.run(ssh(host, "probe"), env=ssh_environment(),
                                stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=12)
        return result.returncode == 0 and capable(result.stdout, name, target)
    except (OSError, subprocess.SubprocessError):
        return False


def execute(host, run, task):
    head, key = run["head_sha"], task["key"]
    publish(head, key, SENT)  # Never send again after an ambiguous connection.
    set_offers(set())
    args = [task[field] for field in ("source", "target", "expires", "herder", "watch")]
    if task.get("batch"):
        args.extend([str(run["id"]), str(run["run_attempt"])])
    print(f"Starting {host} {key} {task['source']}", flush=True)
    state = FALLBACK
    start = time.monotonic()
    try:
        with subprocess.Popen(ssh(host, "run", *args), env=ssh_environment(), stdin=subprocess.PIPE) as proc:
            try:
                publish(head, key, RUNNING)
                while time.monotonic() - start < 7200:
                    try:
                        state = disposition(proc.wait(timeout=45))
                        break
                    except subprocess.TimeoutExpired:
                        parent = api(f"actions/runs/{run['id']}")
                        if parent["status"] != "in_progress" or parent["run_attempt"] != run["run_attempt"]:
                            break
                        publish(head, key, RUNNING)
            finally:
                # The worker treats SSH EOF as cancellation and kills its build group.
                proc.stdin.close()
                if proc.poll() is None:
                    try:
                        proc.wait(timeout=45)
                    except subprocess.TimeoutExpired:
                        proc.kill()
                        proc.wait()
    finally:
        print(f"{host} {key}: {state} after {time.monotonic() - start:.0f}s", flush=True)
        publish(head, key, state)


def tick(machines):
    capacity = {target for target, (host, name) in machines.items() if host and probe(host, name, target)}
    set_offers(capacity)
    print(f"Offered architectures: {', '.join(sorted(capacity)) or 'none'}", flush=True)
    if not capacity:
        return
    repository = api()
    repo_id = repository["id"]
    runs = (run for workflow, event in (("macos.yml", "pull_request"), ("integration-ci.yml", "push"))
            for run in pages(f"actions/workflows/{workflow}/runs?event={event}&status=in_progress", "workflow_runs"))
    for run in runs:
        if (run.get("head_repository") or {}).get("id") != repo_id:
            continue
        for job in pages(f"actions/runs/{run['id']}/attempts/{run['run_attempt']}/jobs", "jobs"):
            match = REQUEST.fullmatch(job["name"].rsplit(" / ", 1)[-1])
            if not match or match[1] not in capacity or job["status"] != "in_progress":
                continue
            pr = (provenance.collect(api, run, repository) if match[2] == "batch"
                  else api(f"pulls/{match[2]}"))
            task = candidate(run, job, pr, repo_id, datetime.now(timezone.utc))
            if task and not existing(run["head_sha"], task["key"]):
                execute(machines[task["target"]][0], run, task)
                return


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--probe", nargs=3, metavar=("HOST", "MACHINE", "TARGET"))
    args = parser.parse_args()
    if args.probe:
        return 0 if probe(*args.probe) else 1
    machines = {target: (os.getenv(f"MAC_{arch}_SSH", ""), os.getenv(f"MAC_{arch}_NAME", ""))
                for arch, target in (("ARM64", "aarch64-apple-darwin"), ("X64", "x86_64-apple-darwin"))}
    tick(machines)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
