//! The persisted line that changes a task.

use super::super::{
    goal::GoalLine,
    measure::Measure,
    owner_ask::{Choice, OwnerAsk},
    plan::{Gain, Size},
    trial::Trial,
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskLine {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub level: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lead: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub measure: Option<Measure>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The part of the work it belongs to; picks who is asked to take it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub area: Option<String>,
    /// Who takes it. Empty: nobody.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignee: Option<String>,
    /// It waits for the owner; `question` says for what.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub needs_owner: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question: Option<OwnerAsk>,
    /// The owner's answer. It is written as the note, never as itself.
    #[serde(skip)]
    pub choice: Option<Choice>,
    /// The owner's own word to a branch; see owner_say.rs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_said: Option<String>,
    /// Not before this time: until then nobody is asked to do it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due: Option<String>,
    /// The hand-out's own look-again time, not a requested deferral.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub due_for_hand_out: bool,
    /// The items to close first; an empty list clears it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<Vec<String>>,
    /// Put off until a condition in words that no clock can see; an empty
    /// string clears it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<String>,
    /// The owner put it off: on its day herder asks the owner; see remind.rs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remind: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<Size>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gain: Option<Gain>,
    /// The owner wants it now: the hand-out does not wait for the time mark of a limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub urgent: Option<bool>,
    /// `from` wants the news of it, or no more of them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follow: Option<bool>,
    /// Written by the hand-out only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trial: Option<Trial>,
    /// Runs of the hand-out that ended without a result; written by the hand-out only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tries: Option<u32>,
    /// A GPT model refused it as `cyber_policy`: it never goes to a GPT place again.
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "withoutGPT")]
    pub without_gpt: Option<bool>,
    /// The router's last classification; `none` means no configured kind fit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// The model that classified the item. Missing means the filer set `kind`.
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "kindBy")]
    pub kind_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "kindReason")]
    pub kind_reason: Option<String>,
    #[serde(flatten)]
    pub goal: GoalLine,
}
