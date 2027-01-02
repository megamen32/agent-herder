//! Read the current document only. A clear sibling tab cannot dismiss another tab's challenge.
use super::{operation, pace, DeepSeekReadError as Error, DeepSeekReader, ORIGIN};
use serde_json::{json, Value};
use std::{fs, io};

pub(super) struct Retry {
    key: String,
    attempts: usize,
    since: u64,
    last: u64,
}

#[derive(Debug, PartialEq)]
enum Step {
    Owner(&'static str),
    Wait(u64),
    Retry,
    Failed,
    Clear,
}

fn decide(screen: &Value, attempts: usize, last: u64, now: u64) -> Step {
    if screen["captcha"] == true {
        return Step::Owner("captcha");
    }
    if screen["path"]
        .as_str()
        .is_some_and(|s| s.starts_with("/sign_in"))
    {
        return Step::Owner("sign_in");
    }
    if !screen["key"].is_string() {
        return Step::Clear;
    }
    match [60_000, 120_000, 300_000].get(attempts) {
        None => Step::Failed,
        Some(delay) if now < last + delay => Step::Wait(last + delay),
        Some(_) => Step::Retry,
    }
}

fn load(account: &str, name: &str) -> Option<Value> {
    serde_json::from_slice(&fs::read(pace::path(account).ok()?.with_extension(name)).ok()?).ok()
}

// A tab redraw can briefly remove the challenge. Keep its original notification identity.
fn owner_since(ended: &Value, reason: &str, now: u64) -> u64 {
    let previous = &ended[reason];
    previous["since"].as_u64().filter(|_| {
        previous["at"].as_u64().is_some_and(|at| now.saturating_sub(at) < 15_000)
    }).unwrap_or(now)
}

// Serialize the transition across runners. Never hold this lock during CDP or notice delivery.
fn owner_lock(path: &std::path::Path) -> io::Result<fs::File> {
    fs::create_dir_all(path.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
    let lock = fs::File::options()
        .create(true)
        .append(true)
        .open(path.with_extension("owner-lock"))?;
    lock.try_lock().map_err(io::Error::other)?;
    Ok(lock)
}

fn task_state(step: &Step) -> Option<&'static str> {
    matches!(step, Step::Failed).then_some("failed")
}

pub(crate) fn delay(wait: &Value, now: u64) -> (&'static str, u64) {
    let code = match wait["reason"].as_str() {
        Some("captcha") => "deepseek_captcha",
        Some("sign_in") => "deepseek_sign_in",
        Some("pace") => "deepseek_pace",
        _ => "deepseek_refused",
    };
    (
        code,
        wait["until"]
            .as_u64()
            .map_or(5_000, |end| end.saturating_sub(now).max(1)),
    )
}

fn wait_file(chat: &str) -> String {
    if super::valid_id(chat) {
        format!("{chat}.wait")
    } else {
        "wait".into()
    }
}

/// A pace wait follows the limits in force now: a raised limit or an elapsed window ends it, never the stored `until`.
fn live_pace(mut wait: Value, until: Option<u64>) -> Option<Value> {
    if wait["reason"] == "pace" {
        wait["until"] = json!(until?);
    }
    Some(wait)
}

pub(crate) fn status(account: &str, chat: &str) -> Option<Value> {
    let wait = load(account, "owner").or_else(|| load(account, &wait_file(chat)))?;
    let until = if wait["reason"] == "pace" { pace::current_until(account).ok().flatten() } else { None };
    let mut wait = live_pace(wait, until)?;
    if wait.as_object_mut()?.remove("target").is_some() {
        wait["readsPaused"] = json!(true);
    }
    Some(wait)
}

impl DeepSeekReader {
    pub(super) fn observing_owner(&self) -> bool {
        self.returning.is_some()
            || load(&self.account_scope, "owner")
                .is_some_and(|wait| wait["target"] == self.identity().target_id)
    }

    fn record_owner(
        &self,
        path: &std::path::Path,
        reason: &str,
        now: u64,
    ) -> io::Result<()> {
        let _lock = owner_lock(path)?;
        if load(&self.account_scope, "owner").is_some() { return Ok(()); }
        let ended = load(&self.account_scope, "ended").unwrap_or_default();
        let since = owner_since(&ended, reason, now);
        pace::save(path, &json!({"reason":reason,"since":since,"until":null,"chat":self.route,
            "target":self.identity().target_id,"pendingWork":self.pending_route().is_some() || self.retry.is_some()}))
    }

    fn end_owner(&self, path: &std::path::Path, owner: &Value, now: u64) -> io::Result<()> {
        let _lock = owner_lock(path)?;
        if load(&self.account_scope, "owner").as_ref() != Some(owner) {
            return Ok(());
        }
        let mut ended = load(&self.account_scope, "ended").unwrap_or_else(|| json!({}));
        let reason = owner["reason"].as_str().ok_or(io::ErrorKind::InvalidData)?;
        ended[reason] = json!({"at":now,"since":owner["since"]});
        pace::save(&path.with_extension("ended"), &ended)?;
        fs::remove_file(path)
    }

    fn record(&self, reason: &str, since: u64, until: Option<u64>) -> io::Result<()> {
        let name = wait_file(&self.route);
        let path = pace::path(&self.account_scope)?.with_extension(&name);
        // A send that was refused before the press leaves no work behind: the chat then does not run.
        let work = self.pending_route().is_some() || self.retry.is_some();
        let wait = json!({"reason":reason,"since":since,"until":until,"chat":self.route,"failed":until.is_none(),"pendingWork":work});
        if load(&self.account_scope, &name).as_ref() != Some(&wait) {
            pace::save(&path, &wait)?;
        }
        Ok(())
    }

    fn clear_wait(&self) {
        let name = wait_file(&self.route);
        if let Some(wait) = load(&self.account_scope, &name)
            && wait["chat"] == self.route
            && let Ok(path) = pace::path(&self.account_scope)
        {
            let _ = fs::remove_file(path.with_extension(name));
        }
    }

    pub(super) fn reserve(&self) -> io::Result<bool> {
        if load(&self.account_scope, "owner").is_some() {
            return Ok(false);
        }
        if let Some(until) = pace::reserve(&self.account_scope)? {
            let since = load(&self.account_scope, &wait_file(&self.route))
                .filter(|v| v["chat"] == self.route && v["reason"] == "pace")
                .and_then(|v| v["since"].as_u64())
                .unwrap_or_else(pace::now);
            self.record("pace", since, Some(until))?;
            return Ok(false);
        }
        self.clear_wait();
        Ok(true)
    }

    pub(super) async fn wait_screen(&mut self) -> Result<(), Error> {
        if self.ready_screen().await? {
            return Ok(());
        }
        let wait = status(&self.account_scope, &self.route).unwrap_or_default();
        let (code, ms) = delay(&wait, pace::now());
        Err(Error::Paused(code, ms))
    }

    async fn return_after_login(&mut self, screen: &Value) -> Result<bool, Error> {
        if self.returning.is_none() {
            let route = if self.route.is_empty() {
                "/".to_owned()
            } else {
                format!("/a/chat/s/{}", self.route)
            };
            let left = if screen["pressed"] == true {
                0
            } else {
                screen["remaining"].as_u64().unwrap_or(0)
            };
            self.returning = Some((route.clone(), left));
            if !self.armed {
                self.armed = self.cdp.before_every_document(super::PAGE).await.is_ok();
            }
            let expression = format!("location.replace({})", json!(route));
            self.cdp.evaluate(&expression).await.map_err(Error::Cdp)?;
        }
        Ok(false)
    }

    pub(super) async fn ready_screen(&mut self) -> Result<bool, Error> {
        let screen = self
            .cdp
            .evaluate(&operation("screen()"))
            .await
            .map_err(Error::Cdp)?;
        if screen["origin"] != ORIGIN {
            return Err(Error::WrongOrigin);
        }
        if let Some(chat) = screen["path"]
            .as_str()
            .and_then(|p| p.strip_prefix("/a/chat/s/"))
            .filter(|id| super::valid_id(id))
        {
            self.route = chat.to_owned();
        }
        let now = pace::now();
        let key = screen["key"].as_str().unwrap_or_default();
        let retry = self.retry.as_ref().filter(|r| r.key == key);
        let attempts = retry.map_or(0, |r| r.attempts);
        let last = retry.map_or(now, |r| r.last);
        let since = retry.map_or(now, |r| r.since);
        let reason = screen["reason"].as_str().unwrap_or("refused");
        let step = if reason == "pace" {
            match pace::current_until(&self.account_scope) {
                Ok(Some(until)) => Step::Wait(until),
                Ok(None) => Step::Retry,
                Err(_) => decide(&screen, attempts, last, now),
            }
        } else {
            decide(&screen, attempts, last, now)
        };
        let path = pace::path(&self.account_scope)
            .map_err(|_| Error::InvalidResponse)?
            .with_extension("owner");
        let owner = load(&self.account_scope, "owner");
        if matches!(step, Step::Owner("sign_in")) && self.check_scope().await.is_ok() {
            return self.return_after_login(&screen).await;
        }
        if let Step::Owner(reason) = step {
            self.record_owner(&path, reason, now).map_err(|_| Error::InvalidResponse)?;
            return Ok(false);
        }
        if let Some(owner) = owner {
            if owner["reason"] == "captcha" && owner["target"] != self.identity().target_id {
                let tabs = self.cdp.list_targets().await.map_err(Error::Cdp)?;
                if tabs.iter().any(|tab| owner["target"] == tab.target_id) {
                    return Ok(false);
                }
            }
            if self.check_scope().await.is_err() {
                return Ok(false);
            }
            self.end_owner(&path, &owner, now)
                .map_err(|_| Error::InvalidResponse)?;
            if load(&self.account_scope, "owner").is_some() {
                return Ok(false);
            }
        }
        if let Some((route, left)) = &self.returning {
            if screen["path"] != *route || (*left > 0 && screen["loaded"] != true) {
                return Ok(false);
            }
            if *left > 0 && !self.route.is_empty() {
                let call = format!("resume({},{left})", json!(self.route));
                self.cdp
                    .evaluate(&operation(&call))
                    .await
                    .map_err(Error::Cdp)?;
            }
            self.returning = None;
        }
        match step {
            Step::Clear => {
                if self.retry.take().is_some() {
                    self.clear_wait();
                }
                return Ok(true);
            }
            Step::Wait(until) => {
                self.retry = Some(Retry {
                    key: key.into(),
                    attempts,
                    since,
                    last,
                });
                self.record(reason, since, Some(until))
                    .map_err(|_| Error::InvalidResponse)?;
            }
            Step::Retry => {
                if self.reserve().map_err(|_| Error::InvalidResponse)? {
                    self.retry = Some(Retry {
                        key: key.into(),
                        attempts: attempts + 1,
                        since,
                        last: now,
                    });
                    self.cdp
                        .evaluate(&operation(&format!("retry({})", json!(key))))
                        .await
                        .map_err(Error::Cdp)?;
                }
            }
            Step::Failed => {
                if task_state(&step) == Some("failed") {
                    self.tools = None;
                }
                self.record(reason, since, None)
                    .map_err(|_| Error::InvalidResponse)?;
                return Err(Error::InvalidResponse);
            }
            Step::Owner(_) => unreachable!(),
        }
        Ok(false)
    }
}

#[test]
fn redraw_keeps_the_original_identity_only_for_the_same_challenge() {
    for reason in ["captcha", "sign_in"] {
        let ended = json!({(reason):{"at":100_000,"since":90_000}});
        assert_eq!(owner_since(&ended, reason, 114_999), 90_000);
        assert_eq!(owner_since(&ended, reason, 115_000), 115_000);
    }
    assert_eq!(owner_since(&json!({"captcha":{"at":100_000,"since":90_000}}), "sign_in", 100_250), 100_250);
    assert_eq!(owner_since(&Value::Null, "captcha", 0), 0);
}

#[test]
fn no_more_ticks_after_retry_exhaustion() {
    let step = decide(&json!({"key":"-2"}), 3, 0, 0);
    assert_eq!(task_state(&step), Some("failed"));
    assert_eq!(task_state(&Step::Retry), None);
    assert_eq!(
        delay(&json!({"reason":"pace","until":60_000}), 20_000),
        ("deepseek_pace", 40_000)
    );
    assert_eq!(
        delay(&json!({"reason":"captcha"}), 0),
        ("deepseek_captcha", 5000)
    );
}

#[test]
fn precedence_and_retry_deadlines() {
    assert_eq!(wait_file(""), "wait");
    assert_eq!(wait_file("abcdefghijkl"), "abcdefghijkl.wait");
    let refusal = json!({"key":"-2"});
    for (screen, attempts, now, expected) in [
        (
            json!({"captcha":true,"key":"-2"}),
            3,
            0,
            Step::Owner("captcha"),
        ),
        (
            json!({"path":"/sign_in","key":"-2"}),
            1,
            0,
            Step::Owner("sign_in"),
        ),
        (refusal.clone(), 0, 0, Step::Wait(60000)),
        (refusal.clone(), 1, 120000, Step::Retry),
        (refusal.clone(), 2, 299999, Step::Wait(300000)),
        (refusal, 3, 0, Step::Failed),
        (json!({}), 3, 0, Step::Clear),
    ] {
        assert_eq!(decide(&screen, attempts, 0, now), expected);
    }
}

#[test]
fn a_pace_wait_follows_the_limits_in_force_now() {
    let stored = json!({"reason":"pace","since":1,"until":3_432_071,"chat":"c"});
    assert_eq!(live_pace(stored.clone(), None), None);
    assert_eq!(live_pace(stored, Some(5_000)).unwrap()["until"], 5_000);
    let owner = json!({"reason":"captcha","until":null});
    assert_eq!(live_pace(owner.clone(), None), Some(owner));
}
