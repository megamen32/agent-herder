use super::*;
use futures_util::{StreamExt, stream::FuturesUnordered};

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Group {
    place: Place,
    parent: String,
    child: String,
    all: bool,
    paused: bool,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Menu {
    place: Place,
    message: i64,
    parents: Vec<String>,
    /// The session the owner tapped; `link` works on it until the group has its chain.
    #[serde(default)]
    pick: Option<Pick>,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct Pick {
    choice: usize,
    /// The group's name, for the first message of the chain.
    group: String,
    attempt: u32,
}

/// A busy session starts a chain only after minutes, so the same request is asked again this long.
const ATTEMPT: Duration = Duration::from_secs(180);
const ATTEMPTS: u32 = 3;

#[derive(Debug, PartialEq)]
enum Next {
    Ask,
    /// The request came to nothing: a new one with its own key.
    Anew,
    GiveUp,
}

fn next(attempt: u32, waited: Duration) -> Next {
    match (waited < ATTEMPT, attempt + 1 < ATTEMPTS) {
        (true, _) => Next::Ask,
        (false, true) => Next::Anew,
        (false, false) => Next::GiveUp,
    }
}

fn active(g: &Group, s: &Settings) -> bool {
    !g.paused
        && s.sessions.iter().any(|x| x.session_ref == g.parent)
        && !s.sessions.iter().any(|x| x.session_ref == g.child)
}

pub(super) async fn workers<F, R>(
    bot: &Bot,
    store: &Store,
    s: &Settings,
    call: &F,
) -> io::Result<()>
where
    F: Fn(&'static str, Value) -> R,
    R: Future<Output = Result<Value, String>>,
{
    let mut running = std::collections::HashSet::new();
    let mut jobs = FuturesUnordered::new();
    let mut linking = std::collections::HashSet::new();
    let mut links = FuturesUnordered::new();
    loop {
        let wake = store.wake.notified();
        for menu in store.get().menus.into_iter().filter(|m| m.pick.is_some()) {
            let key = (menu.place.chat, menu.place.topic, menu.message);
            if linking.insert(key) {
                links.push(async move { (key, link(bot, store, s, menu, call).await) });
            }
        }
        for g in store.get().groups.into_iter().filter(|g| active(g, s)) {
            if !running.insert(g.child.clone()) {
                continue;
            }
            jobs.push(async move {
                let session = Session { session_ref: g.child.clone(), title: String::new() };
                let changed = async {
                    loop {
                        let wake = store.wake.notified();
                        if !store.get().groups.iter().any(|v| {
                            v.child == g.child && v.place == g.place && active(v, s)
                        }) { return; }
                        wake.await;
                    }
                };
                let result = tokio::select! {
                    biased;
                    _ = changed => Ok(()),
                    r = worker(bot, store, s, &session, call) => r,
                };
                (g.child, result)
            });
        }
        tokio::select! {_=wake=>{},Some((key,result))=jobs.next(),if !jobs.is_empty()=>{result?;running.remove(&key);},Some((key,result))=links.next(),if !links.is_empty()=>{result?;linking.remove(&key);}}
    }
}

/// `gone`: which places the news is about, a whole chat or one deleted topic.
pub(super) fn pause(store: &Store, gone: impl Fn(Place) -> bool, paused: bool) -> io::Result<()> {
    store.save(|st| {
        let mut changed = false;
        for g in st.groups.iter_mut().filter(|g| gone(g.place)) {
            changed |= g.paused != paused;
            g.paused = paused;
        }
        if changed && paused {
            herder::qlog!("telegram mirror: a group is unavailable, delivery paused");
        }
    })?;
    store.wake.notify_waiters();
    Ok(())
}

fn place(m: &Value) -> Option<Place> {
    let chat = &m["chat"];
    if !matches!(chat["type"].as_str(), Some("group" | "supergroup")) {
        return None;
    }
    let topic = if m["is_topic_message"] == true
        || (chat["is_forum"] == true && m["is_topic_message"].is_null())
    {
        m["message_thread_id"].as_i64()
    } else {
        None
    };
    Some(Place {
        chat: chat["id"].as_i64().filter(|id| *id < 0)?,
        topic,
        private: false,
    })
}

pub(super) fn body(t: &Topic, m: &Value) -> String {
    let name = ["first_name", "last_name"]
        .iter()
        .filter_map(|k| m["from"][*k].as_str())
        .collect::<Vec<_>>()
        .join(" ");
    let name = if name.is_empty() {
        m["from"]["username"].as_str().unwrap_or("Участник")
    } else {
        &name
    };
    let text = message(t, m);
    let text = if text.is_empty() { "📎" } else { &text };
    text.lines()
        .map(|line| format!("{name}: {line}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// A word to the owner. It may be lost: the command itself is done.
async fn say(bot: &Bot, p: Place, text: &str) {
    let _ = bot.send(p, text).await;
}

/// The child session a `session_create` answer names, if it names one.
fn created(answer: &Value) -> Option<&str> {
    answer["create"]["session_ref"].as_str().or(answer["session_ref"].as_str()).filter(|id| !id.is_empty())
}

/// Shows the sessions a group can be connected to. The tap on one is `connect`.
async fn offer<F, R>(bot: &Bot, store: &Store, s: &Settings, p: Place, text: &str, call: &F) -> io::Result<()>
where
    F: Fn(&'static str, Value) -> R,
    R: Future<Output = Result<Value, String>>,
{
    let links = futures_util::future::join_all(s.sessions.iter()
        .map(|session| display_link(call, &session.session_ref))).await;
    let buttons = links.iter().enumerate().map(|(i, link)| {
        let mut row = vec![json!({"text":format!("Выбрать {}", i + 1),"callback_data":format!("mirror:{i}")})];
        if let Some(button) = link.as_ref().and_then(|link| session_button(json!(link))) {
            row.push(button);
        }
        row
    }).collect::<Vec<_>>();
    let args = json!({"chat_id":p.chat,"message_thread_id":p.topic,"text":text,"reply_markup":{"inline_keyboard":buttons}});
    if let Ok(v) = bot.call("sendMessage", args).await
        && let Some(message) = v["message_id"].as_i64()
    {
        store.save(|st| {
            st.menus.retain(|v| v.place != p);
            st.menus.push(Menu {
                place: p,
                message,
                parents: s.sessions.iter().map(|x| x.session_ref.clone()).collect(),
                pick: None,
            });
        })?;
    }
    Ok(())
}

/// The bot came into the chat with this update; a change of its rights is not that.
fn joined(member: &Value) -> bool {
    let inside = |side: &str| match member[side]["status"].as_str() {
        Some("member" | "administrator") => true,
        Some("restricted") => member[side]["is_member"] == true,
        _ => false,
    };
    inside("new_chat_member") && !inside("old_chat_member")
}

/// The first message of a group's chain. A room does not show its member that a later
/// message belongs to a chain: without the word where to answer, the group hears nothing.
fn opening(title: &str) -> String {
    format!(
        "Это группа Telegram «{title}». Здесь пишут друзья владельца. Каждая строка начинается с имени автора. Не рассказывай здесь ничего личного о владельце. На каждое сообщение в этой цепочке отвечай вложенным ответом (targeted reply) на это первое сообщение: ответ в общей комнате группа не увидит. На это сообщение отвечать не нужно."
    )
}

/// A tap on a session. It is only written down here: starting the chain can take minutes,
/// and until then every other message would wait.
async fn connect(bot: &Bot, store: &Store, s: &Settings, q: &Value) -> io::Result<()> {
    let m = &q["message"];
    let Some(p) = place(m) else { return Ok(()) };
    if !allowed(p, q, s.owner, Access::Manage) {
        return Ok(());
    }
    let _ = bot.call("answerCallbackQuery", json!({"callback_query_id":q["id"]})).await;
    let st = store.get();
    let Some(menu) = st
        .menus
        .iter()
        .find(|v| v.place == p && m["message_id"] == v.message)
    else {
        return Ok(());
    };
    let Some((choice, parent)) = q["data"]
        .as_str()
        .and_then(|v| v.strip_prefix("mirror:"))
        .and_then(|v| v.parse::<usize>().ok())
        .and_then(|i| Some((i, menu.parents.get(i)?)))
    else {
        return Ok(());
    };
    let Some(chosen) = s.sessions.iter().find(|x| x.session_ref == *parent) else { return Ok(()) };
    if menu.pick.is_some() || st.groups.iter().any(|g| g.place == p) {
        return Ok(());
    }
    let group = m["chat"]["title"].as_str().unwrap_or_default().to_owned();
    store.save(|st| {
        if let Some(v) = st.menus.iter_mut().find(|v| v.place == p && v.message == menu.message) {
            v.pick = Some(Pick { choice, group, attempt: 0 });
        }
    })?;
    say(bot, p, "Подключаю группу. Это может занять несколько минут, я напишу, когда будет готово.").await;
    store.wake.notify_waiters();
    Ok(())
}

/// Starts the chain of the tapped session and connects the group to it. The same request key
/// never starts two, so it is asked again while the session is busy, also after a restart.
async fn link<F, R>(bot: &Bot, store: &Store, s: &Settings, menu: Menu, call: &F) -> io::Result<()>
where
    F: Fn(&'static str, Value) -> R,
    R: Future<Output = Result<Value, String>>,
{
    let p = menu.place;
    let Some(mut pick) = menu.pick.clone() else { return Ok(()) };
    let chosen = menu
        .parents
        .get(pick.choice)
        .and_then(|parent| s.sessions.iter().find(|x| x.session_ref == *parent));
    let forget = |st: &mut State| st.menus.retain(|v| v.place != p || v.message != menu.message);
    let Some(chosen) = chosen else { return store.save(forget) };
    let mut since = Instant::now();
    let child = loop {
        let key = format!("telegram-group-{}-{}-{}-{}-{}", store.get().bot, p.chat, menu.message, pick.choice, pick.attempt);
        let args = json!({"parent":chosen.session_ref,"prompt":opening(&pick.group),"on_complete":"none","request_key":key});
        let answer = timeout(ATTEMPT, call("session_create", args)).await;
        let answer = answer.map_err(|_| "no answer in time".to_owned()).and_then(|v| v);
        // `/disconnect` or a new `/connect` took this menu away.
        if !store.get().menus.iter().any(|v| v.place == p && v.message == menu.message) {
            return Ok(());
        }
        if let Some(child) = answer.as_ref().ok().and_then(created) {
            break child.to_owned();
        }
        let why = answer.map_or_else(|e| e, |v| v["code"].as_str().unwrap_or("no code").to_owned());
        herder::qlog!("telegram mirror: a group has no session yet: {why}");
        match next(pick.attempt, since.elapsed()) {
            Next::Ask => {}
            Next::Anew => {
                pick.attempt += 1;
                since = Instant::now();
                store.save(|st| {
                    if let Some(v) = st.menus.iter_mut().find(|v| v.place == p && v.message == menu.message) {
                        v.pick = Some(pick.clone());
                    }
                })?;
            }
            Next::GiveUp => {
                store.save(forget)?;
                say(bot, p, "Не получилось подключить группу: сессия не отвечает. Напишите /connect ещё раз чуть позже.").await;
                return Ok(());
            }
        }
        sleep(Duration::from_secs(s.poll_seconds)).await;
    };
    let display = display_link(call, &child).await.and_then(|link| session_button(json!(link)));
    let st = store.get();
    if s.sessions.iter().any(|x| x.session_ref == child)
        || st.topics.iter().any(|t| t.session_ref == child)
    {
        return store.save(forget);
    }
    store.save(|st| {
        st.menus.retain(|v| v.place != p);
        st.groups.push(Group {
            place: p,
            parent: chosen.session_ref.clone(),
            child: child.clone(),
            all: false,
            paused: false,
        });
        st.topics.push(Topic {
            place: p,
            session_ref: child,
            last: Some(String::new()),
            ..Default::default()
        });
    })?;
    store.wake.notify_waiters();
    let mut args = json!({"chat_id":p.chat,"text":"Группа подключена. Пишите /ask и вопрос, упоминайте бота или отвечайте на его сообщения."});
    if let Some(topic) = p.topic { args["message_thread_id"] = json!(topic); }
    if let Some(button) = display {
        args["reply_markup"] = json!({"inline_keyboard":[[button]]});
    }
    let _ = bot.call("sendMessage", args).await;
    Ok(())
}

pub(super) async fn handle<F, R>(
    bot: &Bot,
    store: &Store,
    s: &Settings,
    u: &Value,
    username: &mut Option<String>,
    call: &F,
) -> io::Result<Option<Pending>>
where
    F: Fn(&'static str, Value) -> R,
    R: Future<Output = Result<Value, String>>,
{
    let q = &u["callback_query"];
    if !q.is_null() {
        connect(bot, store, s, q).await?;
        return Ok(None);
    }
    let member = &u["my_chat_member"];
    if let Some(p) = place(member) {
        if let Some(status) = member["new_chat_member"]["status"].as_str() {
            pause(store, |v| v.chat == p.chat, matches!(status, "kicked" | "left"))?;
        }
        if joined(member)
            && allowed(p, member, s.owner, Access::Manage)
            && !store.get().groups.iter().any(|g| g.place.chat == p.chat)
        {
            offer(bot, store, s, p, "Здравствуйте! Кто будет отвечать в этой группе? Нажмите кнопку.", call).await?;
        }
        return Ok(None);
    }
    let m = &u["message"];
    let Some(p) = place(m) else { return Ok(None) };
    if let Some(chat) = m["migrate_to_chat_id"].as_i64().filter(|id| *id < 0) {
        store.save(|st| {
            for g in st.groups.iter_mut().filter(|g| g.place.chat == p.chat) {
                g.place.chat = chat;
            }
            for t in st.topics.iter_mut().filter(|t| t.place.chat == p.chat) {
                t.place.chat = chat;
                t.reply_to = None;
                // The new chat counts its messages anew.
                t.pairs.iter_mut().for_each(|pair| pair.telegram = 0);
            }
            st.menus.retain(|v| v.place.chat != p.chat);
        })?;
        return Ok(None);
    }
    let st = store.get();
    let bot_id = st.bot.parse::<i64>().unwrap_or_default();
    if m["left_chat_member"]["id"] == bot_id {
        pause(store, |v| v.chat == p.chat, true)?;
        return Ok(None);
    }
    let field = if m["text"].is_string() {
        "text"
    } else {
        "caption"
    };
    let text = m[field].as_str().unwrap_or_default();
    if !m["message_id"].is_i64()
        || (text.is_empty() && m["document"].is_null() && m["photo"].is_null() && !api::has_transcription_media(m))
    {
        return Ok(None);
    }
    let first = text.split_whitespace().next().unwrap_or_default();
    let (cmd, to) = first.split_once('@').unwrap_or((first, ""));
    let group = st.groups.iter().find(|g| g.place == p);
    let manage = matches!(cmd, "/connect" | "/disconnect" | "/all" | "/addressed");
    if manage && !allowed(p, m, s.owner, Access::Manage) {
        return Ok(None);
    }
    if !manage && group.is_none() {
        return Ok(None);
    }
    if text.contains('@') && username.is_none() {
        *username = bot
            .call("getMe", json!({}))
            .await
            .ok()
            .and_then(|v| v["username"].as_str().map(str::to_owned));
    }
    let mine = |v: &str| {
        username
            .as_deref()
            .is_some_and(|n| n.eq_ignore_ascii_case(v))
    };
    if cmd.starts_with('/') && !to.is_empty() && !mine(to) {
        return Ok(None);
    }
    if cmd == "/connect" {
        if group.is_some() {
            pause(store, |v| v == p, false)?;
            say(bot, p, "Группа уже подключена. Отключить: /disconnect").await;
            return Ok(None);
        }
        offer(bot, store, s, p, "Выберите сессию", call).await?;
        return Ok(None);
    }
    if cmd == "/disconnect" {
        store.save(|st| {
            st.menus.retain(|v| v.place != p);
            st.groups.retain(|v| v.place != p);
            st.topics.retain(|v| v.place != p);
            if let Some(g) = group {
                st.pending.retain(|v| v.session != g.child);
            }
        })?;
        say(bot, p, "Группа отключена.").await;
        return Ok(None);
    }
    let Some(g) = group.filter(|g| active(g, s)) else {
        return Ok(None);
    };
    if manage {
        store.save(|st| {
            if let Some(v) = st.groups.iter_mut().find(|v| v.place == p) {
                v.all = cmd == "/all";
            }
        })?;
        say(bot, p, if cmd == "/all" { "Теперь передаю все сообщения группы." } else { "Теперь передаю только обращения к боту." }).await;
        return Ok(None);
    }
    let mention = text
        .split(|c: char| !c.is_alphanumeric() && c != '_' && c != '@')
        .any(|word| word.strip_prefix('@').is_some_and(mine));
    let addressed = cmd == "/ask" || mention || m["reply_to_message"]["from"]["id"] == bot_id;
    if !allowed(
        p,
        m,
        s.owner,
        if g.all {
            Access::All
        } else {
            Access::Addressed(addressed)
        },
    ) {
        return Ok(None);
    }
    let mut message = m.clone();
    if cmd == "/ask" {
        let body = text.trim_start()[first.len()..].trim_start();
        if body.is_empty() && m["photo"].is_null() && m["document"].is_null() && !api::has_transcription_media(m) {
            return Ok(None);
        }
        message[field] = json!(body);
    }
    Ok(Some(Pending {
        id: u["update_id"].as_i64().unwrap(),
        session: g.child.clone(),
        message,
        started: false,
        blocked: false,
        transcript: None,
        transcript_echoed: false,
    }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_chain_is_asked_for_again_then_anew_then_given_up() {
        use super::{ATTEMPT, Next, next};
        let soon = std::time::Duration::ZERO;
        for (attempt, waited, expected) in
            [(0, soon, Next::Ask), (0, ATTEMPT, Next::Anew), (2, soon, Next::Ask), (2, ATTEMPT, Next::GiveUp)]
        {
            assert_eq!(next(attempt, waited), expected, "{attempt} {waited:?}");
        }
    }

    #[test]
    fn only_coming_into_the_chat_is_joining() {
        let cases = [
            ("left", "member", true),
            ("kicked", "administrator", true),
            ("member", "administrator", false),
            ("administrator", "member", false),
            ("member", "left", false),
            ("left", "restricted", true),
            ("restricted", "member", false),
        ];
        for (old, new, expected) in cases {
            let update = serde_json::json!({"old_chat_member":{"status":old,"is_member":true},"new_chat_member":{"status":new,"is_member":true}});
            assert_eq!(super::joined(&update), expected, "{old} -> {new}");
        }
    }

    #[test]
    fn a_chain_opens_with_its_group_and_where_to_answer() {
        let text = super::opening("Клуб");
        assert!(text.starts_with("Это группа Telegram «Клуб».") && text.contains("вложенным ответом"));
    }
}
