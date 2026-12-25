//! Read exact durable admission identities in batches. A queued, leased,
//! unknown, or finished row already belongs to the delivery worker; the
//! discovery pass must not poll its native turn again merely to rediscover it.
use super::*;
use std::collections::HashSet;

fn recorded_identity(key: &str, raw: &str) -> bool {
    serde_json::from_str::<Record>(raw).is_ok_and(|record| {
        outbox_key(&record.item.child.0, &record.item.event_id) == key
    })
}

/// Only the requested keys, using the existing (scope,setting_key) index.
/// Bad/missing rows are not positive evidence of admission.
pub fn recorded_keys(
    connection: &rusqlite::Connection,
    keys: &HashSet<String>,
) -> Result<HashSet<String>, OutboxError> {
    let keys: Vec<_> = keys.iter().collect();
    let mut recorded = HashSet::new();
    for chunk in keys.chunks(200) {
        let marks = vec!["?"; chunk.len()].join(",");
        let mut statement = connection.prepare(&format!(
            "SELECT setting_key,value_json FROM settings WHERE scope=? AND setting_key IN ({marks})"
        )).map_err(|_| OutboxError::StoreUnavailable)?;
        let rows = statement.query_map(
            rusqlite::params_from_iter(std::iter::once(SCOPE).chain(chunk.iter().map(|key| key.as_str()))),
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        ).map_err(|_| OutboxError::StoreUnavailable)?;
        for row in rows {
            let (key, raw) = row.map_err(|_| OutboxError::StoreUnavailable)?;
            if recorded_identity(&key, &raw) { recorded.insert(key); }
        }
    }
    Ok(recorded)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durable_identity_not_delivery_state_proves_discovery_is_done() {
        let key = outbox_key("child", "turn");
        for (finished, unsettled) in [(true, false), (false, false), (false, true)] {
            let row = json!({
                "item":{"child":"child","parent":"parent","event_id":"turn","request_key":key,"payload":{}},
                "attempts":1,"ready_at":123,"finished":finished,"cloud_dispatch_unsettled":unsettled
            }).to_string();
            assert!(recorded_identity(&key, &row));
            assert!(!recorded_identity(&outbox_key("other","turn"), &row));
        }
        assert!(!recorded_identity(&key, "{}"));
        assert!(!recorded_identity(&key, "unparseable"));
    }
}
