use super::*;

#[test]
fn planner_hands_the_next_item_to_a_worker() {
    let mut models = models();
    models.sizes.insert(Size::L, vec![worker_models::Level::One("GLM".into())]);
    let starts = |file: &str| startable(configured, &fold(file), "p", &models, 4, 0, "r1", &[], &mut Slots::default());
    let file = item("plan", r#", "level":"direction""#) + &item("old", r#", "parent":"plan","state":"done","note":"verified""#);
    let batch = starts(&file);
    assert_eq!(batch.len(), 1);
    assert!(batch[0].prompt.contains("verified"));
    let active = file + &item("plan", r#", "state":"active","assignee":"herder-hands-r1""#);
    assert!(starts(&active).is_empty());
    let filed = active + &item("next", r#", "parent":"plan","size":"S""#) + &item("plan", r#", "state":"open","note":"continue""#);
    assert_eq!(starts(&filed).iter().map(|s| &s.id).collect::<Vec<_>>(), ["next"]);
}

#[test]
fn planner_lead_gets_one_hour_and_can_decide() {
    use crate::application::coordination::channel::{Clock, due_lines};
    let mut models = models();
    models.sizes.insert(Size::L, vec![worker_models::Level::One("GLM".into())]);
    let starts = |file: &str, now, settings: &WorkerModels| startable(configured, &fold(file), "p", settings, 4, now, "r1", &[], &mut Slots::default());
    let plan = item("d", r#", "level":"direction","lead":"coordinator@p","at":"1970-01-01""#);
    assert_eq!(starts(&plan, 0, &models).len(), 1);
    let held = plan + "{\"type\":\"address\",\"from\":\"a\",\"name\":\"coordinator\",\"kind\":\"role\",\"holder\":\"bob\",\"untilMs\":99999999,\"atMs\":0}\n";
    let clock = Clock { at: "1970-01-01", now_ms: 0, new_id: "letter" };
    let letters = due_lines(&fold(&held), "p", &clock);
    assert_eq!(letters.len(), 1);
    let sent = held + &letters[0] + "\n";
    assert!(due_lines(&fold(&sent), "p", &clock).is_empty());
    assert!(starts(&sent, 3599999, &models).is_empty());
    assert_eq!(starts(&sent, 3600000, &models)[0].prompt, fold(&sent).posts[0].text);
    models.planner = Some(false);
    assert!(starts(&sent, 3600000, &models).is_empty());
    models.projects.get_mut("p").unwrap().planner = Some(true);
    assert_eq!(starts(&sent, 3600000, &models).len(), 1);
    let decided = sent + &item("d", r#", "note":"decided","at":"1970-01-01T00:10:00Z""#);
    assert!(starts(&decided, 3600000, &models).is_empty());
}

#[test]
fn planner_walk_large_topic() {
    use crate::application::coordination::channel::{Clock, due_lines};
    let mut file = String::new();
    for n in 0..300 { file += &item(&format!("d{n}"), r#", "level":"direction","lead":"a""#); }
    for n in 0..1700 { file += &item(&format!("x{n}"), &format!(r#", "parent":"d{}","size":"S""#, n % 300)); }
    let c = fold(&file);
    assert_eq!(c.tasks.len(), 2000);
    let clock = Clock { at: "1970-01-01", now_ms: 0, new_id: "letter" };
    let models = models();
    let start = std::time::Instant::now();
    assert!(due_lines(&c, "p", &clock).is_empty());
    assert_eq!(startable(configured, &c, "p", &models, 4, 0, "r1", &[], &mut Slots::default()).len(), 4);
    eprintln!("planner walk: {:?}", start.elapsed());
}

#[test]
fn only_leaf_starts_and_cancellation_is_reversible() {
    let file = item("plan",r#", "size":"S""#) + &item("leaf",r#", "parent":"plan","size":"S""#);
    assert_eq!(ids(&file,"p",4),["leaf"]);
    let cancelled = file + "{\"type\":\"task\",\"from\":\"lead\",\"id\":\"plan\",\"state\":\"cancelled\"}\n";
    assert!(ids(&cancelled,"p",4).is_empty());
    assert_eq!(ids(&(cancelled + r#"{"type":"task","from":"lead","id":"plan","state":"open"}"#),"p",4),["leaf"]);
}

#[test]
fn an_item_returned_by_a_member_skips_that_member_in_the_route() {
    let models: WorkerModels = serde_json::from_value(json!({
        "sizes": {"S": ["Author", "Other", "GLM"]},
        "projects": {"p": {"folder": "/srv/p"}},
        "places": {
            "Author": {"members": ["author"]},
            "Other": {"members": ["other"]},
            "GLM": {"instance": "oc", "model": "glm"}
        }
    })).unwrap();
    let file = r#"{"type":"task","id":"one","from":"author","text":"do","size":"S","state":"active","assignee":"author"}
{"type":"task","id":"one","from":"author","state":"open","note":"give it to a worker, not to me"}"#;
    let mut slots = Slots::default();
    slots.free_members([("other".to_owned(), 1)].into());

    let starts = startable(configured, &fold(file), "p", &models, 1, 0, "r1", &[], &mut slots);

    assert_eq!(starts.len(), 1);
    assert_eq!(json!(starts[0].route), json!([
        {"members": ["other"]},
        {"instance": "oc", "model": "glm"}
    ]));
}

#[test]
fn what_a_free_member_takes_costs_the_project_no_number() {
    let models: WorkerModels = serde_json::from_value(json!({"sizes":{"M":["Dot","GLM"]},"projects":{"p":{"folder":"/srv/p"}},
        "places":{"Dot":{"members":["pro100-dot"]},"GLM":{"instance":"oc","model":"glm"}}})).unwrap();
    let models = crate::application::coordination::worker_models::tidy(models);
    let item = |id: &str, more: &str| format!("{{\"type\":\"task\",\"id\":\"{id}\",\"from\":\"lead\",\"text\":\"do\",\"size\":\"M\"{more}}}\n");
    let file = item("held", r#","assignee":"pro100-dot","state":"active""#) + &item("a", "") + &item("b", "") + &item("c", "");
    let ids = |room: usize| {
        let mut slots = Slots::default();
        slots.free_members([("pro100-dot".to_owned(), room)].into());
        startable(configured, &fold(&file), "p", &models, 1, 0, "r1", &[], &mut slots).len()
    };
    assert_eq!(ids(0), 1, "the held item of a member takes no number, one start is left");
    assert_eq!(ids(2), 3, "two go to the member, one to the model");
}

#[test]
fn forced_routes_offer_a_dot_at_every_size_without_bypassing_project_rules() {
    let models: WorkerModels = serde_json::from_value(json!({
        "sizes": {"S": ["Luna", "GLM", "DeepSeek", "Dot"], "M": ["Luna"], "L": ["Luna"]},
        "places": {"Luna":{"instance":"luna"}, "GLM":{"instance":"glm"},
            "DeepSeek":{"instance":"ds"}, "Dot":{"members":["maha-dot","pro100-dot"]}},
        "accountPlaces": {"gpt/maha": ["maha-dot"], "gpt/pro100": ["pro100-dot"]},
        "projects": {"p":{"exceptAccounts":["gpt/maha"]}, "no-dots":{"without":["Dot"]},
            "ci-repair":{"sizes":{"S":["GLM"]}}}
    })).unwrap();
    let route = |topic, size: &str, more: &str| {
        let line = format!(r#","size":"{size}"{more}"#);
        let task = fold(&item("a", &line)).tasks.into_values().next().unwrap();
        worker_models::project_route(&models, topic, &names(&models, topic, &task, task.size.unwrap()))
    };
    for size in ["S", "M", "L"] {
        let path = route("p", size, r#","urgent":true"#);
        assert_eq!(path[0].members, ["pro100-dot"], "{size}");
        assert_eq!(path[1].instance, "luna");
    }
    assert_eq!(route("p", "S", "")[0].instance, "luna");
    assert_eq!(route("no-dots", "S", r#","urgent":true"#)[0].instance, "luna");
    assert_eq!(route("p", "S", r#","urgent":true,"withoutGPT":true"#)[0].instance, "luna");
    assert_eq!(route("ci-repair", "S", r#","urgent":true"#)[1].instance, "glm");
}

#[test]
fn free_dot_room_goes_to_forced_work_before_ordinary_work_in_any_project() {
    let models: WorkerModels = serde_json::from_value(json!({
        "sizes":{"S":["Dot","GLM"]}, "places":{"Dot":{"members":["maha-dot","pro100-dot"]}, "GLM":{"instance":"oc"}},
        "accountPlaces":{"gpt/maha":["maha-dot"], "gpt/pro100":["pro100-dot"]},
        "projects":{"p":{"folder":"/srv/p","exceptAccounts":["gpt/maha"]}, "other":{"folder":"/srv/other"}}
    })).unwrap();
    let forced = fold(&item("urgent", r#","size":"S","urgent":true"#));
    let ordinary = fold(&item("normal", r#","size":"S""#));
    for room in [0, 1] {
        let mut slots = Slots::default();
        slots.free_members([("maha-dot".into(), 1), ("pro100-dot".into(), room)].into());
        let (starts, used) = startable_pass(configured, &forced, "p", &models, 1, 0, "r", &[], &mut slots, Some(true), (0, false));
        assert_eq!(starts[0].route.last().unwrap().instance, "oc");
        assert_eq!(starts[0].route[0].members.len(), room);
        assert_eq!(used, 1 - room);
        let (starts, _) = startable_pass(configured, &ordinary, "other", &models, 1, 0, "r", &[], &mut slots, Some(false), (0, false));
        assert_eq!(starts[0].route[0].members, ["maha-dot"]);
    }
}
