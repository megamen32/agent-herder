//! Public, versioned observations. The file format deliberately has no item,
//! project, account, path, session or free-form notes. All decisions here are pure.
use super::{channel::Size, model_results::{Outcome, Row}};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

include!(concat!(env!("OUT_DIR"), "/model_figures.rs"));

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct File {
    pub schema: u32,
    pub provider: String,
    pub model: String,
    /// An opaque contribution ID, not an account or a person's name.
    pub source: String,
    pub date: Option<String>,
    pub herder_version: Option<String>,
    pub rows: Vec<Figure>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Figure {
    pub effort: String,
    pub size: Size,
    /// `all` is used when the historical record did not capture a safe category.
    pub kind: String,
    pub samples: u32,
    pub solved: u32,
    pub failed: u32,
    pub seconds: Option<f64>,
    pub tokens: Option<u64>,
    pub limit_share: Option<f64>,
}

type Key = (String, String, String, Size);
pub type Defaults = BTreeMap<Key, (u32, u32)>;

fn identifier(s: &str) -> bool {
    !s.is_empty() && s.len() <= 80 && s.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'-' | b'_' | b'.'))
        && !s.starts_with('.') && !s.contains("..")
}

fn effort(s: &str) -> bool {
    matches!(s, "none" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max" | "ultra")
}

/// No account names in source: anonymous UUID or the explicitly identified baseline.
fn source(s: &str) -> bool {
    if matches!(s, "owner-20261230" | "anonymous") { return true; }
    let Some(uuid) = s.strip_prefix("anonymous-") else { return false };
    uuid.len() == 36 && uuid.bytes().enumerate().all(|(i, b)| {
        if [8, 13, 18, 23].contains(&i) { b == b'-' }
        else { b.is_ascii_digit() || (b'a'..=b'f').contains(&b) }
    })
}

fn date(s: &str) -> bool {
    s.len() == 10 && chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").is_ok()
        && s[..4].parse::<u32>().is_ok_and(|year| (2000..=2100).contains(&year))
}

pub fn validate(file: &File, path: &str) -> Result<(), &'static str> {
    let reserved = file.source == "owner-20261230";
    let baseline = file.provider == "openai" && matches!(file.model.as_str(), "gpt-6-luna" | "gpt-6.1-terra" | "gpt-6.2-sol");
    if file.schema != 1 || !identifier(&file.provider) || !identifier(&file.model)
        || !file.model.bytes().any(|b| b.is_ascii_digit()) || !source(&file.source) || (reserved && !baseline)
        || path != format!("{}/{}/{}.json", file.provider, file.model, file.source) {
        return Err("schema, identity or path");
    }
    if file.date.as_deref().is_some_and(|s| !date(s))
        || file.herder_version.as_deref().is_some_and(|s| !identifier(s)) {
        return Err("date or version");
    }
    if file.rows.is_empty() || file.rows.len() > 200 { return Err("row count"); }
    let mut seen = BTreeSet::new();
    for row in &file.rows {
        if !effort(&row.effort) || !matches!(row.kind.as_str(), "all" | "coding" | "review" | "research" | "other")
            || row.samples < 5 || row.samples > 1_000_000
            || row.solved.checked_add(row.failed) != Some(row.samples)
            || row.seconds.is_some_and(|v| !v.is_finite() || !(0. ..=604_800.).contains(&v))
            || row.tokens.is_some_and(|v| v > 1_000_000_000_000)
            || row.limit_share.is_some_and(|v| !v.is_finite() || !(0. ..=100.).contains(&v))
            || !seen.insert((&row.effort, row.size, &row.kind)) {
            return Err("invalid or duplicate row");
        }
    }
    Ok(())
}

pub fn parse(path: &str, text: &str) -> Result<File, String> {
    let file: File = serde_json::from_str(text).map_err(|e| e.to_string())?;
    validate(&file, path).map_err(str::to_owned)?;
    Ok(file)
}

/// Median across independent sources, never weighted by a large claim. Fewer
/// than three sources cannot displace the owner's baseline; a model without
/// such a baseline needs three sources. Samples remain in their original files.
pub fn combine(files: &[File]) -> Defaults {
    let mut groups: BTreeMap<Key, Vec<(&str, u32, u32)>> = BTreeMap::new();
    for file in files {
        for row in &file.rows {
            if row.kind != "all" { continue; }
            groups.entry((file.provider.clone(), file.model.clone(), row.effort.clone(), row.size))
                .or_default().push((&file.source, row.solved, row.samples));
        }
    }
    groups.into_iter().filter_map(|(key, mut sources)| {
        sources.sort_by(|a, b| (f64::from(a.1) / f64::from(a.2)).total_cmp(&(f64::from(b.1) / f64::from(b.2))));
        let chosen = if sources.len() < 3 {
            sources.iter().find(|(source, _, _)| *source == "owner-20261230")?
        } else {
            &sources[sources.len() / 2]
        };
        let weight = chosen.2.min(20);
        let solved = ((f64::from(chosen.1) / f64::from(chosen.2)) * f64::from(weight)).round() as u32;
        Some((key, (solved, weight - solved)))
    }).collect()
}

/// Build one shareable file per public catalog model. The lookup must return
/// only catalog identities and a known effort, never local aliases/accounts.
pub fn export(rows: &[Row], lookup: impl Fn(&str) -> Option<(String, String, String)>,
              today: Option<String>, herder_version: &str) -> Vec<File> {
    let mut counts: BTreeMap<(String, String, String, Size), (u32, u32, Vec<f64>)> = BTreeMap::new();
    for row in rows.iter().filter(|row| row.outcome != Outcome::Cut) {
        let Some((provider, model, effort)) = lookup(&row.model) else { continue };
        if !identifier(&provider) || !identifier(&model) || !model.bytes().any(|b| b.is_ascii_digit())
            || !self::effort(&effort) { continue; }
        let count = counts.entry((provider, model, effort, row.size)).or_default();
        if row.outcome == Outcome::First { count.0 += 1; } else { count.1 += 1; }
        if let Some(minutes) = row.minutes.filter(|v| v.is_finite() && *v >= 0. && *v <= 10_080.) {
            count.2.push(minutes * 60.);
        }
    }
    let mut out: BTreeMap<(String, String), Vec<Figure>> = BTreeMap::new();
    for ((provider, model, effort, size), (solved, failed, mut seconds)) in counts {
        let samples = solved + failed;
        if samples < 5 || samples > 1_000_000 { continue; }
        seconds.sort_by(f64::total_cmp);
        let seconds = if seconds.len() < 5 { None } else { Some(seconds[seconds.len() / 2]) };
        out.entry((provider, model)).or_default().push(Figure {
            effort, size, kind: "all".into(), samples, solved, failed, seconds, tokens: None, limit_share: None,
        });
    }
    out.into_iter().map(|((provider, model), rows)| File {
        schema: 1, provider, model, source: "anonymous".into(),
        date: today.clone(), herder_version: Some(herder_version.to_owned()), rows,
    }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample(source: &str, solved: u32) -> File {
        File { schema: 1, provider: "openai".into(), model: "model-1".into(), source: source.into(),
            date: Some("2027-01-01".into()), herder_version: Some("0.1.0".into()),
            rows: vec![Figure { effort: "medium".into(), size: Size::M, kind: "all".into(), samples: 10,
                solved, failed: 10 - solved, seconds: None, tokens: None, limit_share: None }] }
    }

    #[test]
    fn identifiers_dates_and_efforts_are_bounded() {
        assert!(identifier("gpt-6.1-terra")); assert!(!identifier("../secret"));
        assert!(date("2027-01-01")); assert!(!date("2027-02-31"));
        assert!(effort("medium")); assert!(!effort("private"));
        assert!(source("anonymous-01234567-89ab-cdef-0123-456789abcdef"));
        assert!(!source("alice-account"));
    }

    #[test]
    fn shipped_files_and_bad_contributions() {
        assert!(!INCLUDED.is_empty());
        let mut sources = BTreeSet::new();
        for (path, text) in INCLUDED {
            let file = parse(path, text).unwrap_or_else(|e| panic!("{path}: {e}"));
            assert!(sources.insert((file.provider, file.model, file.source)), "duplicate contribution");
        }
        let path = "openai/model-1/anonymous.json";
        let good = serde_json::to_value(sample("anonymous", 8)).unwrap();
        assert!(parse(path, &good.to_string()).is_ok());
        let mut unknown = good.clone(); unknown["rows"][0]["private"] = json!("secret");
        assert!(parse(path, &unknown.to_string()).is_err());
        let mut impossible = good.clone(); impossible["rows"][0]["limitShare"] = json!(101);
        assert!(parse(path, &impossible.to_string()).is_err());
        let mut too_few = good; too_few["rows"][0]["samples"] = json!(3);
        assert!(parse(path, &too_few.to_string()).is_err());
    }

    #[test]
    fn one_extreme_source_does_not_displace_the_baseline() {
        let key: Key = ("openai".into(), "model-1".into(), "medium".into(), Size::M);
        let baseline = sample("owner-20261230", 8);
        assert_eq!(combine(&[baseline.clone()])[&key], (8, 2));
        assert_eq!(combine(&[baseline.clone(), sample("anonymous-a", 0)])[&key], (8, 2));
        assert_eq!(combine(&[baseline, sample("anonymous-a", 0), sample("anonymous-b", 7)])[&key], (7, 3));
        assert!(combine(&[sample("anonymous-a", 10)]).is_empty());
    }

    #[test]
    fn export_contains_only_aggregates_and_passes_the_same_validator() {
        let row = Row { model: "private-account".into(), size: Size::M, outcome: Outcome::First,
            minutes: Some(2.), sessions: vec!["/private/session".into()], started_ms: 0, has_all_sessions: true };
        let files = export(&vec![row; 5], |_| Some(("openai".into(), "model-1".into(), "medium".into())),
                           Some("2027-01-01".into()), "0.1.0");
        let text = serde_json::to_string(&files[0]).unwrap();
        assert!(!text.contains("private"));
        assert!(parse("openai/model-1/anonymous.json", &text).is_ok());
        assert_eq!(files[0].rows[0].samples, 5);
    }
}
