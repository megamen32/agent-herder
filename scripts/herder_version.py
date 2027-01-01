#!/usr/bin/env python3
"""Resolve a build number and write an auditable changelog from main's first parents."""

import argparse
import re
import subprocess

from release_channel import cap_notes, parse_version


def git(*args):
    return subprocess.check_output(["git", *args], text=True).strip()


def build_version(base, sha, generation, tag=""):
    if not re.fullmatch(r"[0-9a-f]{40}", sha) or generation < 1:
        raise ValueError("version builds need a full commit and its first-parent ordinal")
    if parse_version("v" + base) is None or "-" in base:
        raise ValueError("herder Cargo package version must be X.Y.Z")
    if tag:
        if parse_version(tag) is None or tag[1:].split("-")[0] != base:
            raise ValueError(f"{tag}: expected v{base} or v{base}-rc.N; set the release base in crates/herder/Cargo.toml")
        return tag[1:]
    return f"{base}-dev.{generation}+{sha}"


def package_version(manifest):
    # The release crate deliberately uses a literal version in its [package]
    # table. Refuse inherited or ambiguous versions instead of stamping a guess.
    table = re.search(r"(?ms)^\[package\]\s*\n(.*?)(?=^\[|\Z)", manifest)
    versions = re.findall(r'(?m)^\s*version\s*=\s*"([^"]+)"\s*(?:#.*)?$', table[1]) if table else []
    if len(versions) != 1:
        raise ValueError("expected one literal version in the [package] table")
    return versions[0]


def version_for(sha, tag=""):
    sha = git("rev-parse", sha + "^{commit}")
    base = package_version(git("show", f"{sha}:crates/herder/Cargo.toml"))
    if git("rev-parse", "--is-shallow-repository") == "true":
        raise ValueError("use a complete checkout (fetch-depth: 0) to number dev builds")
    return build_version(base, sha, int(git("rev-list", "--count", "--first-parent", sha)), tag)


def release_entry(subject, sha, body=""):
    # Squash and merge-queue titles carry the pull number. Conventional titles
    # are an explicit classification; an unmarked change is never a patch fix.
    match = re.search(r"\(#(\d+)\)$|^Merge pull request #(\d+)\b", subject)
    reference = "#" + (match[1] or match[2]) if match else sha[:12]
    if match and match[2] and body.strip():
        subject = body.strip().splitlines()[0]
    prefix = r"(?:\([^)]*\))?"
    kind = (
        "Breaking" if re.match(rf"(?:breaking:|[a-z]+{prefix}!:)", subject, re.I)
        else "Repaired" if re.match(rf"(?:fix|repair){prefix}:", subject, re.I)
        else "New"
    )
    title = re.sub(r"\s+\(#\d+\)$", "", subject)
    return kind, f"- {title} ({reference})" if not title.startswith(f"Merge pull request {reference}") else f"- {title}"


def render_notes(version, sha, entries, patch_only=False):
    sections = {kind: [] for kind in ("Breaking", "New", "Repaired")}
    for kind, line in entries:
        sections[kind].append(line)
    if patch_only and (sections["Breaking"] or sections["New"]):
        raise ValueError("patch release contains non-repairs: " + "; ".join(sections["Breaking"] + sections["New"]))
    lines = [f"# Herder {version}", "", f"Source: `{sha}`.", ""]
    for kind, changes in sections.items():
        lines.extend([f"## {kind}", "", *(changes or ["- None."]), ""])
    return cap_notes("\n".join(lines))


def notes(sha, version, previous, stable):
    if previous:
        git("merge-base", "--is-ancestor", previous, sha)
        revision = f"{previous}..{sha}"
    else:
        revision = sha
    sha = git("rev-parse", sha + "^{commit}")
    current = parse_version(version) if stable else None
    prior = parse_version(previous) if stable else None
    patch = bool(current and prior and current[:2] == prior[:2] and current[2] > prior[2])
    rows = git("log", "--first-parent", "--format=%H%x00%s%x00%b%x00END", revision).split("\0END")
    entries = [release_entry(subject, commit, body)
               for commit, subject, body in (row.lstrip().split("\0", 2) for row in rows if row.strip())]
    return render_notes(version.removeprefix("v"), sha, entries, patch)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=["version", "notes"])
    parser.add_argument("sha")
    parser.add_argument("--version", default="")
    parser.add_argument("--previous", default="")
    parser.add_argument("--stable", action="store_true")
    args = parser.parse_args()
    if args.command == "version":
        print(version_for(args.sha, args.version))
    else:
        print(notes(args.sha, args.version, args.previous, args.stable))


if __name__ == "__main__":
    main()
