use super::*;

/// What the mounted page shows after the latest input.
pub(super) struct Page {
    pub(super) status: Mutex<&'static str>,
    pub(super) answer: Mutex<String>,
}
pub(super) struct Browser {
    pub(super) page: Arc<Page>,
    pub(super) native: Arc<Native>,
    pub(super) interrupts: AtomicUsize,
    /// The page probe reports an input the watchdog cannot correlate.
    pub(super) flap: AtomicBool,
    /// The page gives no snapshot at all.
    pub(super) blind: AtomicBool,
}
impl BrowserInputInterrupt for Browser {
    fn watchdog_supported(&self) -> bool {
        true
    }
    fn watchdog_observe(&self, _: &SessionAddress) -> Option<Value> {
        if self.blind.load(Ordering::SeqCst) {
            return None;
        }
        let key = self.native.last_key.lock().unwrap().clone()?;
        let input = if self.flap.load(Ordering::SeqCst) {
            "flap".to_owned()
        } else {
            format!("fixture-{key}")
        };
        Some(
            serde_json::json!({"status":*self.page.status.lock().unwrap(),
            "assistant":*self.page.answer.lock().unwrap(),"input":input}),
        )
    }
    fn input_message_id(&self, id: &str) -> Option<String> {
        Some(id.into())
    }
    fn interrupt_input(&self, _: &SessionAddress, _: &str) -> InterruptAttempt {
        self.interrupts.fetch_add(1, Ordering::SeqCst);
        InterruptAttempt::Interrupted
    }
}

/// Continuations that reached the delivery port: (request key, message).
/// While `refuse` is positive a continuation fails before any intent exists.
pub(super) struct Recording {
    pub(super) inner: Arc<dyn ApplicationPort>,
    pub(super) sent: Mutex<Vec<(String, String)>>,
    pub(super) refused: Mutex<Vec<String>>,
    pub(super) refuse: AtomicUsize,
}
impl ApplicationPort for Recording {
    fn call<'a>(
        &'a self,
        id: &'a ConnectionIdentity,
        request: catalog::Request,
    ) -> ApplicationFuture<'a> {
        if let catalog::Request::Deliver(catalog::Deliver::Session {
            message,
            request_key,
            ..
        }) = &request
        {
            if self
                .refuse
                .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
                .is_ok()
            {
                self.refused.lock().unwrap().push(request_key.clone());
                return Box::pin(async { None });
            }
            self.sent
                .lock()
                .unwrap()
                .push((request_key.clone(), message.clone()));
        }
        self.inner.call(id, request)
    }
}
