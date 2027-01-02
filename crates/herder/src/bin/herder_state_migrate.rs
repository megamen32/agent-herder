#[path = "../application/migration/mod.rs"]
mod migration;

use std::{env, path::Path, process::ExitCode};
fn main() -> ExitCode {
    if herder::wire_versions::version_requested(std::env::args_os().skip(1)) {
        println!("{}", herder::VERSION);
        return ExitCode::SUCCESS;
    }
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
            return upgrade_search_report(Path::new(profile));
        }
        [command, flag, profile]
            if command == "close-stale-outbox" && flag == "--trusted-owner-profile" =>
        {
            close_stale_outbox(Path::new(profile), false)
        }
        [command, flag, profile, apply]
            if command == "close-stale-outbox"
                && flag == "--trusted-owner-profile"
                && apply == "--apply" =>
        {
            close_stale_outbox(Path::new(profile), true)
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

/// The upgrade names the step that failed and the cause behind it.
fn upgrade_search_report(profile: &Path) -> ExitCode {
    match upgrade_search(profile) {
        Ok(report) => {
            println!("{report}");
            ExitCode::SUCCESS
        }
        Err((step, cause)) => {
            eprintln!("{}", serde_json::json!({"error":step,"detail":cause}));
            ExitCode::from(2)
        }
    }
}

type UpgradeFailure = (&'static str, String);

/// This explicit maintenance command is separate from all session read paths.
/// The trusted profile selects an existing authority; its generation and both
/// pinned file identities are rechecked before a schema upgrade is attempted.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn upgrade_search(profile: &Path) -> Result<serde_json::Value, UpgradeFailure> {
    use herder::application::scoped_stop::ScopedAuthority;
    use rusqlite::{Connection, OpenFlags};
    use serde::Deserialize;
    use std::{fs, path::PathBuf, time::Duration};

    fn failed(step: &'static str, cause: &dyn std::fmt::Debug) -> UpgradeFailure {
        (step, format!("{cause:?}"))
    }

    #[derive(Deserialize)]
    struct SearchProfile {
        database: PathBuf,
        gate: PathBuf,
        generation: String,
    }

    let profile: SearchProfile =
        serde_json::from_slice(&fs::read(profile).map_err(|e| failed("profile_unavailable", &e))?)
            .map_err(|e| failed("invalid_profile", &e))?;
    let authority =
        ScopedAuthority::new(profile.database.clone(), profile.gate, profile.generation)
            .map_err(|e| failed("invalid_authority", &e))?;
    let (gate, writer) = authority
        .lock_bounded(Duration::from_secs(5))
        .map_err(|e| failed("authority_unavailable", &e))?;
    let read = Connection::open_with_flags(&profile.database, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|e| failed("authority_unavailable", &e))?;
    let version: i32 = read
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .map_err(|e| failed("authority_unavailable", &e))?;
    drop(read);
    match version {
        4 => {
            writer
                .migrate_search_v5(&gate)
                .map_err(|e| failed("search_migration_failed", &e))?;
            // Reopen through the exact-schema validator before reporting success.
            herder::store::Writer::open_file(&profile.database)
                .map_err(|e| failed("search_migration_verification_failed", &e))?;
            Ok(serde_json::json!({"schema_version":5,"previous_version":4,"changed":true}))
        }
        5 => Ok(serde_json::json!({"schema_version":5,"previous_version":5,"changed":false})),
        other => Err(("search_migration_requires_v4", format!("the store has schema {other}"))),
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn upgrade_search(_profile: &Path) -> Result<serde_json::Value, UpgradeFailure> {
    Err(("search_migration_unsupported_platform", String::new()))
}

/// Dry-run by default. `--apply` closes stale callback outbox rows under the
/// write gate, through the settings writer and its compare-and-set. A row that a
/// concurrent writer changed is re-read and re-decided, not skipped blindly.
/// Rerunning finds nothing new to close.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn close_stale_outbox(profile: &Path, apply: bool) -> Result<serde_json::Value, &'static str> {
    use herder::application::{
        completion::{ApplyPolicy, StalePolicy, apply_plan, plan_stale, read_rows, stale_report},
        scoped_stop::ScopedAuthority,
    };
    use std::{
        fs,
        time::{Duration, SystemTime, UNIX_EPOCH},
    };

    let profile: TrustedProfile =
        serde_json::from_slice(&fs::read(profile).map_err(|_| "profile_unavailable")?)
            .map_err(|_| "invalid_profile")?;
    let now = u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| "clock_unavailable")?
            .as_millis(),
    )
    .map_err(|_| "clock_unavailable")?;
    let policy = StalePolicy::default();
    let apply_policy = ApplyPolicy::default();
    let authority =
        ScopedAuthority::new(profile.database.clone(), profile.gate, profile.generation)
            .map_err(|_| "invalid_authority")?;
    if apply {
        let (_gate, mut writer) = authority
            .lock_bounded(Duration::from_secs(5))
            .map_err(|_| "authority_unavailable")?;
        let rows = read_rows(&writer).map_err(|_| "outbox_unavailable")?;
        let plan = plan_stale(&rows, now, &policy);
        let tally = apply_plan(&mut writer, &plan, now, &policy, &apply_policy);
        Ok(stale_report(&plan, Some(&tally)))
    } else {
        let writer = authority
            .read_snapshot()
            .map_err(|_| "authority_unavailable")?;
        let rows = read_rows(&writer).map_err(|_| "outbox_unavailable")?;
        Ok(stale_report(&plan_stale(&rows, now, &policy), None))
    }
}

#[derive(serde::Deserialize)]
struct TrustedProfile {
    database: std::path::PathBuf,
    gate: std::path::PathBuf,
    generation: String,
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn close_stale_outbox(_profile: &Path, _apply: bool) -> Result<serde_json::Value, &'static str> {
    Err("outbox_maintenance_unsupported_platform")
}
