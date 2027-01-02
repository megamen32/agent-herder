use super::*;
use crate::application::coordination::channel::fold;
use serde_json::json;

#[test]
fn old_delays_are_attributed_to_the_deferral_event_not_a_later_editor_or_holder() {
    let channel = fold(concat!(
        r#"{"type":"task","id":"a","from":"alice","text":"А","due":"2031-02-01","state":"open","assignee":"bob"}"#,
        "\n",
        r#"{"type":"task","id":"a","from":"editor","title":"Уточнили название"}"#,
        "\n",
        r#"{"type":"task","id":"b","from":"herder-hands-345","text":"Б","due":"2031-02-01","state":"open","note":"ERROR_code-99"}"#,
        "\n",
        r#"{"type":"task","id":"c","from":"owner","text":"В","until":"согласуют дату","state":"open"}"#,
        "\n",
    ));
    let d = deferral(&channel.tasks["a"], 0).unwrap();
    assert_eq!(d.who, "alice");
    assert_eq!(d.reason.as_deref(), Some("причина не указана"));
    assert_eq!(actor("coordinator"), "координатор проекта");
    assert_eq!(actor("session:internal"), "исполнитель");
    let d = deferral(&channel.tasks["b"], 0).unwrap();
    assert_eq!(d.who, "пастух");
    assert_eq!(d.reason.as_deref(), Some("причина не указана"));
    let d = deferral(&channel.tasks["c"], 0).unwrap();
    assert_eq!(d.who, "вы");
    assert_eq!(d.condition.as_deref(), Some("согласуют дату"));
    assert!(deferral(&channel.tasks["a"], i64::MAX).is_none());
}

#[test]
fn queue_uses_a_measured_release_then_stops_when_duration_is_missing() {
    let mut places = [Some(10 * MINUTE), None];
    assert_eq!(
        through_queue(&mut places, 2, Some(5 * MINUTE)),
        Some(10 * MINUTE)
    );
    assert_eq!(through_queue(&mut places, 2, None), Some(15 * MINUTE));
    assert_eq!(through_queue(&mut places, 2, Some(MINUTE)), None);
    let channel = fold(concat!(
        r#"{"type":"task","id":"a","from":"herder-hands-a","state":"active","at":"1970-01-01T00:01:00Z","text":"А","size":"S"}"#,
        "\n",
        r#"{"type":"task","id":"b","from":"author","text":"Б","size":"S","gain":"owner"}"#,
        "\n",
        r#"{"type":"task","id":"c","from":"author","text":"В","size":"S"}"#,
        "\n",
        r#"{"type":"task","id":"d","from":"author","text":"Г","after":["c"],"size":"S"}"#,
        "\n",
    ));
    let models = serde_json::from_value(json!({
        "projects":{"t":{"parallel":1}}, "sizes":{"S":["small"]}, "places":{"small":{"instance":"local","model":"small"}}
    })).unwrap();
    let now = 3 * MINUTE;
    assert_eq!(
        remaining(
            &channel.tasks["a"],
            &BTreeMap::from([(Size::S, 5 * MINUTE)]),
            now
        ),
        Some(3 * MINUTE)
    );
    let snapshot = |durations| {
        Snapshot::from_observations(
            &channel,
            "t",
            &models,
            &Slots::default(),
            Some(&durations),
            now,
            |_| Some("/project"),
        )
    };
    // byMark is true by default: top-level parallel is not a project cap.
    // The project-specific cap above is the scenario under test.
    let marked: WorkerModels = serde_json::from_value(json!({
        "parallel":1, "sizes":{"S":["small"]}, "places":{"small":{"instance":"local","model":"small"}}
    })).unwrap();
    let marked = Snapshot::from_observations(
        &channel, "t", &marked, &Slots::default(),
        Some(&BTreeMap::from([(Size::S, 5 * MINUTE)])), now, |_| Some("/project"),
    );
    let open = json!(marked.get("b"));
    assert_eq!(open["kind"], "queue");
    assert_eq!(open["aboutWhen"]["kind"], "next_minute");
    let measured = snapshot(BTreeMap::from([(Size::S, 5 * MINUTE)]));
    assert!(measured.get("a").is_none());
    assert_eq!(json!(measured.get("b"))["aboutWhen"]["ms"], 6 * MINUTE);
    assert_eq!(json!(measured.get("c"))["aboutWhen"]["ms"], 11 * MINUTE);
    assert_eq!(json!(measured.get("d"))["aboutWhen"]["ms"], 16 * MINUTE);
    assert_eq!(
        json!(snapshot(BTreeMap::new()).get("d"))["aboutWhen"]["kind"],
        "unknown"
    );
}


#[test]
fn project_room_counts_excess_and_does_not_assume_unknown_release_times() {
    let mut places = vec![None, Some(5), Some(1)];
    assert_eq!(room_at(&places, 3), Some((2, 1)));
    assert_eq!(room_at(&places, 2), Some((1, 5)));
    assert_eq!(room_at(&places, 1), None);
    assert_eq!(room_at(&places, 0), None);

    reserve_urgent(&mut places, 1, Some(8));
    assert_eq!(places, [None, Some(5), Some(9)]);
    reserve_urgent(&mut places, 1, None);
    assert_eq!(places, [None, Some(5), Some(9), None]);
}

#[test]
fn future_starts_follow_account_availability_then_queue_order() {
    let waiting = [
        (14, "first", Some(5)),
        (11, "second", Some(5)),
        (13, "third", None),
        (15, "fourth", Some(5)),
    ];
    let mut places = [Some(1)];
    assert_eq!(
        after_gates(&mut places, 1, &waiting),
        [("second", 11), ("first", 16), ("third", 21)],
    );
    let mut places = [Some(1), Some(1)];
    assert_eq!(
        after_gates(&mut places, 2, &waiting),
        [("second", 11), ("third", 13), ("first", 16), ("fourth", 21)],
    );
}

#[test]
fn overbooked_project_predicts_the_release_that_actually_opens_room() {
    let events = concat!(
        r#"{"type":"task","id":"a","from":"herder-hands-a","state":"active","at":"1970-01-01T00:01:00Z","text":"А","size":"S"}"#,
        "\n",
        r#"{"type":"task","id":"z","from":"herder-hands-z","state":"active","at":"1970-01-01T00:21:00Z","text":"Я","size":"S"}"#,
        "\n",
        r#"{"type":"task","id":"b","from":"author","text":"Б","size":"S"}"#,
        "\n",
    );
    let models = serde_json::from_value(json!({
        "projects":{"t":{"parallel":1}}, "sizes":{"S":["small"]}, "places":{"small":{"instance":"local","model":"small"}}
    })).unwrap();
    let now = 25 * MINUTE;
    let durations = BTreeMap::from([(Size::S, 30 * MINUTE)]);
    for (extra, expected) in [
        ("", 51),
        (
            concat!(
                r#"{"type":"task","id":"urgent","from":"author","text":"Срочное","size":"S","urgent":true}"#,
                "\n",
            ),
            56,
        ),
    ] {
        let channel = fold(&format!("{events}{extra}"));
        let snapshot = Snapshot::from_observations(
            &channel,
            "t",
            &models,
            &Slots::default(),
            Some(&durations),
            now,
            |_| Some("/project"),
        );
        let ordinary = json!(snapshot.get("b"));
        assert_eq!(ordinary["kind"], "places");
        assert_eq!(ordinary["aboutWhen"]["ms"], expected * MINUTE);
        if !extra.is_empty() {
            let urgent = json!(snapshot.get("urgent"));
            assert_eq!(urgent["kind"], "queue");
            assert_eq!(urgent["aboutWhen"]["kind"], "next_minute");
        }
    }
}

#[test]
fn queue_charges_the_remaining_account_instead_of_the_original_route() {
    use crate::application::coordination::{channel_store::ChannelStore, quota_targets::Targets};
    let channel = fold(concat!(
        r#"{"type":"task","id":"a","from":"author","text":"А","size":"S","gain":"owner"}"#,
        "\n",
        r#"{"type":"task","id":"b","from":"author","text":"Б","size":"S"}"#,
        "\n",
        r#"{"type":"task","id":"c","from":"author","text":"В","size":"S"}"#,
        "\n",
    ));
    let models = serde_json::from_value(json!({
        "byMark":false, "projects":{"t":{"parallel":3}},
        "accountParallel":{"first-account":1,"second-account":1},
        "sizes":{"S":["first","second"]},
        "places":{"first":{"instance":"local","model":"first"}, "second":{"instance":"local","model":"second"}}
    })).unwrap();
    let temporary = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(temporary.path());
    let now = 3 * MINUTE;
    let slots = Slots::read(&models, json!({
        "first":{"accounts":{"first-account":{}}}, "second":{"accounts":{"second-account":{}}}
    }), &Targets::default(), &store, None, now).unwrap();
    let view = Snapshot::from_observations(
        &channel, "t", &models, &slots,
        Some(&BTreeMap::from([(Size::S, 60 * MINUTE)])), now, |_| Some("/project"),
    );
    assert_eq!(json!(view.get("a"))["aboutWhen"]["kind"], "next_minute");
    assert_eq!(json!(view.get("b"))["aboutWhen"]["kind"], "next_minute");
    assert_eq!(json!(view.get("c"))["aboutWhen"]["kind"], "unknown");
}

#[test]
fn account_reset_also_waits_for_the_project_place_reserved_by_earlier_work() {
    use crate::application::coordination::{channel_store::ChannelStore, quota_targets::Targets};
    let channel = fold(concat!(
        r#"{"type":"task","id":"a","from":"author","text":"А","size":"S","gain":"owner"}"#,
        "\n",
        r#"{"type":"task","id":"b","from":"author","text":"Б","size":"M"}"#,
        "\n",
    ));
    let models = serde_json::from_value(json!({
        "byMark":false, "projects":{"t":{"parallel":1}},
        "sizes":{"S":["ready"],"M":["held"]},
        "places":{"ready":{"instance":"local","model":"ready"}, "held":{"instance":"local","model":"held"}}
    })).unwrap();
    let temporary = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(temporary.path());
    let now = 3 * MINUTE;
    let slots = Slots::read(&models, json!({
        "ready":{"accounts":{"first":{}}},
        "held":{"accounts":{"second":{"session":{"seenAt":now/1000,"used":95,"resetAt":(now+10*MINUTE)/1000}}}}
    }), &Targets::default(), &store, None, now).unwrap();
    let view = Snapshot::from_observations(
        &channel, "t", &models, &slots,
        Some(&BTreeMap::from([(Size::S, 60 * MINUTE)])), now, |_| Some("/project"),
    );
    assert_eq!(json!(view.get("a"))["aboutWhen"]["kind"], "next_minute");
    assert_eq!(json!(view.get("b"))["aboutWhen"]["ms"], now + 61 * MINUTE);
}
