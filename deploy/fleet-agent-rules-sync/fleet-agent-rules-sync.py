#!/usr/bin/env python3
"""One-way global AGENTS.md and selected skills synchronization from a configured source.
Each host keeps exactly one local global AGENTS.md; harness paths are symlinks.
Project-local AGENTS.md and provider/model settings are not synchronized.
"""
from __future__ import annotations
from pathlib import Path
import hashlib
import json
import os
import re
import subprocess
import sys

HOME = Path.home()
MASTER = sys.argv[1:] == ["--master"]
SOURCE = os.environ.get("FLEET_RULES_SOURCE")
SSH = "ssh -o BatchMode=yes -o StrictHostKeyChecking=yes -o ConnectTimeout=6"
AGENT_LINKS = [".codex/AGENTS.md", ".config/opencode/AGENTS.md", ".zcode/AGENTS.md", ".claude/CLAUDE.md"]
SKILL_DIRS = [".codex/skills", ".config/opencode/skills", ".zcode/skills", ".claude/skills"]
BACKUPS = HOME / ".local/state/fleet-agent-rules/backup"

def fetch(relative: str, target: Path) -> None:
    target.parent.mkdir(parents=True, exist_ok=True)
    src = f"{SOURCE}:~/{relative}"
    result = subprocess.run(
        ["rsync", "-as", "--checksum", "--quiet", "-e", SSH, src, str(target)],
        text=True, capture_output=True, timeout=28,
    )
    if result.returncode:
        raise RuntimeError(f"rsync {relative}: {result.stderr.strip()[:350]}")

def backup_name(path: Path, contents: bytes) -> str:
    """One stable name per replaced file and version, so a rerun adds nothing."""
    return f"{str(path).strip('/').replace('/', '_')}.{hashlib.sha256(contents).hexdigest()[:12]}"

def keep_copy(path: Path, backups: Path) -> None:
    contents = path.read_bytes()
    backups.mkdir(parents=True, exist_ok=True, mode=0o700)
    (backups / backup_name(path, contents)).write_bytes(contents)

def link_to(path: Path, target: Path, backups: Path = BACKUPS) -> bool:
    if path.is_symlink() and path.resolve() == target.resolve():
        return False
    if path.exists() and path.is_dir() and not path.is_symlink():
        raise RuntimeError(f"Refuse to replace directory: {path}")
    path.parent.mkdir(parents=True, exist_ok=True)
    if path.is_file() and not path.is_symlink():
        keep_copy(path, backups)
    tmp = path.with_name(path.name + ".fleet-link-tmp")
    if tmp.exists() or tmp.is_symlink():
        tmp.unlink()
    tmp.symlink_to(target)
    os.replace(tmp, path)
    return True

def write_text_atomic(path: Path, contents: str) -> None:
    tmp = path.with_name(path.name + ".fleet-sync-tmp")
    mode = path.stat().st_mode & 0o777 if path.exists() else 0o600
    tmp.write_text(contents, encoding="utf-8")
    tmp.chmod(mode)
    os.replace(tmp, path)

def clean_opencode_instructions() -> int:
    changed = 0
    for relative in [".config/opencode/opencode.json", ".config/opencode/opencode.jsonc"]:
        configured = HOME / relative
        if not configured.is_file():
            continue
        path = configured.resolve()
        text = path.read_text(encoding="utf-8")
        pattern = re.compile(r'("instructions"\s*:\s*)\[(?:[^\[\]]*)\]')
        matches = list(pattern.finditer(text))
        if len(matches) > 1:
            raise RuntimeError(f"Unexpected multiple instructions arrays: {path}")
        if not matches:
            continue
        new = pattern.sub(lambda m: m.group(1) + "[]", text)
        if new == text:
            continue
        if path.suffix == ".json":
            json.loads(new)
        keep_copy(path, BACKUPS)
        write_text_atomic(path, new)
        changed += 1
    return changed

def clean_codex_developer_instructions() -> bool:
    path = HOME / ".codex/config.toml"
    if not path.is_file():
        return False
    old = path.read_text(encoding="utf-8")
    pattern = re.compile(r"(?ms)^developer_instructions[ \t]*=[ \t]*'''[\s\S]*?^'''[ \t]*\n?")
    new, count = pattern.subn("", old)
    if count > 1:
        raise RuntimeError("Unexpected multiple developer_instructions blocks")
    if new == old:
        return False
    try:
        import tomllib
        tomllib.loads(new)
    except ModuleNotFoundError:
        pass
    keep_copy(path, BACKUPS)
    write_text_atomic(path, new)
    return True

def main() -> None:
    if not MASTER:
        if not SOURCE:
            raise RuntimeError("Set FLEET_RULES_SOURCE or use --master")
        if (HOME / "AGENTS.md").is_file():
            keep_copy(HOME / "AGENTS.md", BACKUPS)
        fetch("AGENTS.md", HOME / "AGENTS.md")
    canonical = HOME / "AGENTS.md"
    if not canonical.is_file() or canonical.is_symlink():
        raise RuntimeError("Canonical ~/AGENTS.md missing or is a symlink")
    policy = canonical.read_text(encoding="utf-8")
    if len(policy) < 500 or not policy.lstrip().startswith("#"):
        raise RuntimeError("Canonical rules appear incomplete")
    for relative in AGENT_LINKS:
        link_to(HOME / relative, canonical)
    skill_map = os.environ.get("FLEET_RULES_SKILLS")
    skills = json.loads(Path(skill_map).read_text()) if skill_map else {}
    for name, source_relative in skills.items():
        if MASTER:
            target = HOME / source_relative
            if not target.is_file():
                raise RuntimeError(f"Source skill missing: {target}")
            target = target.parent
        else:
            target = HOME / ".local/share/fleet-agent-rules/skills" / name
            fetch(source_relative, target / "SKILL.md")
        for folder in SKILL_DIRS:
            link_to(HOME / folder / name, target)
    # Editing existing harness settings requires an explicit local choice.
    clean = os.environ.get("FLEET_RULES_CLEAN_SETTINGS") == "1"
    cleaned = clean_opencode_instructions() if clean else 0
    codex_cleaned = clean_codex_developer_instructions() if clean else False
    digest = hashlib.sha256(policy.encode("utf-8")).hexdigest()[:16]
    print(f"OK mode={'master' if MASTER else 'pull'} sha256={digest} "
          f"harnesses={len(AGENT_LINKS)} skills={len(skills)} "
          f"opencode_configs_cleaned={cleaned} codex_config_cleaned={int(codex_cleaned)}")

if __name__ == "__main__":
    try:
        main()
    except (RuntimeError, OSError, subprocess.TimeoutExpired) as exc:
        sys.exit(f"agent-rules-sync: {exc}")
