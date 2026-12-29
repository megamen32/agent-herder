//! Read a Fast Agent session from its explicitly selected native home.
#[cfg(any(target_os = "linux", target_os = "macos"))]
use herder::{
    application::scoped_stop::mcp_read::ScopedMessageReader,
    domain::address::{InstanceRef, SessionAddress},
};
use serde_json::{Value, json};
use std::{fs, path::PathBuf};
fn blocks(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_else(|| std::slice::from_ref(v))
}
fn text(v: &Value) -> Option<&str> {
    v.as_str().or(v["text"].as_str()).or(v["thinking"].as_str())
}
pub(crate) fn project_history(id: &str, history: &Value) -> Result<Vec<Value>, ()> {
    let messages = history["messages"].as_array().ok_or(())?;
    let names: std::collections::HashMap<_,_> = messages.iter()
        .flat_map(|m| m["tool_calls"].as_object().into_iter().flatten())
        .map(|(k,c)| (k, &c["params"]["name"])).collect();
    let thinking = regex::Regex::new(r"(?is)<think>(.*?)</think>").unwrap();
    Ok(messages.iter().enumerate().map(|(index, msg)| {
        let mut role = match msg["role"].as_str() {
            Some(r @ ("assistant"|"user"|"tool")) => r, _ => "system"
        };
        let mut parts = vec![];
        for b in blocks(&msg["content"]) {
            match b["type"].as_str() {
                Some("tool_use"|"tool_call") => parts.push(json!({"type":"tool_call","name":b["name"],"input":b["input"]})),
                Some("tool_result") => parts.push(json!({"type":"tool_result","name":b["name"],"output":b["output"].as_str().or(b["content"].as_str()),"error":b["is_error"]==true})),
                Some("thinking"|"reasoning") => parts.push(json!({"type":"thinking","text":text(b)})),
                _ => if let Some(s) = text(b) {
                    let mut pos = 0;
                    for c in thinking.captures_iter(s) {
                        let before = s[pos..c.get(0).unwrap().start()].trim();
                        if !before.is_empty() { parts.push(json!({"type":"text","text":before})); }
                        parts.push(json!({"type":"thinking","text":c[1].trim()}));
                        pos = c.get(0).unwrap().end();
                    }
                    let tail = if pos==0 {s} else {s[pos..].trim()};
                    if !tail.is_empty() { parts.push(json!({"type":"text","text":tail})); }
                }
            }
        }
        for (_,call) in msg["tool_calls"].as_object().into_iter().flatten() {
            let p = &call["params"];
            parts.push(json!({"type":"tool_call","name":p["name"],"input":p["arguments"]}));
        }
        for (k,r) in msg["tool_results"].as_object().into_iter().flatten() {
            role = "tool";
            let name = r["name"].as_str().or_else(|| names.get(k)?.as_str());
            let output = blocks(&r["content"]).iter().filter_map(text).collect::<Vec<_>>().join("\n");
            parts.push(json!({"type":"tool_result","name":name,"output":output,"error":r["isError"]==true}));
        }
        if !parts.iter().any(|p| p["type"]=="thinking") {
            parts.splice(..0,blocks(&msg["channels"]["reasoning"]).iter().filter_map(text).map(|s| json!({"type":"thinking","text":s})));
        }
        let body = parts.iter().filter_map(text).collect::<Vec<_>>().join("\n");
        let mut row = json!({"id":format!("{id}:{index}"),"role":role,"text":body,"parts":parts,"timestamp":msg["timestamp"].as_str()});
        for part in row["parts"].as_array_mut().unwrap() {
            part.as_object_mut().unwrap().retain(|_,v| !v.is_null());
        }
        row.as_object_mut().unwrap().retain(|_,v| !v.is_null());
        row
    }).collect())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_parts() {
        let history = json!({"messages":[
            {"tool_calls":{"c":{"params":{"name":"bash","arguments":{"x":1}}}}},
            {"role":"user","tool_results":{"c":{"content":[{"text":"done"}]}}},
            {"role":"assistant","channels":{"reasoning":[{"text":"why"}]},"content":"ok"},
            {"content":"<think>first</think> final"}]});
        let m = project_history("s", &history).unwrap();
        assert_eq!(m[0]["parts"][0]["input"]["x"],1);
        assert_eq!(m[1]["role"],"tool");
        assert_eq!(m[1]["parts"][0]["name"],"bash");
        assert_eq!(m[2]["text"],"why\nok");
        assert_eq!(m[3]["parts"][1]["text"],"final");
    }
    #[test]
    fn history_projection_handles_content_and_missing_messages() {
        let history = json!({"messages":[{"role":"user","content":[{"text":"one"},"two"]},{"content":"done"}]});
        assert_eq!(json!(project_history("s", &history).unwrap()), json!([
            {"id":"s:0","role":"user","text":"one\ntwo","parts":[{"type":"text","text":"one"},{"type":"text","text":"two"}]},
            {"id":"s:1","role":"system","text":"done","parts":[{"type":"text","text":"done"}]}
        ]));
        assert!(project_history("s", &json!({})).is_err());
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub struct FastAgentReader {
    pub instance: InstanceRef,
    pub home: PathBuf,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl ScopedMessageReader for FastAgentReader {
    fn read_messages(&mut self, address: &SessionAddress) -> Result<Value, ()> {
        if self.instance != address.instance || address.native_session_id.is_empty() {
            return Err(());
        }
        let id = address
            .native_session_id
            .strip_prefix("fast-agent:")
            .unwrap_or(&address.native_session_id);
        let (mut rows,partial) = inventory(&self.home,Some(id))?;
        let (_,_,history) = rows.remove(id).flatten().ok_or(())?;
        let messages = project_history(id,&history)?;
        Ok(json!({"messages":messages,"next_cursor":null,"backwards_cursor":null,"partial":partial}))
    }
}
/// Native inventory never deliberately traverses a symlink or a Windows
/// junction/reparse point outside the explicitly selected Fast Agent home.
/// This is a path observation, not an owner-ACL or race-free write proof.
pub(crate) fn blocked_inventory_path(path:&std::path::Path)->bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT:u32=0x400;
        match fs::symlink_metadata(path) {
            Ok(meta)=>meta.file_attributes()&FILE_ATTRIBUTE_REPARSE_POINT!=0,
            Err(error)=>error.kind()!=std::io::ErrorKind::NotFound,
        }
    }
    #[cfg(not(windows))]
    {path.is_symlink()}
}
type Records = std::collections::BTreeMap<String,Option<(PathBuf,Value,Value)>>;
pub(crate) fn inventory(home: &std::path::Path, filter:Option<&str>) -> Result<(Records,bool),()> {
        let mut dirs = vec![home.join("sessions")];
        let mut rows = Records::new();
        if blocked_inventory_path(&dirs[0]) {return Err(())}
        let mut partial = false;
        while let Some(parent) = dirs.pop() {
            let entries = fs::read_dir(&parent).map_err(|_| ())?;
            for entry in entries {
                let entry = entry.map_err(|_| ())?;
                if !entry.file_type().map_err(|_| ())?.is_dir() {
                    continue;
                }
                let dir = entry.path();
                #[cfg(windows)]
                if blocked_inventory_path(&dir) {partial=true;continue;}
                let path = dir.join("session.json");
                if blocked_inventory_path(&path) {partial=true;continue}
                match fs::read(path) {
                    Ok(bytes) => {
                        let Ok(meta) = serde_json::from_slice::<Value>(&bytes) else {
                            partial = true;
                            continue;
                        };
                        if let Some(id) = meta["session_id"].as_str().filter(|s|filter.is_none_or(|f| f==*s)) {
                            let key = id.to_owned();
                            let row = history(&dir).ok().map(|h|(dir,meta,h));
                            if row.is_none() || rows.contains_key(&key) {partial=true;rows.insert(key,None);}
                            else {rows.insert(key,row);}
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => dirs.push(dir),
                    Err(_) => partial = true,
                }
            }
        }
        Ok((rows,partial))
}
fn history(dir:&std::path::Path)->Result<Value,()> {
        let mut histories = Vec::new();
        for entry in fs::read_dir(dir).map_err(|_| ())? {
            let entry = entry.map_err(|_| ())?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if entry.file_type().map_err(|_| ())?.is_file()
                && (name.starts_with("history_") || name=="history.json")
                && name.ends_with(".json")
            {
                #[cfg(windows)]
                if blocked_inventory_path(&entry.path()) {return Err(());}
                histories.push((
                    entry
                        .metadata()
                        .and_then(|m| m.modified())
                        .map_err(|_| ())?,
                    entry.path(),
                ));
            }
        }
        if let Some((_, path)) = histories.into_iter().max() {
            return serde_json::from_slice(&fs::read(path).map_err(|_| ())?).map_err(|_| ());
        }
        Ok(json!({"messages":[]}))
}
