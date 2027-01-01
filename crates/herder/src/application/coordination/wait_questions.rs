//! The existing mailbox fold is the only source of question/answer waits.
use super::channel::{Channel, Tag, validate_member, visible};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

const MAX_ROWS: usize = 200;

pub(super) fn project(topic: &str, channel: &Channel, now_ms: i64) -> (Vec<Value>, bool) {
    let mut replies = BTreeMap::<u64, BTreeSet<&str>>::new();
    for letter in &channel.posts {
        if let Some(seq) = letter.reply_to {
            replies.entry(seq).or_default().insert(letter.from.as_str());
        }
    }
    let mut rows = Vec::new();
    let mut complete = true;
    for letter in &channel.posts {
        if letter.tag != Some(Tag::Question) || !visible(letter, now_ms)
            || validate_member(&letter.from).is_err() {
            continue;
        }
        let question: String = letter.text.lines().next().unwrap_or("").trim()
            .chars().filter(|c| !c.is_control()).take(160).collect();
        if question.is_empty() { continue; }
        let senders = replies.get(&letter.seq);
        let targets: BTreeSet<_> = letter.to.iter().filter(|name| validate_member(name).is_ok() && *name != &letter.from).collect();
        // An open question needs one reply; each named addressee must answer
        // separately. An unrelated sender cannot clear a directed wait.
        if targets.is_empty() && senders.is_some_and(|s| s.iter().any(|from| *from != letter.from)) {
            continue;
        }
        let pending: Vec<_> = targets.iter().filter(|name| !senders.is_some_and(|s| {
            s.contains(name.as_str()) || super::channel::address::holder_of(channel, name)
                .is_some_and(|holder| s.contains(holder.as_str()))
        })).collect();
        if !targets.is_empty() && pending.is_empty() { continue; }
        complete &= pending.len() <= 16;
        let to: Vec<_> = pending.into_iter().take(16).collect();
        let at = letter.at.as_deref().filter(|at| chrono::DateTime::parse_from_rfc3339(at).is_ok());
        rows.push(json!({"topic":topic,"seq":letter.seq,"from":letter.from,"to":to,"at":at,"question":question}));
    }
    complete &= newest(&mut rows);
    (rows, complete)
}

pub(super) fn newest(rows: &mut Vec<Value>) -> bool {
    fn time(row: &Value) -> Option<i64> {
        chrono::DateTime::parse_from_rfc3339(row["at"].as_str()?).ok().map(|t| t.timestamp_millis())
    }
    rows.sort_by(|a,b| time(b).cmp(&time(a))
        .then_with(|| a["topic"].as_str().cmp(&b["topic"].as_str()))
        .then_with(|| b["seq"].as_u64().cmp(&a["seq"].as_u64())));
    let complete = rows.len() <= MAX_ROWS;
    rows.truncate(MAX_ROWS);
    complete
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::channel::Post;

    #[test]
    fn projection_keeps_unanswered_addresses_and_marks_address_limit() {
        let mut channel = Channel::default();
        channel.posts.push(Post { seq:1, from:"alice".into(), tag:Some(Tag::Question),
            to:(0..18).map(|i|format!("member-{i:02}")).collect(), text:"Check?".into(), ..Post::default() });
        channel.posts.push(Post { seq:2, from:"member-00".into(), reply_to:Some(1), ..Post::default() });
        let (rows,complete) = project("t", &channel, 0);
        assert!(!complete);
        assert_eq!(rows[0]["to"].as_array().unwrap().len(),16);
        assert_eq!(rows[0]["to"][0],"member-01");
    }

    #[test]
    fn alias_holder_answers_only_its_own_address() {
        use super::super::channel::address::{Address,AddressKind};
        let mut channel = Channel::default();
        channel.addresses.insert("coordinator".into(), Address {
            kind:AddressKind::Role, holder:Some("bob".into()), ..Address::default()
        });
        channel.posts.push(Post { seq:1, from:"alice".into(), tag:Some(Tag::Question),
            to:vec!["coordinator".into(),"charlie".into()], text:"Check?".into(), ..Post::default() });
        channel.posts.push(Post { seq:2, from:"bob".into(), reply_to:Some(1), ..Post::default() });
        let (rows,complete) = project("t", &channel, 0);
        assert!(complete);
        assert_eq!(rows[0]["to"],json!(["charlie"]));
    }

    #[test]
    fn newest_sorts_deterministically_and_reports_row_limit() {
        let mut rows: Vec<_> = (0..201).map(|i|json!({"topic":"t","seq":i,"at":"2026-01-02T00:00:00Z"})).collect();
        assert!(!newest(&mut rows));
        assert_eq!(rows.len(),200);
        assert_eq!(rows[0]["seq"],200);
        assert_eq!(rows.last().unwrap()["seq"],1);
        assert!(newest(&mut rows));
        let mut rows = vec![
            json!({"topic":"t","seq":10,"at":null}),
            json!({"topic":"z","seq":1,"at":"2026-01-02T00:00:00Z"}),
            json!({"topic":"a","seq":2,"at":"2026-01-02T00:00:00Z"}),
            json!({"topic":"a","seq":3,"at":"2026-01-01T00:00:00Z"}),
        ];
        assert!(newest(&mut rows));
        assert_eq!(rows.iter().map(|row|row["seq"].as_u64().unwrap()).collect::<Vec<_>>(),vec![2,1,3,10]);
    }
}
