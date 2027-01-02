use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

pub(super) const NAME: &str = "ci-marks";
pub(super) const DAY: u64 = 86_400_000;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Size {
    S,
    M,
    L,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub(super) struct Mark {
    pub id: String,
    pub kind: String,
    pub size: Option<Size>,
    pub parent: Option<String>,
    pub item: Option<String>,
    pub to: Option<String>,
    pub by: Option<String>,
    pub when: Option<String>,
    pub done: Option<String>,
    pub moved: u32,
    pub r#where: String,
    pub text: String,
    pub scope_lines: u64,
    pub count: Option<u64>,
    pub uses_left: Option<u64>,
    pub when_true: bool,
    pub state: Option<String>,
    pub problems: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub(super) struct Report {
    pub repo: String,
    pub commit: String,
    pub parent: Option<String>,
    pub marks: Vec<Mark>,
    #[serde(default)]
    pub future_tests: BTreeMap<String, String>,
    #[serde(default)]
    pub probes: BTreeMap<String, bool>,
    #[serde(default)]
    pub policy: Vec<Evidence>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(super) struct Evidence {
    pub id: String,
    pub rule: Option<String>,
    pub mark: Option<String>,
    pub outcome: Option<Outcome>,
    #[serde(default)]
    pub frozen_lines_added: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub(super) enum Outcome {
    Red,
    Fixed,
    Exemption,
}

#[derive(Clone, Debug, Deserialize)]
pub(super) struct Item {
    pub id: String,
    pub state: String,
    pub from: String,
    pub note: Option<String>,
    pub until: Option<String>,
    #[serde(default)]
    pub after: Vec<String>,
    #[serde(default)]
    pub urgent: bool,
    pub assignee: Option<String>,
    pub question: Option<Value>,
    pub answered: Option<Value>,
    pub owner_said: Option<String>,
    pub measure: Option<Value>,
    pub size: Option<Size>,
    pub parent: Option<String>,
    pub text: Option<String>,
    pub check: Option<String>,
    pub title: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(super) struct Track {
    pub mark: Mark,
    pub first: u64,
    pub fired: Option<u64>,
    pub last_seen: String,
    pub last_change: String,
    pub asked: bool,
    pub removed: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub(super) struct Managed {
    pub block: String,
    pub after: Vec<String>,
    pub urgent: bool,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub(super) struct Metrics {
    pub policy_events: BTreeMap<String, Evidence>,
    pub reds_by_rule: BTreeMap<String, u64>,
    pub fixes_by_rule: BTreeMap<String, u64>,
    pub exemptions_by_mark: BTreeMap<String, u64>,
    pub moved_by_mark: BTreeMap<String, u32>,
    pub days_to_gone: BTreeMap<Size, BTreeMap<String, f64>>,
    pub frozen_lines_added: u64,
    pub direction_weeks: BTreeMap<String, BTreeMap<u64, u64>>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub(super) struct State {
    pub latest: Option<Report>,
    #[serde(default)]
    pub tracks: BTreeMap<String, Track>,
    #[serde(default)]
    pub managed: BTreeMap<String, Managed>,
    #[serde(default)]
    pub metrics: Metrics,
    #[serde(default)]
    pub lead: BTreeMap<Size, u64>,
}

#[derive(Debug)]
pub(super) struct Action {
    pub id: String,
    pub fields: Map<String, Value>,
}

#[derive(Debug)]
pub(super) struct Plan {
    pub next: State,
    pub actions: Vec<Action>,
    pub overdue: Vec<String>,
    pub warnings: Vec<String>,
    pub verified: bool,
}
