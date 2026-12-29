mod events;
mod prepare;
#[cfg(windows)]
pub(super) use prepare::prepare_in_transaction;
mod settings;
mod types;
#[cfg(test)]
mod tests;

pub use types::{EventAdmission, NewIntent, PrepareResult, SettingAdmission};
