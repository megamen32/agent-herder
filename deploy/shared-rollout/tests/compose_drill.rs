//! Run only on a disposable Linux Docker runner, with a lingering user manager.
use std::fs;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn checked(cmd: &mut Command) -> String {
    let output = cmd.output().expect("run fixture command");
    assert!(
        output.status.success(),
        "fixture command {cmd:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().into()
}

struct Fixture {
    root: PathBuf,
    project: String,
}

impl Fixture {
    fn compose(&self) -> Command {
        let mut command = Command::new("docker");
        command
            .args(["compose", "--project-name", &self.project, "-f"])
            .arg(self.root.join("compose.yml"));
        command
    }

    fn container(&self) -> String {
        checked(self.compose().args(["ps", "--quiet", "app"]))
    }

    fn port(&self) -> String {
        checked(self.compose().args(["port", "app", "8080"]))
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self
            .compose()
            .arg("down")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
#[ignore = "isolated Docker/systemd proof; run on the dedicated GitHub runner"]
fn broken_compose_release_survives_caller_exit_and_rolls_back() {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let fixture = Fixture {
        root: std::env::temp_dir().join(format!("shared-rollout-{}-{unique}", std::process::id())),
        project: format!("rollbackdrill{unique}"),
    };
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&fixture.root)
        .unwrap();
    fs::write(
        fixture.root.join("Dockerfile"),
        r#"FROM busybox:1.37
ARG RELEASE
RUN mkdir /www && echo "$RELEASE" > /www/index.html
CMD ["httpd","-f","-p","8080","-h","/www"]
"#,
    )
    .unwrap();
    let mut images = Vec::new();
    for release in ["good", "broken"] {
        let tag = format!("{}:{release}", fixture.project);
        checked(
            Command::new("docker")
                .args([
                    "build",
                    "--tag",
                    &tag,
                    "--build-arg",
                    &format!("RELEASE={release}"),
                ])
                .arg(&fixture.root),
        );
        images.push(checked(
            Command::new("docker").args(["image", "inspect", "--format", "{{.Id}}", &tag]),
        ));
    }
    fs::write(
        fixture.root.join("compose.yml"),
        format!(
            "name: {}\nservices:\n  app:\n    image: '{}'\n    ports: ['127.0.0.1::8080']\n",
            fixture.project, images[0],
        ),
    )
    .unwrap();
    checked(
        fixture
            .compose()
            .args(["up", "--detach", "--pull", "never"]),
    );
    let initial = fixture.container();
    let initial_response = checked(Command::new("curl").args([
        "--retry",
        "10",
        "--retry-all-errors",
        "--retry-delay",
        "1",
        "--max-time",
        "5",
        "--fail",
        "--silent",
        &format!("http://{}/", fixture.port()),
    ]));
    assert_eq!(initial_response, "good");
    println!("isolated Compose: initial outside HTTP response = good");

    for fifo in ["seen", "continue", "restored"] {
        checked(Command::new("mkfifo").arg(fixture.root.join(fifo)));
    }
    let probe = fixture.root.join("probe");
    fs::write(&probe, r#"#!/bin/sh
set -eu
port="$(docker compose -f "$1" port app 8080)"
reply="$(curl --retry 6 --retry-all-errors --retry-delay 1 --max-time 3 --fail --silent "http://$port/")"
case "$reply" in
    broken)
        printf 'broken\n' > "$2/seen"
        read -r ack < "$2/continue"
        exit 1
        ;;
    good)
        printf 'good\n' > "$2/restored"
        exit 0
        ;;
    *) exit 1;;
esac
"#).unwrap();
    fs::set_permissions(&probe, fs::Permissions::from_mode(0o700)).unwrap();

    let state = fixture.root.join("state");
    let mut caller = Command::new("setsid")
        .arg(env!("CARGO_BIN_EXE_shared-rollout"))
        .arg(&state)
        .args(["60", "compose"])
        .arg(fixture.root.join("compose.yml"))
        .args(["app", &images[1], "--"])
        .arg(&probe)
        .arg(fixture.root.join("compose.yml"))
        .arg(&fixture.root)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    assert_eq!(
        checked(
            Command::new("timeout")
                .args(["75s", "cat"])
                .arg(fixture.root.join("seen"))
        ),
        "broken"
    );

    // Both the deploy command and its systemd-run wait client are in this
    // session/process group; the transient watcher is not.
    checked(Command::new("kill").args(["-KILL", "--", &format!("-{}", caller.id())]));
    assert!(!caller.wait().unwrap().success());
    let bad_container = fixture.container();
    assert_ne!(bad_container, initial);
    assert_eq!(
        checked(
            Command::new("docker").args(["inspect", "--format", "{{.Image}}", &bad_container,])
        ),
        images[1]
    );
    println!("candidate digest ran and returned broken over HTTP; calling session killed");

    checked(
        Command::new("timeout")
            .args(["10s", "sh", "-c", "echo continue > \"$1\"", "sh"])
            .arg(fixture.root.join("continue")),
    );
    assert_eq!(
        checked(
            Command::new("timeout")
                .args(["75s", "cat"])
                .arg(fixture.root.join("restored"))
        ),
        "good"
    );
    let run = fs::read_dir(&state)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.is_dir())
        .expect("receipt directory");
    // Poll the durable completion predicate; the deadline only bounds failure.
    let deadline = Instant::now() + Duration::from_secs(15);
    while !run.join("result.json").is_file() {
        assert!(
            Instant::now() < deadline,
            "worker did not commit the receipt"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    let status = Command::new(env!("CARGO_BIN_EXE_shared-rollout"))
        .arg("status")
        .arg(&run)
        .output()
        .unwrap();
    assert_eq!(
        status.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&status.stderr)
    );
    let report = String::from_utf8(status.stdout).unwrap();
    assert!(
        report.contains("candidate: Failed") && report.contains("previous: Passed"),
        "{report}"
    );
    assert_ne!(fixture.container(), bad_container);
    assert_eq!(
        checked(Command::new("docker").args([
            "inspect",
            "--format",
            "{{.Image}}",
            &fixture.container(),
        ])),
        images[0]
    );
    println!("{report}old digest restored and independently observed over outside HTTP");
}
