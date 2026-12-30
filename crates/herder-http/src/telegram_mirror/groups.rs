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
    loop {
        let wake = store.wake.notified();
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
        tokio::select! {_=wake=>{},Some((key,result))=jobs.next(),if !jobs.is_empty()=>{result?;running.remove(&key);}}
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
async fn offer(bot: &Bot, store: &Store, s: &Settings, p: Place, text: &str) -> io::Result<()> {
    let buttons: Vec<_> = s
        .sessions
        .iter()
        .enumerate()
        .map(|(i, x)| json!([{"text":x.title,"callback_data":format!("mirror:{i}")}]))
        .collect();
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

async fn connect<F, R>(bot: &Bot, store: &Store, s: &Settings, call: &F, q: &Value) -> io::Result<()>
where
    F: Fn(&'static str, Value) -> R,
    R: Future<Output = Result<Value, String>>,
{
    let m = &q["message"];
    let Some(p) = place(m) else { return Ok(()) };
    if !allowed(p, q, s.owner, Access::Manage) {
        return Ok(());
    }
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
    if st.groups.iter().any(|g| g.place == p) {
        return Ok(());
    }
    let title = m["chat"]["title"].as_str().unwrap_or_default();
    let _ = bot.call("answerCallbackQuery", json!({"callback_query_id":q["id"]})).await;
    let args = json!({"parent":parent,"prompt":opening(title),"on_complete":"none","request_key":format!("telegram-group-{}-{}-{}-{choice}",st.bot,p.chat,menu.message)});
    let answer = timeout(Duration::from_secs(180), call("session_create", args)).await;
    let answer = answer.ok().and_then(Result::ok).unwrap_or_default();
    let Some(child) = created(&answer) else {
        herder::qlog!("telegram mirror: a group got no session: {}", answer["diagnostic"]["code"]);
        say(bot, p, "Не получилось подключить группу. Нажмите кнопку ещё раз или напишите /connect.").await;
        return Ok(());
    };
    if s.sessions.iter().any(|x| x.session_ref == child)
        || st.topics.iter().any(|t| t.session_ref == child)
    {
        return Ok(());
    }
    store.save(|st| {
        st.menus.retain(|v| v.place != p);
        st.groups.push(Group {
            place: p,
            parent: parent.clone(),
            child: child.into(),
            all: false,
            paused: false,
        });
        st.topics.push(Topic {
            place: p,
            session_ref: child.into(),
            last: Some(String::new()),
            ..Default::default()
        });
    })?;
    say(bot, p, &format!("Группа подключена: {}. Пишите /ask и вопрос, упоминайте бота или отвечайте на его сообщения.", chosen.title)).await;
    Ok(())
}

pub(super) async fn handle<F, R>(
    bot: &Bot,
    store: &Store,
    s: &Settings,
    call: &F,
    u: &Value,
    username: &mut Option<String>,
) -> io::Result<Option<Pending>>
where
    F: Fn(&'static str, Value) -> R,
    R: Future<Output = Result<Value, String>>,
{
    let q = &u["callback_query"];
    if !q.is_null() {
        connect(bot, store, s, call, q).await?;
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
            offer(bot, store, s, p, "Здравствуйте! Кто будет отвечать в этой группе? Нажмите кнопку.").await?;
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
        || (text.is_empty() && m["document"].is_null() && m["photo"].is_null())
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
        offer(bot, store, s, p, "Выберите сессию").await?;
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
        if body.is_empty() && m["photo"].is_null() && m["document"].is_null() {
            return Ok(None);
        }
        message[field] = json!(body);
    }
    Ok(Some(Pending {
        id: u["update_id"].as_i64().unwrap(),
        session: g.child.clone(),
        message,
        started: false,
    }))
}

#[cfg(test)]
mod tests {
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
