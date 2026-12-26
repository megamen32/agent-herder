//! An auto-continue send whose outcome stayed unknown blocks every later send to its
//! session: the store refuses to prepare or claim a new one while an unknown intent exists
//! (`scope_unsettled`), and a send that never gets a receipt never leaves that state. The
//! next continuation then fails as `delivery_blocked` until its attempts run out. Once such a
//! send is old enough, the watchdog lets it go with a warning and goes on, as it does for any
//! other continuation it cannot prove (`Pending::Unproven`).
use rusqlite::{Connection, params};

/// How long an unknown continuation is given to be reconciled: the settling window of the
/// watchdog, `SETTLE_CHECKS` checks one `POLL` apart.
pub(super) const AGE_SECS: u64 = crate::domain::auto_continue::SETTLE_CHECKS as u64 * crate::domain::auto_continue::POLL;

/// The store's second-precision UTC time before which an intent counts as old, or `None`
/// when the clock is not representable.
pub(super) fn cutoff(now_secs: u64) -> Option<String> {
    let secs = i64::try_from(now_secs.saturating_sub(AGE_SECS)).ok()?;
    Some(chrono::DateTime::from_timestamp(secs, 0)?.format("%Y-%m-%dT%H:%M:%SZ").to_string())
}

/// Settles the unknown intents of one session that are old enough, except those whose key starts
/// with `keep_prefix` (a create's first send is reconciled by its own task) or a verified rename, and the
/// dispatch phases that keep them in flight. They end as `rejected`, the state a send takes
/// when no receipt will ever confirm it. Returns how many were settled.
pub(super) fn stale_unknown(c: &Connection, principal: &str, session: &str, keep_prefix: &str, now_secs: u64) -> rusqlite::Result<usize> {
    let Some(before) = cutoff(now_secs) else { return Ok(0) };
    let like = format!("{keep_prefix}%");
    let stale = "i.principal=?1 AND i.target=?2 AND i.request_key NOT LIKE ?3 AND i.state='unknown' AND i.native_receipt IS NULL AND i.updated_at<?4 AND NOT ({RENAME_METADATA})".replace("{RENAME_METADATA}",crate::application::scoped_stop::session_rename::RENAME_METADATA);
    c.execute(
        &format!("UPDATE humanstop_dispatches SET phase='finished', updated_at=?5 WHERE phase IN ('claimed','handing_off') AND intent_id IN (SELECT i.intent_id FROM intents i WHERE {stale})"),
        params![principal, session, like, before, before],
    )?;
    c.execute(&format!("UPDATE intents AS i SET state='rejected', updated_at=?5 WHERE {stale}"), params![principal, session, like, before, before])
}

#[test]
fn an_intent_counts_as_old_after_the_settling_window() {
    for (now, expected) in [(1_797_573_000, Some("2026-12-18T05:49:20Z")), (30, Some("1970-01-01T00:00:00Z")), (u64::MAX, None)] {
        assert_eq!(cutoff(now).as_deref(), expected, "{now}");
    }
}

#[test]
fn only_old_unknown_continuations_of_the_session_are_settled() {
    let c = Connection::open_in_memory().unwrap();
    c.execute_batch(
        "CREATE TABLE intents(intent_id, principal, target, request_key, state, native_receipt, updated_at, task_id, payload_hash);
         CREATE TABLE humanstop_dispatches(intent_id, phase, updated_at);
         INSERT INTO intents(intent_id,principal,target,request_key,state,native_receipt,updated_at) VALUES ('old','p','s','auto-continue:a','unknown',NULL,'2026-12-18T05:40:00Z');
         INSERT INTO intents(intent_id,principal,target,request_key,state,native_receipt,updated_at) VALUES ('fresh','p','s','auto-continue:b','unknown',NULL,'2026-12-18T05:49:40Z');
         INSERT INTO intents(intent_id,principal,target,request_key,state,native_receipt,updated_at) VALUES ('receipt','p','s','auto-continue:c','unknown','r','2026-12-18T05:40:00Z');
         INSERT INTO intents(intent_id,principal,target,request_key,state,native_receipt,updated_at) VALUES ('other','p','t','auto-continue:d','unknown',NULL,'2026-12-18T05:40:00Z');
         INSERT INTO intents(intent_id,principal,target,request_key,state,native_receipt,updated_at) VALUES ('manual','p','s','e2e-manual:f','unknown',NULL,'2026-12-18T05:40:00Z');
         INSERT INTO intents(intent_id,principal,target,request_key,state,native_receipt,updated_at) VALUES ('plain','p','s','create-prompt:e','unknown',NULL,'2026-12-18T05:40:00Z');
         INSERT INTO humanstop_dispatches VALUES ('old','handing_off','2026-12-18T05:40:00Z');
         INSERT INTO humanstop_dispatches VALUES ('fresh','handing_off','2026-12-18T05:49:40Z');",
    )
    .unwrap();
    assert_eq!(stale_unknown(&c, "p", "s", "create-prompt:", 1_797_573_000).unwrap(), 2);
    let states: Vec<(String, String)> = c
        .prepare("SELECT intent_id, state FROM intents ORDER BY intent_id")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let want = [("fresh", "unknown"), ("manual", "rejected"), ("old", "rejected"), ("other", "unknown"), ("plain", "unknown"), ("receipt", "unknown")];
    assert_eq!(states, want.map(|(a, b)| (a.to_owned(), b.to_owned())));
    let phase: String = c.query_row("SELECT phase FROM humanstop_dispatches WHERE intent_id='old'", [], |r| r.get(0)).unwrap();
    assert_eq!(phase, "finished");
    let phase: String = c.query_row("SELECT phase FROM humanstop_dispatches WHERE intent_id='fresh'", [], |r| r.get(0)).unwrap();
    assert_eq!(phase, "handing_off");
}


#[test]
fn old_rename_is_not_settled_as_a_send_but_spoofed_key_is() {
    let c=crate::store::unfenced_schema();
    let id=format!("rename:{}","a".repeat(64));
    let task=format!("task:{id}");
    let key="panel-rename-v1:11111111-2222-4333-8444-555555555555";
    let payload=format!("rename-v1:{}","b".repeat(64));
    let at="2026-12-18T05:40:00Z";
    c.execute("INSERT INTO intents VALUES(?1,?2,'p','s',?3,?4,'unknown',NULL,?5,?5,'')",
        params![id,task,key,payload,at]).unwrap();
    c.execute("INSERT INTO intents VALUES('mcp-delivery-intent:spoof','spoof','p','s','panel-rename-v1:aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee','sha256-dispatch-v1:spoof','unknown',NULL,?1,?1,'')",[at]).unwrap();
    assert_eq!(stale_unknown(&c,"p","s","create-prompt:",1_797_573_000).unwrap(),1);
    let state:String=c.query_row("SELECT state FROM intents WHERE intent_id=?1",[&id],|r|r.get(0)).unwrap();
    assert_eq!(state,"unknown");
    let delivery:String=c.query_row("SELECT state FROM intents WHERE intent_id='mcp-delivery-intent:spoof'",[],|r|r.get(0)).unwrap();
    assert_eq!(delivery,"rejected");
}
