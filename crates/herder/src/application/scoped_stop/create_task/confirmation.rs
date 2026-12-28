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
    if let Some(details) = reason.and_then(crate::adapters::ahap::tab_limit::ask_details) {
        return Some(tab_limit_ask(&details));
    }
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

/// Fail open at the tab cap: nothing was sent and the owner decides.
fn tab_limit_ask(details: &Value) -> Value {
    let oldest = &details["oldest"];
    let field = |key: &str| oldest[key].as_str().unwrap_or_default();
    let (open, limit, waited, manual) = (
        details["open"].as_u64().unwrap_or_default(),
        details["limit"].as_u64().unwrap_or_default(),
        details["waited_seconds"].as_u64().unwrap_or_default(),
        details["manual_tabs"].as_u64().unwrap_or_default(),
    );
    let question = if oldest.is_null() {
        format!(
            "Лимит вкладок ChatGPT: занято {open} из {limit}, herder-вкладок для освобождения нет. Закрыть одну из ваших вкладок в этом профиле ({manual}) и повторить создание? Ответьте «Да» или «Нет»."
        )
    } else {
        format!(
            "Лимит вкладок ChatGPT: занято {open} из {limit}, свободной herder-вкладки нет (ждали {waited} с). Закрыть самую старую herder-вкладку «{}» (https://chatgpt.com{}), чтобы создать новый чат? Ответьте «Да» или «Нет».",
            field("title"),
            field("route")
        )
    };
    json!({
        "code": "chatgpt_tab_limit",
        "create": {"effect": "none"},
        "prompt": {"effect": "none"},
        "human_request": {
            // shortcut: an advisory request, not a stored one: a create that never
            // happened has no session scope for the request store; "Да" is carried
            // out by the caller and retried with a new key.
            "request_id": format!("chatgpt-tab-limit:{}", oldest["tab_id"]),
            "question": question,
            "status": "pending",
            "oldest_tab": oldest,
            "manual_tabs": manual,
            "blockers": details["blockers"],
            "on_yes": "Закройте вкладку oldest_tab (bezbrowser: browser_tabs action=close по tab_id) и вызовите session_create с новым request_key.",
            "on_no": "Освободите вкладку вручную или дождитесь окончания активных разговоров, затем повторите session_create с новым request_key.",
        },
    })
}

#[test]
fn table_tab_limit_asks_the_owner_instead_of_refusing() {
    let blocker = json!({"tab_id": 7, "title": "Ревью PR", "route": "/c/abc", "state": "leased"});
    for (details, expected) in [
        (
            json!({"limit": 8, "open": 8, "waited_seconds": 60, "manual_tabs": 1, "oldest": blocker, "blockers": [blocker]}),
            "Закрыть самую старую herder-вкладку «Ревью PR» (https://chatgpt.com/c/abc)",
        ),
        (
            json!({"limit": 8, "open": 8, "waited_seconds": 60, "manual_tabs": 3, "oldest": null, "blockers": []}),
            "Закрыть одну из ваших вкладок в этом профиле (3)",
        ),
    ] {
        let reason = format!("ChatGPT tab limit reached before draft creation; ask={details}");
        let ask = explain_limit(
            Some(&reason),
            &json!({"code": "create_not_sent", "leased_idle_candidates": [1]}),
        )
        .unwrap();
        assert_eq!(ask["code"], "chatgpt_tab_limit");
        assert_eq!(ask["create"]["effect"], "none");
        assert!(ask.get("leased_idle_candidates").is_none());
        let request = &ask["human_request"];
        assert_eq!(request["status"], "pending");
        assert_eq!(request["oldest_tab"], details["oldest"]);
        assert_eq!(request["manual_tabs"], details["manual_tabs"]);
        assert!(
            request["request_id"]
                .as_str()
                .unwrap()
                .starts_with("chatgpt-tab-limit:")
        );
        let question = request["question"].as_str().unwrap();
        assert!(
            question.contains("Лимит вкладок ChatGPT")
                && question.contains("занято 8 из 8")
                && question.contains("Ответьте «Да» или «Нет»."),
            "{question}"
        );
        assert!(question.contains(expected), "{question}");
        assert!(
            request["on_yes"]
                .as_str()
                .unwrap()
                .contains("новым request_key")
        );
    }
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
