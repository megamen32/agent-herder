//! Role chat resolution for the role guard. The configured summarizer and leader of an account are
//! `session:` references in the owner's session registry; the guard needs their chat ids. The pure
//! functions decide the mapping, the sweep split and the reason a reference is unresolved.
//! `RegistryRoleChats` is the only effect: it reads the registry and the draft records on every
//! sweep, so a route that appears later is picked up without a restart.
use super::{
    bezbrowser::{self, InstanceSource},
    failure_text::sanitize,
    role_guard::{self, Guard},
    tick_loop::Account,
};
use crate::adapters::browser::draft_route;
use crate::application::target::{RegistryUnavailable, SessionRegistry};
use crate::domain::address::{SessionAddress, SessionRef};
use crate::store::Writer;
use std::{
    io,
    path::{Path, PathBuf},
};

/// Port: what one role reference is. `resolve` is the chat id it points at, or None.
pub trait RoleChatResolver {
    fn inspect(&self, session_ref: &str) -> Inspection;

    fn resolve(&self, session_ref: &str) -> Option<String> {
        self.inspect(session_ref).chat()
    }
}

/// What a draft record said about its route. `NotSent` is a draft without a remote id yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DraftRead {
    Route(String),
    NotSent,
    Missing,
    Unreadable,
    NoRoot,
}

/// What one role reference is, as the registry and its draft record show it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Inspection {
    Chat(String),
    Unbound,
    Unavailable,
    NotChatGpt,
    Draft { key: String, read: DraftRead, root: Option<PathBuf> },
}

impl Inspection {
    /// Pure: the chat id this reference resolves to. A draft resolves only once its record has a chat route.
    pub fn chat(&self) -> Option<String> {
        match self {
            Inspection::Chat(chat) => Some(chat.clone()),
            Inspection::Draft { read: DraftRead::Route(route), .. } => chat_of_draft(Some(route.as_str())),
            Inspection::Unbound | Inspection::Unavailable | Inspection::NotChatGpt | Inspection::Draft { .. } => None,
        }
    }
}

/// Pure: the draft read of one record lookup. A record that does not exist is `Missing`; any other
/// failure (untrusted, damaged or unreadable record) is `Unreadable`.
pub fn draft_read(lookup: io::Result<Option<String>>) -> DraftRead {
    match lookup {
        Ok(Some(route)) => DraftRead::Route(route),
        Ok(None) => DraftRead::NotSent,
        Err(error) if error.kind() == io::ErrorKind::NotFound => DraftRead::Missing,
        Err(_) => DraftRead::Unreadable,
    }
}

/// Pure: what one bound native session id is. A draft is read through `read` only when there is a
/// draft root; without one the reference says so instead.
pub fn classify(native: &str, root: Option<&Path>, read: impl FnOnce(&str) -> DraftRead) -> Inspection {
    match draft_key_of_native(native) {
        Some(key) => {
            let read = if root.is_some() { read(&key) } else { DraftRead::NoRoot };
            Inspection::Draft { key, read, root: root.map(Path::to_path_buf) }
        }
        None => match chat_of_native(native) {
            Some(chat) => Inspection::Chat(chat),
            None => Inspection::NotChatGpt,
        },
    }
}

/// Pure: what one registry answer is. A missing binding and an unavailable registry are not chats.
pub fn inspect_row(
    row: Result<Option<SessionAddress>, RegistryUnavailable>,
    root: Option<&Path>,
    read: impl FnOnce(&str) -> DraftRead,
) -> Inspection {
    match row {
        Ok(Some(address)) => classify(&address.native_session_id, root, read),
        Ok(None) => Inspection::Unbound,
        Err(RegistryUnavailable) => Inspection::Unavailable,
    }
}

/// Pure: why a role reference did not resolve to a chat, or None when it did. Paths are sanitized.
pub fn reason(reference: &str, inspection: &Inspection) -> Option<String> {
    if inspection.chat().is_some() {
        return None;
    }
    let why = match inspection {
        Inspection::Draft { key, read, root } => draft_reason(key, read, root.as_deref()),
        Inspection::Unbound => "has no binding in the session registry".to_owned(),
        Inspection::Unavailable => "cannot be checked: the session registry is unreadable".to_owned(),
        Inspection::Chat(_) | Inspection::NotChatGpt => "is not bound to a ChatGPT chat".to_owned(),
    };
    Some(format!("{reference} {why}"))
}

/// Pure: the reason a draft reference has no chat yet, naming the draft root it was read from.
fn draft_reason(key: &str, read: &DraftRead, root: Option<&Path>) -> String {
    let at = root.map(|root| sanitize(&root.display().to_string())).unwrap_or_default();
    match read {
        DraftRead::NotSent => format!("is draft {key}, which has no remote id yet (not sent)"),
        DraftRead::Route(_) => format!("is draft {key}, whose route is not a chat id"),
        DraftRead::Missing => format!("is draft {key}: no draft record under {at}"),
        DraftRead::Unreadable => format!("is draft {key}: its draft record under {at} is unreadable"),
        DraftRead::NoRoot => {
            format!("is draft {key}: no draft root (the instance profile has no code_home or account scope)")
        }
    }
}

/// Pure: the reasons of the unresolved role references, one per reference, in role order.
pub fn unresolved_reasons(roles: &[(String, Inspection)]) -> Vec<String> {
    roles.iter().filter_map(|(reference, inspection)| reason(reference, inspection)).collect()
}

/// Pure: the chat id of each role reference, None for each unresolved one.
pub fn chats_of(roles: &[(String, Inspection)]) -> Vec<Option<String>> {
    roles.iter().map(|(_, inspection)| inspection.chat()).collect()
}

/// Effect: the chat id a sent draft routes to, read from the draft records under each draft root in order.
/// Reads stop at the first route; a draft that is not sent or not readable resolves to None (fail open).
pub fn route_of_draft(native: &str, routes: &[DraftRoutes]) -> Option<String> {
    let key = draft_key_of_native(native)?;
    route_from_reads(routes.iter().map(|routes| draft_read(draft_route::remote_route(&routes.root, &routes.scope, &key))))
}

/// Pure: the chat id of the first draft read that carries a valid chat route, None when none does.
pub fn route_from_reads(reads: impl IntoIterator<Item = DraftRead>) -> Option<String> {
    reads.into_iter().find_map(|read| match read {
        DraftRead::Route(route) => chat_of_draft(Some(route.as_str())),
        _ => None,
    })
}

/// Pure: the chat id of a ChatGPT native session id (`chatgpt::<route>`, where the route is the
/// `/c/<id>` id that discovery reads). Draft ids have no route yet, so they are not chats.
pub fn chat_of_native(native: &str) -> Option<String> {
    let route = native.strip_prefix("chatgpt::")?;
    let lowered = route.to_ascii_lowercase();
    if lowered.starts_with("draft%3a") || lowered.starts_with("draft:") {
        return None;
    }
    exact_route(route)
}

/// Pure: a route that is a chat id as discovery reads it: 1 to 128 ASCII letters, digits or dashes.
fn exact_route(route: &str) -> Option<String> {
    let exact = !route.is_empty()
        && route.len() <= 128
        && route.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-');
    exact.then(|| route.to_owned())
}

/// Pure: the chat id of one registry answer, without any draft record. A draft is not a chat here.
pub fn chat_of_registry(row: Result<Option<SessionAddress>, RegistryUnavailable>) -> Option<String> {
    inspect_row(row, None, |_| DraftRead::NoRoot).chat()
}

/// Pure: the draft key (`draft:<uuid>`) of a ChatGPT draft native id, or None for any other id.
/// A draft binding is immutable; its chat route is only known from the draft record.
pub fn draft_key_of_native(native: &str) -> Option<String> {
    let route = native.strip_prefix("chatgpt::")?;
    let lowered = route.to_ascii_lowercase();
    let uuid = lowered
        .strip_prefix("draft%3a")
        .map(|_| &route[8..])
        .or_else(|| lowered.strip_prefix("draft:").map(|_| &route[6..]))?;
    Some(format!("draft:{uuid}"))
}

/// Pure: the chat id of a draft record's remote route, when the route is a valid chat id.
pub fn chat_of_draft(remote: Option<&str>) -> Option<String> {
    remote.and_then(exact_route)
}

/// Pure: where the draft records of one account live, from its instance profile. The account scope
/// is the instance's `AHAP_BROWSER_ACCOUNT_SCOPE`; the root is the one its runner uses, which starts
/// with the instance's own HOME (`code_home`), not with herder-http's HOME. None when the profile
/// has no instance, no account scope, or no root.
pub fn draft_routes(profile: &str, sources: &[InstanceSource]) -> Option<DraftRoutes> {
    let instance = bezbrowser::instance_name(profile);
    let source = sources.iter().find(|source| source.instance == instance)?;
    let scope = source.ahap_env.get("AHAP_BROWSER_ACCOUNT_SCOPE")?;
    let root = draft_route::root_for(
        source.home.as_deref(),
        source.ahap_env.get("AGENT_HERDER_BROWSER_DRAFT_ROOT").map(String::as_str),
    )?;
    Some(DraftRoutes { root, scope: scope.clone() })
}

/// Pure over the port: each role reference of the account with what it is, summarizer first, leader second.
pub fn inspect_roles(resolver: &dyn RoleChatResolver, account: &Account) -> Vec<(String, Inspection)> {
    [&account.summarizer, &account.leader]
        .into_iter()
        .map(|reference| (reference.clone(), resolver.inspect(reference)))
        .collect()
}

/// Pure: the chats to settle, and the skip warning for each discovered chat that is a role chat.
/// A skipped chat is never settled, so it is not counted in the sweep answer.
pub fn settle_chats(chats: &[Option<String>], role_chats: &[String]) -> (Vec<String>, Vec<String>) {
    chats.iter().flatten().fold((Vec::new(), Vec::new()), |(mut settle, mut warnings), chat| {
        match role_guard::decide(chat, role_chats) {
            Guard::Start => settle.push(chat.clone()),
            Guard::Skip(reason) => warnings.push(reason),
        }
        (settle, warnings)
    })
}

/// Where the ChatGPT draft records of one account live: the draft root and the account scope that
/// names the account's directory inside it (`AHAP_BROWSER_ACCOUNT_SCOPE` of its instance profile).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DraftRoutes {
    pub root: PathBuf,
    pub scope: String,
}

/// Effect: the production resolver over the owner's session registry (`state.db`) and the draft
/// records of the account. Without a database path, or when a read fails, the reference is unresolved.
pub struct RegistryRoleChats {
    pub db: Option<PathBuf>,
    pub drafts: Option<DraftRoutes>,
}

impl RegistryRoleChats {
    fn read_draft(&self, key: &str) -> DraftRead {
        match &self.drafts {
            Some(routes) => draft_read(draft_route::remote_route(&routes.root, &routes.scope, key)),
            None => DraftRead::NoRoot,
        }
    }
}

impl RoleChatResolver for RegistryRoleChats {
    fn inspect(&self, session_ref: &str) -> Inspection {
        let Some(db) = self.db.as_deref() else { return Inspection::Unavailable };
        let Ok(registry) = Writer::open_read_only(db) else { return Inspection::Unavailable };
        let root = self.drafts.as_ref().map(|routes| routes.root.as_path());
        inspect_row(registry.resolve(&SessionRef(session_ref.to_owned())), root, |key| self.read_draft(key))
    }
}

#[cfg(test)]
pub(crate) struct FixedRoles(pub Vec<(&'static str, &'static str)>);

#[cfg(test)]
impl RoleChatResolver for FixedRoles {
    fn inspect(&self, session_ref: &str) -> Inspection {
        self.0
            .iter()
            .find(|(from, _)| *from == session_ref)
            .map_or(Inspection::Unbound, |(_, chat)| Inspection::Chat((*chat).to_owned()))
    }
}

#[cfg(test)]
#[path = "role_chats_tests.rs"]
mod tests;
