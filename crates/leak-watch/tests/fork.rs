//! An update of a fork brings the parent project's test keys: a look-alike that the parent already has is not reported.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git").arg("-C").arg(dir).args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "init.defaultBranch=main"]).args(args).output().unwrap();
    assert!(out.status.success(), "{args:?} {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn a_fork_reports_only_look_alikes_that_its_parent_does_not_have() {
    let dir = std::env::temp_dir().join(format!("leakwatch-fork-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let work = dir.join("work");
    std::fs::create_dir_all(&work).unwrap();
    git(&work, &["init", "-q"]);
    let commit = |file: &str, body: String| {
        std::fs::write(work.join(file), body).unwrap();
        git(&work, &["add", "."]);
        git(&work, &["commit", "-qm", file]);
        git(&work, &["rev-parse", "HEAD"])
    };
    commit("start", "clean\n".into());
    // Built here so that no scanner reads this file as a leak.
    let token = |tail: &str| format!("{}_{tail}\n", "ghp");

    let gh = dir.join("gh");
    std::fs::write(&gh, "#!/bin/sh\ncase \"$*\" in\n*user/repos*) echo \"{\\\"name\\\":\\\"me/fork\\\",\\\"public\\\":true,\\\"pushed\\\":\\\"$(cat \"$DIR/pushed\")\\\",\\\"fork\\\":true}\";;\n*gists*) ;;\n*them/project/compare/$(cat \"$DIR/theirs\")...*) echo ahead;;\n*them/project/compare/*) echo 'gh: Not Found (HTTP 404)' >&2; exit 1;;\n*repos/me/fork*) echo them/project;;\nesac\n").unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let once = |pushed: &str| {
        std::fs::write(dir.join("pushed"), pushed).unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_leakwatch"))
            .arg("once")
            .env("PATH", format!("{}:{}", dir.display(), std::env::var("PATH").unwrap()))
            .env("DIR", &dir)
            .env("LEAKWATCH_STATE", dir.join("state"))
            .env("LEAKWATCH_ACCOUNTS", dir.join("account"))
            .env_remove("LEAKWATCH_NOTIFY")
            .env("GIT_CONFIG_COUNT", "2")
            .env("GIT_CONFIG_KEY_0", format!("url.file://{}.insteadOf", work.display()))
            .env("GIT_CONFIG_VALUE_0", "https://github.com/me/fork.git")
            .env("GIT_CONFIG_KEY_1", "uploadpack.allowFilter")
            .env("GIT_CONFIG_VALUE_1", "true")
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    std::fs::write(dir.join("theirs"), "none").unwrap();
    once("1");
    let theirs = commit("theirs.txt", token("aZ9kQ2mN7xB4vC1pL8rT5wY3eU6iO0sD2fGh"));
    std::fs::write(dir.join("theirs"), theirs).unwrap();
    commit("mine.txt", token("Qm4Tz8Rk1Wc6Vn3Hb9Jd5Xf2Ls7Pg0YaEuIo"));
    let said = once("2");
    assert!(said.contains("mine.txt") && !said.contains("theirs.txt"), "{said}");
    std::fs::remove_dir_all(dir).unwrap();
}
