use super::*;

pub(super) fn finish(
    database: &std::path::Path,
    target: &SessionAddress,
    key: &str,
    ticket: &str,
    result: Result<Admission, SubmitError>,
) {
    let outcome = match &result {
        Ok(a) if a.receipt.target == *target => Ok(a.receipt.native_id.as_str()),
        Err(SubmitError::DefinitelyNotSent { reason }) => Err(reason.as_str()),
        _ => return,
    };
    let settled = Writer::for_settlement(database)
        .and_then(|mut writer| settle(&mut writer, target, key, ticket, outcome));
    if !matches!(settled, Ok(true)) {
        herder::qlog!("authority operation=queued_settlement result=unconfirmed");
    }
}

fn settle(
    writer: &mut Writer,
    target: &SessionAddress,
    key: &str,
    ticket: &str,
    outcome: Result<&str, &str>,
) -> rusqlite::Result<bool> {
    use rusqlite::{OptionalExtension, params};
    let tx = writer
        .connection_mut()
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let now = chrono::Utc::now().to_rfc3339();
    let task: Option<String> = tx.query_one(
        "UPDATE intents SET state=CASE WHEN ?1 IS NULL THEN 'rejected' ELSE 'admitted' END,
         native_receipt=CASE WHEN ?1 IS NULL THEN native_receipt ELSE json_set(native_receipt,'$.native_id',?1) END,
         updated_at=?2 WHERE request_key=?3 AND state='admitted' AND json_valid(native_receipt)
         AND json_extract(native_receipt,'$.native_id')=?4
         AND json_extract(native_receipt,'$.address.instance.node')=?5
         AND json_extract(native_receipt,'$.address.instance.instance_id')=?6
         AND json_extract(native_receipt,'$.address.native_session_id')=?7
         AND json_extract(native_receipt,'$.intent_id')=intent_id
         AND json_extract(native_receipt,'$.principal')=principal
         AND json_extract(native_receipt,'$.target_ref')=target
         AND json_extract(native_receipt,'$.request_key')=request_key RETURNING task_id",
        params![outcome.ok(),now,key,ticket,target.instance.node.0,target.instance.instance_id,target.native_session_id],
        |r| r.get(0)).optional()?;
    let Some(task) = task else { return Ok(false) };
    if let Err(reason) = outcome {
        let failed = serde_json::json!({"outcome":"failed","reason":reason});
        if tx.execute(
            "UPDATE tasks SET result_json=?1,updated_at=?2 WHERE task_id=?3",
            params![failed.to_string(), now, task],
        )? != 1
        {
            return Ok(false);
        }
    }
    tx.commit()?;
    Ok(true)
}

#[test]
fn same_request_key_settles_only_its_own_queued_delivery() {
    let target: SessionAddress = serde_json::from_value(serde_json::json!({
        "instance":{"node":"node","instance_id":"codex"},"native_session_id":"one"
    }))
    .unwrap();
    for outcome in [Ok("native-one"), Err("rejected")] {
        let mut writer = Writer::temporary().unwrap();
        for id in ["one", "two"] {
            let db = writer.connection();
            let mut address = target.clone();
            address.native_session_id = id.into();
            let raw = serde_json::json!({"version":1,"intent_id":id,"principal":"owner","target_ref":id,
                "request_key":"same","address":address,"native_id":format!("queued:{id}")});
            db.execute("INSERT INTO tasks(task_id,principal,status,created_at,updated_at) VALUES(?1,'owner','prepared','1','1')",[id]).unwrap();
            db.execute("INSERT INTO intents VALUES(?1,?1,'owner',?1,'same','hash','admitted',?2,'1','1','9')",rusqlite::params![id,raw.to_string()]).unwrap();
        }
        assert!(settle(&mut writer, &target, "same", "queued:one", outcome).unwrap());
        let timestamp_is_iso = writer.connection().query_row(
            "SELECT strftime('%s', updated_at) IS NOT NULL FROM intents WHERE intent_id='one'",
            [],
            |row| row.get::<_, bool>(0),
        ).unwrap();
        assert!(timestamp_is_iso, "queued settlement timestamp must be ISO UTC");
        let read = |id| {
            writer.connection().query_row("SELECT state,json_extract(native_receipt,'$.native_id'),result_json IS NOT NULL FROM intents JOIN tasks USING(task_id) WHERE intent_id=?1",[id],|r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,bool>(2)?))).unwrap()
        };
        assert_eq!(read("two"), ("admitted".into(), "queued:two".into(), false));
        assert_eq!(
            read("one"),
            match outcome {
                Ok(id) => ("admitted".into(), id.into(), false),
                Err(_) => ("rejected".into(), "queued:one".into(), true),
            }
        );
        assert!(!settle(&mut writer, &target, "same", "queued:two", outcome).unwrap());
        assert!(!settle(&mut writer, &target, "same", "queued:one", outcome).unwrap());
    }
}
