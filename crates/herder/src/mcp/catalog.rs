//! Strict v1 tool catalog and typed input dispatch. No operation is executed here.
use crate::domain::attachment::InlineAttachment;
use crate::domain::extension_change::{ExtensionAction, McpServer};
use crate::domain::extensions::ExtensionKind;
use crate::domain::resource::{Attachment, ResourceKind, ResourceRef, ResourceScope};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[macro_use]
#[path = "catalog/macros.rs"]
mod macros;
#[path = "catalog/delivery.rs"]
mod delivery;
#[path = "catalog/flat.rs"]
mod flat;
#[path = "catalog/flat_rows_a.rs"]
mod flat_rows_a;
#[path = "catalog/flat_rows_b.rs"]
mod flat_rows_b;
#[path = "catalog/flat_rows_internal.rs"]
mod flat_rows_internal;
#[path = "catalog/flat_rows_retired.rs"]
mod flat_rows_retired;
#[path = "catalog/routing.rs"]
mod routing;
#[path = "catalog/joins.rs"]
mod joins;
pub use joins::{JOINS, Join, Switch, joined};
#[allow(dead_code)]
#[path = "catalog/domain_schema.rs"]
mod domain_schema;
#[path = "catalog/registry.rs"]
mod registry;
#[path = "catalog/session_requests.rs"]
mod session_requests;
#[path = "catalog/process_workflow.rs"]
mod process_workflow;
#[path = "catalog/automation_resources.rs"]
mod automation_resources;
#[path = "catalog/coordination.rs"]
mod coordination;
#[path = "catalog/goal_tree.rs"]
mod goal_tree;
pub use delivery::*;
pub use flat::*;
use flat_rows_a::*;
use flat_rows_b::*;
use flat_rows_internal::*;
pub use flat_rows_retired::*;
pub use routing::*;
pub use registry::*;
pub use session_requests::*;
pub use process_workflow::*;
pub use automation_resources::*;
use coordination::*;
use goal_tree::*;


schema_as!(ResourceRef => String);
schema_as!(ResourceScope => domain_schema::Scope);
schema_as!(ResourceKind => domain_schema::Kind);
schema_as!(Attachment => domain_schema::Attachment);

#[path = "wait_contract.rs"]
mod wait_contract;
pub use wait_contract::*;

#[cfg(test)]
#[path = "catalog/tests.rs"]
mod tests;
#[cfg(test)]
#[path = "catalog/await_dispatch_tests.rs"]
mod await_dispatch_tests;
