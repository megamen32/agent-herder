//! One question snapshot shared between the notice loop and open pages. A
//! snapshot younger than `SHARE_SECONDS` is handed out as it is; an answer
//! forgets it, so the page never shows a question just answered. Off until
//! the notice loop turns it on, so a panel without notices reads as before.
use herder::application::owner_notices::look::share;
use serde_json::Value;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Mutex,
};

#[cfg(not(test))]
static ON: AtomicBool = AtomicBool::new(false);
// Unit tests run side by side in one process: sharing stays inside the test
// that turned it on.
#[cfg(test)]
thread_local! { static ON: AtomicBool = const { AtomicBool::new(false) }; }
#[cfg(not(test))]
fn on() -> bool { ON.load(Ordering::Relaxed) }
#[cfg(test)]
fn on() -> bool { ON.with(|o| o.load(Ordering::Relaxed)) }
/// (panel host, taken at, snapshot).
static SHARED: Mutex<Option<(String, i64, Value)>> = Mutex::new(None);

pub(crate) fn turn_on() {
    #[cfg(not(test))]
    ON.store(true, Ordering::Relaxed);
    #[cfg(test)]
    ON.with(|o| o.store(true, Ordering::Relaxed));
}

pub(super) fn get(host: &str, now: i64) -> Option<Value> {
    if !on() {
        return None;
    }
    let guard = SHARED.lock().unwrap_or_else(|e| e.into_inner());
    let (owner, at, value) = guard.as_ref()?;
    (owner == host && share(Some(*at), now)).then(|| value.clone())
}

pub(super) fn put(host: &str, now: i64, value: &Value) {
    if on() {
        *SHARED.lock().unwrap_or_else(|e| e.into_inner()) = Some((host.to_owned(), now, value.clone()));
    }
}

pub(super) fn forget() {
    *SHARED.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// Read through the shared snapshot: `read` runs only when none is young.
pub(super) async fn through<F, Fut, E>(host: &str, now: i64, read: F) -> Result<Value, E>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<Value, E>>,
{
    if let Some(value) = get(host, now) {
        return Ok(value);
    }
    let value = read().await?;
    put(host, now, &value);
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    /// An idle minute: the loop looks every 20 s and one open page every
    /// 15 s. Without sharing each look is a full read; with it they share.
    #[tokio::test]
    async fn an_idle_minute_reads_the_sources_far_less_often() {
        let reads = AtomicUsize::new(0);
        let mut looks: Vec<i64> = (0..60).step_by(20).chain((0..60).step_by(15)).collect();
        looks.sort();
        let before = looks.len();
        turn_on();
        forget();
        for now in looks.iter().map(|t| 10_000 + t) {
            let _: Result<Value, ()> = through("idle-host", now, || async {
                reads.fetch_add(1, Ordering::Relaxed);
                Ok(Value::Null)
            })
            .await;
        }
        let after = reads.load(Ordering::Relaxed);
        assert_eq!(before, 7, "3 loop looks and 4 page looks");
        assert!(after <= 4, "shared: {after} reads of {before}");
        forget();
        assert!(get("idle-host", 10_061).is_none(), "an answer forgets the snapshot");
    }
}
