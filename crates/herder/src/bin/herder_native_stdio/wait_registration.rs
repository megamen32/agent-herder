use herder::mcp::catalog;
use sha2::{Digest, Sha256};
pub(crate) fn wait_registration_automation(
    session_ref: &str,
    request_key: &str,
    kind: &catalog::WaitKind,
    wake_message: &str,
) -> catalog::Request {
    let rule = match kind {
        catalog::WaitKind::Scheduled { trigger, binding } => catalog::AutomationRule::Timer {
            trigger: trigger.clone(),
            binding: binding.clone(),
            wake_message: wake_message.to_owned(),
        },
        catalog::WaitKind::Sessions {
            dependencies,
            binding,
        } => catalog::AutomationRule::SessionCompletion {
            dependencies: dependencies.clone(),
            binding: binding.clone(),
            wake_message: wake_message.to_owned(),
        },
        catalog::WaitKind::Process { execution } => catalog::AutomationRule::ProcessCompletion {
            execution: execution.clone(),
            bindings: Vec::new(),
            wake_message: wake_message.to_owned(),
        },
        catalog::WaitKind::Session { session_ref } => catalog::AutomationRule::SessionCompletion {
            binding: None,
            dependencies: vec![session_ref.clone()],
            wake_message: wake_message.to_owned(),
        },
        catalog::WaitKind::Timer { delay_ms } => catalog::AutomationRule::Timer {
            binding: None,
            trigger: catalog::TimerTrigger::Delay {
                delay_ms: *delay_ms,
            },
            wake_message: wake_message.to_owned(),
        },
        catalog::WaitKind::Slot { at_ms, grace_ms } => catalog::AutomationRule::Timer {
            binding: None,
            trigger: catalog::TimerTrigger::Slot {
                at_ms: *at_ms,
                grace_ms: *grace_ms,
            },
            wake_message: wake_message.to_owned(),
        },
        catalog::WaitKind::Cron {
            expression,
            timezone,
        } => catalog::AutomationRule::CronSchedule {
            expression: expression.clone(),
            timezone: timezone.clone(),
            wake_message: wake_message.to_owned(),
        },
        catalog::WaitKind::File { path } => catalog::AutomationRule::FileObservation {
            path: path.clone(),
            wake_message: wake_message.to_owned(),
        },
        catalog::WaitKind::Url { url } => catalog::AutomationRule::UrlObservation {
            url: url.clone(),
            wake_message: wake_message.to_owned(),
        },
        catalog::WaitKind::WorkflowRun { run_id } => {
            catalog::AutomationRule::WorkflowRunCompletion {
                run_id: run_id.clone(),
                wake_message: wake_message.to_owned(),
            }
        }
        catalog::WaitKind::Webhook { source, event } => catalog::AutomationRule::WebhookEvent {
            source: source.clone(),
            event: event.clone(),
            token: Sha256::digest(
                serde_json::to_vec(&("wait-webhook-v1", session_ref, request_key))
                    .unwrap_or_default(),
            )
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect(),
            wake_message: wake_message.to_owned(),
        },
    };
    catalog::Request::Automation(catalog::Automation::Create {
        session_ref: session_ref.to_owned(),
        request_key: request_key.to_owned(),
        rule,
    })
}

#[cfg(test)]
mod wait_registration_tests {
    use super::wait_registration_automation;
    use herder::mcp::catalog;

    #[test]
    fn maps_every_wait_kind_to_canonical_automation() {
        let cases = [
            (
                catalog::WaitKind::Process {
                    execution: catalog::ProcessExecution::Start {
                        scratch: None,
                        argv: vec!["true".into()],
                        cwd: "/tmp".into(),
                        deadline_unix_ms: None,
                        stop_grace_ms: None,
                    },
                },
                "process_completion",
            ),
            (
                catalog::WaitKind::Session {
                    session_ref: "dependency".into(),
                },
                "session_completion",
            ),
            (catalog::WaitKind::Timer { delay_ms: 10 }, "timer"),
            (
                catalog::WaitKind::Slot {
                    at_ms: 10,
                    grace_ms: Some(60_000),
                },
                "timer",
            ),
            (
                catalog::WaitKind::Cron {
                    expression: "* * * * *".into(),
                    timezone: "UTC".into(),
                },
                "cron_schedule",
            ),
            (
                catalog::WaitKind::File {
                    path: "/tmp/file".into(),
                },
                "file_observation",
            ),
            (
                catalog::WaitKind::Url {
                    url: "https://example.com".into(),
                },
                "url_observation",
            ),
            (
                catalog::WaitKind::WorkflowRun {
                    run_id: "run".into(),
                },
                "workflow_run_completion",
            ),
            (
                catalog::WaitKind::Webhook {
                    source: "source".into(),
                    event: Some("event".into()),
                },
                "webhook_event",
            ),
        ];

        for (kind, expected) in cases {
            let request = wait_registration_automation("session", "request", &kind, "wake");
            let catalog::Request::Automation(catalog::Automation::Create { rule, .. }) = request
            else {
                panic!("wait registration did not become automation");
            };
            assert_eq!(serde_json::to_value(&rule).unwrap()["kind"], expected);
        }

        let first = wait_registration_automation(
            "session",
            "request",
            &catalog::WaitKind::Webhook {
                source: "source".into(),
                event: None,
            },
            "wake",
        );
        let second = wait_registration_automation(
            "session",
            "request",
            &catalog::WaitKind::Webhook {
                source: "source".into(),
                event: None,
            },
            "wake",
        );
        assert_eq!(first, second);
        let catalog::Request::Automation(catalog::Automation::Create {
            rule: catalog::AutomationRule::WebhookEvent { token, .. },
            ..
        }) = first
        else {
            panic!("webhook registration did not become webhook automation");
        };
        assert_eq!(token.len(), 64);
        assert!(token.bytes().all(|byte| byte.is_ascii_hexdigit()));
    }
}
