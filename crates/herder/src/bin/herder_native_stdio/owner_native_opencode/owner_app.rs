use super::*;

pub(super) struct OwnerApp {
    pub(super) models: super::super::owner_policy::models::Reader,
    pub(super) workspace: std::path::PathBuf,
    pub(super) authority: Arc<ScopedAuthority>,
    pub(super) instance: InstanceRef,
    pub(super) grants: Vec<Grant>,
    pub(super) policy: Arc<OwnerPolicy>,
    pub(super) reader: Arc<NativeReader>,
    pub(super) messages: Arc<Mutex<NativeReader>>,
    pub(super) create: Arc<dyn ApplicationPort>,
    pub(super) deliver: Arc<dyn ApplicationPort>,
    pub(super) interrupt: Arc<NativeControl>,
    pub(super) waits: Arc<WaitAutomationApplication>,
}

impl OwnerApp {
    pub(super) async fn status(
        &self,
        identity: &ConnectionIdentity,
        session_ref: &str,
    ) -> rmcp::model::CallToolResult {
        use rmcp::model::CallToolResult;
        let (canonical, address, _) = match super::super::owner_reads::authorize_reference(
            identity,
            &self.policy,
            &self.instance,
            session_ref,
        ) {
            Ok(value) => value,
            Err(code) => {
                return CallToolResult::structured_error(json!({"code":code,"effect":"none"}));
            }
        };
        let callbacks = match super::super::owner_reads::read_store(&self.policy).and_then(|db| {
            herder::application::completion::session_callbacks(&db, &canonical.0)
                .map_err(|_| "scope_unavailable")
        }) {
            Ok(callbacks) => callbacks,
            Err(code) => {
                return CallToolResult::structured_error(json!({"code":code,"effect":"none"}));
            }
        };
        let session = match self
            .reader
            .reader
            .get_session(&address, "herder-owner-status")
            .await
        {
            Ok(session) => session,
            Err(_) => {
                return CallToolResult::structured_error(
                    json!({"code":"source_unavailable","effect":"none"}),
                );
            }
        };
        let running = session.time.is_busy() == Some(true)
            || self.reader.reader.has_job(&address.native_session_id).await;
        let status = bounded_status(
            session.needs_permission == Some(true),
            session.time.archived.is_some(),
            running,
            session.outcome.as_deref(),
        );
        let recent = if running {
            None
        } else {
            match self
                .reader
                .reader
                .recent_messages(&address, "herder-owner-status-result")
                .await
            {
                Ok(recent) => Some(recent),
                Err(_) => {
                    return CallToolResult::structured_error(
                        json!({"code":"source_unavailable","effect":"none"}),
                    );
                }
            }
        };
        if !running {
            let after = match self
                .reader
                .reader
                .get_session(&address, "herder-owner-status-after-result")
                .await
            {
                Ok(session) => session,
                Err(_) => {
                    return CallToolResult::structured_error(
                        json!({"code":"source_unavailable","effect":"none"}),
                    );
                }
            };
            if after.time.updated != session.time.updated {
                let callback_wait_graph = super::super::owner_reads::callback_wait_graph(
                    identity, &self.policy, &self.instance, &canonical.0, &callbacks,
                );
                return CallToolResult::structured(json!({
                    "session_ref": canonical.0,
                    "callbacks": callbacks,
                    "callback_wait_graph": callback_wait_graph,
                    "status": "running",
                    "complete": false,
                    "source": {"kind":"native-session-resource","bounded":true,"changedDuringRead":true}
                }));
            }
        }
        let assistant = recent
            .as_ref()
            .and_then(|messages| messages.assistant.as_ref());
        let (provider, model) = session
            .model
            .as_deref()
            .and_then(|model| model.split_once('/'))
            .unwrap_or(("", ""));
        let interface_quota =
            herder::application::interface_quota::snapshot(provider, model, None, None).await;
        let callback_wait_graph = super::super::owner_reads::callback_wait_graph(
            identity, &self.policy, &self.instance, &canonical.0, &callbacks,
        );
        CallToolResult::structured(json!({
            "session_ref": canonical.0,
            "instance_ref": self.instance.instance_id,
            "callbacks": callbacks,
            "callback_wait_graph": callback_wait_graph,
            "status": status,
            "native_session_id": address.native_session_id,
            "lastActivityAt": session.time.updated as i64,
            "finishedAt": assistant.and_then(|message| message.time.clone()),
            "assistant": assistant.map(|message| message.text.clone()),
            "failure": if status == "failed" { session.outcome.clone() } else { None },
            "model": session.model,
            "interfaceQuota": interface_quota,
            "complete": !running,
            "source": {"kind":"native-session-resource","bounded":true,"messageReads":if running {0}else{2}}
        }))
    }

    pub(super) async fn export(
        &self,
        identity: &ConnectionIdentity,
        session_ref: &str,
        format: &catalog::ExportFormat,
        options: &catalog::ExportOptions,
    ) -> Result<serde_json::Value, &'static str> {
        use serde_json::json;
        super::super::transcript_archive::validate(options)?;
        if options
            .host_id
            .as_deref()
            .is_some_and(|h| h != self.instance.node.0)
        {
            return Err("owner_profile_mismatch");
        }
        let (canonical, address, _) = super::super::owner_reads::authorize_reference(
            identity,
            &self.policy,
            &self.instance,
            session_ref,
        )?;
        if *format == catalog::ExportFormat::Common {
            return Err("unsupported_format");
        }
        let index_revision =
            super::super::owner_reads::observation_revision(identity, &self.policy, &canonical)
                .ok();
        let reader = OpenCodeSessionReader::new(self.interrupt.control.connection().clone());
        let (bytes, session) = reader
            .raw_transcript(&address)
            .await
            .map_err(|_| "native_transcript_unavailable")?;
        let status = if session.needs_permission == Some(true) {
            "needs_input"
        } else if session.time.archived.is_some() {
            "stopped"
        } else {
            match session.time.is_busy() {
                Some(true) => "running",
                Some(false) => "idle",
                None => "unknown",
            }
        };
        let raw = json!({"lineage":super::super::owner_reads::export_lineage(identity,&self.policy,&canonical)?,"source":{"kind":"native-api","location":format!("/api/session/{}/message",address.native_session_id),"format":"json-pages"},"finishedAt":session.time.archived.map(|t|t as i64),"lastActivityAt":session.time.updated as i64,"timestampCoverage":"partial","complete":true});
        let mut projection = super::super::transcript_archive::Archive {
            workspace: &self.workspace,
            harness: "opencode",
            host: &self.instance.node.0,
            id: &address.native_session_id,
            session_ref: &canonical.0,
        }
        .save(&bytes, &raw, status, options)?;
        if !options.observation_only
            && let Some(expected) = &index_revision
        {
            super::super::owner_reads::observe_transcript_at(
                identity,
                &self.policy,
                &canonical,
                &bytes,
                true,
                expected,
            );
        }
        if options.observation_only {
            let (provider, model) = session
                .model
                .as_deref()
                .and_then(|m| m.split_once('/'))
                .unwrap_or(("", ""));
            projection["model"] = json!(model);
            projection["interfaceQuota"] =
                herder::application::interface_quota::snapshot(provider, model, None, None).await;
        }
        Ok(projection)
    }
}
