use super::{Account, Call, HOUR_MS, WEEK_MS, Week};
use crate::application::limit_history::Tokens;
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// Reference prices used by the owner's independent reader, in USD per
/// million tokens. This is a comparison index, not a subscription meter
/// or a routing price. Route advice uses its own observed quotes.
pub(super) fn reference_usd(model: &str, tokens: Tokens) -> f64 {
    let family = if model.contains("sonnet") {
        0.6
    } else if model.contains("haiku") {
        0.2
    } else {
        1.0
    };
    let price = [4., 20., 0.2, 8.];
    tokens
        .into_iter()
        .zip(price)
        .map(|(n, price)| n as f64 * price * family / 1_000_000.)
        .sum()
}

#[derive(Default)]
struct Total {
    dollars: f64,
    calls: u64,
    starts: Tokens,
    results: u64,
    output: u64,
    context: u64,
}

impl Total {
    fn call(&mut self, call: &Call) {
        let [input, _, read, write] = call.tokens;
        self.dollars += reference_usd(&call.model, call.tokens);
        self.calls += 1;
        for (total, tokens) in self.starts.iter_mut().zip(call.tokens) {
            *total = total.saturating_add(tokens);
        }
        self.context = self
            .context
            .max(input.saturating_add(read).saturating_add(write));
    }

    fn result(&mut self, output: u64) {
        self.results += 1;
        self.output += output;
    }

    fn value(&self) -> Value {
        json!({"referenceApiUsd":self.dollars, "requests":self.calls,
            "inputTokens":self.starts[0], "assistantStartOutputTokens":self.starts[1], "resultsWithUsage":self.results,
            "cacheReadInputTokens":self.starts[2], "cacheCreationInputTokens":self.starts[3],
            "resultOutputTokens":self.output, "maxContextTokens":self.context})
    }
}

fn ranked(totals: BTreeMap<&str, Total>, field: &str, observed: f64) -> Vec<Value> {
    let mut rows: Vec<_> = totals.into_iter().collect();
    rows.sort_by(|a, b| {
        b.1.dollars
            .total_cmp(&a.1.dollars)
            .then_with(|| a.0.cmp(b.0))
    });
    rows.into_iter()
        .map(|(key, total)| {
            let mut row = total.value();
            row[field] = json!(key);
            if observed > 0. {
                row["percentOfObservedCost"] = json!(total.dollars / observed * 100.);
            }
            row
        })
        .collect()
}

pub(crate) fn current_week(week: Option<Week>, now: i64) -> Option<Week> {
    week.filter(|w| w.observed <= now && now < w.reset && w.reset - WEEK_MS <= now)
}

pub(crate) fn week_start(week: Option<Week>, now: i64) -> i64 {
    week.map_or(now, |w| w.reset) - WEEK_MS
}

pub(crate) fn usage(
    account: &Account,
    from: i64,
    now: i64,
    reading: Option<Week>,
    top: usize,
    hourly: bool,
) -> Value {
    let mut total = Total::default();
    let mut hours = BTreeMap::<i64, Total>::new();
    let mut projects = BTreeMap::<&str, Total>::new();
    let mut models = BTreeMap::<&str, Total>::new();
    let mut sessions = BTreeMap::<&str, Total>::new();
    let mut project_of = BTreeMap::<&str, &str>::new();
    let mut short_history = 0;
    for (session, thread) in &account.threads {
        if thread.from > from {
            short_history += 1;
        }
        let session = session.as_str();
        let project = thread.project.as_str();
        project_of.insert(session, project);
        for call in thread
            .calls
            .values()
            .filter(|c| (from..=now).contains(&c.at))
        {
            total.call(call);
            if hourly {
                hours
                    .entry(call.at - call.at.rem_euclid(HOUR_MS))
                    .or_default()
                    .call(call);
            }
            sessions.entry(session).or_default().call(call);
            projects.entry(project).or_default().call(call);
            models.entry(&call.model).or_default().call(call);
        }
        for result in thread
            .results
            .values()
            .filter(|r| (from..=now).contains(&r.at))
        {
            total.result(result.output);
            if hourly {
                hours
                    .entry(result.at - result.at.rem_euclid(HOUR_MS))
                    .or_default()
                    .result(result.output);
            }
            sessions.entry(session).or_default().result(result.output);
            projects.entry(project).or_default().result(result.output);
        }
    }
    let mut sessions = ranked(sessions, "session", total.dollars);
    let count = sessions.len();
    sessions.truncate(top);
    for row in &mut sessions {
        let project = row["session"]
            .as_str()
            .and_then(|id| project_of.get(id))
            .copied();
        row["project"] = json!(project);
    }
    let limit = reading.map(|r| {
        let start = week_start(Some(r), now);
        let mark = (now - start) as f64 * 100. / WEEK_MS as f64;
        json!({"usedPercent":r.used_percent, "timeMarkPercent":mark, "weekBeganMs":start,
            "resetsAtMs":r.reset, "readAtMs":r.observed})
    });
    let hours: Vec<_> = hours
        .into_iter()
        .map(|(at, sum)| {
            let mut row = sum.value();
            row["fromMs"] = json!(at);
            row
        })
        .collect();
    let projects = ranked(projects, "project", total.dollars);
    let projects_total = projects.len();
    let mut value = json!({"source":"claude-web", "fromMs":from, "toMs":now, "attemptedAtMs":account.attempted,
    "limit":limit, "counted":total.value(), "sessions":sessions, "sessionsTotal":count,
    "models":ranked(models, "model", total.dollars), "projectsTotal":projects_total,
    "projects":projects.into_iter().take(if hourly { usize::MAX } else { 10 }).collect::<Vec<_>>(),
    "coverage":{"inventoryUnavailable":account.inventory_unavailable,"throughMs":account.threads.values().filter_map(|t| t.through).min(),"unreadProjects":account.unread_projects,
        "unreadSessions":account.unread_sessions,"sessionsWithShortHistory":short_history},
    "notes":[
        "Duet rooms, trusted-device-only projects, other machines and sessions outside joined projects are not counted.",
        "The weekly percentage, when present, is the provider's whole-account reading, not the share attributable to these events. No per-model subscription conversion is assumed.",
        "referenceApiUsd uses the independent reader's prices and assistant-start usage. It is not a bill.",
        "Result events report turn output separately. Missing or unfinished turns and results without usage are not counted there. A result is not another API call, and its cumulative per-model fields are not used."
    ]});
    if hourly {
        value["hours"] = json!(hours);
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reference_prices_apply_to_all_four_token_buckets() {
        assert_eq!(reference_usd("claude-opus", [1_000_000; 4]), 32.2);
        assert!((reference_usd("claude-haiku", [1_000_000; 4]) - 6.44).abs() < 1e-9);
        assert!((reference_usd("claude-sonnet", [1_000_000; 4]) - 19.32).abs() < 1e-9);
    }

    #[test]
    fn only_a_current_explicit_oauth_week_gets_a_percentage() {
        let now = 1_798_621_200_000;
        let reset = "2027-01-02T21:00:00Z";
        let week = Week::from_oauth(
            &json!({"seven_day":{"resets_at":reset,"utilization":70.}}),
            now,
        );
        let matched = current_week(week, now).unwrap();
        assert_eq!(week_start(Some(matched), now), now - WEEK_MS / 2);
        assert_eq!(week_start(None, now), now - WEEK_MS);
        let answer = usage(
            &Account::default(),
            week_start(Some(matched), now),
            now,
            Some(matched),
            5,
            false,
        );
        assert_eq!(answer["limit"]["usedPercent"], 70.0);
        assert_eq!(answer["limit"]["timeMarkPercent"], 50.0);
        assert!(current_week(week, now + WEEK_MS).is_none());
        assert!(
            Week::from_oauth(
                &json!({"seven_day":{"resets_at":reset,"utilization":-1}}),
                now
            )
            .is_none()
        );
        assert!(
            Week::from_oauth(
                &json!({"seven_day":{"resets_at":null,"utilization":70}}),
                now
            )
            .is_none()
        );
    }
}
