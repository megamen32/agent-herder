use super::ahap_dispatch::{Call, Fault, Profile, stdio};
use super::fast_agent::{blocked_inventory_path, inventory, project_history};
use crate::application::models::fast_agent_config;
use serde_json::{Value, json};
use std::{collections::HashMap, env, fs, io, path::{Path, PathBuf}};
mod runtime;
use runtime::*;

const FAILED: Fault = Fault { code: -32000, message: "Fast Agent unavailable", data: None };
fn methods(enabled: bool) -> Vec<&'static str> {
    let mut names = vec!["init", "listSessions", "getSession", "getSessionMessages", "listModels", "readModelCatalog"];
    if enabled && local_execution_supported() {
        names.extend(["createSession", "resumeSession", "sendMessage", "stopSession"])
    }
    names
}
fn catalog(live: &Value, config: &Value, ids: bool) -> Value {
    let rows = live.as_array().into_iter().flatten();
    let mut models: Vec<_> = rows
        .filter(|r| r["key_status"] == "available")
        .filter_map(|r| r["expanded"].as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_owned).collect();
    let source = if models.is_empty() {
        models = fast_agent_config(config).into_iter().map(|m| m.id).collect();
        "config"
    } else {
        "live"
    };
    let mut seen = std::collections::HashSet::new();
    models.retain(|m| !m.is_empty() && seen.insert(m.clone()));
    if ids { json!(models) } else { json!({"source":source,"models":models.iter().map(|m|json!({"id":m})).collect::<Vec<_>>()}) }
}
struct State {
    home: PathBuf,
    cwd: PathBuf,
    host: String,
    bin: Option<PathBuf>,
    jobs: HashMap<String, Job>,
}
fn session(s: &Value, dir: &Path, msgs: &[Value], host: &str, cwd: &Path, owned: bool, active: bool, error: Option<&str>) -> Value {
    let id = s["session_id"].as_str().unwrap_or_default();
    let m = &s["metadata"];
    let x = &m["extras"];
    let c = &s["continuation"];
    let agents = &c["agents"];
    let archived = [s, m, x].iter().any(|o| o["archived"] == true)
        || dir.iter().any(|p| matches!(p.to_str(), Some("archive" | "archived" | ".archive" | ".archived")));
    let managed = x["herderManaged"] == true || x["healthRecovery"].is_boolean();
    let writable = owned
        && managed
        && !archived
        && dir.file_name() == Some(id.as_ref())
        && !id.is_empty()
        && !id.starts_with('-')
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b));
    let execution = &s["execution"]["status"];
    let status = match execution.as_str() {
        _ if active => "running",
        _ if error.is_some() => "error",
        Some("active" | "running") => "running",
        Some("failed" | "error") => "error",
        Some("waiting" | "needs_input") => "needs_input",
        Some("completed" | "stopped") => "stopped",
        _ => "idle",
    };
    let requested = x["model"].as_str();
    let model = s["model"]
        .as_str()
        .or(agents[c["active_agent"].as_str().unwrap_or_default()]["model"].as_str())
        .or_else(|| agents.as_object()?.values().find_map(|a| a["model"].as_str()))
        .or(requested)
        .or(m["model"].as_str());
    let model = requested.filter(|r| r.starts_with("anthropic.MiniMax-") && r.strip_prefix("anthropic.") == model).or(model);
    let title = m["title"].as_str().or(m["label"].as_str()).or(m["first_user_preview"].as_str()).unwrap_or(id);
    let usage = &s["analysis"]["usage_summary"];
    let mut row = json!({"id":format!("fast-agent:{id}"),"harness":"fast-agent","hostId":host,"status":status,
        "title":title.chars().take(240).collect::<String>(),"needsPermission":status=="needs_input",
        "cwd":c["cwd"].as_str().or(m["cwd"].as_str()).unwrap_or(cwd.to_str().unwrap_or("/")),
        "lastActivity":s["last_activity"].as_str().or(s["created_at"].as_str()).unwrap_or("1970-01-01T00:00:00Z"),
        "messageCount":msgs.len(),"model":model,"lastMessage":msgs.iter().rev().filter_map(|v|v["text"].as_str()).find(|t|!t.is_empty()).map(|t|t.chars().take(300).collect::<String>()),
        "meta":{"nativeSessionId":id,"source":"fast-agent-persisted-home","sessionDirectory":dir,"createdAt":s["created_at"],
            "readOnly":!writable,"archived":archived,"healthRecovery":x["healthRecovery"]==true,"herderManaged":managed,
            "executionStatus":execution,"input_tokens":usage["prompt_tokens"],"output_tokens":usage["completion_tokens"],"total_tokens":usage["total_tokens"]}});
    if let Some(text) = error {
        row["meta"]["lastError"] = json!(text)
    }
    row.as_object_mut().unwrap().retain(|_, v| !v.is_null());
    row
}
impl State {
    fn runtime_enabled(&self)->bool {local_execution_supported() && self.bin.is_some()}
    fn rows(&self, filter: Option<&str>) -> Result<Vec<(Value, Vec<Value>)>, Fault> {
        if !self.home.join("sessions").try_exists().map_err(|_| FAILED)? {
            return Ok(vec![]);
        }
        let (records, partial) = inventory(&self.home, filter).map_err(|_| FAILED)?;
        if partial && self.runtime_enabled() {
            return Err(FAILED);
        }
        let mut rows = vec![];
        for (id, record) in records {
            let Some((dir, s, h)) = record else { continue };
            let mut messages = project_history(&id, &h).map_err(|_| FAILED)?;
            let path = dir.join("herder-execution.json");
            let receipt =
                (!blocked_inventory_path(&path)).then(|| fs::read(path).ok()).flatten().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).unwrap_or_default();
            let active = self.jobs.contains_key(&id);
            let error = receipt["error"].as_str().filter(|_| !active).map(explanation);
            if let Some(text) = &error {
                messages.push(json!({"id":format!("{id}:error"),"role":"assistant","text":text,"parts":[{"type":"text","text":text}]}))
            }
            let row = session(&s, dir.strip_prefix(&self.home).unwrap(), &messages, &self.host, &self.cwd, self.runtime_enabled(), active, error.as_deref());
            rows.push((row, messages));
        }
        Ok(rows)
    }
    fn invoke(&mut self, call: &Call) -> Result<Value, Fault> {
        self.jobs.retain(|_, j| !j.finished());
        let p = &call.params;
        let opts = p.options.as_ref().unwrap_or(&Value::Null);
        let key = p.id.as_deref().unwrap_or_default();
        let id = key.strip_prefix("fast-agent:").unwrap_or(key);
        let method = call.method();
        #[cfg(not(unix))]
        if matches!(method,"createSession"|"resumeSession"|"sendMessage"|"stopSession") {
            return Err(LOCAL_EXECUTION_UNAVAILABLE);
        }
        match method {
            "init" => Ok(Value::Null),
            "listModels" | "readModelCatalog" => {
                let config = fs::read(self.home.join("fast-agent.yaml")).ok().and_then(|b| serde_yaml_ng::from_slice(&b).ok()).unwrap_or_default();
                let live = self.presets().unwrap_or_default();
                Ok(catalog(&live, &config, method == "listModels"))
            }
            "listSessions" => {
                let mut rows: Vec<_> = self.rows(None)?.into_iter().map(|r| r.0).filter(|r| opts["cwd"].is_null() || opts["cwd"] == r["cwd"]).collect();
                rows.sort_by(|a, b| b["lastActivity"].as_str().cmp(&a["lastActivity"].as_str()));
                Ok(Value::Array(rows))
            }
            "createSession" => self.create(opts),
            "stopSession" => Ok(json!({"ok":p.input_id.is_none() && self.jobs.remove(id).is_some()})),
            _ => {
                let (mut row, mut msgs) = self.rows(Some(id))?.pop().unwrap_or_default();
                match method {
                    "getSession" => {
                        if !row.is_null() {
                            row["id"] = json!(key)
                        }
                        Ok(row)
                    }
                    "getSessionMessages" if row.is_null() => Ok(Value::Null),
                    "getSessionMessages" => Ok(Value::Array(msgs.split_off(msgs.len().saturating_sub(p.limit.unwrap_or(3) as usize)))),
                    _ if row["meta"]["readOnly"] != false => Ok(json!({"ok":false,"error":"Missing or read-only Fast Agent session"})),
                    "resumeSession" => Ok(json!({"ok":true})),
                    "sendMessage" => self.send(id, &row, opts),
                    _ => Err(FAILED),
                }
            }
        }
    }
}

#[test]
fn file_adapter() {
    assert!(!methods(false).contains(&"sendMessage"));
    assert_eq!(methods(true).contains(&"createSession"),local_execution_supported());
    let config = json!({"default_model":"a","model_references":{"system":{"last_used":"x"},"dev":"a"}});
    assert_eq!(catalog(&Value::Null, &config, true), json!(["a"]));
    assert_eq!(catalog(&json!([{"key_status":"available","expanded":"b"}]), &config, false), json!({"source":"live","models":[{"id":"b"}]}));
    let s = json!({"session_id":"n","execution":{"status":"completed"},"metadata":{"extras":{"model":"anthropic.MiniMax-M3","herderManaged":true}},"continuation":{"cwd":"/actual","agents":{"dev":{"model":"MiniMax-M3"}}}});
    for (owned, path, readonly) in [(true, "sessions/n", false), (false, "sessions/n", true), (true, "sessions/archive/n", true)] {
        let row = session(&s, Path::new(path), &[], "local", Path::new("/"), owned, false, None);
        assert_eq!(row["meta"]["readOnly"], readonly);
        assert_eq!(row["status"], "stopped");
        assert_eq!(row["model"], "anthropic.MiniMax-M3");
        assert_eq!(row["cwd"], "/actual");
    }
}
pub fn serve() -> io::Result<()> {
    let home = PathBuf::from(env::var_os("FAST_AGENT_HOME").ok_or(io::ErrorKind::NotFound)?).canonicalize()?;
    let enabled = local_execution_supported() &&
        env::var("HERDER_FAST_AGENT_RUNTIME").as_deref() == Ok("1") && env::var_os("HERDER_FAST_AGENT_OWN_HOME").as_deref() == Some(home.as_os_str());
    if enabled && home.join("sessions").is_symlink() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let bin = if enabled { Some(PathBuf::from(env::var_os("FAST_AGENT_BIN").ok_or(io::ErrorKind::NotFound)?).canonicalize()?) } else { None };
    let mut state = State { home, bin, host: env::var("HERDER_HOST_ID").unwrap_or("local".into()), cwd: env::current_dir()?, jobs: HashMap::new() };
    let profile = Profile::new("fast-agent", &methods(enabled)).unwrap().with_launcher_caps(&["noSessionConvert", "inventory", "quotaFallback"]);
    stdio::serve(&profile, io::stdin().lock(), io::stdout().lock(), |c| state.invoke(c))
}

#[cfg(all(test,windows))]
#[test]
fn native_windows_profile_keeps_real_reads_and_refuses_unsupported_mutations(){
    let root=tempfile::tempdir().unwrap();
    fs::write(root.path().join("fast-agent.yaml"),b"default_model: portable-fixture\n").unwrap();
    let dir=root.path().join("sessions").join("native-fixture");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("session.json"),json!({"session_id":"native-fixture","execution":{"status":"completed"},
        "metadata":{"extras":{"herderManaged":true},"title":"Fixture"},"continuation":{"cwd":root.path()}}).to_string()).unwrap();
    fs::write(dir.join("history.json"),json!({"messages":[{"role":"assistant","content":"readable fixture"}]}).to_string()).unwrap();
    // Even an accidentally retained bin path cannot make a Windows local
    // CLI writable. No actual provider, credentials or process is used.
    let mut state=State{home:root.path().to_owned(),cwd:root.path().to_owned(),host:"fixture".into(),
        bin:Some(root.path().join("must-not-execute.exe")),jobs:HashMap::new()};
    assert!(!state.runtime_enabled());
    let profile=Profile::new("fast-agent",&methods(true)).unwrap();
    let input=br#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"harness":"fast-agent","ahapVersion":"0.1"}}
{"jsonrpc":"2.0","id":2,"method":"init"}
{"jsonrpc":"2.0","id":3,"method":"listSessions"}
{"jsonrpc":"2.0","id":4,"method":"listModels"}
{"jsonrpc":"2.0","id":5,"method":"getSessionMessages","params":{"id":"fast-agent:native-fixture"}}
{"jsonrpc":"2.0","id":6,"method":"createSession","params":{"options":{"name":"never"}}}
{"jsonrpc":"2.0","id":7,"method":"sendMessage","params":{"id":"native-fixture","options":{"message":"never"}}}
{"jsonrpc":"2.0","id":8,"method":"stopSession","params":{"id":"native-fixture"}}
"#;
    let mut output=Vec::new();
    stdio::serve(&profile,&input[..],&mut output,|call|state.invoke(call)).unwrap();
    let frames:Vec<Value>=serde_json::Deserializer::from_slice(&output).into_iter().collect::<Result<_,_>>().unwrap();
    assert_eq!(frames.len(),8);
    let methods=frames[0]["result"]["capabilities"]["methods"].as_array().unwrap();
    assert!(methods.contains(&json!("listSessions")));
    for method in ["createSession","resumeSession","sendMessage","stopSession"]{assert!(!methods.contains(&json!(method)));}
    assert_eq!(frames[2]["result"][0]["id"],"fast-agent:native-fixture");
    assert_eq!(frames[2]["result"][0]["meta"]["readOnly"],true);
    assert_eq!(frames[3]["result"],json!(["portable-fixture"]));
    assert_eq!(frames[4]["result"][0]["text"],"readable fixture");
    for frame in &frames[5..]{assert_eq!(frame["error"]["code"],-32601);}
    assert!(state.jobs.is_empty());
    assert!(!dir.join("herder-execution.json").exists());
    assert_eq!(fs::read_dir(root.path().join("sessions")).unwrap().count(),1);
    // Direct call guard must also reject a stale internal call, independent of
    // the advertised method list/protocol gate.
    let forged=Profile::new("fast-agent",&["createSession"]).unwrap();
    let (_,call)=forged.dispatch(super::ahap_dispatch::Phase::Ready,br#"{"jsonrpc":"2.0","id":1,"method":"createSession","params":{"options":{"name":"never"}}}"#);
    let super::ahap_dispatch::Action::Invoke(call)=call.unwrap() else {panic!("fixture call")};
    let error=state.invoke(&call).unwrap_err();assert_eq!(error.message,LOCAL_EXECUTION_UNAVAILABLE.message);
}
