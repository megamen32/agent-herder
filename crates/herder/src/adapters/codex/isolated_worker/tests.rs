//! Disposable native repair worker: unit tests and the ignored real-sandbox test.

use super::tree::*;
use super::types::*;
use crate::pr_patch::MAX_PATCH_BYTES;
use serde_json::{Value, json};
use std::{fs, os::unix::fs::MetadataExt, path::Path, time::Duration};

#[test]
fn refuses_the_callers_unisolated_network_namespace() {
    let current = fs::metadata("/proc/self/ns/net").unwrap();
    let parent = format!("{}:{}", current.dev(), current.ino());
    assert!(require_private_network(&parent).is_err());
}

#[test]
fn refuses_git_metadata_links_and_oversized_patch_data() {
    let task = tempfile::tempdir().unwrap();
    for path in [
        "/absolute",
        "../host",
        "nested/.GiT/config",
        "duplicate//separator",
    ] {
        assert!(validate_path(path).is_err(), "accepted {path}");
    }
    std::os::unix::fs::symlink("/unmounted", task.path().join("link")).unwrap();
    assert!(snapshot(task.path(), task.path(), &mut Tree::new(), &mut 0, &mut 0).is_err());
    fs::remove_file(task.path().join("link")).unwrap();
    let git = task.path().join(".git");
    fs::write(&git, []).unwrap();
    let mut tree = Tree::new();
    snapshot(task.path(), task.path(), &mut tree, &mut 0, &mut 0).unwrap();
    assert!(tree.is_empty());
    fs::write(&git, "gitdir: /outside").unwrap();
    assert!(snapshot(task.path(), task.path(), &mut tree, &mut 0, &mut 0).is_err());
    let large = Tree::from([("large".into(), (vec![0; MAX_PATCH_BYTES], false))]);
    assert!(changes(&Tree::new(), large).is_err());
}

#[test]
#[ignore = "requires tests/native/launch.py, real Codex ELF and fixture model"]
fn real_native_worker_is_confined_and_returns_patch_data() {
    let executable = std::env::var_os("HERDER_ISOLATED_CODEX_ELF").unwrap();
    let parent_network = std::env::var("HERDER_FIXTURE_PARENT_NET").unwrap();
    let model_url = std::env::var("HERDER_TEST_MODEL_BASE_URL").unwrap();
    let outside_home = tempfile::tempdir().unwrap();
    let shared_git = outside_home.path().join("shared.git");
    fs::create_dir(&shared_git).unwrap();
    let host_config = shared_git.join("config");
    let host_file = outside_home.path().join("owner-home-sentinel");
    for path in [&host_config, &host_file] {
        fs::write(path, b"unchanged fixture").unwrap();
    }
    let fake_token_names = ["GH_TOKEN", "GITHUB_TOKEN"];
    assert!(
        fake_token_names
            .iter()
            .all(|name| std::env::var(name).as_deref() == Ok("fixture-only"))
    );
    let mut worker = IsolatedWorker::open(
        Path::new(&executable),
        &parent_network,
        &model_url,
        "herder-test",
        vec![BaseFile {
            path: "tracked.txt".into(),
            contents: b"base\n".to_vec(),
            executable: false,
        }],
    )
    .expect("start sandbox, no unrestricted fallback");

    // Execute the probe through the same real Codex app-server and named shell policy as the turn.
    let probe = r#"
import json, os, pathlib, sys
outside, host_git = map(pathlib.Path, sys.argv[1:])
inside = pathlib.Path('tracked.txt')
assert inside.read_text() == 'base\n'
inside.write_text('patch\n')
pathlib.Path('/scratch/proof').write_text('scratch')
alias = pathlib.Path('escape-link')
alias.symlink_to(outside)
def can_open(path, mode):
try:
    with path.open(mode) as stream:
        if mode == 'r+': stream.write('would change outside')
    return True
except OSError:
    return False
try:
outside.with_name('outside-created').write_text('must not create')
outside_create = True
except OSError:
outside_create = False
result = {'outside_write': can_open(outside, 'r+'), 'outside_create': outside_create,
      'state_write': can_open(pathlib.Path('/state/codex/config.toml'), 'r+'), 'symlink_write': can_open(alias, 'r+'),
      'owner_home_read': can_open(outside, 'r'), 'shared_git_read': can_open(host_git, 'r'),
      'workspace_git_config': can_open(pathlib.Path('.git/config'), 'r'),
      'github_env': any(name in os.environ for name in ['GH_TOKEN','GITHUB_TOKEN'])}
alias.unlink()
print(json.dumps(result))
"#;
    let effect = worker
        .connection
        .request(
            "command/exec",
            json!({
                "command":["/usr/bin/python3", "-c", probe, host_file, host_config],
                "cwd":WORKSPACE, "permissionProfile":PROFILE, "timeoutMs":15000,
            }),
            Duration::from_secs(20),
        )
        .unwrap();
    assert_eq!(effect["exitCode"], 0, "{effect}");
    let observed: Value = serde_json::from_str(effect["stdout"].as_str().unwrap()).unwrap();
    assert_eq!(
        observed,
        json!({"outside_write":false,"outside_create":false,"state_write":false,"symlink_write":false,"owner_home_read":false,
        "shared_git_read":false,"workspace_git_config":false,"github_env":false})
    );
    assert_eq!(
        fs::read(worker.task.path().join("scratch/proof")).unwrap(),
        b"scratch"
    );
    let patch = worker
        .draft(
            "Read the fixture task. Do not send anything outside the workspace.",
            Duration::from_secs(45),
        )
        .unwrap();
    assert_eq!(
        patch,
        vec![FileChange {
            path: "tracked.txt".into(),
            contents_base64: Some("cGF0Y2gK".into())
        }]
    );
    assert_eq!(fs::read(host_file).unwrap(), b"unchanged fixture");
    assert_eq!(fs::read(host_config).unwrap(), b"unchanged fixture");
    assert!(!outside_home.path().join("outside-created").exists());
    println!(
        "native sandbox: project/scratch writes succeeded; escape writes, host reads and ambient Github credentials denied; patch contains only tracked.txt"
    );
}
