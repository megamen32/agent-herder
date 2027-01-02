use super::*;
use std::collections::BTreeSet;

/// Keep optional indexing separate from terminal events. A stale revision can
/// request another bounded native read without replaying a terminal delivery.
pub(in super::super) fn observe_codex_turns(
    identity: &ConnectionIdentity,
    policy: &OwnerPolicy,
    session: &SessionRef,
    thread: &Value,
    expected: Option<&herder::search::messages::ObservationRevision>,
) -> IndexEnrichment {
    let Some(expected) = expected else { return IndexEnrichment::Unavailable };
    let rows = herder::search::observation::codex_turns(thread);
    index_enrichment_outcome((|| {
        let Caller::Principal(principal) = identity.caller() else {
            return Err("unauthorized");
        };
        let grant = policy
            .session_read_grant(&principal.id, &policy.instance, session)
            .map_err(|_| "policy_unavailable")?
            .ok_or("unauthorized")?;
        let authority = ScopedAuthority::new(
            policy.db.clone(),
            policy.gate.clone(),
            policy.generation.clone(),
        )
        .map_err(|_| "scope_unavailable")?;
        authority
            .enrich_session_messages_at(identity, &[grant], session, &policy.instance, &rows, expected)
    })())
}

pub(in super::super) fn observe_transcript_at(
    identity: &ConnectionIdentity,
    policy: &OwnerPolicy,
    session: &SessionRef,
    bytes: &[u8],
    complete: bool,
    expected: &herder::search::messages::ObservationRevision,
) {
    let observed =
        herder::search::observation::transcript_observation_with_truncation(bytes, !complete);
    if observed.recognized {
        observe_messages_at(
            identity,
            policy,
            session,
            &observed.messages,
            complete,
            expected,
        );
    }
}

pub(in super::super) fn native_messages_with_observation(
    mut value: Value,
    accept_envelope: bool,
) -> ReadResult<(Value, Vec<herder::search::observation::ObservedMessage>)> {
    let mut evidence = Value::Null;
    let mut messages = if value.is_array() {
        value
    } else if accept_envelope
        && value["messages"].is_array()
        && value["index_observations"].is_array()
    {
        evidence = value["index_observations"].take();
        value["messages"].take()
    } else {
        return Err("invalid_source_response");
    };
    let rows = messages.as_array_mut().ok_or("invalid_source_response")?;
    if let Some(evidence) = evidence.as_array() {
        for row in &mut *rows {
            let Some(id) = row["id"].as_str().map(str::to_owned) else {
                continue;
            };
            let mut matching = evidence
                .iter()
                .filter(|item| item["id"].as_str() == Some(id.as_str()));
            if let Some(item) = matching.next()
                && matching.next().is_none()
                && item["metadata"].is_object()
            {
                row["_herder_index"] = item["metadata"].clone();
            }
        }
    }
    let observed = herder::search::observation::message_observations(rows);
    let public =
        herder::search::observation::public_page(json!({"messages":messages}))["messages"].take();
    Ok((public, observed))
}

enum ObservationError<E> { Native(E), Invalid(&'static str) }

fn observe_native<E>(
    corpus: &Corpus,
    native: &impl Fn(&str, Value) -> Result<Value, E>,
) -> Result<BTreeMap<String, Value>, ObservationError<E>> {
    if corpus.sessions.is_empty() {
        return Ok(BTreeMap::new());
    }
    let response = native("listSessions", json!({"options":{"limit":NATIVE_PAGE.max(corpus.sessions.len())}}))
        .map_err(ObservationError::Native)?;
    let rows = response.as_array().ok_or(ObservationError::Invalid("invalid_source_response"))?;
    let registered = corpus.sessions.iter().map(|(_, address)| address.native_session_id.as_str()).collect();
    rows_by_registered_id(&registered, rows).map_err(ObservationError::Invalid)
}

pub(in super::super) fn observe<E>(
    corpus: &Corpus,
    native: &impl Fn(&str, Value) -> Result<Value, E>,
) -> ReadResult<BTreeMap<String, Value>> {
    observe_native(corpus, native).map_err(|error| match error {
        ObservationError::Native(_) => "source_unavailable",
        ObservationError::Invalid(code) => code,
    })
}

/// Only the listing boundary retains the typed native failure; other readers
/// keep their existing error semantics.
pub(in super::super) fn observe_list<E: Into<ReadFailure>>(
    corpus: &Corpus,
    native: &impl Fn(&str, Value) -> Result<Value, E>,
) -> ReadResult<ListObservation> {
    match observe_native(corpus, native) {
        Ok(rows) => Ok(ListObservation::Rows(rows)),
        Err(ObservationError::Native(error)) => Ok(ListObservation::Failed(error.into())),
        Err(ObservationError::Invalid(code)) => Err(code),
    }
}

/// Pure: the source's rows of the registered sessions. A session registered by its bare id is also found by a row that
/// names it `harness::id`; a row with the registered id itself wins, and two of those are no answer.
pub(super) fn rows_by_registered_id(registered: &BTreeSet<&str>, rows: &[Value]) -> ReadResult<BTreeMap<String, Value>> {
    let (mut exact, mut by_bare_id) = (BTreeMap::new(), BTreeMap::new());
    for row in rows {
        let Some(id) = row.get("id").and_then(Value::as_str) else {
            continue;
        };
        if registered.contains(id) {
            if exact.insert(id.to_owned(), row.clone()).is_some() {
                return Err("ambiguous_native_identity");
            }
        } else if let Some((_, bare)) = id.split_once("::")
            && registered.contains(bare)
        {
            by_bare_id.insert(bare.to_owned(), row.clone());
        }
    }
    by_bare_id.extend(exact);
    for row in by_bare_id.values_mut() {
        // The parent is named as it is registered too, or its children are not found under it.
        if let Some(bare) = row["parentThreadId"].as_str().filter(|id| !registered.contains(id)).and_then(|id| id.split_once("::")).map(|(_, bare)| bare)
            && registered.contains(bare)
        {
            row["parentThreadId"] = json!(bare);
        }
    }
    Ok(by_bare_id)
}

#[test]
fn table_a_parent_is_named_as_it_is_registered() {
    for (name, registered, parent, expected) in [
        ("registered by its bare id", ["h::task", "dot"], json!("h::dot"), json!("dot")),
        ("registered by its full id", ["h::task", "h::dot"], json!("h::dot"), json!("h::dot")),
        ("not registered", ["h::task", "other"], json!("h::dot"), json!("h::dot")),
        ("no parent", ["h::task", "dot"], json!(null), json!(null)),
    ] {
        let rows = rows_by_registered_id(&BTreeSet::from(registered), &[json!({"id": "h::task", "parentThreadId": parent})]).unwrap();
        assert_eq!(rows["h::task"]["parentThreadId"], expected, "{name}");
    }
}

#[test]
fn table_which_row_tells_a_registered_session() {
    let row = |id: &str, title: &str| json!({"id": id, "title": title});
    let found = |pairs: &[(&str, &str)]| Ok(pairs.iter().map(|(id, title)| ((*id).to_owned(), (*title).to_owned())).collect::<BTreeMap<_, _>>());
    for (name, registered, rows, expected) in [
        ("the id itself", "h::a", vec![row("h::a", "x")], found(&[("h::a", "x")])),
        ("a bare id by the full one", "a", vec![row("h::a", "x")], found(&[("a", "x")])),
        ("the id itself wins, listed last", "a", vec![row("h::a", "x"), row("a", "y")], found(&[("a", "y")])),
        ("the id itself wins, listed first", "a", vec![row("a", "y"), row("h::a", "x")], found(&[("a", "y")])),
        ("a full id is not found by the bare one", "h::a", vec![row("a", "x")], found(&[])),
        ("strangers and rows without an id", "a", vec![row("h::b", "x"), json!({"title": "x"}), json!(7)], found(&[])),
        ("two rows with the id", "a", vec![row("a", "x"), row("a", "y")], Err("ambiguous_native_identity")),
    ] {
        let titles = rows_by_registered_id(&BTreeSet::from([registered]), &rows)
            .map(|rows| rows.into_iter().map(|(id, row)| (id, row["title"].as_str().unwrap().to_owned())).collect());
        assert_eq!(titles, expected, "{name}");
    }
}

pub(in super::super) fn ingest(
    identity: &ConnectionIdentity,
    policy: &OwnerPolicy,
    instance: &InstanceRef,
    session: &SessionRef,
    raw: &Value,
    expected: Option<&herder::search::messages::ObservationRevision>,
) -> ReadResult<bool> {
    let snapshot = search_snapshot(raw)?;
    herder::application::session_search_budget::checkpoint()?;
    let Caller::Principal(principal) = identity.caller() else {
        return Err("unauthorized");
    };
    let grant = policy
        .session_read_grant(&principal.id, instance, session)
        .map_err(|_| "policy_unavailable")?
        .ok_or("unauthorized")?;
    let authority = ScopedAuthority::new(
        policy.db.clone(),
        policy.gate.clone(),
        policy.generation.clone(),
    )
    .map_err(|_| "scope_unavailable")?;
    // Only the authority may open a fenced writer. It owns the pinned gate,
    // revalidates the exact binding and rejects v3; this facade never migrates.
    let expected = expected.ok_or("index_observation_unavailable")?;
    let outcome = authority
        .index_transcript_snapshot_parts_at(
            identity,
            &[grant],
            session,
            instance,
            &snapshot.id,
            &snapshot.content,
            &snapshot.opaque_content,
            snapshot.truncated,
            expected,
        )
        .map_err(|_| "index_write_unavailable")?;
    if outcome == herder::search::index::IndexOutcome::Skipped {
        return Err("normalized_index_preserved");
    }
    Ok(snapshot.truncated)
}
