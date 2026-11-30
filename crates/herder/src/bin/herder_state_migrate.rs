#[path = "../application/migration/mod.rs"]
mod migration;

use std::{env, path::Path, process::ExitCode};
fn main() -> ExitCode {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let result = match args.as_slice() {
        [command, flag, path] if command == "inventory" && flag == "--source" => {
            migration::inventory(Path::new(path))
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
