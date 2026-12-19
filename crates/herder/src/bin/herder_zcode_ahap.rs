//! External ZCode AHAP over stdio: read the environment once, then serve the
//! read-side observer. Writes (create, send, cancel) join in a later PR.
use herder::adapters::ahap_contract::AgentStatus;
use herder::adapters::zcode::ahap_config;
use std::{env, process::ExitCode};

/// No supervisor lifecycle marks are fed to this process yet; status then
/// comes from the native timestamps alone.
fn no_lifecycle_mark(_: &str) -> Option<(AgentStatus, i64)> {
    None
}

fn main() -> ExitCode {
    let vars: Vec<(String, String)> = env::vars().collect();
    let observer = match ahap_config::parse(&vars).and_then(|c| ahap_config::observer(&c)) {
        Ok(observer) => observer,
        Err(error) => {
            eprintln!("herder_zcode_ahap: {error}");
            return ExitCode::FAILURE;
        }
    };
    match observer.serve(no_lifecycle_mark) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("herder_zcode_ahap: {error}");
            ExitCode::FAILURE
        }
    }
}
