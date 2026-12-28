#!/usr/bin/env python3
"""Compressed copy of every agent session, one .zst file per session.

    session_copy.py collect CORPUS [--ssh server-44 ...]   add new and changed sessions
    session_copy.py check CORPUS [--sample N]              unpack files and compare them with the index
    session_copy.py read CORPUS KEY                        print one session as JSON lines

Sources (OpenCode, ZCode, Codex, Claude Code) are only read. A session that
disappears at its source stays in the copy, and a session that shrinks there
keeps its longer version beside the new one. The same file runs on a remote
machine through ssh (`emit`), needs only Python 3.9 there and writes nothing.
The copy holds whatever the sessions hold, passwords included: keep CORPUS on
the owner's own disk (it is created with mode 0700).
"""
from __future__ import annotations

import argparse
import base64
import datetime as dt
import hashlib
import json
import os
import random
import re
import shlex
import sqlite3
import subprocess
import sys
from pathlib import Path

UUID = re.compile(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}")
# Not the content of a session: a public link's secret, and who holds it now.
SKIP_TABLES = {"session_share", "session_runtime_presence"}
META = ("title", "name", "directory", "cwd", "parent_id", "attached_thread_parent_id", "agent", "agent_role",
        "model", "git_branch", "git_origin_url", "time_created", "time_updated", "time_archived",
        "created_at_ms", "updated_at_ms", "tokens_used", "cost")


# ---- decisions, no I/O ----------------------------------------------------

def plain(value):
    return {"$base64": base64.b64encode(value).decode()} if isinstance(value, bytes) else value


def line(table: str, row: dict) -> bytes:
    body = {"table": table, "row": {k: plain(v) for k, v in row.items()}}
    return json.dumps(body, ensure_ascii=False, separators=(",", ":")).encode("utf-8", "surrogatepass") + b"\n"


def meta_of(row: dict) -> dict:
    return {k: row[k] for k in META if row.get(k) not in (None, "")}


def month_of(meta: dict, mtime: float) -> str:
    ms = meta.get("time_created") or meta.get("created_at_ms") or mtime * 1000
    if ms > 1e14:  # Codex wrote microseconds for some threads
        ms /= 1000
    return dt.datetime.fromtimestamp(ms / 1000, dt.timezone.utc).strftime("%Y-%m")


def file_name(session: str) -> str:
    """Safe file name; the hash keeps two different ids apart after cleaning."""
    clean = re.sub(r"[^A-Za-z0-9_.-]+", "_", session).strip("._")[-120:]
    return clean if clean == session else f"{clean}-{hashlib.sha256(session.encode()).hexdigest()[:8]}"


def session_of_rollout(path: str) -> str:
    found = UUID.findall(os.path.basename(path))
    return found[-1] if found else os.path.basename(path)


def shrank(old_raw, new_raw) -> bool:
    return bool(old_raw and new_raw and new_raw < old_raw * 0.9)


def newest(files):
    """One file per session: Codex may hold it both as .jsonl and .jsonl.zst."""
    best = {}
    for session, path, size, mtime in files:
        if session not in best or mtime > best[session][2]:
            best[session] = (path, size, mtime)
    return best


# ---- reading the sources --------------------------------------------------

def ways_to_open(has_log: bool) -> list:
    """Without a log nobody is writing, and Apple's SQLite opens such a WAL database only as unchanging."""
    return ["mode=ro"] if has_log else ["mode=ro", "mode=ro&immutable=1"]


def connect_ro(path: Path):
    ways = ways_to_open(Path(f"{path}-wal").exists())
    for way in ways:
        try:
            db = sqlite3.connect(f"file:{path}?{way}", uri=True, timeout=30)
            db.execute("SELECT 1 FROM sqlite_master").fetchone()
            return db
        except sqlite3.OperationalError:
            if way == ways[-1]:
                raise


def open_ro(path: Path):
    db = connect_ro(path)
    db.row_factory = sqlite3.Row
    db.text_factory = lambda b: b.decode("utf-8", "surrogateescape").encode("utf-8", "replace").decode()
    return db


def tables_with(db, column: str):
    names = [r[0] for r in db.execute("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name")]
    return [n for n in names if n not in SKIP_TABLES
            and column in [c[1] for c in db.execute(f'PRAGMA table_info("{n}")')]]


def from_database(path: Path, harness: str, column: str, heads: list, wanted, known):
    """Rows of every table that names the session. Each session is read in one
    short transaction: consistent, and the owner's log is not held for hours."""
    if not path.exists():
        return
    db = open_ro(path)
    present = {r[0] for r in db.execute("SELECT name FROM sqlite_master WHERE type='table'")}
    heads = [h for h in heads if h in present]
    tables = tables_with(db, column)
    counts: dict = {}
    for table in tables:
        for session, n in db.execute(f'SELECT "{column}", count(*) FROM "{table}" GROUP BY 1'):
            if session:
                counts.setdefault(session, []).append(f"{table}={n}")
    updated: dict = {}
    for head in heads:
        for session, when in db.execute(f'SELECT id, time_updated FROM "{head}"'):
            updated.setdefault(session, []).append(f"{head}@{when}")
    for session in sorted(set(counts) | set(updated)):
        if wanted and not wanted(session):
            continue
        mark = ",".join(updated.get(session, []) + counts.get(session, []))
        if known.get(f"{harness}/{session}") == mark:
            continue
        db.execute("BEGIN")
        lines, meta = [], {}
        for head in heads:
            for row in db.execute(f'SELECT * FROM "{head}" WHERE id=?', (session,)):
                meta.update(meta_of(dict(row)))
                lines.append(line(head, dict(row)))
        for table in tables:
            for row in db.execute(f'SELECT * FROM "{table}" WHERE "{column}"=? ORDER BY rowid', (session,)):
                lines.append(line(table, dict(row)))
        db.execute("COMMIT")
        yield {"harness": harness, "session": session, "mark": mark, "meta": meta, "packed": False,
               "mtime": path.stat().st_mtime}, b"".join(lines), None
    db.close()


def jsonl_files(root: Path):
    for folder, _, names in os.walk(root, followlinks=True):
        for name in names:
            if name.endswith((".jsonl", ".jsonl.zst")):
                path = Path(folder, name)
                try:
                    stat = path.stat()
                except OSError:
                    continue  # a link to a file that is gone
                yield path, stat


def from_files(files, harness: str, metas, known):
    for session, (path, size, mtime) in sorted(newest(files).items()):
        mark = f"{size}:{mtime}"
        if known.get(f"{harness}/{session}") == mark:
            continue
        try:
            body = path.read_bytes()
        except OSError as error:
            print(f"unread {path}: {error}", file=sys.stderr)
            continue
        yield {"harness": harness, "session": session, "mark": mark, "meta": metas.get(session, {}),
               "packed": path.name.endswith(".zst"), "mtime": mtime / 1e9}, body, path


def codex_threads(home: Path) -> dict:
    path = home / ".codex/state_5.sqlite"
    if not path.exists():
        return {}
    db = open_ro(path)
    found = {r["id"]: meta_of(dict(r)) for r in db.execute("SELECT * FROM threads")}
    db.close()
    return found


def sessions(home: Path, known: dict):
    """Every new or changed session under this home: (header, bytes, local file or None)."""
    yield from from_database(home / ".local/share/opencode/opencode.db", "opencode", "session_id",
                             ["session", "session_v2"], None, known)
    yield from from_database(home / ".zcode/cli/db/db.sqlite", "zcode", "session_id", ["session"], None, known)
    metas = codex_threads(home)
    rollouts = [(session_of_rollout(p.name), p, s.st_size, s.st_mtime_ns)
                for d in ("sessions", "archived_sessions") for p, s in jsonl_files(home / ".codex" / d)]
    have = {r[0] for r in rollouts}
    yield from from_files(rollouts, "codex", metas, known)
    # Codex keeps its own history of threads whose rollout file is gone.
    for header, body, path in from_database(home / ".codex/thread_history_1.sqlite", "codex-history", "thread_id",
                                            [], lambda s: s not in have, known):
        yield {**header, "meta": metas.get(header["session"], {})}, body, path
    claude, seen = [], set()
    for root in sorted(home.glob(".claude*/projects")):
        if root.resolve() not in seen:
            seen.add(root.resolve())
            claude += [(str(p.relative_to(home)), p, s.st_size, s.st_mtime_ns) for p, s in jsonl_files(root)]
    yield from from_files(claude, "claude", {}, known)


# ---- the copy ---------------------------------------------------------------

def open_corpus(root: Path):
    root.mkdir(mode=0o700, parents=True, exist_ok=True)
    os.chmod(root, 0o700)
    db = sqlite3.connect(root / "index.sqlite", timeout=60)
    os.chmod(root / "index.sqlite", 0o600)
    db.execute("""CREATE TABLE IF NOT EXISTS sessions (
        key TEXT PRIMARY KEY, host TEXT, harness TEXT, session TEXT, mark TEXT, path TEXT,
        stored_sha TEXT, stored_bytes INTEGER, raw_bytes INTEGER, meta TEXT, copied_at TEXT)""")
    return db


def zstd(*args, data: bytes) -> bytes:
    return subprocess.run(["zstd", "-q", "-c", *args], input=data, stdout=subprocess.PIPE, check=True).stdout


def store(root: Path, db, host: str, header: dict, body: bytes, source, now: dt.datetime) -> int:
    harness, session = header["harness"], header["session"]
    key = f"{host}/{harness}/{session}"
    old = db.execute("SELECT path, raw_bytes FROM sessions WHERE key=?", (key,)).fetchone()
    relative = old[0] if old else \
        f"{host}/{harness}/{month_of(header['meta'], header['mtime'])}/{file_name(session)}.jsonl.zst"
    target = root / relative
    target.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    raw = None if header["packed"] else len(body)
    if old and shrank(old[1], raw) and target.exists():
        target.rename(target.with_name(f"{target.name}.longer-{now:%Y%m%dT%H%M%S}"))
    packed = body if header["packed"] else zstd("-10", data=body)
    stage = target.with_name(target.name + ".part")
    stage.unlink(missing_ok=True)
    try:
        # The offloaded Codex archive lives on the same disk: a link costs no space.
        if not (header["packed"] and source):
            raise OSError
        os.link(Path(source).resolve(), stage)
    except OSError:
        stage.write_bytes(packed)
        os.chmod(stage, 0o600)
    os.replace(stage, target)
    db.execute("INSERT OR REPLACE INTO sessions VALUES (?,?,?,?,?,?,?,?,?,?,?)",
               (key, host, harness, session, header["mark"], relative, hashlib.sha256(packed).hexdigest(),
                len(packed), raw, json.dumps(header["meta"], ensure_ascii=False), now.isoformat(timespec="seconds")))
    return len(packed)


def known_of(db, host: str) -> dict:
    return {f"{h}/{s}": m for h, s, m in db.execute("SELECT harness, session, mark FROM sessions WHERE host=?", (host,))}


def emit(home: Path, known: dict, out):
    for header, body, _ in sessions(home, known):
        out.write(json.dumps({**header, "bytes": len(body)}).encode() + b"\n" + body)
    out.write(b'{"end":true}\n')
    out.flush()


def frames(stream):
    """What emit wrote. A cut connection is an error, not the end of the list."""
    while True:
        header = json.loads(stream.readline() or b"null")
        if header is None:
            raise EOFError("connection ended before the last session")
        if header.get("end"):
            return
        size = header.pop("bytes")
        body = stream.read(size)
        if len(body) != size:
            raise EOFError("connection ended inside a session")
        yield header, body, None


class Unreachable(Exception):
    """Not an error: the next run asks again."""


def over_ssh(host: str, known: dict):
    code = Path(__file__).read_text(encoding="utf-8")
    command = f"nice -n 15 python3 -I -c {shlex.quote(code)} emit"
    process = subprocess.Popen(["ssh", "-C", "-o", "BatchMode=yes", "-o", "ConnectTimeout=15",
                                "-o", "ServerAliveInterval=30", host, command],
                               stdin=subprocess.PIPE, stdout=subprocess.PIPE)
    try:
        process.stdin.write(json.dumps(known).encode())
        process.stdin.close()
        yield from frames(process.stdout)
    except (EOFError, BrokenPipeError):
        if process.wait() == 255:  # ssh itself failed: a laptop is asleep or away
            raise Unreachable(host) from None
        raise
    finally:
        process.kill()
        process.wait()


def collect(root: Path, home: Path, host: str, remotes: list) -> dict:
    db = open_corpus(root)
    report = {}
    sources = [(host, lambda known: sessions(home, known))]
    sources += [(r, lambda known, r=r: over_ssh(r, known)) for r in remotes]
    for name, read in sources:
        done = {"copied": 0, "bytes": 0}
        try:
            for header, body, source in read(known_of(db, name)):
                done["bytes"] += store(root, db, name, header, body, source, dt.datetime.now(dt.timezone.utc))
                done["copied"] += 1
                if done["copied"] % 200 == 0:  # each commit waits for a busy disk
                    db.commit()
        except Unreachable:
            done["unreachable"] = True
        except (OSError, EOFError, ValueError, sqlite3.Error, subprocess.SubprocessError) as error:
            done["error"] = f"{type(error).__name__}: {error}"  # another machine still gets its turn
        db.commit()
        report[name] = done
        print(json.dumps({name: done}, ensure_ascii=False), flush=True)
    return report


def check(root: Path, sample) -> dict:
    db = open_corpus(root)
    rows = db.execute("SELECT key, path, stored_sha, raw_bytes FROM sessions").fetchall()
    if sample and sample < len(rows):
        rows = random.sample(rows, sample)
    bad = []
    for key, path, sha, raw in rows:
        try:
            packed = (root / path).read_bytes()
            text = zstd("-d", data=packed)
            for item in text.splitlines():
                json.loads(item)
            if hashlib.sha256(packed).hexdigest() != sha or (raw is not None and len(text) != raw):
                bad.append([key, "differs from the index"])
        except (OSError, ValueError, subprocess.SubprocessError) as error:
            bad.append([key, f"{type(error).__name__}: {str(error)[:120]}"])
    return {"checked": len(rows), "bad": bad}


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("action", choices=["collect", "emit", "check", "read"])
    parser.add_argument("corpus", nargs="?", type=Path)
    parser.add_argument("key", nargs="?")
    parser.add_argument("--home", type=Path, default=Path.home())
    parser.add_argument("--host", default=os.uname().nodename)
    parser.add_argument("--ssh", nargs="*", default=[])
    parser.add_argument("--sample", type=int)
    args = parser.parse_args(argv)
    if args.action == "emit":
        emit(args.home, json.loads(sys.stdin.buffer.read() or b"{}"), sys.stdout.buffer)
        return 0
    if args.corpus is None or (args.action == "read" and not args.key):
        parser.error("CORPUS (and KEY for read) is required")
    os.umask(0o077)
    if args.action == "collect":
        return 1 if any("error" in r for r in collect(args.corpus, args.home, args.host, args.ssh).values()) else 0
    if args.action == "check":
        result = check(args.corpus, args.sample)
        print(json.dumps(result, ensure_ascii=False))
        return 1 if result["bad"] else 0
    row = open_corpus(args.corpus).execute("SELECT path FROM sessions WHERE key=?", (args.key,)).fetchone()
    if row is None:
        parser.error(f"no session {args.key}")
    sys.stdout.buffer.write(zstd("-d", data=(args.corpus / row[0]).read_bytes()))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
