//! Pure: which session sent which request of the proxy. Both sides note the
//! same model and token counts, and both know the time.
use super::{Proxied, Request};
use std::collections::{BTreeMap, HashMap};

/// A harness notes a request when it ends, the proxy when it begins.
const APART_MS: i64 = 15 * 60_000;

fn key(tokens: &[u64; 4]) -> (u64, u64) {
    (tokens[0] + tokens[2] + tokens[3], tokens[2])
}

/// What is known of one proxied request, as indexes of recorded requests.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Link {
    /// The very same request.
    pub same: Option<usize>,
    /// Some request of its session.
    pub session: Option<usize>,
}

/// The links of every proxied request. A conversation belongs to the session most of its requests were found in,
/// so one unfound request still gets the session of the others.
pub fn link(proxied: &[Proxied], requests: &[Request]) -> Vec<Link> {
    let mut by_key: HashMap<(u64, u64), Vec<usize>> = HashMap::new();
    for (index, request) in requests.iter().enumerate() {
        by_key.entry(key(&request.tokens)).or_default().push(index);
    }
    let found: Vec<Option<usize>> = proxied
        .iter()
        .map(|p| {
            let same = by_key.get(&key(&p.tokens)).filter(|_| key(&p.tokens).0 > 0)?;
            same.iter()
                .filter(|i| requests[**i].model == p.model)
                .map(|i| ((requests[*i].at_ms - p.at_ms).abs(), *i))
                .filter(|(apart, _)| *apart <= APART_MS)
                .min()
                .map(|(_, i)| i)
        })
        .collect();
    let mut votes: BTreeMap<&str, BTreeMap<&str, (usize, usize)>> = BTreeMap::new();
    for (p, index) in proxied.iter().zip(&found) {
        if let Some(index) = index.filter(|_| !p.conversation.is_empty()) {
            let vote = votes.entry(&p.conversation).or_default().entry(&requests[index].session).or_insert((0, index));
            vote.0 += 1;
        }
    }
    let of: BTreeMap<&str, usize> = votes
        .into_iter()
        .filter_map(|(conversation, sessions)| {
            sessions.into_values().max_by_key(|(n, i)| (*n, std::cmp::Reverse(*i))).map(|(_, i)| (conversation, i))
        })
        .collect();
    proxied
        .iter()
        .zip(found)
        .map(|(p, same)| Link { same, session: of.get(p.conversation.as_str()).copied().or(same) })
        .collect()
}

/// Whose a Codex week (`codex@<reset>`) was: the account most of its requests
/// went to in the log of the proxy. The end of the week alone does not tell it
/// after a free reset has moved it.
pub fn weeks(proxied: &[Proxied], requests: &[Request], links: &[Link]) -> BTreeMap<String, String> {
    let mut votes: BTreeMap<&str, BTreeMap<&str, usize>> = BTreeMap::new();
    for (p, link) in proxied.iter().zip(links) {
        if let Some(request) = link.same.map(|i| &requests[i]).filter(|r| r.account.starts_with("codex@")) {
            *votes.entry(&request.account).or_default().entry(&p.account).or_default() += 1;
        }
    }
    votes
        .into_iter()
        .filter_map(|(week, accounts)| {
            let all: usize = accounts.values().sum();
            // Two accounts under one week: nobody's rather than a guess.
            let (account, votes) = accounts.into_iter().max_by_key(|(_, n)| *n)?;
            (votes * 10 >= all * 9).then(|| (week.to_owned(), account.to_owned()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sent(session: &str, at_min: i64, tokens: [u64; 4]) -> Request {
        Request { session: session.into(), at_ms: at_min * 60_000, tokens, ..Request::default() }
    }
    fn seen(conversation: &str, at_min: i64, tokens: [u64; 4]) -> Proxied {
        Proxied { conversation: conversation.into(), at_ms: at_min * 60_000, tokens, ..Proxied::default() }
    }

    #[test]
    fn requests_meet_by_tokens_and_time() {
        let requests = [sent("a", 1, [10, 1, 5, 0]), sent("b", 100, [10, 1, 5, 0]), sent("b", 101, [7, 1, 0, 3])];
        let proxied = [
            seen("x", 0, [10, 9, 5, 0]),
            seen("y", 99, [10, 9, 5, 0]),
            // Cache writes count as input.
            seen("", 101, [10, 1, 0, 0]),
            // Found through its conversation: refused, so no tokens.
            seen("y", 103, [0; 4]),
            // The same tokens of another model.
            Proxied { model: "m".into(), ..seen("", 1, [10, 1, 5, 0]) },
            // Same tokens, but an hour away.
            seen("z", 40, [10, 1, 5, 0]),
            seen("", 40, [0; 4]),
        ];
        let sessions: Vec<_> = link(&proxied, &requests).into_iter().map(|l| l.session).collect();
        assert_eq!(sessions, [Some(0), Some(1), Some(2), Some(1), None, None, None]);
    }

    #[test]
    fn a_conversation_belongs_to_most_of_its_requests() {
        let requests = [sent("a", 1, [1, 0, 0, 0]), sent("b", 2, [2, 0, 0, 0]), sent("b", 3, [3, 0, 0, 0])];
        let proxied = [seen("x", 1, [1, 0, 0, 0]), seen("x", 2, [2, 0, 0, 0]), seen("x", 3, [3, 0, 0, 0])];
        let sessions: Vec<&str> = link(&proxied, &requests).into_iter().map(|i| requests[i.session.unwrap()].session.as_str()).collect();
        assert_eq!(sessions, ["b", "b", "b"]);
    }

    #[test]
    fn a_week_belongs_to_the_account_its_requests_went_to() {
        let week = |reset: &str, at: i64, tokens: u64| Request { account: format!("codex@{reset}"), ..sent("s", at, [tokens, 0, 0, 0]) };
        let to = |account: &str, at: i64, tokens: u64| Proxied { account: account.into(), ..seen("", at, [tokens, 0, 0, 0]) };
        let requests = [week("1", 1, 1), week("1", 2, 2), week("2", 3, 3), week("2", 4, 4), week("3", 5, 5)];
        let proxied = [to("maha", 1, 1), to("maha", 2, 2), to("maha", 3, 3), to("pro100", 4, 4)];
        assert_eq!(weeks(&proxied, &requests, &link(&proxied, &requests)), BTreeMap::from([("codex@1".to_owned(), "maha".to_owned())]));
    }
}
