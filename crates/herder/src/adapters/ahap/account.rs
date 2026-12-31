//! Opt-in account heartbeat. The frame pump also sees waits on ordinary session reads.
use super::{AhapConfig, AhapError, Side};
use crate::application::coordination::{channel_store::ChannelStore, mailbox};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Read, Seek, Write},
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    thread,
    time::{Duration, Instant, UNIX_EPOCH},
};

pub(super) fn start(
    side: &Arc<Side>,
    harness: &str,
    eof: &Arc<AtomicBool>,
    deadline: Instant,
) -> Result<(), AhapError> {
    let home = std::env::home_dir().ok_or(AhapError::BeforeSend)?;
    if !harness
        .bytes()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
    {
        return Err(AhapError::Protocol);
    }
    let path = home
        .join(".local/state/agent-herder")
        .join(format!("{harness}-pace.json"));
    let sync = move |side: &Side, timeout| {
        let params = match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice::<Value>(&bytes)
                .ok()
                .map(|limits| json!({"limits":limits})),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Some(json!({})),
            Err(_) => None,
        };
        side.read(
            "accountSync",
            params.ok_or(AhapError::BeforeSend)?,
            timeout,
            None,
        )
    };
    sync(side, deadline.saturating_duration_since(Instant::now()))?;
    let (weak, eof) = (Arc::downgrade(side), eof.clone());
    thread::spawn(move || loop {
        thread::sleep(Duration::from_secs(1));
        let Some(side) = weak.upgrade() else { break };
        if eof.load(Ordering::Acquire) || !side.is_open() || side.ended() {
            break;
        }
        if sync(&side, Duration::from_secs(5)).is_err() {
            crate::qlog!("AHAP account sync failed");
        }
    });
    Ok(())
}

#[derive(PartialEq, Debug)]
struct Wait {
    reason: String,
    since: u64,
    chat: String,
    node: String,
    url: String,
}

fn owner_wait(row: &Value) -> Option<Wait> {
    let wait = row.pointer("/meta/wait").or_else(|| row.get("wait"))?;
    let reason = wait["reason"].as_str()?;
    if !matches!(reason, "captcha" | "sign_in")
        || wait["failed"] == true
        || wait["noticeReady"] == false
        || !wait["until"].is_null()
    {
        return None;
    }
    Some(Wait {
        reason: reason.into(),
        since: wait["since"].as_u64()?,
        chat: wait["chat"]
            .as_str()
            .or_else(|| row["id"].as_str())
            .unwrap_or_default()
            .into(),
        node: row["hostId"]
            .as_str()
            .or_else(|| wait["hostId"].as_str())
            .unwrap_or_default()
            .into(),
        url: wait["url"]
            .as_str()
            .or_else(|| row["meta"]["sourceRoute"].as_str())
            .unwrap_or_default()
            .into(),
    })
}

pub(super) struct Observer {
    instance: String,
    harness: String,
    display: String,
    send: Option<mpsc::SyncSender<Wait>>,
}

impl Observer {
    pub(super) fn new(config: &AhapConfig) -> Self {
        Self {
            instance: config.instance_id.clone(),
            harness: config.harness.clone(),
            display: config.harness.clone(),
            send: None,
        }
    }

    pub(super) fn observe(&mut self, result: &Value) {
        if result["harness"] == self.harness
            && result["capabilities"].is_object()
            && let Some(name) = result["name"].as_str().filter(|name| !name.is_empty())
        {
            self.display = name.into();
        }
        let rows = result.as_array().or_else(|| result["sessions"].as_array());
        let rows = rows
            .map(Vec::as_slice)
            .unwrap_or_else(|| std::slice::from_ref(result));
        for wait in rows.iter().filter_map(owner_wait) {
            let send = self.send.get_or_insert_with(|| {
                let (send, receive) = mpsc::sync_channel::<Wait>(16);
                let (instance, harness) = (self.instance.clone(), self.harness.clone());
                let display = self.display.clone();
                thread::spawn(move || {
                    let mut last = None;
                    for wait in receive {
                        let id = notice_id(&instance, &wait);
                        if last.as_ref() == Some(&id) {
                            continue;
                        }
                        match deliver(&display, &harness, &wait, &id) {
                            Ok(true) => last = Some(id),
                            Ok(false) => (),
                            Err(e) => crate::qlog!("AHAP account notice unavailable: {e}"),
                        }
                    }
                });
                send
            });
            let _ = send.try_send(wait);
        }
    }
}

fn notice_id(instance: &str, wait: &Wait) -> String {
    let key = json!([instance, wait.reason, wait.since]);
    let digest: String = Sha256::digest(key.to_string())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    format!("wait-{digest}")
}

fn message(display: &str, wait: &Wait) -> String {
    let (reason, action) = if wait.reason == "captcha" {
        ("сайт просит капчу", "пройдите её")
    } else {
        ("вышел из аккаунта", "войдите в аккаунт")
    };
    let page = if wait.url.is_empty() {
        display
    } else {
        &wait.url
    };
    let host = if wait.node.is_empty() {
        String::new()
    } else {
        format!(" на {}", wait.node)
    };
    format!("{display} приостановлен: {reason}. Откройте {page} в Chrome{host} и {action}, работа продолжится сама.")
}

#[derive(serde::Deserialize)]
#[serde(untagged)]
enum NoticeRetry {
    Deadline((usize, u64)),
    ClockUncertain {
        step: usize,
        clock_floor: u64,
        delay_ms: u64,
    },
}

fn write_receipt(receipt: &mut fs::File, record: &str) -> io::Result<()> {
    receipt.rewind()?;
    receipt.write_all(record.as_bytes())?;
    receipt.set_len(record.len() as u64)?;
    receipt.sync_all()
}

/// One locked receipt per destination. Persist the retry deadline as well as success.
fn attempt(
    path: &Path,
    clock: impl Fn() -> io::Result<u64>,
    send: impl FnOnce() -> io::Result<()>,
) -> io::Result<bool> {
    let mut receipt = fs::File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)?;
    receipt.lock()?;
    let mut data = String::new();
    receipt.read_to_string(&mut data)?;
    if data == "sent" {
        return Ok(true);
    }
    let retry: NoticeRetry = if data.is_empty() {
        NoticeRetry::Deadline((0, 0))
    } else {
        serde_json::from_str(&data)?
    };
    // Sample after obtaining the receipt lock; a waiting sibling must not
    // use a stale timestamp. Measure the backoff from failure completion.
    let now = clock()?;
    let (step, due) = match retry {
        NoticeRetry::Deadline(deadline) => deadline,
        NoticeRetry::ClockUncertain {
            step,
            clock_floor,
            delay_ms,
        } => {
            if !matches!(
                (step, delay_ms),
                (1, 30_000) | (2, 60_000) | (3, 300_000) | (3, 900_000)
            ) {
                return Err(io::Error::other("invalid account notice retry receipt"));
            }
            if now < clock_floor {
                return Ok(false);
            }
            // Only a recovered sample after the failed delivery can start a
            // complete retry interval. Never send on the recovery check.
            let record = json!([step, now.saturating_add(delay_ms)]).to_string();
            write_receipt(&mut receipt, &record)?;
            return Ok(false);
        }
    };
    if due == u64::MAX || now < due {
        return Ok(false);
    }
    let result = send();
    let record = match &result {
        Ok(()) => "sent".to_owned(),
        Err(error) => {
            let delay = [30, 60, 300, 900][step.min(3)];
            crate::qlog!("AHAP account notice failed: {error}; retry in {delay}s");
            let step = step.saturating_add(1).min(3);
            let delay_ms = delay * 1000;
            match clock() {
                Ok(completed) if completed >= now => {
                    json!([step, completed.saturating_add(delay_ms)]).to_string()
                }
                // Persist uncertainty instead of a permanent maximum
                // deadline or guessing when the failed delivery completed.
                _ => json!({"step":step,"clock_floor":now,"delay_ms":delay_ms}).to_string(),
            }
        }
    };
    write_receipt(&mut receipt, &record)?;
    Ok(result.is_ok())
}

fn deliver(display: &str, harness: &str, wait: &Wait, id: &str) -> io::Result<bool> {
    let home = std::env::home_dir().ok_or(io::ErrorKind::NotFound)?;
    let dir = home.join(".local/state/agent-herder/account-notices");
    fs::create_dir_all(&dir)?;
    // Earlier builds marked the pair together only after both succeeded.
    if dir.join(id).metadata().is_ok_and(|m| m.len() != 0) {
        return Ok(true);
    }
    let text = message(display, wait);
    let clock = || Ok(UNIX_EPOCH.elapsed().map_err(io::Error::other)?.as_millis() as u64);
    let mail = attempt(&dir.join(format!("{id}.letter")), clock, || {
        letter(harness, id, &text)
    });
    let human = attempt(&dir.join(format!("{id}.human")), clock, || {
        request(&home, harness, wait, id, &text)
    });
    let (mail, human) = (mail?, human?);
    Ok(mail && human)
}

fn letter(harness: &str, id: &str, message: &str) -> io::Result<()> {
    let store = ChannelStore::from_env().ok_or(io::ErrorKind::NotFound)?;
    let ctx = mailbox::Context::now(harness.into()).map_err(|_| io::ErrorKind::InvalidData)?;
    let letter = json!({"topic":"agent-herder","me":harness,"to":["coordinator"],"tag":"important","text":message,"nonce":id});
    mailbox::call(&store, "mailbox_post", letter, &ctx)
        .map_err(|_| io::Error::other("mailbox post failed"))?;
    Ok(())
}

fn request(home: &Path, harness: &str, wait: &Wait, id: &str, message: &str) -> io::Result<()> {
    let key = format!("{harness}::{}", wait.chat);
    let producer = crate::adapters::browser::Producer::for_target(home, &wait.node, harness, &key)
        .ok_or(io::ErrorKind::NotFound)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    if !runtime.block_on(producer.send_wait(home, harness, &key, id, message)) {
        return Err(io::Error::other("human request unconfirmed"));
    }
    Ok(())
}

#[test]
fn each_destination_backs_off_independently_across_restarts() {
    let dir = tempfile::tempdir().unwrap();
    for broken in ["letter", "human"] {
        let mut attempts = [0, 0];
        for now in [0, 1, 29, 30, 89, 90, 389, 390, 1289, 1290, 2190, 3090] {
            for (i, route) in ["letter", "human"].into_iter().enumerate() {
                let path = dir.path().join(format!("{broken}-{route}"));
                let sent = attempt(&path, || Ok(now * 1000), || {
                    attempts[i] += 1;
                    if route == broken && now < 2190 {
                        assert!([0, 30, 90, 390, 1290].contains(&now));
                        return Err(io::Error::other("offline"));
                    }
                    Ok(())
                })
                .unwrap();
                assert_eq!(sent, route != broken || now >= 2190);
            }
        }
        assert_eq!(attempts, if broken == "letter" { [6, 1] } else { [1, 6] });
    }
}

#[test]
fn retry_delay_begins_after_failed_delivery_not_before_another_destination() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notice.human");
    let now = std::cell::Cell::new(1_000u64);
    let clock = || Ok(now.get());
    // The sibling delivery advanced the clock before the human request began.
    now.set(6_000);
    assert!(!attempt(&path, clock, || {
        now.set(8_500); // response (503) only arrives after 2.5 seconds
        Err(io::Error::other("fixture rejected"))
    }).unwrap());
    for early in [31_000, 36_000, 38_499] {
        now.set(early);
        assert!(!attempt(&path, clock, || panic!("must not retry early")).unwrap());
    }
    now.set(38_500);
    assert!(attempt(&path, clock, || Ok(())).unwrap());
}

#[test]
fn uncertain_completion_clock_rearms_after_recovery_without_sending() {
    let dir = tempfile::tempdir().unwrap();
    for (i, failed_sample) in [None, Some(999)].into_iter().enumerate() {
        let path = dir.path().join(format!("notice-{i}.human"));
        let now = std::cell::Cell::new(Some(1_000u64));
        let clock = || now.get().ok_or_else(|| io::Error::other("fixture clock unavailable"));
        assert!(!attempt(&path, clock, || {
            now.set(failed_sample);
            Err(io::Error::other("fixture rejected"))
        }).unwrap());
        assert_eq!(
            serde_json::from_str::<Value>(&fs::read_to_string(&path).unwrap()).unwrap(),
            json!({"step":1,"clock_floor":1000,"delay_ms":30000})
        );
        // Each attempt opens the receipt again, including after clock recovery.
        now.set(None);
        assert!(attempt(&path, clock, || panic!("unavailable clock")).is_err());
        now.set(Some(999));
        assert!(!attempt(&path, clock, || panic!("clock precedes send")).unwrap());
        now.set(Some(100_000));
        assert!(!attempt(&path, clock, || panic!("recovery must only re-arm")).unwrap());
        assert_eq!(fs::read_to_string(&path).unwrap(), "[1,130000]");
        now.set(Some(129_999));
        assert!(!attempt(&path, clock, || panic!("must not retry early")).unwrap());
        now.set(Some(130_000));
        assert!(attempt(&path, clock, || Ok(())).unwrap());
        now.set(None);
        assert!(attempt(&path, clock, || panic!("success receipt is durable")).unwrap());
    }
}

#[test]
fn uncertain_clock_keeps_each_original_retry_interval() {
    let dir = tempfile::tempdir().unwrap();
    for (step, delay_ms) in [30_000u64, 60_000, 300_000, 900_000].into_iter().enumerate() {
        let path = dir.path().join(format!("notice-step-{step}.human"));
        fs::write(&path, json!([step,0]).to_string()).unwrap();
        let now = std::cell::Cell::new(Some(1_000u64));
        let clock = || now.get().ok_or_else(|| io::Error::other("fixture clock unavailable"));
        assert!(!attempt(&path, clock, || {
            now.set(None);
            Err(io::Error::other("fixture rejected"))
        }).unwrap());
        now.set(Some(100_000));
        assert!(!attempt(&path, clock, || panic!("recovery must only re-arm")).unwrap());
        assert_eq!(
            serde_json::from_str::<Value>(&fs::read_to_string(&path).unwrap()).unwrap(),
            json!([(step + 1).min(3),100_000 + delay_ms])
        );
    }
}

#[test]
fn saturated_retry_deadline_never_becomes_due_at_integer_maximum() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notice.human");
    let now = std::cell::Cell::new(u64::MAX - 10);
    let clock = || Ok(now.get());
    assert!(!attempt(&path, clock, || Err(io::Error::other("fixture rejected"))).unwrap());
    assert_eq!(
        serde_json::from_str::<Value>(&fs::read_to_string(&path).unwrap()).unwrap(),
        json!([1,u64::MAX])
    );
    now.set(u64::MAX);
    assert!(!attempt(&path, clock, || panic!("saturated deadline must fail closed")).unwrap());
}

#[test]
fn only_owner_waits_notify_once_per_instance_reason_and_start() {
    let mut row = json!({"meta":{"wait":{"reason":"captcha","since":9,"until":null}}});
    let mut wait = owner_wait(&row).unwrap();
    wait.node = "stand".into();
    wait.url = "https://example.org/chat".into();
    assert_eq!(message("Example", &wait), "Example приостановлен: сайт просит капчу. Откройте https://example.org/chat в Chrome на stand и пройдите её, работа продолжится сама.");
    let id = notice_id("a", &wait);
    wait.chat = "sibling".into();
    assert_eq!(id, notice_id("a", &wait));
    assert_ne!(id, notice_id("b", &wait));
    wait.since += 1;
    assert_ne!(id, notice_id("a", &wait));
    row["meta"]["wait"]["reason"] = json!("sign_in");
    assert_ne!(id, notice_id("a", &owner_wait(&row).unwrap()));
    for reason in ["pace", "refused"] {
        row["meta"]["wait"]["reason"] = json!(reason);
        assert!(owner_wait(&row).is_none());
    }
}
