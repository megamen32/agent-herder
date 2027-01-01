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


def history(repo, rev, previous, exclude=""):
    args = [rev]
    if previous:
        args.append(f"^{previous}")
    if exclude:
        args.append(f"^{exclude}")
    text = git(repo, "log", "--first-parent", "-z", "--format=%H%x00%P%x00%s%x00%b", *args)
    if not text:
        return []
    fields = text.rstrip("\x00").split("\x00")
    if len(fields) % 4 == 3:
        fields.append("")
    rows = []
    for sha, parents, subject, body in zip(fields[::4], fields[1::4], fields[2::4], fields[3::4]):
        ancestry = parents.split()
        if re.fullmatch(r"Merge pull request #\d+ from .+/integration", subject) and len(ancestry) == 2:
            rows.extend(history(repo, ancestry[1], previous, ancestry[0]))
        elif subject.startswith("Join ") and len(ancestry) == 2:
            tip = git(repo, "log", "-1", "--no-merges", "--format=%H", f"{ancestry[0]}..{ancestry[1]}") or ancestry[1]
            title = git(repo, "show", "-s", "--format=%s", tip)
            detail = git(repo, "show", "-s", "--format=%b", tip)
            if re.fullmatch(r"Join #\d+", subject):
                rows.append((sha, subject, f"{title}\n{detail}"))
            else:
                rows.append((sha, title, detail))
        else:
            rows.append((sha, subject, body))
    return rows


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
