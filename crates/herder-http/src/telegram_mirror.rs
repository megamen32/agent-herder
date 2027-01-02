//! One independent loop per topic; the poller only writes the durable inbox.
mod api;
mod groups;
mod legacy_session;
mod notices;
use crate::mailbox::Owners;
use api::{Bot, NO_TOPIC};
use herder::application::{coordination::{channel::OUTCOME_UNKNOWN, channel_store::ChannelStore}, session_mirror::*};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs,
    io::{self, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::time::{Instant, sleep, timeout};

#[derive(Deserialize, PartialEq, Clone)]
struct Settings {
    owner: i64,
    token_file: PathBuf,
    poll_seconds: u64,
    letters: bool,
    sessions: Vec<Session>,
    #[serde(default)]
    notices: bool,
    #[serde(default)]
    notice_store: Option<PathBuf>,
}
fn load(root: &Path) -> io::Result<Option<(Settings, String)>> {
    let bytes = match fs::read(root.join("telegram-mirror.json")) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        other => other?,
    };
    let v: Value = serde_json::from_slice(&bytes)?;
    if v["enabled"] == false {
        return Ok(None);
    }
    let invalid = || io::Error::from(io::ErrorKind::InvalidData);
    if v["enabled"] != true {
        return Err(invalid());
    }
    let s: Settings = serde_json::from_value(v)?;
    let mut seen = std::collections::HashSet::new();
    if s.owner <= 0
        || s.poll_seconds == 0
        || s.sessions.iter().any(|x| {
            x.title.trim().is_empty()
                || x.title.chars().count() > 128
                || x.session_ref.is_empty()
                || !seen.insert(&x.session_ref)
        })
        || !s.token_file.is_absolute()
        || (s.notices && s.notice_store.as_ref().is_none_or(|path| !path.is_absolute()))
        || fs::metadata(&s.token_file)?.permissions().mode() & 0o7777 != 0o600
    {
        return Err(invalid());
    }
    let token = fs::read_to_string(&s.token_file)?.trim().to_owned();
    if !token.split_once(':').is_some_and(|(id, key)| {
        id.parse::<u64>().is_ok()
            && !key.is_empty()
            && key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
    }) {
        return Err(invalid());
    }
    Ok(Some((s, token)))
}

#[derive(Default, Serialize, Deserialize, Clone)]
struct State {
    #[serde(default)]
    groups: Vec<groups::Group>,
    #[serde(default)]
    menus: Vec<groups::Menu>,
    bot: String,
    owner: i64,
    offset: i64,
    received: i64,
    topics: Vec<Topic>,
    pending: Vec<Pending>,
}
#[derive(Serialize, Deserialize, Clone)]
struct Pending {
    id: i64,
    session: String,
    message: Value,
    started: bool,
    #[serde(default)]
    blocked: bool,
    #[serde(default)]
    transcript: Option<String>,
    #[serde(default)]
    transcript_echoed: bool,
}
struct Store {
    path: PathBuf,
    data: Mutex<State>,
    wake: tokio::sync::Notify,
}
impl Store {
    fn get(&self) -> State {
        self.data.lock().unwrap().clone()
    }
    fn save(&self, change: impl FnOnce(&mut State)) -> io::Result<()> {
        let mut current = self.data.lock().unwrap();
        let mut next = current.clone();
        change(&mut next);
        let tmp = self.path.with_extension("tmp");
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(&serde_json::to_vec(&next)?)?;
        f.sync_all()?;
        fs::rename(tmp, &self.path)?;
        *current = next;
        Ok(())
    }
    fn topic(&self, key: &str) -> Option<Topic> {
        self.get().topics.into_iter().find(|t| t.session_ref == key)
    }
    fn update(&self, t: &Topic) -> io::Result<()> {
        self.save(|s| {
            if !t.place.private && !s.topics.iter().any(|v| v.session_ref == t.session_ref && v.place == t.place) { return; }
            s.topics.retain(|x| x.session_ref != t.session_ref);
            s.topics.push(t.clone());
        })
    }
}

pub fn spawn(owners: Owners) {
    let Some(root) = ChannelStore::from_env().map(|store| store.root().to_owned()) else {
        return;
    };
    let owners = Arc::new(owners);
    tokio::spawn(run(
        root,
        "https://api.telegram.org".into(),
        move |tool, args: Value| {
            let owners = owners.clone();
            async move {
                if tool == "deliver_message" {
                    owners.deliver(args).await
                } else if tool == "session_display" {
                    let reference = args["session_ref"].as_str().unwrap_or_default();
                    Ok(json!(owners.session_display(reference).await))
                } else if tool == "session_create" {
                    owners.create_child(args).await
                } else {
                    owners
                        .read(
                            tool,
                            args["session_ref"].as_str().unwrap_or_default(),
                            json!({"last":args["last"]}),
                        )
                        .await
                        .ok_or_else(|| "read failed".to_string())
                }
            }
        },
    ));
}

pub async fn run<F, R>(root: PathBuf, base: String, call: F)
where
    F: Fn(&'static str, Value) -> R + Sync,
    R: Future<Output = Result<Value, String>> + Send,
{
    let mut active: Option<(Settings, String)> = None;
    let mut broken = false;
    loop {
        let watch = async {
            loop {
                match load(&root) {
                    Ok(settings) => {
                        broken = false;
                        if settings != active {
                            return settings;
                        }
                    }
                    Err(_) => {
                        if !broken {
                            herder::qlog!("telegram mirror: invalid settings");
                            broken = true;
                        }
                    }
                }
                sleep(Duration::from_secs(2)).await;
            }
        };
        let work = async {
            let Some((settings, token)) = &active else {
                return std::future::pending().await;
            };
            if settings.sessions.is_empty() && !settings.notices {
                return std::future::pending().await;
            }
            let path = root.join("telegram-mirror-state.json");
            let mut state: State = match fs::read(&path) {
                Ok(bytes) => serde_json::from_slice(&bytes)?,
                Err(e) if e.kind() == io::ErrorKind::NotFound => State::default(),
                Err(e) => return Err(e),
            };
            let id = token.split_once(':').unwrap().0;
            if state.bot != id || state.owner != settings.owner {
                state = State {
                    bot: id.into(),
                    owner: settings.owner,
                    ..State::default()
                };
            }
            let store = Store {
                path,
                data: Mutex::new(state),
                wake: Default::default(),
            };
            let bot = Bot {
                conflict: Mutex::new(None),
                base: base.clone(),
                token: token.clone(),
                client: reqwest::Client::builder()
                    .timeout(Duration::from_secs(65))
                    .build()
                    .map_err(|_| io::ErrorKind::Other)?,
                channels: root.clone(),
            };
            let jobs = settings
                .sessions
                .iter()
                .map(|x| worker(&bot, &store, settings, x, &call));
            tokio::select! {v=poll(&bot,&store,settings,&call)=>v,v=groups::workers(&bot,&store,settings,&call)=>v,v=notices::worker(&bot,settings,&call)=>v,v=futures_util::future::try_join_all(jobs)=>v.map(drop)}
        };
        tokio::select! {new=watch=>active=new,_=work=>{herder::qlog!("telegram mirror: worker stopped");sleep(Duration::from_secs(5)).await;}}
    }
}

async fn poll<F, R>(bot: &Bot, store: &Store, s: &Settings, call: &F) -> io::Result<()>
where
    F: Fn(&'static str, Value) -> R,
    R: Future<Output = Result<Value, String>>,
{
    let mut username = None;
    loop {
        let offset = store.get().received;
        let Ok(updates) = bot
            .call(
                "getUpdates",
                json!({"offset":offset,"timeout":50,"allowed_updates":["message","callback_query","my_chat_member"]}),
            )
            .await
        else {
            sleep(Duration::from_secs(5)).await;
            continue;
        };
        for u in updates.as_array().into_iter().flatten() {
            let Some(id) = u["update_id"].as_i64() else {
                continue;
            };
            if id < store.get().received {
                continue;
            }
            if s.notices && notices::handle_update(bot, s, u).await? {
                store.save(|st| st.received = id + 1)?;
                continue;
            }
            let m = &u["message"];
            let place = Place {
                chat: m["chat"]["id"].as_i64().unwrap_or_default(),
                topic: m["message_thread_id"].as_i64(),
                private: m["chat"]["type"] == "private",
            };
            let mut pending = None;
            if !place.private {
                pending = groups::handle(bot,store,s,u,&mut username,call).await?;
            } else if allowed(place, m, s.owner, Access::Closed)
                && m["message_id"].is_i64()
                && m["forum_topic_created"].is_null()
            {
                let state = store.get();
                let target = route(place, &s.sessions, &state.topics);
                if let Some(x) = target {
                    pending = Some(Pending {
                        id,
                        session: x.session_ref.clone(),
                        message: m.clone(),
                        started: false,
                        blocked: false,
                        transcript: None,
                        transcript_echoed: false,
                    });
                } else {
                    let links = futures_util::future::join_all(s.sessions.iter()
                        .map(|session| display_link(call, &session.session_ref))).await;
                    let _ = bot.call("sendMessage", topic_menu(place, &links)).await;
                }
            }
            // Telegram may discard the update only after its delivery job is on disk.
            store.save(|st| {
                if let Some(p) = pending {
                    st.pending.push(p);
                }
                st.received = id + 1;
                if st.pending.is_empty() {
                    st.offset = st.received;
                }
            })?;
            store.wake.notify_waiters();
        }
    }
}

fn session_button(link: Value) -> Option<Value> {
    let (label, url) = (link["label"].as_str()?, link["url"].as_str()?);
    Some(json!({"text":label,"url":url}))
}

async fn display_link<F, R>(call: &F, reference: &str) -> Option<herder::session_link::SessionLink>
where
    F: Fn(&'static str, Value) -> R,
    R: Future<Output = Result<Value, String>>,
{
    let value = timeout(Duration::from_secs(3), call("session_display", json!({"session_ref":reference})))
        .await.ok()?.ok()?;
    serde_json::from_value(value).ok()
}

fn topic_menu(place: Place, links: &[Option<herder::session_link::SessionLink>]) -> Value {
    let keyboard: Vec<_> = links.iter().flatten()
        .filter_map(|link| session_button(json!(link)).map(|button| vec![button])).collect();
    let mut args = json!({"chat_id":place.chat,"message_thread_id":place.topic,
        "text":if keyboard.is_empty() {"Откройте нужную тему Telegram. Ссылки на сессии пока недоступны."}
        else {"Откройте нужную тему Telegram или сессию в Пастухе."}});
    if !keyboard.is_empty() {
        args["reply_markup"] = json!({"inline_keyboard":keyboard});
    }
    args
}

#[cfg(test)]
#[test]
fn topic_menu_shows_links_not_old_session_names() {
    use herder::session_link::{SessionRoute, session_link};
    let place = Place { chat: 1, topic: None, private: true };
    let link = session_link("https://herder.example", "codex", "thread", SessionRoute::Reference("session:a"));
    assert_eq!(topic_menu(place, &[None, link])["reply_markup"]["inline_keyboard"],
        json!([[{"text":"codex/thread","url":"https://herder.example/#/session/session%3Aa"}]]));
    assert!(topic_menu(place, &[None])["reply_markup"].is_null());
}

async fn open_topic(bot: &Bot, s: &Settings, x: &Session) -> Place {
    loop {
        let args = json!({"chat_id":s.owner,"name":x.title});
        if let Ok(v) = bot.call("createForumTopic", args).await
            && let Some(id) = v["message_thread_id"].as_i64()
        {
            return Place { chat: s.owner, topic: Some(id), private: true };
        }
        sleep(Duration::from_secs(10)).await;
    }
}

/// Gives one Telegram message to its session. A request key is never sent twice, so
/// after an unknown outcome or a restart the same key asks again, and the room is read.
async fn hand_over<F, R>(bot: &Bot, store: &Store, t: &Topic, p: &Pending, body: &str, call: &F) -> Result<Option<String>, String>
where
    F: Fn(&'static str, Value) -> R,
    R: Future<Output = Result<Value, String>>,
{
    let unknown = || Err(OUTCOME_UNKNOWN.to_owned());
    let id = p.message["message_id"].as_i64().unwrap_or_default();
    if !p.started {
        bot.react(t.place, id, "👀").await;
    }
    let files = match bot.files(&p.message).await {
        Ok(files) => files,
        Err(_) if p.started => return unknown(),
        Err(reason) => return Err(reason.into()),
    };
    let args = json!({
        "session_ref":t.session_ref,"mode":"queue",
        "message":body,
        "attachments":files,
        "request_key":format!("telegram-{}-{}-{id}",store.get().bot,t.place.chat)
    });
    let saved = store.save(|st| {
        if let Some(item) = st.pending.iter_mut().find(|item| item.id == p.id) {
            item.started = true;
        }
    });
    if saved.is_err() {
        return unknown();
    }
    let begun = Instant::now();
    let mut tries = 0;
    loop {
        let sent = timeout(Duration::from_secs(180), call("deliver_message", args.clone()))
            .await
            .unwrap_or_else(|_| Err(OUTCOME_UNKNOWN.to_owned()))
            .and_then(|v| receipt(&v));
        tries += 1;
        match sent {
            Err(reason) if reason == OUTCOME_UNKNOWN => {
                let page = timeout(
                    Duration::from_secs(30),
                    call("session_messages", json!({"session_ref":t.session_ref,"last":20})),
                )
                .await;
                let read = matches!(page, Ok(Ok(_)));
                if let Ok(Ok(v)) = page && let Some(native) = landed(t, &v["page"], body) {
                    return Ok(Some(native));
                }
                if !keep_looking(begun.elapsed(), read) {
                    return Err(reason);
                }
            }
            Err(reason) if try_again(&reason, tries) => {}
            sent => return sent,
        }
        sleep(Duration::from_secs(5)).await;
    }
}

async fn worker<F, R>(
    bot: &Bot,
    store: &Store,
    s: &Settings,
    x: &Session,
    call: &F,
) -> io::Result<()>
where
    F: Fn(&'static str, Value) -> R,
    R: Future<Output = Result<Value, String>>,
{
    let key = &x.session_ref;
    let mut t = match store.topic(key) {
        Some(t) if t.place.private == s.sessions.contains(x) => t,
        Some(_) => return Ok(()),
        None if !s.sessions.contains(x) => return Ok(()),
        None => {
            let place = open_topic(bot, s, x).await;
            let t = Topic { session_ref: key.clone(), place, ..Default::default() };
            store.update(&t)?;
            t
        }
    };
    let mut before: Option<Newest> = None;
    let mut due = Instant::now();
    loop {
        let wake = store.wake.notified();
        if t.last.is_some()
            && let Some(p) = store.get().pending.into_iter().find(|p| p.session == *key && !p.blocked)
        {
            let mut p = p;
            let m = &p.message;
            let id = m["message_id"].as_i64().unwrap();
            let mut enriched = m.clone();
            if api::has_transcription_media(m) {
                let text = match p.transcript.clone() {
                    Some(text) => Ok(text),
                    None => bot.media_text(m).await.and_then(|text| text.ok_or_else(|| "Не удалось получить текст записи: попробуйте отправить её ещё раз.".to_owned())),
                };
                let text = match text {
                    Ok(text) => text,
                    Err(reason) => {
                        store.save(|st| st.pending.retain(|item| item.id != p.id))?;
                        let _ = bot.reply(t.place, &reason, Some(id)).await;
                        continue;
                    }
                };
                if p.transcript.is_none() {
                    store.save(|st| {
                        if let Some(item) = st.pending.iter_mut().find(|item| item.id == p.id) {
                            item.transcript = Some(text.clone());
                        }
                    })?;
                    p.transcript = Some(text.clone());
                }
                enriched["transcript"] = json!(text);
                if !p.transcript_echoed {
                    store.save(|st| {
                        if let Some(item) = st.pending.iter_mut().find(|item| item.id == p.id) {
                            item.transcript_echoed = true;
                        }
                    })?;
                    let _ = bot.reply(t.place, &format!("Услышал: {text}"), Some(id)).await;
                }
            }
            let body = if t.place.private {message(&t,&enriched)} else {groups::body(&t,&enriched)};
            let body = if body.is_empty() {"📎".to_owned()} else {body};
            let outcome = hand_over(bot, store, &t, &p, &body, call).await;
            let unknown = matches!(&outcome, Err(e) if e == OUTCOME_UNKNOWN);
            let notice = match outcome {
                Ok(native) => {
                    t.record_delivery(Pair {
                        telegram: id,
                        text: native.is_none().then_some(body),
                        native,
                    });
                    None
                }
                Err(e) if e == OUTCOME_UNKNOWN => {
                    // It may still show up in the room: then it is no news here.
                    t.record(Pair { telegram: id, native: None, text: Some(body) });
                    Some("Неизвестно, доставлено ли сообщение. Повторять не буду.".to_string())
                }
                Err(e) if e.starts_with("Не отправлено") || e.starts_with("Этот тип") => {
                    Some(e)
                }
                Err(e) => Some(format!("Не отправлено: сессия отклонила запрос ({e}).")),
            };
            store.save(|st| {
                if unknown {
                    if let Some(item) = st.pending.iter_mut().find(|item| item.id == p.id) {
                        item.blocked = true;
                    }
                }
                st.pending.retain(|item| item.id != p.id || unknown);
                st.offset = st.pending.first().map_or(st.received, |p| p.id);
                if let Some(topic) = st.topics.iter_mut().find(|v| v.session_ref == *key && v.place == t.place) {
                    *topic = t.clone();
                }
            })?;
            if let Some(text) = notice {
                if !t.place.private || api::has_transcription_media(m) {
                    let _ = bot.reply(t.place, &text, Some(id)).await;
                } else {
                    let _ = bot.send(t.place, &text).await;
                }
            } else {
                bot.react(t.place, id, "👌").await;
            }
            continue;
        }
        if due <= Instant::now() {
            for last in [20, 100] {
                let Ok(Ok(v)) = timeout(
                    Duration::from_secs(30),
                    call("session_messages", json!({"session_ref":key,"last":last})),
                )
                .await
                else {
                    break;
                };
                let page = &v["page"];
                crate::dot_questions::record(key, page);
                let Some(plan) = plan_history(&t, page, s.letters, last == 100, before.as_ref()) else {
                    continue;
                };
                before = newest(page);
                if let Some(reset) = plan.reset {
                    t = reset;
                    store.update(&t)?;
                }
                for (id, text) in plan.rows {
                    if !t.place.private && let Some(row) = page["messages"].as_array().and_then(|a| a.iter().find(|r| r["id"] == id && r["role"] == "user")) {
                        t.advance_group_user(id, row["text"].as_str().unwrap_or_default(), s.letters);
                        store.update(&t)?;
                        continue;
                    }
                    if text.is_empty() {
                        if t.place.private {
                            let row = page["messages"].as_array().and_then(|a| a.iter().find(|r| r["id"] == id));
                            if let Some(text) = row.and_then(|row| row["text"].as_str()) {
                                recognise(&mut t, &id, text);
                            }
                        }
                    } else if t.place.private || t.reply_to.is_some_and(|id| id > 0) {
                        let ids = match bot.reply(t.place, &text,t.reply_to).await {
                            Ok(ids) => ids,
                            Err(code @ (403 | NO_TOPIC)) if !t.place.private => {
                                let here = t.place;
                                groups::pause(store, |p| p == here || (code == 403 && p.chat == here.chat), true)?;
                                return Ok(());
                            }
                            Err(NO_TOPIC) => {
                                t.place = open_topic(bot, s, x).await;
                                store.update(&t)?;
                                break;
                            }
                            // The owner stopped the bot: the message waits for them.
                            Err(403) => break,
                            Err(400) if !t.place.private => {
                                // The reply was refused, so the group may have
                                // deleted its target. Do not carry it forward.
                                t.reply_to = None;
                                vec![]
                            }
                            Err(code) => {
                                herder::qlog!("telegram mirror: a message was refused with {code}, going on");
                                vec![]
                            }
                        };
                        for telegram in ids {
                            t.record(Pair {
                                telegram,
                                native: Some(id.clone()),
                                text: None,
                            });
                        }
                    }
                    t.last = Some(id);
                    store.update(&t)?;
                }
                break;
            }
            due = Instant::now() + Duration::from_secs(s.poll_seconds);
            continue;
        }
        tokio::select! {_=wake=>{},_=tokio::time::sleep_until(due)=>{}}
    }
}
