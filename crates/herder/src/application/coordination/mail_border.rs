//! The mail border of a project that bans accounts or models. What an agent
//! that works in such a project sends does not reach a member on a banned
//! account or model, or one the settings say nothing about: not a letter of
//! its own, nor herder's letter about an item it changes. The caller gets a
//! warning that asks for the owner's word, and gets through with it
//! (`ownerSaid`). Unknown recipients are written to `mail-border.jsonl`.
//! When the sender's project is unknown, the call continues with a warning
//! and `mail-border-sender-project.jsonl` records it without a guessed project.
//! This is an agreement, not protection. Herder's own hand-out jobs are
//! outside it, on both sides. Pure decisions first; `ask` reads and writes.

use super::{
    channel::{
        Channel,
        address::{AddressKind, Standing, find_project, holder_of, parse_address, standing},
        fold, topic_for_workspace,
    },
    channel_store::ChannelStore,
    goals, hand_out,
    mailbox::Context,
    mailbox_address,
    worker_models::{self, Project, WorkerModels, allowed},
};
use serde_json::{Value, json};
use std::{fs::OpenOptions, io, io::Write, path::Path};

pub const CODE: &str = "owner_consent_needed";
const JOURNAL: &str = "mail-border.jsonl";
const PROJECT_JOURNAL: &str = "mail-border-sender-project.jsonl";
const UNKNOWN_PROJECT: &str = "Herder cannot determine the sender's project; the call continues without applying project bans. Supply the sender's working folder in cwd.";
/// What the warning asks for, the same for every call.
const ASK: &str = "This project bans that account or model, or herder cannot tell, which is its own fault and is written down. \
Ask the owner first; with their word call again with ownerSaid set to what they said, in quotes. Herder writes the quote with what goes out.";

/// What the settings know about whom a call names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Facts {
    /// A member of the mail.
    pub member: String,
    pub account: Option<String>,
    /// The name of the place the member belongs to, as the lists name models, else the model id its harness recorded.
    pub model: Option<String>,
    /// The service of a member the settings name no account of: a harness of its own, or the provider of its recorded model.
    pub service: Option<String>,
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
    /// A letter that names nobody: everyone else in the topic can read it, and so many of them are held.
    Everyone { members: usize, banned: usize, unknown: usize },
}

/// A project that bans an account or a model.
pub fn bans(project: &Project) -> bool {
    !project.only_accounts.is_empty() || !project.except_accounts.is_empty() || !project.without.is_empty()
}

/// What the settings and the harness of a member know about it. Its account is
/// named by its id or by the harness of its session; its model by the place
/// that lists it. What the settings name not, the model id its harness
/// recorded for its session says (`session_record`): its start names the
/// account, its provider a service of its own.
pub fn facts(models: &WorkerModels, member: &str, session: Option<&str>, record: Option<&str>) -> Facts {
    let harness = session.and_then(|session| session.split_once(':')).map(|(harness, _)| harness);
    let by_settings = allowed::account(models, member, None)
        .or_else(|| harness.and_then(|harness| allowed::account(models, harness, None)));
    let (account, service) = by_settings.map_or_else(
        || record.map(|record| allowed::recorded(models, record)).unwrap_or((None, None)),
        |account| (Some(account), None),
    );
    let model = models.places.iter()
        .find(|(_, place)| place.members.iter().any(|known| known == member))
        .map(|(name, _)| name.clone())
        .or_else(|| record.map(str::to_owned));
    Facts { member: member.into(), account, model, service, session: session.map(str::to_owned) }
}

/// The parts of model names a project does not use, as `for_item` reads them.
fn banned_model(project: &Project, model: &str) -> bool {
    let name = model.to_lowercase();
    project.without.iter().any(|part| name.contains(&part.to_lowercase()))
}

/// What the sender's projects say about a recipient: banned in one of them,
/// else what one needs to know and herder cannot tell, else nothing.
pub fn judge(projects: &[(&str, &Project)], facts: &Facts) -> Verdict {
    // Herder's own hand-out job: herder started it where it runs, and the hand-out is herder's writing.
    if hand_out::is_hands(&facts.member) {
        return Verdict::Allowed;
    }
    for (topic, project) in projects {
        if facts.account.as_deref().is_some_and(|account| !allowed::permits(project, account)) {
            return Verdict::Banned { project: (*topic).into(), model: false };
        }
        if facts.model.as_deref().is_some_and(|model| banned_model(project, model)) {
            return Verdict::Banned { project: (*topic).into(), model: true };
        }
    }
    if !projects.iter().any(|(_, project)| bans(project)) {
        return Verdict::Allowed;
    }
    // A recorded standalone provider is a known service identity unless a
    // project distinguishes accounts within that service.
    let matches_service = |service: &str| projects.iter().any(|(_, project)| {
        project.only_accounts.iter().chain(&project.except_accounts)
            .any(|name| allowed::service(name) == service)
    });
    let mut missing = Vec::new();
    if facts.account.is_none() && facts.service.as_deref().is_none_or(matches_service) {
        missing.push("account");
    }
    if facts.model.is_none() {
        missing.push("model");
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
        Verdict::Everyone { members, banned, unknown } => format!(
            "a letter that names nobody can be read by all {members} members of {}: {banned} on an account or model your projects do not take, \
             {unknown} of an account or model herder does not know; name those it is for in `to`",
            facts.member.trim_start_matches('*')
        ),
    }
}

/// What the sender's projects say about a letter that names nobody: everyone
/// else in the topic can read it. `None` when each of them is allowed.
pub fn audience(topic: &str, projects: &[(&str, &Project)], readers: &[Facts]) -> Option<(Facts, Verdict)> {
    let (banned, unknown) = readers.iter().fold((0, 0), |(banned, unknown), facts| match judge(projects, facts) {
        Verdict::Allowed => (banned, unknown),
        Verdict::Unknown(_) => (banned, unknown + 1),
        _ => (banned + 1, unknown),
    });
    (banned + unknown > 0).then(|| (
        Facts { member: format!("*{topic}"), account: None, model: None, service: None, session: None },
        Verdict::Everyone { members: readers.len(), banned, unknown },
    ))
}

/// Current work in a project: an open personal goal, a live role or an
/// assigned open item. Filing an item for somebody else is not working there.
pub fn works_in(channel: &Channel, me: &str, now_ms: i64) -> bool {
    !me.is_empty()
        && (channel.goals.values().any(|goal| goal.from == me && goal.state.open())
            || channel.addresses.values().any(|address| {
                address.kind == AddressKind::Role && address.holder.as_deref() == Some(me)
                    && standing(address, now_ms) == Standing::Live
            })
            || channel.tasks.values().any(|task| {
                task.goal.state.open() && task.assignee.as_deref() == Some(me)
            }))
}

struct ProjectEvidence<'a> {
    topic: &'a str,
    project: &'a Project,
    folder_matches: bool,
    /// None means a project's topics could not be read.
    works: Option<bool>,
}

/// Prefer the explicit folder over activity; without one, an unreadable topic
/// or more than one project with current work makes the project unknown.
fn choose_project<'a>(folder_named: bool, evidence: &[ProjectEvidence<'a>]) -> Option<(&'a str, &'a Project)> {
    let mut candidates = Vec::new();
    for entry in evidence {
        let matches = if folder_named { entry.folder_matches } else { entry.works? };
        if matches {
            candidates.push((entry.topic, entry.project));
        }
    }
    match candidates.as_slice() {
        [one] => Some(*one),
        _ => None,
    }
}

/// Read the project's topics; a missing topic is empty, while an unreadable
/// topic makes the sender's project unknown rather than inventing a match.
fn made_in(store: &ChannelStore, topic: &str, project: &Project, me: &str, now_ms: i64) -> io::Result<bool> {
    if me.is_empty() {
        return Ok(false);
    }
    for name in std::iter::once(topic).chain(project.parts.iter().map(String::as_str)) {
        let path = store.topic_path(name).ok_or_else(|| io::Error::other("invalid project topic"))?;
        let raw = match std::fs::read_to_string(path) {
            Ok(raw) => raw,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        if raw.contains(&json!(me).to_string()) && works_in(&fold(&raw), me, now_ms) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// An explicit working folder wins. Without one, look for actual current work
/// across all projects, including those without bans; never use the recipient's
/// topic or a historical filing as proof of the sender's project.
fn sender_project<'a>(
    store: &ChannelStore, models: &'a WorkerModels, cwd: Option<&str>, me: &str, now_ms: i64,
) -> Option<(&'a str, &'a Project)> {
    let cwd = cwd.filter(|cwd| !cwd.trim().is_empty());
    let evidence = models.projects.iter().map(|(topic, project)| {
        let (folder_matches, works) = match cwd {
            Some(cwd) => (allowed::holds(topic, project, Path::new(cwd)), None),
            None => (false, made_in(store, topic, project, me, now_ms).ok()),
        };
        ProjectEvidence { topic, project, folder_matches, works }
    }).collect::<Vec<_>>();
    choose_project(cwd.is_some(), &evidence)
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

/// The member a name reaches: the holder of a role or an alias, else the member of that id.
fn member(channel: &Channel, to: &str) -> Option<String> {
    holder_of(channel, to).or_else(|| channel.members.contains_key(to).then(|| to.to_owned()))
}

/// What the settings and the harness of a member of a topic know about it.
fn known(models: &WorkerModels, channel: &Channel, member: &str) -> Facts {
    let session = channel.members.get(member).and_then(|member| member.session.as_deref());
    let record = session.and_then(crate::adapters::session_record::read);
    facts(models, member, session, record.as_deref())
}

/// The member a name reaches, with what the sender's projects say about it.
/// A bare name is of this topic; `role@project` is of the project's topic.
fn found(
    store: &ChannelStore,
    channel: &Channel,
    models: &WorkerModels,
    projects: &[(&str, &Project)],
    all: &mut Vec<(String, Channel)>,
    to: &str,
) -> io::Result<Option<(Facts, Verdict)>> {
    let found = match parse_address(to) {
        Some((role, project)) => project_channel(store, &project, all)?
            .and_then(|channel| member(channel, &role).map(|member| known(models, channel, &member))),
        None => member(channel, to).map(|member| known(models, channel, &member)),
    };
    Ok(found.map(|facts| {
        let verdict = judge(projects, &facts);
        (facts, verdict)
    }))
}

#[derive(Default)]
struct Named {
    recipients: Vec<(Option<String>, Facts, Verdict)>,
    /// The broadcast warning is summarized by topic, but the journal needs
    /// one repairable identity for each reader with missing facts.
    unknown_readers: Vec<(Facts, Vec<&'static str>)>,
}

/// Whom a call reaches, with the name it used and what the sender's projects
/// say. Unresolved addresses need consent too, including roles without holders.
fn named(
    store: &ChannelStore,
    models: &WorkerModels,
    projects: &[(&str, &Project)],
    name: &str,
    args: &Value,
    ctx: &Context,
) -> io::Result<Named> {
    let topic = match name {
        "goal_set" => goals::pick_topic(args["topic"].as_str(), args["cwd"].as_str()).map_err(io::Error::other)?,
        _ => args["topic"].as_str().map(str::to_owned)
            .or_else(|| args["cwd"].as_str().and_then(topic_for_workspace)),
    };
    let channel = topic.as_deref().and_then(|topic| store.topic_path(topic)).map(|path| store.read(&path)).transpose()?;
    let (Some(topic), Some(channel)) = (topic, channel) else { return Ok(Named::default()) };
    let one = |to: Option<String>, label: &str, found: Option<(Facts, Verdict)>| {
        let (facts, verdict) = found.unwrap_or_else(|| {
            let facts = Facts { member: label.into(), account: None, model: None, service: None, session: None };
            let verdict = judge(projects, &facts);
            (facts, verdict)
        });
        (to, facts, verdict)
    };
    let mut all = Vec::new();
    let mut named = Named::default();
    if name == "goal_set" {
        // Herder's letters about the item are written by the call itself: the decision is made once more here, on the topic as it is now.
        let Ok(item) = super::refusal::arguments::<goals::SetArgs>(args.clone()) else { return Ok(named) };
        if !item.shared() {
            return Ok(named);
        }
        let decision = goals::item_decision(store, &channel, &topic, &item, ctx).map_err(io::Error::other)?;
        for to in decision.reached.iter().filter(|to| to.as_str() != item.me()) {
            named.recipients.push(one(None, to, found(store, &channel, models, projects, &mut all, to)?));
        }
        return Ok(named);
    }
    let addressed = args["to"].as_array().is_some_and(|list| !list.is_empty());
    for to in args["to"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        named.recipients.push(one(Some(to.to_owned()), to, found(store, &channel, models, projects, &mut all, to)?));
    }
    // A letter that names nobody lies open to everyone else in the topic (`mailbox_read`).
    let me = super::mailbox_marks::without_code(args["me"].as_str().unwrap_or_default()).trim();
    if !addressed {
        let readers = channel.members.values().filter(|member| member.from != me)
            .map(|member| known(models, &channel, &member.from)).collect::<Vec<_>>();
        if let Some((facts, verdict)) = audience(&topic, projects, &readers) {
            named.recipients.push((None, facts, verdict));
            named.unknown_readers = readers.into_iter().filter_map(|reader| match judge(projects, &reader) {
                Verdict::Unknown(missing) => Some((reader, missing)),
                _ => None,
            }).collect();
        }
    }
    Ok(named)
}

/// What the border held back. Nobody gets the call when `none` is set.
#[derive(Debug, Default, PartialEq)]
pub struct Border {
    held: Vec<(Facts, Verdict)>,
    none: bool,
    /// Herder's letters are written by the call itself, so nothing else of it changed either.
    item: bool,
    /// The call goes on with a warning when the sender's project is unknown.
    project_unknown: bool,
}

impl Border {
    fn rows(&self) -> Vec<Value> {
        self.held.iter()
            .map(|(facts, verdict)| json!({"to": facts.member, "account": facts.account, "model": facts.model, "reason": reason(verdict, facts)}))
            .collect()
    }

    fn message(&self) -> String {
        let why: Vec<String> = self.held.iter().map(|(facts, verdict)| format!("{}: {}", facts.member, reason(verdict, facts))).collect();
        if self.item {
            return format!("owner_consent_needed: nothing is changed, since herder would write to {}. {ASK}", why.join("; "));
        }
        let partial = if self.none { "" } else { "; the others got it" };
        let retry = if self.none { "" } else { " On retry, address only the held recipients and use a fresh nonce." };
        format!("owner_consent_needed: not sent to {}{partial}. {ASK}{retry}", why.join("; "))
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
        if self.project_unknown {
            result["mailBorderWarning"] = json!(UNKNOWN_PROJECT);
        } else {
            result["code"] = json!(CODE);
            result["refused"] = json!(self.rows());
            result["message"] = json!(self.message());
        }
    }
}

/// Appends one line to the journal of what herder could not tell. Best
/// effort: a journal that cannot be written stops no mail.
fn journal(store: &ChannelStore, file: &str, line: Value) {
    let written = OpenOptions::new().create(true).append(true).open(store.root().join(file))
        .and_then(|mut file| writeln!(file, "{line}"));
    if let Err(error) = written {
        crate::qlog!("mail_border: journal not written: {error}; {line}");
    }
}

/// Asks the border about a mailbox call. `args` lose what only the border
/// reads (`ownerSaid`, and `cwd` of a letter): the quote goes with the words
/// of the caller. `None`: the call goes on as it is.
pub fn ask(store: &ChannelStore, name: &str, args: &mut Value, ctx: &Context) -> io::Result<Option<Border>> {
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
    // Herder's hand-out writes on herder's own behalf, and its jobs are herder's own.
    if hand_out::is_hands(&me) {
        return Ok(None);
    }
    let Some((topic, project)) = sender_project(store, &models, cwd.as_deref(), &me, ctx.now_ms) else {
        crate::qlog!("mail border: {UNKNOWN_PROJECT} ({name} from {me})");
        journal(store, PROJECT_JOURNAL, json!({
            "at": ctx.at, "atMs": ctx.now_ms, "me": me, "tool": name, "topic": args["topic"],
            "missing": ["sender_project"], "message": UNKNOWN_PROJECT,
        }));
        return Ok(Some(Border { project_unknown: true, ..Border::default() }));
    };
    if !bans(project) || project.mail_asks_owner == Some(false) {
        return Ok(None);
    }
    let projects = [(topic, project)];
    if name == "mailbox_post" {
        mailbox_address::settle_topic(store, name, args)?;
    }
    let mut border = Border { item: name == "goal_set", ..Border::default() };
    let (mut kept, mut allowed) = (Vec::new(), 0);
    let Named { recipients, unknown_readers } = named(store, &models, &projects, name, args, ctx)?;
    for (to, facts, verdict) in recipients {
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
    }
    let unknown = border.held.iter().filter_map(|(facts, verdict)| match verdict {
        Verdict::Unknown(missing) => Some((facts, missing)),
        _ => None,
    });
    for (facts, missing) in unknown.chain(unknown_readers.iter().map(|(facts, missing)| (facts, missing))) {
        journal(store, JOURNAL, json!({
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
        // Herder's letters about an item are written inside the call: one held reader holds the whole change.
        border.none = border.item || allowed == 0;
        return Ok(Some(border));
    };
    // The owner's word goes with the caller's own: the text of a letter or an item, else the note it leaves.
    let quote = |words: &str| format!("The owner said: «{said}»\n{words}");
    if name == "mailbox_post" || args["text"].is_string() {
        args["text"] = json!(quote(args["text"].as_str().unwrap_or_default()));
    } else {
        args["note"] = json!(quote(args["note"].as_str().unwrap_or_default()));
    }
    Ok(None)
}

#[cfg(test)]
#[path = "mail_border_tests.rs"]
mod tests;
