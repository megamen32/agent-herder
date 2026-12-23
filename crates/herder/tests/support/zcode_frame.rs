//! Native frame codec of the fake ZCode server: the wire format of `adapters/zcode/connection.rs`.
#![allow(dead_code)]

use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;

fn varint(mut value: u64, out: &mut Vec<u8>) {
    while value >= 0x80 {
        out.push((value as u8 & 0x7f) | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

fn encode(value: &Value, out: &mut Vec<u8>) {
    match value {
        Value::Array(items) => {
            out.push(4);
            varint(items.len() as u64, out);
            for item in items {
                encode(item, out);
            }
        }
        Value::String(text) => {
            out.push(1);
            varint(text.len() as u64, out);
            out.extend(text.as_bytes());
        }
        Value::Number(n) if n.as_u64().is_some() => {
            out.push(6);
            varint(n.as_u64().unwrap_or_default(), out);
        }
        other => {
            let bytes = serde_json::to_vec(other).unwrap();
            out.push(5);
            varint(bytes.len() as u64, out);
            out.extend(bytes);
        }
    }
}

/// One framed message: `[kind, id]` header, then the payload.
pub fn frame(kind: u64, id: u64, payload: &Value) -> Message {
    let mut body = Vec::new();
    encode(&json!([kind, id]), &mut body);
    encode(payload, &mut body);
    let mut bytes = vec![0; 13];
    bytes[0] = 1;
    bytes[9..13].copy_from_slice(&(body.len() as u32).to_be_bytes());
    bytes.extend(body);
    Message::Binary(bytes.into())
}

fn take_varint(bytes: &[u8], cursor: &mut usize) -> Option<u64> {
    let mut value = 0u64;
    let mut shift = 0;
    loop {
        let byte = *bytes.get(*cursor)?;
        *cursor += 1;
        value |= u64::from(byte & 0x7f).checked_shl(shift)?;
        if byte & 0x80 == 0 {
            return Some(value);
        }
        shift += 7;
    }
}

fn read_value(bytes: &[u8], cursor: &mut usize) -> Option<Value> {
    let kind = *bytes.get(*cursor)?;
    *cursor += 1;
    match kind {
        0 => Some(Value::Null),
        4 => {
            let count = take_varint(bytes, cursor)?;
            (0..count)
                .map(|_| read_value(bytes, cursor))
                .collect::<Option<Vec<_>>>()
                .map(Value::Array)
        }
        1 | 5 => {
            let length = take_varint(bytes, cursor)? as usize;
            let slice = bytes.get(*cursor..cursor.checked_add(length)?)?;
            *cursor += length;
            if kind == 1 {
                String::from_utf8(slice.to_vec()).ok().map(Value::String)
            } else {
                serde_json::from_slice(slice).ok()
            }
        }
        6 => take_varint(bytes, cursor).map(Value::from),
        _ => None,
    }
}

/// Header and payload of one client frame.
pub fn decode(bytes: &[u8]) -> Option<(Vec<Value>, Value)> {
    if bytes.len() < 13 || bytes[0] != 1 {
        return None;
    }
    let length = u32::from_be_bytes(bytes[9..13].try_into().ok()?) as usize;
    if bytes.len() != 13 + length {
        return None;
    }
    let mut cursor = 13;
    let Value::Array(header) = read_value(bytes, &mut cursor)? else {
        return None;
    };
    let payload = read_value(bytes, &mut cursor)?;
    (cursor == bytes.len()).then_some((header, payload))
}
