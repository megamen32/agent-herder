use super::AskOptions;
use crate::deepseek_workflow::{
    ExecutionStep, ProtocolError, ToolEffect, ToolLoop, ToolLoopState, ToolSpec,
};
use serde_json::Value;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum SavedStage {
    Reconcile,
    Executing,
    Ready,
    AwaitAnswer,
}

pub(super) fn saved_stage(value: &Value) -> SavedStage {
    match value.as_str().unwrap_or("ready") {
        "reconcile" => SavedStage::Reconcile,
        "executing" => SavedStage::Executing,
        "ready" => SavedStage::Ready,
        _ => SavedStage::AwaitAnswer,
    }
}

pub(super) fn saved_tool_loop_state(value: &Value) -> ToolLoopState {
    serde_json::from_value(value.clone()).unwrap_or_default()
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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum AnswerPoll {
    Wait,
    Timeout,
}

pub(super) fn answer_poll(now_ms: u64, sent_at_ms: u64, timeout_ms: u64) -> AnswerPoll {
    if now_ms.saturating_sub(sent_at_ms) <= timeout_ms {
        AnswerPoll::Wait
    } else {
        AnswerPoll::Timeout
    }
}

pub(super) fn is_schema_correction(error: &ProtocolError) -> bool {
    matches!(
        error,
        ProtocolError::InvalidJson
            | ProtocolError::InvalidEnvelope
            | ProtocolError::InvalidFinal
            | ProtocolError::InvalidArguments(_)
    )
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
    fn saved_stage_table() {
        for (value, expected) in [
            (serde_json::json!("reconcile"), SavedStage::Reconcile),
            (serde_json::json!("executing"), SavedStage::Executing),
            (serde_json::json!("ready"), SavedStage::Ready),
            (serde_json::json!("awaiting"), SavedStage::AwaitAnswer),
            (serde_json::json!("unknown"), SavedStage::AwaitAnswer),
            (serde_json::Value::Null, SavedStage::Ready),
            (serde_json::json!(42), SavedStage::Ready),
        ] {
            assert_eq!(saved_stage(&value), expected, "{value}");
        }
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
    fn answer_poll_table() {
        for (now, sent, timeout, expected) in [
            (100, 100, 0, AnswerPoll::Wait),
            (101, 100, 1, AnswerPoll::Wait),
            (102, 100, 1, AnswerPoll::Timeout),
            (99, 100, 0, AnswerPoll::Wait),
            (u64::MAX, 0, u64::MAX, AnswerPoll::Wait),
            (u64::MAX, 1, 0, AnswerPoll::Timeout),
        ] {
            assert_eq!(
                answer_poll(now, sent, timeout),
                expected,
                "now={now} sent={sent} timeout={timeout}"
            );
        }
    }

    #[test]
    fn schema_correction_classification_table() {
        for (error, expected) in [
            (ProtocolError::InvalidJson, true),
            (ProtocolError::InvalidEnvelope, true),
            (ProtocolError::InvalidFinal, true),
            (ProtocolError::InvalidArguments("bad".into()), true),
            (ProtocolError::OutputTooLarge, false),
            (ProtocolError::RoundLimit, false),
            (ProtocolError::ToolCountLimit, false),
            (ProtocolError::DuplicateCallId, false),
            (ProtocolError::ToolRefused("tool".into()), false),
            (
                ProtocolError::MutationNeedsReconciliation("key".into()),
                false,
            ),
        ] {
            assert_eq!(is_schema_correction(&error), expected, "{error:?}");
        }
    }
}
