use super::{GateError, Value, json, result};

pub(super) fn explain(
    db: &rusqlite::Connection,
    intent: &str,
    principal: &str,
    target: &str,
    hash: &str,
    reply: Option<Value>,
) -> Result<Option<Value>, GateError> {
    let Some(body) = reply
        .as_ref()
        .map(|r| &r["structuredContent"])
        .filter(|b| b["code"] == "create_not_sent")
    else {
        return Ok(reply);
    };
    let reason: Option<String> = db.query_row("SELECT (SELECT CAST(json_extract(t.result_json,'$.reason') AS TEXT) FROM intents i JOIN tasks t USING(task_id)
        WHERE i.intent_id=?1 AND i.principal=?2 AND i.target=?3 AND i.payload_hash=?4 AND i.state='rejected')", rusqlite::params![intent,principal,target,hash], |row| row.get(0)).map_err(|_| GateError::Store)?;
    match explain_limit(reason.as_deref(), body) {
        Some(body) => result(body, true).map(Some),
        None => Ok(reply),
    }
}

fn explain_limit(reason: Option<&str>, body: &Value) -> Option<Value> {
    let ids = reason.and_then(crate::adapters::ahap::tab_limit::candidates)?;
    let mut body = body.clone();
    body["reason"] = json!("chatgpt_tab_limit");
    body["fix"] = if ids.is_empty() {
        json!("Лимит вкладок ChatGPT. Черновик не создан, запрос не отправлен.")
    } else {
        json!(
            "Черновик не создан. На момент отказа вкладки из списка были арендованы. Дождитесь освобождения и повторите создание: Herder заново проверит завершение и владение."
        )
    };
    body["leased_idle_candidates"] = json!(ids);
    Some(body)
}

#[test]
fn only_capacity_reasons_supply_hints() {
    let body = json!({"code":"create_not_sent"});
    let reason = crate::adapters::ahap::tab_limit::REASON;
    assert_eq!(
        explain_limit(Some(reason), &body).unwrap()["leased_idle_candidates"],
        json!([])
    );
    let detail = format!("{reason}; leased=[7,8]");
    assert_eq!(
        explain_limit(Some(&detail), &body).unwrap()["leased_idle_candidates"],
        json!([7, 8])
    );
    assert!(explain_limit(Some("other"), &body).is_none());
}

#[test]
fn only_exact_tab_refusal_explains_a_full_profile() {
    let db = rusqlite::Connection::open_in_memory().unwrap();
    db.execute_batch("CREATE TABLE intents(intent_id,principal,target,payload_hash,state,task_id); CREATE TABLE tasks(task_id,result_json); INSERT INTO intents VALUES('i','p','owner','hash','rejected','t');").unwrap();
    db.execute(
        "INSERT INTO tasks VALUES('t',?1)",
        [json!({"reason":"ChatGPT tab limit reached before draft creation"}).to_string()],
    )
    .unwrap();
    for (owner, expected) in [("owner", true), ("other", false)] {
        let visible = result(
            json!({"code":"create_not_sent","create":{"effect":"none"},"prompt":{"effect":"none"}}),
            true,
        )
        .unwrap();
        let reply = explain(&db, "i", "p", owner, "hash", Some(visible))
            .unwrap()
            .unwrap();
        let body = &reply["structuredContent"];
        assert_eq!(body["reason"] == "chatgpt_tab_limit", expected);
        assert_eq!(body["prompt"]["effect"], "none");
        assert_eq!(body["code"], "create_not_sent");
    }
    db.execute(
        "UPDATE tasks SET result_json=?1",
        [
            json!({"reason":"ChatGPT tab limit reached before draft creation; leased=[7,8]"})
                .to_string(),
        ],
    )
    .unwrap();
    let reply = explain(
        &db,
        "i",
        "p",
        "owner",
        "hash",
        Some(result(json!({"code":"create_not_sent"}), true).unwrap()),
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        reply["structuredContent"]["leased_idle_candidates"],
        json!([7, 8])
    );
}

pub(super) fn present(visible: Value, owner: &str) -> Result<Value, GateError> {
    let body = &visible["structuredContent"];
    if visible["isError"] != true || !body["human_request"].is_null() {
        return Ok(visible);
    }
    let question = if body["create"]["effect"] == "unknown"
        || body["code"] == "create_outcome_unknown"
    {
        "Появился ли новый чат у этого владельца? Проверьте список и укажите ссылку на чат либо подтвердите его отсутствие."
    } else if body["prompt"]["effect"] == "unknown" {
        "Виден ли отправленный запрос в указанном чате? Подтвердите наличие или отсутствие сообщения."
    } else {
        return Ok(visible);
    };
    let mut body = body.clone();
    body["manual_confirmation"] = json!({"owner":owner,"question":question,"retry":"forbidden"});
    result(body, true)
}

#[test]
fn uncertain_create_asks_for_evidence_without_permitting_replay() {
    for (body, ask) in [
        (
            json!({"create":{"effect":"unknown"},"diagnostic":{"retry":"forbidden"}}),
            true,
        ),
        (
            json!({"create":{"effect":"confirmed"},"prompt":{"effect":"unknown"}}),
            true,
        ),
        (
            json!({"prompt":{"effect":"unknown"},"human_request":{"id":"original"}}),
            false,
        ),
        (json!({"prompt":{"effect":"none"}}), false),
    ] {
        let original = result(body.clone(), true).unwrap();
        let reply = present(original.clone(), "owner-a").unwrap();
        if ask {
            let question = &reply["structuredContent"]["manual_confirmation"];
            assert_eq!(question["retry"], "forbidden");
            assert_eq!(question["owner"], "owner-a");
            assert!(question["question"].as_str().unwrap().contains('?'));
            assert_eq!(reply["structuredContent"]["diagnostic"], body["diagnostic"]);
            assert!(
                reply["content"][0]["text"]
                    .as_str()
                    .unwrap()
                    .contains("manual_confirmation")
            );
        } else {
            assert_eq!(reply, original);
        }
    }
}
