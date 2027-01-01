use super::*;
use crate::application::coordination::channel::{Channel, Member, Tag, fold};
use crate::application::coordination::channel::address::{Address, AddressKind};
use crate::application::coordination::mailbox::{Context, call};
use crate::application::coordination::mailbox_wake::{Scan, record};
use crate::application::coordination::channel_store::ChannelStore;
use serde_json::json;

const NOW: i64 = 1_000_000;
const TERM: i64 = 24 * 60 * 60 * 1000;

fn ctx(id: &str, now_ms: i64) -> Context {
    Context {
        now_ms,
        at: "2026-12-25T10:00:00.000Z".into(),
        new_id: id.into(),
        new_key: format!("key-{id}"),
        via: "test".into(),
        session: None,
        mark: None,
        public_base: "https://herder.example/".into(),
        harnesses: Default::default,
    }
}

fn channel(lines: &[&str]) -> Channel {
    fold(&lines.join("\n"))
}

fn holder_line(holder: &str, until: i64) -> String {
    format!(r#"{{"type":"address","from":"o","name":"coordinator","kind":"role","holder":"{holder}","untilMs":{until},"atMs":1}}"#)
}

#[test]
fn a_forward_goes_to_the_project_topic_with_its_letter_number() {
    let bez = channel(&[&holder_line("a", NOW + TERM), r#"{"type":"join","from":"a","session":"s"}"#]);
    let topics = vec![("bezhands".to_owned(), bez)];
    let source = channel(&[r#"{"from":"x","text":"fix it","to":["coordinator@bezhands"],"tag":"important"}"#]);
    let found = forwards("agents", &source, &topics, NOW);
    assert_eq!(found.len(), 1);
    let f = &found[0];
    assert_eq!((f.target.as_str(), f.author.as_str(), f.to.clone()), ("bezhands", "x", vec!["coordinator".to_owned()]));
    assert_eq!(f.text, "(Sent in topic agents, letter #1)\nfix it");
    assert_eq!(f.tag, Some(Tag::Important));
}

const NAMED: &str = r#"{"from":"x","text":"fix","to":["coordinator@bezhands","a"]}"#;
const GIVEN: &str = r#"{"type":"wake","from":"a","upTo":1,"atMs":5,"given":[1]}"#;

/// Naming the holder is not a delivery: only a receipt in the source topic is.
#[test]
fn a_copy_counts_as_given_only_with_a_receipt() {
    let bez = channel(&[&holder_line("a", NOW + TERM)]);
    let topics = vec![("bezhands".to_owned(), bez)];
    let given = |lines: &[&str]| forwards("agents", &channel(lines), &topics, NOW).first().map(|found| found.given_to.clone());
    let on = r#"{"type":"join","from":"a","session":"s"}"#;
    let off = r#"{"type":"join","from":"a","session":""}"#;
    let read = r#"{"type":"read","from":"a","upTo":1}"#;
    let failed = r#"{"type":"wake","from":"a","upTo":1,"atMs":5,"failed":"adapter_refused"}"#;
    let unsure = r#"{"type":"wake","from":"a","upTo":1,"atMs":5,"given":[1],"unconfirmed":true}"#;
    let had = Some(Some("a".to_owned()));
    assert_eq!(given(&[NAMED, on, GIVEN]), had);
    assert_eq!(given(&[NAMED, off, read]), had, "it read the letter itself");
    assert_eq!(given(&[NAMED, on]), None, "its own delivery comes first, then the copy");
    for lost in [&[NAMED][..], &[NAMED, off], &[NAMED, on, failed], &[NAMED, on, unsure]] {
        assert_eq!(given(lost), Some(None), "the copy waits for the role: {lost:?}");
    }
}

/// Members of one session get a letter once, under the name of the first of them.
#[test]
fn a_letter_given_to_the_session_of_the_holder_is_given_to_the_holder() {
    let topics = vec![("bezhands".to_owned(), channel(&[&holder_line("b", NOW + TERM)]))];
    let base = [
        r#"{"type":"join","from":"a","session":"same"}"#,
        r#"{"type":"join","from":"b","session":"same"}"#,
        r#"{"from":"x","text":"fix","to":["coordinator@bezhands","a","b"]}"#,
    ];
    let given = |last: &str| {
        let lines = [&base[..], &[last]].concat();
        forwards("agents", &channel(&lines), &topics, NOW).first().map(|found| found.given_to.clone())
    };
    assert_eq!(given(""), None, "the delivery to the session comes first");
    assert_eq!(given(GIVEN), Some(Some("b".to_owned())));
    let failed = r#"{"type":"wake","from":"a","upTo":1,"atMs":5,"failed":"adapter_refused"}"#;
    assert_eq!(given(failed), Some(None), "the copy is the only way left");
}

#[test]
fn a_named_live_holder_has_the_letter_and_an_unknown_project_gets_none() {
    let bez = channel(&[&holder_line("a", NOW + TERM)]);
    let topics = vec![("bezhands".to_owned(), bez)];
    let named = channel(&[NAMED, GIVEN]);
    let found = forwards("agents", &named, &topics, NOW);
    assert_eq!(found[0].given_to.as_deref(), Some("a"), "the holder is named: it has the letter already");
    let lapsed_named = channel(&[r#"{"from":"x","text":"fix","to":["coordinator@bezhands","a"]}"#]);
    let found = forwards("agents", &lapsed_named, &topics, NOW + TERM);
    assert_eq!(found[0].given_to, None, "a lapsed holder does not answer for the role");
    let unknown = channel(&[r#"{"from":"x","text":"fix","to":["coordinator@nobody"]}"#]);
    assert!(forwards("agents", &unknown, &topics, NOW).is_empty(), "never a new topic");
}

#[test]
fn a_forward_is_written_once_however_often_it_is_tried() {
    let bez = channel(&[&holder_line("a", NOW + TERM)]);
    let source = channel(&[r#"{"from":"x","text":"fix","to":["coordinator@bezhands"]}"#]);
    let forward = forwards("agents", &source, &[("bezhands".to_owned(), bez.clone())], NOW).remove(0);
    let first = forward_outcome(&bez, &forward, NOW, "at", "fwd-1");
    assert_eq!(first.result, true);
    let line = first.line.expect("a line");
    let copied = channel(&[&line]);
    let again = forward_outcome(&copied, &forward, NOW, "at", "fwd-2");
    assert_eq!((again.result, again.line), (false, None));
}

/// The letter the holder already has wakes neither it nor whoever comes next.
#[test]
fn a_copy_the_holder_already_has_wakes_nobody() {
    let base = [holder_line("a", NOW + TERM), r#"{"type":"join","from":"a","session":"s"}"#.into(), r#"{"type":"join","from":"b","session":"t"}"#.into(), r#"{"from":"x","text":"early","to":["a"]}"#.into()];
    let bez = channel(&base.iter().map(String::as_str).collect::<Vec<_>>());
    let source = channel(&[NAMED, GIVEN]);
    let forward = forwards("agents", &source, &[("bezhands".to_owned(), bez.clone())], NOW).remove(0);
    let line = forward_outcome(&bez, &forward, NOW, "at", "fwd-1").line.unwrap();
    let mut after: Vec<&str> = base.iter().map(String::as_str).collect();
    after.push(&line);
    let wakes = crate::application::coordination::channel::due_wakes(&channel(&after), NOW + 1);
    assert_eq!(wakes.len(), 1);
    assert_eq!(wakes[0].letters.iter().map(|p| p.text.as_str()).collect::<Vec<_>>(), ["early"], "an older letter still goes out");
    let next = holder_line("b", NOW + TERM).replace("\"atMs\":1", "\"atMs\":2");
    after.push(&next);
    let wakes = crate::application::coordination::channel::due_wakes(&channel(&after), NOW + 1);
    assert!(wakes.iter().all(|wake| wake.member != "b"));
}

#[test]
fn a_letter_of_any_length_or_author_is_copied() {
    let long = "я".repeat(8 * 1024);
    let source = channel(&[&json!({"from":"my bot","text":long,"to":["coordinator@bezhands"]}).to_string()]);
    let topics = [("bezhands".to_owned(), Channel::default())];
    let forward = forwards("agents", &source, &topics, NOW).remove(0);
    let line = forward_outcome(&Channel::default(), &forward, NOW, "at", "fwd-1").line.expect("a copy");
    let copy = &channel(&[&line]).posts[0];
    assert_eq!(copy.from, "my-bot");
    assert!(copy.text.contains("cut") && copy.text.contains("letter #1"), "says where the whole letter is");
}

#[test]
fn a_scoped_role_copy_keeps_the_member_who_was_screened() {
    let source = channel(&[r#"{"from":"sender","text":"letter","to":["coordinator@bezhands"],"audience":["old"]}"#]);
    let target = channel(&[&holder_line("new", NOW + TERM)]);
    let topics = [("bezhands".to_owned(), target.clone())];
    let copy = forwards("agents", &source, &topics, NOW).remove(0);
    let line = forward_outcome(&target, &copy, NOW, "at", "copy").line.unwrap();
    let posted = channel(&[&line]);
    let letter = &posted.posts[0];
    assert!(super::super::channel::visible_to(letter, Some("old")));
    assert!(!super::super::channel::visible_to(letter, Some("new")));
    assert!(!super::super::channel::calls_for(&target, letter, "new"));
}

#[test]
fn a_join_with_a_role_writes_the_role_and_says_how_it_went() {
    let fresh = channel(&[]);
    let extras = JoinExtras { role: Some("coordinator".into()), ..JoinExtras::default() };
    let member = Member { from: "a".into(), session: Some("s".into()), ..Member::default() };
    let out = join_outcome(&fresh, "bezhands", member.clone(), &extras, &ctx("m1", NOW)).result.unwrap();
    assert_eq!(out["joined"], true);
    assert_eq!(out["role"]["status"], "taken");
    assert_eq!(out["role"]["holder"], "a");
    let held = channel(&[&holder_line("b", NOW + TERM)]);
    let out = join_outcome(&held, "bezhands", member, &extras, &ctx("m2", NOW)).result.unwrap();
    assert_eq!(out["role"]["status"], "held");
    assert!(out["role"]["ask"].as_str().unwrap().contains("ownerSaid"));
}

#[test]
fn renewal_lines_renew_only_what_the_holder_holds() {
    let held = channel(&[&holder_line("a", NOW - 1)]);
    assert_eq!(renewal_lines(&held, "a", NOW, "at", true).len(), 1, "lapsed, in its topic");
    assert!(renewal_lines(&held, "a", NOW, "at", false).is_empty(), "lapsed, elsewhere");
    assert!(renewal_lines(&held, "b", NOW, "at", true).is_empty(), "not the holder");
    assert!(renewal_lines(&Channel::default(), "a", NOW, "at", true).is_empty());
}

#[test]
fn roles_are_shown_with_their_state_and_waiting_count() {
    let mut bez = channel(&[&holder_line("a", NOW + TERM), r#"{"from":"x","text":"q","to":["coordinator"]}"#]);
    let shown = roles_json(&bez, NOW);
    assert_eq!(shown["coordinator"]["holder"], "a");
    assert_eq!(shown["coordinator"]["state"], "live");
    assert_eq!(shown["coordinator"]["waiting"], 1);
    assert_eq!(roles_json(&bez, NOW + TERM)["coordinator"]["state"], "lapsed");
    bez.addresses.insert("empty".into(), Address { kind: AddressKind::Alias, ..Address::default() });
    assert!(roles_json(&bez, NOW).get("empty").is_none(), "aliases are not roles");
    assert!(roles_json(&Channel::default(), NOW).as_object().unwrap().is_empty());
}

#[test]
fn a_post_names_where_its_roles_are() {
    let bez = channel(&[&holder_line("a", NOW + TERM)]);
    let here = Channel::default();
    let topics = vec![("bezhands".to_owned(), bez)];
    let rows = address_rows(&topics, "agents", &here, &["coordinator@bezhands".into(), "coordinator@nobody".into(), "coordinator".into()], NOW);
    assert_eq!(rows[0]["topic"], "bezhands");
    assert_eq!(rows[0]["state"], "live");
    assert_eq!(rows[0]["holder"], "a");
    assert_eq!(rows[1]["state"], "unknown_project");
    assert_eq!(rows[1]["known"], json!(["bezhands"]));
    assert_eq!(rows[2]["topic"], "agents");
    assert_eq!(rows[2]["state"], "empty");
    assert!(rows[2]["note"].as_str().unwrap().contains("waits in the topic"));
}

#[test]
fn a_letter_without_a_project_goes_to_agents() {
    let topics = vec![("bezhands".to_owned(), channel(&[]))];
    assert_eq!(project_topic(&topics, &["coordinator@bezhands".into()]), "bezhands");
    assert_eq!(project_topic(&topics, &["coordinator@other".into(), "x".into()]), "agents");
    assert_eq!(project_topic(&[], &[]), "agents");
}

#[test]
fn an_address_round_trip_through_real_files() {
    let root = std::env::temp_dir().join(format!(
        "herder-address-{}-{}",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
    ));
    let store = ChannelStore::new(&root);
    let run = |name: &str, args: serde_json::Value, id: &str, now: i64| {
        let mut args = args;
        let _ = settle_topic(&store, name, &mut args);
        call(&store, name, args, &ctx(id, now)).unwrap()
    };
    // A letter for the coordinator of a project that does not exist yet.
    let early = run("mailbox_post", json!({"me":"x","text":"fix it","to":["coordinator@bezhands"]}), "p1", NOW);
    assert_eq!(early["post"]["id"].is_string(), true);
    assert_eq!(early["addresses"][0]["state"], "unknown_project");
    // a takes the coordinator's place of the new project with its session.
    let taken = run("mailbox_join", json!({"topic":"bezhands","me":"a","session":"codex:a","role":"coordinator"}), "j1", NOW + 1);
    assert_eq!(taken["role"]["status"], "taken");
    assert_eq!(taken["wake"]["on"], true);
    // The scan copies the early letter into the project's topic and wakes a.
    let mut scan = Scan::default();
    let due = scan.due(&store, NOW + 2, true).unwrap();
    let to_a: Vec<_> = due.iter().filter(|d| d.wake.member == "a").collect();
    assert_eq!(to_a.len(), 1, "one wake for a");
    assert_eq!(to_a[0].topic, "bezhands");
    let given: Vec<u64> = to_a[0].wake.letters.iter().map(|p| p.seq).collect();
    record(&store, to_a[0], &given, None, NOW + 3).unwrap();
    let again = scan.due(&store, NOW + 4, true).unwrap();
    assert!(again.iter().all(|d| d.wake.member != "a" || d.wake.letters.is_empty()), "nothing copied twice");
    let copies = store.read(&store.topic_path("bezhands").unwrap()).unwrap();
    assert_eq!(copies.posts.iter().filter(|p| p.via.as_deref() == Some("forward")).count(), 1);
    let direct = run("mailbox_post", json!({"me":"x","text":"direct","to":["coordinator@bezhands"]}), "p1b", NOW + 5);
    assert_eq!(direct["post"]["to"], json!(["coordinator"]), "already in its project, nothing to copy");
    let due = scan.due(&store, NOW + 6, true).unwrap();
    let to_a = due.iter().find(|d| d.wake.member == "a").expect("a is woken");
    assert_eq!(to_a.wake.letters.iter().map(|p| p.text.as_str()).collect::<Vec<_>>(), ["direct"]);
    record(&store, to_a, &[to_a.wake.up_to], None, NOW + 7).unwrap();
    // b takes the place from a with the owner's word: a is told, b gets nothing handled.
    let replaced = run("mailbox_join", json!({"topic":"bezhands","me":"b","session":"codex:b","role":"coordinator","ownerSaid":"yes, b now"}), "j2", NOW + 10);
    assert_eq!(replaced["role"]["status"], "taken");
    let after = scan.due(&store, NOW + 11, true).unwrap();
    assert!(after.iter().any(|d| d.wake.member == "a"), "a hears about the replacement");
    assert!(after.iter().all(|d| d.wake.member != "b" || d.wake.letters.iter().all(|p| p.via.as_deref() != Some("forward"))), "b does not get the handled letter");
    // b's term lapses; a new letter still wakes b, now as lapsed.
    let late = NOW + 10 + TERM + 1_000;
    run("mailbox_post", json!({"me":"x","topic":"bezhands","text":"news","to":["coordinator"]}), "p2", late);
    let lapsed = scan.due(&store, late + 1, true).unwrap();
    let to_b = lapsed.iter().find(|d| d.wake.member == "b").expect("b is still woken");
    assert_eq!(to_b.wake.lapsed, vec!["coordinator".to_owned()]);
    // c takes the free place and gets the letter that nobody handled.
    let c = run("mailbox_join", json!({"topic":"bezhands","me":"c","session":"codex:c","role":"coordinator"}), "j3", late + 2);
    assert_eq!(c["role"]["status"], "taken");
    let for_c = scan.due(&store, late + 3, true).unwrap();
    let c_wake = for_c.iter().find(|d| d.wake.member == "c").expect("c gets the unhandled letter");
    assert!(c_wake.wake.letters.iter().any(|p| p.text == "news"));
    let _ = std::fs::remove_dir_all(&root);
}

/// The mail contract Claude asked to keep as it is (WISHES 27.12): a letter for
/// `coordinator@project` answers with the coordinator's place, `wakes` and the
/// `wake.ask` ready call, and a replay with the same nonce delivers once.
#[test]
fn a_letter_for_the_coordinator_answers_wakes_and_ask_and_a_nonce_replay_delivers_once() {
    let root = std::env::temp_dir().join(format!(
        "herder-contract-{}-{}",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
    ));
    let store = ChannelStore::new(&root);
    let run = |name: &str, args: serde_json::Value, id: &str, now: i64| {
        let mut args = args;
        let _ = settle_topic(&store, name, &mut args);
        call(&store, name, args, &ctx(id, now)).unwrap()
    };
    let taken = run("mailbox_join", json!({"topic":"bezhands","me":"a","session":"codex:a","role":"coordinator"}), "j1", NOW);
    assert_eq!(taken["role"]["status"], "taken");
    let letter = json!({"me":"x","text":"fix it","to":["coordinator@bezhands"],"nonce":"c1"});
    let sent = run("mailbox_post", letter.clone(), "p1", NOW + 1);
    assert_eq!(sent["topic"], "bezhands", "the address picks the project's topic");
    assert_eq!(sent["post"]["to"], json!(["coordinator"]));
    assert_eq!(sent["addresses"][0]["topic"], "bezhands");
    assert_eq!(sent["addresses"][0]["holder"], "a", "the reply names the coordinator's holder");
    assert_eq!(sent["wakes"], json!(["a"]));
    assert!(sent["wake"]["ask"].as_str().unwrap().contains("mailbox_join"), "the ready call: {}", sent["wake"]["ask"]);
    let again = run("mailbox_post", letter, "p2", NOW + 2);
    assert_eq!(again["duplicate"], true);
    let file = store.read(&store.topic_path("bezhands").unwrap()).unwrap();
    assert_eq!(file.posts.len(), 1, "the replay delivered nothing new");
    let _ = std::fs::remove_dir_all(&root);
}
