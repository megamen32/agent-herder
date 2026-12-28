use super::reportable;

#[test]
fn a_chat_parent_hears_only_the_newest_outcome() {
    assert_eq!(
        reportable(["old", "older", "newest"].into_iter(), true),
        ["newest"]
    );
    assert!(reportable(std::iter::empty::<&str>(), true).is_empty());
}

#[test]
fn a_session_parent_still_hears_every_turn() {
    assert_eq!(reportable(["a", "b"].into_iter(), false), ["a", "b"]);
}
