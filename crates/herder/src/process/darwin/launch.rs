//! Darwin private launchd job: intent, plist rendering, and bootstrap.

use super::super::{
    ExecutionState, ExecutionStore,
    storage::{FileLock, WORKER_ENVIRONMENT_NAMES, atomic_json, open_private, read_json},
};
use super::ffi::*;
use super::launchctl::*;
use super::types::*;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct LaunchIntent {
    version: u32,
    execution_ref: String,
    worker_binary: PathBuf,
    domain: String,
    label: String,
    environment: BTreeMap<String, String>,
}
pub(super) fn xml(value: &str) -> io::Result<String> {
    if value
        .chars()
        .any(|c| c < ' ' && !matches!(c, '\t' | '\n' | '\r'))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid launchd plist string",
        ));
    }
    Ok(value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;"))
}
pub(super) fn string(value: &str) -> io::Result<String> {
    Ok(format!("<string>{}</string>", xml(value)?))
}
pub(super) fn path_string(path: &Path) -> io::Result<String> {
    path.to_str().map(str::to_owned).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "launchd paths must be valid UTF-8",
        )
    })
}
pub(super) fn plist(
    intent: &LaunchIntent,
    store: &ExecutionStore,
    directory: &Path,
) -> io::Result<Vec<u8>> {
    let arguments = [
        path_string(&intent.worker_binary)?,
        "--store".into(),
        path_string(store.root())?,
        "--execution".into(),
        intent.execution_ref.clone(),
    ];
    let mut value = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\"><dict>",
    );
    value.push_str(&format!(
        "<key>Label</key>{}<key>ProgramArguments</key><array>",
        string(&intent.label)?
    ));
    for arg in arguments {
        value.push_str(&string(&arg)?);
    }
    value.push_str("</array><key>RunAtLoad</key><true/><key>KeepAlive</key><false/><key>LaunchOnlyOnce</key><true/><key>AbandonProcessGroup</key><true/><key>ProcessType</key><string>Background</string><key>EnvironmentVariables</key><dict>");
    for (name, val) in &intent.environment {
        value.push_str(&format!("<key>{}</key>{}", xml(name)?, string(val)?));
    }
    for (name, val) in [(DOMAIN_ENV, &intent.domain), (LABEL_ENV, &intent.label)] {
        value.push_str(&format!("<key>{name}</key>{}", string(val)?));
    }
    value.push_str("</dict>");
    let log = path_string(&directory.join("supervisor.log"))?;
    value.push_str(&format!(
        "<key>StandardOutPath</key>{}<key>StandardErrorPath</key>{}</dict></plist>\n",
        string(&log)?,
        string(&log)?
    ));
    Ok(value.into_bytes())
}
pub(crate) fn launch_worker(
    store: &ExecutionStore,
    execution_ref: &str,
    worker_binary: &Path,
    _launch_guard: &FileLock,
) -> io::Result<()> {
    native_apis()?;
    process_info(std::process::id())?;
    task_counts(coalition_id(std::process::id())?)?;
    let directory = store.execution_directory(execution_ref)?;
    if store.load_record(execution_ref)?.state != ExecutionState::Prepared {
        return Ok(());
    }
    let intent_path = directory.join("launchd.json");
    let intent: LaunchIntent = match read_json(&intent_path) {
        Ok(intent) => intent,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let mut environment = BTreeMap::new();
            for name in WORKER_ENVIRONMENT_NAMES {
                if let Some(value) = std::env::var_os(name) {
                    environment.insert(
                        (*name).into(),
                        value.into_string().map_err(|_| {
                            io::Error::new(
                                io::ErrorKind::InvalidInput,
                                "launchd environment must be UTF-8",
                            )
                        })?,
                    );
                }
            }
            let intent = LaunchIntent {
                version: 1,
                execution_ref: execution_ref.into(),
                worker_binary: worker_binary.into(),
                domain: selected_domain()?,
                label: label(execution_ref),
                environment,
            };
            atomic_json(&intent_path, &intent)?;
            intent
        }
        Err(e) => return Err(e),
    };
    if intent.version != 1
        || intent.execution_ref != execution_ref
        || intent.worker_binary != worker_binary
        || !valid_domain(&intent.domain)
        || intent.label != label(execution_ref)
    {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "launchd intent does not match execution",
        ));
    }
    let plist_path = directory.join("launchd.plist");
    let bytes = plist(&intent, store, &directory)?;
    let mut file = open_private(&plist_path, true, false)?;
    file.set_len(0)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    fs::File::open(&directory)?.sync_all()?;
    open_private(&directory.join("supervisor.log"), true, true)?;
    let target = format!("{}/{}", intent.domain, intent.label);
    if launchctl(&["print", &target])?.status.success() {
        // A lost bootstrap acknowledgement cannot create or restart another job.
        return Ok(());
    }
    let result = launchctl(&["bootstrap", &intent.domain, &path_string(&plist_path)?])?;
    if !result.status.success() {
        // Bootstrap can lose its acknowledgement after admission. Check the
        // exact durable label, never retry by starting a second direct worker.
        if launchctl(&["print", &target])?.status.success() {
            return Ok(());
        }
        return Err(io::Error::other(
            "launchd did not admit the private execution job",
        ));
    }
    Ok(())
}
