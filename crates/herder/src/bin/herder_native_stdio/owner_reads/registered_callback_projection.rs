//! Pure, bounded projection of registered, not-yet-admitted callback evidence.
#[derive(Clone, Debug)]
pub(super) struct Registration {
    pub(super) child: String,
    pub(super) child_native: String,
    pub(super) parent_native: String,
    pub(super) parent_host: String,
    pub(super) parent_harness: String,
    pub(super) turn: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Resolved {
    pub(super) reference: String,
    pub(super) native: String,
    pub(super) same_instance: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RegisteredEdge {
    pub(super) waiter: String,
    pub(super) target: String,
}

pub(super) const MAX_REGISTRATIONS: usize = 256;
const MAX_PARENTS: usize = 32;

pub(super) fn project(
    rows: &[Registration],
    complete: bool,
    host: &str,
    harness: &str,
    mut child_grant: impl FnMut(&str) -> Option<Resolved>,
    mut parent_grant: impl FnMut(&str) -> Option<Resolved>,
) -> (Vec<RegisteredEdge>, bool) {
    use std::collections::{BTreeMap, BTreeSet};
    let valid_ref = |r: &str| !r.is_empty() && r.len() <= 4096 && !r.chars().any(char::is_control);
    let mut complete = complete && rows.len() <= MAX_REGISTRATIONS;
    let rows = &rows[..rows.len().min(MAX_REGISTRATIONS)];

    // One outbox identity belongs to child+turn, not to an arbitrary parent.
    // Two distinct sources claiming that same identity are not two waits.
    let mut parents_by_turn = BTreeMap::new();
    let mut conflicts = BTreeSet::new();
    for row in rows {
        let key = (row.child.as_str(), row.turn.as_str());
        let evidence = (
            row.parent_host.as_str(),
            row.parent_harness.as_str(),
            row.parent_native.as_str(),
        );
        if parents_by_turn
            .insert(key, evidence)
            .is_some_and(|previous| previous != evidence)
        {
            conflicts.insert(key);
        }
    }

    let mut children = BTreeMap::new();
    let mut parents = BTreeMap::new();
    let mut seen = BTreeSet::new();
    let mut accepted_parents = BTreeMap::<&str, BTreeSet<String>>::new();
    let mut edges = Vec::new();
    for row in rows {
        let key = (row.child.as_str(), row.turn.as_str());
        if !valid_ref(&row.child)
            || !valid_ref(&row.child_native)
            || !valid_ref(&row.parent_native)
            || row.turn.is_empty()
            || row.turn.len() > 512
            || row.turn.chars().any(char::is_control)
            || row.parent_host != host
            || row.parent_harness != harness
            || conflicts.contains(&key)
        {
            complete = false;
            continue;
        }
        let Some(child) = children
            .entry(row.child.as_str())
            .or_insert_with(|| child_grant(&row.child))
            .as_ref()
        else {
            complete = false;
            continue;
        };
        if !child.same_instance || child.reference != row.child || child.native != row.child_native
        {
            complete = false;
            continue;
        }
        let Some(parent) = parents
            .entry(row.parent_native.as_str())
            .or_insert_with(|| parent_grant(&row.parent_native))
            .as_ref()
        else {
            complete = false;
            continue;
        };
        if !parent.same_instance
            || parent.native != row.parent_native
            || !valid_ref(&parent.reference)
            || parent.reference == child.reference
        {
            complete = false;
            continue;
        }
        if !seen.insert(key) {
            continue;
        }
        let admitted = accepted_parents.entry(row.child.as_str()).or_default();
        if !admitted.contains(&parent.reference) && admitted.len() >= MAX_PARENTS {
            complete = false;
            continue;
        }
        admitted.insert(parent.reference.clone());
        edges.push(RegisteredEdge {
            waiter: parent.reference.clone(),
            target: child.reference.clone(),
        });
    }
    (edges, complete)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(child: &str, parent: &str, turn: &str) -> Registration {
        Registration {
            child: child.into(),
            child_native: format!("native-{child}"),
            parent_native: parent.into(),
            parent_host: "host".into(),
            parent_harness: "claude".into(),
            turn: turn.into(),
        }
    }

    fn child(reference: &str) -> Option<Resolved> {
        (reference != "foreign").then(|| Resolved {
            reference: reference.into(),
            native: format!("native-{reference}"),
            same_instance: true,
        })
    }

    fn parent(native: &str) -> Option<Resolved> {
        match native {
            "p" => Some(Resolved {
                reference: "parent".into(),
                native: native.into(),
                same_instance: true,
            }),
            "p2" => Some(Resolved {
                reference: "parent-two".into(),
                native: native.into(),
                same_instance: true,
            }),
            "wrong-native" => Some(Resolved {
                reference: "other".into(),
                native: "different".into(),
                same_instance: true,
            }),
            "foreign-instance" => Some(Resolved {
                reference: "foreign".into(),
                native: native.into(),
                same_instance: false,
            }),
            "self" => Some(Resolved {
                reference: "c".into(),
                native: native.into(),
                same_instance: true,
            }),
            _ => None,
        }
    }

    #[test]
    fn exact_registered_endpoint_and_turn_are_deduplicated_without_disclosing_refusals() {
        let mut rows = vec![
            row("c", "p", "turn-a"),
            row("c", "p", "turn-a"),
            row("c", "p", "turn-b"),
            row("foreign", "p", "x"),
            row("c", "wrong-native", "y"),
            row("c", "foreign-instance", "z"),
            row("c", "self", "self"),
            row("c", "unavailable", "none"),
        ];
        let mut wrong_host = row("c", "p", "wrong-host");
        wrong_host.parent_host = "other".into();
        rows.push(wrong_host);
        let mut wrong_target = row("c", "p", "wrong-target");
        wrong_target.child_native = "wrong-native".into();
        rows.push(wrong_target);
        rows.push(row("c", "p", "conflict"));
        rows.push(row("c", "p2", "conflict"));
        let (edges, complete) = project(&rows, true, "host", "claude", child, parent);
        assert_eq!(
            edges,
            vec![
                RegisteredEdge {
                    waiter: "parent".into(),
                    target: "c".into()
                },
                RegisteredEdge {
                    waiter: "parent".into(),
                    target: "c".into()
                },
            ]
        );
        assert!(!complete);
    }

    #[test]
    fn bounded_and_incomplete_snapshot_remains_incomplete() {
        let rows = (0..MAX_REGISTRATIONS + 1)
            .map(|i| row("c", "p", &format!("turn-{i}")))
            .collect::<Vec<_>>();
        let (edges, complete) = project(&rows, true, "host", "claude", child, parent);
        assert_eq!(edges.len(), MAX_REGISTRATIONS);
        assert!(!complete);
        assert_eq!(
            project(
                &[row("c", "p", "turn")],
                false,
                "host",
                "claude",
                child,
                parent
            )
            .1,
            false
        );
        assert_eq!(
            project(
                &[row("c", "p", "turn")],
                true,
                "host",
                "claude",
                child,
                parent
            )
            .1,
            true
        );
    }
}
