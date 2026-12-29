"""Runs on the machine with OpenCodex (docs/limit-readings.md, "Requests of a proxy").

Prints `#<next offset>` and then one line per new request of the named accounts:
time, model, tokens, client and refusal code. No prompts, keys or mails.
Arguments: offset, unix ms of the oldest wanted request, {label: name}.
"""
import json
import os
import re
import sys

STAMP = re.compile(rb'"timestamp":(\d{13})')


def row(entry, names):
    """One log entry as a line for herder, or None when it is not wanted."""
    name = names.get(entry.get("accountLogLabel"))
    status = entry.get("status") or 0
    if not name or status == 499:  # 499: the client hung up
        return None
    usage = entry.get("usage") or {}
    cached = usage.get("cachedInputTokens") or usage.get("cacheReadInputTokens") or 0
    written = usage.get("cacheCreationInputTokens") or 0
    fresh = max(0, (usage.get("inputTokens") or 0) - cached - written)
    codes = [a.get("errorCode") for a in entry.get("attempts") or [] if a.get("errorCode")]
    return {
        "account": name,
        "client": entry.get("clientName") or "",
        "conversation": entry.get("conversationId") or "",
        "model": entry.get("model") or "",
        "at_ms": entry["timestamp"],
        "tokens": [fresh, usage.get("outputTokens") or 0, cached, written],
        "refused": (codes[-1] if codes else f"http_{status}") if status >= 400 else "",
    }


def new_rows(log, offset, since_ms, names):
    """The offset after the last whole line, and the wanted rows from `offset`."""
    log.seek(0, os.SEEK_END)
    log.seek(offset if offset <= log.tell() else 0)
    rows, end = [], log.tell()
    for line in log:
        if not line.endswith(b"\n"):
            break
        end += len(line)
        stamp = STAMP.search(line)
        if not stamp or int(stamp.group(1)) < since_ms:
            continue
        try:
            found = row(json.loads(line), names)
        except ValueError:
            continue
        if found:
            rows.append(found)
    return end, rows


def weeks(cache, accounts):
    """The end of the week of each account, by which direct requests are known."""
    quotas = cache.get("quotas", {})
    found = [(a, (quotas.get(a["quota"]) or {}).get("weeklyResetAt")) for a in accounts]
    return [{"account": a["name"], "label": a["label"], "reset_at": reset} for a, reset in found if reset]


def main():
    offset, since_ms, accounts = int(sys.argv[1]), int(sys.argv[2]), json.loads(sys.argv[3])
    home = os.path.expanduser("~/.opencodex/")
    with open(home + "usage.jsonl", "rb") as log:
        end, rows = new_rows(log, offset, since_ms, {a["label"]: a["name"] for a in accounts})
    with open(home + "codex-quota-cache.json") as cache:
        named = weeks(json.load(cache), accounts)
    print(f"#{end}")
    for line in (named if rows or not offset else []) + rows:
        print(json.dumps(line, separators=(",", ":")))


if __name__ == "__main__":
    main()
