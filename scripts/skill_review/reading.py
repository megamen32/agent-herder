from __future__ import annotations

import json
import os
import re
import sqlite3
from collections import defaultdict
from datetime import datetime
from pathlib import Path


SKILL_PATH = re.compile(
    r"(?:^|[/\\])skills?[/\\](?:(?:synced|\.system)[/\\][^/\\]+[/\\])?"
    r"(?P<name>[a-z0-9][a-z0-9_.:-]*)[/\\]SKILL\.md(?:$|[/\\])",
    re.IGNORECASE,
)
SKILL_FILE = re.compile(
    r"(?:^|[/\\])(?P<name>[a-z0-9][a-z0-9_.:-]*)[/\\]SKILL\.md(?:$|[/\\])",
    re.IGNORECASE,
)
SKILL_TOOL_NAMES = {"skill", "use_skill"}
CALL_TYPES = {"function_call", "custom_tool_call", "local_shell_call"}


def empty_stats() -> dict:
    return {
        "uses": defaultdict(int),
        "chats": defaultdict(set),
        "projects": defaultdict(set),
        "last": defaultdict(int),
        "unknown_projects": defaultdict(int),
        "chat_skills": defaultdict(set),
    }


def text_values(value):
    if isinstance(value, str):
        yield value
    elif isinstance(value, dict):
        for item in value.values():
            yield from text_values(item)
    elif isinstance(value, list):
        for item in value:
            yield from text_values(item)


def skill_hits(value, names: set[str], tool: str | None = None) -> set[str]:
    """Find skills opened by one tool call, never from a tool result or prose."""
    found = set()
    lowered_tool = (tool or "").lower()
    if not lowered_tool and isinstance(value, dict):
        lowered_tool = str(value.get("tool") or value.get("name") or "").lower()

    if lowered_tool in SKILL_TOOL_NAMES:
        if isinstance(value, dict):
            for key in ("id", "name", "skill"):
                candidate = value.get(key)
                if candidate in names:
                    found.add(candidate)
        for text in text_values(value):
            if text in names:
                found.add(text)

    for text in text_values(value):
        for match in SKILL_PATH.finditer(text):
            if match.group("name") in names:
                found.add(match.group("name"))
        for match in SKILL_FILE.finditer(text):
            if match.group("name") in names:
                found.add(match.group("name"))
    return found


def project_for(folder: str | None, projects: list[dict]) -> str | None:
    if not folder:
        return None
    path = os.path.realpath(folder)
    matches = []
    for project in projects:
        root = project.get("folder")
        if not root:
            continue
        root_path = os.path.realpath(root)
        if path == root_path or path.startswith(root_path.rstrip(os.sep) + os.sep):
            matches.append(root)
    return max(matches, key=len) if matches else None


def merge_use(stats: dict, hits: set[str], chat: str, folder: str | None, when: int, projects: list[dict]) -> None:
    project = project_for(folder, projects)
    for name in hits:
        stats["uses"][name] += 1
        stats["chats"][name].add(chat)
        stats["last"][name] = max(stats["last"][name], when)
        if project:
            stats["projects"][name].add(project)
        else:
            stats["unknown_projects"][name] += 1
    stats["chat_skills"][chat] |= hits


def parse_json(raw):
    try:
        return json.loads(raw)
    except (TypeError, ValueError):
        return raw


def _opencode_call(data: str, record_type: str) -> tuple[str | None, object]:
    value = parse_json(data)
    if not isinstance(value, dict):
        return None, value
    if record_type == "tool":
        state = value.get("state") or {}
        return str(value.get("name") or ""), state.get("input") or {}
    if record_type == "shell":
        return "shell", value.get("command") or ""
    if record_type in {"tool", "function_call", "custom_tool_call", "local_shell_call"}:
        return str(value.get("name") or value.get("tool") or ""), value.get("input") or value.get("arguments") or ""
    return None, value


def read_opencode(path: Path, names: set[str], start: int, end: int, projects: list[dict]):
    stats = empty_stats()
    chats = set()
    if not path.exists():
        return stats, chats, False
    try:
        db = sqlite3.connect(f"file:{path}?mode=ro", uri=True, timeout=30)
        db.row_factory = sqlite3.Row
        tables = {row[0] for row in db.execute("SELECT name FROM sqlite_master WHERE type='table'")}
        if "session_v2" not in tables:
            raise sqlite3.DatabaseError("no session_v2 table")
        session_columns = {row[1] for row in db.execute('PRAGMA table_info("session_v2")')}
        if "directory" not in session_columns:
            raise sqlite3.DatabaseError("no session directory")

        queries = []
        if "session_part" in tables:
            queries.append(
                """SELECT p.session_id AS sid, p.time_created AS used_at, p.data AS body,
                          s.directory AS folder
                     FROM session_part AS p
                     LEFT JOIN session_v2 AS s ON s.id = p.session_id
                    WHERE p.type = 'tool' AND p.time_created BETWEEN ? AND ?
                      AND lower(CAST(p.data AS TEXT)) LIKE '%skill%'"""
            )
        if "session_message" in tables:
            queries.append(
                """SELECT m.session_id AS sid, m.time_created AS used_at, m.data AS body,
                          s.directory AS folder, m.type AS record_type
                     FROM session_message AS m
                     LEFT JOIN session_v2 AS s ON s.id = m.session_id
                    WHERE m.time_created BETWEEN ? AND ?
                      AND m.type IN ('tool', 'shell')
                      AND lower(CAST(m.data AS TEXT)) LIKE '%skill%'"""
            )
        if not queries:
            raise sqlite3.DatabaseError("no OpenCode tool tables")

        for index, query in enumerate(queries):
            for row in db.execute(query, (start, end)):
                record_type = "tool" if index == 0 else row["record_type"]
                tool, value = _opencode_call(row["body"], record_type)
                hits = skill_hits(value, names, tool)
                if not hits:
                    continue
                chat = f"opencode:{row['sid']}"
                merge_use(stats, hits, chat, row["folder"], int(row["used_at"]), projects)
                chats.add(chat)
        db.close()
        return stats, chats, True
    except (OSError, sqlite3.Error, ValueError):
        try:
            db.close()
        except (NameError, UnboundLocalError):
            pass
        return stats, chats, False


def _iso_ms(value: object) -> int | None:
    if not isinstance(value, str):
        return None
    try:
        parsed = datetime.fromisoformat(value.replace("Z", "+00:00"))
    except ValueError:
        return None
    return int(parsed.timestamp() * 1000)


def _codex_call_input(payload: dict) -> tuple[str, object]:
    name = str(payload.get("name") or "")
    if payload.get("type") == "function_call":
        return name, payload.get("arguments") or ""
    if payload.get("type") == "custom_tool_call":
        return name, payload.get("input") or payload.get("arguments") or ""
    return name, payload.get("input") or payload.get("action") or payload.get("command") or ""


def read_codex(root: Path, names: set[str], start: int, end: int, projects: list[dict]):
    stats = empty_stats()
    chats = set()
    if not root.exists():
        return stats, chats, False
    try:
        files = [path for path in root.rglob("*.jsonl") if path.is_file()]
        for path in files:
            records = []
            folder = None
            for line in path.open(encoding="utf-8", errors="replace"):
                record = parse_json(line)
                if not isinstance(record, dict):
                    continue
                payload = record.get("payload") or {}
                if record.get("type") == "session_meta" and isinstance(payload, dict):
                    folder = payload.get("cwd") or folder
                records.append(record)
            chat = f"codex:{path}"
            for record in records:
                payload = record.get("payload") or {}
                if not isinstance(payload, dict) or payload.get("type") not in CALL_TYPES:
                    continue
                when = _iso_ms(record.get("timestamp"))
                if when is None or not start <= when <= end:
                    continue
                tool, value = _codex_call_input(payload)
                hits = skill_hits(value, names, tool)
                if not hits:
                    continue
                merge_use(stats, hits, chat, folder, when, projects)
                chats.add(chat)
        return stats, chats, True
    except (OSError, ValueError):
        return stats, chats, False


def combine(reads: list[tuple[dict, set[str]]]):
    out = empty_stats()
    chats = set()
    for stats, seen in reads:
        chats |= seen
        for name, count in stats["uses"].items():
            out["uses"][name] += count
            out["chats"][name] |= stats["chats"][name]
            out["projects"][name] |= stats["projects"][name]
            out["last"][name] = max(out["last"][name], stats["last"][name])
            out["unknown_projects"][name] += stats["unknown_projects"].get(name, 0)
        for chat, names in stats["chat_skills"].items():
            out["chat_skills"][chat] |= names
    crowded = {chat for chat, names in out["chat_skills"].items() if len(names) > 12}
    for name in list(out["uses"]):
        out["chats"][name] -= crowded
        out["uses"][name] = sum(name in out["chat_skills"].get(chat, ()) for chat in out["chats"][name])
    out["skipped"] = len(crowded)
    return out, chats


def load_skill_sources(skills: list[dict]) -> dict[str, dict]:
    result = {}
    for skill in skills:
        name = skill.get("name", "")
        source = skill.get("source")
        path = Path(source) if source else None
        if path and path.is_dir():
            path = path / "SKILL.md"
        try:
            if not path or not path.is_file():
                raise OSError("missing source")
            result[name] = {"ok": True, "text": path.read_text(encoding="utf-8", errors="replace"), "mtimeMs": path.stat().st_mtime_ns // 1_000_000}
        except (OSError, ValueError):
            result[name] = {"ok": False, "text": "", "mtimeMs": 0}
    return result
