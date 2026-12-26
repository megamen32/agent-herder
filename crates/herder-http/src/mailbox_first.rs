//! Runs the program that tries a question before its addressee is woken. What
//! it is told and what counts as an answer is in `coordination::first_answer`.

use herder::application::coordination::{
    channel_store::ChannelStore,
    first_answer::{self, FirstAnswer, Next, next, open_questions, prompt, send},
    mailbox::Context,
    mailbox_wake::TopicWake,
};
use std::{path::Path, process::Stdio, sync::LazyLock, time::Duration};
use tokio::{io::AsyncWriteExt, process::Command, sync::Semaphore};

/// Runs at a time, so that a burst of questions does not load the machine.
static RUNS: LazyLock<Semaphore> = LazyLock::new(|| Semaphore::new(2));

/// Whether every question of the wake now has an answer, by the settings.
pub async fn answered(store: ChannelStore, due: TopicWake) -> bool {
    let first = tokio::task::spawn_blocking(first_answer::load).await.ok().flatten();
    match first {
        Some(first) => try_all(&store, &due, &first).await,
        None => false,
    }
}

/// Tries the questions of a wake one by one, as `next` decides.
pub async fn try_all(store: &ChannelStore, due: &TopicWake, first: &FirstAnswer) -> bool {
    let member = due.wake.member.as_str();
    let Some(folder) = first.folder(&due.topic) else { return false };
    let Some(Ok(channel)) = store.topic_path(&due.topic).map(|path| store.read(&path)) else { return false };
    for question in open_questions(&channel, &due.wake) {
        let printed = run(first, folder, prompt(&channel, &due.topic, member, question)).await;
        let printed = printed.map_err(|error| error.to_string());
        let sent = match next(printed.as_deref().map_err(String::as_str)) {
            Next::Send(text) => Context::now("first".into())
                .and_then(|ctx| send(store, &due.topic, first, (member, question), text, &ctx))
                .map_err(|error| error.to_string()),
            Next::Wake(reason) => Err(reason.to_owned()),
        };
        let result = sent.as_ref().err().map_or("answered", String::as_str);
        herder::qlog!("mailbox first answer topic={} letter={} by={}: {result}", due.topic, question.seq, first.name);
        if sent.is_err() {
            return false;
        }
    }
    true
}

/// The time runs from the start of the wait for a turn, so that a burst of
/// questions wakes nobody late.
async fn run(first: &FirstAnswer, folder: &Path, prompt: String) -> std::io::Result<String> {
    let limit = Duration::from_secs(first.timeout_seconds);
    let late = |_| std::io::Error::other("no answer in time");
    tokio::time::timeout(limit, run_in_turn(first, folder, prompt)).await.map_err(late)?
}

async fn run_in_turn(first: &FirstAnswer, folder: &Path, prompt: String) -> std::io::Result<String> {
    let _turn = RUNS.acquire().await.map_err(std::io::Error::other)?;
    let mut child = Command::new(&first.command[0])
        .args(&first.command[1..])
        .envs(&first.env)
        .current_dir(folder)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let mut stdin = child.stdin.take().ok_or_else(|| std::io::Error::other("no stdin"))?;
    // A program that does not read its input may still answer.
    let _ = stdin.write_all(prompt.as_bytes()).await;
    drop(stdin);
    let done = child.wait_with_output().await?;
    if !done.status.success() {
        return Err(std::io::Error::other(format!("ended with {}", done.status)));
    }
    Ok(String::from_utf8_lossy(&done.stdout).into_owned())
}
