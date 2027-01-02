//! Run as a separate user service: the alert does not need the HTTP server,
//! a workflow tick, Node, or a functioning workflow host.
use herder::workflows::{CronHealth, CronWatch};
use reqwest::{Client, Url};
use serde_json::{Value, json};
use std::{
    env,
    os::unix::fs::MetadataExt,
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

fn alarm(project: &str, recipient: &str, scope: &str, outage: Outage) -> (String, Value) {
    let (key, reason) = match outage {
        Outage::NoAdmission { since_ms } => (
            format!("herder-cron-stalled:{scope}:{since_ms}"),
            "есть просроченные расписания, но за пять минут не принят ни один запуск. Причина отказа — в диагностике автоматизации и журнале Herder.",
        ),
        Outage::Unreadable { changed_ms } => (
            format!("herder-cron-unreadable:{scope}:{changed_ms}"),
            "хранилище расписаний не читается пять минут, поэтому неизвестно, идут ли запуски. Причина — в журнале сторожа.",
        ),
    };
    let payload = json!({
        "schema": "notify.event.v1",
        "project": project,
        "recipient": recipient,
        "kind": "incident",
        "severity": "critical",
        "producer": "agent-herder",
        "event_type": "herder.cron-stalled",
        "title": "Herder: остановились расписания",
        "body": format!("{scope}: {reason}"),
        "correlation_id": key,
        "dedup_key": key,
    });
    (key, payload)
}

/// What the observer carries between two looks at the store.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Watched {
    acknowledged: Option<Outage>,
    unreadable_since: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outage {
    NoAdmission {
        since_ms: u64,
    },
    /// Named by the store's last change (also of its permissions), which an
    /// observer restart keeps.
    Unreadable {
        changed_ms: u64,
    },
}

#[derive(Debug, PartialEq, Eq)]
enum Step {
    Alarm(Outage),
    Wait { ms: u64 },
}

const LOOK_MS: u64 = 10_000;
/// A store nobody can read is also a scheduler that cannot start anything.
const UNREADABLE_MS: u64 = 5 * 60 * 1000;

/// `Err` is a store that could not be read, with the time of its last change.
fn step(watched: Watched, now: u64, health: Result<CronHealth, u64>) -> (Watched, Step) {
    let unreadable_since = health
        .is_err()
        .then(|| watched.unreadable_since.unwrap_or(now));
    let watched = Watched {
        unreadable_since,
        ..watched
    };
    let outage = match health {
        Ok(CronHealth::Stalled { since_ms }) => Some(Outage::NoAdmission { since_ms }),
        Err(changed_ms) => unreadable_since
            .filter(|since| now.saturating_sub(*since) >= UNREADABLE_MS)
            .map(|_| Outage::Unreadable { changed_ms }),
        _ => None,
    };
    let step = match outage {
        Some(outage) if watched.acknowledged != Some(outage) => Step::Alarm(outage),
        _ => Step::Wait {
            ms: match health {
                Ok(CronHealth::BeforeDeadline { deadline_ms }) => {
                    deadline_ms.saturating_sub(now).min(LOOK_MS)
                }
                _ => LOOK_MS,
            },
        },
    };
    (watched, step)
}

/// Zero when even the file's time cannot be read.
fn last_change_ms(path: &Path) -> u64 {
    std::fs::metadata(path).map_or(0, |meta| {
        let seconds = u64::try_from(meta.ctime()).unwrap_or(0);
        let nanos = u64::try_from(meta.ctime_nsec()).unwrap_or(0);
        seconds * 1000 + nanos / 1_000_000
    })
}

/// The token must not cross a network unencrypted.
fn may_carry_token(endpoint: &Url) -> bool {
    let local = matches!(
        endpoint.host_str(),
        Some("127.0.0.1" | "localhost" | "[::1]")
    );
    endpoint.scheme() == "https" || (endpoint.scheme() == "http" && local)
}

pub async fn run(path: &Path, scope: &str) -> Result<(), Box<dyn std::error::Error>> {
    if !path.is_absolute()
        || scope.is_empty()
        || scope.len() > 128
        || !scope
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
    {
        return Err(
            "cron watch needs an absolute workflow store path and a unique instance name".into(),
        );
    }
    let endpoint: Url = env::var("NOTIFY_CENTER_EVENT_URL")?
        .parse()
        .map_err(|_| "invalid Notice Place event URL")?;
    if !may_carry_token(&endpoint) {
        return Err("Notice Place event URL must be https, or http on this machine".into());
    }
    let token = env::var("NOTIFY_CENTER_TOKEN")?;
    let project = env::var("NOTIFY_CENTER_PROJECT")?;
    let recipient = env::var("NOTIFY_CENTER_RECIPIENT")?;
    if [&token, &project, &recipient]
        .iter()
        .any(|value| value.trim().is_empty())
    {
        return Err("cron watch requires the Notice Place token, project and recipient".into());
    }
    let client = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(8))
        .build()?;
    let watch = CronWatch::open(path);
    let mut watched = Watched::default();
    eprintln!("cron watch started: {scope}");
    loop {
        let age = SystemTime::now().duration_since(UNIX_EPOCH)?;
        let now = u64::try_from(age.as_millis())?;
        let health = watch.health_at(now).map_err(|error| {
            eprintln!("cron watch cannot read {scope}: {error}");
            last_change_ms(path)
        });
        let (next, decision) = step(watched, now, health);
        watched = next;
        let outage = match decision {
            Step::Alarm(outage) => outage,
            Step::Wait { ms } => {
                tokio::time::sleep(Duration::from_millis(ms)).await;
                continue;
            }
        };
        let (key, body) = alarm(&project, &recipient, scope, outage);
        // Notice Place returns the same receipt for an exact retry with this key,
        // including after an ambiguous timeout or an observer restart.
        match client
            .post(endpoint.clone())
            .bearer_auth(&token)
            .header("idempotency-key", &key)
            .json(&body)
            .send()
            .await
        {
            Ok(response) if response.status().is_success() => {
                watched.acknowledged = Some(outage);
                eprintln!("cron watch: Notice Place accepted {key}");
            }
            Ok(response) => eprintln!(
                "cron watch: Notice Place refused {key}: HTTP {}",
                response.status()
            ),
            Err(error) => eprintln!("cron watch: no receipt for {key}: {}", error.without_url()),
        }
        tokio::time::sleep(Duration::from_millis(LOOK_MS)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEEN: Watched = Watched {
        acknowledged: None,
        unreadable_since: None,
    };

    fn stalled(since_ms: u64) -> Result<CronHealth, u64> {
        Ok(CronHealth::Stalled { since_ms })
    }

    #[test]
    fn a_stall_alarms_until_acknowledged_and_a_new_stall_alarms_again() {
        let outage = Outage::NoAdmission { since_ms: 5 };
        assert_eq!(step(SEEN, 900_000, stalled(5)), (SEEN, Step::Alarm(outage)));
        let done = Watched {
            acknowledged: Some(outage),
            ..SEEN
        };
        assert_eq!(step(done, 900_000, stalled(5)).1, Step::Wait { ms: 10_000 });
        assert_eq!(
            step(done, 900_000, stalled(6)).1,
            Step::Alarm(Outage::NoAdmission { since_ms: 6 })
        );
    }

    #[test]
    fn the_observer_wakes_at_the_deadline_and_otherwise_every_ten_seconds() {
        let near = Ok(CronHealth::BeforeDeadline { deadline_ms: 1_300 });
        let far = Ok(CronHealth::BeforeDeadline {
            deadline_ms: 90_000,
        });
        assert_eq!(step(SEEN, 1_000, near).1, Step::Wait { ms: 300 });
        assert_eq!(step(SEEN, 1_000, far).1, Step::Wait { ms: 10_000 });
        assert_eq!(
            step(SEEN, 1_000, Ok(CronHealth::NoSchedule)).1,
            Step::Wait { ms: 10_000 }
        );
    }

    #[test]
    fn a_store_unreadable_for_five_minutes_alarms_and_a_good_read_resets_it() {
        let (first, wait) = step(SEEN, 1_000, Err(7));
        assert_eq!(wait, Step::Wait { ms: 10_000 });
        assert_eq!(first.unreadable_since, Some(1_000));
        assert_eq!(step(first, 300_999, Err(7)).1, Step::Wait { ms: 10_000 });
        let outage = Step::Alarm(Outage::Unreadable { changed_ms: 7 });
        assert_eq!(step(first, 301_000, Err(7)).1, outage);
        // A restarted observer sees the same outage, so the alarm keeps its key.
        let restarted = step(SEEN, 900_000, Err(7)).0;
        assert_eq!(step(restarted, 1_200_000, Err(7)).1, outage);
        let read = step(first, 200_000, Ok(CronHealth::NoSchedule)).0;
        assert_eq!(read.unreadable_since, None);
    }

    #[test]
    fn the_token_goes_only_over_https_or_to_this_machine() {
        let may = |url: &str| may_carry_token(&url.parse().unwrap());
        assert!(may("https://notice.example/v1/events"));
        assert!(may("http://127.0.0.1:8091"));
        assert!(may("http://[::1]:8091"));
        assert!(!may("http://notice.internal/v1/events"));
    }

    #[test]
    fn exact_retries_keep_the_same_event_and_other_outages_do_not() {
        let at = |since_ms| Outage::NoAdmission { since_ms };
        let (key, event) = alarm("fixture", "bot", "owner-1", at(123));
        assert_eq!(key, "herder-cron-stalled:owner-1:123");
        assert_eq!(event["dedup_key"], key.as_str());
        assert_eq!(event["kind"], "incident");
        // Notice Place never sends `important` incidents to the owner.
        assert_eq!(event["severity"], "critical");
        assert_eq!(
            (key.clone(), event),
            alarm("fixture", "bot", "owner-1", at(123))
        );
        assert_ne!(key, alarm("fixture", "bot", "owner-1", at(124)).0);
        assert_ne!(key, alarm("fixture", "bot", "owner-2", at(123)).0);
        let blind = Outage::Unreadable { changed_ms: 123 };
        assert_ne!(key, alarm("fixture", "bot", "owner-1", blind).0);
    }
}
