//! Trusted-launcher entry point. The Codex subprocess never inherits this stdin.
#[cfg(target_os = "linux")]
fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    use herder::adapters::codex::isolated_worker::{
        DraftRequest, IsolatedWorker, MAX_DRAFT_INPUT_BYTES,
    };
    use std::{io::Read, path::Path, time::Duration};

    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let [executable, model] = args.as_slice() else {
        return Err("usage: herder-pr-worker CODEX_ELF MODEL < draft.json".into());
    };
    let endpoint = std::env::var("HERDER_PR_WORKER_MODEL_URL")?;
    let mut input = Vec::new();
    std::io::stdin()
        .take(MAX_DRAFT_INPUT_BYTES + 1)
        .read_to_end(&mut input)?;
    if input.len() as u64 > MAX_DRAFT_INPUT_BYTES {
        return Err("draft exceeds the worker input bound".into());
    }
    let DraftRequest {
        parent_network,
        prompt,
        gate,
        files,
    } = serde_json::from_slice(&input)?;
    drop(input);
    let patch = IsolatedWorker::open(
        Path::new(executable),
        &parent_network,
        &endpoint,
        model.to_str().ok_or("invalid model")?,
        files,
    )?
    .draft_with_gate(&prompt, Duration::from_secs(540), &gate)?;
    serde_json::to_writer(std::io::stdout().lock(), &patch)?;
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn main() -> Result<(), &'static str> {
    Err("isolated repair requires the Linux native launcher")
}
