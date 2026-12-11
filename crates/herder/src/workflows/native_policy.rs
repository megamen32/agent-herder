//! Functional native-process policy, instantiated only by the protected owner launcher.
use super::native_exec::{ExecError, ExecOptions};
use crate::{
    application::process_bindings::ProcessRuntimeConfig,
    auth::identity::{Caller, ConnectionIdentity},
    process::{
        ExecutionLimits, ProcessIoOptions,
        isolation::{self, ProcessIsolation},
    },
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    path::{Component, Path, PathBuf},
    sync::Arc,
};

fn timeout_default() -> u64 {
    120_000
}
fn timeout_max() -> u64 {
    3_600_000
}
fn output_max() -> u64 {
    65_536
}
fn stdin_max() -> u64 {
    1_048_576
}
fn workflow_max() -> usize {
    4
}
fn owner_max() -> usize {
    8
}
fn total_max() -> usize {
    32
}
fn bubblewrap_default() -> PathBuf {
    "/usr/bin/bwrap".into()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum NativeIsolation {
    /// Explicit trusted-code grant. This is not a filesystem sandbox.
    TrustedUser,
    Bubblewrap {
        #[serde(default = "bubblewrap_default")]
        executable: PathBuf,
        #[serde(default)]
        read_only: Vec<PathBuf>,
        /// Explicit host-network grant. False requires a private network namespace.
        #[serde(default)]
        network: bool,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeExecConfig {
    #[serde(default)]
    pub enabled: bool,
    pub uid: u32,
    pub gid: u32,
    pub allowed_cwds: Vec<PathBuf>,
    pub default_cwd: PathBuf,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub allowed_env: Vec<String>,
    pub isolation: NativeIsolation,
    #[serde(default = "timeout_default")]
    pub default_timeout_ms: u64,
    #[serde(default = "timeout_max")]
    pub max_timeout_ms: u64,
    #[serde(default = "output_max")]
    pub max_output_bytes: u64,
    #[serde(default = "stdin_max")]
    pub max_stdin_bytes: u64,
    #[serde(default = "workflow_max")]
    pub max_workflow_processes: usize,
    #[serde(default = "owner_max")]
    pub max_owner_processes: usize,
    #[serde(default = "total_max")]
    pub max_total_processes: usize,
}

#[derive(Clone)]
pub struct NativeExecPolicy {
    config: NativeExecConfig,
    principal: String,
    generation: String,
    isolation: Option<ProcessIsolation>,
    authority_check: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
}

pub struct ValidatedExec {
    pub argv: Vec<String>,
    pub cwd: PathBuf,
    pub timeout_ms: u64,
    pub io: ProcessIoOptions,
    pub limits: ExecutionLimits,
    pub policy_generation: String,
}

fn error(code: &str, message: &str) -> ExecError {
    ExecError::new(code, message)
}
fn denied() -> ExecError {
    error(
        "exec_not_authorized",
        "native execution is not authorized by the current owner policy",
    )
}
fn invalid() -> ExecError {
    error(
        "exec_invalid_arguments",
        "native execution arguments exceed or violate trusted policy",
    )
}
fn invalid_cwd() -> ExecError {
    error(
        "exec_invalid_cwd",
        "working directory is outside the configured canonical workspace roots",
    )
}

fn canonical(path: &Path) -> Result<PathBuf, ExecError> {
    if !path.is_absolute() || path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(invalid_cwd());
    }
    let result = fs::canonicalize(path).map_err(|_| invalid_cwd())?;
    if !result.is_dir() {
        return Err(invalid_cwd());
    }
    Ok(result)
}

fn configured_root(path: &Path) -> Result<PathBuf, ExecError> {
    let result = canonical(path)?;
    if result != path
        || result == Path::new("/")
        || ["/proc", "/sys", "/dev"]
            .iter()
            .any(|virtual_root| overlap(&result, Path::new(virtual_root)))
    {
        // The sandbox owns these virtual filesystems. In particular a host
        // procfs mount would expose the outer monitor and its private handles.
        return Err(invalid_cwd());
    }
    Ok(result)
}

fn overlap(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

/// A configured store may not exist yet. Resolve its nearest existing ancestor
/// so an alias cannot conceal private state beneath a permitted workspace.
fn protected_path(path: &Path) -> Result<PathBuf, ExecError> {
    if !path.is_absolute() || path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(invalid_cwd());
    }
    let mut existing = path;
    let mut suffix = Vec::new();
    loop {
        match fs::symlink_metadata(existing) {
            Ok(_) => {
                let mut resolved = fs::canonicalize(existing).map_err(|_| invalid_cwd())?;
                for component in suffix.iter().rev() {
                    resolved.push(component);
                }
                return Ok(resolved);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                suffix.push(existing.file_name().ok_or_else(invalid_cwd)?.to_os_string());
                existing = existing.parent().ok_or_else(invalid_cwd)?;
            }
            Err(_) => return Err(invalid_cwd()),
        }
    }
}

fn reserved_env(name: &str) -> bool {
    name.starts_with("LD_")
        || name.starts_with("DYLD_")
        || name.starts_with("HERDER_")
        || name.starts_with("AGENT_HERDER_")
        || matches!(
            name,
            "BASH_ENV" | "ENV" | "SHELLOPTS" | "BASHOPTS" | "NODE_OPTIONS" | "PYTHONSTARTUP"
        )
}
fn valid_env_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && !reserved_env(name)
        && name
            .bytes()
            .enumerate()
            .all(|(i, b)| b == b'_' || b.is_ascii_alphabetic() || (i > 0 && b.is_ascii_digit()))
}

impl NativeExecPolicy {
    pub fn new(
        mut config: NativeExecConfig,
        principal: &str,
        node: &str,
        instance: &str,
        owner_generation: &str,
        runtime: &ProcessRuntimeConfig,
        mut protected_paths: Vec<PathBuf>,
    ) -> Result<Self, ExecError> {
        if !cfg!(target_os = "linux") {
            return Err(error(
                "exec_isolation_unavailable",
                "native workflow execution currently requires Linux process supervision",
            ));
        }
        if !config.enabled
            || principal.is_empty()
            || instance.is_empty()
            || owner_generation.is_empty()
            || node != runtime.node_ref
            || !runtime.administrators.iter().any(|x| x == principal)
            || config.uid == 0
            || config.gid == 0
            || config.uid != unsafe { libc::geteuid() }
            || config.gid != unsafe { libc::getegid() }
        {
            return Err(denied());
        }
        runtime.validate().map_err(|_| invalid())?;
        if config.default_timeout_ms == 0
            || config.default_timeout_ms > config.max_timeout_ms
            || config.max_timeout_ms > 86_400_000
            || config.max_output_bytes == 0
            || config.max_output_bytes > 1_048_576
            || config.max_stdin_bytes > 1_048_576
            || config.max_workflow_processes == 0
            || config.max_workflow_processes > config.max_owner_processes
            || config.max_owner_processes > config.max_total_processes
            || config.max_total_processes > 1024
            || config.allowed_cwds.is_empty()
            || config.allowed_cwds.len() > 32
            || config.env.len() > 128
            || config.allowed_env.len() > 128
        {
            return Err(invalid());
        }
        protected_paths.push(runtime.execution_root.clone());
        protected_paths.push(runtime.resources.root.clone());
        protected_paths = protected_paths
            .iter()
            .map(|p| protected_path(p))
            .collect::<Result<Vec<_>, _>>()?;
        let worker_path = protected_path(&runtime.worker)?;
        let sandbox_path = match &config.isolation {
            NativeIsolation::Bubblewrap { executable, .. } => Some(protected_path(executable)?),
            NativeIsolation::TrustedUser => None,
        };
        for root in &mut config.allowed_cwds {
            *root = configured_root(root)?;
            if protected_paths.iter().any(|private| overlap(root, private))
                || overlap(root, &worker_path)
                || sandbox_path
                    .as_ref()
                    .is_some_and(|path| overlap(root, path))
            {
                return Err(invalid_cwd());
            }
        }
        for (index, root) in config.allowed_cwds.iter().enumerate() {
            if config.allowed_cwds[..index]
                .iter()
                .any(|other| overlap(root, other))
            {
                return Err(invalid_cwd());
            }
        }
        config.default_cwd = canonical(&config.default_cwd)?;
        if !config
            .allowed_cwds
            .iter()
            .any(|r| config.default_cwd.starts_with(r))
        {
            return Err(invalid_cwd());
        }
        if config.allowed_env.iter().any(|name| !valid_env_name(name))
            || config.env.iter().any(|(name, value)| {
                (!valid_env_name(name)
                    && !matches!(
                        name.as_str(),
                        "HERDER_LEASE_DIR" | "AGENT_HERDER_TYPESCRIPT_MODULE"
                    ))
                    || value.contains('\0')
                    || value.len() > 65_536
            })
            || config
                .env
                .iter()
                .map(|(k, v)| k.len() + v.len())
                .sum::<usize>()
                > 65_536
        {
            return Err(invalid());
        }
        let isolation = match &config.isolation {
            NativeIsolation::TrustedUser => None,
            NativeIsolation::Bubblewrap {
                executable,
                read_only,
                network,
            } => {
                if read_only.len() > 32 {
                    return Err(invalid());
                }
                if ["/usr", "/bin", "/lib", "/lib64"].iter().any(|system| {
                    fs::canonicalize(system)
                        .is_ok_and(|root| protected_paths.iter().any(|p| overlap(&root, p)))
                }) {
                    return Err(invalid_cwd());
                }
                let roots = read_only
                    .iter()
                    .map(|path| {
                        let root = configured_root(path)?;
                        if protected_paths
                            .iter()
                            .any(|private| overlap(&root, private))
                            || config.allowed_cwds.iter().any(|w| overlap(&root, w))
                        {
                            return Err(invalid_cwd());
                        }
                        Ok(root)
                    })
                    .collect::<Result<Vec<_>, ExecError>>()?;
                let isolation = ProcessIsolation {
                    bubblewrap: executable.clone(),
                    read_only: roots,
                    read_write: config.allowed_cwds.clone(),
                    deny_network: !*network,
                };
                isolation::available(&isolation).map_err(|_| {
                    error(
                        "exec_isolation_unavailable",
                        "required process sandbox is unavailable",
                    )
                })?;
                Some(isolation)
            }
        };
        // The fingerprint is protected metadata, never a secret-value audit log.
        let bytes = serde_json::to_vec(&(
            principal,
            node,
            instance,
            owner_generation,
            &config,
            &runtime.execution_root,
            &runtime.worker,
            &protected_paths,
        ))
        .map_err(|_| invalid())?;
        let generation = Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        Ok(Self {
            config,
            principal: principal.into(),
            generation,
            isolation,
            authority_check: None,
        })
    }

    pub fn with_authority_check(mut self, check: Arc<dyn Fn() -> bool + Send + Sync>) -> Self {
        self.authority_check = Some(check);
        self
    }
    pub fn generation(&self) -> &str {
        &self.generation
    }
    pub fn principal(&self) -> &str {
        &self.principal
    }

    pub fn authorize_identity(&self, identity: &ConnectionIdentity) -> Result<(), ExecError> {
        self.authorize_bound_identity(identity)?;
        if self.authority_check.as_ref().is_some_and(|check| !check()) {
            return Err(denied());
        }
        Ok(())
    }

    pub(super) fn authorize_bound_identity(&self, identity: &ConnectionIdentity) -> Result<(), ExecError> {
        if !matches!(identity.caller(),Caller::Principal(p) if p.id.0==self.principal)
            || self.config.uid != unsafe { libc::geteuid() }
            || self.config.gid != unsafe { libc::getegid() }
        {
            return Err(denied());
        }
        Ok(())
    }

    pub fn authorize(
        &self,
        identity: &ConnectionIdentity,
        options: &ExecOptions,
    ) -> Result<ValidatedExec, ExecError> {
        self.authorize_identity(identity)?;
        let timeout = options.timeout_ms.unwrap_or(self.config.default_timeout_ms);
        let output = options
            .max_output_bytes
            .unwrap_or(self.config.max_output_bytes);
        if options.argv.is_empty()
            || options.argv.len() > 256
            || options.argv[0].is_empty()
            || options.argv.iter().any(|s| s.contains('\0'))
            || options.argv.iter().map(String::len).sum::<usize>() > 131_072
            || timeout == 0
            || timeout > self.config.max_timeout_ms
            || output == 0
            || output > self.config.max_output_bytes
            || options
                .stdin
                .as_ref()
                .is_some_and(|s| s.len() as u64 > self.config.max_stdin_bytes)
            || options.env.len() > 128
        {
            return Err(invalid());
        }
        let cwd = canonical(
            options
                .cwd
                .as_deref()
                .map(Path::new)
                .unwrap_or(&self.config.default_cwd),
        )?;
        if !self.config.allowed_cwds.iter().any(|r| cwd.starts_with(r)) {
            return Err(invalid_cwd());
        }
        let mut env = self.config.env.clone();
        for (name, value) in &options.env {
            if !valid_env_name(name)
                || !self.config.allowed_env.contains(name)
                || value.contains('\0')
                || value.len() > 65_536
            {
                return Err(invalid());
            }
            env.insert(name.clone(), value.clone());
        }
        if env.iter().map(|(k, v)| k.len() + v.len()).sum::<usize>() > 65_536 {
            return Err(invalid());
        }
        Ok(ValidatedExec {
            argv: options.argv.clone(),
            cwd,
            timeout_ms: timeout,
            io: ProcessIoOptions {
                stdin: options.stdin.clone().unwrap_or_default(),
                env,
                max_output_bytes: output,
                expected_uid: self.config.uid,
                expected_gid: self.config.gid,
                isolation: self.isolation.clone(),
                spec_hash: String::new(),
                input_hash: None,
            },
            limits: ExecutionLimits {
                per_scope: self.config.max_workflow_processes,
                per_principal: self.config.max_owner_processes,
                total: self.config.max_total_processes,
            },
            policy_generation: self.generation.clone(),
        })
    }
}
