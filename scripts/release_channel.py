#!/usr/bin/env python3
"""Release channels: which version a tag means, which channel it goes to, when a dev build is published.

Pure decisions (parse_version, check_release, previous_release, cap_notes, dev_decision, bundle_name) and a thin CLI for CI.
The rules are described in docs/release-channels.md.

    release_channel.py release vX.Y.Z[-rc.N]   -> checks the version, prints GITHUB_OUTPUT lines
    release_channel.py notes                   -> stdin to stdout, cut to what GitHub accepts
    release_channel.py dev <new-sha> <published-sha or "">  -> publish=true|false
    release_channel.py pack <binaries-dir> <web-dir> <version> <sha> <out-dir> [target]
"""
import hashlib
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tarfile

TARGET = "x86_64-unknown-linux-gnu"
MAC_TARGETS = ("aarch64-apple-darwin", "x86_64-apple-darwin")
VERSION = re.compile(r"v(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-rc\.([1-9]\d*))?")


def parse_version(tag):
    """`v1.2.3` -> (1, 2, 3, inf), `v1.2.3-rc.4` -> (1, 2, 3, 4); None if it is not a release tag."""
    match = VERSION.fullmatch(tag)
    if not match:
        return None
    major, minor, patch, rc = match.groups()
    return int(major), int(minor), int(patch), int(rc) if rc else float("inf")


def check_release(tag, head, tagged, on_main, published):
    """Error text, or None when commit `head` may be released as `tag`.

    `tagged`: the commit an existing tag points to, or "". `published`: tags of existing releases.
    """
    version = parse_version(tag)
    if version is None:
        return f"{tag}: expected vX.Y.Z (stable) or vX.Y.Z-rc.N (trial build)"
    if not on_main:
        return f"{tag}: the commit is not in main; merge it first, releases are cut from main"
    if tagged and tagged != head:
        return f"{tag} already points to {tagged}, not to {head}; run the workflow on the tag or take the next number"
    if tag in published:
        return f"{tag} is already released; released versions never change, take the next patch number"
    newer = [other for other in published if (parse_version(other) or ()) > version]
    if newer:
        newest = max(newer, key=parse_version)
        return f"{tag} is older than the released {newest}; stable only moves forward"
    return None


def previous_release(tag, published):
    """The release the notes of `tag` start from, or "": a stable version skips its own trial builds."""
    version = parse_version(tag)
    final = version[3] == float("inf")
    older = [other for other in published
             if (known := parse_version(other)) and known < version and (known[3] == float("inf") or not final)]
    return max(older, key=parse_version, default="")


def cap_notes(text, limit=100_000):
    """GitHub refuses release notes over 125000 characters; keep whole lines from the top."""
    if len(text) <= limit:
        return text
    return text[:limit].rpartition("\n")[0] + "\n\n(The list is cut: it is too long for a release page.)\n"


def dev_decision(new, published, new_descends_from_published):
    """Publish a green main build unless a newer one is already there (runs finish out of order)."""
    return not published or (new != published and new_descends_from_published)


def bundle_name(target=TARGET, sha=None):
    if target == TARGET:
        return f"agent-herder-{target}.tar.gz"
    if target in MAC_TARGETS and isinstance(sha, str) and re.fullmatch(r"[0-9a-f]{40}", sha):
        # The dev tag is immutable; its assets advance. A source-qualified
        # macOS filename cannot silently select an older asynchronously built binary.
        return f"agent-herder-{target}-{sha}.tar.gz"
    raise ValueError("unsupported release target or missing source identity")


def commit(name):
    done = subprocess.run(["git", "rev-parse", "-q", "--verify", name + "^{commit}"], capture_output=True, text=True)
    return done.stdout.strip()


def git_ok(*args):
    return subprocess.run(["git", *args], capture_output=True).returncode == 0


def release(tag, published):
    on_main = git_ok("merge-base", "--is-ancestor", "HEAD", "origin/main")
    error = check_release(tag, commit("HEAD"), commit(f"refs/tags/{tag}"), on_main, published)
    if error:
        raise SystemExit(f"::error::{error}")
    prerelease = parse_version(tag)[3] != float("inf")
    print(f"version={tag}\nprerelease={str(prerelease).lower()}\nprevious={previous_release(tag, published)}")


def sha256(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def pack_helpers(repo, root):
    shutil.copytree(repo / "deploy/herder-helpers/units", root / "units")
    for relative in (
        "deploy/account-guard-copy/account-guard-copy",
        "deploy/build-keeper/build_keeper.py",
        "deploy/cargo-target-sweep/cargo-target-sweep.py",
        "deploy/cargo-target-sweep/project-files-sweep.py",
        "deploy/fleet-agent-rules-sync/fleet-agent-rules-sync.py",
        "deploy/limit-readings/pull.sh",
        "deploy/limit-readings/remote.py",
        "deploy/limit-watch/watch.py",
        "deploy/own-links-watch/start.sh",
        "scripts/main_compiles_mail.py",
        "scripts/release_channel.py",
        "scripts/release_reliability.py",
        "scripts/session_copy/session_copy.py",
    ):
        dest = root / relative
        dest.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy(repo / relative, dest)


def pack(binaries, web, version, sha, out, *, target=TARGET):
    name = bundle_name(target, sha)
    root = out / "agent-herder"
    (root / "bin").mkdir(parents=True)
    for source in sorted(p for p in binaries.iterdir() if p.name not in ("SOURCE_SHA", "SHA256SUMS")):
        destination = root / "bin" / source.name
        if source.name == "typescript" and source.is_dir():
            shutil.copytree(source, destination)
        else:
            shutil.copy(source, destination)
            destination.chmod(0o755)
    shutil.copytree(web, root / "web-static")
    repo = Path(__file__).resolve().parents[1]
    shutil.copy(repo / "LICENSE", root / "LICENSE")
    shutil.copy(repo / "scripts/install.sh", root / "install.sh")
    shutil.copy(repo / "scripts/start-local.py", root / "start-local.py")
    shutil.copy(repo / "scripts/platform_service.py", root / "platform_service.py")
    if target == TARGET:
        pack_helpers(repo, root / "helpers")
        build_keeper = root / "build-keeper"
        build_keeper.mkdir()
        for member in ("install.sh", "build_lease.py", "build_lease_disk.py", "build_lease_cargo.py", "machines.json"):
            shutil.copy(repo / "deploy/build-keeper" / member, build_keeper / member)
    (root / "VERSION").write_text(version + "\n")
    (root / "SOURCE_SHA").write_text(sha + "\n")
    (root / "TARGET").write_text(target + "\n")
    bundle = out / name
    with tarfile.open(bundle, "w:gz") as archive:
        archive.add(root, "agent-herder")
    (out / (bundle.name + ".sha256")).write_text(f"{sha256(bundle)}  {bundle.name}\n")
    if target == TARGET:
        shutil.copy(repo / "scripts/install.sh", out / "install.sh")
        (out / "SOURCE_SHA").write_text(sha + "\n")
        (out / "VERSION").write_text(version + "\n")
    shutil.rmtree(root)


def main(argv):
    command, args = argv[0], argv[1:]
    if command == "release":
        release(args[0], sys.stdin.read().split())
    elif command == "notes":
        print(cap_notes(sys.stdin.read()), end="")
    elif command == "dev":
        new, published = args
        descends = bool(published) and git_ok("merge-base", "--is-ancestor", published, new)
        print(f"publish={str(dev_decision(new, published, descends)).lower()}")
    elif command == "pack":
        pack(Path(args[0]), Path(args[1]), args[2], args[3], Path(args[4]),
             target=args[5] if len(args) == 6 else TARGET)
    else:
        raise SystemExit(__doc__)


if __name__ == "__main__":
    main(sys.argv[1:])
