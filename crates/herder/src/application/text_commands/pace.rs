//! When herder's next message to a web chat may go: a pause after the last one, a limit per hour, and a stop when the site
//! shows a captcha or its own limit. One pure decision for every chat that herder writes to by itself.

/// The runtime settings of the pace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pace {
    /// Seconds between two messages.
    pub gap_s: u64,
    /// Messages in any hour.
    pub per_hour: usize,
}

impl Default for Pace {
    fn default() -> Self {
        Self { gap_s: 4, per_hour: 60 }
    }
}

/// What the site showed at the last send.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Site {
    Fine,
    Captcha,
    /// The site's own limit, until this second when it said.
    Limit { until_s: Option<u64> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gate {
    Now,
    /// Not before this many seconds.
    After(u64),
    /// Nothing goes until a human looks; the reason is named in the status of the session.
    Stopped(&'static str),
}

/// Pure: whether a message may go at `now_s`, given when the earlier ones went (`sent_s`, in any order).
pub fn gate(pace: Pace, now_s: u64, sent_s: &[u64], site: Site) -> Gate {
    match site {
        Site::Captcha => return Gate::Stopped("captcha"),
        Site::Limit { until_s: Some(until) } if until > now_s => return Gate::After(until - now_s),
        Site::Limit { until_s: None } => return Gate::Stopped("site_limit"),
        _ => {}
    }
    let recent: Vec<u64> = sent_s.iter().copied().filter(|at| now_s < at + 3600).collect();
    let gap = recent.iter().max().map_or(0, |last| (last + pace.gap_s).saturating_sub(now_s));
    let hour = if recent.len() >= pace.per_hour.max(1) {
        let mut times = recent.clone();
        times.sort_unstable();
        times[times.len() - pace.per_hour.max(1)] + 3600 - now_s
    } else {
        0
    };
    match gap.max(hour) {
        0 => Gate::Now,
        wait => Gate::After(wait),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_the_pause_the_hour_and_the_site() {
        let pace = Pace { gap_s: 5, per_hour: 3 };
        for (name, now, sent, site, expected) in [
            ("nothing sent", 1000, vec![], Site::Fine, Gate::Now),
            ("the pause is over", 1000, vec![995], Site::Fine, Gate::Now),
            ("within the pause", 1000, vec![998], Site::Fine, Gate::After(3)),
            ("the hour is full", 5000, vec![2000, 3000, 4000], Site::Fine, Gate::After(600)),
            ("an hour ago does not count", 5000, vec![1000, 3000, 4000], Site::Fine, Gate::Now),
            ("a captcha stops it", 1000, vec![], Site::Captcha, Gate::Stopped("captcha")),
            ("the site's limit with a time", 1000, vec![], Site::Limit { until_s: Some(1300) }, Gate::After(300)),
            ("the site's limit is over", 1000, vec![], Site::Limit { until_s: Some(900) }, Gate::Now),
            ("the site's limit without a time", 1000, vec![], Site::Limit { until_s: None }, Gate::Stopped("site_limit")),
        ] {
            assert_eq!(gate(pace, now, &sent, site), expected, "{name}");
        }
    }
}
