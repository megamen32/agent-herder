use super::*;

impl ApplicationPort for ProcessAutomationApplication {
    fn call<'a>(
        &'a self,
        identity: &'a ConnectionIdentity,
        request: catalog::Request,
    ) -> ApplicationFuture<'a> {
        Box::pin(async move {
            let result = match request {
                catalog::Request::Automation(catalog::Automation::WaitStatus {
                    native_session_id,
                    node_ref,
                    ..
                }) => self.wait_status(identity, &native_session_id, node_ref.as_deref()),
                catalog::Request::Resource(catalog::Resource::Bind {
                    execution_ref,
                    binding,
                }) => self.bind(identity, &execution_ref, binding),
                catalog::Request::Automation(catalog::Automation::Create {
                    session_ref,
                    rule:
                        catalog::AutomationRule::ProcessCompletion {
                            execution,
                            bindings,
                            wake_message,
                        },
                    request_key,
                }) => {
                    self.create(
                        identity,
                        session_ref,
                        execution,
                        bindings,
                        wake_message,
                        request_key,
                    )
                    .await
                }
                catalog::Request::Automation(catalog::Automation::List {
                    session_ref,
                    cursor,
                }) => {
                    if cursor.is_some() {
                        return Some(error("unsupported_cursor"));
                    }
                    match self.principal(identity).and_then(|p| self.rules(p)) {
                        Err(code) => Err(code),
                        Ok(rules) => {
                            let mut rows = Vec::new();
                            for rule in rules {
                                if session_ref.as_ref().is_some_and(|s| s != &rule.session_ref) {
                                    continue;
                                }
                                if self.authorized_rule(identity, &rule.rule_ref).is_err() {
                                    continue;
                                }
                                match self.snapshot_value(&rule) {
                                    Ok(value) => rows.push(value),
                                    Err(code) => return Some(error(code)),
                                }
                            }
                            let gauges = process_diagnostics::list_gauges(&rows, true);
                            Ok(
                                json!({"rules":rows,"complete":true,"source":"scoped_process_rules","gauges":gauges}),
                            )
                        }
                    }
                }
                catalog::Request::Automation(catalog::Automation::Get { rule_ref })
                    if rule_ref.starts_with("process-rule:") =>
                {
                    self.authorized_rule(identity, &rule_ref)
                        .and_then(|(r, _)| self.snapshot_value(&r))
                }
                catalog::Request::Automation(catalog::Automation::ReconcileProcess {
                    rule_ref,
                }) => match self.authorized_rule(identity, &rule_ref) {
                    Ok((rule, _)) => match self.reconcile_rule(identity, &rule, false).await {
                        Ok(value) => Ok(value),
                        Err(code) => Ok(registered_pending(&rule, code)),
                    },
                    Err(code) => Err(code),
                },
                catalog::Request::Automation(catalog::Automation::Pause { rule_ref, revision })
                    if rule_ref.starts_with("process-rule:") =>
                {
                    self.change_wait(identity, &rule_ref, revision, "paused", None)
                }
                catalog::Request::Automation(catalog::Automation::Delete {
                    rule_ref,
                    revision,
                }) if rule_ref.starts_with("process-rule:") => {
                    self.change_wait(identity, &rule_ref, revision, "cancelled", None)
                }
                catalog::Request::Automation(catalog::Automation::Update {
                    rule_ref,
                    revision,
                    rule:
                        catalog::AutomationRule::ProcessCompletion {
                            execution,
                            bindings,
                            wake_message,
                        },
                }) if rule_ref.starts_with("process-rule:") => {
                    match self.authorized_rule(identity, &rule_ref) {
                        Err(code) => Err(code),
                        Ok((rule, _)) => {
                            if rule.execution != execution || rule.bindings != bindings {
                                Err("execution_spec_immutable")
                            } else {
                                self.change_wait(
                                    identity,
                                    &rule_ref,
                                    revision,
                                    "armed",
                                    Some(wake_message),
                                )
                            }
                        }
                    }
                }
                catalog::Request::Automation(catalog::Automation::CancelExecution {
                    rule_ref,
                    request_key,
                }) => {
                    if request_key.is_empty() || request_key.len() > 4096 {
                        return Some(error("invalid_request"));
                    }
                    match self.authorized_rule(identity, &rule_ref) {
                        Err(code) => Err(code),
                        Ok((rule, _)) => self
                            .store
                            .cancel(&rule.execution_ref)
                            .map_err(|_| "execution_cancel_unavailable")
                            .and_then(|_| self.snapshot_value(&rule)),
                    }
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
impl crate::application::scoped_stop::automation_driver::AutomationTick
    for ProcessAutomationApplication
{
    fn tick<'a>(
        &'a self,
        identity: &'a ConnectionIdentity,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>> {
        Box::pin(self.reconcile_registered(identity))
    }
}
