//! A letter that needs somebody now, to a session that has finished
//! (`channel::attend`), goes to whoever leads the work, in the name of its
//! writer. The finished session sleeps on; it is woken when nobody leads, or
//! when the lead writes back that only it can answer. Only `send` touches the
//! disk.

use std::collections::BTreeMap;

use super::{
    channel::{
        Channel, GoalState, Kind, Outcome, Post, PostDecision, PostInput, Tag, Wake, can_wait, coordinator, decide_post, session_key,
        session::canonical,
    },
    channel_store::ChannelStore,
    limit_relay::quoted,
    mailbox::Context,
};

/// Marks such a letter in the file; `via` is set by herder alone.
pub const VIA: &str = "lead";

const DAY_MS: i64 = 24 * 60 * 60 * 1000;

fn nonce(seq: u64, me: &str) -> String {
    format!("lead-{seq}-{me}")
}

fn batch_nonce(seqs: &[u64], me: &str) -> String {
    let seqs = seqs.iter().map(u64::to_string).collect::<Vec<_>>().join(",");
    format!("lead-batch-{seqs}-{me}")
}

fn batch_covers(nonce: &str, me: &str, seq: u64) -> bool {
    let Some(numbers) = nonce.strip_prefix("lead-batch-").and_then(|value| value.strip_suffix(&format!("-{me}"))) else {
        return false;
    };
    numbers.split(',').any(|number| number.parse::<u64>().ok() == Some(seq))
}

/// Whether a lead got this letter to `me`, either alone or in an old-letter batch.
pub fn handed(channel: &Channel, me: &str, seq: u64) -> bool {
    let nonce = nonce(seq, me);
    channel.posts.iter().any(|post| {
        post.via.as_deref() == Some(VIA)
            && (post.nonce.as_ref() == Some(&nonce) || post.nonce.as_deref().is_some_and(|nonce| batch_covers(nonce, me, seq)))
    })
}

fn old(post: &Post, now_ms: i64) -> bool {
    post.at.as_deref().and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok()).is_some_and(|at| now_ms - at.timestamp_millis() >= DAY_MS)
}

/// Whether the lead asks the finished session after all.
fn asks_back(channel: &Channel, post: &Post) -> bool {
    channel.posts.iter().any(|known| Some(known.seq) == post.reply_to && known.via.as_deref() == Some(VIA))
}

/// Ids of one plain word are too common in a text to mean the item.
fn names(text: &str, id: &str) -> bool {
    let telling = id.len() >= 4 && id.contains(|c: char| c == '-' || c.is_ascii_digit());
    let part = |c: char| !(c.is_alphanumeric() || "-_.".contains(c));
    telling && text.split(part).any(|word| word.trim_matches('.').eq_ignore_ascii_case(id))
}

/// Who answers for `wake`: whoever works on the item that the letter names,
/// the coordinator here, or the one where the session worked last. Never the
/// session itself under another name, nor the writer.
fn lead(channel: &Channel, wake: &Wake, post: &Post, now_ms: i64) -> Option<String> {
    let other = |id: &String| {
        let session = channel.members.get(id).and_then(|member| member.session.as_deref());
        let session = session.filter(|session| !session.is_empty());
        *id != wake.member && *id != post.from && session.is_some_and(|session| canonical(session) != canonical(&wake.session))
    };
    let mut items = channel.tasks.values().filter(|task| task.goal.state == GoalState::Active && names(&post.text, &task.id));
    let worker = items.find_map(|task| task.assignee.clone().filter(|id| other(id)));
    let here = || coordinator(channel, now_ms).filter(|id| other(id));
    let there = || {
        let finished = wake.finished.as_ref()?;
        let writer = |lead: &String| *lead == post.from || *lead == session_key(channel, &post.from);
        finished.lead.clone().filter(|_| !finished.lead_is.as_ref().is_some_and(writer))
    };
    worker.or_else(here).or_else(there)
}

fn text(wake: &Wake, post: &Post) -> String {
    let me = &wake.member;
    let head = format!(
        "{me} has finished its work and sleeps, so this letter comes to you, who lead it now. Answer {} yourself, or do what it \
asks. Only if nobody but {me} can know it, ask {me}: a question to it with replyTo set to this letter wakes it. Letter #{}:\n",
        post.from, post.seq,
    );
    quoted(&head, post)
}

fn old_text(me: &str, posts: &[&Post]) -> String {
    let rows = posts.iter().map(|post| format!("#{} {} {}", post.seq, post.from, post.at.as_deref().unwrap_or("unknown date"))).collect::<Vec<_>>().join("\n");
    format!("{me} has finished its work and sleeps. {} letters to it are older than a day; most were probably settled. Read one with mailbox_read {{cursor: seq-1}} if it concerns you (tag report):\n{rows}", posts.len())
}

/// The lines for the letters of a wake that need somebody now, and whether a
/// lead has them all then.
pub fn hand_over(channel: &Channel, wake: &Wake, ctx: &Context) -> (Vec<String>, bool) {
    let pending: Vec<&Post> = wake.letters.iter().filter(|post| !handed(channel, &wake.member, post.seq) && !can_wait(channel, &wake.member, post)).collect();
    let mut old_groups: BTreeMap<String, Vec<&Post>> = BTreeMap::new();
    let mut fresh_posts = Vec::new();
    let mut all = true;
    for post in pending {
        if !old(post, ctx.now_ms) {
            fresh_posts.push(post);
            continue;
        }
        let Some(to) = lead(channel, wake, post, ctx.now_ms).filter(|_| !asks_back(channel, post)) else {
            all = false;
            continue;
        };
        old_groups.entry(to).or_default().push(post);
    }
    let mut lines = Vec::new();
    for (to, posts) in old_groups {
        let seqs = posts.iter().map(|post| post.seq).collect::<Vec<_>>();
        let batch_nonce = batch_nonce(&seqs, &wake.member);
        let input = PostInput {
            from: &wake.member,
            text: &old_text(&wake.member, &posts),
            kind: Kind::Message,
            tag: Some(Tag::Report),
            to: vec![to],
            reply_to: None,
            paths: vec![],
            ttl_ms: None,
            nonce: Some(&batch_nonce),
            via: Some(VIA),
            verified: false,
        };
        match decide_post(channel, input, ctx.now_ms, &ctx.at, &format!("{}-batch", ctx.new_id)) {
            Ok(PostDecision::Append { line, .. }) => lines.push(line),
            Ok(PostDecision::Duplicate(_)) => {}
            Err(_) => all = false,
        }
    }
    for post in fresh_posts {
        let Some(to) = lead(channel, wake, post, ctx.now_ms).filter(|_| !asks_back(channel, post)) else {
            all = false;
            continue;
        };
        let input = PostInput {
            from: &post.from,
            text: &text(wake, post),
            kind: Kind::Message,
            tag: post.tag,
            to: vec![to],
            reply_to: None,
            paths: vec![],
            ttl_ms: None,
            nonce: Some(&nonce(post.seq, &wake.member)),
            via: Some(VIA),
            verified: false,
        };
        match decide_post(channel, input, ctx.now_ms, &ctx.at, &format!("{}-{}", ctx.new_id, post.seq)) {
            Ok(PostDecision::Append { line, .. }) => lines.push(line),
            Ok(PostDecision::Duplicate(_)) => {}
            Err(_) => all = false,
        }
    }
    (lines, all)
}

/// Writes them; whether nobody needs to be woken any more.
pub fn send(store: &ChannelStore, topic: &str, wake: &Wake, ctx: &Context) -> std::io::Result<bool> {
    let path = store.topic_path(topic).ok_or_else(|| std::io::Error::other("invalid topic"))?;
    store.transact(&path, |channel| {
        let (lines, all) = hand_over(channel, wake, ctx);
        Outcome { result: all, line: (!lines.is_empty()).then(|| lines.join("\n")) }
    })
}

#[cfg(test)]
mod tests {
    use super::super::channel::{Finished, fold};
    use super::*;
    use serde_json::{Value, json};

    const NOW: i64 = 1_798_206_298_705;

    fn topic(lines: &[Value]) -> Channel {
        let member = |name: &str| json!({"type":"join","from":name,"session":format!("session:{name}")});
        let all = ["old", "asker", "boss", "worker"].map(member).into_iter().chain(lines.iter().cloned());
        fold(&all.map(|line| format!("{line}\n")).collect::<String>())
    }

    fn boss_leads() -> Value {
        json!({"type":"address","from":"boss","name":"coordinator","kind":"role","holder":"boss","untilMs":NOW + 1000})
    }

    fn letter(from: &str, tag: &str, text: &str) -> Value {
        json!({"from":from,"text":text,"to":["old"],"tag":tag})
    }

    /// Who gets the letters to `old`, and whether that is all of them.
    fn handed_over(channel: &Channel, lead: Option<&str>) -> (Vec<Post>, bool) {
        let letters = channel.posts.iter().filter(|post| post.to == ["old"]).cloned().collect();
        let finished = Some(Finished { lead: lead.map(Into::into), lead_is: lead.map(|_| "session:far".into()) });
        let wake = Wake { member: "old".into(), session: "session:old".into(), up_to: 9, letters, lapsed: vec![], roles: vec![], waits: None, asks: vec![], finished };
        let ctx = Context {
            now_ms: NOW, at: "T".into(), new_id: "id".into(), new_key: String::new(), via: "t".into(),
            session: None, mark: None, public_base: String::new(), harnesses: Default::default,
        };
        let (lines, all) = hand_over(channel, &wake, &ctx);
        (fold(&lines.join("\n")).posts, all)
    }

    #[test]
    fn the_worker_of_the_named_item_comes_first_then_the_coordinator_then_the_last_project() {
        let item = json!({"type":"task","from":"worker","id":"fix-login","text":"x","state":"active"});
        for (lines, last, to) in [
            (vec![item.clone(), boss_leads(), letter("asker", "question", "is t/fix-login. done?")], None, Some("worker")),
            (vec![item, boss_leads(), letter("asker", "question", "is the login done?")], None, Some("boss")),
            (vec![letter("asker", "important", "x")], Some("coordinator@p"), Some("coordinator@p")),
            (vec![letter("asker", "important", "x")], None, None),
            (vec![boss_leads(), letter("boss", "question", "x")], None, None),
        ] {
            let (posts, all) = handed_over(&topic(&lines), last);
            assert_eq!(posts.first().map(|post| post.to[0].as_str()), to, "{lines:?}");
            assert_eq!(all, to.is_some(), "{lines:?}");
        }
    }

    /// Live 28.12, bezhands letter 615: the coordinator answered a session that
    /// had closed its item, and the copy went to the coordinator itself.
    #[test]
    fn a_lead_does_not_get_its_own_letter() {
        let far = json!({"type":"join","from":"far","session":"session:far"});
        let letters = [far, letter("far", "important", "x")];
        assert_eq!(handed_over(&topic(&letters), Some("coordinator@p")), (vec![], false));
        // The other project knows no session of its coordinator, only the id.
        let far = json!({"type":"join","from":"session:far","session":"s:1"});
        let letters = [far, letter("session:far", "important", "x")];
        assert_eq!(handed_over(&topic(&letters), Some("coordinator@p")), (vec![], false));
    }

    #[test]
    fn the_copy_is_a_letter_of_its_writer_and_is_written_once() {
        let mut lines = vec![boss_leads(), letter("asker", "question", "which port?"), letter("asker", "report", "done")];
        let (posts, all) = handed_over(&topic(&lines), None);
        assert!(all && posts.len() == 1, "a report needs nobody: {posts:?}");
        assert_eq!((posts[0].from.as_str(), posts[0].via.as_deref()), ("asker", Some(VIA)));
        assert!(posts[0].text.contains("which port?") && posts[0].text.contains("nobody but old"));
        lines.push(serde_json::to_value(&posts[0]).unwrap());
        let channel = topic(&lines);
        assert!(handed(&channel, "old", 1) && !handed(&channel, "old", 2) && !handed(&channel, "boss", 1));
        assert_eq!(handed_over(&channel, None), (vec![], true));
    }

    #[test]
    fn what_only_the_finished_session_knows_goes_to_it() {
        let copy = json!({"from":"asker","text":"x","to":["boss"],"tag":"question","via":"lead","nonce":"lead-9-old"});
        let mut back = letter("asker", "question", "only you know");
        back["replyTo"] = json!(1);
        assert_eq!(handed_over(&topic(&[boss_leads(), copy, back]), None), (vec![], false));
    }

    #[test]
    fn send_batches_old_and_sends_today_once_at_the_file_boundary() {
        use std::fs;
        let dir = tempfile::tempdir().unwrap();
        let store = ChannelStore::new(dir.path());
        let old_at = chrono::DateTime::from_timestamp_millis(NOW - DAY_MS - 1).unwrap().to_rfc3339();
        let today_at = chrono::DateTime::from_timestamp_millis(NOW - 1).unwrap().to_rfc3339();
        let lines = vec![
            boss_leads(),
            {
                let mut value = letter("asker", "question", "old question");
                value["at"] = json!(old_at);
                value["seq"] = json!(1);
                value
            },
            {
                let mut value = letter("asker", "report", "today report");
                value["at"] = json!(today_at);
                value["seq"] = json!(2);
                value
            },
        ];
        let path = store.topic_path("test").unwrap();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, lines.iter().map(|line| format!("{line}\n")).collect::<String>()).unwrap();
        let channel = store.read(&path).unwrap();
        let letters = channel.posts.iter().filter(|post| post.to == ["old"]).cloned().collect();
        let wake = Wake { member: "old".into(), session: "session:old".into(), up_to: 9, letters, lapsed: vec![], roles: vec![], waits: None, asks: vec![], finished: Some(Finished { lead: Some("boss".into()), lead_is: Some("session:far".into()) }) };
        let ctx = Context {
            now_ms: NOW, at: "T".into(), new_id: "id".into(), new_key: String::new(), via: "t".into(),
            session: None, mark: None, public_base: String::new(), harnesses: Default::default,
        };
        assert!(send(&store, "test", &wake, &ctx).unwrap());
        let first = fs::read_to_string(&path).unwrap();
        let first_channel = fold(&first);
        let handovers = first_channel.posts.iter().filter(|post| post.via.as_deref() == Some(VIA)).collect::<Vec<_>>();
        assert_eq!(handovers.len(), 2, "old and today must be separate at send() boundary");
        assert!(handovers.iter().any(|post| post.nonce.as_deref().unwrap_or_default().starts_with("lead-batch-1-")));
        assert!(handovers.iter().any(|post| post.nonce.as_deref() == Some("lead-2-old")));
        assert!(send(&store, "test", &wake, &ctx).unwrap(), "nothing remains to wake");
        assert_eq!(fs::read_to_string(&path).unwrap(), first, "second send must not append either letter");
    }

    #[test]
    fn only_a_telling_id_names_an_item() {
        for (text, id, named) in [
            ("see items/fix-login, please", "fix-login", true),
            ("(FIX-Login)", "fix-login", true),
            ("fix-login-2 is done", "fix-login", false),
            ("fix the mail", "mail", false),
            ("x a-1", "a-1", false),
        ] {
            assert_eq!(names(text, id), named, "{text}");
        }
    }
}
