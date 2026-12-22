//! One coordination channel for every agent: coordination notes, ownership
//! questions and the shared mailbox are records in the same channel.
//!
//! A channel is one append-only JSON Lines file, and that file is the only
//! source of truth: the state is always `fold` over its lines, so agents may
//! keep appending to the file while herder is down and herder sees the same
//! channel after it comes back. A channel is addressed by a topic name or by a
//! working folder on a host. Everything in this module is pure; reading and
//! appending files, clocks and randomness live in the edge adapters.
//! Spec: https://claude.ai/artifact/SoNSsU7Uxwt4DbbdGJvrSi

mod decide;
mod model;
mod parse;

pub use decide::{
    Code, JoinDecision, PostDecision, PostInput, decide_answer, decide_claim, decide_delete,
    decide_edit, decide_join, decide_post, decide_read, events_after, key_hash, key_matches,
    unread_for, validate_member, validate_topic, visible,
};
pub use model::{
    Address, Answer, Channel, Edit, Entry, Kind, MAX_TEXT_BYTES, Member, Post, Question, Target,
};
pub use parse::{Parsed, fold, line_id, parse_line, render_entry};

#[cfg(test)]
mod tests;
