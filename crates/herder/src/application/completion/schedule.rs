//! Read only the live outbox (not history) before deciding whether to dispatch.
use super::*;

fn send_deadline(record: &Record) -> Option<u64> {
    (!record.finished && !must_refuse_unsettled_cloud(record)).then_some(record.ready_at)
}

pub(crate) fn next_delivery(store: &impl OutboxStore) -> Result<Option<u64>, &'static str> {
    let timeout = deliver::failure_timeout();
    store.look(|writer| {
        let connection = writer.connection();
        let mut statement = connection
            .prepare(index::LIVE_ROWS)
            .map_err(|_| "callback_schedule_unavailable")?;
        let rows = statement
            .query_map([index::time_bound(u64::MAX)], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|_| "callback_schedule_unavailable")?;
        let mut sends = None;
        let mut notices = Vec::new();
        for row in rows {
            let (key, raw) = row.map_err(|_| "callback_schedule_unavailable")?;
            let Ok(record) = decode_record(&key, &raw) else {
                continue;
            };
            sends = sends.into_iter().chain(send_deadline(&record)).min();
            if let Some(at) = notice_deadline(&record, timeout) {
                notices.push((
                    outbox_key(
                        &record.item.child.0,
                        &deliver::notice_event_id(&record.item),
                    ),
                    at,
                ));
            }
        }
        let keys = notices
            .iter()
            .map(|(key, _)| key.clone())
            .collect::<std::collections::HashSet<_>>();
        let told = recorded_keys(connection, &keys).map_err(|_| "callback_schedule_unavailable")?;
        Ok(sends
            .into_iter()
            .chain(
                notices
                    .into_iter()
                    .filter_map(|(key, at)| (!told.contains(&key)).then_some(at)),
            )
            .min())
    })?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_sendable_record_asks_for_a_send_timer() {
        let mut record: Record = serde_json::from_value(json!({
            "item":{"child":"c","parent":"claude-web:p","event_id":"t","request_key":"k","payload":{}},
            "attempts":0,"created_at":1,"ready_at":30,"finished":false
        })).unwrap();
        assert_eq!(send_deadline(&record), Some(30));
        assert_eq!(notice_deadline(&record, 50), Some(51));
        assert!(!needs_overdue_notice(&record, 50, 50));
        assert!(needs_overdue_notice(&record, 51, 50));
        record.cloud_dispatch_unsettled = Some(true);
        assert_eq!(send_deadline(&record), None);
        assert_eq!(notice_deadline(&record, 50), Some(51));
        record.finished = true;
        assert_eq!(notice_deadline(&record, 50), None);
        record.receipt = Some(json!({"outcome":"unsupported"}));
        assert_eq!(notice_deadline(&record, 50), Some(51));
    }
}
