//! Strict wire format and source-balanced defaults for the effort ladder.

use super::channel::Size;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

pub(super) mod export;

const FILES: &[(&str, &str)] = include!(concat!(env!("OUT_DIR"), "/model_figures.rs"));
pub(super) const MIN_SAMPLES: u32 = 5;
const MAX_SAMPLES: u32 = 100_000;
pub(super) const OWNER: &str = "owner-bench-20261230";

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct File {
    pub schema: u32,
    pub provider: String,
    pub model_version: String,
    pub sources: Vec<Source>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Source {
    pub source: String,
    pub date: String,
    pub herder_version: Option<String>,
    pub rows: Vec<Figure>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Figure {
    pub effort: Effort,
    pub size: Size,
    pub kind: Kind,
    pub samples: u32,
    pub first: u32,
    /// Mean duration in seconds, when known.
    pub seconds: Option<u32>,
    /// Mean tokens per attempt (including cache), when known.
    pub tokens: Option<u64>,
    /// Percent of a weekly plan per attempt, when known.
    pub limit_share: Option<f64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Effort {
    #[default]
    Default,
    None,
    Minimal,
    Low,
    Medium,
    High,
    Xhigh,
    Max,
    Ultra,
}

impl Effort {
    fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "none" => Self::None,
            "minimal" => Self::Minimal,
            "low" => Self::Low,
            "medium" => Self::Medium,
            "high" => Self::High,
            "xhigh" => Self::Xhigh,
            "max" => Self::Max,
            "ultra" => Self::Ultra,
            _ => return None,
        })
    }
}

/// No arbitrary work labels: those can contain project or customer names.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Kind {
    #[default]
    Unspecified,
    Review,
    Research,
    Cleanup,
    Coding,
    Other,
}

impl From<Option<&str>> for Kind {
    fn from(value: Option<&str>) -> Self {
        match value {
            None | Some("") => Self::Unspecified,
            Some("review") => Self::Review,
            Some("research") => Self::Research,
            Some("cleanup") => Self::Cleanup,
            Some("coding" | "code") => Self::Coding,
            Some(_) => Self::Other,
        }
    }
}

pub(super) fn model_parts(id: &str) -> Option<(&str, &str, Effort)> {
    let (provider, id) = id.split_once('/')?;
    let (model, effort) = if let Some((base, effort)) = id.split_once('#') {
        (base, if effort == "default" { Effort::Default } else { Effort::parse(effort)? })
    } else {
        id.rsplit_once('-')
            .and_then(|(base, effort)| Some((base, Effort::parse(effort)?)))
            .unwrap_or((id, Effort::Default))
    };
    (identifier(provider) && identifier(model)).then_some((provider, model, effort))
}

/// A native actual model may omit the chosen variant. Bare identity is not
/// evidence of default effort. Account qualifiers do not encode effort.
pub(super) fn known_effort(id: &str) -> bool {
    let id = id.rsplit('/').next().unwrap_or(id);
    if let Some((_, value)) = id.split_once('#') {
        return value == "default" || Effort::parse(value).is_some();
    }
    id.rsplit_once('-').is_some_and(|(_, value)| Effort::parse(value).is_some())
}

fn identifier(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 80
        && !s.contains("--")
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'_'))
}

impl File {
    pub(super) fn filename(&self) -> String {
        format!("{}--{}.json", self.provider, self.model_version)
    }

    pub(super) fn valid(&self, name: &str) -> bool {
        let version =
            |version: &str| identifier(version) && version.bytes().any(|c| c.is_ascii_digit());
        self.schema == 1
            && identifier(&self.provider)
            && identifier(&self.model_version)
            && name == self.filename()
            && (1..=128).contains(&self.sources.len())
            && self
                .sources
                .iter()
                .map(|s| &s.source)
                .collect::<BTreeSet<_>>()
                .len()
                == self.sources.len()
            && self.sources.iter().all(|source| {
                let date = chrono::NaiveDate::parse_from_str(&source.date, "%Y-%m-%d").ok();
                (source.source == OWNER
                    || (source.source.len() == 32
                        && source
                            .source
                            .bytes()
                            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())))
                    && date.is_some_and(|d| {
                        d.to_string() == source.date
                            && ("2020-01-01"..="2100-01-01").contains(&source.date.as_str())
                    })
                    && (source.herder_version.as_deref().is_some_and(version)
                        || (source.source == OWNER && source.herder_version.is_none()))
                    && !source.rows.is_empty()
                    && source
                        .rows
                        .iter()
                        .map(|r| (r.effort, r.size, r.kind))
                        .collect::<BTreeSet<_>>()
                        .len()
                        == source.rows.len()
                    && source.rows.iter().all(|r| {
                        (MIN_SAMPLES..=MAX_SAMPLES).contains(&r.samples)
                            && r.first <= r.samples
                            && r.seconds.is_none_or(|n| n <= 86_400)
                            && r.tokens.is_none_or(|n| (1..=100_000_000).contains(&n))
                            && r.limit_share.is_none_or(|n| n > 0. && n <= 100.)
                    })
            })
    }
}

fn parse(name: &str, data: &str) -> Option<File> {
    let file: File = serde_json::from_str(data).ok()?;
    file.valid(name).then_some(file)
}

static SHIPPED: LazyLock<Vec<File>> = LazyLock::new(|| {
    FILES
        .iter()
        .filter_map(|(name, data)| parse(name, data))
        .collect()
});

type Key = (String, String, Effort, Size, Kind);
type Counts = (u32, u32);
type Votes = (Option<Counts>, Vec<f64>);

/// One vote per source, irrespective of how many attempts it brought. Wait for
/// three contributors before blending a benchmark or using an unseeded cell.
fn combine(files: &[File]) -> BTreeMap<Key, Counts> {
    let mut votes = BTreeMap::<Key, Votes>::new();
    for file in files {
        for source in &file.sources {
            for row in &source.rows {
                let (owner, others) = votes
                    .entry((
                        file.provider.clone(),
                        file.model_version.clone(),
                        row.effort,
                        row.size,
                        row.kind,
                    ))
                    .or_default();
                if source.source == OWNER {
                    *owner = Some((row.first, row.samples - row.first));
                } else {
                    others.push(f64::from(row.first) / f64::from(row.samples));
                }
            }
        }
    }
    votes
        .into_iter()
        .filter_map(|(key, (owner, mut others))| {
            if others.len() < 3 {
                return Some((key, owner?));
            }
            if let Some((first, failed)) = owner {
                others.push(f64::from(first) / f64::from(first + failed));
            }
            others.sort_by(f64::total_cmp);
            let n = others.len();
            let middle = (others[(n - 1) / 2] + others[n / 2]) * 0.5;
            let first = (middle * 10.).round() as u32;
            Some((key, (first, 10 - first)))
        })
        .collect()
}

static DEFAULTS: LazyLock<BTreeMap<Key, Counts>> = LazyLock::new(|| combine(&SHIPPED));

pub(super) fn counts(model: &str, size: Size, kind: Kind) -> Option<Counts> {
    let (provider, model, effort) = model_parts(model)?;
    let get = |kind| {
        DEFAULTS
            .get(&(provider.to_owned(), model.to_owned(), effort, size, kind))
            .copied()
    };
    get(kind).or_else(|| get(Kind::Unspecified))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn shipped_files_and_bad_contributions() {
        assert!(!FILES.is_empty());
        for (name, data) in FILES {
            assert!(parse(name, data).is_some(), "invalid model figures: {name}");
        }
        let (name, data) = FILES[0];
        let good: Value = serde_json::from_str(data).unwrap();
        for (key, bad) in [
            ("project", Value::from("private")),
            ("samples", Value::from(2)),
            ("first", Value::from(100_001)),
            ("limit_share", Value::from(101)),
            ("seconds", Value::from(-1)),
        ] {
            let mut value = good.clone();
            value["sources"][0]["rows"][0][key] = bad;
            assert!(parse(name, &value.to_string()).is_none(), "{key}");
        }
        assert!(parse("wrong.json", data).is_none());
    }

    #[test]
    fn one_source_cannot_flip_a_seed_or_create_an_unseeded_default() {
        let mut file = SHIPPED[0].clone();
        let seed = file.sources[0].clone();
        let mut odd = seed.clone();
        odd.source = "f".repeat(32);
        odd.rows[0].samples = 100_000;
        odd.rows[0].first = 0;
        file.sources.push(odd.clone());
        assert_eq!(
            combine(&[file.clone()]),
            combine(std::slice::from_ref(&SHIPPED[0]))
        );
        file.sources = vec![odd];
        assert!(combine(&[file.clone()]).is_empty());
        for c in ["a", "b"] {
            let mut independent = seed.clone();
            independent.source = c.repeat(32);
            file.sources.push(independent);
        }
        assert!(combine(&[file])
            .values()
            .all(|(first, failed)| first > failed));
    }

    #[test]
    fn account_paths_and_arbitrary_work_names_are_not_dimensions() {
        assert_eq!(model_parts("provider/account/model-high"), None);
        assert_eq!(
            model_parts("provider/model#high"),
            Some(("provider", "model", Effort::High))
        );
        assert_eq!(Kind::from(Some("private team")), Kind::Other);
    }
}
