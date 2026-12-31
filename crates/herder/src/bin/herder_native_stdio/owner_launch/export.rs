use super::*;

impl OwnerApp {
    pub(super) async fn export_call(
        &self,
        identity: &ConnectionIdentity,
        request: &catalog::Request,
    ) -> Option<rmcp::model::CallToolResult> {
        if let catalog::Request::Export(catalog::Export::Export {
            session_ref,
            format,
            options,
        }) = request
        {
            use rmcp::model::CallToolResult;
            use serde_json::json;
            let exported = (|| {
                super::super::transcript_archive::validate(options)?;
                if options
                    .host_id
                    .as_deref()
                    .is_some_and(|host| host != self.instance.node.0)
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
                let index_revision = super::super::owner_reads::observation_revision(
                    identity,
                    &self.policy,
                    &canonical,
                )
                .ok();
                let thread = self
                    .interrupt
                    .create
                    .native_control()
                    .read_snapshot_thread(&address)
                    .map_err(|_| "owner_read_unavailable")?;
                let path =
                    std::path::Path::new(thread["path"].as_str().ok_or("rollout_unavailable")?);
                let bytes = super::super::transcript_archive::rollout(
                    &self.code_home,
                    path,
                    &address.native_session_id,
                )
                .map_err(|_| "rollout_unavailable")?;
                let status = match thread["status"]["type"].as_str() {
                    Some("active")
                        if thread["status"]["activeFlags"].as_array().is_some_and(
                            |flags| {
                                flags.iter().any(|v| {
                                    v == "waitingOnApproval" || v == "waitingOnUserInput"
                                })
                            },
                        ) =>
                    {
                        "needs_input"
                    }
                    Some("active") => "running",
                    Some("idle") => "idle",
                    Some("systemError") if options.observation_only => "failed",
                    Some("systemError") => "stopped",
                    _ => "unknown",
                };
                let raw = json!({"lineage":super::super::owner_reads::export_lineage(identity,&self.policy,&canonical)?,"source":{"kind":"native-file","location":path,"format":"jsonl"},"complete":true,"timestampCoverage":"native","currentTask":thread["currentTask"],"lastActivityAt":thread["updatedAt"].as_i64().and_then(|s|s.checked_mul(1000))});
                let mut result = super::super::transcript_archive::Archive {
                    workspace: &self.workspace,
                    harness: &self.policy.harness,
                    host: &self.instance.node.0,
                    id: &address.native_session_id,
                    session_ref: &canonical.0,
                }
                .save(&bytes, &raw, status, options)?;
                if !options.observation_only && let Some(expected) = &index_revision {
                    super::super::owner_reads::observe_transcript_at(identity, &self.policy, &canonical, &bytes, true, expected);
                }
                if options.observation_only {
                    result["ownerCwd"] = thread["cwd"].clone();
                }
                Ok(result)
            })();
            return Some(match exported {
                Ok(value) if value.get("code").is_some() => {
                    CallToolResult::structured_error(value)
                }
                Ok(mut value) if options.observation_only => {
                    let saved = value["provider"].as_str().map(str::to_owned);
                    let cwd = value
                        .as_object_mut()
                        .and_then(|v| v.remove("ownerCwd"))
                        .and_then(|v| v.as_str().map(std::path::PathBuf::from))
                        .unwrap_or_else(|| self.workspace.clone());
                    let model = value["model"].as_str().unwrap_or("");
                    let (provider, origin) = self
                        .quota_config
                        .route(saved.clone(), cwd)
                        .await
                        .unwrap_or_else(|| {
                            (
                                saved
                                    .filter(|p| !profiles::BUILTIN_PROVIDERS.contains(&p.as_str()))
                                    .unwrap_or_default(),
                                None,
                            )
                        });
                    value["interfaceQuota"] = herder::application::interface_quota::snapshot(
                        &provider,
                        model,
                        origin,
                        Some(self.code_home.clone()),
                    )
                    .await;
                    CallToolResult::structured(value)
                }
                Ok(value) => CallToolResult::structured(value),
                Err(code) => CallToolResult::structured_error(
                    json!({"code":code,"host":self.instance.node.0}),
                ),
            });
        }
        None
    }
}
