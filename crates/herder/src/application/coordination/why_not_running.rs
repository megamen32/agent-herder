//! One decision for the board and the item inspector. No clock or I/O here.
use serde::Serialize;

#[cfg(unix)]
mod observe;
#[cfg(unix)]
pub(super) use observe::Durations;
#[cfg(unix)]
mod read;
#[cfg(unix)]
pub(super) use read::Schedule;

const MINUTE: i64 = 60_000;
pub(super) const QUIET_HOURS: i64 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Kind {
    Owner,
    Dependency,
    Due,
    Checks,
    Merge,
    Silent,
    Blocked,
    Disabled,
    Folder,
    NoModel,
    Places,
    TimeMark,
    ShortWindow,
    Week,
    Accounts,
    Queue,
    Offered,
    Planning,
    NoSize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum AboutWhen {
    Unknown,
    NextMinute,
    Estimate { ms: i64 },
    NotBefore { ms: i64 },
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Why {
    pub kind: Kind,
    name: Option<String>,
    about_when: AboutWhen,
    line: String,
}

#[derive(Clone, Default)]
struct Facts {
    closed: bool,
    owner: bool,
    dependencies: Vec<(String, Option<i64>)>,
    deferred: Option<Deferral>,
    checks: bool,
    merge: bool,
    silent: Option<(String, i64)>,
    blocked: Option<String>,
    running: bool,
    admission: Option<Kind>,
    estimate: Option<i64>,
    offered: Option<String>,
}

#[derive(Clone)]
struct Deferral {
    who: String,
    date: Option<i64>,
    condition: Option<String>,
    reason: Option<String>,
}

impl Facts {
    /// A dependency cannot finish any earlier than work can start on it.
    fn finish(&self, now: i64, duration: Option<i64>) -> Option<i64> {
        if self.running
            && !self.owner
            && !self.checks
            && !self.merge
            && self.blocked.is_none()
            && self.silent.is_none()
            && self.deferred.is_none()
            && self.dependencies.is_empty()
        {
            // Remaining duration of active work, if observable, is supplied by the snapshot.
            return Some(now.saturating_add(duration?));
        }
        let start = match decide(self, now)?.about_when {
            AboutWhen::Unknown => return None,
            AboutWhen::NextMinute => now.saturating_add(MINUTE),
            AboutWhen::Estimate { ms } => ms,
            // A due date is only a lower bound, even with duration known.
            AboutWhen::NotBefore { ms } => ms.max(self.estimate?),
        };
        // A zero queue estimate can place a dependency on the next hand-out.
        Some(start.saturating_add(duration?))
    }
}

fn moscow(ms: i64) -> Option<String> {
    let time = chrono::DateTime::from_timestamp_millis(ms)?;
    let offset = chrono::FixedOffset::east_opt(3 * 3600)?;
    Some(
        time.with_timezone(&offset)
            .format("%d.%m.%Y в %H:%M МСК")
            .to_string(),
    )
}

fn make(kind: Kind, name: Option<String>, text: String, mut about_when: AboutWhen) -> Why {
    let when = match about_when {
        AboutWhen::Unknown => None,
        AboutWhen::NextMinute => Some("в течение минуты".into()),
        AboutWhen::Estimate { ms } => moscow(ms).map(|t| format!("примерно {t}")),
        AboutWhen::NotBefore { ms } => moscow(ms).map(|t| format!("не раньше {t}")),
    };
    if when.is_none() {
        about_when = AboutWhen::Unknown;
    }
    let line = format!(
        "{} · Когда: {}.",
        text.trim_end_matches('.'),
        when.as_deref().unwrap_or("не знаю")
    );
    Why {
        kind,
        name,
        about_when,
        line,
    }
}

/// An unknown prerequisite prevents any forecast; otherwise the latest
/// known finish controls the wait. Stable name tie-breaks make the line
/// independent of the order in which the dependency list was assembled.
fn limiting_prerequisite(dependencies: &[(String, Option<i64>)]) -> Option<&(String, Option<i64>)> {
    dependencies.iter().min_by(|(a_name, a_time), (b_name, b_time)| {
        a_time.is_some().cmp(&b_time.is_some())
            .then_with(|| b_time.cmp(a_time))
            .then_with(|| a_name.cmp(b_name))
    })
}

fn decide(f: &Facts, now: i64) -> Option<Why> {
    use AboutWhen::*;
    use Kind::*;
    let estimated = |at: Option<i64>| {
        at.filter(|ms| *ms >= now)
            .map_or(Unknown, |ms| Estimate { ms })
    };
    if f.closed {
        return None;
    }
    let (kind, name, text, when) = if f.owner {
        (Owner, None, "Ждёт вашего решения".into(), Unknown)
    } else if let Some((name, finish)) = limiting_prerequisite(&f.dependencies) {
        // Independent prerequisites can run in parallel. The named one is
        // the unknown chain or the latest known finish, not the first row.
        let dated = f.deferred.as_ref().and_then(|d| d.date);
        let conditioned = f.deferred.as_ref().is_some_and(|d| d.condition.is_some());
        let other_unknown = f.estimate.is_none() || conditioned || f.checks || f.merge
            || f.blocked.is_some() || f.silent.is_some();
        // A prerequisite's finish is not a forecast of our start if some
        // other gate still has no known release time.
        let end = (!other_unknown).then(|| finish.zip(f.estimate).map(|(ms, room)| {
            ms.max(room).max(dated.unwrap_or(ms))
        })).flatten();
        let mut text = format!("Ждёт дело «{name}»");
        if f.dependencies.len() > 1 {
            text.push_str(&format!("; другие зависимости: {}", f.dependencies.len() - 1));
        }
        if other_unknown {
            text.push_str("; есть и другие условия запуска");
        } else if finish.is_some_and(|ms| f.estimate.is_some_and(|room| room > ms)
            || dated.is_some_and(|date| date > ms)) {
            text.push_str("; у самого дела есть более позднее ограничение");
        }
        (Dependency, Some(name.clone()), text, estimated(end))
    } else if let Some(d) = &f.deferred {
        let when = if d.condition.is_some() {
            Unknown
        } else {
            d.date.map_or(Unknown, |ms| NotBefore { ms })
        };
        let by = if d.who == "вы" {
            "Вы отложили".into()
        } else if d.who == "пастух" {
            "Отложил пастух".into()
        } else if d.who == "неизвестно кто" {
            "Отложено, кем неизвестно".into()
        } else {
            format!("Отложено по решению: {}", d.who)
        };
        let until = d
            .condition
            .as_ref()
            .map(|s| {
                if s.is_empty() {
                    " до выполнения условия".into()
                } else {
                    format!(" до выполнения условия: {s}")
                }
            })
            .unwrap_or_default();
        let reason = d
            .reason
            .as_ref()
            .map(|s| format!(": {s}"))
            .unwrap_or_default();
        (
            Due,
            Some(d.who.clone()),
            format!("{by}{until}{reason}"),
            when,
        )
    } else if f.checks {
        (
            Checks,
            None,
            "Ждёт завершения проверок GitHub".into(),
            Unknown,
        )
    } else if f.merge {
        (
            Merge,
            None,
            "Ждёт проверок GitHub или слияния изменений".into(),
            Unknown,
        )
    } else if let Some((name, hours)) = &f.silent {
        (
            Silent,
            Some(name.clone()),
            format!("Дело держит {name}, без новостей: {hours} ч"),
            Unknown,
        )
    } else if let Some(name) = &f.blocked {
        (
            Blocked,
            Some(name.clone()),
            format!("Дело застряло, им занимается {name}"),
            Unknown,
        )
    } else if f.running {
        return None;
    } else {
        let kind = f.admission.unwrap_or(Queue);
        let text = match kind {
            Disabled => "Раздача дел в проекте выключена",
            Folder => "Не найдена папка проекта",
            NoModel => "Нет разрешённой модели для этого дела",
            NoSize => "Не указан размер дела",
            Places => "Все места для работы заняты",
            TimeMark => "Подходящие аккаунты ждут отметки времени по недельному лимиту",
            ShortWindow => "У подходящих аккаунтов почти исчерпан лимит короткого окна",
            Week => "У подходящих аккаунтов исчерпан недельный лимит",
            Accounts => "Подходящие аккаунты пока недоступны",
            Planning => "Ждёт решения по плану",
            Offered => "Дело предложено, исполнитель ещё не взял его",
            Queue if f.estimate.is_some_and(|ms| ms > now.saturating_add(MINUTE)) => {
                "Ждёт своей очереди"
            }
            Queue => "Дело пока никто не взял",
            _ => unreachable!("only admission kinds belong here"),
        };
        let when = match (kind, f.estimate) {
            (Queue, Some(ms)) if ms <= now.saturating_add(MINUTE) => NextMinute,
            _ => estimated(f.estimate),
        };
        let text = if let (Offered, Some(who)) = (kind, &f.offered) {
            format!("Дело предложено: {who}; пока не принято")
        } else {
            text.into()
        };
        (kind, f.offered.clone(), text, when)
    };
    Some(make(kind, name, text, when))
}

#[cfg(test)]
#[path = "why_not_running/tests.rs"]
mod tests;
