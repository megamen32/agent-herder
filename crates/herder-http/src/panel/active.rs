//! `GET /api/sessions/active` and `GET /api/sessions/activity/goals`: the
//! "working now" inventory the web UI reads. The panel's session list is the
//! only source: a session whose list status is `running` or `needs_input` is
//! active, observed at the moment of the read. Goals have no Rust source yet,
//! so the goals route says so and the UI reads it as no goals. The session
//! target routes (`/api/session-target`) live in `active/target.rs`.
use super::*;
use chrono::{DateTime, SecondsFormat};

mod target;
mod shared_tasks;
mod unfinished;

/// How long one observation of the list status counts as current.
const ACTIVITY_TTL_MS: i64 = 30_000;
const EVIDENCE: &str = "session-list-status";
/// The answer stays bounded by bytes as well as by rows.
const BYTE_BUDGET: usize = 300 * 1024;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ActiveQuery {
    host_id: Option<String>,
    runtime_host_id: Option<String>,
    harness: Option<String>,
    limit: Option<String>,
    offset: Option<String>,
}

#[derive(Debug, PartialEq)]
pub(super) struct Filter {
    host_id: Option<String>,
    runtime_host_id: Option<String>,
    harness: Option<String>,
    limit: Option<usize>,
    offset: usize,
}

/// Wall clock in milliseconds since the epoch; read only at the edge.
pub(super) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as i64)
}

/// RFC 3339 in UTC with milliseconds: the form the activity fields carry.
pub(super) fn iso(ms: i64) -> String {
    DateTime::from_timestamp_millis(ms)
        .map(|at| at.to_rfc3339_opts(SecondsFormat::Millis, true))
        .unwrap_or_default()
}

/// A plain decimal integer: no sign, no leading zeros.
fn plain_number(raw: &str) -> Option<usize> {
    raw.parse::<usize>().ok().filter(|n| n.to_string() == raw)
}

fn trimmed(raw: Option<String>) -> Option<String> {
    raw.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

fn parse_filter(query: ActiveQuery) -> Result<Filter, &'static str> {
    let limit = match query.limit.as_deref() {
        None => None,
        Some(raw) => Some(
            plain_number(raw)
                .filter(|n| *n >= 1)
                .ok_or("limit must be a positive integer")?,
        ),
    };
    let offset = match query.offset.as_deref() {
        None => 0,
        Some(raw) => plain_number(raw).ok_or("offset must be a non-negative integer")?,
    };
    Ok(Filter {
        host_id: trimmed(query.host_id),
        runtime_host_id: trimmed(query.runtime_host_id),
        harness: trimmed(query.harness).filter(|h| h.as_str() != "all"),
        limit,
        offset,
    })
}

/// Where the session works now: the declared workspace, else where the session
/// list places it. The machine falls back to the owner's host.
pub(super) fn current_target(row: &Value, fallback_host: &str) -> (String, String) {
    let declared = &row["workspace"];
    let host = declared["node_ref"]
        .as_str()
        .filter(|s| !s.is_empty())
        .or_else(|| row["hostId"].as_str().filter(|s| !s.is_empty()))
        .unwrap_or(fallback_host);
    let cwd = declared["path"]
        .as_str()
        .filter(|s| !s.is_empty())
        .or_else(|| row["cwd"].as_str().filter(|s| !s.is_empty()))
        .unwrap_or("");
    (host.to_owned(), cwd.to_owned())
}

/// The list status that proves work: a running session or one waiting for its owner.
fn is_working(status: &str) -> bool {
    matches!(status, "running" | "needs_input")
}

fn workspaces(row: &Value) -> Value {
    let (host, cwd) = current_target(row, "");
    if cwd.is_empty() {
        json!([])
    } else {
        json!([{"hostId": host, "absolutePath": cwd, "source": "session-list"}])
    }
}

/// One activity row of a working session; any other session yields nothing.
fn activity_row(row: &Value, observed: &str, expires: &str) -> Option<Value> {
    let id = row["id"].as_str().filter(|s| !s.is_empty())?;
    let harness = row["harness"].as_str().filter(|s| !s.is_empty())?;
    let status = row["status"].as_str().filter(|s| is_working(s))?;
    let title = row["title"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or(id);
    let mut activity = json!({
        "id": id,
        "harness": harness,
        "title": title,
        "runtimeHostId": row["hostId"].as_str().unwrap_or(""),
        "status": status,
        "activity": {"state": "active", "observedAt": observed, "evidence": EVIDENCE, "expiresAt": expires},
        "workspaces": workspaces(row),
    });
    if let Some(parent) = row["parent"].as_str().filter(|p| !p.is_empty()) {
        activity["parentSessionId"] = json!(parent);
    }
    Some(activity)
}

/// The activity rows of the session list, observed at `now_ms`.
fn activity_rows(rows: &[Value], now_ms: i64) -> Vec<Value> {
    let observed = iso(now_ms);
    let expires = iso(now_ms + ACTIVITY_TTL_MS);
    rows.iter()
        .filter_map(|row| activity_row(row, &observed, &expires))
        .collect()
}

fn same_text(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

fn matches(row: &Value, filter: &Filter) -> bool {
    let host_ok = filter.host_id.as_deref().is_none_or(|wanted| {
        row["workspaces"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|w| w["hostId"].as_str().is_some_and(|h| same_text(h, wanted)))
    });
    let runtime_ok = filter.runtime_host_id.as_deref().is_none_or(|wanted| {
        row["runtimeHostId"]
            .as_str()
            .is_some_and(|h| same_text(h, wanted))
    });
    let harness_ok = filter
        .harness
        .as_deref()
        .is_none_or(|wanted| row["harness"] == wanted);
    host_ok && runtime_ok && harness_ok
}

/// The longest prefix of `rows` that fits the row limit and the byte budget.
/// The first row always fits, so one large row cannot empty the answer.
fn bounded(rows: &[Value], limit: Option<usize>) -> Vec<Value> {
    let mut visible = Vec::new();
    let mut bytes = 0;
    for row in rows {
        if limit.is_some_and(|n| visible.len() >= n) {
            break;
        }
        let size = row.to_string().len();
        if !visible.is_empty() && bytes + size > BYTE_BUDGET {
            break;
        }
        bytes += size;
        visible.push(row.clone());
    }
    visible
}

/// The whole answer: the matching working sessions, one page, and the counts.
/// `partial` says the session list was not complete when it was read.
pub(super) fn inventory_body(rows: &[Value], filter: &Filter, partial: bool, now_ms: i64) -> Value {
    let matched: Vec<Value> = activity_rows(rows, now_ms)
        .into_iter()
        .filter(|row| matches(row, filter))
        .collect();
    let total = matched.len();
    let page = matched.get(filter.offset..).unwrap_or_default();
    let sessions = bounded(page, filter.limit);
    let waiting = matched
        .iter()
        .filter(|row| row["status"] == "needs_input")
        .count();
    let children = matched
        .iter()
        .filter(|row| row.get("parentSessionId").is_some())
        .count();
    json!({
        "sessions": sessions,
        "total": total,
        "limited": sessions.len() < total,
        "partial": partial,
        "countIsLowerBound": partial,
        "activeCount": total,
        "activeRunningCount": total - waiting,
        "activeWaitingCount": waiting,
        "activeRootCount": total - children,
        "activeChildCount": children,
        "filters": {
            "hostId": filter.host_id,
            "runtimeHostId": filter.runtime_host_id,
            "harness": filter.harness,
            "limit": filter.limit,
            "offset": filter.offset,
        },
        "fetchedAt": iso(now_ms),
    })
}

pub(super) async fn list_active(
    State(panel): State<Panel>,
    Query(query): Query<ActiveQuery>,
) -> Result<Json<Value>, Error> {
    let filter = parse_filter(query).map_err(|m| error(StatusCode::BAD_REQUEST, m))?;
    let listing = panel.listing().await;
    let partial = !listing.degraded.is_empty() || listing.warming;
    Ok(Json(inventory_body(
        &listing.rows,
        &filter,
        partial,
        now_ms(),
    )))
}

/// The goals of the sessions have no Rust source yet: the UI reads this as no goals.
pub(super) fn goals_body() -> Value {
    json!({"goals": [], "source": "unavailable", "reason": "runtime_state_unavailable"})
}

async fn goals() -> Json<Value> {
    Json(goals_body())
}

pub(super) fn routes() -> Router<Panel> {
    Router::new()
        .route("/api/sessions/active", get(list_active))
        .route("/api/sessions/activity/goals", get(goals))
        .merge(target::routes())
        .merge(shared_tasks::routes())
        .merge(unfinished::routes())
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000_000;

    fn list_row(id: &str, status: &str) -> Value {
        json!({"id": id, "harness": "codex", "hostId": "server-100", "status": status,
            "title": format!("title {id}"), "cwd": "/work/a"})
    }

    fn active_ids(body: &Value) -> Vec<String> {
        body["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["id"].as_str().unwrap().to_owned())
            .collect()
    }

    fn filter(host: Option<&str>, runtime: Option<&str>, harness: Option<&str>) -> Filter {
        Filter {
            host_id: host.map(str::to_owned),
            runtime_host_id: runtime.map(str::to_owned),
            harness: harness.map(str::to_owned),
            limit: None,
            offset: 0,
        }
    }

    #[test]
    fn iso_is_utc_with_milliseconds() {
        assert_eq!(iso(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso(1_500), "1970-01-01T00:00:01.500Z");
    }

    #[test]
    fn only_running_and_waiting_sessions_are_active() {
        let rows = [
            list_row("a", "running"),
            list_row("b", "needs_input"),
            list_row("c", "idle"),
            list_row("d", "unknown"),
        ];
        let ids: Vec<_> = activity_rows(&rows, NOW)
            .iter()
            .map(|r| r["id"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(ids, ["a", "b"]);
    }

    #[test]
    fn an_active_row_carries_the_observation_and_its_expiry() {
        let row = activity_row(
            &list_row("a", "running"),
            &iso(NOW),
            &iso(NOW + ACTIVITY_TTL_MS),
        )
        .unwrap();
        assert_eq!(row["runtimeHostId"], "server-100");
        assert_eq!(row["activity"]["state"], "active");
        assert_eq!(row["activity"]["evidence"], "session-list-status");
        assert_eq!(row["activity"]["observedAt"], iso(NOW));
        assert_eq!(row["activity"]["expiresAt"], iso(NOW + 30_000));
        assert_eq!(row["workspaces"][0]["absolutePath"], "/work/a");
        assert!(row.get("parentSessionId").is_none());
    }

    #[test]
    fn rows_without_identity_or_status_are_skipped() {
        let observed = iso(NOW);
        for bad in [
            json!({"harness": "codex", "status": "running"}),
            json!({"id": "x", "status": "running"}),
            json!({"id": "", "harness": "codex", "status": "running"}),
            json!({"id": "x", "harness": "codex"}),
        ] {
            assert!(activity_row(&bad, &observed, &observed).is_none(), "{bad}");
        }
    }

    #[test]
    fn a_declared_workspace_wins_over_the_listed_cwd() {
        let row = json!({"hostId": "server-100", "cwd": "/list",
            "workspace": {"node_ref": "server-44", "path": "/declared"}});
        assert_eq!(
            current_target(&row, "x"),
            ("server-44".into(), "/declared".into())
        );
        let plain = json!({"hostId": "server-100", "cwd": "/list", "workspace": null});
        assert_eq!(
            current_target(&plain, "x"),
            ("server-100".into(), "/list".into())
        );
        assert_eq!(
            current_target(&json!({}), "fallback"),
            ("fallback".into(), "".into())
        );
    }

    #[test]
    fn filters_select_by_host_runtime_and_harness() {
        let rows = [list_row("a", "running")];
        let cases = [
            (filter(None, None, None), 1),
            (filter(Some("SERVER-100"), None, None), 1),
            (filter(Some("server-44"), None, None), 0),
            (filter(None, Some("server-100"), None), 1),
            (filter(None, Some("server-44"), None), 0),
            (filter(None, None, Some("codex")), 1),
            (filter(None, None, Some("opencode")), 0),
        ];
        for (f, expected) in cases {
            let body = inventory_body(&rows, &f, false, NOW);
            assert_eq!(body["total"], expected, "{f:?}");
        }
    }

    #[test]
    fn counts_split_running_from_waiting_and_roots_from_children() {
        let mut child = list_row("c", "running");
        child["parent"] = json!("root-1");
        let rows = [
            list_row("a", "running"),
            list_row("b", "needs_input"),
            child,
        ];
        let body = inventory_body(&rows, &filter(None, None, None), false, NOW);
        assert_eq!(body["activeCount"], 3);
        assert_eq!(body["activeRunningCount"], 2);
        assert_eq!(body["activeWaitingCount"], 1);
        assert_eq!(body["activeRootCount"], 2);
        assert_eq!(body["activeChildCount"], 1);
        assert_eq!(body["fetchedAt"], iso(NOW));
    }

    #[test]
    fn pages_follow_offset_and_limit_and_report_truncation() {
        let rows = [
            list_row("a", "running"),
            list_row("b", "running"),
            list_row("c", "running"),
        ];
        let page = |limit, offset| {
            let f = Filter {
                limit,
                offset,
                ..filter(None, None, None)
            };
            inventory_body(&rows, &f, false, NOW)
        };
        let first = page(Some(2), 0);
        assert_eq!(active_ids(&first), ["a", "b"]);
        assert_eq!(first["limited"], true);
        assert_eq!(first["total"], 3);
        assert_eq!(active_ids(&page(Some(2), 2)), ["c"]);
        assert_eq!(active_ids(&page(None, 1)), ["b", "c"]);
        let past = page(None, 9);
        assert!(active_ids(&past).is_empty());
        assert_eq!(past["limited"], true);
    }

    #[test]
    fn partial_is_reported_and_marks_the_count_as_a_lower_bound() {
        let body = inventory_body(
            &[list_row("a", "running")],
            &filter(None, None, None),
            true,
            NOW,
        );
        assert_eq!(body["partial"], true);
        assert_eq!(body["countIsLowerBound"], true);
    }

    #[test]
    fn byte_budget_keeps_the_first_row_and_cuts_the_rest() {
        let big = json!({"id": "x", "pad": "y".repeat(BYTE_BUDGET)});
        let small = json!({"id": "s"});
        assert_eq!(
            bounded(&[big.clone(), small.clone()], None),
            vec![big.clone()]
        );
        assert_eq!(
            bounded(&[small.clone(), small.clone()], Some(1)),
            vec![small.clone()]
        );
        assert_eq!(bounded(&[small.clone(), big], None), vec![small]);
    }

    #[test]
    fn query_parsing_accepts_plain_numbers_only() {
        let parse = |limit: Option<&str>, offset: Option<&str>| {
            parse_filter(ActiveQuery {
                host_id: Some(" ".into()),
                runtime_host_id: None,
                harness: Some("all".into()),
                limit: limit.map(str::to_owned),
                offset: offset.map(str::to_owned),
            })
        };
        assert_eq!(parse(None, None), Ok(filter(None, None, None)));
        assert_eq!(
            parse(Some("5"), Some("2")).map(|f| (f.limit, f.offset)),
            Ok((Some(5), 2))
        );
        for (limit, offset) in [
            (Some("0"), None),
            (Some("05"), None),
            (Some("+5"), None),
            (Some("x"), None),
            (None, Some("-1")),
            (None, Some("")),
        ] {
            assert!(parse(limit, offset).is_err(), "{limit:?} {offset:?}");
        }
    }

    #[test]
    fn goals_are_unavailable_until_a_runtime_source_exists() {
        assert_eq!(
            goals_body(),
            json!({"goals": [], "source": "unavailable", "reason": "runtime_state_unavailable"})
        );
    }
}
