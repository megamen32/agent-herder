//! Fixture-only v6 schema/readback seam. This module is compiled only for
//! tests; it never opens, migrates or grants access to an installed store.
use super::{Writer, authority_identity::{AuthorityBinding, FileIdentity, IdentityColumns}};
use rusqlite::{Connection, Result, OptionalExtension, TransactionBehavior, functions::FunctionFlags};

const MIGRATION: &str = include_str!("migration_v5_v6_authority_identity.sql");
const READ_V6: &str = "SELECT generation,identity_kind,gate_device,gate_inode,gate_volume,gate_file_id,database_device,database_inode,database_volume,database_file_id FROM humanstop_authority WHERE singleton=1";

pub(super) fn writer_version(connection: &Connection, version: i32) -> Result<()> {
    connection.create_scalar_function("herder_writer_version", 0,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC, move |_| Ok(version))
}

/// Accept only a transient unnamed main database, even in this test module.
fn require_transient(connection: &Connection) -> Result<()> {
    let path: String = connection.query_row(
        "SELECT file FROM pragma_database_list WHERE name='main'", [], |r| r.get(0),
    )?;
    if !path.is_empty() {
        return Err(rusqlite::Error::InvalidQuery);
    }
    Ok(())
}

fn migrate_fixture(connection: &mut Connection) -> Result<()> {
    require_transient(connection)?;
    Writer::validate_schema(connection, 5)?;
    writer_version(connection, 5)?;
    connection.pragma_update(None, "foreign_keys", false)?;
    let result = (|| {
        let tx = connection.transaction_with_behavior(TransactionBehavior::Exclusive)?;
        tx.execute_batch(MIGRATION)?;
        tx.commit()
    })();
    connection.pragma_update(None, "foreign_keys", true)?;
    result?;
    writer_version(connection, 6)
}

fn decode_blob<const N: usize>(row: &rusqlite::Row<'_>, index: usize) -> Result<Option<[u8;N]>> {
    row.get::<_,Option<Vec<u8>>>(index)?
        .map(|bytes| bytes.try_into().map_err(|_| rusqlite::Error::InvalidQuery))
        .transpose()
}

fn decode_file(row: &rusqlite::Row<'_>, index: usize, kind: &str) -> Result<FileIdentity> {
    FileIdentity::from_columns(kind, IdentityColumns {
        device: row.get(index)?,
        inode: row.get(index+1)?,
        volume: decode_blob(row,index+2)?,
        file_id: decode_blob(row,index+3)?,
    }).ok_or(rusqlite::Error::InvalidQuery)
}

/// Validate the complete canonical schema before interpreting a row. A
/// prospective v6 read never falls back to legacy identity if decoding fails.
/// The isolated fixture has no concurrent writer; a production caller
/// would additionally need a read transaction and a native authority pin.
fn read_fixture(connection: &Connection) -> Result<Option<AuthorityBinding>> {
    require_transient(connection)?;
    let version: i32 = connection.pragma_query_value(None, "user_version", |r| r.get(0))?;
    match version {
        5 => {
            Writer::validate_schema(connection, 5)?;
            AuthorityBinding::read_legacy(connection)
        }
        6 => read_validated_v6(connection),
        _ => Err(rusqlite::Error::InvalidQuery),
    }
}

pub(super) fn v6_reference_fixture() -> Result<Connection> {
    let mut reference = Writer::reference_connection(5)?;
    migrate_fixture(&mut reference)?;
    Ok(reference)
}

/// Read-only schema/row evidence only. A successful decode cannot admit an
/// effect; native callers must prove retained file handles independently.
pub(super) fn read_validated_v6(connection: &Connection) -> Result<Option<AuthorityBinding>> {
    let version: i32 = connection.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if version != 6 { return Err(rusqlite::Error::InvalidQuery); }
    let reference = v6_reference_fixture()?;
    Writer::validate_reference(connection, &Writer::reference_from_connection(&reference)?)?;
    connection.query_row(READ_V6, [], |row| {
        let kind: String = row.get(1)?;
        Ok(AuthorityBinding {
            generation: row.get(0)?,
            gate: decode_file(row,2,&kind)?,
            database: decode_file(row,6,&kind)?,
        })
    }).optional()
}

#[test]
fn exact_v5_and_v6_unix_read_same_authority_and_reject_schema_tamper() -> Result<()> {
    let mut store = Writer::reference_connection(5)?;
    writer_version(&store,5)?;
    store.execute("INSERT INTO humanstop_authority VALUES(1,'old',2,3,4,5,'then')", [])?;
    let expected = AuthorityBinding::from_unix("old",(2,3),(4,5)).unwrap();
    assert_eq!(read_fixture(&store)?, Some(expected.clone()));
    migrate_fixture(&mut store)?;
    assert_eq!(read_fixture(&store)?, Some(expected));
    // The deployed Writer's accepted schema set still excludes v6.
    assert!(Writer::validate_scoped_schema(&store).is_err());
    store.execute_batch("DROP TRIGGER v3_authority_update_immutable")?;
    assert!(read_fixture(&store).is_err());
    Ok(())
}

#[test]
fn full_windows_ids_read_back_without_legacy_fallback() -> Result<()> {
    let mut store = Writer::reference_connection(5)?;
    migrate_fixture(&mut store)?;
    assert_eq!(read_fixture(&store)?, None);
    let mut gate = [1u8;16];
    let mut database = gate;
    gate[0] = 128; database[0] = 129;
    let gate_identity = FileIdentity::Windows { volume: u64::MAX, file_id: gate };
    let db_identity = FileIdentity::Windows { volume: u64::MAX, file_id: database };
    let (kind, gc) = gate_identity.columns().unwrap();
    let (_, dc) = db_identity.columns().unwrap();
    let gv = gc.volume.unwrap(); let gf = gc.file_id.unwrap();
    let dv = dc.volume.unwrap(); let df = dc.file_id.unwrap();
    store.execute("INSERT INTO humanstop_authority(singleton,generation,identity_kind,gate_volume,gate_file_id,database_volume,database_file_id,created_at) VALUES(1,'windows',?1,?2,?3,?4,?5,'now')",
        rusqlite::params![kind, &gv[..], &gf[..], &dv[..], &df[..]])?;
    let expected = AuthorityBinding { generation:"windows".into(), gate:gate_identity, database:db_identity };
    assert_eq!(read_fixture(&store)?, Some(expected));
    assert_ne!(gate_identity, db_identity);
    assert!(AuthorityBinding::read_legacy(&store).is_err());
    assert!(Writer::validate_scoped_schema(&store).is_err());
    Ok(())
}
