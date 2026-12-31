#!/usr/bin/env python3
"""Check repository-local CI marks (Python 3.11+, standard library only)."""
from __future__ import annotations

import argparse
from collections import Counter
import datetime as dt
from dataclasses import dataclass, field, replace
from difflib import SequenceMatcher
from fnmatch import fnmatchcase
import json
from pathlib import PurePosixPath
import re
import shlex
import subprocess
import sys
import tomllib

KINDS = {"change", "no-new-use", "frozen", "remove"}
FROZEN = {"frozen", "remove"}
INLINE_KEYS = {"size", "to", "by", "when", "done", "parent", "item", "sym", "moved"}
MANIFEST = "ci-marks.toml"
ID = r"[a-z0-9]+(?:-[a-z0-9]+)*"
COMMENT = r"^\s*(?://[!/]?|/\*+!?|\*|#|--|;|%|!|<!--|')\s*"
START = re.compile(COMMENT + r"CI-MARK(?:\s+|$)(.*)")
END = re.compile(COMMENT + rf"CI-MARK-END\s+({ID})\s*(?:\*/|-->)?\s*$")
CARRIER = "flat_rows_retired.rs"
ROW = re.compile(r"(?ms)^[ \t]*Retired\s*\{(.*?)^[ \t]*\},[ \t]*$")
STRING = r'"((?:[^"\\]|\\.)*)"'
DATE = r"\d{4}-\d{2}-\d{2}"
VERSION = r"version:(\d+)\.(\d+)\.(\d+)"

Tree = dict[str, str | None]  # None denotes a tracked non-text path.


@dataclass(frozen=True)
class Mark:
    kind: str
    ident: str
    keys: dict = field(default_factory=dict)
    text: str = ""
    path: str = ""
    line: int = 1  # 1-based position of the declaration
    end: int | None = None  # 1-based, exclusive end of the protected lines
    paths: tuple[str, ...] = ()
    carrier: bool = False
    problems: tuple[str, ...] = ()
    source: str = ""  # compare declarations independently of their line numbers


@dataclass(frozen=True)
class Edit:
    path: str
    old: int  # 0-based start on base
    new: int  # 0-based start on head
    removed: tuple[str, ...]
    added: tuple[str, ...]


def parse_line(line: str, path: str = "", number: int = 1) -> Mark | None:
    match = START.match(line)
    if not match:
        return None
    content = re.sub(r"\s*(?:\*/|-->)\s*$", "", match[1]).strip()
    parts = re.split(r"\s+--(?:\s+|$)", content, maxsplit=1)
    header, text = (parts + [""])[:2]
    problems = []
    try:
        # Keep quoting in option values (and leave the free text entirely alone).
        tokens = shlex.split(header)
    except ValueError as exc:
        tokens = header.split(maxsplit=2)[:2]
        problems.append(str(exc))
    kind, ident = (tokens + ["", ""])[:2]
    keys = {}
    for token in tokens[2:]:
        key, equals, value = token.partition("=")
        if not equals or not value:
            problems.append(f"expected a nonempty key=value, got {token!r}")
        elif key in keys:
            problems.append(f"repeated key {key!r}")
        else:
            keys[key] = value
    if not text.strip():
        problems.append("expected -- followed by a description")
    return Mark(kind, ident, keys, text.strip(), path, number, problems=tuple(problems), source=line)


def parse_manifest(text: str) -> tuple[list[Mark], bool]:
    doc = tomllib.loads(text)
    switches = doc.get("pr", {})
    if not isinstance(switches, dict) or type(switches.get("reject_default_off", False)) is not bool:
        raise ValueError("[pr].reject_default_off must be a boolean")
    rows = doc.get("mark", [])
    positions = [n for n, line in enumerate(text.splitlines(), 1)
                 if re.match(r"\s*\[\[\s*mark\s*\]\]", line)]
    marks = []
    for index, row in enumerate(rows if isinstance(rows, list) else [rows]):
        problems = []
        if not isinstance(row, dict):
            problems.append("expected a [[mark]] table")
            row = {}
        kind, ident, description = (row.get(key, "") for key in ("kind", "id", "text"))
        if not all(isinstance(value, str) for value in (kind, ident, description)):
            problems.append("kind, id and text must be strings")
        keys = {key: value.isoformat() if key == "by" and type(value) is dt.date else value
                for key, value in row.items() if key not in {"kind", "id", "text", "paths", "in"}}
        scope_key = "in" if "count" in keys else "paths"
        globs = row.get(scope_key, [])
        other = "paths" if scope_key == "in" else "in"
        if other in row or not isinstance(globs, list) or not globs or not all(
            isinstance(path, str) and path and not path.startswith("/") and ".." not in path.split("/")
            for path in globs
        ):
            problems.append(f"expected nonempty {scope_key} = [<repository paths or globs>]")
            globs = []
        marks.append(Mark(str(kind), str(ident), keys, str(description), MANIFEST,
                          positions[index] if index < len(positions) else 1, paths=tuple(globs),
                          problems=tuple(problems), source=repr(sorted(row.items()))))
    return marks, switches.get("reject_default_off", False)


def carrier_marks(path: str, text: str) -> list[Mark]:
    marks = []
    for row in ROW.finditer(text):
        names = re.search(r"names:\s*&\[(.*?)\]", row[1], re.S)
        by = re.search(r"remove_after:\s*" + STRING, row[1])
        to = re.search(r"replaced_by:\s*" + STRING, row[1])
        start = text.count("\n", 0, row.start()) + 1
        end = text.count("\n", 0, row.end()) + 1
        path_id = re.sub(r"[^a-z0-9]+", "-", path.lower()).strip("-")
        tools = re.findall(STRING, names[1]) if names else []
        for tool in tools or [""]:
            slug = re.sub(r"[^a-z0-9]+", "-", tool.lower()).strip("-")
            ident = f"{path_id}-{slug}" if slug else ""
            keys = {"size": "S", "by": by[1] if by else "", "to": to[1] if to else ""}
            marks.append(Mark("remove", ident, keys, f"Retire {tool}", path, start, end,
                              carrier=True, source=repr((tool, keys))))
    return marks


def collect_marks(tree: Tree) -> tuple[list[Mark], bool]:
    manifest = tree.get(MANIFEST)
    if MANIFEST in tree and manifest is None:
        raise ValueError(f"{MANIFEST} is not a text file")
    marks, switches = parse_manifest(manifest) if manifest is not None else ([], False)
    for path, text in tree.items():
        if text is None or path == MANIFEST:
            continue
        if PurePosixPath(path).name == CARRIER:
            marks.extend(carrier_marks(path, text))
        if "CI-MARK" not in text:
            continue
        opened = {}
        fence = ""
        for number, line in enumerate(text.splitlines(), 1):
            # Markdown examples are not declarations, but HTML comments outside them are.
            if path.lower().endswith((".md", ".mdx")):
                if block := re.match(r"\s*(`{3,}|~{3,})", line):
                    if not fence:
                        fence = block[1]
                    elif block[1].startswith(fence):
                        fence = ""
                    continue
                if fence:
                    continue
            if mark := parse_line(line, path, number):
                opened[mark.ident] = len(marks)
                marks.append(mark)
            elif (end := END.match(line)) and end[1] in opened:
                index = opened.pop(end[1])
                marks[index] = replace(marks[index], end=number,
                                       source=marks[index].source + "\n" + line)
    return marks, switches


def problems_of(mark: Mark, duplicates: Counter) -> list[str]:
    keys = mark.keys
    problems = list(mark.problems)
    if mark.kind not in KINDS:
        problems.append(f"unknown kind {mark.kind!r}")
    if not re.fullmatch(ID, mark.ident):
        problems.append("id must be kebab-case")
    if duplicates[mark.ident] > 1:
        problems.append("id is already used")
    if keys.get("size") not in ("S", "M", "L"):
        problems.append("size must be S, M or L")
    if mark.kind != "change" and not str(keys.get("to", "")).strip():
        problems.append("missing replacement (to)")
    for key, value in keys.items():
        if key not in INLINE_KEYS and not (key == "count" and mark.path == MANIFEST):
            problems.append(f"unknown key {key!r}")
        elif key == "moved":
            if type(value) not in {str, int} or not re.fullmatch(r"[0-9]+", str(value)):
                problems.append("moved must be a nonnegative integer")
        elif not isinstance(value, str) or not value.strip():
            problems.append(f"{key} must be a nonempty string")
        elif key == "by":
            try:
                if not re.fullmatch(VERSION, value):
                    if not re.fullmatch(DATE, value):
                        raise ValueError
                    dt.date.fromisoformat(value)
            except ValueError:
                problems.append("by must be YYYY-MM-DD or version:x.y.z")
        elif key == "count":
            try:
                re.compile(value)
            except re.error as exc:
                problems.append(f"invalid count regex: {exc}")
        elif key == "sym" and not all(re.fullmatch(r"\w+", part.strip()) for part in value.split(",")):
            problems.append("sym must be a comma-separated list of identifiers")
    if mark.kind == "no-new-use" and not any(key in keys for key in ("sym", "count")):
        problems.append("no-new-use needs sym or count")
    return problems


def glob_matches(path: str, pattern: str) -> bool:
    """Match literal paths/directories and component globs; ** also spans directories."""
    pattern = pattern.rstrip("/")
    parts = path.split("/")
    positions = {0}
    for piece in pattern.split("/"):
        if piece == "**":
            positions = set(range(min(positions), len(parts) + 1)) if positions else set()
        else:
            positions = {i + 1 for i in positions if i < len(parts) and fnmatchcase(parts[i], piece)}
    return len(parts) in positions or (not any(c in pattern for c in "*?[") and path.startswith(pattern + "/"))


def scope_of(mark: Mark, path: str, number: int | None = None) -> bool:
    if mark.path == MANIFEST:
        return any(glob_matches(path, glob) for glob in mark.paths)
    return path == mark.path and (mark.end is None or number is None or mark.line < number < mark.end)


def symbol_pattern(mark: Mark) -> re.Pattern | None:
    if not (sym := mark.keys.get("sym")):
        return None
    names = "|".join(re.escape(word.strip()) for word in sym.split(","))
    return re.compile(rf"(?<!\w)(?:{names})(?!\w)")


def count_matches(mark: Mark, text: str) -> int:
    if not (pattern := mark.keys.get("count")):
        return 0
    count = re.compile(pattern)
    return sum(bool(count.search(line)) for line in text.splitlines())


def state_of(mark: Mark, today: dt.date, problems: list[str]) -> str:
    if problems:
        return "malformed"
    by = mark.keys.get("by", "")
    if re.fullmatch(DATE, by):
        remaining = (dt.date.fromisoformat(by) - today).days
        return "overdue" if remaining < 0 else "soon" if remaining <= 14 else "open"
    return "open"


def scan_report(repo: str, commit: str, tree: Tree, marks: list[Mark], today: dt.date) -> dict:
    duplicates = Counter(mark.ident for mark in marks)
    rows = []
    for mark in marks:
        problems = problems_of(mark, duplicates)
        scope_lines, uses, count = 0, None, None
        if not problems:
            symbols = symbol_pattern(mark)
            uses = 0 if symbols else None
            count = 0 if "count" in mark.keys else None
            for path, text in tree.items():
                if text is None:
                    continue
                if scope_of(mark, path):
                    if mark.end is not None:
                        scope_lines += mark.end - mark.line - 1
                    else:
                        scope_lines += len(text.splitlines()) - int(path == mark.path)
                    if count is not None:
                        count += count_matches(mark, text)
                if symbols:
                    uses += sum(bool(symbols.search(line)) for n, line in enumerate(text.splitlines(), 1)
                                if not scope_of(mark, path, n)
                                and (path != mark.path or n not in (mark.line, mark.end))
                                and not START.match(line))
        rows.append({
            "id": mark.ident, "kind": mark.kind,
            **{key: mark.keys.get(key) for key in ("size", "to", "by", "when", "done", "parent", "item")},
            "moved": 0 if problems else int(mark.keys.get("moved", 0)),
            "where": f"{mark.path}:{mark.line}", "text": mark.text, "scope_lines": scope_lines,
            "uses_left": uses, "count": count, "when_true": count == 0,
            "state": state_of(mark, today, problems), "problems": problems,
        })
    return {"repo": repo, "commit": commit, "marks": rows, "future_tests": {}}


def list_lines(report: dict, marks: list[Mark], path: str | None) -> list[str]:
    return [
        f"{row['where']}: {row['kind']} {row['id']} ({row['state']}): {row['text']}"
        + (f"; new work goes to {row['to']}" if row["to"] else "")
        + (f"; {row['count']} matching lines" if row["count"] is not None else "")
        + (f"; {'; '.join(row['problems'])}" if row["problems"] else "")
        for mark, row in zip(marks, report["marks"])
        if not path or mark.path == path or scope_of(mark, path)
        or any(glob.startswith(path.rstrip("/") + "/") for glob in mark.paths)
    ]


def line_edits(base: Tree, head: Tree, paths: set[str]) -> list[Edit]:
    edits = []
    for path in sorted(paths):
        if base.get(path) == head.get(path):
            continue
        before = (base.get(path) or "").splitlines()
        after = (head.get(path) or "").splitlines()
        # Match deletion-only changes as a subsequence first. With repeated
        # lines, a general diff can represent one deletion as a move plus an addition.
        deletions = []
        start = k = 0
        for i, line in enumerate(before):
            if k < len(after) and line == after[k]:
                if start < i:
                    deletions.append(Edit(path, start, k, tuple(before[start:i]), ()))
                start, k = i + 1, k + 1
        if k == len(after):
            edits.extend(deletions)
            if start < len(before):
                edits.append(Edit(path, start, k, tuple(before[start:]), ()))
            continue
        for op, i, j, k, l in SequenceMatcher(None, before, after, autojunk=False).get_opcodes():
            if op != "equal":
                edits.append(Edit(path, i, k, tuple(before[i:j]), tuple(after[k:l])))
    return edits


def work_remains(mark: Mark, head: Tree, edits: list[Edit]) -> bool:
    if "count" in mark.keys:
        return any(count_matches(mark, text) for path, text in head.items()
                   if text is not None and scope_of(mark, path))
    if mark.carrier:
        # The named row no longer exists; a row without its date is instead malformed (R5).
        return False
    if mark.end is None:
        return any(scope_of(mark, path) for path in head)
    if mark.path not in head:
        return False
    # Cover every old protected line with pure deletions; a replacement of
    # part of a block is not evidence that the old mechanism is gone.
    remaining = set(range(mark.line, mark.end - 1))
    for edit in edits:
        if edit.path == mark.path and all(
            START.match(line) or END.match(line) or not line.strip() for line in edit.added
        ):
            remaining.difference_update(range(edit.old, edit.old + len(edit.removed)))
    return bool(remaining)


def moved_later(before: Mark, after: Mark) -> bool:
    old, new = before.keys.get("by"), after.keys.get("by")
    if not old or old == new:
        return False
    if not new:
        return True
    old_version, new_version = re.fullmatch(VERSION, old), re.fullmatch(VERSION, new)
    if old_version and new_version:
        return tuple(map(int, new_version.groups())) > tuple(map(int, old_version.groups()))
    if old_version or new_version:
        return True
    return new > old  # Valid, ISO-formatted dates.


def exemptions_of(text: str) -> dict[str, str]:
    return dict(re.findall(rf"(?m)^CI-Mark-Exempt:[ \t]+({ID})[ \t]+(\S[^\r\n]*)", text))


SETTINGS_SUFFIXES = {".rs", ".go", ".toml", ".json", ".yaml", ".yml", ".env",
                     ".sh", ".ts", ".tsx", ".py", ".service"}
SETTING = re.compile(
    r"""^\s*(?:(?:pub\s+)?(?:const|let|export const)\s+)?["']?([\w-]+)["']?"""
    r"""(?:\s*:\s*(?:bool|boolean)\b)?\s*[:=]\s*(["']?[\w-]+["']?)(?=\s|[,;}]|$)"""
)
GO_FLAG = re.compile(r"""\bflag\.Bool(?:Var)?\(\s*(?:&\w+,\s*)?"([\w-]+)"\s*,\s*(true|false)\b""")


def settings_path(path: str) -> bool:
    p = PurePosixPath(path)
    return ((p.suffix in SETTINGS_SUFFIXES or p.name == ".env")
            and not {"tests", "testdata"}.intersection(p.parts)
            and not re.search(r"[_.-](?:tests?|spec)\.", p.name))


def switch(line: str) -> tuple[str, bool] | None:
    match = SETTING.match(line) or GO_FLAG.search(line)
    if match:
        key, value = match.groups()
        normalized = key.lower().replace("-", "_")
        if (normalized.startswith(("enable_", "feature_")) or
                normalized.endswith(("_enabled", "_feature")) or "_enable_" in normalized):
            return key, value.strip("\"'").lower() in {"false", "off", "disabled", "0", "no"}
    return None


def disabled_switches(edits: list[Edit]) -> list[str]:
    added, removed = set(), set()
    for edit in edits:
        if not settings_path(edit.path):
            continue
        for line in edit.removed:
            if setting := switch(line):
                removed.add((edit.path, setting[0]))
        for line in edit.added:
            if (setting := switch(line)) and setting[1]:
                added.add((edit.path, setting[0]))
    return [f"{path}: new setting {key} defaults off; ship it on or remove it."
            for path, key in sorted(added - removed)]


def pr_findings(base: Tree, head: Tree, pr_text: str = "") -> tuple[list[str], list[str]]:
    base_marks, base_switches = collect_marks(base)
    head_marks, head_switches = collect_marks(head)
    base_ids = Counter(mark.ident for mark in base_marks)
    head_ids = Counter(mark.ident for mark in head_marks)
    old = {mark.ident: mark for mark in base_marks if not problems_of(mark, base_ids)}
    new = {mark.ident: mark for mark in head_marks if not problems_of(mark, head_ids)}
    exemptions = exemptions_of(pr_text)
    used = set()
    findings = {}

    def record(rule, mark, message):
        if rule != "R5" and mark.ident in exemptions:
            used.add(mark.ident)
        else:
            to = mark.keys.get("to") or "the plan in the mark"
            findings[rule, mark.ident, message] = (
                f"{message} ({rule}, CI-MARK {mark.ident or '?'}, {mark.path}:{mark.line}); "
                f"new work goes to {to}."
            )

    definitions = Counter((mark.path, mark.source) for mark in base_marks)
    for mark in head_marks:
        definition = mark.path, mark.source
        if definitions[definition]:
            definitions[definition] -= 1
        elif problems := problems_of(mark, head_ids):
            record("R5", mark, "Invalid mark: " + "; ".join(problems))

    changed = {path for path in base.keys() | head.keys() if base.get(path) != head.get(path)}
    active = list(new.values()) + [
        mark for ident, mark in old.items()
        if ident in head_ids and (ident not in new or
            (mark.kind, mark.path, mark.end is None, mark.paths, mark.keys) !=
            (new[ident].kind, new[ident].path, new[ident].end is None, new[ident].paths, new[ident].keys))
    ]
    edited = line_edits(base, head, {
        path for path in changed if ((base_switches or head_switches) and settings_path(path))
        or any(scope_of(mark, path) or "sym" in mark.keys for mark in active)
        or any(mark.end is not None and ident not in head_ids and mark.path == path
               for ident, mark in old.items())
    })
    for ident, mark in old.items():
        if ident not in head_ids and work_remains(mark, head, edited):
            record("R3", mark, "Mark was deleted while its code remains")
        if ident in new and moved_later(mark, new[ident]):
            current = new[ident]
            if (int(current.keys.get("moved", 0)) <= int(mark.keys.get("moved", 0))
                    or not current.text.strip() or current.text == mark.text):
                record("R4", current, "A later deadline needs a higher moved value and a reason in the mark text")

    for mark in active:
        deadline = mark.keys.get("by", "")
        if re.fullmatch(DATE, deadline) and dt.date.fromisoformat(deadline) < dt.date.today():
            for edit in edited:
                if scope_of(mark, edit.path) and (edit.added or edit.removed):
                    record("R6", mark, f"{edit.path} changes a scope with an overdue deadline")
        if mark.kind == "change":
            continue
        symbols = symbol_pattern(mark)
        count = re.compile(mark.keys["count"]) if "count" in mark.keys else None
        additions, removals = Counter(), Counter()
        locations = {}
        for edit in edited:
            path = edit.path
            scoped = scope_of(mark, path)
            if count and scoped:
                removals.update(line.strip() for line in edit.removed if count.search(line))
            for number, line in enumerate(edit.added, edit.new + 1):
                if count and scoped and count.search(line):
                    additions[line.strip()] += 1
                    locations[line.strip()] = path
                if START.match(line) or END.match(line):
                    continue
                # A baseline block uses base coordinates when its definition changes.
                inside = scope_of(mark, path, number if mark is new.get(mark.ident) else edit.old + 1)
                if (inside and mark.kind in FROZEN
                        and not (mark.carrier and (mark.ident not in old
                                 or re.match(r"\s*(?:remove_after|replaced_by):", line)))):
                    record("R1", mark, f"{path} is {mark.kind}: the PR adds lines in its scope")
                if not inside and symbols and symbols.search(line):
                    record("R2", mark, f"{path} adds a use of a marked identifier")
        for path in sorted({locations[line] for line in additions - removals}):
            record("R2", mark, f"{path} adds a line that matches the marked count")
    blocked = list(findings.values())
    if base_switches or head_switches:
        blocked.extend(disabled_switches(edited))
    return blocked, sorted(used)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("scan").add_argument("--json", action="store_true")
    commands.add_parser("list").add_argument("path", nargs="?")
    pr = commands.add_parser("pr")
    pr.add_argument("base", nargs="?", default="HEAD~1")
    pr.add_argument("--head", default="HEAD")
    pr.add_argument("--text", default="")
    args = parser.parse_args(argv)

    def git(*args: str) -> bytes:
        return subprocess.check_output(["git", *args], stderr=subprocess.PIPE)

    def revision(ref: str) -> str:
        return git("rev-parse", "--verify", "--end-of-options", ref + "^{commit}").decode().strip()

    def tree(commit: str, cache: dict[str, str | None]) -> Tree:
        entries = {}
        for record in git("ls-tree", "-r", "-z", commit).split(b"\0"):
            if not record:
                continue
            meta, path = record.split(b"\t", 1)
            mode, kind, oid = meta.decode().split()
            # Preserve the existence of binary files, symlinks and submodules for R3.
            entries[path.decode("utf-8", "surrogateescape")] = oid if kind == "blob" and mode != "120000" else None
        missing = sorted({oid for oid in entries.values() if oid and oid not in cache})
        if missing:
            with subprocess.Popen(["git", "cat-file", "--batch"], stdin=subprocess.PIPE,
                                  stdout=subprocess.PIPE) as process:
                try:
                    for oid in missing:
                        process.stdin.write(oid.encode() + b"\n")
                        process.stdin.flush()
                        header = process.stdout.readline().split()
                        if len(header) != 3 or header[1] != b"blob":
                            raise ValueError(f"unable to read blob {oid}")
                        size = int(header[2])
                        data = process.stdout.read(size)
                        if len(data) != size or process.stdout.read(1) != b"\n":
                            raise ValueError(f"incomplete blob {oid}")
                        cache[oid] = None if b"\0" in data else data.decode("utf-8", "replace")
                finally:
                    process.stdin.close()
                if process.wait():
                    raise ValueError("git cat-file failed")
        return {path: cache[oid] if oid else None for path, oid in entries.items()}

    try:
        head = revision(args.head if args.command == "pr" else "HEAD")
        cache = {}
        if args.command == "pr":
            base = git("merge-base", revision(args.base), head).decode().strip()
            findings, exemptions = pr_findings(tree(base, cache), tree(head, cache), args.text)
            for message in findings:
                print(message)
            for ident in exemptions:
                print(f"CI-MARK {ident}: PR exemption used")
            return int(bool(findings))
        snapshot = tree(head, cache)
        marks, _ = collect_marks(snapshot)
        repo = PurePosixPath(git("rev-parse", "--show-toplevel").decode().strip()).name
        report = scan_report(repo, head, snapshot, marks, dt.datetime.now(dt.timezone.utc).date())
        if args.command == "scan" and args.json:
            print(json.dumps(report))
        else:
            for line in list_lines(report, marks, getattr(args, "path", None)):
                print(line)
    except Exception as exc:
        detail = exc.stderr.decode(errors="replace").strip() if isinstance(exc, subprocess.CalledProcessError) else str(exc)
        print(f"warning: CI marks were not checked: {detail}", file=sys.stderr)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
