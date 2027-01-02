//! Inputs and output of a task change decision.

use super::Task;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskDecision {
    pub task: Task,
    /// This change saved herder's default date for put-off work.
    pub defaulted_due: bool,
    /// Somebody else is on it, so nothing changed.
    pub held_by: Option<String>,
    /// Who gets a letter about it.
    pub asked: Option<String>,
    /// The items that waited only for this one and may start now.
    pub released: Vec<String>,
    /// Who gets the news, of those that follow it.
    pub told: Vec<String>,
    /// Every `to` of the letters written, as named: whom the change reaches.
    pub reached: Vec<String>,
    /// The lines to append.
    pub line: Option<String>,
}

pub struct Clock<'a> {
    pub now_ms: i64,
    pub at: &'a str,
    pub new_id: &'a str,
}
