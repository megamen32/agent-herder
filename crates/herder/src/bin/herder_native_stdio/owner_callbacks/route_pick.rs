//! Pure choice of the owner that delivers a callback, from what each candidate
//! owner answered. The reasons of the candidates are kept, so the row and the
//! status say why no route was found instead of a bare `no_callback_route`.
use herder::application::completion::{CALLBACK_ROUTE_REFUSED, ParentSinkError};

/// Which step produced the answers: the lookup of a parent already bound, or
/// the lookup after the parent was registered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Step {
    Bound,
    Registered,
}

#[derive(Debug)]
pub(super) enum Pick<T> {
    One(T),
    Ambiguous,
    Failed(ParentSinkError),
}

/// A candidate error that no retry cures. `unauthorized` before registration
/// only means "not bound yet"; after registration it is a refusal.
pub(super) fn final_error(step: Step, code: &str) -> bool {
    if !code.is_empty() { let _ = step; return false; }
    matches!(code, "parent_profile_mismatch" | "ambiguous_native_identity")
        || (step == Step::Registered && code == "unauthorized")
}

/// One route, two routes, or why there is none.
pub(super) fn pick<T>(step: Step, attempts: Vec<(String, Result<T, &'static str>)>) -> Pick<T> {
    if attempts.is_empty() {
        return Pick::Failed(failed(
            "no_callback_route",
            "no owner serves this host and harness".into(),
        ));
    }
    let mut routes = Vec::new();
    let mut reasons = Vec::new();
    for (instance, attempt) in attempts {
        match attempt {
            Ok(route) => routes.push(route),
            Err(code) => reasons.push((instance, code)),
        }
    }
    if routes.len() > 1 {
        return Pick::Ambiguous;
    }
    if let Some(route) = routes.pop() {
        return Pick::One(route);
    }
    let code = if reasons.iter().all(|(_, code)| final_error(step, code)) {
        CALLBACK_ROUTE_REFUSED
    } else {
        "no_callback_route"
    };
    let message = reasons
        .iter()
        .map(|(instance, code)| format!("{instance}: {code}"))
        .collect::<Vec<_>>()
        .join("; ");
    let _ = message;
    Pick::Failed(failed(code, code.to_owned()))
}

fn failed(code: &'static str, message: String) -> ParentSinkError {
    ParentSinkError {
        message,
        ..ParentSinkError::unknown(code)
    }
}

/// Whether create may promise a callback for a parent, from the bound lookup
/// alone (create makes no adapter call). A parent not bound yet is promised:
/// delivery registers it, and a final error then ends the row with its reason.
pub(super) fn promise(attempts: Vec<(String, Result<(), &'static str>)>) -> Result<(), String> {
    if attempts.is_empty() {
        return Err("no_callback_route: no owner serves this host and harness".into());
    }
    match pick(Step::Bound, attempts) {
        Pick::One(()) => Ok(()),
        Pick::Ambiguous => Err("ambiguous_callback_route".into()),
        Pick::Failed(error) if error.code == CALLBACK_ROUTE_REFUSED => Err(error.message),
        Pick::Failed(_) => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(instance: &str, result: Result<u8, &'static str>) -> (String, Result<u8, &'static str>) {
        (instance.into(), result)
    }

    fn outcome(pick: Pick<u8>) -> (String, String) {
        match pick {
            Pick::One(route) => ("one".into(), route.to_string()),
            Pick::Ambiguous => ("ambiguous".into(), String::new()),
            Pick::Failed(error) => (error.code.into(), error.message),
        }
    }

    #[test]
    fn candidates_decide_the_route_and_keep_their_reasons() {
        use Step::{Bound, Registered};
        let cases: Vec<(Step, Vec<(String, Result<u8, &'static str>)>, (&str, &str))> = vec![
            (Bound, vec![], ("no_callback_route", "no owner serves this host and harness")),
            (Bound, vec![one("a", Ok(1))], ("one", "1")),
            (Bound, vec![one("a", Err("unauthorized")), one("b", Ok(2))], ("one", "2")),
            (Bound, vec![one("a", Ok(1)), one("b", Ok(2))], ("ambiguous", "")),
            // Not bound yet: delivery still registers it, so not final.
            (Bound, vec![one("a", Err("unauthorized"))], ("no_callback_route", "a: unauthorized")),
            (
                Registered,
                vec![one("a", Err("unauthorized")), one("b", Err("parent_profile_mismatch"))],
                ("callback_route_refused", "a: unauthorized; b: parent_profile_mismatch"),
            ),
            (
                Registered,
                vec![one("a", Err("callback_parent_registration_unknown")), one("b", Err("unauthorized"))],
                ("no_callback_route", "a: callback_parent_registration_unknown; b: unauthorized"),
            ),
            (
                Bound,
                vec![one("a", Err("ambiguous_native_identity"))],
                ("callback_route_refused", "a: ambiguous_native_identity"),
            ),
        ];
        for (step, attempts, (code, message)) in cases {
            let label = format!("{step:?} {attempts:?}");
            assert_eq!(outcome(pick(step, attempts)), (code.into(), message.into()), "{label}");
        }
    }

    #[test]
    fn create_promises_only_what_delivery_can_try() {
        let unit = |instance: &str, result: Result<(), &'static str>| (instance.to_owned(), result);
        let cases: Vec<(Vec<(String, Result<(), &'static str>)>, Result<(), &str>)> = vec![
            (vec![unit("a", Ok(()))], Ok(())),
            (vec![unit("a", Err("unauthorized"))], Ok(())),
            (vec![unit("a", Err("scope_unavailable"))], Ok(())),
            (vec![unit("a", Err("parent_profile_mismatch"))], Err("a: parent_profile_mismatch")),
            (vec![unit("a", Ok(())), unit("b", Ok(()))], Err("ambiguous_callback_route")),
            (vec![], Err("no_callback_route: no owner serves this host and harness")),
        ];
        for (attempts, expected) in cases {
            let label = format!("{attempts:?}");
            assert_eq!(promise(attempts), expected.map_err(str::to_owned), "{label}");
        }
    }
}
