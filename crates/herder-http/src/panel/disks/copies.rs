//! Bounded, opt-in content comparison delegated to GrepMesh, never a cleanup estimate.
use super::{Error, MAC, SERVER, Source, error, local_path, snapshot::within_root};
use axum::{
    Json,
    extract::State,
    http::{StatusCode, header},
    response::IntoResponse,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub(super) const PATH: &str = "/api/disks/copies";
const MAX_FILES: usize = 100;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct Scope {
    host: String,
    path: String,
}

#[derive(Deserialize)]
pub(super) struct Query {
    scopes: Vec<Scope>,
}

#[derive(Deserialize)]
struct File {
    host_id: String,
    path: String,
    size: u64,
    sha256: String,
    physical_file_id: Option<String>,
}

#[derive(Deserialize)]
struct HostStatus {
    host_id: String,
    state: String,
}

#[derive(Deserialize)]
struct Sample {
    files: Vec<File>,
    host_status: Vec<HostStatus>,
    partial: bool,
    truncated: bool,
    skipped_oversized: usize,
    skipped_unsafe_paths: usize,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Status {
    Complete,
    Partial,
    Unavailable,
}

#[derive(Serialize)]
struct CheckedScope {
    #[serde(flatten)]
    scope: Scope,
    status: Status,
}

#[derive(Serialize)]
struct Member {
    host: String,
    paths: Vec<String>,
}

#[derive(Serialize)]
struct Group {
    bytes_per_file: u64,
    members: Vec<Member>,
}

#[derive(Serialize)]
struct Report {
    scopes: Vec<CheckedScope>,
    groups: Vec<Group>,
}

fn valid(scopes: &[Scope]) -> bool {
    (1..=2).contains(&scopes.len())
        && (scopes.len() != 2 || scopes[0] != scopes[1])
        && scopes.iter().all(|scope| {
            matches!(scope.host.as_str(), SERVER | MAC)
                && scope.path != "/"
                && local_path(&scope.path)
        })
}

fn arguments(scope: &Scope) -> Value {
    // The local GrepMesh service accepts absolute roots within its allowlist.
    // Always set paths too, to bound the actual search to this exact folder.
    json!({"hosts":[scope.host],"roots":[scope.path],"paths":[scope.path],"max_files":MAX_FILES})
}

fn checked_sample(scope: &Scope, sample: Option<Sample>) -> (Status, Vec<File>) {
    let Some(mut sample) = sample else {
        return (Status::Unavailable, vec![]);
    };
    let [host] = sample.host_status.as_slice() else {
        return (Status::Unavailable, vec![]);
    };
    if host.host_id != scope.host
        || !matches!(host.state.as_str(), "ok" | "partial")
        || sample.files.len() > MAX_FILES
    {
        return (Status::Unavailable, vec![]);
    }
    let before = sample.files.len();
    sample.files.retain(|file| {
        file.host_id == scope.host
            && file.path != scope.path
            && local_path(&file.path)
            && within_root(&file.path, &scope.path)
            && file.sha256.len() == 64
            && file.sha256.bytes().all(|c| c.is_ascii_hexdigit())
            && file
                .physical_file_id
                .as_deref()
                .is_some_and(|id| !id.is_empty())
    });
    let partial = host.state == "partial"
        || sample.partial
        || sample.truncated
        || sample.skipped_oversized > 0
        || sample.skipped_unsafe_paths > 0
        || before != sample.files.len();
    (
        if partial {
            Status::Partial
        } else {
            Status::Complete
        },
        sample.files,
    )
}

fn report(samples: Vec<(Scope, Option<Sample>)>) -> Report {
    // On overlapping scopes the same pathname or inode may be reported twice.
    // Merge aliases, but discard identities that changed between observations.
    let mut identities = BTreeMap::<_, BTreeMap<_, BTreeSet<_>>>::new();
    let mut paths = BTreeMap::<_, BTreeSet<_>>::new();
    let mut scopes = Vec::new();
    for (scope, sample) in samples {
        let (status, files) = checked_sample(&scope, sample);
        for file in files {
            let id = (file.host_id, file.physical_file_id.unwrap_or_default());
            paths
                .entry((id.0.clone(), file.path.clone()))
                .or_default()
                .insert(id.1.clone());
            identities
                .entry(id)
                .or_default()
                .entry((file.size, file.sha256))
                .or_default()
                .insert(file.path);
        }
        scopes.push(CheckedScope { scope, status });
    }
    let mut by_content = BTreeMap::<_, Vec<Member>>::new();
    let mut changed = false;
    for ((host, _), observations) in identities {
        if observations.len() != 1 {
            changed = true;
            continue;
        }
        if let Some((content, aliases)) = observations.into_iter().next() {
            if aliases
                .iter()
                .any(|path| paths[&(host.clone(), path.clone())].len() != 1)
            {
                changed = true;
                continue;
            }
            by_content.entry(content).or_default().push(Member {
                host,
                paths: aliases.into_iter().collect(),
            });
        }
    }
    if changed {
        for scope in &mut scopes {
            if scope.status == Status::Complete {
                scope.status = Status::Partial;
            }
        }
    }
    let groups = by_content
        .into_iter()
        .rev()
        .filter(|(_, members)| members.len() >= 2)
        .map(|((bytes_per_file, _), members)| Group {
            bytes_per_file,
            members,
        })
        .collect();
    Report { scopes, groups }
}

async fn scan(source: &Source, scope: &Scope) -> Option<Sample> {
    let data = source
        .call("find_duplicates", arguments(scope))
        .await
        .ok()?;
    serde_json::from_value(data).ok()
}

pub(super) async fn read(
    State(source): State<Source>,
    Json(query): Json<Query>,
) -> Result<impl IntoResponse, Error> {
    if !valid(&query.scopes) {
        return Err(error(StatusCode::BAD_REQUEST, "disk_copy_scope_invalid"));
    }
    let mut scopes = query.scopes.into_iter();
    let Some(first) = scopes.next() else {
        return Err(error(StatusCode::BAD_REQUEST, "disk_copy_scope_invalid"));
    };
    let samples = if let Some(second) = scopes.next() {
        let (a, b) = tokio::join!(scan(&source, &first), scan(&source, &second));
        vec![(first, a), (second, b)]
    } else {
        let sample = scan(&source, &first).await;
        vec![(first, sample)]
    };
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(report(samples))))
}

#[cfg(test)]
mod tests;
