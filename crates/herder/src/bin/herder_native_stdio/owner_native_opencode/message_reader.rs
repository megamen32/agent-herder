use super::*;

pub(super) struct MessageReader(pub(super) Arc<Mutex<NativeReader>>);

impl ScopedMessageReader for MessageReader {
    fn supports_native_pagination(&self) -> bool {
        true
    }
    fn read_native_page(
        &mut self,
        target: &SessionAddress,
        cursor: &str,
    ) -> Result<Option<serde_json::Value>, ()> {
        let reader = self.0.lock().map_err(|_| ())?.clone();
        let target = target.clone();
        let cursor = cursor.to_owned();
        let messages = thread_block_on(async move {
            reader
                .reader
                .get_session_messages_page(&target, &cursor)
                .await
        })
        .map_err(|_| ())?;
        Ok(Some(
            json!({"messages":messages.messages,"next_cursor":messages.next}),
        ))
    }
    fn read_message_snapshot(
        &mut self,
        target: &SessionAddress,
    ) -> Result<Option<Vec<serde_json::Value>>, ()> {
        let reader = self.0.lock().map_err(|_| ())?.clone();
        let target = target.clone();
        let messages = thread_block_on(async move {
            let first = reader.reader.snapshot_messages(&target).await?;
            if first != reader.reader.snapshot_messages(&target).await? {
                return Err(ReadError("session changed during message snapshot".into()));
            }
            Ok(first)
        })
        .map_err(|_| ())?;
        messages
            .into_iter()
            .map(|message| serde_json::to_value(message).map_err(|_| ()))
            .collect::<Result<Vec<_>, _>>()
            .map(Some)
    }
    fn read_messages(&mut self, target: &SessionAddress) -> Result<serde_json::Value, ()> {
        let reader = self.0.lock().map_err(|_| ())?.clone();
        let target = target.clone();
        thread_block_on(async move { reader.messages(&target).await }).map(page).map_err(|_| ())
    }
    fn read_turn_messages(&mut self, target: &SessionAddress, turn: Option<&str>) -> Result<serde_json::Value, ()> {
        let reader = self.0.lock().map_err(|_| ())?.clone();
        let target = target.clone();
        let prompt = turn.map(herder::workflows::opencode_prompt_id);
        thread_block_on(async move { reader.reader.workflow_messages_through(&target, prompt.as_deref()).await })
            .map(page)
            .map_err(|_| ())
    }
}

/// Pure: a missing cursor is not proof of completeness.
fn page(messages: OpenCodeSessionMessages) -> serde_json::Value {
    json!({
        "messages": messages.messages,
        "next_cursor": messages.next,
        "complete": messages.complete,
    })
}

#[test]
fn a_page_only_reports_explicit_completeness() {
    for (next, complete) in [(None, true), (None, false), (Some("older"), false)] {
        let read = page(OpenCodeSessionMessages {
            session_id: "ses_fixture".into(),
            messages: Vec::new(),
            previous: None,
            next: next.map(str::to_owned),
            complete,
        });
        assert_eq!(read, json!({"messages":[],"next_cursor":next,"complete":complete}));
    }
}
