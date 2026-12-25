//! GitHub refuses one account: that must look like a failure, not like "no leaks", and the other account is still checked.

use std::os::unix::fs::PermissionsExt;
use std::process::Command;

#[test]
fn a_refused_account_is_a_failure_and_does_not_stop_the_other_one() {
    let dir = std::env::temp_dir().join(format!("leakwatch-access-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let gh = dir.join("gh");
    std::fs::write(&gh, "#!/bin/sh\necho \"$GH_CONFIG_DIR\" >> \"$ASKED\"\ncase \"$GH_CONFIG_DIR\" in *bad) echo 'gh: Requires authentication (HTTP 401)' >&2; exit 1;; esac\n").unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let once = |accounts: &str| {
        Command::new(env!("CARGO_BIN_EXE_leakwatch"))
            .arg("once")
            .env("PATH", format!("{}:{}", dir.display(), std::env::var("PATH").unwrap()))
            .env("ASKED", dir.join("asked"))
            .env("LEAKWATCH_STATE", dir.join("state"))
            .env("LEAKWATCH_ACCOUNTS", accounts)
            .output()
            .unwrap()
    };
    let refused = once("/bad:/good");
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("401"));
    assert!(std::fs::read_to_string(dir.join("asked")).unwrap().contains("/good"));
    assert!(once("/good").status.success());
    std::fs::remove_dir_all(dir).unwrap();
}
