//! The mail border of a project that bans accounts or models. A letter of an
//! agent that works in such a project to a member on a banned account or
//! model, or one the settings say nothing about, is not written: the caller
//! gets a warning that asks for the owner's word, and gets through with it
//! (`ownerSaid`). What herder cannot tell is its own fault, so every such
//! case is written to `mail-border.jsonl`. This keeps an agent from writing
//! by itself; it is no protection: an unaddressed letter and a letter of
//! herder's own go as before. Pure decisions first; `ask` reads and writes.

use super::{
    channel::{
        Channel,
        address::{find_project, holder_of, parse_address},
        fold, topic_for_workspace,
    },
    channel_store::ChannelStore,
    mailbox_address,
    worker_models::{self, Project, WorkerModels, allowed},
};
use serde_json::{Value, json};
use std::{fs::OpenOptions, io, io::Write, path::Path};

pub const CODE: &str = "owner_consent_needed";
const JOURNAL: &str = "mail-border.jsonl";

/// What the settings know about whom a call names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Facts {
    /// A member of the mail.
    pub member: String,
    pub account: Option<String>,
    /// The name of the place the member belongs to, as the lists name models.
    pub model: Option<String>,
    /// The session of the member, when it named one.
    pub session: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Verdict {
    Allowed,
    /// A project does not take the account, or does not use the model.
    Banned { project: String, model: bool },
    /// What the projects need to know about the member and herder cannot tell.
    Unknown(Vec<&'static str>),
}

/// A project that bans an account or a model.
pub fn bans(project: &Project) -> bool {
    !project.only_accounts.is_empty() || !project.except_accounts.is_empty() || !project.without.is_empty()
}

/// What the settings know about a member. Its account is named by its id or
/// by the harness of its session; its model by the place that lists it.
pub fn facts(models: &WorkerModels, member: &str, session: Option<&str>) -> Facts {
    let harness = session.and_then(|session| session.split_once(':')).map(|(harness, _)| harness);
    let account = allowed::account(models, member, None)
        .or_else(|| harness.and_then(|harness| allowed::account(models, harness, None)));
    let model = models.places.iter()
        .find(|(_, place)| place.members.iter().any(|known| known == member))
        .map(|(name, _)| name.clone());
    Facts { member: member.into(), account, model, session: session.map(str::to_owned) }
}

/// The parts of model names a project does not use, as `for_item` reads them.
fn banned_model(project: &Project, model: &str) -> bool {
    let name = model.to_lowercase();
    project.without.iter().any(|part| name.contains(&part.to_lowercase()))
}

/// What the sender's projects say about a recipient: banned in one of them,
/// else what one needs to know and herder cannot tell, else nothing.
pub fn judge(projects: &[(&str, &Project)], facts: &Facts) -> Verdict {
    for (topic, project) in projects {
        if facts.account.as_deref().is_some_and(|account| !allowed::permits(project, account)) {
            return Verdict::Banned { project: (*topic).into(), model: false };
        }
        if facts.model.as_deref().is_some_and(|model| banned_model(project, model)) {
            return Verdict::Banned { project: (*topic).into(), model: true };
        }
    }
    let mut missing = Vec::new();
    for (_, project) in projects {
        // A project that bans no account does not need to know one.
        let account = !project.only_accounts.is_empty() || !project.except_accounts.is_empty();
        if account && facts.account.is_none() && !missing.contains(&"account") {
            missing.push("account");
        }
        if !project.without.is_empty() && facts.model.is_none() && !missing.contains(&"model") {
            missing.push("model");
        }
    }
    if missing.is_empty() { Verdict::Allowed } else { Verdict::Unknown(missing) }
}

/// Why herder held a recipient back, in words. An account is shown without
/// its `/`, as every refusal text does.
pub fn reason(verdict: &Verdict, facts: &Facts) -> String {
    match verdict {
        Verdict::Allowed => String::new(),
        Verdict::Banned { project, model: false } => format!(
            "project {project} does not take {}",
            facts.account.as_deref().map_or(String::new(), |account| account.replace('/', " "))
        ),
        Verdict::Banned { project, model: true } => {
            format!("project {project} does not use {}", facts.model.as_deref().unwrap_or_default())
        }
        Verdict::Unknown(missing) => format!("herder does not know the {} of {}", missing.join(" or "), facts.member),
    }
}

/// Whether the topic shows `me` working in its project: a goal of its own, an
/// open item it filed or does, or a role it holds. A member that only joined
/// or wrote once works somewhere else.
pub fn works_in(channel: &Channel, me: &str) -> bool {
    !me.is_empty()
        && (channel.goals.contains_key(me)
            || channel.addresses.values().any(|address| address.holder.as_deref() == Some(me))
            || channel.tasks.values().any(|task| {
                task.goal.state.open() && (task.goal.from == me || task.assignee.as_deref() == Some(me))
            }))
}

/// Whether the call is made from inside the project: its folder holds `cwd`,
/// or one of its topics shows `me` working there. A topic is folded only when
/// its text names `me` at all.
fn made_in(store: &ChannelStore, topic: &str, project: &Project, cwd: Option<&str>, me: &str) -> bool {
    if cwd.is_some_and(|cwd| allowed::holds(topic, project, Path::new(cwd))) {
        return true;
    }
    if me.is_empty() {
        return false;
    }
    std::iter::once(topic)
        .chain(project.parts.iter().map(String::as_str))
        .filter_map(|name| store.topic_path(name))
        .filter_map(|path| std::fs::read_to_string(path).ok())
        .filter(|raw| raw.contains(&json!(me).to_string()))
        .map(|raw| fold(&raw))
        .any(|channel| works_in(&channel, me))
}

/// The channel of the project a `role@project` names. Every topic is read
/// only when the name is no topic of its own.
fn project_channel<'a>(
    store: &ChannelStore,
    project: &str,
    all: &'a mut Vec<(String, Channel)>,
) -> io::Result<Option<&'a Channel>> {
    if all.is_empty() {
        *all = mailbox_address::load_all(store, &store.topics()?)?;
    }
    let all: &[(String, Channel)] = all;
    let topic = find_project(all, project);
    Ok(topic.and_then(|topic| all.iter().find(|(name, _)| *name == topic)).map(|(_, channel)| channel))
}

/// Whom a call names, each with the name it used: a letter names every `to`
/// and, when it names nobody, the author of the letter it answers; an item
/// names its assignee. A `to` that reaches no member now has no facts: it is
/// left as it is, for whoever joins later.
fn named(
    store: &ChannelStore,
    models: &WorkerModels,
    name: &str,
    args: &Value,
) -> io::Result<Vec<(Option<String>, Option<Facts>)>> {
    let topic = args["topic"].as_str().map(str::to_owned)
        .or_else(|| args["cwd"].as_str().and_then(topic_for_workspace));
    let channel = topic.as_deref().and_then(|topic| store.topic_path(topic)).map(|path| store.read(&path)).transpose()?;
    let Some(channel) = channel else { return Ok(Vec::new()) };
    let member = |channel: &Channel, to: &str| {
        holder_of(channel, to).or_else(|| channel.members.contains_key(to).then(|| to.to_owned()))
    };
    let known = |channel: &Channel, member: String| {
        facts(models, &member, channel.members.get(&member).and_then(|member| member.session.as_deref()))
    };
    if name == "goal_set" {
        let assignee = args["assignee"].as_str().map(str::trim).filter(|assignee| !assignee.is_empty());
        let Some(assignee) = assignee else { return Ok(Vec::new()) };
        let mut all = Vec::new();
        let found = match parse_address(assignee) {
            Some((role, project)) => project_channel(store, &project, &mut all)?
                .and_then(|project| member(project, &role).map(|member| known(project, member))),
            None => member(&channel, assignee).map(|member| known(&channel, member)),
        };
        return Ok(found.map(|facts| (None, Some(facts))).into_iter().collect());
    }
    let mut named = Vec::new();
    let mut all = Vec::new();
    let addressed = args["to"].as_array().is_some_and(|list| !list.is_empty());
    for to in args["to"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        named.push((Some(to.to_owned()), match parse_address(to) {
            Some((role, project)) => project_channel(store, &project, &mut all)?
                .and_then(|channel| member(channel, &role).map(|member| known(channel, member))),
            None => member(&channel, to).map(|member| known(&channel, member)),
        }));
    }
    // A letter that names nobody wakes only the author of the letter it answers (`calls_for`).
    if !addressed && let Some(author) = args["replyTo"].as_u64().and_then(|seq| channel.posts.iter().find(|post| post.seq == seq)) {
        named.push((None, Some(known(&channel, author.from.clone()))));
    }
    Ok(named)
}

/// What the border held back. Nobody gets the call when `none` is set.
#[derive(Debug, Default, PartialEq)]
pub struct Border {
    held: Vec<(Facts, Verdict)>,
    none: bool,
}

impl Border {
    fn rows(&self) -> Vec<Value> {
        self.held.iter()
            .map(|(facts, verdict)| json!({"to": facts.member, "account": facts.account, "model": facts.model, "reason": reason(verdict, facts)}))
            .collect()
    }

    fn message(&self) -> String {
        let why: Vec<String> = self.held.iter().map(|(facts, verdict)| format!("{}: {}", facts.member, reason(verdict, facts))).collect();
        let others = if self.none { "" } else { "; the others got it" };
        format!(
            "owner_consent_needed: not sent to {}{others}. This project bans that account or model, or herder cannot tell, which is its own fault and is written down. \
Ask the owner first; with their word call again with ownerSaid set to what they said, in quotes. Herder writes the quote with what goes out.",
            why.join("; ")
        )
    }

    /// The answer when nothing goes out.
    pub fn warning(&self) -> Value {
        json!({"sent": false, "code": CODE, "effect": "none", "refused": self.rows(), "message": self.message(),
            "pass": {"ownerSaid": "<what the owner said, in quotes, after you asked them>"}})
    }

    /// Whether nobody gets the call.
    pub fn none(&self) -> bool {
        self.none
    }

    /// The call went out to the others: its receipt says who was left out.
    pub fn merge(&self, result: &mut Value) {
        result["code"] = json!(CODE);
        result["refused"] = json!(self.rows());
        result["message"] = json!(self.message());
    }
}

/// Appends one line to the journal of what herder could not tell. Best
/// effort: a journal that cannot be written stops no mail.
fn journal(store: &ChannelStore, line: Value) {
    let written = OpenOptions::new().create(true).append(true).open(store.root().join(JOURNAL))
        .and_then(|mut file| writeln!(file, "{line}"));
    if let Err(error) = written {
        crate::qlog!("mail_border: journal not written: {error}; {line}");
    }
}

/// Asks the border about a mailbox call. `args` lose what only the border
/// reads (`ownerSaid`, and `cwd` of a letter): the quote goes into the text.
/// `None`: the call goes on as it is.
pub fn ask(store: &ChannelStore, name: &str, args: &mut Value) -> io::Result<Option<Border>> {
    if !matches!(name, "mailbox_post" | "goal_set") {
        return Ok(None);
    }
    let cwd = args["cwd"].as_str().map(str::to_owned);
    let said = args.as_object_mut()
        .map(|fields| {
            if name == "mailbox_post" {
                fields.remove("cwd");
            }
            fields.remove("ownerSaid")
        })
        .flatten()
        .and_then(|said| said.as_str().map(str::trim).filter(|said| !said.is_empty()).map(str::to_owned));
    let (models, _) = worker_models::file::read(store);
    // Without a ban nothing is asked, whatever herder knows.
    if !models.mail_asks_owner {
        return Ok(None);
    }
    let me = super::mailbox_marks::without_code(args["me"].as_str().unwrap_or_default()).trim().to_owned();
    let projects: Vec<(&str, &Project)> = models.projects.iter()
        .filter(|(_, project)| bans(project) && project.mail_asks_owner != Some(false))
        .filter(|(topic, project)| made_in(store, topic, project, cwd.as_deref(), &me))
        .map(|(topic, project)| (topic.as_str(), project))
        .collect();
    if projects.is_empty() {
        return Ok(None);
    }
    if name == "mailbox_post" {
        mailbox_address::settle_topic(store, name, args)?;
    }
    let mut border = Border::default();
    let (mut kept, mut allowed) = (Vec::new(), 0);
    for (to, found) in named(store, &models, name, args)? {
        // A name that reaches no member now waits for whoever joins later: it goes out as it is.
        let Some(facts) = found else { kept.extend(to); allowed += 1; continue; };
        let verdict = judge(&projects, &facts);
        if verdict == Verdict::Allowed {
            allowed += 1;
            kept.extend(to);
        } else if !border.held.iter().any(|(known, _)| known.member == facts.member) {
            border.held.push((facts, verdict));
        }
    }
    if border.held.is_empty() {
        return Ok(None);
    }
    // What herder could not tell is written down, sent or not: it is repaired whatever the owner said.
    let (now_ms, names) = (super::now_ms(), projects.iter().map(|(topic, _)| *topic).collect::<Vec<_>>());
    for (facts, verdict) in &border.held {
        crate::qlog!("mail border held a letter to {}: {} ({} from {me}, sent: {})", facts.member, reason(verdict, facts), name, said.is_some());
        let Verdict::Unknown(missing) = verdict else { continue };
        journal(store, json!({
            "at": super::timestamp(now_ms), "atMs": now_ms, "me": me, "tool": name, "topic": args["topic"],
            "member": facts.member,
            "harness": facts.session.as_deref().and_then(|session| session.split_once(':')).map(|(harness, _)| harness),
            "session": facts.session, "missing": missing, "projects": names, "sent": said.is_some(),
        }));
    }
    let Some(said) = said else {
        if args.get("to").is_some() {
            args["to"] = json!(kept);
        }
        border.none = allowed == 0;
        return Ok(Some(border));
    };
    let text = args["text"].as_str().unwrap_or_default();
    args["text"] = json!(format!("The owner said: «{said}»\n{text}"));
    Ok(None)
}

#[cfg(test)]
#[path = "mail_border_tests.rs"]
mod tests;
