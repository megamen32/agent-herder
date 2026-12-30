use super::*;

struct FixtureStore(std::path::PathBuf);

impl OutboxStore for FixtureStore {
    fn look<T>(&self, f: impl FnOnce(Writer) -> T) -> Result<T, &'static str> {
        Ok(f(Writer::open_read_only(&self.0).map_err(|_| "unavailable")?))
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
    let mut rows: Vec<Record> = shapes.into_iter().map(|shape| serde_json::from_value(shape).unwrap()).collect();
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

#[test]
fn old_completions_without_a_wait_do_not_wake() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("outbox.db");
    let mut writer = Writer::create_file(&path).unwrap();
    let rows = fixture_rows();
    let now = rows.iter().filter_map(|row| row.created_at).max().unwrap() + 86_460_000;
    for row in &rows {
        writer.put_setting_once(SCOPE, &row.item.request_key, &serde_json::to_string(row).unwrap(), "0").unwrap();
    }
    drop(writer);
    let mut wakes = 0;
    deliver_due(&FixtureStore(path), || now, |_| {
        wakes += 1;
        Ok(None)
    }, |_| {});
    assert_eq!(wakes, 0, "expired completions must not wake a session without a wait");
}
