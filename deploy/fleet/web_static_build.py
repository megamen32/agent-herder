"""Rebuild the served web UI (dist/web-static) for a rolled-out revision.

The decision is a pure function; the build and the directory swap are effects
at the edge. Every failure degrades to a warning: a release whose UI could not
be rebuilt is still a valid release, so the rollout never fails because of it.
"""

from __future__ import annotations

from pathlib import Path
import os
import shutil
import subprocess
import time
from collections.abc import Callable

STAMP = ".built-sha"


def decide(*, built_sha: str | None, target_sha: str, source_sha: str | None) -> dict:
    """Choose the action for one rollout. Pure: no filesystem, no processes."""
    if built_sha == target_sha:
        return {"action": "skip", "reason": "web_static_already_current"}
    if source_sha != target_sha:
        return {"action": "skip", "reason": "web_source_not_at_target_sha",
                "warning": f"web source is at {source_sha}, rollout is {target_sha}; static not rebuilt"}
    return {"action": "build", "reason": "web_static_stale"}


def needs_install(*, has_modules: bool, lock_mtime: float, modules_mtime: float | None) -> bool:
    """`npm ci` only when dependencies are missing or older than the lockfile."""
    return not has_modules or modules_mtime is None or lock_mtime > modules_mtime


def read_stamp(web_root: Path) -> str | None:
    try:
        return (web_root / STAMP).read_text().strip() or None
    except OSError:
        return None


def git_head(root: Path, run: Callable = subprocess.run) -> str | None:
    done = run(["git", "-C", str(root), "rev-parse", "HEAD"], capture_output=True, text=True, timeout=30)
    return done.stdout.strip() if done.returncode == 0 else None


def build_web_static(root: Path, web_root: Path, sha: str, *,
                     run: Callable = subprocess.run, now: Callable[[], float] = time.time,
                     timeout: int = 1800) -> dict:
    """Build into a sibling temp dir, then swap it in keeping the previous one as a backup."""
    plan = decide(built_sha=read_stamp(web_root), target_sha=sha, source_sha=git_head(root, run))
    if plan["action"] == "skip":
        return {"state": "skipped", **plan}
    stage = web_root.with_name(f"{web_root.name}.new-{sha[:8]}")
    backup = web_root.with_name(f"{web_root.name}.bak-{time.strftime('%Y%m%dT%H%M%S', time.gmtime(now()))}-pre{sha[:8]}")
    try:
        modules = root / "node_modules" / ".package-lock.json"
        lock = root / "package-lock.json"
        if needs_install(has_modules=(root / "node_modules").is_dir(), lock_mtime=lock.stat().st_mtime,
                         modules_mtime=modules.stat().st_mtime if modules.exists() else None):
            run(["npm", "ci", "--ignore-scripts", "--no-audit", "--no-fund"], cwd=root, check=True, timeout=timeout)
        shutil.rmtree(stage, ignore_errors=True)
        run(["npx", "--no-install", "vite", "build", "--config", "vite.config.ts",
             "--outDir", str(stage), "--emptyOutDir"], cwd=root, check=True, timeout=timeout)
        if not (stage / "index.html").is_file():
            raise RuntimeError("web_static_index_missing")
        (stage / STAMP).write_text(sha + "\n")
        had_previous = web_root.exists()
        if had_previous:
            os.rename(web_root, backup)
        try:
            os.rename(stage, web_root)
        except OSError:
            if had_previous:
                os.rename(backup, web_root)
            raise
        return {"state": "built", "sha": sha, "backup": str(backup) if had_previous else None}
    except (OSError, RuntimeError, subprocess.SubprocessError) as error:
        shutil.rmtree(stage, ignore_errors=True)
        return {"state": "warning", "warning": f"web static not rebuilt: {error}"}


def attach(result: dict, args, root: Path) -> dict:
    """Add the web-static outcome to a completed promote; rollbacks and config-only runs are left alone."""
    if getattr(args, "rollback", False) or getattr(args, "same_revision_config", False) or result.get("state") != "completed":
        return result
    outcome = build_web_static(root, args.web_root, args.sha)
    if outcome.get("warning"):
        import sys
        print(outcome["warning"], file=sys.stderr)
    return {**result, "web_static": outcome}
