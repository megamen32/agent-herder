use crate::{
    fleet_api::{Fleet, Peer},
    panel::{busy, listing},
};
use axum::{Json, Router, routing::get};
use herder::{
    application::scoped_stop::mcp_task_server::ScopedTaskServer, mcp::catalog::Dispatched,
};
use herder_http::primary::Primary;
use serde_json::{Value, json};
use std::{collections::BTreeSet, fs, io, path::Path, sync::Arc, time::Duration};

type Listing = (String, String, Vec<Value>);
type Processes = Vec<(u32, String)>;
pub type Reader = (
    String,
    String,
    String,
    ScopedTaskServer,
);
pub use herder_http::mailbox::Readers;

fn covered(v: &Value) -> bool {
    v.get("coverage").is_none_or(|c| c == "complete")
        && v.get("native_coverage_complete").is_none_or(|c| c == true)
        && v.get("missing_sources")
            .is_none_or(|s| s.as_array().is_some_and(Vec::is_empty))
        && v.get("sources").is_none_or(|s| {
            s.as_array().is_some_and(|rows| {
                !rows.is_empty()
                    && rows
                        .iter()
                        .all(|r| r["result"]["complete"] == true && covered(&r["result"]))
            })
        })
}

fn decide(inventory: bool, lists: &[Listing], children: Option<Processes>) -> Value {
    let mut unknown = vec![];
    let mut active = vec![];
    for (node, instance, pages) in lists {
        let mut complete = !pages.is_empty();
        for (index, page) in pages.iter().enumerate() {
            let last = index + 1 == pages.len();
            complete &= covered(page)
                && page["complete"] == last
                && page["next_cursor"].is_null() == last
                && page.get("has_more").is_none_or(|more| more == !last);
            let Some(rows) = page["sessions"].as_array() else {
                complete = false;
                continue;
            };
            for row in rows {
                let id = ["session_ref", "native_session_id", "id"]
                    .iter()
                    .find_map(|k| row[k].as_str().filter(|s| !s.trim().is_empty()));
                complete &= id.is_some();
                if !matches!(
                    row["status"].as_str(),
                    Some("idle" | "completed" | "stopped")
                ) || row["needsPermission"] == true
                    || row["native"]["needsPermission"] == true
                {
                    active.push(json!({"node_ref":node,"instance_ref":instance,"session_ref":row["session_ref"],"id":id,"status":row["status"]}));
                }
            }
        }
        if !complete {
            unknown.push(json!({"node_ref":node,"instance_ref":instance}));
        }
    }
    let ok = inventory
        && !lists.is_empty()
        && unknown.is_empty()
        && active.is_empty()
        && children.as_ref().is_some_and(Vec::is_empty);
    let instances = lists
        .iter()
        .map(|(host, id, _)| (host, id))
        .collect::<BTreeSet<_>>();
    json!({"ok":ok,"inventory_complete":inventory,"instances":instances,"incomplete":unknown,"active_or_uncertain":active,"service_processes":children})
}

// KillMode=mixed covers the whole unit, including reparented workers and nested cgroups.
fn collect(dir: &Path, pids: &mut BTreeSet<u32>) -> io::Result<()> {
    for line in fs::read_to_string(dir.join("cgroup.procs"))?.lines() {
        pids.insert(line.parse().map_err(io::Error::other)?);
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            collect(&entry.path(), pids)?;
        }
    }
    Ok(())
}

fn processes() -> Option<Processes> {
    let group = fs::read_to_string("/proc/self/cgroup").ok()?;
    let path = Path::new(group.trim().strip_prefix("0::/")?);
    if path.extension()? != "service"
        || !path
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
    {
        return None;
    }
    let mut pids = BTreeSet::new();
    collect(&Path::new("/sys/fs/cgroup").join(path), &mut pids).ok()?;
    if !pids.remove(&std::process::id()) {
        return None;
    }
    pids.into_iter()
        .map(|pid| {
            Some((
                pid,
                fs::read_to_string(format!("/proc/{pid}/comm"))
                    .ok()?
                    .trim()
                    .to_owned(),
            ))
        })
        .collect()
}

async fn query(peer: &Peer, name: &'static str, args: Value) -> Value {
    tokio::time::timeout(Duration::from_secs(15), peer.call(name, args))
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_default()
}

async fn pages(peer: &Peer, method: &'static str, mut args: Value) -> Vec<Value> {
    let mut pages = vec![];
    let mut seen = BTreeSet::new();
    loop {
        let page = query(peer, method, args.clone()).await;
        let next = page["next_cursor"].clone();
        pages.push(page);
        let Some(cursor) = next.as_str() else { break };
        if cursor.is_empty() || !seen.insert(cursor.to_owned()) || pages.len() >= 1024 {
            break;
        }
        args["cursor"] = next;
    }
    pages
}

async fn inspect(peer: &Peer) -> (bool, Vec<Listing>) {
    let d = query(peer, "discover_instances", json!({"node_ref":peer.host})).await;
    let mut complete = d["complete"] == true && d["next_cursor"].is_null() && covered(&d);
    let mut ids = BTreeSet::new();
    for row in d["instances"].as_array().into_iter().flatten() {
        let Some(id) = row["instance_ref"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
        else {
            complete = false;
            continue;
        };
        complete &= row["node_ref"] == peer.host
            && row.get("availability").is_none_or(|s| s == "available")
            && row["harness"].as_str().is_some_and(|s| !s.is_empty())
            && (id != peer.instance || row["harness"] == peer.harness);
        complete &= ids.insert(id);
    }
    complete &= ids.contains(peer.instance.as_str());
    ids.insert(&peer.instance);
    let lists = futures_util::future::join_all(ids.into_iter().map(|id| {
        let harness = d["instances"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|r| r["instance_ref"] == id)
            .and_then(|r| r["harness"].as_str())
            .unwrap_or(&peer.harness);
        async move {
            let base = json!({"node_ref":peer.host,"instance_ref":id});
            let mut args = base.clone();
            args["scope"] = json!("all");
            let registered = pages(peer, "session_list", args).await;
            let registered_only = registered
                .iter()
                .any(|page| page["scope"] == "authorized_registered_sessions");
            let mut results = vec![(peer.host.clone(), id.to_owned(), registered)];
            if registered_only || matches!(harness, "codex" | "claude" | "zcode") {
                let native = if harness == "codex" {
                    // Only the first metadata page carries the full live controller snapshot.
                    vec![query(peer, "session_inventory", base).await["runtime"].clone()]
                } else {
                    pages(peer, "session_inventory", base).await
                };
                results.push((peer.host.clone(), id.into(), native));
            }
            results
        }
    }))
    .await;
    (complete, lists.into_iter().flatten().collect())
}

type Prepare = fn(Dispatched) -> Dispatched;

/// The peers of this process's own owners, built from one reading of them.
pub(crate) fn local_peers(readers: Vec<Reader>) -> Vec<Peer> {
    readers
        .into_iter()
        .map(|(host, id, harness, server)| local_peer((host, id, harness), Arc::new(server).into(), |r| r))
        .collect()
}

/// The same owners for the machines page.
pub(crate) fn cabinet_peers(readers: Vec<Reader>) -> Vec<Peer> {
    readers
        .into_iter()
        .map(|(host, id, harness, server)| cabinet_peer((host, id, harness), Arc::new(server).into()))
        .collect()
}

/// One owner for the machines page: a listing is one whole snapshot, which waits for a
/// listing slot, so more owners than node slots do not push each other out.
pub(crate) fn cabinet_peer(name: (String, String, String), server: Primary) -> Peer {
    local_peer(name, server, listing::whole)
}

fn local_peer((host, instance, harness): (String, String, String), server: Primary, prepare: Prepare) -> Peer {
    Peer {
        host,
        instance,
        harness,
        call: Box::new(move |name, args| {
            let server = server.clone();
            Box::pin(async move {
                let mut reply = read_local(&server, name, args, prepare).await?;
                if name == "discover_instances" {
                    herder::application::fleet::compat::describe_instances(&mut reply);
                }
                Ok(reply)
            })
        }),
    }
}

/// One call to an owner of this process; a read that met a full owner is tried again.
async fn read_local(
    server: &Primary,
    name: &'static str,
    args: Value,
    prepare: Prepare,
) -> Result<Value, &'static str> {
    for attempt in 0.. {
        let request = herder::mcp::catalog::dispatch(name, args.clone()).map_err(|_| "invalid_request")?;
        let result = server.panel_call(prepare(request)).await.ok_or("unsupported")?;
        let value = result.structured_content;
        // A refused create keeps its own answer: the page shows the reason.
        if result.is_error != Some(true) || matches!(name, "session_create" | "session_create_named") {
            return value.ok_or("fleet_invalid_response");
        }
        let code = value.as_ref().and_then(|v| v["code"].as_str()).unwrap_or_default();
        if !busy::retry_read(name, code, attempt) {
            return Err("fleet_owner_refused");
        }
        tokio::time::sleep(Duration::from_millis(busy::READ_RETRY_DELAYS_MS[attempt])).await;
    }
    unreachable!()
}

/// The owners of a multi-owner process, read again on each request or pass.
pub fn live_readers(live: herder::local_owner::owner_multi::LiveOwners) -> Readers {
    Arc::new(move || live.readers())
}

/// The panel's sources, kept across requests: an owner keeps its snapshot cache,
/// an owner added at runtime gets one when it first appears, and an owner rebuilt by a
/// reconnect gets a new one. With no readers (a single profile) the panel is `own` alone.
pub fn live_sources(readers: Readers, own: crate::panel::Source) -> crate::panel::Sources {
    type Known = (
        String,
        String,
        ScopedTaskServer,
        crate::panel::Source,
    );
    let known = std::sync::Mutex::new(Vec::<Known>::new());
    Arc::new(move || {
        let found = readers();
        if found.is_empty() {
            return Arc::new(vec![own.clone()]);
        }
        let mut known = known.lock().unwrap_or_else(|poison| poison.into_inner());
        for (host, id, kind, server) in found {
            let position = known.iter().position(|(h, i, _, _)| *h == host && *i == id);
            let source = || crate::panel::Source::new(&id, &host, &kind, Arc::new(server.clone()));
            match position {
                Some(index) if known[index].2.same_as(&server) => {}
                Some(index) => known[index] = (host.clone(), id.clone(), server.clone(), source()),
                None => known.push((host.clone(), id.clone(), server.clone(), source())),
            }
        }
        Arc::new(known.iter().map(|(_, _, _, source)| source.clone()).collect())
    })
}

pub fn routes(fleet: Arc<Fleet>, readers: Readers, production: tokio::sync::watch::Receiver<Option<Value>>) -> Router {
    Router::new().route(
        "/api/preflight",
        get(move || async move {
            let local = local_peers(readers());
            let peers = local
                .iter()
                .chain(fleet.peers.iter().map(|peer| &**peer).skip(usize::from(!local.is_empty())));
            let results = futures_util::future::join_all(peers.map(inspect)).await;
            let inventory = results.iter().all(|r| r.0);
            let lists = results.into_iter().flat_map(|r| r.1).collect::<Vec<_>>();
            let mut report = decide(inventory, &lists, processes());
            if let Some(value) = production.borrow().clone() {
                report["production"] = value;
            }
            ([("cache-control", "no-store")], Json(report))
        }),
    )
}

#[cfg(test)]
mod busy_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn native_codex_and_second_page_survive_a_partial_listing() {
        let peer = Peer {
            host: "h".into(),
            instance: "c".into(),
            harness: "codex".into(),
            call: Box::new(|name, args| {
                Box::pin(async move {
                    Ok(match name {
                        "discover_instances" => {
                            json!({"complete":true,"instances":[{"node_ref":"h","instance_ref":"c","harness":"codex"},{"node_ref":"h","instance_ref":"o","harness":"opencode"}]})
                        }
                        "session_inventory" => {
                            json!({"runtime":{"complete":true,"sessions":[{"native_session_id":"unregistered","status":"running"}]}})
                        }
                        "session_list" if args["instance_ref"] == "c" => Value::Null,
                        "session_list" if args["cursor"] == "next" => {
                            json!({"complete":true,"sessions":[{"session_ref":"busy","status":"running"}]})
                        }
                        "session_list" => {
                            json!({"complete":false,"next_cursor":"next","sessions":[]})
                        }
                        _ => unreachable!(),
                    })
                })
            }),
        };
        let (complete, lists) = inspect(&peer).await;
        let report = decide(complete, &lists, Some(vec![]));
        assert_eq!(report["ok"], false);
        assert_eq!(report["incomplete"].as_array().unwrap().len(), 1);
        assert_eq!(report["active_or_uncertain"][0]["id"], "unregistered");
        assert_eq!(report["active_or_uncertain"][1]["id"], "busy");
    }

    #[test]
    fn incomplete_or_busy_never_allows_restart() {
        let idle = json!({"sessions":[{"status":"idle","session_ref":"one"}],"complete":true,"native_coverage_complete":true});
        let mut busy = idle.clone();
        busy["sessions"][0]["status"] = json!("running");
        for (page, children, ok) in [
            (idle.clone(), Some(vec![]), true),
            (idle.clone(), None, false),
            (idle.clone(), Some(vec![(42, "codex".to_owned())]), false),
            (busy, Some(vec![]), false),
            (
                json!({"complete":true,"sessions":[],"coverage":"partial"}),
                Some(vec![]),
                false,
            ),
            (
                json!({"complete":true,"sessions":[],"native_coverage_complete":false}),
                Some(vec![]),
                false,
            ),
            (json!({"complete":true}), Some(vec![]), false),
        ] {
            let report = decide(
                true,
                &[("host".into(), "instance".into(), vec![page])],
                children,
            );
            assert_eq!(report["ok"], ok, "{report}");
        }
        assert_eq!(decide(true, &[], Some(vec![]))["ok"], false);
    }
}
