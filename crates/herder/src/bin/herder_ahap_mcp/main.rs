mod core;

use herder::adapters::ahap::{AhapClient, AhapConfig, AhapError};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io::{self, BufRead, Write},
    time::Duration,
};

use herder::compatibility::{self, AHAP};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    if herder::compatibility::print_version() {
        return Ok(());
    }
    let mut args = std::env::args().skip(1);
    let config_path = match args.next() {
        Some(flag) if flag == "--contract" && args.next().is_none() => {
            println!("{}", herder::adapters::ahap_contract::contract_document());
            return Ok(());
        }
        Some(flag) if flag == "--config" => args.next().ok_or("--config needs a path")?,
        Some(_) => return Err("usage: herder_ahap_mcp [--contract | --config PATH]".into()),
        None => std::env::var("HERDER_AHAP_MCP_CONFIG")?,
    };
    if args.next().is_some() {
        return Err("unexpected argument".into());
    }
    let config = core::parse_config(&std::fs::read_to_string(config_path)?)?;
    let mut clients: HashMap<String, AhapClient> = HashMap::new();
    let mut stdout = io::BufWriter::new(io::stdout().lock());
    let mut compatible = true;
    for line in io::stdin().lock().lines() {
        let line = line?;
        let request: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(_) => {
                writeln!(
                    stdout,
                    "{}",
                    json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"parse error"}})
                )?;
                stdout.flush()?;
                continue;
            }
        };
        let Some(id) = request.get("id") else {
            continue;
        };
        let method = request["method"].as_str().unwrap_or("");
        let response = match method {
            "initialize" => {
                let offered = request["params"]["capabilities"]["experimental"].get("agent-herder/ahap");
                compatible = offered.is_none_or(|value| compatibility::ahap_accepts(value["version"].as_str()));
                if compatible {
                    json!({"result":{"protocolVersion":core::protocol_version(request["params"]["protocolVersion"].as_str()),"capabilities":{"tools":{"listChanged":true},"experimental":{"agent-herder/ahap":{"version":AHAP}}},"serverInfo":{"name":"herder-ahap-mcp","version":herder::VERSION}}})
                } else {
                    json!({"error":{"code":-32602,"message":"Incompatible AHAP version: update this MCP client or the bridge so their AHAP majors match."}})
                }
            }
            "tools/list" | "tools/call" if !compatible => json!({"error":{"code":-32602,"message":"Initialize with a compatible AHAP major first."}}),
            "ping" => json!({"result":{}}),
            "tools/list" => {
                let methods: Vec<String> = clients
                    .values()
                    .flat_map(|c| {
                        let caps = c.capabilities();
                        caps["methods"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|x| x.as_str().map(str::to_owned))
                            .collect::<Vec<String>>()
                    })
                    .collect();
                let tools: Vec<Value> = core::tool_names(&methods).iter().map(|name| {
                    let schema = core::input_schema(name);
                    json!({"name":name,"description":format!("Call {name} on an AHAP adapter; pass AHAP parameters as additional fields"),"inputSchema":schema})
                }).collect();
                json!({"result":{"tools":tools}})
            }
            "tools/call" => {
                let name = request["params"]["name"].as_str().unwrap_or("");
                let args = request["params"]
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                let result = if name == "ahap_list_adapters" {
                    let mut adapters = Vec::new();
                    for a in &config.adapters {
                        if !clients.contains_key(&a.instance_id) {
                            let options = AhapConfig {
                                instance_id: a.instance_id.clone(),
                                harness: a.harness.clone(),
                                executable: a.executable.clone(),
                                args: a.args.clone(),
                                cwd: a.cwd.clone(),
                                env: a
                                    .env
                                    .iter()
                                    .filter(|(k, _)| k.as_str() != "AHAP_EVENT_DELIVERY")
                                    .map(|(k, v)| (k.clone(), v.clone()))
                                    .chain([("AHAP_EVENT_DELIVERY".into(), "poll".into())])
                                    .collect(),
                                timeout: Duration::from_secs(30),
                            };
                            match AhapClient::open_lazy_init(options) {
                                Ok(client) => {
                                    clients.insert(a.instance_id.clone(), client);
                                }
                                Err(e) => {
                                    adapters.push(json!({"instance_id":a.instance_id,"harness":a.harness,"error":error_text(&e)}));
                                    continue;
                                }
                            }
                        }
                        let client = &clients[&a.instance_id];
                        adapters.push(json!({"instance_id":a.instance_id,"harness":a.harness,"ahap_version":client.protocol_version(),"capabilities":*client.capabilities()}));
                    }
                    writeln!(
                        stdout,
                        "{}",
                        json!({"jsonrpc":"2.0","method":"notifications/tools/list_changed"})
                    )?;
                    Ok(json!(adapters))
                } else if let Some(ahap_method) = core::method(name) {
                    core::call_args(&args).and_then(|(instance, params)| {
                        let client = clients
                            .get(&instance)
                            .ok_or("adapter not initialized; call ahap_list_adapters first")?;
                        if !client.supports(ahap_method) {
                            return Err("adapter does not support this operation".into());
                        }
                        client.call(ahap_method, params).map_err(|e| error_text(&e))
                    })
                } else {
                    Err("unknown tool".into())
                };
                json!({"result":core::tool_result(result)})
            }
            _ => json!({"error":{"code":-32601,"message":"method not found"}}),
        };
        let mut response = response.as_object().cloned().unwrap();
        response.insert("jsonrpc".into(), json!("2.0"));
        response.insert("id".into(), id.clone());
        writeln!(stdout, "{}", Value::Object(response))?;
        stdout.flush()?;
    }
    Ok(())
}

fn error_text(error: &AhapError) -> String {
    match error {
        AhapError::OutcomeUnknown | AhapError::BrowserSendUnconfirmed(_) => {
            "OutcomeUnknown: operation may have happened; verify before retrying".into()
        }
        AhapError::Incompatible(message) => (*message).into(),
        AhapError::Initialization { cause, .. } if matches!(cause.as_ref(), AhapError::Incompatible(_)) => error_text(cause),
        AhapError::Initialization { .. } => "adapter initialization failed".into(),
        other => format!("AHAP error: {other:?}"),
    }
}
