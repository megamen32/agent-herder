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

/// What follows the clearing of the box.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Next {
    /// The box is free: send again, then put this text back.
    Send(Option<String>),
    /// The page did not confirm the clearing. The text may already be gone: put it back and keep the refusal.
    Refuse(Option<String>),
}

/// Pure: a person's text is carried by both outcomes, so that neither can lose it.
fn next(plan: Room, cleared: bool) -> Next {
    match (plan, cleared) {
        (Room::Empty, _) | (Room::Drop, true) => Next::Send(None),
        (Room::Move(text), true) => Next::Send(Some(text)),
        (Room::Move(text), false) => Next::Refuse(Some(text)),
        (Room::Drop | Room::Keep, _) => Next::Refuse(None),
    }
}

/// How long a draft may take to go back.
const RESTORE_WAIT: Duration = Duration::from_secs(8);
const RESTORE_PAUSE: Duration = Duration::from_millis(500);

impl ChatGptReader {
    /// One send. In an open conversation, text already in the box is no reason to refuse: herder's own
    /// leftover goes, a person's draft comes back after the send. `before_click`: called with the chat's
    /// prompts once the page listed them, before anything is typed.
    pub(crate) async fn submit_guarded(
        &mut self,
        conversation_id: Option<&str>,
        text: &str,
        attachments: &[BrowserAttachment],
        recovery: Option<&RecoveryInput>,
        before_click: Option<&mut dyn FnMut(&[String], &str) -> Result<(), BrowserSubmitError>>,
    ) -> Result<(String, String), BrowserSubmitError> {
        use {crate::adapters::browser::Refusal, BrowserSubmitError::Refused};
        let mut before_click = before_click;
        let mut sent = self.submit_guarded_with_attempt(conversation_id, text, attachments, recovery, None, before_click.as_deref_mut()).await;
        let Some(id) = conversation_id else { return sent };
        let mut taken = None;
        if matches!(sent, Err(Refused(Refusal::Draft))) {
            match self.make_room(id, text).await {
                Next::Send(draft) => {
                    taken = draft;
                    sent = self.submit_guarded_with_attempt(conversation_id, text, attachments, recovery, None, before_click.as_deref_mut()).await;
                }
                Next::Refuse(draft) => taken = draft,
            }
        }
        if matches!(sent, Err(Refused(Refusal::Fill | Refusal::Click))) { self.drop_leftover(id, text).await; }
        if let Some(draft) = taken { self.give_back(id, &draft, text).await; }
        sent
    }

    async fn draft_step(&mut self, id: &str, action: &str, text: Option<&str>, prior: Option<&str>) -> Value {
        self.native("foreignDraft", json!({"id":id,"action":action,"text":text,"prior":prior})).await.unwrap_or(Value::Null)
    }

    /// Empties the box of an open conversation.
    async fn make_room(&mut self, id: &str, prompt: &str) -> Next {
        let nonce = RandomState::new().hash_one(()).to_string();
        let captured = self.draft_step(id, "capture", Some(prompt), Some(&nonce)).await;
        let plan = room(&captured);
        let cleared = match (&plan, captured["status"].as_str()) {
            (Room::Empty, _) => return next(plan, true),
            (Room::Keep, _) => {
                diag::emit(&format!("chatgpt draft kept status={} reason={}", captured["status"], captured["reason"]));
                return next(plan, false);
            }
            (_, Some("ask")) => self.draft_step(id, "discard", Some("unreadable"), Some(&nonce)).await,
            _ => self.draft_step(id, "clear", captured["text"].as_str(), Some(&nonce)).await,
        };
        let cleared = cleared["status"] == "cleared";
        diag::emit(&format!("chatgpt draft in the box own={} cleared={cleared}", plan == Room::Drop));
        next(plan, cleared)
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

    /// Puts a person's text back, again until the page confirms it (its box may be away for a moment). The send is
    /// already settled: a failure here is only a diagnostic line.
    async fn give_back(&mut self, id: &str, text: &str, prompt: &str) {
        let restored = timeout(RESTORE_WAIT, async {
            while self.draft_step(id, "restore", Some(text), Some(prompt)).await["status"] != "restored" {
                tokio::time::sleep(RESTORE_PAUSE).await;
            }
        })
        .await;
        diag::emit(&format!("chatgpt draft put back={}", restored.is_ok()));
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

    #[test]
    fn a_persons_text_is_put_back_whether_the_clearing_was_confirmed_or_not() {
        let draft = || Room::Move("черновик".into());
        for (plan, cleared, expected) in [
            (Room::Empty, true, Next::Send(None)),
            (Room::Drop, true, Next::Send(None)),
            (Room::Drop, false, Next::Refuse(None)),
            (draft(), true, Next::Send(Some("черновик".into()))),
            (draft(), false, Next::Refuse(Some("черновик".into()))),
            (Room::Keep, false, Next::Refuse(None)),
        ] {
            assert_eq!(next(plan.clone(), cleared), expected, "{plan:?} {cleared}");
        }
    }
}
