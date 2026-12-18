use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Target {
    pub session_ref: String,
    pub interval_secs: Option<u64>,
    pub cooldown_secs: Option<u64>,
}

pub(super) enum Targets {
    Auto,
    Explicit(Vec<Target>),
}

impl Targets {
    /// Whether the watchdog checks this session at all. A session it never
    /// checks is never continued, so its callbacks must not be held back.
    pub fn covers(&self, session: &str) -> bool {
        match self {
            Targets::Auto => true,
            Targets::Explicit(targets) => targets.iter().any(|t| t.session_ref == session),
        }
    }
}

pub(super) fn parse_targets(raw: &str) -> Option<Targets> {
    match raw.trim() {
        "auto" | r#""auto""# => Some(Targets::Auto),
        _ => serde_json::from_str(raw).ok().map(Targets::Explicit),
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Sample<'a> {
    pub harness: &'a str,
    pub status: Option<&'a str>,
    pub held: bool,
    pub question: bool,
    pub pending: bool,
    /// Auto-continue applies to this session, so a finished turn needs a look.
    pub continuation: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Selection {
    Skip,
    Track(u64),
    Defer(u64),
    Inspect,
}

pub(super) fn select(auto: bool, sample: Sample<'_>, now: u64, interval: u64) -> Selection {
    let caps = crate::adapters::ahap_dispatch::manifest::caps(sample.harness);
    if !(caps.single_turn || caps.idle_continuation) || sample.held || sample.question {
        Selection::Skip
    } else if caps.idle_continuation && sample.status == Some("running") && sample.continuation {
        Selection::Track(now.saturating_add(crate::domain::auto_continue::POLL))
    } else if caps.idle_continuation && (!sample.continuation || sample.status != Some("idle")) {
        Selection::Defer(now.saturating_add(crate::domain::auto_continue::POLL))
    } else if auto && !sample.pending && sample.status != Some("running") && !sample.continuation {
        Selection::Defer(now.saturating_add(interval))
    } else {
        // Reconcile an existing interrupt even if the page has since gone idle.
        Selection::Inspect
    }
}

// Each sorted queue gets its own budget so blocked handoffs cannot starve new work.
pub(super) fn batch(mut rows: Vec<String>, after: &str) -> Vec<String> {
    let start = rows.partition_point(|id| id.as_str() <= after);
    rows.rotate_left(start);
    rows.truncate(4);
    rows
}

#[test]
fn watchdog_idle_port_never_enters_interrupt_policy() {
    for (status, expected) in [
        ("running", Selection::Track(20)),
        ("idle", Selection::Inspect),
        ("unknown", Selection::Defer(20)),
    ] {
        for auto in [true, false] {
            let sample = Sample {
                harness: "opencode",
                status: Some(status),
                held: false,
                question: false,
                pending: false,
                continuation: true,
            };
            assert_eq!(select(auto, sample, 10, 20), expected);
        }
    }
}

#[test]
fn watchdog_selection() {
    use Selection::*;
    for (harness, status, held, question, expected) in [
        ("chatgpt", Some("running"), false, false, Inspect),
        ("codex", Some("running"), false, false, Skip),
        ("unknown", Some("running"), false, false, Skip),
        ("chatgpt", Some("idle"), false, false, Defer(30)),
        ("chatgpt", Some("unknown"), false, false, Defer(30)),
        ("chatgpt", Some("busy"), false, false, Defer(30)),
        ("chatgpt", None, false, false, Defer(30)),
        ("chatgpt", Some("running"), true, false, Skip),
        ("chatgpt", Some("running"), false, true, Skip),
    ] {
        for auto in [true, false] {
            for pending in [true, false] {
                for continuation in [true, false] {
                    // A session that continues on its own is inspected even at rest.
                    let wanted = match expected {
                        Defer(_) if pending || !auto || continuation => Inspect,
                        other => other,
                    };
                    let sample = Sample {
                        harness,
                        status,
                        held,
                        question,
                        pending,
                        continuation,
                    };
                    assert_eq!(
                        select(auto, sample, 10, 20),
                        wanted,
                        "{sample:?} auto={auto}"
                    );
                }
            }
        }
    }
    for raw in ["auto", r#""auto""#] {
        assert!(matches!(parse_targets(raw), Some(Targets::Auto)));
    }
    assert!(matches!(parse_targets("[]"), Some(Targets::Explicit(v)) if v.is_empty()));
}

#[test]
fn only_listed_sessions_are_covered_unless_auto() {
    let listed = parse_targets(r#"[{"session_ref":"session:b"}]"#).unwrap();
    let empty = parse_targets("[]").unwrap();
    for (targets, session, covered) in [
        (&listed, "session:b", true),
        (&listed, "session:a", false),
        (&Targets::Auto, "session:a", true),
        (&empty, "session:a", false),
    ] {
        assert_eq!(targets.covers(session), covered, "{session}");
    }
    assert!(parse_targets("[{}]").is_none());
}

#[test]
fn watchdog_batch_wraps_past_blocked_rows() {
    for (cursor, expected) in [("", "abcd"), ("d", "eabc"), ("z", "abcd")] {
        let rows = "abcde".chars().map(|c| c.to_string()).collect();
        assert_eq!(batch(rows, cursor).concat(), expected);
    }
    assert!(batch(vec![], "").is_empty());
}
