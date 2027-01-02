//! Optional weekly remainder targets. Observations and time enter at the edges;
//! the settings carry a separate anchor for each account.
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{collections::BTreeMap, fs, io, path::Path};

const SETTINGS: &str = "quota-targets.json";
const RESET_JITTER: u64 = 60;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Targets(BTreeMap<String, BTreeMap<String, Target>>);

#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "action", rename_all = "camelCase")]
pub enum Change {
    Set {
        provider: String,
        account: Option<String>,
        date: String,
        left: f64,
    },
    Off {
        provider: String,
        account: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Target {
    set_at: i64,
    date: String,
    end: i64,
    start_left: f64,
    end_left: f64,
    real_reset: i64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Phase {
    Active(f64),
    End,
    Reset,
}

fn phase(t: &Target, now: i64, current_reset: Option<i64>) -> Phase {
    // The original reset still applies if the cached reading has rolled over.
    // A materially changed *future* reset can mean the provider opened a new
    // week early. Never carry a target into that new week.
    let shifted_later =
        current_reset.is_some_and(|r| r > t.real_reset && r.abs_diff(t.real_reset) > RESET_JITTER);
    let reset = current_reset.map_or(t.real_reset, |r| r.min(t.real_reset));
    if (reset < t.end && now >= reset) || (now < t.end && shifted_later) {
        return Phase::Reset;
    }
    if now >= t.end {
        return Phase::End;
    }
    let elapsed = (now as f64 - t.set_at as f64) / (t.end as f64 - t.set_at as f64);
    // If already under the desired remainder, never budget more spending.
    Phase::Active(t.start_left + (t.end_left - t.start_left) * elapsed.clamp(0., 1.))
}

/// One unambiguous reading per provider/account. Do not anchor to an old
/// fallback bar or to a duplicate account that cannot identify a single week.
fn weeks(read: &Value, provider: &str) -> BTreeMap<String, Option<(f64, i64)>> {
    let mut weeks = BTreeMap::new();
    for row in read
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r["provider"] == provider)
    {
        let Some(id) = row["backendId"].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        let week = row["usedPercent"]
            .as_f64()
            .zip(row["resetAt"].as_i64())
            .filter(|(used, _)| (0. ..=100.).contains(used));
        weeks
            .entry(id.to_owned())
            .and_modify(|week| *week = None)
            .or_insert(week);
    }
    weeks
}

impl Targets {
    pub fn edited(mut self, edit: Change, read: &Value, now: i64) -> Result<Self, &'static str> {
        match edit {
            Change::Set {
                provider,
                account,
                date,
                left,
            } => {
                let end = chrono::DateTime::parse_from_rfc3339(&date)
                    .map_err(|_| "Укажите дату и время с часовым поясом (RFC 3339).")?
                    .timestamp();
                if end <= now || !(0. ..=100.).contains(&left) {
                    return Err("Нужны будущая дата и остаток от 0 до 100 %.");
                }
                let mut anchors = BTreeMap::new();
                for (id, week) in weeks(read, &provider) {
                    if account.as_ref().is_some_and(|a| a != &id) {
                        continue;
                    }
                    let (used, real_reset) = week
                        .filter(|(_, reset)| *reset > now)
                        .ok_or("Неделя аккаунта не прочитана однозначно.")?;
                    anchors.insert(
                        id,
                        Target {
                            set_at: now,
                            date: date.clone(),
                            end,
                            start_left: 100. - used,
                            end_left: left,
                            real_reset,
                        },
                    );
                }
                if anchors.is_empty() {
                    return Err("Нет прочитанных недель для этой цели.");
                }
                if account.is_none() {
                    self.0.insert(provider, anchors);
                } else {
                    self.0.entry(provider).or_default().extend(anchors);
                }
            }
            Change::Off { provider, account } => {
                if let Some(id) = account {
                    if let Some(rows) = self.0.get_mut(&provider) {
                        rows.remove(&id);
                    }
                } else {
                    self.0.remove(&provider);
                }
                self.0.retain(|_, rows| !rows.is_empty());
            }
        }
        Ok(self)
    }

    fn finished(&mut self, read: &Value, now: i64) -> (bool, Vec<(String, String)>) {
        let mut changed = false;
        let mut reset = Vec::new();
        self.0.retain(|provider, rows| {
            let weeks = weeks(read, provider);
            rows.retain(|account, target| {
                let real_reset = weeks.get(account).and_then(|w| w.map(|(_, reset)| reset));
                match phase(target, now, real_reset) {
                    Phase::Active(_) => true,
                    why => {
                        changed = true;
                        if why == Phase::Reset {
                            reset.push((provider.clone(), account.clone()));
                        }
                        false
                    }
                }
            });
            !rows.is_empty()
        });
        (changed, reset)
    }

    pub(super) fn room(&self, provider: &str, account: &str, row: &Value, now: i64) -> Option<f64> {
        let target = self.0.get(provider)?.get(account)?;
        match phase(target, now, row["weekReset"].as_i64()) {
            Phase::Active(mark) => {
                let left = row["weekLeft"].as_f64()?;
                Some(if left < target.end_left {
                    0.
                } else {
                    left - mark
                })
            }
            _ => None,
        }
    }

    /// Data for the weekly bar only. The fill measures *spent*, so its mark is
    /// the complement of the remaining-percent trajectory.
    pub(super) fn bar(
        &self,
        provider: &str,
        id: &str,
        week: &Value,
        read: &Value,
        now: i64,
    ) -> Option<Value> {
        let target = self.0.get(provider)?.get(id)?;
        let current = weeks(read, provider)
            .get(id)
            .copied()
            .flatten()
            .map(|(_, reset)| reset);
        let Phase::Active(mark) = phase(target, now, current) else {
            return None;
        };
        let left = 100. - week["usedPercent"].as_f64()?;
        Some(
            json!({"date":target.date,"left":target.end_left,"mark":100. - mark,
            "belowTarget":left < target.end_left}),
        )
    }

    pub(super) fn available(read: &Value, provider: &str, id: &str, now: i64) -> bool {
        weeks(read, provider)
            .get(id)
            .is_some_and(|w| w.is_some_and(|(_, reset)| reset > now))
    }

    pub fn read(root: &Path) -> io::Result<Self> {
        match fs::read(root.join(SETTINGS)) {
            Ok(raw) => serde_json::from_slice(&raw)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e),
        }
    }

    /// Serialize edits and expiry across the workflow and HTTP processes.
    fn update<T>(root: &Path, edit: impl FnOnce(Self) -> (Option<Self>, T)) -> io::Result<T> {
        fs::create_dir_all(root)?;
        let lock = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(root.join("quota-targets.lock"))?;
        lock.lock()?;
        let (next, answer) = edit(Self::read(root)?);
        if let Some(next) = next {
            crate::application::harness_hook::settings::atomic(
                &root.join(SETTINGS),
                &serde_json::to_vec_pretty(&next)?,
            )?;
        }
        Ok(answer)
    }

    pub fn save(
        root: &Path,
        edit: Change,
        read: &Value,
        now: i64,
    ) -> io::Result<Result<(), &'static str>> {
        Self::update(root, |before| match before.edited(edit, read, now) {
            Ok(after) => (Some(after), Ok(())),
            Err(problem) => (None, Err(problem)),
        })
    }

    pub(super) fn observed(root: &Path, read: &Value, now: i64) -> Self {
        let mut observed = Self::read(root).unwrap_or_default();
        observed.finished(read, now);
        observed
    }

    pub(super) fn for_run(root: &Path, read: &Value, now: i64) -> Self {
        let result = (|| {
            let mut observed = Self::read(root)?;
            if !observed.finished(read, now).0 {
                return Ok(observed);
            }
            let (after, reset) = Self::update(root, |mut latest| {
                let (changed, reset) = latest.finished(read, now);
                (changed.then(|| latest.clone()), (latest, reset))
            })?;
            for (provider, id) in reset {
                eprintln!("hand-out: weekly target ended at provider reset ({provider}/{id})");
            }
            Ok::<_, io::Error>(after)
        })();
        result.unwrap_or_else(|error| {
            eprintln!(
                "hand-out: cannot read/update weekly targets; using the ordinary mark: {error}"
            );
            Self::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const DAY: i64 = 86_400;
    const DATE: &str = "1970-01-03T03:00:00+03:00";

    fn read(reset: i64) -> Value {
        json!([{"provider":"codex","backendId":"maha","usedPercent":20,"resetAt":reset},
               {"provider":"codex","backendId":"pro100","usedPercent":50,"resetAt":reset}])
    }

    fn set(account: Option<&str>, date: &str, left: f64) -> Change {
        Change::Set {
            provider: "codex".into(),
            account: account.map(str::to_owned),
            date: date.into(),
            left,
        }
    }

    #[test]
    fn halfway_and_end_follow_the_anchored_line() {
        let settings = Targets::default()
            .edited(set(Some("maha"), DATE, 35.), &read(4 * DAY), 0)
            .unwrap();
        let target = &settings.0["codex"]["maha"];
        assert_eq!(phase(target, DAY, None), Phase::Active(57.5));
        assert_eq!(phase(target, 2 * DAY, None), Phase::End);
        let week = json!({"usedPercent":66});
        assert_eq!(
            settings
                .bar("codex", "maha", &week, &read(4 * DAY), DAY)
                .unwrap(),
            json!({"date":DATE,"left":35.,"mark":42.5,"belowTarget":true})
        );
        assert_eq!(
            settings.room("codex", "maha", &json!({"weekLeft":34}), DAY),
            Some(0.)
        );
        assert!(settings
            .bar("codex", "maha", &week, &read(4 * DAY), 2 * DAY)
            .is_none());
    }

    #[test]
    fn provider_reset_ends_the_target_once_even_if_the_snapshot_rolled_over() {
        let mut settings = Targets::default()
            .edited(set(Some("maha"), DATE, 35.), &read(DAY), 0)
            .unwrap();
        assert!(matches!(
            phase(&settings.0["codex"]["maha"], DAY - 1, Some(DAY)),
            Phase::Active(_)
        ));
        assert_eq!(
            settings.finished(&read(8 * DAY), DAY),
            (true, vec![("codex".into(), "maha".into())])
        );
        assert_eq!(settings.finished(&read(8 * DAY), DAY), (false, vec![]));
    }

    #[test]
    fn scope_edits_keep_independent_anchors_and_validate_the_observation() {
        let read = read(4 * DAY);
        let settings = Targets::default()
            .edited(set(None, DATE, 35.), &read, 0)
            .unwrap();
        assert_eq!(settings.0["codex"]["pro100"].start_left, 50.);
        let off = Change::Off {
            provider: "codex".into(),
            account: Some("maha".into()),
        };
        let settings = settings.edited(off, &read, 1).unwrap();
        assert!(!settings.0["codex"].contains_key("maha"));
        assert!(Targets::available(&read, "codex", "pro100", 1));
        assert!(!Targets::available(&read, "codex", "pro100", 4 * DAY));
        assert!(settings
            .clone()
            .edited(set(None, "1970-01-03T00:00:00", 35.), &read, 0)
            .is_err());
        assert!(settings
            .clone()
            .edited(set(None, DATE, -1.), &read, 0)
            .is_err());
        assert!(settings
            .edited(set(Some("missing"), DATE, 35.), &read, 0)
            .is_err());
    }
    #[test]
    fn the_next_run_observes_a_saved_target_its_replacement_and_expiry() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let observed = read(4 * DAY);
        let account = json!({"weekLeft": 57, "weekReset": 4 * DAY});
        let run = |now| Targets::for_run(root, &observed, now).room("codex", "maha", &account, now);

        assert_eq!(run(0), None);
        Targets::save(root, set(Some("maha"), DATE, 35.), &observed, 0)
            .unwrap()
            .unwrap();
        assert_eq!(run(DAY), Some(-0.5));
        Targets::save(root, set(Some("maha"), DATE, 30.), &observed, 1)
            .unwrap()
            .unwrap();
        assert!(run(DAY).is_some_and(|room| room > 0.));
        assert_eq!(run(2 * DAY), None);
        assert!(Targets::read(root).unwrap().0.is_empty());
    }
}
