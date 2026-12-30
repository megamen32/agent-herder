use super::*;

struct FixtureStore(std::path::PathBuf);

impl OutboxStore for FixtureStore {
    fn look<T>(&self, f: impl FnOnce(Writer) -> T) -> Result<T, &'static str> {
        Ok(f(
            Writer::open_read_only(&self.0).map_err(|_| "unavailable")?
        ))
    }

    fn read<T>(&self, f: impl FnOnce(Writer) -> T) -> Result<T, &'static str> {
        Ok(f(Writer::open_file(&self.0).map_err(|_| "unavailable")?))
    }

    fn settle<T>(&self, f: impl FnOnce(Writer) -> T) -> Result<T, &'static str> {
        self.read(f)
    }
}

fn fixture_rows() -> Vec<Record> {
    let mut shapes: Vec<Value> =
        serde_json::from_str(include_str!("fixtures/dec30_outbox_redacted.json")).unwrap();
    // Eight real rows. Reuse two row shapes with distinct event identities.
    shapes.extend_from_within(..2);
    let mut rows: Vec<Record> = shapes
        .into_iter()
        .map(|shape| serde_json::from_value(shape).unwrap())
        .collect();
    for (n, record) in rows.iter_mut().enumerate() {
        record.item.event_id = format!("fixture-turn-{n}");
        record.item.request_key = outbox_key(&record.item.child.0, &record.item.event_id);
        record.item.payload["message"] = json!(format!("test completion {n}"));
        // Reset only dispatch evidence to replay the same incident before the first send.
        record.finished = false;
        record.attempts = 0;
        record.attempt_log.clear();
        record.ready_at = 0;
    }
    rows
}

fn seeded_store(dir: &tempfile::TempDir, rows: &[Record]) -> FixtureStore {
    let path = dir.path().join("outbox.db");
    let mut writer = Writer::create_file(&path).unwrap();
    for row in rows {
        writer
            .put_setting_once(
                SCOPE,
                &row.item.request_key,
                &serde_json::to_string(row).unwrap(),
                "0",
            )
            .unwrap();
    }
    FixtureStore(path)
}

#[test]
fn old_completions_without_a_wait_do_not_wake() {
    let dir = tempfile::tempdir().unwrap();
    let rows = fixture_rows();
    let now = rows.iter().filter_map(|row| row.created_at).max().unwrap() + 86_460_000;
    let store = seeded_store(&dir, &rows);
    let mut wakes = 0;
    for _ in 0..2 {
        assert_eq!(
            deliver_due(
                &store,
                || now,
                |_| {
                    wakes += 1;
                    Ok(None)
                },
                |_| {}
            ),
            0
        );
    }
    assert_eq!(
        wakes, 0,
        "expired completions must not wake a session without a wait"
    );
    store
        .look(|writer| {
            for row in &rows {
                let status = outbox_status(writer.connection(), &row.item.request_key).unwrap();
                assert_eq!(status["state"], "expired");
                assert_eq!(status["message"], row.item.payload["message"]);
                assert_eq!(status["attempts"], 0);
                let listed = session_callbacks(writer.connection(), &row.item.child.0).unwrap();
                assert!(listed
                    .iter()
                    .any(|entry| entry["event_id"] == row.item.event_id
                        && entry["delivery_outcome"] == "expired"));
            }
        })
        .unwrap();
}

#[test]
fn newly_discovered_old_events_make_one_joined_wake_with_an_open_wait() {
    let dir = tempfile::tempdir().unwrap();
    let mut rows = fixture_rows();
    let now = rows.iter().filter_map(|row| row.created_at).max().unwrap() + 86_460_000;
    for (n, row) in rows.iter_mut().enumerate() {
        row.item.payload["event_at_ms"] = json!(row.created_at.unwrap() - 1_000);
        row.created_at = Some(now + n as u64);
    }
    let mut fresh: Record =
        serde_json::from_value(serde_json::to_value(&rows[0]).unwrap()).unwrap();
    fresh.item.event_id = "fresh".into();
    fresh.item.request_key = outbox_key(&fresh.item.child.0, &fresh.item.event_id);
    fresh.item.payload["event_at_ms"] = json!(now);
    fresh.item.payload["message"] = json!("fresh completion unchanged");
    rows.push(fresh);
    let store = seeded_store(&dir, &rows);
    store.read(|mut writer| {
        writer.put_setting_once("automation:canonical-wait:fixture", "rule:waiting",
            &json!({"session_ref":rows[0].item.parent,"dependencies":[{"session_ref":rows[0].item.child}]}).to_string(), "0"
        ).unwrap();
        writer.put_setting_once("automation:canonical-wait:fixture", "state:waiting",
            &json!({"phase":"armed","wake_cancelled":false,"cancel_generation":0,"completed_dependencies":{}}).to_string(), "0"
        ).unwrap();
    }).unwrap();
    let mut wakes = Vec::new();
    let mut pass = |at| {
        deliver_due(
            &store,
            || at,
            |item| {
                wakes.push((
                    item.request_key.clone(),
                    item.payload["message"].as_str().unwrap().to_owned(),
                ));
                Ok(Some(json!({"ok":true})))
            },
            |_| {},
        )
    };
    assert_eq!(
        pass(now + 9),
        1,
        "fresh news does not wait for the late collection window"
    );
    assert_eq!(
        pass(now + 60_000),
        10,
        "one joined send settles all ten rows"
    );
    assert_eq!(pass(now + 700_000), 0, "a settled bundle never wakes again");
    assert_eq!(wakes.len(), 2);
    assert_eq!(
        wakes[0],
        (
            rows[10].item.request_key.clone(),
            "fresh completion unchanged".into()
        )
    );
    assert!(wakes[1].0.starts_with("callback-bundle:"));
    for row in &rows[..10] {
        assert!(wakes[1].1.contains(&row.item.event_id));
        store
            .look(|writer| {
                let status = outbox_status(writer.connection(), &row.item.request_key).unwrap();
                assert_eq!(status["state"], "acked");
                assert_eq!(status["message"], row.item.payload["message"]);
            })
            .unwrap();
    }
}
