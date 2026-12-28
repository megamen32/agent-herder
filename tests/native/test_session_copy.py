import io
import json
import os
import sqlite3
import sys
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts/session_copy"))
import session_copy as sc  # noqa: E402

ID = "019a0000-1111-7222-8333-444455556666"
GONE = "019a0000-1111-7222-8333-777777777777"


def opencode(home, texts):
    path = home / ".local/share/opencode/opencode.db"
    path.parent.mkdir(parents=True, exist_ok=True)
    path.unlink(missing_ok=True)
    db = sqlite3.connect(path)
    db.executescript("""CREATE TABLE session_v2 (id TEXT, title TEXT, time_created INT, time_updated INT);
        CREATE TABLE session_message (id TEXT, session_id TEXT, data TEXT);
        CREATE TABLE session_share (session_id TEXT, secret TEXT);
        INSERT INTO session_v2 VALUES ('ses_1','Fix it',1790000000000,1);
        INSERT INTO session_share VALUES ('ses_1','share-secret')""")
    db.executemany("INSERT INTO session_message VALUES (?,'ses_1',?)", [(str(i), t) for i, t in enumerate(texts)])
    db.commit()
    db.close()


def codex(home):
    folder = home / ".codex/sessions"
    folder.mkdir(parents=True)
    (folder / f"rollout-2026-12-01-{ID}.jsonl").write_text('{"type":"session_meta"}\n')
    db = sqlite3.connect(home / ".codex/thread_history_1.sqlite")
    db.execute("CREATE TABLE thread_items (thread_id TEXT, item_json TEXT)")
    db.executemany("INSERT INTO thread_items VALUES (?,?)", [(ID, "{}"), (GONE, '{"kept":1}')])
    db.commit()


def run(tmp_path, capsys, *more):
    corpus = tmp_path / "corpus"
    code = sc.main(["collect", str(corpus), "--home", str(tmp_path / "home"), "--host", "h", *more])
    return corpus, code, json.loads(capsys.readouterr().out.splitlines()[0])["h"]


def read(corpus, key, capfdbinary):
    sc.main(["read", str(corpus), key])
    sys.stdout.flush()
    return capfdbinary.readouterr().out


def test_copies_reads_back_and_repeats_nothing(tmp_path, capsys):
    home = tmp_path / "home"
    opencode(home, ["привет", "two"])
    codex(home)
    claude = home / ".claude/projects/p"
    claude.mkdir(parents=True)
    (claude / "a.jsonl").write_text('{"x":1}\n')
    corpus, code, first = run(tmp_path, capsys)
    assert (code, first["copied"]) == (0, 4)
    assert os.stat(corpus).st_mode & 0o777 == 0o700
    assert sc.check(corpus, None) == {"checked": 4, "bad": []}
    keys = {r[0] for r in sc.open_corpus(corpus).execute("SELECT key FROM sessions")}
    assert keys == {"h/opencode/ses_1", f"h/codex/{ID}", f"h/codex-history/{GONE}", "h/claude/.claude/projects/p/a.jsonl"}
    assert run(tmp_path, capsys)[2]["copied"] == 0


def test_read_returns_messages_but_not_the_share_secret(tmp_path, capfdbinary):
    opencode(tmp_path / "home", ["привет"])
    corpus = tmp_path / "corpus"
    sc.collect(corpus, tmp_path / "home", "h", [])
    capfdbinary.readouterr()
    out = read(corpus, "h/opencode/ses_1", capfdbinary)
    assert "привет".encode() in out and b"share-secret" not in out


def test_deleted_and_shrunk_sessions_stay_in_the_copy(tmp_path, capsys):
    home = tmp_path / "home"
    opencode(home, ["long " * 200] * 5)
    corpus, _, _ = run(tmp_path, capsys)
    opencode(home, ["short"])
    assert run(tmp_path, capsys)[2]["copied"] == 1
    assert len(list(corpus.rglob("*.longer-*"))) == 1
    (home / ".local/share/opencode/opencode.db").unlink()
    assert run(tmp_path, capsys)[2]["copied"] == 0
    assert sc.check(corpus, None)["checked"] == 1


def test_check_reports_a_damaged_file(tmp_path, capsys):
    opencode(tmp_path / "home", ["a"])
    corpus, _, _ = run(tmp_path, capsys)
    next(corpus.rglob("*.zst")).write_bytes(b"broken")
    assert len(sc.check(corpus, None)["bad"]) == 1


def test_remote_stream_round_trip_and_cut(tmp_path):
    home = tmp_path / "home"
    opencode(home, ["a"])
    out = io.BytesIO()
    sc.emit(home, {}, out)
    assert [h["session"] for h, _, _ in sc.frames(io.BytesIO(out.getvalue()))] == ["ses_1"]
    with pytest.raises(EOFError):
        list(sc.frames(io.BytesIO(out.getvalue()[:-13])))


@pytest.mark.parametrize("code,word", [(255, "unreachable"), (1, "error")])
def test_a_sleeping_laptop_is_not_an_error_and_a_broken_run_is(tmp_path, monkeypatch, code, word):
    fake = tmp_path / "bin/ssh"
    fake.parent.mkdir()
    fake.write_text(f"#!/bin/sh\ncat >/dev/null\nexit {code}\n")
    fake.chmod(0o755)
    monkeypatch.setenv("PATH", f"{fake.parent}:{os.environ['PATH']}")
    report = sc.collect(tmp_path / "corpus", tmp_path / "home", "h", ["laptop"])
    assert word in report["laptop"] and "error" not in report["h"]


@pytest.mark.parametrize("old,new,expected", [(100, 50, True), (100, 95, False), (None, 5, False), (100, None, False)])
def test_shrank(old, new, expected):
    assert sc.shrank(old, new) is expected


def test_names_and_months():
    assert sc.file_name("ses_1") == "ses_1"
    assert sc.file_name("a/b") != sc.file_name("a_b")
    assert sc.session_of_rollout(f"rollout-2026-12-01-{ID}.jsonl.zst") == ID
    assert sc.month_of({"time_created": 1790000000000}, 0) == "2026-09"
    # Codex wrote microseconds into this column for some threads.
    assert sc.month_of({"created_at_ms": 1780503224000000}, 0) == "2026-06"


def test_a_database_nobody_has_open_is_read_on_a_mac(tmp_path, monkeypatch):
    """Apple's SQLite refuses a read-only WAL database whose -wal and -shm files are gone."""
    path = tmp_path / "a.db"
    db = sqlite3.connect(path)
    db.executescript("PRAGMA journal_mode=wal; CREATE TABLE t (a); INSERT INTO t VALUES (7);")
    db.close()
    real = sqlite3.connect

    def apple(name, **options):
        if "immutable" not in name and not Path(f"{path}-wal").exists():
            name = f"file:{tmp_path}/missing.db?mode=ro"
        return real(name, **options)

    monkeypatch.setattr(sc.sqlite3, "connect", apple)
    assert sc.open_ro(path).execute("SELECT a FROM t").fetchone()["a"] == 7


@pytest.mark.parametrize("wal,expected", [(True, ["mode=ro"]), (False, ["mode=ro", "mode=ro&immutable=1"])])
def test_only_a_database_without_a_log_is_read_as_unchanging(wal, expected):
    assert sc.ways_to_open(wal) == expected
