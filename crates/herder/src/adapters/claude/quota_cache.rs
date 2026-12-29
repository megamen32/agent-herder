//! Portable read-side of Claude quota observations; no worker authority.
use serde_json::{Value, json};
use std::{env, fs::File, path::PathBuf};

pub(super) fn cache() -> Option<PathBuf> {
    Some(PathBuf::from(env::var_os("HOME")?).join(".cache/agent-herder/claude-limit.json"))
}
pub(in crate::adapters) fn cached_plan(router: Option<Value>) -> Option<Value> {
    let cached = cache().and_then(|path| {
        let file = File::open(path).ok()?;
        let modified = file.metadata().ok()?.modified().ok()?;
        let mut plan: Value = serde_json::from_reader(file).ok()?;
        plan["observed_ms"] =
            json!(chrono::DateTime::<chrono::Utc>::from(modified).timestamp_millis());
        fresh_plan(plan, chrono::Utc::now().timestamp())
    });
    newest([router, cached])
}

fn newest(plans: [Option<Value>; 2]) -> Option<Value> {
    plans
        .into_iter()
        .flatten()
        .filter(|p| p["windows"].as_array().is_some_and(|w| !w.is_empty()))
        .max_by_key(|p| p["observed_ms"].as_i64())
}

#[test]
fn latest_usable_reading_wins() {
    let row = |time| Some(json!({"observed_ms":time,"windows":[{"window":"weekly"}]}));
    for pair in [[row(1), row(2)], [row(2), row(1)], [row(2), None]] {
        assert_eq!(newest(pair), row(2));
    }
}

fn fresh_plan(mut plan: Value, now: i64) -> Option<Value> {
    let windows = plan["windows"].as_array_mut()?;
    windows.retain_mut(|w| {
        let Some(reset) = w["reset_at"].as_i64().filter(|r| *r <= now) else {
            return true;
        };
        if w["window"] != "weekly" {
            return false;
        }
        let week = 604_800;
        w["reset_at"] = json!(now + week - (now - reset) % week);
        w["used_percent"] = json!(0);
        w["estimated"] = json!(true);
        true
    });
    (!windows.is_empty()).then_some(plan)
}

#[test]
fn weekly_reset_rolls_forward() {
    for (now, next) in [(10, 604810), (604811, 1209610)] {
        let plan = json!({"windows":[{"window":"weekly","used_percent":100,"reset_at":10}]});
        let current = fresh_plan(plan, now).unwrap();
        let week = &current["windows"][0];
        assert_eq!(week["reset_at"], next);
        assert_eq!(week["used_percent"], 0);
        assert_eq!(week["estimated"], true);
    }
}

#[test]
fn expired_windows_are_unknown() {
    let plan = json!({"windows":[{"reset_at":10},{"reset_at":20}]});
    for (now, count) in [(9, 2), (10, 1), (21, 0)] {
        let current = fresh_plan(plan.clone(), now);
        assert_eq!(
            current.map_or(0, |p| p["windows"].as_array().unwrap().len()),
            count
        );
    }
    assert!(fresh_plan(plan, 20).is_none());
}
