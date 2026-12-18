//! Prompt-driven tool protocol for chat surfaces that cannot call tools natively.
//!
//! Browser adapters only carry messages. Herder validates every model request,
//! plans safe read batches, and persists mutation receipts before effects run.

use jsonschema::Validator;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

const DEFAULT_MAX_ROUNDS: u16 = 8;
const DEFAULT_MAX_TOOL_CALLS: u16 = 32;
const DEFAULT_MAX_OUTPUT_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolEffect {
    Read,
    Write,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ToolSpec {
    pub name: String,
    pub description: Option<String>,
    pub effect: ToolEffect,
    pub input_schema: Value,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ToolCall {
    pub id: String,
    pub tool: String,
    pub arguments: Value,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ModelEnvelope {
    ToolCalls { calls: Vec<ToolCall> },
    Final { output: Value },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ExecutionStep {
    ReadBatch { calls: Vec<ToolCall> },
    Mutation { call: ToolCall, request_key: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MutationOutcome {
    Pending,
    Started,
    Accepted,
    Unknown,
    Rejected,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ToolLoopState {
    pub rounds: u16,
    pub tool_calls: u16,
    /// A stable request key is written before a mutation. Accepted and unknown
    /// entries are reconciliation work and are never automatically re-executed.
    pub mutations: BTreeMap<String, MutationOutcome>,
}

#[derive(Clone, Debug)]
pub struct ToolLoopLimits {
    pub max_rounds: u16,
    pub max_tool_calls: u16,
    pub max_output_bytes: usize,
}

impl Default for ToolLoopLimits {
    fn default() -> Self {
        Self {
            max_rounds: DEFAULT_MAX_ROUNDS,
            max_tool_calls: DEFAULT_MAX_TOOL_CALLS,
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum ProtocolError {
    OutputTooLarge,
    InvalidJson,
    InvalidEnvelope,
    RoundLimit,
    ToolCountLimit,
    DuplicateCallId,
    ToolRefused(String),
    InvalidArguments(String),
    InvalidFinal,
    MutationNeedsReconciliation(String),
}

pub struct ToolLoop {
    tools: BTreeMap<String, (ToolEffect, Validator)>,
    final_schema: Option<Validator>,
    final_schema_source: Option<Value>,
    limits: ToolLoopLimits,
}

impl ToolLoop {
    pub fn new(
        specs: &[ToolSpec],
        final_schema: Option<&Value>,
        limits: ToolLoopLimits,
    ) -> Result<Self, ProtocolError> {
        if limits.max_rounds == 0 || limits.max_tool_calls == 0 || limits.max_output_bytes == 0 {
            return Err(ProtocolError::InvalidEnvelope);
        }
        let mut tools = BTreeMap::new();
        for spec in specs {
            if !valid_name(&spec.name) || tools.contains_key(&spec.name) {
                return Err(ProtocolError::InvalidEnvelope);
            }
            let validator = jsonschema::validator_for(&spec.input_schema)
                .map_err(|_| ProtocolError::InvalidEnvelope)?;
            tools.insert(spec.name.clone(), (spec.effect.clone(), validator));
        }
        let final_schema_source = final_schema.cloned();
        let final_schema = final_schema
            .map(jsonschema::validator_for)
            .transpose()
            .map_err(|_| ProtocolError::InvalidEnvelope)?;
        Ok(Self {
            tools,
            final_schema,
            final_schema_source,
            limits,
        })
    }

    pub fn protocol_prompt(&self, task: &str, specs: &[ToolSpec]) -> String {
        format!(
            "{task}\n\nYou are in Herder Code Mode. You cannot execute tools yourself.\n\
Reply with exactly one JSON object and no prose (one outer ```json fence is allowed).\n\
Request tools as {{\"type\":\"tool_calls\",\"calls\":[{{\"id\":\"unique\",\"tool\":\"name\",\"arguments\":{{}}}}]}}.\n\
Finish as {{\"type\":\"final\",\"output\":<answer>}}.\n\
Batch as many independent reads as safely possible. Mutations are serialized; do not put dependent work after a mutation in the same batch.\n\
Available tools: {}\nFinal output schema: {}",
            serde_json::to_string(specs).unwrap_or_else(|_| "[]".into()),
            self.final_schema_source
                .as_ref()
                .map(|schema| schema.to_string())
                .unwrap_or_else(|| "null".into())
        )
    }

    pub fn accept(
        &self,
        state: &mut ToolLoopState,
        text: &str,
        request_prefix: &str,
    ) -> Result<ModelEnvelope, ProtocolError> {
        if text.len() > self.limits.max_output_bytes {
            return Err(ProtocolError::OutputTooLarge);
        }
        if state.rounds >= self.limits.max_rounds {
            return Err(ProtocolError::RoundLimit);
        }
        state.rounds += 1;
        let source = unfence(text)?;
        let envelope: ModelEnvelope =
            serde_json::from_str(source).map_err(|_| ProtocolError::InvalidEnvelope)?;
        match &envelope {
            ModelEnvelope::Final { output } => {
                if self
                    .final_schema
                    .as_ref()
                    .is_some_and(|schema| !schema.is_valid(output))
                {
                    return Err(ProtocolError::InvalidFinal);
                }
            }
            ModelEnvelope::ToolCalls { calls } => {
                let remaining =
                    usize::from(self.limits.max_tool_calls.saturating_sub(state.tool_calls));
                if calls.is_empty() || calls.len() > remaining {
                    return Err(ProtocolError::ToolCountLimit);
                }
                let mut ids = BTreeSet::new();
                for call in calls {
                    if !valid_name(&call.id) || !ids.insert(&call.id) {
                        return Err(ProtocolError::DuplicateCallId);
                    }
                    let Some((effect, schema)) = self.tools.get(&call.tool) else {
                        return Err(ProtocolError::ToolRefused(call.tool.clone()));
                    };
                    if !schema.is_valid(&call.arguments) {
                        return Err(ProtocolError::InvalidArguments(call.tool.clone()));
                    }
                    if *effect == ToolEffect::Write {
                        let key = format!("{request_prefix}:r{}:{}", state.rounds, call.id);
                        if state.mutations.get(&key).is_some_and(|outcome| {
                            matches!(
                                outcome,
                                MutationOutcome::Accepted
                                    | MutationOutcome::Started
                                    | MutationOutcome::Unknown
                                    | MutationOutcome::Pending
                            )
                        }) {
                            return Err(ProtocolError::MutationNeedsReconciliation(key));
                        }
                    }
                }
                state.tool_calls +=
                    u16::try_from(calls.len()).map_err(|_| ProtocolError::ToolCountLimit)?;
            }
        }
        Ok(envelope)
    }

    pub fn plan(
        &self,
        state: &mut ToolLoopState,
        calls: Vec<ToolCall>,
        request_prefix: &str,
    ) -> Vec<ExecutionStep> {
        let mut steps = Vec::new();
        let mut reads = Vec::new();
        for call in calls {
            let effect = &self.tools[&call.tool].0;
            match effect {
                ToolEffect::Read => reads.push(call),
                ToolEffect::Write => {
                    if !reads.is_empty() {
                        steps.push(ExecutionStep::ReadBatch {
                            calls: std::mem::take(&mut reads),
                        });
                    }
                    let request_key = format!("{request_prefix}:r{}:{}", state.rounds, call.id);
                    state
                        .mutations
                        .insert(request_key.clone(), MutationOutcome::Pending);
                    steps.push(ExecutionStep::Mutation { call, request_key });
                }
            }
        }
        if !reads.is_empty() {
            steps.push(ExecutionStep::ReadBatch { calls: reads });
        }
        steps
    }
}

fn valid_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 120
        && value.bytes().enumerate().all(|(index, byte)| {
            byte.is_ascii_alphanumeric() || (index > 0 && matches!(byte, b'_' | b'-' | b'.'))
        })
}

fn unfence(text: &str) -> Result<&str, ProtocolError> {
    let trimmed = text.trim();
    let trimmed = trimmed
        .strip_prefix("json\nCopy\nDownload\n")
        .unwrap_or(trimmed)
        .trim();
    if !trimmed.starts_with("```") {
        return (!trimmed.contains("```"))
            .then_some(trimmed)
            .ok_or(ProtocolError::InvalidJson);
    }
    let body = trimmed
        .strip_prefix("```json\n")
        .or_else(|| trimmed.strip_prefix("```\n"))
        .ok_or(ProtocolError::InvalidJson)?;
    body.strip_suffix("\n```")
        .filter(|value| !value.contains("```"))
        .ok_or(ProtocolError::InvalidJson)
}

#[cfg(test)]
mod tests {
    #[test]
    fn accepts_deepseek_code_block_ui_wrapper() {
        let loop_ = super::ToolLoop::new(&[], None, super::ToolLoopLimits::default()).unwrap();
        let result = loop_.accept(
            &mut super::ToolLoopState::default(),
            "json\nCopy\nDownload\n{\"type\":\"final\",\"output\":{\"done\":true}}",
            "qa",
        );
        assert!(matches!(result, Ok(super::ModelEnvelope::Final { .. })));
    }
    use super::*;
    use serde_json::json;

    fn loop_with_tools() -> ToolLoop {
        ToolLoop::new(&[
            ToolSpec { name: "read.a".into(), description: None, effect: ToolEffect::Read, input_schema: json!({"type":"object","additionalProperties":false}) },
            ToolSpec { name: "read.b".into(), description: None, effect: ToolEffect::Read, input_schema: json!({"type":"object","additionalProperties":false}) },
            ToolSpec { name: "write".into(), description: None, effect: ToolEffect::Write, input_schema: json!({"type":"object","required":["value"],"additionalProperties":false,"properties":{"value":{"type":"string"}}}) },
        ], Some(&json!({"type":"object","required":["done"],"additionalProperties":false,"properties":{"done":{"type":"boolean"}}})), ToolLoopLimits::default()).unwrap()
    }

    #[test]
    fn fenced_output_is_strictly_validated() {
        let loop_ = loop_with_tools();
        let prompt = loop_.protocol_prompt("task", &[]);
        assert!(prompt.contains("Final output schema: {") && prompt.contains("\"done\""));
        let mut state = ToolLoopState::default();
        assert!(matches!(
            loop_.accept(
                &mut state,
                "```json\n{\"type\":\"final\",\"output\":{\"done\":true}}\n```",
                "run"
            ),
            Ok(ModelEnvelope::Final { .. })
        ));
        assert_eq!(
            loop_.accept(
                &mut ToolLoopState::default(),
                "prose ```json\n{}\n```",
                "run"
            ),
            Err(ProtocolError::InvalidJson)
        );
        assert_eq!(
            loop_.accept(
                &mut ToolLoopState::default(),
                "{\"type\":\"final\",\"output\":{\"done\":true,\"extra\":1}}",
                "run"
            ),
            Err(ProtocolError::InvalidFinal)
        );
    }

    #[test]
    fn plans_reads_together_and_mutations_alone_with_durable_keys() {
        let loop_ = loop_with_tools();
        let mut state = ToolLoopState::default();
        let envelope = loop_.accept(&mut state, r#"{"type":"tool_calls","calls":[{"id":"a","tool":"read.a","arguments":{}},{"id":"b","tool":"read.b","arguments":{}},{"id":"c","tool":"write","arguments":{"value":"ok"}},{"id":"d","tool":"read.a","arguments":{}}]}"#, "run").unwrap();
        let ModelEnvelope::ToolCalls { calls } = envelope else {
            panic!()
        };
        let plan = loop_.plan(&mut state, calls, "run");
        assert!(matches!(&plan[0], ExecutionStep::ReadBatch { calls } if calls.len() == 2));
        assert!(
            matches!(&plan[1], ExecutionStep::Mutation { request_key, .. } if request_key == "run:r1:c")
        );
        assert!(matches!(&plan[2], ExecutionStep::ReadBatch { calls } if calls.len() == 1));
        assert_eq!(state.mutations["run:r1:c"], MutationOutcome::Pending);
    }

    #[test]
    fn refuses_unknown_invalid_and_duplicate_calls_before_execution() {
        let loop_ = loop_with_tools();
        assert!(matches!(
            loop_.accept(
                &mut ToolLoopState::default(),
                r#"{"type":"tool_calls","calls":[{"id":"x","tool":"shell","arguments":{}}]}"#,
                "run"
            ),
            Err(ProtocolError::ToolRefused(_))
        ));
        assert!(matches!(
            loop_.accept(
                &mut ToolLoopState::default(),
                r#"{"type":"tool_calls","calls":[{"id":"x","tool":"write","arguments":{}}]}"#,
                "run"
            ),
            Err(ProtocolError::InvalidArguments(_))
        ));
        assert_eq!(loop_.accept(&mut ToolLoopState::default(), r#"{"type":"tool_calls","calls":[{"id":"x","tool":"read.a","arguments":{}},{"id":"x","tool":"read.b","arguments":{}}]}"#, "run"), Err(ProtocolError::DuplicateCallId));
    }
}
