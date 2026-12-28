//! `GET /api/fs/dirs?path=`: the subdirectories of a path on this host, for the
//! directory picker of a new chat. The pure functions validate the path and
//! shape the listing; the handler only reads the directory.
use super::*;
use std::io::{self, ErrorKind};

const MAX_PATH: usize = 4096;
const MAX_DIRS: usize = 60;
const ENOTDIR: i32 = 20;

#[derive(Deserialize)]
pub(super) struct DirsQuery {
    path: Option<String>,
}

/// What to list: the parent directory and the lowercased name prefix to match.
#[derive(Debug, PartialEq)]
pub(super) struct DirRequest {
    parent: String,
    prefix: String,
}

/// Lexically normalized absolute path: no `.`, no `..`, no repeated slashes.
fn normalize(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for segment in path.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    format!("/{}", parts.join("/"))
}

/// Splits a normalized absolute path into its directory and its last name.
fn split_last(path: &str) -> (String, &str) {
    match path.rfind('/') {
        Some(0) | None => ("/".to_owned(), path.trim_start_matches('/')),
        Some(i) => (path[..i].to_owned(), &path[i + 1..]),
    }
}

/// Validates the raw path (`~` expands to `home`) and says what to list.
/// A trailing slash lists the directory itself; otherwise the last segment is
/// a prefix of the names inside its parent.
pub(super) fn dir_request(raw: &str, home: &str) -> Result<DirRequest, &'static str> {
    if raw.len() > MAX_PATH || raw.contains('\0') {
        return Err("invalid path");
    }
    let expanded = match raw.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => format!("{home}{rest}"),
        _ => raw.to_owned(),
    };
    let candidate = if expanded.is_empty() {
        home.to_owned()
    } else {
        expanded
    };
    if !candidate.starts_with('/') {
        return Err("path must be absolute");
    }
    let normalized = normalize(&candidate);
    if candidate.ends_with('/') {
        return Ok(DirRequest {
            parent: normalized,
            prefix: String::new(),
        });
    }
    let (parent, name) = split_last(&normalized);
    Ok(DirRequest {
        parent,
        prefix: name.to_lowercase(),
    })
}

/// How a failed directory read is answered.
#[derive(Debug, PartialEq)]
pub(super) enum Failure {
    /// Missing or not a directory: an empty listing, not an error.
    Empty,
    Denied,
    Other,
}

pub(super) fn classify_failure(kind: ErrorKind, os_code: Option<i32>) -> Failure {
    match (kind, os_code) {
        (ErrorKind::NotFound, _) => Failure::Empty,
        (_, Some(ENOTDIR)) => Failure::Empty,
        (ErrorKind::PermissionDenied, _) => Failure::Denied,
        _ => Failure::Other,
    }
}

fn join(parent: &str, name: &str) -> String {
    if parent.ends_with('/') {
        format!("{parent}{name}")
    } else {
        format!("{parent}/{name}")
    }
}

/// The listing body: directories only, hidden ones unless asked for, matching
/// the prefix case-insensitively, sorted by name, at most 60.
pub(super) fn listing_body(parent: &str, prefix: &str, entries: &[(String, bool)]) -> Value {
    let show_hidden = prefix.starts_with('.');
    let mut names: Vec<&str> = entries
        .iter()
        .filter(|(_, is_dir)| *is_dir)
        .map(|(name, _)| name.as_str())
        .filter(|name| show_hidden || !name.starts_with('.'))
        .filter(|name| name.to_lowercase().starts_with(prefix))
        .collect();
    names.sort_by_key(|name| name.to_lowercase());
    let dirs: Vec<Value> = names
        .into_iter()
        .take(MAX_DIRS)
        .map(|name| json!({"name": name, "path": join(parent, name)}))
        .collect();
    json!({"parent": parent, "prefix": prefix, "dirs": dirs})
}

/// The directory entries of `parent`: name and whether it is a directory
/// (a symlink is not followed, as the TS server did).
fn read_entries(parent: &str) -> io::Result<Vec<(String, bool)>> {
    std::fs::read_dir(parent)?
        .map(|entry| {
            let entry = entry?;
            let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
            Ok((entry.file_name().to_string_lossy().into_owned(), is_dir))
        })
        .collect()
}

pub(super) async fn list_dirs(Query(query): Query<DirsQuery>) -> Result<Json<Value>, Error> {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/".to_owned());
    let request = dir_request(query.path.as_deref().unwrap_or(""), &home)
        .map_err(|code| error(StatusCode::BAD_REQUEST, code))?;
    let parent = request.parent.clone();
    let read = {
        let parent = parent.clone();
        tokio::task::spawn_blocking(move || read_entries(&parent))
            .await
            .map_err(|_| {
                error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "directory listing failed",
                )
            })?
    };
    match read {
        Ok(entries) => Ok(Json(listing_body(&parent, &request.prefix, &entries))),
        Err(e) => match classify_failure(e.kind(), e.raw_os_error()) {
            Failure::Empty => Ok(Json(listing_body(&parent, &request.prefix, &[]))),
            Failure::Denied => Err((
                StatusCode::FORBIDDEN,
                Json(json!({"error": "directory is not readable", "parent": parent})),
            )),
            Failure::Other => Err(error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "directory listing failed",
            )),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_path_is_validated_and_expanded() {
        let long = format!("/{}", "a".repeat(4096));
        let cases = [
            ("/srv/", "/root", Ok(("/srv", ""))),
            ("/srv/pro", "/root", Ok(("/srv", "pro"))),
            ("/srv/Pro/../x", "/root", Ok(("/srv", "x"))),
            ("", "/home/u", Ok(("/home", "u"))),
            ("~", "/home/u", Ok(("/home", "u"))),
            ("~/proj", "/home/u", Ok(("/home/u", "proj"))),
            ("~user", "/home/u", Err("path must be absolute")),
            ("relative/x", "/home/u", Err("path must be absolute")),
            ("/a\0b", "/home/u", Err("invalid path")),
            (long.as_str(), "/h", Err("invalid path")),
            ("/", "/h", Ok(("/", ""))),
            ("/Pro", "/h", Ok(("/", "pro"))),
        ];
        for (raw, home, expected) in cases {
            let got = dir_request(raw, home);
            match expected {
                Ok((parent, prefix)) => assert_eq!(
                    got,
                    Ok(DirRequest {
                        parent: parent.into(),
                        prefix: prefix.into()
                    }),
                    "{raw}"
                ),
                Err(code) => assert_eq!(got, Err(code), "{raw}"),
            }
        }
    }

    #[test]
    fn failures_are_empty_denied_or_other() {
        assert_eq!(classify_failure(ErrorKind::NotFound, None), Failure::Empty);
        assert_eq!(
            classify_failure(ErrorKind::Other, Some(ENOTDIR)),
            Failure::Empty
        );
        assert_eq!(
            classify_failure(ErrorKind::PermissionDenied, Some(13)),
            Failure::Denied
        );
        assert_eq!(classify_failure(ErrorKind::Other, Some(5)), Failure::Other);
    }

    #[test]
    fn listing_keeps_directories_matching_the_prefix_sorted_and_capped() {
        let entries = vec![
            ("beta".to_owned(), true),
            ("Alpha".to_owned(), true),
            ("file.txt".to_owned(), false),
            (".hidden".to_owned(), true),
            ("alphabet".to_owned(), true),
        ];
        let body = listing_body("/srv", "al", &entries);
        assert_eq!(
            body["dirs"],
            json!([
                {"name": "Alpha", "path": "/srv/Alpha"},
                {"name": "alphabet", "path": "/srv/alphabet"},
            ])
        );
        assert_eq!(
            listing_body("/srv", ".", &entries)["dirs"][0]["name"],
            ".hidden"
        );
        assert_eq!(
            listing_body("/", "", &entries)["dirs"]
                .as_array()
                .unwrap()
                .len(),
            3
        );

        let many: Vec<(String, bool)> = (0..70).map(|i| (format!("d{i:02}"), true)).collect();
        assert_eq!(
            listing_body("/x/", "", &many)["dirs"]
                .as_array()
                .unwrap()
                .len(),
            MAX_DIRS
        );
        assert_eq!(listing_body("/x/", "", &many)["dirs"][0]["path"], "/x/d00");
    }
}
