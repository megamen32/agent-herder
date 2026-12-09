//! Wire format shared by the disposable worker and the owner publisher.
use base64::{Engine as _, prelude::BASE64_STANDARD};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, path::PathBuf};

pub const MAX_PATCH_BYTES: usize = 1024 * 1024;
pub const MAX_FINDING_BYTES: usize = 16 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    pub repository: String,
    pub repository_node_id: String,
    pub pr: u64,
    pub head_ref: String,
    pub expected_head_oid: String,
    pub allowed_paths: Vec<String>,
    pub token_file: PathBuf,
}

#[derive(Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Change {
    pub path: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub contents_base64: Option<String>,
}

impl Policy {
    pub fn valid(&self) -> bool {
        self.repository
            .split_once('/')
            .is_some_and(|(owner, repo)| safe_segment(owner) && safe_segment(repo))
            && !self.repository_node_id.is_empty()
            && (1..=i32::MAX as u64).contains(&self.pr)
            && safe_path(&self.head_ref)
            && oid(&self.expected_head_oid)
            && !self.allowed_paths.is_empty()
            && self.allowed_paths.iter().all(|path| safe_path(path))
            && self.token_file.is_absolute()
    }

    pub fn accepts(&self, changes: &[Change]) -> bool {
        let paths: BTreeSet<_> = changes.iter().map(|change| change.path.as_str()).collect();
        changes.len() <= 64
            && paths.len() == changes.len()
            && changes.iter().all(|change| {
                safe_path(&change.path)
                    && self.allowed_paths.contains(&change.path)
                    && change
                        .contents_base64
                        .as_ref()
                        .is_none_or(|data| BASE64_STANDARD.decode(data).is_ok())
                    && !change
                        .path
                        .match_indices('/')
                        .any(|(index, _)| paths.contains(&change.path[..index]))
            })
    }
}

pub fn oid(value: &str) -> bool {
    value.len() == 40
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn safe_path(path: &str) -> bool {
    path.len() <= 240 && path.split('/').all(safe_segment)
}

fn safe_segment(segment: &str) -> bool {
    !segment.is_empty()
        && !segment.ends_with('.')
        && !segment.contains("..")
        && !segment.eq_ignore_ascii_case(".git")
        && segment
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
}
