use super::*;
impl CodexReader {
    pub fn instance_id(&self) -> &str {
        self.connection.instance_id()
    }

    pub fn list_threads(
        &mut self,
        cursor: Option<&str>,
        limit: u32,
    ) -> Result<NativeThreadPage, CodexReadError> {
        self.thread_page(json!({"cursor": cursor, "limit": limit}), limit)
    }

    pub fn list_recent_threads(
        &mut self,
        cursor: Option<&str>,
        limit: u32,
    ) -> Result<NativeThreadPage, CodexReadError> {
        self.thread_page(
            json!({
                "cursor": cursor, "limit": limit, "archived": false,
                "sortKey": "updated_at", "sortDirection": "desc", "modelProviders": [],
                "sourceKinds": ["cli", "vscode", "appServer", "exec", "subAgentThreadSpawn"],
                "useStateDbOnly": true,
            }),
            limit,
        )
    }

    pub(super) fn thread_page(
        &mut self,
        params: Value,
        limit: u32,
    ) -> Result<NativeThreadPage, CodexReadError> {
        if limit == 0 {
            return Err(CodexReadError::InvalidThreadList(
                "limit must be positive".into(),
            ));
        }
        if self.shared_connection_closed() {
            self.reopen()?;
        }
        let result = self
            .connection
            .request("thread/list", params, self.timeout)?;
        let rows = result
            .get("data")
            .and_then(Value::as_array)
            .ok_or_else(|| CodexReadError::InvalidThreadList("missing data array".into()))?;
        let mut data = Vec::with_capacity(rows.len());
        for row in rows {
            let id = row
                .get("id")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
                .ok_or_else(|| CodexReadError::InvalidThreadList("thread has no stable id".into()))?
                .to_owned();
            data.push(NativeThread {
                id,
                cwd: row.get("cwd").and_then(Value::as_str).map(str::to_owned),
                status: row.get("status").cloned(),
                updated_at: row.get("updatedAt").and_then(Value::as_u64),
            });
        }
        Ok(NativeThreadPage {
            data,
            next_cursor: optional_cursor(&result, "nextCursor")?,
            backwards_cursor: optional_cursor(&result, "backwardsCursor")?,
        })
    }

    /// Read one paginated page of user and assistant messages with native turn refs.
    /// Other Codex item kinds are intentionally omitted from this normalized view.
    pub fn list_messages(
        &mut self,
        thread_id: &str,
        cursor: Option<&str>,
        limit: u32,
    ) -> Result<NativeMessagePage, CodexReadError> {
        self.list_messages_in_order(thread_id, cursor, limit, ItemSortDirection::Asc)
    }

    pub fn list_messages_in_order(
        &mut self,
        thread_id: &str,
        cursor: Option<&str>,
        limit: u32,
        direction: ItemSortDirection,
    ) -> Result<NativeMessagePage, CodexReadError> {
        if thread_id.is_empty() || limit == 0 {
            return Err(CodexReadError::InvalidThreadList(
                "thread_id and limit must be non-empty/positive".into(),
            ));
        }
        if self.refresh_before_first_message_read || self.shared_connection_closed() {
            self.reopen()?;
            self.refresh_before_first_message_read = false;
        }
        let params = json!({
            "threadId": thread_id,
            "cursor": cursor,
            "limit": limit,
            "sortDirection": direction,
        });
        let result =
            match self
                .connection
                .request("thread/items/list", params.clone(), self.timeout)
            {
                Ok(result) => result,
                Err(error) if is_stale_history_lineage(&error) => {
                    // A reader opened before a new thread can retain a stale
                    // app-server history index. Refresh only this read connection;
                    // never replay a native mutation after an uncertain outcome.
                    self.reopen()?;
                    self.connection
                        .request("thread/items/list", params, self.timeout)?
                }
                Err(error) => return Err(error.into()),
            };
        let rows = result
            .get("data")
            .and_then(Value::as_array)
            .ok_or_else(|| CodexReadError::InvalidThreadList("missing item data array".into()))?;
        let mut data = Vec::new();
        for row in rows {
            let turn_id = row
                .get("turnId")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
                .ok_or_else(|| CodexReadError::InvalidThreadList("item has no turn id".into()))?
                .to_owned();
            let item = row.get("item").ok_or_else(|| {
                CodexReadError::InvalidThreadList("item entry has no item".into())
            })?;
            let item_type = item.get("type").and_then(Value::as_str).unwrap_or_default();
            let role_and_text = match item_type {
                "userMessage" => {
                    let content =
                        item.get("content")
                            .and_then(Value::as_array)
                            .ok_or_else(|| {
                                CodexReadError::InvalidThreadList(
                                    "user item has no content array".into(),
                                )
                            })?;
                    let text = content
                        .iter()
                        .filter(|part| part.get("type").and_then(Value::as_str) == Some("text"))
                        .filter_map(|part| part.get("text").and_then(Value::as_str))
                        .collect::<Vec<_>>();
                    (
                        NativeMessageRole::User,
                        (!text.is_empty()).then(|| text.join("")),
                    )
                }
                "agentMessage" => (
                    NativeMessageRole::Assistant,
                    Some(
                        item.get("text")
                            .and_then(Value::as_str)
                            .ok_or_else(|| {
                                CodexReadError::InvalidThreadList(
                                    "assistant item has no text".into(),
                                )
                            })?
                            .to_owned(),
                    ),
                ),
                _ => continue,
            };
            let id = item
                .get("id")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
                .ok_or_else(|| {
                    CodexReadError::InvalidThreadList("message has no stable id".into())
                })?
                .to_owned();
            data.push(NativeMessage {
                id,
                role: role_and_text.0,
                text: role_and_text.1,
                turn_id,
            });
        }
        Ok(NativeMessagePage {
            data,
            next_cursor: optional_cursor(&result, "nextCursor")?,
            backwards_cursor: optional_cursor(&result, "backwardsCursor")?,
            complete_ascending_tail_turn: if cursor.is_none() && matches!(direction, ItemSortDirection::Asc)
                && result.get("nextCursor") == Some(&Value::Null)
                && result.get("backwardsCursor").is_none_or(Value::is_null) {
                rows.last().and_then(|row| row["turnId"].as_str()).map(str::to_owned)
            } else { None },
        })
    }
}
