//! Pure operations over a work graph.
//!
//! [`Link`] deliberately contains no project-specific model. Unknown references
//! are ignored, and cyclic references never make an operation loop forever.
//! Callers can therefore use these functions while replaying an incomplete
//! or still-being-edited plan.

use std::collections::{BTreeMap, BTreeSet};

/// The graph facts needed by this crate.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Link {
    pub id: String,
    pub parent: Option<String>,
    pub after: Vec<String>,
    pub closed: bool,
}

impl Link {
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            parent: None,
            after: Vec::new(),
            closed: false,
        }
    }
}

fn key(id: &str) -> String {
    id.trim().to_ascii_lowercase()
}

fn by_key<'a>(links: &'a [Link]) -> BTreeMap<String, &'a Link> {
    links.iter().map(|link| (key(&link.id), link)).collect()
}

/// The ancestors of `id`, from the root down to its direct parent.
pub fn path<'a>(links: &'a [Link], id: &str) -> Vec<&'a Link> {
    let known = by_key(links);
    let mut result: Vec<&'a Link> = Vec::new();
    let mut current = key(id);
    let mut seen = BTreeSet::new();
    while let Some(link) = known.get(&current) {
        if !seen.insert(current.clone()) {
            return Vec::new();
        }
        let Some(parent) = link
            .parent
            .as_deref()
            .filter(|parent| !parent.trim().is_empty())
        else {
            break;
        };
        let parent_key = key(parent);
        let Some(parent_link) = known.get(&parent_key) else {
            break;
        };
        if seen.contains(&parent_key) {
            return Vec::new();
        }
        result.push(*parent_link);
        current = parent_key;
    }
    result.reverse();
    result
}

/// The direct children of `id`, in input order.
pub fn children<'a>(links: &'a [Link], id: &str) -> Vec<&'a Link> {
    let wanted = key(id);
    let circles = circles(links);
    links
        .iter()
        .filter(|link| {
            !circles.contains(&key(&link.id))
                && link.parent
                    .as_deref()
                    .is_some_and(|parent| key(parent) == wanted)
                && path(links, &link.id)
                    .last()
                    .is_some_and(|parent| key(&parent.id) == wanted)
        })
        .collect()
}

/// Every descendant of `id`, breadth-first, in input order within each level.
pub fn below<'a>(links: &'a [Link], id: &str) -> Vec<&'a Link> {
    let mut result = Vec::new();
    let mut frontier = children(links, id);
    while !frontier.is_empty() {
        let mut next = Vec::new();
        for child in frontier {
            next.extend(children(links, &child.id));
            result.push(child);
        }
        frontier = next;
    }
    result
}

/// IDs participating in a parent or dependency cycle.
///
/// Parent and dependency links are checked independently. A malformed cycle is
/// reported, but it never makes the traversal functions loop.
pub fn circles(links: &[Link]) -> BTreeSet<String> {
    let known = by_key(links);
    let mut result = BTreeSet::new();
    for link in links {
        for dependency in [false, true] {
            let starts: Vec<&Link> = if dependency {
                link.after.iter().filter_map(|item| known.get(&key(item)).copied()).collect()
            } else {
                link.parent.as_deref().and_then(|item| known.get(&key(item))).into_iter().copied().collect()
            };
            for mut current in starts {
                let mut seen = vec![key(&link.id)];
                loop {
                    let id = key(&current.id);
                    if let Some(start) = seen.iter().position(|item| item == &id) {
                        result.extend(seen[start..].iter().cloned());
                        break;
                    }
                    seen.push(id);
                    let next = if dependency {
                        current.after.first().and_then(|item| known.get(&key(item)))
                    } else {
                        current.parent.as_deref().and_then(|item| known.get(&key(item)))
                    };
                    let Some(next) = next else { break };
                    current = next;
                }
            }
        }
    }
    result
}

fn waits_for(known: &BTreeMap<String, &Link>, start: &str, wanted: &str) -> bool {
    let mut seen = BTreeSet::new();
    let mut next = vec![key(start)];
    while let Some(id) = next.pop() {
        if id == key(wanted) {
            return true;
        }
        if !seen.insert(id.clone()) {
            continue;
        }
        if let Some(link) = known.get(&id) {
            next.extend(link.after.iter().map(|item| key(item)));
        }
    }
    false
}

/// Open, known prerequisites that still block `id`.
///
/// An edge that would make a dependency cycle is ignored, as is an unknown
/// reference. This is intentional: a malformed plan must not stop unrelated
/// work or cause replay to loop.
pub fn unmet<'a>(links: &'a [Link], id: &str) -> Vec<&'a Link> {
    let known = by_key(links);
    let wanted = key(id);
    let Some(task) = known.get(&wanted) else {
        return Vec::new();
    };
    task.after
        .iter()
        .filter_map(|after| known.get(&key(after)).copied())
        .filter(|before| !before.closed)
        .filter(|before| !waits_for(&known, &before.id, &wanted))
        .collect()
}

/// Open links whose known prerequisites are all closed (unknown references do
/// not block). Cyclic dependency edges are treated like the other malformed
/// edges and do not block.
pub fn ready<'a>(links: &'a [Link]) -> Vec<&'a Link> {
    links
        .iter()
        .filter(|link| !link.closed && unmet(links, &link.id).is_empty())
        .collect()
}

/// The number of links in the longest dependency chain beginning at each open
/// link. Every link has unit weight; callers that need domain-specific weights
/// can use this topology result to apply them.
pub fn longest_chain(links: &[Link]) -> BTreeMap<String, usize> {
    let mut result: BTreeMap<String, usize> = links
        .iter()
        .filter(|link| !link.closed)
        .map(|link| (key(&link.id), 1))
        .collect();
    let edges: Vec<(String, String)> = links
        .iter()
        .filter(|link| !link.closed)
        .flat_map(|link| {
            unmet(links, &link.id)
                .into_iter()
                .map(move |before| (key(&before.id), key(&link.id)))
        })
        .collect();
    loop {
        let mut changed = false;
        for (before, after) in &edges {
            let candidate = result[after] + 1;
            if result[before] < candidate {
                result.insert(before.clone(), candidate);
                changed = true;
            }
        }
        if !changed {
            return result;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(id: &str, parent: Option<&str>, after: &[&str], closed: bool) -> Link {
        Link {
            id: id.into(),
            parent: parent.map(str::to_owned),
            after: after.iter().map(|id| (*id).into()).collect(),
            closed,
        }
    }

    #[test]
    fn circles_reports_parent_cycles_and_unknown_parents_are_not_cycles() {
        let links = vec![
            link("a", Some("b"), &[], false),
            link("b", Some("a"), &[], false),
            link("orphan", Some("missing"), &[], false),
        ];
        assert_eq!(circles(&links), BTreeSet::from(["a".into(), "b".into()]));
        assert!(path(&links, "orphan").is_empty());

        let dependencies = vec![
            link("first", None, &["second"], false),
            link("second", None, &["first"], false),
        ];
        assert_eq!(circles(&dependencies), BTreeSet::from(["first".into(), "second".into()]));
    }

    #[test]
    fn unknown_ids_do_not_block_ready_work() {
        let links = vec![
            link("done", None, &[], true),
            link("next", None, &["done", "missing"], false),
            link("other", None, &[], false),
        ];
        assert_eq!(
            unmet(&links, "next")
                .iter()
                .map(|link| link.id.as_str())
                .collect::<Vec<_>>(),
            Vec::<&str>::new()
        );
        assert_eq!(
            ready(&links)
                .iter()
                .map(|link| link.id.as_str())
                .collect::<Vec<_>>(),
            ["next", "other"]
        );
    }

    #[test]
    fn parent_tree_and_longest_chain_are_deterministic() {
        let links = vec![
            link("root", None, &[], false),
            link("child", Some("root"), &[], false),
            link("leaf", Some("child"), &["child"], false),
        ];
        assert_eq!(
            path(&links, "leaf")
                .iter()
                .map(|link| link.id.as_str())
                .collect::<Vec<_>>(),
            ["root", "child"]
        );
        assert_eq!(
            children(&links, "root")
                .iter()
                .map(|link| link.id.as_str())
                .collect::<Vec<_>>(),
            ["child"]
        );
        assert_eq!(
            below(&links, "root")
                .iter()
                .map(|link| link.id.as_str())
                .collect::<Vec<_>>(),
            ["child", "leaf"]
        );
        assert_eq!(longest_chain(&links)["child"], 2);
    }
}
