//! External ZCode AHAP over stdio: read the environment once, then serve the
//! observer reads and, when the lease contract is present, the Writer methods on
//! the same loop. Without the contract the process serves reads only (fail open).
use herder::adapters::ahap_contract::AgentStatus;
use herder::adapters::zcode::ahap_config;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use herder::adapters::zcode::{cold_read::ColdQueue, human_stop, write_serve};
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
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let result = {
        let mut observer = observer;
        // The hold is the TS human-stop store file, read on every send check. An unreadable
        // file refuses the send; it never allows one.
        let hold = human_stop::source(config.human_stop_store.clone());
        let writes = match write_serve::Writes::open(&config, observer.instance.clone(), Some(hold)) {
            Ok(writes) => Some(writes),
            Err(reason) => {
                eprintln!("herder_zcode_ahap: writes disabled, reads only: {reason}");
                None
            }
        };
        // The cold read and its continuation capability are declared only by the process that
        // also serves the cold Queue handoff, i.e. one with writes. The hold is read per check.
        if writes.is_some() {
            let path = config.human_stop_store.clone();
            observer.cold_queue = Some(ColdQueue {
                held: Box::new(move |id: &str| human_stop::source(path.clone())(id).ok()),
            });
        }
        observer.serve_with(writes.as_ref(), no_lifecycle_mark)
    };
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let result = {
        eprintln!("herder_zcode_ahap: local writer authority unavailable, serving observer reads only");
        observer.serve(no_lifecycle_mark)
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("herder_zcode_ahap: {error}");
            ExitCode::FAILURE
        }
    }
}
