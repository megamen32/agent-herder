//! A link that names a session by herder's own reference (`session:<id>`), as alarms and
//! letters do, answered with the address the panel opens: machine, harness, native id.
use super::*;

/// The reference inside a link: a harness-style prefix may repeat the word `session`.
fn canonical(raw: &str) -> Option<String> {
    let mut id = raw;
    while let Some(rest) = id.strip_prefix("session:") {
        id = rest;
    }
    let plain = !id.is_empty() && id.len() <= 512 && !id.contains(|c: char| c == ':' || c.is_control());
    (plain && raw.len() > id.len()).then(|| format!("session:{id}"))
}

/// The one row of an owner's list that carries this reference.
fn address(page: &Value, reference: &str, harness: &str, host: &str) -> Option<Value> {
    let row = page["sessions"].as_array()?.iter().find(|row| row["session_ref"] == reference)?;
    let id = row["id"].as_str().or_else(|| row.pointer("/address/native_session_id")?.as_str())?;
    Some(json!({"harness":harness,"id":id,"hostId":host}))
}

/// One known session opens. Nobody has it: say so, unless an owner did not answer.
fn answer(found: Vec<Option<Value>>, silent: usize) -> Result<Value, Error> {
    let mut found: Vec<Value> = found.into_iter().flatten().collect();
    match (found.len(), silent) {
        (1, _) => Ok(found.remove(0)),
        (0, 0) => Err(error(StatusCode::NOT_FOUND, "session_reference_unknown")),
        (0, _) => Err(error(StatusCode::SERVICE_UNAVAILABLE, "session_reference_unread")),
        _ => Err(error(StatusCode::CONFLICT, "session_reference_ambiguous")),
    }
}

pub(super) async fn get(State(panel): State<Panel>, Path(raw): Path<String>) -> Result<Json<Value>, Error> {
    let reference = canonical(&raw).ok_or_else(|| error(StatusCode::BAD_REQUEST, "session_reference_invalid"))?;
    let sources = panel.sources();
    let pages = futures_util::future::join_all(sources.iter().map(|source| async {
        let owner = Panel {
            server: source.server.clone().into(),
            host: source.host.clone(),
            harness: source.harness.clone(),
            sources: panel.sources.clone(),
        };
        owner.call("session_list", json!({})).await.ok()
    }))
    .await;
    let silent = pages.iter().filter(|page| page.is_none()).count();
    let found = sources
        .iter()
        .zip(&pages)
        .map(|(source, page)| address(page.as_ref()?, &reference, &source.harness, &source.host))
        .collect();
    answer(found, silent).map(Json)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reference_is_read_with_any_number_of_prefixes() {
        for (raw, expected) in [
            ("session:549bec", Some("session:549bec")),
            ("session:session:549bec", Some("session:549bec")),
            ("549bec", None),
            ("session:", None),
            ("codex:549bec", None),
            ("session:codex:549bec", None),
        ] {
            assert_eq!(canonical(raw).as_deref(), expected, "{raw}");
        }
    }

    #[test]
    fn only_an_answer_of_every_owner_proves_that_a_session_is_gone() {
        let row = json!({"harness":"codex","id":"n1","hostId":"a"});
        assert_eq!(answer(vec![None, Some(row.clone())], 1).unwrap(), row);
        for (found, silent, status) in [
            (vec![None], 0, StatusCode::NOT_FOUND),
            (vec![None], 1, StatusCode::SERVICE_UNAVAILABLE),
            (vec![Some(row.clone()), Some(row)], 0, StatusCode::CONFLICT),
        ] {
            assert_eq!(answer(found, silent).unwrap_err().0, status);
        }
    }
}

#[cfg(test)]
#[path = "reference_http_tests.rs"]
mod http_tests;
