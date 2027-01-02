//! Read a selected legacy Fast Agent home through the ordinary AHAP boundary.
use herder::adapters::{
    ahap_dispatch::{stdio, Call, Fault, Profile},
    fast_agent::archive,
};
use std::{io, path::PathBuf};

fn main() -> io::Result<()> {
    let home = std::env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".fast-agent")))
        .filter(|home| home.is_absolute() && home.is_dir())
        .ok_or(io::ErrorKind::InvalidInput)?;
    let host = std::env::var("AHAP_HOST_ID").unwrap_or_else(|_| "local".into());
    let methods = [
        "init",
        "listSessions",
        "getSession",
        "getSessionMessages",
        "listModels",
    ];
    let profile =
        Profile::new(archive::HARNESS, &methods).map_err(|_| io::ErrorKind::InvalidInput)?;
    stdio::serve(
        &profile,
        io::stdin().lock(),
        io::stdout().lock(),
        |call: &Call| {
            archive::call(&home, &host, call).map_err(|()| Fault {
                code: -32000,
                message: "Fast Agent archive unavailable",
                data: None,
            })
        },
    )
}
