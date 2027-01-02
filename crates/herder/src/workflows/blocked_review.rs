//! Rust orchestration for a blocked item. Its effects use the same journal,
//! dispatcher and read boundaries as ordinary workflow calls.
use serde::Deserialize;
use serde_json::{json, Value};
use workflows_core::reducer::{Call, ReplayState};

#[derive(Deserialize)]
struct Start {
    topic: String,
    id: String,
    me: String,
    revision: String,
    route: Vec<Place>,
    folder: Option<String>,
    repository: Option<String>,
}

#[derive(Deserialize)]
struct Place {
    instance: Option<String>,
    model: Option<String>,
}

#[derive(Deserialize)]
struct Brief {
    revision: String,
    prompt: String,
    pulls: Vec<String>,
    schema: Value,
}

pub(super) fn expand(
    state: &mut ReplayState,
    key: &str,
    kind: &str,
    args: &Value,
) -> Option<Value> {
    if kind != "herder" || args["tool"] != "review_blocked_item" {
        return None;
    }
    let Ok(start) = serde_json::from_value::<Start>(args["args"].clone()) else {
        let mut review = Review {
            state,
            key,
            reservation: Value::Null,
        };
        return Some(review.leaf(
            "invalid-start",
            "log",
            json!({"value": "invalid blocked review start"}),
        ));
    };
    let reservation = json!({
        "topic": start.topic, "id": start.id, "reviewer": start.me,
        "models": start.route.iter().take(3)
            .filter_map(|place| place.model.as_ref().or(place.instance.as_ref()))
            .collect::<Vec<_>>(),
    });
    let mut review = Review {
        state,
        key,
        reservation,
    };
    Some(review.run(&start))
}

struct Review<'a> {
    state: &'a mut ReplayState,
    key: &'a str,
    reservation: Value,
}

impl Review<'_> {
    fn leaf(&mut self, stage: &str, kind: &str, mut args: Value) -> Value {
        args["blocked_review_dispatch"] = self.reservation.clone();
        let key = format!("{}/blocked-review/{stage}", self.key);
        match self.state.call(key, kind.to_owned(), args) {
            Call::Answer(value) => value,
            Call::ReadReceipt(_) => unreachable!("blocked review does not use native exec"),
        }
    }

    fn set(&mut self, stage: &str, start: &Start, change: Value) -> Value {
        let args = json!({
            "tool": "goal_set", "onCut": "repeat",
            "args": {"topic": start.topic, "id": start.id, "me": start.me, "blockedReview": change},
        });
        // The claim and apply operations compare the exact episode and lease. A
        // repeated apply cannot overwrite a stale item or create its split twice.
        for attempt in 1..=5 {
            if attempt > 1 {
                let wait = self.leaf(
                    &format!("{stage}/{attempt}/pause"),
                    "sleep",
                    json!({"value": 30_000}),
                );
                if wait["done"] != true {
                    return wait;
                }
            }
            let result = self.leaf(&format!("{stage}/{attempt}"), "herder", args.clone());
            if result["done"] != true || result["ok"] == true || attempt == 5 {
                return result;
            }
        }
        unreachable!("the last attempt always returns")
    }

    fn log(&mut self, stage: &str, start: &Start, error: &Value) -> Value {
        let detail: String = error
            .as_str()
            .unwrap_or("unknown error")
            .chars()
            .take(300)
            .collect();
        self.leaf(
            stage,
            "log",
            json!({"value": format!("blocked review {}/{}: {detail}", start.topic, start.id)}),
        )
    }

    fn run(&mut self, start: &Start) -> Value {
        let claimed = self.set(
            "claim",
            start,
            json!({"revision": start.revision, "repository": start.repository}),
        );
        if claimed["done"] != true {
            return claimed;
        }
        if claimed["ok"] != true {
            return self.log("claim-error", start, &claimed["error"]);
        }
        if claimed["value"]["review"].is_null() {
            return claimed;
        }
        let Ok(brief) = serde_json::from_value::<Brief>(claimed["value"]["review"].clone()) else {
            return self.log("brief-error", start, &json!("invalid review brief"));
        };

        // Read independent pulls in parallel, retaining the original order in the brief.
        let pulls: Vec<_> = brief
            .pulls
            .iter()
            .take(8)
            .enumerate()
            .map(|(index, url)| {
                (
                    url,
                    self.leaf(
                        &format!("pull/{index}"),
                        "git",
                        json!({"op": "pull", "url": url}),
                    ),
                )
            })
            .collect();
        if let Some((_, waiting)) = pulls.iter().find(|(_, value)| value["done"] != true) {
            return waiting.clone();
        }
        let facts: Vec<_> = pulls
            .into_iter()
            .map(|(url, value)| {
                if value["ok"] == true {
                    value["value"].clone()
                } else {
                    json!({"url": url, "state": "unknown"})
                }
            })
            .collect();
        let prompt = format!("{}\n\nGitHub observations:\n{}", brief.prompt, json!(facts));

        let judged = self.ask(start, &brief, &prompt);
        if judged["done"] != true {
            return judged;
        }
        let answer = if judged["ok"] == true {
            judged["value"].clone()
        } else {
            let logged = self.log("ask-error", start, &judged["error"]);
            if logged["done"] != true {
                return logged;
            }
            json!({"action": "retry", "note": "Не удалось получить решение от модели. Herder проверит дело снова."})
        };
        let applied = self.set(
            "apply",
            start,
            json!({"revision": brief.revision, "answer": answer}),
        );
        if applied["done"] == true && applied["ok"] != true {
            return self.log("apply-error", start, &applied["error"]);
        }
        applied
    }

    fn ask(&mut self, start: &Start, brief: &Brief, prompt: &str) -> Value {
        let route = &start.route[..start.route.len().min(3)];
        let mut previous = None;
        let mut last = json!({"done": true, "ok": false, "error": "empty blocked review route"});
        for (index, place) in route.iter().enumerate() {
            for attempt in 1.. {
                let stage = format!("ask/{index}/{attempt}");
                let result = self.leaf(&stage, "agent.ask", json!({
                    "instance": place.instance, "model": place.model, "cwd": start.folder,
                    "prompt": prompt, "schema": brief.schema, "questions": false,
                    "max_ms": 150_000, "schema_retries": 0, "retries": 0,
                    "attempt": attempt, "has_fallback": index + 1 < route.len(), "continue_key": previous,
                }));
                if result["done"] != true || result["ok"] == true {
                    return result;
                }
                let next_model = route.get(index + 1).and_then(|next| next.model.as_deref());
                let step = after_failure(&result["error"], next_model);
                last = result;
                previous = Some(format!("{}/blocked-review/{stage}", self.key));
                match step {
                    Failure::RetryPlace => continue, // A bounded busy retry authorised by the dispatcher.
                    Failure::Fallback => break,
                    Failure::Stop => return last,
                }
            }
        }
        last
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Failure {
    RetryPlace,
    Fallback,
    Stop,
}

fn after_failure(error: &Value, next_model: Option<&str>) -> Failure {
    let Some(text) = error.as_str() else {
        return Failure::Stop;
    };
    if text.starts_with("schema") {
        return Failure::Fallback;
    }
    let Some(failure) = text
        .strip_prefix("workflow_ask:")
        .and_then(|json| serde_json::from_str::<Value>(json).ok())
    else {
        return Failure::Stop;
    };
    match failure["action"].as_str() {
        Some("retry") => Failure::RetryPlace,
        Some("fallback") => Failure::Fallback,
        Some("model_fallback")
            if next_model.is_some_and(|model| model.to_ascii_lowercase().starts_with("gpt-")) =>
        {
            Failure::Fallback
        }
        _ => Failure::Stop,
    }
}

#[cfg(test)]
mod tests;
