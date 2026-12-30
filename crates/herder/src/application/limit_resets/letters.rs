//! What the owner is told, and once per event. Pure.
use super::{
    journal::{Journal, State},
    plan::{self, HOUR},
    settings::Settings,
};

const DAY: i64 = 24 * HOUR;
/// A provider may be busy for a while; longer than this the owner should know.
const BLIND: i64 = 3 * HOUR;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Letter {
    pub key: String,
    /// The owner has to do something, or a reset is lost.
    pub important: bool,
    pub text: String,
}

fn moscow(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms + 3 * HOUR)
        .map(|at| at.format("%d.%m %H:%M МСК").to_string())
        .unwrap_or_default()
}

fn window(name: &str) -> &'static str {
    match name {
        "weekly" => "недельный сброс",
        "session" => "сброс пятичасового лимита",
        "model" => "сброс недельного лимита одной модели",
        _ => "полный сброс",
    }
}

/// Letters not sent yet, in a stable order.
pub fn pending(journal: &Journal, settings: &Settings, now: i64) -> Vec<Letter> {
    let mut letters = Vec::new();
    let mut add = |key: String, important: bool, text: String| letters.push(Letter { key, important, text });
    for (id, account) in &journal.accounts {
        let who = &account.label;
        let early = if settings.spends_exhausted(&account.provider) { "при исчерпанном лимите или " } else { "" };
        let units = plan::units(id, &account.resets, settings.lead_ms);
        for unit in &units {
            let (key, what) = (&unit.key, window(&unit.reset.window));
            let (due, end) = (moscow(unit.due_ms), moscow(unit.expires_ms));
            let claim = journal.claims.get(key);
            let settled = claim.is_some_and(|claim| claim.state.settled());
            if settled {
                continue;
            }
            if now >= unit.expires_ms {
                let why = claim
                    .map(|claim| claim.detail.as_str())
                    .or(account.failure.as_deref())
                    .map_or("попыток не было", reason);
                let fate = match claim {
                    Some(claim) if claim.state == State::Unknown => "применился ли он, неизвестно",
                    _ => "применить не удалось",
                };
                add(format!("missed:{key}"), true, format!("{who}: срок ({what}) вышел {end}, {fate}: {why}."));
                continue;
            }
            add(format!("found:{key}"), false, format!("{who}: есть {what}, сгорает {end}. Применю сам {early}{due}."));
            if let Some(claim) = claim {
                add(
                    format!("trouble:{key}"),
                    true,
                    format!("{who}: {what} пока не применился ({}). Повторяю каждые 5 минут до {end}.", reason(&claim.detail)),
                );
            }
        }
        let holds = units.iter().any(|unit| {
            unit.expires_ms > now && !journal.claims.get(&unit.key).is_some_and(|claim| claim.state.settled())
        });
        if let (true, Some(why), Some(since)) = (holds, &account.look.failure, account.look.failing_since_ms)
            && now - since >= HOUR
            && !renews_by_itself(why)
        {
            add(
                format!("unmeasured:{id}"),
                true,
                format!("{who}: не вижу, сколько лимита потрачено ({}). Если он кончится раньше срока, сброс нужно применить вручную.", reason(why)),
            );
        }
        let Some(failure) = account.failure.as_ref().filter(|failure| !renews_by_itself(failure)) else { continue };
        let burning = units.iter().filter(|unit| {
            unit.expires_ms > now
                && unit.expires_ms - now < 2 * DAY
                && !journal.claims.get(&unit.key).is_some_and(|claim| claim.state.settled())
        });
        let long = account.failing_since_ms.is_some_and(|since| now - since >= BLIND);
        if let Some(unit) = burning.min_by_key(|unit| unit.expires_ms) {
            let end = moscow(unit.expires_ms);
            add(
                format!("blind:{}", unit.key),
                true,
                format!("{who}: сброс сгорает {end}, а прочитать аккаунт сейчас не могу ({}). Попробую применить по последним данным.", reason(failure)),
            );
        } else if long || needs_owner(failure) {
            add(
                format!("unread:{id}:{failure}"),
                true,
                format!("{who}: не могу узнать, есть ли бесплатные сбросы ({}). Если они есть, сами не применятся.", reason(failure)),
            );
        }
    }
    for (key, claim) in &journal.claims {
        let account = key.split_once('/').and_then(|(id, _)| journal.accounts.get(id));
        let who = account.map_or("Аккаунт", |account| account.label.as_str());
        match claim.state {
            State::Done => add(format!("done:{key}"), false, format!("{who}: сброс применён {}.", moscow(claim.last_at_ms))),
            State::Gone => add(format!("gone:{key}"), true, format!("{who}: сброса уже нет: {}.", reason(&claim.detail))),
            _ => {}
        }
    }
    letters.retain(|letter| !journal.told.contains_key(&letter.key));
    letters
}

/// The owner reads these words; an unknown code is shown as it came.
fn reason(code: &str) -> &str {
    match code {
        "auth" | "login_expired" => "вход устарел, нужно войти заново",
        "access_renewing" => "вход есть, лимиты сейчас не известны: Claude Code обновит доступ сам при следующем запуске",
        "login_required" => "нет входа в аккаунт",
        "login_missing" => "вход пропал с этого сервера",
        "rate_limited" => "провайдер просит подождать",
        "provider_unreachable" | "no_answer" | "no answer yet" => "провайдер не ответил",
        "not_limited" | "nothing_to_reset" => "лимит ещё почти не потрачен, провайдер не даёт сбросить",
        "usage_unsupported" => "для этого провайдера пока не умею",
        "claude_cli_unavailable" => "на сервере не запускается Claude CLI",
        "client_version" => "провайдер требует более новую версию Claude CLI",
        other => other,
    }
}

/// A sign-in only the owner can renew is worth saying at once.
fn needs_owner(failure: &str) -> bool {
    matches!(failure, "login_expired" | "login_required" | "auth")
}

/// Signed in, only the short access token ran out: Claude Code renews it at its
/// next start, so the owner is never told about it.
pub(crate) fn renews_by_itself(failure: &str) -> bool {
    failure == "access_renewing"
}

#[cfg(test)]
#[path = "letters_tests.rs"]
mod tests;
