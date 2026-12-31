use super::*;

/// The per-run leader declaration: `workflow run {leader}` or
/// `export const leader = {...}` in the source. Accepts `{session_ref}` or a
/// create recipe `{instance?, model?, cwd?, prompt}`.
pub(crate) fn leader_from_run(leader: Option<&Value>, source: &str) -> Result<Option<Value>, &'static str> {
    let leader = match leader {
        Some(leader) if leader.is_object() => leader.clone(),
        Some(_) => return Err("workflow_leader_invalid"),
        None => match source_export_object(source, "export const leader") {
            Some(leader) => leader,
            None => return Ok(None),
        },
    };
    let declared = |key: &str| {
        leader[key]
            .as_str()
            .is_some_and(|value| !value.trim().is_empty())
    };
    if !declared("session_ref") && !declared("prompt") {
        return Err("workflow_leader_invalid");
    }
    Ok(Some(leader))
}

/// A child turn that ends with a question instead of an answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ChildQuestion {
    pub question: String,
    #[serde(default)]
    pub options: Vec<String>,
}

/// Parse `{question: "...", options?: [...]}` out of a child's final message,
/// tolerating prose and code fences around the object.
pub fn parse_question(text: &str) -> Option<ChildQuestion> {
    let start = text.find('{')?;
    let end = text.rfind('}')?.checked_add(1)?;
    if end <= start {
        return None;
    }
    let value: Value = serde_json::from_str(text[start..end].trim()).ok()?;
    let question = value["question"]
        .as_str()
        .map(str::trim)
        .filter(|question| !question.is_empty())?;
    let options = value["options"]
        .as_array()
        .map(|options| {
            options
                .iter()
                .filter_map(|option| option.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    Some(ChildQuestion {
        question: question.to_owned(),
        options,
    })
}

/// What a leader decided about a child's question.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LeaderAnswer {
    Reply(String),
    Escalate(String),
}

/// Parse the leader's `{"answer": "..."}` or `{"escalate": "..."}` verdict.
pub fn parse_leader_answer(text: &str) -> Option<LeaderAnswer> {
    let start = text.find('{')?;
    let end = text.rfind('}')?.checked_add(1)?;
    if end <= start {
        return None;
    }
    let value: Value = serde_json::from_str(text[start..end].trim()).ok()?;
    let field = |key: &str| {
        value[key]
            .as_str()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
    };
    match (field("answer"), field("escalate")) {
        (Some(answer), _) => Some(LeaderAnswer::Reply(answer)),
        (None, Some(escalate)) => Some(LeaderAnswer::Escalate(escalate)),
        (None, None) => None,
    }
}

/// Appended to child prompts of a run with a leader, so a stuck child asks
/// instead of inventing an answer.
pub(crate) const QUESTION_PREAMBLE: &str = "\n\nIf you cannot continue without a decision, end your turn with ONLY this JSON: {\"question\": \"...\", \"options\": [\"...\"]}. You will get the answer in this session and continue.";

/// The turn delivered to the leader session for one child question.
pub(crate) fn leader_question_message(
    run_id: &str,
    workflow: Option<&str>,
    step: &str,
    child_session_ref: &str,
    question: &ChildQuestion,
    context: &str,
) -> String {
    let mut message = format!(
        "Workflow {} run {run_id}, step {step}, child session {child_session_ref} asks:\n\n{}\n",
        workflow.unwrap_or("-"),
        question.question
    );
    if !question.options.is_empty() {
        message.push_str(&format!("\nOptions: {}\n", question.options.join(", ")));
    }
    let boundary = context.floor_char_boundary(context.len().min(2048));
    let context = context.get(..boundary).unwrap_or(context);
    if !context.trim().is_empty() {
        message.push_str(&format!("\nChild context (truncated):\n{context}\n"));
    }
    message.push_str(
        "\nAnswer with ONLY JSON {\"answer\": \"...\"} or {\"escalate\": \"question for the human\"}.",
    );
    message
}

/// The answer delivered back into the child session that asked.
pub(crate) fn child_answer_message(source: &str, answer: &str) -> String {
    format!("Answer from {source}: {answer}\n\nContinue the task.")
}

/// The declared leader of a run: `{session_ref}` or a create recipe.
pub(crate) fn leader_config(metadata: &Value) -> Option<&Value> {
    let leader = &metadata["leader"];
    leader
        .is_object()
        .then_some(leader)
        .filter(|leader| leader["session_ref"].is_string() || leader["prompt"].is_string())
}

/// The open child question a run is waiting on, if any.
pub(crate) fn waiting_for(job: &JobRecord) -> Value {
    job.result
        .as_ref()
        .and_then(|result| result["dispatch"].as_object())
        .and_then(|dispatch| {
            dispatch.values().find_map(|dispatch| {
                let question = &dispatch["question"];
                question["state"]
                    .as_str()
                    .filter(|state| matches!(*state, "coordinator" | "leader" | "human"))?;
                Some(json!({
                    "waiting_for": question["state"],
                    "question_id": question["id"],
                    "text": question["text"],
                }))
            })
        })
        .unwrap_or(Value::Null)
}

/// Static check only: the script is type-checked against the facade and never executed here.


#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct WorkflowCompletion {
    pub message_id: String,
    pub text: String,
}

pub fn take_unseen_completion(
    last_message_id: Option<&str>,
    message_id: &str,
    text: Option<String>,
) -> Option<WorkflowCompletion> {
    if last_message_id == Some(message_id) {
        return None;
    }
    text.map(|text| WorkflowCompletion {
        message_id: message_id.to_owned(),
        text,
    })
}
