//! A cloud creation includes the first turn. Never repeat it after spawning.
use super::*;
use contract::Receipt;
use std::process::Stdio;
use tokio::{io::AsyncWriteExt, process::Command, time::timeout};

mod contract;
#[cfg(test)]
mod tests;

pub(super) const OLD: Fault = Fault {
    code: -32001,
    message: "Cloud session not created",
    data: None,
};

struct Launch {
    remote: &'static str,
    cli: PathBuf,
    folders: Value,
    deadline: Duration,
    again: Duration,
}

pub(super) async fn launch(api: &str, dirs: &[PathBuf], opts: &Value) -> Result<Value, Fault> {
    let mail = crate::application::coordination::mailbox_cold::settings().ok_or(OLD)?;
    Launch {
        remote: "origin",
        cli: std::env::var_os("CLAUDE_BIN")
            .unwrap_or_else(|| "claude".into())
            .into(),
        folders: mail["hand_over"]["folders"].clone(),
        deadline: Duration::from_secs(60),
        again: Duration::from_secs(30),
    }
    .run(api, dirs, opts)
    .await
}

async fn git(folder: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .current_dir(folder)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .kill_on_drop(true)
        .output()
        .await
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8(output.stdout).ok())
        .flatten()
}

async fn clean(folder: &Path, repo: &str, upstream: &str) -> Option<()> {
    let root = git(folder, &["rev-parse", "--show-toplevel"]).await?;
    let remote = git(folder, &["remote", "get-url", "origin"]).await?;
    if Path::new(root.trim_end()) != folder || contract::repository(remote.trim_end())? != repo {
        return None;
    }
    let branch = git(folder, &["symbolic-ref", "HEAD"]).await?;
    let head = git(folder, &["rev-parse", "HEAD"]).await?;
    let refs = git(
        folder,
        &["ls-remote", "--exit-code", upstream, branch.trim_end()],
    )
    .await?;
    if refs.trim_end() != format!("{}\t{}", head.trim_end(), branch.trim_end()) {
        return None;
    }
    git(
        folder,
        &[
            "status",
            "--porcelain",
            "--untracked-files=all",
            "--ignored",
            "--ignore-submodules=none",
        ],
    )
    .await?
    .is_empty()
    .then_some(())
}

impl Launch {
    async fn run(&self, api: &str, dirs: &[PathBuf], opts: &Value) -> Result<Value, Fault> {
        let old = opts["sourceSession"]
            .as_str()
            .filter(|s| web_id(s))
            .ok_or(OLD)?;
        let marker = contract::marker(opts).ok_or(OLD)?;
        let prompt = opts["prompt"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .ok_or(OLD)?;
        for dir in dirs {
            let Ok((web, row)) = bounded(async {
                let web = web(api, dir).await?;
                let row = web.get(old).await?;
                Ok((web, row))
            })
            .await
            else {
                continue;
            };
            let (model, folder, repo) = contract::source(&row, &self.folders).ok_or(OLD)?;
            if opts["cwd"].as_str() != folder.to_str() || row["connection_status"] == "connected" {
                return Err(OLD);
            }
            timeout(ACCOUNT, clean(folder, &repo, self.remote))
                .await
                .ok()
                .flatten()
                .ok_or(OLD)?;
            let start = chrono::Utc::now().timestamp();
            let input = format!("{marker}\n{prompt}");
            let (id, skipped) = match self.invoke(dir, folder, model, &input).await {
                Receipt::Created(id, skipped) => (id, skipped),
                Receipt::Refused => return Err(OLD),
                Receipt::Unknown => {
                    let found = bounded(find(&web, start, &marker)).await?;
                    let id = match found {
                        Some(id) => id,
                        None => {
                            tokio::time::sleep(self.again).await;
                            bounded(find(&web, start, &marker)).await?.ok_or(OLD)?
                        }
                    };
                    (id, false)
                }
            };
            let actual = bounded(web.get(&id)).await.unwrap_or_default();
            let bound = actual["bound_device_uuid"].is_string();
            if bound {
                crate::qlog!("cloud creation session={id} bound_device=true");
            }
            let actual_model = actual["configured_model"]
                .as_str()
                .or_else(|| actual["session_context"]["model"].as_str());
            return Ok(
                json!({"id":id,"harness":"claude","hostId":"claude-web","cwd":folder,
                "model":actual_model,"meta":{"notApplied":skipped,"boundDevice":bound,"promptSubmitted":true}}),
            );
        }
        Err(OLD)
    }

    async fn invoke(&self, dir: &Path, folder: &Path, model: &str, input: &str) -> Receipt {
        let mut cmd = Command::new(&self.cli);
        crate::child_env::strip_owner_credentials(cmd.as_std_mut());
        for key in std::env::vars_os().map(|(k, _)| k) {
            if key.to_string_lossy().starts_with("ANTHROPIC_") {
                cmd.env_remove(key);
            }
        }
        cmd.args(contract::args(model))
            .current_dir(folder)
            .env("CLAUDE_CONFIG_DIR", dir)
            .env_remove("CLAUDE_CODE_OAUTH_TOKEN")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(unix)]
        cmd.process_group(0);
        let Ok(mut child) = cmd.spawn() else {
            return Receipt::Refused;
        };
        let mut stdin = child.stdin.take().expect("piped stdin");
        let mut stdout = child.stdout.take().expect("piped stdout");
        let mut stderr = child.stderr.take().expect("piped stderr");
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let io = async {
            use tokio::io::AsyncReadExt;
            let write = async move {
                let _ = stdin.write_all(input.as_bytes()).await;
            };
            tokio::join!(
                write,
                stdout.read_to_end(&mut out),
                stderr.read_to_end(&mut err),
                child.wait()
            )
        };
        if timeout(self.deadline, io).await.is_err() {
            #[cfg(unix)]
            if let Some(pid) = child.id() {
                // SAFETY: the child was started in its own process group.
                unsafe {
                    libc::kill(-(pid as i32), libc::SIGKILL);
                }
            }
            let _ = child.kill().await;
            return Receipt::Unknown;
        }
        contract::receipt(&out, &err)
    }
}

async fn find(web: &Web, start: i64, marker: &str) -> Result<Option<String>, Fault> {
    let mut complete = true;
    for row in web.pages("", None).await? {
        let Some(created) = row["created_at"]
            .as_str()
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        else {
            complete = false;
            continue;
        };
        if created.timestamp() < start {
            continue;
        }
        let id = row["id"].as_str().filter(|s| web_id(s)).ok_or(ERROR)?;
        let Ok(events) = web.pages(&format!("{id}/events"), None).await else {
            complete = false;
            continue;
        };
        if events.iter().any(|e| contract::has_marker(e, marker)) {
            return Ok(Some(id.into()));
        }
        if !events.iter().any(|e| e["payload"]["type"] == "user") {
            complete = false;
        }
    }
    complete.then_some(None).ok_or(ERROR)
}
