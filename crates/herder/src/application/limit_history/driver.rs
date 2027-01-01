//! Wake on Codex writes; keep independent clocks for other sources and the Codex backstop.
use super::{
    pass::{live_sources, selected_pass},
    sources::Sources,
    store,
};
use crate::adapters::codex::rollout_watch::{self, RolloutWatch};
use serde_json::Value;
use std::{collections::BTreeSet, path::PathBuf, time::Duration};
use tokio::time::{Instant, sleep, sleep_until};

const NORMAL: Duration = Duration::from_secs(120);
const START_AFTER: Duration = Duration::from_secs(90);
const DEBOUNCE: Duration = Duration::from_secs(1);

pub(super) struct Selection {
    pub(super) periodic: bool,
    pub(super) events: BTreeSet<PathBuf>,
    pub(super) paths: BTreeSet<PathBuf>,
}

fn select(events: BTreeSet<PathBuf>, backstop: BTreeSet<PathBuf>, periodic: bool) -> Selection {
    let paths = events.union(&backstop).cloned().collect();
    Selection {
        paths,
        events,
        periodic,
    }
}

pub fn spawn(state: PathBuf) {
    if let Some(dir) = store::path(&state).parent() {
        crate::adapters::claude::spawn_usage(dir.to_path_buf());
    }
    tokio::spawn(async move {
        sleep(START_AFTER).await;
        let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
            crate::qlog!("limit history: no HOME");
            return;
        };
        let watch_home = home.clone();
        let Ok(mut watch) =
            tokio::task::spawn_blocking(move || RolloutWatch::new(watch_home)).await
        else {
            crate::qlog!("limit history: unable to start Codex watcher");
            return;
        };
        let mut signal = watch.wake.clone();
        let mut next_normal = Instant::now();
        let mut next_reconcile = next_normal;
        let mut last_reconcile = None;
        let mut interval = Duration::from_secs(1800);
        let mut reconcile_retry = false;
        let mut event_files = 0;
        let mut only_files = 0;
        let mut retry = BTreeSet::new();
        loop {
            let from_event = tokio::select! {
                _ = sleep_until(next_normal.min(next_reconcile)) => false,
                _ = signal.notified() => true,
            };
            if from_event {
                sleep(DEBOUNCE).await;
            }
            let now = Instant::now();
            let normal = now >= next_normal;
            let reconcile = now >= next_reconcile;
            let plans = if normal {
                crate::adapters::quota_providers::read_plans(Duration::from_secs(20)).await
            } else {
                Value::Null
            };
            let (pass_home, pass_state, pending) =
                (home.clone(), state.clone(), std::mem::take(&mut retry));
            let baseline = last_reconcile.is_none();
            let result = tokio::task::spawn_blocking(move || {
                let (home, state) = (pass_home, pass_state);
                if reconcile && !baseline {
                    watch.arm();
                }
                let backstop = if reconcile {
                    rollout_watch::list(&home)
                } else {
                    BTreeSet::new()
                };
                let (_, mut events) = watch.changes();
                events.extend(pending);
                let selection = select(events, backstop, normal);
                let outcome = if selection.paths.is_empty() && !normal && !reconcile {
                    Ok(Default::default())
                } else {
                    let sources = if normal {
                        live_sources(&home, &state)
                    } else {
                        Sources::default()
                    };
                    selected_pass(
                        &store::path(&state),
                        &sources,
                        &plans,
                        None,
                        chrono::Utc::now().timestamp_millis(),
                        Some(&selection),
                    )
                };
                let interval = (normal || reconcile).then(rollout_watch::reconcile_period);
                (watch, selection.events, outcome, interval)
            })
            .await;
            let Ok((returned, events, outcome, setting)) = result else {
                crate::qlog!("limit history: pass panicked; restarting the rollout watch");
                let watch_home = home.clone();
                let Ok(replacement) =
                    tokio::task::spawn_blocking(move || RolloutWatch::new(watch_home)).await
                else {
                    return;
                };
                signal = replacement.wake.clone();
                watch = replacement;
                next_reconcile = Instant::now() + NORMAL;
                reconcile_retry = true;
                continue;
            };
            watch = returned;
            if let Some(setting) = setting {
                interval = setting;
            }
            match outcome {
                Ok(done) if !done.skipped => {
                    event_files += done.codex_event_files;
                    if reconcile {
                        if baseline {
                            crate::qlog!(
                                "codex rollout bootstrap: files={} event_files={}",
                                done.codex_reconcile_only_files,
                                event_files
                            );
                        } else {
                            only_files += done.codex_reconcile_only_files;
                            crate::qlog!(
                                "codex rollout reconcile: only_files={} only_files_total={} event_files_since_reconcile={}",
                                done.codex_reconcile_only_files,
                                only_files,
                                event_files
                            );
                        }
                        last_reconcile = Some(Instant::now());
                        reconcile_retry = false;
                        event_files = 0;
                    }
                }
                other => {
                    retry = events;
                    if let Err(error) = other {
                        crate::qlog!("limit history: {error}");
                    }
                    if reconcile {
                        next_reconcile = Instant::now() + NORMAL;
                        reconcile_retry = true;
                    }
                }
            }
            if !reconcile_retry && let Some(last) = last_reconcile {
                next_reconcile = last + interval;
            }
            if normal {
                next_normal = Instant::now() + NORMAL;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backstop_paths_are_deduplicated_and_keep_event_attribution() {
        let set = |paths: &[&str]| paths.iter().map(PathBuf::from).collect::<BTreeSet<_>>();
        let selection = select(set(&["a", "b"]), set(&["b", "c"]), false);
        assert_eq!(selection.paths, set(&["a", "b", "c"]));
        assert_eq!(selection.events, set(&["a", "b"]));
    }

    #[test]
    fn only_a_committed_new_cursor_without_an_event_counts_as_reconcile_only() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join(".codex/sessions/2026/12/31");
        std::fs::create_dir_all(&dir).unwrap();
        let event = dir.join("rollout-event.jsonl");
        let missed = dir.join("rollout-missed.jsonl");
        let partial = dir.join("rollout-partial.jsonl");
        std::fs::write(&event, "{}\n").unwrap();
        std::fs::write(&missed, "{}\n").unwrap();
        std::fs::write(&partial, "{}").unwrap();
        let db = home.path().join("history.sqlite");
        let run = |selection: Selection| {
            selected_pass(
                &db,
                &Sources::default(),
                &Value::Null,
                Some(&Value::Null),
                0,
                Some(&selection),
            )
            .unwrap()
        };
        let pass = run(select(
            BTreeSet::from([event.clone()]),
            BTreeSet::new(),
            false,
        ));
        assert_eq!(
            (pass.codex_event_files, pass.codex_reconcile_only_files),
            (1, 0)
        );
        let pass = run(select(
            BTreeSet::from([event]),
            rollout_watch::list(home.path()),
            false,
        ));
        assert_eq!(
            (pass.codex_event_files, pass.codex_reconcile_only_files),
            (0, 1)
        );
        let pass = run(select(
            BTreeSet::new(),
            rollout_watch::list(home.path()),
            false,
        ));
        assert_eq!(
            (pass.codex_event_files, pass.codex_reconcile_only_files),
            (0, 0)
        );
    }
}
