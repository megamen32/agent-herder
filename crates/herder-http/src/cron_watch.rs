//! Run as a separate user service: the alert does not need the HTTP server,
//! a workflow tick, Node, or a functioning workflow host.
use herder::workflows::{CronHealth, CronWatch};
use reqwest::{Client, Url};
use serde_json::{json, Value};
use std::{
    env,
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

fn alarm(project: &str, recipient: &str, scope: &str, since: u64) -> (String, Value) {
    let key = format!("herder-cron-stalled:{scope}:{since}");
    let payload = json!({
        "schema": "notify.event.v1",
        "project": project,
        "recipient": recipient,
        "kind": "incident",
        "severity": "important",
        "producer": "agent-herder",
        "event_type": "herder.cron-stalled",
        "title": "Herder: остановились расписания",
        "body": format!("{scope}: есть просроченные расписания, но за пять минут не принят ни один запуск. Причина отказа — в диагностике автоматизации и журнале Herder."),
        "correlation_id": key,
        "dedup_key": key,
    });
    (key, payload)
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
    let mut acknowledged = None;
    eprintln!("cron watch started: {scope}");
    loop {
        let age = SystemTime::now().duration_since(UNIX_EPOCH)?;
        let now = u64::try_from(age.as_millis())?;
        let since = match watch.health_at(now) {
            Ok(CronHealth::Stalled { since_ms }) if acknowledged != Some(since_ms) => since_ms,
            observation => {
                let delay = match observation {
                    Ok(CronHealth::BeforeDeadline { deadline_ms }) => {
                        (deadline_ms - now).min(10_000)
                    }
                    Err(error) => {
                        eprintln!("cron watch cannot read {scope}: {error}");
                        10_000
                    }
                    Ok(_) => 10_000,
                };
                tokio::time::sleep(Duration::from_millis(delay)).await;
                continue;
            }
        };
        let (key, body) = alarm(&project, &recipient, scope, since);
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
                acknowledged = Some(since);
                eprintln!("cron watch: Notice Place accepted {key}");
            }
            Ok(response) => eprintln!(
                "cron watch: Notice Place refused {key}: HTTP {}",
                response.status()
            ),
            Err(error) => eprintln!("cron watch: no receipt for {key}: {}", error.without_url()),
        }
        tokio::time::sleep(Duration::from_secs(10)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_retries_keep_the_same_event_and_other_outages_do_not() {
        let (key, event) = alarm("fixture", "bot", "owner-1", 123);
        assert_eq!(key, "herder-cron-stalled:owner-1:123");
        assert_eq!(event["dedup_key"], key.as_str());
        assert_eq!(event["kind"], "incident");
        assert_eq!(
            (key.clone(), event),
            alarm("fixture", "bot", "owner-1", 123)
        );
        assert_ne!(key, alarm("fixture", "bot", "owner-1", 124).0);
        assert_ne!(key, alarm("fixture", "bot", "owner-2", 123).0);
    }
}
