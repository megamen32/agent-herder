use super::{
    BrowserSubmitError, Config, Provider, sessions::Sessions,
};
use serde_json::{Value, json};
use options::send_options;
use runner::Runner;
const MAX_FRAME: usize = 4 * 1024 * 1024;
pub(in crate::adapters::browser) mod admission;
mod busy_read;
mod capabilities;
mod error;
mod methods;
mod model;
mod options;
mod outcome_line;
mod read_refusals;
mod request;
mod retry;
mod runner;
mod serve;
pub(in crate::adapters::browser) mod quiet_poll;
mod stuck_turn;
mod watchdog;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod admission_tests;

pub(super) use error::RpcError;
use methods::{limit, message_response};
pub(super) use methods::stored_error;
pub(super) use serve::serve;

pub(super) fn session_id(params: &Value) -> Result<&str, RpcError> {
    params["id"]
        .as_str()
        .filter(|id| !id.is_empty() && id.len() <= 512)
        .ok_or(RpcError::Invalid)
}

fn native_id<'a>(params: &'a Value, key: &str) -> Result<&'a str, RpcError> {
    params[key]
        .as_str()
        .filter(|s| super::valid_label(s) && s.trim() == *s)
        .ok_or(RpcError::Invalid)
}

