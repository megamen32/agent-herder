use super::{GateError, Value, json, result};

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
