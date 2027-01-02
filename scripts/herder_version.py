#!/usr/bin/env python3
"""Resolve a build version and render release notes from the checked-out Git history."""
import argparse
from pathlib import Path
import re
import subprocess

ROOT = Path(__file__).resolve().parents[1]
SEMVER = r"(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)"
GROUPS = ("Breaking", "New", "Repaired")


def build_version(base, sha, count, tag=""):
    if not re.fullmatch(SEMVER, base):
        raise ValueError(f"invalid package version: {base}")
    if tag:
        if not re.fullmatch(r"v" + re.escape(base) + r"(?:-rc\.[1-9][0-9]*)?", tag):
            raise ValueError(f"{tag} does not match package version {base}")
        return tag[1:]
    if not re.fullmatch("[a-f0-9]{40}", sha) or count < 1:
        raise ValueError("expected exact source and its first-parent sequence number")
    return f"{base}-dev.{count}+{sha}"


def git(repo, *args):
    return subprocess.check_output(["git", "-C", str(repo), *args], text=True).strip()


def version_at(repo=ROOT, rev="HEAD", tag=""):
    sha = git(repo, "rev-parse", f"{rev}^{{commit}}")
    manifest = git(repo, "show", f"{sha}:crates/herder/Cargo.toml")
    package = manifest.split("[package]", 1)[1].split("\n[", 1)[0]
    base = re.search(r'^version\s*=\s*"([^"]+)"$', package, re.MULTILINE)[1]
    if not tag and git(repo, "rev-parse", "--is-shallow-repository") == "true":
        raise ValueError("dev numbering needs the full Git history (fetch-depth: 0)")
    count = int(git(repo, "rev-list", "--first-parent", "--count", sha)) if not tag else 0
    return build_version(base, sha, count, tag)


def change_group(subject, body):
    if re.search(r"(?im)^(?:Breaking[ -]Change:|(?:feat|fix|perf|refactor)(?:\([^)]*\))?!:)", subject + "\n" + body):
        return "Breaking"
    if re.match(r"(?i)^(?:fix(?:\([^)]*\))?:|(?:fix|repair)\b)", subject):
        return "Repaired"
    return "New"


def changes(records, repository):
    """Fold direct PR merges, squash merges and integration's `Join #N` markers."""
    seen = set()
    rows = []
    for sha, subject, body in records:
        merge = re.fullmatch(r"Merge pull request #(\d+) from (.+)", subject)
        join = re.fullmatch(r"Join #(\d+)", subject)
        squash = re.search(r" \(#(\d+)\)$", subject)
        if merge and merge[2].endswith("/integration"):
            continue
        if subject.startswith("Merge ") and not merge:
            continue
        number = (merge or join or squash)[1] if (merge or join or squash) else None
        if number in seen:
            continue
        if number:
            seen.add(number)
        title = body.split("\n", 1)[0].strip() if merge or join else subject
        if not title:
            title = subject
        ref = f"[#{number}]({repository}/pull/{number})" if number else f"[{sha[:8]}]({repository}/commit/{sha})"
        rows.append((change_group(title, body), title, ref))
    return rows


def parse_history_log(text):
    """Parse Git's captured NUL-delimited observations without performing I/O."""
    if not text:
        return []
    fields = text.rstrip("\x00").split("\x00")
    if len(fields) % 4 == 3:
        fields.append("")
    if len(fields) % 4:
        raise ValueError("malformed Git history observation")
    return [
        (sha, tuple(parents.split()), subject, body)
        for sha, parents, subject, body
        in zip(fields[::4], fields[1::4], fields[2::4], fields[3::4])
    ]


def history_requests(records):
    """Purely classify commits and return the extra Git observations they need."""
    integrations = []
    joins = []
    for sha, parents, subject, _body in records:
        if re.fullmatch(r"Merge pull request #\d+ from .+/integration", subject) and len(parents) == 2:
            integrations.append((sha, parents[1], parents[0]))
        elif subject.startswith("Join ") and len(parents) == 2:
            joins.append((sha, parents[0], parents[1]))
    return integrations, joins


def history_rows(observation):
    """Reduce captured Git observations into release records without I/O."""
    records, expanded, joined = observation
    integrations, joins = history_requests(records)
    integration_shas = {sha for sha, _, _ in integrations}
    join_shas = {sha for sha, _, _ in joins}
    rows = []
    for record in records:
        sha, _parents, subject, body = record
        if sha in integration_shas and sha in expanded:
            rows.extend(history_rows(expanded[sha]))
        elif sha in join_shas and sha in joined:
            candidates, fallback = joined[sha]
            tip = candidates[0] if candidates else fallback
            if tip is None:
                rows.append((sha, subject, body))
            elif re.fullmatch(r"Join #\d+", subject):
                rows.append((sha, subject, f"{tip[2]}\n{tip[3]}"))
            else:
                rows.append((sha, tip[2], tip[3]))
        else:
            rows.append((sha, subject, body))
    return rows


def observe_history(repo, rev, previous, exclude=""):
    """Collect Git observations; history decisions live in pure functions above."""
    args = [rev]
    if previous:
        args.append(f"^{previous}")
    if exclude:
        args.append(f"^{exclude}")
    records = parse_history_log(
        git(repo, "log", "--first-parent", "-z", "--format=%H%x00%P%x00%s%x00%b", *args)
    )
    integration_requests, join_requests = history_requests(records)
    expanded = {
        sha: observe_history(repo, branch, previous, exclude_branch)
        for sha, branch, exclude_branch in integration_requests
    }
    joined = {}
    for sha, left, right in join_requests:
        candidates = parse_history_log(
            git(
                repo, "log", "-1", "--no-merges",
                "--format=%H%x00%P%x00%s%x00%b", f"{left}..{right}",
            )
        )
        fallback = parse_history_log(
            git(repo, "show", "-s", "--format=%H%x00%P%x00%s%x00%b", right)
        )
        joined[sha] = (candidates, fallback[0] if fallback else None)
    return records, expanded, joined


def history(repo, rev, previous, exclude=""):
    return history_rows(observe_history(repo, rev, previous, exclude))

def patch_update(previous, version):
    if not re.fullmatch("v" + SEMVER, previous) or not re.fullmatch("v" + SEMVER, version):
        return False
    old = previous[1:].split(".")
    new = version[1:].split(".")
    return new[:2] == old[:2] and int(new[2]) > int(old[2])


def render(version, rows, repairs_only=False):
    if repairs_only and any(group != "Repaired" for group, _, _ in rows):
        raise ValueError("patch release contains changes not marked as repairs")
    lines = [f"## {version}"]
    for group in GROUPS:
        items = [f"- {title} ({ref})" for kind, title, ref in rows if group == kind]
        if items:
            lines.extend(["", f"### {group}", *items])
    if not rows:
        lines.extend(["", "No changes in this range."])
    return "\n".join(lines)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=["version", "notes"])
    parser.add_argument("--rev", default="HEAD")
    parser.add_argument("--tag", default="")
    parser.add_argument("--previous", default="")
    parser.add_argument("--repository", default="https://github.com/megamen32/agent-herder")
    args = parser.parse_args()
    version = version_at(ROOT, args.rev, args.tag)
    if args.command == "version":
        print(version)
    else:
        rows = changes(history(ROOT, args.rev, args.previous), args.repository)
        print(render(version, rows, patch_update(args.previous, args.tag)))


if __name__ == "__main__":
    main()
