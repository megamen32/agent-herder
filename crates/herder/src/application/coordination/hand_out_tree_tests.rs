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
    slots.free_members(1);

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
        slots.free_members(room);
        startable(configured, &fold(&file), "p", &models, 1, 0, "r1", &[], &mut slots).len()
    };
    assert_eq!(ids(0), 1, "the held item of a member takes no number, one start is left");
    assert_eq!(ids(2), 3, "two go to the member, one to the model");
}

#[test]
fn hand_out_releases_cross_topic_work_after_its_prerequisite_closes() {
    use crate::application::coordination::channel::scoped_plan::{Plan, Scope};
    use std::sync::Arc;
    let mut p = fold(&item("ship", r#","size":"S","after":["other/api"]"#));
    let other = |closed| fold(&item("api", if closed { r#","state":"done","note":"ready""# } else { "" }));
    let other_open = other(false);
    let first = Arc::new(Plan::from_channels([("p", &p), ("other", &other_open)]));
    p.scope = Some(Scope::new("p", first.clone(), &p));
    let mut provider = other_open;
    provider.scope = Some(Scope::new("other", first, &provider));
    assert!(crate::application::coordination::channel::waited_for(&provider, "api"));
    let start = |c: &Channel| startable(configured, c, "p", &models(), 1, 0, "r1", &[], &mut Slots::default());
    assert!(start(&p).is_empty());
    let other_done = other(true);
    let next = Arc::new(Plan::from_channels([("p", &p), ("other", &other_done)]));
    p.scope = Some(Scope::new("p", next, &p));
    let started = start(&p);
    assert_eq!(started[0].id, "ship");
    assert!(started[0].prompt.contains("other/api: ready"));
}
