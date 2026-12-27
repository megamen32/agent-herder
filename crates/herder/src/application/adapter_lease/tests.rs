use super::*;
use Backend::*;
use Step::*;

#[test]
fn only_another_http_launcher_can_replace_an_exact_start() {
    let old = Journal {
        resource: "p".into(), generation: 7, revision: 8, owner: Rust,
        phase: Phase::Starting, cursor: 0, delivered: BTreeMap::new(),
        aliases: BTreeMap::new(), sessions: BTreeMap::new(), receipts: BTreeMap::new(),
        pending: None, http_start: Some((7, "previous".into())),
    };
    let next = http::replacement(&old, &old, "new").unwrap();
    assert_eq!(next.generation, 8);
    assert_eq!(next.http_start, Some((8, "new".into())));
    assert!(http::replacement(&old, &old, "previous").is_err());
    assert!(http::replacement(&next, &old, "third").is_err());
    assert!(matches!(claim::plan(&old, claim::Lock::Acquired), claim::Plan::Refuse(_)));
    let mut legacy = serde_json::to_value(&old).unwrap();
    legacy.as_object_mut().unwrap().remove("http_start");
    let native: Journal = serde_json::from_value(legacy).unwrap();
    assert!(!native.http_starting());
    assert!(matches!(claim::plan(&native, claim::Lock::Acquired), claim::Plan::Moves(_)));
    for invalid in [
        Journal { http_start: None, ..old.clone() },
        Journal { generation: 8, ..old.clone() },
        Journal { owner: Ts, ..old.clone() },
        Journal { pending: Some("send".into()), ..old.clone() },
        Journal { phase: Phase::Active, ..old.clone() },
    ] {
        assert!(!invalid.http_starting());
        assert!(http::replacement(&invalid, &invalid, "new").is_err());
    }
}

#[test]
fn http_recovery_requires_the_same_directory_and_free_writer_lock() {
    use crate::cli::launcher::claim_panel;
    let private = || {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        fs::set_permissions(d.path(), fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(d.path().join("unfinished-sessions.json"), r#"{"version":1,"sessions":[]}"#).unwrap();
        d
    };
    let dir = private();
    let other = private();
    let store = Store::new(dir.path(), "host", "panel").unwrap();
    let stopped = store.lifecycle(&store.load().unwrap(), || Ok(FreshReader)).unwrap();
    let first = claim_panel(dir.path(), Some("rust")).unwrap();
    let (start, guard) = store.start_http(&stopped, &first).unwrap();
    assert!(claim_panel(dir.path(), Some("rust")).is_err());
    drop(first);
    let second = claim_panel(dir.path(), Some("rust")).unwrap();
    assert!(store.start_http(&start, &second).is_err());
    drop(guard);
    let wrong = claim_panel(other.path(), Some("rust")).unwrap();
    assert!(store.start_http(&start, &wrong).is_err());
    assert_eq!(store.load().unwrap(), start);
    let mut pending = start.clone();
    pending.pending = Some("send".into());
    store.save(&pending).unwrap();
    assert!(store.start_http(&start, &second).is_err());
    assert_eq!(store.load().unwrap(), pending);
}

#[test]
fn panel_claim_waits_for_a_briefly_inherited_directory_lock() {
    use crate::cli::launcher::claim_panel;
    use std::{os::unix::fs::PermissionsExt, sync::mpsc, thread, time::Duration};

    let dir = tempfile::tempdir().unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(dir.path().join("unfinished-sessions.json"), r#"{"version":1,"sessions":[]}"#).unwrap();
    let owner = fs::File::open(dir.path()).unwrap();
    owner.try_lock().unwrap();
    // Model the transient inherited file description without forking or touching a live directory.
    let inherited = owner.try_clone().unwrap();
    drop(owner);
    let path = dir.path().to_owned();
    let (started, ready) = mpsc::channel();
    let (finished, result) = mpsc::channel();
    let contender = thread::spawn(move || {
        started.send(()).unwrap();
        finished.send(claim_panel(&path, Some("rust")).map(|_| ()).map_err(|error| error.to_string())).unwrap();
    });
    ready.recv_timeout(Duration::from_secs(2)).unwrap();
    let early = result.recv_timeout(Duration::from_millis(150));
    drop(inherited);
    let outcome = match early {
        Ok(outcome) => outcome,
        Err(mpsc::RecvTimeoutError::Timeout) => result.recv_timeout(Duration::from_secs(2)).unwrap(),
        Err(error) => panic!("claim did not report: {error}"),
    };
    contender.join().unwrap();
    assert!(outcome.is_ok(), "briefly inherited directory lock: {outcome:?}");
}

#[test]
fn panel_publication_observes_the_saved_claim_and_failed_save_publishes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(dir.path(), "host", "panel").unwrap();
    let mut starting = store.load().unwrap();
    starting.owner = Rust;
    starting.phase = Phase::Starting;
    store.save(&starting).unwrap();
    let path = dir.path().join(store.journal_name());
    let mut called = false;
    let failed = store.bind_panel_with(&starting, |_| Err(io::Error::other("save failed")), || {
        called = true;
        Ok(())
    });
    assert!(failed.is_err() && !called);
    let partial = store.bind_panel_with(&starting, |next| {
        store.save(next)?;
        Err(io::Error::other("directory sync failed after rename"))
    }, || {
        called = true;
        Ok(())
    });
    assert!(partial.is_err() && !called);
    assert_eq!(store.load().unwrap(), starting);
    assert!(store.bind_panel(&starting, || Err(io::Error::other("driver stopped"))).is_err());
    assert_eq!(store.load().unwrap(), starting);
    store.bind_panel(&starting, || {
        let saved: Journal = serde_json::from_reader(fs::File::open(&path)?)?;
        assert_eq!(saved.phase, Phase::PanelActive);
        Ok(())
    }).unwrap();
}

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
        lease
            .start(&stopped, Rust, |_| {
                use io::{Read, Write};
                io::stdout().write_all(b"locked\n")?;
                io::stdout().flush()?;
                io::stdin().read_exact(&mut [0])?;
                process::exit(42)
            })
            .unwrap();
        unreachable!();
    }
    let dir = tempfile::tempdir().unwrap();
    let lease = Store::new(dir.path(), "host", "account").unwrap();
    let initial = lease.load().unwrap();
    let stopping = lease.lifecycle(&initial, || Ok(QUIET)).unwrap();
    let stopped = lease.lifecycle(&stopping, || Ok(EXIT)).unwrap();
    fs::write(dir.path().join("snapshot"), serde_json::to_vec(&stopped).unwrap()).unwrap();
    let race = || {
        Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                concat!(module_path!(), "::crash_does_not_authorize_another_start")
                    .strip_prefix("herder::")
                    .unwrap(),
            ])
            .env(CHILD, dir.path())
            .arg("--nocapture")
            .stdin(process::Stdio::piped())
            .stdout(process::Stdio::piped())
            .spawn()
            .unwrap()
    };
    use io::{BufRead, Write};
    let mut child = race();
    let out = io::BufReader::new(child.stdout.take().unwrap());
    assert!(out.lines().any(|line| line.unwrap().ends_with("locked")));
    assert_eq!(
        lease.start(&stopped, Rust, |_| panic!()).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    child.stdin.take().unwrap().write_all(b"!").unwrap();
    assert_eq!(child.wait().unwrap().code(), Some(42));
    let lease = Store::new(dir.path(), "host", "account").unwrap();
    let starting = lease.load().unwrap();
    assert!(lease.start(&starting, Ts, |_| panic!()).is_err());
    let recovering = lease.lifecycle(&starting, || Ok(Drain)).unwrap();
    let stopping = lease.lifecycle(&recovering, || Ok(QUIET)).unwrap();
    let stopped = lease.lifecycle(&stopping, || Ok(EXIT)).unwrap();
    let restarted = lease.start(&stopped, Rust, |_| Ok(())).unwrap();
    let active = lease.lifecycle(&restarted, || Ok(READY)).unwrap();
    assert!(
        lease
            .send(&active, "draft", "input", || Err(io::Error::other("lost")))
            .is_err()
    );
    let pending = lease.load().unwrap();
    assert!(lease.lifecycle(&pending, || panic!()).is_err());
    let settled = lease
        .reconcile(&pending, || {
            Ok(Reconciled {
                input: "input".into(),
                receipt: "seen".into(),
            })
        })
        .unwrap();
    let draining = lease.lifecycle(&settled, || Ok(Drain)).unwrap();
    let stopping = lease.lifecycle(&draining, || Ok(QUIET)).unwrap();
    let stopped = lease.lifecycle(&stopping, || Ok(EXIT)).unwrap();
    let rollback = lease.start(&stopped, Ts, |_| Ok(())).unwrap();
    let current = lease.lifecycle(&rollback, || Ok(READY)).unwrap();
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
        http_start: None,
        resource: "p".into(),
        generation: 7,
        revision: 0,
        owner: Ts,
        phase: Phase::Active,
        cursor: 9,
        delivered: BTreeMap::new(),
        pending: None,
        sessions: BTreeMap::new(),
        receipts: BTreeMap::new(),
        aliases: BTreeMap::new(),
    };
    assert!(decide(&j, &j, Event).is_ok());
    let mut reader = j.clone();
    reader.phase = Phase::Draining;
    assert!(decide(&reader, &reader, Observe(FreshReader)).is_err());
    reader.generation = 0;
    let stopped = decide(&reader, &reader, Observe(FreshReader)).unwrap();
    let first = decide(&stopped, &stopped, Start(Ts)).unwrap();
    let exact = || Observe(ExactRead { native: "s".into() });
    let reading = decide(&first, &first, exact()).unwrap();
    assert!(decide(&reading, &reading, Send("s".into(), "input".into())).is_err());
    assert!(decide(&reading, &reading, Start(Rust)).is_err());
    let exited = decide(&reading, &reading, Observe(ReaderExited)).unwrap();
    let second = decide(&exited, &exited, Start(Rust)).unwrap();
    assert!(decide(&first,&first,Observe(PanelBound)).is_err());
    let panel=decide(&second,&second,Observe(PanelBound)).unwrap();
    assert!(decide(&panel,&panel,Start(Ts)).is_err());
    assert!(decide(&panel,&second,Observe(PanelExited)).is_err());
    let released=decide(&panel,&panel,Observe(PanelExited)).unwrap();
    assert_eq!(decide(&released,&released,Start(Ts)).unwrap().generation,3);
    assert!(decide(&second, &first, exact()).is_err());
    let rejected = decide(&second, &second, Observe(RejectedReaderExited)).unwrap();
    let rollback = decide(&rejected, &rejected, Start(Ts)).unwrap();
    assert_eq!((rollback.generation, rollback.aliases.len()), (3, 1));
    let bind = |id: &str| {
        Observe(Bind {
            native: id.into(),
            aliases: vec!["cli".into(), "draft".into()],
        })
    };
    j = decide(&j, &j, bind("native")).unwrap();
    assert_eq!(session_owner(&j, "native", 7), Some(Ts));
    assert_eq!(session_owner(&j, "draft", 7), Some(Ts));
    assert_eq!(session_owner(&j, "other", 7), None);
    assert_eq!(session_owner(&j, "native", 6), None);
    let seen = decide(
        &j,
        &j,
        Observe(Delivered {
            native: "native".into(),
            message: "m".into(),
        }),
    )
    .unwrap();
    assert_eq!(seen.cursor, j.cursor + 1);
    assert!(
        decide(
            &seen,
            &seen,
            Observe(Delivered {
                native: "native".into(),
                message: "m".into()
            })
        )
        .is_err()
    );
    let draining = decide(&seen, &seen, Observe(Drain)).unwrap();
    assert_eq!(session_owner(&draining, "native", 7), None);
    assert!(decide(&j, &j, bind("other")).is_err());
    let pending = decide(&j, &j, Send("draft".into(), "id".into())).unwrap();
    assert_eq!(pending.sessions["id"], "native");
    assert_eq!(session_owner(&pending, "native", 7), None);
    assert!(decide(&pending, &pending, Lifecycle).is_err());
    assert!(decide(&pending, &pending, History).is_ok());
    assert!(decide(&j, &j, History).is_err());
    assert!(decide(&j, &j, Lifecycle).is_ok());
    let absent = decide(
        &pending,
        &pending,
        Observe(ConfirmedAbsent { input: "id".into() }),
    )
    .unwrap();
    assert!(absent.pending.is_none() && absent.sessions.is_empty());
    assert!(decide(&absent, &j, Event).is_err());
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

/// A process forked by another thread inherits the open lock descriptor until it execs,
/// so the lock can look held for a moment after its real holder is gone.
#[test]
fn a_fork_in_flight_does_not_make_the_lease_look_held() {
    use std::os::unix::process::CommandExt;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::{process::Command, sync::Arc, thread, time::Duration};
    let dir = tempfile::tempdir().unwrap();
    let lease = Store::new(dir.path(), "host", "account").unwrap();
    lease.load().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let forker = {
        let stop = stop.clone();
        thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                let mut cmd = Command::new("true");
                // Between fork and exec the child still holds every inherited descriptor.
                unsafe { cmd.pre_exec(|| Ok(thread::sleep(Duration::from_millis(40)))) };
                cmd.spawn().unwrap().wait().unwrap();
            }
        })
    };
    let failures = (0..4000).filter(|_| lease.load().is_err()).count();
    stop.store(true, Ordering::Relaxed);
    forker.join().unwrap();
    assert_eq!(failures, 0);
}

#[test]
fn writer_ready_opens_sends_only_for_the_starting_rust_writer() {
    let dir = tempfile::tempdir().unwrap();
    let lease = Store::new(dir.path(), "host", "zcode-official").unwrap();
    let fresh = lease.load().unwrap();
    let fresh = lease.lifecycle(&fresh, || Ok(FreshReader)).unwrap();
    let starting = lease.start(&fresh, Rust, |_| Ok(())).unwrap();
    assert!(lease.send(&starting, "s1", "i0", || Ok("r0".into())).is_err(), "Starting refuses sends");
    let active = lease.lifecycle(&starting, || Ok(WriterReady)).unwrap();
    assert_eq!(active.phase, Phase::Active);
    assert!(lease.lifecycle(&active, || Ok(WriterReady)).is_err(), "ready is reported once");
    let settled = lease.send(&active, "s1", "i1", || Ok("r1".into())).unwrap();
    assert_eq!(settled.receipts.get("i1").map(String::as_str), Some("r1"));

    let other = tempfile::tempdir().unwrap();
    let ts = Store::new(other.path(), "host", "zcode-official").unwrap();
    let fresh = ts.load().unwrap();
    let fresh = ts.lifecycle(&fresh, || Ok(FreshReader)).unwrap();
    let ts_starting = ts.start(&fresh, Ts, |_| Ok(())).unwrap();
    assert!(ts.lifecycle(&ts_starting, || Ok(WriterReady)).is_err());
}

#[test]
fn writer_exit_is_proven_only_for_a_rust_writer_that_is_not_pending() {
    let dir = tempfile::tempdir().unwrap();
    let lease = Store::new(dir.path(), "host", "zcode-official").unwrap();
    let fresh = lease.load().unwrap();
    let fresh = lease.lifecycle(&fresh, || Ok(FreshReader)).unwrap();
    let starting = lease.start(&fresh, Rust, |_| Ok(())).unwrap();
    let stopped = lease.lifecycle(&starting, || Ok(WriterExited)).unwrap();
    assert_eq!(stopped.phase, Phase::Stopped);
    assert!(lease.lifecycle(&stopped, || Ok(WriterExited)).is_err());
    let again = lease.start(&stopped, Rust, |_| Ok(())).unwrap();
    assert_eq!(again.generation, 2);
    let active = lease.lifecycle(&again, || Ok(READY)).unwrap();
    assert!(lease.send(&active, "s1", "i1", || Err(io::Error::other("unknown outcome"))).is_err());
    let pending = lease.load().unwrap();
    assert_eq!(pending.pending.as_deref(), Some("i1"));
    assert!(lease.lifecycle(&pending, || Ok(WriterExited)).is_err());

    let other = tempfile::tempdir().unwrap();
    let ts = Store::new(other.path(), "host", "zcode-official").unwrap();
    let fresh = ts.load().unwrap();
    let fresh = ts.lifecycle(&fresh, || Ok(FreshReader)).unwrap();
    let ts_starting = ts.start(&fresh, Ts, |_| Ok(())).unwrap();
    assert!(ts.lifecycle(&ts_starting, || Ok(WriterExited)).is_err());
}

#[test]
fn an_unknown_create_closes_its_own_key_and_never_a_send() {
    use Action::*;
    let mut j = Journal {
        http_start: None,
        resource: "p".into(),
        generation: 7,
        revision: 0,
        owner: Rust,
        phase: Phase::Active,
        cursor: 0,
        delivered: BTreeMap::new(),
        pending: None,
        sessions: BTreeMap::new(),
        receipts: BTreeMap::new(),
        aliases: BTreeMap::new(),
    };
    let idle = j.clone();
    j = decide(&j, &j, Send("draft".into(), "create:t1".into())).unwrap();
    let closed = decide(
        &j,
        &j,
        Observe(Closed { input: "create:t1".into(), receipt: "create-unknown".into() }),
    )
    .unwrap();
    assert!(closed.pending.is_none());
    assert_eq!(closed.sessions["create:t1"], "draft");
    assert_eq!(closed.receipts["create:t1"], "create-unknown");
    let send = decide(&idle, &idle, Send("native".into(), "send-1".into())).unwrap();
    assert!(
        decide(
            &send,
            &send,
            Observe(Closed { input: "send-1".into(), receipt: "x".into() })
        )
        .is_err(),
        "a pending send is never closed as unknown"
    );
    assert!(
        decide(&j, &j, Observe(Closed { input: "create:t1".into(), receipt: " ".into() })).is_err()
    );
}
