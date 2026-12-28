//! Remote endpoint: effect shell, pure transition decisions, and types.
mod decide;
mod shell;
mod types;

#[cfg(test)]
mod fixtures;
#[cfg(test)]
mod permit_tests;
#[cfg(test)]
mod tests;

pub(crate) use shell::origin;
pub use shell::remote_endpoint;
