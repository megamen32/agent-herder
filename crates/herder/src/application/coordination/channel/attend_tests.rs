use super::super::parse::fold;
use super::*;

const HOUR: i64 = 60 * 60 * 1000;
const NOW: i64 = 100 * HOUR;

fn at(hour: i64) -> String {
    crate::application::coordination::timestamp(hour * HOUR)
}

fn item(id: &str, state: &str, hour: i64) -> String {
    format!(r#"{{"type":"task","from":"b","id":"{id}","text":"x","state":"{state}","assignee":"b","at":"{}"}}"#, at(hour))
}

fn says(tag: &str, hour: i64) -> String {
    format!(r#"{{"from":"b","text":"x","tag":"{tag}","at":"{}"}}"#, at(hour))
}

fn joined(hour: i64) -> String {
    format!(r#"{{"type":"join","from":"b","session":"session:b","at":"{}"}}"#, at(hour))
}

/// Of `b` in topic `t`, whose lines are the first ones, with the lines of topic `other`.
fn finished(t: &[String], other: &[String]) -> Option<Finished> {
    let (channel, other) = (fold(&t.join("\n")), fold(&other.join("\n")));
    let work = Work::of("t", &channel).join(&Work::of("other", &other));
    work.finished(&channel, &channel.members["b"], NOW)
}

#[test]
fn work_in_hand_or_a_letter_of_the_last_day_keeps_a_session_at_work() {
    // (lines, finished)
    for (lines, done) in [
        (vec![], true),
        (vec![item("i", "active", 80)], false),
        (vec![item("i", "blocked", 80)], false),
        (vec![item("i", "active", 70)], true),
        (vec![item("i", "active", 70), says("report", 80)], false),
        (vec![item("i", "done", 95)], true),
        (vec![item("i", "cancelled", 95)], true),
        (vec![item("i", "done", 95), item("k", "active", 90)], false),
        (vec![item("i", "done", 95), says("report", 95)], true),
        (vec![item("i", "done", 95), says("question", 96)], false),
        (vec![item("i", "done", 95), says("important", 96)], false),
        (vec![item("i", "done", 95), says("report", 97)], false),
        (vec![says("report", 90)], false),
        (vec![says("report", 70)], true),
    ] {
        let lines: Vec<String> = [joined(10)].into_iter().chain(lines).collect();
        assert_eq!(finished(&lines, &[]).is_some(), done, "{lines:?}");
    }
    assert!(finished(&[r#"{"type":"join","from":"b","session":"session:b"}"#.into()], &[]).is_none(), "nothing is known");
}

#[test]
fn an_item_counts_in_whatever_topic_it_is() {
    let work = |state: &str| [joined(10), item("i", state, 95)];
    assert!(finished(&[joined(10)], &work("active")).is_none());
    assert!(finished(&[joined(90)], &work("done")).is_some());
    let by_name = [item("i", "active", 95)];
    assert!(finished(&[joined(10)], &by_name).is_none(), "a topic that knows only the member id");
}

#[test]
fn who_follows_an_item_or_declared_an_area_hears_of_it() {
    let followed = |state: &str| format!(
        r#"{{"type":"task","from":"b","id":"k","text":"x","follow":true,"state":"{state}","assignee":"c","at":"{}"}}"#, at(96));
    let done = |state: &str| finished(&[joined(10), item("i", "done", 95), followed(state)], &[]).is_some();
    assert!(!done("active") && !done("done"));
    let area = r#"{"type":"join","from":"b","areas":["*"]}"#.to_owned();
    assert!(finished(&[joined(10), area], &[]).is_none());
}

/// Live 28.12: `lhc-reborn` closed an item of its own at 06:07, a worker closed
/// another one it had filed at 06:08 (letter 301) and one more at 06:29 (letter
/// 306), and both letters woke the coordinator instead.
#[test]
fn whoever_filed_an_item_hears_that_it_was_closed() {
    let line = |from: &str, id: &str, state: &str, hour: i64| format!(
        r#"{{"type":"task","from":"{from}","id":"{id}","text":"x","state":"{state}","at":"{}"}}"#, at(hour));
    let filed = |id: &str, state: &str, hour: i64| [line("b", id, "open", 70), line("w", id, "active", 71), line("w", id, state, hour)].join("\n");
    let nobody = |hour: i64| line("w", "a", "done", hour).replace("\"at\"", "\"assignee\":\"\",\"at\"");
    let own = || item("own", "done", 99);
    // (lines, finished)
    for (lines, done) in [
        (vec![filed("a", "done", 98)], false),
        (vec![filed("a", "done", 98), own()], false),
        (vec![line("b", "a", "open", 70), nobody(98), own()], false),
        (vec![filed("a", "done", 98), own(), filed("k", "active", 98)], false),
        (vec![filed("a", "done", 90), own()], true),
        (vec![filed("a", "done", 90), own(), filed("k", "active", 80)], false),
        (vec![filed("a", "done", 90), own(), filed("k", "active", 72)], true),
    ] {
        let lines: Vec<String> = [joined(10)].into_iter().chain(lines).collect();
        assert_eq!(finished(&lines, &[]).is_some(), done, "{lines:?}");
        assert_eq!(finished(&[joined(10)], &lines).is_some(), done, "in another topic: {lines:?}");
    }
}

#[test]
fn a_role_is_work_until_its_term_ends() {
    let role = |until: i64| format!(r#"{{"type":"address","from":"b","name":"coordinator","kind":"role","holder":"b","untilMs":{until}}}"#);
    assert!(finished(&[joined(10), role(NOW + 1)], &[]).is_none());
    assert!(finished(&[joined(10), role(NOW)], &[]).is_some());
}

#[test]
fn a_session_that_takes_no_letters_has_finished() {
    let refused = |why: &str| format!(r#"{{"type":"wake","from":"b","upTo":0,"failed":"{why}"}}"#);
    assert!(finished(&[joined(99), refused("cloud_session_archived")], &[]).is_some());
    assert!(finished(&[joined(99), refused("runner_busy")], &[]).is_none());
}

#[test]
fn the_lead_is_the_coordinator_of_the_project_of_the_last_item() {
    let lead = |who: &str, until: i64| format!(r#"{{"type":"address","from":"{who}","name":"coordinator","kind":"role","holder":"{who}","untilMs":{until}}}"#);
    let of = |line: String| finished(&[joined(10)], &[joined(10), item("i", "done", 95), line]).unwrap().lead;
    assert_eq!(of(lead("boss", NOW + 1)).as_deref(), Some("coordinator@other"));
    assert_eq!(of(lead("boss", NOW)), None);
    let boss = r#"{"type":"join","from":"boss","session":"session:boss"}"#;
    let known = finished(&[joined(10)], &[joined(10), boss.into(), item("i", "done", 95), lead("boss", NOW + 1)]).unwrap();
    assert_eq!(known.lead_is.as_deref(), Some("session:boss"));
}
