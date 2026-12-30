from __future__ import annotations

import json
import os
import sys
from pathlib import Path

from .decision import decide, stable_id, window
from .reading import combine, load_skill_sources, project_for, read_codex, read_opencode, skill_hits


def main(argv=None):
    try:
        os.nice(5)
    except OSError:
        pass
    data = json.load(sys.stdin)
    args = argv if argv is not None else sys.argv[1:]
    days = int(args[1]) if args[:1] == ["--days"] else 35
    start, end = window(int(data["now"]), days)
    names = {skill["name"] for skill in data.get("skills", [])}
    home = Path.home()
    projects = data.get("projects", [])
    opencode, opencode_chats, opencode_ok = read_opencode(home / ".local/share/opencode/opencode.db", names, start, end, projects)
    codex, codex_chats, codex_ok = read_codex(home / ".codex/sessions", names, start, end, projects)
    stats, _ = combine([(opencode, opencode_chats), (codex, codex_chats)])
    failed = (["opencode"] if not opencode_ok else []) + (["codex"] if not codex_ok else [])
    sources = load_skill_sources(data.get("skills", []))
    rules_path = home / "AGENTS.md"
    rules = rules_path.read_text(encoding="utf-8", errors="replace") if rules_path.is_file() else ""
    proposals, kept = decide(data, stats, sources, not failed, days, rules)
    output = {
        "window": {"from": start, "to": end},
        "read": {"opencode": len(opencode_chats), "codex": len(codex_chats), "skippedReviews": stats.get("skipped", 0), "failed": failed},
        "proposals": proposals,
        "kept": kept,
    }
    print(json.dumps(output, ensure_ascii=False, separators=(",", ":")))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
