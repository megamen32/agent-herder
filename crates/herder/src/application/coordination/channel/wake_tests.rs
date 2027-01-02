use super::super::{Channel, fold};
use super::*;

fn wakes(lines: &[&str], now_ms: i64) -> Vec<(String, u64, Vec<String>)> {
    let channel: Channel = fold(&lines.join("\n"));
    assert!(channel.skipped.is_empty(), "{:?}", channel.skipped);
    due_wakes(&channel, now_ms)
        .into_iter()
        .map(|w| (w.member, w.up_to, w.letters.into_iter().map(|post| post.from).collect()))
        .collect()
}

const JOIN: &str = r#"{"type":"join","from":"b","session":"s-1"}"#;
const TO_B: &str = r#"{"from":"a","text":"x","to":["b"]}"#;
const WOKEN: &str = r#"{"type":"wake","from":"b","upTo":1,"atMs":1000}"#;
const READ: &str = r#"{"type":"read","from":"b","upTo":1}"#;

#[test]
fn only_terminal_failures_of_waking_letters_tell_the_writer_once_per_member() {
    let topic = format!("{JOIN}\n{}", r#"{"from":"b","text":"why?","tag":"question","to":["a"]}"#);
    for (letter, failure, expected) in [
        (r#"{"from":"a","text":"x","tag":"important","to":["b"]}"#, None, false),
        (r#"{"from":"a","text":"x","tag":"important","to":["b"]}"#, Some("busy"), true),
        (r#"{"from":"a","text":"x","tag":"question","to":["b"]}"#, Some(OUTCOME_UNKNOWN), true),
        (r#"{"from":"a","text":"x","tag":"report","replyTo":1}"#, Some("closed"), true),
        (r#"{"from":"a","text":"x","tag":"report","to":["b"]}"#, Some("closed"), false),
        (r#"{"from":"herder","text":"x","tag":"important","to":["b"]}"#, Some("closed"), false),
        (TO_B, Some("closed"), false),
    ] {
        let file = format!("{topic}\n{letter}");
        let channel = fold(&file);
        let mut wake = due_wakes(&channel, 0).pop().unwrap();
        let lines = failure_lines(&channel, &wake, failure, 1);
        assert_eq!(lines.len(), usize::from(expected), "{letter}");
        if !expected { continue; }
        let restarted = fold(&format!("{file}\n{}", lines[0]));
        let notice = restarted.posts.last().unwrap();
        assert_eq!(notice.to, ["a"]);
        assert!(notice.text.contains(if failure == Some(OUTCOME_UNKNOWN) { "unconfirmed" } else { failure.unwrap() }));
        assert!(failure_lines(&restarted, &wake, Some("another refusal"), 2).is_empty());
        for seen in [r#"{"type":"read","from":"b","upTo":2}"#,
                     r#"{"type":"wake","from":"b","upTo":2,"atMs":1,"given":[2]}"#] {
            assert!(failure_lines(&fold(&format!("{file}\n{seen}")), &wake, failure, 2).is_empty());
        }
        if wake.letters[0].reply_to.is_none() {
            wake.member = "c".into();
            assert_eq!(failure_lines(&restarted, &wake, failure, 2).len(), 1);
        }
    }
}

#[test]
fn only_a_called_member_with_a_session_is_woken() {
    let one = vec![("b".to_owned(), 1, vec!["a".to_owned()])];
    assert_eq!(wakes(&[JOIN, TO_B], 0), one);
    assert_eq!(wakes(&[TO_B], 0), vec![], "no session");
    assert_eq!(wakes(&[JOIN, r#"{"from":"a","text":"all"}"#], 0), vec![]);
    assert_eq!(
        wakes(&[JOIN, r#"{"from":"a","text":"x","to":["c"]}"#], 0),
        vec![]
    );
    assert_eq!(
        wakes(&[JOIN, r#"{"from":"b","text":"x","to":["b"]}"#], 0),
        vec![]
    );
    let stopped = r#"{"type":"join","from":"b","session":""}"#;
    assert_eq!(wakes(&[JOIN, stopped, TO_B], 0), vec![]);
    let own = r#"{"from":"b","text":"q"}"#;
    let reply = r#"{"from":"a","text":"x","replyTo":1}"#;
    assert_eq!(wakes(&[JOIN, own, reply], 0)[0].1, 2);
}

#[test]
fn one_wake_for_one_letter() {
    assert_eq!(wakes(&[JOIN, TO_B, WOKEN], 2000), vec![]);
    assert_eq!(wakes(&[JOIN, TO_B, WOKEN, READ, TO_B], 2000)[0].1, 2);
    assert_eq!(wakes(&[JOIN, TO_B, WOKEN, TO_B], 2000)[0].1, 2);
    assert_eq!(wakes(&[JOIN, TO_B, READ], 0), vec![], "already read");
}

/// A letter that came inside the notice is read: the next one does not wait.
#[test]
fn a_letter_given_in_full_holds_nothing_back() {
    let given = r#"{"type":"wake","from":"b","upTo":1,"atMs":1000,"given":[1]}"#;
    assert_eq!(wakes(&[JOIN, TO_B, given], 2000), vec![]);
    assert_eq!(wakes(&[JOIN, TO_B, given, TO_B], 2000)[0].1, 2);
    let unsure = r#"{"type":"wake","from":"b","upTo":1,"atMs":1000,"unconfirmed":true,"given":[1]}"#;
    assert_eq!(wakes(&[JOIN, TO_B, unsure, TO_B], 2000)[0].1, 2);
    let channel = fold(&[JOIN, TO_B, unsure].join("\n"));
    assert_eq!(unread_for(&channel, "b", 0).len(), 1, "it may not have arrived");
    let partly = r#"{"type":"wake","from":"b","upTo":2,"atMs":1000,"given":[1]}"#;
    let later = wakes(&[JOIN, TO_B, TO_B, partly, TO_B], 2000);
    assert_eq!(later, [("b".into(), 3, vec!["a".into()])], "measured 25.12: it waited up to an hour for the unread one");
    let channel = fold(&[JOIN, TO_B, TO_B, partly].join("\n"));
    let unread: Vec<u64> = unread_for(&channel, "b", 0).iter().map(|post| post.seq).collect();
    assert_eq!(unread, [2]);
}

/// A session that took nothing is asked again with the next letter, at once and
/// with the letters it did not take: it may have opened in the meantime.
#[test]
fn a_refused_letter_goes_again_with_the_next_one() {
    let refused = r#"{"type":"wake","from":"b","upTo":1,"atMs":1000,"failed":"cloud_session_archived"}"#;
    let both = vec!["a".to_owned(), "a".to_owned()];
    assert_eq!(wakes(&[JOIN, TO_B, refused], 2000), vec![], "no new letter, no new knock");
    assert_eq!(wakes(&[JOIN, TO_B, refused, TO_B], 2000), vec![("b".to_owned(), 2, both.clone())]);
    // The first letter may have arrived: it is never sent twice.
    let unsure = r#"{"type":"wake","from":"b","upTo":1,"atMs":900,"unconfirmed":true,"given":[1]}"#;
    let second = r#"{"type":"wake","from":"b","upTo":2,"atMs":1000,"failed":"cloud_session_archived"}"#;
    let lines = [JOIN, TO_B, unsure, TO_B, second, TO_B];
    assert_eq!(wakes(&lines, 2000), vec![("b".to_owned(), 3, both.clone())]);
    // A notice that only named the first letter was not refused either.
    let second_again = second.replace("1000", "1100");
    for named in [
        r#"{"type":"wake","from":"b","upTo":1,"atMs":900}"#,
        r#"{"type":"wake","from":"b","upTo":1,"atMs":900,"unconfirmed":true}"#,
    ] {
        let lines = [JOIN, TO_B, named, TO_B, second, &second_again, TO_B];
        assert_eq!(wakes(&lines, 2000), vec![("b".to_owned(), 3, both.clone())], "{named}");
    }
}

#[test]
fn delivery_outcomes_decide_the_next_step() {
    let after = |failures| {
        Some(Pending {
            failures,
            retry_at_ms: 0,
        })
    };
    let retry = |failures, retry_at_ms| {
        Step::Retry(Pending {
            failures,
            retry_at_ms,
        })
    };
    let gave_up = |reason: &str| Step::Record(Some(reason.into()));
    assert_eq!(after_delivery(None, Ok(()), 5), Step::Record(None));
    assert_eq!(after_delivery(after(3), Ok(()), 5), Step::Record(None));
    assert_eq!(after_delivery(None, Err("busy"), 5), retry(1, 60_005));
    assert_eq!(
        after_delivery(after(4), Err("busy"), 5),
        retry(5, 3_600_005)
    );
    assert_eq!(after_delivery(after(5), Err("busy"), 5), gave_up("busy"));
    assert_eq!(
        after_delivery(None, Err(OUTCOME_UNKNOWN), 5),
        gave_up(OUTCOME_UNKNOWN)
    );
    for denied in [
        "adapter_refused: account_not_allowed: project fixture restricts accounts; unknown account",
        "adapter_refused: account_not_allowed: project fixture takes only another account",
        "account_not_allowed: project fixture restricts accounts; unknown account",
    ] {
        assert_eq!(after_delivery(None, Err(denied), 5), gave_up(denied));
        assert_eq!(after_delivery(after(2), Err(denied), 5), gave_up(denied));
    }
    for transient in ["adapter_refused: busy", "adapter_refused: message mentions account_not_allowed: later"] {
        assert_eq!(after_delivery(None, Err(transient), 5), retry(1, 60_005));
    }
    // The same door stays closed for hours; the next letter tries it again.
    for closed in ["cloud_session_archived", "cloud_session_needs_trusted_device"] {
        assert_eq!(after_delivery(None, Err(closed), 5), gave_up(closed));
    }
}

#[test]
fn a_retry_waits_for_its_time() {
    let pending = Some(Pending {
        failures: 1,
        retry_at_ms: 10,
    });
    assert!(may_try(None, 0));
    assert!(!may_try(pending, 9));
    assert!(may_try(pending, 10));
}

#[test]
fn only_a_breakage_a_question_and_its_answer_wake() {
    let waits = |lines: &[&str]| {
        let waits = due_wakes(&fold(&lines.join("\n")), 0)[0].waits;
        assert!(waits.is_none_or(|waits| waits.news));
        waits.map(|waits| waits.since_ms)
    };
    let letter = |tag: &str, at: &str| {
        format!(r#"{{"from":"a","text":"x","to":["b"],"tag":"{tag}","at":"1970-01-01T00:00:0{at}Z"}}"#)
    };
    for (tag, wakes) in [("question", true), ("important", true), ("report", false), ("plan", false), ("log", false), ("", false)] {
        assert_eq!(waits(&[JOIN, &letter(tag, "2")]).is_none(), wakes, "{tag}");
    }
    assert_eq!(waits(&[JOIN, &letter("plan", "3"), &letter("report", "2")]), Some(2000), "the oldest counts");
    assert_eq!(waits(&[JOIN, &letter("report", "2"), &letter("question", "3")]), None, "all go with the question");
    assert_eq!(waits(&[JOIN, &letter("report", "2").replace("at", "when")]), None, "of unknown age");
    let asked = |tag: &str| format!(r#"{{"from":"b","text":"?","to":["a"],"tag":"{tag}"}}"#);
    for tag in ["report", "log", ""] {
        let answer = letter(tag, "2").replace("\"text\"", "\"replyTo\":1,\"text\"");
        assert_eq!(waits(&[JOIN, &asked("question"), &answer]), None, "b stands still until this {tag}");
        for told in ["important", "plan", "report", ""] {
            assert_eq!(waits(&[JOIN, &asked(told), &answer]), Some(2000), "b did not ask by its {told}");
        }
    }
}

#[test]
fn only_a_wake_refused_for_twenty_minutes_is_told() {
    let step = |failures| Step::Retry(Pending { failures, retry_at_ms: 0 });
    assert_eq!([1, 2, 3, 4, 5].map(|n| tell_unreachable(&step(n))), [false, false, false, true, true]);
    assert!(!tell_unreachable(&Step::Record(Some("adapter_refused".into()))));
}

/// Addresses that all name one member — personal, an alias of it and the role
/// it holds — wake that member once: one letter, one addressee.
#[test]
fn several_matching_addresses_wake_one_addressee_once() {
    let people = [
        JOIN,
        r#"{"type":"address","from":"o","name":"btwo","kind":"alias","holder":"b","atMs":1}"#,
        r#"{"type":"address","from":"o","name":"coordinator","kind":"role","holder":"b","untilMs":100000,"atMs":1}"#,
    ];
    let one = vec![("b".to_owned(), 1, vec!["a".to_owned()])];
    let mixed = r#"{"from":"a","text":"x","to":["b","btwo","coordinator"]}"#;
    assert_eq!(wakes(&[&people[..], &[mixed]].concat(), 0), one);
    let twice = r#"{"from":"a","text":"x","to":["b","b"]}"#;
    assert_eq!(wakes(&[JOIN, twice], 0), one, "a repeated address is one address");
}

/// A letter to a group arrives once per addressee; members that share a
/// session get it once under one name.
#[test]
fn a_letter_to_a_group_arrives_once_per_addressee() {
    let other = r#"{"type":"join","from":"c","session":"s-2"}"#;
    let group = r#"{"from":"a","text":"x","to":["b","c"]}"#;
    let each = vec![("b".to_owned(), 1, vec!["a".to_owned()]), ("c".to_owned(), 1, vec!["a".to_owned()])];
    assert_eq!(wakes(&[JOIN, other, group], 0), each);
    let doubled = r#"{"from":"a","text":"x","to":["b","c","b","c"]}"#;
    assert_eq!(wakes(&[JOIN, other, doubled], 0), each, "repeats in the group change nothing");
    let solo = vec![("b".to_owned(), 1, vec!["a".to_owned()])];
    let shared = r#"{"type":"join","from":"c","session":"s-1"}"#;
    assert_eq!(wakes(&[JOIN, shared, group], 0), solo, "one session, one wake");
}
