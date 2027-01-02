use super::{Profile, EVENTS};
use serde_json::{json, Value};
use std::{
    io,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::Command,
};

pub(in crate::adapters::hook_profiles) const PLUGIN: &str = "agent-herder@agent-herder";
const SCRIPT: &str = "scripts/hook.sh";
const MANIFEST: &str = include_str!("../../../../../../plugins/agent-herder/hooks/hooks.json");

pub async fn ready(profile: Profile) -> Result<(), Box<dyn std::error::Error>> {
    let root = match profile {
        Profile::Codex => {
            let listed = tokio::time::timeout(Duration::from_secs(12), codex_list()).await??;
            codex_root(&listed)
                .ok_or("Подтвердите все хуки пастуха через /hooks в Codex; файл не изменён.")?
        }
        Profile::Claude => {
            let listing = claude_list(&mut Command::new("claude"))
                .await
                .map_err(|error| error.to_string())?;
            let roots = claude_roots(&listing);
            let mut ready = roots.into_iter().filter(|root| same_manifest(root));
            let root = ready
                .next()
                .ok_or("Включите и обновите плагин пастуха в этом профиле Claude Code.")?;
            if ready.next().is_some() {
                return Err(
                    "multiple enabled user plugin installations; resolve before moving".into(),
                );
            }
            root
        }
    };
    if !same_manifest(&root) {
        return Err("Обновите плагин пастуха и подтвердите его хуки; файл не изменён.".into());
    }
    let mut probe = Command::new("sh")
        .arg(root.join(SCRIPT))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let input = probe.stdin.take().ok_or("hook probe stdin unavailable")?;
    offer(input, b"{\"agent_herder_hook_probe\":1}\n").await?;
    let output = tokio::time::timeout(Duration::from_secs(9), probe.wait_with_output()).await??;
    let reply: Value = serde_json::from_slice(&output.stdout)?;
    if !output.status.success() || reply["agent_herder_hook_protocol"] != 1 {
        return Err("Служба пастуха не отвечает новой версией хука; файл не изменён.".into());
    }
    Ok(())
}

pub(in crate::adapters::hook_profiles) async fn claude_list(
    command: &mut Command,
) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
    let output = tokio::time::timeout(
        Duration::from_secs(8),
        command
            .args(["plugin", "list", "--json"])
            .kill_on_drop(true)
            .stderr(Stdio::null())
            .output(),
    )
    .await??;
    if !output.status.success() {
        return Err("Claude Code plugin list failed".into());
    }
    Ok(serde_json::from_slice(&output.stdout)?)
}

/// Writes the probe and closes the input. The reply and the exit status judge
/// the hook, so one that left without reading is not an error by itself.
async fn offer(mut input: tokio::process::ChildStdin, line: &[u8]) -> io::Result<()> {
    match input.write_all(line).await {
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        written => written,
    }
}

async fn codex_list() -> Result<Value, Box<dyn std::error::Error>> {
    let mut process = Command::new("codex")
        .arg("app-server")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let mut input = process
        .stdin
        .take()
        .ok_or("Codex app-server stdin unavailable")?;
    let mut output = BufReader::new(
        process
            .stdout
            .take()
            .ok_or("Codex app-server stdout unavailable")?,
    )
    .lines();
    let init = json!({"id":0,"method":"initialize","params":{
        "clientInfo":{"name":"agent-herder-hook-move","version":"1"},"capabilities":{"experimentalApi":true}
    }});
    send(&mut input, &init).await?;
    response(&mut output, 0).await?;
    send(&mut input, &json!({"method":"initialized"})).await?;
    let cwd = std::env::current_dir()?;
    send(
        &mut input,
        &json!({"id":1,"method":"hooks/list","params":{"cwds":[cwd]}}),
    )
    .await?;
    response(&mut output, 1).await
}

async fn send(input: &mut tokio::process::ChildStdin, value: &Value) -> io::Result<()> {
    input.write_all(format!("{value}\n").as_bytes()).await?;
    input.flush().await
}

async fn response(
    output: &mut tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
    id: i32,
) -> Result<Value, Box<dyn std::error::Error>> {
    while let Some(line) = output.next_line().await? {
        let value: Value = serde_json::from_str(&line)?;
        if value["id"] != id {
            continue;
        }
        if let Some(result) = value.get("result") {
            return Ok(result.clone());
        }
        return Err(format!("Codex app-server request failed: {}", value["error"]).into());
    }
    Err("Codex app-server did not answer".into())
}

pub(in crate::adapters::hook_profiles) fn codex_root(listing: &Value) -> Option<PathBuf> {
    let [entry] = listing["data"].as_array()?.as_slice() else {
        return None;
    };
    if !entry["errors"].as_array()?.is_empty() {
        return None;
    }
    let hooks = entry["hooks"].as_array()?;
    let mut root = None;
    for &event in EVENTS {
        let wire = format!("{}{}", event[..1].to_ascii_lowercase(), &event[1..]);
        let mut matches = hooks
            .iter()
            .filter(|hook| hook["pluginId"] == PLUGIN && hook["eventName"] == wire);
        let hook = matches.next()?;
        if matches.next().is_some()
            || hook["source"] != "plugin"
            || hook["enabled"] != true
            || hook["trustStatus"] != "trusted"
            || hook["handlerType"] != "command"
            || hook["async"] != false
            || !hook.get("matcher").is_some_and(Value::is_null)
        {
            return None;
        }
        let file = Path::new(hook["sourcePath"].as_str()?);
        let plugin = file.parent()?.parent()?;
        if !plugin.is_absolute()
            || file != plugin.join("hooks/hooks.json")
            || hook["command"] != format!("sh \"{}\"", plugin.join(SCRIPT).display())
            || root.as_ref().is_some_and(|old: &PathBuf| old != plugin)
        {
            return None;
        }
        root = Some(plugin.to_owned());
    }
    root
}

fn claude_roots(listing: &Value) -> Vec<PathBuf> {
    listing
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|plugin| {
            if plugin["id"] != PLUGIN || plugin["scope"] != "user" || plugin["enabled"] != true {
                return None;
            }
            let path = PathBuf::from(plugin["installPath"].as_str()?);
            path.is_absolute().then_some(path)
        })
        .collect()
}

pub(in crate::adapters::hook_profiles) fn same_manifest(root: &Path) -> bool {
    fs_value(root.join("hooks/hooks.json")).is_some_and(|local| {
        serde_json::from_str::<Value>(MANIFEST).is_ok_and(|manifest| local == manifest)
    })
}

fn fs_value(path: PathBuf) -> Option<Value> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn a_hook_that_left_before_reading_does_not_fail_the_probe() {
        let mut hook = Command::new("true").stdin(Stdio::piped()).spawn().unwrap();
        let input = hook.stdin.take().unwrap();
        hook.wait().await.unwrap();
        offer(input, b"probe\n").await.unwrap();
    }

    #[test]
    fn codex_requires_every_current_hook_trusted_and_unfiltered() {
        let hooks: Vec<_> = EVENTS.iter().map(|event| json!({
            "eventName":format!("{}{}",event[..1].to_ascii_lowercase(),&event[1..]),"pluginId":PLUGIN,
            "trustStatus":"trusted","enabled":true,"source":"plugin","handlerType":"command",
            "sourcePath":"/local/plugin/hooks/hooks.json","command":"sh \"/local/plugin/scripts/hook.sh\"",
            "matcher":null,"async":false,
        })).collect();
        let mut proof = json!({"data":[{"hooks":hooks,"errors":[]}]});
        assert_eq!(codex_root(&proof), Some(PathBuf::from("/local/plugin")));
        proof["data"][0]["hooks"][7]["trustStatus"] = json!("modified");
        assert_eq!(codex_root(&proof), None);
        proof["data"][0]["hooks"].as_array_mut().unwrap().pop();
        assert_eq!(codex_root(&proof), None);
    }

    #[test]
    fn claude_needs_enabled_user_installation_and_current_manifest() {
        let listing = json!([
            {"id":PLUGIN,"scope":"user","enabled":false,"installPath":"/disabled"},
            {"id":PLUGIN,"scope":"project","enabled":true,"installPath":"/project"},
            {"id":PLUGIN,"scope":"user","enabled":true,"installPath":"/enabled"}
        ]);
        assert_eq!(claude_roots(&listing), [PathBuf::from("/enabled")]);
        let root = tempfile::tempdir().unwrap();
        assert!(fs_value(root.path().join("hooks/hooks.json")).is_none());
        std::fs::create_dir(root.path().join("hooks")).unwrap();
        std::fs::write(root.path().join("hooks/hooks.json"), MANIFEST).unwrap();
        assert!(same_manifest(root.path()));
    }
}
