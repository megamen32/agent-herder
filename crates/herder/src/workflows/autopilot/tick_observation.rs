use super::{Brief, ConversationSnapshot, Receipt, Reservation, Review, Status};

pub enum Observation<'a> {
    /// Nothing was seen of the chat: no open tab, or a page that could not be read.
    Missing,
    RoleReview(Box<Observation<'a>>, Review),
    RateLimited {
        base_ms: u64,
        cap_ms: u64,
        jitter_ms: u64,
    },
    View {
        snapshot: &'a ConversationSnapshot,
        status: Status<'a>,
        roles: &'a Reservation,
        others: &'a [Reservation],
        callback: Option<&'a str>,
        receipt: Option<Receipt>,
        /// Cursor for a chat that has no cursor yet (see `baseline::entry_for`). None keeps the
        /// first-observation exemption of the history.
        entry_cursor: Option<String>,
        declared: Option<Brief<'a>>,
    },
}
