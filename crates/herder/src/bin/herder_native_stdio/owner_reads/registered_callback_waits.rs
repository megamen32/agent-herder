//! Registered one-shot callback evidence, distinct from delivery receipts.
//! A creator attribution alone enrolls a recurring observation, not an
//! exact outstanding turn. Neither authority nor provider reads are added.
use super::*;
use herder::adapters::profiles::profile;
use herder::application::{
    claude_web_parent::{is_claude_web, CloudCompletion},
    completion::{outbox_key, recorded_key},
};

#[path = "registered_callback_projection.rs"]
mod projection;
use projection::{Registration, Resolved, MAX_REGISTRATIONS};

// A generous independent history budget avoids letting already consumed turns
// occupy the 256 active slots. If history exceeds it, report incomplete
// instead of silently claiming no later active registrations.
const MAX_HISTORY_SCAN: usize = MAX_REGISTRATIONS * 16;

// Same owner/node/instance/generation and exact canonical setting scope
// as existing callback discovery. Stream the already-scoped history, bounding
// only candidates whose delivery key has not yet been admitted.
const REGISTERED_ROWS: &str = r#"
    SELECT b.session_ref,b.native_session_id,s.setting_key,s.value_json,
        EXISTS(SELECT 1 FROM settings readiness
               WHERE readiness.scope=json_array('stall-readiness',b.session_ref))
    FROM settings s
    CROSS JOIN session_bindings b ON b.session_ref=
        CASE WHEN json_valid(s.scope) THEN json_extract(s.scope,'$[1]') END
    JOIN lineage l ON l.session_ref=b.session_ref
    JOIN humanstop_sessions h ON h.session_ref=b.session_ref
    WHERE l.creator_ref=?1 AND b.node_ref=?2 AND b.instance_id=?3 AND h.authority_generation=?4
      AND s.scope=json_array('cloud-completion',b.session_ref)
      AND s.scope >= '["cloud-completion",' AND s.scope < '["cloud-completion"-'
    ORDER BY b.session_ref,s.setting_key LIMIT ?5
"#;

const RECURRING_HINT: &str = r#"
    SELECT EXISTS(
        SELECT 1 FROM settings s
        CROSS JOIN session_bindings b ON b.session_ref=
            CASE WHEN json_valid(s.scope) THEN json_extract(s.scope,'$[1]') END
        JOIN lineage l ON l.session_ref=b.session_ref
        JOIN humanstop_sessions h ON h.session_ref=b.session_ref
        WHERE l.creator_ref=?1 AND b.node_ref=?2 AND b.instance_id=?3 AND h.authority_generation=?4
          AND s.scope=json_array('attribution',b.session_ref)
          AND s.scope >= '["attribution",' AND s.scope < '["attribution"-'
          AND s.setting_key='created_by'
          AND CASE WHEN json_valid(s.value_json) THEN
              json_type(s.value_json,'$.created_by_session')='object'
              AND json_extract(s.value_json,'$.callback_disabled') IS NOT 1 ELSE 0 END
    )
"#;

pub(super) struct Candidates {
    rows: Vec<Registration>,
    complete: bool,
}

fn read_for_scope(
    db: &Connection,
    principal: &str,
    instance: &InstanceRef,
    generation: &str,
    harness: &str,
    limit: usize,
) -> rusqlite::Result<Candidates> {
    let bound = limit.min(MAX_REGISTRATIONS);
    let mut statement = db.prepare(REGISTERED_ROWS)?;
    let raw = statement
        .query_map(
            params![
                principal,
                instance.node.0,
                instance.instance_id,
                generation,
                (MAX_HISTORY_SCAN + 1) as u32
            ],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, bool>(4)?,
                ))
            },
        )?;
    let recurring: bool = db.query_row(
        RECURRING_HINT,
        params![principal, instance.node.0, instance.instance_id, generation],
        |r| r.get(0),
    )?;
    let mut complete = !recurring;
    let mut rows = Vec::new();
    for (scanned, record) in raw.enumerate() {
        if scanned == MAX_HISTORY_SCAN {
            complete = false;
            break;
        }
        let (child, native, key, value, readiness) = record?;
        let Ok(callback) = serde_json::from_str::<CloudCompletion>(&value) else {
            complete = false;
            continue;
        };
        if callback.turn_id != key
            || key.is_empty()
            || key.len() > 512
            || key.chars().any(char::is_control)
            || !is_claude_web(&callback.sender)
        {
            complete = false;
            continue;
        }

        // Controlled turn retries, callback input normalization and watchdog
        // readiness can admit a different event key for one enrollment.
        // This read-only exact-key view deliberately refuses such unresolved
        // mappings rather than displaying a replay as a fresh registration.
        let capabilities = profile(harness);
        if capabilities.thread_binding || capabilities.callback_inputs || readiness {
            complete = false;
            continue;
        }

        let turn = key;
        let delivery_key = outbox_key(&child, &turn);
        let exists: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM settings WHERE scope='completion-outbox-v1' AND setting_key=?1)",
            [&delivery_key], |r| r.get(0),
        )?;
        if exists {
            // Queued, sent and terminal all belong to delivery evidence,
            // not registration. Even an invalid occupied key is unsafe to
            // replay; surface incomplete without disclosing its contents.
            if !recorded_key(db, &delivery_key) {
                complete = false;
            }
            continue;
        }
        if rows.len() == bound {
            complete = false;
            break;
        }
        rows.push(Registration {
            child,
            child_native: native,
            parent_native: callback.sender.native_session_id,
            parent_host: callback.sender.host_id,
            parent_harness: callback.sender.harness,
            turn,
        });
    }
    Ok(Candidates { rows, complete })
}

/// Pass the same read transaction as the pending receipt scan, then release
/// it before calling the ordinary session grants in project().
pub(super) fn read_candidates(
    db: &Connection,
    policy: &OwnerPolicy,
    instance: &InstanceRef,
    limit: usize,
) -> ReadResult<Candidates> {
    if instance != &policy.instance {
        return Err("unauthorized");
    }
    read_for_scope(
        db,
        &policy.principal.0,
        instance,
        &policy.generation,
        &policy.harness,
        limit,
    )
    .map_err(|_| "scope_unavailable")
}

/// No native resolver, adapter, registration or write. The parent is a
/// stored native address, not a caller-provided canonical reference.
pub(super) fn project(
    identity: &ConnectionIdentity,
    policy: &OwnerPolicy,
    instance: &InstanceRef,
    candidates: Candidates,
) -> (Vec<Value>, bool) {
    if instance != &policy.instance
        || !matches!(identity.caller(), Caller::Principal(p) if p.id == policy.principal)
    {
        return (Vec::new(), false);
    }
    let (edges, complete) = projection::project(
        &candidates.rows,
        candidates.complete,
        &policy.harness,
        |child| {
            let address = authorize(identity, policy, instance, &SessionRef(child.into())).ok()?;
            Some(Resolved {
                reference: child.into(),
                native: address.native_session_id,
                same_instance: address.instance == *instance,
            })
        },
        |native| {
            let (reference, address, _) =
                authorize_reference(identity, policy, instance, native).ok()?;
            Some(Resolved {
                reference: reference.0,
                native: address.native_session_id,
                same_instance: address.instance == *instance,
            })
        },
    );
    (
        edges
            .into_iter()
            .map(|edge| json!({"waiter":edge.waiter,"target":edge.target,"registered":1}))
            .collect(),
        complete,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use herder::domain::address::NodeRef;

    fn fixture() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(r#"
          CREATE TABLE settings(scope TEXT,setting_key TEXT,value_json TEXT,PRIMARY KEY(scope,setting_key));
          CREATE TABLE session_bindings(session_ref TEXT,node_ref TEXT,instance_id TEXT,native_session_id TEXT);
          CREATE TABLE lineage(session_ref TEXT,creator_ref TEXT);
          CREATE TABLE humanstop_sessions(session_ref TEXT,authority_generation TEXT);
          INSERT INTO session_bindings VALUES
            ('child','claude-web','i','session_child'),
            ('foreign','claude-web','i','session_foreign'),
            ('other','claude-web','other','session_other'),
            ('stale','claude-web','i','session_stale'),
            ('unknown','claude-web','i','session_unknown');
          INSERT INTO lineage VALUES ('child','owner'),('foreign','other'),('other','owner'),
            ('stale','owner'),('unknown','owner');
          INSERT INTO humanstop_sessions VALUES ('child','g'),('foreign','g'),('other','g'),
            ('stale','old'),('unknown','g');
        "#).unwrap();
        db
    }

    fn register(db: &Connection, child: &str, key: &str, turn: &str) {
        db.execute("INSERT INTO settings VALUES(?1,?2,?3)",
            params![json!(["cloud-completion",child]).to_string(),key,
                json!({"sender":{"hostId":"claude-web","harness":"claude","nativeSessionId":"session_parent"},
                       "turn_id":turn,"name":null}).to_string()]).unwrap();
    }

    fn inspect(db: &Connection) -> Candidates {
        let instance = InstanceRef {
            node: NodeRef("claude-web".into()),
            instance_id: "i".into(),
        };
        read_for_scope(db, "owner", &instance, "g", "claude", MAX_REGISTRATIONS).unwrap()
    }

    #[test]
    fn exact_registry_only_unfired_scoped_and_unambiguous() {
        let db = fixture();
        for (child, key) in [
            ("child", "active"),
            ("child", "queued"),
            ("child", "acked"),
            ("child", "invalid"),
            ("foreign", "foreign"),
            ("other", "other"),
            ("stale", "stale"),
        ] {
            register(&db, child, key, key);
        }
        register(&db, "unknown", "wrong-key", "different-turn");
        for (turn, finished) in [("queued", false), ("acked", true)] {
            let key = outbox_key("child", turn);
            let record = json!({"item":{"child":"child","parent":"parent","event_id":turn,
                "request_key":key,"payload":{}},"attempts":0,"finished":finished,"ready_at":1,"receipt":null});
            db.execute(
                "INSERT INTO settings VALUES('completion-outbox-v1',?1,?2)",
                params![key, record.to_string()],
            )
            .unwrap();
        }
        db.execute(
            "INSERT INTO settings VALUES('completion-outbox-v1',?1,'{')",
            [outbox_key("child", "invalid")],
        )
        .unwrap();
        let candidates = inspect(&db);
        assert_eq!(
            candidates
                .rows
                .iter()
                .map(|r| r.turn.as_str())
                .collect::<Vec<_>>(),
            ["active"]
        );
        assert!(!candidates.complete);
    }


    #[test]
    fn settled_registry_history_does_not_hide_the_new_active_turn() {
        let db = fixture();
        for n in 0..MAX_REGISTRATIONS {
            let turn = format!("a-{n:03}");
            register(&db, "child", &turn, &turn);
            let key = outbox_key("child", &turn);
            let record = json!({"item":{"child":"child","parent":"parent","event_id":turn,
                "request_key":key,"payload":{}},"attempts":0,"finished":true,"ready_at":1,"receipt":null});
            db.execute("INSERT INTO settings VALUES('completion-outbox-v1',?1,?2)",
                params![key, record.to_string()]).unwrap();
        }
        register(&db, "child", "z-active", "z-active");
        let result = inspect(&db);
        assert!(result.complete);
        assert_eq!(result.rows.iter().map(|r| r.turn.as_str()).collect::<Vec<_>>(), ["z-active"]);
    }

    #[test]
    fn settled_registry_history_has_an_independent_scan_ceiling() {
        let db = fixture();
        // Keep all rows settled so the active budget never terminates this scan.
        for n in 0..MAX_HISTORY_SCAN+1 {
            if n == MAX_HISTORY_SCAN {
                let exact = inspect(&db);
                assert!(exact.rows.is_empty());
                assert!(exact.complete);
            }
            let turn = format!("history-{n:05}");
            register(&db, "child", &turn, &turn);
            let key = outbox_key("child", &turn);
            let record = json!({"item":{"child":"child","parent":"parent","event_id":turn,
                "request_key":key,"payload":{}},"attempts":0,"finished":true,"ready_at":1,"receipt":null});
            db.execute("INSERT INTO settings VALUES('completion-outbox-v1',?1,?2)",
                params![key, record.to_string()]).unwrap();
        }
        let result = inspect(&db);
        assert!(result.rows.is_empty());
        assert!(!result.complete);
    }

    #[test]
    fn registered_cloud_parent_host_is_not_the_owner_physical_node() {
        let mut f = super::super::tests::Fixture::new();
        f.policy.harness = "claude".into();
        let instance = &f.policy.instance;
        f.create("alice", "child", instance, "session_child");
        f.create("alice", "parent", instance, "session_parent");
        let mut writer = Writer::open_file(&f.policy.db).unwrap();
        let callback = CloudCompletion {
            sender: serde_json::from_value(json!({"hostId":"claude-web","harness":"claude",
                "nativeSessionId":"session_parent"})).unwrap(),
            turn_id:"turn".into(), name:None,
        };
        callback.enroll(&mut writer, &SessionRef("child".into()), "now").unwrap();
        drop(writer);
        assert_ne!(instance.node.0,"claude-web");
        let result = super::super::tests::payload(f.invoke(catalog::dispatch("session_list",
            json!({"scope":"callback_waits"})).unwrap().request,
            |_, _| panic!("registration projection must not probe native harness")));
        assert_eq!(result["sessions"][0]["callback_wait_graph"]["edges"],
            json!([{"target":"child","waiter":"parent","registered":1,"queued":0,"in_flight":0}]));
    }

    #[test]
    fn recurring_attribution_and_readiness_do_not_invent_registered_waits() {
        let db = fixture();
        register(&db, "child", "active", "active");
        assert_eq!(inspect(&db).rows.len(), 1);
        assert!(inspect(&db).complete);
        db.execute("INSERT INTO settings VALUES(?1,'created_by',?2)",
            params![json!(["attribution","unknown"]).to_string(),
                json!({"created_by_session":{"hostId":"claude-web","harness":"claude","nativeSessionId":"session_parent"}}).to_string()]).unwrap();
        assert_eq!(inspect(&db).rows.len(), 1);
        assert!(!inspect(&db).complete);
        db.execute(
            "INSERT INTO settings VALUES(?1,'readiness','{}')",
            [json!(["stall-readiness", "child"]).to_string()],
        )
        .unwrap();
        assert!(inspect(&db).rows.is_empty());
        assert!(!inspect(&db).complete);
    }
}
