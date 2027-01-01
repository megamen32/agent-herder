//! One question snapshot shared between the notice loop and open pages. The
//! loop takes one younger than `SHARE_SECONDS`, a page one younger than
//! `PAGE_SECONDS`, so a page opens at once while the loop runs. An answered
//! question leaves the snapshot in the same moment. A source that fails keeps
//! its last known questions for `KEEP_SECONDS`, so the list does not jump. Off
//! until the notice loop turns it on, so a panel without notices reads as before.
use herder::application::owner_notices::look::share;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;
#[cfg(not(test))]
use std::sync::atomic::{AtomicBool, Ordering};

/// The loop looks every 20 s: a page finds its last look.
pub(super) const PAGE_SECONDS: i64 = 45;
const KEEP_SECONDS: i64 = 300;

#[cfg(not(test))]
static ON: AtomicBool = AtomicBool::new(false);
// Unit tests run side by side in one process: sharing stays inside the test
// that turned it on.
#[cfg(test)]
thread_local! { static ON: AtomicBool = const { AtomicBool::new(false) }; }
#[cfg(not(test))]
pub(super) fn enabled() -> bool { ON.load(Ordering::Relaxed) }
#[cfg(test)]
pub(super) fn enabled() -> bool { ON.with(|o| o.load(Ordering::Relaxed)) }
struct Kept {
    host: String,
    at: i64,
    value: Value,
    /// Question id -> when a source last showed it.
    seen: BTreeMap<String, i64>,
}
static SHARED: Mutex<Option<Kept>> = Mutex::new(None);
static REFRESH: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub(super) async fn serialize_refresh() -> Option<tokio::sync::MutexGuard<'static, ()>> {
    if enabled() { Some(REFRESH.lock().await) } else { None }
}

/// Questions of the sources that failed now, as they were last seen. Returns
/// when each listed question was last shown by its source.
fn carry(old: &Value, seen: &BTreeMap<String, i64>, fresh: &mut Value, now: i64) -> BTreeMap<String, i64> {
    let id = |row: &Value| row["id"].as_str().map(str::to_owned);
    let rows = |value: &Value| value["questions"].as_array().cloned().unwrap_or_default();
    let mut times: BTreeMap<_, _> = rows(fresh).iter().filter_map(id).map(|id| (id, now)).collect();
    let failed: BTreeSet<_> =
        fresh["failed_sources"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect();
    let mut kept = Vec::new();
    for row in rows(old) {
        let (Some(id), Some(origin)) = (id(&row), row["origin"].as_str()) else { continue };
        let Some(at) = seen.get(&id).copied().filter(|at| now - at < KEEP_SECONDS) else { continue };
        if failed.contains(origin) && !times.contains_key(&id) {
            times.insert(id, at);
            kept.push(row);
        }
    }
    if let Some(list) = fresh["questions"].as_array_mut() {
        list.extend(kept);
    }
    times
}

pub(crate) fn turn_on() {
    #[cfg(not(test))]
    ON.store(true, Ordering::Relaxed);
    #[cfg(test)]
    ON.with(|o| o.store(true, Ordering::Relaxed));
}

pub(super) fn get(host: &str, now: i64, age: i64) -> Option<Value> {
    if !enabled() {
        return None;
    }
    let guard = SHARED.lock().unwrap_or_else(|e| e.into_inner());
    let kept = guard.as_ref()?;
    let young = share(Some(kept.at), now) || (0..age).contains(&(now - kept.at));
    (kept.host == host && young).then(|| kept.value.clone())
}

pub(super) fn put(host: &str, now: i64, mut value: Value) -> Value {
    if enabled() {
        let mut guard = SHARED.lock().unwrap_or_else(|e| e.into_inner());
        let old = guard.take().filter(|kept| kept.host == host);
        let (old, seen) = old.map_or((Value::Null, BTreeMap::new()), |kept| (kept.value, kept.seen));
        let seen = carry(&old, &seen, &mut value, now);
        *guard = Some(Kept { host: host.to_owned(), at: now, value: value.clone(), seen });
    }
    value
}

/// The question was answered or is closed: it is gone from every page now.
pub(super) fn close(id: &str) {
    if let Some(kept) = SHARED.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        kept.seen.remove(id);
        if let Some(list) = kept.value["questions"].as_array_mut() {
            list.retain(|row| row["id"] != id);
        }
    }
}

/// The outcome of an answer is unknown: the next look reads afresh.
pub(super) fn stale() {
    if let Some(kept) = SHARED.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        kept.at = i64::MIN / 2;
    }
}

#[cfg(test)]
fn forget() {
    *SHARED.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// Read through the shared snapshot: `read` runs only when none is young.
pub(super) async fn through<F, Fut, E>(host: &str, now: i64, age: i64, read: F) -> Result<Value, E>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<Value, E>>,
{
    if let Some(value) = get(host, now, age) {
        return Ok(value);
    }
    let _refresh = serialize_refresh().await;
    if let Some(value) = get(host, now, age) {
        return Ok(value);
    }
    Ok(put(host, now, read().await?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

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
            let _: Result<Value, ()> = through("idle-host", now, 0, || async {
                reads.fetch_add(1, Ordering::Relaxed);
                Ok(Value::Null)
            })
            .await;
        }
        let after = reads.load(Ordering::Relaxed);
        assert_eq!(before, 7, "3 loop looks and 4 page looks");
        assert!(after <= 4, "shared: {after} reads of {before}");
        stale();
        assert!(get("idle-host", 10_061, PAGE_SECONDS).is_none(), "an unknown outcome is read afresh");
        forget();
    }

    fn row(id: &str, origin: &str) -> Value {
        json!({"id": id, "origin": origin})
    }
    fn ids(value: &Value) -> Vec<&str> {
        value["questions"].as_array().unwrap().iter().filter_map(|r| r["id"].as_str()).collect()
    }

    #[test]
    fn a_failing_source_keeps_its_last_questions_for_a_while() {
        let old = json!({"questions": [row("a", "slow"), row("b", "good"), row("c", "slow")]});
        let seen = BTreeMap::from([("a".to_owned(), 100), ("b".to_owned(), 100), ("c".to_owned(), 100)]);
        for (case, now, failed, fresh, want) in [
            ("all answered: gone means closed", 120, json!([]), vec![], vec![]),
            ("the failed one keeps its rows", 120, json!(["slow"]), vec![], vec!["a", "c"]),
            ("no row twice", 120, json!(["slow"]), vec![row("a", "slow")], vec!["a", "c"]),
            ("not for ever", 100 + KEEP_SECONDS, json!(["slow"]), vec![], vec![]),
        ] {
            let mut value = json!({"questions": fresh, "failed_sources": failed});
            let times = carry(&old, &seen, &mut value, now);
            assert_eq!(ids(&value), want, "{case}");
            if want.contains(&"c") {
                assert_eq!(times["c"], 100, "{case}: a kept row does not get younger");
            }
        }
    }

    #[test]
    fn a_page_takes_an_older_look_and_never_an_answered_question() {
        turn_on();
        put("page-host", 1_000, json!({"questions": [row("a", "s"), row("b", "s")], "failed_sources": []}));
        assert!(get("page-host", 1_030, 0).is_none(), "the loop reads afresh");
        close("a");
        // Other tests share this static: only look when the snapshot is still ours.
        if let Some(value) = get("page-host", 1_030, PAGE_SECONDS) {
            assert_eq!(ids(&value), ["b"]);
        }
        assert!(get("page-host", 1_000 + PAGE_SECONDS, PAGE_SECONDS).is_none());
    }
}
