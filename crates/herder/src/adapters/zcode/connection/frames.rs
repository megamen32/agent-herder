//! Pure routing of one inbound native frame while an RPC is in flight: a keepalive,
//! a listener payload that must be kept for `next_fire`, or the reply to the request.
use super::ZcodeConnectionError;
use serde_json::Value;

const KEEPALIVE: u64 = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Frame {
    /// Not for this request: a keepalive or a reply to another request.
    Ignore,
    /// Listener payload for this listen id. Kept, never discarded.
    Fire(u64),
    /// Reply to the request in flight, with its message type.
    Reply(u64),
}

/// `header` is `[type, id, ...]`. Listener payloads (`fire_type`) carry the listen id
/// in the second slot; replies carry the request id there.
pub fn route(header: &[Value], request_id: u64, fire_type: u64) -> Result<Frame, ZcodeConnectionError> {
    let message_type = header
        .first()
        .and_then(Value::as_u64)
        .ok_or(ZcodeConnectionError::ProtocolError)?;
    if message_type == KEEPALIVE {
        return Ok(Frame::Ignore);
    }
    let id = header
        .get(1)
        .and_then(Value::as_u64)
        .ok_or(ZcodeConnectionError::ProtocolError)?;
    Ok(match message_type {
        kind if kind == fire_type => Frame::Fire(id),
        _ if id != request_id => Frame::Ignore,
        _ => Frame::Reply(message_type),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn route_table_keeps_listener_payloads_across_requests() {
        let cases: Vec<(Value, u64, Result<Frame, ZcodeConnectionError>)> = vec![
            (json!([200, 0]), 1, Ok(Frame::Ignore)),
            (json!([204, 7]), 1, Ok(Frame::Fire(7))),
            (json!([204, 1]), 1, Ok(Frame::Fire(1))),
            (json!([201, 1]), 1, Ok(Frame::Reply(201))),
            (json!([202, 1]), 1, Ok(Frame::Reply(202))),
            (json!([201, 2]), 1, Ok(Frame::Ignore)),
            (json!([]), 1, Err(ZcodeConnectionError::ProtocolError)),
            (json!([201]), 1, Err(ZcodeConnectionError::ProtocolError)),
            (json!([204]), 1, Err(ZcodeConnectionError::ProtocolError)),
        ];
        for (header, request_id, expected) in cases {
            let header = header.as_array().cloned().unwrap_or_default();
            assert_eq!(route(&header, request_id, 204), expected, "{header:?} request {request_id}");
        }
    }
}
