use super::*;
use std::{os::unix::fs::PermissionsExt, path::Path, process::Command, sync::mpsc};

fn stores(dir: &Path) -> [Store; 3] {
    ["first", "second", "third"].map(|id| Store::new(dir, "host", id).unwrap())
}

#[test]
fn finish_reports_only_unfinished_journals() {
    const CHILD: &str = "HERDER_TEST_FINISH_JOURNALS";
    if let Some(dir) = env::var_os(CHILD) {
        let (reached, waiting) = mpsc::sync_channel(0);
        let mut owner = Ownership {
            before_exit: Some(reached),
            bindings: stores(Path::new(&dir))
                .into_iter()
                .zip(["first", "second", "third"])
                .map(|(store, instance)| Binding {
                    journal: store.load().unwrap(),
                    store,
                    instance: instance.into(),
                    node: "host".into(),
                    kind: "codex".into(),
                    http_binding: false,
                    startup: None,
                    _http_writer: None,
                })
                .collect(),
            ..Ownership::default()
        };
        let names = owner.active_panels();
        owner.drain.track_panels(names.iter().map(String::as_str));
        let expire = owner.drain.test_expiry();
        std::thread::spawn(move || {
            if waiting.recv_timeout(Duration::from_secs(10)).is_err() {
                std::process::exit(99);
            }
            expire();
        });
        owner.finish().unwrap();
        panic!("finish passed the second journal");
    }

    let dir = tempfile::tempdir().unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let journals = stores(dir.path());
    for store in &journals {
        let fresh = store.load().unwrap();
        let stopped = store.lifecycle(&fresh, || Ok(Step::FreshReader)).unwrap();
        let starting = store.start(&stopped, Backend::Rust, |_| Ok(())).unwrap();
        let active = store.bind_panel(&starting, || Ok(())).unwrap();
        assert_eq!(active.phase, Phase::PanelActive);
    }
    let output = Command::new(env::current_exe().unwrap())
        .args(["finish_reports_only_unfinished_journals", "--nocapture"])
        .env(CHILD, dir.path())
        .output()
        .unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(124), "{stderr}");
    let remaining = [journals[1].journal_name(), journals[2].journal_name()];
    assert_eq!(stderr, format!("herder-http: shutdown deadline expired; PanelActive={remaining:?}\n"));
    assert_eq!(
        journals.map(|store| store.load().unwrap().phase),
        [Phase::Stopped, Phase::PanelActive, Phase::PanelActive]
    );
}
