//! Pure comparison of ZCode directories.
//!
//! A project root may be registered with a trailing slash. ZCode then requires that spelling in
//! `createSession` and repeats it as `workspacePath` in snapshots and task rows, while its session
//! store and the herder keep the directory without the slash. Both spellings are one directory.

use serde_json::Value;

/// The directory without trailing slashes; "/" stays as is.
pub fn bare(path: &str) -> &str {
    match path.trim_end_matches('/') {
        "" if !path.is_empty() => "/",
        bare => bare,
    }
}

/// Whether a native field names the directory `cwd`. A missing field names none.
pub fn names(field: &Value, cwd: &str) -> bool {
    field.as_str().is_some_and(|path| bare(path) == bare(cwd))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_trailing_slash_is_the_only_difference_that_is_ignored() {
        for (path, expected) in [("/w", "/w"), ("/w/", "/w"), ("/w//", "/w"), ("/", "/"), ("", "")] {
            assert_eq!(bare(path), expected, "{path:?}");
        }
        for (field, cwd, expected) in [
            (json!("/w/"), "/w", true),
            (json!("/w"), "/w/", true),
            (json!("/w/sub"), "/w", false),
            (json!("/"), "/w", false),
            (json!(null), "/w", false),
            (json!(""), "/", false),
        ] {
            assert_eq!(names(&field, cwd), expected, "{field} {cwd}");
        }
    }
}
