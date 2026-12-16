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
    let full: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM intents i JOIN tasks t USING(task_id)
        WHERE i.intent_id=?1 AND i.principal=?2 AND i.target=?3 AND i.payload_hash=?4 AND i.state='rejected'
        AND json_extract(t.result_json,'$.reason')=?5)", rusqlite::params![intent,principal,target,hash,crate::adapters::ahap::tab_limit::REASON], |row| row.get(0)).map_err(|_| GateError::Store)?;
    if !full {
        return Ok(reply);
    }
    let mut body = body.clone();
    body["reason"] = json!("chatgpt_tab_limit");
    body["fix"] = json!(
        "Освободите место для новой вкладки ChatGPT в этом профиле. Черновик не создан, запрос не отправлен."
    );
    result(body, true).map(Some)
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
