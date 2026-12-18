//! Local CLI entry points for the existing supervised process worker.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn worker_main() {
    let mut internal = std::env::args_os().skip(1);
    if internal.next().as_deref() == Some(std::ffi::OsStr::new("--isolated-child")) {
        let descriptor = internal
            .next()
            .and_then(|value| value.into_string().ok())
            .and_then(|value| value.parse::<std::os::fd::RawFd>().ok());
        let deadline = internal
            .next()
            .and_then(|value| value.into_string().ok())
            .and_then(|value| value.parse::<u64>().ok());
        let separator = internal.next();
        let result = match (descriptor, deadline, separator.as_deref()) {
            (Some(descriptor), Some(deadline), Some(value)) if descriptor >= 3 && value == "--" => {
                use std::os::fd::FromRawFd;
                // from_raw_fd requires an open descriptor. Validate both the
                // raw handle and its socket type before transferring ownership.
                let flags = unsafe { libc::fcntl(descriptor, libc::F_GETFD) };
                if flags < 0 {
                    std::process::exit(1);
                }
                let mut socket_type: libc::c_int = 0;
                let mut length = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
                if unsafe {
                    libc::getsockopt(
                        descriptor,
                        libc::SOL_SOCKET,
                        libc::SO_TYPE,
                        (&mut socket_type as *mut libc::c_int).cast(),
                        &mut length,
                    )
                } != 0
                    || socket_type != libc::SOCK_STREAM
                {
                    std::process::exit(1);
                }
                // This internal entry point owns the inherited descriptor;
                // there is no second Rust owner in the freshly exec'd process.
                let descriptor = unsafe { std::os::fd::OwnedFd::from_raw_fd(descriptor) };
                crate::process::run_isolated_child(
                    descriptor,
                    internal.collect(),
                    (deadline != 0).then_some(deadline),
                )
            }
            _ => Err(std::io::Error::other("invalid isolated helper invocation")),
        };
        // Guest stdin/stdout/stderr belong exclusively to the requested program.
        // A missing private receipt is reconciled by the outer existing worker.
        std::process::exit(if result.is_ok() { 0 } else { 1 });
    }
    let mut store = None;
    let mut execution = None;
    let mut remote_config = None;
    let mut config_sha256 = None;
    let mut request = None;
    let mut deadline_watchdog = false;
    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--remote-config") if remote_config.is_none() => {
                remote_config = args.next().map(std::path::PathBuf::from)
            }
            Some("--config-sha256") if config_sha256.is_none() => {
                config_sha256 = args.next().and_then(|v| v.into_string().ok())
            }
            Some("--request") if request.is_none() => {
                request = args.next().and_then(|v| v.into_string().ok())
            }
            Some("--deadline-watchdog") if !deadline_watchdog => deadline_watchdog = true,
            Some("--store") if store.is_none() => store = args.next().map(std::path::PathBuf::from),
            Some("--execution") if execution.is_none() => {
                execution = args.next().and_then(|v| v.into_string().ok())
            }
            _ => {
                eprintln!(
                    "usage: herder_process_worker --store ABSOLUTE_PATH --execution EXECUTION_REF"
                );
                std::process::exit(2);
            }
        }
    }
    if remote_config.is_some() || config_sha256.is_some() || request.is_some() {
        let result = (|| {
            if store.is_some() || execution.is_some() || deadline_watchdog {
                return Err(std::io::Error::other("invalid internal remote invocation"));
            }
            let config =
                remote_config.ok_or_else(|| std::io::Error::other("missing remote config"))?;
            let digest =
                config_sha256.ok_or_else(|| std::io::Error::other("missing config digest"))?;
            let request = request.ok_or_else(|| std::io::Error::other("missing remote request"))?;
            crate::process::remote_endpoint(&config, &digest, request.as_bytes())
        })();
        match result {
            Ok(response) => match serde_json::to_string(&response) {
                Ok(line) => println!("{line}"),
                Err(_) => std::process::exit(1),
            },
            Err(_) => {
                eprintln!("remote_process_endpoint_failed");
                std::process::exit(1);
            }
        }
        return;
    }
    let (Some(store), Some(execution)) = (store, execution) else {
        eprintln!("usage: herder_process_worker --store ABSOLUTE_PATH --execution EXECUTION_REF");
        std::process::exit(2);
    };
    let result = crate::process::ExecutionStore::from_existing_root(store).and_then(|store| {
        if deadline_watchdog {
            crate::process::run_deadline_watchdog(&store, &execution)?;
            return Ok(crate::process::WorkerOutcome::Completed);
        }
        let record = store.status(&execution)?.record;
        let mut hooks = crate::application::process_bindings::ProcessHooks::new(
            &store,
            &execution,
            &record.principal_ref,
        )?;
        crate::process::run_worker_with_hooks(&store, &execution, &mut hooks)
    });
    if let Err(error) = result {
        eprintln!("Herder execution worker failed: {error}");
        std::process::exit(1);
    }
}
/// Embedded worker mode in the owner binaries is local only. Remote worker
/// requests still require the standalone worker's existing contract.
pub fn is_local_worker_invocation() -> bool {
    std::env::args_os().nth(1).is_some_and(|flag| {
        flag == "--store" || flag == "--deadline-watchdog" || flag == "--isolated-child"
    })
}
