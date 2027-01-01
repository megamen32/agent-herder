use super::*;
use herder::application::coordination::{
    channel::{Outcome, key_hash},
    first_answer,
    mailbox_choice::{
        Action::HandOver,
        live::{self, Arm},
    },
};
pub use live::remember;
use std::{fs, io, os::unix::fs::DirBuilderExt, path::Path};

// Reuse the status check that already decides whether first_answer can try.
pub(super) fn refresh(store: &ChannelStore, session: &str, status: Option<&Value>) {
    let section = mailbox_cold::settings().unwrap_or_default();
    let cfg = &section["hand_over"];
    if cfg["share"].as_u64().unwrap_or_default() == 0 {
        return;
    }
    let path = store.root().join(".observations").join(key_hash(session));
    // A status refresh must not extend the lifetime of the original cut.
    let Ok(observed) = fs::metadata(&path).and_then(|m| m.modified()) else {
        return;
    };
    let Some(bytes) = live::recent(&path) else {
        return;
    };
    let Ok(mut row) = serde_json::from_slice::<Value>(&bytes) else {
        return;
    };
    let Some(status) = status else {
        let _ = fs::remove_file(path);
        return;
    };
    for field in ["status", "status_authoritative", "lastActivityAt"] {
        row[field] = status[field].clone();
    }
    let _ = live::write_observation(store, cfg, session, &row, observed);
}

type Create = Arc<dyn Fn(String, String, String) -> BoxFuture<'static, Value> + Send + Sync>;
#[derive(Clone)]
pub struct Trial {
    pub settings: Arc<dyn Fn() -> Value + Send + Sync>,
    /// Reads the chat as it is now and so renews its stored observation.
    pub look: LimitRead,
    /// The plain status, much cheaper than a look, for a chat without an observation.
    pub status: LimitRead,
    pub create: Create,
}

impl Waker {
    pub fn experiment(mut self, trial: Trial) -> Self {
        self.trial = Some(trial);
        self
    }
}

pub(super) fn production(owners: Arc<Owners>, look: LimitRead) -> Trial {
    let asked = owners.clone();
    Trial {
        look,
        status: Arc::new(move |session| Box::pin(asked.clone().status(session, json!({})))),
        settings: Arc::new(|| mailbox_cold::settings().unwrap_or_default()),
        create: Arc::new(move |session, key, prompt| {
            let owners = owners.clone();
            Box::pin(async move {
                let args = json!({"parent":session,"request_key":key,
                    "prompt":prompt,"on_complete":"none"});
                owners.create_child(args).await
                    .unwrap_or_else(|why| json!({"outcome":"not_created","reason":why}))
            })
        }),
    }
}

fn alert(store: &ChannelStore, due: &TopicWake, key: &str) {
    let Ok(ctx) = Context::now("wake-alert".into()) else {
        return;
    };
    let notice = json!({"topic":"agent-herder","me":"herder","to":["agent-herder-chats"],
        "tag":"important","nonce":key,"text":format!("Session creation unknown for {} in {} through #{}. Check the creation receipt before any delivery. Neither chat will be retried.",due.wake.member,due.topic,due.wake.up_to)});
    if mailbox::call(store, "mailbox_post", notice, &ctx).is_err() {
        herder::qlog!("mailbox handover alert failed key={key}");
    }
}

// One lock across topics, held only for the local reservation. An interrupted
// attempt consumes a slot and remains unknown even after rollback or restart.
fn reserve(dir: &Path, key: &str, day: i64, choose: impl FnOnce(u64) -> Arm) -> io::Result<Arm> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    let lock = fs::File::open(dir)?;
    lock.lock()?;
    if dir.join(key).try_exists()? {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    let daily = dir.join(day.to_string());
    fs::create_dir_all(&daily)?;
    let count = fs::read_dir(&daily)?.collect::<io::Result<Vec<_>>>()?.len();
    let arm = choose(count as u64);
    if arm == Arm::Fresh {
        fs::File::create_new(daily.join(key))?;
        fs::File::create_new(dir.join(key))?.sync_all()?;
        lock.sync_all()?;
    }
    Ok(arm)
}

impl Trial {
    pub(super) async fn run(
        &self,
        store: &ChannelStore,
        due: &TopicWake,
        args: &Value,
        now: i64,
        refusals: usize,
    ) -> Option<bool> {
        let session = args["session_ref"].as_str()?;
        let wake = &due.wake;
        let key = format!("fresh-{}", mailbox_wake::request_key(due, 0));
        let dir = store.root().join(".hand-over");
        let receipt = dir.join(&key);
        if receipt.exists() {
            let created = fs::read_to_string(&receipt).unwrap_or_default();
            if created.is_empty() {
                alert(store, due, &key);
            }
            return Some(!created.is_empty());
        }
        let section = (self.settings)();
        let cfg = &section["hand_over"];
        if refusals != 0 || wake.waits.is_some() || cfg["share"].as_u64().unwrap_or_default() == 0 {
            return None;
        }
        let path = store.topic_path(&due.topic)?;
        let channel = store.read(&path).ok()?;
        if channel.refused.contains_key(&wake.member)
            || wake
                .letters
                .iter()
                .any(|p| first_answer::is_answered(&channel, p.seq))
        {
            return None;
        }
        let stored = || -> Value {
            live::recent(&store.root().join(".observations").join(key_hash(session)))
                .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                .unwrap_or_default()
        };
        // The stored observation dates from just after the previous letter: the chat was
        // at work on it then, and the cut lacks that turn. Whether it still works is for
        // a second look to tell, which only a likely handover pays for.
        let mut row = stored();
        row["status"] = json!("idle");
        row["status_authoritative"] = Value::Null;
        let catalog = live::load_prices(store);
        let mut price = live::estimate(&section, &catalog, &row, now);
        // Without an observation the plain status tells whether the chat is cold at all.
        let look = if row["meta"]["contextTokens"].is_null() {
            let status = (self.status)(session.to_owned()).await.unwrap_or_default();
            live::is_cold(&section, &status, now)
        } else {
            price.action == HandOver
        };
        if look {
            let seen = (self.look)(session.to_owned()).await;
            row = if seen.is_some() {
                stored()
            } else {
                Value::Null
            };
            price = live::estimate(&section, &catalog, &row, now);
        }
        let day = now.div_euclid(86400000);
        let choose = |count| {
            live::decide(
                &price.action,
                cfg,
                &wake.member,
                count,
                &due.topic,
                wake.up_to,
            )
        };
        let arm = match reserve(&dir, &key, day, choose) {
            Ok(arm) => arm,
            Err(_) if receipt.exists() => return Some(false),
            Err(_) => return None,
        };
        let letters = wake.letters.iter().map(|p| p.seq).collect::<Vec<_>>();
        let mut fresh = None;
        let mut result = "old";
        // Why no chat came of it, for the journal line.
        let mut why = None;
        if arm == Arm::Fresh {
            let details = wake.letters.iter().map(|p| json!({"number":p.seq,"id":p.id,"nonce":p.nonce,"from":p.from,"text":p.text})).collect::<Vec<_>>();
            let prompt = format!(
                "Act for {} in mailbox topic {}. Use your own distinct mailbox name {key}; do not rebind the original member. Check current state first: this cut may be stale. Answer each sender by mailbox_post with replyTo set to its letter number. Only if the cut lacks information, send one question letter (tag question) to {}. Finish with a separate report letter (tag report, no replyTo) to {} saying what you did.\nLetters:\n{}\nCut:\n{}",
                wake.member,
                due.topic,
                wake.member,
                wake.member,
                json!(details),
                row["meta"]["cut"].as_str().unwrap_or_default()
            );
            let reply = (self.create)(session.into(), key.clone(), prompt).await;
            fresh = reply["create"]["session_ref"]
                .as_str()
                .or_else(|| reply["session_ref"].as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            if fresh.is_none() {
                why = reply["reason"].as_str().or_else(|| reply["code"].as_str()).map(str::to_owned);
            }
            if let Some(id) = &fresh {
                result = "created";
                let _ = fs::write(&receipt, id);
            } else if reply["outcome"] == "not_created"
                || reply["effect"] == "none"
                || reply["create"]["effect"] == "none"
            {
                result = "not_created";
                let _ = fs::remove_file(&receipt);
                let _ = fs::remove_file(dir.join(day.to_string()).join(&key));
            } else {
                result = "unknown";
                alert(store, due, &key);
            }
        }
        let mut line =
            json!({"type":"handover","from":wake.member,"letters":letters,"arm":format!("{arm:?}"),
            "old":price.old,"new":price.new,"session":fresh,"outcome":result,"atMs":now});
        if let Some(why) = why {
            line["why"] = json!(why);
        }
        let line = line.to_string();
        herder::qlog!("mailbox topic={} {line}", due.topic);
        if store
            .transact(&path, |_| Outcome {
                line: Some(line.clone()),
                result: (),
            })
            .is_err()
        {
            herder::qlog!("mailbox decision write failed key={key}");
        }
        match result {
            "created" => Some(true),
            "unknown" => Some(false),
            _ => None,
        }
    }
}
