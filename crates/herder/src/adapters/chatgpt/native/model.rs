use super::model_step::{self, Observation, Outcome, Progress, Step};
use super::{ChatGptReader, Value, json};

/// DOM I/O only; `model_step` decides each step.
pub(super) const PICKER: &str = concat!(
    "(() => {\n", include_str!("../model-picker.js"), "\nreturn useChatGptModelPicker;\n})()"
);
/// Open, radio, floor, climb, restore and close stay well under this.
const MAX_STEPS: usize = 40;

/// Free and unlimited; chats that herder creates should not spend paid limits.
const DEFAULT_MODEL: &str = "6.2 Sol Instant";

/// The model label selected before a send. A per-request model wins;
/// otherwise the owner setting `AGENT_HERDER_CHATGPT_MODEL`; otherwise the free
/// Instant model. Empty or `current` keeps the page choice.
pub(super) fn target_model(request: Option<&str>, owner: Option<&str>) -> Option<String> {
    let pick = request.map(str::trim)
        .or_else(|| owner.map(str::trim))
        .unwrap_or(DEFAULT_MODEL);
    (!pick.is_empty() && !pick.eq_ignore_ascii_case("current")).then(|| pick.to_owned())
}

impl ChatGptReader {
    /// Selects the target model before a send, one picker step per page call,
    /// as `model_step` decides. Fail open: any failure keeps the page choice.
    pub(super) async fn select_model(&mut self, id: Option<&str>) {
        let owner = std::env::var(crate::adapters::browser::CHATGPT_MODEL_ENV).ok();
        let Some(wanted) = target_model(self.model.as_deref(), owner.as_deref()) else { return };
        let (mut request, mut progress) = (Value::Null, Progress::default());
        for _ in 0..MAX_STEPS {
            let Some(observed) = self.native("model", json!({"id": id, "step": request})).await.ok()
                .and_then(|value| serde_json::from_value::<Observation>(value).ok()) else { break };
            let (step, next) = model_step::next(&wanted, &observed, progress);
            progress = next;
            match step {
                Step::Done(outcome) => return report(&wanted, outcome),
                Step::Close(outcome) => {
                    let _ = self.native("model", json!({"id": id, "step": step.request()})).await;
                    return report(&wanted, outcome);
                }
                _ => request = step.request(),
            }
        }
        // A step failed or never settled: close the menu if it may be open, best effort.
        if progress != Progress::Begin {
            let _ = self.native("model", json!({"id": id, "step": Step::Close(Outcome::NoPicker).request()})).await;
        }
        report(&wanted, Outcome::NoPicker);
    }
}

fn report(wanted: &str, outcome: Outcome) {
    if outcome != Outcome::Selected {
        super::diag::emit(&format!("chatgpt model not selected outcome={outcome:?}; sending with the current model"));
    }
}

#[test]
fn target_model_prefers_request_then_owner_then_instant() {
    for (request, owner, expected) in [
        (None, None, Some(DEFAULT_MODEL)),
        (Some("6.3 Astra"), None, Some("6.3 Astra")),
        (Some("  "), Some("Thinking"), None),
        (Some(""), None, None),
        (Some("Pro"), Some("Thinking"), Some("Pro")),
        (None, Some(""), None),
        (None, Some("current"), None),
        (Some("current"), Some("Instant"), None),
    ] {
        assert_eq!(target_model(request, owner).as_deref(), expected, "{request:?} {owner:?}");
    }
}
