//! What was found and how to say it. A value never gets here, only names and places.

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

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

/// The owner is told about anything in a public place and about stored secrets anywhere.
pub fn worth_telling(f: &Finding) -> bool {
    f.public || f.stored
}

pub fn text(f: &Finding) -> String {
    let link = match f.repo.strip_prefix("gist:") {
        Some(id) => format!("https://gist.github.com/{id}/{}", f.commit),
        None => format!("https://github.com/{}/commit/{}", f.repo, f.commit),
    };
    let place = format!("{}, файл {}, {link}", f.repo, f.path);
    match (f.stored, f.public) {
        (true, true) => format!("УТЕЧКА: ключ «{}» попал в публичный репозиторий. Его надо заменить. Где: {place}", f.what),
        (true, false) => format!("Ключ «{}» лежит в приватном репозитории. Его надо убрать из кода. Где: {place}", f.what),
        (false, true) => format!("Похоже на настоящий ключ ({}) в публичном репозитории. Проверить; если настоящий, заменить. Где: {place}", f.what),
        (false, false) => format!("Похоже на ключ ({}) в приватном репозитории. Где: {place}", f.what),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert!(text(&open[0]).starts_with("УТЕЧКА: ключ «bot»"));
        assert!(text(&open[0]).ends_with("me/x, файл a.env, https://github.com/me/x/commit/c"));
        let gist = Finding { repo: "gist:ab1".into(), ..open[0].clone() };
        assert!(text(&gist).ends_with("https://gist.github.com/ab1/c"));
    }
}
