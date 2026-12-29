use super::*;
use contract::Receipt;
use std::process::Stdio;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    time::timeout,
};
mod contract;
#[cfg(test)]
mod tests;

struct Config {
    cli: PathBuf,
    folders: BTreeMap<String, PathBuf>,
    timeout: Duration,
    delay: Duration,
}

pub(super) async fn request(api: &str, dirs: &[PathBuf], options: &Value) -> Result<Value, Fault> {
    let config = Config {
        cli: crate::application::claude_web_parent::ClaudeCliCloudSessionSender::default()
            .executable
            .into(),
        folders: serde_json::from_str(
            &std::env::var("HERDER_CLAUDE_WEB_FOLDERS").unwrap_or_default(),
        )
        .unwrap_or_default(),
        timeout: Duration::from_secs(45),
        delay: Duration::from_secs(30),
    };
    run(api, dirs, options, &config).await
}

fn refused(message: &'static str) -> Fault {
    Fault {
        message,
        data: Some(json!({"outcome":"not_created"})),
        ..ERROR
    }
}
fn unknown() -> Fault {
    Fault {
        data: Some(json!({"outcome":"unknown"})),
        ..ERROR
    }
}

fn command(bin: &Path) -> Command {
    let mut cmd = Command::new(bin);
    crate::child_env::strip_owner_credentials(cmd.as_std_mut());
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("ANTHROPIC_") {
            cmd.env_remove(key);
        }
    }
    cmd.kill_on_drop(true).stdin(Stdio::null());
    cmd
}

async fn git(folder: &Path, args: &[&str]) -> Result<String, Fault> {
    let out = command(Path::new("git"))
        .current_dir(folder)
        .env("GIT_TERMINAL_PROMPT", "0")
        .args(args)
        .output()
        .await
        .map_err(|_| refused("Cannot run git in mapped checkout"))?;
    if !out.status.success() {
        return Err(refused("Cannot verify checkout, origin or remote branch"));
    }
    String::from_utf8(out.stdout)
        .map(|s| s.trim_end().to_owned())
        .map_err(|_| refused("Invalid git output"))
}

async fn verify(folder: &Path, repo: &str) -> Result<(), Fault> {
    if !folder.is_absolute()
        || !folder.join(".git").exists()
        || !git(folder, &["rev-parse", "--show-prefix"])
            .await?
            .is_empty()
    {
        return Err(refused("Mapped folder must be an absolute checkout root"));
    }
    let remote = git(folder, &["remote", "get-url", "origin"]).await?;
    if !remote.contains(':') || contract::repo(&remote).as_deref() != Some(repo) {
        return Err(refused("Checkout origin differs from source repository"));
    }
    let branch = git(folder, &["symbolic-ref", "HEAD"]).await?;
    let head = git(folder, &["rev-parse", "HEAD"]).await?;
    if !branch.starts_with("refs/heads/")
        || git(folder, &["ls-remote", "--heads", "origin", &branch]).await?
            != format!("{head}\t{branch}")
    {
        return Err(refused("Checkout branch must be published at HEAD"));
    }
    if !git(
        folder,
        &[
            "status",
            "--porcelain",
            "--untracked-files=all",
            "--ignore-submodules=none",
        ],
    )
    .await?
    .is_empty()
    {
        return Err(refused("Checkout has local changes"));
    }
    Ok(())
}

async fn launch(
    config: &Config,
    dir: &Path,
    folder: &Path,
    model: &str,
    input: &str,
) -> Result<Receipt, Fault> {
    let mut child = command(&config.cli)
        .args(contract::args(model))
        .current_dir(folder)
        .env("CLAUDE_CONFIG_DIR", dir)
        .env_remove("CLAUDE_CODE_OAUTH_TOKEN")
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| refused("Cannot start Claude CLI"))?;
    let pid = child.id().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let (mut out, mut err) = (String::new(), String::new());
    let write = async move {
        let _ = stdin.write_all(input.as_bytes()).await;
    };
    let io = async {
        tokio::join!(
            write,
            stdout.read_to_string(&mut out),
            stderr.read_to_string(&mut err),
            child.wait()
        )
    };
    match timeout(config.timeout, io).await {
        Ok((_, Ok(_), Ok(_), Ok(_))) => Ok(contract::receipt(&out, &err)),
        _ => {
            // Helpers can keep inherited pipes open past the parent deadline.
            unsafe {
                libc::kill(-(pid as i32), libc::SIGKILL);
            }
            let _ = child.wait().await;
            Ok(Receipt::Unknown)
        }
    }
}

async fn find(web: &Web, start: i64, marker: &str) -> Result<Option<String>, Fault> {
    for row in web.pages("", None).await? {
        let created =
            chrono::DateTime::parse_from_rfc3339(row["created_at"].as_str().ok_or(ERROR)?)
                .map_err(|_| ERROR)?;
        if created.timestamp() < start {
            continue;
        }
        let id = row["id"].as_str().filter(|s| web_id(s)).ok_or(ERROR)?;
        let path = format!(
            "../code/sessions/{}/events",
            id.replacen("session_", "cse_", 1)
        );
        let page = web
            .fetch(&path, &[("limit", "100"), ("sort_order", "asc")], false)
            .await?;
        let events = page["data"].as_array().ok_or(ERROR)?;
        if events
            .iter()
            .filter_map(|event| message(event["payload"].clone(), id, 0))
            .any(|m| {
                m["role"] == "user"
                    && m["text"].as_str().and_then(|s| s.lines().next()) == Some(marker)
            })
        {
            return Ok(Some(id.into()));
        }
    }
    Ok(None)
}

async fn run(
    api: &str,
    dirs: &[PathBuf],
    options: &Value,
    config: &Config,
) -> Result<Value, Fault> {
    let old = options["sourceSessionId"]
        .as_str()
        .filter(|s| web_id(s))
        .ok_or_else(|| refused("Expected sourceSessionId"))?;
    let prompt = options["prompt"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| refused("Expected a task prompt"))?;
    for dir in dirs {
        let Ok((owner, row)) = bounded(async {
            let owner = web(api, dir).await?;
            let row = owner.get(old).await?;
            Ok((owner, row))
        })
        .await
        else {
            continue;
        };
        // Reuse the ownership lookup: the source may have resumed since the mail observation.
        if options["parent"].is_string() && row["connection_status"] == "connected" {
            return Err(refused("Source session is running"));
        }
        let repo = contract::source(&row)
            .ok_or_else(|| refused("Expected exactly one GitHub repository source"))?;
        let folder = config
            .folders
            .get(&repo)
            .ok_or_else(|| refused("No checkout mapped for source repository"))?;
        let model = contract::model(&row)
            .filter(|m| !m.starts_with('-') && !m.contains('\0'))
            .ok_or_else(|| refused("Missing or invalid source model"))?;
        timeout(ACCOUNT, verify(folder, &repo))
            .await
            .map_err(|_| refused("Checkout verification timed out"))??;
        let mut nonce = [0u8; 16];
        tokio::fs::File::open("/dev/urandom")
            .await
            .map_err(|_| refused("Cannot generate creation marker"))?
            .read_exact(&mut nonce)
            .await
            .map_err(|_| refused("Cannot generate creation marker"))?;
        let marker = format!("[herder-create:{:032x}]", u128::from_le_bytes(nonce));
        let start = chrono::Utc::now().timestamp();
        let id = match launch(config, dir, folder, model, &format!("{marker}\n{prompt}")).await? {
            Receipt::Created(id) => id,
            Receipt::Refused => return Err(refused("Claude CLI refused cloud creation")),
            Receipt::Unknown => {
                let scan = || bounded(find(&owner, start, &marker));
                if let Some(id) = scan().await.map_err(|_| unknown())? {
                    id
                } else {
                    tokio::time::sleep(config.delay).await;
                    scan()
                        .await
                        .map_err(|_| unknown())?
                        .ok_or_else(|| refused("Creation marker absent in two complete scans"))?
                }
            }
        };
        // Even when the CLI ignored options, the new row is authoritative.
        let actual = bounded(owner.get(&id)).await.unwrap_or_default();
        return Ok(
            json!({"id":id,"hostId":"claude-web","model":contract::model(&actual),"bound_device_uuid":actual["bound_device_uuid"]}),
        );
    }
    Err(refused(
        "No configured profile could read the source session",
    ))
}
