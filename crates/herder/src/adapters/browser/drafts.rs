//! The TypeScript browser runners and native runners share one JSON file per draft.
//! Native writers lock the account directory from read through rename and fsync, never during browser I/O.
mod home; pub(super) mod foreign;
mod approval;
mod files;
mod model;
mod record;
mod recover;
mod sends;
mod store;
mod types;
#[cfg(test)]
mod tests;
use super::{Provider, valid_route};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    env,
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, ErrorKind, Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::SystemTime,
};

const MAX_BYTES: usize = 64 * 1024;
pub(super) const DEFAULT_ROOT: &str = ".local/state/agent-herder/browser-chat-drafts";
pub(super) use files::*;
pub(super) use record::*;
pub(super) use sends::*;
pub(super) use store::*;
pub(super) use types::*;
