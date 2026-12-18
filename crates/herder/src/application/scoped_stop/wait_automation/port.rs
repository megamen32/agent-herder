use super::*;

pub(super) fn cloud_failure_phase(
    error: &crate::application::completion::ParentSinkError,
) -> &'static str {
    if error.code == "cloud_sender_unreachable" {
        "armed"
    } else {
        "delivery_unknown"
    }
}

impl ApplicationPort for WaitAutomationApplication {
    fn call<'a>(
        &'a self,
        identity: &'a ConnectionIdentity,
        request: catalog::Request,
    ) -> ApplicationFuture<'a> {
        Box::pin(async move {
            let result = match request {
                catalog::Request::Session(catalog::Session::Resolve {
                    harness,
                    native_session_id,
                    node_ref,
                }) => self.registry.resolve_native(
                    identity,
                    &harness,
                    &native_session_id,
                    node_ref.as_deref(),
                ),
                catalog::Request::Automation(catalog::Automation::WaitStatus {
                    harness,
                    native_session_id,
                    node_ref,
                }) => {
                    if harness != self.source.harness() {
                        Err("owner_profile_mismatch")
                    } else {
                        self.wait_status(identity, &native_session_id, node_ref.as_deref())
                    }
                }
                catalog::Request::Automation(catalog::Automation::Create {
                    session_ref,
                    rule,
                    request_key,
                }) if matches!(
                    rule,
                    catalog::AutomationRule::Timer { .. }
                        | catalog::AutomationRule::SessionCompletion { .. }
                        | catalog::AutomationRule::FileObservation { .. }
                        | catalog::AutomationRule::UrlObservation { .. }
                        | catalog::AutomationRule::WorkflowRunCompletion { .. }
                        | catalog::AutomationRule::CronSchedule { .. }
                        | catalog::AutomationRule::WebhookEvent { .. }
                ) =>
                {
                    self.create(identity, session_ref, rule, request_key).await
                }
                catalog::Request::Automation(catalog::Automation::List {
                    session_ref,
                    cursor,
                }) => {
                    if cursor.is_some() {
                        return Some(error("unsupported_cursor"));
                    }
                    match self.principal(identity).and_then(|p| self.rules(p)) {
                        Err(e) => Err(e),
                        Ok(rules) => {
                            let mut rows = Vec::new();
                            for rule in rules {
                                if session_ref.as_ref().is_some_and(|s| s != &rule.session_ref) {
                                    continue;
                                }
                                match self.authorized_rule(identity, &rule.rule_ref, false) {
                                    Ok(_) => {}
                                    Err("session_grant_required" | "unauthorized") => continue,
                                    Err(code) => return Some(error(code)),
                                }
                                match self.snapshot(&rule) {
                                    Ok(v) => rows.push(v),
                                    Err(code) => return Some(error(code)),
                                }
                            }
                            Ok(
                                json!({"rules":rows,"complete":true,"source":"scoped_canonical_waits"}),
                            )
                        }
                    }
                }
                catalog::Request::Automation(catalog::Automation::Get { rule_ref })
                    if rule_ref.starts_with("wait-rule:") =>
                {
                    self.authorized_rule(identity, &rule_ref, false)
                        .and_then(|(r, _)| self.snapshot(&r))
                }
                catalog::Request::Automation(catalog::Automation::Pause { rule_ref, revision })
                    if rule_ref.starts_with("wait-rule:") =>
                {
                    self.change(identity, &rule_ref, revision, "paused")
                }
                catalog::Request::Automation(catalog::Automation::Delete {
                    rule_ref,
                    revision,
                }) if rule_ref.starts_with("wait-rule:") => {
                    self.change(identity, &rule_ref, revision, "cancelled")
                }
                catalog::Request::Automation(catalog::Automation::Update {
                    rule_ref,
                    revision,
                    rule,
                }) if rule_ref.starts_with("wait-rule:") => {
                    self.update(identity, &rule_ref, revision, rule)
                }
                _ => return None,
            };
            Some(match result {
                Ok(v) => CallToolResult::structured(v),
                Err(code) => error(code),
            })
        })
    }
}
