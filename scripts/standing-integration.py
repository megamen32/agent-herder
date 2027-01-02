#!/usr/bin/env python3
"""Build/publish one joined CI tree per repository. The ref itself is the durable reservation.

Run by merge-green, from the trusted default branch of agent-herder, not from a PR checkout.
"""
import hashlib
import json
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import time
from datetime import datetime

WORKFLOW = "integration-ci.yml"
CONTEXT = "integration / batch"
MARKER = "Herder integration CI v1\n"
LEDGER = "crates/herder/workflows/history.sha256"
SHA = re.compile(r"[0-9a-f]{40}")


def split(group):
    mid = (len(group) + 1) // 2
    return [group[:mid], group[mid:]]


def awaits_rerun(conclusion, base, built_on, tip):
    """A run without a verdict keeps the lane only while main has not moved past its batch."""
    return conclusion not in ("failure", "success") and base in (built_on, tip)


def abandoned_summary(job):
    steps = job.get("steps") or []
    return (job.get("name") == "Browser fixture and ChatGPT recovery"
            and [step.get("name") for step in steps if step.get("conclusion") == "failure"]
                == ["Confirm the integration workflow passed"]
            and all(step.get("status") == "completed" and step.get("conclusion") in
                    ("success", "neutral", "skipped", "failure") for step in steps))


def abandoned_runner(jobs):
    """A cancelled runner can make only the exact integration summary red.

    Unknown or incomplete job conclusions are not evidence of a runner-only
    failure; substantive failures (including a failed browser fixture) stay red.
    """
    failed = [job for job in jobs if job.get("conclusion") == "failure"]
    return (any(job.get("conclusion") == "cancelled" for job in jobs)
            and bool(failed)
            and all(abandoned_summary(job) for job in failed)
            and all(job.get("status") == "completed" and job.get("conclusion") in
                    ("success", "neutral", "skipped", "cancelled", "failure") for job in jobs))


def abandoned_rerun_is_current(refs, run, base, tip):
    """Only rerun the original red attempt while both refs still match."""
    return (refs == {"main": base, "integration": tip}
            and run.get("head_sha") == tip and run.get("status") == "completed"
            and run.get("conclusion") == "failure" and run.get("run_attempt") == 1)


def orphaned(batch, base, candidates, age):
    """A published batch with no run at all is dropped once it is old and no longer what would be published."""
    members = batch["group"] + ([batch["probe"]] if batch["probe"] else [])
    return age > GRACE_SECONDS and (base != batch["base"] or any(p not in candidates for p in members))


def tick(github, mode, candidates, urgent):
    """Apply one observation; a missing run after publication reserves the lane too."""
    base, tip, batch = github.snapshot()
    rest = []
    certified = []
    run = github.receipt(tip) if batch else None
    if batch and not run and orphaned(batch, base, candidates, github.age(tip)):
        batch = None
    if batch:
        if not run or run["status"] != "completed":
            return "waiting for the run of " + tip
        # A workflow GitHub refuses to start is broken by what was joined, like any red check.
        conclusion = "failure" if run["conclusion"] == "startup_failure" else run["conclusion"]
        if (conclusion == "failure" and run.get("conclusion") == "failure"
                and run.get("run_attempt") == 1 and base == batch["base"] and base != tip
                and abandoned_runner(github.run_jobs(run))):
            # The run attempt is GitHub's durable one-rerun budget. Never
            # republish the batch, cancel work or blame members on this tick.
            if github.rerun_failed(run, base, tip):
                return f"{tip}: abandoned runner; rerun failed jobs once, no member blamed"
            return f"{tip}: abandoned runner; refs or attempt changed, no member blamed"
        if awaits_rerun(conclusion, base, batch["base"], tip):
            return f"{tip}: {conclusion}; rerun the integration workflow, no member blamed"
        group = batch["group"]
        probe = batch["probe"]
        if base == tip:  # Includes recovery after promotion succeeded before its response arrived.
            certified, rest = group, batch["rest"]
        elif base == batch["base"]:
            if probe:
                if conclusion != "success":
                    return f"base {base} fails without any PR: {run['html_url']}"
                if probe in candidates and github.eligible([probe]):
                    github.status(probe, "failure", "Fails in isolation on a green base", batch.get("failure_url") or run["html_url"])
                    candidates = [p for p in candidates if p != probe]
                rest = batch["rest"]
            elif all(p in candidates for p in group) and github.eligible(group):
                rest = batch["rest"]
                if conclusion == "failure":
                    if len(group) == 1:
                        github.publish(base, tip, [], rest, probe=group[0], failure_url=run["html_url"])
                        return "checking the base before blaming #" + str(group[0][0])
                    doubtful = batch.get("unchecked", [])  # Nothing compiled them before the push.
                    rest = split(sorted(group, key=lambda p: p[0] not in doubtful)) + rest
                else:
                    for member in group:
                        github.status(member, "success", "Passed on " + base, run["html_url"])
                    certified = group
                    if mode == "merge":
                        github.status([0, tip], "success", "Passed on " + base, run["html_url"])
                        if not github.promote(base, tip):
                            return f"{tip} checked, not promoted: main moved, or its rules refused the update"
                        base = tip
            elif conclusion == "failure":  # A member changed: keep narrowing down the others.
                rest = split([p for p in group if p in candidates]) + batch["rest"]

    # A priority label goes first, including during bisection. Never skip unfinished halves.
    # In check-only mode the certified heads still have open PRs.
    candidates = [p for p in candidates if p not in certified
                  and (mode != "check" or not github.certified(p, base))]
    rest = [[p for p in part if p in candidates] for part in rest]
    rest = [part for part in rest if part]
    first = next((p for p in urgent if p in candidates), None)
    if first:
        group = [first]
        rest = [[p for p in part if p != first] for part in rest]
    elif rest:
        group, *rest = rest
    else:
        group = candidates
    if group and github.publish(base, tip, group, [part for part in rest if part], urgent=bool(first)):
        return "published " + ", ".join(f"#{p[0]}" for p in group)
    return "no ready changes fit"


class CommandError(Exception):
    pass


def command(*args, cwd=None, okay=(0,)):
    result = subprocess.run(args, cwd=cwd, text=True, capture_output=True)
    if result.returncode not in okay:
        raise CommandError(f"{args[0]} {args[1]}: {result.stderr.strip()[:400]}")
    return result.returncode, result.stdout.strip()


def missing_checks(requirements, statuses, runs):
    """Match both the context and its required source; a different app cannot satisfy a gate."""
    missing = []
    for name, app in requirements:
        legacy = app in (None, -1) and any(
            row["context"] == name and row["state"] == "success" for row in statuses)
        action = any(row["name"] == name and row["conclusion"] in ("success", "neutral", "skipped")
                     and (app in (None, -1) or row["app"]["id"] == app) for row in runs)
        if not (legacy or action):
            missing.append((name, app))
    return missing


def queue_mode(repo):
    try:
        value = json.loads(command("gh", "api", f"repos/{repo}/actions/variables/INTEGRATION_CI")[1])["value"]
    except CommandError as error:
        if "(HTTP 404)" not in str(error):
            raise
        value = None
    if value == "off":
        return "off"
    if value not in (None, "merge", "check"):
        raise CommandError("INTEGRATION_CI must be merge, check, or off")
    try:
        workflow = json.loads(command("gh", "api", f"repos/{repo}/actions/workflows/{WORKFLOW}")[1])
    except CommandError as error:
        if "(HTTP 404)" in str(error) and value is None:
            return "off"  # No integration wrapper yet: keep that repository's existing checks.
        raise
    if workflow.get("state") != "active":
        raise CommandError(f"{WORKFLOW} is not active in {repo}; no ref changed")
    # The wrapper, not an opt-in variable, connects a repository. BezHands
    # must only be checked: its coordinator merges release sets.
    return "check" if repo.rsplit("/", 1)[-1] == "bezhands" else value or "merge"


class GitHub:
    unchecked = ()  # Numbers of the candidates nothing compiled before the push.

    def __init__(self, repo, cwd):
        self.repo, self.cwd = repo, cwd
        self.git("init", "-q")
        self.git("config", "user.name", "merge-green")
        self.git("config", "user.email", "merge-green@users.noreply.github.com")
        self.git("config", "credential.helper", "")
        self.git("config", "--add", "credential.helper", "!gh auth git-credential")
        self.git("config", "core.hooksPath", "/dev/null")
        self.git("remote", "add", "origin", f"https://github.com/{repo}.git")
        self.git("config", "remote.origin.promisor", "true")
        self.git("config", "remote.origin.partialCloneFilter", "blob:none")

    def git(self, *args, **kwargs):
        return command("git", *args, cwd=self.cwd, **kwargs)

    def api(self, path, *args):
        return json.loads(command("gh", "api", f"repos/{self.repo}/{path}", *args)[1] or "null")

    def refs(self, *names):
        rows = self.git("ls-remote", "--heads", "origin", *(f"refs/heads/{n}" for n in names))[1]
        return {ref.removeprefix("refs/heads/"): sha for sha, ref in map(str.split, rows.splitlines())}

    def ensure_integration_unreserved(self):
        owner = self.repo.split("/", 1)[0]
        if self.api(f"pulls?state=open&head={owner}:integration&per_page=1"):
            raise CommandError("integration is the head of an open PR; leave it untouched")

    def age(self, sha):
        return head_age(self, sha)

    def snapshot(self):
        self.ensure_integration_unreserved()
        refs = self.refs("main", "integration")
        self.git("fetch", "--quiet", "--no-tags", "--filter=blob:none", "origin", *refs.values())
        base, tip = refs["main"], refs.get("integration", "")
        if not tip:
            return base, tip, None
        message = self.git("log", "-1", "--format=%B", tip)[1]
        if not message.startswith(MARKER):
            if self.git("merge-base", "--is-ancestor", tip, base, okay=(0, 1))[0] == 0:
                return base, tip, None
            raise CommandError("integration has a foreign tip; leave it untouched and reconcile it first")
        return base, tip, json.loads(message[len(MARKER):])

    def receipt(self, tip):
        runs = self.api(f"actions/workflows/{WORKFLOW}/runs?branch=integration&event=push&head_sha={tip}&per_page=10")
        for run in runs["workflow_runs"]:
            if (run["head_sha"] == tip and run["head_branch"] == "integration"
                    and run["event"] == "push" and run["head_repository"]["full_name"] == self.repo):
                return run
        return None

    def run_jobs(self, run):
        # Attempt-specific, with pagination: omitting a later failed job
        # could incorrectly classify a red batch as an infrastructure failure.
        pages = self.api(
            f"actions/runs/{run['id']}/attempts/{run['run_attempt']}/jobs?per_page=100",
            "--paginate", "--slurp")
        jobs = [job for page in pages for job in page["jobs"]]
        if not pages or any(page["total_count"] != len(jobs) for page in pages):
            raise CommandError("incomplete integration attempt job list")
        return jobs

    def rerun_failed(self, run, base, tip):
        # A concurrent/manual rerun or a changed ref wins.
        refs = self.refs("main", "integration")
        current = self.api(f"actions/runs/{run['id']}")
        if abandoned_rerun_is_current(refs, current, base, tip):
            self.api(f"actions/runs/{run['id']}/rerun-failed-jobs", "-X", "POST")
            return True
        return False

    def eligible(self, members):
        for number, sha in members:
            pr = self.api(f"pulls/{number}")
            if (pr["state"] != "open" or pr["draft"] or pr["head"]["sha"] != sha
                    or (pr["head"]["repo"] or {}).get("full_name") != self.repo or pr["base"]["ref"] != "main"
                    or re.search(r"\b(do[ -]not|don'?t|no)[ -]?merge\b|\bwip\b|не (сливать|вливать|мерж)",
                                 pr["title"], re.I)
                    or any(re.search(r"\b(do[ -]not|don'?t|no)[ -]?merge\b|\bwip\b|\bhold\b|не (сливать|вливать|мерж)",
                                     row["name"], re.I) for row in pr["labels"])
                    or re.search(r"^[\s>*_#-]*(do not|don'?t) merge\b", pr["body"] or "", re.I | re.M)):
                return False
        return True

    def latest_status(self, member):
        _, sha = member
        statuses = self.api(f"commits/{sha}/status?per_page=100")
        return next((s for s in statuses["statuses"] if s["context"] == CONTEXT), {})

    def certified(self, member, base):
        status = self.latest_status(member)
        return status.get("state") == "success" and status.get("description") == "Passed on " + base

    def status(self, member, state, why, url=""):
        _, sha = member
        expected = {"state": state, "description": why, "target_url": url or None}
        status = self.latest_status(member)
        if all(status.get(k) == v for k, v in expected.items()):
            return
        args = ["-f", f"state={state}", "-f", f"context={CONTEXT}", "-f", f"description={why}"]
        if url:
            args += ["-f", f"target_url={url}"]
        try:
            self.api(f"statuses/{sha}", *args)
        except CommandError:
            status = self.latest_status(member)
            if not all(status.get(k) == v for k, v in expected.items()):
                raise

    def push(self, sha, branch, expected):
        if branch == "integration":
            self.ensure_integration_unreserved()
        ref = f"refs/heads/{branch}"
        if self.refs(branch).get(branch, "") == sha:
            return True
        try:
            self.git("push", "--quiet", f"--force-with-lease={ref}:{expected}", "origin", f"{sha}:{ref}")
        except CommandError as error:
            if self.refs(branch).get(branch, "") != sha:
                print(str(error), file=sys.stderr)
                return False
        return True

    def main_requirements(self):
        # The service actor might be an admin. Do not silently use its automatic bypass.
        rules = self.api("rules/branches/main")
        requirements = []
        direct = True
        for rule in rules:
            if rule["type"] == "required_status_checks":
                requirements.extend((row["context"], row.get("integration_id"))
                                    for row in rule["parameters"]["required_status_checks"])
            elif rule["type"] not in ("creation", "deletion", "non_fast_forward"):
                direct = False
        if self.api("branches/main")["protected"]:
            try:
                classic = self.api("branches/main/protection")
            except CommandError as error:
                if "(HTTP 404)" not in str(error) or not rules:
                    raise
                classic = {}  # Only the active rulesets protect this branch.
            if any(classic.get(key) for key in ("required_pull_request_reviews", "restrictions")):
                direct = False
            if any((classic.get(key) or {}).get("enabled") for key in (
                    "required_conversation_resolution", "required_linear_history",
                    "required_signatures", "lock_branch")):
                direct = False
            required = classic.get("required_status_checks") or {}
            checks = required.get("checks") or [{"context": c} for c in required.get("contexts", [])]
            requirements.extend((row["context"], row.get("app_id")) for row in checks)
        return requirements, direct

    def rules_allow_promotion(self, tip):
        requirements, direct = self.main_requirements()
        if not direct:
            return False
        if not requirements:
            return True
        statuses = self.api(f"commits/{tip}/status?per_page=100")["statuses"]
        runs = self.api(f"commits/{tip}/check-runs?per_page=100")["check_runs"]
        return not missing_checks(requirements, statuses, runs)

    def audit(self):
        """Compare main's real required checks with the latest completed integration push."""
        requirements, direct = self.main_requirements()
        report = dict(repository=self.repo, required=requirements, direct_promotion_allowed=direct)
        path = f"actions/workflows/{WORKFLOW}/runs?branch=integration&event=push&status=completed&per_page=10"
        try:
            recent = self.api(path)["workflow_runs"]
        except CommandError as error:
            if "(HTTP 404)" not in str(error):
                raise
            recent = []
        run = next((r for r in recent if r["head_repository"]["full_name"] == self.repo), None)
        if run is None:
            return dict(report, result="no completed integration push")
        # Inspect the actual suite for this run, not identically named jobs from other workflows.
        suite = run["check_suite_id"]
        pages = self.api(f"check-suites/{suite}/check-runs?per_page=100", "--paginate", "--slurp")
        runs = [row for page in pages for row in page["check_runs"]]
        statuses = self.api(f"commits/{run['head_sha']}/status?per_page=100")["statuses"]
        missing = missing_checks(requirements, statuses, runs)
        return dict(report, run=run["html_url"], conclusion=run["conclusion"],
                    checks=[(row["name"], row["app"]["id"], row["conclusion"]) for row in runs],
                    missing=missing, result="matched" if not missing and run["conclusion"] == "success"
                    else "not verified")

    def promote(self, base, tip):
        # The lease is a compare-and-swap, not permission to rewrite main.
        if self.git("merge-base", "--is-ancestor", base, tip, okay=(0, 1))[0] != 0:
            raise CommandError(f"{tip} is not a fast-forward of {base}")
        return (queue_mode(self.repo) == "merge" and self.rules_allow_promotion(tip)
                and self.push(tip, "main", base))

    def join(self, member):
        number, sha = member
        if not SHA.fullmatch(sha) or not isinstance(number, int) or number < 1:
            raise CommandError("invalid pinned PR")
        self.git("fetch", "--quiet", "--no-tags", "--filter=blob:none", "origin", f"refs/pull/{number}/head")
        if self.git("rev-parse", "FETCH_HEAD")[1] != sha:
            return False
        if self.git("merge-base", "--is-ancestor", sha, "HEAD", okay=(0, 1))[0] == 0:
            return False
        if self.git("merge", "--quiet", "--no-ff", "--no-commit", sha, okay=(0, 1))[0]:
            unresolved = self.git("diff", "--name-only", "--diff-filter=U")[1]
            if not unresolved:
                raise CommandError(f"Git failed for #{number} without any conflicting paths")
            if unresolved != LEDGER or self.repo != "megamen32/agent-herder":
                self.git("merge", "--abort")
                self.status(member, "failure", "Conflict in joined tree")
                return False
            # The workflow source ledger is append-only, including rows introduced by this join.
            rows = dict.fromkeys((self.git("show", f":2:{LEDGER}")[1] + "\n"
                                  + self.git("show", f":3:{LEDGER}")[1]).splitlines())
            with open(f"{self.cwd}/{LEDGER}", "w", encoding="utf-8") as file:
                file.write("\n".join(rows) + "\n")
            self.git("add", "--", LEDGER)
        self.git("commit", "--quiet", "-m", f"Join #{number}")
        return True

    def record_workflows(self):
        ledger = Path(self.cwd) / LEDGER
        if not ledger.is_file() or self.repo != "megamen32/agent-herder":
            return
        before = ledger.read_text(encoding="utf-8")
        rows = set(before.splitlines())
        extra = []
        for source in sorted(ledger.parent.glob("*.ts")):
            row = f"{hashlib.sha256(source.read_bytes()).hexdigest()} {source.stem}"
            if row not in rows:
                extra.append(row)
        if extra:
            ledger.write_text(before + "\n".join(extra) + "\n", encoding="utf-8")
            self.git("add", "--", LEDGER)

    def publish(self, base, tip, group, rest, probe=None, urgent=False, failure_url=None):
        self.git("checkout", "--quiet", "--detach", base)
        joined = [member for member in group if self.join(member)]
        if not joined and not probe:
            # There may still be a sibling to check in this same look.
            if rest:
                return self.publish(base, tip, rest[0], rest[1:])
            return False
        self.record_workflows()
        pending = joined + [p for part in rest for p in part] + ([probe] if probe else [])
        message = MARKER + json.dumps(dict(base=base, group=joined, rest=rest, probe=probe, urgent=urgent, failure_url=failure_url,
                                           unchecked=[p[0] for p in pending if p[0] in self.unchecked]))
        self.git("commit", "--quiet", "--allow-empty", "-m", message)
        head = self.git("rev-parse", "HEAD")[1]
        # Exactly one writer can replace the observed tip, even across overlapping workflow ticks.
        if not self.push(head, "integration", tip):
            return False
        return True


PREPUSH_CONTEXT = "herder / local prepush"


def accepts_prepush(blob, sha, receipt):
    return receipt.get("sha") == sha and any(
        status["context"] == PREPUSH_CONTEXT and
        (status["state"], status["description"]) in (
            ("success", "PASSED " + blob), ("error", "NOT_CHECKED " + blob))
        for status in receipt["statuses"])


def prepush_receipt(github, sha):
    path = f"commits/{sha}/status?per_page=100"
    page = 1
    while True:
        try:
            result = github.api(path if page == 1 else f"{path}&page={page}")
        except CommandError as error:
            if "(HTTP 404)" in str(error):
                return {}  # Head no longer visible; let other candidates proceed.
            raise
        statuses = result["statuses"]
        if len(statuses) < 100 or any(s["context"] == PREPUSH_CONTEXT for s in statuses):
            return result
        page += 1


GRACE_SECONDS = 1800  # How long a head waits for its author's receipt.


def admission(blob, sha, receipt, age):
    """Pure: "checked", "unchecked" (the batch is its first compile), or None to keep the head out."""
    if receipt.get("sha") != sha:
        return None
    if accepts_prepush(blob, sha, receipt):
        passed = any(s["context"] == PREPUSH_CONTEXT and s["state"] == "success" for s in receipt["statuses"])
        return "checked" if passed else "unchecked"
    red = any(s["context"] == PREPUSH_CONTEXT and s["state"] in ("failure", "pending") for s in receipt["statuses"])
    return None if red or age < GRACE_SECONDS else "unchecked"


def head_age(github, sha):
    date = github.api(f"commits/{sha}")["commit"]["committer"]["date"]
    return time.time() - datetime.fromisoformat(date.replace("Z", "+00:00")).timestamp()


def prepush_candidates(github, candidates):
    """Opt-in belongs to the trusted default branch. Fail open: a missing receipt only delays a head."""
    try:
        config = github.api("contents/.herder-prepush.json?ref=main")
    except CommandError as error:
        if "(HTTP 404)" not in str(error) and str(error) != "HTTP 404":
            raise
        return candidates
    blob = config.get("sha", "")
    if config.get("type") != "file" or not SHA.fullmatch(blob):
        raise CommandError("invalid local pre-push configuration reference")
    allowed, unchecked = [], []
    for number, sha in candidates:
        if not SHA.fullmatch(sha):
            continue
        receipt = prepush_receipt(github, sha)
        verdict = admission(blob, sha, receipt, 0)
        if verdict is None and receipt.get("sha") == sha:
            verdict = admission(blob, sha, receipt, head_age(github, sha))
        if verdict:
            allowed.append([number, sha])
        if verdict == "unchecked":
            unchecked.append(number)
    github.unchecked = unchecked
    return allowed


def main(args):
    if args[0] == "mode":
        print(queue_mode(args[1]))
        return
    if args[0] == "audit":
        with tempfile.TemporaryDirectory(prefix="herder-integration-audit-") as cwd:
            report = GitHub(args[1], cwd).audit()
        print(json.dumps(report, ensure_ascii=False))
        return 0 if report["result"] == "matched" else 1
    repo, payload = args
    mode = queue_mode(repo)
    if mode == "off":
        print("integration is disabled")
        return
    candidates, urgent = json.loads(payload)
    with tempfile.TemporaryDirectory(prefix="herder-integration-") as cwd:
        github = GitHub(repo, cwd)
        if github.api(f"actions/workflows/{WORKFLOW}")["state"] != "active":
            sys.exit(f"{WORKFLOW} is not active in {repo}; no ref changed")
        eligible = prepush_candidates(github, candidates)
        urgent = [member for member in urgent if member in eligible]
        held = [f"#{number}" for number, sha in candidates if [number, sha] not in eligible]
        print(tick(github, mode, eligible, urgent))
        if held:
            print("Waiting for a current local pre-push receipt: " + ", ".join(held))


if __name__ == "__main__":
    try:
        sys.exit(main(sys.argv[1:]))
    except CommandError as error:
        sys.exit(str(error))
