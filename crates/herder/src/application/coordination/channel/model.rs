use super::address::{Address, AddressLine};
use super::goal::{Goal, GoalLine};
use super::tag::Tag;
use super::task::{Task, TaskLine};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Longest letter text accepted from any path (MCP, HTTP, file).
pub const MAX_TEXT_BYTES: usize = 16 * 1024;

/// What a record is for. Plain letters are `message`; the rest are the
/// coordination note kinds, kept so the old note tools read the same channel.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    #[default]
    Message,
    Working,
    Avoid,
    Handoff,
    Info,
    Question,
}

/// One line of a channel file. `type` is optional on disk: a bare
/// `{"from":…,"text":…}` written by hand is a post.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Entry {
    Handover { from: String, letters: Vec<u64>, arm: String },
    Post(Post),
    Edit(Edit),
    Delete(Target),
    Claim(Target),
    Answer(Answer),
    Join(Member),
    Goal(GoalLine),
    PersonalGoal(super::personal::PersonalLine),
    Task(TaskLine),
    /// Who holds a role or carries an alias, folded by `address`.
    Address(AddressLine),
    Read {
        from: String,
        #[serde(rename = "upTo")]
        up_to: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at: Option<String>,
    },
    /// Herder notified the member's session about letters up to `upTo`.
    Wake {
        from: String,
        #[serde(rename = "upTo")]
        up_to: u64,
        #[serde(rename = "atMs", default)]
        at_ms: i64,
        /// Why the notice could not be delivered, when it was given up.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        failed: Option<String>,
        /// The harness has not shown the notice yet: a busy one does later.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        unconfirmed: bool,
        /// Session that actually received or refused this attempt (not a later binding).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<String>,
        /// Letters the notice carried in full.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        given: Vec<u64>,
    },
    /// A failed attempt which will retry. Does not settle any letters.
    WakeAttempt {
        from: String,
        session: String,
        #[serde(rename = "atMs")]
        at_ms: i64,
        failed: String,
    },
    /// A free model found that this letter need not wake `from` (`letter_judge`).
    Later {
        from: String,
        seq: u64,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        by: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        why: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at: Option<String>,
    },
    Share {
        #[serde(rename = "keyHash", default, skip_serializing_if = "Option::is_none")]
        key_hash: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        revoked: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at: Option<String>,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Post {
    /// Position among the channel's posts, from 1. Derived from file order on
    /// every fold; a value written in the file is informational only.
    #[serde(default)]
    pub seq: u64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
    pub from: String,
    #[serde(default, skip_serializing_if = "is_message")]
    pub kind: Kind,
    #[serde(
        default,
        deserialize_with = "super::tag::lenient",
        skip_serializing_if = "Option::is_none"
    )]
    pub tag: Option<Tag>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub to: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<u64>,
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nonce: Option<String>,
    /// Which transport carried the record (audit, not identity).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
    /// The author was a herder session bound to this connection.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub verified: bool,
    /// Herder wrote it about a shared item; such letters are gathered (`gather`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub about: Option<super::gather::About>,
}

fn is_message(kind: &Kind) -> bool {
    *kind == Kind::Message
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Edit {
    pub from: String,
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<Kind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paths: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Target {
    pub from: String,
    pub id: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub verified: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Answer {
    pub from: String,
    pub id: String,
    pub text: String,
    #[serde(default = "yes")]
    pub close: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub verified: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
}

fn yes() -> bool {
    true
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Member {
    pub from: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub about: Option<String>,
    /// A herder session reference to wake on new letters, when the member is
    /// a session herder knows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// When the member said that session itself; `at` is its first line here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_at: Option<String>,
    /// The parts of the work this member takes shared items of; `*` means
    /// whatever nobody else declared. A given list replaces the old one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub areas: Option<Vec<String>>,
    /// How the member arrived; `link:new` marks the one who created the topic
    /// through an invite link.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
}

/// State of an ownership question, folded from claim and answer lines.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Question {
    pub claimed_by: Option<String>,
    pub answer: Option<String>,
    pub answered_by: Option<String>,
    pub closed: bool,
}

/// Why a session takes no letters, and the newest letter it was told of before that.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Refusal {
    pub why: String,
    pub after: u64,
}

/// The whole state of one channel, rebuilt from its file.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Channel {
    /// Live posts in file order; deleted ones are gone, expired ones stay
    /// here and are hidden by the views that take `now`.
    pub posts: Vec<Post>,
    pub members: BTreeMap<String, Member>,
    /// Highest seq each member marked as read.
    pub read: BTreeMap<String, u64>,
    /// Last wake of each member: newest letter covered and when.
    pub woken: BTreeMap<String, (u64, i64)>,
    /// When a notice last surely arrived in each member's session.
    #[serde(skip)]
    pub told: BTreeMap<String, i64>,
    /// Members whose session did not take the last letter.
    pub refused: BTreeMap<String, Refusal>,
    /// Latest wake outcome by member and canonical session, including failures being retried.
    /// The bool means a definite failure, not an unconfirmed delivery.
    #[serde(skip)]
    pub(crate) wake_attempts: BTreeMap<String, BTreeMap<String, (i64, bool)>>,
    /// Letters sent to each member in full inside a notice, and whether that
    /// notice surely arrived.
    #[serde(skip)]
    pub given: BTreeMap<String, BTreeMap<u64, bool>>,
    /// Important letters that can wait all the same, by reader.
    #[serde(skip)]
    pub later: BTreeMap<String, BTreeSet<u64>>,
    pub questions: BTreeMap<String, Question>,
    /// Personal goals; legacy slots are keyed by member, new ones by personal::key.
    pub goals: BTreeMap<String, Goal>,
    /// The shared to-do items by `task_key`.
    pub tasks: BTreeMap<String, Task>,
    #[serde(skip)]
    pub children: BTreeMap<String, BTreeSet<String>>,
    #[serde(skip)]
    pub unchanged: BTreeMap<String, u32>,
    /// Roles and aliases by normal name.
    pub addresses: BTreeMap<String, Address>,
    #[serde(skip)]
    pub key_hash: Option<String>,
    /// How many times the topic link was revoked; the next key differs.
    #[serde(skip)]
    pub key_generation: u64,
    /// 1-based line numbers that could not be used. They stay in the file.
    pub skipped: Vec<usize>,
    /// Number of posts ever written, deleted ones included; the next post
    /// gets `last_seq + 1`.
    pub last_seq: u64,
}
