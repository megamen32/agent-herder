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
