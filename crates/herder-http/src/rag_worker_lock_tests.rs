//! The real daemon startup in two separate test-harness processes. Only this
//! ignored child entry point can pause its Tokio clock; the production binary
//! has no clock option, and the worker's ten-minute decision is unchanged.
#[path = "../tests/support/rag_worker_fixture.rs"]
mod fixture;
use fixture::*;
use std::{
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{atomic::Ordering, Arc, Mutex},
    time::{Duration, Instant},
};

fn start(shared: &Shared, home: &Path, services: &Services) -> Herder {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--ignored",
            "--exact",
            "production::rag_worker_lock::fixture_child",
            "--nocapture",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null());
    Herder::start(command, shared, home, services, true)
}

#[test]
#[ignore = "self-spawned child of the RAG worker process tests"]
fn fixture_child() {
    let home = PathBuf::from(std::env::var_os("HOME").unwrap());
    assert!(home
        .parent()
        .and_then(Path::file_name)
        .and_then(|n| n.to_str())
        .is_some_and(|name| name.starts_with("rag-lock-")));
    let mut first = String::new();
    std::io::stdin().read_line(&mut first).unwrap();
    assert_eq!(first.trim_end(), "rag-fixture-clock-v1");
    let args = vec![
        "herder-http".into(),
        "--listen".into(),
        "127.0.0.1:0".into(),
        "--trusted-owner-profile".into(),
        home.join("owner.json").to_str().unwrap().into(),
    ];
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<u64>();
    std::thread::spawn(move || {
        for line in BufReader::new(std::io::stdin())
            .lines()
            .map_while(Result::ok)
        {
            let step = line.parse::<u64>().unwrap();
            if tx.send(step).is_err() {
                break;
            }
        }
    });
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .unwrap();
    let mut ownership = super::Ownership::default();
    let result = runtime.block_on(async {
        let driver = tokio::spawn(async move {
            loop {
                match rx.try_recv() {
                    Ok(step) => tokio::time::advance(Duration::from_secs(step)).await,
                    Err(tokio::sync::mpsc::error::TryRecvError::Empty) => {
                        // A runnable task prevents Tokio auto-advancing to a
                        // future deadline while real loopback I/O is pending.
                        std::thread::sleep(Duration::from_millis(1));
                        tokio::task::yield_now().await;
                    }
                    Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => return,
                }
            }
        });
        let result = crate::run(&mut ownership, args).await;
        driver.abort();
        result
    });
    drop(runtime);
    ownership.finish().unwrap();
    result.unwrap();
}

fn advance(herder: &mut Herder, seconds: u64) {
    let stdin = herder.child.stdin.as_mut().expect("fixture clock stdin");
    writeln!(stdin, "{seconds}").unwrap();
    stdin.flush().unwrap();
}

async fn wait_for(
    what: &str,
    limit: Duration,
    log: &Arc<Mutex<Vec<String>>>,
    ready: impl Fn() -> bool,
) {
    let deadline = Instant::now() + limit;
    while !ready() {
        assert!(
            Instant::now() < deadline,
            "{what} timed out: {:?}",
            log.lock().unwrap()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn observe_quiet_then_index(herder: &mut Herder, fakes: &Services) {
    herder
        .assert_waiting_for_quiet(fakes, Duration::from_secs(30))
        .await;
    let requests = fakes.requests.load(Ordering::SeqCst);
    advance(herder, 599);
    wait_for(
        "sweep before quiet deadline",
        Duration::from_secs(15),
        &herder.log,
        || fakes.requests.load(Ordering::SeqCst) > requests,
    )
    .await;
    herder
        .assert_waiting_for_quiet(fakes, Duration::from_secs(10))
        .await;
    // Keep the child frozen before the boundary while the loopback requests
    // settle. The exact before/at boundary is also tested in quiet_window.rs.
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(fakes.model_requests.load(Ordering::SeqCst), 0);
    assert!(fakes.points.lock().unwrap().is_empty());
    advance(herder, 60);
    wait_for(
        "point after quiet deadline",
        Duration::from_secs(30),
        &herder.log,
        || !fakes.points.lock().unwrap().is_empty(),
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refused_production_claim_still_indexes_a_point() {
    let shared = Shared::new();
    let home = owner_home(
        &shared,
        "alpha",
        "Synthetic alpha message for the worker lock test.",
    );
    let fakes = services();
    assert!(!shared.lock().exists());
    let mut herder = start(&shared, &home, &fakes);
    herder.assert_claim_refused();
    observe_quiet_then_index(&mut herder, &fakes).await;
    assert!(
        shared.lock().exists(),
        "the worker holds its lock beside the activation file"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn second_process_sends_nothing_until_the_first_is_killed() {
    let shared = Shared::new();
    let alpha_home = owner_home(
        &shared,
        "alpha",
        "Synthetic alpha message for the worker lock test.",
    );
    let beta_home = owner_home(
        &shared,
        "beta",
        "Synthetic beta message for the worker lock test.",
    );
    let (alpha_fakes, beta_fakes) = (services(), services());
    let mut alpha = start(&shared, &alpha_home, &alpha_fakes);
    alpha.assert_claim_refused();
    observe_quiet_then_index(&mut alpha, &alpha_fakes).await;
    let mut beta = start(&shared, &beta_home, &beta_fakes);
    beta.assert_claim_refused();
    let deadline = Instant::now() + Duration::from_secs(30);
    while beta.status().await != "elsewhere" {
        assert!(
            Instant::now() < deadline,
            "beta never reported another indexing process: {:?}",
            beta.log.lock().unwrap()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // Beta tries again even when its own virtual quiet period could have
    // elapsed. Until alpha dies the kernel lock refuses every request.
    advance(&mut beta, 660);
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(
        beta_fakes.requests.load(Ordering::SeqCst),
        0,
        "a second worker sent requests"
    );
    assert_eq!(beta.status().await, "elsewhere");
    drop(alpha);
    advance(&mut beta, 60);
    observe_quiet_then_index(&mut beta, &beta_fakes).await;
    assert_ne!(beta.status().await, "elsewhere");
}
