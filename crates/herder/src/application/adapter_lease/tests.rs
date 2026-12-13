use super::*;
use Backend::*;
use Step::*;

const QUIET: Step = Drained {
    turn_idle: true,
    permissions_clear: true,
    queue_empty: true,
    cursor: 9,
};
const EXIT: Step = Stopped {
    unsubscribed: true,
    exited: true,
    children_gone: true,
    tab_released: true,
};
const READY: Step = Checked {
    capabilities: true,
    exact_read: true,
    subscriptions: 1,
};

#[test]
fn crash_does_not_authorize_another_start() {
    use std::process::{self, Command};
    const CHILD: &str = "HERDER_TEST_ADAPTER_RACE_DIR";
    if let Some(path) = std::env::var_os(CHILD) {
        let dir = Path::new(&path);
        let lease = Store::new(dir, "host", "account").unwrap();
        let stopped = serde_json::from_slice(&fs::read(dir.join("snapshot")).unwrap()).unwrap();
        // Die inside spawn, before returning a result or unlocking explicitly.
        assert!(lease.start(&stopped, Rust, |_| process::exit(42)).is_err());
        assert_eq!(lease.load().unwrap().phase, Phase::Starting);
        process::exit(43);
    }
    let dir = tempfile::tempdir().unwrap();
    let lease = Store::new(dir.path(), "host", "account").unwrap();
    let initial = lease.load().unwrap();
    let stopping = lease.lifecycle(&initial, || Ok(QUIET)).unwrap();
    let stopped = lease.lifecycle(&stopping, || Ok(EXIT)).unwrap();
    fs::write(
        dir.path().join("snapshot"),
        serde_json::to_vec(&stopped).unwrap(),
    )
    .unwrap();
    let race = || {
        Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                concat!(module_path!(), "::crash_does_not_authorize_another_start")
                    .strip_prefix("herder::")
                    .unwrap(),
            ])
            .env(CHILD, dir.path())
            .spawn()
            .unwrap()
    };
    let mut codes = [race(), race()].map(|mut child| child.wait().unwrap().code().unwrap());
    codes.sort();
    assert_eq!(codes, [42, 43]);
    let lease = Store::new(dir.path(), "host", "account").unwrap();
    let starting = lease.load().unwrap();
    assert!(lease.start(&starting, Ts, |_| panic!()).is_err());
    let recovering = lease.apply(&starting, Drain).unwrap();
    let stopping = lease.apply(&recovering, QUIET).unwrap();
    let stopped = lease.apply(&stopping, EXIT).unwrap();
    let restarted = lease.start(&stopped, Rust, |_| Ok(())).unwrap();
    let active = lease.lifecycle(&restarted, || Ok(READY)).unwrap();
    assert!(
        lease
            .send(&active, "draft", "input", || Err(io::Error::other("lost")))
            .is_err()
    );
    let pending = lease.load().unwrap();
    assert!(lease.apply(&pending, Drain).is_err());
    let settled = lease
        .apply(
            &pending,
            Reconciled {
                input: "input".into(),
                receipt: "seen".into(),
            },
        )
        .unwrap();
    let draining = lease.apply(&settled, Drain).unwrap();
    let stopping = lease.apply(&draining, QUIET).unwrap();
    let stopped = lease.apply(&stopping, EXIT).unwrap();
    let rollback = lease.start(&stopped, Ts, |_| Ok(())).unwrap();
    let current = lease.apply(&rollback, READY).unwrap();
    assert_eq!(current.generation, 3);
    assert_eq!(current.receipts["input"], "seen");
    assert!(lease.event(&active, || panic!()).is_err());
    assert!(lease.send(&current, "draft", "input", || panic!()).is_err());
}

#[test]
fn identities_are_unambiguous() {
    assert_ne!(key("a:b", "c").unwrap(), key("a", "b:c").unwrap());
    for (host, profile) in [("", "p"), ("h", " ")] {
        assert!(key(host, profile).is_err());
    }
}

#[test]
fn transition_guards_and_recovery() {
    use Action::*;
    let mut j = Journal {
        resource: "p".into(),
        generation: 7,
        owner: Ts,
        phase: Phase::Active,
        cursor: 9,
        pending: None,
        sessions: BTreeMap::new(),
        receipts: BTreeMap::new(),
        aliases: BTreeMap::new(),
    };
    assert!(decide(&j, &j, Event).is_ok());
    assert!(decide(&j, &j, Lifecycle).is_err());
    let bind = |id: &str| {
        Observe(Bind {
            native: id.into(),
            aliases: vec!["cli".into(), "draft".into()],
        })
    };
    j = decide(&j, &j, bind("native")).unwrap();
    assert!(decide(&j, &j, bind("other")).is_err());
    let pending = decide(&j, &j, Send("draft".into(), "id".into())).unwrap();
    assert_eq!(pending.sessions["id"], "native");
    for action in [
        Observe(Drain),
        Event,
        Observe(Reconciled {
            input: "wrong".into(),
            receipt: "ok".into(),
        }),
    ] {
        assert!(decide(&pending, &pending, action).is_err());
    }
    let stale = j.clone();
    j = decide(&j, &j, Observe(Drain)).unwrap();
    for (idle, clear, empty, cursor) in [
        (false, true, true, 9),
        (true, false, true, 9),
        (true, true, false, 9),
        (true, true, true, 8),
    ] {
        assert!(
            decide(
                &j,
                &j,
                Observe(Drained {
                    turn_idle: idle,
                    permissions_clear: clear,
                    queue_empty: empty,
                    cursor
                })
            )
            .is_err()
        );
    }
    j = decide(&j, &j, Observe(QUIET)).unwrap();
    for missing in 0..4 {
        assert!(
            decide(
                &j,
                &j,
                Observe(Stopped {
                    unsubscribed: missing != 0,
                    exited: missing != 1,
                    children_gone: missing != 2,
                    tab_released: missing != 3
                })
            )
            .is_err()
        );
    }
    assert!(decide(&j, &j, Start(Rust)).is_err());
    j = decide(&j, &j, Observe(EXIT)).unwrap();
    let overflow = Journal {
        generation: u64::MAX,
        ..j.clone()
    };
    assert!(decide(&overflow, &overflow, Start(Rust)).is_err());
    j = decide(&j, &j, Start(Rust)).unwrap();
    assert_eq!((j.owner, j.generation), (Rust, 8));
    assert!(decide(&j, &j, Start(Ts)).is_err());
    assert!(decide(&j, &j, Observe(Drain)).is_ok());
    for (capabilities, exact_read, subscriptions) in [
        (false, true, 1),
        (true, false, 1),
        (true, true, 0),
        (true, true, 2),
    ] {
        let failed = decide(
            &j,
            &j,
            Observe(Checked {
                capabilities,
                exact_read,
                subscriptions,
            }),
        )
        .unwrap();
        assert_eq!(failed.phase, Phase::Failed);
        assert!(decide(&failed, &failed, Start(Ts)).is_err());
        assert!(decide(&failed, &failed, Observe(Drain)).is_ok());
    }
    j = decide(&j, &j, Observe(READY)).unwrap();
    assert!(decide(&j, &stale, Event).is_err());
}
