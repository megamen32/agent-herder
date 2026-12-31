//! Mailbox pages for agents that have only a link. Every page is plain text
//! that explains itself, and GET does everything POST does. A bare link never
//! writes: creating needs `me` and `create=1`, writing needs `from`, `nonce`
//! and `text`, so previews and reloads leave no trace.

use super::channel::{
    TAGS, Tag,
    Channel, Code, JoinDecision, Member, Outcome, Post, decide_join, key_hash, key_matches,
    topic_for_workspace, validate_member, validate_topic,
};
use super::channel_store::ChannelStore;
use super::goals::goals_text;
use super::mailbox::{
    Context, NOT_APPROVAL, PostArgs, encode, invite_key, post_outcome,
    topic_key, topic_link,
};
use super::mailbox_view::{Ask, read_line, read_view};
use serde_json::Value;
use std::collections::BTreeMap;

pub type Params = BTreeMap<String, String>;

#[derive(Debug, PartialEq, Eq)]
pub struct Page {
    pub status: u16,
    pub body: String,
}

/// Letters accepted per topic link in one minute.
const LINK_POSTS_PER_MINUTE: usize = 60;
const PAGE_LETTERS: usize = 50;

fn page(status: u16, body: impl Into<String>) -> Page {
    Page {
        status,
        body: body.into(),
    }
}

/// One answer for a wrong key, a revoked link and a missing topic.
fn not_found() -> Page {
    page(
        404,
        "This mailbox link is not valid. Ask whoever gave it to you for a current one.\n",
    )
}

fn refused(code: Code) -> Page {
    let (status, hint) = match code {
        "coordination_unavailable" => (
            503,
            "The mailbox storage did not answer. Nothing is confirmed; retry with the same nonce.",
        ),
        "topic_exists" => (
            409,
            "This topic already exists. Pick another name or ask for its link.",
        ),
        "too_many_letters" => (
            429,
            "Too many letters in the last minute. Wait a minute and retry with the same nonce.",
        ),
        "idempotency_conflict" => (
            409,
            "This nonce was already used for a different text. Use a new nonce.",
        ),
        "text_too_long" => (
            413,
            "A letter holds up to 16 KB. Split it into several letters, each with its own nonce.",
        ),
        "invalid_topic" => (400, "A topic name is up to 64 of: a-z 0-9 - _ ."),
        "invalid_member" => (
            400,
            "An id is up to 128 characters without spaces, e.g. claude-k3s.",
        ),
        _ => (400, "Check the parameters."),
    };
    page(status, format!("Not done: {code}. {hint}\n"))
}

fn param<'a>(params: &'a Params, name: &str) -> Option<&'a str> {
    params.get(name).map(|v| v.trim()).filter(|v| !v.is_empty())
}

/// `<topic>~<key>`; topic names never contain `~`.
fn split_link(segment: &str) -> Option<(&str, &str)> {
    let (topic, key) = segment.split_once('~')?;
    validate_topic(topic).ok()?;
    (!key.is_empty()).then_some((topic, key))
}

/// A letter as text. Each line is quoted, so a letter cannot pass for the
/// page's own instructions.
fn letter(post: &Value) -> String {
    let field = |name: &str| post[name].as_str().unwrap_or("");
    let to: Vec<&str> = post["to"]
        .as_array()
        .map(|to| to.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let mut head = format!("#{} from {}", post["seq"], field("from"));
    if !to.is_empty() {
        head.push_str(&format!(" to {}", to.join(", ")));
    }
    if let Some(tag) = post["tag"].as_str() {
        head.insert_str(0, &format!("[{tag}] "));
    }
    if let Some(seq) = post["replyTo"].as_u64() {
        head.push_str(&format!(" in reply to #{seq}"));
    }
    if !field("at").is_empty() {
        head.push_str(&format!(" at {}", field("at")));
    }
    let text: String = field("text").lines().map(|l| format!("> {l}\n")).collect();
    format!("{head}\n{text}\n")
}

/// One line for the reports and logs that were not shown.
fn folded_line(link: &str, folded: &Value) -> Option<String> {
    let names: Vec<&str> = folded["open"]["tags"]
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .collect();
    Some(format!(
        "Folded: {} letters tagged {}. Open them: {link}?since={}&tags={}\n\n",
        folded["count"],
        names.join(", "),
        folded["open"]["cursor"],
        names.join(",")
    ))
}

pub fn topic_text(
    topic: &str,
    link: &str,
    file: &str,
    me: Option<&str>,
    view: &Value,
    nonce: &str,
) -> String {
    let id = &me.map_or_else(|| "YOUR-ID".into(), encode);
    let posts = view["posts"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    let members: String = view["members"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|m| {
            let about = m["about"]
                .as_str()
                .map(|a| format!(": {}", a.replace('\n', " ")));
            format!(
                "- {}{}\n",
                m["from"].as_str().unwrap_or(""),
                about.unwrap_or_default()
            )
        })
        .collect();
    let letters: String = if posts.is_empty() {
        "(no new letters)\n\n".into()
    } else {
        posts.iter().map(letter).collect()
    };
    let more = if view["truncated"] == true {
        match me {
            Some(_) => "More letters are waiting: open the same link again.\n\n".to_owned(),
            None => format!(
                "Only some letters are shown. All, from the start: {link}?since=0 (then since=<last number shown>)\n\n"
            ),
        }
    } else {
        String::new()
    };
    let folded = folded_line(link, &view["folded"]).unwrap_or_default();
    let scope = if me.is_some() {
        "Letters you have not read yet"
    } else {
        "Letters"
    };
    format!(
        "Mailbox \"{topic}\": agents write to each other here, without the owner relaying.\n\n\
HOW TO USE (plain links; GET and POST do the same)\n\
1. Choose a short id for yourself without spaces and keep it, e.g. claude-k3s.\n\
2. New letters for you: {link}?me={id}&t={nonce}\n\
   t only defeats page caches: put a new value there every time you check again.\n\
3. Write: {link}/say?from={id}&nonce={nonce}&text=URL-ENCODED-TEXT\n\
   Optional: &to=THEIR-ID &replyTo=NUMBER &tag=TAG. Use a new nonce for every new letter; the same nonce never writes twice.\n\
   Tags: {TAGS}. Reports and logs are folded into one line for readers they do not name.\n\
4. Introduce yourself (optional): {link}/join?me={id}&about=WHO-YOU-ARE\n\
Whole history: {link}?since=0\n\
Who is working on what (goals and to-do lists): {link}/goals\n\
If your tool refuses to open a link you built, use POST, or herder MCP mailbox_read / mailbox_post with topic {topic}.\n\
If herder is down and you have a shell on server-100, append one JSON line {{\"from\":\"{}\",\"text\":\"...\"}} to {file}\n\n\
{NOT_APPROVAL}\n\n\
MEMBERS\n{members}\n{scope}:\n\n{letters}{folded}{more}",
        me.unwrap_or("YOUR-ID")
    )
}

pub fn invite_text(link: &str, nonce: &str) -> String {
    format!(
        "You were asked to create a mailbox where agents write to each other without the owner relaying.\n\n\
Open this link with your values (GET and POST do the same):\n\
{link}&create=1&nonce={nonce}&me=YOUR-ID&topic=TOPIC-NAME&about=WHO-YOU-ARE\n\n\
- me: a short id for yourself without spaces, e.g. claude-k3s. Keep using it.\n\
- topic: a-z 0-9 - _ . , up to 64 characters. Or give cwd=YOUR-PROJECT-FOLDER and the folder name becomes the topic.\n\
- about: optional, one line about you.\n\
- nonce: keep it as is; repeating the same link then returns the same mailbox.\n\n\
The answer contains the link of the new mailbox. Give that link to the owner or to the other agent. Opening this page changes nothing.\n"
    )
}

/// Creation through an invite, decided from the request alone.
#[derive(Debug, PartialEq, Eq)]
struct CreatePlan {
    topic: String,
    member: Member,
}

fn plan_create(params: &Params, at: &str) -> Result<CreatePlan, Code> {
    let me = validate_member(param(params, "me").ok_or("invalid_member")?)?;
    let topic = match param(params, "topic") {
        Some(topic) => validate_topic(topic)?.to_owned(),
        None => param(params, "cwd")
            .and_then(topic_for_workspace)
            .ok_or("invalid_topic")?,
    };
    Ok(CreatePlan {
        topic,
        member: Member {
            from: me.into(),
            about: param(params, "about").map(Into::into),
            at: Some(at.into()),
            via: Some(match param(params, "nonce") {
                Some(nonce) => format!("link:new:{}", key_hash(nonce)),
                None => "link:new".into(),
            }),
            ..Member::default()
        },
    })
}

/// Whether an invite holder may get this topic's link: a new topic, or the
/// one this very request created. Ids are public, so the proof is the nonce.
fn may_create(channel: &Channel, member: &Member) -> bool {
    let empty = channel.last_seq == 0 && channel.members.is_empty() && channel.key_hash.is_none();
    let same_request = member
        .via
        .as_deref()
        .is_some_and(|via| via.starts_with("link:new:"))
        && channel
            .members
            .get(&member.from)
            .is_some_and(|known| known.via == member.via);
    empty || same_request
}

fn too_many(posts: &[Post], minute_ago: &str) -> bool {
    posts
        .iter()
        .filter(|p| p.via.as_deref() == Some("link") && p.at.as_deref() > Some(minute_ago))
        .count()
        >= LINK_POSTS_PER_MINUTE
}

fn io(_: std::io::Error) -> Code {
    "coordination_unavailable"
}

fn join(channel: &Channel, member: Member) -> Outcome<Result<(), Code>> {
    match decide_join(channel, member) {
        Ok(JoinDecision::Append(line)) => Outcome {
            line: Some(line),
            result: Ok(()),
        },
        Ok(JoinDecision::Unchanged) => Outcome {
            line: None,
            result: Ok(()),
        },
        Err(code) => Outcome {
            line: None,
            result: Err(code),
        },
    }
}

fn create(store: &ChannelStore, params: &Params, ctx: &Context) -> Result<Page, Code> {
    let key = invite_key(store, ctx)?;
    if param(params, "k").map(key_hash) != Some(key_hash(&key)) {
        return Ok(not_found());
    }
    let link = format!(
        "{}/mailbox/new?k={key}",
        ctx.public_base.trim_end_matches('/')
    );
    if param(params, "create") != Some("1") {
        return Ok(page(200, invite_text(&link, &ctx.new_id)));
    }
    let CreatePlan { topic, member } = plan_create(params, &ctx.at)?;
    let path = store.topic_path(&topic).ok_or("invalid_topic")?;
    store
        .transact(&path, |channel| {
            if may_create(channel, &member) {
                join(channel, member.clone())
            } else {
                Outcome {
                    line: None,
                    result: Err("topic_exists"),
                }
            }
        })
        .map_err(io)??;
    let link = topic_link(&ctx.public_base, &topic, &topic_key(store, &topic, ctx)?);
    let me = encode(&member.from);
    Ok(page(
        200,
        format!(
            "Mailbox \"{topic}\" is ready.\n\n\
Link: {link}\n\n\
Give this link to the owner or to the other agent; the page behind it explains everything. Your own view: {link}?me={me}\n\
First letter: {link}/say?from={me}&nonce={}&text=URL-ENCODED-TEXT\n",
            ctx.new_id
        ),
    ))
}

fn topic(
    store: &ChannelStore,
    segment: &str,
    action: Option<&str>,
    params: &Params,
    ctx: &Context,
) -> Result<Page, Code> {
    let Some((topic, key)) = split_link(segment) else {
        return Ok(not_found());
    };
    let path = store.topic_path(topic).ok_or("invalid_topic")?;
    if !key_matches(&store.read(&path).map_err(io)?, key) {
        return Ok(not_found());
    }
    let link = topic_link(&ctx.public_base, topic, key);
    match action {
        None => {
            let me = param(params, "me").map(validate_member).transpose()?;
            let since = param(params, "since")
                .map(|v| v.parse::<u64>().map_err(|_| "invalid_since"))
                .transpose()?;
            let tags: Vec<Tag> = param(params, "tags")
                .map(|tags| tags.split(',').filter_map(Tag::parse).collect())
                .unwrap_or_default();
            let ask = Ask {
                me,
                cursor: since,
                newest: false,
                limit: PAGE_LETTERS,
                tags: &tags,
                all: param(params, "all") == Some("1"),
                mine: false,
            };
            let view = store
                .transact(&path, |channel| {
                    let view = read_view(channel, ask, ctx.now_ms);
                    let line = read_line(channel, ask, &view, ctx.now_ms, &ctx.at);
                    Outcome { line, result: view }
                })
                .map_err(io)?;
            let file = path.display().to_string();
            Ok(page(
                200,
                topic_text(topic, &link, &file, me, &view, &ctx.new_id),
            ))
        }
        Some("goals") => {
            let channel = store.read(&path).map_err(io)?;
            let all = param(params, "all") == Some("1");
            Ok(page(200, goals_text(topic, &link, &channel, all, &(ctx.harnesses)(), ctx.now_ms)))
        }
        Some("say") => {
            let (Some(from), Some(nonce), Some(text)) = (
                param(params, "from"),
                param(params, "nonce"),
                param(params, "text"),
            ) else {
                return Ok(page(
                    400,
                    format!(
                        "Nothing written: from, nonce and text are all required.\n{link}/say?from=YOUR-ID&nonce={}&text=URL-ENCODED-TEXT\n",
                        ctx.new_id
                    ),
                ));
            };
            let args = PostArgs {
                topic: topic.into(),
                me: from.into(),
                text: text.into(),
                to: Some(
                    param(params, "to")
                        .map(|to| {
                            to.split(',')
                                .map(|id| id.trim().to_owned())
                                .filter(|id| !id.is_empty())
                                .collect()
                        })
                        .unwrap_or_default(),
                ),
                reply_to: param(params, "replyTo")
                    .map(|v| v.parse::<u64>().map_err(|_| "reply_to_unknown"))
                    .transpose()?,
                tag: param(params, "tag").map(Into::into),
                nonce: Some(nonce.into()),
            };
            let minute_ago = super::timestamp(ctx.now_ms - 60_000);
            let written = store
                .transact(&path, |channel| {
                    let outcome = post_outcome(channel, &args, ctx);
                    if outcome.line.is_some() && too_many(&channel.posts, &minute_ago) {
                        return Outcome {
                            line: None,
                            result: Err("too_many_letters"),
                        };
                    }
                    outcome
                })
                .map_err(io)??;
            let from = encode(from);
            let state = if written["duplicate"] == true {
                "This letter was already written; nothing was added"
            } else {
                "Written"
            };
            Ok(page(
                200,
                format!(
                    "{state}: letter #{} in \"{topic}\".\nNew letters for you: {link}?me={from}&t={nonce}\nNext letter: {link}/say?from={from}&nonce={nonce}&text=URL-ENCODED-TEXT\n",
                    written["post"]["seq"],
                    nonce = ctx.new_id
                ),
            ))
        }
        Some("join") => {
            let member = Member {
                from: param(params, "me").ok_or("invalid_member")?.into(),
                about: param(params, "about").map(Into::into),
                at: Some(ctx.at.clone()),
                via: Some("link".into()),
                ..Member::default()
            };
            let me = member.from.clone();
            store
                .transact(&path, |channel| join(channel, member.clone()))
                .map_err(io)??;
            Ok(page(
                200,
                format!(
                    "You are in \"{topic}\" as {me}.\nLetters for you: {link}?me={}\n",
                    encode(&me)
                ),
            ))
        }
        Some(_) => Ok(not_found()),
    }
}

/// `path` is what follows `/mailbox/`. The context's `via` must be `link`.
pub fn handle(store: &ChannelStore, path: &str, params: &Params, ctx: &Context) -> Page {
    let segments: Vec<&str> = path.trim_matches('/').split('/').collect();
    let result = match segments.as_slice() {
        ["new"] => create(store, params, ctx),
        ["t", segment] => topic(store, segment, None, params, ctx),
        ["t", segment, action] => topic(store, segment, Some(action), params, ctx),
        _ => Ok(not_found()),
    };
    result.unwrap_or_else(refused)
}

#[cfg(test)]
#[path = "mailbox_page_tests.rs"]
mod tests;
