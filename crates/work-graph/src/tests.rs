use super::*;

fn link(id: &str, parent: Option<&str>, after: &[&str], closed: bool) -> Link {
    Link {
        id: id.into(),
        parent: parent.map(str::to_owned),
        after: after.iter().map(|id| (*id).into()).collect(),
        closed,
    }
}

struct Indexed<'a> {
    nodes: ByKey<'a>,
    reverse: BTreeMap<Cow<'a, str>, Vec<&'a Link>>,
}

impl Lookup for Indexed<'_> {
    type Node = Link;

    fn get(&self, id: &str) -> Option<&Link> {
        self.nodes.get(id)
    }
}

impl Tree for Indexed<'_> {
    fn child_candidates(&self, id: &str) -> impl Iterator<Item = &Link> {
        self.reverse.get(id).into_iter().flatten().copied()
    }
}

fn index(links: &[Link]) -> Indexed<'_> {
    let mut reverse = BTreeMap::<_, Vec<_>>::new();
    for link in links {
        if let Some(parent) = link.parent() {
            reverse.entry(key(parent)).or_default().push(link);
        }
    }
    Indexed {
        nodes: ByKey::new(links),
        reverse,
    }
}

fn ids(links: Vec<&Link>) -> Vec<&str> {
    links.into_iter().map(Node::id).collect()
}

#[test]
fn link_new_preserves_id_and_starts_open_without_links() {
    let node = Link::new(" Item ");
    assert_eq!(node.id(), " Item ");
    assert_eq!(node.parent(), None);
    assert!(node.after().is_empty());
    assert!(node.is_open());
}

#[test]
fn longest_chain_ignores_links_from_shadowed_nodes() {
    let links = [
        link("A", None, &["b"], false),
        link("B", None, &["a"], false),
        Link::new("a"),
        Link::new("b"),
    ];
    assert_eq!(
        longest_chain(&links),
        BTreeMap::from([("a".into(), 1), ("b".into(), 1)])
    );
}

#[test]
fn keys_normalize_without_copying_already_normalized_ids() {
    assert!(matches!(key(" stable-id "), Cow::Borrowed("stable-id")));
    assert_eq!(key(" MiXeD-Ä "), "mixed-ä");
}

#[test]
fn children_follow_the_reverse_index_and_ignore_invalid_parent_edges() {
    let links = [
        link("a", Some("b"), &[], false),
        link("b", Some("a"), &[], false),
        link("tail", Some("b"), &[], false),
        link("orphan", Some("missing"), &[], false),
        link("farther", Some("tail"), &[], false),
        link("self", Some("self"), &[], false),
        link("", None, &[], false),
        link("blank-parent", Some(" "), &[], false),
    ];
    let graph = index(&links);
    assert_eq!(
        circles(&links),
        BTreeSet::from(["a".into(), "b".into(), "self".into()])
    );
    assert!(children(&graph, "missing").is_empty());
    assert!(children(&graph, "").is_empty());
    assert!(children(&graph, "self").is_empty());
    assert!(children(&graph, "a").is_empty());
    assert!(path(&graph, &links[3]).is_empty());
    assert_eq!(ids(children(&graph, "b")), ["tail"]);
    assert_eq!(ids(below(&graph, "b")), ["tail", "farther"]);
    assert!(path(&graph, &links[0]).is_empty());
    assert_eq!(ids(path(&graph, &links[2])), ["b"]);
    assert_eq!(ids(path(&graph, &links[4])), ["b", "tail"]);
}

#[test]
fn open_dependency_edges_cycle_only_through_open_work() {
    let links = [
        link(
            "next",
            None,
            &["first", "closed", "missing", "NEXT", "cycle"],
            false,
        ),
        link("first", None, &["closed"], false),
        link("closed", None, &["next"], true),
        link("cycle", None, &[" next "], false),
        link("other", None, &[], false),
    ];
    let graph = ByKey::new(&links);
    assert!(!waits_for(&graph, &links[1], "next"));
    assert!(waits_for(&graph, &links[3], "next"));
    assert_eq!(ids(unmet(&graph, &links[0])), ["first"]);
    assert_eq!(ids(ready(&links)), ["first", "cycle", "other"]);

    let cycle = [
        link("first", None, &["second"], false),
        link("second", None, &["first"], false),
    ];
    assert_eq!(
        circles(&cycle),
        BTreeSet::from(["first".into(), "second".into()])
    );
}

#[test]
fn circles_find_all_dependency_branches_without_including_tails_or_mixed_edges() {
    let links = [
        link("a", None, &["x", "extra", "sink"], false),
        link("x", None, &["missing", "sink", " A "], false),
        link("extra", None, &["x"], true),
        link("sink", None, &[], false),
        link("tail", None, &["a"], false),
        link("self", None, &["sink", "self"], false),
        link("one", Some("two"), &[], false),
        link("two", None, &["one"], false),
    ];
    assert_eq!(
        circles(&links),
        BTreeSet::from(["a".into(), "extra".into(), "self".into(), "x".into()])
    );
}

#[test]
fn tree_and_longest_chain_preserve_order() {
    let links = [
        link("Root", None, &[], false),
        link("child", Some(" root "), &["leaf"], false),
        link("leaf", Some("child"), &["child"], false),
        link("last", Some("ROOT"), &["child"], true),
        link("next", Some("last"), &["child"], false),
    ];
    let graph = index(&links);
    assert_eq!(ids(path(&graph, &links[2])), ["Root", "child"]);
    assert_eq!(ids(children(&graph, "root")), ["child", "last"]);
    assert_eq!(
        ids(below(&graph, "root")),
        ["last", "next", "child", "leaf"]
    );
    assert_eq!(longest_chain(&links)["child"], 2);
}
