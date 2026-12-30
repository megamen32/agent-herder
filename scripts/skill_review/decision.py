from __future__ import annotations

import hashlib
import json
import re
from pathlib import Path


DAY_MS = 86_400_000


def window(now: int, days: int) -> tuple[int, int]:
    return now - days * DAY_MS, now


def stable_id(names: list[str], action: str, project: str | None) -> str:
    raw = json.dumps([sorted(names), action, project], ensure_ascii=False, separators=(",", ":"))
    return hashlib.sha256(raw.encode()).hexdigest()[:16]


def _word(text: str, value: str) -> bool:
    return re.search(rf"(?<![\w.-]){re.escape(value)}(?![\w.-])", text, re.IGNORECASE) is not None


def _project_clues(skill: dict, source_text: str, projects: list[dict]) -> list[dict]:
    text = " ".join((skill.get("name", ""), skill.get("description", ""), source_text))
    return [project for project in projects if _word(text, str(project.get("name", "")))]


def _project_label(project: str | None, projects: list[dict]) -> str:
    for item in projects:
        if item.get("folder") == project:
            return str(item.get("name") or Path(project).name)
    return Path(project).name if project else "проекте"


def _common_skills(skills: list[dict], sources: dict[str, dict], used: set[str], rules: str) -> set[str]:
    names = {skill.get("name", "") for skill in skills}
    common = {name for name in names if _word(rules, name)}
    for name in used:
        text = sources.get(name, {}).get("text", "")
        common.update(other for other in names if other != name and _word(text, other))
    return common


def _app_only(skill: dict, text: str) -> str | None:
    combined = " ".join((str(skill.get("harness", "")), str(skill.get("description", "")), text)).lower()
    if re.search(r"\bclaude(?:\s+app)?\b", combined) and not re.search(r"\bhermes\b", combined):
        if not re.search(r"\b(opencode|codex|telegram|agent herder)\b", combined):
            return "Сделан для приложения Claude"
    if re.search(r"\bhermes\b", combined) and not re.search(r"\bclaude(?:\s+app)?\b", combined):
        if not re.search(r"\b(opencode|codex|telegram|agent herder)\b", combined):
            return "Сделан для Hermes"
    return None


def _messages_people(text: str) -> bool:
    return bool(re.search(r"\b(message|messages|сообщени|люд|человек|owner|human|customer|клиент)\b", text, re.IGNORECASE))


def _project_operation(text: str, clues: list[dict]) -> bool:
    return len(clues) == 1 and bool(re.search(r"\b(release|deploy|operate|operat|rollout|production|service|выкат|релиз|эксплуатац|служб)\b", text, re.IGNORECASE))


def _keep_reason(skill: dict, source_text: str, name: str, chats: int, common: set[str], now: int, sources: dict[str, dict], data: dict) -> str | None:
    if chats in (1, 2):
        return f"Открывали в {chats} чатах"
    if name in common:
        return "Нужен в общих правилах"
    source = sources.get(name, {})
    if source.get("ok") and source.get("mtimeMs", 0) > now - 14 * DAY_MS:
        return "Недавно изменён"
    if int(data.get("kept", {}).get(name, 0) or 0) > now:
        return "Сохранён владельцем до окончания срока"
    combined = " ".join((skill.get("description", ""), source_text))
    if _messages_people(combined):
        return "Нужен для сообщений людям"
    clues = _project_clues(skill, source_text, data.get("projects", []))
    if chats == 0 and not clues:
        return "Текст не указывает на один проект"
    return None


def _proposal_tuple(name: str, action: str, project: str | None, stats: dict, reason: str) -> dict:
    return {
        "name": name,
        "action": action,
        "project": project,
        "uses": stats["uses"],
        "chats": set(stats["chats"]),
        "last": stats["last"],
        "reason": reason,
    }


def decide(data: dict, stats: dict, sources: dict[str, dict], readable: bool, days: int, rules: str) -> tuple[list[dict], list[dict]]:
    now = int(data["now"])
    skills = data.get("skills", [])
    projects = data.get("projects", [])
    used = {name for name, count in stats["uses"].items() if count}
    common = _common_skills(skills, sources, used, rules)
    kept = []
    candidates = []

    for skill in skills:
        name = skill["name"]
        if skill.get("enabled") is False:
            kept.append({"name": name, "reason": "Уже выключен"})
            continue
        source = sources.get(name, {})
        source_text = source.get("text", "")
        chat_set = set(stats["chats"].get(name, set()))
        chats = len(chat_set)
        count = stats["uses"].get(name, 0)
        clues = _project_clues(skill, source_text, projects)
        reason = _keep_reason(skill, source_text, name, chats, common, now, sources, data)
        app_reason = _app_only(skill, source_text)
        if reason == "Текст не указывает на один проект" and app_reason:
            reason = None
        if reason:
            kept.append({"name": name, "reason": reason})
            continue
        if not source.get("ok"):
            kept.append({"name": name, "reason": "Источник навыка не прочитан — оставлен без решения"})
            continue
        if not readable:
            kept.append({"name": name, "reason": "Журнал не прочитан — оставлен без решения"})
            continue
        if len(stats["projects"].get(name, set())) >= 2:
            kept.append({"name": name, "reason": "Открывали в нескольких проектах"})
            continue
        if chats in (1, 2):
            kept.append({"name": name, "reason": f"Открывали в {chats} чатах"})
            continue
        if chats >= 3:
            project_set = stats["projects"].get(name, set())
            if len(project_set) == 1 and not stats.get("unknown_projects", {}).get(name, 0):
                project = next(iter(project_set))
                candidates.append(_proposal_tuple(name, "project", project, {"uses": count, "chats": chat_set, "last": stats["last"].get(name, 0)}, f"Открывали только в {_project_label(project, projects)}, {chats} чатов"))
                continue
            kept.append({"name": name, "reason": "Недостаточно данных для переноса"})
            continue
        if app_reason and not _project_operation(" ".join((skill.get("description", ""), source_text)), clues):
            candidates.append(_proposal_tuple(name, "off", None, {"uses": count, "chats": chat_set, "last": stats["last"].get(name, 0)}, app_reason))
            continue
        if len(clues) == 1:
            project = clues[0].get("folder")
            candidates.append(_proposal_tuple(name, "project", project, {"uses": 0, "chats": set(), "last": 0}, f"Не открывали, но по описанию он для {clues[0].get('name') or Path(project).name}"))
            continue
        kept.append({"name": name, "reason": "Текст не указывает на один проект"})

    # A pack is grouped only when every member has the same proposal.
    by_pack = {}
    for skill in skills:
        if skill.get("pack"):
            by_pack.setdefault(skill["pack"], []).append(skill["name"])
    grouped = []
    consumed = set()
    for pack, pack_names in by_pack.items():
        members = [item for item in candidates if item["name"] in pack_names]
        if len(members) == len(pack_names) and members and len({(item["action"], item["project"]) for item in members}) == 1:
            grouped.append(_group_candidates(members, min(item["name"] for item in members)))
            consumed.update(pack_names)
    candidates = [item for item in candidates if item["name"] not in consumed]
    candidates.extend(grouped)

    project_members = {}
    remaining = []
    for item in candidates:
        if item["action"] == "project":
            project_members.setdefault(item["project"], []).append(item)
        else:
            remaining.append(_render_candidate(item))
    for project, members in project_members.items():
        remaining.append(_render_candidate(_group_candidates(members, min(item["name"] for item in members))))
    remaining.sort(key=lambda item: item["id"])
    kept.sort(key=lambda item: item["name"])
    return remaining, kept


def _group_candidates(items: list[dict], first_name: str) -> dict:
    return {
        "name": first_name,
        "action": items[0]["action"],
        "project": items[0]["project"],
        "uses": sum(item["uses"] for item in items),
        "chats": set().union(*(item["chats"] for item in items)),
        "last": max((item["last"] for item in items), default=0),
        "reason": items[0]["reason"] if len(items) == 1 else _group_reason(items),
    }


def _group_reason(items: list[dict]) -> str:
    first = items[0]["reason"]
    if first.startswith("Открывали только в "):
        prefix = first.rsplit(", ", 1)[0]
        return f"{prefix}, {len(set().union(*(item['chats'] for item in items)))} чатов"
    return first


def _render_candidate(item: dict) -> dict:
    names = [item["name"]]
    return {
        "id": stable_id(names, item["action"], item["project"]),
        "skills": names,
        "do": item["action"],
        "project": item["project"],
        "uses": item["uses"],
        "chats": len(item["chats"]),
        "lastUsedMs": item["last"],
        "reason": item["reason"],
    }
