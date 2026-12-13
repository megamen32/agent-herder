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
