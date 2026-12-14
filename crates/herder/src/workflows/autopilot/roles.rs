//! Role-conflict policy; callers must reserve under the same storage lock.

#[derive(Debug, PartialEq, Eq)]
pub struct Roles<'a> {
    pub worker: &'a str,
    pub summarizer: &'a str,
    pub leader: &'a str,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Reservation {
    pub worker: String,
    pub summarizer: String,
    pub leader: String,
}

impl Reservation {
    pub fn roles(&self) -> Roles<'_> {
        Roles { worker: &self.worker, summarizer: &self.summarizer, leader: &self.leader }
    }
}

pub fn needs_reservation_check(previous: Option<&Reservation>, next: Option<&Reservation>) -> bool {
    next.is_some() && previous != next
}

#[derive(Debug, PartialEq)]
pub enum SaveDecision { Save, Conflict, Error }

pub fn save_decision(active: bool, previous: Option<&Reservation>, next: Option<&Reservation>, reserved: &[Reservation]) -> SaveDecision {
    let Some(candidate) = next else { return SaveDecision::Save };
    if !active { return SaveDecision::Error; }
    let borrowed: Vec<_> = reserved.iter().map(Reservation::roles).collect();
    if needs_reservation_check(previous, next) && !roles_available(&candidate.roles(), &borrowed) {
        SaveDecision::Conflict
    } else { SaveDecision::Save }
}

pub fn reservation_from_entry(key: &str, value: &serde_json::Value) -> Option<Reservation> {
    let profile = value.get("profile")?.as_str()?;
    let chat = value.get("chat")?.as_str()?;
    if super::edge::key(profile, chat) != key { return None; }
    let record: super::ChatRecord = serde_json::from_value(value.clone()).ok()?;
    record.roles
}
pub fn reservation_entry(key: &str, value: &serde_json::Value, _secret: bool) -> Option<Reservation> {
    reservation_from_entry(key, value)
}

pub fn roles_available(candidate: &Roles<'_>, reserved: &[Roles<'_>]) -> bool {
    let distinct = candidate.worker != candidate.summarizer
        && candidate.worker != candidate.leader
        && candidate.summarizer != candidate.leader;
    distinct && reserved.iter().all(|other| {
        candidate.worker != other.worker
            && candidate.worker != other.summarizer
            && candidate.worker != other.leader
            && candidate.summarizer != other.worker
            && candidate.leader != other.worker
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn autopilot_save_decisions_and_entry_identity() {
        use super::*;
        let role = Reservation { worker: "w".into(), summarizer: "s".into(), leader: "l".into() };
        let cases = [
            (false, None, None, SaveDecision::Save),
            (false, None, Some(&role), SaveDecision::Error),
            (true, None, Some(&role), SaveDecision::Conflict),
            (true, Some(&role), Some(&role), SaveDecision::Save),
        ];
        for (active, old, new, expected) in cases {
            assert_eq!(save_decision(active, old, new, std::slice::from_ref(&role)), expected);
        }
        let mut record = super::super::ChatRecord::new("p", "c");
        record.roles = Some(role.clone());
        let value = serde_json::to_value(record).unwrap();
        assert_eq!(reservation_from_entry(&super::super::edge::key("p", "c"), &value), Some(role));
        assert_eq!(reservation_from_entry("autopilot/chat/foreign", &value), None);
        assert_eq!(reservation_from_entry("autopilot/chat/foreign", &serde_json::json!({})), None);
    }
    #[test]
    fn autopilot_secret_canonical_reservation_is_not_ignored() {
        let mut record = super::super::ChatRecord::new("p", "c");
        record.roles = Some(Reservation { worker: "w".into(), summarizer: "s".into(), leader: "l".into() });
        let value = serde_json::to_value(record).unwrap();
        for (key, secret, expected) in [(super::super::edge::key("p", "c"), true, true), ("foreign".into(), true, false), (super::super::edge::key("p", "c"), false, true)] {
            assert_eq!(reservation_entry(&key, &value, secret).is_some(), expected);
        }
    }
    use super::*;

    #[test]
    fn autopilot_unchanged_roles_do_not_recheck_other_reservations() {
        let a = Reservation { worker: "w".into(), summarizer: "s".into(), leader: "l".into() };
        let b = Reservation { worker: "other".into(), ..a.clone() };
        for (old, new, expected) in [(None, None, false), (None, Some(&a), true), (Some(&a), Some(&a), false), (Some(&a), Some(&b), true), (Some(&a), None, false)] {
            assert_eq!(needs_reservation_check(old, new), expected);
        }
    }

    #[test]
    fn autopilot_roles_keep_workers_separate_and_allow_shared_service_sessions() {
        let reserved = [Roles { worker: "w", summarizer: "s", leader: "l" }];
        for (worker, summarizer, leader, expected) in [
            ("a", "b", "c", true), ("a", "s", "l", true),
            ("a", "a", "c", false), ("a", "b", "b", false),
            ("w", "b", "c", false), ("s", "b", "c", false),
            ("a", "w", "c", false), ("a", "b", "w", false),
        ] {
            assert_eq!(roles_available(&Roles { worker, summarizer, leader }, &reserved), expected);
        }
    }
}
