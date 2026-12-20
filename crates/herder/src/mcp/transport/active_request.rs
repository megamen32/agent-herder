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
            eprintln!(
                "herder_owner_admission {}",
                json!({"event":"start","request":request.id,"owner":owner.as_ref(),"caller":request.label.caller,"method":request.label.method,"started_at_ms":started_at_ms})
            );
        }
        request
    }

    pub(crate) fn set_reason(&self, reason: &'static str) {
        *self.reason.lock().unwrap() = reason;
    }

    /// Only a short machine code reaches the journal, never message text.
    pub(crate) fn set_error_code(&self, reply: &CallToolResult) {
        *self.code.lock().unwrap() = reply
            .structured_content
            .as_ref()
            .and_then(|value| value.get("code"))
            .and_then(Value::as_str)
            .filter(|code| (1..=64).contains(&code.len()) && !code.chars().any(char::is_control))
            .map(str::to_owned);
    }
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
            eprintln!("herder_owner_admission {line}");
        }
    }
}
