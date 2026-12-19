//! `GET` and `POST /api/session-target`: the work machine and directory of one
//! live session. GET reads where the session works now from the session list.
//! POST declares a new place through the `session_set_workspace` tool and
//! answers with the receipt the UI reads: updated, unchanged or unsupported.
use super::*;

const SESSION_REQUIRED: &str = "sessionId is required";
const HARNESS_REQUIRED: &str = "harness is required";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ReadQuery {
    session_id: Option<String>,
    harness: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ApplyBody {
    session_id: Option<String>,
    harness: Option<String>,
    host_id: Option<String>,
    cwd: Option<String>,
}

/// A validated request: the session, and the place asked for when it is a change.
#[derive(Debug, PartialEq)]
pub(super) struct Request {
    session_id: String,
    harness: String,
    host_id: Option<String>,
    cwd: Option<String>,
}

fn trimmed(raw: Option<String>) -> Option<String> {
    raw.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

fn parse_read(query: ReadQuery) -> Result<Request, &'static str> {
    Ok(Request {
        session_id: trimmed(query.session_id).ok_or(SESSION_REQUIRED)?,
        harness: trimmed(query.harness).ok_or(HARNESS_REQUIRED)?,
        host_id: None,
        cwd: None,
    })
}

fn parse_apply(body: ApplyBody) -> Result<Request, &'static str> {
    let host_id = trimmed(body.host_id);
    let cwd = trimmed(body.cwd);
    if host_id.is_none() && cwd.is_none() {
        return Err("Provide hostId or cwd");
    }
    Ok(Request {
        session_id: trimmed(body.session_id).ok_or(SESSION_REQUIRED)?,
        harness: trimmed(body.harness).ok_or(HARNESS_REQUIRED)?,
        host_id,
        cwd,
    })
}

/// The receipt the UI reads. `now` is the place reported, `previous` the one before.
fn receipt(
    request: &Request,
    now: (&str, &str),
    previous: (&str, &str),
    state: &str,
    reason: Option<&str>,
) -> Value {
    let mut body = json!({
        "sessionId": request.session_id,
        "harness": request.harness,
        "hostId": now.0,
        "cwd": now.1,
        "previous": {"hostId": previous.0, "cwd": previous.1},
        "state": state,
    });
    if let Some(reason) = reason {
        body["reason"] = json!(reason);
    }
    body
}

/// What the POST handler does next: answer without a change, or declare the place.
#[derive(Debug, PartialEq)]
pub(super) enum Plan {
    Answer(Value),
    Declare {
        host: String,
        cwd: String,
        args: Value,
    },
}

/// Decides the change from the current place and the request. An empty field keeps
/// the current value. A machine change needs a directory, so it is refused without one.
pub(super) fn plan(
    request: &Request,
    current: (&str, &str),
    session_ref: &str,
    now_ms: i64,
) -> Plan {
    let (host, cwd) = current;
    let target_host = request.host_id.as_deref().unwrap_or(host);
    let target_cwd = request.cwd.as_deref().unwrap_or(cwd);
    if same_text(target_host, host) && target_cwd == cwd {
        return Plan::Answer(receipt(request, current, current, "unchanged", None));
    }
    if target_cwd.is_empty() {
        return Plan::Answer(receipt(
            request,
            (target_host, target_cwd),
            current,
            "unsupported",
            Some("workspace_path_required"),
        ));
    }
    Plan::Declare {
        host: target_host.to_owned(),
        cwd: target_cwd.to_owned(),
        args: json!({
            "session_ref": session_ref,
            "workspace": {"node_ref": target_host, "path": target_cwd},
            "request_key": format!("session-target:{session_ref}:{now_ms}"),
        }),
    }
}

/// The receipt of a declared place: the workspace the tool stored, else the one planned.
pub(super) fn applied(
    request: &Request,
    planned: (&str, &str),
    previous: (&str, &str),
    result: &Value,
) -> Value {
    let host = result
        .pointer("/workspace/node_ref")
        .and_then(Value::as_str)
        .unwrap_or(planned.0);
    let cwd = result
        .pointer("/workspace/path")
        .and_then(Value::as_str)
        .unwrap_or(planned.1);
    receipt(request, (host, cwd), previous, "updated", None)
}

/// The owner panel of the session, the session's row in its list, and its session ref.
async fn locate(panel: &Panel, request: &Request) -> Result<(Panel, Value, String), Error> {
    let (owner, context) = panel
        .target(&request.harness, None, &request.session_id)
        .await?;
    let session_ref = context["session_ref"]
        .as_str()
        .ok_or_else(|| error(StatusCode::BAD_GATEWAY, "invalid session ref"))?
        .to_owned();
    let page = owner.call("session_list", json!({})).await?;
    let row = page["sessions"]
        .as_array()
        .and_then(|rows| {
            rows.iter()
                .find(|r| r["session_ref"] == session_ref.as_str())
        })
        .cloned()
        .ok_or_else(|| error(StatusCode::CONFLICT, "unverified session"))?;
    Ok((owner, row, session_ref))
}

fn bad_request(code: &str) -> Error {
    error(StatusCode::BAD_REQUEST, code)
}

async fn read_target(
    State(panel): State<Panel>,
    Query(query): Query<ReadQuery>,
) -> Result<Json<Value>, Error> {
    let request = parse_read(query).map_err(bad_request)?;
    let (owner, row, _) = locate(&panel, &request).await?;
    let (host, cwd) = current_target(&row, &owner.host);
    let current = (host.as_str(), cwd.as_str());
    Ok(Json(receipt(&request, current, current, "unchanged", None)))
}

async fn apply_target(
    State(panel): State<Panel>,
    Json(body): Json<ApplyBody>,
) -> Result<Json<Value>, Error> {
    let request = parse_apply(body).map_err(bad_request)?;
    let (owner, row, session_ref) = locate(&panel, &request).await?;
    let (host, cwd) = current_target(&row, &owner.host);
    let current = (host.as_str(), cwd.as_str());
    match plan(&request, current, &session_ref, now_ms()) {
        Plan::Answer(answer) => Ok(Json(answer)),
        Plan::Declare { host, cwd, args } => {
            let result = owner.call("session_set_workspace", args).await?;
            Ok(Json(applied(&request, (&host, &cwd), current, &result)))
        }
    }
}

pub(super) fn routes() -> Router<Panel> {
    Router::new().route("/api/session-target", get(read_target).post(apply_target))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 42;

    fn request(host: Option<&str>, cwd: Option<&str>) -> Request {
        Request {
            session_id: "s1".into(),
            harness: "codex".into(),
            host_id: host.map(str::to_owned),
            cwd: cwd.map(str::to_owned),
        }
    }

    fn read(session: Option<&str>, harness: Option<&str>) -> ReadQuery {
        ReadQuery {
            session_id: session.map(str::to_owned),
            harness: harness.map(str::to_owned),
        }
    }

    fn apply(
        session: Option<&str>,
        harness: Option<&str>,
        host: Option<&str>,
        cwd: Option<&str>,
    ) -> ApplyBody {
        ApplyBody {
            session_id: session.map(str::to_owned),
            harness: harness.map(str::to_owned),
            host_id: host.map(str::to_owned),
            cwd: cwd.map(str::to_owned),
        }
    }

    #[test]
    fn read_needs_a_session_and_a_harness() {
        assert!(parse_read(read(Some(" s1 "), Some("codex"))).is_ok());
        assert_eq!(parse_read(read(None, Some("codex"))), Err(SESSION_REQUIRED));
        assert_eq!(
            parse_read(read(Some(" "), Some("codex"))),
            Err(SESSION_REQUIRED)
        );
        assert_eq!(parse_read(read(Some("s1"), None)), Err(HARNESS_REQUIRED));
    }

    #[test]
    fn apply_needs_a_machine_or_a_directory() {
        assert_eq!(
            parse_apply(apply(Some("s1"), Some("codex"), None, None)),
            Err("Provide hostId or cwd")
        );
        assert_eq!(
            parse_apply(apply(Some("s1"), Some("codex"), Some(" "), Some(""))),
            Err("Provide hostId or cwd")
        );
        let ok = parse_apply(apply(Some("s1"), Some("codex"), Some("server-44"), None)).unwrap();
        assert_eq!(ok.host_id.as_deref(), Some("server-44"));
        assert_eq!(ok.cwd, None);
        assert_eq!(
            parse_apply(apply(None, Some("codex"), None, Some("/x"))),
            Err(SESSION_REQUIRED)
        );
    }

    #[test]
    fn an_unchanged_place_is_answered_without_a_write() {
        let same = plan(
            &request(Some("SERVER-100"), Some("/a")),
            ("server-100", "/a"),
            "ref",
            NOW,
        );
        assert_eq!(
            same,
            Plan::Answer(
                json!({"sessionId": "s1", "harness": "codex", "hostId": "server-100", "cwd": "/a",
                "previous": {"hostId": "server-100", "cwd": "/a"}, "state": "unchanged"})
            )
        );
        let empty = plan(&request(None, None), ("server-100", "/a"), "ref", NOW);
        assert!(matches!(empty, Plan::Answer(ref v) if v["state"] == "unchanged"));
    }

    #[test]
    fn a_new_directory_is_declared_through_the_workspace_tool() {
        let planned = plan(&request(None, Some("/b")), ("server-100", "/a"), "ref", NOW);
        assert_eq!(
            planned,
            Plan::Declare {
                host: "server-100".into(),
                cwd: "/b".into(),
                args: json!({"session_ref": "ref", "workspace": {"node_ref": "server-100", "path": "/b"},
                    "request_key": "session-target:ref:42"}),
            }
        );
    }

    #[test]
    fn a_machine_change_without_any_directory_is_unsupported() {
        let answer = plan(
            &request(Some("server-44"), None),
            ("server-100", ""),
            "ref",
            NOW,
        );
        assert!(matches!(answer, Plan::Answer(ref v)
            if v["state"] == "unsupported" && v["reason"] == "workspace_path_required" && v["hostId"] == "server-44"));
    }

    #[test]
    fn the_applied_receipt_reports_what_the_tool_stored() {
        let stored =
            json!({"session_ref": "ref", "workspace": {"node_ref": "server-44", "path": "/b"}});
        let body = applied(
            &request(Some("server-44"), None),
            ("server-44", "/planned"),
            ("server-100", "/a"),
            &stored,
        );
        assert_eq!(body["state"], "updated");
        assert_eq!(body["hostId"], "server-44");
        assert_eq!(body["cwd"], "/b");
        assert_eq!(
            body["previous"],
            json!({"hostId": "server-100", "cwd": "/a"})
        );
        let bare = applied(
            &request(None, Some("/planned")),
            ("server-100", "/planned"),
            ("server-100", "/a"),
            &json!({}),
        );
        assert_eq!(bare["cwd"], "/planned");
    }
}
