use super::*;

fn merge_rollout(row: &mut Value, obs: &Value) {
    let live = matches!(row["runtime_status"].as_str(), Some("running" | "idle" | "failed" | "needs_input"));
    for key in ["status", "model", "assistant", "event", "finishedAt", "lastActivityAt", "counts"] {
        if !(key == "status" && live) && !obs[key].is_null() {
            row[key] = obs[key].clone();
        }
    }
}

#[test]
fn registered_batch_merges_current_runtime_and_model() {
    let obs = json!({"status":"completed","assistant":"done"});
    // An indexed thread absent from the controller's loaded snapshot has
    // no live runtime observation. Its positively observed open rollout
    // remains running, not silently converted to idle or completed.
    let mut absent = json!({"runtime_status":null,"status":null,"name":"current title"});
    merge_rollout(&mut absent, &json!({"event":"running","status":"running"}));
    assert_eq!(absent["status"], "running");
    assert_eq!(absent["name"], "current title");
    for state in ["running","idle","failed","needs_input","unknown"] {
        let mut row = json!({"runtime_status":state,"status":state,"model":state});
        merge_rollout(&mut row,&obs);
        assert_eq!(row["status"], if state == "unknown" {"completed"} else {state});
        assert_eq!(row["model"], state);
        assert_eq!(row["assistant"], "done");
    }
}

pub(in super::super) fn paginate_listing(
    mut value: Value,
    identity: &ConnectionIdentity,
    caller_session: Option<&DeliveryPeer>,
    instance: &InstanceRef,
    request: &catalog::Request,
    cursor: Option<&str>,
) -> ReadResult<Value> {
    let Caller::Principal(principal) = identity.caller() else {
        return Err("unauthorized");
    };
    let catalog::Request::Sessions(mut scope) = request.clone() else {
        return Err("unsupported_cursor");
    };
    let catalog::Sessions::List { cursor: bound, panel_snapshot, main_session_recent, cost_days, .. } = &mut scope else { return Err("unsupported_cursor"); };
    let (policy, now) = (super::super::registry_cleanup::Policy::load(), super::super::registry_cleanup::now_ms());
    for row in value["sessions"].as_array_mut().into_iter().flatten() {
        policy.mark(row, now);
    }
    if *main_session_recent {
        if cursor.is_some() || *panel_snapshot || cost_days.is_some() { return Err("unsupported_cursor"); }
        return recent_main_session_page(value, now);
    }
    if *panel_snapshot && cursor.is_none() { return Ok(value); }
    let days = *cost_days;
    *bound = None;
    let snapshot = URL_SAFE_NO_PAD.encode(Sha256::digest(
        json!([principal.id.0, caller_session, instance, scope, &value])
            .to_string()
            .as_bytes(),
    ));
    let rows = value["sessions"].as_array().ok_or("invalid_source_response")?;
    let offset = if let Some(cursor) = cursor {
        if cursor.len() > 4096 {
            return Err("unsupported_cursor");
        }
        let bytes = URL_SAFE_NO_PAD
            .decode(cursor)
            .map_err(|_| "unsupported_cursor")?;
        let (saved, offset): (String, usize) =
            serde_json::from_slice(&bytes).map_err(|_| "unsupported_cursor")?;
        if saved != snapshot || offset == 0 || offset >= rows.len() || offset % PAGE_SIZE != 0 {
            return Err("unsupported_cursor");
        }
        offset
    } else {
        0
    };
    let end = offset.saturating_add(PAGE_SIZE).min(rows.len());
    let next =
        (end < rows.len()).then(|| URL_SAFE_NO_PAD.encode(json!([snapshot, end]).to_string()));
    let page = json!(&rows[offset..end]);
    if offset == 0 && let Some(days @ (1 | 7)) = days {
        let mut report = json!({});
        herder::adapters::worker_usage::jobs::attach(&mut report, rows, days);
        value["jobCosts"] = report["jobCosts"].take();
    }
    value["sessions"] = page;
    if next.is_some() {
        value["complete"] = json!(false);
    }
    value["next_cursor"] = json!(next);
    Ok(value)
}
pub(in super::super) fn registered_corpus(
    identity: &ConnectionIdentity,
    policy: &OwnerPolicy,
    instance: &InstanceRef,
) -> ReadResult<Corpus> {
    registered_corpus_with_limit(identity, policy, instance, REGISTRY_LIMIT, None)
}
pub(in super::super) fn registered_corpus_with_limit(
    identity: &ConnectionIdentity,
    policy: &OwnerPolicy,
    instance: &InstanceRef,
    limit: usize,
    mine: Option<&DeliveryPeer>,
) -> ReadResult<Corpus> {
    let authority = ScopedAuthority::new(policy.db.clone(), policy.gate.clone(), policy.generation.clone()).map_err(|_| "scope_unavailable")?;
    let reader = checked_store(policy, || authority.list_read().map_err(|_| "scope_unavailable"), |r| r.connection())?;
    let db = reader.connection();
    let grants = policy.list_grants(db, identity, instance)?;
    // Over the bound, keep the newest registrations: a session started outside
    // herder is registered last and must not fall off the page.
    let (candidates,truncated) = herder::rag::scope::registered_candidates(
        db,&policy.principal.0,instance,&policy.generation,limit
    ).map_err(|_|"scope_unavailable")?;
    let mut mine = mine
        .map(|caller| {
            db.prepare(
                "SELECT value_json FROM settings WHERE scope=?1 AND setting_key='created_by'",
            )
            .map(|stmt| (caller, stmt))
        })
        .transpose()
        .map_err(|_| "scope_unavailable")?;
    let mut sessions = Vec::new();
    for (session, native) in candidates {
        herder::application::session_search_budget::checkpoint()?;
        if let Some((caller, stmt)) = mine.as_mut() {
            let raw: Option<String> = stmt
                .query_row(
                    params![json!(["attribution", session.0]).to_string()],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|_| "scope_unavailable")?;
            // Ambiguous or corrupt attribution still reaches the authorized reader.
            let possible = raw.is_some_and(|raw| {
                serde_json::from_str::<AttributionRecord>(&raw)
                    .map(|record| {
                        record
                            .created_by_session
                            .as_ref()
                            .is_some_and(|creator| scope_address(creator) == scope_address(caller))
                    })
                    .unwrap_or(true)
            });
            if !possible {
                continue;
            }
        }
        let Some(grant) = grants(&session)? else { continue };
        let (address, _) = reader.resolve(identity, &[grant], &session, instance)
            .map_err(|err| if matches!(err, herder::application::scoped_stop::GateError::Busy) { "scope_busy" } else { "scope_unavailable" })?;
        if address.native_session_id != native {
            return Err("scope_unavailable");
        }
        sessions.push((session, address));
    }
    Ok(Corpus {
        sessions,
        truncated,
    })
}

#[allow(clippy::too_many_arguments)]
pub(in super::super) fn registered_listing<O: Into<ListObservation>>(
    identity: &ConnectionIdentity,
    launcher_session: Option<&DeliveryPeer>,
    policy: &OwnerPolicy,
    instance: &InstanceRef,
    project_ref: Option<&str>,
    node_ref: Option<&str>,
    instance_ref: Option<&str>,
    cursor: Option<&str>,
    scope: Option<&str>,
    parent: Option<&str>,
    limit: usize,
    observation: impl FnOnce(&Corpus) -> ReadResult<O>,
) -> ReadResult<Value> {
    let caller_session = identity.caller_session().or(launcher_session);
    if cursor.is_some() {
        return Err("unsupported_cursor");
    }
    if node_ref.is_some_and(|v| v != instance.node.0)
        || instance_ref.is_some_and(|v| v != instance.instance_id)
    {
        return Err("invalid_instance");
    }
    // Mine only uses stored create attribution. Tree also needs native parent edges.
    let mine = caller_session.filter(|_| scope == Some("mine") || scope.is_none() && parent.is_none());
    let corpus = registered_corpus_with_limit(identity, policy, instance, limit, mine)?;
    let (observed, native_failure) = match observation(&corpus)?.into() {
        ListObservation::Rows(rows) => (rows, None),
        ListObservation::Failed(failure) => {
            let diagnostic = failure.diagnostic(&instance.instance_id);
            let fallback = registry_list_fallback(failure, project_ref, scope, parent);
            herder::application::log_queue::line(format!(
                "herder_native_list_failure stage={} error={} retry_after_ms={} fallback={fallback}",
                diagnostic["stage"], diagnostic["error"], diagnostic["retry_after_ms"]
            ));
            if !fallback { return Ok(diagnostic); }
            (BTreeMap::new(), Some(diagnostic))
        }
    };
    // A parent names itself; an explicit scope still narrows it, walked before the parent filter.
    let selected = scope_select(caller_session.filter(|_| parent.is_none() || scope.is_some()), scope, policy, &corpus, &observed)?;
    let corpus = Corpus { sessions: selected, truncated: corpus.truncated };
    let corpus = owner_children::by_parent(policy, corpus, &observed, parent)?;
    project_registered_listing(
        identity,
        caller_session,
        policy,
        instance,
        project_ref,
        scope.is_some() || caller_session.is_some(),
        corpus,
        observed,
    )
    .and_then(|value| owner_children::with_parents(policy, value))
    .map(|value| incomplete_native_listing(value, native_failure))
}

fn registry_list_fallback(failure: ReadFailure, project: Option<&str>, scope: Option<&str>, parent: Option<&str>) -> bool {
    project.is_none() && parent.is_none() && matches!(scope, None | Some("mine" | "all"))
        && matches!(failure, ReadFailure::QueueTimeout | ReadFailure::RpcTimeout | ReadFailure::Closed
            | ReadFailure::Unavailable | ReadFailure::Remote | ReadFailure::RateLimited(_) | ReadFailure::Paused(_, _)
            | ReadFailure::BusyReadingHistory
            | ReadFailure::Why("runner_busy_with_a_write" | "browser_tabs_unreadable" | "tab_claim_failed"
                | "tab_create_queue_timeout" | "anchor_open_paused" | "chat_not_on_the_anchor"))
}

#[test]
fn registry_list_fallback_is_only_for_transient_unfiltered_observations() {
    use ReadFailure::*;
    for (failure, allowed) in [(QueueTimeout,true), (RpcTimeout,true), (Closed,true),
        (Unavailable,true), (Remote,true), (Paused("local_read_pause",Some(1000)),true),
        (Why("runner_busy_with_a_write"),true), (BusyReadingHistory,true), (RateLimited(Some(1000)),true),
        (Identity,false), (Protocol,false), (Missing,false), (Unsupported,false),
        (Why("tab_identity_failed"),false)] {
        assert_eq!(registry_list_fallback(failure,None,None,None),allowed);
        assert_eq!(registry_list_fallback(failure,None,Some("mine"),None),allowed);
        assert_eq!(registry_list_fallback(failure,None,Some("all"),None),allowed);
        assert!(!registry_list_fallback(failure,Some("/repo"),None,None));
        assert!(!registry_list_fallback(failure,None,Some("tree"),None));
        assert!(!registry_list_fallback(failure,None,None,Some("parent")));
    }
}

fn incomplete_native_listing(mut value: Value, diagnostic: Option<Value>) -> Value {
    if let Some(diagnostic) = diagnostic {
        value["complete"] = json!(false);
        value["native_coverage_complete"] = json!(false);
        let notice = format!("Native session list unavailable ({} / {}); showing only authorized registered sessions.",
            diagnostic["stage"].as_str().unwrap_or("unknown"), diagnostic["error"].as_str().unwrap_or("unknown"));
        if let Some(notes) = value["limitations"].as_array_mut() { notes.push(json!(notice)); }
        value["native_list_error"] = diagnostic;
    }
    value
}

pub(in super::super) fn scope_select(
    caller_session: Option<&DeliveryPeer>,
    scope: Option<&str>,
    policy: &OwnerPolicy,
    corpus: &Corpus,
    observed: &BTreeMap<String, Value>,
) -> ReadResult<Vec<(SessionRef, SessionAddress)>> {
    let scope = match scope.unwrap_or("mine") {
        "all" => Scope::All,
        "tree" => Scope::Tree,
        "mine" => Scope::Mine,
        _ => return Err("unsupported_scope"),
    };
    if caller_session.is_none() || scope == Scope::All {
        return Ok(corpus.sessions.clone());
    }
    let rows = attribution_rows(policy, corpus, observed)?;
    let selected = selected(scope, caller_session, &rows);
    Ok(corpus
        .sessions
        .iter()
        .filter(|(session, _)| selected.contains(&session.0))
        .cloned()
        .collect())
}

pub(in super::super) fn project_registered_listing(
    identity: &ConnectionIdentity,
    caller_session: Option<&DeliveryPeer>,
    policy: &OwnerPolicy,
    instance: &InstanceRef,
    project_ref: Option<&str>,
    compact: bool,
    corpus: Corpus,
    observed: BTreeMap<String, Value>,
) -> ReadResult<Value> {
    let authority = ScopedAuthority::new(
        policy.db.clone(),
        policy.gate.clone(),
        policy.generation.clone(),
    )
    .map_err(|_| "scope_unavailable")?;
    let authority = authority.with_caller_session(caller_session.cloned());
    let reader = checked_store(policy, || authority.list_read().map_err(|_| "scope_unavailable"), |r| r.connection())?;
    let db = reader.connection();
    let grants = policy.list_grants(db, identity, instance)?;
    let mut sessions = Vec::with_capacity(corpus.sessions.len());
    let mut recorded = db
        .prepare("SELECT created_at FROM lineage WHERE session_ref=?1")
        .map_err(|_| "scope_unavailable")?;
    for (reference, address) in &corpus.sessions {
        let metadata = observed.get(&address.native_session_id);
        let workspace =
            registration::read_workspace(db, reference).map_err(|_| "scope_unavailable")?;
        if project_ref
            .is_some_and(|p| !session_matches_project(metadata, workspace.workspace.as_ref(), p))
        {
            continue;
        }
        let grant = grants(reference)?.ok_or("unauthorized")?;
        let held = reader
            .human_stop_held(identity, &[grant], reference, instance)
            .map_err(|_| "scope_unavailable")?;
        let native = metadata.cloned().unwrap_or(Value::Null);
        let snippet = native["assistant"]
            .as_str()
            .map(|text| herder::application::scoped_stop::watchlist::excerpt(text, 256));
        // Activity time comes from the rollout itself; a thread's `updatedAt`
        // only says when the controller last loaded the thread.
        // The record's age and an unconfirmed remote creation feed the stale-draft rule.
        let created: Option<String> = recorded
            .query_row([&reference.0], |row| row.get(0))
            .optional()
            .map_err(|_| "scope_unavailable")?;
        // Titles stay short in listings: 80 characters name a thread (2026-12-27 wish).
        let title = native.get("name").or_else(|| native.get("title")).and_then(Value::as_str)
            .map(|title| herder::application::scoped_stop::watchlist::excerpt(title, 80));
        let mut row = json!({"id":address.native_session_id,
            "title":title,
            "status":native["status"].as_str().unwrap_or("unknown"), "model":native["model"],
            "lastActivity":native.get("lastActivityAt").or_else(||native.get("updated_at_ms")).or_else(||native.get("lastActivity")),
            "createdAt":created.and_then(|at| chrono::DateTime::parse_from_rfc3339(&at).ok())
                .map_or(Value::Null, |at| json!(at.timestamp_millis())),
            "pendingRemoteCreation":native["meta"]["pendingRemoteCreation"],
            "cwd":native.get("cwd"),
            "parent":native.get("parentThreadId"),
            "startedBy":super::owner_started_by::read(db, &reference.0, &native),
            "lastAssistant":snippet, "session_ref":reference.0, "needsPermission":native["needsPermission"], "human_stop":{"held":held}});
        if !compact {
            row.as_object_mut().unwrap().extend(json!({"address":address,"native":metadata,
                "workspace":workspace.workspace,"workspace_revision":workspace.revision,
                "workspace_updated_at":workspace.updated_at,"workspace_source":"session_declaration",
                "human_stop":{"held":held},
                "source":if metadata.is_some(){"registered_and_native"}else{"registered"}})
                .as_object().unwrap().clone());
        }
        sessions.push(row);
    }
    let complete =
        !corpus.truncated && (project_ref.is_none() || observed.len() == corpus.sessions.len());
    Ok(
        json!({"sessions":sessions,"next_cursor":null,"complete":complete,
        "scope":"authorized_registered_sessions","native_coverage_complete":observed.len()==corpus.sessions.len(),
        "limitations":if complete {vec![]} else {vec!["Registry bound or missing native metadata limits coverage."]}}),
    )
}

pub(in super::super) fn codex_registered_list(
    identity: &ConnectionIdentity,
    caller_session: Option<&DeliveryPeer>,
    request: &catalog::Request,
    policy: &OwnerPolicy,
    reader: &std::sync::Mutex<herder::adapters::codex::read::CodexReader>,
) -> Option<CallToolResult> {
    if let Some(result) = callback_status::scope_list(identity, policy, &policy.instance, request) {
        let targets = wait_labels::targets(&result,identity,policy,&policy.instance);
        let mut labels = BTreeMap::new();
        // Optional titles must not hold up the actual graph behind a busy reader.
        if !targets.is_empty() && let Ok(mut reader) = reader.try_lock()
            && !reader.connection_unavailable() {
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(750);
            for (reference,address) in targets {
                if std::time::Instant::now() >= deadline {break}
                if let Some(row) = reader.registered_thread_label(&address.native_session_id,deadline) {
                    labels.insert(reference.clone(),wait_labels::metadata_label(&reference,&address.native_session_id,&row));
                }
            }
        }
        return Some(wait_labels::attach(result,&labels));
    }
    let catalog::Request::Sessions(catalog::Sessions::List {
        project_ref,
        node_ref,
        instance_ref,
        cursor,
        scope,
        archived,
        parent,
        ..
    }) = request
    else {
        return None;
    };
    if !matches!(identity.caller(),Caller::Principal(p) if p.id==policy.principal) {
        return Some(error("unauthorized"));
    }
    if scope
        .as_deref()
        .is_some_and(|scope| !matches!(scope, "mine" | "tree" | "all"))
    {
        return Some(error("unsupported_scope"));
    }
    let mut missed = 0;
    let mut profile = None;
    let result = registered_listing(
        identity,
        caller_session,
        policy,
        &policy.instance,
        project_ref.as_deref(),
        node_ref.as_deref(),
        instance_ref.as_deref(),
        None,
        scope.as_deref(),
        parent.as_deref(),
        REGISTRY_LIMIT,
        |corpus| {
            missed = corpus.sessions.len();
            let budget = (corpus.sessions.len() as u64 * 10).clamp(2_000, 8_000);
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(budget);
            let lock_deadline =
                std::time::Instant::now() + std::time::Duration::from_millis(budget);
            // A reader held by a concurrent message read must not silently
            // downgrade every row to "unknown"; wait for it within the budget.
            let mut reader = loop {
                match reader.try_lock() {
                    Ok(reader) => break reader,
                    Err(_) if std::time::Instant::now() < lock_deadline => {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                    Err(_) => return Ok(BTreeMap::new()),
                }
            };
            if reader.connection_unavailable() {
                // A proxy that died once must not stay dead for every later list.
                let _ = reader.reopen();
            }
            let ids = corpus.sessions.iter().map(|(_, addr)| addr.native_session_id.as_str());
            let batch = reader.registered_batch(ids, deadline);
            let home = reader.profile_home().to_owned();
            profile = Some(home.clone());
            drop(reader);
            missed = corpus.sessions.iter().filter(|(_,a)| !batch.contains_key(&a.native_session_id)).count();
            let mut rows: Vec<_> = batch.into_iter().collect();
            let chunk = rows.len().div_ceil(4).max(64);
            std::thread::scope(|scope| {
                for group in rows.chunks_mut(chunk) {
                    scope.spawn(|| {
                        for (id,(row,path)) in group {
                            if let Some(path) = path
                                && let Ok(obs) = super::super::transcript_archive::rollout_summary(&home,path,id)
                            {
                                merge_rollout(row, &obs);
                            }
                        }
                    });
                }
            });
            Ok(rows.into_iter().map(|(id,(row,_))| (id,row)).collect())
        },
    );
    Some(match result {
        Ok(mut value) => {
            if missed > 0 {
                value["complete"] = json!(false);
                value["native_coverage_complete"] = json!(false);
                if let Some(notes) = value["limitations"].as_array_mut() {
                    notes.push(json!(format!("Codex metadata unavailable for {missed} registered threads.")));
                }
            }
            let home = profile;
            let mut partial = false;
            if let Some(rows) = value["sessions"].as_array_mut() {
                let states = home.as_deref().and_then(|home| {
                    let ids = rows.iter().filter_map(|row| row["id"].as_str());
                    herder::adapters::codex::inventory::archived_states(home, ids).ok()
                });
                rows.retain_mut(|row| {
                    let state = states.as_ref().and_then(|states| states.get(row["id"].as_str()?).copied());
                    row["archived"] = json!(state);
                    if state.is_none() {
                        partial = true;
                    }
                    state.map_or(!archived.unwrap_or(false), |state| {
                        state == archived.unwrap_or(false)
                    })
                });
            }
            if partial {
                value["complete"] = json!(false);
            }
            match paginate_listing(
                value,
                identity,
                caller_session,
                &policy.instance,
                request,
                cursor.as_deref(),
            ) {
                Ok(value) => CallToolResult::structured(value),
                Err(code) => error(code),
            }
        }
        Err(code) => error(code),
    })
}


/// One owner-scoped recent page. An incomplete native/registry source remains
/// incomplete; filtering must not manufacture a proof of sole candidacy.
/// Include only the exact known parent room needed by an active project
/// thread, never a lookup or a newly registered session.
pub(super) fn recent_main_session_page(mut value: Value, now: i64) -> ReadResult<Value> {
    use herder::application::{coordination::channel::TERM_MS, session_children::activity_ms};
    use std::collections::BTreeSet;
    let rows = value["sessions"].as_array().ok_or("invalid_source_response")?;
    let time = |row: &Value| activity_ms(&row["lastActivity"]).and_then(|at| i64::try_from(at).ok());
    let mut active: Vec<_> = rows.iter().filter(|row| time(row).is_some_and(|at|
        at <= now && now.saturating_sub(at) < TERM_MS)).cloned().collect();
    active.sort_by(|a,b| time(b).cmp(&time(a)).then_with(|| a["session_ref"].as_str().cmp(&b["session_ref"].as_str())));
    let parents: BTreeSet<_> = active.iter().filter(|row| row["native"]["meta"]["claudeWeb"] == true
        && row["native"]["meta"]["kind"] == "thread")
        .filter_map(|row| row["parent"].as_str().map(str::to_owned)).collect();
    let seen: BTreeSet<_> = active.iter().filter_map(|row| row["id"].as_str().map(str::to_owned)).collect();
    let mut context: Vec<_> = rows.iter().filter(|row| row["id"].as_str().is_some_and(|id|
        parents.contains(id) && !seen.contains(id)) && row["native"]["meta"]["claudeWeb"] == true
        && row["native"]["meta"]["kind"] == "project").cloned().collect();
    context.sort_by(|a,b| a["session_ref"].as_str().cmp(&b["session_ref"].as_str()));
    active.extend(context);
    let bounded = active.len() <= PAGE_SIZE;
    let coverage = value["native_coverage_complete"] == true || value["main_session_recent_coverage"] == true;
    value["complete"] = json!(value["complete"] == true && coverage && bounded);
    value["main_session_recent_coverage"] = json!(coverage);
    if !bounded {
        if let Some(notes) = value["limitations"].as_array_mut() {
            notes.push(json!("Recent activity exceeds the bounded main-session page."));
        }
        active.truncate(PAGE_SIZE);
    }
    value["sessions"] = json!(active);
    value["next_cursor"] = Value::Null;
    value["main_session_recent"] = json!(true);
    Ok(value)
}
