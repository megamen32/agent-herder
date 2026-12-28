//! Owner-scoped project integration and Git worktree reads.

use super::super::{decode, required, Error, Result};
use serde::Deserialize;
use serde_json::{json, Value};

/// Owner-scoped Git reporting; the bridge is the sole release lease authority.
#[cfg(unix)]
pub fn project_integration(
    args: Value,
    allowed_root: &std::path::Path,
    bridge_config: Option<&std::path::Path>,
    fleet_audit: Option<&Value>,
) -> Result<Value> {
    use crate::application::project_release_bridge::{Bridge, BridgeAction, BridgeRequest};
    use std::path::Path;

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct ProjectRequest {
        action: String,
        cwd: String,
        target: Option<String>,
    }
    let input: ProjectRequest = decode(args)?;
    let cwd = Path::new(&input.cwd)
        .canonicalize()
        .map_err(|_| Error("workspace_unavailable"))?;
    let root = git_common_dir(allowed_root)?;
    if !cwd.starts_with(allowed_root) || git_common_dir(&cwd)? != root {
        return Err(Error("workspace_grant_required"));
    }
    match input.action.as_str() {
        "status" => {
            let occupancy = bridge_config
                .and_then(|config| Bridge::open(config).ok())
                .and_then(|mut bridge| {
                    bridge
                        .handle(BridgeRequest {
                            action: BridgeAction::Status,
                            project: Some(root.clone()),
                            owner: None,
                            ttl_seconds: None,
                            token: None,
                            fence: None,
                            deployment_target: None,
                            cleanup: false,
                        })
                        .ok()
                });
            Ok(json!({"project":root,"release":occupancy,"partial":occupancy.is_none()}))
        }
        "inventory" => {
            let target = required(input.target.as_deref().unwrap_or("main"), 512)?;
            worktrees(&cwd, &root, target, fleet_audit)
        }
        _ => Err(Error("unsupported_action")),
    }
}

#[cfg(unix)]
pub(super) fn git(cwd: &std::path::Path, args: &[&str]) -> Result<std::process::Output> {
    std::process::Command::new("git")
        .arg("--no-optional-locks")
        .arg("-C")
        .arg(cwd)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .map_err(|_| Error("git_unavailable"))
}

#[cfg(unix)]
pub(super) fn git_text(cwd: &std::path::Path, args: &[&str]) -> Result<String> {
    let output = git(cwd, args)?;
    if !output.status.success() {
        return Err(Error("git_unavailable"));
    }
    String::from_utf8(output.stdout).map_err(|_| Error("git_unavailable"))
}

#[cfg(unix)]
pub(super) fn git_common_dir(cwd: &std::path::Path) -> Result<std::path::PathBuf> {
    let dir = git_text(
        cwd,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    std::path::Path::new(dir.strip_suffix('\n').unwrap_or(&dir))
        .canonicalize()
        .map_err(|_| Error("git_unavailable"))
}

#[cfg(unix)]
pub(super) fn worktrees(
    cwd: &std::path::Path,
    project: &std::path::Path,
    target: &str,
    fleet_audit: Option<&Value>,
) -> Result<Value> {
    use std::path::Path;

    let target_head = git_text(
        cwd,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{target}^{{commit}}"),
        ],
    )?;
    let target_head = target_head.trim();
    let listing = git_text(cwd, &["worktree", "list", "--porcelain"])?;
    let mut rows = Vec::new();
    let mut partial = fleet_audit.is_none();
    for fields in listing.split("\n\n").filter(|row| !row.is_empty()) {
        let mut row = json!({"path":null,"head":null,"branch":null,"primary":rows.is_empty(),
            "detached":false,"bare":false,"locked":false,"prunable":false,"dirty":null,"unmerged":null});
        for field in fields.lines() {
            let (name, value) = field.split_once(' ').unwrap_or((field, ""));
            match name {
                "worktree" => {
                    row["path"] = json!(crate::adapters::worker_accounts::decode_worktree_path(
                        value
                    )
                    .map_err(|_| Error("git_unavailable"))?
                    .to_string_lossy())
                }
                "HEAD" => row["head"] = json!(value),
                "branch" => row["branch"] = json!(value),
                "detached" | "bare" | "locked" | "prunable" => row[name] = json!(true),
                _ => {}
            }
        }
        if row["bare"] == false && row["prunable"] == false {
            let inspect = || -> Result<(bool, bool)> {
                let tree = Path::new(
                    row["path"]
                        .as_str()
                        .ok_or(Error("worktree_inspection_failed"))?,
                );
                if git_common_dir(tree)? != project {
                    return Err(Error("worktree_inspection_failed"));
                }
                let status = git(
                    tree,
                    &[
                        "status",
                        "--porcelain=v1",
                        "-z",
                        "--untracked-files=all",
                        "--ignored=matching",
                    ],
                )?;
                if !status.status.success() {
                    return Err(Error("worktree_inspection_failed"));
                }
                let head = row["head"]
                    .as_str()
                    .ok_or(Error("worktree_inspection_failed"))?;
                let unmerged = match git(cwd, &["merge-base", "--is-ancestor", head, target_head])?
                    .status
                    .code()
                {
                    Some(0) => false,
                    Some(1) => true,
                    _ => return Err(Error("worktree_inspection_failed")),
                };
                Ok((!status.stdout.is_empty(), unmerged))
            };
            match inspect() {
                Ok((dirty, unmerged)) => {
                    row["dirty"] = json!(dirty);
                    row["unmerged"] = json!(unmerged);
                }
                Err(_) => {
                    row["inspectionError"] = json!("worktree_inspection_failed");
                    partial = true;
                }
            }
        }
        rows.push(row);
    }
    Ok(
        json!({"project":project,"target":target,"targetHead":target_head,"worktrees":rows,
        "fleetAudit":fleet_audit,"partial":partial}),
    )
}
