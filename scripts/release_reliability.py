#!/usr/bin/env python3
"""How reliably a release delivers callbacks, counted from herder's own records and written into its release page.

Pure rules (callback_fact, wake_facts, offer_facts, summary, section, with_section) and a thin CLI. Described in
docs/release-channels.md.

    release_reliability.py unmeasured <ci-run-url>   -> the section of a release that has not run anywhere yet
    release_reliability.py show    [--repo R] ...    -> prints the sections it would write
    release_reliability.py publish [--repo R] ...    -> updates `dev`, the newest version and the newest trial build

Only counts, delays and error codes leave the machine: no session names, ids or message texts.
"""
import argparse
from collections import Counter
from datetime import datetime, timedelta, timezone
import json
import math
from pathlib import Path
import re
import sqlite3
import subprocess
import sys
import time
from typing import NamedTuple, Optional

sys.path.insert(0, str(Path(__file__).resolve().parent))
from release_channel import parse_version  # noqa: E402

DAY_MS = 24 * 60 * 60 * 1000
SETTLE_MS = 5 * 60 * 1000  # herder itself calls a callback late after five minutes
OFFER_MS = 15 * 60 * 1000  # how long a freed resource is kept, when the letter does not say until when
QUEUE_TOPIC, QUEUE, PROBE = "resources", "herder-queue", "lease-probe-"
START, END = "<!-- reliability:start -->", "<!-- reliability:end -->"
ROWS = [
    ("callback", "A child session finished, its parent was told"),
    ("message", "A message sent to a claude.ai session"),
    ("wake", "A mailbox letter woke its reader"),
    ("offer", "A shared resource became free, the next in line was told in time"),
    ("offer test", "The same in live tests of the queue"),
]
CI_TEXT = "Checked before the release: the full CI passed"
# claude.ai answered "no": the message surely did not arrive, although herder kept such rows as unsettled until 25.12.2026.
REFUSED = {
    "requires a trusted device": "claude.ai refused: trusted device required",
    "is archived and cannot accept": "claude.ai refused: session archived",
    "cloud_session_needs_trusted_device": "claude.ai refused: trusted device required",
    "cloud_session_archived": "claude.ai refused: session archived",
}
LOST = {"closed", "unsupported", "cloud_session_not_found",
        "cloud_session_archived", "cloud_session_needs_trusted_device"}


class Fact(NamedTuple):
    what: str
    at: int
    state: str
    seconds: Optional[float]
    attempts: int
    reason: Optional[str]


def error_code(text):
    """`cloud_send_failed: Error: ...` -> `cloud_send_failed`: the rest may name sessions."""
    match = re.match(r"[a-z][a-z0-9_]*(?= |:|$)", text or "")
    return match.group() if match else "other"


def refusal(text):
    return next((reason for phrase, reason in REFUSED.items() if phrase in (text or "")), None)


def callback_fact(record, now):
    """One row of the completion outbox as a Fact; None when it is not a callback or is still on its way."""
    log = record.get("attempt_log") or []
    created = record.get("created_at")
    if created is None and log:
        created = log[0]["started_at"]
    kind = (record["item"].get("payload") or {}).get("kind")
    if created is None or kind == "callback_delivery_failure":
        return None
    what = "message" if kind == "explicit_cloud_delivery" else "callback"
    attempts, outcome = record["attempts"], (record.get("receipt") or {}).get("outcome")
    error = log[-1].get("error") if log else None
    if record["finished"] and outcome not in LOST:
        ended = log[-1].get("finished_at") if log else None
        return Fact(what, created, "delivered", ended and (ended - created) / 1000, attempts, None)
    refused = refusal(error)
    if refused or record["finished"]:
        reason = refused or (error_code(error) if error else outcome)
        return Fact(what, created, "not delivered", None, attempts, reason)
    if now - created < SETTLE_MS:
        return None
    return Fact(what, created, "not confirmed", None, attempts, error_code(error) if error else "waiting")


def wake_facts(entries):
    """The wake lines of one mailbox topic. The delay counts from the newest letter the wake covers.
    A letter's number is its place among the letters of the file, never a stored one."""
    letters = [e.get("at") for e in entries if is_letter(e)]
    facts = []
    for entry in entries:
        if entry.get("type") != "wake" or not entry.get("atMs"):
            continue
        failed, number = entry.get("failed"), entry.get("upTo") or 0
        sent = parse_time(letters[number - 1]) if 0 < number <= len(letters) else None
        if failed:
            state, reason = "not confirmed" if failed == "outcome_unknown" else "not delivered", error_code(failed)
        elif entry.get("unconfirmed"):
            state, reason = "not confirmed", "no receipt"
        else:
            state, reason = "delivered", None
        seconds = max(0, entry["atMs"] - sent) / 1000 if sent is not None and state == "delivered" else None
        facts.append(Fact("wake", entry["atMs"], state, seconds, 1, reason))
    return facts


def is_letter(entry):
    return entry.get("type", "post") == "post" and "from" in entry and "text" in entry


def offer_end(text, at):
    """When the offer ends by its own words, `until 09:06 MSK 25.12` (`МСК` before 29.12.2026); that minute counts to its end."""
    said = re.search(r"until (\d\d):(\d\d) (?:MSK|МСК) (\d\d)\.(\d\d)", text)
    if not said:
        return at + OFFER_MS
    hour, minute, day_of, month = map(int, said.groups())
    moscow = timezone(timedelta(hours=3))
    year = datetime.fromtimestamp(at / 1000, moscow).year
    try:
        ends = [datetime(y, month, day_of, hour, minute, tzinfo=moscow).timestamp() for y in (year, year + 1)]
    except ValueError:
        return at + OFFER_MS
    return int(min(ends, key=lambda end: abs(end - at / 1000)) * 1000) + 60_000


def offer_outcome(at, end, wakes):
    """(state, seconds, reason) of an offer that stood from `at` to `end`, from the wakes that covered it."""
    sure = [w["atMs"] for w in wakes if not w.get("failed") and not w.get("unconfirmed")]
    if any(told < end for told in sure):
        return "delivered", max(0, min(sure) - at) / 1000, None
    if sure:
        return "not delivered", None, "after the offer had passed"
    if not wakes:
        return "not delivered", None, "no wake recorded"
    failed = wakes[-1].get("failed")
    if failed and failed != "outcome_unknown":
        return "not delivered", None, error_code(failed)
    return "not confirmed", None, "no receipt"


def offer_facts(entries, now):
    """Offers of the resource queue as Facts; one that still stands and has no answer yet is left out."""
    facts = []
    for number, letter in enumerate(filter(is_letter, entries), 1):
        named, at = re.match(r"Your turn: (\S+)", str(letter["text"])), parse_time(letter.get("at"))
        if letter["from"] != QUEUE or not named or at is None or not letter.get("to"):
            continue
        wakes = [w for w in entries if w.get("type") == "wake" and w.get("atMs") and w.get("from") == letter["to"][0]
                 and (number in w["given"] if w.get("given") else w["atMs"] >= at and (w.get("upTo") or 0) >= number)]
        end = offer_end(letter["text"], at)
        state, seconds, reason = offer_outcome(at, end, wakes)
        if state == "delivered" or now >= end:
            what = "offer test" if named.group(1).startswith(PROBE) else "offer"
            facts.append(Fact(what, at, state, seconds, 1, reason))
    return facts


def parse_time(text):
    """None for a date a person wrote by hand in their own way: only the delay is lost then."""
    try:
        return int(datetime.fromisoformat(re.sub(r"\.\d+", "", text).replace("Z", "+00:00")).timestamp() * 1000)
    except (TypeError, ValueError):
        return None


def quantile(values, share):
    ordered = sorted(values)
    return ordered[max(0, math.ceil(share * len(ordered)) - 1)] if ordered else None


def summary(facts, what, since, until):
    chosen = [f for f in facts if f.what == what and since <= f.at < until]
    delivered = [f for f in chosen if f.state == "delivered"]
    seconds = [f.seconds for f in delivered if f.seconds is not None]
    return {
        "total": len(chosen), "delivered": len(delivered), "first try": sum(f.attempts <= 1 for f in delivered),
        "p50": quantile(seconds, 0.5), "p95": quantile(seconds, 0.95),
        "states": Counter(f.state for f in chosen if f.state != "delivered").most_common(),
        "reasons": Counter(f.reason for f in chosen if f.reason).most_common(3),
    }


def percent(part, total):
    """Rounded down: one lost callback must never read as 100%."""
    return f"{math.floor(part * 1000 / total) / 10:g}%"


def delay(seconds):
    return f"{seconds:.0f} s" if seconds < 120 else f"{seconds / 60:.0f} min"


def cell(got):
    if not got["total"]:
        return "not measured yet"
    text = f"{got['delivered']} of {got['total']} ({percent(got['delivered'], got['total'])})"
    if got["p50"] is not None:
        text += f", half within {delay(got['p50'])}, 95% within {delay(got['p95'])}"
    if got["delivered"] > got["first try"]:
        text += f", {got['delivered'] - got['first try']} needed a retry"
    return "; ".join([text] + [f"{state} {count}" for state, count in got["states"]])


def day(ms):
    return datetime.fromtimestamp(ms / 1000, timezone.utc).strftime("%Y-%m-%d %H:%M UTC")


def wrap(text):
    return f"{START}\n{text}\n{END}"


def with_section(body, block):
    """The release text with its reliability section replaced, or added at the end."""
    head, start, rest = (body or "").partition(START)
    tail = rest.partition(END)[2] if start else ""
    return head.rstrip() + "\n\n" + block + (tail if tail.strip() else "") + "\n"


def without_stamp(body):
    return re.sub(r"Counted [^,]*,", "", body or "")


def unmeasured(ci_url):
    return wrap(f"## Reliability\n\n{CI_TEXT} ({ci_url}). Real runs: not measured yet.")


def ci_line(body):
    return next((line.partition(" Real runs:")[0] for line in (body or "").splitlines() if line.startswith(CI_TEXT)), "")


def section(facts, window, now, checked):
    """`window`: (when the build went live, how many builds ran since) or None."""
    if window is None:
        return None
    since, builds = window
    before = max(0, since - 7 * DAY_MS)
    lines = ["## Reliability", ""] + ([checked, ""] if checked else [])
    lines += [f"Real runs on the maintainer's server. Counted {day(now)}, live since {day(since)}, "
              f"builds since then: {builds}.", "",
              "| What | Since this release | 7 days before it |", "|---|---|---|"]
    reasons = []
    for what, title in ROWS:
        after, earlier = summary(facts, what, since, now), summary(facts, what, before, since)
        lines.append(f"| {title} | {cell(after)} | {cell(earlier)} |")
        reasons += [f"{title.lower()}: " + ", ".join(f"{r}: {n}" for r, n in after["reasons"])] if after["reasons"] else []
    if reasons:
        lines += ["", "Reasons since this release:"] + [f"- {reason}" for reason in reasons]
    lines += ["", "\"Not confirmed\" means herder has no receipt: the message may have arrived. "
              "Whether a parent got the same callback twice is not measured."]
    return wrap("\n".join(lines))


def rollout_window(rolled, sha, released):
    """`rolled`: (ms, sha) in order. The build itself, or the first one rolled out after it was published."""
    start = next((at for at, known in rolled if known == sha), None)
    if start is None:
        start = next((at for at, _ in rolled if at >= released), None)
    return None if start is None else (start, sum(at >= start for at, _ in rolled))


def targets(releases):
    """`dev`, the newest trial build and the newest version."""
    live = [r for r in releases if not r["draft"]]
    versions = [r for r in live if parse_version(r["tag_name"])]
    final = [r for r in versions if "-rc." not in r["tag_name"]]
    trial = [r for r in versions if "-rc." in r["tag_name"]]
    newest = [max(group, key=lambda r: parse_version(r["tag_name"])) for group in (trial, final) if group]
    return [r for r in live if r["tag_name"] == "dev"] + newest


def release_sha(release):
    named = re.fullmatch(r"dev ([0-9a-f]{40})", release["name"] or "")
    return named.group(1) if named else release["target_commitish"]


def published(release):
    """`dev` keeps the date of its first publication; the age of its files is the age of the build."""
    return max([parse_time(asset["created_at"]) for asset in release["assets"]], default=None) \
        or parse_time(release["published_at"])


def read_json(text):
    try:
        value = json.loads(text)
    except ValueError:
        return None
    return value if isinstance(value, dict) else None


def read_facts(db, topics, now):
    connection = sqlite3.connect(f"file:{db}?mode=ro", uri=True, timeout=10)
    try:
        rows = connection.execute("SELECT value_json FROM settings WHERE scope='completion-outbox-v1'").fetchall()
    finally:
        connection.close()
    facts = [callback_fact(record, now) for (text,) in rows if (record := read_json(text))]
    return [fact for fact in facts if fact] + topic_facts(topics, now)


def topic_facts(topics, now):
    facts = []
    for topic in sorted(topics.glob("*.jsonl")):
        with topic.open(errors="replace") as lines:
            entries = [entry for line in lines if (entry := read_json(line))]
        facts += offer_facts(entries, now) if topic.stem == QUEUE_TOPIC else wake_facts(entries)
    return facts


def read_rollouts(folder):
    return sorted((int(p.stat().st_mtime * 1000), p.name.split(".")[0]) for p in folder.glob("*.rust.json"))


def gh(*args, body=None):
    done = subprocess.run(["gh", "api", *args], input=body, capture_output=True, text=True, timeout=60)
    if done.returncode:
        raise SystemExit(f"gh api {args[0]}: {done.stderr.strip()}")
    return done.stdout


def update(args):
    facts, rolled = read_facts(args.db, args.topics, args.now), read_rollouts(args.rollouts)
    for release in targets(json.loads(gh(f"repos/{args.repo}/releases?per_page=100"))):
        tag, old = release["tag_name"], release["body"] or ""
        window = rollout_window(rolled, release_sha(release), published(release))
        block = section(facts, window, args.now, ci_line(old))
        if block is None:
            print(f"{tag}: not rolled out yet")
            continue
        new = with_section(old, block)
        if args.command == "show":
            print(f"{tag}:\n{block}\n")
        elif without_stamp(new) == without_stamp(old):
            print(f"{tag}: no new figures")
        else:
            gh(f"repos/{args.repo}/releases/{release['id']}", "-X", "PATCH", "--input", "-", body=json.dumps({"body": new}))
            print(f"{tag}: updated")


def main(argv):
    home = Path.home()
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("unmeasured").add_argument("ci_url")
    for name in ("show", "publish"):
        command = commands.add_parser(name)
        command.add_argument("--repo", default="megamen32/agent-herder")
        command.add_argument("--db", type=Path,
                             default=home / "herder-artifacts/installed-v1/herder-owner-home/authority/state.db")
        command.add_argument("--topics", type=Path, default=home / ".local/state/agent-herder/channels/topics")
        command.add_argument("--rollouts", type=Path, default=home / "agents-projects/.fleet-candidate/ci-receipts")
        command.add_argument("--now", type=int, default=int(time.time() * 1000))
    args = parser.parse_args(argv)
    if args.command == "unmeasured":
        print(unmeasured(args.ci_url))
    else:
        update(args)


if __name__ == "__main__":
    main(sys.argv[1:])
