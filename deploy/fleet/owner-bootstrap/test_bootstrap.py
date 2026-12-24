#!/usr/bin/env python3
"""Exercise the built CLI in private disposable homes; never use a live home."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import sqlite3
import stat
import subprocess
import tempfile
import importlib.util


def snapshot(root):
    return {
        str(path.relative_to(root)): (
            hashlib.sha256(path.read_bytes()).hexdigest(),
            path.stat().st_ino,
            path.stat().st_mtime_ns,
            stat.S_IMODE(path.stat().st_mode),
        )
        for path in root.rglob("*") if path.is_file()
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--temp-parent", type=Path,
                        default=Path.home())
    parser.add_argument("--migration-binary", type=Path,
                        help="Also exercise explicit v4 to v5 upgrade in a private fixture")
    args = parser.parse_args()
    binary = args.binary.resolve(strict=True)
    migration_binary = (args.migration_binary.resolve(strict=True)
                        if args.migration_binary else None)
    args.temp_parent.mkdir(mode=0o700, exist_ok=True)

    def run(home):
        return subprocess.run([str(binary), str(home)], capture_output=True,
                              text=True, timeout=20)

    def private_home(parent):
        parent.mkdir(mode=0o700, parents=True, exist_ok=True)
        home = parent / "herder-owner-home"
        home.mkdir(mode=0o700)
        return home

    def refused_untouched(home):
        before = snapshot(home)
        result = run(home)
        assert result.returncode != 0, result.stdout
        assert not result.stdout.strip(), result.stdout
        assert snapshot(home) == before, "refusal changed existing files"
        return result

    with tempfile.TemporaryDirectory(prefix="owner-bootstrap-test-", dir=args.temp_parent.resolve()) as temporary:
        root = Path(temporary)
        home = private_home(root / "fresh")
        result = run(home)
        assert result.returncode == 0, result.stderr
        seed = json.loads(result.stdout)
        assert set(seed) == {"database", "gate", "generation", "profile_seed"}
        authority = home / "authority"
        assert seed["database"] == str(authority / "state.db")
        assert seed["gate"] == str(authority / "gate")
        assert seed["profile_seed"] == str(authority / "seed.json")
        assert json.loads(Path(seed["profile_seed"]).read_text()) == seed
        spec = importlib.util.spec_from_file_location("candidate", Path(__file__).parents[1] / "process-leases-candidate.py")
        candidate = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(candidate)
        pin = {"path": seed["profile_seed"], "sha256": candidate.digest(Path(seed["profile_seed"]))}
        selected, identity = candidate.registration_authority(pin, root / "unrelated-bundle")
        assert selected == {key: seed[key] for key in ("database", "gate", "generation")}
        assert identity["database_inode"] == Path(seed["database"]).stat().st_ino
        assert identity["gate_inode"] == Path(seed["gate"]).stat().st_ino
        assert stat.S_IMODE(authority.stat().st_mode) == 0o700
        assert all(stat.S_IMODE(p.stat().st_mode) == 0o600
                   for p in authority.iterdir() if p.is_file())
        with sqlite3.connect(Path(seed["database"]).as_uri() + "?mode=ro", uri=True) as db:
            assert db.execute("PRAGMA user_version").fetchone() == (5,)
            assert db.execute("PRAGMA integrity_check").fetchone() == ("ok",)
            assert db.execute("SELECT generation FROM humanstop_authority").fetchall() == [(seed["generation"],)]
            assert db.execute("SELECT count(*) FROM session_search_fts").fetchone() == (0,)
            assert db.execute("SELECT count(*) FROM session_search_state").fetchone() == (0,)
            assert db.execute("SELECT count(*) FROM session_search_messages").fetchone() == (0,)
            assert db.execute("SELECT count(*) FROM session_search_trigrams").fetchone() == (0,)
        refused_untouched(home)

        existing = private_home(root / "existing")
        (existing / "authority").mkdir(mode=0o700)
        (existing / "authority" / "keep").write_bytes(b"existing authority must survive\x00\xff")
        refused_untouched(existing)

        target = private_home(root / "symlink-target")
        link_parent = root / "symlink"
        link_parent.mkdir(mode=0o700)
        link = link_parent / "herder-owner-home"
        link.symlink_to(target, target_is_directory=True)
        refused_untouched(link)
        assert not (target / "authority").exists()

        unsafe = private_home(root / "permissions")
        unsafe.chmod(0o755)
        refused_untouched(unsafe)
        assert not (unsafe / "authority").exists()

        writable = private_home(root / "writable-ancestor")
        writable.parent.chmod(0o770)
        refused_untouched(writable)
        assert not (writable / "authority").exists()

        ancestor_target = root / "ancestor-target"
        ancestor_home = private_home(ancestor_target)
        alias = root / "ancestor-alias"
        alias.symlink_to(ancestor_target, target_is_directory=True)
        refused_untouched(alias / "herder-owner-home")
        assert not (ancestor_home / "authority").exists()

        wrong = root / "wrong-name"
        wrong.mkdir(mode=0o700)
        refused_untouched(wrong)
        relative = Path(os.path.relpath(home, Path.cwd()))
        refused_untouched(relative)
        assert run(root / "missing" / "herder-owner-home").returncode != 0
        if migration_binary:
            migration_home = private_home(root / "v4-upgrade")
            verify_search_upgrade(migration_binary, migration_home, migration_home)
            # Production stores sit behind a symlinked parent directory.
            linked_home = private_home(root / "v4-upgrade-linked")
            (root / "link").symlink_to(linked_home.parent)
            verify_search_upgrade(migration_binary, linked_home, root / "link" / linked_home.name)
    print(json.dumps({"result": "PASS", "schema_version": 5,
                      "checks": ["fresh-v5-and-authority", "duplicate-byte-inode-mtime-preservation",
                                 "existing-authority-preserved", "symlink-root-refused",
                                 "nonprivate-root-refused", "writable-ancestor-refused",
                                 "symlink-ancestor-refused", "wrong-name-refused",
                                 "relative-path-refused", "missing-root-refused"],
                      "migration_checks": (["v4-to-v5-preserves-legacy-search",
                                            "v5-repeat-byte-inode-mtime-preservation",
                                            "wrong-generation-refused"]
                                           if migration_binary else []),
                      "binary": str(binary),
                      "sha256": hashlib.sha256(binary.read_bytes()).hexdigest()}))


def verify_search_upgrade(binary, home, named_home):
    """Provision exact v4 SQL under a private home, then use the real CLI."""
    authority = home / "authority"
    authority.mkdir(mode=0o700)
    gate = authority / "gate"
    database = authority / "state.db"
    profile_path = authority / "profile.json"
    for path in (gate, database, profile_path):
        fd = os.open(path, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600)
        os.close(fd)
    source = Path(__file__).resolve().parents[3] / "crates" / "herder" / "src" / "store"
    generation = "isolated-search-migration-fixture"
    address = json.dumps({"instance": {"node": "fixture", "instance_id": "fixture"},
                          "native_session_id": "fixture"}, separators=(",", ":"))
    with sqlite3.connect(database) as db:
        db.create_function("herder_writer_version", 0, lambda: 1)
        db.executescript((source / "schema.sql").read_text())
        db.executescript((source / "migration_v1_v2.sql").read_text())
        db.create_function("herder_writer_version", 0, lambda: 2)
        db.executescript((source / "migration_v2_v3.sql").read_text())
        db.create_function("herder_writer_version", 0, lambda: 3)
        db.execute("""INSERT INTO humanstop_authority
            (singleton,generation,gate_device,gate_inode,database_device,database_inode,created_at)
            VALUES(1,?,?,?,?,?,?)""", (generation, gate.stat().st_dev, gate.stat().st_ino,
                                    database.stat().st_dev, database.stat().st_ino, "fixture"))
        db.commit()
        db.executescript((source / "migration_v3_v4.sql").read_text())
        db.create_function("herder_writer_version", 0, lambda: 4)
        db.execute("INSERT INTO session_search_fts(session_ref,content) VALUES(?,?)",
                   (address, "legacy_search_marker русский English"))
        db.execute("INSERT INTO session_search_state(session_ref,snapshot_id,content_truncated) VALUES(?,?,0)",
                   (address, "fixture-snapshot"))
        db.commit()
        assert db.execute("PRAGMA user_version").fetchone() == (4,)
    named = named_home / "authority"
    profile = {"database": str(named / "state.db"), "gate": str(named / "gate"), "generation": generation}
    profile_path.write_text(json.dumps(profile))

    def migrate():
        return subprocess.run([str(binary), "upgrade-search", "--trusted-owner-profile",
                               str(profile_path)], capture_output=True, text=True, timeout=20)

    first = migrate()
    assert first.returncode == 0, first.stderr
    assert json.loads(first.stdout) == {"schema_version": 5, "previous_version": 4, "changed": True}
    with sqlite3.connect(database.as_uri() + "?mode=ro", uri=True) as db:
        assert db.execute("PRAGMA user_version").fetchone() == (5,)
        assert db.execute("PRAGMA integrity_check").fetchone() == ("ok",)
        assert db.execute("SELECT message_no, role, content, finished_at, timestamp_ms, is_final FROM session_search_messages").fetchall() == [
            (0, "legacy", "legacy_search_marker русский English", None, None, 0)]
        for table in ("session_search_fts", "session_search_trigrams"):
            assert db.execute(f"SELECT count(*) FROM {table} WHERE {table} MATCH ?",
                              ('"legacy_search_marker"',)).fetchone() == (1,)
    before = snapshot(home)
    second = migrate()
    assert second.returncode == 0, second.stderr
    assert json.loads(second.stdout) == {"schema_version": 5, "previous_version": 5, "changed": False}
    assert snapshot(home) == before, "repeated migration changed v5 authority"
    profile["generation"] = "wrong-generation"
    profile_path.write_text(json.dumps(profile))
    before = snapshot(home)
    refused = migrate()
    assert refused.returncode != 0 and not refused.stdout.strip(), refused.stdout
    report = json.loads(refused.stderr)
    assert report["error"] == "authority_unavailable" and report["detail"], report
    assert snapshot(home) == before, "wrong-generation refusal changed authority"


if __name__ == "__main__":
    main()
