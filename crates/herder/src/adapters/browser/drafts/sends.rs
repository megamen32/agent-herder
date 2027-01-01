//! The sends of one account to its chats, kept across restarts: one small file per (chat, input) in the account's draft
//! directory, written before the click and again once the chat gave its receipt. A lost answer is looked up here, and the
//! same input is never clicked twice.
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(in super::super) enum SendState {
    /// The click may have happened; nobody knows yet.
    Sending,
    Accepted,
    /// Proven: nothing reached the chat.
    NotSubmitted,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(in super::super) struct SendRecord {
    pub(in super::super) session: String,
    pub(in super::super) input: String,
    /// The hash of the text and the files, never the text.
    pub(in super::super) payload: String,
    pub(in super::super) state: SendState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(in super::super) message: Option<String>,
    /// Kept from before the click until the send is settled: what one read of the chat needs to settle it without a receipt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(in super::super) mark: Option<Mark>,
}

/// What the journal keeps between the page's list of the chat's prompts and the click. A runner that dies after its click
/// leaves it behind, and one read of the chat settles the send. The text is a hash, never the text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(in super::super) struct Mark {
    /// The ids of the prompts the chat showed before the click; none when the chat had no prompt yet.
    pub(in super::super) before: Vec<String>,
    /// The hashes of the text sent, as the page may show it back: as it is, and as the site's editor rewrote its markup.
    pub(in super::super) text: String,
    /// Empty when the text has no soft form, and in the rows written before it was kept.
    #[serde(default)]
    pub(in super::super) soft: String,
}

impl Mark {
    pub(in super::super) fn new(before: &[String], text: &str) -> Self {
        use crate::adapters::chatgpt::network_events::{normalize, soft_form};
        let soft = soft_form(text);
        Self {
            before: before.to_vec(),
            text: text_hash(&normalize(text)),
            soft: (!soft.is_empty()).then(|| text_hash(&soft)).unwrap_or_default(),
        }
    }

    /// Pure: the page shows `text` as the one sent, by the rule of the live receipt (`same_text`).
    fn shows(&self, text: &str) -> bool {
        use crate::adapters::chatgpt::network_events::{normalize, soft_form};
        text_hash(&normalize(text)) == self.text || (!self.soft.is_empty() && text_hash(&soft_form(text)) == self.soft)
    }
}

/// Pure: the hash of one text.
fn text_hash(text: &str) -> String {
    payload_hash(text, &[])
}

/// What one read of the chat says about a marked send.
#[derive(Debug, PartialEq, Eq)]
pub(in super::super) enum Landed {
    /// The chat shows the text as a prompt after the ones the mark names.
    There(String),
    /// The chat shows no prompt after them and is not writing: the send did not land.
    Absent,
    /// Nothing sure: another prompt came, the chat is writing, or none of the marked prompts is in the rows.
    Unknown,
}

/// Pure: whether a marked send is in the rows of one read of its chat, oldest first. `busy`: the chat is writing now.
/// In a chat that had no prompt when the send was marked, every prompt of the rows came after the click.
pub(in super::super) fn landed(mark: &Mark, rows: &serde_json::Value, busy: bool) -> Landed {
    let known = |id: &str| mark.before.iter().any(|before| before == id);
    let Some(rows) = rows.as_array() else { return Landed::Unknown };
    // The last of the marked prompts: what follows it came after the click.
    let after = match rows.iter().rposition(|row| row["id"].as_str().is_some_and(known)) {
        Some(at) => at + 1,
        None if mark.before.is_empty() => 0,
        None => return Landed::Unknown,
    };
    let fresh: Vec<(&str, &str)> = rows[after..]
        .iter()
        .filter(|row| row["role"] == "user")
        .filter_map(|row| Some((row["id"].as_str().filter(|id| !known(id))?, row["text"].as_str()?)))
        .collect();
    match fresh.iter().find(|(_, text)| mark.shows(text)) {
        Some((id, _)) => Landed::There((*id).to_owned()),
        None if fresh.is_empty() && !busy => Landed::Absent,
        None => Landed::Unknown,
    }
}

/// What a send of an input does, given what the journal holds for it.
#[derive(Debug, PartialEq, Eq)]
pub(in super::super) enum Resend {
    /// Nothing of it reached the chat: send.
    Fresh,
    /// It is in the chat already: answer its receipt, send nothing.
    Repeat(String),
    /// The input was used for another text: refuse, send nothing.
    Conflict,
    /// An earlier click of it has no known outcome: say so, send nothing.
    Unknown,
}

/// Pure: whether a send of `payload` under an input may click.
pub(in super::super) fn before_send(prior: Option<&SendRecord>, payload: &str) -> Resend {
    match prior {
        None => Resend::Fresh,
        Some(record) if record.state == SendState::NotSubmitted => Resend::Fresh,
        Some(record) if record.payload != payload => Resend::Conflict,
        Some(SendRecord { state: SendState::Accepted, message: Some(message), .. }) => Resend::Repeat(message.clone()),
        Some(_) => Resend::Unknown,
    }
}

/// Pure: the admission of an input, as `getMessageAdmission` answers it.
pub(in super::super) fn admission(harness: &str, session: &str, input: &str, record: Option<&SendRecord>) -> serde_json::Value {
    use serde_json::json;
    match record {
        None | Some(SendRecord { state: SendState::NotSubmitted, .. }) => json!({"state":"not_found"}),
        Some(SendRecord { state: SendState::Accepted, message: Some(message), .. }) => json!({"state":"admitted",
            "receipt":{"ok":true,"admitted":true,"admission":"accepted","inputId":input,"sessionId":session,
                "harness":harness,"nativeInputMessageId":message}}),
        Some(_) => json!({"state":"unknown","pending":true}),
    }
}

/// Pure: the hash of what a send carries.
pub(in super::super) fn payload_hash(text: &str, files: &[(&str, &str, &str)]) -> String {
    let mut hash = Sha256::new();
    let mut field = |part: &str| {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part.as_bytes());
    };
    field(text);
    for (name, mime, data) in files {
        field(name);
        field(mime);
        field(data);
    }
    hex(&hash.finalize())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn send_file(session: &str, input: &str) -> String {
    let mut hash = Sha256::new();
    for part in [session, input] {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part.as_bytes());
    }
    format!("{}.json", hex(&hash.finalize()))
}

impl DraftStore {
    fn sends(&self, create: bool) -> io::Result<(PathBuf, File, File)> {
        let (_, account, guard) = self.directory(create)?;
        let path = account.join("sends");
        let dir = owned_directory(&path, create, 0o077)?;
        Ok((path, dir, guard))
    }

    /// The journal row of one input; none when it was never sent from here.
    pub(in super::super) fn sent(&self, session: &str, input: &str) -> io::Result<Option<SendRecord>> {
        let (path, _, guard) = match self.sends(false) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            result => result?,
        };
        guard.lock_shared()?;
        let bytes = match read_owned(&path.join(send_file(session, input))) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            result => result?,
        };
        let record: SendRecord = serde_json::from_slice(&bytes).map_err(|_| invalid_record())?;
        if record.session != session || record.input != input {
            return Err(invalid_record());
        }
        Ok(Some(record))
    }

    pub(in super::super) fn note_send(&self, record: &SendRecord) -> io::Result<()> {
        let (path, dir, guard) = self.sends(true)?;
        guard.lock()?;
        let bytes = serde_json::to_vec(record).map_err(io::Error::other)?;
        write_atomic(&path, &dir, &path.join(send_file(&record.session, &record.input)), &bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(state: SendState, payload: &str, message: Option<&str>) -> SendRecord {
        SendRecord { session: "c".into(), input: "i".into(), payload: payload.into(), state, message: message.map(Into::into), mark: None }
    }

    #[test]
    fn a_marked_send_is_settled_by_the_rows_of_its_chat() {
        use Landed::*;
        let read = |rows: &[(&str, &str, &str)], busy| {
            let rows: Vec<_> = rows.iter().map(|(id, role, text)| serde_json::json!({"id":id,"role":role,"text":text})).collect();
            landed(&Mark::new(&["prior".to_owned()], "hello"), &serde_json::json!(rows), busy)
        };
        // The prompt landed, whatever the page made of the whitespace.
        let folded = serde_json::json!([{"id":"prior","role":"user","text":"PRIOR"}, {"id":"native-1","role":"user","text":"hello\nthere"}]);
        assert_eq!(landed(&Mark::new(&["prior".to_owned()], " hello  there "), &folded, false), There("native-1".into()));
        // Nothing landed, nothing else came, the chat is not writing: proven lost.
        assert_eq!(read(&[("prior", "user", "PRIOR"), ("answer-0", "assistant", "an answer")], false), Absent);
        // An older prompt with the same text is not the send.
        assert_eq!(read(&[("older", "user", "hello"), ("prior", "user", "PRIOR")], false), Absent);
        // The chat is writing, another prompt came, or the rows show none of the marked prompts: nothing is sure.
        assert_eq!(read(&[("prior", "user", "PRIOR")], true), Unknown);
        assert_eq!(read(&[("prior", "user", "PRIOR"), ("other", "user", "typed by a person")], false), Unknown);
        assert_eq!(read(&[("older", "user", "hello")], false), Unknown);
    }

    /// A chat that had no prompt when its send was marked: whatever the read shows came after the click, and a read
    /// that shows nothing, with nothing writing, proves the send lost.
    #[test]
    fn a_chat_without_prompts_is_a_mark_too() {
        use Landed::*;
        let blank = Mark::new(&[], "hello");
        let rows = |rows: &[(&str, &str)]| serde_json::json!(rows.iter().map(|(id, text)| serde_json::json!({"id":id,"role":"user","text":text})).collect::<Vec<_>>());
        assert_eq!(landed(&blank, &rows(&[("native-1", "hello")]), false), There("native-1".into()));
        assert_eq!(landed(&blank, &rows(&[]), false), Absent);
        assert_eq!(landed(&blank, &rows(&[]), true), Unknown, "the chat is writing: the prompt may be on its way");
        assert_eq!(landed(&blank, &rows(&[("other", "typed by a person")]), false), Unknown);
    }

    /// The site's editor escapes the markup of what we typed and writes a link's address twice: the live receipt takes
    /// that as our text, and so does the read that settles a crashed send.
    #[test]
    fn a_prompt_the_editor_rewrote_settles_the_send() {
        let mark = Mark::new(&["prior".to_owned()], "код `x = 1` и *звёздочки* и https://example.com/a?b=1");
        let rows = |text: &str| {
            serde_json::json!([{"id":"prior","role":"user","text":"PRIOR"}, {"id":"native-1","role":"user","text":text}])
        };
        let theirs = "код \\`x = 1\\` и \\*звёздочки\\* и [https://example.com/a?b=1](https://example.com/a?b=1)";
        assert_eq!(landed(&mark, &rows(theirs), false), Landed::There("native-1".into()));
        assert_eq!(landed(&mark, &rows(&theirs.replace("x = 1", "y = 2")), false), Landed::Unknown, "other words are another prompt");
    }

    /// What settles a crashed send is the rule of the live receipt (`same_text`), over hashes: every pair of its table,
    /// both ways. A row written before the soft form was kept matches the text as it is, and nothing else.
    #[test]
    fn the_marked_text_is_matched_by_the_rule_of_the_live_receipt() {
        use crate::adapters::chatgpt::network_events::{SAME_TEXT_CASES, normalize};
        for (a, b, same) in SAME_TEXT_CASES {
            for (ours, theirs) in [(a, b), (b, a)] {
                assert_eq!(Mark::new(&["prior".to_owned()], ours).shows(theirs), same, "{ours:?} / {theirs:?}");
            }
        }
        let kept: Mark = serde_json::from_value(serde_json::json!({"before":["prior"],"text":text_hash(&normalize("a *b*"))})).unwrap();
        assert!(kept.shows(" a  *b* ") && !kept.shows("a \\*b\\*"), "a row without the soft form keeps the text as it is");
    }

    #[test]
    fn a_mark_keeps_a_hash_and_never_the_text() {
        let home = tempfile::tempdir().unwrap();
        let store = DraftStore::new(home.path(), "chatgpt", &"a".repeat(64), "e", "n", "i", "c");
        let marked = SendRecord { mark: Some(Mark::new(&["prior".to_owned()], "a secret text")), ..record(SendState::Sending, "p", None) };
        store.note_send(&marked).unwrap();
        let (path, _, _) = store.sends(false).unwrap();
        let kept = std::fs::read_to_string(path.join(send_file("c", "i"))).unwrap();
        assert!(!kept.contains("secret"), "{kept}");
        assert_eq!(store.sent("c", "i").unwrap(), Some(marked));
    }

    #[test]
    fn only_a_send_that_never_reached_the_chat_clicks() {
        use SendState::*;
        for (prior, payload, expected) in [
            (None, "p", Resend::Fresh),
            (Some(record(NotSubmitted, "q", None)), "p", Resend::Fresh),
            (Some(record(Accepted, "p", Some("m"))), "p", Resend::Repeat("m".into())),
            (Some(record(Accepted, "q", Some("m"))), "p", Resend::Conflict),
            (Some(record(Sending, "p", None)), "p", Resend::Unknown),
            (Some(record(Sending, "q", None)), "p", Resend::Conflict),
        ] {
            assert_eq!(before_send(prior.as_ref(), payload), expected, "{prior:?}");
        }
    }

    #[test]
    fn the_admission_says_admitted_only_with_a_receipt() {
        use SendState::*;
        for (prior, state) in [
            (None, "not_found"),
            (Some(record(NotSubmitted, "p", None)), "not_found"),
            (Some(record(Sending, "p", None)), "unknown"),
            (Some(record(Accepted, "p", Some("m"))), "admitted"),
        ] {
            assert_eq!(admission("chatgpt", "c", "i", prior.as_ref())["state"], state, "{prior:?}");
        }
        let admitted = admission("chatgpt", "c", "i", Some(&record(Accepted, "p", Some("m"))));
        assert_eq!(admitted["receipt"]["nativeInputMessageId"], "m");
    }

    #[test]
    fn the_journal_keeps_a_row_per_chat_and_input_across_stores() {
        let home = tempfile::tempdir().unwrap();
        let store = || DraftStore::new(home.path(), "chatgpt", &"a".repeat(64), "e", "n", "i", "c");
        assert_eq!(store().sent("c", "i").unwrap(), None);
        store().note_send(&record(SendState::Sending, "p", None)).unwrap();
        store().note_send(&record(SendState::Accepted, "p", Some("m"))).unwrap();
        assert_eq!(store().sent("c", "i").unwrap(), Some(record(SendState::Accepted, "p", Some("m"))));
        assert_eq!(store().sent("c", "other").unwrap(), None);
        assert!(store().list().unwrap().is_empty(), "the journal is no draft");
    }
}
