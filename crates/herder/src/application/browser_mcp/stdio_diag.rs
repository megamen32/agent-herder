//! One payload-free diagnostic for a slow or large persistent stdio call.

#[derive(Default)]
pub(super) struct Timing {
    pub queue_ms: u128,
    pub startup_ms: u128,
    pub wire_ms: u128,
    pub max_reply_bytes: Option<usize>,
    pub ok: bool,
}

/// Keep ordinary small replies quiet; a large fast reply can precede a later stall.
pub(super) fn line(tool: &str, lane: &str, timing: &Timing) -> Option<String> {
    let total = timing.queue_ms.saturating_add(timing.startup_ms).saturating_add(timing.wire_ms);
    if total < 2_000 && timing.max_reply_bytes.is_none_or(|n| n < 128 * 1024) {
        return None;
    }
    let tool = if tool.starts_with("browser_") && tool.len() <= 64
        && tool.bytes().all(|b| b.is_ascii_lowercase() || b == b'_') { tool } else { "other" };
    let bytes = timing.max_reply_bytes.map_or_else(|| "none".to_owned(), |n| n.to_string());
    Some(format!("chatgpt bridge stdio tool={tool} lane={lane} queue_ms={} startup_ms={} wire_ms={} max_reply_bytes={bytes} ok={}",
        timing.queue_ms, timing.startup_ms, timing.wire_ms, timing.ok))
}

/// Emit after the lane guard is released, including early errors; no payload is retained.
pub(super) struct Trace<'a> {
    tool: &'a str,
    lane: &'static str,
    pub timing: Timing,
    pub wire_started: Option<std::time::Instant>,
}

impl<'a> Trace<'a> {
    pub(super) fn new(tool: &'a str, lane: &'static str) -> Self {
        Self { tool, lane, timing: Timing::default(), wire_started: None }
    }
}

impl Drop for Trace<'_> {
    fn drop(&mut self) {
        self.timing.wire_ms = self.wire_started.map_or(0, |t| t.elapsed().as_millis());
        if let Some(line) = line(self.tool, self.lane, &self.timing) {
            crate::adapters::chatgpt::diag_emit(&line);
        }
    }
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
