use super::{model_parts, Effort, Figure, File, Kind, Source, MIN_SAMPLES, SHIPPED};
use crate::application::coordination::{
    channel::Size,
    model_results::{Outcome, Row},
};
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Debug, Serialize)]
pub(in crate::application::coordination) struct Preview {
    name: String,
    /// New files can be uploaded directly, existing ones need an append.
    shipped: bool,
    file: File,
}

#[derive(Default)]
struct Totals {
    samples: u32,
    first: u32,
    seconds: (u64, u32),
    tokens: (u64, u32),
    share: (f64, u32),
}

type Group = (Effort, Size, Kind);

fn stats(report: &Value) -> BTreeMap<&str, (Option<u64>, Option<f64>)> {
    let mut result = BTreeMap::new();
    // An update can return useful partial numbers. Require the explicit
    // empty issue list and complete branch receipts before contributing costs.
    if !report["issues"].as_array().is_some_and(|issues| issues.is_empty()) {
        return result;
    }
    for job in report["jobs"].as_array().into_iter().flatten() {
        for branch in job["branches"].as_array().into_iter().flatten() {
            if !branch["missing"].as_array().is_some_and(|missing| missing.is_empty()) {
                continue;
            }
            let Some(session) = branch["session"].as_str() else {
                continue;
            };
            let Some(models) = branch["models"]
                .as_object()
                .filter(|models| !models.is_empty())
            else {
                continue;
            };
            let tokens = models
                .values()
                .map(|m| {
                    let counts = m["tokens"]
                        .as_array()?
                        .iter()
                        .map(Value::as_f64)
                        .sum::<Option<f64>>()?;
                    (counts.is_finite() && (0. ..=100_000_000.).contains(&counts))
                        .then_some(counts as u64)
                })
                .sum::<Option<u64>>();
            let share = branch["percentOfWeek"].as_f64();
            result.insert(session, (tokens, share));
        }
    }
    result
}

/// Match only a shipped or public catalog identity; a local alias is not
/// sufficient evidence that the name is safe to export.
fn public_model<'a>(catalog: &Value, id: &'a str) -> Option<(&'a str, &'a str, Effort)> {
    let (provider, model, effort) = model_parts(id)?;
    let vendor = crate::adapters::worker_usage::catalog_provider(provider);
    (SHIPPED
        .iter()
        .any(|file| file.provider == provider && file.model_version == model)
        || catalog["models"][format!("{vendor}/{model}")]["models_dev"]["model"].is_object())
    .then_some((provider, model, effort))
}

pub(in crate::application::coordination) fn previews(
    rows: &[Row],
    report: &Value,
    catalog: &Value,
    date: &str,
    version: &str,
    logical_id: impl Fn(&str) -> String,
) -> Vec<Preview> {
    let usage = stats(report);
    let from_ms = report["fromUtc"].as_u64().and_then(|seconds| seconds.checked_mul(1000));
    let mut groups = BTreeMap::<(String, String), BTreeMap<Group, Totals>>::new();
    for row in rows.iter().filter(|r| r.outcome != Outcome::Cut && r.known_effort) {
        let id = logical_id(&row.model);
        let Some((provider, model, effort)) = public_model(catalog, &id) else {
            continue;
        };
        let totals = groups
            .entry((provider.into(), model.into()))
            .or_default()
            .entry((effort, row.size, row.kind))
            .or_default();
        totals.samples += 1;
        totals.first += u32::from(row.outcome == Outcome::First);
        if let Some(seconds) = row
            .minutes
            .map(|n| n * 60.)
            .filter(|n| (0. ..=86_400.).contains(n))
        {
            totals.seconds.0 += seconds.round() as u64;
            totals.seconds.1 += 1;
        }
        if from_ms.is_some_and(|from| row.started_ms >= from)
            && row.has_all_sessions && !row.sessions.is_empty()
        {
            let sample = |id: &String| usage.get(id.as_str()).copied().unwrap_or_default();
            if let Some(n) = row
                .sessions
                .iter()
                .map(|id| sample(id).0)
                .sum::<Option<u64>>()
                .filter(|n| (1..=100_000_000).contains(n))
            {
                totals.tokens.0 += n;
                totals.tokens.1 += 1;
            }
            if let Some(n) = row
                .sessions
                .iter()
                .map(|id| sample(id).1)
                .sum::<Option<f64>>()
                .filter(|n| *n > 0. && *n <= 100.)
            {
                totals.share.0 += n;
                totals.share.1 += 1;
            }
        }
    }
    groups
        .into_iter()
        .filter_map(|((provider, model_version), rows)| {
            let rows: Vec<_> = rows
                .into_iter()
                .filter(|(_, t)| t.samples >= MIN_SAMPLES)
                .map(|((effort, size, kind), t)| Figure {
                    effort,
                    size,
                    kind,
                    samples: t.samples,
                    first: t.first,
                    seconds: (t.seconds.1 > 0)
                        .then(|| (t.seconds.0 / u64::from(t.seconds.1)) as u32),
                    tokens: (t.tokens.1 > 0).then(|| t.tokens.0 / u64::from(t.tokens.1)),
                    limit_share: (t.share.1 > 0).then(|| t.share.0 / f64::from(t.share.1)),
                })
                .collect();
            let shipped = SHIPPED
                .iter()
                .any(|file| file.provider == provider && file.model_version == model_version);
            let file = File {
                schema: 1,
                provider,
                model_version,
                sources: vec![Source {
                    // Replaced with an opaque ID on the browser before preview/download.
                    source: "00000000000000000000000000000000".into(),
                    date: date.into(),
                    herder_version: Some(version.into()),
                    rows,
                }],
            };
            let name = file.filename();
            file.valid(&name).then_some(Preview {
                name,
                shipped,
                file,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn model_figures_full_usage_window_is_required() {
        let row = Row {
            model: "opencodex/gpt-6-luna-max".into(),
            size: Size::M,
            kind: Kind::Other,
            outcome: Outcome::First,
            minutes: Some(1.),
            sessions: vec!["in-window".into()],
            started_ms: 1_000,
            has_all_sessions: true,
            known_effort: true,
        };
        let report = json!({"fromUtc": 1, "issues":[], "jobs":[{"branches":[
            {"session":"in-window","missing":[],"percentOfWeek":0.5,"models":{"m":{"tokens":[100]}}},
            {"session":"partial","missing":[],"percentOfWeek":0.1,"models":{"m":{"tokens":[10]}}}
        ]}]});
        let mut rows = vec![row.clone(); 5];
        rows.extend(vec![Row {
            started_ms: 999, sessions: vec!["partial".into()], ..row.clone()
        }; 5]);
        let sample = |rows: &[Row], report: &Value| {
            let previews = previews(rows, report, &json!({}), "2027-01-01", "test-1234", str::to_owned);
            serde_json::to_value(&previews[0]).unwrap()["file"]["sources"][0]["rows"][0].clone()
        };
        let full = sample(&rows, &report);
        assert_eq!(full["samples"], 10);
        assert_eq!(full["seconds"], 60);
        assert_eq!(full["tokens"], 100);
        assert_eq!(full["limit_share"], 0.5);
        let old = sample(&rows[5..], &report);
        assert_eq!(old["samples"], 5);
        assert_eq!(old["tokens"], Value::Null);
        assert_eq!(old["limit_share"], Value::Null);
        let mut unknown = report;
        unknown.as_object_mut().unwrap().remove("fromUtc");
        let unknown = sample(&rows, &unknown);
        assert_eq!(unknown["tokens"], Value::Null);
        assert_eq!(unknown["limit_share"], Value::Null);
    }

    #[test]
    fn model_figures_actual_effort_and_usage_completeness() {
        use crate::application::coordination::model_results::{attempts, Dispatch, End, Said, Sized};
        let sample = |actual: Option<&str>, report: &Value| {
            let asks: Vec<_> = (0..5).map(|n| Dispatch {
                run: format!("r{n}"), topic: "p".into(), item: format!("i{n}"),
                model: "opencodex/gpt-6.1-terra#high".into(),
                actual_model: actual.map(str::to_owned), at_ms: 1000,
                answered_ms: Some(61000), session: Some(format!("s{n}")),
                said: Said::Done, end: End::Done,
            }).collect();
            let sizes: Vec<_> = (0..5).map(|n| Sized {
                kind: Kind::Other, topic: "p".into(), item: format!("i{n}"),
                at_ms: 0, size: Size::M,
            }).collect();
            let rows = attempts(&asks, &sizes);
            assert_eq!(rows.len(), 5);
            serde_json::to_value(previews(&rows, report, &json!({}), "2027-01-01", "test-1234", str::to_owned)).unwrap()
        };
        let branches: Vec<_> = (0..5).map(|n| json!({
            "session":format!("s{n}"),"missing":[],"percentOfWeek":0.5,"models":{"m":{"tokens":[100]}}
        })).collect();
        let complete = json!({"fromUtc":0,"issues":[],"jobs":[{"branches":branches}]});
        assert_eq!(sample(Some("opencodex/gpt-6.1-terra"), &complete), json!([]));
        let value = sample(Some("opencodex/gpt-6.1-terra#high"), &complete);
        let row = &value[0]["file"]["sources"][0]["rows"][0];
        assert_eq!((row["effort"].as_str(), row["tokens"].as_u64()), (Some("high"), Some(100)));
        let value = sample(Some("opencodex/gpt-6.1-terra#default"), &complete);
        assert_eq!(value[0]["file"]["sources"][0]["rows"][0]["effort"], "default");
        let mut partial = complete.clone();
        partial["issues"] = json!(["partial: more records pending"]);
        let mut absent = complete.clone();
        absent.as_object_mut().unwrap().remove("issues");
        let mut missing = complete;
        for branch in missing["jobs"][0]["branches"].as_array_mut().unwrap() {
            branch["missing"] = json!(["missing usage"]);
        }
        for report in [&partial, &absent, &missing] {
            let value = sample(Some("opencodex/gpt-6.1-terra#high"), report);
            let row = &value[0]["file"]["sources"][0]["rows"][0];
            assert_eq!((row["samples"].as_u64(), row["seconds"].as_u64()), (Some(5), Some(60)));
            assert_eq!(row["tokens"], Value::Null);
            assert_eq!(row["limit_share"], Value::Null);
        }
    }

    #[test]
    fn model_figures_exports_public_catalog_models_through_adapter_namespaces_only() {
        let catalog = json!({"models":{
            "openai/synthetic-model-v1":{"models_dev":{"model":{}}},
            "anthropic/synthetic-model-v1":{"models_dev":{"model":{}}},
            "z-ai/synthetic-model-v1":{"models_dev":{"model":{}}}
        }});
        let row = Row {
            model: String::new(), size: Size::M, kind: Kind::Other,
            outcome: Outcome::First, minutes: Some(1.), sessions: vec![],
            started_ms: 0, has_all_sessions: false, known_effort: true,
        };
        let rows: Vec<Row> = ["ocx", "claude-code", "zhipuai-coding-plan", "private-alias"]
            .into_iter().flat_map(|provider| vec![Row {
                model: format!("{provider}/synthetic-model-v1#high"), ..row.clone()
            }; 5]).collect();
        let files = previews(&rows, &json!({}), &catalog, "2027-01-01", "test-1234", str::to_owned);
        let names: Vec<_> = files.iter().map(|file| file.name.as_str()).collect();
        assert_eq!(names, [
            "claude-code--synthetic-model-v1.json",
            "ocx--synthetic-model-v1.json",
            "zhipuai-coding-plan--synthetic-model-v1.json",
        ]);
    }

    #[test]
    fn local_fixture_exports_only_public_aggregates_and_passes_the_repository_validator() {
        let row = Row {
            model: "opencodex/gpt-6-luna-max".into(),
            size: Size::M,
            kind: Kind::Other,
            outcome: Outcome::First,
            minutes: Some(1.),
            sessions: vec!["private-session".into()],
            started_ms: 0,
            has_all_sessions: true,
            known_effort: true,
        };
        let mut rows = vec![row.clone(); 5];
        rows.extend(vec![
            Row {
                model: "private-account/private-model".into(),
                ..row
            };
            5
        ]);
        let report = json!({"fromUtc": 0, "issues":[], "jobs":[{"title":"private project","branches":[
            {"session":"private-session","missing":[],"percentOfWeek":0.5,"models":{"m":{"tokens":[10,20,30,40]}}}
        ]}]});
        let previews = previews(
            &rows,
            &report,
            &json!({}),
            "2027-01-01",
            "dev-93bfe093",
            str::to_owned,
        );
        assert_eq!(previews.len(), 1);
        let preview = &previews[0];
        let serialized = serde_json::to_string(&preview.file).unwrap();
        assert!(!serialized.contains("private"));
        let row = &super::super::parse(&preview.name, &serialized)
            .unwrap()
            .sources[0]
            .rows[0];
        assert_eq!(
            (row.samples, row.seconds, row.tokens, row.limit_share),
            (5, Some(60), Some(100), Some(0.5))
        );
    }
}
