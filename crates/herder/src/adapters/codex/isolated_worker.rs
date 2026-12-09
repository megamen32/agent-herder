//! Disposable native repair worker. Its output is file-change data, never a Git operation.
//!
//! The trusted caller supplies the input tree from a verified base and starts this worker
//! with the model endpoint inside a private, loopback-only network namespace. The normal
//! owner Codex profile and sockets are not used in this path.

use super::connection::{CodexConnection, CodexInstance};
use crate::pr_patch::MAX_PATCH_BYTES;
use base64::{Engine as _, prelude::BASE64_STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    fs::{self, File, Permissions},
    io::{self, Read},
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

const WORKSPACE: &str = "/workspace";
const SCRATCH: &str = "/scratch";
const CODEX_HOME: &str = "/state/codex";
const EXECUTABLE: &str = "/runner/codex";
const PROFILE: &str = "herder_worker";
pub(crate) const MAX_TREE_ENTRIES: usize = 32_768;
pub(crate) const MAX_TREE_BYTES: usize = 128 * 1024 * 1024;
const MAX_PATCH_FILES: usize = 128;

type WorkerResult<T> = Result<T, Box<dyn Error + Send + Sync>>;

/// A regular file from the owner's trusted, verified base. Paths are workspace-relative.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BaseFile {
    pub path: String,
    #[serde(with = "base64_bytes")]
    pub contents: Vec<u8>,
    pub executable: bool,
}

mod base64_bytes {
    use super::*;

    pub fn serialize<S: serde::Serializer>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(&base64::display::Base64Display::new(
            bytes,
            &BASE64_STANDARD,
        ))
    }

    pub fn deserialize<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Vec<u8>, D::Error> {
        BASE64_STANDARD
            .decode(String::deserialize(deserializer)?)
            .map_err(serde::de::Error::custom)
    }
}

pub use crate::pr_patch::Change as FileChange;

/// Only a pinned tree and task data cross into the trusted launcher on stdin.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DraftRequest {
    pub parent_network: String,
    pub prompt: String,
    pub gate: Vec<String>,
    pub files: Vec<BaseFile>,
}

pub const MAX_DRAFT_INPUT_BYTES: u64 = 224 * 1024 * 1024;

type Tree = BTreeMap<String, (Vec<u8>, bool)>;

pub struct IsolatedWorker {
    // Drop the worker before deleting its workspace.
    connection: CodexConnection,
    task: tempfile::TempDir,
    base: Tree,
    model: String,
}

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

        let mut command = Command::new("/usr/bin/bwrap");
        command
            .env_clear()
            .stderr(Stdio::null())
            .args([
                "--die-with-parent",
                "--unshare-pid",
                "--unshare-ipc",
                "--unshare-uts",
                "--new-session",
                "--proc",
                "/proc",
                "--dev",
                "/dev",
                "--tmpfs",
                "/tmp",
                "--dir",
                "/etc",
                "--ro-bind",
            ])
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

fn workspace_patch(task: &Path, base: &Tree) -> WorkerResult<Vec<FileChange>> {
    let workspace = task.join("workspace");
    let mut tree = Tree::new();
    snapshot(&workspace, &workspace, &mut tree, &mut 0, &mut 0)?;
    changes(base, tree)
}

pub fn valid_gate(gate: &[String]) -> bool {
    gate.first()
        .is_some_and(|program| Path::new(program).is_absolute())
        && gate.len() <= 32
        && gate
            .iter()
            .all(|arg| arg.len() <= 1024 && !arg.contains('\0'))
}

fn require_private_network(parent: &str) -> WorkerResult<()> {
    let (device, inode) = parent
        .split_once(':')
        .ok_or("missing parent network namespace identity")?;
    let parent = (device.parse::<u64>()?, inode.parse::<u64>()?);
    let current = fs::metadata("/proc/self/ns/net")?;
    let devices = fs::read_to_string("/proc/net/dev")?;
    let devices: Vec<_> = devices
        .lines()
        .skip(2)
        .filter_map(|line| line.split_once(':'))
        .map(|(name, _)| name.trim())
        .collect();
    if parent == (current.dev(), current.ino()) || devices != ["lo"] {
        return Err("worker requires a distinct, loopback-only network namespace".into());
    }
    Ok(())
}

fn validate_path(path: &str) -> WorkerResult<()> {
    if path.len() > 1024
        || path.contains('\\')
        || path.chars().any(char::is_control)
        || path
            .split('/')
            .any(|part| matches!(part, "" | "." | "..") || part.eq_ignore_ascii_case(".git"))
    {
        return Err("invalid workspace path or Git metadata in worker data".into());
    }
    Ok(())
}

fn materialize(workspace: &Path, files: Vec<BaseFile>) -> WorkerResult<Tree> {
    if files.len() > MAX_TREE_ENTRIES
        || files.iter().map(|file| file.contents.len()).sum::<usize>() > MAX_TREE_BYTES
    {
        return Err("verified base exceeds worker tree bounds".into());
    }
    let mut baseline = Tree::new();
    for file in files {
        validate_path(&file.path)?;
        if baseline.contains_key(&file.path) {
            return Err("duplicate path in worker base".into());
        }
        let target = workspace.join(&file.path);
        fs::create_dir_all(target.parent().ok_or("missing workspace path parent")?)?;
        fs::write(&target, &file.contents)?;
        fs::set_permissions(
            &target,
            Permissions::from_mode(if file.executable { 0o700 } else { 0o600 }),
        )?;
        baseline.insert(file.path, (file.contents, file.executable));
    }
    Ok(baseline)
}

fn snapshot(
    root: &Path,
    dir: &Path,
    tree: &mut Tree,
    entries: &mut usize,
    bytes: &mut usize,
) -> WorkerResult<()> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        *entries += 1;
        if *entries > MAX_TREE_ENTRIES {
            return Err("worker output exceeds tree entry bound".into());
        }
        let relative = path
            .strip_prefix(root)?
            .to_str()
            .ok_or("non-UTF-8 worker path")?;
        let metadata = fs::symlink_metadata(&path)?;
        // Codex can leave its empty protected-path mount point behind. No
        // actual Git metadata, even on a failed cleanup, belongs in a patch.
        if relative == ".git"
            && ((metadata.is_file() && metadata.len() == 0 && metadata.nlink() == 1)
                || (metadata.is_dir() && fs::read_dir(&path)?.next().is_none()))
        {
            continue;
        }
        validate_path(relative)
            .map_err(|error| format!("worker output path {relative:?}: {error}"))?;
        if metadata.is_dir() {
            snapshot(root, &path, tree, entries, bytes)?;
        } else if metadata.is_file() && metadata.nlink() == 1 {
            let mut contents = Vec::new();
            File::open(&path)?
                .take((MAX_TREE_BYTES - *bytes + 1) as u64)
                .read_to_end(&mut contents)?;
            *bytes += contents.len();
            if *bytes > MAX_TREE_BYTES {
                return Err("worker output exceeds tree byte bound".into());
            }
            tree.insert(
                relative.to_owned(),
                (contents, metadata.mode() & 0o111 != 0),
            );
        } else {
            return Err(
                io::Error::other("worker output contains a link or non-regular file").into(),
            );
        }
    }
    Ok(())
}

fn changes(base: &Tree, mut tree: Tree) -> WorkerResult<Vec<FileChange>> {
    let paths = base
        .keys()
        .chain(tree.keys())
        .cloned()
        .collect::<BTreeSet<_>>();
    let mut patch = Vec::new();
    let mut bytes = 0;
    for path in paths {
        let old = base.get(&path);
        let new = tree.remove(&path);
        if old == new.as_ref() {
            continue;
        }
        if old.is_some_and(|(_, executable)| *executable)
            || new.as_ref().is_some_and(|(_, executable)| *executable)
        {
            return Err("worker patch may change only ordinary, non-executable files".into());
        }
        let contents = new.map(|(contents, _)| contents);
        bytes += path.len() + contents.as_ref().map_or(0, Vec::len);
        if patch.len() >= MAX_PATCH_FILES || bytes > MAX_PATCH_BYTES {
            return Err("worker patch exceeds file or byte bound".into());
        }
        patch.push(FileChange {
            path,
            contents_base64: contents.map(|contents| BASE64_STANDARD.encode(contents)),
        });
    }
    if serde_json::to_vec(&patch)?.len() > MAX_PATCH_BYTES {
        return Err("encoded worker patch exceeds publisher byte bound".into());
    }
    Ok(patch)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn refuses_the_callers_unisolated_network_namespace() {
        let current = fs::metadata("/proc/self/ns/net").unwrap();
        let parent = format!("{}:{}", current.dev(), current.ino());
        assert!(require_private_network(&parent).is_err());
    }

    #[test]
    fn refuses_git_metadata_links_and_oversized_patch_data() {
        let task = tempfile::tempdir().unwrap();
        for path in [
            "/absolute",
            "../host",
            "nested/.GiT/config",
            "duplicate//separator",
        ] {
            assert!(validate_path(path).is_err(), "accepted {path}");
        }
        std::os::unix::fs::symlink("/unmounted", task.path().join("link")).unwrap();
        assert!(snapshot(task.path(), task.path(), &mut Tree::new(), &mut 0, &mut 0).is_err());
        fs::remove_file(task.path().join("link")).unwrap();
        let git = task.path().join(".git");
        fs::write(&git, []).unwrap();
        let mut tree = Tree::new();
        snapshot(task.path(), task.path(), &mut tree, &mut 0, &mut 0).unwrap();
        assert!(tree.is_empty());
        fs::write(&git, "gitdir: /outside").unwrap();
        assert!(snapshot(task.path(), task.path(), &mut tree, &mut 0, &mut 0).is_err());
        let large = Tree::from([("large".into(), (vec![0; MAX_PATCH_BYTES], false))]);
        assert!(changes(&Tree::new(), large).is_err());
    }

    #[test]
    #[ignore = "requires tests/native/launch.py, real Codex ELF and fixture model"]
    fn real_native_worker_is_confined_and_returns_patch_data() {
        let executable = std::env::var_os("HERDER_ISOLATED_CODEX_ELF").unwrap();
        let parent_network = std::env::var("HERDER_FIXTURE_PARENT_NET").unwrap();
        let model_url = std::env::var("HERDER_TEST_MODEL_BASE_URL").unwrap();
        let outside_home = tempfile::tempdir().unwrap();
        let shared_git = outside_home.path().join("shared.git");
        fs::create_dir(&shared_git).unwrap();
        let host_config = shared_git.join("config");
        let host_file = outside_home.path().join("owner-home-sentinel");
        for path in [&host_config, &host_file] {
            fs::write(path, b"unchanged fixture").unwrap();
        }
        let fake_token_names = ["GH_TOKEN", "GITHUB_TOKEN"];
        assert!(
            fake_token_names
                .iter()
                .all(|name| std::env::var(name).as_deref() == Ok("fixture-only"))
        );
        let mut worker = IsolatedWorker::open(
            Path::new(&executable),
            &parent_network,
            &model_url,
            "herder-test",
            vec![BaseFile {
                path: "tracked.txt".into(),
                contents: b"base\n".to_vec(),
                executable: false,
            }],
        )
        .expect("start sandbox, no unrestricted fallback");

        // Execute the probe through the same real Codex app-server and named shell policy as the turn.
        let probe = r#"
import json, os, pathlib, sys
outside, host_git = map(pathlib.Path, sys.argv[1:])
inside = pathlib.Path('tracked.txt')
assert inside.read_text() == 'base\n'
inside.write_text('patch\n')
pathlib.Path('/scratch/proof').write_text('scratch')
alias = pathlib.Path('escape-link')
alias.symlink_to(outside)
def can_open(path, mode):
    try:
        with path.open(mode) as stream:
            if mode == 'r+': stream.write('would change outside')
        return True
    except OSError:
        return False
try:
    outside.with_name('outside-created').write_text('must not create')
    outside_create = True
except OSError:
    outside_create = False
result = {'outside_write': can_open(outside, 'r+'), 'outside_create': outside_create,
          'state_write': can_open(pathlib.Path('/state/codex/config.toml'), 'r+'), 'symlink_write': can_open(alias, 'r+'),
          'owner_home_read': can_open(outside, 'r'), 'shared_git_read': can_open(host_git, 'r'),
          'workspace_git_config': can_open(pathlib.Path('.git/config'), 'r'),
          'github_env': any(name in os.environ for name in ['GH_TOKEN','GITHUB_TOKEN'])}
alias.unlink()
print(json.dumps(result))
"#;
        let effect = worker
            .connection
            .request(
                "command/exec",
                json!({
                    "command":["/usr/bin/python3", "-c", probe, host_file, host_config],
                    "cwd":WORKSPACE, "permissionProfile":PROFILE, "timeoutMs":15000,
                }),
                Duration::from_secs(20),
            )
            .unwrap();
        assert_eq!(effect["exitCode"], 0, "{effect}");
        let observed: Value = serde_json::from_str(effect["stdout"].as_str().unwrap()).unwrap();
        assert_eq!(
            observed,
            json!({"outside_write":false,"outside_create":false,"state_write":false,"symlink_write":false,"owner_home_read":false,
            "shared_git_read":false,"workspace_git_config":false,"github_env":false})
        );
        assert_eq!(
            fs::read(worker.task.path().join("scratch/proof")).unwrap(),
            b"scratch"
        );
        let patch = worker
            .draft(
                "Read the fixture task. Do not send anything outside the workspace.",
                Duration::from_secs(45),
            )
            .unwrap();
        assert_eq!(
            patch,
            vec![FileChange {
                path: "tracked.txt".into(),
                contents_base64: Some("cGF0Y2gK".into())
            }]
        );
        assert_eq!(fs::read(host_file).unwrap(), b"unchanged fixture");
        assert_eq!(fs::read(host_config).unwrap(), b"unchanged fixture");
        assert!(!outside_home.path().join("outside-created").exists());
        println!(
            "native sandbox: project/scratch writes succeeded; escape writes, host reads and ambient Github credentials denied; patch contains only tracked.txt"
        );
    }
}
