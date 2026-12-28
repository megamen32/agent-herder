//! The owner list file: `{"version":1,"profiles":["/abs/profile.json", ...]}`. Pure parsing only.
use serde::Deserialize;
use std::path::{Path, PathBuf};

pub const MAX_LIST_BYTES: usize = 64 * 1024;

#[derive(Deserialize)]
struct Raw {
    version: u64,
    profiles: Vec<String>,
}

/// Pure: the profile paths of a list, or the reason the whole list is unusable.
pub fn parse(text: &str) -> Result<Vec<PathBuf>, &'static str> {
    if text.len() > MAX_LIST_BYTES {
        return Err("owner list too large");
    }
    let raw: Raw = serde_json::from_str(text).map_err(|_| "owner list is not valid JSON")?;
    if raw.version != 1 {
        return Err("unsupported owner list version");
    }
    if raw.profiles.iter().any(|path| !Path::new(path).is_absolute()) {
        return Err("owner list paths must be absolute");
    }
    Ok(raw.profiles.into_iter().map(PathBuf::from).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table() {
        let big = format!(r#"{{"version":1,"profiles":["/{}"]}}"#, "a".repeat(MAX_LIST_BYTES));
        let cases: Vec<(&str, String, Result<Vec<PathBuf>, &'static str>)> = vec![
            ("empty list", r#"{"version":1,"profiles":[]}"#.into(), Ok(vec![])),
            (
                "two absolute paths",
                r#"{"version":1,"profiles":["/a.json","/b/c.json"]}"#.into(),
                Ok(vec![PathBuf::from("/a.json"), PathBuf::from("/b/c.json")]),
            ),
            (
                "unknown version",
                r#"{"version":2,"profiles":[]}"#.into(),
                Err("unsupported owner list version"),
            ),
            (
                "relative path",
                r#"{"version":1,"profiles":["a.json"]}"#.into(),
                Err("owner list paths must be absolute"),
            ),
            ("not json", "{".into(), Err("owner list is not valid JSON")),
            ("missing profiles", r#"{"version":1}"#.into(), Err("owner list is not valid JSON")),
            ("too large", big, Err("owner list too large")),
        ];
        for (name, text, want) in cases {
            assert_eq!(parse(&text), want, "{name}");
        }
    }
}
