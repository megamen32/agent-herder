//! One bounded batch of cheap ledger evidence per owner. The native history
//! reader is never used to rediscover an already-admitted exact callback.
use super::*;

#[derive(Default)]
pub(super) struct Evidence {
    recorded: HashSet<String>,
    ready: HashSet<String>,
    sent: HashMap<String, u64>,
}

fn readiness_reference(scope: &str) -> Option<String> {
    let (kind, reference): (String, String) = serde_json::from_str(scope).ok()?;
    (kind == "stall-readiness" && !reference.is_empty()).then_some(reference)
}

fn unrecorded_readiness(rows: &[(String, String)], recorded: &HashSet<String>) -> HashSet<String> {
    rows.iter().filter(|(reference, turn)| !recorded.contains(&completion::outbox_key(reference, turn)))
        .map(|(reference, _)| reference.clone()).collect()
}

/// Query only exact registered readiness scopes in index-sized batches. The
/// owner's unrelated historical readiness rows are not fetched at all.
fn readiness_rows(db:&rusqlite::Connection,references:&HashSet<&str>)->rusqlite::Result<Vec<(String,String)>> {
    let scopes:Vec<_>=references.iter().map(|reference|json!(["stall-readiness",reference]).to_string()).collect();
    let mut result=Vec::new();
    for chunk in scopes.chunks(200) {
        let marks=vec!["?";chunk.len()].join(",");
        let mut statement=db.prepare(&format!("SELECT scope,setting_key FROM settings WHERE scope IN ({marks})"))?;
        let rows=statement.query_map(rusqlite::params_from_iter(chunk.iter()),|row|Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?)))?;
        for row in rows {
            let (scope,turn)=row?;
            if let Some(reference)=readiness_reference(&scope) { result.push((reference,turn)); }
        }
    }
    Ok(result)
}

impl Evidence {
    pub(super) fn load(owner: &BoundOwner, children: &mut [TrackedChild]) -> Result<Self, &'static str> {
        let db = read_store(&owner.policy)?;
        // OpenCode observes a message id; the watchdog settles its input intent.
        if owner.harness == "opencode" {
            let targets: Vec<_> = children.iter().filter(|c| c.completion.is_some())
                .map(|c| c.reference.as_str()).collect();
            let mut statement = db.prepare(
                "SELECT target,json_extract(native_receipt,'$.native_id'),intent_id FROM intents
                 WHERE principal=?1 AND target IN (SELECT value FROM json_each(?2))
                 AND state='confirmed' AND json_valid(native_receipt)
                 AND json_type(native_receipt,'$.native_id')='text'"
            ).map_err(|_| "callback_store_unavailable")?;
            let params = rusqlite::params![owner.policy.principal.0, json!(targets).to_string()];
            let mut inputs = statement.query_map(params, |row| {
                Ok(((row.get::<_,String>(0)?, row.get::<_,String>(1)?), row.get::<_,String>(2)?))
            }).map_err(|_| "callback_store_unavailable")?
                .collect::<Result<HashMap<_,_>,_>>().map_err(|_| "callback_store_unavailable")?;
            for child in children.iter_mut() {
                if let Some(callback) = &child.completion {
                    child.input_intent = inputs.remove(&(child.reference.clone(), callback.turn_id.clone()));
                }
            }
        }
        let references: HashSet<_> = children.iter().map(|child| child.reference.as_str()).collect();
        let mut keys: HashSet<_> = children.iter().filter_map(|child| {
            child.completion.as_ref().map(|c| completion::outbox_key(&child.reference, &c.turn_id))
        }).collect();
        let unavailable = |_| "callback_store_unavailable";
        for child in children.iter() {
            if let Some(intent) = &child.input_intent {
                keys.insert(completion::outbox_key(&child.reference, intent));
            }
        }
        let readiness=readiness_rows(&db,&references).map_err(unavailable)?;
        for (reference,turn) in &readiness { keys.insert(completion::outbox_key(reference,turn)); }
        let recorded = completion::recorded_keys(&db, &keys).map_err(|_| "callback_store_unavailable")?;
        let ready = unrecorded_readiness(&readiness, &recorded);

        // Same bound owner/target as the former per-child last_send_ms query,
        // batched over this owner's registered children instead of N opens.
        let references: Vec<_> = references.into_iter().collect();
        let mut sent = HashMap::new();
        for chunk in references.chunks(200) {
            let marks = vec!["?"; chunk.len()].join(",");
            let mut statement = db.prepare(&format!(
                "SELECT target,MAX(CAST(strftime('%s',updated_at) AS INTEGER)) FROM intents
                 WHERE principal=? AND target IN ({marks}) GROUP BY target"
            )).map_err(unavailable)?;
            let rows = statement.query_map(
                rusqlite::params_from_iter(std::iter::once(owner.policy.principal.0.as_str()).chain(chunk.iter().copied())),
                |row| Ok((row.get::<_,String>(0)?, row.get::<_,Option<i64>>(1)?)),
            ).map_err(unavailable)?;
            for row in rows {
                let (target, seconds) = row.map_err(unavailable)?;
                if let Some(ms) = seconds.and_then(|s| u64::try_from(s).ok()).map(|s| s.saturating_mul(1000)) {
                    sent.insert(target, ms);
                }
            }
        }
        Ok(Self { recorded, ready, sent })
    }

    pub(super) fn recorded(&self, child: &TrackedChild) -> bool {
        child.completion.as_ref().is_some_and(|c| self.recorded.contains(&completion::outbox_key(&child.reference, &c.turn_id)))
            || child.input_intent.as_ref().is_some_and(|id| self.recorded.contains(&completion::outbox_key(&child.reference, id)))
    }
    pub(super) fn readiness(&self, reference: &str) -> bool { self.ready.contains(reference) }
    pub(super) fn last_send(&self, reference: &str) -> Option<u64> { self.sent.get(reference).copied() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_readiness_scope_query_does_not_fetch_unrelated_history() {
        let mut db=rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE settings(scope TEXT,setting_key TEXT,value_json TEXT,PRIMARY KEY(scope,setting_key));").unwrap();
        let tx=db.transaction().unwrap();
        for i in 0..2000 {
            tx.execute("INSERT INTO settings VALUES(?1,'old','{}')",[json!(["stall-readiness",format!("unrelated-{i}")]).to_string()]).unwrap();
        }
        for turn in ["first","second"] {
            tx.execute("INSERT INTO settings VALUES(?1,?2,'{}')",rusqlite::params![json!(["stall-readiness","wanted"]).to_string(),turn]).unwrap();
        }
        tx.commit().unwrap();
        let mut rows=readiness_rows(&db,&HashSet::from(["wanted","missing"])).unwrap();
        rows.sort();
        assert_eq!(rows,[("wanted".into(),"first".into()),("wanted".into(),"second".into())]);
    }

    #[test]
    fn readiness_uses_exact_child_and_turn_not_any_old_receipt() {
        for (scope, expected) in [
            (r#"["stall-readiness","child"]"#, Some("child")),
            (r#"["other","child"]"#, None),
            (r#"["stall-readiness","child","extra"]"#, None),
            ("invalid", None),
        ] { assert_eq!(readiness_reference(scope).as_deref(), expected); }
        let rows = vec![("child".into(),"old".into()),("child".into(),"new".into()),("other".into(),"old".into())];
        let recorded = HashSet::from([completion::outbox_key("child","old"),completion::outbox_key("other","old")]);
        assert_eq!(unrecorded_readiness(&rows,&recorded),HashSet::from(["child".into()]));
    }
}
