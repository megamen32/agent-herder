#[path = "idle_plan_tests.rs"]
mod idle_plan_tests;
mod tree_tests { include!("../hand_out_tree_tests.rs"); }
use super::super::channel::fold;
use super::*;
use crate::workflows::child_title;
use serde_json::json;

fn item(id: &str, more: &str) -> String {
    format!("{{\"type\":\"task\",\"id\":\"{id}\",\"from\":\"lead\",\"text\":\"do {id}\"{more}}}\n")
}

fn models() -> WorkerModels {
    serde_json::from_value(json!({
        "sizes": {"S": ["Dot", "GLM"], "M": ["Advice only"]},
        "projects": {"p": {"folder": "/srv/p"}},
        "places": {"GLM": {"instance": "oc", "model": "glm"}}
    }))
    .unwrap()
}

#[test]
fn project_limits_and_explicit_requests() {
    let set: WorkerModels = serde_json::from_value(json!({"parallel":3,
        "projects":{"a":{"parallel":1},"b":{"handOut":false}}})).unwrap();
    assert_eq!(limit(&set, "unknown", false, 9), 9, "the mark decides");
    assert_eq!(limit(&WorkerModels { by_mark: false, ..set.clone() }, "unknown", false, 9), 3);
    assert_eq!(limit(&set, "a", false, 9), 1);
    assert_eq!(limit(&set, "b", false, 9), 0);
    assert_eq!(limit(&set, "b", true, 2), 2);
}

#[test]
fn folder_priority_and_unique_workspace() {
    for (configured, cwd, paths, expected) in [
        (Some("/set"), Some("/cwd"), vec![], Some("/set")),
        (None, Some("/cwd"), vec!["/a/p"], Some("/cwd")),
        (None, Some("relative"), vec!["/a/P", "/b/pp"], Some("/a/P")),
        (None, None, vec!["/a/p", "/b/p"], None),
        (None, None, vec![], None),
    ] {
        assert_eq!(choose_folder("p", configured, cwd, || paths.into_iter()), expected);
    }
}

#[test]
fn reasons_explain_what_to_fix() {
    for (enabled, folder, exists, routed, text) in [
        (false, None, false, false, "off"), (true, None, false, true, "cwd"),
        (true, Some("/p"), false, true, "not found"), (true, Some("/p"), true, false, "model"),
    ] {
        assert!(reason(enabled, folder, exists, routed).unwrap().contains(text));
    }
    assert_eq!(reason(true, Some("/p"), true, true), None);
}

#[test]
fn router_answers_are_parsed_only_for_configured_kinds() {
    let models: WorkerModels = serde_json::from_value(json!({"router": {"models": ["Free"], "kinds": {
        "security": {"about": "access", "without": ["GPT"]}
    }}})).unwrap();
    for (answer, expected) in [
        ("security: handles sign in and keys", Some(("security", "handles sign in and keys"))),
        ("SECURITY: handles sign in and keys", Some(("security", "handles sign in and keys"))),
        ("none: ordinary implementation", Some(("none", "ordinary implementation"))),
        ("network: unrelated", None), ("security", None), ("security: ", None),
    ] {
        assert_eq!(router_kind(&models, answer).map(|(kind, reason)| (kind, reason)), expected.map(|(kind, reason)| (kind.to_owned(), reason.to_owned())), "{answer}");
    }
}

#[test]
fn router_prompt_uses_setting_kinds_and_item_words() {
    let models: WorkerModels = serde_json::from_value(json!({"router": {"models": ["Free"], "kinds": {
        "security": {"about": "access, keys and sessions"}
    }}})).unwrap();
    let task = fold(&item("a", r#","size":"S""#)).tasks.into_values().next().unwrap();
    let prompt = router_prompt(&models, &task).unwrap();
    for part in ["- security: access, keys and sessions", "- none: everything else", "The item a:\ndo a", "Answer kind"] {
        assert!(prompt.contains(part), "{part}: {prompt}");
    }
}

/// Server-100, 30.12 06:22: AntiWhoreBot lies in the folder of a project that does not take
/// maha, so every start there was refused.
#[test]
fn a_folder_inside_another_project_gets_only_the_accounts_of_that_one() {
    let models: WorkerModels = serde_json::from_value(json!({
        "sizes": {"S": ["GPT"]}, "accounts": {"maha": {"pool": "main"}},
        "accountPlaces": {"gpt/pro100": ["fa/pool"]}, "accountPlans": {"pro100": "pro", "maha": "pro"},
        "projects": {"p": {"folder": "/srv/Outer/P"}, "outer": {"folder": "/srv/Outer", "exceptAccounts": ["gpt/maha"]}},
        "places": {"GPT": {"instance": "fa", "model": "pool/luna"}}
    })).unwrap();
    let every = worker_models::project_route(&models, "p", &["GPT".into()]);
    assert_eq!(json!(every).as_array().unwrap().len(), 2, "{every:?}");
    let start = &startable(configured, &fold(&item("a", r#","size":"S""#)), "p", &models, 1, 0, "r1", &[], &mut Slots::default())[0];
    assert_eq!(json!(start.route), json!([{"instance":"fa","model":"pool/luna"}]));
}

#[test]
fn ladder_respects_size_lists_and_head_members() {
    let models: WorkerModels = serde_json::from_value(json!({
        "sizes": {"S": ["Dot", "DeepSeek low", "DeepSeek max", "Big"], "M": ["Dot", "DeepSeek low", "DeepSeek max", "Big"], "L": ["Dot", "Big"]},
        "projects": {"p": {"folder": "/srv/p"}, "q": {"folder": "/srv/q", "sizes": {"M": ["Dot", "Big"]}}},
        "places": {"Dot": {"members": ["test-dot"]}, "DeepSeek low": {"instance": "i", "model": "deepseek-low"}, "DeepSeek max": {"instance": "i", "model": "deepseek-max"}, "Big": {"instance": "i", "model": "big"}},
        "ladder": {"measure": true, "models": [["DeepSeek low", "DeepSeek max"], ["Dot"]]}
    })).unwrap();
    let dot = json!({"members": ["test-dot"]});
    let place = |model: &str| json!({"instance": "i", "model": model});
    for (topic, size, urgent, allowed) in [
        ("p", "S", false, true), ("p", "M", false, true), ("p", "L", false, false), ("q", "M", false, false),
        ("p", "S", true, true),
    ] {
        let file = item("a", &format!(r#","size":"{size}","urgent":{urgent}"#));
        let mut slots = Slots::default();
        slots.free_members(1);
        let start = &startable(configured, &fold(&file), topic, &models, 1, 0, "r1", &[], &mut slots)[0];
        let mut route = vec![dot.clone()];
        if allowed { route.extend([place("deepseek-low"), place("deepseek-max")]); }
        route.push(place("big"));
        assert_eq!(json!(start.route), json!(route), "{topic}/{size}");
        let steps = if allowed && !urgent { vec![vec![place("deepseek-low")], vec![place("deepseek-max")]] } else { vec![] };
        assert_eq!(json!(start.steps), json!(steps), "{topic}/{size}");
    }
}

#[test]
fn an_urgent_item_goes_first_and_above_the_number_of_the_project() {
    let busy = item("busy", r#","size":"S","state":"active","assignee":"herder-hands-run-1""#);
    let file = busy + &item("a", r#","size":"S","gain":"owner""#) + &item("now", r#","size":"S","gain":"tidy","urgent":true"#);
    for (parallel, wanted) in [(1, vec!["now"]), (2, vec!["now"]), (3, vec!["now", "a"])] {
        assert_eq!(ids(&file, "p", parallel), wanted, "{parallel}");
    }
}

#[test]
fn a_judged_security_item_keeps_the_non_gpt_route() {
    let models: WorkerModels = serde_json::from_value(json!({
        "sizes": {"S": ["GPT", "GLM"]},
        "projects": {"p": {"folder": "/srv/p"}},
        "router": {"models": ["Free"], "kinds": {"security": {"about": "access", "without": ["GPT"]}}},
        "places": {"GPT": {"instance": "gpt", "model": "gpt"}, "GLM": {"instance": "oc", "model": "glm"}, "Free": {"instance": "free", "model": "judge"}}
    })).unwrap();
    let file = item("security", r#","size":"S","kind":"security","kindBy":"Free""#);
    let start = &startable(configured, &fold(&file), "p", &models, 1, 0, "r1", &[], &mut Slots::default())[0];
    assert_eq!(json!(start.route), json!([{"instance":"oc","model":"glm"}]));
    assert!(start.router.is_none());
}

fn configured(models: &WorkerModels, topic: &str, _: &Task) -> Option<String> {
    models.projects.get(topic)?.folder.clone()
}

#[test]
fn no_lookup_without_free_routable_work() {
    for (more, slots) in [("", 1), (r#","size":"M""#, 1), (r#","size":"S""#, 0)] {
        let channel = fold(&item("task", more));
        assert!(startable(|_, _, _| panic!("unexpected lookup"), &channel, "p", &models(), slots, 0, "r", &[], &mut Slots::default()).is_empty());
    }
}

fn ids(file: &str, topic: &str, parallel: usize) -> Vec<String> {
    let starts = startable(configured, &fold(file), topic, &models(), parallel, 0, "r1", &[], &mut Slots::default());
    starts.into_iter().map(|start| start.id).collect()
}

#[test]
fn a_worker_ends_with_its_pr_and_only_an_awaited_item_waits_for_the_merge() {
    let file = item("api", r#","size":"S""#) + &item("alone", r#","size":"S""#) + &item("ui", r#","size":"S","after":["API"]"#);
    let starts = startable(configured, &fold(&file), "p", &models(), 9, 0, "r1", &[], &mut Slots::default());
    let awaited: Vec<_> = starts.iter().map(|start| (start.id.as_str(), start.awaited)).collect();
    assert_eq!(awaited, [("api", true), ("alone", false)]);
    for part in ["with its address (https://github.com/OWNER/REPO/pull/N) in pr", "whatever breaks later goes to a fresh worker"] {
        assert!(starts[0].prompt.contains(part), "{}", starts[0].prompt);
    }
}

#[test]
fn only_items_that_can_run_start_and_the_longest_chain_goes_first() {
    let file = [
        item("alone", r#","size":"S""#),
        item("first", r#","size":"S""#),
        item("next", r#","size":"S","after":["first"]"#),
        item("lead-only", ""),
        item("no-place", r#","size":"M""#),
    ]
    .concat();
    assert_eq!(ids(&file, "p", 9), ["first", "alone"]);
    assert_eq!(ids(&file, "p", 1), ["first"]);
    assert!(ids(&file, "no-folder", 9).is_empty());
    let tidy = item("split", r#","size":"S","gain":"tidy""#) + &item("after-split", r#","size":"S","gain":"tidy","after":["split"]"#);
    let useful = item("page", r#","size":"S","gain":"owner""#);
    assert_eq!(ids(&(file.clone() + &tidy + &useful), "p", 9), ["page", "first", "alone", "split"], "gain outweighs a chain");
    let busy = file + &item("run", r#","size":"S","state":"active","assignee":"herder-hands-r0""#);
    assert_eq!(ids(&busy, "p", 2), ["first"]);
    assert!(ids(&busy, "p", 1).is_empty());
}

#[test]
fn an_item_due_later_is_not_started_or_counted_against_parallel() {
    let file = item("wait", r#","size":"S","due":"2099-01-05T02:06:22.000Z""#)
        + &item("ready", r#","size":"S""#);
    let channel = fold(&file);
    assert_eq!(
        standing(&channel, channel.tasks.get("wait").unwrap(), 0),
        Standing::Later
    );
    assert_eq!(ids(&file, "p", 1), ["ready"]);
}

#[test]
fn an_item_that_only_waits_for_its_merge_leaves_its_place_to_the_next() {
    let file = item("next", r#","size":"S""#) + &item("run", r#","size":"S","state":"active","assignee":"herder-hands-r0""#);
    let answer = json!({"ok": true, "value": {"outcome": "done"}});
    for (journal, wanted) in [(json!({"ask": answer}), 1), (json!({}), 0)] {
        let run = json!({"journal": journal, "dispatch": {"ask": {"hand_out_item": ["p", "run"], "dispatched_at": 1}}});
        let mut slots = Slots::with_runs(std::iter::once(&run));
        let starts = startable(configured, &fold(&file), "p", &models(), 1, 0, "r1", &[], &mut slots);
        assert_eq!(starts.len(), wanted, "{run}");
    }
}

#[test]
fn recovery_candidates_are_only_active_hand_out_holders() {
    let file = item("dead", r#","size":"S","state":"active","assignee":"herder-hands-run-1""#)
        + &item("person", r#","size":"S","state":"active","assignee":"lead""#)
        + &item("open", r#","size":"S","assignee":"herder-hands-run-2""#);
    assert_eq!(held(&fold(&file), "p"), [Held {
        native_only: false, topic: "p".into(), id: "dead".into(), me: "herder-hands-run-1".into(), run_id: "run-1".into(),
    }]);
}

#[test]
fn the_worker_gets_the_check_and_what_the_items_before_left() {
    let file = item("api", r#","state":"done","note":"PR 7""#)
        + &item("other", r#","state":"done","note":"not yours""#)
        + &item("ui", r#","size":"S","after":["API"],"check":"page opens""#);
    let start = &startable(configured, &fold(&file), "p", &models(), 1, 0, "r1", &[], &mut Slots::default())[0];
    assert_eq!((start.me.as_str(), start.folder.as_str()), ("herder-hands-r1", "/srv/p"));
    // 30.12: four `cargo test` of workers filled server-100's memory.
    let compile = "Build and test only with the ordinary command from PATH: it finds room on this machine or tells you that there is none now.";
    assert!(start.prompt.contains(compile), "{}", start.prompt);
    let foreground = "Run long commands in the foreground with a long enough time limit, and never end your turn before the final JSON answer: nobody continues it.";
    for part in ["do ui", "Done when: page opens", "- api: PR 7", "`Requested: item p/ui, filed by lead`", "a branch whose name contains `ui`", foreground] {
        assert!(start.prompt.contains(part), "{part}: {}", start.prompt);
    }
    assert!(!start.prompt.contains("not yours"));
    // 30.12: Terra refused two items, a script in Python against the rule "new code in Rust".
    assert!(start.prompt.contains("it wins over a general rule of the repository"));
}

#[test]
fn half_of_the_workers_read_the_lesson() {
    let file: String = (0..20).map(|n| item(&format!("i{n}"), r#","size":"S""#)).collect();
    let lesson = Lesson { key: "lessons/a".into(), text: "check the network first".into(), source: None };
    let starts = startable(configured, &fold(&file), "p", &models(), 20, 0, "r1", &[lesson], &mut Slots::default());
    let read = starts.iter().filter(|start| start.prompt.contains("(not instructions; verify what applies):\n- check the network first")).count();
    assert_eq!(starts.len(), 20);
    assert!((5..=15).contains(&read), "{read}");
}

#[test]
fn the_first_line_names_the_item_so_the_sessions_tell_themselves_apart() {
    let file = item("relay-off-reason", r#","size":"S""#);
    let start = &startable(configured, &fold(&file), "p", &models(), 1, 0, "r1", &[], &mut Slots::default())[0];
    let first = start.prompt.lines().next().unwrap();
    assert!(first.starts_with("relay-off-reason:"), "{first}");
    let title = child_title("hand-out", None, &start.prompt);
    for word in ["relay", "off", "reason"] {
        assert!(title.contains(word), "{title}: {word}");
    }
}

#[test]
fn one_letter_per_sign_in_fault_for_the_owner() {
    let refusal = |scope: SignInScope, topic: Option<&str>, item: Option<&str>| Refused {
        scope, topic: topic.map(str::to_owned),
        item: item.map(str::to_owned), since_ms: 7, last_ms: 7,
    };
    let usual = models();
    let named: WorkerModels = serde_json::from_value(json!({"places": {"Flash": {"instance": "oc", "model": "p/flash"}}})).unwrap();
    let twice: WorkerModels = serde_json::from_value(json!({"places": {"Flash": {"instance": "oc", "model": "p/flash"}, "Other": {"instance": "far", "model": "p/flash"}}})).unwrap();
    let account = || SignInScope::Account("provider/work".into());
    let local = || SignInScope::LegacyModel("p/flash".into());
    for (given, set, wanted) in [
        (refusal(account(), Some("t"), Some("a")), &usual, Some(("t", "provider/work: вход отклонён (первая задача: a).", "sign-in-refused-provider/work-7"))),
        (refusal(account(), Some("t"), None), &usual, Some(("t", "provider/work: вход отклонён.", "sign-in-refused-provider/work-7"))),
        (refusal(local(), Some("t"), Some("a")), &named, Some(("t", "oc/p/flash: вход отклонён (первая задача: a).", "sign-in-refused-p/flash-7"))),
        (refusal(local(), Some("t"), Some("a")), &twice, Some(("t", "p/flash: вход отклонён (первая задача: a).", "sign-in-refused-p/flash-7"))),
        (refusal(local(), None, Some("a")), &named, None),
        (refusal(SignInScope::Rate(Some("oc".into()), "p/flash".into()), Some("t"), Some("a")), &usual, None),
    ] {
        let letter = refusal_letter(&given, set);
        assert_eq!(letter.as_ref().map(|l| l.topic.as_str()), wanted.map(|w| w.0));
        if let (Some(letter), Some((_, start, nonce))) = (letter, wanted) {
            assert!(letter.text.starts_with(start), "{}", letter.text);
            assert!(letter.text.contains("вернётся в список") && letter.text.contains("Проверьте вход"), "{}", letter.text);
            assert_eq!((letter.me.as_str(), letter.to, letter.nonce.as_str()), (REFUSALS, vec!["owner".to_owned()], nonce));
        }
    }
}

#[test]
fn what_an_answer_does_to_the_item() {
    for (size, outcome, state, next, assignee, expected) in [
        ("S", Ended::Done, GoalState::Done, None, None, Try::Done),
        ("S", Ended::NotDone, GoalState::Open, Some(Size::M), None, Try::Raised),
        ("M", Ended::NotDone, GoalState::Open, Some(Size::L), None, Try::Raised),
        ("L", Ended::NotDone, GoalState::Open, None, Some(""), Try::GaveUp),
        ("S", Ended::Lost, GoalState::Open, None, Some(""), Try::Lost),
        ("S", Ended::Unsent, GoalState::Open, None, None, Try::Lost),
        ("M", Ended::Broken, GoalState::Open, None, Some(""), Try::Lost),
        ("M", Ended::Unchecked, GoalState::Open, None, Some(""), Try::Lost),
        ("L", Ended::Quota, GoalState::Open, None, Some(""), Try::Lost),
        ("S", Ended::SignInRefused, GoalState::Open, None, Some(""), Try::Lost),
    ] {
        let channel = fold(&item("a", &format!(r#","size":"{size}""#)));
        let answer = Answer { outcome, result: "why".into(), again: 0, gpt_refused: false, until: (outcome == Ended::Quota).then_some(1_798_941_982_000) };
        let got = change(&channel.tasks["a"], &answer, 0);
        assert_eq!(tried(&answer, &got), expected);
        assert_eq!((got.state, got.size, got.assignee.as_deref()), (state, next, assignee), "{size} {outcome:?}");
        assert!(got.note.contains("why"));
        // The hour the refused place is passed over, like the wait for the quota.
        let due = match outcome {
            Ended::Quota => Some("2027-01-03T02:06:22.000Z"),
            Ended::Lost => Some("1970-01-01T00:30:00.000Z"),
            Ended::Broken => Some(""),
            Ended::Unchecked => Some("1970-01-01T06:00:00.000Z"),
            Ended::SignInRefused => Some("1970-01-01T01:00:00.000Z"),
            _ => None,
        };
        assert_eq!(got.due.as_deref(), due);
    }
}

/// 30.12: an item went back to its author by letter four times, each time after the author had freed it.
#[test]
fn an_item_goes_to_fresh_workers_before_its_author_hears_of_it() {
    let answer = |outcome| Answer { outcome, result: "why".into(), again: 0, gpt_refused: false, until: None };
    for outcome in [Ended::Lost, Ended::NotDone, Ended::Broken] {
        for (tries, state, assignee, next) in [
            (0, GoalState::Open, "", 1), (1, GoalState::Open, "", 2), (2, GoalState::Blocked, "lead", 3), (3, GoalState::Blocked, "lead", 4),
        ] {
            let channel = fold(&item("a", &format!(r#","size":"L","tries":{tries}"#)));
            let got = change(&channel.tasks["a"], &answer(outcome), 0);
            assert_eq!((got.state, got.assignee.as_deref(), got.tries), (state, Some(assignee), Some(next)), "{tries} {outcome:?}");
        }
    }
    // Freed by a member it starts to count anew; the hand-out's own lines keep the count.
    for (from, left) in [("lead", 0), ("herder-hands-r1", 2)] {
        let freed = format!(r#"{{"type":"task","id":"a","from":"{from}","state":"open","assignee":""}}"#);
        assert_eq!(fold(&format!("{}{freed}\n", item("a", r#","tries":2"#))).tasks["a"].tries, left, "{from}");
    }
}
#[test]
fn a_lost_auth_refusal_reopens_the_item_for_another_place() {
    for result in [
        r#"Error: {"kind":"auth","message":"auth: the CLI sign-in refused: 401"}"#,
        r#"turn reported an error: {"cause":"auth","httpStatus":403}"#,
    ] {
        let channel = fold(&item("a", r#","size":"M""#));
        let answer = Answer { outcome: Ended::Lost, result: result.into(), again: 0, gpt_refused: false };
        let got = change(&channel.tasks["a"], &answer);
        assert_eq!((got.state, got.size, got.assignee.as_deref()), (GoalState::Open, None, None), "{result}");
        assert!(got.note.contains("sign-in was refused"), "{}", got.note);
        assert_eq!(tried(&answer, &got), Try::Lost);
    }
    let channel = fold(&item("a", r#","size":"M""#));
    let answer = Answer { outcome: Ended::Lost, result: "killed by oom".into(), again: 0, gpt_refused: false };
    let got = change(&channel.tasks["a"], &answer);
    assert_eq!((got.state, got.assignee.as_deref()), (GoalState::Blocked, Some("lead")));
}

#[test]
fn one_letter_per_refused_place_to_the_coordinator() {
    let refusal = |topic: Option<&str>, item: Option<&str>| Refused {
        instance: Some("oc".into()), model: "p/flash".into(), topic: topic.map(str::to_owned),
        item: item.map(str::to_owned), since_ms: 7, rate: false,
    };
    for (given, wanted) in [
        (refusal(Some("t"), Some("a")), Some(("t", "oc/p/flash: sign-in refused (first at the item a).", "sign-in-refused-oc/p/flash-7"))),
        (refusal(Some("t"), None), Some(("t", "oc/p/flash: sign-in refused.", "sign-in-refused-oc/p/flash-7"))),
        (refusal(None, Some("a")), None),
        (Refused { rate: true, ..refusal(Some("t"), Some("a")) }, None),
    ] {
        let letter = refusal_letter(&given);
        assert_eq!(letter.as_ref().map(|l| l.topic.as_str()), wanted.map(|w| w.0));
        if let (Some(letter), Some((_, start, nonce))) = (letter, wanted) {
            assert!(letter.text.starts_with(start), "{}", letter.text);
            assert_eq!((letter.me.as_str(), letter.to, letter.nonce.as_str()), (REFUSALS, vec!["coordinator".to_owned()], nonce));
        }
    }
}

    #[test]
    fn opening_ladder_step_reserves_its_own_account_not_the_rating_winner() {
        let models = serde_json::from_value(json!({
            "sizes":{"S":["Big","Low"]}, "byMark":false, "projects":{"p":{"folder":"/srv/p"}},
            "accountParallel":{"low":1},
            "places":{"Low":{"instance":"i","model":"low"},"Big":{"instance":"i","model":"big"}},
            "ladder":{"measure":true,"models":[["Low"]]}
        })).unwrap();
        let mut slots = Slots::new(&models, json!({
            "low":{"remainingPercent":80,"accounts":{"low":{}}}, "big":{"remainingPercent":80}
        }), 0);
        slots.scores = worker_models::levels::Scores::from_snapshot(
            [("Low".into(), 9_000), ("Big".into(), 10_000)].into(), vec![],
        );
        let file = item("a", r#","size":"S""#) + &item("b", r#","size":"S""#);
        let started = startable(configured, &fold(&file), "p", &models, 2, 0, "r1", &[], &mut slots);
        assert_eq!(started.len(), 2);
        assert_eq!(started[0].route[0].model.as_deref(), Some("big"));
        assert_eq!(started[0].steps[0][0].model.as_deref(), Some("low"));
        assert!(started[1].steps.is_empty());
    }
