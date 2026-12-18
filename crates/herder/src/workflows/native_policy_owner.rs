//! The ordinary owner process uses Linux credentials, not an exec grant.
use super::*;

impl NativeExecPolicy {
    pub fn service_account(
        cwd: &Path,
        principal: &str,
        node: &str,
        instance: &str,
        owner_generation: &str,
        store: &Path,
    ) -> Result<Self, ExecError> {
        owner_policy(
            canonical(cwd)?,
            principal,
            node,
            instance,
            owner_generation,
            store,
            (unsafe { libc::geteuid() }, unsafe { libc::getegid() }),
        )
    }
}

fn owner_policy(
    cwd: PathBuf,
    principal: &str,
    node: &str,
    instance: &str,
    owner_generation: &str,
    store: &Path,
    user: (u32, u32),
) -> Result<NativeExecPolicy, ExecError> {
    if !cfg!(target_os = "linux")
        || user.0 == 0
        || user.1 == 0
        || [principal, node, instance, owner_generation]
            .into_iter()
            .any(str::is_empty)
    {
        return Err(denied());
    }
    // Existing executor limits, canonical cwd and private IO still apply.
    // The kernel determines what the trusted account can access.
    let config = NativeExecConfig {
        enabled: true,
        uid: user.0,
        gid: user.1,
        allowed_cwds: vec!["/".into()],
        default_cwd: cwd,
        env: BTreeMap::from([
            ("PATH".into(), "/usr/local/bin:/usr/bin:/bin".into()),
            ("LANG".into(), "C.UTF-8".into()),
        ]),
        allowed_env: Vec::new(),
        isolation: NativeIsolation::TrustedUser,
        default_timeout_ms: timeout_default(),
        max_timeout_ms: timeout_max(),
        max_output_bytes: output_max(),
        max_stdin_bytes: stdin_max(),
        max_workflow_processes: workflow_max(),
        max_owner_processes: owner_max(),
        max_total_processes: total_max(),
    };
    let bytes = serde_json::to_vec(&(
        "service-account-v1",
        principal,
        node,
        instance,
        owner_generation,
        store,
        &config,
    ))
    .map_err(|_| invalid())?;
    let generation = Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    Ok(NativeExecPolicy {
        config,
        principal: principal.into(),
        generation,
        isolation: None,
        authority_check: None,
    })
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn owner_defaults_to_service_credentials_without_exec_grant() {
        let policy = owner_policy(
            "/home/owner".into(),
            "owner",
            "node",
            "instance",
            "g",
            Path::new("/private/native-exec"),
            (1001, 2001),
        )
        .unwrap();
        let options: ExecOptions =
            serde_json::from_value(json!({"argv":["/bin/bash","-c","id"]})).unwrap();
        let planned = plan_execution(
            &policy.config,
            &options,
            Ok("/var/tmp".into()),
            policy.isolation.as_ref(),
            policy.generation(),
        )
        .unwrap();
        assert_eq!(
            (planned.io.expected_uid, planned.io.expected_gid),
            (1001, 2001)
        );
        assert_eq!(planned.cwd, Path::new("/var/tmp"));
        assert!(planned.io.isolation.is_none());
        for (caller, user, live, allowed) in [
            (Some("owner"), (1001, 2001), true, true),
            (Some("other"), (1001, 2001), true, false),
            (None, (1001, 2001), true, false),
            (Some("owner"), (1001, 2001), false, false),
            (Some("owner"), (1002, 2001), true, false),
        ] {
            assert_eq!(
                authorize_observed_identity(&policy.config, policy.principal(), caller, user, live)
                    .is_ok(),
                allowed
            );
        }
        assert!(
            owner_policy(
                "/".into(),
                "owner",
                "node",
                "instance",
                "g",
                Path::new("/private/native-exec"),
                (0, 0)
            )
            .is_err()
        );
    }
}
