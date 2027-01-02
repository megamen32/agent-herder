//! Asks a model before the addressee of a question is woken, and hands the
//! letters of a finished session to whoever leads its work. What the model is
//! told and what counts as an answer is in `coordination::first_answer`.

use herder::application::coordination::{
    channel::Post,
    channel_store::ChannelStore,
    first_answer::{self, FirstAnswer, Model, Next, next, open_questions, prompt, send},
    first_facts::{self, Facts},
    handover,
    letter_judge,
    mailbox::Context,
    mailbox_cold::is_quiet,
    mailbox_wake::TopicWake,
};
use crate::mailbox::Owners;
use futures_util::future::{BoxFuture, join_all};
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::{Arc, LazyLock},
    time::Duration,
};
use tokio::{process::Command, sync::Semaphore};

/// Questions at a time, so that a burst of them does not flood one model.
static RUNS: LazyLock<Semaphore> = LazyLock::new(|| Semaphore::new(2));
/// How often a chat is asked whether it has answered.
const LOOK: Duration = Duration::from_secs(3);
/// How long the search for facts may take; the question is asked without them.
const SEARCH: Duration = Duration::from_secs(20);

/// The pauses before each try to put a chat away: the runner may be busy with another one.
const ARCHIVE_TRIES: [Duration; 3] = [Duration::ZERO, Duration::from_secs(30), Duration::from_secs(120)];

/// What reaches outside: a model, and the chat of a session.
#[derive(Clone)]
pub struct Edges {
    /// Asks a model and gives what it said.
    pub ask: Arc<dyn Fn(Model, String) -> BoxFuture<'static, Result<String, String>> + Send + Sync>,
    /// Searches the chat of a session for a word.
    pub recall: Arc<dyn Fn(String, String) -> BoxFuture<'static, Option<Value>> + Send + Sync>,
}

/// Exactly one turn on a configured free mailbox judge, with no paid fallback.
pub async fn review_delivery(text: String, edges: Edges) -> Option<String> {
    let first = tokio::task::spawn_blocking(first_answer::load).await.ok()??;
    let judge = letter_judge::judges(&first.models).into_iter().next()?;
    ask_any(&[judge], Duration::from_secs(first.timeout_seconds.min(30)), &text, &edges)
        .await.1.ok()
}

/// Whether nobody needs to be woken any more: every question has an answer by
/// the settings, or the session has finished and another one has the letters.
pub async fn answered(store: ChannelStore, due: TopicWake, edges: Edges) -> bool {
    let first = tokio::task::spawn_blocking(first_answer::load).await.ok().flatten();
    handled(&store, &due, first.as_ref(), &edges).await
}

pub async fn handled(store: &ChannelStore, due: &TopicWake, first: Option<&FirstAnswer>, edges: &Edges) -> bool {
    let letters = due.wake.to_judge();
    if let Some(first) = first.filter(|_| !letters.is_empty())
        && all_can_wait(store, due, first, &letters, edges).await
    {
        return true;
    }
    let asks = letters.is_empty() && !due.wake.asks.is_empty();
    if let Some(first) = first.filter(|_| asks)
        && try_all(store, due, first, edges).await
    {
        return true;
    }
    due.wake.finished.is_some() && hand_over(store, due)
}

/// Whether whoever leads the work now has the letters.
fn hand_over(store: &ChannelStore, due: &TopicWake) -> bool {
    let sent = Context::now("lead".into()).and_then(|ctx| handover::send(store, &due.topic, &due.wake, &ctx));
    herder::qlog!("mailbox hand over topic={} member={} up_to={} led={sent:?}", due.topic, due.wake.member, due.wake.up_to);
    sent.unwrap_or(false)
}

/// Whether none of the important letters has to be seen now. A model that is
/// away, slow or unclear keeps none of them back.
async fn all_can_wait(store: &ChannelStore, due: &TopicWake, first: &FirstAnswer, letters: &[&Post], edges: &Edges) -> bool {
    let member = due.wake.member.as_str();
    let Some(Ok(channel)) = store.topic_path(&due.topic).map(|path| store.read(&path)) else { return false };
    let started = std::time::Instant::now();
    let config = first_answer::judge().unwrap_or_else(|| first_answer::Judge {
        enabled: true,
        models: first.models.clone(),
        timeout_seconds: first.timeout_seconds,
        hold_seconds: 6 * 3600,
    });
    if !config.enabled { return false; }
    let judges = letter_judge::judges(&config.models);
    let limit = Duration::from_secs(config.timeout_seconds);
    for letter in letters {
        let text = letter_judge::prompt(&channel, member, letter);
        let left = letter_judge::PATIENCE.saturating_sub(started.elapsed());
        let (by, said) = tokio::time::timeout(left, ask_any(&judges, limit, &text, edges)).await.unwrap_or(("nobody", Err("no answer in time".into())));
        let why = said.as_deref().ok().and_then(letter_judge::later);
        let result = said.unwrap_or_else(|error| error);
        let result: String = result.lines().next().unwrap_or_default().chars().take(200).collect();
        herder::qlog!("mailbox judge topic={} letter={} member={member} by={by} ms={}: {result}", due.topic, letter.seq, started.elapsed().as_millis());
        let Some(why) = why else { return false };
        let kept = Context::now("judge".into()).and_then(|ctx| letter_judge::keep_back(store, &due.topic, member, (letter.seq, by), &why, &ctx));
        if kept.is_err() {
            return false;
        }
    }
    true
}

/// Tries the questions of a wake one by one, as `next` decides.
async fn try_all(store: &ChannelStore, due: &TopicWake, first: &FirstAnswer, edges: &Edges) -> bool {
    let member = due.wake.member.as_str();
    let Some(Ok(channel)) = store.topic_path(&due.topic).map(|path| store.read(&path)) else { return false };
    let (models, limit) = (first.models.iter().collect::<Vec<_>>(), Duration::from_secs(first.timeout_seconds));
    let topic = due.topic.clone();
    let memory = tokio::task::spawn_blocking(move || herder::application::coordination::memory_files::records(&topic))
        .await.unwrap_or_default();
    for question in open_questions(&channel, &due.wake) {
        let facts = facts(store, due, first, question, edges).await;
        let text = prompt(&channel, &due.topic, member, question, &facts, &memory);
        let (by, said) = ask_any(&models, limit, &text, edges).await;
        let sent = match next(said.as_deref().map_err(String::as_str)) {
            Next::Send(text) => Context::now("first".into())
                .and_then(|ctx| send(store, &due.topic, first, (member, question), text, &ctx))
                .map_err(|error| error.to_string()),
            Next::Wake(reason) => Err(reason.to_owned()),
        };
        let result = sent.as_ref().err().map_or("answered", String::as_str);
        herder::qlog!("mailbox first answer topic={} letter={} by={by}: {result}", due.topic, question.seq);
        if sent.is_err() {
            return false;
        }
    }
    true
}

/// The first model that says anything decides; one that is away or busy leaves
/// the question to the next. The time of each runs from the start of the wait
/// for a turn, so that a burst of questions wakes nobody late.
async fn ask_any<'a>(models: &[&'a Model], limit: Duration, prompt: &str, edges: &Edges) -> (&'a str, Result<String, String>) {
    ask_valid(models, limit, prompt, edges, None, |_| true).await
}

pub(crate) async fn ask_valid<'a>(models: &[&'a Model], limit: Duration, prompt: &str, edges: &Edges, deadline: Option<tokio::time::Instant>, valid: fn(&str)->bool) -> (&'a str, Result<String, String>) {
    let mut last = ("nobody", Err("no model".to_owned()));
    for (i, &model) in models.iter().enumerate() {
        let mut limit = limit;
        if let Some(end) = deadline {
            limit = limit.min(end.saturating_duration_since(tokio::time::Instant::now()) / (models.len()-i) as u32);
        }
        let turn = async {
            let _turn = RUNS.acquire().await.map_err(|error| error.to_string())?;
            let answer = (edges.ask)(model.clone(), prompt.to_owned()).await?;
            valid(&answer).then_some(answer).ok_or_else(|| "unreadable".to_owned())
        };
        let said = tokio::time::timeout(limit, turn).await.unwrap_or_else(|_| Err("no answer in time".into()));
        if deadline.is_none() && let Err(error) = &said {
            herder::qlog!("mailbox first answer by={}: {error}", model.name());
        }
        last = (model.name(), said);
        if last.1.is_ok() {
            break;
        }
    }
    last
}

/// What plain search finds for the question. A search that fails or takes too
/// long gives nothing; the model then has less to go by and passes.
async fn facts(store: &ChannelStore, due: &TopicWake, first: &FirstAnswer, question: &Post, edges: &Edges) -> Facts {
    let words = first_facts::words(&question.text);
    let recalled = join_all(words.iter().map(|word| (edges.recall)(due.wake.session.clone(), word.clone())));
    let recalled = async { tokio::time::timeout(SEARCH, recalled).await.unwrap_or_default() };
    let code = async {
        match first.folder(&due.topic) {
            Some(folder) => tokio::time::timeout(SEARCH, grep(folder, &first_facts::names(&words))).await.unwrap_or_default(),
            None => Vec::new(),
        }
    };
    let (recalled, code) = tokio::join!(recalled, code);
    let topics = store.topics().unwrap_or_default().into_iter();
    let topics: Vec<_> = topics.filter_map(|topic| Some((topic.clone(), store.read(&store.topic_path(&topic)?).ok()?))).collect();
    Facts {
        items: first_facts::items(&topics, &due.wake.member, &due.wake.session),
        said: first_facts::said(&recalled.into_iter().flatten().collect::<Vec<_>>()),
        code,
    }
}

/// Lines of the newest code that hold one of the names. Without a remote, or
/// when it does not answer, the code as it is there serves.
async fn grep(folder: &Path, names: &[&str]) -> Vec<String> {
    if names.is_empty() {
        return Vec::new();
    }
    let git = |args: &[&str]| {
        let mut git = Command::new("git");
        git.arg("-C").arg(folder).args(args).stdin(std::process::Stdio::null()).kill_on_drop(true);
        git
    };
    let fetch = git(&["fetch", "-q", "--depth", "1", "origin", "main"]).output();
    let fetched = tokio::time::timeout(SEARCH / 2, fetch).await;
    let revision = if matches!(fetched, Ok(Ok(done)) if done.status.success()) { "FETCH_HEAD" } else { "HEAD" };
    let mut search = git(&["grep", "-n", "-I", "-F", "-m", "3"]);
    names.iter().for_each(|name| {
        search.args(["-e", name]);
    });
    let found = search.arg(revision).output().await;
    found.map_or_else(|_| Vec::new(), |found| first_facts::code(&String::from_utf8_lossy(&found.stdout), revision))
}

/// The edges of a running herder.
pub fn edges(owners: Arc<Owners>) -> Edges {
    let searched = owners.clone();
    Edges {
        ask: Arc::new(move |model, prompt| {
            let owners = owners.clone();
            Box::pin(async move {
                match model {
                    Model::Chat { instance, model } => ask_chat(owners, &instance, model, prompt).await,
                    Model::Api { url, model } => ask_api(&url, &model, prompt).await,
                }
            })
        }),
        recall: Arc::new(move |session, word| {
            let args = json!({"query": word, "limit": 3, "around": 1});
            let owners = searched.clone();
            Box::pin(async move { owners.read("search_transcripts", &session, args).await })
        }),
    }
}

/// A new chat with one turn. It is archived afterwards, so that such chats do
/// not pile up before the owner's eyes.
async fn ask_chat(owners: Arc<Owners>, instance: &str, model: Option<String>, prompt: String) -> Result<String, String> {
    let key = Context::now("first".into()).map_err(|error| error.to_string())?.new_id;
    let mut args = json!({"instance_ref": instance, "prompt": prompt, "request_key": format!("first-{key}"), "on_complete": "none"});
    if let Some(model) = model {
        args["model"] = json!(model);
    }
    let created = owners.on(instance, "session_create", args).await?;
    let session = created_session(&created).ok_or_else(|| refusal(&created))?.to_owned();
    let archive = {
        let (owners, session) = (owners.clone(), session.clone());
        async move {
            for pause in ARCHIVE_TRIES {
                tokio::time::sleep(pause).await;
                let args = json!({"request_key": format!("first-done-{key}")});
                if owners.clone().read("session_archive", &session, args).await.is_some() { break; }
            }
        }
    };
    let _archived = Afterwards::new(archive);
    loop {
        tokio::time::sleep(LOOK).await;
        let status = owners.clone().read("session_status", &session, json!({})).await.unwrap_or_default();
        if !is_quiet(&status) {
            continue;
        }
        let messages = owners.clone().read("session_messages", &session, json!({"last": 1})).await.unwrap_or_default();
        if let Some(said) = last_said(&messages) {
            return Ok(said.to_owned());
        }
    }
}

/// Runs `work` by itself when it is dropped: also when nobody waits for the answer any more, since a question that ran out
/// of time is dropped in the middle (29.12: such chats stayed in the list for good).
struct Afterwards(Option<BoxFuture<'static, ()>>);

impl Afterwards {
    fn new(work: impl Future<Output = ()> + Send + 'static) -> Self {
        Self(Some(Box::pin(work)))
    }
}

impl Drop for Afterwards {
    fn drop(&mut self) {
        if let (Some(work), Ok(runtime)) = (self.0.take(), tokio::runtime::Handle::try_current()) {
            runtime.spawn(work);
        }
    }
}

fn created_session(created: &Value) -> Option<&str> {
    created["create"]["session_ref"].as_str().or_else(|| created["session_ref"].as_str())
}

fn refusal(answer: &Value) -> String {
    answer["code"].as_str().unwrap_or("no chat was created").to_owned()
}

/// The words of the model, when they are the last ones in the chat.
fn last_said(messages: &Value) -> Option<&str> {
    let last = messages["page"]["messages"].as_array().or_else(|| messages["messages"].as_array())?.last()?;
    last["text"].as_str().map(str::trim).filter(|text| last["role"] == "assistant" && !text.is_empty())
}

pub async fn ask_api(url: &str, model: &str, prompt: String) -> Result<String, String> {
    let body = json!({"model": model, "messages": [{"role": "user", "content": prompt}], "stream": false});
    let answer = reqwest::Client::new().post(url).json(&body).send().await.and_then(reqwest::Response::error_for_status);
    let answer: Value = answer.map_err(|error| error.to_string())?.json().await.map_err(|error| error.to_string())?;
    let said = answer["choices"][0]["message"]["content"].as_str().filter(|said| !said.trim().is_empty());
    said.map(Into::into).ok_or_else(|| "an empty answer".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_words_of_the_model_at_the_end_are_its_answer() {
        let page = |role: &str, text: &str| json!({"page":{"messages":[{"role":"user","text":"q"},{"role":role,"text":text}]}});
        assert_eq!(last_said(&page("assistant", " ANSWER: 1 ")), Some("ANSWER: 1"));
        for silent in [page("user", "q"), page("assistant", " "), json!({"code":"x"}), Value::Null] {
            assert_eq!(last_said(&silent), None, "{silent}");
        }
    }

    #[tokio::test]
    async fn a_chat_is_put_away_after_an_answer_and_after_the_time_ran_out() {
        for answers in [true, false] {
            let (done, put_away) = tokio::sync::oneshot::channel();
            let question = async {
                let _archived = Afterwards::new(async move { drop(done.send(())) });
                if !answers { std::future::pending::<()>().await; }
            };
            let answered = tokio::time::timeout(Duration::from_millis(20), question).await.is_ok();
            assert_eq!(answered, answers);
            tokio::time::timeout(Duration::from_secs(5), put_away).await.unwrap().unwrap();
        }
    }

    #[test]
    fn a_created_chat_is_known_by_its_reference() {
        assert_eq!(created_session(&json!({"create":{"session_ref":"session:1"},"prompt":{}})), Some("session:1"));
        assert_eq!(created_session(&json!({"code":"runner_busy"})), None);
        assert_eq!(refusal(&json!({"code":"runner_busy"})), "runner_busy");
    }
}
