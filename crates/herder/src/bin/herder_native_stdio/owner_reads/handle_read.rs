use super::*;
pub(in super::super) fn handle<E: Into<ReadFailure>>(
    identity: &ConnectionIdentity,
    caller_session: Option<&DeliveryPeer>,
    request: &catalog::Request,
    policy: &OwnerPolicy,
    instance: &InstanceRef,
    workspace: &std::path::Path,
    native: &impl Fn(&str, Value) -> Result<Value, E>,
) -> Option<CallToolResult> {
    handle_with_search_metadata(
        identity, caller_session, request, policy, instance, workspace, native,
        &|corpus| observe(corpus, native).map(|rows| SearchMetadata { rows, complete: true }),
    )
}

pub(super) fn handle_with_search_metadata<E: Into<ReadFailure>>(
    identity: &ConnectionIdentity,
    caller_session: Option<&DeliveryPeer>,
    request: &catalog::Request,
    policy: &OwnerPolicy,
    instance: &InstanceRef,
    workspace: &std::path::Path,
    native: &impl Fn(&str, Value) -> Result<Value, E>,
    search_metadata: &impl Fn(&Corpus) -> ReadResult<SearchMetadata>,
) -> Option<CallToolResult> {
    use catalog::{Discover, Export, ExportFormat, Request, Search, Session, Sessions};
    if let Some(result) = callback_status::scope_list(identity, policy, instance, request) { return Some(result); }
    if let Some(result) = indexed_call(identity, request, policy, instance) {
        return Some(result);
    }
    if !matches!(
        request,
        Request::Sessions(Sessions::List { .. })
            | Request::Export(_)
            | Request::Search(_)
            | Request::Session(
                Session::Recent { .. } | Session::Context { .. } | Session::Messages { .. }
                | Session::Status { include_limit: Some(true), .. }
                | Session::ObserveForArchive { .. }
            )
            | Request::Discover(Discover::Projects { .. })
    ) {
        return None;
    }
    let Caller::Principal(principal) = identity.caller() else {
        return Some(error("unauthorized"));
    };
    if !owner_identity_matches(principal.id == policy.principal, instance == &policy.instance) {
        return Some(error("unauthorized"));
    }
    // Who asks for chat messages, once a minute in the log: a pass over many chats has no other name.
    if let Request::Session(Session::Messages { .. } | Session::Recent { .. }) = request {
        let kind = if matches!(request, Request::Session(Session::Messages { .. })) { "messages" } else { "recent" };
        let (harness, session) = caller_session.map_or(("-", "-"), |peer| (peer.harness.as_str(), peer.native_session_id.as_str()));
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
        if let Some(line) = herder::application::read_census::record(&herder::application::read_census::key(harness, session, kind), now) {
            herder::application::log_queue::line(line);
        }
    }
    let result: ReadResult<Value> = (|| match request {
        Request::Session(Session::Status { session_ref, include_limit: Some(true) }) => {
            let (canonical, address, _) = authorize_reference(identity, policy, instance, session_ref)?;
            let id = address.native_session_id;
            let row = native("getSession", json!({"id":id,"options":{"includeLimit":true}})).map_err(|_| "source_unavailable")?;
            if row["id"] != id { return Err("owner_profile_mismatch"); }
            Ok(callback_status::observe(identity, policy, instance, &canonical.0, json!({"session_ref":session_ref,"status":row["status"],"limit":row["meta"]["limit"],
                "model":row["model"],"lastActivityAt":row["lastActivity"],"status_authoritative":row["status_authoritative"],
                "meta":{"contextTokens":row["meta"]["contextTokens"],"cutChars":row["meta"]["cutChars"],
                    "turnTimes":row["meta"]["turnTimes"]}})))
        }
        Request::Export(Export::Export {
            session_ref,
            format,
            options,
        }) => {
            super::super::transcript_archive::validate(options)?;
            if options
                .host_id
                .as_deref()
                .is_some_and(|host| host != instance.node.0)
            {
                return Err("owner_profile_mismatch");
            }
            if session_ref.starts_with("https://claude.ai/") && !options.observation_only
            { return export_link(policy, instance, session_ref, native); }
            let (canonical, address, _) =
                authorize_reference(identity, policy, instance, session_ref)?;
            if *format == ExportFormat::Common {
                // A raw native blob is not a normalized, provenance-bearing transcript.
                return Err("unsupported_format");
            }
            if options.observation_only && super::super::owner_enroll::profiles::profile(&policy.harness).cached_status {
                let id = &address.native_session_id;
                let read = native("watchdogObserve", json!({"id":id,"statusOnly":true})).map_err(Into::into);
                let seen = owner_status::snapshot(&policy.harness, &instance.instance_id, id, read);
                return Ok(callback_status::observe(identity, policy, instance, &canonical.0, seen));
            }
            let revision = observation_revision(identity, policy, &canonical).ok();
            let mut raw = match native("getRawTranscript", json!({"id":address.native_session_id})).map_err(Into::into) {
                Ok(raw) => raw,
                // An adapter that offers no transcript still knows whether its session is at work.
                Err(ReadFailure::Unsupported) if options.observation_only => {
                    let id = &address.native_session_id;
                    let read = native("getSession", json!({"id":id})).map_err(Into::into);
                    let seen = owner_status::session_snapshot(&policy.harness, &instance.instance_id, id, read);
                    return Ok(callback_status::observe(identity, policy, instance, &canonical.0, seen));
                }
                Err(_) => return Err("source_unavailable"),
            };
            validate_raw(&raw)?;
            raw["lineage"] = export_lineage(identity, policy, &canonical)?;
            let bytes = STANDARD
                .decode(
                    raw["bytes_base64"]
                        .as_str()
                        .ok_or("invalid_source_response")?,
                )
                .map_err(|_| "invalid_source_response")?;
            let mut exported = super::super::transcript_archive::Archive {
                workspace,
                harness: &policy.harness,
                host: &instance.node.0,
                id: &address.native_session_id,
                session_ref: &canonical.0,
            }
            .save(
                &bytes,
                &raw,
                raw["status"].as_str().unwrap_or("unknown"),
                options,
            )?;
            if options.observation_only {
                return Ok(callback_status::observe(identity, policy, instance, &canonical.0, exported));
            }
            exported["indexing"] = export_indexing_result(ingest(
                identity,
                policy,
                instance,
                &canonical,
                &raw,
                revision.as_ref(),
            ));
            Ok(exported)
        }
        Request::Session(Session::ObserveForArchive { session_ref }) => {
            let (session, address, _) = authorize_reference(identity, policy, instance, session_ref)?;
            let expected = observation_revision(identity, policy, &session)?;
            let raw = native("getArchiveObservation", json!({"id":address.native_session_id}))
                .map_err(|_| "archive_observation_unavailable")?;
            let (_, rows) = native_messages_with_observation(raw, true)?;
            if !rows.is_empty() {
                observe_messages_at(identity, policy, &session, &rows, false, &expected);
            }
            Ok(json!({"session_ref":session.0,"observed":rows.len()}))
        }
        Request::Session(
            Session::Messages {
                session_ref,
                cursor,
                ..
            }
            | Session::Recent {
                session_ref,
                cursor,
            },
        ) => {
            let (canonical, address, native_reference) =
                authorize_reference(identity, policy, instance, session_ref)?;
            if !message_cursor_supported(cursor.is_some()) {
                return Err("unsupported_cursor");
            }
            let revision = observation_revision(identity, policy, &canonical).ok();
            let profile = super::super::owner_enroll::profiles::profile(&policy.harness);
            let include_observation = profile.observe_messages;
            let last = match request {
                Request::Session(Session::Messages { last, .. }) => *last,
                _ => None,
            };
            let limit = native_message_limit(last, profile.native_message_tail);
            let mut params = json!({"id":address.native_session_id,"limit":limit});
            if include_observation {
                params["includeIndexObservation"] = json!(true);
            }
            // Older OpenCode adapters only serve the legacy read, which cannot
            // attest that the latest window includes the start of the history.
            let history = if policy.harness == "opencode" && !include_observation {
                match native("getSessionMessagesPage", params.clone()).map_err(Into::into) {
                    Ok(mut page) => {
                        if page["sessionId"] != address.native_session_id || page["source"] != "native-db"
                            || !page["messages"].is_array() {
                            return Err("invalid_source_response");
                        }
                        let complete = page["complete"].as_bool().ok_or("invalid_source_response")?;
                        Some((page["messages"].take(), complete))
                    }
                    Err(ReadFailure::Unsupported) => None,
                    Err(error) => return Ok(error.diagnostic(&instance.instance_id)),
                }
            } else {
                None
            };
            let (messages, complete) = match history {
                Some(history) => history,
                None => match native("getSessionMessages", params) {
                    Ok(messages) => (messages, false),
                    Err(e) => return Ok(e.into().diagnostic(&instance.instance_id)),
                },
            };
            if messages["wait"].is_object() && messages["wait"]["readsPaused"] == true {
                return Ok(json!({"session_ref":canonical.0,"native_session_id":address.native_session_id,
                    "wait":messages["wait"],"page":{"messages":[],"ended_message_ids":[],"next_cursor":null,
                    "complete":false,"limitations":["Адаптер приостановил чтение сообщений."]}}));
            }
            if include_observation && messages["draft_history_unknown"] == true && messages["messages"] == json!([]) && messages["index_observations"] == json!([]) {
                return Ok(json!({"session_ref":canonical.0,"requested_reference":session_ref,
                    "reference_kind":if native_reference{"native_session_id"}else{"session_ref"},
                    "native_session_id":address.native_session_id,
                    "page":{"messages":[],"ended_message_ids":[],"next_cursor":null,"complete":false,"draft_history_unknown":true,
                        "limitations":["No messages are known for this chat. It is not known whether the first message was sent."]}}));
            }
            let waiting = messages.as_array().or_else(|| messages["messages"].as_array())
                .and_then(|rows| rows.last()).and_then(|row| row.get("wait"))
                .or_else(|| messages.get("wait")).filter(|wait| wait.is_object()).cloned();
            let (messages, rows) = native_messages_with_observation(messages, include_observation)?;
            // The private evidence leaves the page: name the replies the index holds final (an ask on a chat with no tab).
            let ended = herder::search::observation::final_message_ids(&rows);
            if let Some(expected) = &revision {
                observe_messages_at(identity, policy, &canonical, &rows, false, expected);
            }
            let mut limitations = Vec::new();
            if !complete {
                limitations.push("Показаны последние сообщения. Прежний API не предоставляет курсор для проверки полноты истории.".to_owned());
                if limit < 200 {
                    limitations.push(format!("Requested at most {limit} newest messages; older messages may be omitted."));
                }
            }
            let mut result = json!({"session_ref":canonical.0,"requested_reference":session_ref,
                    "reference_kind":if native_reference{"native_session_id"}else{"session_ref"},
                    "native_session_id":address.native_session_id,
                    "page":{"messages":messages,"ended_message_ids":ended,"next_cursor":null,
                    "complete":complete,"limitations":limitations}});
            if let Some(wait) = waiting { result["wait"] = wait; }
            Ok(herder::application::found_keys_hook::with_redactor(|redact| {
                herder::application::found_keys::map_strings(&result, redact)
            }))
        }
        Request::Session(Session::Context { session_ref }) => {
            let (session, address, native_reference) = match session_ref {
                Some(reference) => authorize_reference(identity, policy, instance, reference)?,
                None => {
                    let session = identity
                        .require_self(None)
                        .map_err(|_| "self_binding_required")?
                        .clone();
                    let address = authorize(identity, policy, instance, &session)?;
                    (session, address, false)
                }
            };
            let db = read_store(policy)?;
            let source = policy
                .membership_source(&db, &session)
                .map_err(|_| "scope_unavailable")?
                .ok_or("unauthorized")?;
            let workspace =
                registration::read_workspace(&db, &session).map_err(|_| "scope_unavailable")?;
            let is_self = identity.require_self(Some(&session)).is_ok();
            let grant = session_read_grant(identity, policy, instance, &session)?;
            let authority = ScopedAuthority::new(
                policy.db.clone(),
                policy.gate.clone(),
                policy.generation.clone(),
            )
            .map_err(|_| "scope_unavailable")?;
            let held = authority
                .human_stop_held(identity, &[grant], &session, instance)
                .map_err(|_| "scope_unavailable")?;
            Ok(json!({"session_ref":session.0,"address":address,
                "requested_reference":session_ref,
                "reference_kind":if native_reference{"native_session_id"}else{"session_ref"},
                "instance_ref":instance.instance_id,"node_ref":instance.node.0,
                "principal_ref":principal.id.0,"is_self":is_self,
                "identity_source":if is_self {"verified_connection_binding"} else {"authorized_explicit_session_ref"},
                "workspace":workspace.workspace,"workspace_revision":workspace.revision,
                "workspace_updated_at":workspace.updated_at,"workspace_source":"session_declaration",
                "human_stop":{"held":held},
                "message_target":{"tool":"deliver_message","session_ref":session.0},
                "lineage":{"parent_ref":null,"source":source,
                    "native_ancestry_known":source=="verified_fresh_root_receipt",
                    "parent_verified":source=="verified_fresh_root_receipt"}}))
        }
        Request::Sessions(Sessions::List {
            project_ref,
            node_ref,
            instance_ref,
            cursor,
            scope,
            archived,
            parent,
            ..
        }) => registered_listing(
            identity,
            caller_session,
            policy,
            instance,
            project_ref.as_deref(),
            node_ref.as_deref(),
            instance_ref.as_deref(),
            None,
            scope.as_deref(),
            parent.as_deref(),
            REGISTRY_LIMIT,
            |corpus| observe_list(corpus, native),
        )
        .and_then(|mut value| {
            if value.get("code").is_some() { return Ok(value); }
            let warning =
                super::super::registry_archive::apply(policy, *archived == Some(true), &mut value);
            paginate_listing(
                value,
                identity,
                caller_session,
                instance,
                request,
                cursor.as_deref(),
            )
            .map(|mut page| {
                if let Some(warning) = warning {
                    page["archive_warning"] = json!(warning);
                }
                page
            })
        }),
        Request::Search(search) => {
            use herder::application::session_search_budget::checkpoint;
            checkpoint()?;
            let (query, project_ref, cursor, rag) = match search {
                Search::Search {
                    query,
                    project_ref,
                    cursor,
                } => (query, project_ref, cursor.as_ref(), None),
                Search::Indexed(input) => (&input.query, &input.project, None, Some(input)),
            };
            if let Some(input) = rag && let Some(window) = herder::search::history::Window::parse(input.from.as_deref(), input.to.as_deref())? {
                let store = dated::local_store(&super::super::owner_enroll::profiles::profile(&policy.harness), dated::from_environment);
                return dated::answer(identity, policy, instance, input, window, store, native, search_metadata);
            }
            let started = std::time::Instant::now();
            if !valid_search_query(query) {
                return Err("invalid_query");
            }
            let harness = super::super::owner_enroll::profiles::profile(&policy.harness);
            let limit = REGISTRY_LIMIT;
            let corpus = registered_corpus_with_limit(identity, policy, instance, limit, None)?;
            let version: i64 = read_store(policy)?
                .pragma_query_value(None, "user_version", |r| r.get(0))
                .map_err(|_| "scope_unavailable")?;
            if !matches!(version, 4 | 5) {
                return Err("search_index_unavailable");
            }
            checkpoint()?;
            let SearchMetadata { rows: observed, complete: metadata_complete } =
                if project_ref.is_some() || rag.is_none() {
                    search_metadata(&corpus)?
                } else {
                    SearchMetadata { rows: BTreeMap::new(), complete: true }
                };
            checkpoint()?;
            let db = read_store(policy)?;
            let allowed_rows: Vec<_> = corpus
                .sessions
                .iter()
                .filter(|(session, a)| {
                    rag.is_none_or(|r| {
                        search_harness_matches(r.harnesses.as_deref(), &policy.harness)
                    }) && project_ref.as_deref().is_none_or(|p| {
                        let workspace = registration::read_workspace(&db, session).ok();
                        session_matches_project(
                            observed.get(&a.native_session_id),
                            workspace.as_ref().and_then(|workspace| workspace.workspace.as_ref()),
                            p,
                        )
                    })
                })
                .collect();
            drop(db); // Never retain a read transaction across the guarded index write.
            let mut refreshed = 0usize;
            let mut partial_snapshot = false;
            let mut failures = Vec::new();
            let readable = search_refresh_count(harness.search_refresh, allowed_rows.len());
            let turn = RefreshTurn::new(&policy.db, &instance.instance_id, readable);
            for (session, address) in turn.map(|n| allowed_rows[n]) {
                checkpoint()?;
                // Recheck before each exact read, even though enumeration already
                // authorized this immutable binding. No discovery ID is granted.
                let outcome = (|| {
                    let current = authorize(identity, policy, instance, session)?;
                    if &current != address {
                        return Err("scope_unavailable");
                    }
                    let revision = observation_revision(identity, policy, session)?;
                    let raw = native("getRawTranscript", json!({"id":address.native_session_id}))
                        .map_err(|_| "source_unavailable")?;
                    checkpoint()?;
                    ingest(identity, policy, instance, session, &raw, Some(&revision))
                })();
                match outcome {
                    Ok(truncated) => {
                        refreshed += 1;
                        partial_snapshot |= truncated;
                    }
                    Err(code) => failures.push(json!({"session_ref":session.0,"code":code})),
                }
            }
            checkpoint()?;
            let stage_start = std::time::Instant::now();
            let stages = rag
                .map(|input| {
                    super::super::owner_rag::Stages::fetch(
                        input,
                        policy,
                        allowed_rows
                            .iter()
                            .map(|(_, a)| a.native_session_id.as_str())
                            .collect(),
                        None,
                        input.limit.unwrap_or(12),
                    )
                })
                .transpose()?;
            let semantic_ms = stage_start.elapsed().as_millis();
            let db = read_store(policy)?;
            if let Some(budget) = herder::application::session_search_budget::current() {
                // Lease cleanup clears this deadline before connection reuse.
                db.progress_handler(1_000, Some(move || budget.remaining().is_none()))
                    .map_err(|_| "scope_unavailable")?;
            }
            let version: i64 = db
                .pragma_query_value(None, "user_version", |r| r.get(0))
                .map_err(|_| "scope_unavailable")?;
            if !matches!(version, 4 | 5) {
                return Err("search_index_unavailable");
            }
            // Refresh may outlive a membership revocation. Bind the final ACL
            // and exact addresses to THIS read transaction: search_page retains
            // it for both count and excerpts. A second policy/authority open
            // here would observe a different snapshot and restore the race.
            let mut allowed = Vec::new();
            let grants = policy.list_grants(&db, identity, instance)?;
            for (session, address) in &allowed_rows {
                checkpoint()?;
                let has_grant = grants(session)?.is_some();
                let exact = if has_grant {
                    db.prepare_cached(
                        "SELECT EXISTS(SELECT 1 FROM session_bindings WHERE session_ref=?1 AND node_ref=?2 AND instance_id=?3 AND native_session_id=?4)"
                    ).map_err(|_| "scope_unavailable")?.query_row(
                        params![session.0, instance.node.0, instance.instance_id, address.native_session_id],
                        |r| r.get(0),
                    ).map_err(|_| "scope_unavailable")?
                } else {
                    false
                };
                if search_binding_allowed(has_grant, exact) {
                    allowed.push(address.clone());
                }
            }
            drop(grants);
            let fresh_complete = metadata_complete && search_snapshot_complete(
                corpus.truncated,
                failures.is_empty(),
                refreshed,
                allowed.len(),
                rag.is_some(),
                allowed.iter().all(|address| observed.contains_key(&address.native_session_id)),
                partial_snapshot,
            );
            let fts = search_index_query(query, rag.is_some());
            let page = index::search_page(
                &db,
                &fts,
                &allowed,
                fresh_complete,
                0,
                NonZeroUsize::new(rag.and_then(|r| r.limit).unwrap_or(if rag.is_some() {
                    12
                } else {
                    NATIVE_PAGE
                }))
                .unwrap(),
            )
            .or_else(|error| {
                if checkpoint().is_err() || !search_failure_policy(rag.is_some(), &error).retry_literal {
                    return Err(error);
                }
                let literal = search_index_query(query, true);
                index::search_page(
                    &db,
                    &literal,
                    &allowed,
                    fresh_complete,
                    0,
                    NonZeroUsize::new(NATIVE_PAGE).unwrap(),
                )
            })
            .map_err(|error| search_failure_policy(rag.is_some(), &error).code)?;
            let mut hits = Vec::new();
            for hit in &page.hits {
                let Some((reference, _)) = corpus.sessions.iter().find(|(_, a)| a == &hit.session)
                else {
                    continue;
                };
                hits.push(json!({"session_ref":reference.0,"excerpt":hit.excerpt}));
            }
            if rag.is_none() {
                for (reference, address) in &allowed_rows {
                    if !allowed.contains(address)
                        || hits.iter().any(|hit| hit["session_ref"] == reference.0)
                    {
                        continue;
                    }
                    let metadata = observed.get(&address.native_session_id);
                    if search_metadata_matches(&address.native_session_id, metadata, query) {
                        hits.push(
                            json!({"session_ref":reference.0,"excerpt":"", "match":"metadata"}),
                        );
                    }
                }
                let mut revisions = Vec::new();
                for address in &allowed {
                    checkpoint()?;
                    let key = serde_json::to_string(address).map_err(|_| "scope_unavailable")?;
                    let revision: Option<(String, bool)> = db.query_row(
                        "SELECT snapshot_id, content_truncated FROM session_search_state WHERE session_ref=?1",
                        [key], |row| Ok((row.get(0)?, row.get(1)?))
                    ).optional().map_err(|_| "scope_unavailable")?;
                    revisions.push(revision);
                }
                let allowed_metadata: Vec<_> = allowed
                    .iter()
                    .map(|address| observed.get(&address.native_session_id))
                    .collect();
                let snapshot = URL_SAFE_NO_PAD.encode(Sha256::digest(
                    json!([
                        &principal.id.0,
                        instance,
                        query,
                        project_ref,
                        &allowed,
                        &hits,
                        &revisions,
                        &allowed_metadata,
                        page.coverage,
                        corpus.truncated
                    ])
                    .to_string()
                    .as_bytes(),
                ));
                let total = hits.len();
                let (offset, end, next) =
                    search_page_decision(cursor.map(String::as_str), &snapshot, total)?;
                let mut limitations = vec!["At most four authorized raw snapshots are refreshed, fewer when they are slow; failed, truncated or remaining snapshots make coverage partial."];
                if !metadata_complete || allowed_metadata.iter().any(Option::is_none) {
                    limitations.push(SEARCH_METADATA_LIMITATION);
                }
                return Ok(
                    json!({"hits":&hits[offset..end],"total_hits":total,"coverage":page.coverage,
                    "complete":page.coverage==index::SearchCoverage::Complete && next.is_none(),
                    "has_more":next.is_some(),"next_cursor":next,"source":"existing_session_search_index",
                    "authorized_sessions":allowed.len(),"registry_truncated":corpus.truncated,
                    "refresh":{"indexed":refreshed,"limit":REFRESH_LIMIT,"failures":failures},
                    "limitations":limitations}),
                );
            }
            let mut limitations = vec![
                "At most four authorized raw snapshots are refreshed, fewer when they are slow; failed, truncated or remaining snapshots make coverage partial.",
                "Only the first 50 matches are returned; snapshot-bound pagination is not available.",
            ];
            if !metadata_complete {
                limitations.push(SEARCH_METADATA_LIMITATION);
            }
            let mut result = json!({"hits":hits,"total_hits":page.total_hits,"coverage":page.coverage,
                "complete":page.coverage==index::SearchCoverage::Complete && page.next_offset.is_none(),
                "has_more":page.next_offset.is_some(),"next_cursor":null,"source":"existing_session_search_index",
                "authorized_sessions":allowed.len(),"registry_truncated":corpus.truncated,
                "refresh":{"indexed":refreshed,"limit":REFRESH_LIMIT,"failures":failures},
                "limitations":limitations});
            if let Some(stages) = stages {
                let bindings = allowed_rows
                    .iter()
                    .filter(|(_, address)| allowed.contains(address))
                    .map(|(reference, address)| {
                        (address.native_session_id.as_str(), reference.0.as_str())
                    })
                    .collect();
                stages.combine(
                    &mut result,
                    bindings,
                    &policy.harness,
                    started.elapsed().as_millis() - semantic_ms,
                    semantic_ms,
                    |id, row| {
                        allowed_rows
                            .iter()
                            .find(|(_, address)| address.native_session_id == id && allowed.contains(address))
                            .is_some_and(|(session, address)| {
                                super::super::owner_rag::scoped_payload(&db, session, address, policy, row)
                            })
                    },
                );
            }
            Ok(result)
        }
        Request::Discover(Discover::Projects { instance_ref }) => {
            if !discover_instance_matches(instance_ref.as_deref(), &instance.instance_id) {
                return Err("invalid_instance");
            }
            let corpus = registered_corpus(identity, policy, instance)?;
            // A native source that cannot be read still answers with its cause
            // and the call that helps, never with a bare refusal (2026-12-27 wish).
            let observed = match observe(&corpus, native) {
                Ok(observed) => observed,
                Err("source_unavailable") => {
                    return Ok(herder::application::fleet::meshd::fanout::projects_unavailable(
                        "No project is shown because the instance's native session list is unreachable right now.",
                    ));
                }
                Err(code) => return Err(code),
            };
            let paths = project_paths(observed.values().filter_map(project));
            let inventory = if paths.is_empty() { None } else { native("listProjects", json!({})).ok() };
            Ok(projects_response(&paths, inventory.as_ref()))
        }
        _ => unreachable!("request ownership checked above"),
    })();
    Some(match result {
        Ok(v) if v.get("code").is_some() => CallToolResult::structured_error(v),
        Ok(v) => CallToolResult::structured(v),
        Err("source_unavailable") if matches!(request, Request::Export(_)) => {
            CallToolResult::structured_error(
                json!({"code":"source_unavailable","host":instance.node.0}),
            )
        }
        Err(code) => error(code),
    })
}
