"""Independent, fail-closed provenance of a standing integration batch.

The dispatcher attests the exact published commit via owner-created GitHub
status. An unsigned commit message alone is never sufficient. Read current
GitHub refs, PRs and commit objects independently of that commit.
"""
import json
import re
import urllib.request
from datetime import datetime, timezone

PUBLIC = "megamen32/agent-herder"
MARKER = "Herder integration CI v1\n"
CONTEXT = "mac-ci / batch-provenance"
SHA = re.compile(r"[a-f0-9]{40}")
WORKFLOW = ".github/workflows/integration-ci.yml"


def valid(run, proof, repo_id, source):
    try:
        m, commit, receipt = (proof[k] for k in ("manifest", "commit", "receipt"))
        members, pulls, joins = m["members"], proof["pulls"], proof["joins"]
        if not (run["event"] == "push" and run["head_branch"] == "integration"
                and run["path"] == WORKFLOW and run["status"] == "in_progress"
                and run["head_repository"]["id"] == repo_id and run["head_sha"] == source
                and proof["integration"] == source and proof["main"] == m["base"]
                and commit["sha"] == source and commit["tree"] == m["tree"]
                and receipt["sha"] == source and receipt["context"] == CONTEXT
                and receipt["state"] == "success" and receipt["description"] == m["tree"]
                and receipt["creator"]["id"] == proof["owner_id"]
                and 0 < len(members) <= 40 and len(members) == len(pulls) == len(joins)
                and m["group"] == [[x["number"], x["head"]] for x in members]
                and len({x["number"] for x in members}) == len(members)
                and all(SHA.fullmatch(x) for x in (source, m["base"], m["tree"]))):
            return False
        previous = m["base"]
        for member, pr, join in zip(members, pulls, joins):
            if not (type(member["number"]) is int and member["number"] > 0
                    and member["repository_id"] == repo_id and pr["number"] == member["number"]
                    and pr["state"] == "open" and not pr["draft"] and pr["base"]["ref"] == "main"
                    and pr["head"]["repo"]["id"] == repo_id and pr["base"]["repo"]["id"] == repo_id
                    and pr["head"]["sha"] == member["head"] and join["sha"] == member["merge"]
                    and join["tree"] == member["tree"] and join["parents"] == [previous, member["head"]]
                    and all(SHA.fullmatch(member[k]) for k in ("head", "merge", "tree"))):
                return False
            previous = member["merge"]
        # A final manifest-only commit must not carry any unaccounted tree change.
        return commit["parents"] == [previous] and joins[-1]["tree"] == m["tree"]
    except (KeyError, TypeError, ValueError, AttributeError):
        return False


def commit_facts(raw):
    return {"sha": raw["sha"], "tree": raw["tree"]["sha"],
            "parents": [parent["sha"] for parent in raw["parents"]]}


def collect(api, run, repository):
    """Use GitHub metadata, never execute anything from the proposed tree."""
    try:
        source = run["head_sha"]
        if not (SHA.fullmatch(source) and run["event"] == "push"
                and run["head_branch"] == "integration" and run["path"] == WORKFLOW
                and run["status"] == "in_progress" and run["head_repository"]["id"] == repository["id"]):
            return None
        raw = api(f"git/commits/{source}")
        if not raw["message"].startswith(MARKER):
            return None
        manifest = json.loads(raw["message"][len(MARKER):])
        members = manifest["members"]
        if not 0 < len(members) <= 40:
            return None
        for member in members:
            if type(member["number"]) is not int or member["number"] < 1 or not SHA.fullmatch(member["merge"]):
                return None
        statuses = api(f"commits/{source}/statuses?per_page=100")
        receipt = next((x for x in statuses if x["context"] == CONTEXT), None)
        if receipt is None:
            return None
        proof = {"main": api("git/ref/heads/main")["object"]["sha"],
                 "integration": api("git/ref/heads/integration")["object"]["sha"],
                 "manifest": manifest, "commit": commit_facts(raw),
                 "pulls": [api(f"pulls/{x['number']}") for x in members],
                 "joins": [commit_facts(api(f"git/commits/{x['merge']}")) for x in members],
                 "owner_id": repository["owner"]["id"], "receipt": {**receipt, "sha": source}}
        return proof if valid(run, proof, repository["id"], source) else None
    except (KeyError, TypeError, ValueError, AttributeError, OSError, RuntimeError):
        return None


def public_api(path=""):
    # The personal Mac receives no token, uses the fixed public HTTPS API only,
    # and falls back on rate limits or unavailable evidence.
    url = f"https://api.github.com/repos/{PUBLIC}" + (f"/{path}" if path else "")
    request = urllib.request.Request(url, headers={"Accept": "application/vnd.github+json", "User-Agent": "herder-mac-ci"})
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    with opener.open(request, timeout=5) as response:
        data = response.read(2 * 1024 * 1024 + 1)
        if len(data) > 2 * 1024 * 1024:
            raise ValueError("GitHub provenance response too large")
        return json.loads(data)


def select_batch_job(jobs, source, watch, *, now, fresh):
    """Select the actual in-progress batch offer; all observations are explicit."""
    try:
        name = f"Mac request aarch64-apple-darwin batch {source} false {watch}"
        job = next((x for x in jobs if x["name"].rsplit(" / ", 1)[-1] == name
                    and x["status"] == "in_progress"), None)
        if job is None:
            return None
        if fresh:
            started = datetime.fromisoformat(job["started_at"].replace("Z", "+00:00"))
            if not 0 <= (now - started).total_seconds() <= 90:
                return None
        return job
    except (KeyError, TypeError, ValueError, AttributeError):
        return None


def verify_run(run_id, attempt, source, watch, *, api=public_api, fresh=False, now=None):
    try:
        repository = api()
        run = api(f"actions/runs/{run_id}")
        if not (run["id"] == run_id and run["run_attempt"] == attempt and run["head_sha"] == source):
            return None
        jobs = api(f"actions/runs/{run_id}/attempts/{attempt}/jobs?per_page=100")["jobs"]
        clock = now if now is not None else datetime.now(timezone.utc)
        if select_batch_job(jobs, source, watch, now=clock, fresh=fresh) is None:
            return None
        return collect(api, run, repository)
    except (KeyError, TypeError, ValueError, AttributeError, OSError, RuntimeError):
        return None


def replay(proof, merge_tree):
    """Never infer a valid tree from parent identities alone."""
    try:
        previous = proof["manifest"]["base"]
        for member in proof["manifest"]["members"]:
            if merge_tree(previous, member["head"]) != member["tree"]:
                return False
            previous = member["merge"]
        return True
    except (KeyError, TypeError, ValueError, OSError, RuntimeError):
        return False
