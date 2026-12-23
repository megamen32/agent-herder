use super::*;

pub(super) const OPERATION: &str = concat!(
    "(() => {\n",
    include_str!("../composer.js"),
    include_str!("../foreign-draft.js"),
    "\nreturn useForeignDraft;\n})()"
);

/// What to do with the text found in the box of an open conversation before herder types there.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Room {
    /// The box is already empty.
    Empty,
    /// Text herder left itself: drop it.
    Drop,
    /// A person's text: take it out and put it back after the send.
    Move(String),
    /// Content that cannot be put back as it was (files, rich text): leave it and refuse the send.
    Keep,
}

/// Pure: the plan for one captured box.
fn room(captured: &Value) -> Room {
    let text = captured["text"].as_str().filter(|text| !text.is_empty());
    match (captured["status"].as_str(), captured["own"] == true, text) {
        (Some("empty"), _, _) => Room::Empty,
        (Some("save"), true, _) => Room::Drop,
        (Some("ask"), true, _) if captured["reason"] != "attachments" => Room::Drop,
        (Some("save"), false, Some(text)) => Room::Move(text.to_owned()),
        _ => Room::Keep,
    }
}

/// How long a draft may take to go back after the send is confirmed.
const RESTORE_WAIT: Duration = Duration::from_secs(8);

impl ChatGptReader {
    /// One send. In an open conversation, text already in the box is no reason to refuse: herder's own
    /// leftover goes, a person's draft comes back after the send.
    pub(crate) async fn submit_guarded(
        &mut self,
        conversation_id: Option<&str>,
        text: &str,
        attachments: &[BrowserAttachment],
        recovery: Option<&RecoveryInput>,
        request_key: Option<&str>,
    ) -> Result<(String, String), BrowserSubmitError> {
        use {crate::adapters::browser::Refusal, BrowserSubmitError::Refused};
        let mut sent = self.submit_guarded_with_attempt(conversation_id, text, attachments, recovery, request_key, None, None).await;
        let Some(id) = conversation_id else { return sent };
        let mut taken = None;
        if matches!(sent, Err(Refused(Refusal::Draft))) && let Ok(room) = self.make_room(id, text).await {
            taken = room;
            sent = self.submit_guarded_with_attempt(conversation_id, text, attachments, recovery, request_key, None, None).await;
        }
        if matches!(sent, Err(Refused(Refusal::Fill | Refusal::Click))) { self.drop_leftover(id, text).await; }
        if let Some(draft) = taken { self.give_back(id, &draft, text).await; }
        sent
    }

    async fn draft_step(&mut self, id: &str, action: &str, text: Option<&str>, prior: Option<&str>) -> Value {
        self.native("foreignDraft", json!({"id":id,"action":action,"text":text,"prior":prior})).await.unwrap_or(Value::Null)
    }

    /// Empties the box of an open conversation. Err keeps the refusal; Ok carries a person's text to put back.
    async fn make_room(&mut self, id: &str, prompt: &str) -> Result<Option<String>, ()> {
        let nonce = RandomState::new().hash_one(()).to_string();
        let captured = self.draft_step(id, "capture", Some(prompt), Some(&nonce)).await;
        let plan = room(&captured);
        let cleared = match (&plan, captured["status"].as_str()) {
            (Room::Empty, _) => return Ok(None),
            (Room::Keep, _) => {
                diag::emit(&format!("chatgpt draft kept status={} reason={}", captured["status"], captured["reason"]));
                return Err(());
            }
            (_, Some("ask")) => self.draft_step(id, "discard", Some("unreadable"), Some(&nonce)).await,
            _ => self.draft_step(id, "clear", captured["text"].as_str(), Some(&nonce)).await,
        };
        diag::emit(&format!("chatgpt draft in the box own={} cleared={}", plan == Room::Drop, cleared["status"] == "cleared"));
        if cleared["status"] != "cleared" {
            return Err(());
        }
        Ok(if let Room::Move(text) = plan { Some(text) } else { None })
    }

    /// Drops the text a refused send left in the box, so that it is neither sent by hand nor in the way later.
    async fn drop_leftover(&mut self, id: &str, prompt: &str) {
        let nonce = RandomState::new().hash_one(()).to_string();
        let captured = self.draft_step(id, "capture", Some(prompt), Some(&nonce)).await;
        if room(&captured) == Room::Drop {
            let (action, text) = if captured["status"] == "ask" { ("discard", Some("unreadable")) } else { ("clear", captured["text"].as_str()) };
            self.draft_step(id, action, text, Some(&nonce)).await;
        }
    }

    /// Puts a person's text back. The send is already settled: a failure here is only a diagnostic line.
    async fn give_back(&mut self, id: &str, text: &str, prompt: &str) {
        let restored = timeout(RESTORE_WAIT, self.draft_step(id, "restore", Some(text), Some(prompt))).await;
        diag::emit(&format!("chatgpt draft put back={}", restored.is_ok_and(|value| value["status"] == "restored")));
    }

    pub(crate) async fn foreign_draft(
        &mut self,
        action: &str,
        text: Option<&str>,
        prior: Option<&str>,
    ) -> Result<Value, ChatGptReadError> {
        self.native(
            "foreignDraft",
            json!({"id":null,"action":action,"text":text,"prior":prior}),
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_text_in_the_box_decides_what_happens_to_it() {
        let cases = [
            (json!({"status":"empty","text":""}), Room::Empty),
            (json!({"status":"save","own":true,"text":"продолжай"}), Room::Drop),
            (json!({"status":"save","own":false,"text":"черновик"}), Room::Move("черновик".into())),
            (json!({"status":"ask","own":true,"text":"продолжай","reason":"unreadable"}), Room::Drop),
            (json!({"status":"ask","own":true,"text":"продолжай","reason":"attachments"}), Room::Keep),
            (json!({"status":"ask","own":false,"text":"черновик","reason":"unreadable"}), Room::Keep),
            (json!({"status":"refuse"}), Room::Keep),
            (Value::Null, Room::Keep),
        ];
        for (captured, expected) in cases {
            assert_eq!(room(&captured), expected, "{captured}");
        }
    }
}
