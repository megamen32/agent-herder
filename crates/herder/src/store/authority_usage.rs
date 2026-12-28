//! Who takes the authority writer, how often and for how long. A slow hold names one site in the `checkout` line; a
//! flood of short holds names none, so the heaviest sites are summed up once a minute.
use std::{collections::HashMap, sync::{LazyLock, Mutex}, time::{Duration, Instant}};

const EVERY: Duration = Duration::from_secs(60);

#[derive(Default)]
pub(super) struct Sites {
    pub since: Option<Instant>,
    pub by_site: HashMap<String, (u64, u128)>,
}

/// Pure: the heaviest sites by total hold, one line (`site=count/total_ms`), `None` when nothing was recorded.
pub(super) fn top_line(by_site: &HashMap<String, (u64, u128)>, n: usize) -> Option<String> {
    let mut rows: Vec<_> = by_site.iter().collect();
    rows.sort_by(|a, b| b.1.1.cmp(&a.1.1).then(a.0.cmp(b.0)));
    let parts: Vec<String> = rows.into_iter().take(n).map(|(site, (count, ms))| format!("{site}={count}/{ms}ms")).collect();
    (!parts.is_empty()).then(|| format!("authority operation=writer_sites {}", parts.join(" ")))
}

/// Record one writer hold; once a minute return the line to print and start over.
pub(super) fn record(sites: &Mutex<Sites>, site: String, held: Duration, now: Instant) -> Option<String> {
    let mut sites = sites.lock().unwrap_or_else(|e| e.into_inner());
    let entry = sites.by_site.entry(site).or_default();
    entry.0 += 1;
    entry.1 += held.as_millis();
    let since = *sites.since.get_or_insert(now);
    if now.duration_since(since) < EVERY {
        return None;
    }
    let line = top_line(&sites.by_site, 6);
    sites.by_site.clear();
    sites.since = Some(now);
    line
}

static SITES: LazyLock<Mutex<Sites>> = LazyLock::new(Default::default);

/// One writer hold ended: count it, and print the minute's summary when it is due.
pub(super) fn note(site: &std::panic::Location<'_>, held: Duration) {
    let site = format!("{}:{}", site.file().rsplit('/').next().unwrap_or(""), site.line());
    if let Some(line) = record(&SITES, site, held, Instant::now()) {
        crate::application::log_queue::line(line);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_heaviest_writer_sites_are_named_with_count_and_total_hold() {
        let mut by_site = HashMap::new();
        assert_eq!(top_line(&by_site, 3), None);
        by_site.insert("a.rs:1".to_string(), (90_u64, 450_u128));
        by_site.insert("b.rs:2".to_string(), (2, 4_000));
        by_site.insert("c.rs:3".to_string(), (1, 10));
        assert_eq!(
            top_line(&by_site, 2).as_deref(),
            Some("authority operation=writer_sites b.rs:2=2/4000ms a.rs:1=90/450ms")
        );
    }

    #[test]
    fn writer_usage_is_reported_once_a_minute_and_starts_over() {
        let sites = Mutex::new(Sites::default());
        let t0 = Instant::now();
        assert_eq!(record(&sites, "a.rs:1".into(), Duration::from_millis(5), t0), None);
        assert_eq!(record(&sites, "a.rs:1".into(), Duration::from_millis(5), t0 + Duration::from_secs(59)), None);
        let line = record(&sites, "b.rs:2".into(), Duration::from_millis(7), t0 + Duration::from_secs(61)).unwrap();
        assert_eq!(line, "authority operation=writer_sites a.rs:1=2/10ms b.rs:2=1/7ms");
        assert_eq!(record(&sites, "c.rs:3".into(), Duration::from_millis(1), t0 + Duration::from_secs(62)), None, "a new minute starts");
    }
}
