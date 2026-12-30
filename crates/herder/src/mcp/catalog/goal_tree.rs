//! Schema of the goal tree fields of `goal_set` (docs/goal-tree.md).

use super::*;

#[derive(JsonSchema)]
#[serde(rename_all = "snake_case")]
#[allow(dead_code)]
pub(super) enum GoalLevel {
    Goal,
    Direction,
    /// Empty string: ordinary work again.
    #[serde(rename = "")]
    None,
}

/// How a goal or a direction is measured. Only the named parts change; an
/// empty string clears one.
#[derive(JsonSchema)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
pub(super) struct GoalMeasure {
    /// What is read, e.g. `paying users`.
    what: Option<String>,
    start: Option<String>,
    /// A real reading, not the number of closed items.
    now: Option<String>,
    target: Option<String>,
}
