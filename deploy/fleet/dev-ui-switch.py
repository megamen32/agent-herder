#!/usr/bin/env python3
"""Activate a staged, immutable BezHarness UI on the personal dev site only."""
import argparse
import fcntl
import filecmp
import os
import re
import stat
import tempfile
from pathlib import Path
from html.parser import HTMLParser
from urllib.parse import urlsplit

BASE = Path("/var/www/agent-herder-ui")
SHA = re.compile(r"[0-9a-f]{40}\Z")
HASHED = re.compile(r"[a-zA-Z0-9_.-]+-[a-zA-Z0-9_-]{8,}\.[a-zA-Z0-9]+\Z")


def require(path, kind):
    s = path.lstat()  # Never follow symlinks in staged bundles or asset storage.
    if not kind(s.st_mode) or s.st_uid != os.geteuid() or s.st_mode & 0o022:
        raise ValueError(f"unsafe ownership, permissions, or type: {path}")
    if stat.S_IMODE(s.st_mode) != (0o755 if kind is stat.S_ISDIR else 0o644):
        raise ValueError(f"expected a normalized public UI bundle: {path}")


class EntryAssets(HTMLParser):
    def __init__(self):
        super().__init__()
        self.paths = set()

    def handle_starttag(self, tag, attrs):
        for key, value in attrs:
            if key in ("src", "href") and value:
                path = urlsplit(value).path
                if path.startswith("/assets/"):
                    self.paths.add(path.removeprefix("/assets/"))


def switch(base, sha, expect=None, initialize=False):
    if not SHA.fullmatch(sha) or (expect is not None and not SHA.fullmatch(expect)):
        raise ValueError("use full lowercase Git SHA values")
    if initialize and expect is not None:
        raise ValueError("--initialize and --expect are mutually exclusive")
    require(base, stat.S_ISDIR)
    # Serialize all switchers, without writing a lockfile into the served tree.
    fd = os.open(base, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX)
        current = base / "current"
        try:
            previous = os.readlink(current)
        except FileNotFoundError:
            previous = None
        if previous is not None and not SHA.fullmatch(previous):
            raise ValueError("current is not a relative release SHA")
        if initialize != (previous is None):
            raise ValueError("use --initialize only for the first activation")
        if expect is not None and previous != expect:
            raise ValueError(f"expected {expect} but current is {previous}; not changed")
        archive = base / "retained"
        assets = archive / "assets"
        candidates = {}
        # Seed old bundles during migration, and retain every later release's
        # hashed URLs so a browser with old HTML can still load its assets.
        for revision in dict.fromkeys((previous, sha)):
            if revision is None:
                continue
            release = base / revision
            require(release, stat.S_ISDIR)
            require(release / "index.html", stat.S_ISREG)
            require(release / "assets", stat.S_ISDIR)
            html = EntryAssets()
            html.feed((release / "index.html").read_text(encoding="utf-8"))
            if not any(HASHED.fullmatch(name) and name.endswith(".js") for name in html.paths):
                raise ValueError(f"no versioned JS entrypoint in {revision}")
            for name in html.paths:
                if Path(name).name != name or name in (".", ".."):
                    raise ValueError(f"invalid asset URL in {revision}")
                require(release / "assets" / name, stat.S_ISREG)
            for src in (release / "assets").iterdir():
                require(src, stat.S_ISREG)
                if not HASHED.fullmatch(src.name):
                    continue
                existing = candidates.setdefault(src.name, src)
                if existing != src and not filecmp.cmp(existing, src, shallow=False):
                    raise ValueError(f"content collision: {src.name}")
        for folder in (archive, assets):
            folder.mkdir(mode=0o755, exist_ok=True)
            require(folder, stat.S_ISDIR)
        missing = []
        for name, src in candidates.items():
            dest = assets / name
            try:
                require(dest, stat.S_ISREG)
            except FileNotFoundError:
                missing.append((src, dest))
                continue
            if not filecmp.cmp(src, dest, shallow=False):
                raise ValueError(f"retained asset content collision: {name}")
        for src, dest in missing:
            os.link(src, dest, follow_symlinks=False)
        if previous != sha:
            with tempfile.TemporaryDirectory(prefix=".ui-switch-", dir=base) as tmp:
                pending = Path(tmp) / "current"
                pending.symlink_to(sha)
                os.replace(pending, current)
        return previous
    finally:
        os.close(fd)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--sha", required=True, help="full Git SHA of the staged UI")
    guard = parser.add_mutually_exclusive_group(required=True)
    guard.add_argument("--expect", help="full SHA currently active on dev")
    guard.add_argument("--initialize", action="store_true", help="first activation only")
    args = parser.parse_args()
    if os.geteuid() != 0:
        parser.exit(1, "Run this reviewed script as root on server-100.\n")
    os.umask(0o022)
    try:
        previous = switch(BASE, args.sha, args.expect, args.initialize)
    except (OSError, ValueError) as err:
        parser.exit(1, f"Dev UI was not switched: {err}\n")
    print(f"dev UI: {previous or '(initial)'} -> {args.sha}")


if __name__ == "__main__":
    main()
