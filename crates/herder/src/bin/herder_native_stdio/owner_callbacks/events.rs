use super::*;

pub(super) fn opencode_terminal_session(event: &Value) -> Option<&str> {
    if matches!(
        event.get("type")?.as_str()?,
        "session.execution.succeeded"
            | "session.execution.failed"
            | "session.execution.interrupted"
    ) {
        event.pointer("/data/sessionID")?.as_str()
    } else {
        None
    }
}

pub(super) fn sse_events(buffer: &mut Vec<u8>, chunk: &[u8]) -> Vec<Value> {
    buffer.extend_from_slice(chunk);
    let mut events = Vec::new();
    while let Some((end, separator)) = buffer
        .windows(4)
        .position(|bytes| bytes == b"\r\n\r\n")
        .map(|end| (end, 4))
        .or_else(|| {
            buffer
                .windows(2)
                .position(|bytes| bytes == b"\n\n")
                .map(|end| (end, 2))
        })
    {
        let frame: Vec<_> = buffer.drain(..end + separator).collect();
        let data = String::from_utf8_lossy(&frame)
            .lines()
            .filter_map(|line| line.strip_prefix("data:"))
            .map(str::trim_start)
            .collect::<Vec<_>>()
            .join("\n");
        if let Ok(event) = serde_json::from_str(&data) {
            events.push(event);
        }
    }
    events
}

#[derive(Clone, Copy)]
pub(super) enum ScanKind<'a> {
    Full,
    InputPolling,
    Store,
    Reactive(&'a HashSet<DirtySession>),
    Legacy,
}

/// Pure event/timer routing from the owner's observed capabilities.
pub(super) fn scan_includes(
    kind: ScanKind<'_>,
    instance: &InstanceRef,
    event_feed: bool,
    callback_inputs: bool,
    native_session_id: &str,
) -> bool {
    match kind {
        ScanKind::Full => true,
        // Existing native event and polling schedules own history discovery.
        // Store changes refresh registrations and can unblock queued work.
        ScanKind::Store => false,
        ScanKind::InputPolling => callback_inputs,
        ScanKind::Legacy => !event_feed && !callback_inputs,
        ScanKind::Reactive(dirty) => dirty.iter()
            .any(|(owner, session)| owner == instance && session == native_session_id),
    }
}

pub(super) struct AppServerParent<'a> {
    pub(super) binding: &'a BoundOwner,
    pub(super) address: SessionAddress,
    pub(super) runtime: &'a tokio::runtime::Handle,
}

impl ParentSink for AppServerParent<'_> {
    fn send(&self, item: &OutboxItem) -> Result<Option<Value>, ParentSinkError> {
        let mode = self
            .binding
            .callback_mode
            .clone()
            .ok_or(ParentSinkError::unknown("parent_unsupported"))?;
        self.binding
            .prepare_callback_parent(&self.address)
            .map_err(ParentSinkError::unknown)?;
        let message = item.payload["message"]
            .as_str()
            .ok_or(ParentSinkError::unknown("invalid_callback"))?;
        self.runtime
            .block_on(self.binding.server.callback_deliver(
                &item.parent,
                &item.request_key,
                message,
                mode,
            ))
            .map(Some)
            .map_err(ParentSinkError::unknown)
    }
}

pub(super) enum CallbackWake {
    Full,
    Dirty(DirtySession),
}

pub(super) async fn watch_opencode_events(
    instance: InstanceRef,
    connection: herder::adapters::opencode::connection::OpenCodeConnection,
    wake: tokio::sync::mpsc::UnboundedSender<CallbackWake>,
) {
    let mut backoff = Duration::from_secs(1);
    loop {
        match connection.subscribe_events().await {
            Ok(mut response) => {
                if wake.send(CallbackWake::Full).is_err() {
                    return;
                }
                let mut buffer = Vec::new();
                while let Ok(Some(chunk)) = response.chunk().await {
                    backoff = Duration::from_secs(1);
                    for event in sse_events(&mut buffer, &chunk) {
                        if let Some(session) = opencode_terminal_session(&event)
                            && wake
                                .send(CallbackWake::Dirty((instance.clone(), session.to_owned())))
                                .is_err()
                        {
                            return;
                        }
                    }
                }
            }
            Err(error) => herder::application::log_queue::line(format!(
                "OpenCode callback event stream unavailable instance={} cause={error}",
                instance.instance_id
            )),
        }
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(Duration::from_secs(30));
    }
}
