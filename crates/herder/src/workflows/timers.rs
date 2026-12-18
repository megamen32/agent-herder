use super::*;
#[cfg(test)]
#[path = "timers_tests.rs"]
mod tests;

pub(super) fn timer_deadlines(pending: &[PendingCall], previous: Option<&Value>, due_at: Option<u64>, now: u64) -> BTreeMap<String, u64> {
    let timers: Vec<_> = pending.iter().filter(|call| call.kind == "sleep"
        || (call.kind == "wait" && call.args["kind"] == "timer")).collect();
    timers.iter().map(|call| {
        let saved = previous.and_then(|previous| {
            previous["timer_deadlines"][&call.key].as_u64().or_else(|| {
                previous["pending"].as_array()
                    .filter(|calls| calls.iter().any(|saved| saved["key"] == call.key && saved["kind"] == call.kind))
                    .and_then(|_| previous["due_at"].as_u64())
            })
        });
        let delay = if call.kind == "sleep" { call.args["value"].as_u64() } else { call.args["delayMs"].as_u64() }.unwrap_or(0);
        let initial = if timers.len() == 1 { due_at } else { None }.unwrap_or_else(|| now.saturating_add(delay));
        (call.key.clone(), saved.unwrap_or(initial))
    }).collect()
}
