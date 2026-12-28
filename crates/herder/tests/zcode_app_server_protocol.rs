use herder::adapters::zcode::app_server::{
    HelloAck, InitializeResult, ZcodeAppServer, decode_frame, decode_hello_ack, encode_request,
};
use serde_json::json;
use std::fs;
#[path = "../src/bin/herder_native_stdio/test_support.rs"]
mod test_support;

fn app_server_fixture_script() -> &'static str {
    r##"#!/usr/bin/python3
import json
import struct
import sys

def read_exact(size):
    value = b""
    while len(value) < size:
        chunk = sys.stdin.buffer.read(size - len(value))
        if not chunk:
            raise SystemExit("fixture stdin closed")
        value += chunk
    return value

def read_varint(data, offset):
    value = 0
    shift = 0
    while True:
        byte = data[offset]
        offset += 1
        value |= (byte & 127) << shift
        if byte < 128:
            return value, offset
        shift += 7

def read_v(data, offset):
    kind = data[offset]
    offset += 1
    if kind == 1:
        length, offset = read_varint(data, offset)
        return data[offset:offset + length].decode(), offset + length
    if kind == 4:
        length, offset = read_varint(data, offset)
        values = []
        for _ in range(length):
            value, offset = read_v(data, offset)
            values.append(value)
        return values, offset
    if kind == 5:
        length, offset = read_varint(data, offset)
        return json.loads(data[offset:offset + length]), offset + length
    if kind == 6:
        return read_varint(data, offset)
    raise SystemExit(f"unsupported fixture value type {kind}")

def varint(value):
    result = bytearray()
    while value >= 128:
        result.append((value & 127) | 128)
        value >>= 7
    result.append(value)
    return bytes(result)

def encode(value):
    if isinstance(value, str):
        raw = value.encode()
        return b"\x01" + varint(len(raw)) + raw
    if isinstance(value, list):
        return b"\x04" + varint(len(value)) + b"".join(encode(item) for item in value)
    if isinstance(value, int) and value >= 0:
        return b"\x06" + varint(value)
    raw = json.dumps(value, separators=(",", ":")).encode()
    return b"\x05" + varint(len(raw)) + raw

def send_response(request_id, payload):
    body = encode([201, request_id]) + encode(payload)
    sys.stdout.buffer.write(b"\x01" + b"\x00" * 8 + struct.pack(">I", len(body)) + body)
    sys.stdout.buffer.flush()

print(json.dumps({"type": "zcode-hello", "version": "4.1.2"}), flush=True)
# The text layer would read ahead and swallow a request sent right after the ack.
ack = json.loads(sys.stdin.buffer.readline())
if ack.get("type") != "zcode-hello-ack" or not ack.get("version") or not ack.get("clientId"):
    raise SystemExit(f"invalid hello ack: {ack}")

while True:
    prefix = read_exact(13)
    if prefix[0] != 1:
        raise SystemExit("invalid protocol envelope")
    body = read_exact(struct.unpack(">I", prefix[9:13])[0])
    header, offset = read_v(body, 0)
    args, offset = read_v(body, offset)
    if offset != len(body) or header[0] != 100 or header[2] != "zcode-agent":
        raise SystemExit(f"invalid request: {header} {args}")
    if not isinstance(args, list):
        raise SystemExit(f"request args must be wrapped array: {args}")
    if header[3] == "initialize":
        if args[0] != {"workspacePath": "/fixture/workspace", "workspaceIdentity": "/fixture/workspace", "workspaceKey": "/fixture/workspace"}:
            raise SystemExit(f"wrong initialize args: {args}")
        send_response(header[1], {"available": False, "reason": "fixture provider unavailable"})
    elif header[3] == "listSessions":
        expected = {"workspacePath": "/fixture/workspace", "workspaceIdentity": "/fixture/workspace", "workspaceKey": "/fixture/workspace", "includeArchived": False, "limit": 200}
        if args[0] != expected:
            raise SystemExit(f"wrong listSessions args: {args}")
        send_response(header[1], [{"sessionId": "fixture-session", "workspacePath": "/fixture/workspace"}])
        break
    else:
        raise SystemExit(f"unexpected method: {header[3]}")
"##
}

#[test]
fn app_server_protocol_round_trip_keeps_request_and_session_identity() {
    let hello = br#"{"type":"zcode-hello-ack","version":"4.1.2"}"#;
    assert_eq!(
        decode_hello_ack(hello).unwrap(),
        HelloAck {
            version: "4.1.2".into()
        }
    );

    let frame = encode_request(
        7,
        "zcode-agent",
        "listSessions",
        json!([{
            "workspacePath": "/home/roomhacker/PycharmProjects/TelegramAuto"
        }]),
    )
    .unwrap();
    let decoded = decode_frame(&frame).unwrap();
    assert_eq!(decoded.header[0], json!(100));
    assert_eq!(decoded.header[1], json!(7));
    assert_eq!(decoded.header[3], json!("listSessions"));
    assert_eq!(
        decoded.payload[0]["workspacePath"],
        json!("/home/roomhacker/PycharmProjects/TelegramAuto")
    );
}

#[tokio::test]
async fn app_server_fixture_completes_handshake_initialize_and_lists_target_session() {
    let root = tempfile::tempdir().unwrap();
    let fixture = root.path().join("zcode-app-server-fixture");
    test_support::write_executable(&fixture, app_server_fixture_script());
    let mut client = ZcodeAppServer::spawn(&fixture, &[]).await.unwrap();
    let initialize = client.initialize("/fixture/workspace").await.unwrap();
    assert_eq!(
        initialize,
        InitializeResult {
            available: false,
            reason: Some("fixture provider unavailable".into()),
        }
    );
    let sessions = client.list_sessions().await.unwrap();
    assert!(
        sessions
            .iter()
            .any(|session| { session["sessionId"] == "fixture-session" })
    );
}
