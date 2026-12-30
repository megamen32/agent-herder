from __future__ import annotations

import hashlib
import json
import os
import re
import sqlite3
import sys
from collections import defaultdict
from pathlib import Path


SKILL_WORD = re.compile(r"skill", re.I)
SKILL_PATH = re.compile(r"(?:^|[/\\])SKILL\.md(?:$|[/\\])", re.I)
TOOL_WORD = re.compile(r"(?:^|[^a-z])(?:skill|use_skill)(?:$|[^a-z])", re.I)


def window(now: int, days: int) -> tuple[int, int]:
    return now - days * 86_400_000, now


def text_values(value):
    if isinstance(value, str):
        yield value
    elif isinstance(value, dict):
        for item in value.values():
            yield from text_values(item)
    elif isinstance(value, list):
        for item in value:
            yield from text_values(item)


def skill_hits(value, names: set[str]) -> set[str]:
    """Return named skills explicitly used or read, not arbitrary prose."""
    found = set()
    explicit = isinstance(value, dict) and (str(value.get("tool", "")).lower() in {"skill", "use_skill"} or str(value.get("name", "")).lower() == "skill")
    whole = " ".join(text_values(value)) if explicit else ""
    for text in text_values(value):
        if not SKILL_WORD.search(text):
            continue
        for name in names:
            named = re.search(rf"(?<![\w.-]){re.escape(name)}(?![\w.-])", whole if explicit else text)
            if named and (explicit or TOOL_WORD.search(text) or SKILL_PATH.search(text) or "/skills/" in text):
                found.add(name)
    return found


def project_for(folder: str | None, projects: list[dict]) -> str | None:
    if not folder:
        return None
    path = os.path.realpath(folder)
    matches = []
    for project in projects:
        root = project.get("folder")
        if root and (path == os.path.realpath(root) or path.startswith(os.path.realpath(root).rstrip(os.sep) + os.sep)):
            matches.append(root)
    return max(matches, key=len) if matches else None


def merge_use(stats: dict, hits: set[str], folder: str | None, when: int) -> None:
    for name in hits:
        stats["uses"][name] += 1
        stats["chats"][name].add(stats["chat"])
        stats["last"][name] = max(stats["last"][name], when)
        if folder:
            stats["projects"][name].add(folder)
    stats["chat_skills"][stats["chat"]] |= hits


def parse_record(raw: str):
    try:
        return json.loads(raw)
    except (TypeError, ValueError):
        return raw


def read_opencode(path: Path, names: set[str], start: int, end: int, projects: list[dict]):
    stats = {"uses": defaultdict(int), "chats": defaultdict(set), "projects": defaultdict(set), "last": defaultdict(int), "chat_skills": defaultdict(set)}
    chats = set()
    if not path.exists():
        return stats, chats, False
    try:
        db = sqlite3.connect(f"file:{path}?mode=ro", uri=True, timeout=30)
        db.row_factory = sqlite3.Row
        tables = {r[0] for r in db.execute("SELECT name FROM sqlite_master WHERE type='table'")}
        session_table = "session_v2" if "session_v2" in tables else "session"
        if session_table not in tables:
            raise sqlite3.DatabaseError("no session table")
        columns = {r[1] for r in db.execute(f'PRAGMA table_info("{session_table}")')}
        time_col = "time_created" if "time_created" in columns else "created_at_ms"
        folder_col = next((c for c in ("directory", "cwd", "folder") if c in columns), None)
        sessions = {}
        for row in db.execute(f'SELECT id, {time_col} AS t{(", " + folder_col) if folder_col else ""} FROM "{session_table}" WHERE {time_col} BETWEEN ? AND ?', (start, end)):
            sessions[row["id"]] = (int(row["t"] or 0), row[folder_col] if folder_col else None)
        message_tables = [t for t in ("session_message", "message") if t in tables]
        for table in message_tables:
            cols = {r[1] for r in db.execute(f'PRAGMA table_info("{table}")')}
            sid = "session_id" if "session_id" in cols else "sessionID"
            data = "data" if "data" in cols else None
            if not data or sid not in cols:
                continue
            # The word filter is intentional: the database is large and this is a read-only report.
            query = f'SELECT {sid} AS sid, {data} AS body FROM "{table}" WHERE lower(CAST({data} AS TEXT)) LIKE ?'
            for row in db.execute(query, ("%skill%",)):
                if row["sid"] not in sessions:
                    continue
                body = parse_record(row["body"])
                hits = skill_hits(body, names)
                if hits:
                    chat = f"opencode:{row['sid']}"
                    stats["chat"] = chat
                    t, folder = sessions[row["sid"]]
                    merge_use(stats, hits, project_for(folder, projects), t)
                    chats.add(chat)
        db.close()
        return stats, chats, True
    except (OSError, sqlite3.Error):
        return stats, chats, False


def codex_files(root: Path):
    if not root.exists():
        return []
    return [p for p in root.rglob("*.jsonl") if p.is_file()]


def read_codex(root: Path, names: set[str], start: int, end: int, projects: list[dict]):
    stats = {"uses": defaultdict(int), "chats": defaultdict(set), "projects": defaultdict(set), "last": defaultdict(int), "chat_skills": defaultdict(set)}
    chats = set()
    files = codex_files(root)
    if not root.exists():
        return stats, chats, False
    try:
        for path in files:
            if int(path.stat().st_mtime * 1000) < start:
                continue
            session = path.stem
            folder = None
            touched = False
            for line in path.open(encoding="utf-8", errors="replace"):
                if not SKILL_WORD.search(line):
                    continue
                record = parse_record(line)
                when = int(path.stat().st_mtime * 1000)
                if isinstance(record, dict):
                    for key in ("timestamp", "created_at_ms", "time_created"):
                        if isinstance(record.get(key), (int, float)):
                            when = int(record[key])
                            break
                    folder = record.get("cwd") or record.get("directory") or folder
                if not start <= when <= end:
                    continue
                hits = skill_hits(record, names)
                if hits:
                    chat = f"codex:{session}"
                    stats["chat"] = chat
                    merge_use(stats, hits, project_for(folder, projects), when)
                    chats.add(chat)
                    touched = True
            if not touched and path.stat().st_mtime * 1000 >= start:
                continue
        return stats, chats, True
    except (OSError, ValueError):
        return stats, chats, False


def combine(reads):
    out = {"uses": defaultdict(int), "chats": defaultdict(set), "projects": defaultdict(set), "last": defaultdict(int), "chat_skills": defaultdict(set)}
    chats = set()
    for stats, seen in reads:
        chats |= seen
        for name, count in stats["uses"].items():
            out["uses"][name] += count
            out["chats"][name] |= stats["chats"][name]
            out["projects"][name] |= stats["projects"][name]
            out["last"][name] = max(out["last"][name], stats["last"][name])
        for chat, names in stats["chat_skills"].items():
            out["chat_skills"][chat] |= names
    crowded = {chat for chat, names in out["chat_skills"].items() if len(names) > 12}
    for name in list(out["uses"]):
        out["chats"][name] -= crowded
        out["uses"][name] = sum(name in out["chat_skills"].get(chat, ()) for chat in out["chats"][name])
    out["skipped"] = len(crowded)
    return out, chats


def common_skills(skills: list[dict], used: set[str], rules: str) -> set[str]:
    names = {s["name"] for s in skills}
    common = {n for n in names if re.search(rf"(?<![\w.-]){re.escape(n)}(?![\w.-])", rules)}
    for skill in skills:
        if skill["name"] in used:
            for name in names:
                if name != skill["name"] and re.search(rf"(?<![\w.-]){re.escape(name)}(?![\w.-])", skill.get("description", "")):
                    common.add(name)
    return common


def stable_id(names: list[str], action: str, project: str | None) -> str:
    raw = json.dumps([sorted(names), action, project], ensure_ascii=False, separators=(",", ":"))
    return hashlib.sha256(raw.encode()).hexdigest()[:16]


def decide(data: dict, stats: dict, readable: bool, days: int, rules: str):
    now = int(data["now"])
    skills = data.get("skills", [])
    projects = data.get("projects", [])
    used = {n for n, count in stats["uses"].items() if count}
    common = common_skills(skills, used, rules)
    kept, proposals = [], []
    project_props = defaultdict(list)
    for skill in skills:
        name = skill["name"]
        chats = len(stats["chats"].get(name, set()))
        count = stats["uses"].get(name, 0)
        last = stats["last"].get(name, 0)
        keep_reason = None
        if chats >= 2:
            keep_reason = "Использовали минимум в двух чатах"
        elif name in common:
            keep_reason = "Нужен в общих правилах"
        elif int(skill.get("firstSeenMs", 0) or 0) > now - 30 * 86_400_000:
            keep_reason = "Появился менее 30 дней назад"
        elif int(data.get("kept", {}).get(name, 0) or 0) > now:
            keep_reason = "Сохранён владельцем до окончания срока"
        if keep_reason or not readable:
            kept.append({"name": name, "reason": keep_reason or "Источник не прочитан — оставлен без решения"})
            continue
        used_projects = stats["projects"].get(name, set())
        if chats >= 3 and len(used_projects) == 1:
            project_props[next(iter(used_projects))].append(name)
        elif not count:
            matches = [p["folder"] for p in projects if re.search(rf"(?<![\w.-]){re.escape(p['name'])}(?![\w.-])", f"{name} {skill.get('description', '')}", re.I)]
            if len(matches) == 1:
                project_props[matches[0]].append(name)
            else:
                proposals.append((name, "off", None, 0, 0, 0, "За %d дней не понадобился ни разу" % days))
        else:
            kept.append({"name": name, "reason": "Используют в нескольких проектах или недостаточно данных для переноса"})
    for project, names in project_props.items():
        names.sort()
        proposals.append((names[0], "project", project, sum(stats["uses"].get(n, 0) for n in names), sum(len(stats["chats"].get(n, set())) for n in names), max((stats["last"].get(n, 0) for n in names), default=0), f"Открывали только в {Path(project).name}, {sum(len(stats['chats'].get(n, set())) for n in names)} чатов"))
    # One proposal for a pack only when every member has the same action and project.
    grouped = []
    for item in proposals:
        name, action, project, uses, chats, last, reason = item
        pack = next((s.get("pack") for s in skills if s["name"] == name), None)
        if pack:
            same = [x for x in proposals if next((s.get("pack") for s in skills if s["name"] == x[0]), None) == pack and x[1:] == item[1:]]
            if len(same) > 1:
                if item != same[0]:
                    continue
                names = [x[0] for x in same]
                grouped.append((names, action, project, sum(x[3] for x in same), sum(x[4] for x in same), max(x[5] for x in same), reason))
                continue
        grouped.append(([name], action, project, uses, chats, last, reason))
    result = []
    for names, action, project, uses, chats, last, reason in grouped:
        result.append({"id": stable_id(names, action, project), "skills": names, "do": action, "project": project, "uses": uses, "chats": chats, "lastUsedMs": last, "reason": reason})
    result.sort(key=lambda x: x["id"])
    kept.sort(key=lambda x: x["name"])
    return result, kept


def main(argv=None):
    try:
        os.nice(5)
    except OSError:
        pass
    data = json.load(sys.stdin)
    days = int((argv or sys.argv[1:])[1]) if (argv or sys.argv[1:])[:1] == ["--days"] else 35
    start, end = window(int(data["now"]), days)
    names = {s["name"] for s in data.get("skills", [])}
    home = Path.home()
    oc, oc_chats, oc_ok = read_opencode(home / ".local/share/opencode/opencode.db", names, start, end, data.get("projects", []))
    cx, cx_chats, cx_ok = read_codex(home / ".codex/sessions", names, start, end, data.get("projects", []))
    stats, chats = combine([(oc, oc_chats), (cx, cx_chats)])
    failed = (["opencode"] if not oc_ok else []) + (["codex"] if not cx_ok else [])
    readable = not failed
    proposals, kept = decide(data, stats, readable, days, Path.home().joinpath("AGENTS.md").read_text(errors="replace") if Path.home().joinpath("AGENTS.md").exists() else "")
    if failed:
        proposals = []
    print(json.dumps({"window": {"from": start, "to": end}, "read": {"opencode": len(oc_chats), "codex": len(cx_chats), "skippedReviews": stats.get("skipped", 0), "failed": failed}, "proposals": proposals, "kept": kept}, ensure_ascii=False, separators=(",", ":")))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
