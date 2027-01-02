//! The mail border of a project that bans accounts or models. What an agent
//! that works in such a project sends does not reach a member on a banned
//! account or model, or one the settings say nothing about: not a letter of
//! its own, nor herder's letter about an item it changes. The caller gets a
//! warning that asks for the owner's word, and gets through with it
//! (`ownerSaid`). What herder cannot tell is its own fault, so every such
//! case is written to `mail-border.jsonl`. This keeps an agent from writing
//! by itself; it is no protection. Herder's own hand-out jobs are outside it,
//! on both sides. Pure decisions first; `ask` reads and writes.

use super::{
    channel::{
        Channel,
        address::{AddressKind, find_project, holder_of, parse_address, role_of},
        fold, topic_for_workspace,
    },
    channel_store::ChannelStore,
    goals, hand_out,
    mailbox::Context,
    mailbox_address,
    worker_models::{self, Project, WorkerModels, allowed},
};
use serde_json::{Value, json};
use crate::application::automation_jobs::JobRegistry;

#[path = "mail_border_run.rs"]
mod run;
use std::{fs::OpenOptions, io, io::Write, path::Path};

pub const CODE: &str = "owner_consent_needed";
const JOURNAL: &str = "mail-border.jsonl";
const UNKNOWN_SENDER_PROJECT: &str = "herder cannot determine the sender's project";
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
    /// The sender's work context did not identify one project.
    UnknownSenderProject,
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

/// Judge the recipient against the resolved project, or against possible
/// projects when deciding whether uncertain scope needs consent.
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
        Verdict::UnknownSenderProject => UNKNOWN_SENDER_PROJECT.into(),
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

/// Whether the topic shows `me` working in its project: a goal of its own in
/// hand (kept under the member's name, or by its id since personal goals got
/// their own streams), an open item it filed or does, or a role it holds. A
/// member that only joined, wrote once or finished there works somewhere else.
pub fn works_in(channel: &Channel, me: &str) -> bool {
    !me.is_empty()
        && (channel.goals.values().any(|goal| goal.from == me && goal.state.open())
            || channel.addresses.values().any(|address| address.kind == AddressKind::Role && address.holder.as_deref() == Some(me))
            || channel.tasks.values().any(|task| {
                task.goal.state.open() && (task.goal.from == me || task.assignee.as_deref() == Some(me))
            }))
}

/// The workspace is direct evidence. Prefer the deepest configured folder;
/// if none contains it, try the project and part names (e.g. on another host).
/// Keep ties rather than letting map order decide.
fn workspace_projects<'a>(models: &'a WorkerModels, cwd: &Path) -> Vec<(&'a str, &'a Project)> {
    let folders: Vec<_> = models.projects.iter().filter_map(|(name, project)| {
        let folder = Path::new(project.folder.as_deref()?);
        cwd.starts_with(folder).then(|| (folder.components().count(), name.as_str(), project))
    }).collect();
    if let Some(depth) = folders.iter().map(|(depth, _, _)| *depth).max() {
        return folders.into_iter().filter(|(n, _, _)| *n == depth)
            .map(|(_, name, project)| (name, project)).collect();
    }
    models.projects.iter().filter(|(name, project)| allowed::holds(name, project, cwd))
        .map(|(name, project)| (name.as_str(), project)).collect()
}

/// Of the projects with evidence of active work, prefer the one whose topic
/// the caller explicitly named. A recipient's routing topic is not evidence.
fn prefer_work_topic<'a>(work: Vec<(&'a str, &'a Project)>, topic: Option<&str>) -> Vec<(&'a str, &'a Project)> {
    let here: Vec<_> = work.iter().copied().filter(|(name, project)| {
        topic.is_some_and(|topic| *name == topic || project.parts.iter().any(|part| part == topic))
    }).collect();
    if here.is_empty() { work } else { here }
}

/// Read evidence of active work. A topic is folded only when it names `me`.
fn works_in_project(store: &ChannelStore, topic: &str, project: &Project, me: &str) -> bool {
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
) -> io::Result<Option<(&'a str, &'a Channel)>> {
    if all.is_empty() {
        *all = mailbox_address::load_all(store, &store.topics()?)?;
    }
    let all: &[(String, Channel)] = all;
    let topic = find_project(all, project);
    Ok(topic.and_then(|topic| all.iter().find(|(name, _)| *name == topic)).map(|(name, channel)| (name.as_str(), channel)))
}

/// The member a name reaches: the holder of a role or an alias, else the member of that id.
fn member(channel: &Channel, to: &str) -> Option<String> {
    holder_of(channel, to).or_else(|| channel.members.contains_key(to).then(|| to.to_owned()))
}

/// What the settings and the harness of a member of a topic know about it.
fn known(models: &WorkerModels, channel: &Channel, topic: &str, member: &str, jobs: Option<&JobRegistry>) -> Facts {
    if run::ephemeral(member) {
        return run::known(models, channel, topic, member, jobs);
    }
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
    topic: &str,
    to: &str,
    jobs: Option<&JobRegistry>,
) -> io::Result<Option<(Facts, Verdict)>> {
    let found = match parse_address(to) {
        Some((role, project)) => project_channel(store, &project, all)?
            .and_then(|(topic, channel)| member(channel, &role).map(|member| known(models, channel, topic, &member, jobs))),
        None if run::ephemeral(to) => Some(known(models, channel, topic, to, jobs)),
        None => member(channel, to).map(|member| known(models, channel, topic, &member, jobs)),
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
    /// A screened broadcast reaches the readers it was judged against.
    readers: Vec<String>,
    unresolved: Vec<String>,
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
    jobs: Option<&JobRegistry>,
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
            named.recipients.push(one(None, to, found(store, &channel, models, projects, &mut all, &topic, to, jobs)?));
        }
        return Ok(named);
    }
    let addressed = args["to"].as_array().is_some_and(|list| !list.is_empty());
    let me = super::mailbox_marks::without_code(args["me"].as_str().unwrap_or_default()).trim();
    if !addressed && let Some(seq) = args["replyTo"].as_u64() {
        let author = super::channel::reply_author(&channel, me, seq, ctx.now_ms).map_err(io::Error::other)?;
        let facts = known(models, &channel, &topic, author, jobs);
        let verdict = judge(projects, &facts);
        named.recipients.push((Some(author.to_owned()), facts, verdict));
        return Ok(named);
    }
    for to in args["to"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        let facts = found(store, &channel, models, projects, &mut all, &topic, to, jobs)?;
        let mut route = to.to_owned();
        if !projects.is_empty() {
            if let Some((facts, _)) = &facts {
                route = if let Some((_, project)) = parse_address(to) {
                    let target = find_project(&all, &project).ok_or_else(|| io::Error::other("recipient topic disappeared"))?;
                    if target == topic { facts.member.clone() } else { format!("{}@{target}", facts.member) }
                } else {
                    facts.member.clone()
                };
            } else if parse_address(to).is_some() || role_of(&channel, to).is_some() {
                named.unresolved.push(to.to_owned());
            }
        }
        named.recipients.push(one(Some(route), to, facts));
    }
    // A letter with neither addresses nor a reply lies open to everyone else in the topic.
    if !addressed {
        let readers = channel.members.values().filter(|member| member.from != me)
            .map(|member| known(models, &channel, &topic, &member.from, jobs)).collect::<Vec<_>>();
        named.readers = readers.iter().map(|reader| reader.member.clone()).collect();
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
    audience: Option<Vec<String>>,
    unknown_sender: bool,
    unresolved: Vec<String>,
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
    pub fn warning(&self) -> Value {
        if !self.unresolved.is_empty() {
            return json!({"sent": false, "code": "recipient_unresolved", "effect": "none",
                "unresolved": self.unresolved, "message": "No concrete recipient holds the screened address. Resolve and screen the current recipient before sending."});
        }
        json!({"sent": false, "code": CODE, "effect": "none", "refused": self.rows(), "message": self.message(),
            "pass": {"ownerSaid": "<what the owner said, in quotes, after you asked them>"}})
    }

    /// Whether nobody gets the call.
    pub fn none(&self) -> bool {
        self.none
    }

    pub fn audience(&self) -> Option<&[String]> {
        self.audience.as_deref()
    }

    /// Annotate a successful receipt with holds or an unresolved sender-project warning.
    pub fn merge(&self, result: &mut Value) {
        if self.held.is_empty() {
            if self.unknown_sender {
                result["warning"] = json!(UNKNOWN_SENDER_PROJECT);
            }
            return;
        }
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
/// reads (`ownerSaid`, and `cwd` of a letter): the quote goes with the words
/// of the caller. `None`: the call goes on as it is.
pub fn ask(store: &ChannelStore, name: &str, args: &mut Value, ctx: &Context, jobs: Option<&JobRegistry>) -> io::Result<Option<Border>> {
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
    // Without an enabled ban nothing is asked, whatever herder knows.
    let enabled = |project: &Project| bans(project) && project.mail_asks_owner != Some(false);
    if !models.mail_asks_owner || !models.projects.values().any(enabled) {
        return Ok(None);
    }
    let me = super::mailbox_marks::without_code(args["me"].as_str().unwrap_or_default()).trim().to_owned();
    // Herder's hand-out writes on herder's own behalf, and its jobs are herder's own.
    if me.is_empty() || hand_out::is_hands(&me) {
        return Ok(None);
    }
    // Resolve the sender before looking at bans or deriving a topic from the recipients.
    let mut candidates = cwd.as_deref().map_or_else(Vec::new, |cwd| workspace_projects(&models, Path::new(cwd)));
    if candidates.is_empty() {
        let work = models.projects.iter()
            .filter(|(topic, project)| works_in_project(store, topic, project, &me))
            .map(|(topic, project)| (topic.as_str(), project)).collect();
        candidates = prefer_work_topic(work, args["topic"].as_str());
    }
    let unknown_sender = candidates.len() != 1;
    let projects: Vec<_> = candidates.into_iter().filter(|(_, project)| enabled(project)).collect();
    if !unknown_sender && projects.is_empty() {
        return Ok(None);
    }
    if name == "mailbox_post" {
        mailbox_address::settle_topic(store, name, args)?;
    }
    let mut border = Border { item: name == "goal_set", unknown_sender, ..Border::default() };
    let (mut kept, mut allowed) = (Vec::new(), 0);
    let Named { recipients, unknown_readers, readers, unresolved } = named(store, &models, &projects, name, args, ctx, jobs)?;
    if !unresolved.is_empty() {
        border.none = true;
        border.unresolved = unresolved;
        return Ok(Some(border));
    }
    // No outgoing mail from this goal change.
    if border.item && recipients.is_empty() {
        return Ok(None);
    }
    if unknown_sender {
        let now_ms = super::now_ms();
        crate::qlog!("mail border: {UNKNOWN_SENDER_PROJECT} ({name} from {me})");
        journal(store, json!({
            "at": super::timestamp(now_ms), "atMs": now_ms, "me": me, "tool": name,
            "topic": args["topic"], "missing": ["sender project"], "reason": UNKNOWN_SENDER_PROJECT,
        }));
    }
    if name == "mailbox_post" && !projects.is_empty() {
        border.audience = Some(approved_audience(&recipients, readers, said.is_some()));
        if args["to"].as_array().is_some_and(|list| !list.is_empty()) {
            args["to"] = json!(recipients.iter().filter(|(_, _, verdict)| said.is_some() || *verdict == Verdict::Allowed)
                .filter_map(|(to, _, _)| to.as_ref()).collect::<Vec<_>>());
        }
    }
    // If any plausible project would hold a recipient, still ask for consent,
    // but report only the missing sender context, not a candidate's ban.
    for (to, facts, verdict) in recipients {
        if verdict == Verdict::Allowed {
            allowed += 1;
            kept.extend(to);
        } else if !border.held.iter().any(|(known, _)| known.member == facts.member) {
            let verdict = if unknown_sender { Verdict::UnknownSenderProject } else { verdict };
            border.held.push((facts, verdict));
        }
    }
    if border.held.is_empty() {
        return Ok((unknown_sender || border.audience.is_some()).then_some(border));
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
    let readers = unknown_readers.iter().filter(|_| !unknown_sender).map(|(facts, missing)| (facts, missing));
    for (facts, missing) in unknown.chain(readers) {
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
    border.held.clear();
    Ok((unknown_sender || border.audience.is_some()).then_some(border))
}

/// Explicit addresses use the resolved member, not the role that may later
/// change hands. For a broadcast the audience is the roster just screened.
fn approved_audience(
    recipients: &[(Option<String>, Facts, Verdict)],
    mut readers: Vec<String>,
    consent: bool,
) -> Vec<String> {
    readers.extend(recipients.iter().filter(|(to, _, verdict)| {
        to.is_some() && (consent || *verdict == Verdict::Allowed)
    }).map(|(_, facts, _)| facts.member.clone()));
    readers.sort();
    readers.dedup();
    readers
}

#[cfg(test)]
#[path = "mail_border_tests.rs"]
mod tests;
