//! Exclusive resource ownership stored in the authority's single owner.json.

use crate::domain::address::Authorization;
use crate::domain::resource::{ResourceClaim, ResourceRef, ResourceScope};
use crate::ownership::manifest::{StorageAuthority, StorageId};
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

mod acquire;
mod binding;
mod liveness;
mod owner_write;
mod read;
mod release;
mod renew;
mod storage;
mod types;
mod validate;

pub use self::{acquire::*, binding::*, liveness::*, read::*, release::*, renew::*, types::*};
use self::{owner_write::*, storage::*, validate::*};

#[cfg(test)]
mod tests;

#[cfg(test)]
#[path = "../../tests/ownership/crash.rs"]
mod crash_tests;

#[cfg(test)]
#[path = "../../tests/ownership/lease_lifecycle.rs"]
mod lease_tests;
