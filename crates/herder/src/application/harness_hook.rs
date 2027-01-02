//! One hook entry point; local effects are bounded and the plan is pure.
pub(in crate::application) mod ci_marks;
mod ci_marks_prefilter;
mod hand_out_watch;
mod plan;
mod process;
pub mod settings;
pub use plan::EVENTS;
pub(crate) use plan::Part;

use super::{
    coordination::{
        channel_store::ChannelStore,
        memory_cli, turn_end,
        worker_models::{self, allowed},
    },
    found_keys_hook,
};
use crate::adapters::hook_profiles::{
    self, Profile,
    legacy::{self, Old},
};
use plan::Joined;
use serde_json::{Value, json};
use std::{
    fs, io,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

const BUDGET: Duration = Duration::from_secs(6);

pub async fn run(text: &str) -> Value {
    let Some(home) = std::env::home_dir() else {
        return json!({});
    };
    let Ok(input) = serde_json::from_str::<Value>(text) else {
        return json!({});
    };
    if input["agent_herder_hand_out_watch"] == 1 {
        return hand_out_watch::answer(&input);
    }
    if input["agent_herder_hook_probe"] == 1 {
        return json!({"agent_herder_hook_protocol":1});
    }
    crate::adapters::unfinished::record_claude_hook(&home, &input);
    let profile = hook_profiles::detect(
        &input,
        std::env::var_os("CLAUDE_CODE_ENTRYPOINT").is_some(),
        std::env::var_os("CODEX_THREAD_ID").is_some(),
    );
    let dir = settings::directory(&home);
    let setting = settings::settings(&dir).unwrap_or_else(|e| {
        eprintln!("herder hook settings: {e}");
        settings::Settings::default()
    });
    let profile_dir = profile.directory(&home);
    let configs: Vec<Value> = profile
        .files(&profile_dir)
        .iter()
        .filter_map(|file| {
            fs::read(file)
                .ok()
                .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        })
        .collect();
    let (mut parts, warnings) = settings::catalogue(setting.external);
    for warning in warnings {
        eprintln!("{warning}");
    }
    settings::configured(&dir, &mut parts);
    if input["agent_herder_opencode_edit"] == 1 {
        // The OpenCode bridge requests advice only, not another profile's hooks.
        parts.retain(|part| part.id == "ci-marks");
    }
    let place = setting
        .account_places
        .get(profile_dir.to_string_lossy().as_ref())
        .or_else(|| setting.account_places.get(profile.id()))
        .cloned()
        .or_else(|| profile.default_account_place().map(str::to_owned));
    route(
        input,
        &dir,
        &parts,
        profile,
        &profile_dir,
        place,
        |part, event, selector| legacy_active(part, event, selector, &configs, &home, &profile_dir),
    )
    .await
}

fn legacy_active(
    part: &Part,
    event: &str,
    selector: &str,
    configs: &[Value],
    home: &Path,
    config: &Path,
) -> bool {
    configs
        .iter()
        .flat_map(|doc| legacy::entries(doc, event))
        .any(|(matcher, hook)| {
            if hook["type"] != "command"
                || hook["enabled"] == false
                || !plan::matches_selector(matcher, selector)
            {
                return false;
            }
            let Some(argv) = hook["command"].as_str().and_then(legacy::words) else {
                return false;
            };
            match legacy::classify(&argv, home, config) {
                Some(Old::Account) => part.id == "account-rule",
                Some(Old::Loop) => part.id == "loop-guard",
                Some(Old::Graphify) => part.command == argv,
                _ => false,
            }
        })
}

async fn route(
    mut input: Value,
    dir: &Path,
    parts: &[Part],
    profile: Profile,
    profile_dir: &Path,
    place: Option<String>,
    skip: impl Fn(&Part, &str, &str) -> bool,
) -> Value {
    let Some(event) = input["hook_event_name"]
        .as_str()
        .filter(|event| EVENTS.contains(event))
        .map(str::to_owned)
    else {
        return json!({});
    };
    if input["session_id"].as_str().is_none() {
        if let Some(thread) = input.get("thread_id").cloned() {
            input["session_id"] = thread;
        }
    }
    let selector = ["tool_name", "agent_type", "source", "reason"]
        .into_iter()
        .find_map(|key| input[key].as_str())
        .unwrap_or("")
        .to_owned();
    let end = Instant::now()
        + if event == "SessionEnd" {
            Duration::from_secs(2)
        } else {
            BUDGET
        };
    let mut joined = Joined::default();
    // Redact before external post hooks see the result. Expand keys last on
    // PreToolUse: external programs never receive the expanded arguments.
    let ordered = parts
        .iter()
        .filter(|part| part.id != "hidden-keys" || event != "PreToolUse")
        .chain(
            parts
                .iter()
                .filter(|part| part.id == "hidden-keys" && event == "PreToolUse"),
        );
    for part in ordered {
        if part.profile.as_deref().is_some_and(|id| id != profile.id())
            || !plan::matches(part, &event, &selector)
            || skip(part, &event, &selector)
        {
            continue;
        }
        let started = Instant::now();
        let at = chrono::DateTime::<chrono::Utc>::from(SystemTime::now()).to_rfc3339();
        let budget =
            Duration::from_millis(part.timeout_ms).min(end.saturating_duration_since(started));
        let result = if budget.is_zero() {
            Err("hook budget exhausted".into())
        } else {
            match tokio::time::timeout(
                budget,
                invoke(
                    part,
                    &input,
                    dir,
                    place.as_deref(),
                    profile,
                    profile_dir,
                    started + budget,
                ),
            )
            .await
            {
                Ok(result) => result,
                Err(_) => Err("part timed out".into()),
            }
        };
        // A quiet scan doesn't need an activity write on the edit path.
        if part.id == "ci-marks" && result.as_ref().is_ok_and(|v| v == &json!({})) {
            continue;
        }
        let fault = result.as_ref().err();
        let last = json!({"at":at,"durationMs":started.elapsed().as_millis() as u64,"fault":fault,"event":event});
        if let Err(e) = settings::atomic(
            &dir.join("last").join(&part.id),
            last.to_string().as_bytes(),
        ) {
            eprintln!("herder hook activity {}: {e}", part.id);
        }
        if let Ok(answer) = result {
            joined.apply(&mut input, &part.title, answer);
        }
    }
    wire(joined, profile, &event)
}

async fn invoke(
    part: &Part,
    input: &Value,
    dir: &Path,
    place: Option<&str>,
    profile: Profile,
    profile_dir: &Path,
    deadline: Instant,
) -> Result<Value, String> {
    if !part.command.is_empty() {
        return process::external(&part.command, input, input["cwd"].as_str()).await;
    }
    let (tx, rx) = tokio::sync::oneshot::channel();
    let (id, mut input, dir, place) = (
        part.id.clone(),
        input.clone(),
        dir.to_owned(),
        place.map(str::to_owned),
    );
    let claude_dir =
        (profile == Profile::Claude && id == "memory-brief").then(|| profile_dir.to_owned());
    // A stalled legacy reader must not hold up the runtime at its shutdown.
    std::thread::Builder::new()
        .spawn(move || {
            let result = match id.as_str() {
                "hidden-keys" => {
                    // Ask for the common wire format; adapt it only after joining.
                    input
                        .as_object_mut()
                        .expect("hook input object")
                        .remove("turn_id");
                    found_keys_hook::try_run(&input)
                }
                "turn-end" => Ok(turn_end::run(&input)),
                "ci-marks" => Ok(ci_marks::hook(&input, deadline)),
                "account-rule" => account(&input, place.as_deref(), profile),
                "loop-guard" => loop_guard(&input, &dir, profile),
                "memory-brief" => {
                    let result = input["cwd"]
                        .as_str()
                        .map(Path::new)
                        .filter(|cwd| cwd.is_absolute())
                        .ok_or_else(|| io::Error::other("memory brief requires an absolute cwd"))
                        .and_then(|cwd| {
                            memory_cli::session_brief(cwd, claude_dir.as_deref(), deadline)
                        });
                    result.map(|text| json!({"hookSpecificOutput": {"additionalContext": text}}))
                }
                _ => Err(io::Error::other("unknown built-in part")),
            };
            let _ = tx.send(result.map_err(|e| e.to_string()));
        })
        .map_err(|e| e.to_string())?;
    rx.await.map_err(|_| "built-in part stopped".to_owned())?
}

fn account(input: &Value, place: Option<&str>, profile: Profile) -> io::Result<Value> {
    let (Some(cwd), Some(store)) = (input["cwd"].as_str(), ChannelStore::from_env())
    else {
        return Ok(json!({}));
    };
    let store = if !store.root().join("worker-models.json").try_exists()?
        && let Some(home) = std::env::home_dir()
    {
        // Existing installations without a local channel snapshot (including
        // the Mac) keep the old guard's settings, not its Python code.
        ChannelStore::new(profile.directory(&home).join("hooks/account-guard"))
    } else {
        store
    };
    let (models, fault) = worker_models::file::read(&store);
    if let Some(fault) = fault {
        return Err(io::Error::other(fault));
    }
    let folder = fs::canonicalize(cwd).unwrap_or_else(|_| PathBuf::from(cwd));
    Ok(account_answer(
        &models,
        &allowed::paths(&folder.to_string_lossy()),
        place.unwrap_or_default(),
    ))
}

fn account_answer(models: &worker_models::WorkerModels, paths: &[PathBuf], place: &str) -> Value {
    let Some(refusal) = allowed::start_refusal(models, paths, place, None) else {
        return json!({});
    };
    let reason = match &refusal {
        allowed::StartRefusal::Unknown { project } => format!(
            "Не удалось определить аккаунт для проекта «{project}» с ограничением на аккаунты."
        ),
        allowed::StartRefusal::Known(refusal) if refusal.allowed.is_empty() => format!(
            "Проект «{}» не работает с аккаунтом {}.", refusal.project, refusal.account
        ),
        allowed::StartRefusal::Known(refusal) => format!(
            "Проект «{}» работает только с аккаунтом {}, а здесь {}.",
            refusal.project, refusal.allowed.join(", "), refusal.account
        ),
    };
    json!({"decision":"block","reason":format!("{reason} Запустите задачу с разрешённым аккаунтом. ({})", refusal.text())})
}

fn loop_guard(input: &Value, dir: &Path, profile: Profile) -> io::Result<Value> {
    use std::{
        fs::{DirBuilder, OpenOptions},
        os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    };
    let Some(session) = input["session_id"].as_str().filter(|s| !s.is_empty()) else {
        return Ok(json!({}));
    };
    let session: String = session
        .chars()
        .take(128)
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let root = dir.join("loop").join(profile.id());
    DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&root)?;
    let path = root.join(format!("{session}.json"));
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(root.join(format!("{session}.lock")))?;
    lock.lock()?;
    let count = fs::read(&path)
        .ok()
        .and_then(|data| serde_json::from_slice(&data).ok())
        .unwrap_or(0);
    let limit = std::env::var("TRAZ_LOOP_LIMIT")
        .ok()
        .and_then(|v| v.parse().ok())
        .filter(|v| *v > 0)
        .unwrap_or(plan::LOOP_LIMIT);
    let (next, answer) = plan::loop_step(
        input["hook_event_name"].as_str().unwrap_or(""),
        count,
        limit,
    );
    settings::atomic(&path, next.to_string().as_bytes())?;
    Ok(answer)
}

fn wire(joined: Joined, profile: Profile, event: &str) -> Value {
    let mut answer = Value::Object(joined.output);
    let detail = answer
        .get_mut("hookSpecificOutput")
        .and_then(Value::as_object_mut);
    if matches!(event, "Stop" | "SubagentStop" | "SessionEnd") {
        // These events cannot deliver hook-specific context. The universal
        // message preserves it without invalidating a supported refusal.
        let context = detail.and_then(|detail| detail.remove("additionalContext"));
        answer
            .as_object_mut()
            .expect("wire answer object")
            .remove("hookSpecificOutput");
        if let Some(text) = context.as_ref().and_then(Value::as_str) {
            let text = answer["systemMessage"]
                .as_str()
                .map_or_else(|| text.to_owned(), |old| format!("{old}\n\n{text}"));
            answer["systemMessage"] = json!(text);
        }
        return answer;
    }
    if let Some(detail) = detail {
        detail.insert("hookEventName".into(), json!(event));
        if profile == Profile::Claude
            && event == "SessionStart"
            && let Some(context) = detail.get_mut("additionalContext")
            && let Some(text) = context.as_str()
        {
            // Reserve room below Claude Code's 10,000-character limit for
            // the joined context, even with independently configured parts.
            const MAX_JOINED_CONTEXT: usize = 9999;
            let mut units = 0;
            if let Some((end, _)) = text.char_indices().find(|(_, ch)| {
                units += ch.len_utf16();
                units > MAX_JOINED_CONTEXT
            }) {
                *context = json!(&text[..end]);
            }
        }
        if event == "PreToolUse" {
            if joined.blocked {
                detail.remove("updatedInput");
            } else if profile.requires_tool_decisions()
                && detail.contains_key("updatedInput")
                && !detail.contains_key("permissionDecision")
            {
                detail.insert("permissionDecision".into(), json!("allow"));
            }
        }
    }
    if profile.requires_tool_decisions()
        && event == "PostToolUse"
        && let Some(updated) = answer
            .get_mut("hookSpecificOutput")
            .and_then(Value::as_object_mut)
            .and_then(|inner| inner.remove("updatedToolOutput"))
        && !joined.blocked
    {
        let text = updated
            .as_str()
            .map_or_else(|| updated.to_string(), str::to_owned);
        answer["decision"] = json!("block");
        answer["reason"] = json!(format!(
            "{text}\n[This call has run. The hook replaced the output above; its exit code is not shown.]"
        ));
    }
    if answer.get("hookSpecificOutput").is_some_and(|inner| {
        inner
            .as_object()
            .is_some_and(|map| map.keys().all(|key| key == "hookEventName"))
    }) {
        answer
            .as_object_mut()
            .expect("wire answer object")
            .remove("hookSpecificOutput");
    }
    answer
}

#[cfg(test)]
mod tests;
