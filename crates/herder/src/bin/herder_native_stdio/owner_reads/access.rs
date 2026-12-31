use super::*;

pub(in super::super) fn authorize(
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

pub(in super::super) fn export_lineage(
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

pub(in super::super) fn decode_reference(value: &str) -> Option<String> {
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

pub(in super::super) fn native_reference(
    supplied: &str,
    policy: &OwnerPolicy,
    instance: &InstanceRef,
) -> Option<String> {
    let mut required_harness = None;
    use herder::application::claude_web_parent::{cloud_channel, cloud_wait_session, owns_cloud_host};
    if let Some(id) = cloud_channel(supplied).or_else(|| cloud_wait_session(supplied)) {
        return owns_cloud_host(&policy.harness, "claude-web").then(|| id.to_owned());
    }
    use super::super::owner_enroll::profiles;
    let value = if supplied.starts_with(profiles::THREAD_LINK) {
        let url = reqwest::Url::parse(supplied).ok()?;
        if url.host_str()? != "threads" {
            return None;
        }
        for (key, host) in url.query_pairs() {
            if key == "hostId"
                && !super::super::owner_multi::canonical_host_id(&host)
                    .eq_ignore_ascii_case(super::super::owner_multi::canonical_host_id(&instance.node.0))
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
    let (harness, id) = split_native_reference(&value, &policy.harness);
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

fn split_native_reference<'a>(value: &'a str, owner: &str) -> (Option<&'a str>, &'a str) {
    use herder::adapters::profiles::{profile, valid_harness_id};
    match value.split_once("::") {
        Some((harness, id)) if valid_harness_id(harness) => (Some(harness), id),
        _ => match value.split_once(':') {
            Some((harness, id)) if (harness == owner && !id.contains(':')) || profile(harness).reference => (Some(harness), id),
            _ => (None, value),
        },
    }
}

#[test]
fn native_references_accept_new_harnesses_without_losing_the_prefix() {
    for (given, expected) in [
        ("raw-id", (None, "raw-id")),
        ("new-worker:raw-id", (Some("new-worker"), "raw-id")),
        ("new-worker::raw-id", (Some("new-worker"), "raw-id")),
        ("another-worker::raw-id", (Some("another-worker"), "raw-id")),
        ("acp:profile:native", (None, "acp:profile:native")),
    ] {
        assert_eq!(split_native_reference(given, "new-worker"), expected, "{given}");
    }
}

/// An opaque native ID can look like a foreign address. Never decode that
/// spelling on fallback: only its exact principal-scoped binding can match.
fn opaque_double_colon_key(supplied: &str) -> Option<String> {
    let (prefix, _) = supplied.split_once("::")?;
    (herder::adapters::profiles::valid_harness_id(prefix)
        && supplied.len() <= 4096
        && !supplied.chars().any(char::is_control))
        .then(|| supplied.to_owned())
}

#[test]
fn raw_double_colon_lookup_does_not_unwrap_links_or_encoded_addresses() {
    assert_eq!(opaque_double_colon_key("tenant::thread").as_deref(), Some("tenant::thread"));
    for input in ["tenant%3A%3Athread", "https://foreign.example/#tenant::thread", "tenant::a\n"] {
        assert_eq!(opaque_double_colon_key(input), None);
    }
}

/// Resolve either the durable Herder reference or the exact native session ID
/// that is already bound to it. Native IDs are never adopted from adapter
/// discovery: the lookup is restricted to this owner principal, instance and
/// authority generation, then the normal session grant is applied to the
/// resulting durable reference.
pub(in super::super) fn authorize_reference(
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
    // A browser chat binds its id as given (`chatgpt::draft%3A…`); the decoded
    // form below drops the harness and the encoding, so both are looked up.
    let stored = supplied;
    let supplied = native_reference(supplied, policy, instance)
        .or_else(|| opaque_double_colon_key(supplied))
        .ok_or(direct_error)?;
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
            "SELECT b.session_ref FROM session_bindings b JOIN lineage l ON l.session_ref=b.session_ref JOIN humanstop_sessions h ON h.session_ref=b.session_ref WHERE b.native_session_id IN (?1, ?6) AND b.node_ref=?2 AND b.instance_id=?3 AND l.creator_ref=?4 AND h.authority_generation=?5 ORDER BY b.session_ref LIMIT 2",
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
                stored,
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
    if address.native_session_id != supplied && address.native_session_id != stored {
        return Err("scope_unavailable");
    }
    Ok((session, address, true))
}

pub(in super::super) fn session_read_grant(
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
