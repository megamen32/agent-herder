//! Functional native-process policy, instantiated only by the protected owner launcher.
#[path = "native_policy_owner.rs"]
mod owner_default;
use super::native_exec::{ExecError, ExecOptions};
use crate::{
    application::process_bindings::ProcessRuntimeConfig,
    auth::identity::ConnectionIdentity,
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
    let observed = fs::canonicalize(path).ok().map(|resolved| {
        let is_directory = resolved.is_dir();
        (resolved, is_directory)
    });
    directory_from_observation(path, observed)
}

fn directory_from_observation(path: &Path, observed: Option<(PathBuf, bool)>) -> Result<PathBuf, ExecError> {
    if !path.is_absolute() || path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(invalid_cwd());
    }
    let (result, is_directory) = observed.ok_or_else(invalid_cwd)?;
    if !is_directory {
        return Err(invalid_cwd());
    }
    Ok(result)
}

fn configured_root(path: &Path) -> Result<PathBuf, ExecError> {
    let result = canonical(path)?;
    validate_configured_root(path, &result)?;
    Ok(result)
}

fn validate_configured_root(path: &Path, result: &Path) -> Result<(), ExecError> {
    if result != path
        || result == Path::new("/")
        || ["/proc", "/sys", "/dev"]
            .iter()
            .any(|virtual_root| overlap(result, Path::new(virtual_root)))
    {
        // The sandbox owns these virtual filesystems. In particular a host
        // procfs mount would expose the outer monitor and its private handles.
        return Err(invalid_cwd());
    }
    Ok(())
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

fn validate_configuration(
    config: &NativeExecConfig, principal: &str, node: &str, instance: &str,
    owner_generation: &str, runtime: &ProcessRuntimeConfig, process_user: (u32, u32),
) -> Result<(), ExecError> {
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
            || config.uid != process_user.0
            || config.gid != process_user.1
        {
            return Err(denied());
        }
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
    Ok(())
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
        validate_configuration(&config, principal, node, instance, owner_generation, runtime,
            (unsafe { libc::geteuid() }, unsafe { libc::getegid() }))?;
        runtime.validate().map_err(|_| invalid())?;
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
        config.allowed_cwds = config.allowed_cwds.iter().map(|root| configured_root(root)).collect::<Result<_, _>>()?;
        config.default_cwd = canonical(&config.default_cwd)?;
        let read_only = match &config.isolation {
            NativeIsolation::TrustedUser => Vec::new(),
            NativeIsolation::Bubblewrap { read_only, .. } => {
                if read_only.len() > 32 { return Err(invalid()); }
                read_only.iter().map(|path| configured_root(path)).collect::<Result<_, _>>()?
            },
        };
        let system_roots: Vec<_> = ["/usr", "/bin", "/lib", "/lib64"].iter()
            .filter_map(|path| fs::canonicalize(path).ok()).collect();
        validate_path_plan(&config, &protected_paths, &worker_path, sandbox_path.as_deref(), &read_only, &system_roots)?;
        let isolation = match &config.isolation {
            NativeIsolation::TrustedUser => None,
            NativeIsolation::Bubblewrap { executable, network, .. } => {
                let isolation = ProcessIsolation {
                    bubblewrap: executable.clone(), read_only,
                    read_write: config.allowed_cwds.clone(), deny_network: !*network,
                };
                isolation::available(&isolation).map_err(|_| error("exec_isolation_unavailable", "required process sandbox is unavailable"))?;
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
        authorize_observed_identity(&self.config, &self.principal, super::native_exec::principal(identity),
            (unsafe { libc::geteuid() }, unsafe { libc::getegid() }),
            self.authority_check.as_ref().is_none_or(|check| check()))
    }

    pub(super) fn authorize_bound_identity(&self, identity: &ConnectionIdentity) -> Result<(), ExecError> {
        authorize_observed_identity(&self.config, &self.principal, super::native_exec::principal(identity),
            (unsafe { libc::geteuid() }, unsafe { libc::getegid() }), true)
    }

    pub fn authorize(
        &self,
        identity: &ConnectionIdentity,
        options: &ExecOptions,
    ) -> Result<ValidatedExec, ExecError> {
        self.authorize_identity(identity)?;
        validate_options(&self.config, options)?;
        let cwd = canonical(options.cwd.as_deref().map(Path::new).unwrap_or(&self.config.default_cwd));
        plan_execution(&self.config, options, cwd, self.isolation.as_ref(), &self.generation)
    }
}

// All policy decisions below consume observations supplied by the adapter.
fn validate_options(config: &NativeExecConfig, options: &ExecOptions) -> Result<(), ExecError> {
        let timeout = options.timeout_ms.unwrap_or(config.default_timeout_ms);
        let output = options
            .max_output_bytes
            .unwrap_or(config.max_output_bytes);
        if options.argv.is_empty()
            || options.argv.len() > 256
            || options.argv[0].is_empty()
            || options.argv.iter().any(|s| s.contains('\0'))
            || options.argv.iter().map(String::len).sum::<usize>() > 131_072
            || timeout == 0
            || timeout > config.max_timeout_ms
            || output == 0
            || output > config.max_output_bytes
            || options
                .stdin
                .as_ref()
                .is_some_and(|s| s.len() as u64 > config.max_stdin_bytes)
            || options.env.len() > 128
        {
            return Err(invalid());
        }
        Ok(())
}

fn plan_execution(
    config: &NativeExecConfig, options: &ExecOptions,
    cwd_observation: Result<PathBuf, ExecError>, isolation: Option<&ProcessIsolation>, generation: &str,
) -> Result<ValidatedExec, ExecError> {
        validate_options(config, options)?;
        let timeout = options.timeout_ms.unwrap_or(config.default_timeout_ms);
        let output = options.max_output_bytes.unwrap_or(config.max_output_bytes);
        let cwd = cwd_observation?;
        if !config.allowed_cwds.iter().any(|r| cwd.starts_with(r)) {
            return Err(invalid_cwd());
        }
        let mut env = config.env.clone();
        for (name, value) in &options.env {
            if !valid_env_name(name)
                || !config.allowed_env.contains(name)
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
                expected_uid: config.uid,
                expected_gid: config.gid,
                isolation: isolation.cloned(),
                spec_hash: String::new(),
                input_hash: None,
            },
            limits: ExecutionLimits {
                per_scope: config.max_workflow_processes,
                per_principal: config.max_owner_processes,
                total: config.max_total_processes,
            },
            policy_generation: generation.into(),
        })
}

fn authorize_observed_identity(config: &NativeExecConfig, principal: &str, caller: Option<&str>, user: (u32, u32), authority_valid: bool) -> Result<(), ExecError> {
    if caller != Some(principal) || user != (config.uid, config.gid) || !authority_valid {
        return Err(denied());
    }
    Ok(())
}

fn validate_path_plan(
    config: &NativeExecConfig, protected: &[PathBuf], worker: &Path,
    sandbox: Option<&Path>, read_only: &[PathBuf], system_roots: &[PathBuf],
) -> Result<(), ExecError> {
    for (index, root) in config.allowed_cwds.iter().enumerate() {
        if protected.iter().any(|private| overlap(root, private)) || overlap(root, worker)
            || sandbox.is_some_and(|path| overlap(root, path))
            || config.allowed_cwds[..index].iter().any(|other| overlap(root, other)) {
            return Err(invalid_cwd());
        }
    }
    if !config.allowed_cwds.iter().any(|root| config.default_cwd.starts_with(root)) {
        return Err(invalid_cwd());
    }
    if matches!(config.isolation, NativeIsolation::Bubblewrap { .. }) {
        if read_only.len() > 32 { return Err(invalid()); }
        if system_roots.iter().any(|root| protected.iter().any(|private| overlap(root, private)))
            || read_only.iter().any(|root| protected.iter().any(|private| overlap(root, private))
                || config.allowed_cwds.iter().any(|work| overlap(root, work))) {
            return Err(invalid_cwd());
        }
    }
    Ok(())
}

#[cfg(all(test, target_os = "linux"))]
mod policy_decision_tests {
    use super::*;
    use serde_json::json;

    fn config() -> NativeExecConfig {
        serde_json::from_value(json!({"enabled":true,"uid":1001,"gid":1002,
            "allowed_cwds":["/work"],"default_cwd":"/work","allowed_env":["VISIBLE"],
            "env":{"LANG":"C.UTF-8"},"isolation":{"kind":"trusted_user"}})).unwrap()
    }
    fn runtime() -> ProcessRuntimeConfig {
        serde_json::from_value(json!({"version":1,"node_ref":"node","worker":"/tools/worker",
            "execution_root":"/private/processes","administrators":["alice"],
            "resources":{"storage_id":"test","authority_node":"node","root":"/private/resources","schema":"v1","route":{"type":"local"}}})).unwrap()
    }

    #[test]
    fn native_policy_pure_identity_checks_owner_user_and_revocation() {
        for (caller, user, grant, allowed) in [
            (Some("alice"),(1001,1002),true,true), (None,(1001,1002),true,false),
            (Some("bob"),(1001,1002),true,false), (Some("alice"),(0,1002),true,false),
            (Some("alice"),(1001,0),true,false), (Some("alice"),(1001,1002),false,false),
        ] {
            assert_eq!(authorize_observed_identity(&config(), "alice", caller, user, grant).is_ok(), allowed);
        }
    }

    #[test]
    fn native_policy_pure_configuration_uses_observed_identity_and_trusted_limits() {
        let runtime = runtime();
        for (enabled, uid, limit, expected) in [(true,1001,3_600_000,true),(false,1001,3_600_000,false),
            (true,0,3_600_000,false),(true,1001,0,false),(true,1001,86_400_001,false)] {
            let mut cfg = config(); cfg.enabled=enabled;cfg.uid=uid;cfg.max_timeout_ms=limit;
            assert_eq!(validate_configuration(&cfg,"alice","node","instance","generation",&runtime,(1001,1002)).is_ok(),expected);
        }
        let mut cfg = config(); cfg.allowed_env.push("LD_PRELOAD".into());
        assert!(validate_configuration(&cfg,"alice","node","instance","generation",&runtime,(1001,1002)).is_err());
        for (owner,node,instance,generation) in [("bob","node","i","g"),("alice","other","i","g"),("alice","node","","g"),("alice","node","i","")] {
            assert!(validate_configuration(&config(),owner,node,instance,generation,&runtime,(1001,1002)).is_err());
        }
    }

    #[test]
    fn native_policy_pure_execution_plan_has_exact_limits_and_no_inherited_environment() {
        let mut cfg = config();cfg.max_stdin_bytes=4;
        for (stdin, timeout, output, expected) in [("тест",Some(1),Some(1),false),
            ("т",Some(3_600_000),Some(65_536),true),("abcd",None,None,true),
            ("abcde",None,None,false),("",Some(3_600_001),None,false),("",None,Some(65_537),false)] {
            let options: ExecOptions=serde_json::from_value(json!({"argv":["printf","literal; $HOME"],"stdin":stdin,"timeoutMs":timeout,"maxOutputBytes":output,"env":{"VISIBLE":"yes"}})).unwrap();
            let plan = plan_execution(&cfg,&options,Ok("/work/sub".into()),None,"generation");
            assert_eq!(plan.is_ok(), expected);
            if let Ok(plan)=plan {
                assert_eq!(plan.io.env,BTreeMap::from([("LANG".into(),"C.UTF-8".into()),("VISIBLE".into(),"yes".into())]));
                assert_eq!(plan.policy_generation,"generation");
                assert_eq!(plan.argv[1],"literal; $HOME");
                assert_eq!(plan.limits.per_scope,4);
            }
        }
        for value in [json!({"argv":[]}),json!({"argv":["true"],"env":{"UNGRANTED":"value"}}),json!({"argv":["bad\u{0000}"]})] {
            let options:ExecOptions=serde_json::from_value(value).unwrap();
            assert!(plan_execution(&cfg,&options,Ok("/work".into()),None,"g").is_err());
        }
        let options:ExecOptions=serde_json::from_value(json!({"argv":["true"]})).unwrap();
        assert_eq!(plan_execution(&cfg,&options,Ok("/foreign".into()),None,"g").err().unwrap().code,"exec_invalid_cwd");
    }

    #[test]
    fn native_policy_pure_path_plan_rejects_private_or_overlapping_mounts() {
        for (root,default,private,allowed) in [("/work","/work/sub","/private",true),
            ("/work","/elsewhere","/private",false),("/work","/work","/work/private",false),
            ("/tools","/tools","/private",false)] {
            let mut cfg=config();cfg.allowed_cwds=vec![root.into()];cfg.default_cwd=default.into();
            assert_eq!(validate_path_plan(&cfg,&[private.into()],Path::new("/tools/worker"),None,&[],&[]).is_ok(),allowed);
        }
        let mut cfg=config();cfg.isolation=NativeIsolation::Bubblewrap {executable:"/tools/bwrap".into(),read_only:vec![],network:false};
        assert!(validate_path_plan(&cfg,&["/usr/private".into()],Path::new("/tools/worker"),None,&[],&["/usr".into()]).is_err());
        assert!(validate_path_plan(&cfg,&["/private".into()],Path::new("/tools/worker"),None,&["/work".into()],&[]).is_err());
    }

    #[test]
    fn native_policy_pure_directory_and_environment_observations() {
        for (requested,resolved,is_dir,allowed) in [("/work","/work",true,true),
            ("work","/work",true,false),("/work/../private","/private",true,false),("/work/file","/work/file",false,false)] {
            assert_eq!(directory_from_observation(Path::new(requested),Some((resolved.into(),is_dir))).is_ok(),allowed);
        }
        assert!(directory_from_observation(Path::new("/work"),None).is_err());
        for (path,resolved,allowed) in [("/work","/work",true),("/alias","/work",false),("/","/",false),("/proc/1","/proc/1",false)] {
            assert_eq!(validate_configured_root(Path::new(path),Path::new(resolved)).is_ok(),allowed);
        }
        for (name,allowed) in [("VISIBLE",true),("A_1",true),("LD_PRELOAD",false),("HERDER_TOKEN",false),("BASH_ENV",false),("A=B",false),("1VAR",false)] {
            assert_eq!(valid_env_name(name),allowed);
        }
    }
}
