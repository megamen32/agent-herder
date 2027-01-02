//! PR waits ride the text-run tick and ledger. Only the bounded read of the PR head, on the host of the chat, runs in
//! the background.

use super::*;
use crate::application::text_commands::{ask::Target, checks::{self, Decision, Wait}};
use crate::adapters::chatgpt::text_run;

pub(super) type Read = (String, tokio::task::JoinHandle<Result<Value, String>>);

impl Sessions {
    /// Returns true while a read is in flight. Otherwise the normal chat read can detect a newer turn
    /// or deliver an already persisted result. The GitHub read does not need the browser to be loaded.
    pub(super) async fn poll_check_wait(&mut self, path: &Path, remote: &str) -> bool {
        let mut ledger = text_run::load(path);
        let Some(run) = self.text_runs.get_mut(remote) else {
            return false;
        };
        let Some(wait) = ledger.checks.get_mut(remote) else {
            if let Some((_, job)) = run.check_job.take() {
                job.abort();
            }
            return false;
        };

        let now = now_s();
        let mut reading: Option<Result<Value, String>> = None;
        if now >= wait.deadline_s {
            if let Some((_, job)) = run.check_job.take() {
                job.abort();
            }
            // The deadline alone decides.
        } else if let Some((key, job)) = run.check_job.take()
            && key == wait.key
        {
            if !job.is_finished() {
                run.check_job = Some((key, job));
                self.look_later(remote, LOOK);
                return true;
            }
            reading = Some(job.await.unwrap_or_else(|error| Err(error.to_string())));
        } else if wait.delay(now) == 0 {
            let target = checks::read_target(wait, ledger.asks.get(remote).map(|ask| &ask.target));
            let (settings, url) = (text_run::settings(), wait.url.clone());
            run.check_job = Some((
                wait.key.clone(),
                tokio::spawn(async move { text_run::read_checks(&settings, &target, &url).await }),
            ));
            self.look_later(remote, LOOK);
            return true;
        } else {
            return false;
        };

        let now = now_s();
        let decision = checks::decide(wait, now, reading.as_ref().map(|read| read.as_ref().map_err(String::as_str)));
        if let Decision::Unreadable(error) = &decision {
            crate::adapters::chatgpt::diag_emit(&format!(
                "text commands: chat {remote}: herder cannot read the checks of {}: {error}", wait.url));
        }
        if let Some(message) = checks::message(wait, decision) {
            ledger
                .blocks
                .insert(wait.key.clone(), Record::Ready { message });
            ledger.checks.remove(remote);
            // Even after a long downtime, the result must get its chance to be delivered.
            ledger
                .working
                .insert(remote.to_owned(), (run.session.clone(), now));
        } else {
            wait.poll_s = now.saturating_add(checks::POLL_S);
        }
        if text_run::save(path, &ledger).is_err() {
            crate::adapters::chatgpt::diag_emit("text commands: could not save the check wait");
            self.look_later(remote, LOOK * 5);
            return true;
        }
        run.read_s = now;
        false
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn watch_checks(
        &mut self,
        config: &Config,
        settings: &Settings,
        path: &Path,
        mut ledger: Ledger,
        remote: &str,
        session: &str,
        answer: &str,
        url: String,
        target: Target,
    ) {
        let key = format!("checks:{answer}");
        match book::action(ledger.blocks.get(&key)) {
            Action::Send { message } => {
                let message = message.to_owned();
                self.send_text(
                    config, settings, path, ledger, remote, session, &key, &message,
                )
                .await;
            }
            Action::Start => {
                let now = now_s();
                if let Some(wait) = ledger.checks.get(remote).filter(|wait| wait.key == key) {
                    return self.look_later(remote, Duration::from_secs(wait.delay(now)));
                }
                ledger
                    .checks
                    .insert(remote.to_owned(), Wait::new(key, url, target, now));
                save_working(path, &ledger);
                self.look_later(remote, LOOK);
            }
            Action::Nothing | Action::Read { .. } => self.look_later(remote, LOOK),
        }
    }
}
