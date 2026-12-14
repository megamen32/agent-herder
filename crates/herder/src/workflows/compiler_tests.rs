use super::*;

#[test]
fn preflight_preserves_forbidden_calls_and_order() {
    for (source, expected) in [
        ("return Date.now()", Some("Date.now is unavailable in workflows; use now()")),
        ("return Math.random()", Some("Math.random is unavailable in workflows")),
        ("setTimeout(f, 1)", Some("timers are unavailable in workflows; use sleep()")),
        ("setInterval(f, 1)", Some("timers are unavailable in workflows; use sleep()")),
        ("return now()", None),
        ("setTimeout(f, 1); Date.now()", Some("Date.now is unavailable in workflows; use now()")),
    ] { assert_eq!(preflight(source), expected); }
}
