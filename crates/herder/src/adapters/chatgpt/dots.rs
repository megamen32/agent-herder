//! ChatGPT "Dots": a messaging room, not a `/c/<id>` conversation. The page is
//! `/dots/<prefix>~<id>` (title "Dot"); the prefix is a UUID on some accounts and 64 hex digits on
//! others. Its transcript comes from `GET /backend-api/messaging/rooms/<messaging_room_id>/messages`
//! (the room id is the `messaging_room_id` of `GET /backend-api/tbo/<prefix>~<id>`; the account's Dots
//! are listed by `GET /backend-api/tbo`). Both sides of a room are `role:"user"`: the author is told
//! apart by `account_user_id` (the person's is the Dot's `owner_account_user_id`).
//!
//! In herder a Dot is the session `dot_<prefix>_<id>`: a `~` is not a valid route, `_` never occurs in
//! either part. Every function here is pure: it decides over JSON the page already loaded.
use super::{BrowserAttachment, BrowserFile, NormalizedMessage, Role};
use serde_json::{Value, json};

const SESSION: &str = "dot_";
#[path = "dots/history.rs"]
pub mod history;

fn lower_hex(s: &str, n: usize) -> bool {
    s.len() == n && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn uuid(s: &str) -> bool {
    s.len() == 36
        && s.split('-').map(str::len).eq([8, 4, 4, 4, 12])
        && s.bytes().all(|b| b == b'-' || b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// `<prefix>~<id>` as the two parts, when it names a Dot (prefix: UUID or 64 hex; id: 32 hex).
fn tbo_parts(tbo: &str) -> Option<(&str, &str)> {
    let (prefix, id) = tbo.split_once('~')?;
    ((uuid(prefix) || lower_hex(prefix, 64)) && lower_hex(id, 32)).then_some((prefix, id))
}

/// The `<prefix>~<id>` of a Dot page path, `None` for anything else (including a classic `/c/<id>`).
pub fn parse_path(path: &str) -> Option<&str> {
    let rest = path.strip_prefix("/dots/")?;
    tbo_parts(rest).map(|_| rest)
}

/// The herder session id of a Dot (`<prefix>~<id>` → `dot_<prefix>_<id>`).
pub fn session_id(tbo: &str) -> Option<String> {
    tbo_parts(tbo).map(|(prefix, id)| format!("{SESSION}{prefix}_{id}"))
}

/// The `<prefix>~<id>` a Dot session names, `None` for every other session id.
pub fn tbo_id(session: &str) -> Option<String> {
    let (prefix, id) = session.strip_prefix(SESSION)?.split_once('_')?;
    let tbo = format!("{prefix}~{id}");
    tbo_parts(&tbo).is_some().then_some(tbo)
}

pub fn is_session(id: &str) -> bool {
    tbo_id(id).is_some()
}

/// The page path of a ChatGPT session: `/dots/<prefix>~<id>` for a Dot, `/c/<id>` for a chat.
pub fn path(remote: &str) -> String {
    match tbo_id(remote) {
        Some(tbo) => format!("/dots/{tbo}"),
        None => format!("/c/{remote}"),
    }
}

/// The session a ChatGPT page path shows (the inverse of [`path`]); `None` for home and other pages.
pub fn remote_of_path(path: &str) -> Option<String> {
    if let Some(tbo) = parse_path(path) {
        return session_id(tbo);
    }
    let id = path.strip_prefix("/c/")?;
    let valid = !id.is_empty() && id.len() <= 128 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    (valid && !is_session(id)).then(|| id.to_owned())
}

/// The Dot sessions of `GET /backend-api/tbo` (the primary one first). Unknown shapes list nothing.
pub fn sessions(list: &Value) -> Vec<String> {
    let Some(items) = list["items"].as_array() else { return Vec::new() };
    let mut rows: Vec<_> = items
        .iter()
        .filter(|item| item["status"].as_str().is_none_or(|s| s == "active"))
        .filter_map(|item| Some((item["is_primary"] != true, session_id(item["id"].as_str()?)?)))
        .collect();
    rows.sort_by_key(|(secondary, _)| *secondary);
    let mut seen = std::collections::HashSet::new();
    rows.into_iter().map(|(_, id)| id).filter(|id| seen.insert(id.clone())).collect()
}

/// The person's `account_user_id` in the room of a `tbo` document.
pub fn owner(tbo: &Value) -> Option<&str> {
    tbo["owner_account_user_id"].as_str().filter(|id| !id.is_empty())
}

/// The room id of the `tbo` document of a Dot.
pub fn room_id(tbo: &Value) -> Option<&str> {
    tbo["messaging_room_id"].as_str().filter(|id| id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Room messages (oldest first, as the endpoint answers) as transcript rows. `own` is the
/// `account_user_id` of the person: their rows are `user`, the Dot's rows are `assistant`. Deleted
/// rows and rows without readable text or file metadata or id are skipped; unknown shapes never fail the read.
pub fn messages(page: &Value, own: &str) -> Vec<NormalizedMessage> {
    let Some(items) = page["items"].as_array() else { return Vec::new() };
    let mut seen = std::collections::HashSet::new();
    items.iter().filter_map(|item| message_row(item, own))
        .filter(|row| seen.insert(row.id.clone())).collect()
}

/// Metadata-only display IDs cannot pass the native download ID validation.
/// Each ordinal is scoped to its message, with no provider ID or URL exposed.
fn attachment_metadata(content: &Value) -> Vec<BrowserFile> {
    content["attachments"].as_array().into_iter().flatten().enumerate().filter_map(|(index, entry)| {
        let file = &entry["file"];
        let mut metadata = BrowserAttachment {
            name: file["name"].as_str()?.to_owned(),
            mime_type: file["mime_type"].as_str().unwrap_or("application/octet-stream").to_owned(),
            data_base64: String::new(),
        };
        // An absent or invalid MIME is unknown; it must not hide a valid name.
        if metadata.validate().is_err() {
            metadata.mime_type = "application/octet-stream".into();
            metadata.validate().ok()?;
        }
        Some(BrowserFile {id: format!("dot-display:{index}"), name: metadata.name,
            mime_type: metadata.mime_type, image: false})
    }).collect()
}

fn message_row(item: &Value, own: &str) -> Option<NormalizedMessage> {
    if !item["deleted_at"].is_null() { return None; }
    let id = item["id"].as_str().filter(|id| !id.is_empty())?;
    let attachments = attachment_metadata(&item["content"]);
    let text = match item["content"]["text"].as_str() {
        Some(text) => text,
        None if !attachments.is_empty() => "",
        None => return None,
    };
    let role = if item["account_user_id"].as_str() == Some(own) { Role::User } else { Role::Assistant };
    Some(NormalizedMessage {
        id: id.to_owned(),
        role,
        text: text.to_owned(),
        attachments,
        create_time: item["created_at"].as_str().and_then(seconds),
        model: None,
        phase: None,
        completion_status: None,
        end_turn: None, tools: None,
    })
}

/// First-page decision in the bounded history reader; no network effects.
pub enum FirstHistory {
    Page(history::RoomHistory),
    Legacy(Vec<NormalizedMessage>),
}

pub fn first_history(requested: &str, doc: &Value, page: &Value, limit: usize) -> Result<FirstHistory, history::HistoryError> {
    use history::HistoryError::{ForeignRoom, MalformedPage};
    // The exact requested tbo URI and pinned account permit the former first
    // page projection when the document omits id, but never when it contradicts it.
    tbo_parts(requested).ok_or(ForeignRoom)?;
    let room=room_id(doc).filter(|room|lower_hex(room,32)).ok_or(ForeignRoom)?;
    let own=owner(doc).filter(|id|id.len()<=512 && !id.chars().any(char::is_control)).ok_or(ForeignRoom)?;
    if doc.get("id").is_some_and(|id|id.as_str()!=Some(requested)) { return Err(ForeignRoom); }
    for (key,expected) in [("room_id",room),("messaging_room_id",room),("tbo_id",requested),("owner_account_user_id",own)] {
        if page.get(key).is_some_and(|value|value.as_str()!=Some(expected)) { return Err(ForeignRoom); }
    }
    if limit==0 { return Err(MalformedPage); }
    if let Some(binding)=history::RoomBinding::from_tbo(requested,doc) {
        match history::RoomHistory::start_before(binding,page,limit) {
            Ok(history)=>return Ok(FirstHistory::Page(history)),
            Err(history::HistoryError::MalformedPage | history::HistoryError::ConflictingOverlap)=>{},
            Err(error)=>return Err(error),
        }
    }
    // A strict first-page failure disables pagination rather than erasing
    // readable legacy rows. Do not fetch a second first page or sort/merge
    // ambiguous observations. The legacy projection deduplicates in wire order.
    let rows=messages(page,own);
    let skip=rows.len().saturating_sub(limit);
    Ok(FirstHistory::Legacy(rows.into_iter().skip(skip).collect()))
}

#[cfg(test)]
#[path = "dots/first_history_tests.rs"]
mod first_history_tests;

/// What the Dot composer (`{editors, text}` as the page reports it) needs before a send.
#[derive(Debug, PartialEq, Eq)]
pub enum ComposerPlan {
    Ready,
    /// Somebody's draft is in it: save it, send, put it back (never a refusal).
    SaveDraft(String),
    /// No single editor to type into.
    Unavailable,
}

pub fn composer_plan(state: &Value) -> ComposerPlan {
    if state["editors"] != 1 {
        return ComposerPlan::Unavailable;
    }
    let draft = state["text"].as_str().unwrap_or_default();
    if draft.chars().all(|c| c.is_whitespace() || c == '\u{200b}') {
        ComposerPlan::Ready
    } else {
        ComposerPlan::SaveDraft(draft.trim_end_matches('\n').to_owned())
    }
}

/// What to do next about a saved draft that goes back into the composer.
#[derive(Debug, PartialEq, Eq)]
pub enum DraftStep {
    Type,
    /// Typed already, and the page has had no time to show it.
    Look,
    Done(bool),
}

/// `typed`: how often the draft was typed, `looks`: how often the composer was seen empty since. Typing can succeed and be lost
/// (the page had no focus at that moment), so only a composer that holds text ends it well. Text nobody typed here is a person's.
pub fn draft_step(plan: &ComposerPlan, typed: u8, looks: u8) -> DraftStep {
    match plan {
        ComposerPlan::SaveDraft(_) => DraftStep::Done(typed > 0),
        ComposerPlan::Unavailable => DraftStep::Done(false),
        ComposerPlan::Ready if typed == 0 => DraftStep::Type,
        ComposerPlan::Ready if looks < 2 => DraftStep::Look,
        ComposerPlan::Ready if typed < 3 => DraftStep::Type,
        ComposerPlan::Ready => DraftStep::Done(false),
    }
}

/// The room answer has more messages than the page of it that was read.
pub fn more_before(page: &Value) -> bool {
    !page["prev_cursor"].is_null() || !page["next_cursor"].is_null()
}

/// The session list with the account's Dots first, no id twice, at most `limit` rows.
pub fn with_dots(dots: Vec<String>, chats: Vec<String>, limit: usize) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    dots.into_iter().chain(chats).filter(|id| seen.insert(id.clone())).take(limit).collect()
}

/// The listing answer: the chats that could not be listed (a cooldown, a cache miss) do not hide
/// the Dots that could (fail open); with no Dot the chat error stands.
pub fn listing<E>(dots: Vec<String>, chats: Result<Vec<String>, E>, limit: usize) -> Result<Vec<String>, E> {
    match chats {
        Ok(chats) => Ok(with_dots(dots, chats, limit)),
        Err(_) if !dots.is_empty() => Ok(with_dots(dots, Vec::new(), limit)),
        Err(error) => Err(error),
    }
}

fn squash(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Pure: what is left to see of `text` once a room has drawn it as markdown: no marks, no list numbers, no language of a
/// code block, no address behind a named link, no white space. Every word and every other sign stays.
fn seen(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.starts_with("```"))
        // The number of a list item, also inside a quote ("> 1. ").
        .map(|line| {
            let item = line.trim_start_matches(|c: char| c.is_whitespace() || ">-*+".contains(c));
            let rest = item.trim_start_matches(|c: char| c.is_ascii_digit());
            let end = rest.strip_prefix(". ").or_else(|| rest.strip_prefix(") "));
            end.filter(|_| rest.len() < item.len()).unwrap_or(line)
        })
        .map(|line| {
            let mut parts = line.split("](");
            let first = parts.next().unwrap_or_default().to_owned();
            parts.fold(first, |shown, part| shown + part.split_once(')').map_or(part, |(_, after)| after))
        })
        .flat_map(|line| line.chars().collect::<Vec<_>>())
        .filter(|c| !c.is_whitespace() && !"*_`#>-+~|[]()\\•".contains(*c))
        .collect()
}

/// The id of the message a send put into the room: the first own row of `rows` (`[{id, own, text}]`,
/// as the page renders them, oldest first) that was not there `before` and says `text` (whitespace and
/// markdown aside, the exact words first). `None` while it has not shown up, and while it still carries the page's client UUID: the
/// room renames the row to its own message id once stored, and only that id is found by later reads.
pub fn receipt(before: &Value, rows: &Value, text: &str) -> Option<String> {
    let known: std::collections::HashSet<&str> =
        before.as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    let wanted = squash(text);
    let new: Vec<_> = rows
        .as_array()?
        .iter()
        .filter(|row| row["own"] == true)
        .filter_map(|row| Some((row["id"].as_str()?, row["text"].as_str()?)))
        .filter(|(id, _)| !id.is_empty() && !uuid(id) && !known.contains(id))
        .collect();
    new.iter()
        .find(|(_, said)| squash(said) == wanted)
        .or_else(|| new.iter().find(|(_, said)| !seen(said).is_empty() && seen(said) == seen(text)))
        .map(|(id, _)| (*id).to_owned())
}

/// Evidence from the exact stored room row, never from the optimistic composer or the rendered caption.
pub(crate) fn persisted_attachment_count(room: &Value, tbo: &str, id: &str) -> Option<usize> {
    let doc = &room["tbo"];
    let owner = owner(doc)?;
    let native_room = room_id(doc)?;
    if doc["id"] != tbo || !id.starts_with(&format!("{native_room}~")) { return None; }
    let mut matching = room["page"]["items"].as_array()?.iter().filter(|row| row["id"] == id);
    let row = matching.next()?;
    if matching.next().is_some() || row["account_user_id"] != owner || !row["deleted_at"].is_null() { return None; }
    let files = row["content"]["attachments"].as_array()?;
    files.iter().all(Value::is_object).then_some(files.len())
}

#[test]
fn exact_dot_attachment_receipt_uses_persisted_owner_and_count() {
    let tbo = "synthetic";
    let room = "0a1b2c3d4e5f60718293a4b5c6d7e8f9";
    let id = format!("{room}~m123");
    let baseline = json!({"tbo":{"id":tbo,"messaging_room_id":room,"owner_account_user_id":"owner"},"page":{"items":[{"id":id,"account_user_id":"owner","deleted_at":null,"content":{"attachments":[{}]}}]}});
    for (key, value, expected) in [("attachments",json!([]),Some(0)),("attachments",json!([{},{}]),Some(2)),("attachments",json!([null]),None),("attachments",Value::Null,None)] {
        let mut read = baseline.clone(); read["page"]["items"][0]["content"][key] = value;
        assert_eq!(persisted_attachment_count(&read,tbo,&id), expected);
    }
    assert_eq!(persisted_attachment_count(&baseline,tbo,&id),Some(1));
    assert_eq!(persisted_attachment_count(&baseline,"other",&id),None);
    for (key,value) in [("account_user_id",json!("other")),("deleted_at",json!("removed")),("id",json!("other"))] {
        let mut read = baseline.clone(); read["page"]["items"][0][key]=value;
        assert_eq!(persisted_attachment_count(&read,tbo,&id),None);
    }
    assert!(attachment_warning(1,1).is_none());
    assert_eq!(attachment_warning(2,1).unwrap()["observed"],1);
}

pub(crate) fn attachment_warning(expected: usize, observed: usize) -> Option<Value> {
    (observed != expected).then(|| json!({"code":"chatgpt_dot_attachment_count_mismatch","expected":expected,"observed":observed,
        "message":format!("Сообщение доставлено; в нём видно {observed} из {expected} вложений.")}))
}

/// The rows the Dot page renders (`[{id, own, text}]`, oldest first) as transcript rows: the read that
/// needs no request. Rows the page has not rendered (off screen, no text yet) are left out.
pub fn rendered(rows: &Value) -> Vec<NormalizedMessage> {
    rows.as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| {
            let (id, text) = (row["id"].as_str().filter(|s| !s.is_empty())?, row["text"].as_str().filter(|s| !s.trim().is_empty())?);
            Some(NormalizedMessage {
                id: id.to_owned(),
                role: if row["own"] == true { Role::User } else { Role::Assistant },
                text: text.to_owned(),
                attachments: Vec::new(),
                create_time: None,
                model: None,
                phase: None,
                completion_status: None,
                end_turn: None, tools: None,
            })
        })
        .collect()
}

/// `2026-12-19T14:32:11.123456Z` as Unix seconds (None when it does not parse).
fn seconds(stamp: &str) -> Option<f64> {
    let date = chrono::DateTime::parse_from_rfc3339(stamp).ok()?;
    Some(date.timestamp_millis() as f64 / 1000.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const UUID: &str = "11111111-2222-4333-8444-555555555555";
    const TAIL: &str = "0123456789abcdef0123456789abcdef";

    const HEX64: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    #[test]
    fn table_only_a_dots_path_names_a_dot() {
        let ok = format!("/dots/{UUID}~{TAIL}");
        // The prefix is 64 hex digits on some accounts (pro100, 20.12), a UUID on others (maha).
        let hex = format!("/dots/{HEX64}~{TAIL}");
        for (path, expected) in [
            (ok.clone(), Some(format!("{UUID}~{TAIL}"))),
            (hex.clone(), Some(format!("{HEX64}~{TAIL}"))),
            ("/dots/home".to_owned(), None),
            (format!("/dots/{UUID}"), None),
            (format!("/dots/{UUID}~short"), None),
            (format!("/dots/{UUID}~{}", TAIL.to_uppercase()), None),
            (format!("/dots/{}~{TAIL}", &HEX64[1..]), None),
            (format!("/c/{UUID}"), None),
            (format!("/dots/{UUID}~{TAIL}/extra"), None),
            ("/".to_owned(), None),
        ] {
            assert_eq!(parse_path(&path).map(str::to_owned), expected, "{path}");
        }
    }

    #[test]
    fn table_a_dot_is_a_session_that_maps_to_its_page_and_back() {
        for tbo in [format!("{UUID}~{TAIL}"), format!("{HEX64}~{TAIL}")] {
            let session = session_id(&tbo).unwrap();
            assert!(session.starts_with("dot_") && !session.contains('~'), "{session}");
            assert!(session.len() <= 128 && session.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'));
            assert_eq!(tbo_id(&session).as_deref(), Some(tbo.as_str()));
            assert!(is_session(&session));
            assert_eq!(path(&session), format!("/dots/{tbo}"));
            assert_eq!(remote_of_path(&path(&session)).as_deref(), Some(session.as_str()));
        }
        assert_eq!(session_id("nope~nope"), None);
        for other in [UUID, "dot_x_y", "dot_", &format!("dot_{UUID}")] {
            assert!(!is_session(other), "{other}");
        }
    }

    #[test]
    fn table_classic_chats_keep_their_c_path() {
        assert_eq!(path(UUID), format!("/c/{UUID}"));
        for (page, expected) in [
            (format!("/c/{UUID}"), Some(UUID.to_owned())),
            ("/".to_owned(), None),
            ("/dots/home".to_owned(), None),
            ("/c/".to_owned(), None),
            ("/c/a~b".to_owned(), None),
            ("/space".to_owned(), None),
        ] {
            assert_eq!(remote_of_path(&page), expected, "{page}");
        }
    }

    #[test]
    fn table_the_tbo_list_names_the_dots_primary_first() {
        let list = json!({"cursor": null, "items": [
            {"id": format!("{UUID}~{TAIL}"), "is_primary": false, "status": "active"},
            {"id": format!("{HEX64}~{TAIL}"), "is_primary": true, "status": "active"},
            {"id": format!("{HEX64}~{TAIL}"), "is_primary": true},
            {"id": "broken", "is_primary": true},
            {"id": format!("{UUID}~{}", "f".repeat(32)), "status": "deleted"},
        ]});
        assert_eq!(sessions(&list), vec![session_id(&format!("{HEX64}~{TAIL}")).unwrap(), session_id(&format!("{UUID}~{TAIL}")).unwrap()]);
        for bad in [json!({}), json!({"items": 3}), json!(null)] {
            assert!(sessions(&bad).is_empty(), "{bad}");
        }
    }

    #[test]
    fn the_owner_comes_from_the_tbo_document() {
        assert_eq!(owner(&json!({"owner_account_user_id": "user-abc"})), Some("user-abc"));
        assert_eq!(owner(&json!({"owner_account_user_id": ""})), None);
        assert_eq!(owner(&json!({})), None);
    }

    #[test]
    fn table_a_draft_in_the_composer_is_saved_not_refused() {
        use ComposerPlan::*;
        for (state, expected) in [
            (json!({"editors": 1, "text": ""}), Ready),
            (json!({"editors": 1, "text": "\n\u{200b} "}), Ready),
            (json!({"editors": 1, "text": null}), Ready),
            (json!({"editors": 1, "text": "someone typed\n"}), SaveDraft("someone typed".into())),
            (json!({"editors": 1, "text": "two\nlines"}), SaveDraft("two\nlines".into())),
            (json!({"editors": 0, "text": null}), Unavailable),
            (json!({"editors": 2, "text": ""}), Unavailable),
            (json!({}), Unavailable),
        ] {
            assert_eq!(composer_plan(&state), expected, "{state}");
        }
    }

    #[test]
    fn table_a_draft_is_typed_again_only_while_the_composer_stays_empty() {
        let text = || ComposerPlan::SaveDraft("words".into());
        for (plan, typed, looks, expected) in [
            (ComposerPlan::Ready, 0, 0, DraftStep::Type),
            (ComposerPlan::Ready, 1, 0, DraftStep::Look),
            (ComposerPlan::Ready, 1, 2, DraftStep::Type),
            (ComposerPlan::Ready, 3, 1, DraftStep::Look),
            (ComposerPlan::Ready, 3, 2, DraftStep::Done(false)),
            (text(), 1, 0, DraftStep::Done(true)),
            (text(), 0, 0, DraftStep::Done(false)), // a person began to write meanwhile
            (ComposerPlan::Unavailable, 1, 0, DraftStep::Done(false)),
        ] {
            assert_eq!(draft_step(&plan, typed, looks), expected, "{plan:?} {typed} {looks}");
        }
    }

    #[test]
    fn table_dots_lead_the_session_list_within_the_limit() {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        for (dots, chats, limit, expected) in [
            (s(&["d"]), s(&["a", "b"]), 10, s(&["d", "a", "b"])),
            (s(&["d"]), s(&["a", "b"]), 2, s(&["d", "a"])),
            (s(&[]), s(&["a"]), 5, s(&["a"])),
            (s(&["d", "d"]), s(&["d", "a"]), 5, s(&["d", "a"])),
            (s(&["d"]), s(&[]), 0, s(&[])),
        ] {
            assert_eq!(with_dots(dots.clone(), chats.clone(), limit), expected, "{dots:?} {chats:?} {limit}");
        }
    }

    #[test]
    fn table_a_failed_chat_listing_does_not_hide_the_dots() {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(listing(s(&["d"]), Ok::<_, &str>(s(&["a"])), 5), Ok(s(&["d", "a"])));
        assert_eq!(listing(s(&["d"]), Err("cooldown"), 5), Ok(s(&["d"])));
        assert_eq!(listing(s(&[]), Err::<Vec<String>, _>("cooldown"), 5), Err("cooldown"));
        assert_eq!(listing(s(&[]), Ok::<_, &str>(s(&["a"])), 5), Ok(s(&["a"])));
    }

    #[test]
    fn table_rendered_rows_become_a_transcript_without_blanks() {
        let rows = json!([
            {"id": "a", "own": true, "text": "hi"},
            {"id": "b", "own": false, "text": "hello"},
            {"id": "c", "own": false, "text": "  "},
            {"id": "", "own": true, "text": "x"},
            {"own": true, "text": "x"},
        ]);
        let got: Vec<_> = rendered(&rows).into_iter().map(|m| (m.id, m.role, m.text)).collect();
        assert_eq!(got, vec![("a".into(), Role::User, "hi".into()), ("b".into(), Role::Assistant, "hello".into())]);
        assert!(rendered(&json!(null)).is_empty());
    }

    #[test]
    fn table_a_cursor_means_older_messages_were_left_out() {
        for (page, expected) in [
            (json!({"items": [], "prev_cursor": null, "next_cursor": null}), false),
            (json!({"items": []}), false),
            (json!({"prev_cursor": "abc"}), true),
            (json!({"next_cursor": "abc"}), true),
        ] {
            assert_eq!(more_before(&page), expected, "{page}");
        }
    }

    #[test]
    fn table_the_receipt_is_the_new_own_row_with_the_sent_text() {
        let rows = json!([
            {"id": "old", "own": true, "text": "hello  there"},
            {"id": "dot1", "own": false, "text": "hello there"},
            {"id": "new", "own": true, "text": "hello\nthere "},
        ]);
        for (before, text, expected) in [
            (json!(["old"]), "hello there", Some("new")),
            (json!([]), "hello there", Some("old")),
            (json!(["old", "new"]), "hello there", None),
            (json!(["old"]), "other", None),
        ] {
            assert_eq!(receipt(&before, &rows, text).as_deref(), expected, "{before} {text}");
        }
        // The room draws markdown (live 26.12, pro100): the marks are not in the row; another message is still not ours.
        let sent = "**PR 12** is `red`, not `x != 1`:\n1. see [the log](https://a.example/x)\n- fix *.rs\n```sh\nls\n```\n> 2. take 3. again";
        let drawn = json!([{"id": "a", "own": true, "text": "PR 12 is red, `x = 1`: see the log fix *.rs ls"}, {"id": "b", "own": true, "text": "PR 12 is red, not x != 1:see the logfix *.rslstake 3. again"}]);
        assert_eq!(receipt(&json!([]), &drawn, sent).as_deref(), Some("b"));
        assert_eq!(receipt(&json!(["b"]), &drawn, sent), None);
        assert_eq!(receipt(&json!([]), &json!([{"id": "c", "own": true, "text": "PR"}, {"id": "d", "own": true, "text": "**"}]), sent), None);
        assert_eq!(receipt(&json!([]), &json!([{"id": "e", "own": true, "text": "do deploy"}]), "do not deploy"), None);
        // A row still under the page's client UUID is not the room's message yet.
        let pending = json!([{"id": "c00f2df6-5cf8-46ff-813b-81c88feb7d70", "own": true, "text": "x"}]);
        assert_eq!(receipt(&json!([]), &pending, "x"), None);
        let stored = json!([{"id": "room~room~CalpicoMessage~Sentinel_5a27", "own": true, "text": "x"}]);
        assert_eq!(receipt(&json!([]), &stored, "x").as_deref(), Some("room~room~CalpicoMessage~Sentinel_5a27"));
        assert_eq!(receipt(&json!([]), &json!({}), "x"), None);
        assert_eq!(receipt(&json!(null), &json!([{"id": "", "own": true, "text": "x"}]), "x"), None);
    }

    #[test]
    fn the_room_id_comes_from_the_tbo_document_only() {
        assert_eq!(room_id(&json!({"messaging_room_id": TAIL})), Some(TAIL));
        assert_eq!(room_id(&json!({"messaging_room_id": "nope"})), None);
        assert_eq!(room_id(&json!({"id": TAIL})), None);
    }

    fn item(id: &str, author: &str, text: &str) -> Value {
        json!({"id": id, "created_at": "2026-12-19T14:00:01.500000Z", "role": "user", "account_user_id": author,
               "content": {"text": text, "attachments": []}, "deleted_at": null})
    }

    #[test]
    fn overlapping_room_pages_keep_native_ids_once_in_oldest_first_order() {
        // Two adjacent older/newer pages overlap at the boundary. The public
        // projection must not present that native room message twice.
        let older = vec![item("m1","person","first"), item("m2","dot","second"), item("m3","person","boundary")];
        let newer = vec![item("m3","person","boundary"), item("m4","dot","last")];
        let page = json!({"items":older.into_iter().chain(newer).collect::<Vec<_>>(),
            "prev_cursor":null,"next_cursor":null});
        let rows = messages(&page,"person");
        let ids: Vec<_> = rows.iter().map(|row| row.id.as_str()).collect();
        assert_eq!(ids,["m1","m2","m3","m4"],"overlap must not duplicate native message IDs");
    }

    #[test]
    fn saved_room_attachments_project_only_readable_file_metadata() {
        let mut named = item("m1", "person", "caption");
        named["content"]["attachments"] = json!([
            {"file":{"name":"fixture.txt","mime_type":"text/plain","download_url":"private-url","permission_set":{"secret":"private"}}},
            {"file":{"name":"fixture.png","mime_type":"image/png"}},
            {"file":{"name":"unknown.bin"}},
            {"file":{"name":7,"mime_type":"text/plain"}}, {}, null,
        ]);
        let page = json!({"items":[named,item("m2","dot","plain")]});
        let rows = messages(&page,"person");
        let files:Vec<_> = rows[0].attachments.iter().map(|f|(f.name.as_str(),f.mime_type.as_str())).collect();
        assert_eq!(files,[("fixture.txt","text/plain"),("fixture.png","image/png"),("unknown.bin","application/octet-stream")]);
        assert!(rows[1].attachments.is_empty());
        assert!(!serde_json::to_string(&rows).unwrap().contains("private"));
        assert_eq!(rows[0].attachments.iter().map(|f|&f.id).collect::<std::collections::HashSet<_>>().len(),3);
        assert!(rows[0].attachments.iter().all(|file| !super::super::native::native_id(&file.id)), "display IDs must never be downloadable native IDs");
    }

    #[test]
    fn captionless_file_rows_remain_visible_without_changing_unreadable_rows() {
        let mut named=item("file-only","person","ignored");
        named["content"]=json!({"attachments":[{"file":{"name":"only.txt","mime_type":"text/plain"}}]});
        let mut invalid=named.clone(); invalid["id"]=json!("invalid"); invalid["content"]["attachments"][0]["file"]["name"]=json!(7);
        let page=json!({"items":[named.clone(),invalid],"prev_cursor":null,"next_cursor":null});
        let rows=messages(&page,"person");
        assert_eq!(rows.len(),1);
        assert_eq!(rows[0].text,"");
        assert_eq!(rows[0].attachments[0].name,"only.txt");
        let tbo=format!("{HEX64}~{TAIL}");
        let doc=json!({"id":tbo,"messaging_room_id":TAIL,"owner_account_user_id":"person"});
        named["id"]=json!(format!("{TAIL}~file-only"));
        let strict=json!({"items":[named],"prev_cursor":null,"next_cursor":null});
        let FirstHistory::Page(history)=first_history(&tbo,&doc,&strict,20).unwrap() else {panic!("strict history must remain strict")};
        let visible=history.finish().unwrap().messages;
        assert_eq!(visible.len(),1);
        assert_eq!(visible[0].attachments[0].name,"only.txt");
    }

    #[test]
    fn table_room_messages_become_a_transcript_by_author() {
        let page = json!({"items": [
            item("m1", "person", "hello"),
            item("m2", "dot", "hi there"),
            {"id": "m3", "account_user_id": "dot", "content": {"text": "gone"}, "deleted_at": "2026-12-19T14:01:00Z"},
            {"id": "m4", "account_user_id": "dot", "content": {}},
            item("m5", "person", "again"),
        ], "prev_cursor": null, "next_cursor": null});
        let rows = messages(&page, "person");
        let got: Vec<_> = rows.iter().map(|m| (m.id.as_str(), m.role.clone(), m.text.as_str())).collect();
        assert_eq!(got, vec![("m1", Role::User, "hello"), ("m2", Role::Assistant, "hi there"), ("m5", Role::User, "again")]);
        assert_eq!(rows[0].create_time, Some(1_797_688_801.5));
        for bad in [json!({}), json!({"items": null}), json!({"items": "x"})] {
            assert!(messages(&bad, "person").is_empty(), "{bad}");
        }
    }
}
