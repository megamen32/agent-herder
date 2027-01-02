#!/usr/bin/env python3
"""Architecture guard for production HTTP, browser UI and shipped recipes.

Match code literals, not comments or human-readable labels. Keep the debt
ledger exact and monotone, including the number of occurrences on each line.
"""

from collections import Counter
from pathlib import Path
import re
import subprocess
import sys

ROOTS = ("crates/herder-http/src", "src/web-ui", "crates/herder/workflows")
LEDGER = "scripts/arch-guard/harness-debt.txt"
NAMES = frozenset("codex chatgpt claude opencode zcode hermes minimax qoder zai deepseek acp fast-agent fastagent minimax-code external-ahap browser-chat".split())
TOKENS = re.compile(r'''(?P<comment>//[^\n]*|/\*[\s\S]*?\*/)
    |(?P<raw>r(?P<fence>\#*)"(?P<rawbody>[\s\S]*?)"(?P=fence))
    |(?P<double>"(?:\\[\s\S]|[^"\\\n])*")
    |(?P<single>'(?:\\[\s\S]|[^'\\\n])*')
    |(?P<template>`(?:\\[\s\S]|[^`\\])*`)
    |(?P<word>[a-zA-Z_]\w*)|(?P<punct>[^\s])''', re.VERBOSE)
# Do not lex Rust lifetimes as JS single-quoted strings. A Rust char literal
# contains exactly one codepoint (plain or escaped).
RUST_TOKENS = re.compile(TOKENS.pattern.replace(
    r"(?P<single>'(?:\\[\s\S]|[^'\\\n])*')",
    r"(?P<single>'(?:\\(?:x[0-9a-fA-F]{2}|u\{[0-9a-fA-F_]+\}|.)|[^'\\\n])')",
), re.VERBOSE)
ESCAPES = re.compile(r"\\(?:x([a-fA-F0-9]{2})|u\{([a-fA-F0-9]+)\}|u([a-fA-F0-9]{4}))")


def git(*args):
    return subprocess.check_output(("git", *args), text=True)


def source_file(path):
    return path.endswith((".rs", ".ts", ".tsx", ".js", ".mjs")) and not any(
        name in ("tests", "fixtures", "tests.rs")
        or name.endswith(("_tests.rs", ".test.ts", ".test.tsx", ".spec.ts"))
        for name in Path(path).parts
    )


def decoded(token):
    if token.lastgroup == "raw":
        return token["rawbody"]
    if token.lastgroup not in ("double", "single", "template"):
        return None
    def unescape(match):
        codepoint = int(next(value for value in match.groups() if value), 16)
        return chr(codepoint) if codepoint <= 0x10ffff else match[0]

    return ESCAPES.sub(unescape, token[0][1:-1])


def rust_test_item(tokens, start):
    """Return the end of a test-only Rust item, or the unchanged cursor."""
    if tokens[start][0] != "#":
        return start
    cursor = start
    test = False
    while cursor + 1 < len(tokens) and tokens[cursor][0] == "#":
        opening = cursor + 1 + (tokens[cursor + 1][0] == "!")
        if opening >= len(tokens) or tokens[opening][0] != "[":
            break
        cursor = opening + 1
        while cursor < len(tokens) and tokens[cursor][0] != "]":
            cursor += 1
        attr = "".join(token[0] for token in tokens[opening + 1:cursor])
        test |= attr == "cfg(test)" or attr == "test" or attr.endswith("::test")
        cursor += 1
    if not test:
        return start
    depth = 0
    for end in range(cursor, len(tokens)):
        value = tokens[end][0]
        if value in ("{", "(", "["):
            depth += 1
        elif value in ("}", ")", "]"):
            depth -= 1
            if depth == 0 and value == "}":
                return end + 1
        elif value == ";" and depth == 0:
            return end + 1
    return len(tokens)


def findings(path, source):
    rust = path.endswith(".rs")
    pattern = RUST_TOKENS if rust else TOKENS
    tokens = [token for token in pattern.finditer(source) if token.lastgroup != "comment"]
    lines = source.splitlines()
    workflow = path.startswith(ROOTS[2])
    cursor = 0
    while cursor < len(tokens):
        if rust and (end := rust_test_item(tokens, cursor)) != cursor:
            cursor = end
            continue
        token = tokens[cursor]
        literal = decoded(token)
        previous = tokens[cursor - 1][0] if cursor else ""
        key = tokens[cursor - 2][0].strip("\"'") if cursor >= 2 else ""
        # Outside recipes, long addresses, captions, and protocol values are
        # not treated as harness literals. A shipped worker instance itself
        # must be runtime data, whatever the identifier happens to be.
        instance_literal = workflow and literal and (
            (key == "instance" and previous == ":")
            or any(literal.startswith(f"{adapter}-") and not any(ch.isspace() for ch in literal) for adapter in NAMES)
        )
        if literal in NAMES or instance_literal:
            index = source.count("\n", 0, token.start())
            yield index + 1, f"{path}\t{lines[index].strip()}"
        cursor += 1


def scan(revision):
    hits = []
    for path in git("ls-tree", "-r", "--name-only", revision, "--", *ROOTS).splitlines():
        if source_file(path):
            hits.extend((number, key) for number, key in findings(path, git("show", f"{revision}:{path}")))
    return hits


def ledger(text):
    return Counter(line for line in text.splitlines() if line and not line.startswith("#"))


def main():
    base = git("merge-base", "origin/main", "HEAD").strip()
    recorded = ledger(Path(LEDGER).read_text())
    # On introduction, only existing source lines may seed the ledger. On
    # every later PR even an unchanged source line cannot be newly exempted.
    if subprocess.run(("git", "cat-file", "-e", f"{base}:{LEDGER}"), stderr=subprocess.DEVNULL).returncode == 0:
        allowed = ledger(git("show", f"{base}:{LEDGER}"))
    else:
        allowed = Counter(key for _, key in scan(base))
    hits = scan("HEAD")
    remaining = Counter(key for _, key in hits)
    errors = []
    for key in recorded - allowed:
        errors.append(f"harness debt cannot grow: {key}")
    for key in recorded - remaining:
        errors.append(f"remove stale harness debt: {key}")
    extra = remaining - recorded
    for number, key in hits:
        if extra[key]:
            path, line = key.split("\t", 1)
            errors.append(f"{path}:{number}: use an adapter capability or a runtime setting: {line}")
            extra[key] -= 1
    if errors:
        print("\n".join(errors), file=sys.stderr)
        return 1
    print(f"arch-guard: HTTP, UI and shipped recipes checked ({recorded.total()} existing harness literals)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
