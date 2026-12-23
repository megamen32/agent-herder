use super::*;

impl ActiveRequest {
    pub(super) fn new(
        permits: Permits,
        label: AdmissionLabel,
        isolation: Arc<OwnerIsolation>,
    ) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let request = Self {
            isolation,
            permits: Some(permits),
            list_permit: None,
            label,
            id: NEXT.fetch_add(1, Ordering::Relaxed),
            started: std::time::Instant::now(),
            reason: Mutex::new("worker_interrupted"),
            code: Mutex::new(None),
        };
        request
            .isolation
            .active
            .lock()
            .unwrap()
            .insert(request.id, request.label.clone());
        if let Some(owner) = &request.label.owner {
            let started_at_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis();
            crate::application::log_queue::line(format!(
                "herder_owner_admission {}",
                json!({"event":"start","request":request.id,"owner":owner.as_ref(),"caller":request.label.caller,"method":request.label.method,"started_at_ms":started_at_ms})
            ));
        }
        request
    }

    pub(crate) fn set_reason(&self, reason: &'static str) {
        *self.reason.lock().unwrap() = reason;
    }

    /// Only a short machine code reaches the journal, never message text.
    pub(crate) fn set_error_code(&self, reply: &CallToolResult) {
        *self.code.lock().unwrap() = refusal_code(reply);
    }
}

/// The `code` of an error reply when it is a short clean machine code.
pub(crate) fn refusal_code(reply: &CallToolResult) -> Option<String> {
    reply
        .structured_content
        .as_ref()
        .and_then(|value| value.get("code"))
        .and_then(Value::as_str)
        .filter(|code| (1..=64).contains(&code.len()) && !code.chars().any(char::is_control))
        .map(str::to_owned)
}

impl Drop for ActiveRequest {
    fn drop(&mut self) {
        self.isolation.active.lock().unwrap().remove(&self.id);
        drop(self.permits.take());
        if let Some(owner) = &self.label.owner {
            let mut line = json!({"event":"end","request":self.id,"owner":owner.as_ref(),"caller":self.label.caller,"method":self.label.method,"elapsed_ms":self.started.elapsed().as_millis(),"reason":*self.reason.get_mut().unwrap()});
            if let Some(code) = self.code.get_mut().unwrap().as_deref() {
                line["code"] = json!(code);
            }
            crate::application::log_queue::line(format!("herder_owner_admission {line}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::refusal_code;
    use rmcp::model::CallToolResult;
    use serde_json::{Value, json};

    #[test]
    fn table_only_a_short_clean_machine_code_is_kept() {
        let reply = |fields: Value| CallToolResult::structured(fields);
        let longest = "c".repeat(64);
        for (fields, expected) in [
            (json!({"code":"owner_busy"}), Some("owner_busy")),
            (json!({"code":longest}), Some(longest.as_str())),
            (json!({}), None),
            (json!({"code":null}), None),
            (json!({"code":7}), None),
            (json!({"code":["owner_busy"]}), None),
            (json!({"code":""}), None),
            (json!({"code":"c".repeat(65)}), None),
            (json!({"code":"owner\n_busy"}), None),
            (json!({"code":"owner\u{0}_busy"}), None),
            (json!({"code":"owner\u{7f}_busy"}), None),
        ] {
            let shown = fields.to_string();
            assert_eq!(refusal_code(&reply(fields)).as_deref(), expected, "{shown}");
        }
    }
}
