use super::{Place, Reset};
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
struct Route {
    route: Vec<Place>,
    known: Vec<Reset>,
}

#[derive(Deserialize)]
struct Attempt {
    places: Vec<Place>,
    resets: Vec<Reset>,
}

#[derive(Deserialize)]
struct PriorWork {
    #[serde(default)]
    result: String,
    pr: Option<String>,
}

#[derive(Deserialize)]
struct Quota {
    #[serde(flatten)]
    places: Route,
    attempts: Vec<Attempt>,
    before: Option<PriorWork>,
}

pub(crate) fn decision(name: &str, args: &Value) -> Result<Value, String> {
    match name {
        "hand-out.available" => {
            serde_json::from_value(args.clone()).map(|route| json!(available(&route)))
        }
        "hand-out.quota" => {
            serde_json::from_value(args.clone()).map(|quota| answer(&quota).unwrap_or(Value::Null))
        }
        _ => return Err("unknown decision".into()),
    }
    .map_err(|error| error.to_string())
}

fn available(route: &Route) -> Vec<&Place> {
    route
        .route
        .iter()
        .filter(|place| !route.known.iter().any(|reset| &reset.place == *place))
        .collect()
}

/// Only a reset of every allowed place can set the due. An attempt supersedes
/// older evidence for its places, even if it ended without a quota rejection.
fn answer(quota: &Quota) -> Option<Value> {
    let mut resets: Vec<_> = quota.places.known.iter().collect();
    for attempt in &quota.attempts {
        resets.retain(|reset| !attempt.places.contains(&reset.place));
        resets.extend(attempt.resets.iter());
    }
    let times = quota.places.route.iter().map(|place| {
        resets
            .iter()
            .rev()
            .find(|reset| &reset.place == place)
            .map(|reset| reset.until)
            .filter(|at| (1..=9_007_199_254_740_991).contains(at))
    });
    let until = times.collect::<Option<Vec<_>>>()?.into_iter().min()?;
    let mut result = quota
        .places
        .route
        .iter()
        .map(|place| {
            let parts = [
                place.instance.as_str(),
                place.model.as_deref().unwrap_or_default(),
            ];
            let name = parts
                .into_iter()
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join("/");
            if name.is_empty() {
                "default".to_owned()
            } else {
                name
            }
        })
        .collect::<Vec<_>>()
        .join(", ");
    if let Some(before) = &quota.before {
        result.push_str(". Work was begun: ");
        result.extend(before.result.chars().take(600));
        if let Some(pr) = before.pr.as_deref().filter(|pr| !pr.is_empty()) {
            result.push_str(" Its PR is open, go on with it: ");
            result.push_str(pr);
        }
    }
    Some(json!({"outcome": "quota", "result": result, "until": until}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quota_decisions_keep_unavailable_places_distinct() {
        let gpt = json!({"instance": "gpt-account", "model": "gpt"});
        let glm = json!({"instance": "glm-account", "model": "glm"});
        let known = json!([{"place": glm, "until": 20}]);
        let route = json!([gpt, glm]);
        assert_eq!(
            decision(
                "hand-out.available",
                &json!({"route": route, "known": known})
            ),
            Ok(json!([gpt]))
        );
        let mut args = json!({
            "route": route, "known": known,
            "attempts": [{"places": [gpt], "resets": [{"place": gpt, "until": 10}]}],
            "before": {"result": "work", "pr": "https://example.com/pr/1"}
        });
        assert_eq!(
            decision("hand-out.quota", &args),
            Ok(json!({
                "outcome": "quota", "until": 10,
                "result": "gpt-account/gpt, glm-account/glm. Work was begun: work Its PR is open, go on with it: https://example.com/pr/1"
            }))
        );
        args["attempts"][0]["resets"][0]["until"] = json!(0);
        assert_eq!(decision("hand-out.quota", &args), Ok(Value::Null));
        args["attempts"][0]["resets"][0]["until"] = json!(10);
        args["attempts"]
            .as_array_mut()
            .unwrap()
            .push(json!({"places": [gpt], "resets": []}));
        assert_eq!(decision("hand-out.quota", &args), Ok(Value::Null));
        assert_eq!(decision("unknown", &args), Err("unknown decision".into()));
    }
}
