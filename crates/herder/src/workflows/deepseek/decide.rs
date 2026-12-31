use super::AskOptions;
use crate::deepseek_workflow::{
    ExecutionStep, ModelEnvelope, ProtocolError, ToolCall, ToolEffect, ToolLoop, ToolLoopState,
    ToolSpec,
};
use serde_json::Value;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum StageDecision {
    Fail(String),
    ExecuteSavedPlan,
    SendPrompt,
    ReadAnswer,
}

pub(super) fn stage_decision(value: &Value) -> StageDecision {
    match value.as_str().unwrap_or("ready") {
        "reconcile" => StageDecision::Fail(
            "a DeepSeek mutation has UNKNOWN outcome and requires receipt reconciliation".into(),
        ),
        "executing" => StageDecision::ExecuteSavedPlan,
        "ready" => StageDecision::SendPrompt,
        _ => StageDecision::ReadAnswer,
    }
}

pub(super) fn saved_tool_loop_state(value: &Value) -> ToolLoopState {
    serde_json::from_value(value.clone()).unwrap_or_default()
}

pub(super) fn protocol_error(error: ProtocolError) -> String {
    format!("DeepSeek tool protocol: {error:?}")
}

#[derive(Debug, PartialEq)]
pub(super) enum AcceptedEnvelope {
    Complete(Value),
    ExecuteTools(Vec<ToolCall>),
}

pub(super) fn accepted_envelope(envelope: ModelEnvelope) -> AcceptedEnvelope {
    match envelope {
        ModelEnvelope::Final { output } => AcceptedEnvelope::Complete(output),
        ModelEnvelope::ToolCalls { calls } => AcceptedEnvelope::ExecuteTools(calls),
    }
}

pub(super) fn parse_options(value: &Value) -> Result<AskOptions, String> {
    serde_json::from_value(value.clone())
        .map_err(|error| format!("invalid DeepSeek options: {error}"))
}

pub(super) fn saved_plan(value: &Value) -> Result<Vec<ExecutionStep>, String> {
    serde_json::from_value(value.clone())
        .map_err(|_| "saved DeepSeek tool plan is invalid".to_owned())
}

pub(super) fn ready_prompt(
    state: &ToolLoopState,
    saved_next_prompt: &Value,
    requested_prompt: &Value,
    loop_: &ToolLoop,
    tools: &[ToolSpec],
) -> String {
    if state.rounds == 0 {
        loop_.protocol_prompt(requested_prompt.as_str().unwrap_or_default(), tools)
    } else {
        saved_next_prompt.as_str().unwrap_or_default().to_owned()
    }
}

pub(super) fn tool_validation_error(tools: &[ToolSpec]) -> Option<String> {
    if let Some(tool) = tools.iter().find(|tool| {
        !matches!(
            tool.name.as_str(),
            "herder" | "git" | "mcp" | "deliver" | "callback"
        )
    }) {
        return Some(format!(
            "DeepSeek tool '{}' is not available to workflows",
            tool.name
        ));
    }
    tools
        .iter()
        .find(|tool| {
            matches!(tool.name.as_str(), "herder" | "git") != (tool.effect == ToolEffect::Read)
        })
        .map(|tool| {
            format!(
                "DeepSeek tool '{}' has an unsafe effect declaration",
                tool.name
            )
        })
}

#[derive(Debug)]
pub(super) enum AnswerReadDecision {
    Take(super::WorkflowCompletion),
    CheckTimeout,
    Fail(String),
}

pub(super) fn answer_read_decision(
    result: Result<Option<super::WorkflowCompletion>, String>,
) -> AnswerReadDecision {
    match result {
        Ok(Some(answer)) => AnswerReadDecision::Take(answer),
        Ok(None) => AnswerReadDecision::CheckTimeout,
        Err(error) => AnswerReadDecision::Fail(error),
    }
}

#[derive(Debug, Eq, PartialEq)]
pub(super) enum AnswerTimeoutDecision {
    Wait,
    Fail(String),
}

pub(super) fn answer_timeout_decision(
    now_ms: u64,
    sent_at_ms: u64,
    timeout_ms: u64,
) -> AnswerTimeoutDecision {
    if now_ms.saturating_sub(sent_at_ms) <= timeout_ms {
        AnswerTimeoutDecision::Wait
    } else {
        AnswerTimeoutDecision::Fail("DeepSeek answer timed out".into())
    }
}

#[derive(Debug)]
pub(super) enum ProtocolDecision {
    Retry {
        error: ProtocolError,
        correction: String,
    },
    Fail(String),
}

pub(super) fn protocol_decision(error: ProtocolError) -> ProtocolDecision {
    match error {
        error @ (ProtocolError::InvalidJson
        | ProtocolError::InvalidEnvelope
        | ProtocolError::InvalidFinal
        | ProtocolError::InvalidArguments(_)) => ProtocolDecision::Retry {
            correction: format!(
                "Your previous response was rejected: {error:?}. Reply again with exactly one valid JSON protocol object and no prose."
            ),
            error,
        },
        error => ProtocolDecision::Fail(protocol_error(error)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn tool(name: &str, effect: ToolEffect) -> ToolSpec {
        ToolSpec {
            name: name.into(),
            description: None,
            effect,
            input_schema: serde_json::json!({"type":"object"}),
        }
    }

    #[test]
    fn protocol_error_text_table() {
        for (error, expected) in [
            (
                ProtocolError::InvalidJson,
                "DeepSeek tool protocol: InvalidJson",
            ),
            (
                ProtocolError::InvalidEnvelope,
                "DeepSeek tool protocol: InvalidEnvelope",
            ),
            (
                ProtocolError::OutputTooLarge,
                "DeepSeek tool protocol: OutputTooLarge",
            ),
            (
                ProtocolError::RoundLimit,
                "DeepSeek tool protocol: RoundLimit",
            ),
            (
                ProtocolError::ToolCountLimit,
                "DeepSeek tool protocol: ToolCountLimit",
            ),
            (
                ProtocolError::DuplicateCallId,
                "DeepSeek tool protocol: DuplicateCallId",
            ),
            (
                ProtocolError::ToolRefused("git".into()),
                "DeepSeek tool protocol: ToolRefused(\"git\")",
            ),
            (
                ProtocolError::InvalidArguments("git".into()),
                "DeepSeek tool protocol: InvalidArguments(\"git\")",
            ),
            (
                ProtocolError::InvalidFinal,
                "DeepSeek tool protocol: InvalidFinal",
            ),
            (
                ProtocolError::MutationNeedsReconciliation("key".into()),
                "DeepSeek tool protocol: MutationNeedsReconciliation(\"key\")",
            ),
        ] {
            assert_eq!(protocol_error(error), expected);
        }
    }

    #[test]
    fn accepted_envelope_table() {
        for (envelope, expected) in [
            (
                ModelEnvelope::Final {
                    output: serde_json::json!({"done":true}),
                },
                AcceptedEnvelope::Complete(serde_json::json!({"done":true})),
            ),
            (
                ModelEnvelope::ToolCalls {
                    calls: vec![ToolCall {
                        id: "call-1".into(),
                        tool: "git".into(),
                        arguments: serde_json::json!({"op":"status"}),
                    }],
                },
                AcceptedEnvelope::ExecuteTools(vec![ToolCall {
                    id: "call-1".into(),
                    tool: "git".into(),
                    arguments: serde_json::json!({"op":"status"}),
                }]),
            ),
            (
                ModelEnvelope::ToolCalls { calls: vec![] },
                AcceptedEnvelope::ExecuteTools(vec![]),
            ),
        ] {
            assert_eq!(accepted_envelope(envelope), expected);
        }
    }

    #[test]
    fn parse_options_table() {
        for value in [
            serde_json::json!({"tools":[]}),
            serde_json::json!({"tools":[],"timeoutMs":0}),
        ] {
            assert!(parse_options(&value).is_ok(), "{value}");
        }
        for value in [
            serde_json::Value::Null,
            serde_json::json!({"tools":"not an array"}),
            serde_json::json!({"unknown":true}),
        ] {
            assert!(
                parse_options(&value)
                    .unwrap_err()
                    .starts_with("invalid DeepSeek options:"),
                "{value}"
            );
        }
    }

    #[test]
    fn saved_plan_table() {
        for (value, valid) in [
            (serde_json::json!([]), true),
            (serde_json::json!([{"kind":"read_batch","calls":[]}]), true),
            (
                serde_json::json!([{"kind":"mutation","call":{"id":"a","tool":"git","arguments":{}},"request_key":"r"}]),
                true,
            ),
            (serde_json::json!([{"kind":"unknown"}]), false),
            (serde_json::json!({"not":"a plan"}), false),
            (serde_json::Value::Null, false),
        ] {
            assert_eq!(saved_plan(&value).is_ok(), valid, "{value}");
            if !valid {
                assert_eq!(
                    saved_plan(&value).unwrap_err(),
                    "saved DeepSeek tool plan is invalid"
                );
            }
        }
    }

    #[test]
    fn ready_prompt_table() {
        let loop_ = ToolLoop::new(
            &[],
            None,
            crate::deepseek_workflow::ToolLoopLimits::default(),
        )
        .unwrap();
        let tools = [];
        for (rounds, requested, next, expected) in [
            (
                0,
                serde_json::json!("initial"),
                serde_json::json!("saved"),
                "initial",
            ),
            (0, serde_json::Value::Null, serde_json::json!("saved"), ""),
            (
                1,
                serde_json::json!("ignored"),
                serde_json::json!("continuation"),
                "continuation",
            ),
            (1, serde_json::json!("ignored"), serde_json::Value::Null, ""),
        ] {
            let state = ToolLoopState {
                rounds,
                ..Default::default()
            };
            let prompt = ready_prompt(&state, &next, &requested, &loop_, &tools);
            if rounds == 0 {
                assert!(prompt.contains(expected), "prompt={prompt:?}");
            } else {
                assert_eq!(prompt, expected, "rounds={rounds}");
            }
        }
    }

    #[test]
    fn stage_decision_table() {
        for (value, expected) in [
            (
                serde_json::json!("reconcile"),
                StageDecision::Fail(
                    "a DeepSeek mutation has UNKNOWN outcome and requires receipt reconciliation"
                        .into(),
                ),
            ),
            (
                serde_json::json!("executing"),
                StageDecision::ExecuteSavedPlan,
            ),
            (serde_json::json!("ready"), StageDecision::SendPrompt),
            (serde_json::json!("awaiting"), StageDecision::ReadAnswer),
            (serde_json::json!("unknown"), StageDecision::ReadAnswer),
            (serde_json::Value::Null, StageDecision::SendPrompt),
            (serde_json::json!(42), StageDecision::SendPrompt),
        ] {
            assert_eq!(stage_decision(&value), expected, "{value}");
        }
        assert_eq!(
            stage_decision(&serde_json::json!("reconcile")),
            StageDecision::Fail(
                "a DeepSeek mutation has UNKNOWN outcome and requires receipt reconciliation"
                    .into()
            )
        );
    }

    #[test]
    fn malformed_saved_state_defaults_table() {
        for value in [
            serde_json::Value::Null,
            serde_json::json!("not an object"),
            serde_json::json!({"rounds":"invalid"}),
        ] {
            assert_eq!(
                saved_tool_loop_state(&value),
                ToolLoopState::default(),
                "{value}"
            );
        }
    }

    #[test]
    fn tool_validation_error_table() {
        let cases = [
            (vec![], None),
            (vec![tool("mcp", ToolEffect::Write)], None),
            (vec![tool("herder", ToolEffect::Read)], None),
            (vec![tool("git", ToolEffect::Read)], None),
            (vec![tool("callback", ToolEffect::Write)], None),
            (
                vec![tool("unknown", ToolEffect::Read)],
                Some("DeepSeek tool 'unknown' is not available to workflows".into()),
            ),
            (
                vec![tool("herder", ToolEffect::Write)],
                Some("DeepSeek tool 'herder' has an unsafe effect declaration".into()),
            ),
            (
                vec![tool("git", ToolEffect::Write)],
                Some("DeepSeek tool 'git' has an unsafe effect declaration".into()),
            ),
            (
                vec![tool("mcp", ToolEffect::Read)],
                Some("DeepSeek tool 'mcp' has an unsafe effect declaration".into()),
            ),
            (
                vec![
                    tool("herder", ToolEffect::Write),
                    tool("unknown", ToolEffect::Read),
                ],
                Some("DeepSeek tool 'unknown' is not available to workflows".into()),
            ),
        ];
        for (tools, expected) in cases {
            assert_eq!(tool_validation_error(&tools), expected);
        }
    }

    #[test]
    fn answer_read_decision_table() {
        let answer = super::super::WorkflowCompletion {
            message_id: "answer-1".into(),
            text: "done".into(),
        };
        for (result, expected) in [
            (Ok(Some(answer.clone())), "take"),
            (Ok(None), "timeout_check"),
            (Err("reader unavailable".into()), "fail"),
        ] {
            match (answer_read_decision(result), expected) {
                (AnswerReadDecision::Take(actual), "take") => assert_eq!(actual, answer),
                (AnswerReadDecision::CheckTimeout, "timeout_check") => {}
                (AnswerReadDecision::Fail(error), "fail") => {
                    assert_eq!(error, "reader unavailable");
                }
                (actual, expected) => {
                    panic!("unexpected answer read decision {expected}: {actual:?}")
                }
            }
        }
    }

    #[test]
    fn answer_timeout_decision_table() {
        for (now, sent, timeout, expected) in [
            (100, 100, 0, AnswerTimeoutDecision::Wait),
            (101, 100, 1, AnswerTimeoutDecision::Wait),
            (
                102,
                100,
                1,
                AnswerTimeoutDecision::Fail("DeepSeek answer timed out".into()),
            ),
            (99, 100, 0, AnswerTimeoutDecision::Wait),
            (u64::MAX, 0, u64::MAX, AnswerTimeoutDecision::Wait),
            (
                u64::MAX,
                1,
                0,
                AnswerTimeoutDecision::Fail("DeepSeek answer timed out".into()),
            ),
        ] {
            assert_eq!(
                answer_timeout_decision(now, sent, timeout),
                expected,
                "now={now} sent={sent} timeout={timeout}"
            );
        }
    }

    #[test]
    fn protocol_decision_table() {
        for (error, expected) in [
            (ProtocolError::InvalidJson, "retry"),
            (ProtocolError::InvalidEnvelope, "retry"),
            (ProtocolError::InvalidFinal, "retry"),
            (ProtocolError::InvalidArguments("bad".into()), "retry"),
            (ProtocolError::OutputTooLarge, "fail"),
            (ProtocolError::RoundLimit, "fail"),
            (ProtocolError::ToolCountLimit, "fail"),
            (ProtocolError::DuplicateCallId, "fail"),
            (ProtocolError::ToolRefused("tool".into()), "fail"),
            (
                ProtocolError::MutationNeedsReconciliation("key".into()),
                "fail",
            ),
        ] {
            let decision = protocol_decision(error);
            match (decision, expected) {
                (ProtocolDecision::Retry { .. }, "retry") => {}
                (ProtocolDecision::Fail(message), "fail") => {
                    assert!(message.starts_with("DeepSeek tool protocol:"));
                }
                (actual, expected) => panic!("unexpected protocol decision {expected}: {actual:?}"),
            }
        }
        assert!(matches!(
            protocol_decision(ProtocolError::OutputTooLarge),
            ProtocolDecision::Fail(message) if message == "DeepSeek tool protocol: OutputTooLarge"
        ));
        assert!(matches!(
            protocol_decision(ProtocolError::InvalidJson),
            ProtocolDecision::Retry { correction, .. }
                if correction == "Your previous response was rejected: InvalidJson. Reply again with exactly one valid JSON protocol object and no prose."
        ));
    }
}
