use herder::application::account_names::{self, Names, identify, of_instance};
use super::{Error, Panel, actions::labels};
use axum::{
    Extension, Json,
    extract::{Query, State},
};
use herder::application::started_by::{By, chosen};
use serde_json::{Value, json};
use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet, HashMap},
    time::SystemTime,
};

type Params = Vec<(String, String)>;

fn field<'a>(row: &'a Value, key: &str) -> &'a str {
    row[key].as_str().unwrap_or("")
}

fn timestamp(value: &Value) -> Option<i64> {
    value.as_i64().or_else(|| {
        chrono::DateTime::parse_from_rfc3339(value.as_str()?)
            .ok()
            .map(|d| d.timestamp_millis())
    })
}

fn pin_key(row: &Value) -> Option<String> {
    let id = if row["remote"] == true {
        None
    } else {
        row.pointer("/meta/nativeSessionId").and_then(Value::as_str)
    }
    .unwrap_or(field(row, "id"));
    let parts = [field(row, "hostId"), field(row, "harness"), id];
    parts
        .iter()
        .all(|s| !s.is_empty())
        .then(|| json!(parts).to_string())
}

fn key(row: &Value) -> String {
    if row["remote"] == true {
        format!("mesh:{}", json!([row["hostId"], row["harness"], row["id"]]))
    } else {
        format!("{}:{}", field(row, "harness"), field(row, "id"))
    }
}

fn project<'a>(mut row: &'a Value, index: &BTreeMap<String, &'a Value>) -> &'a str {
    let mut seen = BTreeSet::new();
    while let Some(parent) = row
        .pointer("/meta/parentSessionKey")
        .and_then(Value::as_str)
    {
        if !seen.insert(parent) {
            break;
        }
        let Some(next) = index.get(parent) else { break };
        row = next;
    }
    match field(row, "cwd") {
        "" => "(папка не указана)",
        cwd => cwd,
    }
}

/// Pure total order for the activity sort: dated rows newest first, undated rows last.
fn activity_order(a: Option<i64>, b: Option<i64>) -> Ordering {
    match (a, b) {
        (Some(a), Some(b)) => b.cmp(&a),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

fn compare(a: &Value, b: &Value, sort: &str) -> Ordering {
    let status = |v: &Value| {
        ["running", "needs_input", "error", "idle", "stopped"]
            .iter()
            .position(|s| v["status"] == *s)
            .unwrap_or(99)
    };
    let created = |v: &Value| {
        timestamp(
            v.get("createdAt")
                .or_else(|| v.pointer("/meta/createdAt"))
                .unwrap_or(&Value::Null),
        )
        .unwrap_or(0)
    };
    let order = match sort {
        "created" => created(b).cmp(&created(a)),
        "status" => status(a).cmp(&status(b)),
        // Newest first; rows without a usable timestamp sort after every dated row.
        // (`zip` made undated rows equal to everything, which is not a total order.)
        "activity" => activity_order(timestamp(&a["lastActivity"]), timestamp(&b["lastActivity"])),
        attr => field(a, attr)
            .to_lowercase()
            .cmp(&field(b, attr).to_lowercase()),
    };
    order.then_with(|| key(a).cmp(&key(b)))
}

fn label_key(row: &Value) -> String {
    labels::address_key(field(row, "hostId"), field(row, "harness"), field(row, "id"))
}

/// Pure: the owner's choice by hand on a row wins over the rule's answer.
fn with_choices(rows: &mut [Value], choices: &HashMap<String, By>) {
    for row in rows {
        if let Some(answer) = choices.get(&label_key(row)).copied().and_then(chosen) {
            row["startedBy"] = json!(answer);
        }
    }
}

/// Pure: whose account a chat runs on, where its instance tells it.
fn with_accounts(rows: &mut [Value], known: &[(String, i64)], names: &Names) {
    for row in rows {
        let Some(name) = row["instanceId"].as_str().and_then(|i| of_instance(i, known)) else { continue };
        // The names in the proxy's settings are those of GPT accounts.
        let whose = identify(names, herder::adapters::profiles::THREAD_OWNER, &Value::Null, Some(name));
        row["account"] = json!(whose.name());
        row["accountId"] = json!(whose.id);
    }
}

/// «Мои» keeps whatever is not an agent's: an unknown start may be the owner's.
fn started_mismatch(selected: &str, row: &Value) -> bool {
    let agent = row["startedBy"]["by"] == "agent";
    match selected {
        "mine" => agent,
        "agents" => !agent,
        _ => false,
    }
}

fn page(rows: &[Value], params: &Params, host: &str, now: i64) -> Value {
    let param = |name: &str| {
        params
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
            .unwrap_or("")
    };
    let index = rows.iter().map(|r| (key(r), r)).collect();
    let projects: BTreeSet<_> = rows.iter().map(|r| project(r, &index)).collect();
    let choices = |attr: &str| {
        rows.iter()
            .map(|r| field(r, attr))
            .filter(|s| !s.is_empty())
            .collect::<BTreeSet<_>>()
    };
    let cwds = choices("cwd");
    let harnesses = choices("harness");
    let mut hosts = BTreeMap::from([(host, host)]);
    for r in rows {
        let id = field(r, "hostId");
        if !id.is_empty() {
            hosts.insert(id, r["hostLabel"].as_str().unwrap_or(id));
        }
    }
    let host_id = if hosts.contains_key(param("host")) {
        param("host")
    } else {
        ""
    };
    let cwd = if cwds.contains(param("folder")) {
        param("folder")
    } else {
        ""
    };
    let selected_project = if projects.contains(param("project")) {
        param("project")
    } else {
        ""
    };
    let harness = if harnesses.contains(param("harness")) {
        param("harness")
    } else {
        ""
    };
    let status = match param("status") {
        "working" => "working",
        "waiting" => "waiting",
        _ => "all",
    };
    let sort = match param("sort") {
        v @ ("created" | "title" | "cwd" | "status" | "harness") => v,
        _ => "activity",
    };
    let scope = match param("scope") {
        v @ ("all" | "running") => v,
        _ => "recent",
    };
    let show_all = param("includeFinished") != "0";
    let started = match param("startedBy") {
        v @ ("mine" | "agents") => v,
        _ => "",
    };
    let search = param("search").trim();
    let needle = search.to_lowercase();
    let pins: BTreeMap<_, _> = params
        .iter()
        .filter(|(k, _)| k == "pin")
        .enumerate()
        .map(|(i, (_, v))| (v.as_str(), i))
        .collect();
    let rank = |v: &Value| {
        pin_key(v)
            .and_then(|k| pins.get(k.as_str()).copied())
            .unwrap_or(usize::MAX)
    };
    let mut filtered = Vec::new();
    let mut by_harness = BTreeMap::new();
    let (mut total, mut working, mut waiting) = (0, 0, 0);
    for r in rows {
        let state = field(r, "status");
        let mismatch = |selected: &str, actual: &str| {
            !selected.is_empty() && !actual.is_empty() && selected != actual
        };
        if mismatch(host_id, field(r, "hostId"))
            || started_mismatch(started, r)
            || mismatch(cwd, field(r, "cwd"))
            || (!field(r, "cwd").is_empty() && mismatch(selected_project, project(r, &index)))
            || (!show_all && matches!(state, "completed" | "error" | "stopped"))
            || (scope == "running" && state != "running")
            || (scope == "recent"
                && state != "running"
                && timestamp(&r["lastActivity"]).is_some_and(|ts| ts < now - 86_400_000))
            || !["id", "title", "harness", "cwd", "lastMessage"]
                .iter()
                .any(|k| field(r, k).to_lowercase().contains(&needle))
        {
            continue;
        }
        let matches_status = match status {
            "working" => state == "running",
            "waiting" => state == "idle",
            _ => true,
        };
        if matches_status {
            *by_harness.entry(field(r, "harness")).or_insert(0) += 1;
        }
        if !harness.is_empty() && harness != field(r, "harness") {
            continue;
        }
        total += 1;
        working += usize::from(state == "running");
        waiting += usize::from(state == "idle");
        if matches_status {
            filtered.push(r);
        }
    }
    filtered.sort_by(|a, b| rank(a).cmp(&rank(b)).then_with(|| compare(a, b, sort)));
    let limit = param("limit")
        .parse::<i64>()
        .ok()
        .filter(|n| *n != 0)
        .unwrap_or(100)
        .clamp(1, 500) as usize;
    let offset = param("cursor")
        .parse::<usize>()
        .unwrap_or(0)
        .min(filtered.len());
    let mut count = 0;
    let mut bytes = 0;
    for row in filtered.iter().skip(offset).take(limit) {
        let size = row.to_string().len();
        if count > 0 && bytes + size > 300 * 1024 {
            break;
        }
        bytes += size;
        count += 1;
    }
    let next = offset + count;
    json!({"sessions":filtered[offset..next],"total":filtered.len(),"nextCursor":(next<filtered.len()).then(||next.to_string()),
      "applied":{"hostId":host_id,"cwd":cwd,"project":selected_project,"harness":harness,"search":search,"sort":sort,"scope":scope,"status":status,"showAll":show_all,"startedBy":started},
      "options":{"cwds":cwds,"projects":projects,"harnesses":harnesses,"hosts":hosts.into_iter().map(|(id,label)|json!({"hostId":id,"label":label})).collect::<Vec<_>>()},
      "counts":{"working":working,"waiting":waiting,"total":total,"byHarness":by_harness.into_iter().map(|(h,n)|json!({"harness":h,"count":n})).collect::<Vec<_>>()}})
}

pub(super) async fn list(
    State(panel): State<Panel>,
    Query(params): Query<Params>,
    dir: Option<Extension<labels::LabelDirectory>>,
) -> Result<Json<Value>, Error> {
    let listing = panel.listing().await;
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64;
    let mut rows = listing.rows.clone();
    let keys: Vec<String> = rows.iter().map(label_key).collect();
    let dir = dir.map(|d| d.0.0.clone()).or_else(labels::default_directory);
    let choices = match dir {
        Some(dir) => tokio::task::spawn_blocking(move || labels::choices(&dir, &keys)).await.unwrap_or_default(),
        None => HashMap::new(),
    };
    with_choices(&mut rows, &choices);
    let (known, names) = tokio::task::spawn_blocking(account_names::known).await.unwrap_or_default();
    with_accounts(&mut rows, &known, &names);
    let mut result = page(&rows, &params, &panel.host, now);
    result["warming"] = json!(listing.warming);
    result["partial"] = json!(!listing.degraded.is_empty());
    result["degraded"] = json!(listing.degraded);
    Ok(Json(result))
}

/// `ok` — full coverage; `partial` — sessions were read but coverage is incomplete (still shown); `error` — nothing readable.
fn rescan_status(listing: &Value) -> &'static str {
    if !listing["sessions"].is_array() {
        "error"
    } else if listing["complete"] == true && listing["native_coverage_complete"] != false {
        "ok"
    } else {
        "partial"
    }
}

pub(super) async fn rescan(
    State(panel): State<Panel>,
    axum::Extension(events): axum::Extension<super::events::Journal>,
) -> Result<Json<Value>, Error> {
    let listing = panel.call("session_list", json!({})).await?;
    events.changed("herder://sessions");
    Ok(Json(
        json!({"results":[{"harness":panel.harness,"status":rescan_status(&listing)}]}),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn row(id: &str) -> Value {
        json!({"id":id,"title":id,"hostId":"test","cwd":"/work","status":"idle","harness":"codex"})
    }
    fn with_activity(id: &str, at: Option<i64>) -> Value {
        let mut r = row(id);
        if let Some(ms) = at {
            r["lastActivity"] = json!(ms);
        }
        r
    }
    #[test]
    fn a_chat_names_the_account_it_runs_on() {
        let mut rows = vec![json!({"instanceId":"chatgpt-maha-srv"}), json!({"instanceId":"chatgpt-pro100-srv"}), json!({"instanceId":"opencode"}), json!({})];
        let known = [("maha".to_owned(), 0), ("pro100".to_owned(), 0)];
        let names = Names { aliases: [("codex:maha".to_owned(), "Маха".to_owned())].into(), ..Names::default() };
        with_accounts(&mut rows, &known, &names);
        let seen: Vec<_> = rows.iter().map(|r| (r["account"].as_str(), r["accountId"].as_str())).collect();
        assert_eq!(seen, [(Some("Маха"), Some("codex:maha")), (Some("pro100"), Some("codex:pro100")), (None, None), (None, None)]);
    }
    #[test]
    fn a_choice_by_hand_wins_and_the_filter_splits_mine_from_agents() {
        let mut rows = vec![
            json!({"id":"w","hostId":"h","harness":"opencode","status":"idle","startedBy":{"by":"agent","reason":"workflow"}}),
            json!({"id":"t","hostId":"h","harness":"claude","status":"idle","startedBy":{"by":"owner","reason":"project_thread"}}),
            json!({"id":"s","hostId":"h","harness":"opencode","status":"idle","startedBy":{"by":"unknown","reason":"unknown"}}),
        ];
        let choices = HashMap::from([(label_key(&rows[2]), By::Agent), (label_key(&rows[0]), By::Unknown)]);
        with_choices(&mut rows, &choices);
        assert_eq!(rows[2]["startedBy"], json!({"by":"agent","reason":"owner_choice"}));
        assert_eq!(rows[0]["startedBy"]["reason"], "workflow", "an unknown choice is no choice");
        let ids = |started: &str| {
            let params = vec![("startedBy".to_owned(), started.to_owned()), ("scope".to_owned(), "all".to_owned())];
            page(&rows, &params, "h", 0)["sessions"].as_array().unwrap().iter().map(|r| r["id"].as_str().unwrap().to_owned()).collect::<BTreeSet<_>>()
        };
        assert_eq!(ids("mine"), BTreeSet::from(["t".to_owned()]));
        assert_eq!(ids("agents"), BTreeSet::from(["w".to_owned(), "s".to_owned()]));
        assert_eq!(ids("").len(), 3);
    }

    #[test]
    fn activity_order_is_total_when_some_rows_have_no_activity() {
        let rows = [Some(5), None, Some(9), None, Some(1)].map(|at| with_activity(&format!("{at:?}"), at));
        for a in &rows {
            for b in &rows {
                assert_eq!(compare(a, b, "activity"), compare(b, a, "activity").reverse());
                for c in &rows {
                    if compare(a, b, "activity").is_le() && compare(b, c, "activity").is_le() {
                        assert!(compare(a, c, "activity").is_le(), "not transitive");
                    }
                }
            }
        }
    }
    #[test]
    fn activity_sort_puts_dated_rows_newest_first_then_undated_without_panicking() {
        let rows = (0..300)
            .map(|i| with_activity(&format!("{i:03}"), (i % 3 != 0).then_some((i * 7919 % 1000) as i64)))
            .collect::<Vec<_>>();
        let page = page(&rows, &vec![("limit".into(), "500".into())], "test", 0);
        let got = page["sessions"].as_array().unwrap();
        assert_eq!(got.len(), 300);
        let stamps = got.iter().map(|r| r["lastActivity"].as_i64()).collect::<Vec<_>>();
        let dated = stamps.iter().take_while(|s| s.is_some()).count();
        assert_eq!(dated, 200);
        assert!(stamps[..dated].windows(2).all(|w| w[0] >= w[1]));
        assert!(stamps[dated..].iter().all(Option::is_none));
    }
    #[test]
    fn query_over_full_inventory_then_pin_count_and_page() {
        let mut rows = (0..105).map(|i| row(&i.to_string())).collect::<Vec<_>>();
        rows.push(row("target-a"));
        let mut pinned = row("target-z");
        pinned["meta"] = json!({"nativeSessionId":"stable"});
        pinned["status"] = json!("running");
        pinned["title"] = json!("x".repeat(300 * 1024));
        rows.push(pinned);
        let params = vec![
            ("search".into(), "target".into()),
            ("sort".into(), "title".into()),
            ("pin".into(), json!(["test", "codex", "stable"]).to_string()),
        ];
        let first = page(&rows, &params, "test", 0);
        assert_eq!(first["sessions"].as_array().unwrap().len(), 1);
        assert_eq!(first["sessions"][0]["id"], "target-z");
        assert_eq!(first["total"], 2);
        assert_eq!(first["counts"]["working"], 1);
        assert_eq!(first["counts"]["waiting"], 1);
        assert_eq!(first["nextCursor"], "1");
        let mut params = params;
        params.push(("cursor".into(), "1".into()));
        assert_eq!(
            page(&rows, &params, "test", 0)["sessions"][0]["id"],
            "target-a"
        );
    }
    #[test]
    fn recent_keeps_unknown_dates_and_stale_controls_are_cleared() {
        let mut old = row("old");
        old["lastActivity"] = json!("2020-01-01T00:00:00Z");
        let mut running = old.clone();
        running["id"] = json!("active");
        running["status"] = json!("running");
        let result = page(
            &[old, running, row("unknown-date")],
            &vec![("project".into(), "missing".into())],
            "test",
            1_800_000_000_000,
        );
        assert_eq!(result["total"], 2);
        assert_eq!(result["applied"]["project"], "");
    }
    #[test]
    fn activity_order_is_total_when_some_rows_have_no_last_activity() {
        let dated = |id: &str, at: &str| {
            let mut r = row(id);
            r["lastActivity"] = json!(at);
            r
        };
        let rows = [
            dated("z-new", "2026-12-18T00:00:00Z"),
            dated("a-old", "2026-12-01T00:00:00Z"),
            row("m-undated"),
        ];
        // transitivity: a<=b and b<=c must give a<=c, for every triple
        for a in &rows {
            for b in &rows {
                for c in &rows {
                    if compare(a, b, "activity") != Ordering::Greater
                        && compare(b, c, "activity") != Ordering::Greater
                    {
                        assert_ne!(compare(a, c, "activity"), Ordering::Greater);
                    }
                }
            }
        }
        // a large mixed listing sorts without panicking: newest first, undated last
        let mut many: Vec<Value> = (0..1500)
            .map(|i| {
                if i % 3 == 0 {
                    row(&format!("u{i}"))
                } else {
                    dated(&format!("d{i}"), &format!("2026-12-{:02}T00:00:{:02}Z", 1 + i % 28, i % 60))
                }
            })
            .collect();
        many.sort_by(|a, b| compare(a, b, "activity"));
        let first_undated = many.iter().position(|r| r.get("lastActivity").is_none()).unwrap();
        assert!(many[first_undated..].iter().all(|r| r.get("lastActivity").is_none()));
    }
    #[test]
    fn rescan_reports_partial_coverage_as_partial_not_error() {
        let ok = json!({"sessions":[],"complete":true});
        let partial = json!({"sessions":[{"id":"a"}],"complete":false});
        let native = json!({"sessions":[{"id":"a"}],"complete":true,"native_coverage_complete":false});
        assert_eq!(rescan_status(&ok), "ok");
        assert_eq!(rescan_status(&partial), "partial");
        assert_eq!(rescan_status(&native), "partial");
        assert_eq!(rescan_status(&json!({"error":"x"})), "error");
        assert_eq!(rescan_status(&json!({"sessions":"no"})), "error");
    }
}
