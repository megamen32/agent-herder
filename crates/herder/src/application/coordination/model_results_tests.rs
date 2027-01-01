use super::model_results::*;
use super::channel::Size;
use serde_json::json;

const MIN: u64 = 60_000;

fn ask(run: &str, item: &str, model: &str, at: u64, said: Said) -> Dispatch {
    Dispatch {
        run: run.into(),
        topic: "p".into(),
        item: item.into(),
        model: model.into(),
        actual_model: None,
        effort: None,
        at_ms: at * MIN,
        answered_ms: (said != Said::Waiting).then_some((at + 10) * MIN),
        session: Some(format!("{run}-{item}-{at}")),
        said,
        end: End::Unknown,
    }
}

/// The same ask in a run that saved how the item ended there.
fn ends(end: End, asks: Vec<Dispatch>) -> Vec<Dispatch> {
    asks.into_iter().map(|d| Dispatch { end, ..d }).collect()
}

fn sized(item: &str, at: u64, size: Size) -> Sized {
    Sized { topic: "p".into(), item: item.into(), at_ms: at * MIN, size }
}

fn outcomes(rows: &[Row]) -> Vec<(String, Size, Outcome)> {
    rows.iter().map(|r| (r.model.clone(), r.size, r.outcome)).collect()
}

#[test]
fn effort_changes_split_attempts_and_a_substitute_does_not_inherit_the_effort() {
    let mut medium = ask("run", "a", "p/m", 1, Said::NotDone);
    medium.effort = Some("medium".into());
    let mut high = ask("run", "a", "p/m", 2, Said::NotDone);
    high.effort = Some("high".into());
    let mut substitute = ask("run", "a", "p/m", 3, Said::Done);
    substitute.effort = high.effort.clone();
    substitute.actual_model = Some("p/other".into());
    let rows = super::model_results::attempts(&[medium, high, substitute], &[Sized {
        topic: "p".into(), item: "a".into(), at_ms: 0, size: Size::S,
    }]);
    let keys: Vec<_> = rows.iter().map(|row| (row.model.as_str(), row.effort.as_deref())).collect();
    assert_eq!(keys, [("p/m", Some("medium")), ("p/m", Some("high")), ("p/other", None)]);
}

#[test]
fn events_and_runs_become_one_row_per_model_try() {
    use Outcome::{First, GivenOn, Repaired};
    use Said::{Done, Failed, Waiting};
    let s = |item| sized(item, 0, Size::S);
    for (name, asks, sizes, expected) in [
        ("first answer", vec![ask("r1", "a", "glm", 1, Done)], vec![s("a")], vec![("glm", Size::S, First)]),
        (
            "a retry on the same model is one try, finished after repair",
            vec![ask("r1", "a", "glm", 1, Said::NotDone), ask("r1", "a", "glm", 20, Done)],
            vec![s("a")],
            vec![("glm", Size::S, Repaired)],
        ),
        (
            "a failed check repaired by the same model",
            vec![ask("r1", "a", "glm", 1, Done), ask("r1", "a", "glm", 30, Done), ask("r1", "a", "glm", 60, Done)],
            vec![s("a")],
            vec![("glm", Size::S, Repaired)],
        ),
        (
            "not done, raised to M and given to another model",
            vec![ask("r1", "a", "glm", 1, Said::NotDone), ask("r1", "a", "glm", 20, Said::NotDone), ask("r2", "a", "gpt", 40, Done)],
            vec![s("a"), sized("a", 30, Size::M)],
            vec![("glm", Size::S, GivenOn), ("gpt", Size::M, First)],
        ),
        (
            "the same model on a bigger size is a new try",
            vec![ask("r1", "a", "gpt", 1, Said::NotDone), ask("r2", "a", "gpt", 40, Said::NotDone)],
            vec![sized("a", 0, Size::M), sized("a", 30, Size::L)],
            vec![("gpt", Size::M, GivenOn), ("gpt", Size::L, Outcome::NotDone)],
        ),
        (
            "a cut is its own try and the retry after it starts afresh",
            vec![ask("r1", "a", "glm", 1, Said::Cut), ask("r2", "a", "glm", 20, Done)],
            vec![s("a")],
            vec![("glm", Size::S, Outcome::Cut), ("glm", Size::S, First)],
        ),
        (
            "a failure that is not a cut counts as not done",
            vec![ask("r1", "a", "glm", 1, Failed)],
            vec![s("a")],
            vec![("glm", Size::S, Outcome::NotDone)],
        ),
        ("a try still waiting for its answer is left out", vec![ask("r1", "a", "glm", 1, Waiting)], vec![s("a")], vec![]),
        ("an item without a size is left out", vec![ask("r1", "a", "glm", 1, Done)], vec![], vec![]),
        (
            "items are kept apart",
            vec![ask("r1", "b", "gpt", 2, Done), ask("r1", "a", "glm", 1, Said::NotDone)],
            vec![s("a"), sized("b", 0, Size::L)],
            vec![("glm", Size::S, Outcome::NotDone), ("gpt", Size::L, First)],
        ),
    ] {
        let rows = attempts(&asks, &sizes);
        let expected: Vec<_> = expected.into_iter().map(|(m, s, o)| (m.to_owned(), s, o)).collect();
        assert_eq!(outcomes(&rows), expected, "{name}");
    }
}

#[test]
fn the_last_try_of_an_item_in_a_run_counts_by_how_the_item_ended_there() {
    use Said::{Done, NotDone};
    let s = || vec![sized("a", 0, Size::S)];
    for (name, asks, expected) in [
        (
            "said done, checks still pending: no row yet",
            ends(End::Pending, vec![ask("r1", "a", "glm", 1, Done)]),
            vec![],
        ),
        (
            "said not done, run still going on: no row yet",
            ends(End::Pending, vec![ask("r1", "a", "glm", 1, NotDone)]),
            vec![],
        ),
        (
            "done three times, then the checks failed: not a success",
            ends(End::NotDone, vec![ask("r1", "a", "glm", 1, Done), ask("r1", "a", "glm", 30, Done), ask("r1", "a", "glm", 60, Done)]),
            vec![("glm", Size::S, Outcome::NotDone)],
        ),
        (
            "done and finished done stays the first answer",
            ends(End::Done, vec![ask("r1", "a", "glm", 1, Done)]),
            vec![("glm", Size::S, Outcome::First)],
        ),
        (
            "done, a repair in between, finished done",
            ends(End::Done, vec![ask("r1", "a", "glm", 1, Done), ask("r1", "a", "glm", 30, Done)]),
            vec![("glm", Size::S, Outcome::Repaired)],
        ),
        (
            "lost is not the model's failure",
            ends(End::Cut, vec![ask("r1", "a", "glm", 1, Done)]),
            vec![("glm", Size::S, Outcome::Cut)],
        ),
        (
            "finished not done and tried again in a later run: given on",
            [
                ends(End::NotDone, vec![ask("r1", "a", "glm", 1, Done)]),
                ends(End::Done, vec![ask("r2", "a", "gpt", 40, Done)]),
            ]
            .concat(),
            vec![("glm", Size::S, Outcome::GivenOn), ("gpt", Size::S, Outcome::First)],
        ),
        (
            "a lost run is its own try, also when the same model takes the item again",
            [
                ends(End::Cut, vec![ask("r1", "a", "glm", 1, Done)]),
                ends(End::Done, vec![ask("r2", "a", "glm", 40, Done)]),
            ]
            .concat(),
            vec![("glm", Size::S, Outcome::Cut), ("glm", Size::S, Outcome::First)],
        ),
        (
            "said done, repaired by another model in the same run: given on",
            ends(End::Done, vec![ask("r1", "a", "glm", 1, Done), ask("r1", "a", "gpt", 30, Done)]),
            vec![("glm", Size::S, Outcome::GivenOn), ("gpt", Size::S, Outcome::First)],
        ),
        (
            "an old run without a final outcome is read by its last ask",
            ends(End::Unknown, vec![ask("r1", "a", "glm", 1, Done)]),
            vec![("glm", Size::S, Outcome::First)],
        ),
    ] {
        let expected: Vec<_> = expected.into_iter().map(|(m, s, o)| (m.to_owned(), s, o)).collect();
        assert_eq!(outcomes(&attempts(&asks, &s())), expected, "{name}");
    }
}

#[test]
fn the_returned_value_of_a_finished_run_says_how_each_item_ended() {
    let finals = json!([
        {"id":"a","outcome":"done"}, {"id":"b","outcome":"not_done"}, {"id":"c","outcome":"lost"},
        {"id":"d","outcome":"unsent"}, {"id":"e","outcome":"gone"}, {"id":"f","heldBy":"x"}, {"id":"g","outcome":"quota"},
        {"id":"h","outcome":"sign_in_refused"}
    ]);
    for (finals, ended, item, expected) in [
        (Some(&finals), true, "a", End::Done),
        (Some(&finals), true, " A ", End::Done),
        (Some(&finals), true, "b", End::NotDone),
        (Some(&finals), true, "c", End::Cut),
        (Some(&finals), true, "d", End::Cut),
        (Some(&finals), true, "e", End::Cut),
        (Some(&finals), true, "g", End::Cut),
        (Some(&finals), true, "h", End::Cut),
        (Some(&finals), true, "f", End::Unknown),
        (Some(&finals), true, "z", End::Unknown),
        (Some(&finals), false, "a", End::Pending),
        (None, false, "a", End::Pending),
        (None, true, "a", End::Unknown),
        (Some(&json!({"dispatch":{}})), true, "a", End::Unknown),
    ] {
        assert_eq!(end_of(finals, ended, item), expected, "{item} {ended}");
    }
    let run = json!({"dispatch": {"k1": {"hand_out_item":["p","a"],"model":"glm","dispatched_at":60000}}, "journal": {}});
    assert_eq!(dispatches("run", &run, Some(&json!([{"id":"a","outcome":"not_done"}])), true)[0].end, End::NotDone);
}

#[test]
fn a_try_spans_from_the_first_ask_to_the_last_answer_and_keeps_its_chats() {
    let mut second = ask("r1", "a", "glm", 20, Said::Done);
    second.session = Some("r1-a-1".into());
    let rows = attempts(&[ask("r1", "a", "glm", 1, Said::NotDone), second], &[sized("a", 0, Size::S)]);
    assert_eq!(rows[0].minutes, Some(29.0));
    assert_eq!(rows[0].sessions, vec!["r1-a-1".to_owned()]);
}

#[test]
fn journal_entries_say_how_an_ask_ended() {
    for (journal, ended, expected) in [
        (Some(json!({"ok":true,"value":{"outcome":"done","result":"x"}})), false, Said::Done),
        (Some(json!({"ok":true,"value":{"outcome":"not_done","result":"x"}})), true, Said::NotDone),
        (Some(json!({"settlement":{"result":{"ok":true,"value":{"outcome":"done"}}}})), true, Said::Done),
        (Some(json!({"ok":false,"error":"Usage limit reached, try at 5pm"})), true, Said::Cut),
        (Some(json!({"ok":false,"error":"herder restarted while waiting"})), true, Said::Cut),
        (Some(json!({"ok":false,"error":"schema mismatch"})), true, Said::Failed),
        (None, true, Said::Cut),
        (None, false, Said::Waiting),
    ] {
        assert_eq!(said(journal.as_ref(), ended), expected, "{journal:?} {ended}");
    }
}

#[test]
fn only_asks_of_the_hand_out_are_read_from_a_run() {
    let run = json!({
        "dispatch": {
            "k1": {"hand_out_item":["p","a"],"model":"glm","dispatched_at":60000,"last_activity_at":120000,"session_ref":"s1"},
            "k2": {"model":"glm","dispatched_at":60000},
            "k3": {"hand_out_item":["p","b"],"model":"gpt","dispatched_at":60000}
        },
        "journal": {"k1": {"ok":true,"value":{"outcome":"done","result":"r"}}}
    });
    let asks = dispatches("run", &run, None, true);
    assert_eq!(asks.len(), 2);
    let a = asks.iter().find(|d| d.item == "a").unwrap();
    assert_eq!((a.said, a.answered_ms, a.session.as_deref()), (Said::Done, Some(120000), Some("s1")));
    let b = asks.iter().find(|d| d.item == "b").unwrap();
    assert_eq!((b.said, b.answered_ms), (Said::Cut, None));
}

#[test]
fn the_cost_page_report_gives_each_chat_its_price() {
    let report = json!({"jobs":[{"branches":[
        {"session":"s1","models":{"a":{"apiUsd":0.5,"unpriced":false},"b":{"apiUsd":0.25,"unpriced":false}}},
        {"session":"s2","models":{"a":{"apiUsd":1.0,"unpriced":true}}}
    ]}]});
    let costs = session_costs(&report);
    assert_eq!(costs.get("s1"), Some(&0.75));
    assert_eq!(costs.get("s2"), None);
}

fn row(model: &str, size: Size, outcome: Outcome, minutes: f64, session: &str) -> Row {
    Row { model: model.into(), effort: None, size, outcome, minutes: Some(minutes), sessions: vec![session.into()], started_ms: 0, has_all_sessions: true }
}

#[test]
fn rows_become_a_table_of_models_and_sizes() {
    let mut rows = vec![
        row("glm", Size::S, Outcome::First, 10., "a"),
        row("glm", Size::S, Outcome::Repaired, 30., "b"),
        row("glm", Size::S, Outcome::GivenOn, 20., "c"),
        row("glm", Size::S, Outcome::Cut, 99., "d"),
        row("gpt", Size::L, Outcome::NotDone, 50., "e"),
    ];
    let costs = [("a", 1.0), ("b", 3.0), ("d", 100.0)].into_iter().map(|(k, v)| (k.to_owned(), v)).collect();
    let table = table(&rows, &costs);
    let glm = &table.cells[0];
    assert_eq!((glm.model.as_str(), glm.size), ("glm", Size::S));
    assert_eq!((glm.given, glm.first, glm.repaired, glm.given_on, glm.not_done, glm.cut), (4, 1, 1, 1, 0, 1));
    assert_eq!(glm.minutes, Some(20.0), "a cut is not counted in the time");
    assert_eq!(glm.usd, Some(2.0), "only priced tries, cut ones left out");
    assert!(glm.sparse, "three counted tries are too few");
    assert_eq!(glm.percent, None);
    let gpt = &table.cells[1];
    assert_eq!((gpt.model.as_str(), gpt.size, gpt.not_done, gpt.usd), ("gpt", Size::L, 1, None));

    rows = (0..20).map(|n| row("glm", Size::M, if n < 15 { Outcome::First } else { Outcome::NotDone }, n as f64, "x")).collect();
    rows.push(row("glm", Size::M, Outcome::Cut, 1., "x"));
    let cell = &super::model_results::table(&rows, &Default::default()).cells[0];
    assert!(!cell.sparse);
    assert_eq!(cell.percent, Some(Percent { first: 75, repaired: 0, given_on: 0, not_done: 25 }));
    assert_eq!(cell.minutes, Some(9.5));

    rows.truncate(19);
    let cell = &super::model_results::table(&rows, &Default::default()).cells[0];
    assert_eq!(cell.percent, None, "no percentages below 20 tries");
    assert!(!cell.sparse);
}

#[test]
fn a_red_pr_is_not_solved_and_only_the_first_try_counts_as_solved() {
    let finals = json!([{"id": "a", "outcome": "done", "red": true}, {"id": "b", "outcome": "done"}]);
    assert_eq!((end_of(Some(&finals), true, "a"), end_of(Some(&finals), true, "b")), (End::NotDone, End::Done));
    let row = |outcome| super::model_results::Row { model: "m".into(), effort: None, size: Size::S, outcome, minutes: None, sessions: vec![], started_ms: 0, has_all_sessions: false };
    let rows = [Outcome::First, Outcome::Repaired, Outcome::NotDone, Outcome::GivenOn, Outcome::Cut].map(row);
    assert_eq!(super::model_results::tried(&rows), [(("m".to_owned(), Size::S), (1, 3))].into());
}

#[test]
fn only_five_priced_finished_medium_items_make_a_usual_cost() {
    let row = |model: &str, size, outcome, session: &str| Row {
        model: model.into(), effort: None, size, outcome, minutes: None, sessions: vec![session.into()], started_ms: 10, has_all_sessions: true,
    };
    let mut rows = vec![
        row("opencodex/gpt-6.2-sol", Size::M, Outcome::First, "one"),
        row("gpt-6.2-sol", Size::M, Outcome::First, "two"),
        row("gpt-6.2-sol", Size::M, Outcome::Repaired, "three"),
        row("gpt-6.2-sol", Size::M, Outcome::First, "four"),
        row("gpt-6.2-sol", Size::M, Outcome::First, "unpriced"),
        row("gpt-6.2-sol", Size::M, Outcome::NotDone, "outlier"),
        row("gpt-6.2-sol", Size::M, Outcome::GivenOn, "outlier"),
        row("gpt-6.2-sol", Size::M, Outcome::Cut, "outlier"),
        row("gpt-6.2-sol", Size::S, Outcome::First, "outlier"),
        row("gpt-6.3-astra", Size::M, Outcome::First, "outlier"),
    ];
    let mut costs = std::collections::BTreeMap::from([
        (("one", "opencodex/gpt-6.2-sol"), 1.),
        (("two", "gpt-6.2-sol"), 2.),
        (("three", "gpt-6.2-sol"), 3.),
        (("four", "gpt-6.2-sol"), 7.),
        (("unpriced", "gpt-6.3-astra"), 100.),
        (("outlier", "gpt-6.2-sol"), 100.),
        (("outlier", "gpt-6.3-astra"), 100.),
    ]);
    let typical = |rows: &[Row], costs: &std::collections::BTreeMap<(&str, &str), f64>| {
        finished_medium_costs(rows, 10, &json!({}), |session, model| costs.get(&(session, model)).copied())
    };
    assert!(typical(&rows, &costs).is_empty());
    let mut repaired = row("opencodex/gpt-6.2-sol#high", Size::M, Outcome::Repaired, "five");
    repaired.sessions.push("missing".into());
    rows.push(repaired);
    costs.insert(("five", "opencodex/gpt-6.2-sol#high"), 6.);
    assert!(typical(&rows, &costs).is_empty());
    costs.insert(("missing", "opencodex/gpt-6.2-sol#high"), 1.);
    rows.last_mut().unwrap().started_ms = 9;
    assert!(typical(&rows, &costs).is_empty(), "the first dispatch predates the report");
    rows.last_mut().unwrap().started_ms = 10;
    rows.last_mut().unwrap().has_all_sessions = false;
    assert!(typical(&rows, &costs).is_empty(), "one dispatch has no session ID");
    rows.last_mut().unwrap().has_all_sessions = true;
    assert_eq!(typical(&rows, &costs),
        std::collections::BTreeMap::from([("gpt-6.2-sol".into(), 3.)]));
}

#[test]
fn finished_medium_costs_group_claude_aliases_under_the_rate_model() {
    let prices = json!({"models":{
        "anthropic/claude-sonnet-5-6":{"models_dev":{"model":{"release_date":"2026-01-01"}}}
    }});
    let models = ["sonnet", "claude-sonnet-5-6", "sonnet", "claude/sonnet", "claude-sonnet-5-6"];
    let mut asks = models.iter().enumerate().map(|(n, model)| {
        ask("run", &format!("item-{n}"), model, 2, Said::Done)
    }).collect::<Vec<_>>();
    let sizes = asks.iter().map(|ask| sized(&ask.item, 0, Size::M)).collect::<Vec<_>>();
    let estimate = |asks: &[Dispatch]| {
        finished_medium_costs(&attempts(asks, &sizes), 2 * MIN, &prices, |_, _| Some(3.))
    };
    assert_eq!(estimate(&asks), [("claude-sonnet-5-6".into(), 3.)].into());
    asks[0].at_ms -= 1;
    assert!(estimate(&asks).is_empty());
}
