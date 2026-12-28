//! When a Codex thread last did real work. Failed recovery attempts do not count.
use super::*;

const RECOVERY_KEY_PREFIX: &str = "codex-recovery:";
const WORK_TURN_LIMIT: usize = 50;

fn recovery_input(item: &Value) -> bool {
    item["type"] == "userMessage"
        && item["clientId"]
            .as_str()
            .is_some_and(|key| key.starts_with(RECOVERY_KEY_PREFIX))
}

/// Our recovery started this turn and its summary shows no agent output.
fn silent_recovery(turn: &Value) -> bool {
    turn["items"].as_array().is_some_and(|items| {
        items.iter().any(recovery_input) && !items.iter().any(|item| item["type"] == "agentMessage")
    })
}

fn seconds(value: &Value) -> Option<u64> {
    value.as_u64().filter(|at| *at > 0)?.checked_mul(1000)
}

/// A crashed turn has no completion time; the thread's own clock dates it.
fn turn_end(turn: &Value, thread: &Value) -> Option<u64> {
    seconds(&turn["completedAt"])
        .or_else(|| seconds(&thread["updatedAt"]))
        .or_else(|| seconds(&turn["startedAt"]))
}

/// The newest turn, in a newest-first page, that was more than a failed recovery.
fn last_work(turns: &[Value]) -> Option<u64> {
    let turn = turns.iter().find(|turn| !silent_recovery(turn))?;
    seconds(&turn["completedAt"]).or_else(|| seconds(&turn["startedAt"]))
}

pub(super) fn read_last_work(
    connection: &mut CodexConnection,
    thread: &Value,
    turn: &Value,
    deadline: Instant,
) -> Result<Option<u64>, ReadError> {
    if !silent_recovery(turn) {
        return Ok(turn_end(turn, thread));
    }
    // The summary omits tool calls. Any item after our input proves work.
    let tail = read_rpc(
        connection,
        "thread/items/list",
        json!({"threadId":thread["id"],"turnId":turn["id"],"sortDirection":"desc","limit":1}),
        deadline,
    )?;
    if tail["data"][0]["item"]["type"]
        .as_str()
        .is_some_and(|kind| kind != "userMessage")
    {
        return Ok(turn_end(turn, thread));
    }
    let page = read_rpc(
        connection,
        "thread/turns/list",
        json!({"threadId":thread["id"],"limit":WORK_TURN_LIMIT,"sortDirection":"desc","itemsView":"summary"}),
        deadline,
    )?;
    Ok(page["data"].as_array().and_then(|turns| last_work(turns)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recovery(at: u64, extra: Option<&str>) -> Value {
        let mut items = vec![json!({"type":"userMessage","clientId":"codex-recovery:x:primary"})];
        items.extend(extra.map(|kind| json!({"type": kind})));
        json!({"startedAt":at,"completedAt":at + 1,"items":items})
    }

    #[test]
    fn silent_recovery_attempts_do_not_refresh_the_last_work() {
        let human = json!({"startedAt":10,"completedAt":20,"items":[{"type":"userMessage","clientId":"other"}]});
        let silent = recovery(100, None);
        assert_eq!(last_work(&[silent.clone(), silent.clone(), human.clone()]), Some(20_000));
        assert_eq!(last_work(&[silent.clone(), silent.clone()]), None);
        let answered = recovery(200, Some("agentMessage"));
        assert_eq!(last_work(&[silent, answered, human]), Some(201_000));
    }

    #[test]
    fn a_crashed_turn_is_dated_by_its_thread() {
        let crashed = json!({"startedAt":10,"completedAt":null});
        assert_eq!(turn_end(&crashed, &json!({"updatedAt":50})), Some(50_000));
        assert_eq!(turn_end(&crashed, &json!({})), Some(10_000));
        assert_eq!(turn_end(&json!({"completedAt":30}), &json!({"updatedAt":50})), Some(30_000));
    }
}
