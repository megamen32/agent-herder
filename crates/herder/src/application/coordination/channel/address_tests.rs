use super::super::{Channel, Parsed, due_wakes, fold, parse_line, unread_for};
use super::*;

const T: i64 = 1_000;

fn lines(all: &[&str]) -> Channel {
    let channel = fold(&all.join("\n"));
    assert!(channel.skipped.is_empty(), "skipped {:?}", channel.skipped);
    channel
}

fn role(holder: &str, until: i64, at_ms: i64) -> String {
    format!(
        r#"{{"type":"address","from":"owner","name":"coordinator","kind":"role","holder":"{holder}","untilMs":{until},"atMs":{at_ms}}}"#
    )
}

fn join(me: &str, session: &str) -> String {
    format!(r#"{{"type":"join","from":"{me}","session":"{session}"}}"#)
}

fn to(from: &str, text: &str, target: &str) -> String {
    format!(r#"{{"from":"{from}","text":"{text}","to":["{target}"]}}"#)
}

fn wake(member: &str, up_to: u64, at_ms: i64, given: &[u64]) -> String {
    let given: Vec<String> = given.iter().map(u64::to_string).collect();
    format!(
        r#"{{"type":"wake","from":"{member}","upTo":{up_to},"atMs":{at_ms},"given":[{}]}}"#,
        given.join(",")
    )
}

fn woken(channel: &Channel, now_ms: i64) -> Vec<(String, Vec<u64>)> {
    due_wakes(channel, now_ms)
        .into_iter()
        .map(|wake| (wake.member, wake.letters.iter().map(|post| post.seq).collect()))
        .collect()
}

#[test]
fn normal_name_keeps_letters_and_digits_only() {
    for (name, expect) in [
        ("GPT Admin", "gptadmin"),
        ("Coordinator!", "coordinator"),
        ("Координатор", "coordinator"),
        ("bez-hands 2", "bezhands2"),
        ("", ""),
        (" - ", ""),
    ] {
        assert_eq!(normal_name(name), expect, "{name:?}");
    }
}

#[test]
fn an_address_splits_at_the_last_at_sign() {
    let pair = |role: &str, project: &str| Some((role.to_owned(), project.to_owned()));
    assert_eq!(parse_address("coordinator@bezhands"), pair("coordinator", "bezhands"));
    assert_eq!(parse_address("Coord Inator@Bez Hands"), pair("coordinator", "bezhands"));
    assert_eq!(parse_address("a@b@bez"), pair("ab", "bez"));
    for bad in ["plain", "@bez", "role@", "@", "role@ -"] {
        assert_eq!(parse_address(bad), None, "{bad:?}");
    }
}

#[test]
fn coordinator_is_a_role_before_anyone_held_it() {
    let empty = Channel::default();
    assert_eq!(role_of(&empty, "coordinator"), Some("coordinator"));
    assert_eq!(role_of(&empty, "Coordinator"), Some("coordinator"));
    assert_eq!(role_of(&empty, "coordinator@bezhands"), None, "not bare");
    assert_eq!(role_of(&empty, "reviewer"), None);
    let declared = lines(&[r#"{"type":"address","from":"o","name":"Reviewer","kind":"role","atMs":1}"#]);
    assert_eq!(role_of(&declared, "reviewer"), Some("reviewer"));
    assert_eq!(role_of(&declared, "coordinator"), Some("coordinator"));
    let alias = lines(&[r#"{"type":"address","from":"o","name":"ops","kind":"alias","holder":"a","atMs":1}"#]);
    assert_eq!(role_of(&alias, "ops"), None, "an alias is not a role");
}

#[test]
fn a_member_id_wins_over_an_alias_but_not_over_a_role() {
    let channel = lines(&[
        r#"{"type":"address","from":"o","name":"gpt","kind":"alias","holder":"a","atMs":1}"#,
        r#"{"type":"address","from":"o","name":"coordinator","kind":"role","holder":"b","untilMs":9,"atMs":1}"#,
        r#"{"type":"join","from":"gpt","session":"s"}"#,
    ]);
    assert_eq!(holder_of(&channel, "gpt"), None, "a member with that id answers itself");
    assert_eq!(holder_of(&channel, "coordinator").as_deref(), Some("b"));
    assert_eq!(holder_of(&channel, "ops"), None);
}

#[test]
fn standing_by_time() {
    let mut address = Address { kind: AddressKind::Role, ..Address::default() };
    assert_eq!(standing(&address, T), Standing::Empty);
    address.holder = Some("a".into());
    address.until_ms = Some(2 * T);
    assert_eq!(standing(&address, T), Standing::Live);
    assert_eq!(standing(&address, 2 * T - 1), Standing::Live);
    assert_eq!(standing(&address, 2 * T), Standing::Lapsed, "the term ends at untilMs");
}

#[test]
fn a_role_with_a_holder_needs_its_term() {
    let bad = r#"{"type":"address","from":"o","name":"coordinator","kind":"role","holder":"a","atMs":1}"#;
    assert_eq!(parse_line(bad), Parsed::Invalid);
    let no_from = r#"{"type":"address","from":"","name":"ops","kind":"alias","holder":"a","atMs":1}"#;
    assert_eq!(parse_line(no_from), Parsed::Invalid);
    let no_name = r#"{"type":"address","from":"o","name":"!!","kind":"alias","holder":"a","atMs":1}"#;
    assert_eq!(parse_line(no_name), Parsed::Invalid);
    let given_up = r#"{"type":"address","from":"o","name":"coordinator","kind":"role","atMs":1}"#;
    assert!(matches!(parse_line(given_up), Parsed::Entry(_)));
}

#[test]
fn the_last_address_line_wins() {
    let channel = lines(&[&role("a", 100, 1), &role("b", 200, 2)]);
    assert_eq!(holder_of(&channel, "coordinator").as_deref(), Some("b"));
}

#[test]
fn waiting_survives_a_change_of_holder_and_is_not_repeated_after_a_handled_letter() {
    let channel = lines(&[
        &join("a", "sa"),
        &join("b", "sb"),
        &role("a", 1000, 10),
        &to("x", "one", "coordinator"),
        &wake("a", 1, 20, &[1]),
        &to("x", "two", "coordinator"),
        &role("b", 2000, 30),
    ]);
    let waiting = &channel.addresses["coordinator"].waiting;
    assert_eq!(waiting.iter().copied().collect::<Vec<_>>(), [2], "1 was handled by a");
    assert_eq!(woken(&channel, 40), [("b".to_owned(), vec![2])]);
}

#[test]
fn a_lapsed_holder_keeps_the_letter_waiting_until_it_acts() {
    let channel = lines(&[
        &join("a", "sa"),
        &role("a", 100, 1),
        &to("x", "one", "coordinator"),
        &wake("a", 1, 200, &[1]),
    ]);
    let address = &channel.addresses["coordinator"];
    assert!(address.waiting.contains(&1) && address.offered.contains(&1));
    assert!(woken(&channel, 300).is_empty(), "offered once, not again");
    let acted = lines(&[
        &join("a", "sa"),
        &role("a", 100, 1),
        &to("x", "one", "coordinator"),
        &wake("a", 1, 200, &[1]),
        r#"{"type":"read","from":"a","upTo":1}"#,
    ]);
    assert!(acted.addresses["coordinator"].waiting.is_empty());
}

#[test]
fn a_new_holder_gets_the_waiting_letter_even_past_its_read_mark() {
    let channel = lines(&[
        &join("c", "sc"),
        &to("x", "one", "coordinator"),
        &to("x", "two", "coordinator"),
        r#"{"type":"read","from":"c","upTo":2}"#,
        &role("c", 1000, 5),
    ]);
    let seqs: Vec<u64> = unread_for(&channel, "c", T).iter().map(|post| post.seq).collect();
    assert_eq!(seqs, [1, 2]);
    assert_eq!(woken(&channel, T), [("c".to_owned(), vec![1, 2])]);
}

#[test]
fn one_letter_reaches_one_session_once() {
    let channel = lines(&[
        &join("a", "same"),
        &join("b", "same"),
        r#"{"from":"x","text":"hi","to":["a","b"]}"#,
    ]);
    assert_eq!(woken(&channel, T), [("a".to_owned(), vec![1])], "one batch");
    let recorded = lines(&[
        &join("a", "same"),
        &join("b", "same"),
        r#"{"from":"x","text":"hi","to":["a","b"]}"#,
        &wake("a", 1, 5, &[1]),
    ]);
    assert_eq!(woken(&recorded, T), Vec::<(String, Vec<u64>)>::new(), "after a recorded wake");
}

#[test]
fn a_role_decision_table() {
    let now = 10 * T;
    let req = |me: &'static str, release, owner: Option<&'static str>| RoleRequest {
        topic: "bez",
        role: "coordinator",
        me,
        release,
        owner_said: owner,
        names: vec![],
    };
    let decide = |channel: &Channel, request| decide_role(channel, request, now, "at", "m-1").unwrap();
    let holds = |holder: &str, until| lines(&[&join(holder, "s"), &role(holder, until, 1)]);
    let free = Channel::default();
    let d = decide(&free, req("a", false, None));
    assert_eq!((d.status, d.holder.as_deref(), d.until_ms), (RoleStatus::Taken, Some("a"), Some(now + TERM_MS)));
    assert_eq!(d.lines.len(), 1);
    let lapsed = holds("b", now - 1);
    let d = decide(&lapsed, req("a", false, None));
    assert_eq!((d.status, d.holder.as_deref()), (RoleStatus::Taken, Some("a")));
    assert_eq!(d.lines.len(), 1, "no letter: nobody was replaced");
    let mine = holds("a", now + 1);
    let d = decide(&mine, req("a", false, None));
    assert_eq!((d.status, d.until_ms), (RoleStatus::Renewed, Some(now + TERM_MS)));
    let live = holds("b", now + TERM_MS);
    let d = decide(&live, req("a", false, None));
    assert_eq!((d.status, d.holder.as_deref(), d.lines.len()), (RoleStatus::Held, Some("b"), 0));
    let d = decide(&live, req("a", false, Some("yes, a takes it")));
    assert_eq!((d.status, d.holder.as_deref(), d.lines.len()), (RoleStatus::Taken, Some("a"), 2));
    assert!(d.lines[1].contains("mailbox_join") && d.lines[1].contains(r#"me\":\"b\""#), "{}", d.lines[1]);
    assert!(d.lines[1].contains("yes, a takes it") && d.lines[1].contains(r#""to":["b"]"#));
    let d = decide(&mine, req("a", true, None));
    assert_eq!((d.status, d.holder), (RoleStatus::Released, None));
    assert_eq!(d.lines.len(), 1);
    let d = decide(&live, req("a", true, None));
    assert_eq!(d.status, RoleStatus::Held);
    let d = decide(&live, req("a", true, Some("drop it")));
    assert_eq!(d.status, RoleStatus::Released);
    let d = decide(&free, req("a", true, None));
    assert_eq!((d.status, d.lines.len()), (RoleStatus::Unchanged, 0));
}

#[test]
fn a_renewal_table() {
    let now = 100 * T;
    let holds = |holder: &str, until| lines(&[&join(holder, "s"), &role(holder, until, 1)]);
    let renewed = |channel: &Channel, me, in_topic| renewal(channel, "coordinator", me, now, "at", in_topic);
    let soon = holds("a", now + 3_600_000);
    assert!(renewed(&soon, "a", false).unwrap().contains(&format!(r#""untilMs":{}"#, now + TERM_MS)));
    assert_eq!(renewed(&holds("a", now + TERM_MS - 1), "a", false).is_some(), false, "still 24 h ahead");
    assert!(renewed(&holds("a", now + 23 * 3_600_000 - 1), "a", false).is_some());
    assert!(renewed(&holds("a", now - 1), "a", true).is_some(), "lapsed, back in the topic");
    assert!(renewed(&holds("a", now - 1), "a", false).is_none(), "lapsed, back elsewhere");
    assert!(renewed(&soon, "b", true).is_none(), "not the holder");
    assert!(renewed(&Channel::default(), "a", true).is_none());
}

#[test]
fn an_alias_table() {
    let names = |list: &[&str]| list.iter().map(|name| (*name).to_owned()).collect::<Vec<_>>();
    let decide = |channel: &Channel, wanted: &[&str]| decide_aliases(channel, "a", &names(wanted), T, "at");
    let empty = Channel::default();
    let (lines_out, taken) = decide(&empty, &["gpt", "ops"]);
    assert_eq!((lines_out.len(), taken.len()), (2, 0));
    let mine = lines(&[r#"{"type":"address","from":"a","name":"ops","kind":"alias","holder":"a","atMs":1}"#]);
    let (lines_out, _) = decide(&mine, &["gpt"]);
    assert_eq!(lines_out.len(), 2, "gpt added, ops given up");
    assert!(lines_out.iter().any(|line| line.contains(r#""name":"ops""#) && !line.contains("holder")));
    let (lines_out, taken) = decide(&mine, &["ops"]);
    assert!(lines_out.is_empty() && taken.is_empty(), "nothing changes");
    let member = lines(&[&join("bob", "s")]);
    assert_eq!(decide(&member, &["bob"]).1, ["bob"], "another member's id");
    assert_eq!(decide(&empty, &["coordinator"]).1, ["coordinator"], "a role");
    let theirs = lines(&[r#"{"type":"address","from":"o","name":"ops","kind":"alias","holder":"b","atMs":1}"#]);
    assert_eq!(decide(&theirs, &["ops"]).1, ["ops"], "another holder's alias");
    assert_eq!(decide(&empty, &["a b"]).1, ["a b"], "an invalid name");
}

#[test]
fn a_project_is_found_by_its_topic_or_a_role_name() {
    let mut bez = Channel::default();
    bez.addresses.insert(
        "coordinator".into(),
        Address { kind: AddressKind::Role, names: vec!["Bez Hands".into()], ..Address::default() },
    );
    let topics = vec![("bezhands".to_owned(), bez), ("agents".to_owned(), Channel::default())];
    assert_eq!(find_project(&topics, "bezhands").as_deref(), Some("bezhands"));
    assert_eq!(find_project(&topics, "Bez-Hands").as_deref(), Some("bezhands"));
    assert_eq!(find_project(&topics, "agents").as_deref(), Some("agents"));
    assert_eq!(find_project(&topics, "nobody"), None);
    let twin = vec![("ab".to_owned(), Channel::default()), ("a-b".to_owned(), Channel::default())];
    assert_eq!(find_project(&twin, "ab").as_deref(), Some("ab"), "an exact name wins");
    assert_eq!(find_project(&twin, "a_b"), None, "two different matches");
}

#[test]
fn an_alias_line_never_takes_the_place_of_a_role() {
    let channel = lines(&[
        r#"{"type":"address","from":"o","name":"reviewer","kind":"role","holder":"a","untilMs":9,"atMs":1}"#,
        r#"{"type":"address","from":"b","name":"reviewer","kind":"alias","holder":"b","atMs":2}"#,
        r#"{"type":"address","from":"b","name":"coordinator","kind":"alias","holder":"b","atMs":2}"#,
    ]);
    assert_eq!(holder_of(&channel, "reviewer").as_deref(), Some("a"));
    assert_eq!(holder_of(&channel, "coordinator"), None);
}

#[test]
fn others_still_see_a_letter_to_a_role_in_the_topic() {
    let channel = lines(&[&join("a", "sa"), &role("a", 100, 1), &to("x", "one", "coordinator"), &wake("a", 1, 5, &[1])]);
    assert_eq!(unread_for(&channel, "reader", T).len(), 1);
    assert!(unread_for(&channel, "a", T).is_empty());
}

#[test]
fn an_address_of_this_topic_is_written_as_its_role() {
    let named = lines(&[
        r#"{"type":"address","from":"o","name":"coordinator","kind":"role","holder":"a","untilMs":9,"names":["GPT Admin"],"atMs":1}"#,
    ]);
    let local = |channel: &Channel, to: &str| local_to(channel, "bez-hands", to);
    assert_eq!(local(&Channel::default(), "координатор@BezHands"), "coordinator");
    assert_eq!(local(&named, "coordinator@gpt-admin"), "coordinator");
    for other in ["coordinator@k3s", "me@bezhands.example", "claude-k3s"] {
        assert_eq!(local(&named, other), other);
    }
}
