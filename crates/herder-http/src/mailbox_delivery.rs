use super::*;

impl Owners {
    pub(crate) async fn judge_read(self: Arc<Self>, tool: &'static str, session: String, args: Value) -> Option<Value> {
        if tool == "session_status" {
            let (server, resolved) = self.clone().owner(&session, Use::Read).await.ok()?;
            if resolved != session || tokio::task::spawn_blocking(move || server.first_answer_chat(&resolved)).await.ok()?.ok()? {
                return None;
            }
        }
        self.read(tool, &session, args).await
    }

    /// The server that a session answers to, and herder's reference for it.
    async fn owner(
        self: Arc<Self>,
        address: &str,
        needed: Use,
    ) -> Result<(Arc<ScopedTaskServer>, String), String> {
        let session = self.resolve(address, needed).await?;
        let known = session.clone();
        let server = tokio::task::spawn_blocking(move || self.of(&known))
            .await
            .map_err(|_| "owner_lookup_failed".to_owned())?;
        Ok((server, session))
    }

    /// `session_status` of a session; nothing when it gave no answer in time.
    pub(super) async fn status(self: Arc<Self>, address: String, args: Value) -> Option<Value> {
        tokio::time::timeout(OBSERVE, self.read("session_status", &address, args))
            .await
            .ok()
            .flatten()
    }

    /// What `tool` says about a session or a workflow run, whoever knows it.
    pub async fn ask(self: Arc<Self>, tool: &'static str, about: String) -> Option<Value> {
        if tool != "workflow_status" {
            return tokio::time::timeout(OBSERVE, self.read(tool, &about, json!({})))
                .await
                .ok()
                .flatten();
        }
        for owner in self.all() {
            let args = crate::lease_hold::run_args(&owner.instance.instance_id, &about);
            let answer = owner
                .server
                .panel_call(catalog::dispatch(tool, args).ok()?)
                .await;
            if let Some(answer) = answer.filter(|answer| answer.is_error != Some(true)) {
                return answer.structured_content;
            }
        }
        None
    }

    /// What a tool of the instance `id` answers, a refusal included.
    pub async fn on(&self, id: &str, tool: &str, args: Value) -> Result<Value, String> {
        let owner = self
            .all()
            .into_iter()
            .find(|owner| owner.instance.instance_id == id)
            .ok_or("unknown_instance")?;
        let request = catalog::dispatch(tool, args).map_err(|_| "invalid_arguments")?;
        let answer = owner
            .server
            .panel_call(request)
            .await
            .ok_or("unsupported")?;
        Ok(answer.structured_content.unwrap_or(Value::Null))
    }

    /// Resolve a Telegram display reference with the same read authorization
    /// as the owner's session list. Never register or open a session to name it.
    pub(crate) async fn session_display(&self, reference: &str) -> Option<herder::session_link::SessionLink> {
        let owners = self.all();
        let i = unique(owners.iter().map(|o| o.server.knows_session(&o.instance, reference)))?;
        let owner = &owners[i];
        let request = crate::panel::listing::whole(
            catalog::dispatch("session_list", json!({"instance_ref":owner.instance.instance_id})).ok()?,
        );
        let page = owner.server.panel_call(request).await?.structured_content?;
        let row = page["sessions"].as_array()?.iter().find(|row| row["session_ref"] == reference)?;
        let id = row.pointer("/address/native_session_id").and_then(Value::as_str).or_else(||row["id"].as_str())?;
        let base = std::env::var("AGENT_HERDER_PUBLIC_URL").unwrap_or_else(|_| "https://agent.bezrabotnyi.com".into());
        use herder::session_link::{SessionRoute, session_link};
        session_link(&base, &owner.harness, id, SessionRoute::Reference(reference))
    }

    /// What a reading tool says about one session.
    pub async fn read(
        self: Arc<Self>,
        tool: &str,
        address: &str,
        mut args: Value,
    ) -> Option<Value> {
        let (server, session) = self.owner(&canonical(address), Use::Read).await.ok()?;
        args["session_ref"] = json!(session);
        let request = catalog::dispatch(tool, args).ok()?;
        let answer = server.panel_call(request).await?;
        answer
            .structured_content
            .filter(|_| answer.is_error != Some(true))
    }

    pub async fn create_child(&self, mut args: Value) -> Result<Value, String> {
        let address = args["parent"].as_str().ok_or("missing_parent")?;
        // A claude.ai address is delivered to as it is, but a chat is known by
        // herder's own reference, which reading asks for.
        let parent = self.resolve(&canonical(address), Use::Read).await?;
        let owners = self.all();
        let i = unique(owners.iter().map(|o| o.server.knows_session(&o.instance, &parent)))
            .ok_or("unknown_parent")?;
        let instance = &owners[i].instance.instance_id;
        args["parent"] = json!(parent);
        args["instance_ref"] = json!(instance);
        self.on(instance, "session_create", args).await
    }

    pub async fn deliver(self: Arc<Self>, mut args: Value) -> Result<Value, String> {
        let address = args["session_ref"].as_str().unwrap_or_default();
        let (server, session) = self.owner(address, Use::Deliver).await?;
        args["session_ref"] = json!(session);
        let request = catalog::dispatch("deliver_message", args)
            .map_err(|_| "invalid_arguments".to_owned())?;
        let result = server
            .panel_call(request)
            .await
            .ok_or_else(|| "unsupported".to_owned())?;
        let value = result.structured_content.unwrap_or(Value::Null);
        if result.is_error != Some(true) {
            return Ok(value);
        }
        let code = value["code"].as_str().unwrap_or("operation_failed");
        let why = value["reason"]
            .as_str()
            .map(|why| format!(": {why}"))
            .unwrap_or_default();
        // Only a sure "nothing was sent" may be tried again with a new key.
        let unknown = value["effect"] != "none";
        Err(if unknown {
            OUTCOME_UNKNOWN.to_owned()
        } else {
            format!("{code}{why}")
        })
    }
}

/// Starts waking through `deliver_message` of each session's owner.
pub fn spawn_waker(store: ChannelStore, owners: Owners) {
    let owners = Arc::new(owners);
    crate::lease_hold::spawn(store.clone(), owners.clone());
    crate::mailbox_said::spawn(store.clone(), owners.clone());
    let observed = owners.clone();
    let observations = store.clone();
    let holds: Holds = Arc::new(move |session, waits| {
        let owners = observed.clone();
        let store = observations.clone();
        Box::pin(async move {
            let status = owners.status(session.clone(), json!({})).await;
            experiment::refresh(&store, &session, status.as_ref());
            let Ok(now) = Context::now("wake".into()) else {
                return false;
            };
            let cooling = tokio::task::spawn_blocking(mailbox_cold::load)
                .await
                .ok()
                .flatten();
            mailbox_cold::stays(cooling, status.as_ref(), waits, now.now_ms)
        })
    });
    let asked = owners.clone();
    let read: LimitRead = Arc::new(move |session| {
        Box::pin(
            asked
                .clone()
                .status(session, json!({"include_limit": true})),
        )
    });
    let chats = owners.clone();
    let taken: Taken = Arc::new(move |session| {
        let owners = chats.clone();
        Box::pin(async move {
            let read = owners.read("session_messages", &session, json!({"last": take::LAST}));
            let page = tokio::time::timeout(LOOK, read)
                .await
                .ok()
                .flatten()
                .unwrap_or_default();
            Context::now("wake".into())
                .is_ok_and(|now| take::taken(&page, now.now_ms.unsigned_abs()))
        })
    });
    let edges = crate::mailbox_first::edges(owners.clone());
    let trial = experiment::production(owners.clone(), read.clone());
    let deliver = move |args: Value| {
        let owners = owners.clone();
        async move { owners.deliver(args).await.map(drop) }
    };
    let mail = store.clone();
    let tries: Tries = Arc::new(move |due| {
        Box::pin(crate::mailbox_first::answered(
            mail.clone(),
            due,
            edges.clone(),
        ))
    });
    tokio::spawn(async move {
        let mut waker = Waker::holding(holds)
            .experiment(trial)
            .leaving(taken)
            .trying(tries)
            .observing(read, Arc::new(herder::application::log_queue::line));
        for round in 0u64.. {
            let full = round.is_multiple_of(FULL_SCAN_TICKS);
            let mut outcome = waker.round(&store, full, &deliver).await;
            let tick = tokio::time::sleep(WAKE_TICK);
            tokio::pin!(tick);
            loop {
                if let Err(error) = &outcome {
                    herder::qlog!("mailbox wake round failed: {error}");
                    waker.rescan = true;
                }
                outcome = tokio::select! {
                    () = &mut tick => break,
                    settled = waker.settle(&store), if !waker.tasks.is_empty() => settled.map(drop),
                };
            }
        }
    });
}
