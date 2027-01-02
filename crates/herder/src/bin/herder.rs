use herder::cli::ownership;

#[cfg(test)]
#[path = "herder/launcher_acceptance.rs"]
mod launcher_acceptance;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.split_first() {
        Some((command, rest)) if command == "reconcile-delivery" => {
            herder::cli::reconcile::execute(rest)
        }
        Some((command, rest)) if command == "launcher" => herder::cli::launcher::execute(rest),
        Some((command, rest)) if command == "ownership" => ownership::execute(rest),
        Some((command, rest)) if command == "merge-green" => herder::cli::merge_green::execute(rest),
        _ => Err("Использование: herder reconcile-delivery ... | launcher ... | ownership status|claim ... | merge-green release-members <json>".to_owned()),
    };
    match result {
        Ok(value) => println!(
            "{}",
            serde_json::to_string(&value).expect("JSON serialization")
        ),
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(2);
        }
    }
}
