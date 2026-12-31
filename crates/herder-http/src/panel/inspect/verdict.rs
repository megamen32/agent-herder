//! `GET /api/model-launch-verdict`: whether each model may launch in a project.
//! Only the closed projects of the owner's rule are checked. Everywhere else
//! the rule does not apply. Where the route cannot be proven here, the answer
//! is `unknown` ("unverified"), never `denied`: the panel keeps its own check.
use super::*;
use axum::http::HeaderMap;

/// Projects closed by the owner's rule; the panel keeps the same list.
const RESTRICTED_PROJECT_ROOTS: [&str; 2] = [
    "/home/roomhacker/PycharmProjects/TelegramAuto",
    "/home/roomhacker/PycharmProjects/video_watching",
];
const MAX_MODELS: usize = 64;
const MAX_MODEL_ID: usize = 256;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct VerdictQuery {
    harness: Option<String>,
    cwd: Option<String>,
    model_ids: Option<String>,
}

/// A validated question: one harness, one project, the model ids to answer for.
#[derive(Debug, PartialEq)]
pub(super) struct Ask {
    harness: String,
    cwd: String,
    model_ids: Vec<String>,
}

fn clean_model_id(id: &str) -> bool {
    id.len() <= MAX_MODEL_ID && !id.chars().any(|c| c.is_control())
}

/// Validates the query: trimmed harness and project, 1 to 64 clean model ids.
pub(super) fn parse_ask(
    harness: Option<&str>,
    cwd: Option<&str>,
    model_ids: Option<&str>,
) -> Result<Ask, &'static str> {
    let harness = harness.map(str::trim).unwrap_or("");
    let cwd = cwd.map(str::trim).unwrap_or("");
    if harness.is_empty() {
        return Err("harness is required");
    }
    if cwd.is_empty() {
        return Err("cwd is required");
    }
    let ids: Vec<String> = model_ids
        .unwrap_or("")
        .split(',')
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .collect();
    if ids.is_empty() || ids.len() > MAX_MODELS {
        return Err("modelIds must hold 1 to 64 model ids");
    }
    if ids.iter().any(|id| !clean_model_id(id)) {
        return Err("modelIds must hold clean model ids");
    }
    Ok(Ask {
        harness: harness.to_owned(),
        cwd: cwd.to_owned(),
        model_ids: ids,
    })
}

/// Why a cross-site or foreign-origin read is refused, if it is.
/// `host` is the request's Host header; an origin must name exactly that host.
pub(super) fn origin_refusal(
    sec_fetch_site: Option<&str>,
    origin: Option<&str>,
    host: Option<&str>,
) -> Option<&'static str> {
    if sec_fetch_site == Some("cross-site") {
        return Some("cross-site verdict read refused");
    }
    let origin = origin?;
    let authority = origin
        .strip_prefix("https://")
        .or_else(|| origin.strip_prefix("http://"))
        .filter(|rest| !rest.is_empty() && !rest.contains('/'));
    match authority {
        None => Some("invalid origin"),
        Some(rest) if Some(rest) == host => None,
        Some(_) => Some("origin mismatch"),
    }
}

/// Lexically normalized project path, lowercased, with no trailing slash.
/// `None` when the path climbs with `..`, which cannot be proven either way.
fn canonical_project(path: &str) -> Option<String> {
    let segments: Vec<&str> = path
        .split(['/', '\\'])
        .filter(|s| !s.is_empty() && *s != ".")
        .collect();
    if segments.contains(&"..") {
        return None;
    }
    Some(format!("/{}", segments.join("/")).to_lowercase())
}

/// Whether the project is one the owner's rule closes. A path that cannot be
/// normalized counts as closed, so its answer stays `unknown`, not `allowed`.
pub(super) fn restricted_project(cwd: &str) -> bool {
    let Some(target) = canonical_project(cwd) else {
        return true;
    };
    RESTRICTED_PROJECT_ROOTS.iter().any(|root| {
        canonical_project(root)
            .is_some_and(|root| target == root || target.starts_with(&format!("{root}/")))
    })
}

/// The verdict of every asked model id, keyed by id.
pub(super) fn verdicts(ask: &Ask) -> Value {
    let restricted = herder::adapters::profiles::profile(&ask.harness).http_binding && restricted_project(&ask.cwd);
    let entry = if restricted {
        json!({"verdict": "unknown", "reason": "unverified"})
    } else {
        json!({"verdict": "allowed", "reason": "rule-not-applicable"})
    };
    Value::Object(
        ask.model_ids
            .iter()
            .map(|id| (id.clone(), entry.clone()))
            .collect(),
    )
}

pub(super) async fn launch_verdict(
    headers: HeaderMap,
    Query(query): Query<VerdictQuery>,
) -> Result<Json<Value>, Error> {
    let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    if let Some(code) = origin_refusal(header("sec-fetch-site"), header("origin"), header("host")) {
        return Err(error(StatusCode::FORBIDDEN, code));
    }
    let ask = parse_ask(
        query.harness.as_deref(),
        query.cwd.as_deref(),
        query.model_ids.as_deref(),
    )
    .map_err(|code| error(StatusCode::BAD_REQUEST, code))?;
    Ok(Json(json!({"verdicts": verdicts(&ask)})))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_needs_harness_project_and_clean_ids() {
        let ok = parse_ask(Some(" opencode "), Some("/w"), Some("a, b,,c")).unwrap();
        assert_eq!(ok.harness, "opencode");
        assert_eq!(ok.model_ids, vec!["a", "b", "c"]);
        assert_eq!(
            parse_ask(None, Some("/w"), Some("a")),
            Err("harness is required")
        );
        assert_eq!(
            parse_ask(Some("x"), Some(" "), Some("a")),
            Err("cwd is required")
        );
        assert_eq!(
            parse_ask(Some("x"), Some("/w"), Some(" , ")),
            Err("modelIds must hold 1 to 64 model ids")
        );
        let many = vec!["m"; 65].join(",");
        assert_eq!(
            parse_ask(Some("x"), Some("/w"), Some(&many)),
            Err("modelIds must hold 1 to 64 model ids")
        );
        let long = "x".repeat(257);
        assert_eq!(
            parse_ask(Some("x"), Some("/w"), Some(&long)),
            Err("modelIds must hold clean model ids")
        );
        assert_eq!(
            parse_ask(Some("x"), Some("/w"), Some("a\u{7}b")),
            Err("modelIds must hold clean model ids")
        );
    }

    #[test]
    fn cross_site_and_foreign_origins_are_refused() {
        let host = Some("agent.example");
        let cases = [
            (
                Some("cross-site"),
                None,
                host,
                Some("cross-site verdict read refused"),
            ),
            (Some("same-origin"), None, host, None),
            (None, Some("https://agent.example"), host, None),
            (None, Some("http://agent.example"), host, None),
            (
                None,
                Some("https://evil.example"),
                host,
                Some("origin mismatch"),
            ),
            (None, Some("null"), host, Some("invalid origin")),
            (
                None,
                Some("https://agent.example/path"),
                host,
                Some("invalid origin"),
            ),
        ];
        for (site, origin, host, expected) in cases {
            assert_eq!(
                origin_refusal(site, origin, host),
                expected,
                "{site:?} {origin:?}"
            );
        }
    }

    #[test]
    fn closed_projects_match_by_path_segment_and_case() {
        let cases = [
            ("/home/roomhacker/PycharmProjects/TelegramAuto", true),
            ("/home/roomhacker/pycharmprojects/telegramauto/", true),
            ("/home/roomhacker/PycharmProjects/TelegramAuto/sub", true),
            ("/home/roomhacker/PycharmProjects/TelegramAutoX", false),
            ("/home/roomhacker/PycharmProjects/video_watching", true),
            ("/home/roomhacker/other", false),
            (
                "/home/roomhacker/PycharmProjects/TelegramAuto/../other",
                true,
            ),
        ];
        for (cwd, expected) in cases {
            assert_eq!(restricted_project(cwd), expected, "{cwd}");
        }
    }

    #[test]
    fn verdicts_are_unknown_only_in_closed_opencode_projects() {
        let closed = Ask {
            harness: "opencode".into(),
            cwd: "/home/roomhacker/PycharmProjects/TelegramAuto".into(),
            model_ids: vec!["m1".into()],
        };
        assert_eq!(
            verdicts(&closed),
            json!({"m1": {"verdict": "unknown", "reason": "unverified"}})
        );
        let other_harness = Ask {
            harness: "codex".into(),
            ..closed
        };
        assert_eq!(
            verdicts(&other_harness),
            json!({"m1": {"verdict": "allowed", "reason": "rule-not-applicable"}})
        );
    }
}
