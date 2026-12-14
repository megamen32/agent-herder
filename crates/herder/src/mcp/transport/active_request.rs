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
}

impl Drop for ActiveRequest {
    fn drop(&mut self) {
        self.isolation.active.lock().unwrap().remove(&self.id);
        drop(self.permits.take());
        if let Some(owner) = &self.label.owner {
            eprintln!(
                "herder_owner_admission {}",
                json!({"event":"end","request":self.id,"owner":owner.as_ref(),"caller":self.label.caller,"method":self.label.method,"elapsed_ms":self.started.elapsed().as_millis(),"reason":*self.reason.get_mut().unwrap()})
            );
        }
    }
}
