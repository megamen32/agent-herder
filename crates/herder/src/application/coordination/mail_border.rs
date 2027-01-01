//! The mail border of a project that bans accounts or models. What an agent
//! that works in such a project sends does not reach a member on a banned
//! account or model, or one the settings say nothing about: not a letter of
//! its own, nor herder's letter about an item it changes. The caller gets a
//! warning that asks for the owner's word, and gets through with it
//! (`ownerSaid`). Unknown recipients go into `mail-border.jsonl`. If the
//! sender's project is unclear, the call proceeds with a warning in the
//! receipt and service log. This is a convention, not a protection.
//! Herder's own hand-out jobs are outside it on both sides.

use super::{
    channel::{
        Channel,
        address::{find_project, holder_of, parse_address},
        fold,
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
const UNKNOWN_PROJECT: &str = "Herder cannot determine the sender's project, so no project mail policy was applied. \
Include your working folder in `cwd` on future calls.";
type ProjectRef<'a> = (&'a str, &'a Project);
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
    /// What the project needs to know about the member and herder cannot tell.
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

/// What the sender's project says about a recipient: banned, unknown, or allowed.
fn judge((topic, project): ProjectRef<'_>, facts: &Facts) -> Verdict {
    // Herder's own hand-out job: herder started it where it runs, and the hand-out is herder's writing.
    if hand_out::is_hands(&facts.member) {
        return Verdict::Allowed;
    }
    if facts.account.as_deref().is_some_and(|account| !allowed::permits(project, account)) {
        return Verdict::Banned { project: topic.into(), model: false };
    }
    if facts.model.as_deref().is_some_and(|model| banned_model(project, model)) {
        return Verdict::Banned { project: topic.into(), model: true };
    }
    if !bans(project) {
        return Verdict::Allowed;
    }
    // A recorded standalone provider is a known service identity unless the
    // project distinguishes accounts within that service.
    let matches_service = |service: &str| {
        project.only_accounts.iter().chain(&project.except_accounts)
            .any(|name| allowed::service(name) == service)
    };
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
            "a letter that names nobody can be read by all {members} members of {}: {banned} on an account or model your project does not take, \
             {unknown} of an account or model herder does not know; name those it is for in `to`",
            facts.member.trim_start_matches('*')
        ),
    }
}

/// What the sender's project says about a letter that names nobody: everyone
/// else in the topic can read it. `None` when each of them is allowed.
fn audience(topic: &str, project: ProjectRef<'_>, readers: &[Facts]) -> Option<(Facts, Verdict)> {
    let (banned, unknown) = readers.iter().fold((0, 0), |(banned, unknown), facts| match judge(project, facts) {
        Verdict::Allowed => (banned, unknown),
        Verdict::Unknown(_) => (banned, unknown + 1),
        _ => (banned + 1, unknown),
    });
    (banned + unknown > 0).then(|| (
        Facts { member: format!("*{topic}"), account: None, model: None, service: None, session: None },
        Verdict::Everyone { members: readers.len(), banned, unknown },
    ))
}

/// Whether the topic shows `me` working in its project: a goal of its own in
/// hand (kept under the member's name, or by its id since personal goals got
/// their own streams), an open item it filed or does, or a role it holds. A
/// member that only joined, wrote once or finished there works somewhere else.
pub fn works_in(channel: &Channel, me: &str) -> bool {
    !me.is_empty()
        && (channel.goals.values().any(|goal| goal.from == me && goal.state.open())
            || channel.addresses.values().any(|address| address.holder.as_deref() == Some(me))
            || channel.tasks.values().any(|task| {
                task.goal.state.open() && (task.goal.from == me || task.assignee.as_deref() == Some(me))
            }))
}

/// No match can fall back to another source of evidence. Multiple matches cannot
/// be treated as no match or resolved by the order of the project settings.
#[derive(Debug, PartialEq, Eq)]
struct AmbiguousProject;

fn only_project<'a>(
    mut candidates: impl Iterator<Item = ProjectRef<'a>>,
) -> Result<Option<ProjectRef<'a>>, AmbiguousProject> {
    let first = candidates.next();
    if candidates.next().is_some() {
        Err(AmbiguousProject)
    } else {
        Ok(first)
    }
}

fn workspace_project<'a>(
    models: &'a WorkerModels,
    cwd: &Path,
) -> Result<Option<ProjectRef<'a>>, AmbiguousProject> {
    let projects = || models.projects.iter().map(|(topic, project)| (topic.as_str(), project));
    let folders = projects().filter(|(_, project)| {
        project.folder.as_deref().is_some_and(|folder| cwd.starts_with(folder))
    });
    if let Some(project) = only_project(folders)? {
        return Ok(Some(project));
    }
    // The usual workspace-name convention also works for a checkout on another host.
    only_project(projects().filter(|(topic, project)| allowed::holds(topic, project, cwd)))
}

/// A topic is folded only when its text names the sender at all.
fn topic_shows_work(store: &ChannelStore, topic: &str, me: &str, quoted_me: &str) -> io::Result<bool> {
    let Some(path) = store.topic_path(topic) else { return Ok(false) };
    match std::fs::read(path) {
        Ok(bytes) => {
            let raw = String::from_utf8_lossy(&bytes);
            Ok(raw.contains(quoted_me) && works_in(&fold(&raw), me))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// Pick the sender's current project before looking at any bans. A declared
/// workspace speaks first; an explicit topic needs evidence of the sender
/// working there, not just membership. Otherwise only sole active work proves
/// a project. A destination supplied by `role@project` is not a source hint.
fn sender_project<'a>(
    store: &ChannelStore,
    models: &'a WorkerModels,
    cwd: Option<&Path>,
    topic: Option<&str>,
    me: &str,
) -> Option<ProjectRef<'a>> {
    if let Some(cwd) = cwd
        && let Some(project) = workspace_project(models, cwd).ok()?
    {
        return Some(project);
    }
    let quoted_me = json!(me).to_string();
    let projects = || models.projects.iter().map(|(topic, project)| (topic.as_str(), project));
    if let Some(topic) = topic
        && let Some(project) = only_project(projects().filter(|(name, project)| {
            *name == topic || project.parts.iter().any(|part| part == topic)
        })).ok()?
        && topic_shows_work(store, topic, me, &quoted_me).ok()?
    {
        return Some(project);
    }

    let mut active = Vec::new();
    for (name, project) in projects() {
        for topic in std::iter::once(name).chain(project.parts.iter().map(String::as_str)) {
            if topic_shows_work(store, topic, me, &quoted_me).ok()? {
                active.push((name, project));
                break;
            }
        }
        if active.len() > 1 {
            break;
        }
    }
    only_project(active.into_iter()).ok().flatten()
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

/// The member a name reaches, with what the sender's project says about it.
/// A bare name is of this topic; `role@project` is of the project's topic.
fn found(
    store: &ChannelStore,
    channel: &Channel,
    models: &WorkerModels,
    project: ProjectRef<'_>,
    all: &mut Vec<(String, Channel)>,
    to: &str,
) -> io::Result<Option<(Facts, Verdict)>> {
    let found = match parse_address(to) {
        Some((role, project)) => project_channel(store, &project, all)?
            .and_then(|channel| member(channel, &role).map(|member| known(models, channel, &member))),
        None => member(channel, to).map(|member| known(models, channel, &member)),
    };
    Ok(found.map(|facts| {
        let verdict = judge(project, &facts);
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

/// Whom a call reaches, with the name it used and what the sender's project
/// says. Unresolved addresses need consent too, including roles without holders.
fn named(
    store: &ChannelStore,
    models: &WorkerModels,
    project: ProjectRef<'_>,
    topic: &str,
    channel: &Channel,
    args: &Value,
    item_to: Option<&[String]>,
) -> io::Result<Named> {
    let one = |to: Option<String>, label: &str, found: Option<(Facts, Verdict)>| {
        let (facts, verdict) = found.unwrap_or_else(|| {
            let facts = Facts { member: label.into(), account: None, model: None, service: None, session: None };
            let verdict = judge(project, &facts);
            (facts, verdict)
        });
        (to, facts, verdict)
    };
    let mut all = Vec::new();
    let mut named = Named::default();
    if let Some(item_to) = item_to {
        for to in item_to {
            named.recipients.push(one(None, to, found(store, channel, models, project, &mut all, to)?));
        }
        return Ok(named);
    }
    let addressed = args["to"].as_array().is_some_and(|list| !list.is_empty());
    for to in args["to"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        named.recipients.push(one(Some(to.to_owned()), to, found(store, channel, models, project, &mut all, to)?));
    }
    // A letter that names nobody lies open to everyone else in the topic (`mailbox_read`).
    let me = super::mailbox_marks::without_code(args["me"].as_str().unwrap_or_default()).trim();
    if !addressed {
        let readers = channel.members.values().filter(|member| member.from != me)
            .map(|member| known(models, channel, &member.from)).collect::<Vec<_>>();
        if let Some((facts, verdict)) = audience(topic, project, &readers) {
            named.recipients.push((None, facts, verdict));
            named.unknown_readers = readers.into_iter().filter_map(|reader| match judge(project, &reader) {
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
    fn warning(&self) -> Value {
        json!({"sent": false, "code": CODE, "effect": "none", "refused": self.rows(), "message": self.message(),
            "pass": {"ownerSaid": "<what the owner said, in quotes, after you asked them>"}})
    }

    /// The call went out to the others: its receipt says who was left out.
    fn merge(&self, result: &mut Value) {
        result["code"] = json!(CODE);
        result["refused"] = json!(self.rows());
        result["message"] = json!(self.message());
    }
}

/// What the outer boundary should do with the call.
pub enum Check {
    Clear,
    UnknownProject,
    Held(Border),
}

impl Check {
    pub fn refusal(&self) -> Option<Value> {
        match self {
            Self::Held(border) if border.none => Some(border.warning()),
            _ => None,
        }
    }

    pub fn merge(self, result: &mut Value) {
        match self {
            Self::Clear => {}
            Self::UnknownProject => result["warning"] = json!(UNKNOWN_PROJECT),
            Self::Held(border) => border.merge(result),
        }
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
/// reads (`ownerSaid`, and `cwd` of a letter): the quote goes with the words
/// of the caller.
pub fn ask(store: &ChannelStore, name: &str, args: &mut Value, ctx: &Context) -> io::Result<Check> {
    if !matches!(name, "mailbox_post" | "goal_set") {
        return Ok(Check::Clear);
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
    let enabled = |project: &Project| bans(project) && project.mail_asks_owner != Some(false);
    // Without an enabled ban nothing is asked, whatever herder knows.
    if !models.mail_asks_owner || !models.projects.values().any(enabled) {
        return Ok(Check::Clear);
    }
    let me = super::mailbox_marks::without_code(args["me"].as_str().unwrap_or_default()).trim().to_owned();
    // Herder's hand-out writes on herder's own behalf, and its jobs are herder's own.
    if me.is_empty() || hand_out::is_hands(&me) {
        return Ok(Check::Clear);
    }
    let item = if name == "goal_set" {
        let Ok(item) = super::refusal::arguments::<goals::SetArgs>(args.clone()) else { return Ok(Check::Clear) };
        if !item.shared() {
            return Ok(Check::Clear);
        }
        Some(item)
    } else {
        None
    };
    let project = sender_project(store, &models, cwd.as_deref().map(Path::new), args["topic"].as_str(), &me);
    if project.is_some_and(|(_, project)| !enabled(project)) {
        return Ok(Check::Clear);
    }
    let topic = if name == "mailbox_post" {
        mailbox_address::settle_topic(store, name, args)?;
        args["topic"].as_str().map(str::to_owned)
    } else {
        goals::pick_topic(args["topic"].as_str(), cwd.as_deref()).map_err(io::Error::other)?
    };
    let Some((topic, path)) = topic.and_then(|topic| store.topic_path(&topic).map(|path| (topic, path))) else {
        return Ok(Check::Clear);
    };
    let channel = store.read(&path)?;
    let item_to = if let Some(item) = &item {
        // Use the same decision as the actual change to discover any letters it would send.
        let decision = goals::item_decision(store, &channel, &topic, item, ctx).map_err(io::Error::other)?;
        let reached = decision.reached.into_iter().filter(|to| to.as_str() != item.me()).collect::<Vec<_>>();
        if reached.is_empty() {
            return Ok(Check::Clear);
        }
        Some(reached)
    } else {
        None
    };
    let Some(project) = project else {
        // The recipient journal is read as a count of held letters with unknown recipient facts.
        crate::qlog!("mail border: {UNKNOWN_PROJECT} ({name} from {me:?}, destination topic {topic})");
        return Ok(Check::UnknownProject);
    };
    let mut border = Border { item: item.is_some(), ..Border::default() };
    let (mut kept, mut allowed) = (Vec::new(), 0);
    let Named { recipients, unknown_readers } = named(store, &models, project, &topic, &channel, args, item_to.as_deref())?;
    for (to, facts, verdict) in recipients {
        if verdict == Verdict::Allowed {
            allowed += 1;
            kept.extend(to);
        } else if !border.held.iter().any(|(known, _)| known.member == facts.member) {
            border.held.push((facts, verdict));
        }
    }
    if border.held.is_empty() {
        return Ok(Check::Clear);
    }
    // What herder could not tell is written down, sent or not: it is repaired whatever the owner said.
    let now_ms = super::now_ms();
    for (facts, verdict) in &border.held {
        crate::qlog!("mail border held a letter to {}: {} ({} from {me}, sent: {})", facts.member, reason(verdict, facts), name, said.is_some());
    }
    let unknown = border.held.iter().filter_map(|(facts, verdict)| match verdict {
        Verdict::Unknown(missing) => Some((facts, missing)),
        _ => None,
    });
    for (facts, missing) in unknown.chain(unknown_readers.iter().map(|(facts, missing)| (facts, missing))) {
        journal(store, json!({
            "at": super::timestamp(now_ms), "atMs": now_ms, "me": me, "tool": name, "topic": args["topic"],
            "member": facts.member,
            "harness": facts.session.as_deref().and_then(|session| session.split_once(':')).map(|(harness, _)| harness),
            "session": facts.session, "missing": missing, "projects": [project.0], "sent": said.is_some(),
        }));
    }
    let Some(said) = said else {
        if args.get("to").is_some() {
            args["to"] = json!(kept);
        }
        // Herder's letters about an item are written inside the call: one held reader holds the whole change.
        border.none = border.item || allowed == 0;
        return Ok(Check::Held(border));
    };
    // The owner's word goes with the caller's own: the text of a letter or an item, else the note it leaves.
    let quote = |words: &str| format!("The owner said: «{said}»\n{words}");
    if name == "mailbox_post" || args["text"].is_string() {
        args["text"] = json!(quote(args["text"].as_str().unwrap_or_default()));
    } else {
        args["note"] = json!(quote(args["note"].as_str().unwrap_or_default()));
    }
    Ok(Check::Clear)
}

#[cfg(test)]
#[path = "mail_border_tests.rs"]
mod tests;
