//! Periodic, opt-in collection for the existing mailbox coordinator role.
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

fn valid_row(row: &Value, node: &str, instance: &str) -> bool {
    row["source"] == "registered_and_native"
        && row["address"]["instance"]["node"] == node
        && row["address"]["instance"]["instance_id"] == instance
        && row["address"]["native_session_id"] == row["id"]
        && row["id"].as_str().is_some_and(|id| !id.is_empty())
        && row["session_ref"].as_str().is_some_and(|id| !id.is_empty())
        && row["archived"] == false
        && row["human_stop"]["held"] == false
        && row["native"]["archived"] != true
        && row["pendingRemoteCreation"] != true
        && !matches!(
            row["status"].as_str(),
            Some("archived" | "stopped" | "cancelled")
        )
}

fn declared(row: &Value, node: &str) -> Option<String> {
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
    let project = workspace["project_ref"].as_str()?;
    herder::application::coordination::channel::validate_topic(project).ok()?;
    Some(project.to_owned())
}

/// Incomplete pages cannot establish that the currently seen candidate is
/// the only one. A failed instance is skipped independently by the collector.
fn page_rows(
    page: &Value,
    node: &str,
    instance: &str,
    dot: bool,
    local_home: impl Fn(&str) -> Option<String>,
) -> Vec<SessionRow> {
    if dot
        || page["main_session_recent"] != true
        || page["scope"] != "authorized_registered_sessions"
        || page["complete"] != true
        || page["main_session_recent_coverage"] != true
        || !page["next_cursor"].is_null()
        || !page["archive_warning"].is_null()
    {
        return vec![];
    }
    let Some(rows) = page["sessions"].as_array() else {
        return vec![];
    };
    let valid: Vec<_> = rows
        .iter()
        .filter(|row| valid_row(row, node, instance))
        .collect();
    let home = |row: &Value| {
        declared(row, node).or_else(|| {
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
        candidates.push(SessionRow {
            session: session.to_owned(),
            by: By::Owner,
            home: Some(home),
            last_activity,
            archived: false,
            stopped: false,
            excluded: false,
            owner: None,
        });
    }
    candidates
}

#[derive(Debug)]
struct NoticeIntent {
    session: String,
    member: String,
    starts_turn: bool,
}
fn notice(_topic: &str, decision: &main_session::Decision) -> Option<NoticeIntent> {
    match decision {
        main_session::Decision::Assign {
            session, member, ..
        } => Some(NoticeIntent {
            session: session.clone(),
            member: member.clone(),
            starts_turn: false,
        }),
        _ => None,
    }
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
) -> (Owner, Vec<SessionRow>) {
    let args = json!({"instance_ref":owner.instance.instance_id,"node_ref":owner.instance.node.0,"archived":false});
    let Ok(mut request) = catalog::dispatch("session_list", args) else {
        return (owner, vec![]);
    };
    if let catalog::Request::Sessions(catalog::Sessions::List {
        main_session_recent,
        ..
    }) = &mut request.request
    {
        *main_session_recent = true;
    } else {
        return (owner, vec![]);
    }
    let Some(result) = tokio::time::timeout(READ_TIMEOUT, owner.server.panel_call(request))
        .await
        .ok()
        .flatten()
    else {
        return (owner, vec![]);
    };
    let Some(mut page) = result
        .structured_content
        .filter(|_| result.is_error != Some(true))
    else {
        return (owner, vec![]);
    };
    if let Some(rows) = page["sessions"].as_array_mut() {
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
    let dot = matches!(owner.harness.as_str(), "chatgpt-dot" | "dot");
    let rows = page_rows(
        &page,
        &owner.instance.node.0,
        &owner.instance.instance_id,
        dot,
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
    let topics = topics(store);
    let mut rows: Vec<(usize, SessionRow)> = sources
        .iter()
        .enumerate()
        .flat_map(|(i, (_, rows))| rows.iter().cloned().map(move |row| (i, row)))
        .collect();
    rows.retain(|(_, row)| {
        row.last_activity <= ctx.now_ms
            && ctx.now_ms.saturating_sub(row.last_activity)
                < herder::application::coordination::channel::TERM_MS
    });
    // Duplicate session references from two different instances are ambiguous.
    let mut bindings = BTreeMap::<String, HashSet<usize>>::new();
    for (i, row) in &rows {
        bindings.entry(row.session.clone()).or_default().insert(*i);
    }
    rows.retain(|(_, row)| bindings[&row.session].len() == 1);

    for (topic, channel) in &topics {
        if !settings.enabled(topic) {
            continue;
        }
        let mut group: Vec<_> = rows
            .iter()
            .filter(|(_, row)| {
                row.home
                    .as_deref()
                    .and_then(|home| find_project(&topics, home))
                    .as_deref()
                    == Some(topic.as_str())
            })
            .cloned()
            .collect();
        if group.is_empty() {
            continue;
        }
        // Only competing candidates or a candidate competing against a held
        // role need a bounded owner-message read. Single empty role needs none.
        let holder = channel
            .addresses
            .get(COORDINATOR)
            .and_then(|role| role.holder.as_ref())
            .and_then(|id| channel.members.get(id))
            .and_then(|member| member.session.as_deref());
        let distinct: HashSet<_> = group.iter().map(|(_, row)| row.session.as_str()).collect();
        let compare = distinct.len() > 1
            || channel
                .addresses
                .get(COORDINATOR)
                .is_some_and(|role| role.holder.is_some())
                && distinct.iter().any(|session| Some(*session) != holder);
        if compare {
            let reads: HashSet<_> = group
                .iter()
                .map(|(i, row)| (*i, row.session.clone()))
                .collect();
            let activities: BTreeMap<_, _> = stream::iter(reads.into_iter().map(|(i, session)| {
                let owner = &sources[i].0;
                async move {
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
            for (_, row) in &mut group {
                row.owner = activities.get(&row.session).cloned().flatten();
            }
        }
        // Recheck the exact grant under the current set of owner servers, not a
        // primary fallback or a native route that could register new sessions.
        let current = owners.all();
        let primary = owners.primary.now();
        group.retain(|(i, row)| {
            let original = &sources[*i].0;
            let Some(index) = unique(
                current
                    .iter()
                    .map(|owner| owner.server.knows_session(&owner.instance, &row.session)),
            ) else {
                return false;
            };
            let known = &current[index];
            original.server.same_principal_as(&primary)
                && known.server.same_principal_as(&primary)
                && known.instance == original.instance
        });
        let eligible: Vec<_> = group.into_iter().map(|(_, row)| row).collect();
        let candidates = main_session::candidates(&eligible, &topics, ctx.now_ms);
        let Ok(write) = Context::now("main-session".into()) else {
            continue;
        };
        // Settings are live: an owner switching off while reads were in
        // progress cannot leave a queued assignment behind.
        if !main_session::Settings::load().enabled(topic) {
            continue;
        }
        if let Ok(decision) = main_session::apply(
            store,
            topic,
            &candidates,
            write.now_ms,
            &write.at,
            &write.new_id,
        ) {
            if let Some(intent) = notice(topic, &decision) {
                // Source-only intent: do not deliver, enqueue a wake, or start a
                // turn. The durable attachment to a later ordinary letter is
                // a separate path and needs its own acceptance.
                let _ = (&intent.session, intent.starts_turn);
                if let main_session::Decision::Assign { reason, .. } = decision {
                    herder::qlog!(
                        "main session given topic={} member={} reason={}",
                        topic,
                        intent.member,
                        reason
                    );
                }
            }
        }
    }
}

pub(super) fn spawn(store: ChannelStore, owners: Arc<Owners>) {
    tokio::spawn(async move {
        loop {
            let settings = tokio::task::spawn_blocking(main_session::Settings::load)
                .await
                .unwrap_or_default();
            if settings.active() {
                round(&store, &owners, settings).await;
            }
            tokio::time::sleep(INTERVAL).await;
        }
    });
}

#[cfg(test)]
#[path = "mailbox_main_session_tests.rs"]
mod tests;
