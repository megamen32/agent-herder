//! OpenCode worker-account configuration and synchronization.
use crate::application::{
    coordination::{
        channel_store::ChannelStore,
        hand_out::known_projects,
        worker_models::{file, WorkerModels},
    },
    router_quota::path,
};
use jsonc_parser::cst::{CstInputValue as Input, CstObject, CstRootNode};
use serde_json::{json, Value};
use std::{
    fs, io,
    path::{Path, PathBuf},
    process::Command,
};

mod config;
mod decide;
mod sync;
mod worktrees;

use config::*;
use decide::*;
use sync::*;
pub(crate) use worktrees::decode_worktree_path;
use worktrees::*;

fn update(store: &ChannelStore, models: &WorkerModels) -> Option<String> {
    if models.accounts.is_empty() {
        return None;
    }
    let global =
        path("OPENCODE_CONFIG_DIR", ".config/opencode", "opencode.jsonc").unwrap_or_default();
    sync::sync(
        &global,
        models,
        &known_projects(store, models).unwrap_or_default(),
    )
}

pub fn initialize(store: &ChannelStore) -> io::Result<()> {
    let (models, error) = file::read(store);
    if let Some(problem) = error.or_else(|| update(store, &models)) {
        return Err(io::Error::other(problem));
    }
    Ok(())
}

pub fn refresh(store: &ChannelStore) -> Option<String> {
    let (models, error) = file::read(store);
    error.or_else(|| update(store, &models))
}

pub fn save(
    store: &ChannelStore,
    models: WorkerModels,
) -> io::Result<(WorkerModels, Option<String>)> {
    let (previous, _) = file::read(store);
    let models = file::write(store, models)?;
    // tidy drops a project when its account was the last custom setting.
    let mut pending = models.clone();
    for (topic, mut project) in previous.projects {
        if project.account.take().is_some() {
            pending.projects.entry(topic).or_insert(project);
        }
    }
    let problem = update(store, &pending);
    Ok((models, problem))
}

#[cfg(test)]
mod tests;
