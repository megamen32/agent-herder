#!/usr/bin/env python3
"""Check a sibling FILE.reasons.toml without loading it into agent chat."""
from __future__ import annotations

import argparse
from collections import Counter
from dataclasses import dataclass
from pathlib import Path
import sys
import tomllib

SUFFIX = ".reasons.toml"


@dataclass(frozen=True)
class Rule:
    line: str
    where: int
    why: str
    source: str
    retire: str
    owner: bool


def read_rules(path: str, text: str | None, sidecar: str | None) -> tuple[list[Rule], list[str]]:
    if text is None:
        return [], [f"{path}: rule file is missing or not text"]
    if sidecar is None:
        return [], [f"{path}: missing text sidecar {path}{SUFFIX}"]
    try:
        table = tomllib.loads(sidecar)
    except ValueError as exc:
        return [], [f"{path}{SUFFIX}: {exc}"]
    rows = table.get("rule", [])
    if set(table) - {"rule"} or not isinstance(rows, list):
        return [], [f"{path}{SUFFIX}: expected [[rule]] entries"]

    lines: dict[str, list[int]] = {}
    for number, line in enumerate(text.splitlines(), 1):
        if line.strip():
            lines.setdefault(line, []).append(number)
    rules, problems = [], []
    seen = Counter(row.get("line") for row in rows
                   if isinstance(row, dict) and isinstance(row.get("line"), str))
    for index, row in enumerate(rows, 1):
        location = f"{path}{SUFFIX} entry {index}"
        if (not isinstance(row, dict)
            or set(row) - {"line", "why", "source", "retire", "owner"}
            or any(not isinstance(row.get(key), str) or not row[key].strip()
                   or len(row[key].splitlines()) != 1 for key in ("line", "why", "source"))
            or ("retire" in row and (not isinstance(row["retire"], str)
                or not row["retire"].strip() or len(row["retire"].splitlines()) != 1))
            or type(row.get("owner", False)) is not bool):
            problems.append(f"{location}: expected one-line line, why and source")
            continue
        line = row["line"]
        positions = lines.get(line, [])
        if not positions or seen[line] > 1:
            problems.append(f"{location}: line is missing or reason is duplicated")
            continue
        if row.get("retire") and len(positions) != 1:
            problems.append(f"{location}: a retirement mark must identify exactly one line")
            continue
        rules.append(Rule(line, positions[0], row["why"], row["source"],
                          row.get("retire", ""), row.get("owner", False)))

    if Path(path).name == "AGENTS.md":
        covered = {rule.line for rule in rules}
        problems.extend(f"{path}:{numbers[0]}: no recorded reason" for line, numbers in lines.items()
                        if line not in covered)
    return rules, problems


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("file", type=Path)
    args = parser.parse_args()
    sidecar = args.file.with_name(args.file.name + SUFFIX)
    try:
        rules, problems = read_rules(str(args.file), args.file.read_text(), sidecar.read_text())
    except (OSError, UnicodeError) as exc:
        print(exc, file=sys.stderr)
        return 1
    for problem in problems:
        print(problem, file=sys.stderr)
    if not problems:
        print(f"{args.file}: {len(rules)} recorded reasons; no gaps")
    return int(bool(problems))


if __name__ == "__main__":
    raise SystemExit(main())
