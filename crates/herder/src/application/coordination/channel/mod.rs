//! One coordination channel for every agent: coordination notes, ownership
//! questions and the shared mailbox are records in the same channel.
//!
//! A channel is one append-only JSON Lines file, and that file is the only
//! source of truth: the state is always `fold` over its lines, so agents may
//! keep appending to the file while herder is down and herder sees the same
//! channel after it comes back. Every channel is a topic; a working folder
//! only picks its default topic (`topic_for_workspace`), so agents in the same
//! project find each other without being told where to talk. Everything in this module is pure; reading and
//! appending files, clocks and randomness live in the edge adapters.
//! Spec: https://claude.ai/artifact/SoNSsU7Uxwt4DbbdGJvrSi

pub mod address;
mod attend;
pub mod blocked;
mod decide;
mod deferred;
pub(crate) mod delivery_review;
mod follow;
mod gather;
mod goal;
pub(crate) mod personal;
mod graph;
mod known;
mod model;
mod owner_ask;
mod owner_say;
mod parse;
mod plan;
pub mod planner;
pub(crate) mod pull_wait;
mod recovery;
mod remind;
pub mod session;
mod tag;
mod task;
mod measure;
pub mod tree;
mod trial;
mod wake;

pub use attend::{Finished, Work, coordinator, key as session_key};
pub use decide::{
    Code, JoinDecision, Outcome, PostDecision, PostInput, decide_answer, decide_claim,
    decide_delete, decide_edit, decide_join, decide_post, decide_read, events_after, key_hash,
    key_matches, topic_for_workspace, unread_for, validate_member, validate_topic, visible,
};
/// Internal provenance for directed reports that are only read in the mailbox.
pub(crate) const READ_ONLY_REPORT_VIA: &str = "mailbox-only";

pub use deferred::{HOLD_MS, Standing, busy, due_lines, offers, parse_due, quiet_for, standing};
pub use follow::follow_hint;
pub(crate) use recovery::recipient as recovery_recipient;
pub use gather::About;
pub use known::{Way, taught, way};
pub use goal::{Goal, GoalLine, GoalState, Todo, TodoState};
pub use model::{
    Answer, Channel, Edit, Entry, Kind, MAX_TEXT_BYTES, Member, Post, Question, Target,
};
pub use address::{AddressKind, AddressLine, RoleStatus, TERM_MS, decide_aliases, decide_role, find_project, renewal};
pub use tag::{TAGS, Tag};
pub use measure::Measure;
pub use plan::{Gain, Size, chains, gains, plan_hint, waited_for};
pub use task::{Clock, Task, TaskDecision, TaskLine, decide_task, task_key};
pub use trial::Trial;
pub use owner_ask::{Choice, OwnerAsk, owner_hint};
pub use parse::{Parsed, fold, line_id, parse_line, render_entry};
pub use wake::{
    FULL_CHARS, OUTCOME_UNKNOWN, Pending, Step, Waits, Wake, after_delivery, calls_for, can_wait, due_wakes, failure_lines, may_try, tell_unreachable, wakes_for,
};

#[cfg(test)]
mod tests;
