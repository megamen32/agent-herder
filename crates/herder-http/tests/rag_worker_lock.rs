//! The ordinary production executable refuses the native owner claim, but
//! still starts the real semantic worker and acquires its OS lock. These
//! smoke checks do not wait ten minutes: the binary test harness exercises
//! the same startup path, indexing and takeover with Tokio's virtual clock.
#![cfg(target_os = "linux")]
#[path = "support/rag_worker_fixture.rs"]
mod fixture;
use fixture::*;
use std::{
    path::Path,
    process::Command,
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

fn start(shared: &Shared, home: &Path, services: &Services) -> Herder {
    let mut command = Command::new(env!("CARGO_BIN_EXE_herder-http"));
    command
        .args(["--listen", "127.0.0.1:0", "--trusted-owner-profile"])
        .arg(home.join("owner.json"));
    Herder::start(command, shared, home, services, false)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn real_daemon_refused_claim_observes_quiet_with_its_own_lock() {
    let shared = Shared::new();
    let home = owner_home(
        &shared,
        "alpha",
        "Synthetic alpha message for the worker lock test.",
    );
    let fakes = services();
    assert!(!shared.lock().exists());
    let herder = start(&shared, &home, &fakes);
    herder.assert_claim_refused();
    herder
        .assert_waiting_for_quiet(&fakes, Duration::from_secs(30))
        .await;
    assert!(
        shared.lock().exists(),
        "the real daemon holds its own worker lock"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn real_daemons_cross_process_lock_and_takeover_before_indexing() {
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
    let alpha = start(&shared, &alpha_home, &alpha_fakes);
    alpha.assert_claim_refused();
    alpha
        .assert_waiting_for_quiet(&alpha_fakes, Duration::from_secs(30))
        .await;
    let beta = start(&shared, &beta_home, &beta_fakes);
    beta.assert_claim_refused();
    let deadline = Instant::now() + Duration::from_secs(30);
    while beta.status().await != "elsewhere" {
        assert!(
            Instant::now() < deadline,
            "beta never reported the real lock holder"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(beta_fakes.requests.load(Ordering::SeqCst), 0);
    drop(alpha);
    beta.assert_waiting_for_quiet(&beta_fakes, Duration::from_secs(90))
        .await;
    assert_ne!(beta.status().await, "elsewhere");
}
