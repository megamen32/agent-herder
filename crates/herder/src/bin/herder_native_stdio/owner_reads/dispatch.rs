use super::*;
use herder::application::session_search_budget::{self, SearchBudget};
use std::time::{Duration, Instant};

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
    if matches!(request, catalog::Request::Session(catalog::Session::PermissionStateForPanel { .. })) {
        use herder::application::scoped_stop::BoundedFreshRootCreate;
        let supported = adapter.instance() == instance
            && adapter.capabilities()["methods"].as_array()
                .is_some_and(|methods| methods.iter().any(|method| method == "getPermissionState"));
        return Some(permission_state::read(identity, policy, instance, request, supported, &|address| {
            adapter.owner_read("getPermissionState", json!({"id":address.native_session_id}))
                .map_err(|_| "source_unavailable")
        }));
    }
    if adapter.capabilities()["statusFromSession"] == true
        && let Some(result) = status_from_session(
            identity,
            request,
            policy,
            instance,
            &|method, params| {
                adapter.owner_read(method, params).map_err(|_| ReadFailure::Unavailable)
            },
        )
    {
        return Some(result);
    }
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
                return Err(ReadFailure::Identity);
            }
            let mut raw = if method == "listSessions" && matches!(request, catalog::Request::Sessions(catalog::Sessions::List { .. })) {
                adapter.owner_bounded_listing(params.clone())?
            } else {
                adapter.owner_read(method, params.clone())?
            };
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
        && !super::super::owner_enroll::profiles::profile(&policy.harness).cached_status
        && let Some(r) = result.as_mut()
        && r.is_error != Some(true)
        && let Some(value) = r.structured_content.take()
    {
        *r = CallToolResult::structured(owner_status::with_quota(value).await);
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
        if adapter.capabilities().pointer("/controlCapabilities/sessionAttachmentDeliveryV1") == Some(&Value::Bool(true)) {
            use herder::application::scoped_stop::BoundedFreshRootCreate;
            let declaration = (adapter.instance() == instance).then(|| value.pointer("/address/native_session_id").and_then(Value::as_str)).flatten()
                .and_then(|id| adapter.owner_read("getSession", json!({"id":id,"options":{"attachmentDeliveryOnly":true}})).ok()
                    .filter(|row| row["id"] == id)
                    .and_then(|row| row.pointer("/meta/attachmentDelivery").cloned()));
            // A missing or malformed explicit declaration must never turn into global support.
            value["attachment_delivery"] = declaration.unwrap_or(Value::Null);
        }
    }
    result
}

/// All metadata reads share one slice, which leaves time for FTS and the
/// final authorization pass even if a controller stalls.
fn metadata_budget() -> Option<SearchBudget> {
    session_search_budget::current().map(|b| b.capped_at(Instant::now() + Duration::from_secs(8)))
}

fn expired(budget: Option<&SearchBudget>) -> bool {
    budget.is_some_and(|b| b.remaining().is_none())
}

/// Native owners already have an exact-address transcript reader.
pub(in super::super) fn native_search(
    identity: &ConnectionIdentity,
    request: &catalog::Request,
    policy: &OwnerPolicy,
    workspace: &std::path::Path,
    read: impl Fn(&SessionAddress, Option<&SearchBudget>) -> Result<(Vec<u8>, &'static str), ReadError>,
    metadata: impl Fn(&SessionAddress, Option<&SearchBudget>) -> Result<Value, ReadError>,
) -> Option<CallToolResult> {
    native_search_with_metadata(identity, request, policy, workspace, read, &|corpus| {
        let budget = metadata_budget();
        let mut rows = Vec::new();
        let mut unavailable = false;
        for (session, address) in &corpus.sessions {
            if budget.as_ref().is_some_and(|b| b.remaining().is_none()) {
                break;
            }
            if authorize(identity, policy, &policy.instance, session)
                .ok()
                .as_ref()
                != Some(address)
            {
                continue;
            }
            // Missing observations already make search coverage partial.
            let row = match metadata(address, budget.as_ref()) {
                Ok(row) => row,
                Err(_) => {
                    unavailable = true;
                    continue;
                }
            };
            if row["id"] != address.native_session_id {
                return Err("source_unavailable");
            }
            rows.push(row);
        }
        if rows.is_empty() && unavailable && !expired(budget.as_ref()) {
            return Err("source_unavailable");
        }
        let registered = corpus.sessions.iter().map(|(_, a)| a.native_session_id.as_str()).collect();
        let rows = observe::rows_by_registered_id(&registered, &rows)?;
        Ok(SearchMetadata { rows, complete: true })
    })
}

/// Bulk inventory is an observation, not an authority. `handle` joins it to
/// the caller's registered corpus and rechecks the final bindings before use.
pub(in super::super) fn native_search_with_inventory(
    identity: &ConnectionIdentity,
    request: &catalog::Request,
    policy: &OwnerPolicy,
    workspace: &std::path::Path,
    read: impl Fn(&SessionAddress, Option<&SearchBudget>) -> Result<(Vec<u8>, &'static str), ReadError>,
    metadata: impl Fn(
        &std::collections::BTreeSet<String>,
        Option<&SearchBudget>,
    ) -> Result<(Vec<Value>, bool), ReadError>,
) -> Option<CallToolResult> {
    native_search_with_metadata(identity, request, policy, workspace, read, &|corpus| {
        let requested: std::collections::BTreeSet<_> = corpus.sessions
            .iter()
            .map(|(_, address)| address.native_session_id.clone())
            .collect();
        if requested.is_empty() {
            return Ok(SearchMetadata { rows: BTreeMap::new(), complete: true });
        }
        let budget = metadata_budget();
        let (rows, complete) = match metadata(&requested, budget.as_ref()) {
            Ok(observed) => observed,
            // A spent slice leaves the search partial, not failed.
            Err(_) if expired(budget.as_ref()) => (Vec::new(), false),
            Err(_) => return Err("source_unavailable"),
        };
        let registered = requested.iter().map(String::as_str).collect();
        let rows = observe::rows_by_registered_id(&registered, &rows)?;
        Ok(SearchMetadata { rows, complete })
    })
}

fn native_search_with_metadata(
    identity: &ConnectionIdentity,
    request: &catalog::Request,
    policy: &OwnerPolicy,
    workspace: &std::path::Path,
    read: impl Fn(&SessionAddress, Option<&SearchBudget>) -> Result<(Vec<u8>, &'static str), ReadError>,
    metadata: &impl Fn(&Corpus) -> ReadResult<SearchMetadata>,
) -> Option<CallToolResult> {
    if !matches!(request, catalog::Request::Search(_)) {
        return None;
    }
    handle_read::handle_with_search_metadata(
        identity,
        None,
        request,
        policy,
        &policy.instance,
        workspace,
        &|_, params| -> Result<Value, ReadError> {
            let caller = session_search_budget::current();
            let id = params["id"]
                .as_str()
                .ok_or_else(|| ReadError("missing native id".into()))?;
            let budget = caller.as_ref().map(|b| b.capped_at(Instant::now() + REFRESH_TIME));
            let (bytes, format) = read(&SessionAddress {
                instance: policy.instance.clone(),
                native_session_id: id.into(),
            }, budget.as_ref())?;
            Ok(
                json!({"bytes_base64":STANDARD.encode(bytes),"complete":true,"timestampCoverage":"native",
            "source":{"kind":"native","format":format,"location":id}}),
            )
        },
        metadata,
    )
}

pub(in super::super) fn error(code: &str) -> CallToolResult {
    let category = match code {
        "policy_unavailable:sqlite_busy" => Some("sqlite_busy"),
        "policy_unavailable:sqlite_interrupted" => Some("sqlite_interrupted"),
        "policy_unavailable:sqlite_storage" => Some("sqlite_storage"),
        "policy_unavailable:sqlite_query_or_schema" => Some("sqlite_query_or_schema"),
        _ => None,
    };
    let code = if category.is_some() { "policy_unavailable" } else { code };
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
        "invalid_time" => (
            "Не удалось прочитать начало или конец отрезка времени.",
            "from и to: дата (сутки UTC) или время с поясом; начало раньше конца.",
            "Пример: from=2026-12-13T09:09:00+03:00, to=2026-12-13T18:46:00+03:00.",
        ),
        "invalid_limit" => (
            "Недопустимое число результатов.",
            "limit от 1 до 20, а вместе с from или to до 200.",
            "Уменьшите limit или уберите его.",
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
    let mut reply = json!({"code":code,"effect":"none","message":message,
        "expected":expected,"correction":correction});
    if let Some(category) = category {
        reply["error"] = json!(category);
    }
    CallToolResult::structured_error(reply)
}

/// Indexed reads remain available even while the native adapter is offline.
pub(in super::super) fn indexed_call(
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
pub(in super::super) fn observation_revision(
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
pub(in super::super) fn observe_messages_at(
    identity: &ConnectionIdentity,
    policy: &OwnerPolicy,
    session: &SessionRef,
    rows: &[herder::search::observation::ObservedMessage],
    complete: bool,
    expected: &herder::search::messages::ObservationRevision,
) {
    let mut ordered;
    let rows = if super::super::owner_enroll::profiles::profile(&policy.harness).http_binding {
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
