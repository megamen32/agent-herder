//! Read exact durable admission identities in batches. A queued, leased,
//! unknown, or finished row already belongs to the delivery worker; the
//! discovery pass must not poll its native turn again merely to rediscover it.
use super::*;
use std::collections::HashSet;

/// One identity predicate shared by discovery, admission, lease, status and
/// delivery enumeration. A parseable row under somebody else's key is not
/// proof, and must never be used to send or overwrite a callback.
pub(super) fn record_matches_key(key: &str, record: &Record) -> bool {
    outbox_key(&record.item.child.0,&record.item.event_id) == key && record.item.request_key == key
}

pub(super) fn decode_record(key: &str, raw: &str) -> Result<Record,&'static str> {
    let record=serde_json::from_str::<Record>(raw).map_err(|_|"callback_record_invalid")?;
    if !record_matches_key(key,&record) { return Err("callback_identity_mismatch"); }
    Ok(record)
}

pub fn recorded_key(connection:&rusqlite::Connection,key:&str)->bool {
    let raw:Option<String>=connection.query_row(
        "SELECT value_json FROM settings WHERE scope=?1 AND setting_key=?2",
        rusqlite::params![SCOPE,key], |row|row.get(0)
    ).optional().ok().flatten();
    raw.is_some_and(|raw|decode_record(key,&raw).is_ok())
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
            if decode_record(&key, &raw).is_ok() { recorded.insert(key); }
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
            assert!(decode_record(&key, &row).is_ok());
            assert_eq!(decode_record(&outbox_key("other","turn"), &row).unwrap_err(),"callback_identity_mismatch");
            let mut wrong:Value=serde_json::from_str(&row).unwrap();
            wrong["item"]["request_key"]=json!("wrong-key");
            assert_eq!(decode_record(&key,&wrong.to_string()).unwrap_err(),"callback_identity_mismatch");
        }
        assert_eq!(decode_record(&key,"{}").unwrap_err(),"callback_record_invalid");
        assert_eq!(decode_record(&key,"unparseable").unwrap_err(),"callback_record_invalid");
    }
}
