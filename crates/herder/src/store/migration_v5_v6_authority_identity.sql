-- Candidate only: not registered in Writer. Caller must hold a verified exact
-- authority pin, validate v5, disable FK enforcement before BEGIN EXCLUSIVE,
-- run this script in that transaction, commit only after the FK guard, then
-- restore FK enforcement. Existing v5 writers cannot write v6.
CREATE TEMP TABLE authority_identity_migration_guard (
    valid INTEGER NOT NULL CHECK(valid = 1)
) STRICT;
INSERT INTO authority_identity_migration_guard
SELECT (SELECT user_version FROM pragma_user_version) = 5
   AND herder_writer_version() = 5
   AND (SELECT foreign_keys FROM pragma_foreign_keys) = 0;

CREATE TABLE humanstop_authority_v6 (
    singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
    generation TEXT NOT NULL UNIQUE CHECK(length(generation) > 0),
    identity_kind TEXT NOT NULL CHECK(identity_kind IN ('unix','windows')),
    gate_device INTEGER, gate_inode INTEGER,
    database_device INTEGER, database_inode INTEGER,
    gate_volume BLOB, gate_file_id BLOB,
    database_volume BLOB, database_file_id BLOB,
    created_at TEXT NOT NULL,
    CHECK (
        (identity_kind = 'unix'
         AND gate_device IS NOT NULL AND gate_device >= 0
         AND gate_inode IS NOT NULL AND gate_inode >= 0
         AND database_device IS NOT NULL AND database_device >= 0
         AND database_inode IS NOT NULL AND database_inode >= 0
         AND gate_volume IS NULL AND gate_file_id IS NULL
         AND database_volume IS NULL AND database_file_id IS NULL)
        OR
        (identity_kind = 'windows'
         AND gate_device IS NULL AND gate_inode IS NULL
         AND database_device IS NULL AND database_inode IS NULL
         AND gate_volume IS NOT NULL AND length(gate_volume) = 8
         AND gate_file_id IS NOT NULL AND length(gate_file_id) = 16
         AND database_volume IS NOT NULL AND length(database_volume) = 8
         AND database_file_id IS NOT NULL AND length(database_file_id) = 16)
    )
) STRICT;
INSERT INTO humanstop_authority_v6 (
    singleton,generation,identity_kind,gate_device,gate_inode,
    database_device,database_inode,created_at
)
SELECT singleton,generation,'unix',gate_device,gate_inode,
       database_device,database_inode,created_at
FROM humanstop_authority;

-- Do not rename the parent first: that would redirect native child FKs to the
-- old table. With FK enforcement off in this transaction, replace parent name.
DROP TABLE humanstop_authority;
ALTER TABLE humanstop_authority_v6 RENAME TO humanstop_authority;
CREATE TRIGGER v3_authority_insert_fence BEFORE INSERT ON humanstop_authority
WHEN herder_writer_version() IS NOT (SELECT user_version FROM pragma_user_version)
BEGIN SELECT RAISE(ABORT, 'unsupported schema version for writer'); END;
CREATE TRIGGER v3_authority_no_replace BEFORE INSERT ON humanstop_authority
WHEN EXISTS(SELECT 1 FROM humanstop_authority WHERE singleton=NEW.singleton OR generation=NEW.generation)
BEGIN SELECT RAISE(ABORT, 'authority already exists'); END;
CREATE TRIGGER v3_authority_update_immutable BEFORE UPDATE ON humanstop_authority
BEGIN SELECT RAISE(ABORT, 'authority is immutable'); END;
CREATE TRIGGER v3_authority_delete_immutable BEFORE DELETE ON humanstop_authority
BEGIN SELECT RAISE(ABORT, 'authority is immutable'); END;

INSERT INTO authority_identity_migration_guard
SELECT NOT EXISTS(SELECT 1 FROM pragma_foreign_key_check);
DROP TABLE authority_identity_migration_guard;
PRAGMA user_version=6;
