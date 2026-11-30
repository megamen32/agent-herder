//! Claude inventory is an optional AHAP read and remains fail-open.

pub const METHODS: &[&str] = &["listSessions", "getSession", "getSessionMessages"];
