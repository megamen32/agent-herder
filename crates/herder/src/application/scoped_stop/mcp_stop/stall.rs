use super::{GateError, latest_input};
use crate::application::{
    human_request::{Scope, Store},
    reconcile::ReceiptBinding,
    scoped_stop::wait_sources::stop_epochs,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::json;

fn fence(
    c: &Connection,
    principal: &str,
    target: &str,
    generation: &str,
) -> Result<String, GateError> {
    let epochs = stop_epochs(c, target).map_err(|_| GateError::Store)?;
    let input = latest_input(c, target)?.ok_or(GateError::Invalid)?;
    Ok(json!([principal, target, generation, epochs, input.0]).to_string())
}

pub(super) fn pin(
    c: &Connection,
    b: &ReceiptBinding<'_>,
    generation: &str,
    key: &str,
    now: &str,
) -> Result<(), GateError> {
    let value = fence(c, b.principal, b.target_ref, generation)?;
    c.execute("INSERT INTO settings(scope,setting_key,value_json,revision,updated_at) VALUES('stall:fence',?1,?2,1,?3) ON CONFLICT DO NOTHING",params![key,value,now]).map_err(|_|GateError::Store)?;
    let same: bool = c
        .query_row(
            "SELECT value_json=?2 FROM settings WHERE scope='stall:fence' AND setting_key=?1",
            params![key, value],
            |r| r.get(0),
        )
        .map_err(|_| GateError::Store)?;
    if !same {
        return Err(GateError::Unavailable);
    }
    Ok(())
}

pub(crate) fn registered(
    c: &Connection,
    principal: &str,
    target: &str,
    key: &str,
) -> Result<bool, GateError> {
    if !key.starts_with("stall-continue:") {
        return Ok(false);
    }
    c.query_row(
        "SELECT EXISTS(SELECT 1 FROM settings WHERE scope='stall:fence' AND setting_key=?1
        AND json_extract(value_json,'$[0]')=?2 AND json_extract(value_json,'$[1]')=?3)",
        params![key, principal, target],
        |r| r.get(0),
    )
    .map_err(|_| GateError::Store)
}

pub(crate) fn cancelled(
    c: &Connection,
    principal: &str,
    target: &str,
    key: &str,
) -> Result<bool, GateError> {
    if !registered(c, principal, target, key)? {
        return Ok(false);
    }
    let (generation,instance,native_session_id):(String,String,String)=c.query_row(
        "SELECT s.scope_generation,b.instance_id,b.native_session_id
         FROM humanstop_sessions s JOIN session_bindings b USING(session_ref) WHERE s.session_ref=?1",
        [target],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))
    ).map_err(|_|GateError::Store)?;
    let expected = fence(c, principal, target, &generation)?;
    let valid: Option<bool> = c
        .query_row(
            "SELECT value_json=?2 AND EXISTS(SELECT 1 FROM settings WHERE scope='stall:interrupt'
         AND setting_key=?1 AND json_extract(value_json,'$.intent')=json_extract(?2,'$[4]') AND json_extract(value_json,'$.state')='acknowledged')
         FROM settings WHERE scope='stall:fence' AND setting_key=?1",
            params![key, expected],
            |r| r.get(0),
        )
        .optional()
        .map_err(|_| GateError::Store)?;
    if valid != Some(true) {
        return Ok(true);
    }
    let scope = Scope {
        generation,
        instance,
        native_session_id,
        principal: principal.into(),
        session_ref: target.into(),
    };
    let path = std::path::Path::new(c.path().ok_or(GateError::Store)?)
        .with_extension("human-requests.sqlite");
    Store::open(&path)
        .and_then(|store| store.has_outstanding(&scope))
        .map_err(|_| GateError::Store)
}
