#[path = "../application/migration/mod.rs"]
mod migration;

use std::{env, path::Path, process::ExitCode};
fn main() -> ExitCode {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let result = match args.as_slice() {
        [command, flag, path] if command == "inventory" && flag == "--source" => {
            migration::inventory(Path::new(path))
        }
        [command, flag, copy, profile_flag, profile]
            if command == "import-stops"
                && flag == "--copy"
                && profile_flag == "--trusted-owner-profile" =>
        {
            migration::holds::apply(Path::new(copy), Path::new(profile))
        }
        [command, flag, copy, profile_flag, profile]
            if command == "reverse-stops"
                && flag == "--copy"
                && profile_flag == "--trusted-owner-profile" =>
        {
            migration::holds::reverse(Path::new(copy), Path::new(profile))
        }
        [command, flag, copy, profile_flag, profile]
            if (command == "import-pending-receipts" || command == "reverse-pending-receipts")
                && flag == "--copy"
                && profile_flag == "--trusted-owner-profile" =>
        {
            migration::delivery::transfer(
                Path::new(copy),
                Path::new(profile),
                command == "reverse-pending-receipts",
            )
        }
        [command, flag, profile]
            if command == "upgrade-search" && flag == "--trusted-owner-profile" =>
        {
            upgrade_search(Path::new(profile))
        }
        _ => Err("expected_inventory_source"),
    };
    match result {
        Ok(report) => {
            println!("{report}");
            ExitCode::SUCCESS
        }
        Err(reason) => {
            eprintln!("{}", serde_json::json!({"error":reason}));
            ExitCode::from(2)
        }
    }
}

/// This explicit maintenance command is separate from all session read paths.
/// The trusted profile selects an existing authority; its generation and both
/// pinned file identities are rechecked before a schema upgrade is attempted.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn upgrade_search(profile: &Path) -> Result<serde_json::Value, &'static str> {
    use herder::application::scoped_stop::ScopedAuthority;
    use rusqlite::{Connection, OpenFlags};
    use serde::Deserialize;
    use std::{fs, path::PathBuf, time::Duration};

    #[derive(Deserialize)]
    struct SearchProfile {
        database: PathBuf,
        gate: PathBuf,
        generation: String,
    }

    let profile: SearchProfile =
        serde_json::from_slice(&fs::read(profile).map_err(|_| "profile_unavailable")?)
            .map_err(|_| "invalid_profile")?;
    let authority =
        ScopedAuthority::new(profile.database.clone(), profile.gate, profile.generation)
            .map_err(|_| "invalid_authority")?;
    let (gate, writer) = authority
        .lock_bounded(Duration::from_secs(5))
        .map_err(|_| "authority_unavailable")?;
    let read = Connection::open_with_flags(&profile.database, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|_| "authority_unavailable")?;
    let version: i32 = read
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .map_err(|_| "authority_unavailable")?;
    drop(read);
    match version {
        4 => {
            writer
                .migrate_search_v5(&gate)
                .map_err(|_| "search_migration_failed")?;
            // Reopen through the exact-schema validator before reporting success.
            herder::store::Writer::open_file(&profile.database)
                .map_err(|_| "search_migration_verification_failed")?;
            Ok(serde_json::json!({"schema_version":5,"previous_version":4,"changed":true}))
        }
        5 => Ok(serde_json::json!({"schema_version":5,"previous_version":5,"changed":false})),
        _ => Err("search_migration_requires_v4"),
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn upgrade_search(_profile: &Path) -> Result<serde_json::Value, &'static str> {
    Err("search_migration_unsupported_platform")
}
