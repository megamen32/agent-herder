//! A fresh owner database and its gate file, as an installed owner profile names them.
use herder::{application::target_gate::acquire_pinned, store::Writer};
use rusqlite::{Connection, functions::FunctionFlags};
use std::{
    fs::OpenOptions,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};

/// The generation the profile must name to match this state.
pub const GENERATION: &str = "generation";

pub fn create(db: &Path, gate: &Path) {
    drop(Writer::create_file(db).unwrap());
    let connection = Connection::open(db).unwrap();
    connection
        .create_scalar_function(
            "herder_writer_version",
            0,
            FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
            |_| Ok(1),
        )
        .unwrap();
    connection
        .execute_batch(include_str!("../../src/store/migration_v1_v2.sql"))
        .unwrap();
    connection
        .execute_batch(include_str!("../../src/store/migration_v2_v3.sql"))
        .unwrap();
    drop(connection);
    let gate_file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(gate)
        .unwrap();
    let metadata = gate_file.metadata().unwrap();
    let guard = acquire_pinned(gate, metadata.dev(), metadata.ino()).unwrap();
    assert!(
        Writer::open_file(db)
            .unwrap()
            .initialize_fresh_stop_authority(&guard, GENERATION, "test")
            .unwrap()
    );
    drop(guard);
}
