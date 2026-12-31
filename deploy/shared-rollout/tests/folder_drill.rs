//! Real StartLimit regression in a uniquely named runtime-linked user unit.
use std::fs;
use std::os::unix::fs::{symlink, DirBuilderExt, PermissionsExt};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

struct Fixture {
    root: PathBuf,
    unit: String,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        for action in ["stop", "reset-failed"] {
            let _ = Command::new("systemctl")
                .args(["--user", action, &self.unit])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        let _ = Command::new("systemctl")
            .args(["--user", "disable", "--runtime", &self.unit])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
#[ignore = "isolated systemd proof; run with a lingering user manager"]
fn folder_rollback_restores_service_after_start_limit() {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let fixture = Fixture {
        root: std::env::temp_dir().join(format!("shared-rollout-folder-{unique}")),
        unit: format!("shared-rollout-fixture-{unique}.service"),
    };
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&fixture.root)
        .unwrap();
    let previous = fixture.root.join("previous");
    let candidate = fixture.root.join("candidate");
    let current = fixture.root.join("current");
    let crashed = fixture.root.join("candidate-started");
    fs::create_dir(&previous).unwrap();
    fs::create_dir(&candidate).unwrap();
    symlink(&previous, &current).unwrap();
    for (release, script) in [
        (&previous, "#!/bin/sh\nexec sleep infinity\n"),
        (&candidate, "#!/bin/sh\n: > \"$1\"\nexit 1\n"),
    ] {
        let start = release.join("start");
        fs::write(&start, script).unwrap();
        fs::set_permissions(start, fs::Permissions::from_mode(0o700)).unwrap();
    }
    // A transient unit without references can be garbage-collected when
    // reset-failed makes it inactive. Link an actual unit file at runtime,
    // just as an installed folder-backed unit has a persistent definition.
    let definition = fixture.root.join(&fixture.unit);
    fs::write(
        &definition,
        format!(
            r#"[Unit]
StartLimitIntervalSec=5min
StartLimitBurst=2

[Service]
Type=exec
Restart=on-failure
RestartSec=100ms
ExecStart="{}" "{}"
"#,
            current.join("start").display(),
            crashed.display(),
        ),
    )
    .unwrap();
    let linked = Command::new("systemctl")
        .args(["--user", "link", "--runtime"])
        .arg(&definition)
        .output()
        .unwrap();
    assert!(
        linked.status.success(),
        "link fixture unit: {}",
        String::from_utf8_lossy(&linked.stderr)
    );
    let started = Command::new("systemctl")
        .args(["--user", "start", &fixture.unit])
        .output()
        .unwrap();
    assert!(
        started.status.success(),
        "start fixture unit: {}",
        String::from_utf8_lossy(&started.stderr)
    );

    let probe = fixture.root.join("probe");
    fs::write(
        &probe,
        r#"#!/bin/sh
set -eu
if [ "$(readlink "$1")" = "$2" ]; then
    systemctl --user is-active --quiet "$3"
    exit
fi
# If is-active caught the candidate before its crash, wait until the
# automatic restart actually hits the rate limit before rejecting it.
while [ "$(systemctl --user show --property=Result --value "$3")" != start-limit-hit ]; do
    sleep 0.1
done
exit 1
"#,
    )
    .unwrap();
    fs::set_permissions(&probe, fs::Permissions::from_mode(0o700)).unwrap();
    let rolled = Command::new(env!("CARGO_BIN_EXE_shared-rollout"))
        .arg(fixture.root.join("state"))
        .args(["3", "folder"])
        .arg(&current)
        .arg(&candidate)
        .args([&fixture.unit, "--"])
        .arg(&probe)
        .arg(&current)
        .arg(&previous)
        .arg(&fixture.unit)
        .output()
        .unwrap();

    let report = String::from_utf8_lossy(&rolled.stdout);
    assert!(crashed.exists(), "broken release never ran: {report}");
    assert_eq!(fs::read_link(&current).unwrap(), previous);
    assert_eq!(rolled.status.code(), Some(1), "{report}");
    assert!(report.contains("previous: Passed"), "{report}");
    println!(
        "broken folder executable ran; previous release link and active unit restored\n{report}"
    );
}
