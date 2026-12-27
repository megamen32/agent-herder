//! One payload-free diagnostic for a slow or large persistent stdio call.

#[derive(Default)]
pub(super) struct Timing {
    pub queue_ms: u128,
    pub startup_ms: u128,
    pub wire_ms: u128,
    pub max_reply_bytes: Option<usize>,
    pub ok: bool,
}

pub(super) fn line(_tool: &str, _lane: &str, _timing: &Timing) -> Option<String> {
    None
}

#[test]
fn slow_or_large_calls_show_where_the_time_and_bytes_went() {
    for (tool, lane, timing, expected) in [
        ("browser_cdp", "main", Timing { queue_ms: 800, startup_ms: 200, wire_ms: 1000, max_reply_bytes: Some(17), ok: true },
         Some("chatgpt bridge stdio tool=browser_cdp lane=main queue_ms=800 startup_ms=200 wire_ms=1000 max_reply_bytes=17 ok=true")),
        ("browser_tabs", "quick", Timing { wire_ms: 30_000, ..Timing::default() },
         Some("chatgpt bridge stdio tool=browser_tabs lane=quick queue_ms=0 startup_ms=0 wire_ms=30000 max_reply_bytes=none ok=false")),
        ("browser_script_events", "main", Timing { wire_ms: 12, max_reply_bytes: Some(131_072), ok: true, ..Timing::default() },
         Some("chatgpt bridge stdio tool=browser_script_events lane=main queue_ms=0 startup_ms=0 wire_ms=12 max_reply_bytes=131072 ok=true")),
        ("browser_cdp", "main", Timing { wire_ms: 1999, max_reply_bytes: Some(131_071), ok: true, ..Timing::default() }, None),
    ] {
        assert_eq!(line(tool, lane, &timing).as_deref(), expected);
    }
}
