//! Indexed transcript reads share the authoritative store's existing ACL and gate.
mod access;
mod numbering;
mod observe;
mod observe_locked;
mod read;
#[cfg(test)]
mod tests;
