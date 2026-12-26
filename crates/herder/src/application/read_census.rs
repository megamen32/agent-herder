//! Who reads the sessions: one log line per minute with the number of message reads per caller. A flood of reads (live 23.12:
//! one pass over ~36 chats every minute on one profile) has no name in the runner's log; the caller does.
use std::{collections::BTreeMap, sync::Mutex};

#[derive(Default)]
pub struct Census {
    minute: u64,
    counts: BTreeMap<String, u32>,
}

impl Census {
    /// Counts one read of `key` at `now_ms`; when a new minute begins, the line of the minute that ended (if it had reads).
    pub fn note(&mut self, key: &str, now_ms: u64) -> Option<String> {
        let minute = now_ms / 60_000;
        let ended = (minute != self.minute && !self.counts.is_empty()).then(|| line(&self.counts));
        if minute != self.minute {
            self.minute = minute;
            self.counts.clear();
        }
        *self.counts.entry(key.to_owned()).or_insert(0) += 1;
        ended
    }
}

fn line(counts: &BTreeMap<String, u32>) -> String {
    let mut top: Vec<(&String, &u32)> = counts.iter().collect();
    top.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
    let total: u32 = counts.values().sum();
    let shown: Vec<String> = top.iter().take(6).map(|(key, n)| format!("{key}={n}")).collect();
    format!("reads: {total} session reads in a minute from {} callers: {}", counts.len(), shown.join(" "))
}

static CENSUS: Mutex<Option<Census>> = Mutex::new(None);

/// The line to log for a read by `key` now, if a minute just ended.
pub fn record(key: &str, now_ms: u64) -> Option<String> {
    CENSUS.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).get_or_insert_with(Census::default).note(key, now_ms)
}

/// Internal adapter-read origins are bounded static labels; never include a session ID or text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InternalOrigin {
    CallbackRunning,
    CallbackHistory,
    WatchdogObserve,
    WatchdogHistory,
}

impl InternalOrigin {
    pub fn key(self) -> &'static str {
        match self {
            Self::CallbackRunning => "callback:running",
            Self::CallbackHistory => "callback:history",
            Self::WatchdogObserve => "watchdog:observe",
            Self::WatchdogHistory => "watchdog:history",
        }
    }
}

/// Record one attempted read at the admitted adapter boundary. A failed
/// read still costs an attempt; callers must not invoke this for a cache
/// hit, skipped discovery candidate, or refusal before the reader call.
pub fn record_internal(origin: InternalOrigin) {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    if let Some(line) = record(origin.key(), now) {
        crate::application::log_queue::line(line);
    }
}

/// Pure: the census key of a caller: harness, the start of its session id, and the kind of read. No text of any chat.
pub fn key(harness: &str, session: &str, kind: &str) -> String {
    let clean = |text: &str, n: usize| text.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').take(n).collect::<String>();
    format!("{}:{}:{}", clean(harness, 12), clean(session, 8), clean(kind, 10))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_minute_is_reported_when_the_next_one_begins_with_its_busiest_callers_first() {
        let mut census = Census::default();
        for _ in 0..3 {
            assert_eq!(census.note("codex:abc:messages", 60_000 * 5 + 10), None);
        }
        assert_eq!(census.note("web:def:recent", 60_000 * 5 + 20), None);
        let ended = census.note("codex:abc:messages", 60_000 * 6 + 1).expect("the minute ended");
        assert_eq!(ended, "reads: 4 session reads in a minute from 2 callers: codex:abc:messages=3 web:def:recent=1");
        assert_eq!(census.note("x:y:messages", 60_000 * 6 + 2), None, "the new minute is still running");
    }

    #[test]
    fn internal_origins_are_static_distinct_and_do_not_merge_public_counts() {
        let mut census = Census::default();
        census.note(InternalOrigin::CallbackRunning.key(), 60_001);
        census.note(InternalOrigin::CallbackHistory.key(), 60_002);
        census.note(InternalOrigin::CallbackHistory.key(), 60_003);
        census.note(&key("codex", "synthetic", "messages"), 60_004);
        census.note(InternalOrigin::WatchdogObserve.key(), 60_005);
        census.note(InternalOrigin::WatchdogHistory.key(), 60_006);
        assert_eq!(census.note("next", 120_000).unwrap(),
            "reads: 6 session reads in a minute from 5 callers: callback:history=2 callback:running=1 codex:syntheti:messages=1 watchdog:history=1 watchdog:observe=1");
    }

    #[test]
    fn a_caller_is_named_by_short_clean_parts() {
        assert_eq!(key("codex", "session:0123456789abcdef", "messages"), "codex:session0:messages");
        assert_eq!(key("a b\n", "", "x"), "ab::x");
    }
}
