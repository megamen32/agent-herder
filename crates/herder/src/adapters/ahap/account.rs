//! Opt-in account heartbeat. The frame pump also sees waits on ordinary session reads.
use super::{AhapConfig, AhapError, Side};
use crate::application::coordination::{channel_store::ChannelStore, mailbox};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs, io,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    thread,
    time::{Duration, Instant},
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
        node: row["hostId"].as_str().unwrap_or_default().into(),
    })
}

pub(super) struct Observer {
    instance: String,
    harness: String,
    send: Option<mpsc::SyncSender<Wait>>,
}

impl Observer {
    pub(super) fn new(config: &AhapConfig) -> Self {
        Self {
            instance: config.instance_id.clone(),
            harness: config.harness.clone(),
            send: None,
        }
    }

    pub(super) fn observe(&mut self, result: &Value) {
        let rows = result.as_array().or_else(|| result["sessions"].as_array());
        let rows = rows
            .map(Vec::as_slice)
            .unwrap_or_else(|| std::slice::from_ref(result));
        for wait in rows.iter().filter_map(owner_wait) {
            let send = self.send.get_or_insert_with(|| {
                let (send, receive) = mpsc::sync_channel::<Wait>(16);
                let (instance, harness) = (self.instance.clone(), self.harness.clone());
                thread::spawn(move || {
                    let mut last = None;
                    for wait in receive {
                        let id = notice_id(&instance, &wait);
                        if last.as_ref() == Some(&id) {
                            continue;
                        }
                        match deliver(&instance, &harness, &wait, &id) {
                            Ok(()) => last = Some(id),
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
    let digest: String = Sha256::digest(key.to_string()).iter().map(|b| format!("{b:02x}")).collect();
    format!("wait-{digest}")
}

fn deliver(instance: &str, harness: &str, wait: &Wait, id: &str) -> io::Result<()> {
    let home = std::env::home_dir().ok_or(io::ErrorKind::NotFound)?;
    let dir = home.join(".local/state/agent-herder/account-notices");
    fs::create_dir_all(&dir)?;
    let receipt = fs::File::options()
        .create(true)
        .append(true)
        .open(dir.join(id))?;
    receipt.lock()?;
    if receipt.metadata()?.len() != 0 {
        return Ok(());
    }
    let action = if wait.reason == "captcha" {
        "пройдите капчу"
    } else {
        "войдите в аккаунт"
    };
    let message = format!("Работа {instance} приостановлена. Откройте вкладку {harness} и {action}. Работа продолжится автоматически.");
    let store = ChannelStore::from_env().ok_or(io::ErrorKind::NotFound)?;
    let ctx = mailbox::Context::now(harness.into()).map_err(|_| io::ErrorKind::InvalidData)?;
    let letter = json!({"topic":"agent-herder","me":harness,"to":["coordinator"],"tag":"important","text":message,"nonce":id});
    mailbox::call(&store, "mailbox_post", letter, &ctx)
        .map_err(|_| io::Error::other("mailbox post failed"))?;
    request(&home, harness, wait, id, &message)?;
    receipt.set_len(1)?;
    receipt.sync_all()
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
fn only_owner_waits_notify_once_per_instance_reason_and_start() {
    let mut row = json!({"meta":{"wait":{"reason":"captcha","since":9,"until":null}}});
    let mut wait = owner_wait(&row).unwrap();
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
