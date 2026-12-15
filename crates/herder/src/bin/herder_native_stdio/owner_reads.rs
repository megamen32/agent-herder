//! Public read facade over the existing AHAP bridge. No native harness protocol,
//! discovery grants, schema migration, scheduler, or private test route lives here.
//!
//! V1 read contract:
//! - `sessions/list`: only registered principal+instance bindings, optionally
//!   enriched by matching native IDs. `project_ref` is the observed native cwd.
//! - `session/messages|recent`: bounded legacy message tail, `complete:false`;
//!   `session/context`: explicit targets use exact ACL; implicit self requires
//!   a verified binding. Native registrations never imply native root ancestry.
//! - `export/native`: owner-local archive and bounded digest, `source`, `complete`,
//!   `timestampCoverage`, `limitations`; indexing failure cannot lose the export.
//!   `export/common` explicitly returns `unsupported_format` in V1.
//! - `search`: refreshes up to four authorized raw snapshots through the guarded
//!   authority writer, then queries existing FTS with ACL before count/pagination.
//!   UTF-8/canonical JSON text is capped at 1 MiB with truthful truncation; SHA256
//!   identifies the raw bytes. Native binary bytes remain exportable, not searchable.
//! - `discover/projects`: native inventory restricted to projects observed in
//!   authorized sessions; observed session cwd is the fallback, never config lists.
//! Registry scan is bounded at 256; search and registered-list pages are bound
//! to the visible snapshot. Message cursors remain unsupported here.
//! Provisioner owns v4 migration and incomplete coverage is explicit.
//! Errors carry code, message, expected, correction, effect. Parent owns wiring.
use super::owner_policy::OwnerPolicy;
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use herder::{
    adapters::{ahap_opencode::AhapOpenCode, opencode::read::OpenCodeSessionReader},
    application::scoped_stop::{
        ScopedAuthority, create_prompt::FreshSessionGrantPolicy, registration,
    },
    auth::identity::{Action, Caller, ConnectionIdentity, Grant, PrivateResource},
    domain::{
        adapter::ReadError,
        address::{InstanceRef, SessionAddress, SessionRef},
    },
    mcp::catalog,
    search::index,
    store::Writer,
};
use herder::{
    application::scoped_stop::attribution::{
        AttributionRecord, OwnedAttribution, Scope, scope_address, selected,
    },
    mcp::catalog::DeliveryPeer,
};
use rmcp::model::CallToolResult;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, num::NonZeroUsize, os::unix::fs::MetadataExt, sync::Arc};

const CORPUS_LIMIT: usize = 256;
const PAGE_SIZE: usize = 50;
const REFRESH_LIMIT: usize = 4;
const SEARCH_TEXT_LIMIT: usize = 1024 * 1024;
type ReadResult<T> = Result<T, &'static str>;

struct SearchFailurePolicy {
    retry_literal: bool,
    code: &'static str,
}

fn search_failure_policy(is_rag: bool, error: &rusqlite::Error) -> SearchFailurePolicy {
    let query_limit = matches!(error,
        rusqlite::Error::InvalidParameterName(code) if code == "search_query_limit_exceeded"
    );
    SearchFailurePolicy {
        retry_literal: !is_rag && !query_limit,
        code: if query_limit {
            "search_query_limit_exceeded"
        } else {
            "search_unavailable_or_invalid_query"
        },
    }
}

/// Parent composition calls this before its other request handlers. `None`
/// means this facade does not own the request, never an authorization failure.
pub async fn call(
    identity: &ConnectionIdentity,
    caller_session: Option<&DeliveryPeer>,
    request: &catalog::Request,
    adapter: &Arc<AhapOpenCode>,
    policy: &Arc<OwnerPolicy>,
    instance: &InstanceRef,
) -> Option<CallToolResult> {
    let mut result = handle(
        identity,
        caller_session,
        request,
        policy,
        instance,
        adapter.workspace(),
        &|method, params| {
            use herder::application::scoped_stop::BoundedFreshRootCreate;
            if adapter.instance() != instance {
                return Err(ReadError("AHAP instance mismatch".into()));
            }
            let mut raw = adapter.raw_call(method, params.clone())?;
            if method == "getRawTranscript"
                && matches!(request, catalog::Request::Export(_))
                && raw.is_object()
                && adapter.capabilities()["methods"]
                    .as_array()
                    .is_some_and(|methods| methods.iter().any(|m| m == "getSession"))
                && let Ok(session) = adapter.raw_call("getSession", params.clone())
                && session["id"] == params["id"]
            {
                raw["status"] = session["status"].clone();
                raw["model"] = session["model"].clone();
                raw["lastActivityAt"] = session["lastActivity"]
                    .as_str()
                    .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                    .map(|t| json!(t.timestamp_millis()))
                    .unwrap_or(Value::Null);
                raw["currentTask"] = session["currentTask"].clone();
            }
            Ok(raw)
        },
    );
    if matches!(request,catalog::Request::Export(catalog::Export::Export{options,..}) if options.observation_only)
        && let Some(r) = result.as_mut()
        && r.is_error != Some(true)
        && let Some(mut value) = r.structured_content.take()
    {
        let model = value["model"].as_str().unwrap_or("");
        let (provider, model) = value["provider"]
            .as_str()
            .map(|p| (p, model))
            .or_else(|| model.split_once('/'))
            .unwrap_or(("", model));
        value["interfaceQuota"] =
            herder::application::interface_quota::snapshot(provider, model, None, None).await;
        *r = CallToolResult::structured(value);
    }
    if matches!(
        request,
        catalog::Request::Session(catalog::Session::Context { .. })
    ) && let Some(result) = result.as_mut()
        && result.is_error != Some(true)
        && let Some(value) = result.structured_content.as_mut()
    {
        value["harness"] = json!(registration::BoundedSessionProbe::harness(adapter.as_ref()));
        value["delivery_modes"] = adapter
            .capabilities()
            .get("deliveryModes")
            .cloned()
            .unwrap_or(Value::Null);
    }
    result
}

/// Native owners already have an exact-address transcript reader.
pub(super) fn native_search(
    identity: &ConnectionIdentity,
    request: &catalog::Request,
    policy: &OwnerPolicy,
    workspace: &std::path::Path,
    read: impl Fn(&SessionAddress) -> Result<(Vec<u8>, &'static str), ReadError>,
    metadata: impl Fn(&SessionAddress) -> Result<Value, ReadError>,
) -> Option<CallToolResult> {
    if !matches!(request, catalog::Request::Search(_)) {
        return None;
    }
    handle(
        identity,
        None,
        request,
        policy,
        &policy.instance,
        workspace,
        &|method, params| {
            if method == "listSessions" {
                let corpus = registered_corpus(identity, policy, &policy.instance)
                    .map_err(|code| ReadError(code.into()))?;
                let mut rows = Vec::new();
                for (session, address) in corpus.sessions {
                    if authorize(identity, policy, &policy.instance, &session)
                        .ok()
                        .as_ref()
                        != Some(&address)
                    {
                        continue;
                    }
                    let row = metadata(&address)?;
                    if row["id"] != address.native_session_id {
                        return Err(ReadError("native metadata identity mismatch".into()));
                    }
                    rows.push(row);
                }
                return Ok(json!(rows));
            }
            let id = params["id"]
                .as_str()
                .ok_or_else(|| ReadError("missing native id".into()))?;
            let (bytes, format) = read(&SessionAddress {
                instance: policy.instance.clone(),
                native_session_id: id.into(),
            })?;
            Ok(
                json!({"bytes_base64":STANDARD.encode(bytes),"complete":true,"timestampCoverage":"native",
            "source":{"kind":"native","format":format,"location":id}}),
            )
        },
    )
}

fn error(code: &str) -> CallToolResult {
    let (message, expected, correction) = match code {
        "unauthorized" => (
            "Нет доступа к этой сессии или экземпляру.",
            "Проверенный principal и зарегистрированная привязка сессии.",
            "Укажите session_ref из разрешённого списка или точный native session ID из того же owner scope.",
        ),
        "unsupported_format" => (
            "Нормализованный Common export пока не реализован.",
            "Для V1 поддержан format=native с исходными байтами и provenance.",
            "Повторите чтение с format=native; сырой transcript не является Common export.",
        ),
        "unsupported_cursor" => (
            "Курсор для этого чтения не поддержан.",
            "Запрос без cursor; полнота и ограничения указаны в результате.",
            "Уберите cursor. Для полного исходного transcript используйте export с format=native.",
        ),
        "invalid_instance" => (
            "Запрошен другой экземпляр.",
            "instance_ref текущего защищённого owner profile.",
            "Выберите точный instance_ref из discovery и подключитесь к его профилю.",
        ),
        "self_binding_required" => (
            "Текущая сессия не привязана к соединению.",
            "Проверенная self-binding от доверенного transport.",
            "Используйте session/messages с разрешённым session_ref или соединение с verified self-binding.",
        ),
        "search_index_unavailable" => (
            "Индекс поиска ещё не подготовлен.",
            "Индекс существующей схемы v4 под pinned authority.",
            "Владелец launcher должен выполнить штатную миграцию v4 под write guard; facade сам схему не меняет.",
        ),
        "index_write_unavailable" => (
            "Не удалось обновить поисковый снимок.",
            "Доступный pinned gate и fenced writer схемы v4 для разрешённой сессии.",
            "Проверьте authority и штатный bootstrap v4; native export остаётся доступен независимо от индекса.",
        ),
        "invalid_query" | "search_unavailable_or_invalid_query" => (
            "Поиск не смог выполнить запрос.",
            "Непустой запрос FTS5 до 4096 байт и доступный индекс.",
            "Проверьте синтаксис FTS5 и состояние индекса выбранного экземпляра.",
        ),
        "search_query_limit_exceeded" => (
            "Поисковый запрос превышает допустимый размер или число уникальных термов.",
            "Запрос не длиннее 1024 символов с не более чем 32 уникальными термами.",
            "Сократите запрос или разделите его на несколько более коротких запросов.",
        ),
        "scope_unavailable" | "policy_unavailable" => (
            "Не удалось проверить права и привязку хранилища.",
            "Текущие authority generation, pinned gate и защищённый store.",
            "Восстановите штатный owner profile и authority store; не подменяйте session ID и не обходите проверку.",
        ),
        "scope_busy" => (
            "Канонический gate занят другой операцией.",
            "Освобождённый gate инстанса.",
            "Повторите чтение позже; чтение не требует эксклюзивного gate и не должно ждать его.",
        ),
        _ => (
            "Адаптер не вернул проверяемый результат чтения.",
            "Корректный ответ объявленного AHAP read method выбранного экземпляра.",
            "Проверьте capabilities и диагностику прежнего TypeScript adapter; отсутствующие данные не считаются полным результатом.",
        ),
    };
    CallToolResult::structured_error(json!({"code":code,"effect":"none","message":message,
        "expected":expected,"correction":correction}))
}

/// Indexed reads remain available even while the native adapter is offline.
pub(super) fn indexed_call(
    identity: &ConnectionIdentity,
    request: &catalog::Request,
    policy: &OwnerPolicy,
    instance: &InstanceRef,
) -> Option<CallToolResult> {
    let reference = match request {
        catalog::Request::Session(
            catalog::Session::Search { session_ref, .. }
            | catalog::Session::LastAssistant { session_ref },
        ) => session_ref,
        _ => return None,
    };
    let result = (|| {
        let (canonical, _, _) = authorize_reference(identity, policy, instance, reference)
            .map_err(|_| "session_unavailable")?;
        let Caller::Principal(principal) = identity.caller() else {
            return Err("session_unavailable");
        };
        let grant = policy
            .session_read_grant(&principal.id, instance, &canonical)
            .map_err(|_| "session_unavailable")?
            .ok_or("session_unavailable")?;
        let authority = ScopedAuthority::new(
            policy.db.clone(),
            policy.gate.clone(),
            policy.generation.clone(),
        )
        .map_err(|_| "session_unavailable")?;
        let mut request = request.clone();
        match &mut request {
            catalog::Request::Session(
                catalog::Session::Search { session_ref, .. }
                | catalog::Session::LastAssistant { session_ref },
            ) => *session_ref = canonical.0,
            _ => unreachable!(),
        }
        authority
            .indexed_session_call_with_membership(
                identity,
                &[grant],
                instance,
                &request,
                |db, session| policy.is_member(db, session),
            )
            .ok_or("session_unavailable")
    })();
    Some(result.unwrap_or_else(|code| CallToolResult::structured_error(json!({"code":code,"effect":"none","message":"The session is missing or is not readable in this owner scope."}))))
}

/// Capture before native I/O; no writer gate is held while a provider is read.
pub(super) fn observation_revision(
    identity: &ConnectionIdentity,
    policy: &OwnerPolicy,
    session: &SessionRef,
) -> ReadResult<herder::search::messages::ObservationRevision> {
    let grant = session_read_grant(identity, policy, &policy.instance, session)?;
    let authority = ScopedAuthority::new(
        policy.db.clone(),
        policy.gate.clone(),
        policy.generation.clone(),
    )
    .map_err(|_| "scope_unavailable")?;
    authority
        .message_observation_revision(identity, &[grant], session, &policy.instance)
        .map_err(|_| "index_observation_unavailable")
}

/// Every owner caller captures this revision before reading the native source.
pub(super) fn observe_messages_at(
    identity: &ConnectionIdentity,
    policy: &OwnerPolicy,
    session: &SessionRef,
    rows: &[herder::search::observation::ObservedMessage],
    complete: bool,
    expected: &herder::search::messages::ObservationRevision,
) {
    let mut ordered;
    let rows = if super::owner_enroll::profiles::profile(&policy.harness).http_binding {
        ordered = rows.to_vec();
        herder::search::observation::chronological_observations(&mut ordered);
        &ordered[..]
    } else {
        rows
    };
    let _ = (|| {
        let Caller::Principal(principal) = identity.caller() else {
            return None;
        };
        let grant = policy
            .session_read_grant(&principal.id, &policy.instance, session)
            .ok()??;
        let authority = ScopedAuthority::new(
            policy.db.clone(),
            policy.gate.clone(),
            policy.generation.clone(),
        )
        .ok()?;
        authority
            .observe_message_observations_at(
                identity,
                &[grant],
                session,
                &policy.instance,
                rows,
                complete,
                expected,
            )
            .ok()
    })();
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum IndexEnrichment {
    Applied,
    RevisionConflict,
    Unavailable,
}

fn index_enrichment_outcome(result: Result<usize, &str>) -> IndexEnrichment {
    match result {
        Ok(_) => IndexEnrichment::Applied,
        Err("stale_index_observation") => IndexEnrichment::RevisionConflict,
        Err(_) => IndexEnrichment::Unavailable,
    }
}

/// Keep optional indexing separate from terminal events. A stale revision can
/// request another bounded native read without replaying a terminal delivery.
pub(super) fn observe_codex_turns(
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

pub(super) fn observe_transcript_at(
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

fn native_messages_with_observation(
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

pub(super) fn handle(
    identity: &ConnectionIdentity,
    caller_session: Option<&DeliveryPeer>,
    request: &catalog::Request,
    policy: &OwnerPolicy,
    instance: &InstanceRef,
    workspace: &std::path::Path,
    native: &impl Fn(&str, Value) -> Result<Value, ReadError>,
) -> Option<CallToolResult> {
    use catalog::{Discover, Export, ExportFormat, Request, Search, Session, Sessions};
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
            )
            | Request::Discover(Discover::Projects { .. })
    ) {
        return None;
    }
    let Caller::Principal(principal) = identity.caller() else {
        return Some(error("unauthorized"));
    };
    if principal.id != policy.principal || instance != &policy.instance {
        return Some(error("unauthorized"));
    }
    let result: ReadResult<Value> = (|| match request {
        Request::Export(Export::Export {
            session_ref,
            format,
            options,
        }) => {
            super::transcript_archive::validate(options)?;
            if options
                .host_id
                .as_deref()
                .is_some_and(|host| host != instance.node.0)
            {
                return Err("owner_profile_mismatch");
            }
            let (canonical, address, _) =
                authorize_reference(identity, policy, instance, session_ref)?;
            if *format == ExportFormat::Common {
                // A raw native blob is not a normalized, provenance-bearing transcript.
                return Err("unsupported_format");
            }
            let revision = observation_revision(identity, policy, &canonical).ok();
            let mut raw = native("getRawTranscript", json!({"id":address.native_session_id}))
                .map_err(|_| "source_unavailable")?;
            validate_raw(&raw)?;
            raw["lineage"] = export_lineage(identity, policy, &canonical)?;
            let bytes = STANDARD
                .decode(
                    raw["bytes_base64"]
                        .as_str()
                        .ok_or("invalid_source_response")?,
                )
                .map_err(|_| "invalid_source_response")?;
            let mut exported = super::transcript_archive::Archive {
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
                return Ok(exported);
            }
            exported["indexing"] = match ingest(
                identity,
                policy,
                instance,
                &canonical,
                &raw,
                revision.as_ref(),
            ) {
                Ok(truncated) => json!({"status":"indexed","content_truncated":truncated}),
                Err(code) => json!({"status":"not_indexed","code":code}),
            };
            Ok(exported)
        }
        Request::Session(
            Session::Messages {
                session_ref,
                cursor,
            }
            | Session::Recent {
                session_ref,
                cursor,
            },
        ) => {
            let (canonical, address, native_reference) =
                authorize_reference(identity, policy, instance, session_ref)?;
            if cursor.is_some() {
                return Err("unsupported_cursor");
            }
            let revision = observation_revision(identity, policy, &canonical).ok();
            let include_observation = super::owner_enroll::profiles::profile(&policy.harness).observe_messages;
            let mut params = json!({"id":address.native_session_id,"limit":200});
            if include_observation {
                params["includeIndexObservation"] = json!(true);
            }
            let messages =
                native("getSessionMessages", params).map_err(|_| "source_unavailable")?;
            let (messages, rows) = native_messages_with_observation(messages, include_observation)?;
            if let Some(expected) = &revision {
                observe_messages_at(identity, policy, &canonical, &rows, false, expected);
            }
            Ok(
                json!({"session_ref":canonical.0,"requested_reference":session_ref,
                    "reference_kind":if native_reference{"native_session_id"}else{"session_ref"},
                    "native_session_id":address.native_session_id,
                    "page":{"messages":messages,"next_cursor":null,
                    "complete":false,"limitations":["Показаны последние сообщения. Прежний API не предоставляет курсор для проверки полноты истории."]}}),
            )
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
            archived: _,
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
            CORPUS_LIMIT,
            |corpus| observe(corpus, native),
        )
        .and_then(|value| {
            paginate_listing(
                value,
                identity,
                caller_session,
                instance,
                request,
                cursor.as_deref(),
            )
        }),
        Request::Search(search) => {
            let (query, project_ref, cursor, rag) = match search {
                Search::Search {
                    query,
                    project_ref,
                    cursor,
                } => (query, project_ref, cursor.as_ref(), None),
                Search::Indexed(input) => (&input.query, &input.project, None, Some(input)),
            };
            let started = std::time::Instant::now();
            if query.trim().is_empty() || query.len() > 4096 {
                return Err("invalid_query");
            }
            let corpus = registered_corpus(identity, policy, instance)?;
            let version: i64 = read_store(policy)?
                .pragma_query_value(None, "user_version", |r| r.get(0))
                .map_err(|_| "scope_unavailable")?;
            if !matches!(version, 4 | 5) {
                return Err("search_index_unavailable");
            }
            let observed = if project_ref.is_some() || rag.is_none() {
                observe(&corpus, native)?
            } else {
                BTreeMap::new()
            };
            let db = read_store(policy)?;
            let allowed_rows: Vec<_> = corpus
                .sessions
                .iter()
                .filter(|(session, a)| {
                    rag.is_none_or(|r| {
                        r.harnesses
                            .as_ref()
                            .is_none_or(|h| h.is_empty() || h.contains(&policy.harness))
                    }) && project_ref.as_deref().is_none_or(|p| {
                        let workspace = registration::read_workspace(&db, session).ok();
                        registration::nested_project_matches(
                            p,
                            workspace
                                .as_ref()
                                .and_then(|workspace| workspace.workspace.as_ref()),
                            observed.get(&a.native_session_id).and_then(project),
                        )
                    })
                })
                .collect();
            drop(db); // Never retain a read transaction across the guarded index write.
            let mut refreshed = 0usize;
            let mut partial_snapshot = false;
            let mut failures = Vec::new();
            for (session, address) in allowed_rows.iter().take(REFRESH_LIMIT) {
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
            let stage_start = std::time::Instant::now();
            let stages = rag
                .map(|input| {
                    super::owner_rag::Stages::fetch(
                        input,
                        &policy.harness,
                        allowed_rows
                            .iter()
                            .map(|(_, a)| a.native_session_id.as_str())
                            .collect(),
                    )
                })
                .transpose()?;
            let semantic_ms = stage_start.elapsed().as_millis();
            let db = read_store(policy)?;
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
            for (session, address) in &allowed_rows {
                if !policy
                    .is_member(&db, session)
                    .map_err(|_| "scope_unavailable")?
                {
                    continue;
                }
                let exact: bool = db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM session_bindings WHERE session_ref=?1 AND node_ref=?2 AND instance_id=?3 AND native_session_id=?4)",
                    params![session.0, instance.node.0, instance.instance_id, address.native_session_id],
                    |r| r.get(0),
                ).map_err(|_| "scope_unavailable")?;
                if exact {
                    allowed.push(address.clone());
                }
            }
            let fresh_complete = !corpus.truncated
                && failures.is_empty()
                && refreshed == allowed.len()
                && (rag.is_some()
                    || allowed
                        .iter()
                        .all(|address| observed.contains_key(&address.native_session_id)))
                && !partial_snapshot;
            let literal;
            let fts = if rag.is_some() {
                literal = format!("\"{}\"", query.replace('"', "\"\""));
                &literal
            } else {
                query
            };
            let page = index::search_page(
                &db,
                fts,
                &allowed,
                fresh_complete,
                0,
                NonZeroUsize::new(rag.and_then(|r| r.limit).unwrap_or(if rag.is_some() {
                    12
                } else {
                    CORPUS_LIMIT
                }))
                .unwrap(),
            )
            .or_else(|error| {
                if !search_failure_policy(rag.is_some(), &error).retry_literal {
                    return Err(error);
                }
                let literal = format!("\"{}\"", query.replace('"', "\"\""));
                index::search_page(
                    &db,
                    &literal,
                    &allowed,
                    fresh_complete,
                    0,
                    NonZeroUsize::new(CORPUS_LIMIT).unwrap(),
                )
            })
            .map_err(|error| search_failure_policy(rag.is_some(), &error).code)?;
            let dated = rag.filter(|r| r.from.is_some() || r.to.is_some());
            let mut hits = Vec::new();
            for hit in &page.hits {
                let Some((reference, _)) = corpus.sessions.iter().find(|(_, a)| a == &hit.session)
                else {
                    continue;
                };
                let excerpt = if let Some(input) = dated {
                    let key =
                        serde_json::to_string(&hit.session).map_err(|_| "scope_unavailable")?;
                    let excerpt = if version == 5 {
                        super::owner_rag::indexed_dated_excerpt(
                            &db,
                            &key,
                            query,
                            input.from.as_deref(),
                            input.to.as_deref(),
                        )
                        .map_err(|_| "search_index_unavailable")?
                    } else {
                        let content: String = db
                            .query_row(
                                "SELECT content FROM session_search_fts WHERE session_ref=?1",
                                [key],
                                |row| row.get(0),
                            )
                            .map_err(|_| "search_index_unavailable")?;
                        super::owner_rag::dated_excerpt(
                            &content,
                            query,
                            input.from.as_deref(),
                            input.to.as_deref(),
                        )
                    };
                    let Some(excerpt) = excerpt else {
                        continue;
                    };
                    excerpt
                } else {
                    hit.excerpt.clone()
                };
                hits.push(json!({"session_ref":reference.0,"excerpt":excerpt}));
            }
            if rag.is_none() {
                let needle = query.to_lowercase();
                for (reference, address) in &allowed_rows {
                    if !allowed.contains(address)
                        || hits.iter().any(|hit| hit["session_ref"] == reference.0)
                    {
                        continue;
                    }
                    let metadata = observed.get(&address.native_session_id);
                    let matches = address.native_session_id.to_lowercase().contains(&needle)
                        || metadata.is_some_and(|row| {
                            ["title", "name", "cwd"].iter().any(|field| {
                                row[*field]
                                    .as_str()
                                    .is_some_and(|value| value.to_lowercase().contains(&needle))
                            })
                        });
                    if matches {
                        hits.push(
                            json!({"session_ref":reference.0,"excerpt":"", "match":"metadata"}),
                        );
                    }
                }
                let mut revisions = Vec::new();
                for address in &allowed {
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
                let offset = if let Some(cursor) = cursor {
                    if cursor.len() > 4096 {
                        return Err("unsupported_cursor");
                    }
                    let bytes = URL_SAFE_NO_PAD
                        .decode(cursor)
                        .map_err(|_| "unsupported_cursor")?;
                    let (saved, offset): (String, usize) =
                        serde_json::from_slice(&bytes).map_err(|_| "unsupported_cursor")?;
                    if saved != snapshot
                        || offset == 0
                        || offset >= hits.len()
                        || offset % PAGE_SIZE != 0
                    {
                        return Err("unsupported_cursor");
                    }
                    offset
                } else {
                    0
                };
                let total = hits.len();
                let end = offset.saturating_add(PAGE_SIZE).min(total);
                let next = (end < total)
                    .then(|| URL_SAFE_NO_PAD.encode(json!([snapshot, end]).to_string()));
                return Ok(
                    json!({"hits":&hits[offset..end],"total_hits":total,"coverage":page.coverage,
                    "complete":page.coverage==index::SearchCoverage::Complete && next.is_none(),
                    "has_more":next.is_some(),"next_cursor":next,"source":"existing_session_search_index",
                    "authorized_sessions":allowed.len(),"registry_truncated":corpus.truncated,
                    "refresh":{"indexed":refreshed,"limit":REFRESH_LIMIT,"failures":failures},
                    "limitations":["At most four authorized raw snapshots are refreshed; failed, truncated or remaining snapshots make coverage partial."]}),
                );
            }
            let mut result = json!({"hits":hits,"total_hits":page.total_hits,"coverage":page.coverage,
                "complete":page.coverage==index::SearchCoverage::Complete && page.next_offset.is_none(),
                "has_more":page.next_offset.is_some(),"next_cursor":null,"source":"existing_session_search_index",
                "authorized_sessions":allowed.len(),"registry_truncated":corpus.truncated,
                "refresh":{"indexed":refreshed,"limit":REFRESH_LIMIT,"failures":failures},
                "limitations":["At most four authorized raw snapshots are refreshed; failed, truncated or remaining snapshots make coverage partial.",
                    "Only the first 50 matches are returned; snapshot-bound pagination is not available."]});
            if dated.is_some() {
                result["coverage"] = json!("partial");
                result["complete"] = json!(false);
                result["total_hits"] = json!(hits.len());
            }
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
                        allowed
                            .iter()
                            .find(|address| address.native_session_id == id)
                            .is_some_and(|address| {
                                super::owner_rag::scoped_payload(&db, address, row)
                            })
                    },
                );
            }
            Ok(result)
        }
        Request::Discover(Discover::Projects { instance_ref }) => {
            if instance_ref
                .as_ref()
                .is_some_and(|v| v != &instance.instance_id)
            {
                return Err("invalid_instance");
            }
            let corpus = registered_corpus(identity, policy, instance)?;
            let observed = observe(&corpus, native)?;
            let mut paths = Vec::new();
            for path in observed.values().filter_map(project) {
                if let Some(path) = registration::canonical_nested_workspace_path(path)
                    && !paths.contains(&path)
                {
                    paths.push(path);
                }
            }
            paths.sort();
            if paths.is_empty() {
                return Ok(
                    json!({"projects":[],"complete":false,"scope":"authorized_registered_sessions",
                    "limitations":["No native project observed for the authorized registered corpus."]}),
                );
            }
            let inventory = native("listProjects", json!({})).ok();
            let projects = observed_projects(&paths, inventory.as_ref());
            Ok(
                json!({"projects":projects,"complete":false,"scope":"authorized_registered_sessions",
                "limitations":["Only projects observed in authorized registered sessions are exposed; inventory is not globally exhaustive."]}),
            )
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

fn authorize(
    identity: &ConnectionIdentity,
    policy: &OwnerPolicy,
    instance: &InstanceRef,
    session: &SessionRef,
) -> ReadResult<SessionAddress> {
    let grant = session_read_grant(identity, policy, instance, session)?;
    let authority = ScopedAuthority::new(
        policy.db.clone(),
        policy.gate.clone(),
        policy.generation.clone(),
    )
    .map_err(|_| "scope_unavailable")?;
    authority
        .resolve_session_read(identity, &[grant], session, instance)
        .map(|(address, _)| address)
        .map_err(|err| match err {
            herder::application::scoped_stop::GateError::Busy => "scope_busy",
            _ => "scope_unavailable",
        })
}

pub(super) fn export_lineage(
    identity: &ConnectionIdentity,
    policy: &OwnerPolicy,
    session: &SessionRef,
) -> ReadResult<Value> {
    let db = read_store(policy)?;
    let source = policy
        .membership_source(&db, session)
        .map_err(|_| "scope_unavailable")?
        .ok_or("unauthorized")?;
    let parent: Option<String> = db
        .query_row(
            "SELECT parent_ref FROM lineage WHERE session_ref=?1",
            [&session.0],
            |r| r.get(0),
        )
        .map_err(|_| "scope_unavailable")?;
    let root = source == "verified_fresh_root_receipt";
    let parent = parent
        .filter(|p| authorize(identity, policy, &policy.instance, &SessionRef(p.clone())).is_ok());
    Ok(
        json!({"session_ref":session.0,"parent_verified":root||parent.is_some(),"parent_ref":parent,"source":source}),
    )
}

fn decode_reference(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    let mut result = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
            result.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            result.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(result).ok()
}

fn native_reference(
    supplied: &str,
    policy: &OwnerPolicy,
    instance: &InstanceRef,
) -> Option<String> {
    let mut required_harness = None;
    use super::owner_enroll::profiles;
    let value = if supplied.starts_with(profiles::THREAD_LINK) {
        let url = reqwest::Url::parse(supplied).ok()?;
        if url.host_str()? != "threads" {
            return None;
        }
        for (key, host) in url.query_pairs() {
            if key == "hostId"
                && !super::owner_multi::canonical_host_id(&host)
                    .eq_ignore_ascii_case(super::owner_multi::canonical_host_id(&instance.node.0))
            {
                return None;
            }
        }
        required_harness = Some(profiles::THREAD_OWNER);
        decode_reference(url.path().strip_prefix('/')?)?
    } else if supplied.starts_with("https://") || supplied.starts_with("http://") {
        let url = reqwest::Url::parse(supplied).ok()?;
        if url.host_str()? != "agent.bezrabotnyi.com" {
            return None;
        }
        decode_reference(
            url.fragment()?
                .strip_prefix("/session/")?
                .split('?')
                .next()?,
        )?
    } else if !supplied.contains(':') && !supplied.to_ascii_lowercase().contains("%3a") {
        supplied.to_owned()
    } else {
        decode_reference(supplied)?
    };
    let (harness, id) = match value.split_once(':') {
        Some((harness, id)) if profiles::profile(harness).reference => {
            (Some(harness), id.strip_prefix(':').unwrap_or(id))
        }
        _ => (None, value.as_str()),
    };
    if harness
        .or(required_harness)
        .is_some_and(|h| h != policy.harness)
        || required_harness.zip(harness).is_some_and(|(a, b)| a != b)
        || id.is_empty()
        || id.len() > 4096
        || id.chars().any(char::is_control)
    {
        return None;
    }
    Some(id.to_owned())
}

/// Resolve either the durable Herder reference or the exact native session ID
/// that is already bound to it. Native IDs are never adopted from adapter
/// discovery: the lookup is restricted to this owner principal, instance and
/// authority generation, then the normal session grant is applied to the
/// resulting durable reference.
pub(super) fn authorize_reference(
    identity: &ConnectionIdentity,
    policy: &OwnerPolicy,
    instance: &InstanceRef,
    supplied: &str,
) -> ReadResult<(SessionRef, SessionAddress, bool)> {
    let direct = SessionRef(supplied.to_owned());
    let direct_error = match authorize(identity, policy, instance, &direct) {
        Ok(address) => return Ok((direct, address, false)),
        Err(error) => error,
    };
    let supplied = native_reference(supplied, policy, instance).ok_or(direct_error)?;
    // Only consult the exact principal-scoped binding, including for opaque Codex thread IDs.
    if supplied.is_empty() || supplied.len() > 4096 || supplied.chars().any(char::is_control) {
        return Err(direct_error);
    }
    let db = match read_store(policy) {
        Ok(db) => db,
        Err(_) => return Err(direct_error),
    };
    let mut statement = db
        .prepare(
            "SELECT b.session_ref FROM session_bindings b JOIN lineage l ON l.session_ref=b.session_ref JOIN humanstop_sessions h ON h.session_ref=b.session_ref WHERE b.native_session_id=?1 AND b.node_ref=?2 AND b.instance_id=?3 AND l.creator_ref=?4 AND h.authority_generation=?5 ORDER BY b.session_ref LIMIT 2",
        )
        .map_err(|_| direct_error)?;
    let matches = statement
        .query_map(
            params![
                supplied,
                instance.node.0,
                instance.instance_id,
                policy.principal.0,
                policy.generation,
            ],
            |row| row.get::<_, String>(0),
        )
        .map_err(|_| direct_error)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|_| direct_error)?;
    if matches.len() != 1 {
        return Err(if matches.len() > 1 {
            "ambiguous_native_identity"
        } else {
            // Preserve the canonical session_ref error for foreign or unknown
            // references; the native-ID fallback must not turn unauthorized
            // input into a different disclosure.
            direct_error
        });
    }
    let session = SessionRef(matches.into_iter().next().expect("one native match"));
    let address = authorize(identity, policy, instance, &session)?;
    if address.native_session_id != supplied {
        return Err("scope_unavailable");
    }
    Ok((session, address, true))
}

fn session_read_grant(
    identity: &ConnectionIdentity,
    policy: &OwnerPolicy,
    instance: &InstanceRef,
    session: &SessionRef,
) -> ReadResult<Grant> {
    let Caller::Principal(principal) = identity.caller() else {
        return Err("unauthorized");
    };
    let grant = policy
        .session_read_grant(&principal.id, instance, session)
        .map_err(|_| "policy_unavailable")?
        .ok_or("unauthorized")?;
    if grant.principal != principal.id
        || grant.action != Action::Read
        || grant.resource != PrivateResource::Session(session.clone())
    {
        return Err("unauthorized");
    }
    Ok(grant)
}

/// Open a read snapshot only from the pinned, private authoritative store.
/// Its SQL rows are candidates, not grants; every returned binding is resolved
/// again by the existing policy and scoped authority before any native fetch.
pub(super) fn read_store(policy: &OwnerPolicy) -> ReadResult<Connection> {
    let dm = std::fs::symlink_metadata(&policy.db).map_err(|_| "scope_unavailable")?;
    let gm = std::fs::symlink_metadata(&policy.gate).map_err(|_| "scope_unavailable")?;
    if !dm.is_file()
        || !gm.is_file()
        || dm.nlink() != 1
        || gm.nlink() != 1
        || dm.uid() != gm.uid()
        || dm.mode() & 0o077 != 0
        || gm.mode() & 0o077 != 0
        || !policy.db.is_absolute()
        || !policy.gate.is_absolute()
        || policy.db.parent() != policy.gate.parent()
    {
        return Err("scope_unavailable");
    }
    let db = Connection::open_with_flags(&policy.db, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|_| "scope_unavailable")?;
    db.execute_batch("BEGIN").map_err(|_| "scope_unavailable")?;
    Writer::validate_scoped_schema(&db).map_err(|_| "scope_unavailable")?;
    let bound: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM humanstop_authority WHERE singleton=1 AND generation=?1 AND gate_device=?2 AND gate_inode=?3 AND database_device=?4 AND database_inode=?5)",
        params![policy.generation, gm.dev() as i64, gm.ino() as i64, dm.dev() as i64, dm.ino() as i64], |r|r.get(0))
        .map_err(|_| "scope_unavailable")?;
    let dn = std::fs::symlink_metadata(&policy.db).map_err(|_| "scope_unavailable")?;
    let gn = std::fs::symlink_metadata(&policy.gate).map_err(|_| "scope_unavailable")?;
    if !bound
        || dn.dev() != dm.dev()
        || dn.ino() != dm.ino()
        || gn.dev() != gm.dev()
        || gn.ino() != gm.ino()
    {
        return Err("scope_unavailable");
    }
    Ok(db)
}

pub(super) struct Corpus {
    pub(super) sessions: Vec<(SessionRef, SessionAddress)>,
    truncated: bool,
}
fn paginate_listing(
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
    let catalog::Sessions::List { cursor: bound, panel_snapshot, .. } = &mut scope else { return Err("unsupported_cursor"); };
    // Panel consumes one bounded, authorized snapshot; only MCP needs a cursor.
    if *panel_snapshot && cursor.is_none() { return Ok(value); }
    *bound = None;
    let snapshot = URL_SAFE_NO_PAD.encode(Sha256::digest(
        json!([principal.id.0, caller_session, instance, scope, &value])
            .to_string()
            .as_bytes(),
    ));
    let rows = value["sessions"]
        .as_array()
        .ok_or("invalid_source_response")?;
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
    let page = rows[offset..end].to_vec();
    value["sessions"] = json!(page);
    if next.is_some() {
        value["complete"] = json!(false);
    }
    value["next_cursor"] = json!(next);
    Ok(value)
}
/// The native Codex list answers every registered row: a thread read costs a
/// few milliseconds, so its bound is the registry, not a fixed page.
const CODEX_CORPUS_LIMIT: usize = 2048;
pub(super) fn registered_corpus(
    identity: &ConnectionIdentity,
    policy: &OwnerPolicy,
    instance: &InstanceRef,
) -> ReadResult<Corpus> {
    registered_corpus_with_limit(identity, policy, instance, CORPUS_LIMIT, None)
}
fn registered_corpus_with_limit(
    identity: &ConnectionIdentity,
    policy: &OwnerPolicy,
    instance: &InstanceRef,
    limit: usize,
    mine: Option<&DeliveryPeer>,
) -> ReadResult<Corpus> {
    let db = read_store(policy)?;
    let grants = policy.list_grants(&db, identity, instance)?;
    let authority = ScopedAuthority::new(policy.db.clone(), policy.gate.clone(), policy.generation.clone()).map_err(|_| "scope_unavailable")?;
    let reader = authority.list_read().map_err(|_| "scope_unavailable")?;
    let mut stmt = db.prepare("SELECT b.session_ref,b.native_session_id FROM session_bindings b JOIN lineage l ON l.session_ref=b.session_ref JOIN humanstop_sessions h ON h.session_ref=b.session_ref WHERE l.creator_ref=?1 AND b.node_ref=?2 AND b.instance_id=?3 AND h.authority_generation=?4 ORDER BY b.session_ref LIMIT ?5")
        .map_err(|_| "scope_unavailable")?;
    let candidates = stmt
        .query_map(
            params![
                policy.principal.0,
                instance.node.0,
                instance.instance_id,
                policy.generation,
                (limit + 1) as i64
            ],
            |r| Ok((SessionRef(r.get(0)?), r.get::<_, String>(1)?)),
        )
        .map_err(|_| "scope_unavailable")?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|_| "scope_unavailable")?;
    let truncated = candidates.len() > limit;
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
    for (session, native) in candidates.into_iter().take(limit) {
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
fn registered_listing(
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
    observation: impl FnOnce(&Corpus) -> ReadResult<BTreeMap<String, Value>>,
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
    let mine = caller_session.filter(|_| scope.unwrap_or("mine") == "mine");
    let corpus = registered_corpus_with_limit(identity, policy, instance, limit, mine)?;
    let observed = observation(&corpus)?;
    // `parent` is the sender's native session ID: the recorded attribution
    // creator, or the native thread parent of a spawned worker.
    let corpus = match parent {
        Some(parent) => Corpus {
            sessions: attribution_rows(policy, &corpus, &observed)?
                .into_iter()
                .filter(|row| {
                    row.record
                        .created_by_session
                        .as_ref()
                        .is_some_and(|p| p.native_session_id == parent)
                        || row
                            .record
                            .parent_session
                            .as_ref()
                            .is_some_and(|p| p.native_session_id == parent)
                })
                .filter_map(|row| {
                    corpus
                        .sessions
                        .iter()
                        .find(|(reference, _)| reference.0 == row.session_ref)
                        .cloned()
                })
                .collect(),
            truncated: corpus.truncated,
        },
        None => corpus,
    };
    let selected = scope_select(caller_session, scope, policy, &corpus, &observed)?;
    let corpus = Corpus {
        sessions: selected,
        truncated: corpus.truncated,
    };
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
}

fn scope_select(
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

fn attribution_rows(
    policy: &OwnerPolicy,
    corpus: &Corpus,
    observed: &BTreeMap<String, Value>,
) -> ReadResult<Vec<OwnedAttribution>> {
    let db = read_store(policy)?;
    let mut stmt = db
        .prepare("SELECT value_json FROM settings WHERE scope=?1 AND setting_key='created_by'")
        .map_err(|_| "scope_unavailable")?;
    let mut rows = Vec::with_capacity(corpus.sessions.len());
    for (session, _address) in &corpus.sessions {
        let scope = serde_json::json!(["attribution", session.0]).to_string();
        let raw: Option<String> = stmt
            .query_row(params![scope], |row| row.get(0))
            .optional()
            .map_err(|_| "scope_unavailable")?;
        let record = match raw.as_deref() {
            Some(raw) => Some(
                serde_json::from_str::<AttributionRecord>(raw)
                    .map_err(|_| "invalid_attribution_store")?,
            ),
            None => None,
        };
        let target = DeliveryPeer {
            host_id: policy.instance.node.0.clone(),
            harness: policy.harness.clone(),
            native_session_id: _address.native_session_id.clone(),
        };
        let mut record = record.unwrap_or_default();
        if let Some(parent) = observed
            .get(&target.native_session_id)
            .and_then(|m| m["parentThreadId"].as_str())
        {
            record.parent_session = Some(DeliveryPeer {
                native_session_id: parent.into(),
                ..target.clone()
            });
        }
        rows.push(OwnedAttribution {
            session_ref: session.0.clone(),
            target,
            record,
        });
    }
    Ok(rows)
}

fn project_registered_listing(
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
    let reader = authority.list_read().map_err(|_| "scope_unavailable")?;
    let db = read_store(policy)?;
    let grants = policy.list_grants(&db, identity, instance)?;
    let mut sessions = Vec::with_capacity(corpus.sessions.len());
    for (reference, address) in &corpus.sessions {
        let metadata = observed.get(&address.native_session_id);
        let workspace =
            registration::read_workspace(&db, reference).map_err(|_| "scope_unavailable")?;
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
        let mut row = json!({"id":address.native_session_id,
            "title":native.get("name").or_else(||native.get("title")),
            "status":native["status"].as_str().unwrap_or("unknown"), "model":native["model"],
            "lastActivity":native.get("lastActivityAt").or_else(||native.get("updated_at_ms")).or_else(||native.get("lastActivity")),
            "cwd":native.get("cwd"),
            "parent":native.get("parentThreadId"),
            "lastAssistant":snippet, "session_ref":reference.0});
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

pub(super) async fn native_opencode_registered_list(
    identity: &ConnectionIdentity,
    launcher_session: Option<&DeliveryPeer>,
    request: &catalog::Request,
    policy: &OwnerPolicy,
    reader: OpenCodeSessionReader,
) -> Option<CallToolResult> {
    let catalog::Request::Sessions(catalog::Sessions::List {
        project_ref,
        node_ref,
        instance_ref,
        cursor,
        scope,
        archived: _,
        parent: _,
        ..
    }) = request
    else {
        return None;
    };
    let caller_session = identity.caller_session().or(launcher_session);
    let instance = &policy.instance;
    let result = async {
        if !matches!(identity.caller(), Caller::Principal(p) if p.id == policy.principal) {
            return Err("unauthorized");
        }
        if node_ref.as_ref().is_some_and(|value| value != &instance.node.0)
            || instance_ref.as_ref().is_some_and(|value| value != &instance.instance_id)
        {
            return Err("invalid_instance");
        }
        let corpus = registered_corpus(identity, policy, instance)?;
        let mut observed = BTreeMap::new();
        if !corpus.sessions.is_empty() {
            let page = reader.list_recent_sessions("herder-owner-registered-list", None, CORPUS_LIMIT as u32)
                .await.map_err(|e| if e.0 == "session_list_transport" { "session_list_transport" } else { "source_unavailable" })?;
            for session in page.sessions {
                let id = session.address.native_session_id;
                if !corpus.sessions.iter().any(|(_, address)| address.native_session_id == id) {
                    continue;
                }
                let status = match session.time.is_busy() {
                    Some(true) => "running",
                    Some(false) => "idle",
                    None => "unknown",
                };
                let mut row = json!({
                    "id":id, "harness":policy.harness, "cwd":session.directory, "status":status,
                    "hostId":instance.node.0, "parentThreadId":session.parent_session_id, "needsPermission":session.needs_permission.unwrap_or(false)
                });
                if session.time.updated.is_finite() && session.time.updated >= 0.0
                    && let Some(updated) = chrono::DateTime::from_timestamp_millis(session.time.updated as i64) {
                        row["lastActivity"] = json!(updated.to_rfc3339_opts(chrono::SecondsFormat::Millis, true));
                    }
                if let Some(model) = session.model {
                    row["model"] = json!(model);
                }
                if observed.insert(id, row).is_some() {
                    return Err("ambiguous_native_identity");
                }
            }
        }
        let corpus = Corpus {sessions: scope_select(caller_session, scope.as_deref(), policy, &corpus, &observed)?, truncated: corpus.truncated};
        let value = project_registered_listing(identity, caller_session, policy, instance, project_ref.as_deref(), scope.is_some() || caller_session.is_some(), corpus, observed)?;
        paginate_listing(value, identity, caller_session, instance, request, cursor.as_deref())
    }.await;
    Some(match result {
        Ok(value) => CallToolResult::structured(value),
        Err(code) => error(code),
    })
}

pub(super) fn codex_registered_list(
    identity: &ConnectionIdentity,
    caller_session: Option<&DeliveryPeer>,
    request: &catalog::Request,
    policy: &OwnerPolicy,
    reader: &std::sync::Mutex<herder::adapters::codex::read::CodexReader>,
) -> Option<CallToolResult> {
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
        CODEX_CORPUS_LIMIT,
        |corpus| {
            let mut rows = BTreeMap::new();
            // One thread read costs a few milliseconds. The budget grows with
            // the registry and stays bounded for a busy controller.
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
                    Err(_) => return Ok(rows),
                }
            };
            if reader.connection_unavailable() {
                // A proxy that died once must not stay dead for every later list.
                let _ = reader.reopen();
            }
            for (_, addr) in &corpus.sessions {
                if let Some((mut row, path)) =
                    reader.registered_thread_metadata(&addr.native_session_id, deadline)
                {
                    if let Some(bytes) = path.and_then(|path| {
                        super::transcript_archive::rollout_tail(
                            reader.profile_home(),
                            &path,
                            &addr.native_session_id,
                        )
                        .ok()
                    }) {
                        let obs = super::transcript_digest::observation(
                            &bytes,
                            &row,
                            row["runtime_status"].as_str().unwrap_or("unknown"),
                        );
                        // A 128 KiB tail cannot prove a turn is still open, so a
                        // live runtime state (running/idle/failed) always wins.
                        let live = row["runtime_status"].as_str().is_some_and(|s| {
                            matches!(s, "running" | "idle" | "failed" | "needs_input")
                        });
                        for key in [
                            "status",
                            "model",
                            "assistant",
                            "event",
                            "finishedAt",
                            "lastActivityAt",
                            "counts",
                        ] {
                            if key == "status" && live {
                                continue;
                            }
                            if !obs[key].is_null() {
                                row[key] = obs[key].clone();
                            }
                        }
                    }
                    rows.insert(addr.native_session_id.clone(), row);
                }
            }
            Ok(rows)
        },
    );
    Some(match result {
        Ok(mut value) => {
            let home = reader
                .try_lock()
                .ok()
                .map(|reader| reader.profile_home().to_owned());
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

fn observe(
    corpus: &Corpus,
    native: &impl Fn(&str, Value) -> Result<Value, ReadError>,
) -> ReadResult<BTreeMap<String, Value>> {
    if corpus.sessions.is_empty() {
        return Ok(BTreeMap::new());
    }
    let response = native("listSessions", json!({"options":{"limit":CORPUS_LIMIT}}))
        .map_err(|_| "source_unavailable")?;
    let rows = response.as_array().ok_or("invalid_source_response")?;
    let mut observed = BTreeMap::new();
    for row in rows {
        let Some(id) = row.get("id").and_then(Value::as_str) else {
            continue;
        };
        if !corpus
            .sessions
            .iter()
            .any(|(_, a)| a.native_session_id == id)
        {
            continue;
        }
        if observed.insert(id.to_owned(), row.clone()).is_some() {
            return Err("ambiguous_native_identity");
        }
    }
    Ok(observed)
}

fn project(metadata: &Value) -> Option<&str> {
    metadata
        .get("cwd")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
}

/// Project visibility follows the working-path hierarchy, not a synthetic
/// session lineage: two independent sessions in /repo and /repo/sub are
/// related, while /repo-other is not. Exact non-path project identifiers
/// retain their old equality semantics.
fn session_matches_project(
    metadata: Option<&Value>,
    workspace: Option<&catalog::SessionWorkspace>,
    requested: &str,
) -> bool {
    registration::nested_project_matches(requested, workspace, metadata.and_then(project))
}

fn observed_projects(paths: &[String], inventory: Option<&Value>) -> Vec<Value> {
    paths.iter().map(|path| {
        // Preserve only an exact native project match. The authorized session's
        // observed cwd remains useful when the adapter has no project inventory.
        let native = inventory.and_then(Value::as_array).and_then(|rows| rows.iter().find(|row|
            ["cwd", "path", "worktree"].iter().any(|key| row.get(*key).and_then(Value::as_str)==Some(path))));
        json!({"project_ref":path,"source":if native.is_some(){"native_project_inventory"}else{"authorized_native_session"},"native":native})
    }).collect()
}

struct SearchSnapshot {
    id: String,
    content: String,
    opaque_content: String,
    truncated: bool,
}

/// An opaque legacy document can retain a prefix even when its first native
/// record exceeds the normalized budget. Never decode this prefix as full rows.
fn bounded_opaque_text(text: &str, limit: usize) -> ReadResult<String> {
    let mut content = match serde_json::from_str::<Value>(text) {
        Ok(value) => serde_json::to_string(&value).map_err(|_| "invalid_source_response")?,
        Err(_) => text.to_owned(),
    };
    let mut boundary = limit.min(content.len());
    while !content.is_char_boundary(boundary) {
        boundary -= 1;
    }
    content.truncate(boundary);
    Ok(content)
}

/// Match native page containers without projecting or inventing message metadata.
fn search_records(value: &Value) -> Vec<&Value> {
    match value.as_array()
        .or_else(|| value.get("messages").and_then(Value::as_array))
        .or_else(|| value.get("data").and_then(Value::as_array))
    {
        Some(rows) => rows.iter().flat_map(search_records).collect(),
        None => vec![value],
    }
}

/// Bound an already observed native source; the limit is explicit for policy tests.
fn bounded_search_text(text: &str, limit: usize) -> ReadResult<(String, bool)> {
    let mut content = match serde_json::from_str::<Value>(text) {
        Ok(value) => serde_json::to_string(&value).map_err(|_| "invalid_source_response")?,
        Err(_) => text.to_owned(),
    };
    let truncated = content.len() > limit;
    if truncated {
        // Validate the entire bounded native reply before selecting a prefix.
        // Flatten complete page containers, then budget whole native records.
        // A byte cutoff inside the first JSON object cannot yield observations.
        if let Ok(documents) = serde_json::Deserializer::from_str(text)
            .into_iter::<Value>().collect::<Result<Vec<_>, _>>()
        {
            let mut bounded = String::new();
            for record in documents.iter().flat_map(search_records) {
                let record = serde_json::to_string(record).map_err(|_| "invalid_source_response")?;
                let separator = usize::from(!bounded.is_empty());
                if record.len().saturating_add(separator) > limit.saturating_sub(bounded.len()) {
                    break;
                }
                if separator != 0 { bounded.push('\n'); }
                bounded.push_str(&record);
            }
            return Ok((bounded, true));
        }
        // Plain text and known truncated JSONL retain their existing handling.
        // Malformed complete objects stay malformed and cannot replace rows.
        let mut boundary = limit;
        while !content.is_char_boundary(boundary) {
            boundary -= 1;
        }
        content.truncate(boundary);
    }
    Ok((content, truncated))
}

/// Decode only adapter-owned bytes. A binary transcript remains exportable but
/// is not indexed as replacement characters or an invented normalized format.
fn search_snapshot(raw: &Value) -> ReadResult<SearchSnapshot> {
    validate_raw(raw)?;
    let bytes = STANDARD
        .decode(raw["bytes_base64"].as_str().unwrap())
        .map_err(|_| "invalid_source_response")?;
    let text = std::str::from_utf8(&bytes).map_err(|_| "non_utf8_search_source")?;
    // Canonical serialization makes escaped JSON text searchable without
    // requiring a new per-harness transcript decoder. JSONL/plain text stays raw.
    let (content, over_limit) = bounded_search_text(text, SEARCH_TEXT_LIMIT)?;
    let opaque_content = bounded_opaque_text(text, SEARCH_TEXT_LIMIT)?;
    let truncated = raw["complete"] != true || over_limit;
    let digest: String = Sha256::digest(&bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    // v4 uses the token, rather than stored content, to recognize repeats.
    // A changed opaque representation must invalidate its old empty snapshot.
    let id = if opaque_content == content {
        format!("ahap-raw-sha256:{digest}")
    } else {
        format!("ahap-opaque-v1-sha256:{digest}")
    };
    Ok(SearchSnapshot {
        id,
        content,
        opaque_content,
        truncated,
    })
}

fn ingest(
    identity: &ConnectionIdentity,
    policy: &OwnerPolicy,
    instance: &InstanceRef,
    session: &SessionRef,
    raw: &Value,
    expected: Option<&herder::search::messages::ObservationRevision>,
) -> ReadResult<bool> {
    let snapshot = search_snapshot(raw)?;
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

fn validate_raw(raw: &Value) -> ReadResult<()> {
    if raw.is_null() {
        return Err("source_unavailable");
    }
    let encoded = raw
        .get("bytes_base64")
        .and_then(Value::as_str)
        .ok_or("invalid_source_response")?;
    if !valid_base64(encoded)
        || !raw.get("complete").is_some_and(Value::is_boolean)
        || !raw.get("source").is_some_and(|s| {
            ["kind", "location", "format"]
                .iter()
                .all(|k| s.get(*k).is_some_and(Value::is_string))
        })
        || !matches!(
            raw.get("timestampCoverage").and_then(Value::as_str),
            Some("native" | "partial" | "none")
        )
        || raw
            .get("limitations")
            .is_some_and(|v| !v.as_array().is_some_and(|a| a.iter().all(Value::is_string)))
    {
        return Err("invalid_source_response");
    }
    Ok(())
}

fn valid_base64(s: &str) -> bool {
    if !s.len().is_multiple_of(4) {
        return false;
    }
    let bytes = s.as_bytes();
    let padding = bytes.iter().rev().take_while(|b| **b == b'=').count();
    if padding > 2 {
        return false;
    }
    let body = &bytes[..bytes.len() - padding];
    if !body
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || *b == b'+' || *b == b'/')
    {
        return false;
    }
    let value = |b: u8| match b {
        b'A'..=b'Z' => b - b'A',
        b'a'..=b'z' => b - b'a' + 26,
        b'0'..=b'9' => b - b'0' + 52,
        b'+' => 62,
        _ => 63,
    };
    match padding {
        2 => body.last().is_some_and(|b| value(*b) & 15 == 0),
        1 => body.last().is_some_and(|b| value(*b) & 3 == 0),
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use herder::{
        application::{
            scoped_stop::{BoundedFreshRootCreate, ScopeGenerationIssuer},
            target::{CreateRequest, CreateResult, RegistryUnavailable, SessionRefIssuer},
            target_gate::acquire_pinned,
        },
        auth::identity::{
            Action, Grant, PrincipalId, PrivateResource, VerifiedPrincipal, VerifiedSelfBinding,
        },
        domain::{adapter::SubmitError, address::NodeRef},
    };
    use rusqlite::functions::FunctionFlags;
    use std::{
        cell::Cell,
        fs,
        os::unix::fs::{OpenOptionsExt, PermissionsExt},
        path::PathBuf,
    };

    struct Fixture {
        _temporary: tempfile::TempDir,
        root: PathBuf,
        policy: OwnerPolicy,
    }
    fn identity(name: &str) -> ConnectionIdentity {
        ConnectionIdentity::new(
            Caller::Principal(VerifiedPrincipal {
                id: PrincipalId(name.into()),
            }),
            None,
        )
    }
    struct Creator(SessionAddress);
    impl BoundedFreshRootCreate for Creator {
        fn instance(&self) -> &InstanceRef {
            &self.0.instance
        }
        fn create_root_bounded(&self, _: &str, _: &str) -> Result<SessionAddress, SubmitError> {
            Ok(self.0.clone())
        }
    }
    struct Issuer(String);
    impl SessionRefIssuer for Issuer {
        fn issue(&self) -> Result<SessionRef, RegistryUnavailable> {
            Ok(SessionRef(self.0.clone()))
        }
    }
    impl ScopeGenerationIssuer for Issuer {
        fn issue(&self) -> Result<String, ()> {
            Ok(format!("scope-{}", self.0))
        }
    }
    impl Fixture {
        fn new() -> Self {
            let temporary = tempfile::tempdir().unwrap();
            let root = temporary.path().to_path_buf();
            fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
            let db = root.join("state.db");
            let gate = root.join("gate");
            drop(Writer::create_file(&db).unwrap());
            let c = Connection::open(&db).unwrap();
            c.create_scalar_function(
                "herder_writer_version",
                0,
                FunctionFlags::SQLITE_UTF8,
                |_| Ok(1),
            )
            .unwrap();
            c.execute_batch(include_str!("../../store/migration_v1_v2.sql"))
                .unwrap();
            c.execute_batch(include_str!("../../store/migration_v2_v3.sql"))
                .unwrap();
            drop(c);
            let file = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&gate)
                .unwrap();
            let m = file.metadata().unwrap();
            let guard = acquire_pinned(&gate, m.dev(), m.ino()).unwrap();
            assert!(
                Writer::open_file(&db)
                    .unwrap()
                    .initialize_fresh_stop_authority(&guard, "generation", "now")
                    .unwrap()
            );
            drop(guard);
            Self {
                _temporary: temporary,
                root,
                policy: OwnerPolicy {
                    existing_sessions: Vec::new(),
                    principal: PrincipalId("alice".into()),
                    harness: "opencode".into(),
                    instance: InstanceRef {
                        node: NodeRef("node".into()),
                        instance_id: "instance".into(),
                    },
                    generation: "generation".into(),
                    db,
                    gate,
                },
            }
        }
        fn create(
            &self,
            principal: &str,
            reference: &str,
            instance: &InstanceRef,
            native: &str,
        ) -> SessionAddress {
            let address = SessionAddress {
                instance: instance.clone(),
                native_session_id: native.into(),
            };
            let authority = ScopedAuthority::new(
                self.policy.db.clone(),
                self.policy.gate.clone(),
                self.policy.generation.clone(),
            )
            .unwrap();
            let grants = [Grant {
                principal: PrincipalId(principal.into()),
                action: Action::Write,
                resource: PrivateResource::Resource(format!(
                    "instance:{}",
                    serde_json::to_string(instance).unwrap()
                )),
            }];
            let issuer = Issuer(reference.into());
            assert_eq!(
                authority
                    .create_fresh_root(
                        &identity(principal),
                        &grants,
                        &Creator(address.clone()),
                        &issuer,
                        &issuer,
                        CreateRequest {
                            intent_id: reference,
                            task_id: reference,
                            request_key: reference,
                            specification: "isolated fixture",
                            now: "now",
                            retain_until: "later"
                        }
                    )
                    .unwrap(),
                CreateResult::Created(SessionRef(reference.into()))
            );
            address
        }
        fn own(&self) -> SessionAddress {
            self.create("alice", "owned", &self.policy.instance, "native-owned")
        }
        fn invoke(
            &self,
            request: catalog::Request,
            native: impl Fn(&str, Value) -> Result<Value, ReadError>,
        ) -> CallToolResult {
            handle(
                &identity("alice"),
                None,
                &request,
                &self.policy,
                &self.policy.instance,
                &self.root,
                &native,
            )
            .unwrap()
        }
        fn index_v5(&self) -> ScopedAuthority {
            self.index(&[]);
            let authority = ScopedAuthority::new(
                self.policy.db.clone(), self.policy.gate.clone(), self.policy.generation.clone(),
            ).unwrap();
            {
                let (gate, writer) = authority.lock_bounded(std::time::Duration::ZERO).unwrap();
                writer.migrate_search_v5(&gate).unwrap();
            }
            authority
        }
        fn index(&self, documents: &[(SessionAddress, &str)]) {
            let m = fs::metadata(&self.policy.gate).unwrap();
            let guard = acquire_pinned(&self.policy.gate, m.dev(), m.ino()).unwrap();
            Writer::open_file(&self.policy.db)
                .unwrap()
                .migrate_search_v4(&guard)
                .unwrap();
            drop(guard);
            let mut db = Connection::open(&self.policy.db).unwrap();
            db.create_scalar_function(
                "herder_writer_version",
                0,
                FunctionFlags::SQLITE_UTF8,
                |_| Ok(4),
            )
            .unwrap();
            for (address, content) in documents {
                index::update_session(&mut db, address, "snapshot", content, false).unwrap();
            }
        }
    }
    fn payload(result: CallToolResult) -> Value {
        result.structured_content.unwrap()
    }
    fn export(session: &str, format: catalog::ExportFormat) -> catalog::Request {
        catalog::Request::Export(catalog::Export::Export {
            session_ref: session.into(),
            options: catalog::ExportOptions {
                inline: true,
                ..Default::default()
            },
            format,
        })
    }
    fn sessions() -> catalog::Request {
        catalog::Request::Sessions(catalog::Sessions::List {
            project_ref: None,
            node_ref: None,
            instance_ref: None,
            cursor: None,
            scope: None,
            archived: None,
            parent: None,
            limit: None,
            status: None, panel_snapshot: false,
        })
    }
    fn raw() -> Value {
        json!({"bytes_base64":"/wAB","complete":false,
        "source":{"kind":"native-file","location":"opaque/native-source","format":"jsonl"},
        "timestampCoverage":"partial","limitations":["Native source only covers observed events."]})
    }
    fn raw_text(text: &str, complete: bool) -> Value {
        let mut value = raw();
        value["bytes_base64"] = json!(STANDARD.encode(text.as_bytes()));
        value["complete"] = json!(complete);
        value
    }


    #[test]
    fn literal_fallback_does_not_change_query_limit_semantics() {
        for (is_rag, error_name, retry, code) in [
            (false, "search_query_limit_exceeded", false, "search_query_limit_exceeded"),
            (true, "search_query_limit_exceeded", false, "search_query_limit_exceeded"),
            (false, "fts_syntax", true, "search_unavailable_or_invalid_query"),
            (true, "fts_syntax", false, "search_unavailable_or_invalid_query"),
            (false, "search_query_limit_exceeded_other", true, "search_unavailable_or_invalid_query"),
        ] {
            let policy = search_failure_policy(is_rag, &rusqlite::Error::InvalidParameterName(error_name.into()));
            assert_eq!((policy.retry_literal, policy.code), (retry, code), "{error_name}, rag={is_rag}");
        }
    }

    #[test]
    fn opaque_prefix_budget_preserves_utf8_and_canonical_content() {
        for (text, budget, expected) in [
            ("", 0, ""),
            ("needle", 0, ""),
            ("needle", 6, "needle"),
            ("needle", 4, "need"),
            ("é界", 1, ""),
            ("é界", 2, "é"),
            ("é界", 4, "é"),
            ("é界", 5, "é界"),
            (r#"{ "text" : "needle" }"#, 100, r#"{"text":"needle"}"#),
            (r#"{ "text" : "needle" }"#, 10, r#"{"text":"n"#),
        ] {
            let prefix = bounded_opaque_text(text, budget).unwrap();
            assert_eq!(prefix, expected, "budget={budget}, text={text:?}");
            assert!(prefix.len() <= budget);
        }
    }

    #[test]
    fn only_a_revision_conflict_requests_callback_index_retry() {
        for (outcome, expected) in [
            (Ok(0), IndexEnrichment::Applied),
            (Ok(1), IndexEnrichment::Applied),
            (Err("stale_index_observation"), IndexEnrichment::RevisionConflict),
            (Err("stale_index_observation_other"), IndexEnrichment::Unavailable),
            (Err("scope_busy"), IndexEnrichment::Unavailable),
            (Err("unauthorized"), IndexEnrichment::Unavailable),
            (Err(""), IndexEnrichment::Unavailable),
        ] {
            assert_eq!(index_enrichment_outcome(outcome), expected, "{outcome:?}");
        }
    }

    #[test]
    fn callback_revision_conflict_then_fresh_observation_indexes_the_answer() {
        use herder::application::completion::{Admission, CompletionCore, outbox_for_child};
        use herder::domain::completion::ChildCompletion;

        let mut f = Fixture::new();
        f.policy.harness = "codex".into();
        let address = f.own();
        let authority = f.index_v5();
        let who = identity("alice");
        let session = SessionRef("owned".into());
        let grant = session_read_grant(&who, &f.policy, &f.policy.instance, &session).unwrap();
        let user = |text: &str| herder::search::messages::IndexedMessage {
            message_id: "turn:turn:user".into(),
            message_no: 0,
            role: "user".into(),
            text: text.into(),
            finished_at: None,
            timestamp_ms: None,
            is_final: false,
        };
        let write_user = |text: &str| {
            authority.observe_session_messages(
                &who,
                std::slice::from_ref(&grant),
                &session,
                &f.policy.instance,
                &[user(text)],
                true,
            )
        };
        write_user("initial user").unwrap();
        let before_native_read = observation_revision(&who, &f.policy, &session).unwrap();

        // A concurrent normal observation changes the compare token without
        // adding or confirming the completed assistant answer.
        write_user("latest user edit").unwrap();
        let after_user_edit = observation_revision(&who, &f.policy, &session).unwrap();
        assert_ne!(before_native_read, after_user_edit);
        let reads = Cell::new(0);
        let native_read = |user_text: &str, answer_text: &str| {
            reads.set(reads.get() + 1);
            json!({"turns":[{
                "id":"turn", "status":"completed", "completedAt":1700000000000_i64,
                "items":[
                    {"id":"user", "type":"userMessage",
                     "content":[{"type":"text", "text":user_text}]},
                    {"id":"answer", "type":"agentMessage", "phase":"final_answer",
                     "text":answer_text}
                ]
            }]})
        };
        let stale_thread = native_read("initial user", "stale callback body");
        assert_eq!(
            observe_codex_turns(&who, &f.policy, &session, &stale_thread, Some(&before_native_read)),
            IndexEnrichment::RevisionConflict,
        );
        let db = Connection::open(&f.policy.db).unwrap();
        let key = index::canonical_session_ref(&address).unwrap();
        let saved_user: String = db.query_row(
            "SELECT content FROM session_search_messages WHERE session_ref=?1 AND message_id='turn:turn:user'",
            [&key],
            |row| row.get(0),
        ).unwrap();
        let answers: i64 = db.query_row(
            "SELECT count(*) FROM session_search_messages WHERE session_ref=?1 AND role='assistant'",
            [&key],
            |row| row.get(0),
        ).unwrap();
        assert_eq!((saved_user.as_str(), answers), ("latest user edit", 0));
        assert_eq!(observation_revision(&who, &f.policy, &session).unwrap(), after_user_edit);
        let accept_terminal = |thread: &Value| {
            let mut turns = super::super::owner_callback_turns::terminal_turns(
                thread,
                &Default::default(),
            );
            assert_eq!(turns.len(), 1);
            let turn = turns.remove(0);
            let event = ChildCompletion {
                event_id: turn.turn_id,
                child: session.clone(),
                parent: Some(SessionRef("callback-parent:fixture".into())),
                confirmed: true,
                parent_stopped: false,
            };
            authority.callback_store(|writer| {
                CompletionCore::new(writer, || 0)
                    .accept_payload(&event, json!({"message":turn.last_assistant}))
            }).unwrap().unwrap()
        };
        assert_eq!(accept_terminal(&stale_thread), Admission::Accepted);

        // The retry captures again before a new read. Its different answer
        // proves this path does not reuse the rejected native snapshot.
        let fresh_revision = observation_revision(&who, &f.policy, &session).unwrap();
        let fresh_thread = native_read("latest user edit", "fresh callback needle");
        assert_eq!(
            observe_codex_turns(&who, &f.policy, &session, &fresh_thread, Some(&fresh_revision)),
            IndexEnrichment::Applied,
        );
        assert_eq!(reads.get(), 2);
        let saved_answer: (String, bool, Option<String>) = db.query_row(
            "SELECT content,is_final,finished_at FROM session_search_messages \
             WHERE session_ref=?1 AND message_id='turn:turn:answer'",
            [&key],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        ).unwrap();
        assert_eq!(saved_answer.0, "fresh callback needle");
        assert!(saved_answer.1);
        assert!(saved_answer.2.is_some());
        let last = payload(indexed_call(
            &who,
            &catalog::Request::Session(catalog::Session::LastAssistant {
                session_ref: session.0.clone(),
            }),
            &f.policy,
            &f.policy.instance,
        ).unwrap());
        assert_eq!(last["text"], "fresh callback needle");
        assert_eq!(accept_terminal(&fresh_thread), Admission::Duplicate);
        let outbox = outbox_for_child(&db, &session.0).unwrap();
        assert_eq!(outbox.len(), 1);
        assert_eq!(outbox[0]["attempts"], 0);
        assert_eq!(outbox[0]["state"], "queued");

        let events = |thread: &Value| {
            super::super::owner_callback_turns::terminal_turns(thread, &Default::default())
                .into_iter()
                .map(|event| (event.turn_id, event.enrolled_turn, event.status))
                .collect::<Vec<_>>()
        };
        assert_eq!(events(&stale_thread), [("turn".into(), "turn".into(), "completed".into())]);
        assert_eq!(events(&fresh_thread), events(&stale_thread));
    }

    #[test]
    fn oversized_native_record_keeps_opaque_prefix_without_normalized_rows() {
        for version in [4, 5] {
            let f = Fixture::new();
            let address = f.own();
            let authority = if version == 5 { Some(f.index_v5()) } else { f.index(&[]); None };
            let who = identity("alice");
            let session = SessionRef("owned".into());
            let source = json!({"id":"large","role":"user",
                "text":format!("needle {}", "界".repeat(SEARCH_TEXT_LIMIT / 3 + 10))}).to_string();
            assert!(source.len() > SEARCH_TEXT_LIMIT);
            if version == 4 {
                let digest: String = Sha256::digest(source.as_bytes()).iter()
                    .map(|byte| format!("{byte:02x}")).collect();
                let old_id = format!("ahap-raw-sha256:{digest}");
                let old = ScopedAuthority::new(f.policy.db.clone(), f.policy.gate.clone(),
                    f.policy.generation.clone()).unwrap();
                let grant = session_read_grant(&who, &f.policy, &f.policy.instance, &session).unwrap();
                old.index_transcript_snapshot(&who, &[grant], &session, &f.policy.instance,
                    &old_id, "", true).unwrap();
            }
            let expected = observation_revision(&who, &f.policy, &session).unwrap();
            assert!(ingest(&who, &f.policy, &f.policy.instance, &session,
                &raw_text(&source, true), Some(&expected)).unwrap());
            let db = Connection::open(&f.policy.db).unwrap();
            let key = index::canonical_session_ref(&address).unwrap();
            let matches: i64 = db.query_row(
                "SELECT count(*) FROM session_search_fts WHERE session_search_fts MATCH 'needle' AND session_ref=?1",
                [&key], |row| row.get(0),
            ).unwrap();
            assert_eq!(matches, 1, "v{version} must preserve the searchable opaque prefix");
            let content: String = db.query_row(
                "SELECT content FROM session_search_fts WHERE session_ref=?1", [&key], |row| row.get(0),
            ).unwrap();
            assert!(content.len() <= SEARCH_TEXT_LIMIT && content.contains("needle"));
            if let Some(authority) = authority {
                let normalized: i64 = db.query_row(
                    "SELECT count(*) FROM session_search_messages WHERE session_ref=?1 AND message_no>0",
                    [&key], |row| row.get(0),
                ).unwrap();
                assert_eq!(normalized, 0, "a cut record is never a normalized message");
                let grant = session_read_grant(&who, &f.policy, &f.policy.instance, &session).unwrap();
                authority.observe_transcript(&who, &[grant], &session, &f.policy.instance, b"[]", true).unwrap();
                let expected = observation_revision(&who, &f.policy, &session).unwrap();
                assert_eq!(ingest(&who, &f.policy, &f.policy.instance, &session,
                    &raw_text(&source, true), Some(&expected)), Err("normalized_index_preserved"));
            }
        }
    }

    #[test]
    fn search_budget_keeps_whole_native_records() {
        let rows = json!([
            {"id":"first","role":"user","text":"old"},
            {"id":"second","role":"user","text":"new needle"},
            {"id":"large","role":"user","text":"x".repeat(600)},
        ]);
        let first = rows[0].to_string();
        let second = rows[1].to_string();
        let budget = first.len() + second.len() + 1;
        for source in [
            rows.to_string(),
            json!({"messages":rows}).to_string(),
            json!({"data":rows,"cursor":{"next":null}}).to_string(),
            format!("{}\n{}", json!({"data":[rows[0].clone()]}), json!({"data":[rows[1].clone(),rows[2].clone()]})),
        ] {
            let (content, truncated) = bounded_search_text(&source, budget).unwrap();
            assert!(truncated);
            assert!(content.len() <= budget);
            let observed = herder::search::observation::transcript_observation_with_truncation(content.as_bytes(), true);
            assert!(observed.recognized, "{content}");
            assert_eq!(observed.messages.iter().map(|row| row.message.message_id.as_str()).collect::<Vec<_>>(), ["first", "second"]);
        }
        for (source, budget, expected, truncated) in [
            ("plain", 5, "plain", false),
            ("éé", 3, "é", true),
            ("abc", 0, "", true),
        ] {
            assert_eq!(bounded_search_text(source, budget).unwrap(), (expected.into(), truncated));
        }
        let malformed = format!("{{\"data\":[{},{}", rows[0], rows[2]);
        let (content, _) = bounded_search_text(&malformed, budget).unwrap();
        assert!(!herder::search::observation::transcript_observation_with_truncation(content.as_bytes(), true).recognized);
    }

    #[test]
    fn bounded_opencode_export_indexes_early_new_messages_without_replacing_saved_rows() {
        let f = Fixture::new();
        let address = f.own();
        let authority = f.index_v5();
        let who = identity("alice");
        let session = SessionRef("owned".into());
        let grant = session_read_grant(&who, &f.policy, &f.policy.instance, &session).unwrap();
        authority.observe_transcript(&who, std::slice::from_ref(&grant), &session, &f.policy.instance,
            br#"[{"id":"old","role":"user","text":"saved"}]"#, true).unwrap();
        let source = json!({"data":[
            {"id":"old","role":"user","text":"saved"},
            {"id":"new","role":"user","text":"earlyneedle"},
            {"id":"large","role":"user","text":"x".repeat(SEARCH_TEXT_LIMIT)},
        ],"cursor":{"next":null}}).to_string();
        let before = observation_revision(&who, &f.policy, &session).unwrap();
        assert!(ingest(&who, &f.policy, &f.policy.instance, &session, &raw_text(&source, true), Some(&before)).unwrap());
        let db = Connection::open(&f.policy.db).unwrap();
        let key = index::canonical_session_ref(&address).unwrap();
        let saved: Vec<(String, String)> = db.prepare(
            "SELECT message_id,content FROM session_search_messages WHERE session_ref=?1 AND message_no>0 ORDER BY message_no",
        ).unwrap().query_map([&key], |row| Ok((row.get(0)?, row.get(1)?))).unwrap().collect::<Result<_, _>>().unwrap();
        assert_eq!(saved, [("old".into(), "saved".into()), ("new".into(), "earlyneedle".into())]);
        let partial: bool = db.query_row("SELECT content_truncated FROM session_search_state WHERE session_ref=?1", [&key], |row| row.get(0)).unwrap();
        assert!(partial);
    }

    #[test]
    fn stale_callback_turn_preserves_confirmed_finality_and_native_events() {
        let mut f = Fixture::new();
        f.policy.harness = "codex".into();
        let address = f.own();
        let authority = f.index_v5();
        let who = identity("alice");
        let session = SessionRef("owned".into());
        let grant = session_read_grant(&who, &f.policy, &f.policy.instance, &session).unwrap();
        let before_native_read = observation_revision(&who, &f.policy, &session).unwrap();
        let completed = json!({"turns":[{"id":"turn","status":"completed","completedAt":1700000000000_i64,
            "items":[{"id":"answer","type":"agentMessage","phase":"final_answer","text":"confirmed"}]}]});
        authority.enrich_session_messages(&who, &[grant], &session, &f.policy.instance,
            &herder::search::observation::codex_turns(&completed)).unwrap();
        let stale = json!({"turns":[{"id":"turn","status":"inProgress",
            "items":[{"id":"answer","type":"agentMessage","phase":"final_answer","text":"confirmed"}]}]});
        observe_codex_turns(&who, &f.policy, &session, &stale, Some(&before_native_read));
        let db = Connection::open(&f.policy.db).unwrap();
        let key = index::canonical_session_ref(&address).unwrap();
        let saved: (bool, Option<String>) = db.query_row(
            "SELECT is_final,finished_at FROM session_search_messages WHERE session_ref=?1 AND message_id='turn:turn:answer'",
            [key], |row| Ok((row.get(0)?, row.get(1)?)),
        ).unwrap();
        assert!(saved.0);
        assert!(saved.1.is_some());
        let events = super::super::owner_callback_turns::terminal_turns(&completed, &Default::default());
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].status, "completed");
    }

    #[test]
    fn qoder_complete_observation_removes_rows_missing_from_the_new_file() {
        use herder::application::scoped_stop::registration::{BoundedSessionProbe, RegistrationRequest};
        use herder::domain::adapter::{SessionActivity, SessionSnapshot};
        struct QoderProbe(InstanceRef);
        impl BoundedSessionProbe for QoderProbe {
            fn instance(&self) -> &InstanceRef { &self.0 }
            fn harness(&self) -> &str { "qoder" }
            fn probe_session(&self, native: &str) -> Result<SessionSnapshot, ()> {
                Ok(SessionSnapshot {
                    address: SessionAddress { instance: self.0.clone(), native_session_id: native.into() },
                    human_stop: false, activity: SessionActivity::Idle, capabilities: vec![],
                })
            }
        }
        let mut f = Fixture::new();
        f.policy.harness = "qoder".into();
        let authority = f.index_v5();
        let who = identity("alice");
        // Qoder membership requires its native-registration provenance. A
        // generic fresh-create receipt is intentionally not an owner grant.
        let registered = authority.register_existing(&who, &[Grant {
            principal: PrincipalId("alice".into()), action: Action::Write,
            resource: PrivateResource::Resource(format!("instance:{}", serde_json::to_string(&f.policy.instance).unwrap())),
        }], &QoderProbe(f.policy.instance.clone()), RegistrationRequest {
            native_session_id: "native-owned", workspace: None,
            request_key: "qoder-complete-observation", now: "now",
        }).expect("isolated Qoder native registration");
        let address = registered.address;
        let session = SessionRef(registered.session_ref);
        assert_eq!(f.policy.membership_source(&read_store(&f.policy).unwrap(), &session).unwrap(),
            Some("verified_native_registration"));
        for page in [
            json!({"messages":[{"id":"keep","role":"user","text":"kept"},{"id":"removed","role":"user","text":"gone"}],"partial":false,"next_cursor":null,"backwards_cursor":null}),
            json!({"messages":[{"id":"keep","role":"user","text":"kept"}],"partial":false,"next_cursor":null,"backwards_cursor":null}),
        ] {
            let expected = observation_revision(&who, &f.policy, &session).unwrap();
            let rows = herder::search::observation::message_observations(page["messages"].as_array().unwrap());
            let complete = super::super::owner_unavailable::message_page_complete(&f.policy.harness, &page);
            observe_messages_at(&who, &f.policy, &session, &rows, complete, &expected);
            assert_eq!(herder::search::observation::public_page(page.clone()), page);
            assert!(page.get("complete").is_none());
        }
        let db = Connection::open(&f.policy.db).unwrap();
        let key = index::canonical_session_ref(&address).unwrap();
        let ids: Vec<String> = db.prepare("SELECT message_id FROM session_search_messages WHERE session_ref=?1 AND message_no>0 ORDER BY message_no")
            .unwrap().query_map([&key], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap();
        assert_eq!(ids, ["keep"]);
        let partial: bool = db.query_row("SELECT content_truncated FROM session_search_state WHERE session_ref=?1", [&key], |row| row.get(0)).unwrap();
        assert!(!partial);
    }

    #[test]
    fn private_observation_envelope_preserves_completion_without_changing_public_messages() {
        let legacy = json!([{"id":"answer","role":"assistant","text":"done"}]);
        let envelope = json!({"messages":legacy,"index_observations":[{"id":"answer","metadata":{"phase":null,"completionStatus":"finished_successfully","endTurn":true}}]});
        let (public, rows) = native_messages_with_observation(envelope.clone(), true).unwrap();
        assert_eq!(public, legacy);
        assert!(rows[0].message.is_final);
        assert!(native_messages_with_observation(envelope.clone(), false).is_err());
        let (public, _) = native_messages_with_observation(legacy.clone(), true).unwrap();
        assert_eq!(public, legacy, "older adapters may ignore the opt-in flag");
        let mut mismatched = envelope.clone();
        mismatched["index_observations"][0]["id"] = json!("other");
        assert!(
            !native_messages_with_observation(mismatched, true)
                .unwrap()
                .1[0]
                .message
                .is_final
        );
        let mut duplicated = envelope;
        let duplicate = duplicated["index_observations"][0].clone();
        duplicated["index_observations"]
            .as_array_mut()
            .unwrap()
            .push(duplicate);
        assert!(
            !native_messages_with_observation(duplicated, true)
                .unwrap()
                .1[0]
                .message
                .is_final
        );
    }

    #[test]
    fn owner_chatgpt_explicitly_requests_evidence_and_returns_a_legacy_message_page() {
        let mut f = Fixture::new();
        f.policy.harness = "chatgpt".into();
        let address = f.own();
        f.index_v5();
        let request = catalog::Request::Session(catalog::Session::Messages {
            session_ref: "owned".into(),
            cursor: None,
        });
        let result = payload(f.invoke(request, |method, params| {
            assert_eq!(method, "getSessionMessages");
            assert_eq!(params["includeIndexObservation"], true);
            Ok(json!({"messages":[{"id":"answer","role":"assistant","text":"done"}],"index_observations":[{"id":"answer","metadata":{"completionStatus":"finished_successfully","endTurn":true}}]}))
        }));
        assert_eq!(
            result["page"]["messages"],
            json!([{"id":"answer","role":"assistant","text":"done"}])
        );
        assert!(result["page"].get("index_observations").is_none());
        let db = Connection::open(&f.policy.db).unwrap();
        let key = index::canonical_session_ref(&address).unwrap();
        let saved: (String, bool) = db.query_row(
            "SELECT content,is_final FROM session_search_messages WHERE session_ref=?1 AND message_id='answer'",
            [key], |row| Ok((row.get(0)?, row.get(1)?)),
        ).unwrap();
        assert_eq!(saved, ("done".into(), true));
        let last = payload(indexed_call(
            &identity("alice"),
            &catalog::Request::Session(catalog::Session::LastAssistant { session_ref: "owned".into() }),
            &f.policy, &f.policy.instance,
        ).unwrap());
        assert_eq!(last["text"], "done");
        assert_eq!(last["message_no"], 1);
    }

    #[test]
    fn skipped_opaque_export_is_not_reported_or_counted_as_indexed() {
        let f = Fixture::new();
        let address = f.own();
        f.index(&[]);
        let authority = ScopedAuthority::new(
            f.policy.db.clone(),
            f.policy.gate.clone(),
            f.policy.generation.clone(),
        )
        .unwrap();
        {
            let (gate, writer) = authority.lock_bounded(std::time::Duration::ZERO).unwrap();
            writer.migrate_search_v5(&gate).unwrap();
        }
        {
            let (_gate, mut writer) = authority.lock_bounded(std::time::Duration::ZERO).unwrap();
            let key = index::canonical_session_ref(&address).unwrap();
            herder::search::messages::upsert_messages(
                writer.connection_mut(),
                &key,
                &[herder::search::messages::IndexedMessage {
                    message_id: "known".into(),
                    message_no: 1,
                    role: "user".into(),
                    text: "normalizedneedle".into(),
                    finished_at: None,
                    timestamp_ms: None,
                    is_final: false,
                }],
            )
            .unwrap();
        }
        let exported = payload(
            f.invoke(export("owned", catalog::ExportFormat::Native), |_, _| {
                Ok(raw_text("opaque new text", true))
            }),
        );
        assert_eq!(exported["indexing"]["status"], "not_indexed");
        assert_eq!(exported["indexing"]["code"], "normalized_index_preserved");
        let refreshed = payload(f.invoke(search("normalizedneedle"), |method, _| {
            if method == "listSessions" {
                Ok(json!([]))
            } else {
                Ok(raw_text("opaque new text", true))
            }
        }));
        assert_eq!(refreshed["refresh"]["indexed"], 0);
        assert_eq!(
            refreshed["refresh"]["failures"][0]["code"],
            "normalized_index_preserved"
        );
    }

    #[test]
    fn export_captures_revision_before_native_read_and_preserves_a_newer_commit() {
        let f = Fixture::new();
        let address = f.own();
        f.index(&[]);
        let authority = ScopedAuthority::new(
            f.policy.db.clone(),
            f.policy.gate.clone(),
            f.policy.generation.clone(),
        )
        .unwrap();
        {
            let (gate, writer) = authority.lock_bounded(std::time::Duration::ZERO).unwrap();
            writer.migrate_search_v5(&gate).unwrap();
        }
        let who = identity("alice");
        let session = SessionRef("owned".into());
        let grant = session_read_grant(&who, &f.policy, &f.policy.instance, &session).unwrap();
        let exported = payload(f.invoke(export("owned", catalog::ExportFormat::Native), |method, _| {
            assert_eq!(method, "getRawTranscript");
            // A newer writer wins while the old complete export is being read.
            authority.observe_transcript(&who, std::slice::from_ref(&grant), &session, &f.policy.instance,
                br#"[{"id":"a","role":"user","text":"first"},{"id":"b","role":"user","text":"new tail"}]"#, true).unwrap();
            Ok(raw_text(r#"[{"id":"a","role":"user","text":"first"}]"#, true))
        }));
        assert_eq!(exported["indexing"]["status"], "not_indexed");
        assert_eq!(exported["indexing"]["code"], "index_write_unavailable");
        let db = Connection::open(&f.policy.db).unwrap();
        let key = index::canonical_session_ref(&address).unwrap();
        let saved: String = db.query_row("SELECT content FROM session_search_messages WHERE session_ref=?1 AND message_id='b'", [key], |row| row.get(0)).unwrap();
        assert_eq!(saved, "new tail");
    }

    #[test]
    fn stamped_owner_callbacks_keep_complete_idless_transcripts_and_reject_stale_replacement() {
        for harness in ["codex", "opencode"] {
            let mut f = Fixture::new();
            f.policy.harness = harness.into();
            let address = f.own();
            f.index(&[]);
            let authority = ScopedAuthority::new(
                f.policy.db.clone(),
                f.policy.gate.clone(),
                f.policy.generation.clone(),
            )
            .unwrap();
            {
                let (gate, writer) = authority.lock_bounded(std::time::Duration::ZERO).unwrap();
                writer.migrate_search_v5(&gate).unwrap();
            }
            let who = identity("alice");
            let session = SessionRef("owned".into());
            let first = observation_revision(&who, &f.policy, &session).unwrap();
            observe_transcript_at(
                &who,
                &f.policy,
                &session,
                br#"[{"role":"user","text":"first"}]"#,
                true,
                &first,
            );
            let before_native_read = observation_revision(&who, &f.policy, &session).unwrap();
            observe_transcript_at(
                &who,
                &f.policy,
                &session,
                br#"[{"role":"user","text":"first"},{"role":"assistant","text":"new tail"}]"#,
                true,
                &before_native_read,
            );
            // The old complete callback must not remove the newer idless tail.
            observe_transcript_at(
                &who,
                &f.policy,
                &session,
                br#"[{"role":"user","text":"first"}]"#,
                true,
                &before_native_read,
            );
            let key = index::canonical_session_ref(&address).unwrap();
            let db = Connection::open(&f.policy.db).unwrap();
            let count: i64 = db.query_row("SELECT count(*) FROM session_search_messages WHERE session_ref=?1 AND message_no>0", [&key], |row| row.get(0)).unwrap();
            assert_eq!(count, 2, "{harness}");
            let (revision, truncated): (String, bool) = db.query_row("SELECT snapshot_id,content_truncated FROM session_search_state WHERE session_ref=?1", [key], |row| Ok((row.get(0)?, row.get(1)?))).unwrap();
            assert!(revision.starts_with("messages:v2:complete:"), "{harness}");
            assert!(!truncated, "{harness}");
        }
    }
    fn search(query: &str) -> catalog::Request {
        catalog::Request::Search(catalog::Search::Search {
            query: query.into(),
            project_ref: None,
            cursor: None,
        })
    }
    fn never(_: &str, _: Value) -> Result<Value, ReadError> {
        panic!("native read before authorization")
    }

    #[test]
    fn context_accepts_protected_authority_directory_alias() {
        let mut f = Fixture::new();
        f.own();
        let alias = f.root.join("authority-alias");
        std::os::unix::fs::symlink(&f.root, &alias).unwrap();
        f.policy.db = alias.join("state.db");
        f.policy.gate = alias.join("gate");
        let request = catalog::Request::Session(catalog::Session::Context {
            session_ref: Some("owned".into()),
        });
        let result = payload(f.invoke(request, never));
        assert_eq!(result["session_ref"], "owned", "{result}");
    }

    #[test]
    fn unregistered_foreign_and_wrong_principal_never_fetch_native() {
        let f = Fixture::new();
        f.own();
        f.create("bob", "foreign", &f.policy.instance, "native-foreign");
        for session in ["arbitrary-native", "foreign"] {
            assert_eq!(
                payload(f.invoke(export(session, catalog::ExportFormat::Native), never))["code"],
                "unauthorized"
            );
        }
        for who in [
            identity("bob"),
            ConnectionIdentity::new(Caller::Unknown, None),
            ConnectionIdentity::new(Caller::NodeCredential, None),
        ] {
            assert_eq!(
                payload(
                    handle(
                        &who,
                        None,
                        &sessions(),
                        &f.policy,
                        &f.policy.instance,
                        &f.root,
                        &never
                    )
                    .unwrap()
                )["code"],
                "unauthorized"
            );
        }
        let mut wrong = f.policy.instance.clone();
        wrong.instance_id = "elsewhere".into();
        assert_eq!(
            payload(
                handle(
                    &identity("alice"),
                    None,
                    &sessions(),
                    &f.policy,
                    &wrong,
                    &f.root,
                    &never
                )
                .unwrap()
            )["code"],
            "unauthorized"
        );
    }
    #[test]
    fn export_preserves_binary_payload_provenance_and_incompleteness() {
        let f = Fixture::new();
        f.own();
        let calls = Cell::new(0);
        let result = payload(f.invoke(
            export("owned", catalog::ExportFormat::Native),
            |method, params| {
                calls.set(calls.get() + 1);
                assert_eq!(method, "getRawTranscript");
                assert_eq!(params, json!({"id":"native-owned"}));
                Ok(raw())
            },
        ));
        assert_eq!(calls.get(), 1);
        for key in [
            "bytes_base64",
            "complete",
            "source",
            "timestampCoverage",
            "limitations",
        ] {
            assert_eq!(result[key], raw()[key]);
        }
        assert_eq!(result["format"], "native");
        assert_eq!(
            payload(f.invoke(export("owned", catalog::ExportFormat::Common), never))["code"],
            "unsupported_format"
        );
    }
    #[test]
    fn sessions_do_not_adopt_native_discovery_and_filter_instance_and_principal() {
        let f = Fixture::new();
        f.own();
        f.create("bob", "foreign", &f.policy.instance, "native-foreign");
        let mut other = f.policy.instance.clone();
        other.node.0 = "other-node".into();
        f.create("alice", "other-node", &other, "native-owned");
        let result = payload(f.invoke(sessions(),|method,_| {
            assert_eq!(method,"listSessions");
            Ok(json!([{"id":"native-owned","cwd":"/allowed","status":"stopped"},{"id":"native-foreign","cwd":"/secret"},{"id":"unregistered","cwd":"/secret"}]))
        }));
        assert_eq!(result["sessions"].as_array().unwrap().len(), 1);
        assert_eq!(result["sessions"][0]["session_ref"], "owned");
        assert_eq!(
            result["sessions"][0]["human_stop"]["held"], false,
            "native stopped/idle display must not substitute for the durable HumanStop store"
        );
        assert!(!result.to_string().contains("secret"));
        assert_eq!(result["complete"], true);
        assert_eq!(
            payload(f.invoke(export("unregistered", catalog::ExportFormat::Native), never))["code"],
            "unauthorized"
        );
    }

    #[test]
    fn sessions_list_reads_global_session_and_inherited_humanstop_fail_closed() {
        let f = Fixture::new();
        f.own();
        let id = identity("alice");
        let session = SessionRef("owned".into());
        let grant = session_read_grant(&id, &f.policy, &f.policy.instance, &session).unwrap();
        let authority = ScopedAuthority::new(
            f.policy.db.clone(),
            f.policy.gate.clone(),
            f.policy.generation.clone(),
        )
        .unwrap();
        assert!(
            !authority
                .human_stop_held(&id, &[grant.clone()], &session, &f.policy.instance)
                .unwrap()
        );

        // Legacy inherited holds are matched through the pinned session scope.
        let db = Connection::open(&f.policy.db).unwrap();
        db.create_scalar_function(
            "herder_writer_version",
            0,
            FunctionFlags::SQLITE_UTF8,
            |_| Ok(3),
        )
        .unwrap();
        db.execute("INSERT INTO holds(session_ref,reason,created_at,released_at) VALUES('session:owned','inherited fixture','now',NULL)", []).unwrap();
        drop(db);
        assert!(
            authority
                .human_stop_held(&id, &[grant.clone()], &session, &f.policy.instance)
                .unwrap()
        );

        let session_only_address = f.create(
            "alice",
            "session-only",
            &f.policy.instance,
            "native-session-only",
        );
        let session_only = SessionRef("session-only".into());
        let session_only_grant =
            session_read_grant(&id, &f.policy, &f.policy.instance, &session_only).unwrap();
        let stop_grants = vec![
            grant.clone(),
            Grant {
                principal: PrincipalId("alice".into()),
                action: Action::Write,
                resource: PrivateResource::Resource("humanstop:global".into()),
            },
            Grant {
                principal: PrincipalId("alice".into()),
                action: Action::Write,
                resource: PrivateResource::Session(session.clone()),
            },
        ];
        let mut session_scope_grants = stop_grants.clone();
        session_scope_grants.push(Grant {
            principal: PrincipalId("alice".into()),
            action: Action::Write,
            resource: PrivateResource::Session(session_only.clone()),
        });
        assert_eq!(
            authority
                .stop(
                    &id,
                    &session_scope_grants,
                    "session:session-only",
                    "fixture",
                    "now"
                )
                .unwrap(),
            herder::application::scoped_stop::StopDisposition::HeldBeforeHandoff
        );
        assert!(
            authority
                .human_stop_held(
                    &id,
                    &[session_only_grant],
                    &session_only,
                    &f.policy.instance
                )
                .unwrap()
        );
        assert_eq!(
            session_only_address.native_session_id,
            "native-session-only"
        );

        f.create(
            "alice",
            "global-only",
            &f.policy.instance,
            "native-global-only",
        );
        assert_eq!(
            authority
                .stop(&id, &stop_grants, "global", "fixture", "now")
                .unwrap(),
            herder::application::scoped_stop::StopDisposition::HeldBeforeHandoff
        );
        let held_row = payload(f.invoke(sessions(), |_, _| {
            Ok(json!([{"id":"native-owned","status":"idle"}]))
        }));
        assert_eq!(held_row["sessions"][0]["human_stop"]["held"], true);

        let bad_authority = ScopedAuthority::new(
            f.policy.db.clone(),
            f.policy.gate.clone(),
            "stale-generation".into(),
        )
        .unwrap();
        assert!(
            bad_authority
                .human_stop_held(&id, &[grant.clone()], &session, &f.policy.instance)
                .is_err(),
            "stale authority must be UNKNOWN/error, never held=false"
        );
        assert!(
            authority
                .human_stop_held(&id, &[], &session, &f.policy.instance)
                .is_err(),
            "missing session authorization must fail closed"
        );
    }
    #[test]
    fn stale_generation_and_replaced_gate_fail_closed() {
        let mut f = Fixture::new();
        f.own();
        f.policy.generation = "old-generation".into();
        assert_eq!(
            payload(f.invoke(sessions(), never))["code"],
            "scope_unavailable"
        );
        f.policy.generation = "generation".into();
        fs::rename(&f.policy.gate, f.root.join("old-gate")).unwrap();
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&f.policy.gate)
            .unwrap();
        assert_eq!(
            payload(f.invoke(export("owned", catalog::ExportFormat::Native), never))["code"],
            "unauthorized"
        );
    }
    #[test]
    fn search_filters_before_count_and_reports_partial_even_for_complete_index_rows() {
        let f = Fixture::new();
        let own = f.own();
        let foreign = f.create("bob", "foreign", &f.policy.instance, "native-foreign");
        f.index(&[(own, "needle public"), (foreign, "needle forbiddensecret")]);
        let result = payload(f.invoke(
            catalog::Request::Search(catalog::Search::Search {
                query: "needle".into(),
                project_ref: None,
                cursor: None,
            }),
            |method, params| {
                if method == "listSessions" {
                    return Ok(json!([]));
                }
                assert_eq!(method, "getRawTranscript");
                assert_eq!(params["id"], "native-owned");
                Ok(raw_text("needle public", false))
            },
        ));
        assert_eq!(result["total_hits"], 1);
        assert_eq!(result["coverage"], "partial");
        assert_eq!(result["hits"][0]["session_ref"], "owned");
        assert!(!result.to_string().contains("forbiddensecret"));
    }
    #[test]
    fn search_matches_authorized_metadata_substrings() {
        let f = Fixture::new();
        f.own();
        f.create("bob", "foreign", &f.policy.instance, "native-foreign");
        f.index(&[]);
        let result = payload(f.invoke(search("needletitle"), |method, _| match method {
            "listSessions" => Ok(json!([
                {"id":"native-owned", "name":"A NeedleTitle Example", "cwd":"/work"},
                {"id":"native-foreign", "name":"NeedleTitle private"}
            ])),
            "getRawTranscript" => Ok(raw_text("unrelated", true)),
            _ => panic!("unexpected native method {method}"),
        }));
        assert_eq!(result["total_hits"], 1, "{result}");
        assert_eq!(result["hits"][0]["session_ref"], "owned");
        assert!(!result.to_string().contains("foreign"));
        for query in ["tive-own", "/wor"] {
            let result = payload(f.invoke(search(query), |method, _| match method {
                "listSessions" => Ok(json!([{"id":"native-owned", "cwd":"/work"}])),
                "getRawTranscript" => Ok(raw_text("unrelated", true)),
                _ => panic!("unexpected native method {method}"),
            }));
            assert_eq!(
                result["hits"][0]["session_ref"], "owned",
                "{query}: {result}"
            );
        }
    }
    #[test]
    fn native_search_reads_only_registered_metadata() {
        let f = Fixture::new();
        f.own();
        f.create("bob", "foreign", &f.policy.instance, "native-foreign");
        f.index(&[]);
        let result = payload(
            native_search(
                &identity("alice"),
                &search("NeedleTitle"),
                &f.policy,
                &f.root,
                |_| Ok((b"unrelated".to_vec(), "text")),
                |address| {
                    assert_eq!(address.native_session_id, "native-owned");
                    Ok(json!({"id":"native-owned", "title":"NeedleTitle"}))
                },
            )
            .unwrap(),
        );
        assert_eq!(result["hits"][0]["session_ref"], "owned", "{result}");
    }
    #[test]
    fn search_cursor_rejects_changed_snapshot() {
        let f = Fixture::new();
        let addresses: Vec<_> = (0..51)
            .map(|n| {
                f.create(
                    "alice",
                    &format!("session-{n}"),
                    &f.policy.instance,
                    &format!("native-{n}"),
                )
            })
            .collect();
        f.index(
            &addresses
                .iter()
                .cloned()
                .map(|a| (a, "needle"))
                .collect::<Vec<_>>(),
        );
        let native = |method: &str, _: Value| match method {
            "listSessions" => Ok(json!([])),
            "getRawTranscript" => Ok(raw_text("needle", true)),
            _ => panic!("unexpected native method {method}"),
        };
        let first = payload(f.invoke(search("needle"), native));
        let cursor = first["next_cursor"]
            .as_str()
            .expect("first page must carry a cursor");
        let second = catalog::Request::Search(catalog::Search::Search {
            query: "needle".into(),
            project_ref: None,
            cursor: Some(cursor.into()),
        });
        let second = payload(f.invoke(second, native));
        assert_eq!(second["hits"].as_array().unwrap().len(), 1, "{second}");
        assert_eq!(second["next_cursor"], Value::Null);
        f.create("alice", "new-session", &f.policy.instance, "new-native");
        let next = catalog::Request::Search(catalog::Search::Search {
            query: "needle".into(),
            project_ref: None,
            cursor: Some(cursor.into()),
        });
        let changed = payload(f.invoke(next, native));
        assert!(
            changed.get("code").is_some(),
            "changed snapshot must reject cursor: {changed}"
        );
    }
    #[test]
    fn listing_cursor_rejects_changed_snapshot() {
        let f = Fixture::new();
        for n in 0..51 {
            f.create(
                "alice",
                &format!("session-{n}"),
                &f.policy.instance,
                &format!("native-{n}"),
            );
        }
        let native = |_: &str, _: Value| Ok(json!([]));
        let first = payload(f.invoke(sessions(), native));
        assert_eq!(first["sessions"].as_array().unwrap().len(), 50, "{first}");
        let cursor = first["next_cursor"].as_str().expect("listing cursor");
        let mut request = sessions();
        if let catalog::Request::Sessions(catalog::Sessions::List { cursor: value, .. }) =
            &mut request
        {
            *value = Some(cursor.into());
        }
        let second = payload(f.invoke(request.clone(), native));
        assert_eq!(second["sessions"].as_array().unwrap().len(), 1, "{second}");
        f.create("alice", "new-session", &f.policy.instance, "new-native");
        let changed = payload(f.invoke(request, native));
        assert!(changed.get("code").is_some(), "{changed}");
    }
    #[test]
    fn revoked_during_refresh_cannot_leak_cached_excerpt_or_count() {
        let f = Fixture::new();
        let own = f.own();
        f.index(&[(own, "revokedsecret cached private transcript")]);
        let result = payload(f.invoke(search("revokedsecret"), |method, params| {
            if method == "listSessions" {
                return Ok(json!([]));
            }
            assert_eq!(method, "getRawTranscript");
            assert_eq!(params["id"], "native-owned");
            // Revocation occurs while the native read is in flight. Acquiring
            // the fixture's real gate also proves no gate spans native I/O.
            let m = fs::metadata(&f.policy.gate).unwrap();
            let _guard = acquire_pinned(&f.policy.gate, m.dev(), m.ino()).unwrap();
            let db = Connection::open(&f.policy.db).unwrap();
            db.create_scalar_function(
                "herder_writer_version",
                0,
                FunctionFlags::SQLITE_UTF8,
                |_| Ok(4),
            )
            .unwrap();
            assert_eq!(
                db.execute("DELETE FROM intents WHERE intent_id='owned'", [])
                    .unwrap(),
                1
            );
            Ok(raw_text("revokedsecret fresh private transcript", true))
        }));
        assert_eq!(result["refresh"]["failures"][0]["code"], "unauthorized");
        assert_eq!(
            result["total_hits"], 0,
            "revoked cached counts must not leak: {result}"
        );
        assert_eq!(result["hits"], json!([]));
        assert_eq!(result["authorized_sessions"], 0);
        assert!(!result.to_string().contains("revokedsecret"));
        // The secret still exists in the derived cache; only snapshot-bound
        // authorization may decide whether FTS can expose it.
        let db = read_store(&f.policy).unwrap();
        assert_eq!(db.query_row("SELECT count(*) FROM session_search_fts WHERE session_search_fts MATCH 'revokedsecret'", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
    }
    #[test]
    fn search_ingests_fresh_authorized_marker_without_preseeded_index() {
        let f = Fixture::new();
        f.own();
        f.create("bob", "foreign", &f.policy.instance, "native-foreign");
        f.index(&[]);
        let calls = Cell::new(0);
        let result = payload(f.invoke(search("freshneedle"), |method, params| {
            if method == "listSessions" {
                return Ok(json!([{"id":"native-owned"}]));
            }
            calls.set(calls.get() + 1);
            assert_eq!(method, "getRawTranscript");
            assert_eq!(params["id"], "native-owned");
            Ok(raw_text(r#"{"messages":[{"text":"freshneedle"}]}"#, true))
        }));
        assert_eq!(calls.get(), 1);
        assert_eq!(result["total_hits"], 1);
        assert_eq!(result["hits"][0]["session_ref"], "owned");
        assert_eq!(result["coverage"], "complete");
        assert_eq!(result["refresh"]["indexed"], 1);
    }
    #[test]
    fn export_ingestion_survives_failed_refresh_and_preserves_truncation_in_store() {
        let f = Fixture::new();
        let own = f.own();
        f.index(&[]);
        let exported = payload(
            f.invoke(export("owned", catalog::ExportFormat::Native), |_, _| {
                Ok(raw_text("exportneedle", false))
            }),
        );
        assert_eq!(exported["complete"], false);
        assert_eq!(
            exported["indexing"],
            json!({"status":"indexed","content_truncated":true})
        );
        let db = read_store(&f.policy).unwrap();
        let (truncated,snapshot):(bool,String)=db.query_row("SELECT content_truncated,snapshot_id FROM session_search_state WHERE session_ref=?1",
            [serde_json::to_string(&own).unwrap()],|r|Ok((r.get(0)?,r.get(1)?))).unwrap();
        assert!(truncated);
        assert!(snapshot.starts_with("ahap-raw-sha256:"));
        drop(db);
        let result = payload(f.invoke(search("exportneedle"), |method, _| {
            if method == "listSessions" {
                Ok(json!([]))
            } else {
                Err(ReadError("offline".into()))
            }
        }));
        assert_eq!(result["total_hits"], 1);
        assert_eq!(result["coverage"], "partial");
        assert_eq!(
            result["refresh"]["failures"][0]["code"],
            "source_unavailable"
        );
    }
    #[test]
    fn wrong_principal_and_instance_neither_fetch_nor_write_index() {
        let f = Fixture::new();
        f.own();
        f.index(&[]);
        let request = export("owned", catalog::ExportFormat::Native);
        let mut wrong = f.policy.instance.clone();
        wrong.instance_id = "other".into();
        for (who, instance) in [
            (identity("bob"), f.policy.instance.clone()),
            (identity("alice"), wrong.clone()),
        ] {
            assert_eq!(
                payload(
                    handle(&who, None, &request, &f.policy, &instance, &f.root, &never).unwrap()
                )["code"],
                "unauthorized"
            );
        }
        let revision = observation_revision(&identity("alice"), &f.policy, &SessionRef("owned".into())).unwrap();
        assert_eq!(
            ingest(
                &identity("bob"),
                &f.policy,
                &f.policy.instance,
                &SessionRef("owned".into()),
                &raw_text("secret", true),
                Some(&revision),
            ),
            Err("unauthorized")
        );
        assert_eq!(
            ingest(
                &identity("alice"),
                &f.policy,
                &wrong,
                &SessionRef("owned".into()),
                &raw_text("secret", true),
                Some(&revision),
            ),
            Err("unauthorized")
        );
        let db = read_store(&f.policy).unwrap();
        assert_eq!(
            db.query_row("SELECT count(*) FROM session_search_state", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }
    #[test]
    fn snapshot_digest_is_stable_and_utf8_truncation_is_truthful() {
        let long = format!("{}é", "x".repeat(SEARCH_TEXT_LIMIT - 1));
        let a = search_snapshot(&raw_text(&long, true)).unwrap();
        assert!(a.truncated);
        assert_eq!(a.content.len(), SEARCH_TEXT_LIMIT - 1);
        assert_eq!(a.id, search_snapshot(&raw_text(&long, true)).unwrap().id);
        assert_ne!(
            a.id,
            search_snapshot(&raw_text("different", true)).unwrap().id
        );
        assert!(
            search_snapshot(&raw_text("observed", false))
                .unwrap()
                .truncated
        );
        assert_eq!(
            search_snapshot(&raw()).err(),
            Some("non_utf8_search_source")
        );
    }
    #[test]
    fn v3_is_not_migrated_by_read_or_export_and_errors_are_actionable() {
        let f = Fixture::new();
        f.own();
        let result = payload(f.invoke(search("marker"), never));
        assert_eq!(result["code"], "search_index_unavailable");
        for key in ["message", "expected", "correction"] {
            assert!(!result[key].as_str().unwrap().is_empty());
        }
        let exported = payload(
            f.invoke(export("owned", catalog::ExportFormat::Native), |_, _| {
                Ok(raw_text("marker", true))
            }),
        );
        assert_eq!(exported["bytes_base64"], STANDARD.encode("marker"));
        assert_eq!(exported["indexing"]["status"], "not_indexed");
        assert_eq!(
            read_store(&f.policy)
                .unwrap()
                .pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
                .unwrap(),
            3
        );
    }
    #[tokio::test]
    async fn public_facade_uses_real_ahap_bridge_and_rejects_mismatched_adapter_before_fetch() {
        use herder::adapters::ahap::{AhapClient, AhapConfig};
        let f = Fixture::new();
        f.own();
        f.index(&[]);
        let script = f.root.join("read_fixture.py");
        fs::write(&script,r#"import json,sys,os,base64
for line in sys.stdin:
 r=json.loads(line); method=r['method']; p=r.get('params',{})
 with open(os.environ['TRACE'],'a') as trace: trace.write(method+'\n')
 if method=='initialize': value={'harness':'opencode','capabilities':{'methods':['getRawTranscript','listSessions','listProjects','getSessionMessages']}}
 elif method=='getRawTranscript':
  assert p['id']=='native-owned'
  value={'bytes_base64':base64.b64encode(b'publicneedle').decode(),'complete':True,'source':{'kind':'native-api','location':'fixture','format':'text'},'timestampCoverage':'none'}
 elif method=='listSessions': value=[{'id':'native-owned','cwd':'/allowed'},{'id':'unregistered','cwd':'/secret'}]
 elif method=='listProjects': value=[{'path':'/allowed','id':'project'},{'path':'/secret','id':'secret'}]
 elif method=='getSessionMessages': value=[{'id':'message','role':'assistant','text':'publicneedle'}]
 else: raise RuntimeError('unexpected method')
 print(json.dumps({'jsonrpc':'2.0','id':r['id'],'result':value}),flush=True)
"#).unwrap();
        let make_adapter = |instance: InstanceRef| {
            let client = AhapClient::open(AhapConfig {
                instance_id: instance.instance_id.clone(),
                harness: "opencode".into(),
                executable: fs::canonicalize("/usr/bin/python3").unwrap(),
                args: vec![script.to_string_lossy().into_owned()],
                cwd: f.root.clone(),
                env: vec![(
                    "TRACE".into(),
                    f.root.join("trace").to_string_lossy().into_owned(),
                )],
                timeout: std::time::Duration::from_secs(3),
            })
            .unwrap();
            Arc::new(
                AhapOpenCode::new(
                    Arc::new(client),
                    instance,
                    f.root.clone(),
                    "read fixture".into(),
                )
                .unwrap(),
            )
        };
        let policy = Arc::new(OwnerPolicy {
            existing_sessions: Vec::new(),
            principal: f.policy.principal.clone(),
            harness: f.policy.harness.clone(),
            instance: f.policy.instance.clone(),
            generation: f.policy.generation.clone(),
            db: f.policy.db.clone(),
            gate: f.policy.gate.clone(),
        });
        let mut other = f.policy.instance.clone();
        other.instance_id = "wrong-adapter".into();
        let wrong = make_adapter(other);
        let result = payload(
            call(
                &identity("alice"),
                None,
                &export("owned", catalog::ExportFormat::Native),
                &wrong,
                &policy,
                &policy.instance,
            )
            .await
            .unwrap(),
        );
        assert_eq!(result["code"], "source_unavailable");
        drop(wrong);
        assert!(
            !fs::read_to_string(f.root.join("trace"))
                .unwrap()
                .contains("getRawTranscript")
        );
        assert_eq!(
            read_store(&policy)
                .unwrap()
                .query_row("SELECT count(*) FROM session_search_state", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            0
        );
        let adapter = make_adapter(policy.instance.clone());
        let denied = payload(
            call(
                &identity("bob"),
                None,
                &export("owned", catalog::ExportFormat::Native),
                &adapter,
                &policy,
                &policy.instance,
            )
            .await
            .unwrap(),
        );
        assert_eq!(denied["code"], "unauthorized");
        let result = payload(
            call(
                &identity("alice"),
                None,
                &export("owned", catalog::ExportFormat::Native),
                &adapter,
                &policy,
                &policy.instance,
            )
            .await
            .unwrap(),
        );
        assert_eq!(result["bytes_base64"], STANDARD.encode("publicneedle"));
        assert_eq!(result["indexing"]["status"], "indexed");
        let result = payload(
            call(
                &identity("alice"),
                None,
                &search("publicneedle"),
                &adapter,
                &policy,
                &policy.instance,
            )
            .await
            .unwrap(),
        );
        assert_eq!(result["hits"][0]["session_ref"], "owned");
        assert_eq!(result["coverage"], "complete");
        let listed = payload(
            call(
                &identity("alice"),
                None,
                &sessions(),
                &adapter,
                &policy,
                &policy.instance,
            )
            .await
            .unwrap(),
        );
        assert_eq!(listed["sessions"].as_array().unwrap().len(), 1);
        let projects = payload(
            call(
                &identity("alice"),
                None,
                &catalog::Request::Discover(catalog::Discover::Projects { instance_ref: None }),
                &adapter,
                &policy,
                &policy.instance,
            )
            .await
            .unwrap(),
        );
        assert_eq!(projects["projects"][0]["project_ref"], "/allowed");
        assert!(!projects.to_string().contains("secret"));
        drop(adapter);
        assert_eq!(
            fs::read_to_string(f.root.join("trace"))
                .unwrap()
                .lines()
                .filter(|m| *m == "getRawTranscript")
                .count(),
            2
        );
    }
    #[test]
    fn projects_use_authorized_observation_and_not_config_or_foreign_inventory() {
        let f = Fixture::new();
        let request =
            catalog::Request::Discover(catalog::Discover::Projects { instance_ref: None });
        // Premutation discovery cannot attribute a project to an unregistered
        // session. Its empty receipt must not replace post-registration readback.
        let before = payload(f.invoke(request.clone(), never));
        assert_eq!(before["projects"], json!([]));
        assert_eq!(before["complete"], false);
        f.own();
        f.create("bob", "bob-owned", &f.policy.instance, "native-bob");
        let other_instance = InstanceRef {
            instance_id: "other-instance".into(),
            ..f.policy.instance.clone()
        };
        f.create("alice", "elsewhere", &other_instance, "native-elsewhere");
        for inventory_available in [true, false] {
            let result = payload(f.invoke(request.clone(), |method, params| match method {
                // The existing TS adapter maps OpenCode location.directory to
                // AgentSession.cwd before returning this AHAP response.
                "listSessions" => {
                    assert_eq!(params, json!({"options":{"limit":CORPUS_LIMIT}}));
                    Ok(json!([
                        {"id":"native-owned","harness":"opencode","cwd":"/allowed"},
                        {"id":"native-bob","cwd":"/secret-principal"},
                        {"id":"native-elsewhere","cwd":"/secret-instance"},
                        {"id":"unregistered","cwd":"/secret-unregistered"}
                    ]))
                }
                "listProjects" if inventory_available => Ok(json!([
                    {"worktree":"/allowed","id":"real-project"},
                    {"worktree":"/secret-unregistered","id":"secret-project"}
                ])),
                "listProjects" => Err(ReadError("inventory unavailable".into())),
                _ => panic!("unexpected native operation: {method}"),
            }));
            assert_eq!(result["projects"].as_array().unwrap().len(), 1);
            assert_eq!(result["projects"][0]["project_ref"], "/allowed");
            if inventory_available {
                assert_eq!(result["projects"][0]["source"], "native_project_inventory");
                assert_eq!(result["projects"][0]["native"]["id"], "real-project");
            } else {
                assert_eq!(result["projects"][0]["source"], "authorized_native_session");
                assert_eq!(result["projects"][0]["native"], Value::Null);
            }
            assert!(!result.to_string().contains("secret"));
            assert_eq!(result["complete"], false);
            assert_eq!(result["scope"], "authorized_registered_sessions");
            assert!(result["limitations"].as_array().unwrap().iter().any(|v| {
                v.as_str()
                    .is_some_and(|s| s.contains("not globally exhaustive"))
            }));
        }
    }

    #[test]
    fn discover_projects_preserves_root_and_nested_observed_paths() {
        let f = Fixture::new();
        f.own();
        f.create("alice", "nested", &f.policy.instance, "native-nested");
        let result = payload(f.invoke(
            catalog::Request::Discover(catalog::Discover::Projects { instance_ref: None }),
            |method, _| match method {
                "listSessions" => Ok(json!([
                    {"id":"native-owned","cwd":"/repo"},
                    {"id":"native-nested","cwd":"/repo/sub"}
                ])),
                "listProjects" => Ok(json!([])),
                _ => panic!("unexpected native operation: {method}"),
            },
        ));
        let refs: Vec<_> = result["projects"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["project_ref"].as_str().unwrap())
            .collect();
        assert_eq!(refs, vec!["/repo", "/repo/sub"]);
    }

    #[test]
    fn nested_project_filter_is_symmetric_but_respects_component_boundary() {
        let workspace = catalog::SessionWorkspace {
            node_ref: "node".into(),
            path: "/repo/sub".into(),
            project_ref: None,
            purpose: None,
        };
        assert!(session_matches_project(None, Some(&workspace), "/repo"));
        assert!(session_matches_project(None, Some(&workspace), "/repo/sub"));
        assert!(!session_matches_project(
            None,
            Some(&workspace),
            "/repo-other"
        ));
    }

    #[test]
    fn sessions_list_exposes_independent_root_and_nested_workspace_peers() {
        let f = Fixture::new();
        f.own();
        f.create("alice", "nested", &f.policy.instance, "native-nested");
        let request = |project_ref: &str| {
            catalog::Request::Sessions(catalog::Sessions::List {
                project_ref: Some(project_ref.into()),
                node_ref: None,
                instance_ref: None,
                cursor: None,
                scope: None,
                archived: None,
                parent: None,
                limit: None,
                status: None, panel_snapshot: false,
            })
        };
        let native = |method: &str, _: Value| {
            assert_eq!(method, "listSessions");
            Ok(json!([
                {"id":"native-owned","cwd":"/repo"},
                {"id":"native-nested","cwd":"/repo/sub"}
            ]))
        };
        for project in ["/repo", "/repo/sub"] {
            let result = payload(f.invoke(request(project), native));
            let sessions = result["sessions"].as_array().unwrap();
            assert_eq!(sessions.len(), 2, "{result}");
            assert_eq!(result["complete"], true);
        }
    }

    #[test]
    fn sessions_list_parent_filter_selects_the_senders_children_only() {
        let f = Fixture::new();
        f.own();
        f.create("alice", "nested", &f.policy.instance, "native-nested");
        // The same durable shape `record_attribution` writes: a child created by
        // a sender identified by its native session ID.
        let attribution = |session: &str, sender: Option<&str>| {
            let scope = json!(["attribution", session]).to_string();
            let record = AttributionRecord {
                callback_disabled: false,
                created_by_session: sender.map(|native| DeliveryPeer {
                    host_id: "node".into(),
                    harness: "opencode".into(),
                    native_session_id: native.into(),
                }),
                parent_session: None,
                first_delivered_by_session: None,
                created_by_label: None,
            };
            let db = Connection::open(&f.policy.db).unwrap();
            db.create_scalar_function(
                "herder_writer_version",
                0,
                FunctionFlags::SQLITE_UTF8,
                |_| Ok(3),
            )
            .unwrap();
            db.execute(
                "INSERT INTO settings(scope,setting_key,value_json,revision,updated_at)
                 VALUES(?1,'created_by',?2,1,'now')",
                params![scope, serde_json::to_string(&record).unwrap()],
            )
            .unwrap();
        };
        attribution("nested", Some("lead-native"));
        let request = |parent: Option<&str>| {
            catalog::Request::Sessions(catalog::Sessions::List {
                project_ref: None,
                node_ref: None,
                instance_ref: None,
                cursor: None,
                scope: None,
                archived: None,
                parent: parent.map(str::to_owned),
                limit: None,
                status: None, panel_snapshot: false,
            })
        };
        let native = |method: &str, _: Value| {
            assert_eq!(method, "listSessions");
            Ok(json!([
                {"id":"native-owned","cwd":"/repo"},
                {"id":"native-nested","cwd":"/repo/sub"}
            ]))
        };
        let all = payload(f.invoke(request(None), native));
        assert_eq!(all["sessions"].as_array().unwrap().len(), 2, "{all}");
        let children = payload(f.invoke(request(Some("lead-native")), native));
        let sessions = children["sessions"].as_array().unwrap();
        assert_eq!(sessions.len(), 1, "{children}");
        assert_eq!(sessions[0]["session_ref"], "nested");
        assert_eq!(children["complete"], true);
        let none = payload(f.invoke(request(Some("unknown-lead")), native));
        assert_eq!(none["sessions"].as_array().unwrap().len(), 0, "{none}");
        assert_eq!(none["complete"], true);
    }

    #[test]
    fn mine_limits_native_observation_to_exact_granted_caller_candidates() {
        let f = Fixture::new();
        f.create("alice", "mine", &f.policy.instance, "native-mine");
        f.create("alice", "other", &f.policy.instance, "native-other");
        f.create(
            "alice",
            "unattributed",
            &f.policy.instance,
            "native-unattributed",
        );
        f.create("bob", "foreign", &f.policy.instance, "native-foreign");
        let caller = DeliveryPeer {
            host_id: "node".into(),
            harness: "opencode".into(),
            native_session_id: "caller".into(),
        };
        let db = Connection::open(&f.policy.db).unwrap();
        db.create_scalar_function(
            "herder_writer_version",
            0,
            FunctionFlags::SQLITE_UTF8,
            |_| Ok(3),
        )
        .unwrap();
        for (reference, creator) in [
            ("mine", "caller"),
            ("other", "alternate"),
            ("foreign", "caller"),
        ] {
            let record = AttributionRecord {
                created_by_session: Some(DeliveryPeer {
                    native_session_id: creator.into(),
                    harness: "openchamber".into(),
                    ..caller.clone()
                }),
                ..Default::default()
            };
            db.execute(
                "INSERT INTO settings VALUES (?1,'created_by',?2,1,'now')",
                params![
                    json!(["attribution", reference]).to_string(),
                    serde_json::to_string(&record).unwrap()
                ],
            )
            .unwrap();
        }
        let rows = registered_listing(
            &identity("alice"),
            Some(&caller),
            &f.policy,
            &f.policy.instance,
            None,
            None,
            None,
            None,
            Some("mine"),
            None,
            CODEX_CORPUS_LIMIT,
            |corpus| {
                assert_eq!(corpus.sessions.len(), 1);
                let (reference, _) = &corpus.sessions[0];
                assert_eq!(reference.0, "mine");
                Ok(BTreeMap::new())
            },
        )
        .unwrap();
        assert_eq!(rows["sessions"][0]["session_ref"], "mine");

        let alternate = DeliveryPeer {
            native_session_id: "alternate".into(),
            ..caller.clone()
        };
        let capped = registered_listing(
            &identity("alice"),
            Some(&alternate),
            &f.policy,
            &f.policy.instance,
            None,
            None,
            None,
            None,
            Some("mine"),
            None,
            1,
            |corpus| {
                assert!(corpus.sessions.is_empty());
                Ok(BTreeMap::new())
            },
        )
        .unwrap();
        assert_eq!(capped["sessions"], json!([]));
        assert_eq!(capped["complete"], false);

        db.execute(
            "UPDATE settings SET value_json='{}invalid', revision=revision+1 WHERE scope=?1",
            [json!(["attribution", "other"]).to_string()],
        )
        .unwrap();
        let invalid = registered_listing(
            &identity("alice"),
            Some(&caller),
            &f.policy,
            &f.policy.instance,
            None,
            None,
            None,
            None,
            Some("mine"),
            None,
            CODEX_CORPUS_LIMIT,
            |_| Ok(BTreeMap::new()),
        );
        assert_eq!(invalid.unwrap_err(), "invalid_attribution_store");
    }

    #[test]
    #[ignore = "large registered corpus; run explicitly to compare against the owner read deadline"]
    fn large_scoped_listing_resolves_receipts_within_owner_read_deadline() {
        let mut f = Fixture::new();
        f.policy.harness = "codex".into();
        for i in 0..1_002 {
            let reference = format!("child-{i:04}");
            f.create(
                "alice",
                &reference,
                &f.policy.instance,
                &format!("native-{reference}"),
            );
        }
        f.create("bob", "foreign-child", &f.policy.instance, "foreign-native");
        let db = Connection::open(&f.policy.db).unwrap();
        db.create_scalar_function(
            "herder_writer_version",
            0,
            FunctionFlags::SQLITE_UTF8,
            |_| Ok(3),
        )
        .unwrap();
        let peer = |id: &str| DeliveryPeer {
            host_id: "node".into(),
            harness: "opencode".into(),
            native_session_id: id.into(),
        };
        for (reference, caller) in [
            ("child-0001", "parent-a"),
            ("child-1001", "parent-b"),
            ("foreign-child", "parent-a"),
        ] {
            let record = AttributionRecord {
                created_by_session: Some(peer(caller)),
                ..Default::default()
            };
            db.execute(
                "INSERT INTO settings(scope,setting_key,value_json,revision,updated_at)
                 VALUES(?1,'created_by',?2,1,'now')",
                params![
                    json!(["attribution", reference]).to_string(),
                    serde_json::to_string(&record).unwrap()
                ],
            )
            .unwrap();
        }
        drop(db);

        let mut elapsed = Vec::new();
        for (caller, expected) in [("parent-a", "child-0001"), ("parent-b", "child-1001")] {
            let caller_id = identity("alice").with_caller_session(Some(peer(caller)));
            let start = std::time::Instant::now();
            let rows = registered_listing(
                &caller_id,
                caller_id.caller_session(),
                &f.policy,
                &f.policy.instance,
                None,
                None,
                None,
                None,
                Some("mine"),
                None,
                CODEX_CORPUS_LIMIT,
                |corpus| {
                    assert_eq!(corpus.sessions.len(), 1);
                    let (reference, _) = &corpus.sessions[0];
                    assert_eq!(reference.0, expected);
                    Ok(corpus
                        .sessions
                        .iter()
                        .map(|(_, address)| {
                            (
                                address.native_session_id.clone(),
                                json!({"id":address.native_session_id,"cwd":"/repo"}),
                            )
                        })
                        .collect())
                },
            )
            .unwrap();
            let duration = start.elapsed();
            println!("{caller}: {:.3}s", duration.as_secs_f64());
            elapsed.push(duration);
            let sessions = rows["sessions"].as_array().unwrap();
            assert_eq!(sessions.len(), 1);
            assert_eq!(sessions[0]["session_ref"], expected);
        }
        assert!(
            elapsed.iter().all(|d| d.as_secs() < 20),
            "exceeds owner read deadline: {elapsed:?}"
        );
    }
    #[test]
    fn context_requires_verified_self_and_only_claims_proven_root_lineage() {
        let f = Fixture::new();
        f.own();
        let request = catalog::Request::Session(catalog::Session::Context { session_ref: None });
        assert_eq!(
            payload(f.invoke(request.clone(), never))["code"],
            "self_binding_required"
        );
        let who = ConnectionIdentity::new(
            identity("alice").caller().clone(),
            Some(VerifiedSelfBinding {
                principal: PrincipalId("alice".into()),
                session: SessionRef("owned".into()),
            }),
        );
        let result = payload(
            handle(
                &who,
                None,
                &request,
                &f.policy,
                &f.policy.instance,
                &f.root,
                &never,
            )
            .unwrap(),
        );
        assert_eq!(result["session_ref"], "owned");
        assert_eq!(result["lineage"]["parent_ref"], Value::Null);
    }
    #[test]
    fn messages_resolve_authorized_session_link() {
        let f = Fixture::new();
        f.own();
        let request = catalog::Request::Session(catalog::Session::Messages {
            session_ref: "https://agent.bezrabotnyi.com/#/session/opencode%3Anative-owned".into(),
            cursor: None,
        });
        let result = payload(f.invoke(request, |method, params| {
            assert_eq!(method, "getSessionMessages");
            assert_eq!(params["id"], "native-owned");
            Ok(json!([]))
        }));
        assert_eq!(result["session_ref"], "owned");
    }
    #[test]
    fn session_links_preserve_harness_and_host_constraints() {
        let mut f = Fixture::new();
        f.policy.harness = "codex".into();
        f.own();
        let resolve = |value: &str| {
            authorize_reference(&identity("alice"), &f.policy, &f.policy.instance, value)
        };
        assert!(resolve("codex://threads/native-owned?hostId=node").is_ok());
        assert!(resolve("codex://threads/native-owned?hostId=other").is_err());
        assert!(
            resolve("https://agent.bezrabotnyi.com/#/session/opencode%3Anative-owned").is_err()
        );
        assert!(resolve("https://not-herder.example/#/session/codex%3Anative-owned").is_err());
        assert!(
            authorize_reference(
                &identity("bob"),
                &f.policy,
                &f.policy.instance,
                "codex:native-owned"
            )
            .is_err()
        );
    }
    #[test]
    fn opaque_native_ids_are_not_percent_decoded() {
        let f = Fixture::new();
        f.create("alice", "percent-owned", &f.policy.instance, "native%id");
        assert!(
            authorize_reference(
                &identity("alice"),
                &f.policy,
                &f.policy.instance,
                "native%id"
            )
            .is_ok()
        );
    }
    #[test]
    fn messages_resolve_an_exact_registered_native_session_id_without_adoption() {
        let f = Fixture::new();
        f.own();
        f.create(
            "alice",
            "owned-ses",
            &f.policy.instance,
            "ses_e24e15569ffeFe7Jwln5mtFqu3",
        );
        let request = catalog::Request::Session(catalog::Session::Messages {
            session_ref: "ses_e24e15569ffeFe7Jwln5mtFqu3".into(),
            cursor: None,
        });
        let result = payload(f.invoke(request, |method, params| {
            assert_eq!(method, "getSessionMessages");
            assert_eq!(
                params,
                json!({"id": "ses_e24e15569ffeFe7Jwln5mtFqu3", "limit": 200})
            );
            Ok(json!([{"id":"message-1","role":"user","text":"native read"}]))
        }));
        assert_eq!(result["session_ref"], "owned-ses");
        assert_eq!(
            result["requested_reference"],
            "ses_e24e15569ffeFe7Jwln5mtFqu3"
        );
        assert_eq!(result["reference_kind"], "native_session_id");
        assert_eq!(
            result["native_session_id"],
            "ses_e24e15569ffeFe7Jwln5mtFqu3"
        );
        assert_eq!(result["page"]["messages"][0]["text"], "native read");
    }
    #[test]
    fn incomplete_or_malformed_export_is_not_silently_repaired() {
        for s in ["", "AA==", "AAA=", "/wAB", "YWJj"] {
            assert!(valid_base64(s), "{s}");
        }
        for s in ["A", "A===", "AB==", "AAB=", "AA=A", "====", "éé", "AA\n="] {
            assert!(!valid_base64(s), "{s}");
        }
        let mut bad = raw();
        bad.as_object_mut().unwrap().remove("complete");
        assert_eq!(validate_raw(&bad).unwrap_err(), "invalid_source_response");
        assert_eq!(
            validate_raw(&Value::Null).unwrap_err(),
            "source_unavailable"
        );
    }
    #[test]
    fn empty_registry_and_unsupported_cursor_never_fetch_native() {
        let f = Fixture::new();
        assert_eq!(payload(f.invoke(sessions(), never))["sessions"], json!([]));
        assert_eq!(
            payload(f.invoke(
                catalog::Request::Discover(catalog::Discover::Projects { instance_ref: None }),
                never
            ))["projects"],
            json!([])
        );
        f.own();
        let request = catalog::Request::Session(catalog::Session::Recent {
            session_ref: "owned".into(),
            cursor: Some("foreign-cursor".into()),
        });
        assert_eq!(
            payload(f.invoke(request, never))["code"],
            "unsupported_cursor"
        );
    }
}
