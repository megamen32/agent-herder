//! Bounded immutable completion batches; a possible native delivery keeps its key.
use super::*;
use std::collections::HashSet;

const MANIFEST_SCOPE: &str = "completion-bundle-v1";
const MAX_ROWS: usize = 20;
const MAX_CHARS: usize = 12_000;
const MAX_ENCODED_TEXT: usize = 48_000;

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Manifest {
    members: Vec<String>,
    transport: OutboxItem,
    checksum: String,
    #[serde(default)]
    resends: u64,
}

pub(super) struct Plan {
    pub(super) items: Vec<OutboxItem>,
    stamp: Option<String>,
    pub(super) late: bool,
}

pub(super) struct Dispatch {
    pub(super) item: OutboxItem,
    pub(super) leases: Vec<Lease>,
    manifest: Option<Manifest>,
}

pub(super) enum Claim {
    Ready(Dispatch),
    Skip,
    Missing(bool),
}

pub(super) fn eligible(record: &Record, late: bool) -> bool {
    record.bundle_key.is_none()
        && record.cloud_dispatch_unsettled != Some(true)
        && (late || !cloud_callback(record))
        && !record.attempt_log.last().is_some_and(|a| a.finished_at.is_none())
        && record.item.payload["parent_peer"].is_object()
        && record.item.payload["message"].is_string()
        && (record.item.payload["kind"].is_null()
            || record.item.payload["kind"] == "callback_delivery_failure")
        && (record.attempts == 0 || record.attempt_log.last().is_some_and(|a| {
            matches!(a.error.as_deref(), Some("delivery_refused_not_sent" | STORED_SEND_REFUSED))
                || (record.parent_busy && a.error.as_deref() == Some(PARENT_BUSY))
        }))
}

fn same_route(a: &OutboxItem, b: &OutboxItem) -> bool {
    a.parent == b.parent && a.payload["parent_peer"] == b.payload["parent_peer"]
}

fn fits(rows: &[&Record], next: &Record) -> bool {
    let texts = rows.iter().copied().chain(std::iter::once(next)).filter_map(|r| r.item.payload["message"].as_str());
    let (chars, encoded) = texts.fold((0usize, 0usize), |(c,b), text| {
        (c.saturating_add(text.chars().count()+2),
         b.saturating_add(serde_json::to_string(text).map_or(usize::MAX, |s| s.len()+2)))
    });
    rows.len() < MAX_ROWS && chars <= MAX_CHARS && encoded <= MAX_ENCODED_TEXT
        && serde_json::to_string(&next.item.payload["parent_peer"]).is_ok_and(|s| s.len() <= 4096)
}

#[cfg(test)]
pub(super) fn plans(ready: &[Record]) -> Vec<Plan> {
    plan_rows(ready.iter().collect(), false, 0)
}

pub(super) fn ready_plans(ready: &[Record], now: u64) -> Vec<Plan> {
    let (late, normal): (Vec<_>, Vec<_>) = ready.iter().partition(|row|
        expiry::old(row, now) && eligible(row, true)
    );
    let mut plans = plan_rows(normal, false, now);
    plans.extend(plan_rows(late, true, now));
    plans
}

fn plan_rows(mut remaining: Vec<&Record>, late: bool, now: u64) -> Vec<Plan> {
    remaining.sort_by(|a,b| {
        (a.bundle_key.is_none(), a.created_at.unwrap_or(0), &a.item.request_key)
            .cmp(&(b.bundle_key.is_none(), b.created_at.unwrap_or(0), &b.item.request_key))
    });
    let mut plans = Vec::new();
    while !remaining.is_empty() {
        let first = remaining.remove(0);
        let mut rows = vec![first];
        let mut full = false;
        remaining.retain(|candidate| {
            let join = if let Some(stamp) = &first.bundle_key {
                candidate.bundle_key.as_ref() == Some(stamp)
            } else if eligible(first, late) && same_route(&first.item, &candidate.item) && !full {
                let fits = eligible(candidate, late) && if late { rows.len() < MAX_ROWS } else { fits(&rows, candidate) };
                full = !fits;
                fits
            } else {
                false
            };
            if join { rows.push(*candidate); }
            !join
        });
        if !late || expiry::collection_elapsed(&rows, now) {
            plans.push(Plan { items: rows.into_iter().map(|r| r.item.clone()).collect(), stamp: first.bundle_key.clone(), late });
        }
    }
    plans
}

fn bundle_key(keys: &[String]) -> String {
    let mut sorted = keys.to_vec();
    sorted.sort();
    format!("callback-bundle:{}", sha256_hex(&serde_json::to_vec(&sorted).expect("string keys")))
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

fn checksum(members: &[String], transport: &OutboxItem) -> String {
    sha256_hex(&serde_json::to_vec(&(members, transport)).expect("serializable bundle"))
}

fn manifest(leases: &[Lease], late: bool) -> Manifest {
    let members: Vec<_> = leases.iter().map(|l| l.item.request_key.clone()).collect();
    let real: HashSet<_> = leases.iter().filter(|l| l.item.payload["kind"] != "callback_delivery_failure")
        .map(|l| (&l.item.child, l.item.request_key.as_str())).collect();
    let text = if late { late_message(leases) } else { leases.iter().filter(|l| {
        l.item.payload["kind"] != "callback_delivery_failure"
            || !l.item.event_id.strip_prefix("delivery-failure:").is_some_and(|key| real.contains(&(&l.item.child, key)))
    }).map(|l| l.item.payload["message"].as_str().unwrap_or("")).collect::<Vec<_>>().join("\n\n") };
    let mut transport = leases[0].item.clone();
    transport.request_key = bundle_key(&members);
    transport.payload = json!({"message":text,"parent_peer":transport.payload["parent_peer"].clone()});
    if late {
        transport.payload["late_bundle"] = json!(true);
    }
    let checksum = checksum(&members, &transport);
    let resends = leases.iter().map(|l| l.record.resends).max().unwrap_or(0);
    Manifest { members, transport, checksum, resends }
}

fn late_message(leases: &[Lease]) -> String {
    use std::fmt::Write as _;
    let mut message = format!(
        "Завершения с опозданием ({}). Подробности — в списке колбэков каждой сессии:",
        leases.len()
    );
    for lease in leases {
        let child: String = lease.item.child.0.chars().take(128).collect();
        let event: String = lease.item.event_id.chars().take(128).collect();
        let _ = write!(message, "\n- {child} / {event}");
    }
    message
}

fn valid_manifest(m: &Manifest, key: &str, plan: &Plan) -> bool {
    let members: HashSet<_> = m.members.iter().map(String::as_str).collect();
    (2..=MAX_ROWS).contains(&members.len()) && members.len() == m.members.len()
        && bundle_key(&m.members) == key && m.transport.request_key == key
        && m.checksum == checksum(&m.members, &m.transport)
        && m.transport.payload["message"].as_str().is_some_and(|text| text.chars().count() <= MAX_CHARS)
        && plan.items.iter().all(|i| members.contains(i.request_key.as_str()) && same_route(i, &m.transport))
}

fn sent_as(item: &OutboxItem, resends: u64) -> OutboxItem {
    OutboxItem { request_key: send_key(&item.request_key, resends), ..item.clone() }
}

fn event(item: &OutboxItem) -> ChildCompletion {
    ChildCompletion { event_id:item.event_id.clone(), child:item.child.clone(), parent:Some(item.parent.clone()), confirmed:true, parent_stopped:false }
}

fn sql<T>(result: rusqlite::Result<T>) -> Result<T, OutboxError> {
    result.map_err(|_| OutboxError::StoreUnavailable)
}

impl<F: Fn() -> u64> CompletionCore<F> {
    fn atomic<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T, OutboxError>) -> Result<T, OutboxError> {
        sql(self.writer.connection().execute_batch("BEGIN IMMEDIATE"))?;
        let result = f(self).and_then(|value| {
            sql(self.writer.connection().execute_batch("COMMIT"))?;
            Ok(value)
        });
        if result.is_err() { let _ = self.writer.connection().execute_batch("ROLLBACK"); }
        result
    }

    fn set_stamp(&mut self, lease: &mut Lease, key: &str) -> Result<(), OutboxError> {
        lease.record.bundle_key = Some(key.into());
        lease.record.bundle_missing = false;
        if !self.update(&lease.item.request_key, lease.revision, &lease.record)? { return Err(OutboxError::LeaseUnavailable); }
        lease.revision += 1;
        Ok(())
    }

    fn persist_manifest(&mut self, m: &Manifest) -> Result<(), OutboxError> {
        let key = &m.transport.request_key;
        let raw = serde_json::to_string(m).map_err(|_| OutboxError::InvalidRecord)?;
        if raw.len() > 65_536 { return Err(OutboxError::InvalidRecord); }
        let stored = sql(self.writer.get_setting(MANIFEST_SCOPE, key))?;
        if let Some(stored) = stored {
            if stored != raw { return Err(OutboxError::InvalidRecord); }
        } else {
            sql(self.writer.connection().execute(
                "INSERT INTO settings(scope,setting_key,value_json,revision,updated_at) VALUES (?1,?2,?3,1,?4)",
                rusqlite::params![MANIFEST_SCOPE,key,raw,(self.clock)().to_string()]))?;
        }
        Ok(())
    }

    pub(super) fn claim(&mut self, plan: &Plan, ttl: u64,
        allowed: &mut impl FnMut(&OutboxItem, &rusqlite::Connection) -> bool,
        followed: bool,
    ) -> Result<Claim, OutboxError> {
        if plan.late {
            return self.claim_late(plan, ttl, allowed, followed);
        }
        if plan.stamp.is_none() && plan.items.len() == 1 {
            let item = &plan.items[0];
            if !allowed(item,self.writer.connection()) || !self.load(&item.request_key)?
                .is_some_and(|(_,r)| r.bundle_key.is_none() && same_route(item,&r.item)) { return Ok(Claim::Skip); }
            return Ok(match self.acquire_lease(&event(item),ttl) {
                Ok(lease) => Claim::Ready(Dispatch {item:sent_as(&lease.item,lease.record.resends),leases:vec![lease],manifest:None}),
                Err(_) => Claim::Skip,
            });
        }
        self.atomic(|core| {
            if let Some(key) = &plan.stamp {
                let m = sql(core.writer.get_setting(MANIFEST_SCOPE,key))?
                    .and_then(|raw| serde_json::from_str::<Manifest>(&raw).ok())
                    .filter(|m| valid_manifest(m,key,plan));
                let Some(m) = m else {
                    let mut first = false;
                    for item in &plan.items {
                        if let Ok(Some((revision,mut r))) = core.load(&item.request_key) {
                            let now = (core.clock)();
                            if r.finished || r.ready_at > now || r.bundle_key.as_ref() != Some(key) { continue; }
                            first |= !r.bundle_missing;
                            r.bundle_missing = true;
                            r.ready_at = now.saturating_add(PARENT_BUSY_RETRY_MS);
                            if !core.update(&item.request_key,revision,&r)? { return Err(OutboxError::LeaseUnavailable); }
                        }
                    }
                    return Ok(Claim::Missing(first));
                };
                let mut leases = Vec::new();
                for member in &m.members {
                    let r = match core.load(member) {
                        Ok(Some((_,r))) => r,
                        Ok(None) | Err(OutboxError::InvalidRecord) => continue,
                        Err(error) => return Err(error),
                    };
                    if r.finished { continue; }
                    if r.bundle_key.as_ref() != Some(key) || !same_route(&r.item,&m.transport)
                        || !allowed(&r.item,core.writer.connection()) { return Err(OutboxError::LeaseUnavailable); }
                    let mut lease = core.acquire_lease(&event(&r.item),ttl)?;
                    if lease.record.bundle_missing { core.set_stamp(&mut lease,key)?; }
                    leases.push(lease);
                }
                if leases.is_empty() { return Ok(Claim::Skip); }
                return Ok(Claim::Ready(Dispatch {item:sent_as(&m.transport,m.resends),leases,manifest:Some(m)}));
            }
            let mut leases = Vec::new();
            for item in &plan.items {
                if allowed(item,core.writer.connection()) && core.load(&item.request_key)?
                    .is_some_and(|(_,r)| eligible(&r, false) && same_route(item,&r.item)) {
                    if let Ok(lease) = core.acquire_lease(&event(item),ttl) { leases.push(lease); }
                }
            }
            if leases.is_empty() { return Ok(Claim::Skip); }
            if leases.len() == 1 {
                return Ok(Claim::Ready(Dispatch {item:sent_as(&leases[0].item,leases[0].record.resends),leases,manifest:None}));
            }
            let m = manifest(&leases, false);
            core.persist_manifest(&m)?;
            for lease in &mut leases { core.set_stamp(lease,&m.transport.request_key)?; }
            Ok(Claim::Ready(Dispatch {item:sent_as(&m.transport,m.resends),leases,manifest:Some(m)}))
        })
    }

    fn claim_late(&mut self, plan: &Plan, ttl: u64,
        allowed: &mut impl FnMut(&OutboxItem, &rusqlite::Connection) -> bool,
        followed: bool,
    ) -> Result<Claim, OutboxError> {
        self.atomic(|core| {
            let now = (core.clock)();
            let mut rows = Vec::new();
            for item in &plan.items {
                if let Some((revision, row)) = core.load(&item.request_key)?
                    && !row.finished && row.ready_at <= now && eligible(&row, true)
                    && expiry::old(&row, now) && same_route(item, &row.item)
                    && allowed(&row.item, core.writer.connection())
                {
                    rows.push((revision, row));
                }
            }
            if rows.is_empty() {
                return Ok(Claim::Skip);
            }
            let waited = followed || rows.iter().any(|(_, row)| {
                crate::application::scoped_stop::wait_automation::callback_has_open_wait(
                    core.writer.connection(), &row.item.parent.0, &row.item.child.0,
                    &row.item.payload["parent_peer"],
                ).unwrap_or(true)
            });
            if !waited {
                for (revision, mut row) in rows {
                    row.finished = true;
                    row.receipt = Some(json!({"outcome":expiry::EXPIRED,"code":expiry::REASON}));
                    if !core.update(&row.item.request_key, revision, &row)? {
                        return Err(OutboxError::LeaseUnavailable);
                    }
                }
                return Ok(Claim::Skip);
            }
            let mut leases = Vec::new();
            for (_, row) in rows {
                leases.push(core.acquire_lease(&event(&row.item), ttl)?);
            }
            if leases.len() == 1 {
                return Ok(Claim::Ready(Dispatch {item:sent_as(&leases[0].item,leases[0].record.resends),leases,manifest:None}));
            }
            let m = manifest(&leases, true);
            core.persist_manifest(&m)?;
            for lease in &mut leases { core.set_stamp(lease, &m.transport.request_key)?; }
            Ok(Claim::Ready(Dispatch {item:sent_as(&m.transport,m.resends),leases,manifest:Some(m)}))
        })
    }

    pub(super) fn settle_dispatch(&mut self, dispatch: Dispatch, attempted: &Result<Option<Value>,ParentSinkError>) -> Result<bool,OutboxError> {
        let grouped = dispatch.manifest.is_some();
        let settle = |core: &mut Self| {
            let late_bundle = dispatch.item.payload["late_bundle"] == true;
            let clear = attempted.is_ok() || attempted.as_ref().is_err_and(|e| matches!(e.code, PARENT_BUSY | "delivery_refused_not_sent" | STORED_SEND_REFUSED) || super::deliver::FINAL_CALLBACK_ERRORS.contains(&e.code));
            for mut lease in dispatch.leases {
                if clear { lease.record.bundle_key = None; lease.record.bundle_missing = false; }
                let event = event(&lease.item);
                let changed = match attempted {
                    Ok(receipt) => {
                        let mut receipt = receipt.clone();
                        if late_bundle {
                            let value = receipt.get_or_insert_with(|| json!({}));
                            if !value.is_object() {
                                *value = json!({"transport_receipt": value.clone()});
                            }
                            value["late_bundle"] = json!(true);
                        }
                        core.complete(&event, lease, receipt)
                    },
                    Err(error) if super::deliver::FINAL_CALLBACK_ERRORS.contains(&error.code) => core.complete(&event,lease,Some(json!({"outcome":"unsupported","code":error.code,"message":error.message}))),
                    Err(error) => core.release(&event,lease,error),
                }?;
                if !changed { return Err(OutboxError::LeaseUnavailable); }
            }
            if let Some(m) = dispatch.manifest.filter(|_| clear) {
                let key = &m.transport.request_key;
                // Closed members keep their own terminal receipt; only the stamp is retired.
                for member in &m.members {
                    let (revision,mut r) = match core.load(member) {
                        Ok(Some(row)) => row,
                        Ok(None) | Err(OutboxError::InvalidRecord) => continue,
                        Err(error) => return Err(error),
                    };
                    if r.finished && r.bundle_key.as_ref() == Some(key) {
                        r.bundle_key = None; r.bundle_missing = false;
                        if !core.update(member,revision,&r)? { return Err(OutboxError::LeaseUnavailable); }
                    }
                }
                sql(core.writer.connection().execute("DELETE FROM settings WHERE scope=?1 AND setting_key=?2",rusqlite::params![MANIFEST_SCOPE,key]))?;
            }
            Ok(true)
        };
        // A single row still takes the existing CAS path.
        if grouped { self.atomic(settle) } else { settle(self) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: usize, created: u64, message: &str) -> Record {
        serde_json::from_value(json!({
            "item":{"child":format!("child-{id}"),"parent":"parent","event_id":"turn",
                "request_key":format!("key-{id}"),"payload":{"message":message,"parent_peer":{"hostId":"fixture","harness":"fixture","nativeSessionId":"parent"}}},
            "created_at":created,"attempts":0,"ready_at":0,"finished":false,"receipt":null
        })).unwrap()
    }

    #[test]
    fn bundle_plans_keep_order_caps_and_exact_route() {
        let rows: Vec<_> = (0..25).rev().map(|id|row(id,id as u64,"x")).collect();
        let planned=plans(&rows);
        assert_eq!(planned.iter().map(|p|p.items.len()).collect::<Vec<_>>(),vec![20,5]);
        assert_eq!(planned[0].items[0].child.0,"child-0");
        assert_eq!(planned[1].items[0].child.0,"child-20");

        let rows=[row(0,0,&"x".repeat(7_000)),row(1,1,&"y".repeat(7_000)),row(2,2,"z")];
        let planned=plans(&rows);
        assert_eq!(planned.iter().map(|p|p.items.len()).collect::<Vec<_>>(),vec![1,2]);
        assert_eq!(planned[1].items[0].child.0,"child-1");

        for exclusion in ["other_peer","explicit","cloud","possible_single"] {
            let mut excluded=row(1,1,"b");
            match exclusion {
                "other_peer"=>excluded.item.payload["parent_peer"]["nativeSessionId"]=json!("other"),
                "explicit"=>excluded.item.payload["kind"]=json!("explicit_cloud_delivery"),
                "cloud"=>excluded.item.parent=SessionRef("claude-web:fixture".into()),
                _=>excluded.attempts=1,
            }
            assert_eq!(plans(&[row(0,0,"a"),excluded]).len(),2);
        }
    }

    #[test]
    fn bundle_key_is_independent_of_member_order() {
        assert_eq!(bundle_key(&["a".into(),"b".into()]),bundle_key(&["b".into(),"a".into()]));
        assert_ne!(bundle_key(&["a".into(),"b".into()]),bundle_key(&["a".into()]));
    }
}
