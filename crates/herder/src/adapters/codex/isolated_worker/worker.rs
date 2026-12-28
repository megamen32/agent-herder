//! Disposable native repair worker: the isolated turn driver (the process edge).

use super::super::connection::{CodexConnection, CodexInstance};
use super::tree::*;
use super::types::*;
use serde_json::json;
use std::{
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
    process::Stdio,
    time::{Duration, Instant},
};

impl IsolatedWorker {
    /// `parent_network` is the network-namespace identity captured outside the
    /// isolated launcher, in the CI launcher's `device:inode` format. A private
    /// model relay may listen on loopback; the Codex shell has network disabled.
    pub fn open(
        native_executable: &Path,
        parent_network: &str,
        model_endpoint: &str,
        model: &str,
        files: Vec<BaseFile>,
    ) -> WorkerResult<Self> {
        require_private_network(parent_network)?;
        let endpoint = reqwest::Url::parse(model_endpoint)?;
        if endpoint.scheme() != "http"
            || endpoint.host_str() != Some("127.0.0.1")
            || endpoint.port().is_none_or(|port| port == 0)
            || endpoint.path() != "/v1"
            || !endpoint.username().is_empty()
            || endpoint.password().is_some()
            || endpoint.query().is_some()
            || endpoint.fragment().is_some()
        {
            return Err("worker model must use a private loopback endpoint".into());
        }
        if model.is_empty()
            || model.len() > 128
            || !model
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-_./".contains(&byte))
        {
            return Err("invalid worker model identifier".into());
        }
        let executable = native_executable.canonicalize()?;
        let mut magic = [0; 4];
        File::open(&executable)?.read_exact(&mut magic)?;
        if magic != *b"\x7fELF" {
            return Err(
                "worker requires a trusted native Codex ELF, not a credential-reading launcher"
                    .into(),
            );
        }

        let task = tempfile::Builder::new()
            .prefix("herder-native-worker-")
            .tempdir()?;
        let root = task.path();
        let workspace = root.join("workspace");
        let scratch = root.join("scratch");
        let state = root.join("state");
        let code_home = state.join("codex");
        fs::create_dir(&workspace)?;
        fs::create_dir(&scratch)?;
        fs::create_dir_all(&code_home)?;
        let base = materialize(&workspace, files)?;
        let model_config = format!(
            "model = {}\nmodel_provider = \"worker\"\n[model_providers.worker]\nname = \"Worker model\"\nbase_url = {}\nwire_api = \"responses\"\n",
            json!(model),
            json!(endpoint.as_str()),
        );
        fs::write(code_home.join("config.toml"), model_config)?;
        let passwd = root.join("passwd");
        // The sandbox sees only this synthetic passwd, not the host's account database.
        fs::write(
            &passwd,
            format!(
                "worker:x:{}:{}:worker:{CODEX_HOME}:/bin/false\n",
                unsafe { libc::geteuid() },
                unsafe { libc::getegid() }
            ),
        )?;

        let mut command =
            crate::process::isolation::base_command(Path::new("/usr/bin/bwrap"), false);
        command
            .stderr(Stdio::null())
            .arg("--ro-bind")
            .arg(&passwd)
            .arg("/etc/passwd");
        for system in ["/usr", "/bin", "/lib", "/lib64"] {
            if Path::new(system).exists() {
                command.args(["--ro-bind", system, system]);
            }
        }
        command
            .arg("--ro-bind")
            .arg(executable)
            .arg(EXECUTABLE)
            .arg("--bind")
            .arg(&workspace)
            .arg(WORKSPACE)
            .arg("--bind")
            .arg(&scratch)
            .arg(SCRATCH)
            .arg("--bind")
            .arg(&state)
            .arg("/state")
            .args([
                "--chdir",
                WORKSPACE,
                "--clearenv",
                "--setenv",
                "HOME",
                CODEX_HOME,
                "--setenv",
                "CODEX_HOME",
                CODEX_HOME,
                "--setenv",
                "TMPDIR",
                SCRATCH,
                "--setenv",
                "PATH",
                "/usr/bin:/bin",
                "--",
                EXECUTABLE,
                "app-server",
                "--stdio",
                "--disable",
                "apps",
                "--disable",
                "enable_mcp_apps",
                "--disable",
                "plugins",
            ]);
        // Codex 0.170 extracts its Linux launcher under arg0-linux before applying
        // shell permissions. Permit reads of just those private bootstrap directories.
        let filesystem_rules = [
            (":root", "deny"),
            (":minimal", "read"),
            (":workspace_roots", "write"),
            (":tmpdir", "deny"),
            (":slash_tmp", "deny"),
            (SCRATCH, "write"),
            ("/state/codex/tmp/arg0", "read"),
            ("/state/codex/tmp/arg0-linux", "read"),
            (EXECUTABLE, "read"),
        ];
        let filesystem = filesystem_rules
            .map(|(path, permission)| format!("{}={}", json!(path), json!(permission)))
            .join(",");
        for setting in [
            format!("default_permissions={}", json!(PROFILE)),
            format!(r#"permissions.{PROFILE}.extends=":workspace""#),
            format!("permissions.{PROFILE}.filesystem={{{filesystem}}}"),
            format!("permissions.{PROFILE}.network.enabled=false"),
            format!("permissions.{PROFILE}.network.dangerously_allow_all_unix_sockets=false"),
            "apps._default.enabled=false".into(),
            "approval_policy=\"never\"".into(),
            "shell_environment_policy.inherit=\"none\"".into(),
            "shell_environment_policy.set.PATH=\"/usr/bin:/bin\"".into(),
        ] {
            command.arg("--config").arg(setting);
        }
        let mut connection = CodexConnection::spawn_isolated_stdio(
            CodexInstance {
                instance_id: "isolated-repair-worker".into(),
                executable: PathBuf::from(EXECUTABLE),
                code_home: PathBuf::from(CODEX_HOME),
                cwd: PathBuf::from(WORKSPACE),
                socket_path: None,
            },
            command,
        )?;
        let hello = connection.request(
            "initialize",
            json!({
                "clientInfo": {"name":"herder-isolated-worker","version":env!("CARGO_PKG_VERSION")},
                "capabilities":{"experimentalApi":true},
            }),
            Duration::from_secs(10),
        )?;
        if hello["codexHome"] != CODEX_HOME {
            return Err("native worker did not initialize in the disposable Codex home".into());
        }
        connection.notify("initialized", json!({}))?;
        let readback = connection.request(
            "config/read",
            json!({"includeLayers":false}),
            Duration::from_secs(10),
        )?;
        let config = &readback["config"];
        let profile = &config["permissions"][PROFILE];
        let filesystem = profile["filesystem"]
            .as_object()
            .ok_or("worker filesystem policy missing")?;
        if config["default_permissions"] != PROFILE
            || config["approval_policy"] != "never"
            || profile["extends"] != ":workspace"
            || !profile["workspace_roots"].is_null()
            || profile["network"]["enabled"] != false
            || profile["network"]["dangerously_allow_all_unix_sockets"] != false
            || filesystem
                .keys()
                .filter(|key| *key != "glob_scan_max_depth")
                .count()
                != filesystem_rules.len()
            || !filesystem_rules.iter().all(|(path, permission)| {
                filesystem.get(*path).and_then(|value| value.as_str()) == Some(*permission)
            })
        {
            return Err("Codex did not read back the exact isolated worker permissions".into());
        }
        Ok(Self {
            connection,
            task,
            base,
            model: model.to_owned(),
        })
    }

    /// Run one native turn. On refusal, timeout, or unknown outcome, the
    /// disposable worker is terminated and no patch is returned.
    pub fn draft(self, prompt: &str, timeout: Duration) -> WorkerResult<Vec<FileChange>> {
        self.finish_turn(prompt, timeout, None)
    }

    pub fn draft_with_gate(
        self,
        prompt: &str,
        timeout: Duration,
        gate: &[String],
    ) -> WorkerResult<Vec<FileChange>> {
        if !valid_gate(gate) {
            return Err("invalid owner gate command".into());
        }
        self.finish_turn(prompt, timeout, Some(gate))
    }

    fn finish_turn(
        mut self,
        prompt: &str,
        timeout: Duration,
        gate: Option<&[String]>,
    ) -> WorkerResult<Vec<FileChange>> {
        if prompt.is_empty()
            || prompt.len() > 32 * 1024
            || timeout.is_zero()
            || timeout > Duration::from_secs(600)
        {
            return Err("invalid worker prompt or deadline".into());
        }
        let deadline = Instant::now() + timeout;
        let remaining = || deadline.saturating_duration_since(Instant::now());
        let started = self.connection.request("thread/start", json!({
            "cwd":WORKSPACE, "model":self.model, "approvalPolicy":"never", "permissions":PROFILE,
        }), remaining())?;
        let thread = started["thread"]["id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or("native worker did not return a thread ID")?;
        let turn = self.connection.request(
            "turn/start",
            json!({
                "threadId":thread, "input":[{"type":"text","text":prompt}],
            }),
            remaining(),
        )?;
        let turn_id = turn["turn"]["id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or("native worker did not return a turn ID")?;
        let completion = self
            .connection
            .wait_notification(remaining(), |message| {
                message["method"] == "turn/completed"
                    && message["params"]["threadId"] == thread
                    && message["params"]["turn"]["id"] == turn_id
            })
            .ok_or("isolated native worker outcome is unknown")?;
        if completion["params"]["turn"]["status"] != "completed" {
            return Err("isolated native worker turn failed".into());
        }
        let candidate = gate
            .map(|_| workspace_patch(self.task.path(), &self.base))
            .transpose()?;
        if candidate.as_ref().is_some_and(Vec::is_empty) {
            return Ok(Vec::new());
        }
        if let Some(gate) = gate {
            let timeout = remaining()
                .checked_sub(Duration::from_secs(2))
                .filter(|time| !time.is_zero())
                .ok_or("isolated turn exhausted the gate deadline")?;
            let result = self.connection.request(
                "command/exec",
                json!({
                    "command":gate, "cwd":WORKSPACE, "permissionProfile":PROFILE,
                    "timeoutMs":timeout.as_millis() as u64, "outputBytesCap":32768,
                }),
                remaining(),
            )?;
            if result["exitCode"] != 0 {
                return Err("isolated owner gate failed".into());
            }
        }
        let Self {
            connection,
            task,
            base,
            ..
        } = self;
        drop(connection);
        let patch = workspace_patch(task.path(), &base)?;
        if candidate.is_some_and(|candidate| candidate != patch) {
            return Err("isolated owner gate changed the candidate patch".into());
        }
        Ok(patch)
    }
}
