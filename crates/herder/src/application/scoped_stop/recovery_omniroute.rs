//! Reads OmniRoute's persisted Codex quota for a previously bound native route.


mod api;
mod decide;
mod query;
#[cfg(test)]
mod tests;

pub(super) use api::{available, bound_quota};
