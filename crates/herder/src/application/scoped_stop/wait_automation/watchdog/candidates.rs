//! The registered sessions a tick may look at, straight from the store.
use rusqlite::Connection;

/// Whether a session was ever sent to: a seek in the key
/// `intents(principal, target, request_key)`, where `IN (SELECT target ...)`
/// would read everything that was ever sent.
const SENT: &str = "EXISTS(SELECT 1 FROM intents i WHERE i.principal=?1 AND i.target=b.session_ref
       AND i.state IN ('dispatching','admitted','confirmed','unknown') AND NOT ({RENAME_METADATA})";
/// Sessions of one owner whose next look is due, with whether a delivery of
/// theirs is pending.
const DUE: &str = "SELECT b.session_ref, json_extract(s.value_json,'$.pending') IS NOT NULL
     FROM session_bindings b
     JOIN lineage l USING(session_ref) JOIN humanstop_sessions h USING(session_ref)
     LEFT JOIN settings s ON s.scope=?5 AND s.setting_key=b.session_ref
     WHERE l.creator_ref=?1 AND b.node_ref=?2 AND b.instance_id=?3
       AND h.authority_generation=?4
       AND (COALESCE(json_extract(s.value_json,'$.due'),0)<=?6 OR {WOKEN})";
/// Sessions of one owner that were sent to since `?7` and whose next look is due.
const RECENT: &str = "SELECT b.session_ref
     FROM session_bindings b JOIN humanstop_sessions h USING(session_ref)
     LEFT JOIN settings s ON s.scope=?5 AND s.setting_key=b.session_ref
     WHERE b.node_ref=?2 AND b.instance_id=?3 AND h.authority_generation=?4
       AND (COALESCE(json_extract(s.value_json,'$.due'),0)<=?6 OR {WOKEN})";
/// A session parked until a later `due` is due at once when something was sent to it after its state was saved: a new send
/// wakes a parked session (the state's `updated_at` is epoch seconds, the intent's is RFC 3339).
const WOKEN: &str = "EXISTS(SELECT 1 FROM intents i WHERE i.principal=?1 AND i.target=b.session_ref
       AND CAST(strftime('%s', i.updated_at) AS INTEGER) > CAST(s.updated_at AS INTEGER) AND NOT ({RENAME_METADATA}))";

pub(super) struct Owner<'a> {
    pub(super) principal: &'a str,
    pub(super) node: &'a str,
    pub(super) instance: &'a str,
    pub(super) generation: &'a str,
}

pub(super) fn due(db: &Connection, owner: &Owner<'_>, scope: &str, now: i64) -> rusqlite::Result<Vec<(String, bool)>> {
    db.prepare(&format!("{DUE} AND {SENT}) ORDER BY b.session_ref").replace("{WOKEN}", WOKEN).replace("{RENAME_METADATA}",crate::application::scoped_stop::session_rename::RENAME_METADATA))?
        .query_map(
            rusqlite::params![owner.principal, owner.node, owner.instance, owner.generation, scope, now],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?
        .collect()
}

pub(super) fn recent(db: &Connection, owner: &Owner<'_>, scope: &str, now: i64, since: &str) -> rusqlite::Result<Vec<String>> {
    db.prepare(&format!("{RECENT} AND {SENT} AND i.updated_at>=?7) ORDER BY b.session_ref").replace("{WOKEN}", WOKEN).replace("{RENAME_METADATA}",crate::application::scoped_stop::session_rename::RENAME_METADATA))?
        .query_map(
            rusqlite::params![owner.principal, owner.node, owner.instance, owner.generation, scope, now, since],
            |row| row.get(0),
        )?
        .collect()
}

/// Asked every two seconds per owner: the cost is one seek per session, not
/// a pass over everything that was ever sent.
#[test]
fn the_sessions_to_look_at_are_found_without_reading_every_intent() {
    let db = crate::store::unfenced_schema();
    db.execute_batch(
        "INSERT INTO session_bindings(session_ref,node_ref,instance_id,native_session_id) VALUES
           ('due','n','i','1'),('later','n','i','2'),('pending','n','i','3'),('silent','n','i','4'),('refused','n','i','5'),('foreign','n','j','6'),('woken','n','i','7');
         INSERT INTO lineage SELECT session_ref,'p',NULL,NULL,'' FROM session_bindings;
         INSERT INTO humanstop_sessions SELECT session_ref,'g',session_ref,'' FROM session_bindings;
         INSERT INTO settings VALUES('stall','later','{\"due\":11}',1,'1796256000'),('stall','pending','{\"due\":10,\"pending\":\"k\"}',1,'1796256000'),('stall','woken','{\"due\":1800000000}',1,'1796000000');
         WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x<20000),
         sent(id,principal,target,state,at) AS (SELECT 'old'||x,'p','gone'||(x%500),'confirmed','2026-12-01' FROM n
           UNION ALL VALUES('a','p','due','confirmed','2026-12-02'),('b','p','later','confirmed','2026-12-02'),
             ('c','p','pending','unknown','2026-12-01'),('d','p','refused','rejected','2026-12-02'),
             ('e','p','foreign','confirmed','2026-12-02'),('f','q','silent','confirmed','2026-12-02'),('g','p','woken','confirmed','2026-12-02T00:00:00Z'))
         INSERT INTO intents SELECT id,id,principal,target,id,'',state,NULL,at,at,'' FROM sent;",
    )
    .unwrap();
    let owner = Owner { principal: "p", node: "n", instance: "i", generation: "g" };
    let steps = crate::store::count_steps(&db);
    // `woken` was parked far ahead (due 1800000000) before a send to it: the send wakes it at once; `later` was saved after its send.
    assert_eq!(due(&db, &owner, "stall", 10).unwrap(), [("due".to_owned(), false), ("pending".to_owned(), true), ("woken".to_owned(), false)]);
    let first = steps.swap(0, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(recent(&db, &owner, "stall", 10, "2026-12-02").unwrap(), ["due", "woken"]);
    let second = steps.load(std::sync::atomic::Ordering::Relaxed);
    assert!(first < 1000 && second < 1000, "{first} and {second} steps over the whole store");
}


#[test]
fn rename_neither_makes_a_session_sent_nor_wakes_a_parked_session() {
    let db=crate::store::unfenced_schema();
    db.execute_batch(r#"INSERT INTO session_bindings VALUES('rename-only','n','i','one'),('parked','n','i','two'),('spoof','n','i','three');
       INSERT INTO lineage SELECT session_ref,'p',NULL,NULL,'' FROM session_bindings;
       INSERT INTO humanstop_sessions SELECT session_ref,'g',session_ref,'' FROM session_bindings;
       INSERT INTO settings VALUES('stall','parked','{"due":1800000000}',1,'1796100000');
       INSERT INTO intents VALUES('old','old','p','parked','old','sha256-dispatch-v1:old','confirmed',NULL,'2026-12-01','2026-12-01','');
       INSERT INTO intents VALUES('mcp-delivery-intent:spoof','spoof','p','spoof','panel-rename-v1:bbbbbbbb-bbbb-4ccc-8ddd-eeeeeeeeeeee','sha256-dispatch-v1:spoof','unknown',NULL,'2026-12-02','2026-12-02','');"#).unwrap();
    for (session,digit,key) in [("rename-only","a","11111111-2222-4333-8444-555555555555"),("parked","b","aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee")] {
        let id=format!("rename:{}",digit.repeat(64));
        db.execute("INSERT INTO intents VALUES(?1,?2,'p',?3,?4,?5,'unknown',NULL,'2026-12-02T00:00:00Z','2026-12-02T00:00:00Z','')",
          rusqlite::params![id,format!("task:{id}"),session,format!("panel-rename-v1:{key}"),format!("rename-v1:{}","c".repeat(64))]).unwrap();
    }
    let owner=Owner{principal:"p",node:"n",instance:"i",generation:"g"};
    assert_eq!(due(&db,&owner,"stall",10).unwrap(),[("spoof".into(),false)]);
    assert_eq!(recent(&db,&owner,"stall",10,"2026-12-02").unwrap(),["spoof"]);
}
