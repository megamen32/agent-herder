-- Upgrade the existing corpus once; ordinary observations update individual rows.
CREATE TEMP TABLE herder_v4_migration_guard (version INTEGER NOT NULL CHECK(version = 4)) STRICT;
INSERT INTO herder_v4_migration_guard SELECT user_version FROM pragma_user_version;
DROP TABLE herder_v4_migration_guard;

ALTER TABLE session_search_fts RENAME TO session_search_fts_v4;
CREATE TABLE session_search_messages (
    rowid INTEGER PRIMARY KEY,
    session_ref TEXT NOT NULL,
    message_id TEXT NOT NULL,
    message_no INTEGER NOT NULL CHECK(message_no >= 0),
    role TEXT NOT NULL,
    content TEXT NOT NULL,
    finished_at TEXT,
    timestamp_ms INTEGER,
    is_final INTEGER NOT NULL CHECK(is_final IN (0,1)),
    UNIQUE(session_ref, message_id)
) STRICT;
CREATE INDEX session_search_message_order ON session_search_messages(session_ref, message_no);
CREATE INDEX session_search_last_assistant ON session_search_messages(session_ref, message_no DESC)
    WHERE message_no > 0 AND role = 'assistant' AND is_final = 1 AND length(trim(content)) > 0;
INSERT INTO session_search_messages(session_ref, message_id, message_no, role, content, finished_at, is_final)
    SELECT session_ref, '@legacy', 0, 'legacy', content, NULL, 0 FROM session_search_fts_v4;
DROP TABLE session_search_fts_v4;

CREATE VIRTUAL TABLE session_search_fts USING fts5(session_ref UNINDEXED, content,
    content='session_search_messages', content_rowid='rowid', tokenize='unicode61 remove_diacritics 2');
CREATE VIRTUAL TABLE session_search_trigrams USING fts5(session_ref UNINDEXED, content,
    content='session_search_messages', content_rowid='rowid', tokenize='trigram');
INSERT INTO session_search_fts(session_search_fts) VALUES('rebuild');
INSERT INTO session_search_trigrams(session_search_trigrams) VALUES('rebuild');

CREATE TRIGGER v5_search_message_insert_fence BEFORE INSERT ON session_search_messages
    WHEN herder_writer_version() IS NOT (SELECT user_version FROM pragma_user_version)
    BEGIN SELECT RAISE(ABORT, 'unsupported schema version for writer'); END;
CREATE TRIGGER v5_search_message_update_fence BEFORE UPDATE ON session_search_messages
    WHEN herder_writer_version() IS NOT (SELECT user_version FROM pragma_user_version)
    BEGIN SELECT RAISE(ABORT, 'unsupported schema version for writer'); END;
CREATE TRIGGER v5_search_message_delete_fence BEFORE DELETE ON session_search_messages
    WHEN herder_writer_version() IS NOT (SELECT user_version FROM pragma_user_version)
    BEGIN SELECT RAISE(ABORT, 'unsupported schema version for writer'); END;

CREATE TRIGGER v5_search_message_insert AFTER INSERT ON session_search_messages BEGIN
    INSERT INTO session_search_fts(rowid, session_ref, content) VALUES(new.rowid, new.session_ref, new.content);
    INSERT INTO session_search_trigrams(rowid, session_ref, content) VALUES(new.rowid, new.session_ref, new.content);
END;
CREATE TRIGGER v5_search_message_delete AFTER DELETE ON session_search_messages BEGIN
    INSERT INTO session_search_fts(session_search_fts, rowid, session_ref, content)
        VALUES('delete', old.rowid, old.session_ref, old.content);
    INSERT INTO session_search_trigrams(session_search_trigrams, rowid, session_ref, content)
        VALUES('delete', old.rowid, old.session_ref, old.content);
END;
CREATE TRIGGER v5_search_message_text_update AFTER UPDATE OF content, session_ref ON session_search_messages
    WHEN old.content IS NOT new.content OR old.session_ref IS NOT new.session_ref BEGIN
    INSERT INTO session_search_fts(session_search_fts, rowid, session_ref, content)
        VALUES('delete', old.rowid, old.session_ref, old.content);
    INSERT INTO session_search_trigrams(session_search_trigrams, rowid, session_ref, content)
        VALUES('delete', old.rowid, old.session_ref, old.content);
    INSERT INTO session_search_fts(rowid, session_ref, content) VALUES(new.rowid, new.session_ref, new.content);
    INSERT INTO session_search_trigrams(rowid, session_ref, content) VALUES(new.rowid, new.session_ref, new.content);
END;
-- A v4 snapshot ID was opaque caller data, even when it resembles a v5
-- normalized revision. Preserve it as the source component of an opaque token.
-- The migration retains the exact v4 writer until commit. Update while the
-- existing state-table fence still sees schema v4, then require a v5 reopen.
UPDATE session_search_state
    SET snapshot_id = 'opaque:v1:' || json_array(snapshot_id, 'v4-migration');
PRAGMA user_version = 5;
