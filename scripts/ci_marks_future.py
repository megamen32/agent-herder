"""Pure condition, deadline and future-test helpers for ci_marks.py."""
from __future__ import annotations

import ast
import datetime as dt
from pathlib import PurePosixPath
import re
import shlex
import tomllib

VERSION = re.compile(r"v?(\d+)\.(\d+)\.(\d+)(?:-rc\.([1-9]\d*))?")
NAME = re.compile(r"[\w./:-]+")


def version_key(text):
    if match := VERSION.fullmatch(text):
        major, minor, patch, rc = match.groups()
        return int(major), int(minor), int(patch), int(rc) if rc else float("inf")
    return None


def settings(tree, section):
    value = tomllib.loads(tree.get("ci-marks.toml") or "").get(section, {})
    if not isinstance(value, dict):
        raise ValueError(f"[{section}] must be a table")
    return value


def repository_version(tree):
    config = settings(tree, "version")
    if not config:
        return None
    file, pattern = config.get("file"), config.get("pattern")
    if not isinstance(file, str) or not isinstance(pattern, str):
        raise ValueError("[version] needs file and pattern strings")
    regex = re.compile(pattern, re.M)
    if regex.groups != 1:
        raise ValueError("[version].pattern needs exactly one version capture group")
    matches = regex.findall(tree.get(file) or "")
    if len(matches) != 1 or (version := version_key(matches[0])) is None:
        raise ValueError(f"[version] could not read one release version from {file}")
    return version


def deadline(mark):
    by = mark.keys.get("by", "")
    return version_key(by[8:]) if by.startswith("version:") else None


def overdue(mark, today, version):
    by = mark.keys.get("by", "")
    if by.startswith("version:"):
        return version is not None and version >= deadline(mark)
    return bool(by) and today > dt.date.fromisoformat(by)


def condition_problem(value, keys):
    if value == "count0":
        return None if "count" in keys else "when=count0 needs count"
    kind, _, target = value.partition(":")
    if kind == "date":
        try:
            if re.fullmatch(r"\d{4}-\d{2}-\d{2}", target):
                dt.date.fromisoformat(target)
                return None
        except ValueError:
            pass
    if kind == "gone" and target and not target.startswith("/") and ".." not in target.split("/"):
        return None
    if kind in {"unused", "mark", "item", "probe", "test"} and NAME.fullmatch(target):
        return None
    return "when must be count0 or name a gone, unused, mark, item, probe, test or date condition"


def when_true(mark, tree, ids, count, today, results, scope_of, is_declaration):
    value = mark.keys.get("when")
    if value is None:
        return count == 0 if "count" in mark.keys else (
            "grow" in mark.keys and count >= mark.keys["target"])
    if value == "count0":
        return count == 0
    kind, _, target = value.partition(":")
    if kind == "gone":
        path = target.rstrip("/")
        return not any(p == path or p.startswith(path + "/") for p in tree)
    if kind == "unused":
        pattern = re.compile(rf"(?<!\w){re.escape(target)}(?!\w)")
        return not any(pattern.search(line) and not is_declaration(line)
                       and not scope_of(mark, path, number)
                       for path, text in tree.items() if path != "ci-marks.toml" and text and target in text
                       for number, line in enumerate(text.splitlines(), 1))
    if kind == "mark":
        return target not in ids
    if kind == "test":
        return results.get(target) == "pass"
    if kind == "date":
        return today >= dt.date.fromisoformat(target)
    return False  # item and probe are evaluated by the workflow


def test_names(mark):
    return {value[5:] for key in ("done", "when")
            if isinstance(value := mark.keys.get(key), str) and value.startswith("test:")
            and NAME.fullmatch(value[5:])}


def python_tests(path, text, name, ident):
    def walk(body, parents):
        for node in body:
            if isinstance(node, ast.ClassDef):
                yield from walk(node.body, (*parents, node.name))
            elif isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and node.name.startswith("test"):
                local = (*parents, node.name)
                stem = str(PurePosixPath(path).with_suffix("")).replace("/", ".")
                names = {node.name, "::".join((path, *local)), ".".join((stem, *local)),
                         ".".join((PurePosixPath(path).stem, *local))}
                if name not in names:
                    continue
                status = "enabled"
                for decorator in node.decorator_list:
                    if not isinstance(decorator, ast.Call):
                        continue
                    function = ast.unparse(decorator.func)
                    if function.split(".")[-1] not in {"skip", "skipif", "skipIf", "skipUnless"}:
                        continue
                    args = decorator.args + [kw.value for kw in decorator.keywords if kw.arg == "reason"]
                    if any(isinstance(arg, ast.Constant) and arg.value == f"CI-MARK {ident}" for arg in args):
                        status = "disabled"
                        break
                    status = "wrong_skip"
                yield status

    try:
        body = ast.parse(text).body
    except SyntaxError:
        return []
    return list(walk(body, ()))


def rust_modules(path, prefix):
    parts = PurePosixPath(path).with_suffix("").parts
    root = max((i for i, p in enumerate(parts[:-1]) if p in {"src", "tests"}), default=-1)
    modules = list(parts[root + 1:])
    if root >= 0 and parts[root] == "tests":
        modules = modules[1:]
    elif modules[-1:] in (["lib"], ["main"], ["mod"]):
        modules.pop()
    scopes = []
    for token in re.finditer(r'//[^\n]*|/\*[\s\S]*?\*/|"(?:[^"\\]|\\.)*"|'
                             r"\bmod\s+(\w+)\s*\{|[{}]", prefix):
        if token[1] or token[0] == "{":
            scopes.append(token[1])
        elif token[0] == "}" and scopes:
            scopes.pop()
    return (*modules, *(mod for mod in scopes if mod))


def test_status(mark, tree, name):
    leaf = re.split(r"::|\.", name)[-1]
    escaped = re.escape(leaf)
    reason = re.escape(f"CI-MARK {mark.ident}")
    results = []
    for path, text in tree.items():
        if not text or leaf not in text:
            continue
        suffix = PurePosixPath(path).suffix
        if suffix == ".rs":
            pattern = rf"(?m)^[ \t]*((?:#\[[^\n]+\][ \t]*\n[ \t]*)*)(?:async\s+)?fn\s+{escaped}\s*\("
            for match in re.finditer(pattern, text):
                context = match[1]
                if not re.search(r"#\[(?:[\w:]+::)?test\b", context):
                    continue
                if "::" in name and name != "::".join((*rust_modules(path, text[:match.start()]), leaf)):
                    continue
                results.append("disabled" if re.search(rf'#\[ignore\s*=\s*"{reason}"\]', context)
                               else "wrong_skip" if re.search(r"#\[ignore\b", context) else "enabled")
        elif suffix == ".py":
            results.extend(python_tests(path, text, name, mark.ident))
        elif path.endswith("_test.go") and name == leaf:
            for match in re.finditer(rf"(?ms)^func\s+{escaped}\s*\([^\n]*?\{{(.*?)(?:^}}|\Z)", text):
                results.append("disabled" if re.search(rf'\.Skip\("{reason}"\)', match[1])
                               else "wrong_skip" if re.search(r"\.Skip\w*\(", match[1]) else "enabled")
        elif suffix in {".js", ".jsx", ".ts", ".tsx", ".mjs", ".cjs"}:
            js = rf"""(?m)^\s*(?:it|test)(\.skip)?\s*\(\s*(['"`]){re.escape(name)}([ \t]+CI-MARK[^'"`]*)?\2"""
            for match in re.finditer(js, text):
                results.append("disabled" if match[1] and (match[3] or "").strip() == f"CI-MARK {mark.ident}"
                               else "wrong_skip" if match[1] else "enabled")
    return results[0] if len(results) == 1 else "ambiguous" if results else "missing"


def future_argv(template, name):
    if not isinstance(template, str):
        raise ValueError("[future].run must be an argv string with one {name}")
    argv = shlex.split(template)
    if not argv or sum(arg.count("{name}") for arg in argv) != 1 or "{name}" in argv[0]:
        raise ValueError("[future].run must have one {name} in a command argument")
    return [arg.replace("{name}", name) for arg in argv]


def future_result(name, returncode, output):
    """Require one exact runner receipt, not just a successful command."""
    cargo = re.findall(r"^test (.+) \.\.\. (ok|FAILED|ignored)(?:,.*)?$", output, re.M)
    unittest = re.findall(r"^(\w+) \(([^()]+)\) \.\.\. (ok|FAIL|ERROR|skipped.*)$", output, re.M)
    if len(cargo) + len(unittest) == 1:
        cargo_counts = re.findall(r"^running (\d+) tests?$", output, re.M)
        if cargo and cargo[0][0] == name and sum(map(int, cargo_counts)) == 1:
            status = cargo[0][1]
            return "pass" if status == "ok" and returncode == 0 else (
                "fail" if status == "FAILED" and returncode else "not_run")
        if unittest and unittest[0][1] == name and re.search(r"^Ran 1 test in ", output, re.M):
            status = unittest[0][2]
            return "pass" if status == "ok" and returncode == 0 else (
                "fail" if status in {"FAIL", "ERROR"} and returncode else "not_run")
    # Other frameworks may use an adapter that emits one exact receipt, only
    # after checking their machine-readable test results.
    receipts = re.findall(r"^CI-MARK-RESULT (\S+) (pass|fail)$", output, re.M)
    if not cargo and not unittest and len(receipts) == 1 and receipts[0][0] == name:
        status = receipts[0][1]
        if (status == "pass") == (returncode == 0):
            return status
    return "not_run"
