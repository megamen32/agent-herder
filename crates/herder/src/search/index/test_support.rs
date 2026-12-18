use crate::domain::address::{InstanceRef, NodeRef, SessionAddress};
use rusqlite::{Connection, OptionalExtension};

pub(super) fn address(node: &str, instance: &str, native: &str) -> SessionAddress {
        SessionAddress {
            instance: InstanceRef {
                node: NodeRef(node.into()),
                instance_id: instance.into(),
            },
            native_session_id: native.into(),
        }
    }

pub(super) fn connection() -> Connection {
        let connection = Connection::open_in_memory().unwrap();
        connection
            .execute_batch(
                "CREATE VIRTUAL TABLE session_search_fts USING fts5(\
                     session_ref UNINDEXED, content, tokenize='unicode61');\
                 CREATE TABLE session_search_state (\
                     session_ref TEXT PRIMARY KEY NOT NULL,\
                     snapshot_id TEXT NOT NULL,\
                     content_truncated INTEGER NOT NULL CHECK (content_truncated IN (0,1))) STRICT;",
            )
            .unwrap();
        connection
    }

pub(super) fn session_ref(address: &SessionAddress) -> String {
        serde_json::to_string(address).unwrap()
    }

pub(super) fn indexed_content(connection: &Connection, address: &SessionAddress) -> Option<String> {
        connection
            .query_row(
                "SELECT content FROM session_search_fts WHERE session_ref = ?1",
                [session_ref(address)],
                |row| row.get(0),
            )
            .optional()
            .unwrap()
    }

pub(super) fn saved_snapshot(connection: &Connection, address: &SessionAddress) -> Option<String> {
        connection
            .query_row(
                "SELECT snapshot_id FROM session_search_state WHERE session_ref = ?1",
                [session_ref(address)],
                |row| row.get(0),
            )
            .optional()
            .unwrap()
    }

