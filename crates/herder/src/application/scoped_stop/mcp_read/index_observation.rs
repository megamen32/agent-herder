use super::*;

pub(in crate::application::scoped_stop) const INDEX_OBSERVATION_BUDGET: Duration =
    Duration::from_millis(250);

pub(in crate::application::scoped_stop) fn should_read_index_completion(
    has_page: bool,
    index_changed: bool,
) -> bool {
    has_page && !index_changed
}

pub(in crate::application::scoped_stop) fn should_schedule_index_observation(
    has_page: bool,
    index_changed: bool,
    needs_completion: bool,
) -> bool {
    has_page && (index_changed || needs_completion)
}

/// Share one pending enrichment across short-lived applications of one owner.
#[derive(Clone, Default)]
pub struct IndexObservationSlot(
    pub(in crate::application::scoped_stop) Arc<Mutex<Option<tokio::task::JoinHandle<()>>>>,
);

pub(in crate::application::scoped_stop) fn schedule_index_observation(
    pending: &Mutex<Option<tokio::task::JoinHandle<()>>>,
    observe: impl FnOnce(Instant) + Send + 'static,
) {
    let Ok(mut pending) = pending.try_lock() else {
        return;
    };
    if pending.as_ref().is_some_and(|task| !task.is_finished()) {
        return;
    }
    // At most one queued or running task; its before-I/O revision is captured
    // only after it starts. Queueing never holds the reader or delays a page.
    *pending = Some(tokio::task::spawn_blocking(move || {
        observe(Instant::now() + INDEX_OBSERVATION_BUDGET);
    }));
}
