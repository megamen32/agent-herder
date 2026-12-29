use super::*;
use crate::application::coordination::channel::{fold, gains, offers};

const ROOT: &str = r#"{"type":"task","id":"g","level":"goal","from":"a","text":"Grow","gain":"owner","at":"2026-01-01"}
"#;

#[test]
fn decisions_follow_changes_below() {
    let assess = |file: &str, now| {
        let c = fold(file);
        need(&c, &c.tasks["g"], now)
    };
    let now = parse_due("2026-01-02").unwrap();
    assert!(matches!(assess(ROOT, now), Need::Decide { .. }));
    for state in ["done", "blocked", "open"] {
        let file = format!("{ROOT}{{\"type\":\"task\",\"id\":\"x\",\"parent\":\"G\",\"text\":\"x\",\"from\":\"a\",\"state\":\"{state}\",\"at\":\"2026-01-02\"}}\n");
        assert_eq!(assess(&file, now) == Need::Moving, state == "open");
        assert!(matches!(assess(&file, now + QUIET_MS), Need::Decide { .. }));
        let decided = file + r#"{"type":"task","id":"g","from":"a","note":"decided","at":"2026-01-03"}
"#;
        assert_eq!(assess(&decided, now + QUIET_MS), Need::Moving);
        let more = decided + r#"{"type":"task","id":"y","from":"a","text":"next","parent":"g","at":"2026-01-04"}"#;
        assert_eq!(assess(&more, now + 2 * QUIET_MS), Need::Moving);
    }
}

#[test]
fn nested_decision_and_invalid_links() {
    let c = fold(&format!("{ROOT}{}", r#"{"type":"task","id":"d","from":"a","text":"Reach","parent":"g","level":"direction"}
{"type":"task","id":"x","from":"a","text":"try","parent":"d","state":"blocked"}
{"type":"task","id":"a","from":"a","text":"a","parent":"b"}
{"type":"task","id":"b","from":"a","text":"b","parent":"a"}
{"type":"task","id":"z","from":"a","text":"z","parent":"missing"}"#));
    assert_eq!(need(&c, &c.tasks["g"], 0), Need::Moving);
    assert!(matches!(need(&c, &c.tasks["d"], 0), Need::Decide { .. }));
    assert_eq!(gains(&c)["x"], Gain::Owner);
    assert_eq!(purpose(&c, &c.tasks["x"]).unwrap(), "What it is for: Grow > Reach");
    assert_eq!(offers(&c, "m", 0).len(), 3);
    assert!(hint(&c, &c.tasks["a"]).unwrap().contains("circle"));
    assert!(hint(&c, &c.tasks["z"]).unwrap().contains("missing"));
}
