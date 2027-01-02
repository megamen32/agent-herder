//! One bounded coordinator for all authenticated owner automation modules.
use crate::auth::identity::ConnectionIdentity;
use futures_util::{
    future::BoxFuture,
    stream::{FuturesUnordered, StreamExt},
};
use std::{
    future::Future,
    io,
    pin::Pin,
    sync::{Arc, Weak},
    time::Duration,
};

pub const MAX_AUTOMATION_OWNERS: usize = 64;

/// A coalescing wake for durable work shared across the HTTP owner's profiles.
pub(crate) static RECONCILE: tokio::sync::Notify = tokio::sync::Notify::const_new();

/// An idle scan is only a hint. It never takes the authority's exclusive gate
/// and never opens a writer. A stale positive is revalidated by the ordinary
/// reconciliation gates; a stale negative only delays a later scan.
pub(crate) fn has_rule_hint(authority: &super::ScopedAuthority, scope: &str) -> bool {
    use std::{fs, os::unix::fs::MetadataExt};
    use crate::store::authority::{store, AuthorityStore, Wait};
    fn read(authority: &super::ScopedAuthority, scope: &str) -> Option<bool> {
        let db = fs::symlink_metadata(&authority.db).ok()?;
        let gate = fs::symlink_metadata(&authority.gate).ok()?;
        if !db.is_file()
            || db.nlink() != 1
            || db.uid() != unsafe { libc::geteuid() }
            || db.mode() & 0o077 != 0
            || !gate.is_file()
            || gate.nlink() != 1
            || gate.uid() != db.uid()
            || gate.mode() & 0o077 != 0
        {
            return None;
        }
        let conn = store(&authority.db).reader(&authority.db, Wait::Try).ok()?.into_lease();
        conn.execute_batch("BEGIN").ok()?;
        crate::store::Writer::validate_scoped_schema(&conn).ok()?;
        let bound:bool=conn.query_row("SELECT EXISTS(SELECT 1 FROM humanstop_authority WHERE singleton=1 AND generation=?1 AND gate_device=?2 AND gate_inode=?3 AND database_device=?4 AND database_inode=?5)",
            rusqlite::params![authority.generation,i64::try_from(gate.dev()).ok()?,i64::try_from(gate.ino()).ok()?,i64::try_from(db.dev()).ok()?,i64::try_from(db.ino()).ok()?],|r|r.get(0)).ok()?;
        if !bound {
            return None;
        }
        let present=conn.query_row("SELECT EXISTS(SELECT 1 FROM settings WHERE scope=?1 AND substr(setting_key,1,5)='rule:')",[scope],|r|r.get(0)).ok()?;
        let named = fs::symlink_metadata(&authority.db).ok()?;
        let gate_now = fs::symlink_metadata(&authority.gate).ok()?;
        if (named.dev(), named.ino()) != (db.dev(), db.ino())
            || (gate_now.dev(), gate_now.ino()) != (gate.dev(), gate.ino())
        {
            return None;
        }
        Some(present)
    }
    read(authority, scope).unwrap_or(false)
}

pub trait AutomationTick: Send + Sync + 'static {
    fn tick<'a>(
        &'a self,
        identity: &'a ConnectionIdentity,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>>;

    /// A cancel-safe wait: readiness must remain set until `tick_on_wake` handles it.
    fn wait_for_wake(&self) -> BoxFuture<'_, ()> {
        Box::pin(std::future::pending())
    }

    /// Handle one ready wake. Scenario tests may inject a wake here directly.
    fn tick_on_wake<'a>(&'a self, _identity: &'a ConnectionIdentity) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
}

pub struct AutomationOwner {
    identity: ConnectionIdentity,
    modules: Vec<Weak<dyn AutomationTick>>,
    /// Owners with the same key share one slot: a newcomer takes it over once the tick ends.
    key: Option<String>,
}
impl AutomationOwner {
    pub fn new(identity: ConnectionIdentity, modules: Vec<Arc<dyn AutomationTick>>) -> Self {
        Self {
            identity,
            modules: modules.iter().map(Arc::downgrade).collect(),
            key: None,
        }
    }

    pub fn keyed(mut self, key: String) -> Self {
        self.key = Some(key);
        self
    }
}

/// Each configured owner has at most one in-flight tick. A slow native reader
/// cannot block another owner; native reads must use their bounded blocking port.
pub fn start(owners: Vec<AutomationOwner>) -> io::Result<()> {
    start_until_shutdown(owners, std::future::pending()).map(|_| ())
}

/// Stop scheduling new work on shutdown and wait for each in-flight tick.
pub fn start_until_shutdown(
    owners: Vec<AutomationOwner>,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> io::Result<tokio::task::JoinHandle<()>> {
    check_owner_count(owners.len())?;
    Ok(run(owners, None, shutdown))
}

/// A driver whose owner set can grow while it runs. It keeps running with no
/// owner alive, because one can still be added.
pub struct GrowableDriver {
    incoming: tokio::sync::mpsc::UnboundedSender<AutomationOwner>,
    admitted: std::sync::Mutex<usize>,
}

pub fn start_growable(owners: Vec<AutomationOwner>) -> io::Result<GrowableDriver> {
    let admitted = owners.len();
    check_owner_count(admitted)?;
    let (incoming, receiver) = tokio::sync::mpsc::unbounded_channel();
    drop(run(owners, Some(receiver), std::future::pending()));
    Ok(GrowableDriver {
        incoming,
        admitted: std::sync::Mutex::new(admitted),
    })
}

impl GrowableDriver {
    /// Other owners keep their scheduling: the new one joins the next pass.
    pub fn add(&self, owner: AutomationOwner) -> Result<(), &'static str> {
        let mut admitted = self.admitted.lock().unwrap_or_else(|poison| poison.into_inner());
        if !has_room(*admitted) {
            return Err("invalid_owner_count");
        }
        self.incoming.send(owner).map_err(|_| "driver_stopped")?;
        *admitted += 1;
        Ok(())
    }

    /// Takes over the slot of the owner with the same key, after its running tick ends.
    /// The count of owners does not change.
    pub fn replace(&self, owner: AutomationOwner) -> Result<(), &'static str> {
        let _admitted = self.admitted.lock().unwrap_or_else(|poison| poison.into_inner());
        self.incoming.send(owner).map_err(|_| "driver_stopped")
    }
}

fn check_owner_count(count: usize) -> io::Result<()> {
    if count == 0 || count > MAX_AUTOMATION_OWNERS {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid automation owner count",
        ));
    }
    Ok(())
}

/// Pure: one more owner fits under the limit.
fn has_room(admitted: usize) -> bool {
    admitted < MAX_AUTOMATION_OWNERS
}

/// One owner and its tick in flight. A replacement waits in `pending` until the tick ends.
struct Slot {
    owner: AutomationOwner,
    running: Option<Running>,
    pending: Option<AutomationOwner>,
    periodic_pending: bool,
}

struct Running {
    task: tokio::task::JoinHandle<()>,
    reactive: bool,
}

impl Slot {
    fn new(owner: AutomationOwner) -> Self {
        Self {
            owner,
            running: None,
            pending: None,
            periodic_pending: false,
        }
    }

    fn start_periodic(&mut self) -> bool {
        self.periodic_pending = false;
        if let Some(next) = self.pending.take() {
            self.owner = next;
        }
        let modules: Vec<_> = self.owner.modules.iter().filter_map(Weak::upgrade).collect();
        if modules.is_empty() {
            return false;
        }
        let identity = self.owner.identity.clone();
        let task = tokio::spawn(async move {
            for module in modules {
                module.tick(&identity).await;
            }
        });
        self.running = Some(Running { task, reactive: false });
        true
    }
}

/// Pure over the slot list: a keyed owner that already has a slot replaces it when that tick
/// ends; anything else gets a new slot.
fn admit_or_replace(slots: &mut Vec<Slot>, owner: AutomationOwner) {
    let existing = owner
        .key
        .as_ref()
        .and_then(|key| slots.iter_mut().find(|slot| slot.owner.key.as_ref() == Some(key)));
    match existing {
        Some(slot) => slot.pending = Some(owner),
        None => slots.push(Slot::new(owner)),
    }
}

enum Event {
    Finished(usize),
    Ready(usize, Arc<dyn AutomationTick>),
}

/// Never start a second task for a running slot, even for an event wake.
async fn next_event(slots: &mut [Slot]) -> Event {
    let events = FuturesUnordered::<BoxFuture<'_, Event>>::new();
    for (index, slot) in slots.iter_mut().enumerate() {
        if let Some(running) = &mut slot.running {
            events.push(Box::pin(async move {
                let _ = (&mut running.task).await;
                Event::Finished(index)
            }));
        } else {
            for module in slot.owner.modules.iter().filter_map(Weak::upgrade) {
                events.push(Box::pin(async move {
                    module.wait_for_wake().await;
                    Event::Ready(index, module)
                }));
            }
        }
    }
    let mut events = events;
    match events.next().await {
        Some(event) => event,
        None => std::future::pending().await,
    }
}

fn run(
    owners: Vec<AutomationOwner>,
    mut incoming: Option<tokio::sync::mpsc::UnboundedReceiver<AutomationOwner>>,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut slots: Vec<Slot> = owners.into_iter().map(Slot::new).collect();
        let mut interval = tokio::time::interval(Duration::from_secs(2));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        tokio::pin!(shutdown);
        loop {
            tokio::select! {
                biased;
                _ = &mut shutdown => break,
                _ = interval.tick() => RECONCILE.notify_one(),
                event = next_event(&mut slots) => {
                    match event {
                        Event::Finished(index) => {
                            let slot = &mut slots[index];
                            slot.running = None;
                            if slot.periodic_pending {
                                slot.start_periodic();
                            } else if let Some(next) = slot.pending.take() {
                                slot.owner = next;
                            }
                        }
                        Event::Ready(index, module) => {
                            let slot = &mut slots[index];
                            let identity = slot.owner.identity.clone();
                            let task = tokio::spawn(async move {
                                module.tick_on_wake(&identity).await;
                            });
                            slot.running = Some(Running { task, reactive: true });
                        }
                    }
                    continue;
                }
            }
            if let Some(receiver) = incoming.as_mut() {
                while let Ok(owner) = receiver.try_recv() {
                    admit_or_replace(&mut slots, owner);
                }
            }
            let mut alive = false;
            for slot in &mut slots {
                if let Some(running) = slot.running.as_ref().filter(|run| !run.task.is_finished()) {
                    // Coalesce missed periodic ticks while a reactive pass owns
                    // the slot. A slow periodic pass itself still uses Skip.
                    slot.periodic_pending |= running.reactive;
                    alive = true;
                    continue;
                }
                if let Some(done) = slot.running.take() {
                    let _ = done.task.await;
                }
                alive |= slot.start_periodic();
            }
            if !alive && incoming.is_none() {
                break;
            }
        }
        for slot in slots {
            if let Some(tick) = slot.running {
                let _ = tick.task.await;
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::identity::Caller;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::{Notify, oneshot};

    #[derive(Default)]
    struct BlockingTick {
        started: Notify,
        finish: Notify,
        completed: AtomicUsize,
    }

    impl AutomationTick for BlockingTick {
        fn tick<'a>(
            &'a self,
            _: &'a ConnectionIdentity,
        ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
            Box::pin(async {
                self.started.notify_one();
                self.finish.notified().await;
                self.completed.fetch_add(1, Ordering::Relaxed);
            })
        }
    }

    #[tokio::test]
    async fn shutdown_waits_for_the_running_tick() {
        let tick = Arc::new(BlockingTick::default());
        let owner = AutomationOwner::new(
            ConnectionIdentity::new(Caller::Unknown, None),
            vec![tick.clone()],
        );
        let (stop, stopped) = oneshot::channel();
        let mut driver = start_until_shutdown(vec![owner], async {
            let _ = stopped.await;
        })
        .unwrap();
        tokio::time::timeout(Duration::from_secs(1), tick.started.notified())
            .await
            .unwrap();
        stop.send(()).unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(20), &mut driver)
                .await
                .is_err()
        );
        tick.finish.notify_one();
        tokio::time::timeout(Duration::from_secs(1), driver)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(tick.completed.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn room_is_checked_against_the_limit() {
        let cases = [(0, true), (63, true), (64, false), (65, false)];
        for (admitted, want) in cases {
            assert_eq!(has_room(admitted), want, "admitted={admitted}");
        }
    }

    #[derive(Default)]
    struct CountingTick {
        ticks: AtomicUsize,
        ticked: Notify,
    }

    impl AutomationTick for CountingTick {
        fn tick<'a>(
            &'a self,
            _: &'a ConnectionIdentity,
        ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
            Box::pin(async {
                self.ticks.fetch_add(1, Ordering::Relaxed);
                self.ticked.notify_one();
            })
        }
    }

    fn idle_owner(module: Arc<dyn AutomationTick>) -> AutomationOwner {
        AutomationOwner::new(ConnectionIdentity::new(Caller::Unknown, None), vec![module])
    }

    #[derive(Default)]
    struct EventTick {
        wake: Notify,
        ran: Notify,
        finish: Option<Notify>,
    }

    impl AutomationTick for EventTick {
        fn tick<'a>(&'a self, _: &'a ConnectionIdentity) -> BoxFuture<'a, ()> {
            Box::pin(async {})
        }

        fn wait_for_wake(&self) -> BoxFuture<'_, ()> {
            Box::pin(self.wake.notified())
        }

        fn tick_on_wake<'a>(&'a self, _: &'a ConnectionIdentity) -> BoxFuture<'a, ()> {
            Box::pin(async {
                self.ran.notify_one();
                if let Some(finish) = &self.finish {
                    finish.notified().await;
                }
            })
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_store_wake_runs_only_its_module_before_the_next_periodic_tick() {
        let periodic = Arc::new(CountingTick::default());
        let reactive = Arc::new(EventTick::default());
        let owner = AutomationOwner::new(
            ConnectionIdentity::new(Caller::Unknown, None),
            vec![periodic.clone(), reactive.clone()],
        );
        let driver = start_until_shutdown(vec![owner], std::future::pending()).unwrap();
        periodic.ticked.notified().await;
        reactive.wake.notify_one();
        tokio::time::timeout(Duration::from_secs(1), reactive.ran.notified())
            .await
            .expect("reactive module must run before the next two-second tick");
        assert_eq!(periodic.ticks.load(Ordering::Relaxed), 1);
        driver.abort();
        assert!(driver.await.unwrap_err().is_cancelled());
    }

    #[tokio::test(start_paused = true)]
    async fn a_missed_periodic_tick_runs_before_the_next_store_wake() {
        let periodic = Arc::new(CountingTick::default());
        let reactive = Arc::new(EventTick {
            finish: Some(Notify::new()),
            ..EventTick::default()
        });
        let owner = AutomationOwner::new(
            ConnectionIdentity::new(Caller::Unknown, None),
            vec![periodic.clone(), reactive.clone()],
        );
        let (stop, stopped) = oneshot::channel();
        let driver = start_until_shutdown(vec![owner], async {
            let _ = stopped.await;
        })
        .unwrap();
        periodic.ticked.notified().await;
        reactive.wake.notify_one();
        reactive.ran.notified().await;

        tokio::time::advance(Duration::from_secs(2)).await;
        reactive.wake.notify_one();
        reactive.finish.as_ref().unwrap().notify_one();
        tokio::time::timeout(Duration::from_secs(1), reactive.ran.notified())
            .await
            .expect("queued reactive work must still run before the next timer tick");
        assert_eq!(periodic.ticks.load(Ordering::Relaxed), 2);

        stop.send(()).unwrap();
        reactive.finish.as_ref().unwrap().notify_one();
        driver.await.unwrap();
    }

    #[tokio::test]
    async fn owner_added_later_gets_ticks() {
        let first = Arc::new(CountingTick::default());
        let driver = start_growable(vec![idle_owner(first.clone())]).unwrap();
        let late = Arc::new(CountingTick::default());
        driver.add(idle_owner(late.clone())).unwrap();
        tokio::time::timeout(Duration::from_secs(5), late.ticked.notified())
            .await
            .unwrap();
        assert!(late.ticks.load(Ordering::Relaxed) >= 1);
        assert!(first.ticks.load(Ordering::Relaxed) >= 1);
    }

    #[tokio::test]
    async fn add_refuses_past_the_limit() {
        let owners = (0..MAX_AUTOMATION_OWNERS)
            .map(|_| AutomationOwner::new(ConnectionIdentity::new(Caller::Unknown, None), vec![]))
            .collect();
        let driver = start_growable(owners).unwrap();
        let extra = AutomationOwner::new(ConnectionIdentity::new(Caller::Unknown, None), vec![]);
        assert_eq!(driver.add(extra), Err("invalid_owner_count"));
    }
}

#[cfg(test)]
mod slot_tests {
    use super::*;
    use crate::auth::identity::{Caller, ConnectionIdentity};

    fn owner(key: Option<&str>) -> AutomationOwner {
        let owner = AutomationOwner::new(ConnectionIdentity::new(Caller::Unknown, None), vec![]);
        match key {
            Some(key) => owner.keyed(key.into()),
            None => owner,
        }
    }

    #[test]
    fn keyed_newcomer_takes_its_slot_and_others_are_appended() {
        let mut slots = vec![Slot::new(owner(Some("a"))), Slot::new(owner(None))];
        admit_or_replace(&mut slots, owner(Some("a")));
        assert_eq!(slots.len(), 2, "same key reuses the slot");
        assert!(slots[0].pending.is_some(), "the newcomer waits for the running tick");
        admit_or_replace(&mut slots, owner(Some("c")));
        assert_eq!(slots.len(), 3, "a new key gets a new slot");
        assert!(slots[2].pending.is_none());
        admit_or_replace(&mut slots, owner(None));
        assert_eq!(slots.len(), 4, "an unkeyed owner is always appended");
    }
}
