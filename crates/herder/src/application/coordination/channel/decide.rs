//! Pure decisions over a folded channel. Every function takes the channel and
//! the request (plus `now` and fresh ids where needed) and returns what to
//! append, or why not; the edge only appends the returned line.

use super::model::{Answer, Channel, Edit, Entry, Kind, MAX_TEXT_BYTES, Member, Post, Target};
use super::tag::Tag;
use super::address::{holder_of, role_of, role_wait, waits_upto};
use super::task::check_areas;
use super::parse::render_entry;
use sha2::{Digest, Sha256};

pub type Code = &'static str;

/// What one channel transaction wants written: one line, or a few joined
/// by newlines, plus the caller's result.
pub struct Outcome<R> {
    pub line: Option<String>,
    pub result: R,
}

/// Topic names map straight to file names, so they stay short and plain.
pub fn validate_topic(name: &str) -> Result<&str, Code> {
    let ok = !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('.')
        && name.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_' | b'.')
        });
    if ok { Ok(name) } else { Err("invalid_topic") }
}

/// The default topic of a working folder: its last path component, made a
/// valid topic name. Agents that say they work in `/x/agent-herder` meet in
/// `agent-herder` on any host.
pub fn topic_for_workspace(cwd: &str) -> Option<String> {
    let last = cwd
        .trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next()?;
    let mut topic = String::new();
    for c in last.chars().flat_map(char::to_lowercase) {
        let c = if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
            c
        } else {
            '-'
        };
        if !(c == '-' && topic.ends_with('-')) {
            topic.push(c);
        }
    }
    let topic = topic
        .trim_matches(['-', '.'])
        .chars()
        .take(64)
        .collect::<String>();
    validate_topic(&topic).ok().map(|_| topic.clone())
}

/// A self-chosen participant id: an address, not proof of identity.
pub fn validate_member(id: &str) -> Result<&str, Code> {
    let id = id.trim();
    let ok = !id.is_empty()
        && id.len() <= 128
        && !id.chars().any(|c| c.is_control() || c.is_whitespace());
    if ok { Ok(id) } else { Err("invalid_member") }
}

pub fn key_hash(key: &str) -> String {
    Sha256::digest(key.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// A topic link works only while its current key is the presented one.
pub fn key_matches(channel: &Channel, presented: &str) -> bool {
    !presented.is_empty() && channel.key_hash.as_deref() == Some(key_hash(presented).as_str())
}

pub fn visible(post: &Post, now_ms: i64) -> bool {
    post.expires_at_ms.is_none_or(|expires| expires > now_ms)
}

/// The mail convention, not an access check: names can be self-declared.
pub fn visible_to(post: &Post, me: Option<&str>) -> bool {
    post.audience.as_ref().is_none_or(|audience| {
        me.is_some_and(|me| post.from == me || audience.iter().any(|member| member == me))
    })
}

/// Letters for `me` that came after the last one `me` read or wrote.
pub fn unread_for<'a>(channel: &'a Channel, me: &str, now_ms: i64) -> Vec<&'a Post> {
    let seen = channel.read.get(me).copied().unwrap_or(0);
    let given = |seq| channel.given.get(me).and_then(|given| given.get(&seq)) == Some(&true);
    channel
        .posts
        .iter()
        .filter(|post| {
            post.from != me
                && visible_to(post, Some(me))
                && visible(post, now_ms)
                && (role_wait(channel, me, post.seq).is_some()
                    || (post.seq > seen && !given(post.seq) && !only_roles(channel, post, me)))
        })
        .collect()
}

/// A letter addressed to roles only reaches their holder through the waiting
/// list, so a new holder does not get what the old one handled. Everyone else
/// reads it like any letter of the topic.
fn only_roles(channel: &Channel, post: &Post, me: &str) -> bool {
    !post.to.is_empty()
        && post.to.iter().all(|to| role_of(channel, to).is_some())
        && post.to.iter().any(|to| holder_of(channel, to).as_deref() == Some(me))
}

/// Posts after a cursor (a seq), the basis of `events/poll` and of
/// `mailbox_read` with `cursor`.
pub fn events_after(channel: &Channel, cursor: u64, now_ms: i64) -> Vec<&Post> {
    channel
        .posts
        .iter()
        .filter(|post| post.seq > cursor && visible(post, now_ms))
        .collect()
}

pub struct PostInput<'a> {
    pub from: &'a str,
    pub text: &'a str,
    pub kind: Kind,
    pub tag: Option<Tag>,
    pub to: Vec<String>,
    pub reply_to: Option<u64>,
    pub paths: Vec<String>,
    pub ttl_ms: Option<i64>,
    pub nonce: Option<&'a str>,
    pub via: Option<&'a str>,
    pub verified: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum PostDecision {
    /// The same author already sent this nonce: nothing to append.
    Duplicate(Post),
    /// Append `line`; `post` is what the next fold will show (seq included).
    Append { post: Post, line: String },
}

/// Decides a new post. A repeated `from`+`nonce` returns the stored letter,
/// so reopening a link or retrying a request never writes twice.
pub fn decide_post(
    channel: &Channel,
    input: PostInput<'_>,
    now_ms: i64,
    at: &str,
    new_id: &str,
) -> Result<PostDecision, Code> {
    decide_post_for(channel, input, None, now_ms, at, new_id)
}

/// A reply without an explicit recipient names the unique visible parent
/// author, never the topic or a role that may have changed hands.
pub(crate) fn reply_author<'a>(channel: &'a Channel, from: &str, seq: u64, now_ms: i64) -> Result<&'a str, Code> {
    let mut matches = channel.posts.iter().filter(|post| post.seq == seq);
    let parent = matches.next().ok_or("reply_to_unknown")?;
    if matches.next().is_some() || !visible(parent, now_ms) || !visible_to(parent, Some(from)) {
        return Err("reply_to_unknown");
    }
    validate_member(&parent.from).map_err(|_| "reply_to_unknown")
}

/// Like `decide_post`, with the audience already decided at the mailbox boundary.
pub(crate) fn decide_post_for(
    channel: &Channel,
    input: PostInput<'_>,
    audience: Option<&[String]>,
    now_ms: i64,
    at: &str,
    new_id: &str,
) -> Result<PostDecision, Code> {
    let from = validate_member(input.from)?;
    if input.text.is_empty() {
        return Err("empty_text");
    }
    if input.text.len() > MAX_TEXT_BYTES {
        return Err("text_too_long");
    }
    let nonce = input.nonce.map(str::trim).filter(|n| !n.is_empty());
    if let Some(nonce) = nonce {
        if nonce.len() > 128 {
            return Err("invalid_nonce");
        }
        if let Some(stored) = channel
            .posts
            .iter()
            .find(|post| post.from == from && post.nonce.as_deref() == Some(nonce))
        {
            return if stored.text == input.text {
                Ok(PostDecision::Duplicate(stored.clone()))
            } else {
                Err("idempotency_conflict")
            };
        }
    }
    if input
        .reply_to
        .is_some_and(|seq| seq == 0 || seq > channel.last_seq)
    {
        return Err("reply_to_unknown");
    }
    let implicit = if input.to.is_empty() {
        input.reply_to.map(|seq| reply_author(channel, from, seq, now_ms)).transpose()?
    } else {
        None
    };
    if let Some(author) = implicit {
        if audience.is_some_and(|readers| !readers.iter().any(|reader| reader == author)) {
            return Err("reply_to_unknown");
        }
    }
    let to = implicit.map_or(input.to, |author| vec![author.to_owned()]);
    for recipient in &to {
        validate_member(recipient)?;
    }
    let audience = implicit.map(|author| vec![author.to_owned()])
        .or_else(|| audience.map(<[String]>::to_vec));
    let mut post = Post {
        seq: 0,
        id: new_id.into(),
        at: Some(at.into()),
        from: from.into(),
        kind: input.kind,
        tag: input.tag,
        to,
        audience,
        reply_to: input.reply_to,
        text: input.text.into(),
        paths: input.paths,
        expires_at_ms: input.ttl_ms.map(|ttl| now_ms.saturating_add(ttl.max(0))),
        nonce: nonce.map(Into::into),
        via: input.via.map(Into::into),
        verified: input.verified,
        about: None,
    };
    let line = render_entry(&Entry::Post(post.clone()));
    post.seq = channel.last_seq + 1;
    Ok(PostDecision::Append { post, line })
}

#[derive(Debug, PartialEq, Eq)]
pub enum JoinDecision {
    Unchanged,
    Append(String),
}

/// Registration is optional and repeatable; only a change is written.
pub fn decide_join(channel: &Channel, member: Member) -> Result<JoinDecision, Code> {
    validate_member(&member.from)?;
    if member
        .about
        .as_ref()
        .is_some_and(|about| about.len() > 1024)
    {
        return Err("about_too_long");
    }
    if member
        .session
        .as_ref()
        .is_some_and(|session| session.len() > 256 || session.chars().any(char::is_control))
    {
        return Err("invalid_session");
    }
    check_areas(member.areas.as_deref().unwrap_or_default())?;
    let current = channel.members.get(&member.from);
    let changes = current.is_none_or(|known| {
        (member.about.is_some() && member.about != known.about)
            || (member.session.is_some() && member.session != known.session)
            || (member.areas.is_some() && member.areas != known.areas)
    });
    Ok(if changes {
        JoinDecision::Append(render_entry(&Entry::Join(member)))
    } else {
        JoinDecision::Unchanged
    })
}

/// Marks letters read up to `up_to` (default: the latest). Returns the line
/// only when it moves the reader forward.
pub fn decide_read(channel: &Channel, me: &str, up_to: Option<u64>, at: &str) -> Option<String> {
    let target = up_to.unwrap_or(channel.last_seq).min(channel.last_seq);
    let seen = channel.read.get(me).copied().unwrap_or(0);
    let moves = target > seen || waits_upto(channel, me, target);
    moves.then(|| {
        render_entry(&Entry::Read {
            from: me.into(),
            up_to: target,
            at: Some(at.into()),
        })
    })
}

fn own_post<'a>(channel: &'a Channel, id: &str, from: &str) -> Result<&'a Post, Code> {
    let post = channel
        .posts
        .iter()
        .find(|post| post.id == id)
        .ok_or("note_not_found")?;
    if post.from == from {
        Ok(post)
    } else {
        Err("not_note_author")
    }
}

/// Only the author edits a record; a question stays a question.
pub fn decide_edit(channel: &Channel, edit: Edit) -> Result<String, Code> {
    let post = own_post(channel, &edit.id, &edit.from)?;
    if edit
        .kind
        .is_some_and(|kind| kind == Kind::Question || post.kind == Kind::Question)
    {
        return Err("invalid_note_kind");
    }
    if edit
        .text
        .as_ref()
        .is_some_and(|text| text.is_empty() || text.len() > MAX_TEXT_BYTES)
    {
        return Err("invalid_text");
    }
    Ok(render_entry(&Entry::Edit(edit)))
}

/// Deleting a missing record is a no-op (`Ok(None)`), as before.
pub fn decide_delete(channel: &Channel, target: Target) -> Result<Option<String>, Code> {
    match own_post(channel, &target.id, &target.from) {
        Ok(_) => Ok(Some(render_entry(&Entry::Delete(target)))),
        Err("note_not_found") => Ok(None),
        Err(code) => Err(code),
    }
}

/// Claiming and answering an ownership question needs a verified session.
pub fn decide_claim(channel: &Channel, target: Target) -> Result<Option<String>, Code> {
    let question = channel
        .questions
        .get(&target.id)
        .ok_or("not_ownership_question")?;
    if !target.verified {
        return Err("self_binding_required");
    }
    if question.closed {
        return Ok(None);
    }
    match question.claimed_by.as_deref() {
        None => Ok(Some(render_entry(&Entry::Claim(target)))),
        Some(holder) if holder == target.from => Ok(None),
        Some(_) => Err("question_already_claimed"),
    }
}

/// A closed question keeps its first answer; answering again changes nothing.
pub fn decide_answer(channel: &Channel, answer: Answer) -> Result<Option<String>, Code> {
    let question = channel
        .questions
        .get(&answer.id)
        .ok_or("not_ownership_question")?;
    if !answer.verified {
        return Err("self_binding_required");
    }
    if answer.text.is_empty() || answer.text.len() > MAX_TEXT_BYTES {
        return Err("invalid_text");
    }
    let same = question.answered_by.as_deref() == Some(answer.from.as_str())
        && question.answer.as_deref() == Some(answer.text.as_str());
    if question.closed || (same && !answer.close) {
        return Ok(None);
    }
    Ok(Some(render_entry(&Entry::Answer(answer))))
}
