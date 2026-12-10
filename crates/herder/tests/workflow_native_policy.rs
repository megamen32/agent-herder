#![cfg(target_os = "linux")]

use herder::{
    application::process_bindings::ProcessRuntimeConfig,
    auth::identity::{Caller, ConnectionIdentity, PrincipalId, VerifiedPrincipal},
    workflows::{
        native_exec::ExecOptions,
        native_policy::{NativeExecConfig, NativeExecPolicy},
    },
};
use serde_json::json;
use std::{fs, path::PathBuf, sync::Arc};

fn identity(principal: &str) -> ConnectionIdentity {
    ConnectionIdentity::new(
        Caller::Principal(VerifiedPrincipal {
            id: PrincipalId(principal.into()),
        }),
        None,
    )
}

struct Fixture {
    dir: tempfile::TempDir,
    config: serde_json::Value,
    runtime: ProcessRuntimeConfig,
}
impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("work");
        fs::create_dir(&workspace).unwrap();
        let config = json!({
            "enabled": true, "uid": unsafe { libc::geteuid() }, "gid": unsafe { libc::getegid() },
            "allowed_cwds": [workspace], "default_cwd": workspace,
            "env": {"PATH":"/usr/bin:/bin", "LANG":"C.UTF-8"}, "allowed_env":["VISIBLE"],
            "isolation": {"kind":"trusted_user"}
        });
        let runtime = serde_json::from_value(json!({
            "version":1,"node_ref":"test-node","worker":"/usr/bin/true",
            "execution_root":dir.path().join("processes"), "administrators":["alice"],
            "resources":{"storage_id":"test","authority_node":"test-node","root":dir.path().join("resources"),"schema":"v1","route":{"type":"local"}}
        })).unwrap();
        Self {
            dir,
            config,
            runtime,
        }
    }
    fn policy(&self) -> Result<NativeExecPolicy, herder::workflows::native_exec::ExecError> {
        let cfg: NativeExecConfig = serde_json::from_value(self.config.clone()).unwrap();
        NativeExecPolicy::new(
            cfg,
            "alice",
            "test-node",
            "test-instance",
            "generation-1",
            &self.runtime,
            vec![self.dir.path().join("private")],
        )
    }
    fn options(&self, value: serde_json::Value) -> ExecOptions {
        serde_json::from_value(value).unwrap()
    }
}

#[test]
fn native_policy_requires_explicit_capability_and_exact_nonroot_owner() {
    let mut f = Fixture::new();
    f.config["enabled"] = json!(false);
    assert_eq!(f.policy().err().unwrap().code, "exec_not_authorized");
    f.config["enabled"] = json!(true);
    let policy = f.policy().unwrap();
    let options = f.options(json!({"argv":["/usr/bin/true"]}));
    assert_eq!(
        policy
            .authorize(&identity("mallory"), &options)
            .err()
            .unwrap()
            .code,
        "exec_not_authorized"
    );
    f.config["uid"] = json!(0);
    assert_eq!(f.policy().err().unwrap().code, "exec_not_authorized");
}

#[test]
fn native_policy_bounds_input_and_environment_without_inheriting_host() {
    let f = Fixture::new();
    let policy = f.policy().unwrap();
    let options = f.options(
        json!({"argv":["printf","literal; $(touch forbidden)"],"env":{"VISIBLE":"Русский"}}),
    );
    let validated = policy.authorize(&identity("alice"), &options).unwrap();
    assert_eq!(validated.argv, options.argv);
    assert_eq!(validated.timeout_ms, 120_000);
    assert_eq!(validated.io.max_output_bytes, 65_536);
    assert_eq!(validated.io.env.len(), 3);
    assert_eq!(validated.limits.per_scope, 4);
    assert_eq!(validated.limits.per_principal, 8);
    for bad in [
        json!({"argv":[]}),
        json!({"argv":["true"],"timeoutMs":3_600_001}),
        json!({"argv":["true"],"maxOutputBytes":65_537}),
        json!({"argv":["true"],"stdin":"x".repeat(1_048_577)}),
        json!({"argv":["true"],"env":{"LD_PRELOAD":"evil"}}),
    ] {
        assert_eq!(
            policy
                .authorize(&identity("alice"), &f.options(bad))
                .err()
                .unwrap()
                .code,
            "exec_invalid_arguments"
        );
    }
}

#[test]
fn native_policy_rejects_parent_escape_symlink_escape_and_private_mount_overlap() {
    let mut f = Fixture::new();
    let work = f.dir.path().join("work");
    std::os::unix::fs::symlink(f.dir.path(), work.join("escape")).unwrap();
    let policy = f.policy().unwrap();
    for cwd in [work.join(".."), work.join("escape"), PathBuf::from("/etc")] {
        let options = f.options(json!({"argv":["true"],"cwd":cwd}));
        assert_eq!(
            policy
                .authorize(&identity("alice"), &options)
                .err()
                .unwrap()
                .code,
            "exec_invalid_cwd"
        );
    }
    f.config["allowed_cwds"] = json!([f.dir.path()]);
    assert!(
        f.policy().is_err(),
        "a workspace must not expose the execution store or private owner state"
    );
}

#[test]
fn native_policy_rechecks_authority_and_binds_generation() {
    let f = Fixture::new();
    let policy = f.policy().unwrap();
    let original = policy.generation().to_owned();
    let revoked = policy.with_authority_check(Arc::new(|| false));
    let options = f.options(json!({"argv":["true"]}));
    assert_eq!(
        revoked
            .authorize(&identity("alice"), &options)
            .err()
            .unwrap()
            .code,
        "exec_not_authorized"
    );
    let mut changed = f.config.clone();
    changed["max_timeout_ms"] = json!(120_000);
    let cfg = serde_json::from_value(changed).unwrap();
    let changed = NativeExecPolicy::new(
        cfg,
        "alice",
        "test-node",
        "test-instance",
        "generation-1",
        &f.runtime,
        vec![],
    )
    .unwrap();
    assert_ne!(original, changed.generation());
}

#[test]
fn native_policy_requires_its_owning_node_and_explicit_runtime_grant() {
    let mut f = Fixture::new();
    f.runtime.node_ref = "elsewhere".into();
    assert_eq!(f.policy().err().unwrap().code, "exec_not_authorized");
    f.runtime.node_ref = "test-node".into();
    f.runtime.administrators.clear();
    assert_eq!(f.policy().err().unwrap().code, "exec_not_authorized");
}

#[test]
fn native_policy_rejects_private_store_hidden_behind_a_symlinked_ancestor() {
    let mut f = Fixture::new();
    let alias = f.dir.path().join("private-alias");
    std::os::unix::fs::symlink(f.dir.path().join("work"), &alias).unwrap();
    f.runtime.execution_root = alias.join("executions");
    assert!(
        f.policy().is_err(),
        "canonical workspace must not expose a symlink-routed execution store"
    );
}

#[test]
fn native_policy_rejects_duplicate_and_nested_writable_roots() {
    let mut f = Fixture::new();
    let work = f.dir.path().join("work");
    let nested = work.join("nested");
    fs::create_dir(&nested).unwrap();
    for roots in [json!([work, nested]), json!([work, work])] {
        f.config["allowed_cwds"] = roots;
        assert_eq!(
            f.policy().err().map(|error| error.code),
            Some("exec_invalid_cwd".into()),
            "a writable mount must not contain or duplicate another writable mount"
        );
    }
}

#[test]
fn native_policy_rejects_host_virtual_filesystems_in_workspace_and_sandbox_mounts() {
    let mut f = Fixture::new();
    let baseline = f.config.clone();
    for root in ["/proc", "/sys", "/dev"] {
        f.config = baseline.clone();
        f.config["allowed_cwds"] = json!([root]);
        f.config["default_cwd"] = json!(root);
        assert_eq!(
            f.policy().err().map(|error| error.code),
            Some("exec_invalid_cwd".into()),
            "workspace mounts must not expose host virtual filesystems"
        );
        f.config = baseline.clone();
        f.config["isolation"] = json!({
            "kind":"bubblewrap", "executable":"/usr/bin/true",
            "read_only":[root], "network":true
        });
        assert_eq!(
            f.policy().err().map(|error| error.code),
            Some("exec_invalid_cwd".into()),
            "host virtual mounts must be rejected before the sandbox probe"
        );
    }
}
