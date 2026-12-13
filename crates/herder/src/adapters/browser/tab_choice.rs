#[derive(Debug, PartialEq, Eq)]
pub(super) enum Intent<'a> {
    Pinned(u64),
    Anchor,
    Conversation(&'a str),
    Fresh,
}

pub(super) struct Scope<'a> {
    pub browser: &'a str,
    pub origin: &'a str,
    pub owner: &'a str,
}

pub(super) struct TabFact<'a> {
    pub id: u64,
    pub browser: &'a str,
    pub origin: &'a str,
    pub path: &'a str,
    pub owner: Option<&'a str>,
    pub leased: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum TabChoice {
    Exact(u64),
    Claim(u64),
    Create,
    Reject,
}

pub(super) fn post_claim_matches(intent: &Intent<'_>, scope: &Scope<'_>, tab: &TabFact<'_>, expected_window: u64, window: Option<u64>) -> bool {
    let route = match intent {
        Intent::Anchor => tab.path == "/",
        Intent::Conversation(id) => tab.path.strip_prefix("/c/") == Some(*id),
        _ => false,
    };
    tab.browser == scope.browser && tab.origin == scope.origin && tab.owner == Some(scope.owner) && window == Some(expected_window) && route
}

pub(super) fn resolve_tab(
    intent: &Intent<'_>,
    scope: &Scope<'_>,
    remembered: Option<u64>,
    tabs: &[TabFact<'_>],
) -> TabChoice {
    if *intent == Intent::Fresh {
        return TabChoice::Create;
    }
    let matches_scope = |tab: &&TabFact<'_>| tab.browser == scope.browser && tab.origin == scope.origin;
    if let Intent::Pinned(id) = intent {
        return if tabs.iter().filter(matches_scope).any(|tab| tab.id == *id && !tab.leased && tab.owner == Some(scope.owner)) {
            TabChoice::Exact(*id)
        } else {
            TabChoice::Reject
        };
    }
    let route_matches = |tab: &&TabFact<'_>| match intent {
        Intent::Anchor => tab.path == "/",
        Intent::Conversation(remote) => tab.path.strip_prefix("/c/") == Some(*remote),
        _ => false,
    };
    let candidates = || tabs.iter().filter(matches_scope).filter(route_matches);
    let _ = remembered;
    let mut candidates = candidates().filter(|tab| tab.owner == Some(scope.owner));
    match (candidates.next(), candidates.next()) {
        (None, _) => TabChoice::Create,
        (Some(tab), None) if !tab.leased => TabChoice::Claim(tab.id),
        (Some(_), None) => TabChoice::Reject,
        (Some(_), Some(_)) => TabChoice::Reject,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fact(id: u64) -> TabFact<'static> {
        TabFact { id, browser: "profile", origin: "https://chatgpt.com", path: "/c/a", owner: Some("route"), leased: false }
    }

    #[test]
    fn resolver_table() {
        let scope = Scope { browser: "profile", origin: "https://chatgpt.com", owner: "route" };
        let tabs = [fact(9)];
        assert_eq!(resolve_tab(&Intent::Pinned(8), &scope, None, &tabs), TabChoice::Reject);
        assert_eq!(resolve_tab(&Intent::Pinned(9), &scope, None, &tabs), TabChoice::Exact(9));
        assert_eq!(resolve_tab(&Intent::Pinned(1), &scope, None, &[TabFact { owner: Some("foreign"), ..fact(1) }]), TabChoice::Reject);
        assert_eq!(resolve_tab(&Intent::Fresh, &scope, None, &tabs), TabChoice::Create);
        assert_eq!(resolve_tab(&Intent::Conversation("a"), &scope, Some(9), &tabs), TabChoice::Claim(9));
        assert_eq!(resolve_tab(&Intent::Conversation("a"), &scope, None, &tabs), TabChoice::Claim(9));
        assert_eq!(resolve_tab(&Intent::Conversation("a"), &scope, None, &[fact(3), fact(9)]), TabChoice::Reject);
        assert_eq!(resolve_tab(&Intent::Conversation("a"), &scope, Some(42), &tabs), TabChoice::Claim(9));
        for bad in [
            TabFact { browser: "foreign", ..fact(1) },
            TabFact { origin: "https://chatgpt.com.evil", ..fact(1) },
            TabFact { path: "/c/ab", ..fact(1) },
            TabFact { owner: Some("herder-chatgpt"), ..fact(1) },
        ] {
            assert_eq!(resolve_tab(&Intent::Conversation("a"), &scope, None, &[bad]), TabChoice::Create);
        }
        assert_eq!(resolve_tab(&Intent::Anchor, &scope, None, &[]), TabChoice::Create);
        assert_eq!(resolve_tab(&Intent::Conversation("a"), &scope, None, &[TabFact { leased: true, ..fact(1) }]), TabChoice::Reject);
    }

    #[test]
    fn unavailable_or_invalidated_label_is_a_miss_and_duplicates_are_rejected() {
        let scope = Scope { browser: "profile", origin: "https://chatgpt.com", owner: "route" };
        let unlabelled = TabFact { owner: None, ..fact(1) };
        assert_eq!(resolve_tab(&Intent::Conversation("a"), &scope, Some(1), &[unlabelled]), TabChoice::Create);
        assert_eq!(resolve_tab(&Intent::Conversation("a"), &scope, None, &[fact(1), fact(2)]), TabChoice::Reject);
        assert_eq!(resolve_tab(&Intent::Conversation("a"), &scope, Some(1), &[TabFact { leased: true, ..fact(1) }, fact(2)]), TabChoice::Reject);
    }

    #[test]
    fn post_claim_checks_route_label_origin_path_and_window() {
        let scope = Scope { browser: "profile", origin: "https://chatgpt.com", owner: "route" };
        let intent = Intent::Conversation("a");
        for (tab, window, expected) in [
            (fact(1), Some(7), true),
            (TabFact { origin: "https://evil.example", ..fact(1) }, Some(7), false),
            (TabFact { path: "/c/ab", ..fact(1) }, Some(7), false),
            (TabFact { owner: None, ..fact(1) }, Some(7), false),
            (fact(1), Some(8), false),
            (fact(1), None, false),
        ] {
            assert_eq!(post_claim_matches(&intent, &scope, &tab, 7, window), expected);
        }
    }
}
