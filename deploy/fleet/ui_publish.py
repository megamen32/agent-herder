"""Publish the web UI of a rolled-out revision to the one directory both servers read.

nginx (the public site) and herder-http (`--web-root`, a symlink to the same place) serve
`/var/www/agent-herder-ui/current`, an immutable per-sha release switched by a reviewed root
script. Decisions are pure (`plan`, `asset_names`, `verify_serving`); `publish` sequences the
effects behind `Effects`, so it is tested without a filesystem, sudo or a build. After the
switch the page that is actually served must reference the bundle that was just built;
otherwise the switch is reverted and the warning is loud. Every failure leaves the release
itself valid: the rollout is never failed by its UI step (fail open).
"""

from __future__ import annotations

import os
import re
import shutil
import subprocess
import tempfile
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


def plan(*, current_sha: str | None, target_sha: str, source_sha: str | None) -> dict:
    """Pure: publish only a new release whose sources are checked out at that sha."""
    if current_sha == target_sha:
        return {"action": "skip", "reason": "ui_already_current"}
    if source_sha != target_sha:
        return {"action": "skip", "reason": "ui_source_not_at_target_sha",
                "warning": f"ui source is at {source_sha}, rollout is {target_sha}; ui not published"}
    return {"action": "publish", "reason": "ui_stale"}


class Effects:
    """The edge operations `publish` needs, injected so the sequence is testable."""

    def __init__(self, current_sha, source_sha, build, stage, switch, served_html, cleanup=lambda: None):
        self.current_sha = current_sha      # () -> str | None
        self.source_sha = source_sha        # () -> str | None
        self.build = build                  # () -> index.html text of the fresh build
        self.stage = stage                  # (index_html) -> installs the build as release <sha>
        self.switch = switch                # (sha, expected current | None) -> atomic pointer move
        self.served_html = served_html      # () -> the page `current` serves
        self.cleanup = cleanup              # () -> drop temporary build output


def publish(sha: str, fx: Effects) -> dict:
    previous = fx.current_sha()
    decision = plan(current_sha=previous, target_sha=sha, source_sha=fx.source_sha())
    if decision["action"] == "skip":
        return {"state": "skipped", **decision}
    try:
        built = fx.build()
        fx.stage(built)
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


def real_effects(root: Path, sha: str, *, run: Callable = subprocess.run) -> Effects:
    """Edge: the production effects. `root` is the checkout the UI is built from."""
    out = Path(tempfile.mkdtemp(prefix=f"ui-{sha[:8]}-", dir=root / ".tmp" if (root / ".tmp").is_dir() else None))
    release = BASE / sha

    def current_sha() -> str | None:
        try:
            return os.readlink(BASE / "current")
        except OSError:
            return None

    def source_sha() -> str | None:
        done = run(["git", "-C", str(root), "rev-parse", "HEAD"], capture_output=True, text=True, timeout=30)
        return done.stdout.strip() if done.returncode == 0 else None

    def build() -> str:
        modules = root / "node_modules" / ".package-lock.json"
        stale = (not (root / "node_modules").is_dir() or not modules.exists()
                 or (root / "package-lock.json").stat().st_mtime > modules.stat().st_mtime)
        if stale:
            run(["npm", "ci", "--ignore-scripts", "--no-audit", "--no-fund"], cwd=root, check=True, timeout=1800)
        run(["npx", "--no-install", "vite", "build", "--config", "vite.config.ts",
             "--outDir", str(out / "dist"), "--emptyOutDir"], cwd=root, check=True, timeout=1800)
        index = out / "dist" / "index.html"
        if not index.is_file():
            raise RuntimeError("ui_index_missing")
        return index.read_text()

    def stage(_html: str) -> None:
        if release.exists():
            return  # immutable: an existing release of this sha is reused as is
        sudo = ["sudo", "-n"]
        run([*sudo, "install", "-d", "-o", "root", "-g", "root", "-m", "755", str(release), str(release / "assets")], check=True)
        run([*sudo, "install", "-o", "root", "-g", "root", "-m", "644", str(out / "dist" / "index.html"), str(release / "index.html")], check=True)
        for file in sorted((out / "dist" / "assets").iterdir()):
            run([*sudo, "install", "-o", "root", "-g", "root", "-m", "644", str(file), str(release / "assets" / file.name)], check=True)

    def switch(target: str, expect: str | None) -> None:
        guard = ["--expect", expect] if expect else ["--initialize"]
        run(["sudo", "-n", SWITCH, "--sha", target, *guard], check=True, timeout=120)

    def served_html() -> str:
        return (BASE / "current" / "index.html").read_text()

    return Effects(current_sha, source_sha, build, stage, switch, served_html,
                   cleanup=lambda: shutil.rmtree(out, ignore_errors=True))


def attach(result: dict, args, root: Path | None) -> dict:
    """Add the UI outcome to a completed promote; rollbacks and config-only runs are left alone."""
    if getattr(args, "rollback", False) or getattr(args, "same_revision_config", False) or result.get("state") != "completed":
        return result
    fx = real_effects(root, args.sha)
    try:
        outcome = publish(args.sha, fx)
    finally:
        fx.cleanup()
    if outcome.get("warning"):
        import sys
        print(outcome["warning"], file=sys.stderr)
    return {**result, "ui": outcome}
