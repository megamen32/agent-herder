//! Delegated renewal for supervised executions, using the canonical owner.json.

mod binding_hooks;
mod config;
mod delegation;
mod diagnostics;
mod lock;
mod process_hooks;
mod util;

pub use binding_hooks::BindingHooks;
pub use config::ProcessRuntimeConfig;
pub use delegation::{Delegation, add_delegation, validate_bindings, write_delegation};
pub use diagnostics::read_delegation_for_diagnostics;
pub use process_hooks::ProcessHooks;
