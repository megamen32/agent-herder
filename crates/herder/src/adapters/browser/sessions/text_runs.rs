//! The chats that work through commands they write (`application::text_commands`). A read that finds the turn still
//! working keeps the chat here; between two requests of the runner, right after the answer, a tick reads it again, runs
//! its block on the host in the background and sends the output as the next message. What comes next is decided by the
//! shared pure module from the chat alone, and each block is kept by the id of its answer in a ledger on disk, so a
//! restarted runner neither runs a block again nor loses a result it had not sent.

use super::reread::{self, Reread};
use super::*;
use crate::adapters::chatgpt::text_run::{self, Ledger, Reply, Settings};
use crate::application::text_commands::{
    ledger::{self as book, Action, Record, Sent},
    output::{self, Outcome},
    pace::{self, Gate, Site},
    sent::{self, Awaited, Page},
    stall,
    nudge::{self, Decision as NudgeDecision},
    turn::{self, Author, Message, Next, RememberedAsk},
    wrap,
};
use std::path::{Path, PathBuf};

#[path = "text_check_wait.rs"]
mod check_wait;

/// How often a chat whose model still writes is looked at.
const LOOK: Duration = Duration::from_secs(2);
/// How long after a send whose outcome is unknown the chat is read before the result may go again.
const AFTER_UNKNOWN_SEND: Duration = Duration::from_secs(15);
/// How many failed runs in a row before the model is told the host could not be reached.
const ATTEMPTS: u32 = 5;
/// How long a stop by the site lasts before herder tries again, in seconds.
const STOP_S: u64 = 1_800;

#[derive(Debug, PartialEq, Eq)]
enum ReadFailure { Forget, Reopen, LookLater }

fn read_failure(error: RpcError, healthy: bool) -> ReadFailure {
    match (error, healthy) {
        (RpcError::Missing | RpcError::Unavailable, false) => ReadFailure::Reopen,
        (RpcError::Missing, true) => ReadFailure::Forget,
        _ => ReadFailure::LookLater,
    }
}

/// One chat whose turn works.
pub(in crate::adapters::browser) struct TextRun {
    session: String,
    read_s: u64,
    next_look: Instant,
    job: Option<(String, tokio::task::JoinHandle<Result<Reply, String>>)>,
    failures: u32,
    check_job: Option<check_wait::Read>,
    waiting: Option<Waiting>,
    pub(super) blank: Option<text_blank::Blank>,
}

/// The last message the turn waits on.
struct Waiting {
    on: String,
    began: Instant,
    /// The begin of the wait, the last reload of the tab or the last refusal of one.
    since: Instant,
    reloads: u32,
}

/// Pure: the messages of the rows of a read, as the shared module wants them.
pub(super) fn messages(rows: &Value) -> Vec<Message<'_>> {
    rows.as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| {
            let author = match row["role"].as_str()? {
                "user" => Author::User,
                "assistant" => Author::Assistant,
                _ => return None,
            };
            let meta = &row["_herder_index"];
            let finished = author == Author::User
                || (row["partial"] != true
                    && meta["completionStatus"] == "finished_successfully"
                    && meta["endTurn"] == true
                    && (meta["phase"].is_null() || meta["phase"] == "final"));
            Some(Message { id: row["id"].as_str()?, author, text: row["text"].as_str().unwrap_or_default(), finished })
        })
        .collect()
}

/// Pure: the record of a block after a run of its script.
fn record_after(key: &str, reply: Result<Reply, String>, failures: u32) -> Option<Record> {
    let reply = match reply {
        Ok(reply) => reply,
        // A lost answer of the host may hide a running block: the same script only reads it, so it is asked again.
        Err(_) if failures + 1 < ATTEMPTS => return None,
        Err(error) => {
            let note = format!("The host could not be reached ({error}); the block may or may not have run.");
            let outcome = Outcome { exit: None, stdout: "", stderr: "", cut: false, full: &wrap::output_path(key), note: Some(&note) };
            return Some(Record::Ready { message: output::message(&outcome) });
        }
    };
    if reply.running {
        return Some(Record::Started { task: reply.task });
    }
    let full = wrap::output_path(key);
    let message = match wrap::told(&reply.stdout) {
        Some(told) if told.exit.is_none() => return Some(Record::Started { task: None }),
        Some(told) => output::message(&Outcome {
            exit: told.exit,
            stdout: told.stdout,
            stderr: &reply.stderr,
            cut: told.out_bytes > wrap::TAIL_OUT || told.err_bytes > wrap::TAIL_ERR,
            full: &full,
            note: None,
        }),
        None => output::message(&Outcome {
            exit: reply.exit,
            stdout: &reply.stdout,
            stderr: &reply.stderr,
            cut: false,
            full: &full,
            note: Some("The host did not finish the script of herder."),
        }),
    };
    Some(Record::Ready { message })
}

fn now_s() -> u64 {
    chrono::Utc::now().timestamp().max(0) as u64
}

fn ledger_path(config: &Config) -> PathBuf {
    text_run::ledger_path(&config.home, config.provider.name(), &config.scope)
}

fn save_working(path: &Path, ledger: &Ledger) {
    if text_run::save(path, ledger).is_err() {
        crate::adapters::chatgpt::diag_emit("text commands: could not save working chats");
    }
}

fn kept(config: &Config) -> std::collections::BTreeMap<String, (String, u64)> {
    if config.provider != Provider::ChatGpt { return Default::default(); }
    let path = ledger_path(config);
    let mut ledger = text_run::load(&path);
    let before = ledger.working.len();
    ledger.expire(now_s());
    if before != ledger.working.len() { save_working(&path, &ledger); }
    ledger.working
}

pub(super) fn restore(config: &Config) -> std::collections::HashMap<String, TextRun> {
    let next_look = Instant::now();
    kept(config).into_iter().map(|(remote, (session, read_s))| {
        (remote, TextRun { session, read_s, next_look, job: None, failures: 0, waiting: None, check_job: None, blank: None })
    }).collect()
}

fn site(ledger: &Ledger) -> Site {
    match &ledger.stopped {
        Some((reason, at)) if reason == "captcha" && now_s() < at + STOP_S => Site::Captcha,
        Some((_, at)) => Site::Limit { until_s: Some(at + STOP_S) },
        None => Site::Fine,
    }
}

impl Sessions {
    pub(in crate::adapters::browser) fn kept_text_runs(config: &Config) -> bool {
        !kept(config).is_empty()
    }

    fn keep_text_run(&mut self, config: &Config, remote: &str, session: &str, delay: Duration) {
        let read_s = now_s();
        let run = self.text_runs.entry(remote.to_owned()).or_insert_with(|| TextRun {
            session: session.to_owned(), read_s, next_look: Instant::now() + delay, job: None, failures: 0, waiting: None, check_job: None, blank: None,
        });
        run.read_s = read_s;
        let path = ledger_path(config);
        let mut ledger = text_run::load(&path);
        ledger.working.insert(remote.to_owned(), (run.session.clone(), read_s));
        save_working(&path, &ledger);
    }

    /// Never silent: each chat let go of says why in the diag.
    fn forget_text_run(&mut self, config: &Config, remote: &str, reason: &str) {
        if self.text_runs.remove(remote).is_none() { return; }
        crate::adapters::chatgpt::diag_emit(&format!("text commands: chat {remote} dropped: {reason}"));
        let path = ledger_path(config);
        let mut ledger = text_run::load(&path);
        ledger.working.remove(remote);
        ledger.asks.remove(remote);
        ledger.checks.remove(remote);
        ledger.sent.remove(remote);
        save_working(&path, &ledger);
    }

    /// A read of `remote` found these rows: whether its turn still works, kept so the tick takes it up.
    pub(super) fn note_text_run(&mut self, config: &Config, remote: &str, session: &str, rows: &Value) -> bool {
        if config.provider != Provider::ChatGpt {
            return false;
        }
        let parsed = messages(rows);
        let path = ledger_path(config);
        let mut ledger = text_run::load(&path);
        // A page older than herder's last message tells nothing: the chat stays as it was (the tick reloads a late one).
        let page = sent::page(&parsed, ledger.sent.get(remote), sent::show_within(text_run::settings().stall_s), now_s());
        match page {
            Page::Shows if ledger.sent.get(remote).is_some_and(|awaited| sent::settled(&parsed, awaited)) => {
                ledger.sent.remove(remote);
                save_working(&path, &ledger);
            }
            Page::Shows => (),
            Page::Old | Page::Reload | Page::GiveUp => return self.text_runs.contains_key(remote),
        }
        if let Some((ask_id, asked)) = parsed.iter().rev().find_map(|m| (m.author == Author::User).then(|| crate::application::text_commands::ask::asked(m.text).map(|asked| (m.id, asked))).flatten()) {
            if ledger.asks.get(remote).is_none_or(|old| old.id != ask_id) && self.text_runs.contains_key(remote) {
                ledger.asks.insert(remote.to_owned(), RememberedAsk { id: ask_id.to_owned(), target: asked.target, rounds: 0 });
                save_working(&path, &ledger);
            }
        }
        let next = turn::next(&parsed, ledger.asks.get(remote));
        if next == Next::Incomplete {
            return self.text_runs.contains_key(remote);
        }
        // A chat let go after its last nudge is not taken up by a read, only by an answer.
        let works = next.works() && (self.text_runs.contains_key(remote) || !nudge::spent(&parsed));
        if works {
            observed::record(config, remote, BrowserActivity::Busy, observed::Kind::Observed);
            self.keep_text_run(config, remote, session, Duration::ZERO);
        } else if self.text_runs.get(remote).is_some_and(|run| run.job.is_none()) {
            self.forget_text_run(config, remote, &format!("a read shows the turn over ({next:?})"));
            if next == Next::End {
                observed::record(config, remote, BrowserActivity::Idle, observed::Kind::Observed);
            }
        }
        works
    }

    /// A message that turns the commands on, or herder's own answer in such a chat, was sent (`message`: the id the site
    /// gave it): the chat is watched from now on, so its status does not read as idle before the first read of the answer,
    /// and it is judged only by a page that shows the message.
    pub(super) fn expect_text_run(&mut self, config: &Config, remote: &str, session: &str, text: &str, message: Option<&str>) {
        use crate::application::text_commands::{ask::asked, nudge::is_nudge, output::{is_output, is_reminder}};
        let running = self.text_running(remote);
        // herder's own results in a running chat are kept by the sender, in the ledger it writes itself.
        let ask = asked(text).is_some();
        if config.provider != Provider::ChatGpt || !(ask || (!running && (is_output(text) || is_reminder(text) || is_nudge(text)))) {
            return;
        }
        let path = ledger_path(config);
        let mut ledger = text_run::load(&path);
        let replaces = ledger.asks.get(remote).map(|ask| ask.id.clone());
        let message = message.filter(|id| !id.trim().is_empty()).map(str::to_owned);
        if ask && (message.is_none() || message != replaces) { ledger.checks.remove(remote); }
        ledger.sent.insert(remote.to_owned(), Awaited { message, replaces, at_s: now_s(), reloads: 0 });
        save_working(&path, &ledger);
        if running {
            self.look_later(remote, LOOK);
        } else {
            self.keep_text_run(config, remote, session, LOOK);
        }
    }

    pub(in crate::adapters::browser) fn text_running(&self, remote: &str) -> bool {
        self.text_runs.contains_key(remote)
    }

    pub(super) fn text_status(&self, remote: &str, status: BrowserActivity) -> BrowserActivity {
        if self.text_running(remote) { BrowserActivity::Busy } else { status }
    }

    /// Why herder stopped sending in the chats of this account, when the site stopped it.
    pub(super) fn text_stopped(config: &Config) -> Option<String> {
        text_run::load(&ledger_path(config)).stopped.filter(|(_, at)| now_s() < at + STOP_S).map(|(reason, _)| reason)
    }

    pub(in crate::adapters::browser) fn text_runs_wait(&self) -> bool {
        !self.text_runs.is_empty()
    }

    /// Stop this pass if the runner needs to replace the anchor.
    pub(in crate::adapters::browser) async fn step_text_runs(&mut self, config: &Config) -> Result<(), RpcError> {
        let now = Instant::now();
        let due: Vec<String> = self.text_runs.iter().filter(|(_, run)| run.next_look <= now).map(|(remote, _)| remote.clone()).collect();
        if due.is_empty() {
            return Ok(());
        }
        let settings = text_run::settings();
        let path = ledger_path(config);
        for remote in due {
            let Err(error) = Box::pin(self.step_text_run(config, &settings, &path, &remote)).await else { continue };
            self.look_later(&remote, LOOK * 3);
            if !matches!(error, RpcError::Missing | RpcError::Unavailable) { continue; }
            let anchor = Box::pin(self.verify_anchor(config)).await;
            match read_failure(error, anchor.is_ok()) {
                ReadFailure::Reopen => return anchor,
                ReadFailure::LookLater => (),
                ReadFailure::Forget => {
                    // The first miss may have been a lost tab identity. Confirm it on the verified anchor.
                    if let Err(RpcError::Missing) = Box::pin(self.step_text_run(config, &settings, &path, &remote)).await {
                        self.forget_text_run(config, &remote, "the chat is missing on a healthy anchor");
                    }
                }
            }
        }
        Ok(())
    }

    fn look_later(&mut self, remote: &str, after: Duration) {
        if let Some(run) = self.text_runs.get_mut(remote) {
            run.next_look = Instant::now() + after;
        }
    }

    async fn step_text_run(&mut self, config: &Config, settings: &Settings, path: &Path, remote: &str) -> Result<(), RpcError> {
        if self.poll_check_wait(path, remote).await { return Ok(()); }
        let Some(run) = self.text_runs.get_mut(remote) else { return Ok(()) };
        if Ledger::expired(run.read_s, now_s()) && !text_run::load(path).checks.contains_key(remote) {
            self.forget_text_run(config, remote, "no useful read for a day");
            return Ok(());
        }
        if let Some((key, job)) = run.job.take() {
            if !job.is_finished() {
                run.job = Some((key, job));
                run.next_look = Instant::now() + LOOK;
                return Ok(());
            }
            let reply = job.await.unwrap_or_else(|error| Err(error.to_string()));
            let failed = reply.is_err();
            let record = record_after(&key, reply, run.failures);
            run.failures = if failed { run.failures + 1 } else { 0 };
            if let Some(record) = record {
                let mut ledger = text_run::load(path);
                ledger.blocks.insert(key, record);
                if text_run::save(path, &ledger).is_err() {
                    crate::adapters::chatgpt::diag_emit("text commands: the ledger could not be written");
                }
            }
        }
        let session = run.session.clone();
        let read = self.read_messages_for_remote(config, (remote, remote), &session, turn::READ_LIMIT).await;
        if read.as_ref().map_or(true, |rows| rows.as_array().is_none_or(Vec::is_empty)) {
            self.step_blank_page(config, settings.stall_s, remote).await;
            self.look_later(remote, LOOK);
            return read.map(|_| ());
        }
        if let Some(run) = self.text_runs.get_mut(remote) { run.blank = None; }
        let rows = read?;
        match self.current_rows(config, settings.stall_s, path, remote, &session, rows).await {
            Some(rows) => self.advance_text_run(config, settings, path, remote, &session, &rows).await,
            None => self.look_later(remote, LOOK),
        }
        Ok(())
    }

    /// The rows the chat is judged by: these, once they show herder's last message. `None`: the page is still older than
    /// the send. A page old for too long is loaded again; after the last reload it is judged as it stands, and the diag says so.
    async fn current_rows(&mut self, config: &Config, stall_s: u64, path: &Path, remote: &str, session: &str, rows: Value) -> Option<Value> {
        let mut ledger = text_run::load(path);
        let Some(awaited) = ledger.sent.get(remote).cloned() else { return Some(rows) };
        let page = sent::page(&messages(&rows), Some(&awaited), sent::show_within(stall_s), now_s());
        let found = match page {
            Page::Shows => Some(rows),
            Page::Old => return None,
            Page::Reload => {
                let shown = |rows: &Value| sent::shows(&messages(rows), &awaited);
                let found = super::super::page::settling(reread::reread(config, remote, session, turn::READ_LIMIT, shown)).await;
                let loaded = !matches!(found, Reread::NotLoaded);
                let found = found.shown();
                if found.is_none() && let Some(kept) = ledger.sent.get_mut(remote) {
                    *kept = sent::reloaded(kept, loaded, now_s());
                    crate::adapters::chatgpt::diag_emit(&format!(
                        "text commands: chat {remote}: the sent message is not on its page (loaded again {}/{})", kept.reloads, sent::RELOADS));
                    save_working(path, &ledger);
                    return None;
                }
                found
            }
            Page::GiveUp => {
                crate::adapters::chatgpt::diag_emit(&format!(
                    "text commands: chat {remote}: the sent message never showed on its page; it is judged by the page as it stands"));
                Some(rows)
            }
        };
        if page == Page::GiveUp || found.as_ref().is_some_and(|rows| sent::settled(&messages(rows), &awaited)) {
            ledger.sent.remove(remote);
            save_working(path, &ledger);
        }
        found
    }

    async fn advance_text_run(&mut self, config: &Config, settings: &Settings, path: &Path, remote: &str, session: &str, rows: &Value) {
        let messages = messages(rows);
        let mut ledger = text_run::load(path).trimmed(now_s());
        let next = turn::next(&messages, ledger.asks.get(remote));
        if matches!(next, Next::Run { .. } | Next::Remind) && ledger.checks.remove(remote).is_some() {
            save_working(path, &ledger);
        }
        match next {
            Next::Run { key, script, target } => match book::action(ledger.blocks.get(key)) {
                action @ (Action::Start | Action::Read { .. }) => {
                    let task = match action {
                        Action::Read { task } => task.map(str::to_owned),
                        _ => {
                            // Kept before the host is asked: a restart in between reads the block, never starts it anew.
                            ledger.blocks.insert(key.to_owned(), Record::Started { task: None });
                            if text_run::save(path, &ledger).is_err() {
                                return self.look_later(remote, LOOK * 5);
                            }
                            None
                        }
                    };
                    let (settings, target) = (settings.clone(), target.clone());
                    let script = wrap::script(script, &target.folder, &wrap::key(key));
                    let job = tokio::spawn(async move { text_run::run(&settings, &target, &script, task.as_deref()).await });
                    if let Some(run) = self.text_runs.get_mut(remote) {
                        run.job = Some((key.to_owned(), job));
                        run.next_look = Instant::now() + LOOK;
                    }
                }
                Action::Send { message } => {
                    let message = message.to_owned();
                    self.send_text(config, settings, path, ledger, remote, session, key, &message).await;
                }
                Action::Nothing => self.look_later(remote, LOOK),
            },
            Next::Checks { key, url, target } => self.watch_checks(config, settings, path, ledger, remote, session, key, url, target).await,
            Next::Remind => {
                let answer = messages.last().map_or_else(String::new, |m| m.id.to_owned());
                if ledger.reminded.contains(&answer) {
                    return self.look_later(remote, LOOK);
                }
                let key = format!("remind:{answer}");
                let message = match book::action(ledger.blocks.get(&key)) {
                    Action::Start => output::REMINDER.to_owned(),
                    Action::Send { message } => message.to_owned(),
                    _ => return self.look_later(remote, LOOK),
                };
                self.send_text(config, settings, path, ledger, remote, session, &key, &message).await;
            }
            Next::Wait => {
                let last = messages.last().map_or_else(String::new, |m| m.id.to_owned());
                let ask = ledger.asks.get(remote).cloned();
                self.wait_text_run(config, settings, path, remote, session, &messages, last, ask).await;
            }
            Next::Incomplete => self.look_later(remote, LOOK),
            Next::End => self.forget_text_run(config, remote, "the turn is over"),
            Next::Off => self.forget_text_run(config, remote, "the last turn has no @run message"),
        }
    }

    /// The turn waits on `last`: after a while on the same message the tab is loaded again (its copy of the chat may get no
    /// new turns before that), and the chat goes on from the rows that no longer wait. A message of herder's that stays unanswered
    /// is asked about, at most twice; then the chat is let go.
    #[allow(clippy::too_many_arguments)]
    async fn wait_text_run(&mut self, config: &Config, settings: &Settings, path: &Path, remote: &str, session: &str, current_messages: &[Message<'_>], last: String, ask: Option<RememberedAsk>) {
        self.look_later(remote, LOOK);
        let now = Instant::now();
        let Some(run) = self.text_runs.get_mut(remote) else { return };
        let Some((began, since, reloads)) = run.waiting.as_ref().filter(|wait| wait.on == last).map(|wait| (wait.began, wait.since, wait.reloads)) else {
            run.waiting = Some(Waiting { on: last, began: now, since: now, reloads: 0 });
            return;
        };
        match nudge::decide(current_messages, reloads, now.duration_since(began).as_secs(), settings.stall_s) {
            NudgeDecision::Nudge { id } => return self.nudge_text_run(config, settings, path, remote, session, id).await,
            NudgeDecision::Release => return self.forget_text_run(config, remote, "two unanswered nudges"),
            NudgeDecision::None => (),
        }
        if !stall::reload_due(settings.stall_s, reloads, now.duration_since(since).as_secs()) {
            return;
        }
        let on = last;
        let moved = move |rows: &Value| {
            let rows = messages(rows);
            sent::moved_on(&rows, &on, &turn::next(&rows, ask.as_ref()))
        };
        let found = super::super::page::settling(reread::reread(config, remote, session, turn::READ_LIMIT, moved)).await;
        let Some(run) = self.text_runs.get_mut(remote) else { return };
        match found {
            Reread::Shown(rows) => {
                run.waiting = None;
                crate::adapters::chatgpt::diag_emit(&format!("text commands: chat {remote}: loaded again after a long wait; the turn goes on"));
                Box::pin(self.advance_text_run(config, settings, path, remote, session, &rows)).await;
            }
            Reread::NotLoaded => {
                if let Some(wait) = run.waiting.as_mut() {
                    wait.since = Instant::now();
                }
            }
            Reread::Old => {
                if let Some(wait) = run.waiting.as_mut() {
                    wait.since = Instant::now();
                    wait.reloads += 1;
                }
                crate::adapters::chatgpt::diag_emit(&format!("text commands: chat {remote}: still waits after a reload ({})", reloads + 1));
            }
        }
    }

    /// Asks once for the answer that never came to herder's message `id`; a refused send is tried again at a later look.
    async fn nudge_text_run(&mut self, config: &Config, settings: &Settings, path: &Path, remote: &str, session: &str, id: &str) {
        let key = format!("nudge:{id}");
        let ledger = text_run::load(path);
        let message = match book::action(ledger.blocks.get(&key)) {
            Action::Start => nudge::MESSAGE.to_owned(),
            Action::Send { message } => message.to_owned(),
            _ => return,
        };
        crate::adapters::chatgpt::diag_emit(&format!("text commands: chat {remote}: no answer to herder's message, asked for it"));
        self.send_text(config, settings, path, ledger, remote, session, &key, &message).await;
    }

    /// Sends a result or the reminder, at the pace of the settings. `key`: the answer's id, `remind:<id>` or `nudge:<id>`.
    #[allow(clippy::too_many_arguments)]
    async fn send_text(&mut self, config: &Config, settings: &Settings, path: &Path, mut ledger: Ledger, remote: &str, session: &str, key: &str, message: &str) {
        let now = now_s();
        match pace::gate(settings.pace, now, &ledger.sent_s, site(&ledger)) {
            Gate::Now => {}
            Gate::After(seconds) => return self.look_later(remote, Duration::from_secs(seconds)),
            Gate::Stopped(_) => return self.look_later(remote, Duration::from_secs(60)),
        }
        let input = format!("text-run:{}", wrap::key(key));
        let sent = self.send(config, session, &input, message, &[], None, None).await;
        let reminder = key.strip_prefix("remind:");
        let nudge = key.strip_prefix("nudge:");
        let outcome = match sent {
            Ok(_) => Sent::Delivered,
            Err(BrowserSubmitError::Refused(super::super::Refusal::Site)) => {
                ledger.stopped = Some(("site_limit".to_owned(), now));
                Sent::Refused
            }
            Err(BrowserSubmitError::Unknown) => {
                // It may have gone: the next read tells, and only then may it go again.
                self.look_later(remote, AFTER_UNKNOWN_SEND);
                Sent::Unknown
            }
            Err(_) => Sent::Refused,
        };
        if outcome == Sent::Delivered {
            ledger.sent_s.push(now);
            ledger.stopped = None;
            if output::is_block_output(message) {
                if let Some(ask) = ledger.asks.get_mut(remote) {
                    ask.rounds += 1;
                }
            }
        }
        if let Some(answer) = reminder && outcome == Sent::Delivered {
            ledger.reminded.push(answer.to_owned());
            ledger.blocks.remove(key);
        } else {
            ledger.blocks.insert(key.to_owned(), book::after_send(message, outcome));
        }
        if text_run::save(path, &ledger).is_err() {
            crate::adapters::chatgpt::diag_emit("text commands: the ledger could not be written after a send");
        }
        if outcome == Sent::Refused {
            self.look_later(remote, LOOK * 5);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_only_a_missing_chat_on_a_healthy_anchor_is_forgotten() {
        use ReadFailure::*;
        for (error, healthy, expected) in [
            (RpcError::Missing, false, Reopen),
            (RpcError::Unavailable, false, Reopen),
            (RpcError::Missing, true, Forget),
            (RpcError::Unavailable, true, LookLater),
            (RpcError::Busy, false, LookLater),
            (RpcError::Identity, true, LookLater),
        ] {
            assert_eq!(read_failure(error, healthy), expected, "{error:?}, healthy={healthy}");
        }
    }

    #[test]
    fn table_the_rows_of_a_read_become_messages() {
        let rows = json!([
            {"id":"u1","role":"user","text":"@run h:/w\nЗадача"},
            {"id":"a1","role":"assistant","text":"```run\nls\n```","_herder_index":{"completionStatus":"finished_successfully","endTurn":true,"phase":null}},
            {"id":"a2","role":"assistant","text":"x","_herder_index":{"completionStatus":"in_progress","endTurn":null}},
            {"id":"a3","role":"assistant","text":"x","partial":true,"_herder_index":{"completionStatus":"finished_successfully","endTurn":true}},
            {"id":"s","role":"system","text":"x"}
        ]);
        let got: Vec<_> = messages(&rows).iter().map(|m| (m.id, m.author, m.finished)).collect();
        assert_eq!(got, [("u1", Author::User, true), ("a1", Author::Assistant, true), ("a2", Author::Assistant, false), ("a3", Author::Assistant, false)]);
    }

    #[test]
    fn table_the_record_after_a_run() {
        let done = Reply { stdout: "hi\n\u{1f}herder-run 0 3 0\n".into(), ..Reply::default() };
        let host_runs = Reply { stdout: "\u{1f}herder-run running 0 0".into(), ..Reply::default() };
        let task_runs = Reply { task: Some("t1".into()), running: true, ..Reply::default() };
        let broken = Reply { exit: Some(1), stderr: "sudo: unknown user".into(), ..Reply::default() };
        let ready = |record: Option<Record>| match record { Some(Record::Ready { message }) => message, other => panic!("{other:?}") };
        assert!(ready(record_after("k", Ok(done), 0)).starts_with("[Output of your block]\nexit 0\n~~~\nhi\n~~~"));
        assert_eq!(record_after("k", Ok(host_runs), 0), Some(Record::Started { task: None }));
        assert_eq!(record_after("k", Ok(task_runs), 0), Some(Record::Started { task: Some("t1".into()) }));
        assert!(ready(record_after("k", Ok(broken), 0)).contains("exit 1\nThe host did not finish"));
        assert_eq!(record_after("k", Err("gptadmin_deadline".into()), 0), None, "asked again");
        assert!(ready(record_after("k", Err("gptadmin_deadline".into()), ATTEMPTS - 1)).contains("exit unknown\nThe host could not be reached (gptadmin_deadline)"));
    }
}
