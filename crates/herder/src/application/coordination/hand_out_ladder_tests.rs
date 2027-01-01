use super::*;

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
    assert_eq!(started[1].route[0].model.as_deref(), Some("big"));
    assert!(started[1].steps.is_empty());
}
