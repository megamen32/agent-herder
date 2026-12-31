use super::*;

// This query is a read-only hint. Recheck the child and parent grants before
// using either address. Unattributed roots require no adapter or gate call.
#[derive(Clone)]
pub(super) struct TrackedChild {
    pub(super) reference: String,
    pub(super) target: herder::mcp::catalog::DeliveryPeer,
    pub(super) parent: herder::mcp::catalog::DeliveryPeer,
    pub(super) completion: Option<CloudCompletion>,
}
pub(super) fn tracked_children(binding: &BoundOwner) -> Result<Vec<TrackedChild>, &'static str> {
    use herder::application::scoped_stop::attribution::AttributionRecord;
    let db = read_store(&binding.policy)?;
    let mut statement = db.prepare(
        "SELECT b.session_ref,s.value_json,b.native_session_id,
                s.scope=json_array('cloud-completion',b.session_ref) FROM session_bindings b
         JOIN lineage l ON l.session_ref=b.session_ref
         JOIN humanstop_sessions h ON h.session_ref=b.session_ref
         JOIN settings s ON (s.scope=json_array('attribution',b.session_ref) AND s.setting_key='created_by')
             OR s.scope=json_array('cloud-completion',b.session_ref)
         WHERE l.creator_ref=?1 AND b.node_ref=?2 AND b.instance_id=?3 AND h.authority_generation=?4"
    ).map_err(|_| "callback_store_unavailable")?;
    let rows = statement
        .query_map(
            rusqlite::params![
                binding.policy.principal.0,
                binding.instance.node.0,
                binding.instance.instance_id,
                binding.policy.generation
            ],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, bool>(3)?,
                ))
            },
        )
        .map_err(|_| "callback_store_unavailable")?;
    let rows = rows
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| "callback_store_unavailable")?;
    let enrolled_cloud_parents = rows
        .iter()
        .filter_map(|(reference, raw, _, explicit)| {
            if !explicit {
                return None;
            }
            let callback = serde_json::from_str::<CloudCompletion>(raw).ok()?;
            is_claude_web(&callback.sender).then(|| enrollment_key(reference, &callback.sender))
        })
        .collect::<HashSet<_>>();
    let mut result = Vec::new();
    let mut inputs = HashSet::new();
    for (reference, raw, native_session_id, explicit) in rows {

        let (parent, completion) = if explicit {
            let Ok(mut callback) = serde_json::from_str::<CloudCompletion>(&raw) else { continue };
            if !is_claude_web(&callback.sender) { continue; }
            if profiles::profile(&binding.harness).callback_inputs {
                use herder::adapters::ahap_opencode::chatgpt_callback::chatgpt_callback_input;
                let Some(input) = chatgpt_callback_input(&callback.turn_id) else { continue };
                if !inputs.insert((reference.clone(), input.clone(), callback.sender.clone())) { continue; }
                callback.turn_id = input;
            }
            (Some(callback.sender.clone()), Some(callback))
        } else {
            let creator = serde_json::from_str::<AttributionRecord>(&raw)
                .ok()
                .filter(|record| !record.callback_disabled)
                .and_then(|record| record.created_by_session);
            let creator = creator.filter(|parent| {
                !creator_has_enrolled_cloud_parent(&reference, parent, &enrolled_cloud_parents)
            });
            (creator, None)
        };
        if let Some(parent) = parent {
            result.push(TrackedChild {
                reference,
                parent,
                completion,
                target: herder::mcp::catalog::DeliveryPeer { native_session_id,
                    host_id: binding.instance.node.0.clone(), harness: binding.harness.clone() },
            });
        }
    }
    Ok(result)
}

type EnrolledCloudParentKey = (String, String, String, String);

fn enrollment_key(reference: &str, parent: &herder::mcp::catalog::DeliveryPeer) -> EnrolledCloudParentKey {
    (
        reference.to_owned(),
        parent.host_id.clone(),
        parent.harness.clone(),
        parent.native_session_id.clone(),
    )
}

fn creator_has_enrolled_cloud_parent(
    reference: &str,
    creator: &herder::mcp::catalog::DeliveryPeer,
    enrolled: &HashSet<EnrolledCloudParentKey>,
) -> bool {
    enrolled.contains(&enrollment_key(reference, creator))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creator_scan_skips_only_the_same_enrolled_cloud_parent() {
        let cloud = herder::mcp::catalog::DeliveryPeer {
            host_id: "claude-web".into(),
            harness: "claude".into(),
            native_session_id: "session_01abc".into(),
        };
        let enrolled = HashSet::from([enrollment_key("child-a", &cloud)]);
        assert!(creator_has_enrolled_cloud_parent("child-a", &cloud, &enrolled));
        assert!(!creator_has_enrolled_cloud_parent("child-b", &cloud, &enrolled));
        let other_turn = herder::mcp::catalog::DeliveryPeer {
            native_session_id: "session_other".into(),
            ..cloud.clone()
        };
        assert!(!creator_has_enrolled_cloud_parent("child-a", &other_turn, &enrolled));
    }
}

pub(super) fn cyclic<T: Eq + std::hash::Hash>(root: &T, parents: &std::collections::HashMap<T, T>) -> bool {
    let mut seen = std::collections::HashSet::new();
    let mut next = root;
    while let Some(parent) = parents.get(next) {
        if !seen.insert(next) {
            return true;
        }
        next = parent;
    }
    false
}

/// The parent as this owner already has it bound: a store read, no adapter call.
pub(super) fn bound_parent_route(
    binding: &BoundOwner,
    parent: &herder::mcp::catalog::DeliveryPeer,
) -> Result<(herder::domain::address::SessionRef, SessionAddress), &'static str> {
    if parent.host_id != binding.instance.node.0
        || !harness_serves(&binding.harness, &parent.harness)
    {
        return Err("parent_profile_mismatch");
    }
    authorize_reference(
        &binding.identity,
        &binding.policy,
        &binding.instance,
        &parent.native_session_id,
    )
    .map(|(reference, address, _)| (reference, address))
}

pub(super) fn callback_parent_route(
    binding: &BoundOwner,
    parent: &herder::mcp::catalog::DeliveryPeer,
    runtime: &tokio::runtime::Handle,
) -> Result<(herder::domain::address::SessionRef, SessionAddress), &'static str> {
    match bound_parent_route(binding, parent) {
        Err("parent_profile_mismatch") => return Err("parent_profile_mismatch"),
        Ok(route) => return Ok(route),
        Err(_) => {}
    }

    let digest = Sha256::digest(parent.native_session_id.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let request = herder::mcp::catalog::dispatch(
        "session_register",
        json!({
            "instance_ref": binding.instance.instance_id,
            "native_session_id": parent.native_session_id,
            "request_key": format!("callback-parent-register:{digest}")
        }),
    )
    .map_err(|_| "callback_parent_registration_unknown")?;
    let Some(result) = runtime.block_on(binding.server.panel_call(request)) else {
        return Err("callback_parent_registration_unknown");
    };
    if result.is_error == Some(true) {
        return Err("callback_parent_registration_unknown");
    }
    authorize_reference(
        &binding.identity,
        &binding.policy,
        &binding.instance,
        &parent.native_session_id,
    )
    .map(|(reference, address, _)| (reference, address))
}
