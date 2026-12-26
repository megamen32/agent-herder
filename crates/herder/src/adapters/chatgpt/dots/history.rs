//! Pure decisions for an already authorized Dot room history. Transport owns the
//! older-page anchor, account pin, cooldown, and exact provider request. This module
//! neither chooses a provider URL nor turns a missing first read into success.
use super::{NormalizedMessage, message_row, owner, room_id, tbo_parts};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

pub const MAX_PAGES: usize = 10;
// Bound private evidence even when a malformed provider page is oversized.
const MAX_PAGE_ITEMS: usize = 1000;
/// How many rows of a room one read leaves for the next.
const MAX_REMEMBERED: usize = 1000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoomBinding {
    tbo: String,
    room: String,
    owner: String,
}

impl RoomBinding {
    /// The native document must name the requested Dot itself. A room or owner
    /// discovered from another Dot's response cannot authorize this history.
    pub fn from_tbo(requested: &str, document: &Value) -> Option<Self> {
        tbo_parts(requested)?;
        if document["id"].as_str()? != requested { return None; }
        let room=room_id(document)?;
        let owner=owner(document)?;
        if !super::lower_hex(room,32) || owner.len()>512 || owner.chars().any(char::is_control) { return None; }
        Some(Self { tbo:requested.into(), room:room.into(), owner:owner.into() })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryError {
    MalformedPage,
    ForeignRoom,
    ConflictingOverlap,
    UnexpectedCursor,
    IncompleteWithoutMessages,
}

// Retain the native identity until pages have been joined. The display
// projection deliberately collapses all non-owner authors and rounds times;
// neither loss is an authorization to equate different native observations.
#[derive(Clone, PartialEq)]
struct CheckedRow {
    id: String,
    kind: RowKind,
}

#[derive(Clone, PartialEq)]
enum RowKind {
    Text { message: NormalizedMessage, identity: TimedIdentity },
    Attachment { identity: TimedIdentity, count: usize },
    Deleted { raw_deleted_at: String },
}

#[derive(Clone, PartialEq)]
struct TimedIdentity {
    author: String,
    raw_time: String,
    time: chrono::DateTime<chrono::FixedOffset>,
}

impl CheckedRow {
    fn time(&self) -> Option<&chrono::DateTime<chrono::FixedOffset>> {
        match &self.kind {
            RowKind::Text {identity,..} | RowKind::Attachment {identity,..} => Some(&identity.time),
            // A deletion timestamp is not the original message creation time.
            RowKind::Deleted {..} => None,
        }
    }

    fn visible(&self) -> bool {
        matches!(&self.kind, RowKind::Text {..})
    }

    fn into_message(self) -> Option<NormalizedMessage> {
        match self.kind { RowKind::Text {message,..} => Some(message), _ => None }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Paging { Cursor, Before }

struct Page {
    rows: Vec<CheckedRow>,
    older: Option<String>,
    has_newer: bool,
}

impl Page {
    fn next(&self, paging: Paging) -> Result<Option<String>, HistoryError> {
        if paging == Paging::Cursor { return Ok(self.older.clone()); }
        // The observed room wire uses the full raw ID (including the prefix),
        // not prev_cursor, which is null even on a full page. Use the oldest
        // *native* row, including a tombstone or an attachment-only row.
        match self.rows.first() {
            Some(row) if before_id(&row.id) => Ok(Some(row.id.clone())),
            Some(_) => Err(HistoryError::MalformedPage),
            // No beginning-of-history signal was observed for a short page.
            // A successful genuinely empty page is the terminal observation.
            None if self.older.is_some() => Err(HistoryError::MalformedPage),
            None => Ok(None),
        }
    }
}

fn before_id(id: &str) -> bool {
    id.split_once('~').is_some_and(|(prefix, suffix)| super::lower_hex(prefix, 32) && !suffix.is_empty())
}

fn cursor(value: &Value, key: &str) -> Result<Option<String>, HistoryError> {
    match value.get(key) {
        Some(Value::Null) => Ok(None),
        Some(Value::String(text)) if !text.is_empty() && text.len() <= 4096
            && !text.chars().any(char::is_control) => Ok(Some(text.clone())),
        _ => Err(HistoryError::MalformedPage),
    }
}

fn ordered(rows: &[CheckedRow]) -> bool {
    let mut known=rows.iter().filter_map(CheckedRow::time);
    let Some(mut previous)=known.next() else { return true; };
    known.all(|at| { let ordered=previous<=at; previous=at; ordered })
}

fn native_id(value: &Value) -> Option<&str> {
    value.as_str().filter(|id| !id.is_empty() && id.len()<=4096 && !id.chars().any(char::is_control))
}

fn checked_row(item: &Value, own: &str) -> Result<CheckedRow,HistoryError> {
    if !item.is_object() { return Err(HistoryError::MalformedPage); }
    let id=native_id(&item["id"]).ok_or(HistoryError::MalformedPage)?.to_owned();
    if let Some(deleted) = item.get("deleted_at").filter(|value| !value.is_null()) {
        let stamp=deleted.as_str().filter(|stamp|stamp.len()<=128).ok_or(HistoryError::MalformedPage)?;
        chrono::DateTime::parse_from_rfc3339(stamp).map_err(|_|HistoryError::MalformedPage)?;
        // Never retain the deleted content, only its exact native tombstone identity.
        return Ok(CheckedRow {id,kind:RowKind::Deleted {raw_deleted_at:stamp.into()}});
    }
    let author=native_id(&item["account_user_id"]).ok_or(HistoryError::MalformedPage)?;
    let raw_time=item["created_at"].as_str().filter(|stamp|stamp.len()<=128).ok_or(HistoryError::MalformedPage)?;
    let time=chrono::DateTime::parse_from_rfc3339(raw_time).map_err(|_|HistoryError::MalformedPage)?;
    let identity=TimedIdentity {author:author.into(),raw_time:raw_time.into(),time};
    let content=item["content"].as_object().ok_or(HistoryError::MalformedPage)?;
    let kind=match content.get("text") {
        Some(Value::String(_)) => RowKind::Text {message:message_row(item,own).ok_or(HistoryError::MalformedPage)?,identity},
        // Keep attachment-only identity, not attachment contents. It can
        // overlap another attachment observation, never an older text row.
        None | Some(Value::Null) => {
            let files=content.get("attachments").and_then(Value::as_array)
                .filter(|files| !files.is_empty() && files.iter().all(Value::is_object))
                .ok_or(HistoryError::MalformedPage)?;
            RowKind::Attachment {identity,count:files.len()}
        }
        _ => return Err(HistoryError::MalformedPage),
    };
    Ok(CheckedRow {id,kind})
}

fn parse(room: &RoomBinding, page: &Value) -> Result<Page, HistoryError> {
    // Some provider pages also name the room. A contradictory explicit field
    // is never ignored. Otherwise the exact requested URI and pinned account
    // are the transport's proof (supplied separately as RoomBinding).
    for (key, expected) in [("room_id",&room.room),("messaging_room_id",&room.room),
        ("tbo_id",&room.tbo),("owner_account_user_id",&room.owner)] {
        if page.get(key).is_some_and(|v| v.as_str()!=Some(expected.as_str())) {
            return Err(HistoryError::ForeignRoom);
        }
    }
    let items = page["items"].as_array().filter(|items|items.len()<=MAX_PAGE_ITEMS)
        .ok_or(HistoryError::MalformedPage)?;
    let older = cursor(page,"prev_cursor")?;
    let has_newer = cursor(page,"next_cursor")?.is_some();
    let mut rows: Vec<CheckedRow> = Vec::new();
    let mut ids: HashMap<String,usize> = HashMap::new();
    for item in items {
        let row=checked_row(item,&room.owner)?;
        if let Some(index)=ids.get(&row.id) {
            if rows[*index]!=row { return Err(HistoryError::ConflictingOverlap); }
        } else {
            ids.insert(row.id.clone(),rows.len());
            rows.push(row);
        }
    }
    if !ordered(&rows) { return Err(HistoryError::MalformedPage); }
    Ok(Page {rows,older,has_newer})
}

/// Only an exact boundary overlap can be a repeated page edge. Never sort
/// provider rows or interleave conflicting observations of a native ID.
fn join(older: Vec<CheckedRow>, current: &[CheckedRow]) -> Result<Vec<CheckedRow>,HistoryError> {
    let known: HashSet<&str> = current.iter().map(|row|row.id.as_str()).collect();
    let overlap=older.iter().filter(|row|known.contains(row.id.as_str())).count();
    if overlap>current.len() || older[older.len()-overlap..]!=current[..overlap] {
        return Err(HistoryError::ConflictingOverlap);
    }
    let joined: Vec<_>=older.into_iter().take_while(|row|!known.contains(row.id.as_str()))
        .chain(current.iter().cloned()).collect();
    if !ordered(&joined) { return Err(HistoryError::ConflictingOverlap); }
    Ok(joined)
}

/// The checked rows of a room that a read leaves for the next one, so that it asks only for what is new.
/// A row that is edited or deleted later stays as it was seen once it has left the newest page.
#[derive(Clone)]
pub struct Remembered {
    room: RoomBinding,
    rows: Vec<CheckedRow>,
    next: Option<String>,
}

pub struct RoomHistory {
    paging: Paging,
    room: RoomBinding,
    limit: usize,
    rows: Vec<CheckedRow>,
    next: Option<String>,
    requested: HashSet<String>,
    pages: usize,
    unseen_newer: bool,
    stopped: bool,
}

#[derive(Debug, PartialEq)]
pub struct HistoryResult {
    pub messages: Vec<NormalizedMessage>,
    pub omitted: bool,
    pub pages_read: usize,
}

impl RoomHistory {
    /// Call only after the first native request has returned successfully; a
    /// first provider error stays the original error at the I/O boundary.
    pub fn start(room: RoomBinding, first: &Value, limit: usize) -> Result<Self,HistoryError> {
        Self::start_with(room, first, limit, Paging::Cursor)
    }

    /// Start a read using the observed `before` wire contract, even when both
    /// cursor fields are null. A short page alone does not prove exhaustion.
    pub fn start_before(room: RoomBinding, first: &Value, limit: usize) -> Result<Self,HistoryError> {
        Self::start_with(room, first, limit, Paging::Before)
    }

    fn start_with(room: RoomBinding, first: &Value, limit: usize, paging: Paging) -> Result<Self,HistoryError> {
        if limit==0 { return Err(HistoryError::MalformedPage); }
        let page=parse(&room,first)?;
        let next=page.next(paging)?;
        Ok(Self {paging,room,limit,rows:page.rows,next,requested:HashSet::new(),
            pages:1,unseen_newer:page.has_newer,stopped:false})
    }

    /// A driver requests only this older-page anchor, and never a next/newer
    /// cursor, a repeated cursor, or another page after it has enough rows.
    pub fn older_cursor(&self) -> Option<&str> {
        if self.stopped || self.visible_count()>=self.limit || self.pages>=MAX_PAGES { return None; }
        self.next.as_deref().filter(|cursor|!self.requested.contains(*cursor))
    }

    pub fn accept_older(&mut self, requested: &str, observed: &RoomBinding, page: &Value) -> Result<(),HistoryError> {
        if self.older_cursor()!=Some(requested) {
            self.stopped=true;
            return Err(HistoryError::UnexpectedCursor);
        }
        self.requested.insert(requested.into());
        let accepted = (|| {
            if observed!=&self.room { return Err(HistoryError::ForeignRoom); }
            let page=parse(&self.room,page)?;
            let next=page.next(self.paging)?;
            let rows=join(page.rows,&self.rows)?;
            if self.paging==Paging::Before && next.is_some() && rows.len()==self.rows.len() {
                return Err(HistoryError::UnexpectedCursor);
            }
            Ok((rows,next))
        })();
        match accepted {
            Ok((rows,next)) => {
                self.rows=rows;
                self.next=next;
                self.pages+=1;
                Ok(())
            }
            Err(error) => { self.stopped=true; Err(error) }
        }
    }

    /// Put what an earlier read saw before the rows of this one. Only when this read has reached a remembered row:
    /// with none in common there may be messages in between, and the older pages are asked for as usual.
    pub fn recall(&mut self, remembered: &Remembered) {
        if self.stopped || remembered.room != self.room { return; }
        let Some(first) = self.rows.first() else { return };
        let Some(at) = remembered.rows.iter().position(|row| row.id == first.id) else { return };
        let Ok(rows) = join(remembered.rows[..at].to_vec(), &self.rows) else { return };
        self.rows = rows;
        // This read may have just found the beginning of the room behind the oldest remembered row.
        if at > 0 || self.next.is_some() { self.next = remembered.next.clone(); }
    }

    /// What the next read may recall: the newest `MAX_REMEMBERED` rows. A legacy cursor read leaves nothing.
    pub fn remember(&self) -> Option<Remembered> {
        if self.paging != Paging::Before || self.unseen_newer { return None; }
        let skip = self.rows.len().saturating_sub(MAX_REMEMBERED);
        let rows = self.rows[skip..].to_vec();
        let next = if skip == 0 { self.next.clone() } else { rows.first().map(|row| row.id.clone()) };
        Some(Remembered { room: self.room.clone(), rows, next })
    }

    pub fn pages(&self) -> usize { self.pages }

    // A second or later provider refusal (including 429) keeps the already
    // validated suffix. The transport remains responsible for the cooldown.
    pub fn older_failed(&mut self, requested: &str) -> Result<(),HistoryError> {
        let expected=self.older_cursor()==Some(requested);
        self.stopped=true;
        if expected { Ok(()) } else { Err(HistoryError::UnexpectedCursor) }
    }

    fn visible_count(&self) -> usize {
        self.rows.iter().filter(|row| row.visible()).count()
    }

    pub fn finish(self) -> Result<HistoryResult,HistoryError> {
        let visible=self.visible_count();
        let omitted=self.stopped || self.next.is_some() || self.unseen_newer || visible>self.limit;
        if omitted && visible==0 { return Err(HistoryError::IncompleteWithoutMessages); }
        let skip=visible.saturating_sub(self.limit);
        Ok(HistoryResult {messages:self.rows.into_iter().filter_map(CheckedRow::into_message).skip(skip).collect(),
            omitted,pages_read:self.pages})
    }
}

#[cfg(test)]
#[path = "history_recall_tests.rs"]
mod recall_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const TBO:&str="11111111-2222-4333-8444-555555555555~0123456789abcdef0123456789abcdef";
    const ROOM:&str="0123456789abcdef0123456789abcdef";
    fn binding() -> RoomBinding {
        RoomBinding::from_tbo(TBO,&json!({"id":TBO,"messaging_room_id":ROOM,"owner_account_user_id":"person"})).unwrap()
    }
    fn page(numbers:&[u32], prev:Option<&str>) -> Value {
        json!({"room_id":ROOM,"items":numbers.iter().map(|n|json!({
            "id":format!("m{n}"),"account_user_id":if n%2==1 {"person"} else {"dot"},
            "content":{"text":format!("row {n}")},"created_at":format!("2026-12-20T10:{n:02}:00Z"),
            "deleted_at":null
        })).collect::<Vec<_>>(),"prev_cursor":prev,"next_cursor":null})
    }
    fn ids(result:&HistoryResult) -> Vec<&str> {result.messages.iter().map(|row|row.id.as_str()).collect()}

    #[test]
    fn latest_limit_and_exact_opaque_older_cursor_stop_without_extra_read() {
        let room=binding();
        let first=page(&[5,6],Some("opaque /+ cursor"));
        let history=RoomHistory::start(room.clone(),&first,2).unwrap();
        assert_eq!(history.older_cursor(),None);
        let result=history.finish().unwrap();
        assert_eq!(ids(&result),["m5","m6"]);
        assert!(result.omitted);
        let mut history=RoomHistory::start(room.clone(),&first,5).unwrap();
        assert_eq!(history.older_cursor(),Some("opaque /+ cursor"));
        history.accept_older("opaque /+ cursor",&room,&page(&[3,4,5],Some("older 2"))).unwrap();
        assert_eq!(history.older_cursor(),Some("older 2"));
        history.accept_older("older 2",&room,&page(&[1,2,3],None)).unwrap();
        assert_eq!(history.older_cursor(),None);
        let result=history.finish().unwrap();
        assert_eq!(ids(&result),["m2","m3","m4","m5","m6"]);
        assert!(result.omitted); // oldest row trimmed to the requested limit
        assert_eq!(result.pages_read,3);
        let history=RoomHistory::start(room,&page(&[1,2],None),20).unwrap();
        assert!(!history.finish().unwrap().omitted);
    }

    #[test]
    fn repeat_cap_and_partial_error_preserve_only_the_validated_suffix() {
        let room=binding();
        let mut repeated=RoomHistory::start(room.clone(),&page(&[5,6],Some("a")),20).unwrap();
        repeated.accept_older("a",&room,&page(&[3,4,5],Some("a"))).unwrap();
        assert_eq!(repeated.older_cursor(),None);
        let result=repeated.finish().unwrap();
        assert_eq!(ids(&result),["m3","m4","m5","m6"]);
        assert!(result.omitted);
        assert_eq!(result.pages_read,2);

        let mut capped=RoomHistory::start(room.clone(),&page(&[11],Some("older-10")),20).unwrap();
        for n in (2..=10).rev() {
            let cursor=format!("older-{n}");
            assert_eq!(capped.older_cursor(),Some(cursor.as_str()));
            capped.accept_older(&cursor,&room,&page(&[n],Some(&format!("older-{}",n-1)))).unwrap();
        }
        assert_eq!(capped.older_cursor(),None);
        let result=capped.finish().unwrap();
        assert_eq!(result.pages_read,MAX_PAGES);
        assert_eq!(ids(&result),["m2","m3","m4","m5","m6","m7","m8","m9","m10","m11"]);
        assert!(result.omitted);

        let mut failed=RoomHistory::start(room.clone(),&page(&[5,6],Some("a")),20).unwrap();
        failed.older_failed("a").unwrap();
        assert_eq!(failed.older_cursor(),None);
        let result=failed.finish().unwrap();
        assert_eq!(ids(&result),["m5","m6"]);
        assert!(result.omitted);
        let mut empty=RoomHistory::start(room,&page(&[],Some("a")),20).unwrap();
        empty.older_failed("a").unwrap();
        assert_eq!(empty.finish(),Err(HistoryError::IncompleteWithoutMessages));
    }

    #[test]
    fn malformed_nontext_page_cannot_be_confused_with_a_complete_history() {
        let room=binding();
        let first=page(&[5,6],Some("a"));
        let malformed=json!({"room_id":ROOM,"items":[{}],"prev_cursor":null,"next_cursor":null});
        let mut history=RoomHistory::start(room.clone(),&first,20).unwrap();
        assert_eq!(history.accept_older("a",&room,&malformed),Err(HistoryError::MalformedPage));
        assert_eq!(history.older_cursor(),None);
        let result=history.finish().unwrap();
        assert_eq!(ids(&result),["m5","m6"]);
        assert!(result.omitted);

        for invalid in [
            json!({"id":"missing-attachment","account_user_id":"dot","created_at":"2026-12-20T10:03:00Z","content":{}}),
            json!({"id":"empty-attachment","account_user_id":"dot","created_at":"2026-12-20T10:03:00Z","content":{"attachments":[]}}),
            json!({"id":"invalid-time","account_user_id":"dot","created_at":"not-a-timestamp","content":{"text":"x"}}),
            json!({"id":"invalid-tombstone","deleted_at":true}),
            json!({"id":"wrong-content","account_user_id":"dot","created_at":"2026-12-20T10:03:00Z","content":{"text":5,"attachments":[{"id":"file"}]}}),
        ] {
            let malformed=json!({"room_id":ROOM,"items":[invalid],"prev_cursor":null,"next_cursor":null});
            assert!(matches!(RoomHistory::start(room.clone(),&malformed,20),Err(HistoryError::MalformedPage)));
        }

        let genuine_nontext=json!({"room_id":ROOM,"items":[
            {"id":"deleted","deleted_at":"2026-12-20T10:02:00Z","content":{}},
            {"id":"attachment","account_user_id":"dot","created_at":"2026-12-20T10:03:00Z",
             "content":{"attachments":[{"id":"fixture-file"}]}}
        ],"prev_cursor":null,"next_cursor":null});
        let mut history=RoomHistory::start(room.clone(),&first,20).unwrap();
        history.accept_older("a",&room,&genuine_nontext).unwrap();
        let result=history.finish().unwrap();
        assert_eq!(ids(&result),["m5","m6"]);
        assert!(!result.omitted);
    }

    #[test]
    fn overlap_cannot_collapse_different_native_assistant_authors() {
        let room=binding();
        let first=page(&[4,5,6],Some("a"));
        let mut older=page(&[2,3,4],None);
        older["items"][2]["account_user_id"]=json!("another-assistant");
        let mut history=RoomHistory::start(room.clone(),&first,20).unwrap();
        assert_eq!(history.accept_older("a",&room,&older),Err(HistoryError::ConflictingOverlap));
        let result=history.finish().unwrap();
        assert_eq!(ids(&result),["m4","m5","m6"]);
        assert!(result.omitted);
    }

    #[test]
    fn overlap_cannot_collapse_distinct_native_submillisecond_times() {
        let room=binding();
        let mut first=page(&[5,6],Some("a"));
        first["items"][0]["created_at"]=json!("2026-12-20T10:05:00.000001Z");
        let mut older=page(&[3,4,5],None);
        older["items"][2]["created_at"]=json!("2026-12-20T10:05:00.000002Z");
        let mut history=RoomHistory::start(room.clone(),&first,20).unwrap();
        assert_eq!(history.accept_older("a",&room,&older),Err(HistoryError::ConflictingOverlap));
        let result=history.finish().unwrap();
        assert_eq!(ids(&result),["m5","m6"]);
        assert!(result.omitted);
    }

    fn skipped_row(id:&str, deleted:bool) -> Value {
        if deleted { json!({"id":id,"deleted_at":"2026-12-20T10:09:00Z","content":{}}) }
        else { json!({"id":id,"account_user_id":"person","created_at":"2026-12-20T10:05:00Z",
            "content":{"attachments":[{"id":"fixture-file"}]}}) }
    }

    fn assert_newest_skipped_conflict(deleted:bool) {
        let room=binding();
        {
            let mut newest=page(&[5,6],Some("a"));
            newest["items"][0]=skipped_row("m5",deleted);
            let mut h=RoomHistory::start(room.clone(),&newest,20).unwrap();
            assert_eq!(h.accept_older("a",&room,&page(&[3,4,5],None)),Err(HistoryError::ConflictingOverlap),
                "skipped newest identity {deleted} must not become an older text row");
            let result=h.finish().unwrap();
            assert_eq!(ids(&result),["m6"]);
            assert!(result.omitted);
        }
    }

    #[test]
    fn deleted_newest_identity_cannot_be_resurrected() { assert_newest_skipped_conflict(true); }

    #[test]
    fn attachment_only_newest_identity_cannot_become_older_text() { assert_newest_skipped_conflict(false); }

    fn assert_older_skipped_conflict(deleted:bool) {
        let room=binding();
        {
            let mut older=page(&[3,4,5],None);
            older["items"][2]=skipped_row("m5",deleted);
            let mut h=RoomHistory::start(room.clone(),&page(&[5,6],Some("a")),20).unwrap();
            assert_eq!(h.accept_older("a",&room,&older),Err(HistoryError::ConflictingOverlap));
            let result=h.finish().unwrap();
            assert_eq!(ids(&result),["m5","m6"],"preserve only the newer validated suffix");
            assert!(result.omitted);
        }
    }

    #[test]
    fn older_deleted_identity_conflicts_with_validated_live_text() { assert_older_skipped_conflict(true); }

    #[test]
    fn older_attachment_only_identity_conflicts_with_validated_live_text() { assert_older_skipped_conflict(false); }

    fn assert_within_page_conflict(deleted:bool) {
        let room=binding();
        {
            for reverse in [true,false] {
                let mut mixed=page(&[5,5,6],None);
                mixed["items"][if reverse {1} else {0}]=skipped_row("m5",deleted);
                assert!(matches!(RoomHistory::start(room.clone(),&mixed,20),Err(HistoryError::ConflictingOverlap)));
            }
        }
    }

    #[test]
    fn deleted_and_visible_identity_within_one_page_is_invalid() { assert_within_page_conflict(true); }

    #[test]
    fn attachment_only_and_visible_identity_within_one_page_is_invalid() { assert_within_page_conflict(false); }

    #[test]
    fn oversized_private_identity_page_stops_without_replacing_suffix() {
        let room=binding();
        let oversized=json!({"room_id":ROOM,"items":vec![skipped_row("same",true);MAX_PAGE_ITEMS+1],
            "prev_cursor":null,"next_cursor":null});
        let mut h=RoomHistory::start(room.clone(),&page(&[5,6],Some("a")),20).unwrap();
        assert_eq!(h.accept_older("a",&room,&oversized),Err(HistoryError::MalformedPage));
        let result=h.finish().unwrap();
        assert_eq!(ids(&result),["m5","m6"]);
        assert!(result.omitted);
    }

    #[test]
    fn repeated_valid_skipped_boundary_does_not_leak_or_consume_message_limit() {
        let room=binding();
        for deleted in [true,false] {
            let mut newest=page(&[5,6],Some("a"));
            newest["items"][0]=skipped_row("m5",deleted);
            let mut older=page(&[3,4,5],None);
            older["items"][2]=skipped_row("m5",deleted);
            let mut h=RoomHistory::start(room.clone(),&newest,3).unwrap();
            assert_eq!(h.older_cursor(),Some("a"),"one displayed row is not a full limit");
            h.accept_older("a",&room,&older).unwrap();
            let result=h.finish().unwrap();
            assert_eq!(ids(&result),["m3","m4","m6"]);
            assert!(!result.omitted);
        }
    }

    #[test]
    fn malformed_foreign_and_conflicting_older_pages_do_not_replace_the_suffix() {
        let room=binding();
        assert!(RoomBinding::from_tbo(TBO,&json!({"id":"foreign","messaging_room_id":ROOM,"owner_account_user_id":"person"})).is_none());
        let first=page(&[5,6],Some("a"));
        let mut changed=page(&[3,4,5],None);changed["items"][2]["content"]["text"]=json!("different");
        let mut foreign=page(&[3,4],None);foreign["room_id"]=json!("foreign");
        let mut malformed=page(&[3,4],None);malformed["items"]=Value::Null;
        let mut bad_cursor=page(&[3,4],None);bad_cursor["prev_cursor"]=json!("");
        let mut duplicate=page(&[3,3,4],None);duplicate["items"][1]["content"]["text"]=json!("conflict");
        for (older,error) in [(changed,HistoryError::ConflictingOverlap),(foreign,HistoryError::ForeignRoom),
            (malformed,HistoryError::MalformedPage),(bad_cursor,HistoryError::MalformedPage),
            (duplicate,HistoryError::ConflictingOverlap),(page(&[3,6],None),HistoryError::ConflictingOverlap),
            (page(&[7,8],None),HistoryError::ConflictingOverlap)] {
            let mut h=RoomHistory::start(room.clone(),&first,20).unwrap();
            assert_eq!(h.accept_older("a",&room,&older),Err(error));
            assert_eq!(h.older_cursor(),None);
            let result=h.finish().unwrap();
            assert_eq!(ids(&result),["m5","m6"]);
            assert!(result.omitted);
        }
        let mut foreign_binding=room.clone();foreign_binding.owner="other".into();
        let mut h=RoomHistory::start(room.clone(),&first,20).unwrap();
        assert_eq!(h.accept_older("a",&foreign_binding,&page(&[3,4],None)),Err(HistoryError::ForeignRoom));
        assert_eq!(ids(&h.finish().unwrap()),["m5","m6"]);
        let mut wrong_cursor=RoomHistory::start(room.clone(),&first,20).unwrap();
        assert_eq!(wrong_cursor.accept_older("wrong",&room,&page(&[3,4],None)),Err(HistoryError::UnexpectedCursor));
        assert!(wrong_cursor.finish().unwrap().omitted);
        assert!(matches!(RoomHistory::start(room.clone(),&json!({"items":null}),20),Err(HistoryError::MalformedPage)));
        let mut bad_first=first;bad_first["room_id"]=json!("other");
        assert!(matches!(RoomHistory::start(room,&bad_first,20),Err(HistoryError::ForeignRoom)));
    }
}

#[cfg(test)]
#[path = "history_before_tests.rs"]
mod before_tests;
