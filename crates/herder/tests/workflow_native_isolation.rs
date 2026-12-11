#![cfg(target_os = "linux")]
use herder::process::isolation::{self, ProcessIsolation};
use std::{collections::BTreeMap, fs};
use std::os::unix::fs::PermissionsExt;

fn protected_tempdir() -> tempfile::TempDir {
    let root = tempfile::tempdir_in(std::env::var_os("HOME").expect("protected test home")).unwrap();
    // The test runner may use umask 0002, while trusted_executable must
    // reject a group-writable ancestor. Keep the fixture private explicitly.
    fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).unwrap();
    root
}

fn policy(workspace: &std::path::Path) -> ProcessIsolation {
    let bubblewrap = workspace.join("trusted-bwrap");
    fs::copy("/usr/bin/bwrap", &bubblewrap).unwrap();

    ProcessIsolation {
        bubblewrap,
        read_only: vec![],
        read_write: vec![workspace.into()],
        deny_network: false,
    }
}

#[test]
fn native_isolation_hides_unmounted_owner_state_and_keeps_literal_arguments() {
    let temp = protected_tempdir();
    let work = temp.path().join("work");
    fs::create_dir(&work).unwrap();
    fs::set_permissions(&work, fs::Permissions::from_mode(0o700)).unwrap();
    let secret = temp.path().join("other-owner-state");
    fs::write(&secret, "private-canary").unwrap();
    let isolation = policy(&work);
    isolation::available(&isolation).expect("test environment supplies filesystem namespaces");
    let env = BTreeMap::from([("VISIBLE".into(), "значение".into())]);
    let mut command = isolation::command(
        &["/bin/cat".into(), secret.to_string_lossy().into()],
        &work,
        &isolation,
        &env,
    )
    .unwrap();
    let output = command.output().unwrap();
    assert!(!output.status.success());
    assert!(!String::from_utf8_lossy(&output.stdout).contains("private-canary"));
    let literal = "spaces; $(touch forbidden) * русский";
    let output = isolation::command(
        &["/usr/bin/printf".into(), "%s".into(), literal.into()],
        &work,
        &isolation,
        &env,
    )
    .unwrap()
    .output()
    .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout, literal.as_bytes());
    assert!(!work.join("forbidden").exists());
}

#[test]
fn native_isolation_never_passes_guest_loader_env_to_bubblewrap() {
    let temp = protected_tempdir();
    let env = BTreeMap::from([("LD_PRELOAD".into(), "/untrusted.so".into())]);
    let command = isolation::command(
        &["/usr/bin/true".into()],
        temp.path(),
        &policy(temp.path()),
        &env,
    )
    .unwrap();
    assert!(
        !command
            .get_envs()
            .any(|(name, value)| name == "LD_PRELOAD" && value.is_some())
    );
    let args: Vec<_> = command
        .get_args()
        .map(|x| x.to_string_lossy().into_owned())
        .collect();
    assert!(!args.iter().any(|arg| arg.contains("/untrusted.so")),
        "private guest values must never enter the host launcher argv: {args:?}");
}

#[test]
fn review_native_isolation_probe_requires_fd_mount_capabilities() {
    use std::os::unix::fs::PermissionsExt;
    let temp = protected_tempdir();
    let mut isolation = policy(temp.path());
    let launcher = temp.path().join("legacy-bwrap");
    fs::write(&launcher, "#!/bin/sh\nfor arg do\n case \"$arg\" in --bind-fd|--ro-bind-fd) exit 64;; esac\ndone\nexec /usr/bin/bwrap \"$@\"\n").unwrap();
    fs::set_permissions(&launcher, fs::Permissions::from_mode(0o700)).unwrap();
    isolation.bubblewrap = launcher;
    assert!(isolation::available(&isolation).is_err(),
        "an otherwise functional sandbox without pinned mounts is unavailable");
}

#[test]
fn review_native_isolation_private_env_reaches_only_the_guest() {
    let temp = protected_tempdir();
    let env = BTreeMap::from([("PRIVATE_CANARY".into(), "synthetic-secret-значение".into())]);
    let mut command = isolation::command(&["/usr/bin/env".into()], temp.path(), &policy(temp.path()), &env).unwrap();
    assert!(!command.get_args().any(|arg| arg.to_string_lossy().contains("synthetic-secret")));
    assert!(!command.get_envs().any(|(_, value)| value.is_some()));
    let output = command.output().unwrap();
    assert!(output.status.success());
    let output = String::from_utf8(output.stdout).unwrap();
    let actual: BTreeMap<_, _> = output.lines().map(|line| line.split_once('=').unwrap()).collect();
    assert_eq!(actual, BTreeMap::from([
        ("PRIVATE_CANARY", "synthetic-secret-значение"),
        ("PWD", temp.path().to_str().unwrap()),
    ]));
}

#[test]
fn review_native_isolation_repeated_command_preserves_private_environment() {
    let temp = protected_tempdir();
    let env = BTreeMap::from([("PRIVATE_CANARY".into(), "still-visible".into())]);
    let mut command = isolation::command(&["/usr/bin/env".into()], temp.path(), &policy(temp.path()), &env).unwrap();
    for _ in 0..2 {
        let output = command.output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(stdout.lines().any(|line| line == "PRIVATE_CANARY=still-visible"),
            "every spawn needs an independent private argument stream");
    }
}

#[test]
fn native_isolation_missing_sandbox_is_an_error_without_a_host_fallback() {
    let temp = protected_tempdir();
    let mut isolation = policy(temp.path());
    isolation.bubblewrap = temp.path().join("does-not-exist");
    assert!(isolation::available(&isolation).is_err());
    assert!(
        isolation::command(
            &[
                "/usr/bin/touch".into(),
                temp.path().join("effect").to_string_lossy().into()
            ],
            temp.path(),
            &isolation,
            &BTreeMap::new()
        )
        .is_err()
    );
    assert!(!temp.path().join("effect").exists());
}

#[test]
fn native_isolation_rejects_a_replaceable_launcher_in_a_writable_parent() {
    use std::os::unix::fs::PermissionsExt;
    let temp = protected_tempdir();
    let shared = temp.path().join("shared");
    fs::create_dir(&shared).unwrap();
    let isolation = policy(&shared);
    fs::set_permissions(&shared, fs::Permissions::from_mode(0o777)).unwrap();
    assert!(isolation::available(&isolation).is_err());
}
