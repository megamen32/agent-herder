//! Pure decisions for an already authorized Dot room history. Transport owns the
//! older-page anchor, account pin, cooldown, and exact provider request. This module
//! neither chooses a provider URL nor turns a missing first read into success.
use super::{NormalizedMessage, message_row, owner, room_id, tbo_parts};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

mod archive;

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
    root: Option<String>,
    kind: RowKind,
    /// The picker parts of the native content (`ask_question`, `ask_question_response`), `Null` when none.
    picker: Value,
    /// Captured only in an explicit export, never in the display cache.
    source: Option<Value>,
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

    fn visible(&self, excluded: &HashSet<String>) -> bool {
        matches!(&self.kind, RowKind::Text {..}) && self.root.as_ref().is_none_or(|root| !excluded.contains(root))
    }

    fn into_message(self) -> Option<NormalizedMessage> {
        match self.kind { RowKind::Text {message,..} => Some(message), _ => None }
    }

    /// The row as the picker decision reads it (author, text, picker parts).
    fn picker_item(&self) -> Option<Value> {
        let (author, text) = match &self.kind {
            RowKind::Text {message,identity} => (&identity.author, Some(message.text.as_str())),
            RowKind::Attachment {identity,..} => (&identity.author, None),
            RowKind::Deleted {..} => return None,
        };
        let mut content = if self.picker.is_object() { self.picker.clone() } else { serde_json::json!({}) };
        if let Some(text) = text { content["text"] = text.into(); }
        Some(serde_json::json!({"id": self.id, "account_user_id": author, "deleted_at": null, "content": content}))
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

fn checked_row(item: &Value, own: &str, capture: bool) -> Result<CheckedRow,HistoryError> {
    if !item.is_object() { return Err(HistoryError::MalformedPage); }
    let id=native_id(&item["id"]).ok_or(HistoryError::MalformedPage)?.to_owned();
    if let Some(deleted) = item.get("deleted_at").filter(|value| !value.is_null()) {
        let stamp=deleted.as_str().filter(|stamp|stamp.len()<=128).ok_or(HistoryError::MalformedPage)?;
        chrono::DateTime::parse_from_rfc3339(stamp).map_err(|_|HistoryError::MalformedPage)?;
        // Never retain the deleted content, only its exact native tombstone identity.
        return Ok(CheckedRow {id,root:None,kind:RowKind::Deleted {raw_deleted_at:stamp.into()},picker:Value::Null,source:None});
    }
    let author=native_id(&item["account_user_id"]).ok_or(HistoryError::MalformedPage)?;
    let raw_time=item["created_at"].as_str().filter(|stamp|stamp.len()<=128).ok_or(HistoryError::MalformedPage)?;
    let time=chrono::DateTime::parse_from_rfc3339(raw_time).map_err(|_|HistoryError::MalformedPage)?;
    let identity=TimedIdentity {author:author.into(),raw_time:raw_time.into(),time};
    let content=item["content"].as_object().ok_or(HistoryError::MalformedPage)?;
    let kind=if let Some(message)=message_row(item,own) {
        RowKind::Text {message,identity}
    } else {
        match content.get("text") {
            // Unreadable attachment-only rows retain identity and count, not contents.
            // A pressed option of a Dot's picker: no text of its own, only what it answers.
            None | Some(Value::Null) if content.get("ask_question_response").is_some_and(Value::is_object) =>
                RowKind::Attachment {identity,count:0},
            None | Some(Value::Null) => {
                let files=content.get("attachments").and_then(Value::as_array)
                    .filter(|files| !files.is_empty() && files.iter().all(Value::is_object))
                    .ok_or(HistoryError::MalformedPage)?;
                RowKind::Attachment {identity,count:files.len()}
            }
            _ => return Err(HistoryError::MalformedPage),
        }
    };
    let picker: serde_json::Map<String,Value> = ["ask_question","ask_question_response"].into_iter()
        .filter_map(|key| content.get(key).filter(|v| v.is_object()).map(|v| (key.to_owned(), v.clone()))).collect();
    let picker = if picker.is_empty() { Value::Null } else { Value::Object(picker) };
    Ok(CheckedRow {id,kind,root:native_id(&item["reply_root_message_id"]).map(str::to_owned),picker,source:capture.then(||item.clone())})
}

fn parse(room: &RoomBinding, page: &Value, capture: bool) -> Result<Page, HistoryError> {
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
        let row=checked_row(item,&room.owner,capture)?;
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
    excluded: HashSet<String>,
    paging: Paging,
    room: RoomBinding,
    limit: usize,
    rows: Vec<CheckedRow>,
    next: Option<String>,
    requested: HashSet<String>,
    pages: usize,
    unseen_newer: bool,
    stopped: bool,
    capture: bool,
}

#[derive(Debug, PartialEq)]
pub struct HistoryResult {
    pub messages: Vec<NormalizedMessage>,
    pub omitted: bool,
    pub pages_read: usize,
}

impl RoomHistory {
    pub(crate) fn exclude_children(&mut self, roots: &[String]) {
        self.excluded.extend(roots.iter().cloned());
    }

    /// Call only after the first native request has returned successfully; a
    /// first provider error stays the original error at the I/O boundary.
    pub fn start(room: RoomBinding, first: &Value, limit: usize) -> Result<Self,HistoryError> {
        Self::start_with(room, first, limit, Paging::Cursor, false)
    }

    /// Start a read using the observed `before` wire contract, even when both
    /// cursor fields are null. A short page alone does not prove exhaustion.
    pub fn start_before(room: RoomBinding, first: &Value, limit: usize) -> Result<Self,HistoryError> {
        Self::start_with(room, first, limit, Paging::Before, false)
    }

    fn start_with(room: RoomBinding, first: &Value, limit: usize, paging: Paging, capture: bool) -> Result<Self,HistoryError> {
        if limit==0 { return Err(HistoryError::MalformedPage); }
        let page=parse(&room,first,capture)?;
        let next=page.next(paging)?;
        Ok(Self {paging,room,limit,rows:page.rows,next,requested:HashSet::new(),excluded:HashSet::new(),
            pages:1,unseen_newer:page.has_newer,stopped:false,capture})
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
            let page=parse(&self.room,page,self.capture)?;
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
        if self.capture || self.stopped || remembered.room != self.room { return; }
        let Some(first) = self.rows.first() else { return };
        let Some(at) = remembered.rows.iter().position(|row| row.id == first.id) else { return };
        let Ok(rows) = join(remembered.rows[..at].to_vec(), &self.rows) else { return };
        self.rows = rows;
        // This read may have just found the beginning of the room behind the oldest remembered row.
        if at > 0 || self.next.is_some() { self.next = remembered.next.clone(); }
    }

    /// What the next read may recall: the newest `MAX_REMEMBERED` rows. A legacy cursor read leaves nothing.
    pub fn remember(&self) -> Option<Remembered> {
        if self.capture || self.paging != Paging::Before || self.unseen_newer { return None; }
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
        self.rows.iter().filter(|row| row.visible(&self.excluded)).count()
    }

    pub fn finish(self) -> Result<HistoryResult,HistoryError> {
        let visible=self.visible_count();
        let omitted=self.stopped || self.next.is_some() || self.unseen_newer || visible>self.limit;
        if omitted && visible==0 { return Err(HistoryError::IncompleteWithoutMessages); }
        let skip=visible.saturating_sub(self.limit);
        let items: Vec<Value> = self.rows.iter().filter_map(CheckedRow::picker_item).collect();
        let pickers = super::picker::pickers(&items, &self.room.owner);
        for (id, found) in &pickers { super::picker::log_unknown(id, found); }
        Ok(HistoryResult {messages:self.rows.into_iter().filter(|row| row.visible(&self.excluded)).filter_map(CheckedRow::into_message)
            .map(|mut message| { message.question = pickers.get(&message.id).cloned(); message }).skip(skip).collect(),
            omitted,pages_read:self.pages})
    }
}

#[cfg(test)]
#[path = "history_recall_tests.rs"]
mod recall_tests;

#[cfg(test)]
#[path = "history_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "history_before_tests.rs"]
mod before_tests;
