//! What a reader of a topic sees. Pure: the folded channel and the question
//! in, the letters out. Reports and logs that do not call for the reader are
//! counted in one line instead of being shown.

use super::channel::{Channel, Member, Post, Tag, calls_for, decide_read, events_after, unread_for, visible_to};
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Default)]
pub struct Ask<'a> {
    pub me: Option<&'a str>,
    /// Letters after this one instead of the unread ones.
    pub cursor: Option<u64>,
    /// Return the newest page even when the supplied cursor lags behind.
    pub newest: bool,
    pub limit: usize,
    /// Only letters with these tags, read or not.
    pub tags: &'a [Tag],
    /// Everything in full, whatever its tag.
    pub all: bool,
    /// Only important letters and those that call for `me`; the rest is counted.
    pub mine: bool,
}

/// Letter text in one answer. A client cuts or refuses a longer one, and a
/// letter that was cut would still count as read.
const PAGE_BYTES: usize = 24 * 1024;

/// How many letters fit: at most `limit`, by size too, but always one.
fn fitting(sizes: impl Iterator<Item = usize>, limit: usize) -> usize {
    let mut total = 0;
    let fit = sizes
        .take(limit)
        .take_while(|size| {
            total += size;
            total <= PAGE_BYTES
        })
        .count();
    fit.max(1)
}

struct Page<'a> {
    shown: Vec<&'a Post>,
    folded: Vec<&'a Post>,
    /// Number of the last letter this page covers, folded ones included.
    last: Option<u64>,
    truncated: bool,
}

/// At most `limit` full letters: the first ones, or the last ones for
/// `newest`. Folded letters in between cost no place.
fn paginate<'a>(
    posts: &[&'a Post],
    folds: impl Fn(&Post) -> bool,
    limit: usize,
    newest: bool,
) -> Page<'a> {
    let full: Vec<usize> = (0..posts.len()).filter(|i| !folds(posts[*i])).collect();
    let size = |i: &usize| posts[*i].text.len();
    let fit = if newest {
        fitting(full.iter().rev().map(size), limit)
    } else {
        fitting(full.iter().map(size), limit)
    };
    let truncated = full.len() > fit;
    let range = match (truncated, newest) {
        (false, _) => 0..posts.len(),
        (true, true) => full[full.len() - fit]..posts.len(),
        (true, false) => 0..full[fit],
    };
    let page = &posts[range];
    let (folded, shown) = page.iter().partition(|post| folds(post));
    Page {
        shown,
        folded,
        last: page.last().map(|post| post.seq),
        truncated,
    }
}

/// How many letters were folded, and what to pass to open them.
fn folded_json(folded: &[&Post]) -> Option<Value> {
    let cursor = folded.first()?.seq - 1;
    let mut tags: BTreeMap<Tag, usize> = BTreeMap::new();
    for tag in folded.iter().filter_map(|post| post.tag) {
        *tags.entry(tag).or_default() += 1;
    }
    let open = if folded.iter().all(|post| post.tag.is_some()) {
        let names: Vec<&str> = tags.keys().map(|tag| tag.name()).collect();
        json!({"cursor": cursor, "tags": names})
    } else {
        json!({"cursor": cursor, "all": true})
    };
    let counts: BTreeMap<&str, usize> = tags.iter().map(|(tag, n)| (tag.name(), *n)).collect();
    Some(json!({
        "count": folded.len(),
        "tags": counts,
        "open": open,
    }))
}

/// A letter without the marks only herder needs.
fn letter_json(post: &Post) -> Value {
    let mut letter = serde_json::to_value(post).expect("post serializes");
    if let Some(fields) = letter.as_object_mut() {
        fields.retain(|name, _| !matches!(name.as_str(), "id" | "nonce" | "via" | "audience"));
    }
    letter
}

/// Keeps only participants whose mailbox has a live herder session. The rest
/// remain available as a count; `help:true` is the explicit full-roster path.
pub fn compact_members<'a>(members: impl IntoIterator<Item = &'a Member>) -> Value {
    let mut live = Vec::new();
    let mut total = 0;
    for member in members {
        total += 1;
        if member.session.as_deref().is_some_and(|session| !session.is_empty()) {
            live.push(member.from.clone());
        }
    }
    json!({"live": live, "other": total - live.len()})
}

/// Letters after `cursor`, else the unread ones for `me`, else the newest
/// ones. Paged reads go oldest first, so a long backlog is never marked read
/// before it was shown.
pub fn read_view(channel: &Channel, ask: Ask<'_>, now_ms: i64) -> Value {
    let by_tag = !ask.tags.is_empty();
    let newest = ask.newest || (ask.cursor.is_none() && (ask.me.is_none() || by_tag));
    let mut posts: Vec<&Post> = if ask.newest {
        events_after(channel, 0, now_ms)
    } else {
        match (ask.cursor, ask.me) {
            (Some(cursor), _) => events_after(channel, cursor, now_ms),
            (None, Some(me)) if !by_tag => unread_for(channel, me, now_ms),
            _ => events_after(channel, 0, now_ms),
        }
    };
    posts.retain(|post| visible_to(post, ask.me));
    if by_tag {
        posts.retain(|post| post.tag.is_some_and(|tag| ask.tags.contains(&tag)));
    }
    let quiet = |post: &Post| match post.tag {
        Some(Tag::Important) => false,
        tag => ask.mine || tag.is_some_and(Tag::folds),
    };
    let folds = |post: &Post| {
        !ask.all
            && !by_tag
            && quiet(post)
            && !ask.me.is_some_and(|me| calls_for(channel, post, me))
    };
    let page = paginate(&posts, &folds, ask.limit, newest);
    let known = ask.me.map_or(0, |me| read_mark(channel, me));
    let mut view = json!({
        "posts": page.shown.into_iter().map(letter_json).collect::<Vec<_>>(),
        "truncated": page.truncated,
        "cursor": page.last.unwrap_or(ask.cursor.unwrap_or(known)),
        "lastSeq": channel.last_seq,
        "members": channel.members.values().collect::<Vec<_>>(),
        "skippedLines": channel.skipped,
    });
    if let Some(folded) = folded_json(&page.folded) {
        view["folded"] = folded;
    }
    view
}

/// Preview does not join, bind a session, renew a role or advance the holder's cursor.
pub fn role_preview(channel: &Channel, role: &str, limit: usize, now_ms: i64) -> Value {
    let Some(holder) = super::channel::address::holder_of(channel, role) else {
        return json!({"posts":[],"warning":"No role holder"});
    };
    let posts: Vec<_> = unread_for(channel, &holder, now_ms).into_iter()
        .filter(|p| p.tag == Some(Tag::Important) && calls_for(channel, p, &holder))
        .take(limit).map(letter_json).collect();
    json!({"posts":posts})
}

/// Instructions and members are long: a reader gets them once, or on request.
pub fn needs_introduction(channel: &Channel, me: Option<&str>, help: bool) -> bool {
    help || !me.is_some_and(|me| channel.read.contains_key(me))
}

fn read_mark(channel: &Channel, me: &str) -> u64 {
    channel.read.get(me).copied().unwrap_or(0)
}

/// The read mark a view earns: none when `cursor` jumped over unread letters
/// for `me` or for everyone, or only some tags were shown. A letter that came
/// in a notice is read, and one to others is no loss.
pub fn read_line(channel: &Channel, ask: Ask<'_>, view: &Value, now_ms: i64, at: &str) -> Option<String> {
    let me = ask.me?;
    let concerns = |post: &Post| post.to.is_empty() || calls_for(channel, post, me);
    let page_start = view["posts"].as_array()
        .and_then(|posts| posts.first())
        .and_then(|post| post["seq"].as_u64());
    let skipped_unread = ask.newest && page_start.is_some_and(|first| {
        unread_for(channel, me, now_ms).into_iter().any(|post| post.seq < first && concerns(post))
    });
    let jumped = ask.cursor.is_some_and(|cursor| {
        unread_for(channel, me, now_ms).into_iter().any(|post| post.seq <= cursor && concerns(post))
    });
    if jumped || skipped_unread || !ask.tags.is_empty() {
        return None;
    }
    decide_read(channel, me, view["cursor"].as_u64(), at)
}

#[cfg(test)]
#[path = "mailbox_view_tests.rs"]
mod tests;
