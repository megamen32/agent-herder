//! ZCode keeps the items of a session in the `todo` table; it stores no goal.
use super::{Read, sqlite};
use std::path::Path;

pub(super) fn read(db: &Path) -> Read {
    match sqlite::open(db)? {
        Some(db) => sqlite::todos(&db),
        None => Ok(vec![]),
    }
}
