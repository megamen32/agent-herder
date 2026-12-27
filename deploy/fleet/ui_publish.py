"""Publish the web UI of a rolled-out revision to the one directory both servers read.

nginx (the public site) and herder-http (`--web-root`, a symlink to the same place) serve
`/var/www/agent-herder-ui/current`, an immutable per-sha release switched by a reviewed root
script. The UI comes ready from CI (`--ui-dist`), nothing is built on the server; a rollback
returns to the release that already lies there. Decisions are pure (`plan`, `asset_names`,
`verify_serving`); `publish` sequences the effects behind `Effects`, so it is tested without a
filesystem or sudo. After the switch the page that is actually served must reference the bundle
that was published; otherwise the switch is reverted and the warning is loud. Every failure leaves
the release itself valid: the rollout is never failed by its UI step (fail open).
"""

from __future__ import annotations

import os
import re
import subprocess
import sys
from collections.abc import Callable
from pathlib import Path

BASE = Path("/var/www/agent-herder-ui")
SWITCH = "/usr/local/sbin/bezharness-dev-ui-switch"
ASSET = re.compile(r"""(?:src|href)=["']/assets/([A-Za-z0-9_.-]+\.(?:js|css))["']""")


def asset_names(html: str) -> frozenset[str]:
    """Pure: the script and stylesheet files an index page loads from /assets/."""
    return frozenset(ASSET.findall(html))


def verify_serving(built_html: str, served_html: str) -> tuple[str, list[str]]:
    """Pure: the served page must load every bundle the build produced."""
    missing = sorted(asset_names(built_html) - asset_names(served_html))
    return ("ok", []) if not missing else ("mismatch", [n for n in missing if n.endswith(".js")] or missing)


def plan(*, current_sha: str | None, target_sha: str, available: bool) -> dict:
    """Pure: publish a new release when its files are at hand."""
    if current_sha == target_sha:
        return {"action": "skip", "reason": "ui_already_current"}
    if not available:
        return {"action": "skip", "reason": "ui_files_missing",
                "warning": f"the web UI stays at {current_sha}: no files of {target_sha} (--ui-dist)"}
    return {"action": "publish", "reason": "ui_stale"}


class Effects:
    """The edge operations `publish` needs, injected so the sequence is testable."""

    def __init__(self, current_sha, index_html, stage, switch, served_html):
        self.current_sha = current_sha      # () -> str | None
        self.index_html = index_html        # () -> index.html text to publish | None when there is none
        self.stage = stage                  # () -> installs the files as release <sha>
        self.switch = switch                # (sha, expected current | None) -> atomic pointer move
        self.served_html = served_html      # () -> the page `current` serves


def publish(sha: str, fx: Effects) -> dict:
    previous = fx.current_sha()
    built = fx.index_html()
    decision = plan(current_sha=previous, target_sha=sha, available=built is not None)
    if decision["action"] == "skip":
        return {"state": "skipped", **decision}
    try:
        fx.stage()
        fx.switch(sha, previous)
        verdict, missing = verify_serving(built, fx.served_html())
    except (OSError, RuntimeError, subprocess.SubprocessError) as error:
        return {"state": "warning", "warning": f"ui not published: {type(error).__name__}: {error}"}
    if verdict == "ok":
        return {"state": "published", "sha": sha, "previous": previous}
    warning = f"UI MISMATCH: the served page does not load the built bundle {missing}; switched back to {previous}"
    try:
        if previous:
            fx.switch(previous, sha)
    except (OSError, RuntimeError, subprocess.SubprocessError) as error:
        warning += f"; SWITCH BACK FAILED: {error}"
    return {"state": "reverted", "sha": sha, "previous": previous, "warning": warning}


def real_effects(dist: Path | None, sha: str, *, run: Callable = subprocess.run) -> Effects:
    """Edge: the production effects. `dist` is the UI as CI built it; without one, the release on disk."""
    release = BASE / sha

    def current_sha() -> str | None:
        try:
            return os.readlink(BASE / "current")
        except OSError:
            return None

    def index_html() -> str | None:
        try:
            return ((dist or release) / "index.html").read_text()
        except OSError:
            return None

    def stage() -> None:
        if release.exists():
            return  # immutable: an existing release of this sha is reused as is
        sudo = ["sudo", "-n"]
        run([*sudo, "install", "-d", "-o", "root", "-g", "root", "-m", "755", str(release), str(release / "assets")], check=True)
        run([*sudo, "install", "-o", "root", "-g", "root", "-m", "644", str(dist / "index.html"), str(release / "index.html")], check=True)
        for file in sorted((dist / "assets").iterdir()):
            run([*sudo, "install", "-o", "root", "-g", "root", "-m", "644", str(file), str(release / "assets" / file.name)], check=True)

    def switch(target: str, expect: str | None) -> None:
        guard = ["--expect", expect] if expect else ["--initialize"]
        # stdout of a rollout ends with its JSON answer; the switch reports to stderr.
        run(["sudo", "-n", SWITCH, "--sha", target, *guard], check=True, timeout=120, stdout=2)

    def served_html() -> str:
        return (BASE / "current" / "index.html").read_text()

    return Effects(current_sha, index_html, stage, switch, served_html)


def attach(result: dict, args, *, effects: Callable = real_effects) -> dict:
    """Add the UI outcome to a completed promote or rollback; config-only runs are left alone."""
    if getattr(args, "same_revision_config", False) or result.get("state") != "completed":
        return result
    dist = None if getattr(args, "rollback", False) else getattr(args, "ui_dist", None)
    outcome = publish(args.sha, effects(dist, args.sha))
    if outcome.get("warning"):
        print(outcome["warning"], file=sys.stderr)
    return {**result, "ui": outcome}
