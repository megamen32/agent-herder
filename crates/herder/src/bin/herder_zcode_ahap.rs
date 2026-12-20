//! External ZCode AHAP over stdio: read the environment once, then serve the
//! observer reads and, when the lease contract is present, the Writer methods on
//! the same loop. Without the contract the process serves reads only (fail open).
use herder::adapters::ahap_contract::AgentStatus;
use herder::adapters::zcode::{ahap_config, write_serve};
use std::{env, process::ExitCode};

/// No supervisor lifecycle marks are fed to this process yet; status then
/// comes from the native timestamps alone.
fn no_lifecycle_mark(_: &str) -> Option<(AgentStatus, i64)> {
    None
}

fn main() -> ExitCode {
    let vars: Vec<(String, String)> = env::vars().collect();
    let config = match ahap_config::parse(&vars) {
        Ok(config) => config,
        Err(error) => {
            eprintln!("herder_zcode_ahap: {error}");
            return ExitCode::FAILURE;
        }
    };
    let observer = match ahap_config::observer(&config) {
        Ok(observer) => observer,
        Err(error) => {
            eprintln!("herder_zcode_ahap: {error}");
            return ExitCode::FAILURE;
        }
    };
    // The human-stop hold source (application::scoped_stop::authority_scope) is not
    // reachable from this binary yet, so writes stay disabled and reads keep working.
    let writes = match write_serve::Writes::open(&config, observer.instance.clone(), None) {
        Ok(writes) => Some(writes),
        Err(reason) => {
            eprintln!("herder_zcode_ahap: writes disabled, reads only: {reason}");
            None
        }
    };
    match observer.serve_with(writes.as_ref(), no_lifecycle_mark) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("herder_zcode_ahap: {error}");
            ExitCode::FAILURE
        }
    }
}
