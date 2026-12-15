//! Pure launcher decisions on an already resolved project and native catalog snapshot.
use crate::domain::harness_caps::HarnessCaps;
use regex::Regex;
use std::sync::LazyLock;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Wait,
    Fallback,
    ProviderFailure,
    Cohort,
    Continuation,
}

fn trim(s: &str) -> &str {
    s.trim_matches(|c: char| c == '\u{feff}' || (c.is_whitespace() && c != '\u{85}'))
}

fn reference(model: &str, bare: bool) -> bool {
    static ROUTE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:account:)?[A-Za-z0-9][A-Za-z0-9._:-]*(?:/[^/]+)+$").unwrap()
    });
    static CODEX: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9._-]*$").unwrap());
    trim(model) == model
        && model.encode_utf16().count() <= 256
        && !model.bytes().any(|b| b <= 32 || b == 127 || b == b'\\')
        && (ROUTE.is_match(model) || bare && CODEX.is_match(model))
}

pub fn candidates<'a>(
    fallbacks: &[&'a str],
    current: &[&'a str],
    mode: Mode,
    continuation_prefix: Option<&str>,
) -> Vec<&'a str> {
    if mode == Mode::Continuation {
        return current
            .first()
            .copied()
            .filter(|m| {
                continuation_prefix.is_some_and(|prefix| m.starts_with(prefix))
                    && fallbacks.iter().any(|f| trim(f) == *m)
            })
            .into_iter()
            .collect();
    }
    let mut seen: std::collections::HashSet<_> = current.iter().map(|m| m.to_lowercase()).collect();
    let mut result: Vec<_> = fallbacks
        .iter()
        .map(|m| trim(m))
        .filter(|m| reference(m, true) && seen.insert(m.to_lowercase()))
        .take(8)
        .collect();
    if mode == Mode::Wait {
        result.extend(current.iter().copied().filter(|m| reference(m, true)));
    }
    result
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Unknown,
    Exhausted,
    Available,
}

pub struct Snapshot<'a> {
    pub matches_model: bool,
    pub checked_ms: i64,
    pub valid_until: Option<i64>,
    pub state: State,
    pub resets: &'a [i64],
}

pub fn probe(q: &Snapshot<'_>, now_ms: i64) -> (State, Option<i64>) {
    if !q.matches_model
        || q.state == State::Unknown
        || !(-5000..=300_000).contains(&now_ms.saturating_sub(q.checked_ms))
        || q.valid_until.is_some_and(|end| end <= now_ms)
    {
        return (State::Unknown, None);
    }
    let reset = q
        .resets
        .iter()
        .copied()
        .chain(q.valid_until)
        .filter(|&t| t > now_ms)
        .min();
    (q.state, reset)
}

pub fn first_attempt(mode: Mode, reset_ms: Option<i64>, now_ms: i64) -> i64 {
    if matches!(
        mode,
        Mode::ProviderFailure | Mode::Cohort | Mode::Continuation
    ) {
        return now_ms;
    }
    reset_ms.map_or_else(|| now_ms.saturating_add(30_000), |t| t.max(now_ms))
}

pub fn guard_retry(reset_seconds: Option<i64>, now_ms: i64) -> i64 {
    reset_seconds
        .filter(|&s| s > 0)
        .and_then(|s| s.checked_mul(1000))
        .filter(|&t| t > now_ms)
        .unwrap_or_else(|| now_ms.saturating_add(300_000))
}

#[derive(Debug, PartialEq, Eq)]
pub struct Retry {
    pub index: usize,
    pub at_ms: i64,
    pub finished: bool,
}

pub fn exhausted(
    index: usize,
    count: usize,
    wait: bool,
    now_ms: i64,
    reset_ms: Option<i64>,
    attempts: u32,
) -> Retry {
    if index < count.saturating_sub(1) {
        return Retry {
            index: index + 1,
            at_ms: now_ms,
            finished: false,
        };
    }
    let at_ms = reset_ms.filter(|&t| t > now_ms).map_or_else(
        || now_ms.saturating_add(30_000 << attempts.min(3)),
        |t| t.min(now_ms.saturating_add(900_000)),
    );
    Retry {
        index,
        at_ms,
        finished: !wait,
    }
}

/// Apply the governing route before candidate deduplication and the eight-model cap.
pub fn project_models<'a>(
    global: &[&'a str],
    override_list: Option<&[&'a str]>,
    harness_allowed: bool,
    allowed: &[&str],
    denied: &[&str],
) -> Vec<&'a str> {
    override_list
        .unwrap_or(global)
        .iter()
        .copied()
        .filter(|m| harness_allowed && route_allows(m, allowed, denied))
        .collect()
}

pub fn route_allows(model: &str, allowed: &[&str], denied: &[&str]) -> bool {
    let key = model.to_lowercase();
    let matches = |rule: &&str| {
        let rule = trim(rule).to_lowercase();
        let mut rest = key.as_str();
        let mut parts = rule.split('*');
        let Some(tail) = rest.strip_prefix(parts.next().unwrap()) else {
            return false;
        };
        rest = tail;
        let Some(last) = parts.next_back() else {
            return rest.is_empty();
        };
        for part in parts {
            let Some((_, tail)) = rest.split_once(part) else {
                return false;
            };
            rest = tail;
        }
        rest.ends_with(last)
    };
    reference(model, false)
        && !denied.iter().any(matches)
        && (allowed.is_empty() || allowed.iter().any(matches))
}

pub struct Resolution<'a> {
    pub caps: &'a HarnessCaps,
    pub model: &'a str,
    pub leaves: &'a [(&'a str, &'a str)],
    pub restricted_pattern: &'a str,
}

fn restricted_allowed(model: &str, resolution: &Resolution<'_>) -> bool {
    let Some(closed) = (!resolution.restricted_pattern.is_empty())
        .then(|| Regex::new(resolution.restricted_pattern).ok())
        .flatten()
    else {
        return false;
    };
    resolution.caps.quota_operator
        && resolution.model == model
        && !resolution.leaves.is_empty()
        && resolution.leaves.iter().all(|(p, m)| {
            let (p, m) = (trim(p), trim(m));
            !p.is_empty() && !m.is_empty() && !closed.is_match(&format!("{p}/{m}").to_lowercase())
        })
}

pub enum OperatorGate<'a> {
    Denied,
    OrdinaryAllowed,
    Restricted(Option<Resolution<'a>>),
}

/// Facts for the selected model after resolving the governing route, including
/// global harness restrictions, route deny/allow rules and fallback overrides.
pub enum Project<'a> {
    Absent,
    Invalid,
    Valid {
        model_allowed: bool,
        recovery_models: &'a [&'a str],
        operator: OperatorGate<'a>,
    },
}

pub struct Selection<'a> {
    pub caps: &'a HarnessCaps,
    pub original: &'a str,
    pub session_model: &'a str,
    pub catalog: &'a [&'a str],
    pub fallbacks: &'a [&'a str],
    pub fallback_enabled: bool,
    pub wait_enabled: bool,
    pub project: Project<'a>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Decision {
    Hold,
    Probe,
    NativeAdmission,
}

pub fn select(s: &Selection<'_>, mode: Mode, model: &str) -> Decision {
    use Decision::*;
    if !s.catalog.contains(&model) {
        return Hold;
    }
    let operator = matches!(mode, Mode::Cohort | Mode::Continuation);
    let unavailable = mode == Mode::ProviderFailure;
    if (operator || unavailable) && !s.caps.quota_operator {
        return Hold;
    }
    let prior = model == s.original || model == s.session_model;
    if unavailable && prior
        || mode == Mode::Continuation
            && (model != s.original
                || !s
                    .caps
                    .quota_continuation_prefix
                    .as_deref()
                    .is_some_and(|p| model.starts_with(p)))
    {
        return Hold;
    }
    let wait =
        !operator && !unavailable && s.caps.quota_wait && s.wait_enabled && model == s.original;
    if !operator && !unavailable && s.caps.quota_retry_429 && !s.caps.quota_fallback {
        return if wait { Probe } else { Hold };
    }
    if !(s.caps.quota_wait || s.caps.quota_fallback || operator && s.caps.quota_operator)
        || !(wait
            || (operator || s.caps.quota_fallback && s.fallback_enabled)
                && s.fallbacks.contains(&model))
    {
        return Hold;
    }
    let allowed = match &s.project {
        Project::Absent => !operator,
        Project::Invalid => false,
        Project::Valid {
            model_allowed,
            recovery_models,
            operator: gate,
        } => {
            *model_allowed
                && reference(model, false)
                && (!operator
                    || recovery_models.contains(&model)
                        && match gate {
                            OperatorGate::Denied => false,
                            OperatorGate::OrdinaryAllowed => true,
                            OperatorGate::Restricted(r) => {
                                r.as_ref().is_some_and(|r| restricted_allowed(model, r))
                            }
                        })
        }
    };
    if !allowed {
        Hold
    } else if unavailable {
        NativeAdmission
    } else {
        Probe
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "omniroute/test/A";
    const B: &str = "omniroute/test/B";
    const OLD: &str = "account:zai-individual-coding-plan/GLM-5.3-Flash$high";

    #[test]
    fn operator_can_coexist_with_retry_without_fallback() {
        let caps = HarnessCaps {
            quota_operator: true,
            quota_retry_429: true,
            quota_continuation_prefix: Some("omniroute/".into()),
            ..Default::default()
        };
        let s = Selection {
            caps: &caps,
            original: A,
            session_model: A,
            catalog: &[A, B],
            fallbacks: &[A, B],
            fallback_enabled: false,
            wait_enabled: false,
            project: Project::Valid {
                model_allowed: true,
                recovery_models: &[A, B],
                operator: OperatorGate::OrdinaryAllowed,
            },
        };
        assert_eq!(select(&s, Mode::Cohort, B), Decision::Probe);
        assert_eq!(select(&s, Mode::Continuation, A), Decision::Probe);
    }

    #[test]
    fn policy_applies_even_to_wait_and_operator() {
        assert_eq!(
            project_models(&[A, B], None, true, &["OMNI*test/*"], &["*/a"]),
            [B]
        );
        assert!(project_models(&[A], Some(&[]), true, &[], &[]).is_empty());
        assert!(!route_allows(A, &["test/*"], &[]));
        use Decision::*;
        let full = HarnessCaps {
            quota_wait: true,
            quota_fallback: true,
            quota_operator: true,
            quota_continuation_prefix: Some("omniroute/".into()),
            ..Default::default()
        };
        let retry = HarnessCaps {
            quota_wait: true,
            quota_retry_429: true,
            ..Default::default()
        };
        let mut s = Selection {
            caps: &full,
            original: A,
            session_model: A,
            catalog: &[A, B],
            fallbacks: &[A, B],
            fallback_enabled: true,
            wait_enabled: true,
            project: Project::Absent,
        };
        assert_eq!(select(&s, Mode::ProviderFailure, A), Hold);
        assert_eq!(select(&s, Mode::ProviderFailure, B), NativeAdmission);
        assert_eq!(select(&s, Mode::Fallback, B), Probe);
        assert_eq!(select(&s, Mode::Continuation, A), Hold);
        s.project = Project::Invalid;
        assert_eq!(select(&s, Mode::Wait, A), Hold);
        s.project = Project::Valid {
            model_allowed: false,
            recovery_models: &[A],
            operator: OperatorGate::OrdinaryAllowed,
        };
        assert_eq!(select(&s, Mode::Wait, A), Hold);
        for (leaves, expected) in [
            (&[][..], Hold),
            (&[("glm", "flash"), ("other", "Claude-4")][..], Hold),
            (&[("codex", "x")][..], Hold),
            (&[("glm", "flash")][..], Probe),
        ] {
            let r = Resolution {
                caps: &full,
                model: A,
                leaves,
                restricted_pattern: "(^|[^a-z0-9])(gpt|codex|claude|anthropic)([^a-z]|$)",
            };
            assert!(!restricted_allowed(B, &r));
            let missing_policy = Resolution {
                restricted_pattern: "",
                ..r
            };
            assert!(!restricted_allowed(A, &missing_policy));
            let selection = Selection {
                project: Project::Valid {
                    model_allowed: true,
                    recovery_models: &[A],
                    operator: OperatorGate::Restricted(Some(Resolution {
                        restricted_pattern: "(^|[^a-z0-9])(gpt|codex|claude|anthropic)([^a-z]|$)",
                        ..missing_policy
                    })),
                },
                ..s
            };
            assert_eq!(select(&selection, Mode::Continuation, A), expected);
            assert_eq!(select(&selection, Mode::Cohort, B), Hold);
        }
        s.caps = &retry;
        s.original = "gpt-6.1-sol";
        s.catalog = &["gpt-6.1-sol", B];
        assert_eq!(select(&s, Mode::Wait, s.original), Probe);
        assert_eq!(select(&s, Mode::Wait, B), Hold);
    }

    #[test]
    fn initial_and_guard_deadlines_have_different_units() {
        assert_eq!(first_attempt(Mode::ProviderFailure, Some(9999), 100), 100);
        assert_eq!(first_attempt(Mode::Wait, Some(99), 100), 100);
        assert_eq!(first_attempt(Mode::Wait, None, 100), 30100);
        assert_eq!(guard_retry(Some(3), 100), 3000);
        assert_eq!(guard_retry(Some(1), 1000), 301000);
    }

    #[test]
    fn ordered_unique_fallbacks_then_original() {
        let alias = "omniroute/test/a ";
        let list = &["a b", "a//b", "a/\\b", alias, A, OLD, B, "gpt-5"];
        assert_eq!(
            candidates(list, &[OLD], Mode::Wait, None),
            ["omniroute/test/a", B, "gpt-5", OLD]
        );
        assert_eq!(
            candidates(list, &[OLD, B], Mode::Cohort, None),
            ["omniroute/test/a", "gpt-5"]
        );
        assert_eq!(candidates(&[A, B], &[A], Mode::ProviderFailure, None), [B]);
        assert_eq!(
            candidates(
                &["a", "b", "c", "d", "e", "f", "g", "h", "i"],
                &[OLD],
                Mode::Wait,
                None
            )
            .len(),
            9
        );
        assert!(!reference(&format!("a/{}", "🌍".repeat(128)), false));
    }

    #[test]
    fn continuation_requires_exact_prior_route() {
        for (model, expected) in [(A, vec![A]), ("omniroute/test/a", vec![]), (OLD, vec![])] {
            assert_eq!(
                candidates(&[A, OLD], &[model], Mode::Continuation, Some("omniroute/")),
                expected
            );
        }
    }

    #[test]
    fn exhausted_a_never_delays_b() {
        let models = [A, B];
        let next = exhausted(0, models.len(), false, 100, Some(86_400_100), 0);
        assert_eq!(
            next,
            Retry {
                index: 1,
                at_ms: 100,
                finished: false
            }
        );
        assert_eq!(models[next.index], B);
        assert!(exhausted(1, 2, false, 100, None, 0).finished);
        for (reset, attempts, delay) in [
            (Some(101), 0, 1),
            (Some(9999999), 0, 900000),
            (Some(99), 0, 30000),
            (None, 1, 60000),
            (None, 99, 240000),
        ] {
            assert_eq!(
                exhausted(1, 2, true, 100, reset, attempts),
                Retry {
                    index: 1,
                    at_ms: 100 + delay,
                    finished: false
                }
            );
        }
    }

    #[test]
    fn reset_is_only_a_hint() {
        let mut q = Snapshot {
            matches_model: true,
            checked_ms: 0,
            valid_until: None,
            state: State::Exhausted,
            resets: &[1],
        };
        assert_eq!(probe(&q, 100), (State::Exhausted, None));
        q.state = State::Available;
        assert_eq!(probe(&q, 100).0, State::Available);
        q.matches_model = false;
        assert_eq!(probe(&q, 0).0, State::Unknown);
        q.matches_model = true;
        for now in [301000, -5001] {
            assert_eq!(probe(&q, now).0, State::Unknown);
        }
        q.valid_until = Some(100);
        assert_eq!(probe(&q, 0), (State::Available, Some(1)));
        assert_eq!(probe(&q, 100).0, State::Unknown);
        q.state = State::Unknown;
        assert_eq!(probe(&q, 0), (State::Unknown, None));
    }
}
