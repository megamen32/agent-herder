//! MCP 2026-07-28 stdio binding for a single adapter profile.
use super::{
    connection::{Connection, Input, Observation, Step},
    *,
};
use crate::adapters::ahap_contract::mcp as binding;
use std::io::{self, Write};

enum Request {
    Ignore,
    Reply(Value),
    Tool(Value, String, Value),
}

fn parse(line: &[u8]) -> Request {
    let Ok(request) = serde_json::from_slice::<Value>(line) else {
        return Request::Reply(reply(Value::Null, Err(fault(-32700, "Parse error"))));
    };
    let id = request["id"].clone();
    let method = request["method"].as_str();
    if request["jsonrpc"] != "2.0"
        || method.is_none()
        || request.get("result").is_some()
        || request.get("error").is_some()
    {
        return Request::Reply(reply(Value::Null, Err(INVALID)));
    }
    if request.get("id").is_none() {
        // Only requests get replies; a cancelled read may already have completed.
        return Request::Ignore;
    }
    if !id
        .as_str()
        .is_some_and(|s| !s.is_empty() && s.len() <= 4096)
        && !id.is_i64()
        && !id.is_u64()
    {
        return Request::Reply(reply(Value::Null, Err(INVALID)));
    }
    let params = &request["params"];
    let meta = &params["_meta"];
    if meta[binding::VERSION_KEY] != binding::VERSION {
        return Request::Reply(json!({"jsonrpc":"2.0","id":id,"error":{
            "code":-32022,"message":"Unsupported protocol version",
            "data":{"supported":[binding::VERSION],"requested":meta[binding::VERSION_KEY].as_str().unwrap_or("")}
        }}));
    }
    if !meta[binding::CAPABILITIES_KEY].is_object() {
        return Request::Reply(reply(id, Err(PARAMS)));
    }
    match method.unwrap() {
        "ping" => Request::Reply(reply(id, Ok(json!({"resultType":"complete"})))),
        "server/discover" => Request::Reply(reply(
            id,
            Ok(json!({
                "resultType":"complete","ttlMs":0,"cacheScope":"private","supportedVersions":[binding::VERSION],
                "_meta":{"io.modelcontextprotocol/serverInfo":{"name":"herder-ahap","version":env!("CARGO_PKG_VERSION")}},
                "capabilities":{"tools":{}}
            })),
        )),
        "tools/list" if params.get("cursor").is_none() => {
            Request::Tool(id, String::new(), Value::Null)
        }
        "tools/list" => Request::Reply(reply(id, Err(PARAMS))),
        "tools/call" => {
            let arguments = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            match params["name"].as_str() {
                Some(name) if !name.is_empty() && arguments.is_object() => {
                    Request::Tool(id, name.to_owned(), arguments)
                }
                _ => Request::Reply(reply(id, Err(PARAMS))),
            }
        }
        _ => Request::Reply(reply(id, Err(UNKNOWN))),
    }
}

fn describe(profile: &Profile<'_>, arguments: &Value) -> Result<Value, Fault> {
    if arguments["harness"] != profile.harness || arguments["ahapVersion"] != "0.1" {
        return Err(PARAMS);
    }
    Ok(profile.initialize_result())
}

fn tool_response(mut frame: Value) -> Value {
    let (id, result) = (frame["id"].take(), frame["result"].take());
    if let Some(error) = frame.get_mut("error") {
        reply(id, Ok(binding::execution_error(error.take())))
    } else {
        reply(id, Ok(binding::complete(result)))
    }
}

fn bounded(mut frame: Value, limit: u64) -> io::Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec(&frame)?;
    if bytes.len() as u64 >= limit {
        if frame
            .get("result")
            .is_some_and(|r| r["resultType"] == "complete")
        {
            // Keep the historical AHAP outcome in tool-error metadata, not on
            // the MCP JSON-RPC error code plane.
            let error = json!({"code":-32001,"message":"Frame too large"});
            bytes = serde_json::to_vec(&reply(
                frame["id"].take(),
                Ok(binding::execution_error(error)),
            ))?;
        } else {
            bytes = serde_json::to_vec(&reply(
                frame["id"].take(),
                Err(fault(-32603, "Frame too large")),
            ))?;
        }
    }
    if bytes.len() as u64 >= limit {
        return Err(io::ErrorKind::InvalidData.into());
    }
    bytes.push(b'\n');
    Ok(bytes)
}

/// Decide the next MCP step from the input and in-memory connection state.
fn transition(
    profile: &Profile<'_>,
    connection: &mut Connection,
    input: Input,
) -> io::Result<Step> {
    let line = match input {
        event @ Input::Event(_) => {
            // In MCP poll mode, the existing bounded queue owns all events.
            let _ = connection.step(profile, event);
            return Ok(Step::Ignore);
        }
        Input::Request(line) => line,
    };
    if line.len() > stdio::MAX as usize || !line.ends_with(b"\n") {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(match parse(&line) {
        Request::Ignore => Step::Ignore,
        Request::Reply(frame) => Step::Emit(frame),
        Request::Tool(id, name, _) if name.is_empty() => {
            let tools = std::iter::once(binding::describe_tool())
                .chain(profile.methods.iter().map(|spec| binding::tool(spec)))
                .collect::<Vec<_>>();
            Step::Emit(reply(id, Ok(json!({"resultType":"complete","ttlMs":0,"cacheScope":"private","tools":tools}))))
        }
        Request::Tool(id, name, args) if name == binding::DESCRIBE => {
            Step::Emit(reply(id, describe(profile, &args).map(binding::complete)))
        }
        Request::Tool(id, name, args) => match profile.methods.iter().find(|spec| spec.tool == name) {
            None => Step::Emit(reply(id, Err(PARAMS))),
            Some(spec) => match connection.request(profile, id, spec.name, args) {
                Step::Emit(frame) => Step::Emit(tool_response(frame)),
                step => step,
            },
        },
    })
}

pub fn serve(
    profile: &Profile<'_>,
    inputs: impl IntoIterator<Item = io::Result<Input>>,
    mut output: impl Write,
    mut invoke: impl FnMut(&Call) -> Observation,
) -> io::Result<()> {
    let mut connection = Connection::mcp(profile);
    for input in inputs {
        let frame = match transition(profile, &mut connection, input?)? {
            Step::Ignore => continue,
            Step::Emit(frame) => frame,
            Step::Invoke(id, call) => {
                let observation = invoke(&call);
                tool_response(connection.complete(profile, id, call, observation))
            }
        };
        output.write_all(&bounded(frame, stdio::MAX)?)?;
        output.flush()?;
        if connection.closed() {
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
