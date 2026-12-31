//! The hook process and manual migration share the installed herder binary.
pub async fn handle(raw_args: &[String]) -> Result<bool, Box<dyn std::error::Error>> {
    if raw_args.get(1).is_some_and(|flag| flag == "--hook-move") {
        use super::{Profile, migration};
        let profile = match raw_args.get(2).map(String::as_str) {
            Some("codex") => Profile::Codex,
            Some("claude") => Profile::Claude,
            _ => return Err("usage: herder-http --hook-move codex|claude [--undo]".into()),
        };
        let undo = match raw_args.get(3..).unwrap_or_default() {
            [] => false,
            [flag] if flag == "--undo" => true,
            _ => return Err("usage: herder-http --hook-move codex|claude [--undo]".into()),
        };
        println!("{}", migration::run(profile, undo).await?);
        return Ok(true);
    }
    if let [_, flag] = raw_args
        && flag == "--hook"
    {
        let input = std::io::read_to_string(std::io::stdin().lock())?;
        println!("{}", crate::application::harness_hook::run(&input).await);
        return Ok(true);
    }
    Ok(false)
}
