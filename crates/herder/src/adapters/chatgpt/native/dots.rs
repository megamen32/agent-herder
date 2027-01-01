//! The Dot side of the ChatGPT page (effects only): run one `dots.js` operation, list the account's
//! Dots, read a room, and send into the Dot page that is open in the tab. Decisions live in
//! `chatgpt/dots.rs`.
use serde_json::{Value, json};
use std::time::Duration;
use tokio::time::{Instant, sleep};

use super::super::{ChatGptReadError, ChatGptReader, NormalizedMessage, dot_tasks, dots, passive::ConversationSnapshot, throttle};
use super::{NATIVE, ORIGIN, native_id, rendered};
use super::super::dots::history::Remembered;
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use crate::adapters::browser::{BrowserActivity, BrowserAttachment, BrowserSubmitError, Refusal};

#[path = "dot_receipt.rs"]
mod dot_receipt;
const DOTS: &str = super::dots_page::PAGE;
/// How long a clicked message may take to show up in the room before the send is unknown.
const RECEIPT_WINDOW: Duration = Duration::from_secs(20);
const RECEIPT_POLL: Duration = Duration::from_millis(500);
/// The Dot page mounts its composer a while after the URL is already the Dot's (1-3 s live).
const COMPOSER_WINDOW: Duration = Duration::from_secs(15);
const COMPOSER_POLL: Duration = Duration::from_millis(250);
/// How long a tab reuses the account's Dot list before it asks again.
const DOT_LIST_REUSE_MS: u64 = 600_000;

/// The rooms this runner has read, by account scope and Dot.
static ROOMS: Mutex<Option<HashMap<(String, String), Remembered>>> = Mutex::new(None);

fn rooms<T>(with: impl FnOnce(&mut HashMap<(String, String), Remembered>) -> T) -> T {
    with(ROOMS.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).get_or_insert_with(HashMap::new))
}

/// Provider requests go through the profile's gate: `None` means "no gate here" (go on), an `Err`
/// that the profile is cooling down. Room reads and the Dot list only respect a 429 cooldown: the
/// 15 s gap guards conversation fetches, and the autopilot's chat reads keep it taken most of the
/// time, so a gapped Dot read would miss about every second try (pro100, 20.12).
async fn gate(reader: &ChatGptReader) -> Result<Option<std::fs::File>, ChatGptReadError> {
    if !reader.cdp.is_bezbrowser() {
        return Ok(None);
    }
    match throttle::admission(&reader.cdp.identity().browser_context_id).await {
        Some(Some(file)) => Ok(Some(file)),
        Some(None) => Err(ChatGptReadError::ProviderStatus(429)),
        None => Ok(None),
    }
}

/// Where on the Dot page a send goes: the room, or the task opened beside it.
struct Room {
    tbo: String,
    task: bool,
    root: Option<String>,
}

impl Room {
    fn args(&self, mut args: Value) -> Value {
        args["tbo"] = json!(self.tbo);
        args["task"] = json!(self.task);
        args["root"] = json!(self.root);
        args
    }
}

impl ChatGptReader {
    async fn dots_op(&mut self, op: &str, mut args: Value, file: Option<std::fs::File>) -> Result<Value, ChatGptReadError> {
        args["op"] = json!(op);
        args["scope"] = json!(self.account_scope);
        // The page's own account pin stands in for a session request.
        args["cachePolicy"] = json!({"maxAge": 30_000, "reuse": 15_000});
        let expression = || format!("/* herder.chatgpt.{op} */\n({NATIVE})({DOTS},\n{args})");
        let mut result = self.cdp.site(op, args.clone(), expression).await.map_err(ChatGptReadError::Cdp)?;
        rendered::validate(&result, &self.account_scope)?;
        match (result["error"].as_str(), file) {
            (None, Some(file)) if result["network"] == true => {
                let _ = throttle::success(file);
            }
            (Some("provider"), Some(file)) if result["status"] == 429 => {
                let _ = throttle::block(file, result["retryAfter"].as_str(), op);
            }
            _ => {}
        }
        match result["error"].as_str() {
            None => result.get_mut("value").map(Value::take).ok_or(ChatGptReadError::InvalidResponse),
            Some("provider") => Err(ChatGptReadError::ProviderStatus(
                result["status"].as_u64().and_then(|s| u16::try_from(s).ok()).unwrap_or(0),
            )),
            Some("preflight") => Err(ChatGptReadError::ComposerPreflight(Refusal::composer(result["blocker"].as_str()))),
            Some(_) => Err(ChatGptReadError::InvalidResponse),
        }
    }

    /// The account's chats (`/c/<id>`) and Dots, Dots first.
    pub async fn list_native_ids(&mut self, limit: usize) -> Result<Vec<String>, ChatGptReadError> {
        let limit = limit.min(1000);
        let chats = self.native("list", json!({"limit": limit})).await.and_then(|value| {
            let ids: Vec<String> = serde_json::from_value(value).map_err(|_| ChatGptReadError::InvalidResponse)?;
            let mut seen = HashSet::new();
            if ids.len() > limit || ids.iter().any(|id| !native_id(id) || !seen.insert(id)) {
                return Err(ChatGptReadError::InvalidResponse);
            }
            Ok(ids)
        });
        // The account's Dots lead the list (fail open: none when they cannot be listed now).
        let dots = self.dot_sessions().await;
        dots::listing(dots, chats, limit)
    }

    /// The account's Dots as sessions. Fail open: a Dot that cannot be listed now is left out.
    pub(in crate::adapters::chatgpt) async fn dot_sessions(&mut self) -> Vec<String> {
        let (file, denied) = match gate(self).await {
            Ok(file) => (file, false),
            Err(_) => (None, true),
        };
        match self.dots_op("dotList", json!({"gateDenied": denied, "reuseMs": DOT_LIST_REUSE_MS}), file).await {
            Ok(list) => dots::sessions(&list),
            Err(error) => {
                crate::qlog!("warning: chatgpt Dots not listed: {error:?}");
                Vec::new()
            }
        }
    }

    pub(in crate::adapters::chatgpt) async fn dot_snapshot(&mut self, remote: &str) -> Result<ConversationSnapshot, ChatGptReadError> {
        if let Some((dot, topic)) = dot_tasks::placed(remote) {
            return self.dot_task_snapshot(dot, topic).await;
        }
        self.room_snapshot(remote, &[]).await
    }

    pub(crate) async fn room_snapshot(&mut self, remote: &str, roots: &[String]) -> Result<ConversationSnapshot, ChatGptReadError> {
        let tbo = dots::tbo_id(remote).ok_or(ChatGptReadError::InvalidResponse)?;
        let file = match gate(self).await {
            Ok(file) => file,
            // No request now: the Dot page open in this tab still shows the room.
            Err(error) if !roots.is_empty() => return Err(error),
            Err(error) => {
                let rows = self.dots_op("dotRows", json!({"tbo": tbo}), None).await.map_err(|_| error)?;
                return Ok(ConversationSnapshot { messages: dots::rendered(&rows["rows"]), omitted: Some(true), contiguous_tail_start: None });
            }
        };
        let value = self.dots_op("dotRead", json!({"tbo": tbo}), file).await?;
        let own = dots::owner(&value["tbo"]).ok_or(ChatGptReadError::InvalidResponse)?;
        let messages = dots::room_messages(&value["page"], own, roots);
        Ok(ConversationSnapshot {
            omitted: Some(dots::more_before(&value["page"])),
            contiguous_tail_start: None,
            messages,
        })
    }

    /// The caller's bounded display read: only a room history is paged; task
    /// transcripts and ordinary conversations keep their existing read path.
    pub(crate) async fn read_conversation_limited(&mut self, remote: &str, limit: usize, roots: &[String]) -> Result<Vec<NormalizedMessage>, ChatGptReadError> {
        if !dots::is_session(remote) { return self.read_conversation(remote).await; }
        Ok(self.filtered_history(remote, limit, roots).await?.messages)
    }

    #[cfg(test)]
    async fn dot_history_snapshot(&mut self, remote: &str, limit: usize) -> Result<ConversationSnapshot, ChatGptReadError> {
        self.filtered_history(remote, limit, &[]).await
    }

    async fn filtered_history(&mut self, remote: &str, limit: usize, roots: &[String]) -> Result<ConversationSnapshot, ChatGptReadError> {
        use dots::FirstHistory;
        let tbo=dots::tbo_id(remote).ok_or(ChatGptReadError::InvalidResponse)?;
        // Keep the existing cooldown/display fallback on the first read; a
        // later refusal stops at the last verified suffix and never retries.
        let file=match gate(self).await {
            Ok(file)=>file,
            Err(error) if !roots.is_empty()=>return Err(error),
            Err(error)=>{
                let rows=self.dots_op("dotRows",json!({"tbo":tbo}),None).await.map_err(|_| error)?;
                return Ok(ConversationSnapshot { messages:dots::rendered(&rows["rows"]), omitted:Some(true), contiguous_tail_start:None });
            }
        };
        let base=json!({"tbo":tbo,"history":true,"limit":20});
        let first=self.dots_op("dotRead", base.clone(), file).await?;
        let mut history=match dots::first_history(&tbo,&first["tbo"],&first["page"],limit).map_err(|_|ChatGptReadError::InvalidResponse)? {
            FirstHistory::Page(history)=>history,
            FirstHistory::Legacy(messages)=>{
                let messages = if roots.is_empty() { messages } else {
                    dots::room_messages(&first["page"], dots::owner(&first["tbo"]).ok_or(ChatGptReadError::InvalidResponse)?, roots)
                };
                return Ok(ConversationSnapshot { messages, omitted:Some(true), contiguous_tail_start:None });
            }
        };
        history.exclude_children(roots);
        let started=Instant::now();
        let room=(self.account_scope.clone(),tbo.clone());
        let known=rooms(|map|map.get(&room).cloned());
        self.older_history(&tbo, &base, &mut history, known.as_ref()).await?;
        if let Some(line)=super::diag::dot_pages(history.pages(),started.elapsed().as_millis()) { super::diag::emit(&line); }
        if let Some(seen)=history.remember() { rooms(|map|map.insert(room,seen)); }
        let result=history.finish().map_err(|_|ChatGptReadError::InvalidResponse)?;
        Ok(ConversationSnapshot { messages:result.messages, omitted:Some(result.omitted), contiguous_tail_start:None })
    }

    /// Re-read the checked feed for an explicit export. Never substitute the
    /// remembered/display history: it can omit picker actions or retain an old edit.
    pub(crate) async fn dot_archive(&mut self, remote: &str) -> Result<Value, ChatGptReadError> {
        let tbo = dots::tbo_id(remote).ok_or(ChatGptReadError::InvalidResponse)?;
        let base = json!({"tbo":tbo,"history":true,"limit":20});
        let file = gate(self).await?;
        let first = self.dots_op("dotRead", base.clone(), file).await?;
        let mut history = dots::history::RoomHistory::start_archive(&tbo, &first["tbo"], &first["page"])
            .map_err(|_| ChatGptReadError::InvalidResponse)?;
        self.older_history(&tbo, &base, &mut history, None).await?;
        history.finish_archive().map_err(|_| ChatGptReadError::InvalidResponse)
    }

    async fn older_history(
        &mut self,
        tbo: &str,
        base: &Value,
        history: &mut dots::history::RoomHistory,
        known: Option<&Remembered>,
    ) -> Result<(), ChatGptReadError> {
        use dots::history::RoomBinding;
        if let Some(known)=known { history.recall(known); }
        while let Some(before)=history.older_cursor().map(str::to_owned) {
            let file=match gate(self).await {
                Ok(file)=>file,
                Err(_)=>{ let _=history.older_failed(&before); break; }
            };
            let mut args=base.clone(); args["before"]=json!(before);
            let page=match self.dots_op("dotRead",args,file).await {
                Ok(page)=>page,
                Err(error @ (ChatGptReadError::AccountMismatch | ChatGptReadError::WrongOrigin))=>return Err(error),
                Err(_)=>{ let _=history.older_failed(&before); break; }
            };
            let Some(observed)=RoomBinding::from_tbo(tbo,&page["tbo"]) else {
                let _=history.older_failed(&before); break;
            };
            if history.accept_older(&before,&observed,&page["page"]).is_err() { break; }
            if let Some(known)=known { history.recall(known); }
        }
        Ok(())
    }

    /// What the Dot page open in this tab says about its tasks: it opens the panel (and the task `topic`), looks at what the
    /// page loads for itself, and closes them again. `keep`: the opened task stays open for a send into it.
    async fn dot_tasks(&mut self, tbo: &str, topic: Option<&str>, keep: bool) -> Result<Value, ChatGptReadError> {
        // The page's own requests count against the account too: none while it is cooling down, and a 429 starts that.
        let file = gate(self).await?;
        let started = Instant::now();
        let mut answer = self.dots_op("dotTasks", json!({"tbo": tbo, "topic": topic, "keep": keep}), file).await?;
        if let Some(timings) = answer.as_object_mut().and_then(|object| object.remove("timingMs")) {
            if topic.is_some() && !keep {
                if let Some(line) = super::diag::dot_task_steps(&timings, started.elapsed().as_millis()) { super::diag::emit(&line); }
            }
        }
        Ok(answer)
    }

    /// The tasks of the Dot this tab shows; `None` when the page did not tell (no panel, no answer).
    pub(crate) async fn dot_task_list(&mut self, remote: &str) -> Result<Option<Value>, ChatGptReadError> {
        let tbo = dots::tbo_id(remote).ok_or(ChatGptReadError::InvalidResponse)?;
        let answer = self.dot_tasks(&tbo, None, false).await?;
        Ok(answer["tasks"].is_array().then_some(answer))
    }

    async fn dot_task_snapshot(&mut self, dot: &str, topic: &str) -> Result<ConversationSnapshot, ChatGptReadError> {
        let tbo = dots::tbo_id(dot).ok_or(ChatGptReadError::InvalidResponse)?;
        if dot_tasks::reply_id(topic).is_some() {
            let file = gate(self).await?;
            let value = self.dots_op("dotRead", json!({"tbo":tbo,"replyRoot":topic}), file).await?;
            let own = dots::owner(&value["tbo"]).ok_or(ChatGptReadError::InvalidResponse)?;
            let messages = dots::messages(&value["page"], own);
            if messages.is_empty() { return Err(ChatGptReadError::InvalidResponse); }
            return Ok(ConversationSnapshot { messages, omitted:Some(true), contiguous_tail_start:None });
        }
        let answer = self.dot_tasks(&tbo, Some(topic), false).await?;
        let (messages, more) = dot_tasks::transcript(&answer).ok_or(ChatGptReadError::InvalidResponse)?;
        Ok(ConversationSnapshot { omitted: Some(more), contiguous_tail_start: None, messages })
    }

    /// A messaging room takes a message at any time.
    pub(in crate::adapters::chatgpt) fn dot_activity() -> BrowserActivity {
        BrowserActivity::Idle
    }

    /// Type `text` into the Dot page open in this tab (into its room, or into the task `remote` places), press Send, and wait
    /// for the page to show it. Before the click every failure is `BeforeSend`/`Refused`; after it, only a receipt proves the
    /// send and its absence is `Unknown` (never retried here).
    pub(in crate::adapters::chatgpt) async fn submit_dot(&mut self, remote: &str, text: &str, files: &[BrowserAttachment]) -> Result<(String, String), BrowserSubmitError> {
        use BrowserSubmitError::BeforeSend;
        let (dot, topic) = dot_tasks::placed(remote).map_or((remote, None), |(dot, topic)| (dot, Some(topic)));
        let tbo = dots::tbo_id(dot).ok_or(BeforeSend)?;
        let page = format!("{ORIGIN}{}", dots::path(dot));
        if self.cdp.href().await.ok().as_ref().and_then(Value::as_str) != Some(page.as_str()) {
            return Err(BeforeSend);
        }
        let started = Instant::now();
        let mut ends = Vec::new();
        // An opened task takes what is typed: it is the one meant, or it is closed before a send into the room.
        let ready = match topic {
            Some(_) => self.dot_tasks(&tbo, topic, true).await.is_ok_and(|answer| dot_tasks::transcript(&answer).is_some()),
            None => self.close_dot_task(&tbo).await,
        };
        if !ready {
            return Err(BeforeSend);
        }
        ends.push(("task", started.elapsed().as_millis()));
        let root = topic.filter(|id| dot_tasks::reply_id(id).is_some()).map(str::to_owned);
        let outcome = self.submit_opened_dot(&Room { tbo: tbo.clone(), task: topic.is_some(), root }, text, files, started, &mut ends).await;
        ends.push(("end", started.elapsed().as_millis()));
        super::diag::emit(&super::diag::dot_steps(&ends, &outcome));
        if topic.is_some() && !self.close_dot_task(&tbo).await {
            crate::qlog!("warning: chatgpt Dot task was left open after a send");
        }
        outcome.map(|id| (remote.to_owned(), id))
    }

    async fn close_dot_task(&mut self, tbo: &str) -> bool {
        self.dots_op("dotTaskClose", json!({"tbo": tbo}), None).await.is_ok_and(|answer| answer["closed"] == true)
    }

    async fn submit_opened_dot(&mut self, room: &Room, text: &str, files: &[BrowserAttachment], started: Instant, ends: &mut Vec<(&'static str, u128)>) -> Result<String, BrowserSubmitError> {
        use BrowserSubmitError::{BeforeSend, Refused};
        let before = self.mounted_composer(room).await.map_err(|_| BeforeSend)?;
        ends.push(("composer", started.elapsed().as_millis()));
        if before["foreignAttachments"] == true { return Err(Refused(Refusal::ForeignDraftAttachments)); }
        let draft = match dots::composer_plan(&before) {
            dots::ComposerPlan::Ready => None,
            dots::ComposerPlan::Unavailable => return Err(Refused(Refusal::Editor)),
            dots::ComposerPlan::SaveDraft(draft) => {
                // Somebody's draft: take it out (only that exact text), send ours, then put it back.
                let cleared = self.dots_op("dotClear", room.args(json!({"text": draft})), None).await;
                if !cleared.is_ok_and(|v| v["cleared"] == true) {
                    return Err(Refused(Refusal::ForeignDraftSaveFailed));
                }
                crate::qlog!("warning: chatgpt Dot draft saved for the send; it is put back afterwards");
                Some(draft)
            }
        };
        let outcome = self.type_and_send_dot(room, text, files, &before["rows"], started, ends).await;
        if let Some(draft) = draft
            && !self.restore_dot_draft(room, &draft).await
        {
            crate::qlog!("warning: chatgpt Dot draft was not put back: {} chars", draft.chars().count());
        }
        outcome
    }

    /// The composer state once the page has mounted it, or the last state seen after the window.
    async fn mounted_composer(&mut self, room: &Room) -> Result<Value, ChatGptReadError> {
        let deadline = Instant::now() + COMPOSER_WINDOW;
        loop {
            let state = self.dots_op("dotComposer", room.args(json!({})), None).await?;
            if dots::composer_plan(&state) != dots::ComposerPlan::Unavailable || Instant::now() >= deadline {
                return Ok(state);
            }
            sleep(COMPOSER_POLL).await;
        }
    }

    async fn type_dot(&mut self, room: &Room, text: &str, ticket: &str) -> Result<(), ChatGptReadError> {
        if !self.cdp.is_bezbrowser() {
            return self.dots_op("dotFill", room.args(json!({"text": text})), None).await.map(|_| ());
        }
        let args = room.args(json!({"op": "dotComposer", "scope": self.account_scope, "cdpInput": true,
            "text": text, "ticket": ticket, "cachePolicy": {"maxAge": 30_000, "reuse": 15_000}}));
        let fill = format!("/* herder.chatgpt.dotFill */\n({NATIVE})({DOTS},\n{args})");
        self.cdp.site("fill", args, || fill).await.map(|_| ()).map_err(ChatGptReadError::Cdp)
    }

    async fn type_and_send_dot(&mut self, room: &Room, text: &str, files: &[BrowserAttachment], before: &Value, started: Instant, ends: &mut Vec<(&'static str, u128)>) -> Result<String, BrowserSubmitError> {
        use BrowserSubmitError::{BeforeSend, Refused, Unknown};
        use std::hash::{BuildHasher, RandomState};
        let ticket = format!("dot-{}", RandomState::new().hash_one(()));
        let upload = (!files.is_empty()).then_some(ticket.as_str());
        if let Some(ticket) = upload { self.prepare_dot_upload(room, ticket, files).await?; }
        if self.type_dot(room, text, &ticket).await.is_err() {
            if let Some(ticket) = upload { self.release_dot_upload(room, ticket, true).await; }
            return Err(BeforeSend);
        }
        ends.push(("typed", started.elapsed().as_millis()));
        let click = self.dots_op("dotClick", room.args(json!({"text": text,"ticket":upload})), None).await.map_err(|error| match error {
            ChatGptReadError::ComposerPreflight(reason) => Refused(reason),
            _ => Unknown,
        });
        if let Some(ticket) = upload { self.release_dot_upload(room, ticket, click.as_ref().is_ok_and(|v| v["clicked"] != true)).await; }
        let click = click?;
        if click["clicked"] != true {
            if upload.is_some() { let _ = self.dots_op("dotClear", room.args(json!({"text":text})), None).await; }
            crate::qlog!("warning: chatgpt Dot send not clicked: {}", click["reason"]);
            return Err(BeforeSend);
        }
        ends.push(("clicked", started.elapsed().as_millis()));
        let deadline = Instant::now() + RECEIPT_WINDOW;
        let mut next_read = Instant::now();
        while Instant::now() < deadline {
            sleep(RECEIPT_POLL).await;
            if let Ok(rows) = self.dots_op("dotRows", room.args(json!({})), None).await
                && let Some(id) = dots::receipt(before, &rows["rows"], text)
            {
                if upload.is_some() {
                    if rows["attachmentSlotEmpty"] != true || Instant::now() < next_read { continue; }
                    let count = tokio::time::timeout_at(deadline, async {
                        let file = gate(self).await.ok()?;
                        let persisted = self.dots_op("dotRead", room.args(json!({"history":true,"limit":20,"receiptRead":true})), file).await.ok()?;
                        dots::persisted_attachment_count(&persisted, &room.tbo, &id)
                    }).await.ok().flatten();
                    next_read = Instant::now() + Duration::from_secs(2);
                    match dot_receipt::step(count, Instant::now() < deadline) {
                        dot_receipt::Step::Known(count) => self.dot_warning = dots::attachment_warning(files.len(), count),
                        dot_receipt::Step::Retry => continue,
                        dot_receipt::Step::Unknown => return Err(Unknown),
                    }
                }
                ends.push(("receipt", started.elapsed().as_millis()));
                return Ok(id);
            }
        }
        Err(Unknown)
    }

    async fn prepare_dot_upload(&mut self, room: &Room, ticket: &str, files: &[BrowserAttachment]) -> Result<(), BrowserSubmitError> {
        let refused = BrowserSubmitError::Refused(Refusal::Attachments);
        let names: Vec<_> = files.iter().map(|file| &file.name).collect();
        let args = || room.args(json!({"ticket":ticket,"names":names}));
        let picker = self.dots_op("dotPicker", args(), None).await;
        let Some(selector) = picker.as_ref().ok().and_then(Value::as_str) else {
            self.release_dot_upload(room, ticket, true).await;
            return Err(refused);
        };
        if self.cdp.upload_files(selector, files).await.is_ok() {
            let deadline = Instant::now() + Duration::from_secs(10);
            while Instant::now() < deadline {
                if self.dots_op("dotUploadReady", args(), None).await.is_ok_and(|v| v == true) { return Ok(()); }
                sleep(COMPOSER_POLL).await;
            }
        }
        self.release_dot_upload(room, ticket, true).await;
        Err(refused)
    }

    async fn release_dot_upload(&mut self, room: &Room, ticket: &str, cleanup: bool) {
        let _ = self.dots_op("dotUploadRelease", room.args(json!({"ticket":ticket,"cleanup":cleanup})), None).await;
    }

    /// Put a saved draft back into the Dot composer, only while it is empty, and see that it is there.
    async fn restore_dot_draft(&mut self, room: &Room, draft: &str) -> bool {
        let (mut typed, mut looks) = (0, 0);
        loop {
            let Ok(state) = self.dots_op("dotComposer", room.args(json!({})), None).await else { return false };
            match dots::draft_step(&dots::composer_plan(&state), typed, looks) {
                dots::DraftStep::Done(back) => return back,
                dots::DraftStep::Look => { looks += 1; sleep(COMPOSER_POLL).await; }
                dots::DraftStep::Type => {
                    // A refused typing counts too: the next look tells whether to try again.
                    let _ = self.type_dot(room, draft, "dot-draft").await;
                    (typed, looks) = (typed + 1, 0);
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "dots_history_test.rs"]
mod history_tests;
