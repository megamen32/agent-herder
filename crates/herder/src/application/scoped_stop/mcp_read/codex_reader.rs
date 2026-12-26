use super::*;

impl ScopedMessageReader for CodexReader {
    fn read_index_observation(
        &mut self,
        address: &SessionAddress,
        deadline: Instant,
    ) -> Result<Option<Value>, ()> {
        if self.instance_id() != address.instance.instance_id {
            return Err(());
        }
        self.read_index_observation_before(&address.native_session_id, deadline)
            .map(Some)
            .map_err(|_| ())
    }
    fn read_message_snapshot(
        &mut self,
        address: &SessionAddress,
    ) -> Result<Option<Vec<Value>>, ()> {
        if self.instance_id() != address.instance.instance_id {
            return Err(());
        }
        let scan = |reader: &mut Self| -> Result<Vec<Value>, ()> {
            let mut messages = Vec::new();
            let mut cursor: Option<String> = None;
            let mut seen = std::collections::HashSet::new();
            let mut ids = std::collections::HashSet::new();
            let mut bytes = 0usize;
            for _ in 0..1000 {
                let page = reader
                    .list_messages(&address.native_session_id, cursor.as_deref(), 100)
                    .map_err(|_| ())?;
                for message in page.data {
                    if !ids.insert((message.turn_id.clone(), message.id.clone())) {
                        return Err(());
                    }
                    let row = json!({"id":message.id,"turn_id":message.turn_id,"role":match message.role {NativeMessageRole::User=>"user",NativeMessageRole::Assistant=>"assistant"},"text":message.text});
                    bytes = bytes.checked_add(row.to_string().len()).ok_or(())?;
                    if bytes > 16 * 1024 * 1024 {
                        return Err(());
                    }
                    messages.push(row);
                }
                match page.next_cursor {
                    None => return Ok(messages),
                    Some(next) if !next.is_empty() && seen.insert(next.clone()) => {
                        cursor = Some(next)
                    }
                    _ => return Err(()),
                }
            }
            Err(())
        };
        let first = scan(self)?;
        if first != scan(self)? {
            return Err(());
        }
        Ok(Some(first))
    }
    fn read_workflow_turn(
        &mut self,
        address: &SessionAddress,
        expected_turn: Option<&str>,
    ) -> Result<Option<Value>, crate::workflows::WorkflowReadError> {
        if self.instance_id() != address.instance.instance_id {
            return Err(crate::workflows::WorkflowReadError::Unauthorized);
        }
        CodexReader::read_workflow_turn(self, &address.native_session_id, expected_turn)
            .map(Some)
            .map_err(crate::workflows::workflow_read_error)
    }

    fn read_messages(&mut self, address: &SessionAddress) -> Result<Value, ()> {
        if self.instance_id() != address.instance.instance_id {
            return Err(());
        }
        let page = self
            .list_messages(&address.native_session_id, None, 100)
            .map_err(|_| ())?;
        let messages:Vec<_>=page.data.into_iter().map(|m|json!({"id":m.id,"turn_id":m.turn_id,"role":match m.role {NativeMessageRole::User=>"user",NativeMessageRole::Assistant=>"assistant"},"text":m.text})).collect();
        let mut result = json!({"messages":messages,"next_cursor":page.next_cursor,"backwards_cursor":page.backwards_cursor});
        if let Some(turn) = page.complete_ascending_tail_turn {
            result["_herder_quota_complete_ascending"] = json!(turn);
        }
        Ok(result)
    }
}
