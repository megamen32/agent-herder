//! The prompt of an ask whose delivery named no message: a claude.ai session confirms a message without its id.
use super::digest;
use crate::application::session_children::activity_ms;
use serde_json::{Value, json};

/// How far the page's clock may lag behind ours.
const CLOCK_SLACK_MS: u64 = 2_000;

/// Pure: what this attempt sent and when, to find its message on the page.
pub(super) fn mark(prompt: &str, now_ms: u64) -> Value {
    json!({"digest":digest(prompt.trim().as_bytes()),"at_ms":now_ms})
}

/// Pure: the receipt of the first user message that is exactly what this attempt sent, said no earlier than it was
/// sent. Only for a page whose replies say when they ended; the same words from before belong to an older ask.
pub(super) fn sent_prompt(messages: &Value, sent: &Value) -> Option<String> {
    let rows = messages["page"]["messages"].as_array().or_else(|| messages["messages"].as_array())?;
    let (wanted, sent_at) = (sent["digest"].as_str()?, sent["at_ms"].as_u64()?);
    if !rows.iter().any(|row| row["endTurn"].is_boolean()) {
        return None;
    }
    let row = rows.iter().find(|row| {
        row["role"] == "user"
            && activity_ms(&row["timestamp"]).is_some_and(|at| at.saturating_add(CLOCK_SLACK_MS) >= sent_at)
            && row["text"].as_str().is_some_and(|text| digest(text.trim().as_bytes()) == wanted)
    })?;
    Some(format!("ahap-receipt:v1:{}", json!({"kind":"message","native_id":row["id"].as_str()?})))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflows::remote_answer;

    const SENT: u64 = 1_798_434_000_000; // 2026-12-28T05:00:00Z

    fn user(id: &str, text: &str, at: &str) -> Value {
        json!({"role":"user","id":id,"text":text,"timestamp":at})
    }

    fn reply(id: &str, end: Option<&str>) -> Value {
        match end {
            Some(status) => json!({"role":"assistant","id":id,"text":id,"endTurn":true,"completionStatus":status}),
            None => json!({"role":"assistant","id":id,"text":id}),
        }
    }

    #[test]
    fn table_an_ask_of_a_claude_session_is_answered_by_the_ended_reply_to_its_own_prompt() {
        const OK: Option<&str> = Some("finished_successfully");
        let old = || vec![user("p0", "say it", "2026-12-28T04:00:00Z"), reply("old", OK)];
        let mine = || user("p1", "say it", "2026-12-28T05:00:03Z");
        let with = |rows: Vec<Value>| old().into_iter().chain(rows).collect::<Vec<_>>();
        for (case, rows, expected) in [
            ("the page is older than the ask", old(), Ok(None)),
            ("no reply yet", with(vec![mine()]), Ok(None)),
            ("the turn goes on", with(vec![mine(), reply("on it", None)]), Ok(None)),
            ("more words after an end", with(vec![mine(), reply("part", OK), reply("more", None)]), Ok(None)),
            ("ended", with(vec![mine(), reply("on it", None), reply("done", OK)]), Ok(Some("done"))),
            ("another prompt follows", with(vec![mine(), reply("done", OK), user("p2", "next", "2026-12-28T05:01:00Z"), reply("other", OK)]), Ok(Some("done"))),
            ("a person says nearly the same", with(vec![mine(), user("p2", "say it again", "2026-12-28T05:01:00Z"), reply("other", OK)]), Ok(None)),
            ("the same words again", with(vec![mine(), reply("done", OK), user("p2", "say it", "2026-12-28T05:01:00Z"), reply("other", OK)]), Ok(Some("done"))),
            ("ended with an error", with(vec![mine(), reply("limit", Some("failed"))]), Err("child turn ended with an error: limit".to_owned())),
        ] {
            let page = json!({"page":{"messages":rows}});
            for state in ["idle", "running"] {
                let turn = sent_prompt(&page, &mark("say it\n", SENT));
                let answer = remote_answer(&json!({"status":state}), &page, None, turn.as_deref());
                assert_eq!(answer.map(|found| found.map(|found| found.message_id)), expected.clone().map(|id| id.map(str::to_owned)), "{case}, {state}");
            }
        }
    }

    #[test]
    fn a_page_whose_replies_never_say_that_they_ended_names_no_prompt() {
        let page = json!({"page":{"messages":[user("p", "say it", "2026-12-28T05:00:03Z"), reply("a", None)]}});
        assert_eq!(sent_prompt(&page, &mark("say it", SENT)), None);
    }
}
