"""Disposable v5 authority schema fixture; never opens an installed store."""
import pathlib
import sqlite3
import unittest

STORE = pathlib.Path(__file__).resolve().parents[2] / "crates/herder/src/store"
V6 = STORE / "migration_v5_v6_authority_identity.sql"

def fixture(with_unix=True):
    db = sqlite3.connect(":memory:")
    version = [1]
    db.create_function("herder_writer_version", 0, lambda: version[0])
    db.execute("PRAGMA foreign_keys=ON")
    db.executescript((STORE / "schema.sql").read_text())
    for version_from, version_to in ((1,2),(2,3),(3,4),(4,5)):
        version[0] = version_from
        db.executescript((STORE / f"migration_v{version_from}_v{version_to}.sql").read_text())
    version[0] = 5
    if with_unix:
        db.execute("INSERT INTO humanstop_authority VALUES(1,'old',2,3,4,5,'then')")
        db.execute("INSERT INTO session_bindings VALUES('session','node','instance','native')")
        db.execute("INSERT INTO humanstop_scopes VALUES('session','global')")
        db.execute("INSERT INTO humanstop_scopes VALUES('session','session:session')")
        db.execute("INSERT INTO humanstop_sessions VALUES('session','old','scope','then')")
    db.commit()
    return db, version

def migrate(db):
    db.execute("PRAGMA foreign_keys=OFF")
    try:
        # Candidate requires one exclusive transaction, with FK check before commit.
        db.executescript("BEGIN EXCLUSIVE;\n" + V6.read_text() + "\nCOMMIT;")
    except Exception:
        db.rollback()
        raise
    finally:
        db.execute("PRAGMA foreign_keys=ON")

class AuthorityIdentity(unittest.TestCase):
    def test_existing_unix_and_fk_are_preserved(self):
        db, version = fixture()
        migrate(db)
        self.assertEqual(db.execute("PRAGMA user_version").fetchone(), (6,))
        self.assertEqual(db.execute("SELECT generation,gate_device,gate_inode,database_device,database_inode,created_at,identity_kind FROM humanstop_authority").fetchone(), ("old",2,3,4,5,"then","unix"))
        self.assertEqual(db.execute("SELECT authority_generation,scope_generation FROM humanstop_sessions").fetchall(), [("old","scope")])
        self.assertEqual(db.execute("PRAGMA foreign_key_check").fetchall(), [])
        # Existing v5 connections must be rejected after the version bump.
        with self.assertRaises(sqlite3.IntegrityError):
            db.execute("INSERT INTO tasks(task_id,principal,status,created_at,updated_at) VALUES('stale','p','status','now','now')")
        version[0] = 6
        with self.assertRaises(sqlite3.IntegrityError):
            db.execute("INSERT OR REPLACE INTO humanstop_authority(singleton,generation,identity_kind,gate_device,gate_inode,database_device,database_inode,created_at) VALUES(1,'new','unix',2,3,4,5,'now')")
    def test_windows_exact_unsigned_volume_full_id_no_unix_alias(self):
        db, version = fixture(False)
        migrate(db)
        version[0] = 6
        volume = bytes.fromhex("ffffffffffffffff")
        high_a = bytes.fromhex("80000000000000000000000000000001")
        high_b = bytes.fromhex("81000000000000000000000000000001")
        insert = "INSERT INTO humanstop_authority(singleton,generation,identity_kind,gate_volume,gate_file_id,database_volume,database_file_id,created_at) VALUES(1,'new','windows',?,?,?,?,'now')"
        with self.assertRaises(sqlite3.IntegrityError):
            db.execute(insert, (volume,high_a[8:],volume,high_b))
        db.execute(insert, (volume,high_a,volume,high_b))
        self.assertEqual(db.execute("SELECT gate_volume,gate_file_id,database_volume,database_file_id,gate_device,gate_inode FROM humanstop_authority").fetchone(),(volume,high_a,volume,high_b,None,None))
        self.assertEqual(db.execute("SELECT COUNT(*) FROM humanstop_authority WHERE gate_file_id=?", (high_b,)).fetchone(), (0,))
        with self.assertRaises(sqlite3.IntegrityError):
            db.execute("UPDATE humanstop_authority SET gate_file_id=?", (high_b,))
    def test_legacy_migration_lineage_and_snapshot_predicates(self):
        # Actual deployed v5 rows and unchanged native SQL predicates. Rust
        # integration tests separately exercise the common typed binding.
        db, version = fixture()
        codec = (STORE / "authority_identity.rs").read_text()
        # Assert the real deployed queries remain exact and test each against
        # both matching and mismatched native identity inputs.
        files = "SELECT EXISTS(SELECT 1 FROM humanstop_authority WHERE singleton=1 AND gate_device=?1 AND gate_inode=?2 AND database_device=?3 AND database_inode=?4)"
        lineage = "SELECT generation FROM humanstop_authority WHERE singleton=1 AND gate_device=?1 AND gate_inode=?2 AND (SELECT user_version FROM pragma_user_version) IN (3,4,5) AND herder_writer_version()=(SELECT user_version FROM pragma_user_version)"
        snapshot = "SELECT generation,gate_device,gate_inode,database_device,database_inode FROM humanstop_authority WHERE singleton=1"
        for query in (files,lineage,snapshot):
            self.assertIn(query, codec)
        self.assertEqual(db.execute(files,(2,3,4,5)).fetchone(),(1,))
        for mismatch in ((9,3,4,5),(2,9,4,5),(2,3,9,5),(2,3,4,9)):
            self.assertEqual(db.execute(files,mismatch).fetchone(),(0,))
        self.assertEqual(db.execute(snapshot).fetchone(),("old",2,3,4,5))
        self.assertEqual(db.execute(lineage,(2,3)).fetchone(),("old",))
        self.assertIsNone(db.execute(lineage,(2,4)).fetchone())
        version[0] = 4
        self.assertIsNone(db.execute(lineage,(2,3)).fetchone())
        version[0] = 5
        self.assertEqual(db.execute("PRAGMA user_version").fetchone(),(5,))
    def test_v6_canonical_reference_and_exact_readback(self):
        # Same shipped migration creates both reference and fixture; compare
        # complete object definitions, and execute the exact candidate SELECT.
        db, version = fixture()
        reference, _ = fixture(False)
        migrate(db)
        migrate(reference)
        def schema(connection):
            return connection.execute("SELECT type,name,sql FROM sqlite_schema WHERE type IN ('table','index','trigger','view') AND name NOT LIKE 'sqlite_%' ORDER BY type,name").fetchall()
        self.assertEqual(schema(db), schema(reference))
        candidate = (STORE / "authority_identity_candidate.rs").read_text()
        read = "SELECT generation,identity_kind,gate_device,gate_inode,gate_volume,gate_file_id,database_device,database_inode,database_volume,database_file_id FROM humanstop_authority WHERE singleton=1"
        self.assertIn(read, candidate)
        self.assertEqual(db.execute(read).fetchone(), ("old","unix",2,3,None,None,4,5,None,None))
        windows, v = fixture(False)
        migrate(windows)
        v[0] = 6
        volume = bytes.fromhex("ffffffffffffffff")
        gate = bytes.fromhex("80000000000000000000000000000001")
        database = bytes.fromhex("81000000000000000000000000000001")
        windows.execute("INSERT INTO humanstop_authority(singleton,generation,identity_kind,gate_volume,gate_file_id,database_volume,database_file_id,created_at) VALUES(1,'win','windows',?,?,?,?,'now')",(volume,gate,volume,database))
        self.assertEqual(schema(windows), schema(reference))
        self.assertEqual(windows.execute(read).fetchone(), ("win","windows",None,None,volume,gate,None,None,volume,database))
        windows.execute("DROP TRIGGER v3_authority_update_immutable")
        self.assertNotEqual(schema(windows), schema(reference))
    def test_requires_exact_writer_and_no_mixed_identity(self):
        db, version = fixture(False)
        version[0] = 4
        with self.assertRaises(sqlite3.IntegrityError):
            migrate(db)
        self.assertEqual(db.execute("PRAGMA user_version").fetchone(), (5,))
        version[0] = 5
        migrate(db)
        with self.assertRaises(sqlite3.IntegrityError):
            db.execute("INSERT INTO humanstop_authority(singleton,generation,identity_kind,gate_device,gate_inode,database_device,database_inode,created_at) VALUES(1,'old','unix',2,3,4,5,'now')")
        version[0] = 6
        with self.assertRaises(sqlite3.IntegrityError):
            db.execute("INSERT INTO humanstop_authority(singleton,generation,identity_kind,gate_device,gate_inode,database_device,database_inode,gate_volume,created_at) VALUES(1,'mix','unix',2,3,4,5,zeroblob(8),'now')")

if __name__ == "__main__":
    unittest.main()
