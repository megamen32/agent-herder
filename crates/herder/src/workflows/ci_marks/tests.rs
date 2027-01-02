use super::{conditions, event_matches, github::Repo, model::*, planner::plan, receipt_matches, NAME};
use serde_json::{json, Value};

const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const C: &str = "cccccccccccccccccccccccccccccccccccccccc";
const NOW: u64 = 1_798_848_000_000;
const CARD: &str = "mark-agent-herder-ahap-wire";

fn mark() -> Mark {
    serde_json::from_value(json!({
        "id":"ahap-wire","kind":"remove","size":"M","to":"MCP","parent":"one-harness-interface",
        "where":"crates/herder/src/old.rs:21","text":"Снять старый транспорт","scope_lines":37,
        "uses_left":5,"moved":0,"when_true":false,"problems":[],"done":"test:push"
    }))
    .unwrap()
}

fn report(marks: Vec<Mark>) -> Report {
    serde_json::from_value(
        json!({"repo":"agent-herder","commit":A,"marks":marks,"future_tests":{}}),
    )
    .unwrap()
}

fn item(value: Value) -> Item {
    serde_json::from_value(value).unwrap()
}

fn own(action: &Action) -> Value {
    let mut fields = action.fields.clone();
    fields.insert("id".into(), json!(action.id));
    fields.insert("from".into(), json!(NAME));
    fields.insert("state".into(), json!("open"));
    Value::Object(fields)
}

fn fields<'a>(plan: &'a Plan, id: &str) -> &'a serde_json::Map<String, Value> {
    &plan
        .actions
        .iter()
        .find(|action| action.id == id)
        .unwrap()
        .fields
}

#[test]
fn creates_one_sized_linked_card_no_date_then_replays_and_proves_exact_removal() {
    let report = report(vec![mark()]);
    let first = plan(&report, &[], &State::default(), NOW);
    assert_eq!(first.actions.len(), 1);
    let initial = fields(&first, CARD);
    assert_eq!(initial["state"], "open");
    assert_eq!(initial["size"], "M");
    assert_eq!(initial["parent"], "one-harness-interface");
    assert!(initial["title"].as_str().unwrap().starts_with("Убрать:"));
    assert!(initial["text"].as_str().unwrap().contains(A));
    assert!(initial["text"].as_str().unwrap().contains("применений: 5"));
    assert!(initial["check"].as_str().unwrap().contains("test:push"));
    assert!(!initial.contains_key("due"));
    assert!(!initial.contains_key("after"));
    assert!(!initial.contains_key("until"));
    assert!(!initial.contains_key("urgent"));

    let live = own(&first.actions[0]);
    assert!(
        plan(&report, &[item(live.clone())], &first.next, NOW + 1000)
            .actions
            .is_empty()
    );
    let mut gone = report.clone();
    gone.commit = B.into();
    gone.parent = Some(A.into());
    gone.marks.clear();
    let closed = plan(&gone, &[item(live.clone())], &first.next, NOW + DAY);
    assert_eq!(fields(&closed, CARD)["state"], "done");
    assert!(fields(&closed, CARD)["note"].as_str().unwrap().contains(B));
    assert_eq!(closed.next.metrics.days_to_gone[&Size::M]["ahap-wire"], 1.0);

    gone.parent = Some(C.into());
    let gap = plan(&gone, &[item(live)], &first.next, NOW + DAY);
    assert!(gap.actions.is_empty());
    assert_eq!(gap.warnings.len(), 1);
    assert!(gap.next.tracks["ahap-wire"].removed.is_none());
}

#[test]
fn adopted_card_keeps_words_and_check_and_is_never_closed() {
    let mut a = mark();
    a.item = Some("old-card".into());
    let mut b = a.clone();
    b.id = "second".into();
    let mut r = report(vec![a, b]);
    let mut card = json!({"id":"old-card","from":"owner","state":"open","note":"Мои слова", "text":"Моё дело","check":"Моя проверка"});
    let first = plan(&r, &[item(card.clone())], &State::default(), NOW);
    let change = fields(&first, "old-card");
    assert_eq!(change.keys().collect::<Vec<_>>(), vec!["note"]);
    assert!(change["note"].as_str().unwrap().starts_with("Мои слова"));
    card["note"] = change["note"].clone();
    r.marks.remove(0);
    r.commit = B.into();
    r.parent = Some(A.into());
    let gone = plan(&r, &[item(card.clone())], &first.next, NOW);
    let change = fields(&gone, "old-card");
    let note = change["note"].as_str().unwrap();
    assert!(note.contains("Меток осталось: 1"));
    assert_eq!(note.matches(B).count(), 1);
    assert!(!change.contains_key("state"));
    card["note"] = change["note"].clone();
    assert!(plan(&r, &[item(card)], &gone.next, NOW).actions.is_empty());
}

#[test]
fn waiting_until_future_test_fires_and_grace_creates_no_due() {
    let mut m = mark();
    m.when = Some("test:wire".into());
    let mut r = report(vec![m]);
    let first = plan(&r, &[], &State::default(), NOW);
    assert_eq!(fields(&first, CARD)["until"], "CI-метки ждут: test:wire");
    assert!(first.next.tracks["ahap-wire"].fired.is_none());
    r.future_tests.insert("wire".into(), "pass".into());
    let mut card = own(&first.actions[0]);
    let fired = plan(&r, &[item(card.clone())], &first.next, NOW + DAY);
    let patch = fields(&fired, CARD);
    assert_eq!(patch["until"], "");
    assert!(patch["note"]
        .as_str()
        .unwrap()
        .contains("Условие выполнено: test:wire"));
    assert_eq!(fired.next.tracks["ahap-wire"].fired, Some(NOW + DAY));
    assert!(!patch.contains_key("due"));
    card["until"] = Value::Null;
    let late = plan(&r, &[item(card)], &fired.next, NOW + 8 * DAY);
    assert_eq!(late.overdue, vec![CARD]);
    assert_eq!(fields(&late, CARD)["urgent"], true);
}

#[test]
fn item_and_mark_dependencies_wait_after_without_erasing_external_dependencies() {
    for condition in ["item:gate", "mark:other"] {
        let mut m = mark();
        m.when = Some(condition.into());
        let mut other = mark();
        other.id = "other".into();
        other.item = Some("gate".into());
        let mut r = report(vec![m, other]);
        let gate = json!({"id":"gate","from":"owner","state":"open"});
        let mut card = json!({"id":CARD,"from":NAME,"state":"open","after":["unrelated"],"until":"до решения владельца"});
        let first = plan(
            &r,
            &[item(gate.clone()), item(card.clone())],
            &State::default(),
            NOW,
        );
        let patch = fields(&first, CARD);
        assert_eq!(patch["after"], json!(["unrelated", "gate"]));
        assert!(!patch.contains_key("until"));
        card["after"] = patch["after"].clone();
        card["note"] = patch["note"].clone();
        let mut gate = gate;
        if condition.starts_with("item:") {
            gate["state"] = json!("done");
        } else {
            r.marks.pop();
            r.parent = Some(A.into());
            r.commit = B.into();
        }
        let fired = plan(&r, &[item(gate), item(card)], &first.next, NOW + 1);
        assert_eq!(fields(&fired, CARD)["after"], json!(["unrelated"]));
        assert!(!fields(&fired, CARD).contains_key("until"));
    }
}

#[test]
fn near_deadline_uses_size_and_overdue_is_daily_even_if_wait_blocks_the_item() {
    let chrono_now = |date: &str| {
        chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d")
            .unwrap()
            .and_hms_opt(12, 0, 0)
            .unwrap()
            .and_utc()
            .timestamp_millis() as u64
    };
    let mut m = mark();
    m.by = Some("2027-01-08".into());
    let mut r = report(vec![m]);
    let far = plan(&r, &[], &State::default(), chrono_now("2027-01-01"));
    assert!(!fields(&far, CARD).contains_key("urgent"));
    let near = plan(&r, &[], &State::default(), chrono_now("2027-01-05"));
    assert_eq!(fields(&near, CARD)["urgent"], true);
    assert!(near.overdue.is_empty());
    r.marks[0].when = Some("count0".into());
    let late = plan(&r, &[], &State::default(), chrono_now("2027-01-09"));
    assert_eq!(fields(&late, CARD)["urgent"], true);
    assert!(fields(&late, CARD).contains_key("until"));
    assert!(!fields(&late, CARD).contains_key("due"));
    assert_eq!(late.overdue, vec![CARD]);
}

#[test]
fn two_moves_ask_once_even_if_owner_answered_before_local_commit() {
    let mut m = mark();
    m.moved = 2;
    let r = report(vec![m]);
    let first = plan(&r, &[], &State::default(), NOW);
    let question = &fields(&first, CARD)["question"];
    assert_eq!(question["options"].as_array().unwrap().len(), 3);
    assert!(first.next.tracks["ahap-wire"].asked);
    let mut card = own(&first.actions[0]);
    card["question"] = Value::Null;
    card["answered"] = json!({"text":question["text"],"by":NAME,"answer":"Сделать сейчас"});
    for state in [&first.next, &State::default()] {
        let after = plan(&r, &[item(card.clone())], state, NOW);
        assert!(after
            .actions
            .iter()
            .all(|a| !a.fields.contains_key("question")));
        assert!(after.next.tracks["ahap-wire"].asked);
    }
}

#[test]
fn direction_measure_and_counters_start_at_first_observation() {
    let mut a = mark();
    a.moved = 1;
    let mut b = a.clone();
    b.id = "names".into();
    b.count = Some(8);
    b.scope_lines = 50;
    b.uses_left = None;
    let mut r = report(vec![a, b]);
    r.policy = serde_json::from_value(json!([
        {"id":"red-1","mark":"names","rule":"R1","outcome":"red"},
        {"id":"fix-1","mark":"names","rule":"R1","outcome":"fixed"},
        {"id":"exempt-2","mark":"names","rule":"R1","outcome":"exemption","frozenLinesAdded":2},
    ]))
    .unwrap();
    let dir = || item(json!({"id":"one-harness-interface","from":"owner","state":"open"}));
    let first = plan(&r, &[dir()], &State::default(), NOW);
    assert_eq!(
        fields(&first, "one-harness-interface")["measure"]["now"],
        "Меток: 2; строк: 87; использований: 13"
    );
    let again = plan(&r, &[dir()], &first.next, NOW + DAY);
    let m = &again.next.metrics;
    assert_eq!(m.frozen_lines_added, 2);
    assert_eq!(m.moved_by_mark["names"], 1);
    assert_eq!(m.reds_by_rule["R1"], 1);
    assert_eq!(m.fixes_by_rule["R1"], 1);
    assert_eq!(m.exemptions_by_mark["names"], 1);
    assert!(m.direction_weeks["one-harness-interface"]
        .values()
        .all(|n| *n == 2));
}

#[test]
fn native_boundary_checks_event_and_write_receipt() {
    let repo = Repo {
        repository: "megamen32/agent-herder".into(),
        topic: "agent-herder".into(),
        report_workflow: "ci-marks-report.yml".into(),
        future_workflow: None,
    };
    assert!(repo.valid());
    let mut event = json!({"source":"github","event":"push","payload":{"ref":"refs/heads/main","repository":{"full_name":repo.repository}}});
    assert!(event_matches(&event, &repo));
    event["payload"]["ref"] = json!("refs/heads/untrusted");
    assert!(!event_matches(&event, &repo));
    assert!(conditions::sha(A));
    let m = plan(&report(vec![mark()]), &[], &State::default(), NOW);
    let a = &m.actions[0];
    assert!(receipt_matches(&json!({"task":own(a)}), CARD, &a.fields));
    assert!(!receipt_matches(
        &json!({"task":own(a),"heldBy":"worker"}),
        CARD,
        &a.fields
    ));
}

#[test]
fn absent_or_stale_receipt_is_not_an_overdue_reading() {
    let row = |time| super::super::WorkflowStateView {
        workflow: NAME.into(),
        key: "repo/megamen32/agent-herder".into(),
        value: Some(json!({"verifiedAt": time, "overdue":[CARD]})),
        metadata: None,
        secret: false,
        redacted: false,
        secret_ref: None,
        revision: 1,
        last_writer_run: None,
        last_writer_at_ms: time,
    };
    assert!(super::overdue_line(&[], NOW).is_none());
    assert!(super::overdue_line(&[row(NOW - 3 * DAY)], NOW).is_none());
    assert!(super::overdue_line(&[row(NOW)], NOW)
        .unwrap()
        .contains(CARD));
}

#[test]
fn goal_items_preserve_camel_case_owner_instructions() {
    let value = item(json!({"id":"one","state":"open","from":"owner","ownerSaid":"keep this instruction"}));
    assert_eq!(value.owner_said.as_deref(), Some("keep this instruction"));
}
