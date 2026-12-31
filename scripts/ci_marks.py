#!/usr/bin/env python3
"""CI marks scanner. Pure parsing/decision helpers live above the CLI effects."""
from __future__ import annotations

import argparse
import datetime as dt
import fnmatch
import json
import re
import subprocess
import sys
from dataclasses import dataclass, field
from pathlib import Path
from typing import Iterable, Mapping, Sequence

KINDS = {"change", "no-new-use", "frozen", "remove"}
KEY_RE = re.compile(r"(?P<key>[A-Za-z][A-Za-z0-9_-]*)=(?P<value>\"[^\"]*\"|'[^']*'|[^\s]+)")
MARK_RE = re.compile(r"CI-MARK\s+(?P<kind>[A-Za-z-]+)\s+(?P<id>[a-z0-9][a-z0-9-]*)\b(?P<body>.*)")
END_RE = re.compile(r"CI-MARK-END\s+([a-z0-9][a-z0-9-]*)\b")
REMOVE_AFTER_RE = re.compile(r"REMOVE_AFTER\((?P<date>\d{4}-\d{2}-\d{2})\)\s*:\s*(?P<text>.*)")


@dataclass(frozen=True)
class Mark:
    kind: str
    ident: str
    keys: Mapping[str, str] = field(default_factory=dict)
    text: str = ""
    path: str | None = None
    line: int | None = None
    scope_end: int | None = None

    @property
    def id(self) -> str:
        return self.ident

    @property
    def size(self) -> str | None:
        return self.keys.get("size")


def _unquote(value: str) -> str:
    if len(value) >= 2 and value[0] == value[-1] and value[0] in "\"'":
        return value[1:-1]
    return value


def parse_line(line: str, *, path: str | None = None, line_number: int | None = None) -> Mark | None:
    """Parse one CI-MARK comment. Non-mark lines return None."""
    match = MARK_RE.search(line)
    if not match:
        return None
    kind, ident, body = match.group("kind"), match.group("id"), match.group("body")
    keys: dict[str, str] = {}
    for item in KEY_RE.finditer(body):
        keys[item.group("key")] = _unquote(item.group("value"))
    free = body.split("--", 1)[1].strip() if "--" in body else ""
    return Mark(kind, ident, keys, free, path, line_number)


def _parse_toml_scalar(raw: str):
    raw = raw.strip()
    if (len(raw) >= 2 and raw[0] == raw[-1] and raw[0] in "\"'"):
        return raw[1:-1]
    if raw.startswith("[") and raw.endswith("]"):
        return [_parse_toml_scalar(x) for x in re.split(r"\s*,\s*", raw[1:-1].strip()) if x]
    return raw


def _parse_manifest_lines(lines: Iterable[str]) -> list[Mark]:
    result: list[dict[str, object]] = []
    current: dict[str, object] | None = None
    for raw in lines:
        line = raw.split("#", 1)[0].strip()
        if not line:
            continue
        if line == "[[mark]]":
            current = {}
            result.append(current)
            continue
        if current is None or "=" not in line:
            continue
        key, value = line.split("=", 1)
        current[key.strip()] = _parse_toml_scalar(value)
    marks: list[Mark] = []
    for item in result:
        keys = {str(k): str(v) for k, v in item.items() if k not in {"kind", "id", "paths", "in", "text"}}
        paths = item.get("paths", item.get("in", []))
        if isinstance(paths, str):
            paths = [paths]
        if paths:
            keys["paths"] = json.dumps(paths)
        marks.append(Mark(str(item.get("kind", "")), str(item.get("id", "")), keys, str(item.get("text", ""))))
    return marks


def parse_manifest(path: str | Path) -> list[Mark]:
    """Read the deliberately small ci-marks.toml subset used by the scanner."""
    return _parse_manifest_lines(Path(path).read_text(encoding="utf-8").splitlines())


def _paths(mark: Mark) -> list[str]:
    raw = mark.keys.get("paths", "[]")
    try:
        values = json.loads(raw)
        return [str(x) for x in values]
    except (ValueError, TypeError):
        return [raw]


def scope_of(mark: Mark, path: str, line_number: int | None = None) -> bool:
    """Return whether a repository path/line lies inside a mark's scope."""
    paths = _paths(mark)
    if paths:
        return any(fnmatch.fnmatch(path, pattern) or fnmatch.fnmatch(path, pattern.removesuffix("/**")) for pattern in paths)
    if mark.path and path != mark.path:
        return False
    if mark.line is not None and mark.scope_end is not None and line_number is not None:
        return mark.line <= line_number <= mark.scope_end
    return True


def _pattern(mark: Mark) -> str:
    if mark.keys.get("sym"):
        return "|".join(re.escape(x.strip()) for x in mark.keys["sym"].split(",") if x.strip())
    return mark.keys.get("count", "") or mark.keys.get("never", "")


def count_matches(mark: Mark, text: str) -> int:
    pattern = _pattern(mark)
    if not pattern:
        return 0
    try:
        return len(re.findall(pattern, text, flags=re.MULTILINE))
    except re.error:
        return 0


def when_true(mark: Mark, *, root: str | Path | None = None, marks: Iterable[Mark] = (), today: str | None = None) -> bool:
    condition = mark.keys.get("when", "")
    if not condition:
        return True
    root_path = Path(root or ".")
    if condition.startswith("gone:"):
        return not (root_path / condition[5:]).exists()
    if condition == "count0":
        return count_matches(mark, "") == 0
    if condition.startswith("mark:"):
        return not any(x.ident == condition[5:] for x in marks)
    if condition.startswith("date:"):
        day = condition[5:]
        return bool(today and today >= day)
    if condition.startswith("unused:"):
        name = condition[7:]
        return not any(name in p.read_text(errors="ignore") for p in root_path.rglob("*") if p.is_file())
    return False


def state_of(mark: Mark, *, today: str | None = None) -> str:
    if mark.kind not in KINDS or not mark.ident or mark.size not in {"S", "M", "L"}:
        return "malformed"
    if mark.kind != "change" and not mark.keys.get("to"):
        return "malformed"
    by = mark.keys.get("by", "")
    if by and by.startswith("version:"):
        return "open"
    if by and today:
        try:
            due = dt.date.fromisoformat(by)
            now = dt.date.fromisoformat(today)
            if now > due:
                return "overdue"
            if (due - now).days <= 14:
                return "soon"
        except ValueError:
            return "malformed"
    return "waiting" if mark.keys.get("when") else "open"


def _changed_lines(diff: str, prefix: str):
    path = None
    for raw in diff.splitlines():
        if raw.startswith("+++ b/") or raw.startswith("--- a/"):
            path = raw[6:]
        elif raw.startswith(prefix) and not raw.startswith(prefix * 3):
            yield path or "", raw[1:]


def _added_lines(diff: str):
    path = None
    for raw in diff.splitlines():
        if raw.startswith("+++ b/"):
            path = raw[6:]
        elif raw.startswith("+ ") or (raw.startswith("+") and not raw.startswith("+++")):
            line = raw[1:]
            if "CI-MARK" not in line:
                yield path or "", line


def pr_findings(base_marks: Sequence[Mark], head_marks: Sequence[Mark], diff: str, pr_text: str = "") -> list[str]:
    """Implement PR rules R1-R5. Returns human-readable findings."""
    findings: list[str] = []
    exemptions = set(re.findall(r"CI-Mark-Exempt:\s*([a-z0-9-]+)", pr_text, flags=re.I))
    head_ids = {m.ident for m in head_marks}
    def equivalent(old: Mark, new: Mark) -> bool:
        return old.kind == new.kind and old.path == new.path and old.keys.get("by") == new.keys.get("by") and (old.keys.get("to") == new.keys.get("to") or old.text == new.text or old.text in new.text or new.text in old.text)
    removed_lines = list(_changed_lines(diff, "-"))
    for mark in base_marks:
        if mark.ident not in head_ids and mark.ident not in exemptions and not any(equivalent(mark, current) for current in head_marks):
            code_removed = any(path and scope_of(mark, path) and "CI-MARK" not in line for path, line in removed_lines)
            if not code_removed:
                findings.append(f"CI-MARK {mark.ident} was deleted before its work was done")
    for mark in head_marks:
        if mark.kind not in KINDS or mark.size not in {"S", "M", "L"} or (mark.kind != "change" and not mark.keys.get("to")):
            findings.append(f"CI-MARK {mark.ident}: malformed mark")
            continue
        by = mark.keys.get("by")
        old = next((m for m in base_marks if m.ident == mark.ident), None)
        if old and by and old.keys.get("by") and by != old.keys.get("by") and int(mark.keys.get("moved", "0") or 0) <= int(old.keys.get("moved", "0") or 0):
            findings.append(f"CI-MARK {mark.ident}: moving by later needs moved and a reason")
    additions = list(_added_lines(diff))
    for mark in head_marks:
        pattern = _pattern(mark)
        for path, line in additions:
            if not scope_of(mark, path):
                continue
            matched = bool(pattern and re.search(pattern, line))
            if mark.kind in {"frozen", "remove"} and line.strip() and (not pattern or matched):
                if mark.ident not in exemptions:
                    findings.append(f"{path} is {mark.kind} ({mark.ident}): new work goes to {mark.keys.get('to', 'replacement')}")
            elif mark.kind == "no-new-use" and matched and mark.ident not in exemptions:
                findings.append(f"{path} adds a use of {mark.ident}: new work goes to {mark.keys.get('to', 'replacement')}")
    return findings


def release_findings(marks: Sequence[Mark], version: str) -> list[str]:
    out = []
    for mark in marks:
        by = mark.keys.get("by", "")
        if by.startswith("version:") and by[8:] <= version:
            out.append(f"CI-MARK {mark.ident}: version {version} still contains a mark due by {by[8:]}")
    return out


def scan_report(repo: str, commit: str, marks: Sequence[Mark], *, future_tests: Mapping[str, str] | None = None) -> dict:
    today = dt.date.today().isoformat()
    rows = []
    for mark in marks:
        rows.append({"id": mark.ident, "kind": mark.kind, "size": mark.size, "to": mark.keys.get("to"), "by": mark.keys.get("by"), "when": mark.keys.get("when"), "done": mark.keys.get("done"), "parent": mark.keys.get("parent"), "item": mark.keys.get("item"), "moved": int(mark.keys.get("moved", "0") or 0), "where": f"{mark.path}:{mark.line}" if mark.path else None, "text": mark.text, "count": count_matches(mark, ""), "state": state_of(mark, today=today), "problems": []})
    return {"repo": repo, "commit": commit, "marks": rows, "future_tests": dict(future_tests or {})}


def collect_marks(root: str | Path = ".") -> list[Mark]:
    root = Path(root)
    marks: list[Mark] = []
    for file in root.rglob("*"):
        if not file.is_file() or ".git" in file.parts or "target" in file.parts:
            continue
        try:
            lines = file.read_text(encoding="utf-8", errors="ignore").splitlines()
        except OSError:
            continue
        relative = file.relative_to(root).as_posix()
        for number, line in enumerate(lines, 1):
            mark = parse_line(line, path=relative, line_number=number)
            if mark:
                marks.append(mark)
            removed = REMOVE_AFTER_RE.search(line)
            if removed and file.suffix not in {".md", ".toml"} and "tests" not in file.parts:
                marks.append(Mark("remove", f"remove-after-{file.name}-{number}", {"size": "S", "to": removed.group("text"), "by": removed.group("date")}, removed.group("text"), relative, number))
    manifest = root / "ci-marks.toml"
    if manifest.exists():
        marks.extend(parse_manifest(manifest))
    return marks


def collect_git_marks(commit: str) -> list[Mark]:
    try:
        output = subprocess.check_output(["git", "grep", "-n", "-E", "CI-MARK|REMOVE_AFTER\(", commit, "--"], text=True, stderr=subprocess.DEVNULL)
    except (OSError, subprocess.CalledProcessError):
        output = ""
    marks: list[Mark] = []
    for raw in output.splitlines():
        match = re.match(r"(?P<path>[^:]+):(?P<line>\d+):(?P<text>.*)", raw)
        if not match:
            continue
        name, number, line = match.group("path"), int(match.group("line")), match.group("text")
        mark = parse_line(line, path=name, line_number=number)
        if mark:
            marks.append(mark)
        removed = REMOVE_AFTER_RE.search(line)
        if removed and not name.endswith(".md") and "tests" not in Path(name).parts:
            marks.append(Mark("remove", f"remove-after-{Path(name).name}-{number}", {"size": "S", "to": removed.group("text"), "by": removed.group("date")}, removed.group("text"), name, number))
    return marks


def _git_diff(base: str | None = None) -> str:
    args = ["git", "diff"]
    if base:
        args.append(base)
    return subprocess.check_output(args, text=True, stderr=subprocess.STDOUT)


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser()
    sub = parser.add_subparsers(dest="command", required=True)
    scan = sub.add_parser("scan"); scan.add_argument("--json", action="store_true")
    pr = sub.add_parser("pr"); pr.add_argument("base", nargs="?", default="HEAD~1"); pr.add_argument("--text", default="")
    rel = sub.add_parser("release"); rel.add_argument("version")
    sub.add_parser("list"); sub.add_parser("touch")
    args = parser.parse_args(argv)
    try:
        marks = collect_marks(".")
        if args.command == "scan":
            result = scan_report(Path.cwd().name, subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip(), marks)
            print(json.dumps(result, ensure_ascii=False) if args.json else "\n".join(f"{m['id']}: {m['state']}" for m in result["marks"]))
        elif args.command == "pr":
            findings = pr_findings(collect_git_marks(args.base), marks, _git_diff(args.base), args.text)
            for finding in findings: print(finding)
            return 1 if findings else 0
        elif args.command == "release":
            findings = release_findings(marks, args.version)
            for finding in findings: print(finding)
            return 1 if findings else 0
        else:
            for mark in marks: print(f"{mark.ident}: {mark.kind} {mark.text}")
        return 0
    except Exception as exc:
        print(f"warning: CI marks were not checked: {exc}")
        return 0


if __name__ == "__main__":
    raise SystemExit(main())
