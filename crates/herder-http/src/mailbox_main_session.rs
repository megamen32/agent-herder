//! Periodic collection for the existing mailbox coordinator role.
//! Only known registry rows from the same authenticated principal may enter.
use super::*;
use futures_util::{stream, StreamExt};
use herder::application::{
    coordination::{
        channel::{
            address::{find_project, COORDINATOR},
            Channel,
        },
        main_session::{self, SessionRow},
    },
    session_children::activity_ms,
    started_by::By,
};

const INTERVAL: Duration = Duration::from_secs(300);
const READ_TIMEOUT: Duration = Duration::from_secs(15);

fn scoped_row(row: &Value, node: &str, instance: &str) -> bool {
    row["source"] == "registered_and_native"
        && row["address"]["instance"]["node"] == node
        && row["address"]["instance"]["instance_id"] == instance
        && row["address"]["native_session_id"] == row["id"]
        && row["id"].as_str().is_some_and(|id| !id.is_empty())
        && row["session_ref"].as_str().is_some_and(|id| !id.is_empty())
}

fn valid_row(row: &Value, node: &str, instance: &str) -> bool {
    scoped_row(row, node, instance)
        && row["archived"] == false
        && row["human_stop"]["held"] == false
        && row["native"]["archived"] != true
        && row["pendingRemoteCreation"] != true
        && !matches!(
            row["status"].as_str(),
            Some("archived" | "stopped" | "cancelled")
        )
}

fn declared(
    row: &Value,
    node: &str,
    local_home: &impl Fn(&str) -> Option<String>,
) -> Option<String> {
    let workspace = &row["workspace"];
    if row["workspace_source"] != "session_declaration" || workspace["node_ref"] != node {
        return None;
    }
    let path = std::path::Path::new(workspace["path"].as_str()?);
    if !path.is_absolute()
        || path
            .parent()
            .is_none_or(|parent| matches!(parent.to_str(), Some("/" | "/home" | "/Users")))
        || path.starts_with("/tmp")
        || path.starts_with("/var/tmp")
        || path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return None;
    }
    if let Some(project) = workspace["project_ref"].as_str() {
        if let Ok(name) = herder::application::coordination::channel::validate_topic(project) {
            return Some(name.to_owned());
        }
        if std::path::Path::new(project).is_absolute()
            && let Some(home) = local_home(project)
        {
            return Some(home);
        }
    }
    local_home(path.to_str()?)
}

#[derive(Clone)]
struct Observed {
    row: SessionRow,
    /// Owner words in the thread count for its project room.
    transcript: String,
    /// Only a native, exactly identified running turn can receive a standalone notice.
    active_turn: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Coverage {
    #[default]
    Unavailable,
    Partial,
    Complete,
}

#[derive(Default)]
struct SourceObservation {
    rows: Vec<Observed>,
    coverage: Coverage,
}

fn page_coverage(page: &Value) -> Coverage {
    // The local owner may report a failed native read as a registry-only
    // fallback page. That is an unavailable source, not a truncated read.
    if page["code"] == "source_unavailable"
        || page["native_list_error"]["code"] == "source_unavailable"
            && page["sessions"]
                .as_array()
                .is_some_and(|rows| rows.iter().all(|row| row["source"] == "registered"))
    {
        Coverage::Unavailable
    } else if page["main_session_recent"] == true
        && page["scope"] == "authorized_registered_sessions"
        && page["sessions"].is_array()
        && page["complete"] == true
        && page["main_session_recent_coverage"] == true
        && page["next_cursor"].is_null()
        && page["archive_warning"].is_null()
    {
        Coverage::Complete
    } else {
        Coverage::Partial
    }
}

fn page_observation(
    page: &Value,
    node: &str,
    instance: &str,
    local_home: impl Fn(&str) -> Option<String>,
) -> SourceObservation {
    let coverage = page_coverage(page);
    let rows = if coverage == Coverage::Complete {
        page_rows(page, node, instance, local_home)
    } else {
        vec![]
    };
    SourceObservation { rows, coverage }
}

/// A responding partial page can hide a competitor in any project. A source
/// that could not be read does not veto assignments from the other instances.
fn competing_coverage(sources: impl IntoIterator<Item = Coverage>) -> bool {
    sources
        .into_iter()
        .all(|coverage| coverage != Coverage::Partial)
}

fn project_room_home(row: &Value) -> Option<String> {
    let meta = &row["native"]["meta"];
    if meta["claudeWeb"] != true || meta["kind"] != "project" {
        return None;
    }
    let repositories = meta["projectRepositories"].as_array()?;
    match repositories.as_slice() {
        [one] => herder::application::coordination::channel::topic_for_workspace(one.as_str()?),
        [_, _, ..] => row["title"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned),
        [] => None,
    }
}

fn page_rows(
    page: &Value,
    node: &str,
    instance: &str,
    local_home: impl Fn(&str) -> Option<String>,
) -> Vec<Observed> {
    let Some(rows) = page["sessions"].as_array() else {
        return vec![];
    };
    let valid: Vec<_> = rows
        .iter()
        .filter(|row| valid_row(row, node, instance))
        .collect();
    let home = |row: &Value| {
        declared(row, node, &local_home)
            .or_else(|| project_room_home(row))
            .or_else(|| {
                row["cwd"]
                    .as_str()
                    .filter(|path| !path.is_empty())
                    .and_then(&local_home)
            })
    };
    let mut candidates = Vec::new();
    for row in &valid {
        if row["startedBy"]["by"] != "owner"
            || !row["parentSession"].is_null()
            || matches!(
                row["native"]["meta"]["startSign"].as_str(),
                Some("dot" | "dot_task")
            )
        {
            continue;
        }
        let mut target = *row;
        if !row["parent"].is_null() {
            if row["native"]["meta"]["claudeWeb"] != true
                || row["native"]["meta"]["kind"] != "thread"
                || !(row["startedBy"]["reason"] == "project_thread"
                    || row["startedBy"]["reason"] == "owner_choice"
                        && row["native"]["meta"]["startSign"] == "project_thread")
            {
                continue;
            }
            let parents: Vec<_> = valid
                .iter()
                .filter(|parent| {
                    parent["id"] == row["parent"]
                        && parent["native"]["meta"]["claudeWeb"] == true
                        && parent["native"]["meta"]["kind"] == "project"
                        && parent["parent"].is_null()
                        && parent["parentSession"].is_null()
                        && parent["startedBy"]["by"] != "agent"
                })
                .collect();
            let [parent] = parents.as_slice() else {
                continue;
            };
            target = **parent;
        } else if row["native"]["meta"]["claudeWeb"] == true {
            // The thread's positive owner evidence is the only supported
            // room attribution unless the room itself has owner evidence.
            if row["native"]["meta"]["kind"] != "project" {
                continue;
            }
        }
        let Some(home) = home(target) else {
            continue;
        };
        let Some(last_activity) =
            activity_ms(&row["lastActivity"]).and_then(|at| i64::try_from(at).ok())
        else {
            continue;
        };
        let Some(session) = target["session_ref"].as_str() else {
            continue;
        };
        let Some(transcript) = row["session_ref"].as_str() else {
            continue;
        };
        candidates.push(Observed {
            row: SessionRow {
                session: session.to_owned(),
                by: By::Owner,
                home: Some(home),
                last_activity,
                archived: false,
                stopped: false,
                excluded: false,
                owner: None,
            },
            transcript: transcript.to_owned(),
            active_turn: active_turn(target).map(str::to_owned),
        });
    }
    candidates
}

fn active_turn(row: &Value) -> Option<&str> {
    if !matches!(
        row["status"].as_str(),
        Some("running" | "busy" | "working" | "in_progress")
    ) {
        return None;
    }
    row["native"]["meta"]["activeTurnId"]
        .as_str()
        .filter(|id| !id.is_empty() && id.len() <= 4096 && !id.chars().any(char::is_control))
}

async fn read(owner: &Owner, tool: &str, args: Value) -> Option<Value> {
    let request = catalog::dispatch(tool, args).ok()?;
    let result = tokio::time::timeout(READ_TIMEOUT, owner.server.panel_call(request))
        .await
        .ok()??;
    result
        .structured_content
        .filter(|_| result.is_error != Some(true))
}

async fn list(
    owner: Owner,
    local_node: String,
    labels: StartedByLabels,
) -> (Owner, SourceObservation) {
    if matches!(owner.harness.as_str(), "chatgpt-dot" | "dot") {
        return (
            owner,
            SourceObservation {
                rows: vec![],
                coverage: Coverage::Complete,
            },
        );
    }
    let args = json!({"instance_ref":owner.instance.instance_id,"node_ref":owner.instance.node.0,"archived":false});
    let Ok(mut request) = catalog::dispatch("session_list", args) else {
        return (owner, SourceObservation::default());
    };
    if let catalog::Request::Sessions(catalog::Sessions::List {
        main_session_recent,
        ..
    }) = &mut request.request
    {
        *main_session_recent = true;
    } else {
        return (owner, SourceObservation::default());
    }
    let Some(result) = tokio::time::timeout(READ_TIMEOUT, owner.server.panel_call(request))
        .await
        .ok()
        .flatten()
    else {
        return (owner, SourceObservation::default());
    };
    let Some(mut page) = result
        .structured_content
        .filter(|_| result.is_error != Some(true))
    else {
        return (owner, SourceObservation::default());
    };
    if page_coverage(&page) == Coverage::Complete
        && let Some(rows) = page["sessions"].as_array_mut()
    {
        for row in rows.iter_mut() {
            // Never use a client-supplied host/harness for the owner override.
            if valid_row(row, &owner.instance.node.0, &owner.instance.instance_id) {
                row["hostId"] = json!(owner.instance.node.0);
                row["harness"] = json!(owner.harness);
            } else {
                row["hostId"] = Value::Null;
                row["harness"] = Value::Null;
            }
        }
        let projected = labels(std::mem::take(rows)).await;
        *rows = projected;
    }
    let rows = page_observation(
        &page,
        &owner.instance.node.0,
        &owner.instance.instance_id,
        |cwd| {
            if local_node != owner.instance.node.0 {
                return None;
            }
            herder::adapters::unfinished::main_session_home(cwd, &std::env::home_dir()?)
        },
    );
    (owner, rows)
}

fn topics(store: &ChannelStore) -> Vec<(String, Channel)> {
    store
        .topics()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|topic| {
            let path = store.topic_path(&topic)?;
            Some((topic, store.read(&path).ok()?))
        })
        .collect()
}

async fn round(store: &ChannelStore, owners: &Owners, settings: main_session::Settings) {
    if !settings.active() {
        return;
    }
    let Ok(ctx) = Context::now("main-session".into()) else {
        return;
    };
    let primary = owners.primary.now();
    let owner_list: Vec<_> = owners
        .all()
        .into_iter()
        .filter(|owner| owner.server.same_principal_as(&primary))
        .collect();
    let Some(labels) = owners.started_by_labels.clone() else {
        return;
    };
    let local_node = &owners.own.0;
    let sources: Vec<_> = stream::iter(
        owner_list
            .into_iter()
            .map(|owner| list(owner, local_node.clone(), labels.clone())),
    )
    .buffer_unordered(4)
    .collect()
    .await;
    for (owner, source) in &sources {
        if source.coverage != Coverage::Complete {
            herder::qlog!(
                "main session source {:?}: {} / {}",
                source.coverage,
                owner.instance.node.0,
                owner.instance.instance_id
            );
        }
    }
    let complete_coverage = competing_coverage(sources.iter().map(|(_, source)| source.coverage));
    let mut rows: Vec<(usize, Observed)> = sources
        .iter()
        .enumerate()
        .flat_map(|(i, (_, source))| source.rows.iter().cloned().map(move |row| (i, row)))
        .collect();
    rows.retain(|(_, observation)| {
        let row = &observation.row;
        row.last_activity <= ctx.now_ms
            && ctx.now_ms.saturating_sub(row.last_activity)
                < herder::application::coordination::channel::TERM_MS
    });
    if rows.is_empty() {
        return;
    }
    let topics = {
        let store = store.clone();
        tokio::task::spawn_blocking(move || topics(&store))
            .await
            .unwrap_or_default()
    };
    // Duplicate session references from two different instances are ambiguous.
    let mut bindings = BTreeMap::<String, HashSet<usize>>::new();
    for (i, observation) in &rows {
        bindings
            .entry(observation.row.session.clone())
            .or_default()
            .insert(*i);
    }

    let mut projects: BTreeMap<String, Vec<_>> = BTreeMap::new();
    for (index, observation) in rows {
        if let Some(topic) = observation
            .row
            .home
            .as_deref()
            .and_then(|home| find_project(&topics, home))
            && settings.enabled(&topic)
        {
            projects
                .entry(topic)
                .or_default()
                .push((index, observation));
        }
    }
    for (topic, channel) in &topics {
        let Some(mut group) = projects.remove(topic) else {
            continue;
        };
        // Only competing candidates or a candidate competing against a held
        // role need a bounded owner-message read. Single empty role needs none.
        let holder = channel
            .addresses
            .get(COORDINATOR)
            .and_then(|role| role.holder.as_ref())
            .and_then(|id| channel.members.get(id))
            .and_then(|member| member.session.as_deref());
        let distinct: HashSet<_> = group
            .iter()
            .map(|(_, observation)| observation.row.session.as_str())
            .collect();
        let compare = distinct.len() > 1
            || channel.addresses.get(COORDINATOR).is_some_and(|role| {
                !role.released.is_empty()
                    || role.holder.is_some()
                        && distinct.iter().any(|session| Some(*session) != holder)
            });
        if compare {
            let reads: HashSet<_> = group
                .iter()
                .map(|(i, observation)| (*i, observation.transcript.clone()))
                .collect();
            let activities: BTreeMap<_, _> = stream::iter(reads.into_iter().map(|(i, session)| {
                let owner = &sources[i].0;
                async move {
                    if owner.server.knows_session(&owner.instance, &session) != Some(true) {
                        return (session, None);
                    }
                    let page = read(
                        owner,
                        "session_messages",
                        json!({"session_ref":session,"last":take::LAST}),
                    )
                    .await;
                    let activity = page.as_ref().and_then(main_session::owner_activity);
                    (session, activity)
                }
            }))
            .buffer_unordered(4)
            .collect()
            .await;
            for (_, observation) in &mut group {
                observation.row.owner = activities.get(&observation.transcript).cloned().flatten();
            }
        }
        // Recheck the exact grant under the current set of owner servers, not a
        // primary fallback or a native route that could register new sessions.
        let current = owners.all();
        let current_primary = owners.primary.now();
        let observed_sources: HashSet<_> = sources
            .iter()
            .map(|(owner, _)| owner.instance.clone())
            .collect();
        let current_sources: HashSet<_> = current
            .iter()
            .filter(|owner| owner.server.same_principal_as(&current_primary))
            .map(|owner| owner.instance.clone())
            .collect();
        let before_grants = group.len();
        group.retain(|(i, observation)| {
            let row = &observation.row;
            if bindings[&row.session].len() != 1 {
                return false;
            }
            let original = &sources[*i].0;
            let Some(index) = unique(
                current
                    .iter()
                    .map(|owner| owner.server.knows_session(&owner.instance, &row.session)),
            ) else {
                return false;
            };
            let known = &current[index];
            original.server.same_principal_as(&current_primary)
                && known.server.same_principal_as(&current_primary)
                && known.instance == original.instance
        });
        let project_complete = complete_coverage
            && observed_sources == current_sources
            && primary.same_principal_as(&current_primary)
            && before_grants == group.len();
        let eligible: Vec<_> = group
            .iter()
            .map(|(_, observation)| observation.row.clone())
            .collect();
        let candidates = main_session::candidates(&eligible, &topics, ctx.now_ms);
        let Ok(write) = Context::now("main-session".into()) else {
            continue;
        };
        // Settings are live: an owner switching off while reads were in
        // progress cannot leave a queued assignment behind.
        if !main_session::Settings::load().enabled(topic) {
            continue;
        }
        if let Ok(main_session::Decision::Assign {
            member,
            session,
            reason,
            ..
        }) = main_session::apply_with_coverage(
            store,
            topic,
            &candidates,
            write.now_ms,
            &write.at,
            &write.new_id,
            project_complete,
        ) {
            herder::qlog!(
                "main session given topic={} member={} reason={}",
                topic,
                member,
                reason
            );
            if let Some((i, turn)) = group.iter().find_map(|(i, observation)| {
                let turn = observation.active_turn.as_deref()?;
                (canonical(&observation.row.session) == session).then_some((*i, turn))
            }) {
                let owner = &sources[i].0;
                owners
                    .deliver_main_notice_into_turn(store, topic, &session, turn, owner)
                    .await;
            }
        }
    }
}

impl Owners {
    /// Runs one complete pass through the same HTTP owner boundary as the waker.
    pub async fn sweep_main_sessions(&self, store: &ChannelStore) {
        let settings = tokio::task::spawn_blocking(main_session::Settings::load)
            .await
            .unwrap_or_default();
        round(store, self, settings).await;
    }
}

pub(super) fn spawn(store: ChannelStore, owners: Arc<Owners>) {
    tokio::spawn(async move {
        let mut ticks = tokio::time::interval(INTERVAL);
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            ticks.tick().await;
            owners.sweep_main_sessions(&store).await;
        }
    });
}

#[cfg(test)]
#[path = "mailbox_main_session_tests.rs"]
mod tests;
