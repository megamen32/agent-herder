use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::process::Command;

#[test]
#[ignore = "requires a built herder and a private copy of a TS fixture"]
fn isolated_restart() {
    restart(false);
}

#[test]
#[ignore = "requires built herder and synthetic registry"]
fn production_restart() {
    restart(true);
}

fn restart(production: bool) {
    use std::os::unix::fs::PermissionsExt;
    let seed = std::path::PathBuf::from(std::env::var("LAUNCHER_FIXTURE").unwrap());
    let scratch = tempfile::tempdir().unwrap();
    let dir = scratch.path().to_str().unwrap();
    let registry = scratch.path().join("unfinished.json");
    std::fs::copy(seed.join("unfinished.json"), &registry).unwrap();
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    if !production {
        std::fs::write(scratch.path().join(".isolated-launcher"), []).unwrap();
    }
    let provider = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = provider.local_addr().unwrap().port().to_string();
    println!("test provider: {port}");
    let command = |action: &str, rust: bool| {
        let mut cmd = Command::new(std::env::var("LAUNCHER_BIN").unwrap());
        cmd.env_clear()
            .env("HOME", dir)
            .args(["launcher", action, dir]);
        if production && (rust || action == "rollback") {
            cmd.env("AGENT_HERDER_PRODUCTION_OWNER", "rust");
        }
        if rust {
            cmd.env("AGENT_HERDER_LAUNCHER_OWNER", "rust");
        }
        if action == "run" {
            cmd.arg(&port);
        }
        cmd
    };
    assert!(!command("run", false).status().unwrap().success());
    assert!(command("shadow", true).status().unwrap().success());
    let mut child = command("run", true).spawn().unwrap();
    let (mut socket, _) = provider.accept().unwrap();
    let mut line = String::new();
    BufReader::new(&socket).read_line(&mut line).unwrap();
    println!("provider: {line}");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&line).unwrap()["sessionId"],
        "recover"
    );
    assert!(!command("run", true).status().unwrap().success());
    let confirmed = std::env::var_os("DROP_RECEIPT").is_none();
    if confirmed {
        writeln!(socket, "accepted").unwrap();
    }
    drop(socket);
    assert_eq!(child.wait().unwrap().success(), confirmed);
    if confirmed {
        let file: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&registry).unwrap()).unwrap();
        let r = &file["sessions"][0];
        assert_eq!(r["state"], "active");
        assert_eq!(r["attempts"], 0);
        assert_eq!(r["admissionPhase"], "accepted_pending");
    }
    assert_eq!(command("run", true).status().unwrap().success(), confirmed);
    if production {
        assert!(
            scratch
                .path()
                .join("unfinished.json.lock.lock/rust-owner")
                .exists()
        );
    }
    assert_eq!(
        command("rollback", false).status().unwrap().success(),
        confirmed
    );
    if production {
        assert_eq!(
            scratch.path().join("unfinished.json.lock.lock").exists(),
            !confirmed
        );
    }
    provider.set_nonblocking(true).unwrap();
    assert_eq!(
        provider.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}
