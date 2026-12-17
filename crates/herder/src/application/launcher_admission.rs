//! One automatic effect per evaluation. The caller supplies fresh, exact-session
//! reads before admission, after the gate and immediately before the effect.
use super::launcher_identity::SessionKeys;
use serde_json::Value;
use crate::domain::harness_caps::HarnessCaps;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Operation {
    Attempt,
    Resume,
    Send,
    OperatorSend,
    Judge,
    GroupResume,
    GroupSend,
    AutopilotSend,
    Create,
    Rollover,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Decision {
    Allow,
    /// Preserve accepted work and give back any reserved retry.
    Defer,
    /// Mark completed, clear urgent keys for this session and remove its exact record.
    SuppressStopped,
    /// No record, inventory, notice or native work for a child.
    Exclude,
}

#[derive(Default)]
pub enum Fleet<'a> {
    #[default]
    Unconfigured,
    Changed,
    /// Timestamp parsed from this same snapshot by the reader.
    Campaign {
        retired: bool,
        observed_ms: Option<i64>,
        state: &'a Value,
    },
}

impl Fleet<'_> {
    fn allows(&self, op: Operation, caps: &HarnessCaps, id: &str, now_ms: i64) -> bool {
        if matches!(self, Self::Unconfigured) {
            return true;
        }
        if matches!(op, Operation::Create | Operation::Rollover) {
            return false;
        }
        if caps.fleet_bypass {
            return true;
        }
        let Self::Campaign {
            retired,
            observed_ms,
            state,
        } = self
        else {
            return false;
        };
        let fresh =
            observed_ms.is_some_and(|t| (-60_000..=1_800_000).contains(&now_ms.saturating_sub(t)));
        if *retired && !fresh {
            return true;
        }
        if state["heavy"]["admission"] == "DENIED" {
            return false;
        }
        let Some(registry) = state["registry"].as_object() else {
            return *retired;
        };
        let Some(task) = registry.get(id) else {
            return *retired || op == Operation::AutopilotSend;
        };
        fresh
            && task["taskState"] == "active"
            && [
                "recoveryBlockedReason",
                "resourceBlockedReason",
                "stdioBlocker",
            ]
            .iter()
            .all(|field| task[*field].as_str().is_none_or(|s| s.trim().is_empty()))
    }
}

#[derive(Default, PartialEq, Eq)]
pub enum Question {
    #[default]
    Unconfigured,
    Clear,
    Pending,
    Unreadable,
}

#[derive(Default)]
pub struct Snapshot<'a> {
    pub keys: Option<SessionKeys>,
    pub harness: &'a str,
    pub caps: HarnessCaps,
    pub id: &'a str,
    pub thread_source: Option<&'a str>,
    pub local_owner: bool,
    pub armed: bool,
    /// Durable fence when configured, otherwise native stop evidence.
    pub human_stop: bool,
    pub wait: Option<bool>,
    pub question: Question,
    pub fleet: Fleet<'a>,
    pub completed: bool,
    pub needs_input: bool,
    pub permission: bool,
    pub active: bool,
    pub stalled: bool,
    pub expected_turn: Option<&'a str>,
    pub last_turn: Option<&'a str>,
    pub last_status: &'a str,
    pub disconnected: bool,
    pub transport_lost: bool,
    pub retryable: bool,
    pub recovery_enabled: bool,
    pub notice_attempt: bool,
    pub semantic_hold: bool,
    /// Effective planner policy including source validity and supported harnesses.
    pub policy_enabled: bool,
    pub personal: Option<bool>,
    pub target_allowed: bool,
}

pub fn scope_covers(scope: &str, directory: Option<&str>) -> bool {
    scope == "*"
        || directory.is_some_and(|dir| {
            !dir.is_empty()
                && (dir == scope
                    || dir
                        .strip_prefix(scope)
                        .is_some_and(|tail| scope.ends_with('/') || tail.starts_with('/')))
        })
}

pub fn decide(op: Operation, sources: &[[Snapshot<'_>; 3]], now_ms: i64) -> Decision {
    use Decision::*;
    use Operation::*;
    let semantic = matches!(
        op,
        Judge | GroupResume | GroupSend | AutopilotSend | Create | Rollover
    );
    if sources.is_empty() || (!semantic && sources.len() != 1) {
        return Defer;
    }
    // Finish each phase for the whole group before advancing to the next.
    for phase in 0..3 {
        for reads in sources {
            let s = &reads[phase];
            if s.keys
                .as_ref()
                .is_none_or(|k| k.base != format!("{}:{}", s.harness, s.id))
                || s.keys != reads[0].keys
                || s.id != reads[0].id
                || s.harness != reads[0].harness
            {
                return Defer;
            }
            if s.thread_source == Some("subagent") {
                return Exclude;
            }
            if !s.local_owner {
                return Defer;
            }
            if s.human_stop {
                return if semantic { Defer } else { SuppressStopped };
            }
            if !s.armed
                || s.wait != Some(false)
                || s.completed
                || s.needs_input
                || s.permission
                || matches!(s.question, Question::Pending | Question::Unreadable)
                || (op == OperatorSend
                    && (!s.caps.operator_question || s.question != Question::Clear))
                || !s.fleet.allows(op, &s.caps, s.id, now_ms)
            {
                return Defer;
            }
            if semantic {
                if s.semantic_hold
                    || !s.caps.semantic_recovery
                    || !s.policy_enabled
                    || !s.personal.unwrap_or(s.target_allowed)
                {
                    return Defer;
                }
            } else if !s.recovery_enabled
                || !s.retryable
                || (s.active && !s.stalled)
                || (s.caps.suppress_nonpersonal_notice && s.notice_attempt && s.personal == Some(false))
            {
                return Defer;
            } else if let (Some(expected), Some(last)) = (reads[0].expected_turn, s.last_turn) {
                let status = s.last_status.to_ascii_lowercase();
                if last != expected
                    || matches!(status.as_str(), "completed" | "succeeded" | "success")
                    || (status == "interrupted" && !s.disconnected)
                    || (status == "cancelled" && !s.transport_lost)
                {
                    return Defer;
                }
            }
        }
    }
    Allow
}

#[cfg(test)]
mod tests {
    use super::super::launcher_identity::session_keys;
    use super::*;
    use Decision::*;
    use Operation::*;
    use serde_json::json;

    fn ready() -> Snapshot<'static> {
        Snapshot {
            expected_turn: Some("t1"),
            last_turn: Some("t1"),
            keys: session_keys("codex", "s", "/work", None),
            harness: "codex",
            caps: HarnessCaps { semantic_recovery: true, ..Default::default() },
            id: "s",
            local_owner: true,
            wait: Some(false),
            question: Question::Clear,
            recovery_enabled: true,
            retryable: true,
            policy_enabled: true,
            target_allowed: true,
            armed: true,
            ..Default::default()
        }
    }

    fn recovery(change: impl FnOnce(&mut Snapshot)) -> Decision {
        let mut checks = [ready(), ready(), ready()];
        change(&mut checks[2]);
        decide(Resume, &[checks], 0)
    }

    #[test]
    fn scope_matches_directory_boundaries() {
        assert!(scope_covers("*", None));
        assert!(!scope_covers("/work", None));
        assert!(scope_covers("/work", Some("/work")));
        assert!(scope_covers("/work/", Some("/work/a")));
        assert!(!scope_covers("/work", Some("/worker")));
    }

    #[test]
    fn late_native_turn_or_terminal_status_fences_retry() {
        assert_eq!(recovery(|s| s.last_turn = Some("t2")), Defer);
        for status in [
            "completed",
            "SUCCEEDED",
            "success",
            "cancelled",
            "interrupted",
        ] {
            assert_eq!(recovery(|s| s.last_status = status), Defer);
        }
        assert_eq!(
            recovery(|s| {
                s.last_status = "cancelled";
                s.transport_lost = true
            }),
            Allow
        );
        assert_eq!(
            recovery(|s| {
                s.last_status = "interrupted";
                s.disconnected = true
            }),
            Allow
        );
    }

    #[test]
    fn operator_requires_fresh_question_read_and_rearmed_notice() {
        let open = || Snapshot {
            harness: "opencode",
            caps: HarnessCaps { operator_question: true, suppress_nonpersonal_notice: true, ..Default::default() },
            keys: session_keys("opencode", "s", "/work", None),
            ..ready()
        };
        let check = |question, personal| {
            decide(
                OperatorSend,
                &[[
                    open(),
                    open(),
                    Snapshot {
                        question,
                        personal,
                        notice_attempt: true,
                        ..open()
                    },
                ]],
                0,
            )
        };
        for q in [
            Question::Pending,
            Question::Unreadable,
            Question::Unconfigured,
        ] {
            assert_eq!(check(q, None), Defer);
        }
        assert_eq!(check(Question::Clear, Some(false)), Defer);
        assert_eq!(check(Question::Clear, Some(true)), Allow);
    }

    #[test]
    fn stopped_waiting_record_is_removed_but_other_holds_preserve_it() {
        assert_eq!(
            recovery(|s| {
                s.needs_input = true;
                s.human_stop = true
            }),
            SuppressStopped
        );
        assert_eq!(recovery(|s| s.retryable = false), Defer);
        assert_eq!(recovery(|s| s.needs_input = true), Defer);
        assert_eq!(recovery(|s| s.permission = true), Defer);
        assert_eq!(recovery(|s| s.completed = true), Defer);
        assert_eq!(
            recovery(|s| s.keys.as_mut().unwrap().workspace = "/other".into()),
            Defer
        );
        assert_eq!(recovery(|s| s.active = true), Defer);
        assert_eq!(
            recovery(|s| {
                s.active = true;
                s.stalled = true
            }),
            Allow
        );
        assert_eq!(recovery(|s| s.thread_source = Some("subagent")), Exclude);
    }

    #[test]
    fn each_boundary_can_veto_even_if_the_next_read_is_clear() {
        for i in 0..3 {
            for veto in [
                |s: &mut Snapshot| s.wait = None,
                |s: &mut Snapshot| s.wait = Some(true),
                |s: &mut Snapshot| s.question = Question::Pending,
                |s: &mut Snapshot| s.local_owner = false,
                |s: &mut Snapshot| s.armed = false,
                |s: &mut Snapshot| s.fleet = Fleet::Changed,
            ] {
                let mut checks = [ready(), ready(), ready()];
                veto(&mut checks[i]);
                assert_eq!(decide(Send, &[checks], 0), Defer);
            }
        }
        assert_eq!(recovery(|_| {}), Allow);
    }

    #[test]
    fn semantic_group_rechecks_every_source_without_consuming_recovery() {
        let group = |last: Snapshot<'static>| {
            let other = || Snapshot {
                id: "b",
                keys: session_keys("codex", "b", "/work", None),
                ..ready()
            };
            decide(
                Create,
                &[[other(), other(), other()], [ready(), ready(), last]],
                0,
            )
        };
        let changed = |edit: fn(&mut Snapshot)| {
            let mut last = ready();
            edit(&mut last);
            group(last)
        };
        assert_eq!(changed(|s| s.recovery_enabled = false), Allow);
        assert_eq!(changed(|s| s.human_stop = true), Defer);
        assert_eq!(changed(|s| s.personal = Some(false)), Defer);
        assert_eq!(
            group(Snapshot {
                personal: Some(true),
                policy_enabled: false,
                ..ready()
            }),
            Defer
        );
        assert_eq!(
            group(Snapshot {
                personal: Some(true),
                target_allowed: false,
                ..ready()
            }),
            Allow
        );
        assert_eq!(changed(|s| s.semantic_hold = true), Defer);
        assert_eq!(changed(|s| s.wait = Some(true)), Defer);
        assert_eq!(changed(|s| s.armed = false), Defer);
        assert_eq!(decide(Create, &[], 0), Defer);
    }

    #[test]
    fn campaign_only_authorizes_existing_sessions_and_respects_fresh_holds() {
        let state = json!({"registry":{"s":{"taskState":"active"}}});
        let check = |op, retired, age, state: &serde_json::Value| {
            let fleet = Fleet::Campaign {
                retired,
                observed_ms: Some(0),
                state,
            };
            fleet.allows(op, &HarnessCaps::default(), "s", age)
        };
        assert!(check(Resume, false, 1_800_000, &state));
        for age in [-60_001, 1_800_001] {
            assert!(!check(Resume, false, age, &state));
            assert!(check(
                Resume,
                true,
                age,
                &json!({"heavy":{"admission":"DENIED"}})
            ));
        }
        for op in [Create, Rollover] {
            assert!(!check(op, true, 0, &state));
        }
        assert!(!check(Send, false, 0, &json!({"registry":{}})));
        assert!(check(AutopilotSend, false, 0, &json!({"registry":{}})));
        assert!(!check(
            AutopilotSend,
            false,
            0,
            &json!({"registry":{"s":null}})
        ));
        for retired in [false, true] {
            for key in [
                "stdioBlocker",
                "resourceBlockedReason",
                "recoveryBlockedReason",
            ] {
                let mut blocked = state.clone();
                blocked["registry"]["s"][key] = json!("held");
                assert!(!check(AutopilotSend, retired, 0, &blocked));
            }
            for task in [
                "paused-unfinished",
                "resource-blocked",
                "component-complete-awaiting-integration",
            ] {
                assert!(!check(
                    Resume,
                    retired,
                    0,
                    &json!({"registry":{"s":{"taskState":task}}})
                ));
            }
            assert!(!check(
                AutopilotSend,
                retired,
                0,
                &json!({"heavy":{"admission":"DENIED"},"registry":{}})
            ));
        }
        let caps = HarnessCaps { fleet_bypass: true, ..Default::default() };
        assert!(Fleet::Changed.allows(Send, &caps, "s", 0));
        assert!(!Fleet::Changed.allows(Create, &caps, "s", 0));
    }
}
