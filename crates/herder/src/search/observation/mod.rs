//! Pure projections of already observed native transcripts. No reader or clock lives here.
use super::messages::IndexedMessage;
use serde_json::{Value, json};
use std::borrow::Cow;

mod eligibility;
mod fields;
mod message;
mod transcript;
mod types;

#[cfg(test)]
mod tests;

#[cfg(test)]
#[path = "../pr275_review_regressions.rs"]
mod pr275_review_regressions;

use eligibility::*;
use fields::*;
use message::*;

pub use eligibility::{message_observations, messages};
pub use fields::{chronological_observations, ended_message_ids, public_page};
pub use transcript::{
    codex_turns, transcript, transcript_observation, transcript_observation_with_truncation,
};
pub use types::{ObservedMessage, TranscriptObservation};
