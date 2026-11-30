//! Apply legacy stops to explicitly registered sessions in the selected staging authority.
use herder::{
    application::scoped_stop::ScopedAuthority,
    auth::identity::{
        Action, Caller, ConnectionIdentity, Grant, PrincipalId, PrivateResource, VerifiedPrincipal,
    },
    domain::address::{InstanceRef, NodeRef, SessionRef},
};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};

#[derive(Deserialize)]
struct Profile {
    database: PathBuf,
    gate: PathBuf,
    generation: String,
    owner: Owner,
}
#[derive(Deserialize)]
struct Owner {
    kind: String,
    node: String,
    instance: String,
    principal: String,
}

pub fn apply(copy: &Path, profile: &Path) -> Result<Value, &'static str> {
    let profile: Profile =
        serde_json::from_slice(&fs::read(profile).map_err(|_| "profile_unavailable")?)
            .map_err(|_| "invalid_profile")?;
    let data: Value = serde_json::from_slice(
        &fs::read(copy.join("human-stops.json")).map_err(|_| "source_unavailable")?,
    )
    .map_err(|_| "invalid_stop_file")?;
    if data["version"] != 1 {
        return Err("unsupported_version");
    }
    let rows = data["sessions"].as_array().ok_or("invalid_stop_file")?;
    let owner = profile.owner;
    let db = Connection::open_with_flags(&profile.database, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|_| "authority_unavailable")?;
    let authority =
        ScopedAuthority::new(profile.database, profile.gate, profile.generation.clone())
            .map_err(|_| "authority_unavailable")?;
    let instance = InstanceRef {
        node: NodeRef(owner.node),
        instance_id: owner.instance,
    };
    let principal = PrincipalId(owner.principal);
    let identity = ConnectionIdentity::new(
        Caller::Principal(VerifiedPrincipal {
            id: principal.clone(),
        }),
        None,
    );
    let mut applied = 0;
    let mut skipped = 0;
    let mut inactive = 0;
    for (index, row) in rows.iter().enumerate() {
        let apply_row = || {
            let stop: super::Stop =
                serde_json::from_value(row.clone()).map_err(|_| "invalid_record")?;
            if stop.harness != owner.kind {
                return Err("other_harness");
            }
            if !stop.active {
                return Ok(false);
            }
            if stop.stop.id.is_empty() || stop.stop.at.is_empty() {
                return Err("missing_evidence");
            }
            let reference: String = db.query_row(
                "SELECT b.session_ref FROM session_bindings b JOIN lineage l USING(session_ref) JOIN humanstop_sessions h USING(session_ref)
                 WHERE b.node_ref=?1 AND b.instance_id=?2 AND b.native_session_id=?3 AND l.creator_ref=?4 AND h.authority_generation=?5",
                params![instance.node.0,instance.instance_id,stop.id,principal.0,profile.generation], |r|r.get(0))
                .optional().map_err(|_| "binding_read_failed")?.ok_or("missing_binding")?;
            let session = SessionRef(reference.clone());
            let grants = [Grant {
                principal: principal.clone(),
                resource: PrivateResource::Session(session.clone()),
                action: Action::Write,
            }];
            let (address, _) = authority
                .resolve_session(&identity, &grants, &session, &instance)
                .map_err(|_| "binding_unavailable")?;
            if address.native_session_id != stop.id {
                return Err("binding_mismatch");
            }
            authority
                .stop(
                    &identity,
                    &grants,
                    &format!("session:{reference}"),
                    &stop.stop.id,
                    &stop.stop.at,
                )
                .map_err(|_| "hold_write_failed")?;
            Ok(true)
        };
        match apply_row() {
            Ok(true) => applied += 1,
            Ok(false) => inactive += 1,
            Err(reason) => {
                skipped += 1;
                eprintln!("{}", json!({"record":index,"skip":reason}));
            }
        }
    }
    Ok(json!({"applied":applied,"skipped":skipped,"inactive":inactive}))
}

/// Export durable session holds after the isolated Rust writer has stopped.
/// Keep unrelated legacy rows and their original provenance in the reverse copy.
pub fn reverse(copy: &Path, profile: &Path) -> Result<Value, &'static str> {
    use std::{io::Write, os::unix::fs::OpenOptionsExt};
    let profile: Profile =
        serde_json::from_slice(&fs::read(profile).map_err(|_| "profile_unavailable")?)
            .map_err(|_| "invalid_profile")?;
    let path = copy.join("human-stops.json");
    let original = fs::read(&path).map_err(|_| "source_unavailable")?;
    let mut data: Value = serde_json::from_slice(&original).map_err(|_| "invalid_stop_file")?;
    if data["version"] != 1 {
        return Err("unsupported_version");
    }
    let rows = data["sessions"].as_array_mut().ok_or("invalid_stop_file")?;
    let db = Connection::open_with_flags(&profile.database, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|_| "authority_unavailable")?;
    let mut stmt=db.prepare("SELECT b.native_session_id,h.reason,h.created_at,h.released_at FROM humanstop_holds h
        JOIN session_bindings b ON h.scope_ref='session:'||b.session_ref JOIN lineage l USING(session_ref)
        JOIN humanstop_sessions s USING(session_ref) JOIN humanstop_authority a ON a.singleton=1 AND a.generation=s.authority_generation
        WHERE b.node_ref=?1 AND b.instance_id=?2 AND l.creator_ref=?3 AND a.generation=?4").map_err(|_|"hold_read_failed")?;
    let holds = stmt
        .query_map(
            params![
                profile.owner.node,
                profile.owner.instance,
                profile.owner.principal,
                profile.generation
            ],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<String>>(3)?,
                ))
            },
        )
        .map_err(|_| "hold_read_failed")?;
    let mut exported = 0;
    for hold in holds {
        let (id, reason, at, released) = hold.map_err(|_| "hold_read_failed")?;
        let timestamp = |value: &str| {
            chrono::DateTime::parse_from_rfc3339(value)
                .map(|_| value.to_owned())
                .ok()
                .or_else(|| {
                    chrono::DateTime::from_timestamp_millis(value.parse().ok()?)
                        .map(|at| at.to_rfc3339())
                })
        };
        let Some(at) = timestamp(&at) else {
            eprintln!("skip: invalid hold timestamp");
            continue;
        };
        let released = match released {
            Some(value) => match timestamp(&value) {
                Some(at) => Some(at),
                None => {
                    eprintln!("skip: invalid release timestamp");
                    continue;
                }
            },
            None => None,
        };
        let existing = rows
            .iter_mut()
            .find(|r| r["harness"] == profile.owner.kind && r["id"] == id);
        let stop_id = super::digest(
            &serde_json::to_vec(&(&profile.generation, &id, &reason, &at))
                .map_err(|_| "invalid_evidence")?,
        );
        let mut new = json!({"harness":profile.owner.kind,"id":id,"ignoredStopIds":[]});
        let row = match existing {
            Some(row) => row,
            None => &mut new,
        };
        if row["stop"]["at"] != at || (row["stop"]["id"] != reason && row["stop"]["id"] != stop_id)
        {
            row["stop"] = json!({"id":stop_id,"at":at,"reason":reason});
        }
        row["active"] = json!(released.is_none());
        if let Some(when) = released {
            row["clearedAt"] = json!(when);
        } else if let Some(obj) = row.as_object_mut() {
            obj.remove("clearedAt");
            obj.remove("clearedBy");
        }
        if new.get("stop").is_some() {
            rows.push(new);
        }
        exported += 1;
    }
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .map_err(|_| "reverse_stage_failed")?;
    file.write_all(&serde_json::to_vec(&data).map_err(|_| "reverse_stage_failed")?)
        .and_then(|_| file.sync_all())
        .map_err(|_| "reverse_stage_failed")?;
    if fs::read(&path).map_err(|_| "source_unavailable")? != original {
        return Err("legacy_copy_changed");
    }
    fs::rename(tmp, &path).map_err(|_| "reverse_publish_failed")?;
    Ok(json!({"exported_holds":exported}))
}
