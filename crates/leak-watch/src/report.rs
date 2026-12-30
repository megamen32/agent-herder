//! What was found and how to say it. A value never gets here, only names and places.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Finding {
    pub repo: String,
    pub public: bool,
    /// The name in the store, or the kind of key.
    pub what: String,
    /// True for a match with a stored secret, false for a look-alike.
    pub stored: bool,
    pub path: String,
    pub commit: String,
    /// Tells two look-alikes apart without showing them.
    pub id: String,
}

/// Findings not reported before; `known` learns them. One leak is reported once per repository,
/// and again if the repository becomes public.
pub fn fresh(found: Vec<Finding>, known: &mut BTreeSet<String>) -> Vec<Finding> {
    found.into_iter().filter(|f| known.insert(format!("{}|{}|{}|{}", f.repo, f.what, f.id, f.public))).collect()
}

/// What a fork reports: a look-alike that the parent project already has was not leaked by the owner.
/// A stored secret is always kept.
pub fn own(found: Vec<Finding>, mut in_parent: impl FnMut(&str) -> bool) -> Vec<Finding> {
    found.into_iter().filter(|f| f.stored || !in_parent(&f.commit)).collect()
}

/// The owner is told about anything in a public place and about stored secrets anywhere.
pub fn worth_telling(f: &Finding) -> bool {
    f.public || f.stored
}

/// One message for one place: a password saved in the store under ten names is one leak, not ten.
pub fn by_place(found: Vec<Finding>) -> Vec<Vec<Finding>> {
    let mut places: BTreeMap<(String, String, String, bool), Vec<Finding>> = BTreeMap::new();
    for f in found {
        places.entry((f.repo.clone(), f.commit.clone(), f.path.clone(), f.stored)).or_default().push(f);
    }
    places.into_values().collect()
}

/// What to say about findings from one place, see `by_place`.
pub fn text(found: &[Finding]) -> String {
    let Some(f) = found.first() else { return String::new() };
    let link = match f.repo.strip_prefix("gist:") {
        Some(id) => format!("https://gist.github.com/{id}/{}", f.commit),
        None => format!("https://github.com/{}/commit/{}", f.repo, f.commit),
    };
    let place = format!("{}, файл {}, {link}", f.repo, f.path);
    let what = found.iter().map(|f| f.what.as_str()).collect::<BTreeSet<_>>().into_iter().collect::<Vec<_>>().join(", ");
    match (f.stored, f.public) {
        (true, true) => format!("УТЕЧКА в публичном репозитории. Заменить: {what}. Где: {place}"),
        (true, false) => format!("Ключ лежит в приватном репозитории, его надо убрать из кода. Имена: {what}. Где: {place}"),
        (false, true) => format!("Похоже на настоящий ключ ({what}) в публичном репозитории. Проверить; если настоящий, заменить. Где: {place}"),
        (false, false) => format!("Похоже на ключ ({what}) в приватном репозитории. Где: {place}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fork_drops_only_look_alikes_that_the_parent_has() {
        let f = |stored, commit: &str| Finding { repo: "me/fork".into(), public: true, what: "k".into(), stored, path: "p".into(), commit: commit.into(), id: "1".into() };
        let found = vec![f(false, "theirs"), f(false, "mine"), f(true, "theirs")];
        assert_eq!(own(found, |c| c == "theirs"), [f(false, "mine"), f(true, "theirs")]);
    }

    #[test]
    fn only_a_look_alike_in_a_private_place_is_kept_quiet() {
        let f = |public, stored| Finding { repo: "me/x".into(), public, what: "bot".into(), stored, path: "a".into(), commit: "c".into(), id: String::new() };
        let told: Vec<bool> = [(true, true), (true, false), (false, true), (false, false)].into_iter().map(|(p, s)| worth_telling(&f(p, s))).collect();
        assert_eq!(told, [true, true, true, false]);
    }

    #[test]
    fn one_leak_is_said_once_until_the_repository_opens() {
        let f = Finding { repo: "me/x".into(), public: false, what: "bot".into(), stored: true, path: "a.env".into(), commit: "c".into(), id: String::new() };
        let mut known = BTreeSet::new();
        assert_eq!(fresh(vec![f.clone(), Finding { path: "b".into(), ..f.clone() }], &mut known).len(), 1);
        assert!(fresh(vec![f.clone()], &mut known).is_empty());
        assert_eq!(fresh(vec![Finding { id: "the next key".into(), ..f.clone() }], &mut known).len(), 1);
        let open = fresh(vec![Finding { public: true, ..f }], &mut known);
        assert!(text(&open).starts_with("УТЕЧКА в публичном репозитории. Заменить: bot."));
        assert!(text(&open).ends_with("me/x, файл a.env, https://github.com/me/x/commit/c"));
        let gist = Finding { repo: "gist:ab1".into(), ..open[0].clone() };
        assert!(text(&[gist]).ends_with("https://gist.github.com/ab1/c"));
    }

    #[test]
    fn one_password_under_many_names_is_one_message() {
        let f = |what: &str, path: &str, stored| Finding { repo: "me/x".into(), public: false, what: what.into(), stored, path: path.into(), commit: "c".into(), id: String::new() };
        let places = by_place(vec![f("router", "a", true), f("vpn", "b", true), f("mail", "a", true), f("Telegram", "a", false)]);
        let names: Vec<Vec<&str>> = places.iter().map(|p| p.iter().map(|f| f.what.as_str()).collect()).collect();
        assert_eq!(names, [vec!["Telegram"], vec!["router", "mail"], vec!["vpn"]]);
        assert!(text(&places[1]).contains("Имена: mail, router. Где: me/x, файл a,"));
    }
}
