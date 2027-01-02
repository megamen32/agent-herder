#!/usr/bin/env python3
"""Compute the version of a build and render the PRs that actually landed in it."""
import argparse
from dataclasses import dataclass, replace
import json
import re
import subprocess
import sys

from release_channel import parse_version

MANIFEST = "crates/herder/Cargo.toml"
NUM = r"(?:0|[1-9][0-9]*)"
CORE = rf"{NUM}\.{NUM}\.{NUM}"
DEV = re.compile(rf"(?P<core>{CORE})-dev\.[1-9][0-9]*\+g(?P<sha>[0-9a-f]{{12}})")
CHANGE = re.compile(r"^(?:(?:feat|fix|perf|refactor|revert|build|chore|docs|test)"
                    r"(?:\([^)]*\))?!:|breaking(?: change)?[!: ])", re.I)
REPAIR = re.compile(r"^(?:fix(?:es|ed)?|repair(?:s|ed)?|hotfix|revert|bugfix)"
                    r"(?:\([^)]*\))?(?:\s|:)", re.I)
PR_MERGE = re.compile(r"Merge pull request #([1-9][0-9]*) from (.*)")
PR_JOIN = re.compile(r"Join #([1-9][0-9]*)(?: .*)?")
PR_SQUASH = re.compile(r"(.*?) \(#([1-9][0-9]*)\)")


def core_version(manifest):
    package = manifest.partition("[package]")[2].split("\n[", 1)[0]
    version = re.search(rf'^version\s*=\s*"({CORE})"\s*$', package, re.M)
    if not version:
        raise ValueError(f"{MANIFEST}: expected a product version X.Y.Z")
    return version[1]


def build_version(core, sequence=None, sha=None, tag=None):
    if tag:
        if not parse_version(tag) or tag[1:].split("-rc.", 1)[0] != core:
            raise ValueError(f"{tag}: expected v{core} (or its -rc.N tag) from {MANIFEST}")
        return tag[1:]
    if not sequence or sequence < 1 or not sha or not re.fullmatch(r"[0-9a-f]{40}", sha):
        raise ValueError("dev builds need first-parent history and an exact source commit")
    return f"{core}-dev.{sequence}+g{sha[:12]}"


def promotion_tag(version, sha):
    match = DEV.fullmatch(version or "")
    if match is None or match["sha"] != sha[:12]:
        return None
    return "v" + match["core"]


@dataclass(frozen=True)
class Commit:
    sha: str
    parents: tuple
    subject: str
    body: str = ""


@dataclass(frozen=True)
class Note:
    sha: str
    title: str
    pr: str = ""
    breaking: bool = False


def read_log(payload):
    rows = (row.lstrip("\n").split("\x1f", 3) for row in payload.split("\0") if row.strip())
    return {sha: Commit(sha, tuple(parents.split()), subject, body)
            for sha, parents, subject, body in rows}


def notes_from(commits, head):
    """Expand integration batches but count a squash, merge or Join #N only once."""
    pending, visited, prs, notes = [head], set(), set(), []

    def joined_title(sha):
        while (item := commits.get(sha)) is not None:
            if len(item.parents) <= 1:
                return item.subject, item.body
            sha = item.parents[0]
        return "", ""

    while pending:
        sha = pending.pop()
        if sha in visited or sha not in commits:
            continue
        visited.add(sha)
        commit = commits[sha]
        subject, body, pr = commit.subject, commit.body, ""
        if subject.startswith("Herder integration CI v1 "):
            pending.extend(commit.parents)
            continue
        if match := PR_MERGE.fullmatch(subject):
            if match[2].rsplit("/", 1)[-1] == "integration":
                pending.extend(commit.parents)
                continue
            pr = match[1]
            subject = next((line for line in body.splitlines() if line.strip()), subject)
        elif match := PR_JOIN.fullmatch(subject):
            pr = match[1]
            title, details = joined_title(commit.parents[-1]) if len(commit.parents) > 1 else ("", "")
            subject, body = title or subject, details or body
        elif match := PR_SQUASH.fullmatch(subject):
            subject, pr = match.groups()
        elif len(commit.parents) > 1:
            pending.extend(commit.parents)
            continue
        pending.extend(commit.parents[:1])
        if not pr or pr not in prs:
            notes.append(Note(sha, subject, pr, bool(re.search(r"^BREAKING CHANGE:", body, re.M))))
            prs.add(pr)
    return notes


def apply_pr_titles(notes, titles):
    # Keep the BREAKING CHANGE marker from the merged history.
    return [replace(note, title=titles[note.pr]) if note.pr in titles else note for note in notes]


def resolve_pr_titles(notes, repo):
    # Read-only GitHub edge; keep the git title if a PR has no visible title.
    prs = sorted({n.pr for n in notes if n.pr}, key=int)
    titles = {}
    owner, name = repo.split("/", 1)
    for i in range(0, len(prs), 30):
        batch = prs[i:i + 30]
        fields = " ".join(f"pr{n}:pullRequest(number:{int(n)}){{title}}" for n in batch)
        query = "query($owner:String!,$name:String!){repository(owner:$owner,name:$name){" + fields + "}}"
        result = subprocess.run(["gh", "api", "graphql", "-f", f"query={query}",
                                 "-f", f"owner={owner}", "-f", f"name={name}"],
                                capture_output=True, text=True, timeout=30)
        try:
            rows = json.loads(result.stdout).get("data", {}).get("repository") or {}
        except (ValueError, AttributeError):
            rows = {}
        for n in batch:
            if title := (rows.get(f"pr{n}") or {}).get("title"):
                titles[n] = title
        if any(n not in titles for n in batch):
            print("Warning: some PR titles were unavailable; using the merged git history for them.", file=sys.stderr)
    return apply_pr_titles(notes, titles)


def section(note):
    if note.breaking or CHANGE.match(note.title):
        return "Breaking"
    return "Repairs" if REPAIR.match(note.title) else "New and changed"


def patch_error(tag, previous, notes, descendant):
    if not previous or not tag or not parse_version(tag):
        return None
    prior, current = parse_version(previous), parse_version(tag)
    if prior is None:
        return f"{previous}: invalid previous release"
    if prior[:2] != current[:2] or prior[2] == current[2]:
        return None
    if current[2] != prior[2] + 1 or not descendant or not notes:
        return f"{tag} must be the next patch and contain repairs on top of {previous}"
    for note in notes:
        if section(note) != "Repairs":
            return f"{tag} is repairs-only; not a repair: {note.title} ({'#' + note.pr if note.pr else note.sha[:12]})"
    return None


def render(version, notes, base, repo):
    text = [f"## {version}", f"Changes since `{base}`." if base else "First release.", ""]
    for heading in ("New and changed", "Repairs", "Breaking"):
        text += [f"### {heading}", ""]
        entries = [note for note in notes if section(note) == heading]
        for note in entries:
            title = " ".join(note.title.split()).replace("<", "&lt;").replace(">", "&gt;")
            link = f"[#{note.pr}]({repo}/pull/{note.pr})" if note.pr else f"[{note.sha[:12]}]({repo}/commit/{note.sha})"
            text.append(f"- {title} ({link})")
        text += ([] if entries else ["None."]) + [""]
    return "\n".join(text) + "\n"


def git(*args):
    return subprocess.check_output(["git", *args], text=True).strip()


def ancestor(base, head):
    return subprocess.run(["git", "merge-base", "--is-ancestor", base, head], check=False).returncode == 0


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    cmd = parser.add_subparsers(dest="command", required=True)
    build = cmd.add_parser("build")
    build.add_argument("--head", default="HEAD")
    build.add_argument("--tag")
    notes = cmd.add_parser("notes")
    notes.add_argument("--head", default="HEAD")
    notes.add_argument("--base", default="")
    notes.add_argument("--previous-stable", default="")
    notes.add_argument("--version", required=True)
    notes.add_argument("--github-repository", help="resolve the merged PR titles via GitHub")
    notes.add_argument("--repo", default="https://github.com/megamen32/agent-herder")
    args = parser.parse_args()
    head = git("rev-parse", "--verify", f"{args.head}^{{commit}}")
    if args.command == "build":
        core = core_version(git("show", f"{head}:{MANIFEST}"))
        if args.tag:
            print(build_version(core, tag=args.tag))
        else:
            if git("rev-parse", "--is-shallow-repository") != "false":
                parser.error("dev numbering needs the full commit history (checkout fetch-depth: 0)")
            print(build_version(core, int(git("rev-list", "--first-parent", "--count", head)), head))
    else:
        if args.base and not ancestor(args.base, head):
            parser.error(f"{args.base} is not an ancestor of {head}")
        log = git("log", "--format=%H%x1f%P%x1f%s%x1f%b%x00", f"{args.base}..{head}" if args.base else head)
        changes = notes_from(read_log(log), head)
        if args.github_repository:
            try:
                changes = resolve_pr_titles(changes, args.github_repository)
            except (OSError, subprocess.TimeoutExpired) as error:
                print(f"Warning: using titles in git history ({type(error).__name__}).", file=sys.stderr)
        if args.previous_stable and args.base != args.previous_stable:
            parser.error("a numbered release must list the whole range from the previous stable release")
        if error := patch_error("v" + args.version.removeprefix("v"), args.previous_stable, changes, True):
            parser.error(error)
        print(render(args.version, changes, args.base, args.repo), end="")


if __name__ == "__main__":
    try:
        main()
    except (ValueError, KeyError) as error:
        sys.exit(str(error))
