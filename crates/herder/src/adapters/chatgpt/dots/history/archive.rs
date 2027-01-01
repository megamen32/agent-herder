//! Offline replay of the checked room feed, not a reconstruction of what Dot did
//! from the hand-out's workflow events.

use super::{HistoryError, Paging, RoomBinding, RoomHistory};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};

impl RoomHistory {
    pub(crate) fn start_archive(
        requested: &str,
        document: &Value,
        page: &Value,
    ) -> Result<Self, HistoryError> {
        let room = RoomBinding::from_tbo(requested, document).ok_or(HistoryError::ForeignRoom)?;
        // Read to the native end or the common page budget, not the display limit.
        Self::start_with(room, page, usize::MAX, Paging::Before, true)
    }

    pub(crate) fn finish_archive(self) -> Result<Value, HistoryError> {
        let complete = !self.stopped && self.next.is_none() && !self.unseen_newer;
        let messages: Vec<Value> = self.rows.into_iter().filter_map(|row| row.source).collect();
        if !self.capture || (!complete && messages.is_empty()) {
            return Err(HistoryError::IncompleteWithoutMessages);
        }

        let timestamp_coverage = if messages.is_empty() { "none" } else { "native" };
        let document = json!({
            "dot_id": self.room.tbo,
            "owner_account_user_id": self.room.owner,
            "messages": messages,
        });
        let mut limitations = vec![
            "Only records visible in the Dot room feed; no hidden tool calls or deleted contents. Attachments are metadata only.",
        ];
        if !complete {
            limitations.push("Paging did not establish both ends; only the verified room records are exported.");
        }
        let bytes = serde_json::to_vec_pretty(&document).map_err(|_| HistoryError::MalformedPage)?;
        Ok(json!({
            "bytes_base64": STANDARD.encode(bytes),
            "complete": complete,
            "source": {
                "kind": "native-api",
                "location": format!("/backend-api/messaging/rooms/{}/messages", self.room.room),
                "format": "json",
            },
            "timestampCoverage": timestamp_coverage,
            "limitations": limitations,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_replay_matches_the_room_source_including_a_picker_response() {
        let room = "0123456789abcdef0123456789abcdef";
        let dot = format!("11111111-2222-4333-8444-555555555555~{room}");
        let binding = json!({"id":dot,"messaging_room_id":room,"owner_account_user_id":"owner"});
        let page = |rows: &[Value]| json!({"items":rows,"prev_cursor":null,"next_cursor":null});
        let row = |minute, author, content| json!({
            "id":format!("{room}~{minute}"), "account_user_id":author,
            "created_at":format!("2026-12-28T10:{minute:02}:00.120Z"), "content":content,
        });
        let assigned = row(0, "owner", json!({"text":"Assignment"}));
        let question = row(1, "dot", json!({"ask_question":{"question":"Which?", "options":["one","two"]}}));
        let choice = row(2, "owner", json!({"ask_question_response":{"message_id":question["id"], "selected_index":1}}));
        let mut deleted = row(3, "dot", json!({"text":"not part of the archive"}));
        deleted["deleted_at"] = json!("2026-12-29T10:00:00Z");
        let done = row(4, "dot", json!({"text":"Finished"}));

        for reach_start in [true, false] {
            let first = page(&[choice.clone(), deleted.clone(), done.clone()]);
            let mut export = RoomHistory::start_archive(&dot, &binding, &first).unwrap();
            let anchor = export.older_cursor().unwrap().to_owned();
            let observed = RoomBinding::from_tbo(&dot, &binding).unwrap();
            export.accept_older(&anchor, &observed, &page(&[assigned.clone(), question.clone(), choice.clone()])).unwrap();
            let anchor = export.older_cursor().unwrap().to_owned();
            if reach_start {
                export.accept_older(&anchor, &observed, &page(&[])).unwrap();
            } else {
                export.older_failed(&anchor).unwrap();
            }
            let archived = export.finish_archive().unwrap();
            assert_eq!(archived["complete"], reach_start);
            let bytes = STANDARD.decode(archived["bytes_base64"].as_str().unwrap()).unwrap();
            let offline: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(offline["owner_account_user_id"], "owner");
            assert_eq!(offline["messages"], json!([assigned, question, choice, done]));
        }
    }
}
