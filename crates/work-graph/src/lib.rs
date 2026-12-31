//! Pure operations over a work graph. Single-item queries borrow nodes from
//! the caller's indexes and visit only the relevant links.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

/// The graph facts borrowed from a node.
pub trait Node {
    fn id(&self) -> &str;
    fn parent(&self) -> Option<&str>;
    fn after(&self) -> &[String];
    fn is_open(&self) -> bool;
}

/// Look up nodes by a normalized [`key`].
pub trait Lookup {
    type Node: Node;

    /// Borrow the canonical node for this key from the index.
    fn get(&self, key: &str) -> Option<&Self::Node>;
}

/// Look up the written reverse links (which may include invalid parent edges).
pub trait Tree: Lookup {
    /// Nodes naming `parent_key` as their parent, in the caller's preferred order.
    fn child_candidates(&self, parent_key: &str) -> impl Iterator<Item = &Self::Node>;
}

/// Item IDs are case-insensitive and ignore surrounding whitespace.
pub fn key(id: &str) -> Cow<'_, str> {
    let id = id.trim();
    if id.is_ascii() && !id.bytes().any(|byte| byte.is_ascii_uppercase()) {
        Cow::Borrowed(id)
    } else {
        Cow::Owned(id.to_lowercase())
    }
}

/// A plain node for callers that don't have their own model.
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

impl Node for Link {
    fn id(&self) -> &str {
        &self.id
    }
    fn parent(&self) -> Option<&str> {
        self.parent.as_deref()
    }
    fn after(&self) -> &[String] {
        &self.after
    }
    fn is_open(&self) -> bool {
        !self.closed
    }
}

struct ByKey<'a>(BTreeMap<Cow<'a, str>, &'a Link>);

impl<'a> ByKey<'a> {
    fn new(links: &'a [Link]) -> Self {
        Self(links.iter().map(|link| (key(&link.id), link)).collect())
    }
}

impl Lookup for ByKey<'_> {
    type Node = Link;

    fn get(&self, id: &str) -> Option<&Link> {
        self.0.get(id).copied()
    }
}

fn written_parent<'a, G: Lookup>(graph: &'a G, node: &G::Node) -> Option<&'a G::Node> {
    let id = key(node.parent()?);
    if id.is_empty() {
        return None;
    }
    graph.get(&id)
}

fn reaches_parent<G: Lookup>(graph: &G, start: &G::Node, wanted: &str) -> bool {
    let mut seen = BTreeSet::new();
    let mut next = Some(start);
    while let Some(node) = next {
        let id = key(node.id());
        if id == wanted {
            return true;
        }
        if !seen.insert(id) {
            return false;
        }
        next = written_parent(graph, node);
    }
    false
}

/// The known parent, unless its chain leads back to the given node.
pub fn parent_of<'a, G: Lookup>(graph: &'a G, node: &G::Node) -> Option<&'a G::Node> {
    let parent = written_parent(graph, node)?;
    if parent.parent().is_none() {
        return Some(parent);
    }
    (!reaches_parent(graph, parent, &key(node.id()))).then_some(parent)
}

/// The ancestors of `node`, from the root down to its direct parent.
pub fn path<'a, G: Lookup>(graph: &'a G, node: &G::Node) -> Vec<&'a G::Node> {
    let Some(parent) = written_parent(graph, node) else {
        return Vec::new();
    };
    let origin = graph.get(&key(node.id()));
    let mut up: Vec<&G::Node> = Vec::new();
    let mut next = Some(parent);
    while let Some(parent) = next {
        if origin.is_some_and(|origin| std::ptr::eq(origin, parent)) {
            return Vec::new();
        }
        // Lookups borrow the same node each time. If the chain enters a
        // cycle, the first member is visible but its own parent is not.
        if let Some(entry) = up.iter().position(|&seen| std::ptr::eq(seen, parent)) {
            up.truncate(entry + 1);
            break;
        }
        up.push(parent);
        next = written_parent(graph, parent);
    }
    up.reverse();
    up
}

/// The direct children with a valid parent, in reverse-index order.
pub fn children<'a, G: Tree>(graph: &'a G, id: &str) -> Vec<&'a G::Node> {
    let id = key(id);
    if id.is_empty() {
        return Vec::new();
    }
    let mut children = graph.child_candidates(&id).peekable();
    if children.peek().is_none() {
        return Vec::new();
    }
    let Some(parent) = graph.get(&id) else {
        return Vec::new();
    };
    // A child's edge can only lead back to that child if the named parent
    // itself belongs to a cycle. Check the shared chain once in the normal case.
    if parent.parent().is_some() && parent_of(graph, parent).is_none() {
        children.filter(|child| parent_of(graph, child).is_some()).collect()
    } else {
        children.collect()
    }
}

/// Every descendant, visiting the last indexed child first (depth first).
pub fn below<'a, G: Tree>(graph: &'a G, id: &str) -> Vec<&'a G::Node> {
    let mut all = Vec::new();
    let mut next = children(graph, id);
    while let Some(child) = next.pop() {
        next.extend(children(graph, child.id()));
        all.push(child);
    }
    all
}

/// IDs participating in a parent or dependency cycle.
///
/// Parent and dependency links are checked independently. Unlike scheduling,
/// this topology check includes closed nodes.
pub fn circles(links: &[Link]) -> BTreeSet<String> {
    let known: BTreeMap<_, _> = links
        .iter()
        .enumerate()
        .map(|(i, link)| (key(&link.id), i))
        .collect();
    let lookup = |id: &str| known.get(&key(id)).copied();
    [false, true]
        .into_iter()
        .flat_map(|dependency| {
            let edges: Vec<Vec<usize>> = links
                .iter()
                .map(|link| {
                    if dependency {
                        link.after.iter().filter_map(|id| lookup(id)).collect()
                    } else {
                        link.parent()
                            .filter(|id| !id.trim().is_empty())
                            .and_then(lookup)
                            .into_iter()
                            .collect()
                    }
                })
                .collect();
            cycle_members(&edges)
        })
        .map(|i| key(&links[i].id).into_owned())
        .collect()
}

fn cycle_members(edges: &[Vec<usize>]) -> Vec<usize> {
    let mut reverse = vec![Vec::new(); edges.len()];
    for (from, targets) in edges.iter().enumerate() {
        for &to in targets {
            reverse[to].push(from);
        }
    }

    // Strongly connected components: get finishing order in the forward
    // graph, then walk the reverse graph in reverse finishing order.
    let mut finished = Vec::with_capacity(edges.len());
    let mut seen = vec![false; edges.len()];
    let mut stack = Vec::new();
    for start in 0..edges.len() {
        if std::mem::replace(&mut seen[start], true) {
            continue;
        }
        stack.push((start, edges[start].iter()));
        while let Some((node, outgoing)) = stack.last_mut() {
            if let Some(&next) = outgoing.next() {
                if !std::mem::replace(&mut seen[next], true) {
                    stack.push((next, edges[next].iter()));
                }
            } else {
                finished.push(*node);
                stack.pop();
            }
        }
    }

    seen.fill(false);
    let mut members = Vec::new();
    let mut component = Vec::new();
    let mut pending = Vec::new();
    for start in finished.into_iter().rev() {
        if std::mem::replace(&mut seen[start], true) {
            continue;
        }
        pending.push(start);
        while let Some(node) = pending.pop() {
            component.push(node);
            for &next in &reverse[node] {
                if !std::mem::replace(&mut seen[next], true) {
                    pending.push(next);
                }
            }
        }
        if component.len() > 1 || edges[start].contains(&start) {
            members.extend_from_slice(&component);
        }
        component.clear();
    }
    members
}

/// Whether an open dependency chain from `start` reaches the named item.
pub fn waits_for<G: Lookup>(graph: &G, start: &G::Node, wanted: &str) -> bool {
    reaches_dependency(graph, start, &key(wanted))
}

fn reaches_dependency<G: Lookup>(graph: &G, start: &G::Node, wanted: &str) -> bool {
    if key(start.id()) == wanted {
        return true;
    }
    if !start.is_open() || start.after().is_empty() {
        return false;
    }

    let mut seen = BTreeSet::new();
    let mut next: Vec<_> = start.after().iter().collect();
    while let Some(id) = next.pop() {
        let id = key(id);
        if id == wanted {
            return true;
        }
        let node = graph.get(&id).filter(|node| node.is_open());
        if seen.insert(id)
            && let Some(node) = node
        {
            next.extend(node.after());
        }
    }
    false
}

/// Open, known prerequisites that still block `node`. Unknown prerequisites
/// and edges that would make a cycle through open work are ignored.
pub fn unmet<'a, G: Lookup>(graph: &'a G, node: &G::Node) -> Vec<&'a G::Node> {
    if node.after().is_empty() {
        return Vec::new();
    }
    let wanted = key(node.id());
    node.after()
        .iter()
        .filter_map(|id| graph.get(&key(id)).filter(|before| before.is_open()))
        .filter(|before| !reaches_dependency(graph, *before, &wanted))
        .collect()
}

/// Open links whose known prerequisites are all closed (unknown references do
/// not block). Cyclic dependency edges are treated like the other malformed
/// edges and do not block.
pub fn ready<'a>(links: &'a [Link]) -> Vec<&'a Link> {
    let known = ByKey::new(links);
    links
        .iter()
        .filter(|link| !link.closed && unmet(&known, *link).is_empty())
        .collect()
}

/// The number of links in the longest dependency chain beginning at each open
/// link. Every link has unit weight; callers that need domain-specific weights
/// can use this topology result to apply them.
pub fn longest_chain(links: &[Link]) -> BTreeMap<String, usize> {
    let known = ByKey::new(links);
    // Relative to the lookup, only the last node for each normalized ID
    // exists. Using shadowed nodes here could reintroduce a dependency cycle.
    let open = || known.0.values().copied().filter(|link| !link.closed);
    let mut result: BTreeMap<String, usize> = open()
        .map(|link| (key(&link.id).into_owned(), 1))
        .collect();
    let edges: Vec<(String, String)> = open()
        .flat_map(|link| {
            unmet(&known, link)
                .into_iter()
                .map(move |before| (key(&before.id).into_owned(), key(&link.id).into_owned()))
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
mod tests;
