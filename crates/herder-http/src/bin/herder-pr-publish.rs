use std::{io::Read, os::unix::fs::PermissionsExt, path::Path};

#[path = "herder_pr_publish/publisher.rs"]
mod publisher;
use publisher::{Change, Policy, Publisher, Result};

#[cfg(test)]
#[path = "herder_pr_publish/tests.rs"]
mod tests;

#[tokio::main]
async fn main() {
    if let Err(error) = run().await {
        eprintln!("herder-pr-publish: {error}");
        std::process::exit(1);
    }
}

async fn run() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let policy_file = args
        .next()
        .ok_or("usage: herder-pr-publish OWNER_POLICY.json < changes.json")?;
    if args.next().is_some() {
        return Err("expected one owner policy file".into());
    }
    let policy: Policy =
        serde_json::from_slice(&private_file(Path::new(&policy_file), 64 * 1024)?)?;
    let token = String::from_utf8(private_file(&policy.token_file, 4096)?)?;
    let mut input = Vec::new();
    const PATCH_LIMIT: u64 = 1024 * 1024;
    std::io::stdin()
        .take(PATCH_LIMIT + 1)
        .read_to_end(&mut input)?;
    if input.len() as u64 > PATCH_LIMIT {
        return Err("patch exceeds 1 MiB".into());
    }
    let changes: Vec<Change> = serde_json::from_slice(&input)?;
    let publisher = Publisher::new(
        policy,
        token.trim().to_owned(),
        "https://api.github.com".into(),
    )?;
    let receipt = publisher.publish(changes).await?;
    println!("{}", serde_json::to_string(&receipt)?);
    Ok(())
}

fn private_file(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let metadata = std::fs::symlink_metadata(path)?;
    if !path.is_absolute() || !metadata.is_file() || metadata.permissions().mode() & 0o077 != 0 {
        return Err(
            "owner policy and credential must be private regular files at absolute paths".into(),
        );
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(limit + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err("owner input file is too large".into());
    }
    Ok(bytes)
}
