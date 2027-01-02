//! Which skills nobody needs and which only one project uses, counted from the chats.
//! The scan is read-only. The saved workflow uses a pure planner and calls the authorized
//! `extension_set` tool only after reading an owner's answer.
//! `herder-http --skill-review DAYS` reads a scan request and prints a [`Report`].
mod decide;
mod read;
mod uses;
mod workflow;

pub use workflow::workflow_step;

use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::Path};

const DAY_MS: i64 = 86_400_000;

#[derive(Deserialize)]
pub struct Request {
    pub now: i64,
    pub skills: Vec<Skill>,
    #[serde(default)]
    pub projects: Vec<Project>,
    /// Skills the owner wants to keep, each with the time until which nobody asks again.
    #[serde(default)]
    pub kept: BTreeMap<String, i64>,
}

#[derive(Clone, Default, Deserialize)]
pub struct Skill {
    pub name: String,
    #[serde(default)]
    pub harness: String,
    pub description: Option<String>,
    /// Its folder or its SKILL.md.
    pub source: Option<String>,
    pub pack: Option<String>,
    pub enabled: Option<bool>,
}

#[derive(Clone, Deserialize)]
pub struct Project {
    pub name: String,
    pub folder: String,
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub window: Window,
    pub read: Read,
    pub proposals: Vec<decide::Proposal>,
    pub kept: Vec<decide::Kept>,
}

#[derive(Clone, Copy, Debug, Serialize)]
pub struct Window {
    pub from: i64,
    pub to: i64,
}

/// Chats that opened a skill, per harness.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Read {
    pub opencode: usize,
    pub codex: usize,
    pub skipped_reviews: usize,
    pub failed: Vec<&'static str>,
}

fn window(now: i64, days: i64) -> Window {
    Window { from: now - days * DAY_MS, to: now }
}

pub fn run(input: &str, days: &str, home: &Path) -> Result<String, String> {
    let request = workflow::scan_input(input)?;
    let days = days.parse().ok().filter(|days| (1..=3650).contains(days)).ok_or("days: 1 to 3650")?;
    serde_json::to_string(&review(&request, days, home)).map_err(|error| error.to_string())
}

fn review(request: &Request, days: i64, home: &Path) -> Report {
    let window = window(request.now, days);
    let names = request.skills.iter().map(|skill| skill.name.clone()).collect();
    let look = read::Look { names: &names, window, projects: read::real_projects(&request.projects) };
    let opencode = read::opencode(&home.join(".local/share/opencode/opencode.db"), &look);
    let codex = read::codex(&home.join(".codex/sessions"), &look);
    let failed: Vec<_> = [("opencode", opencode.is_err()), ("codex", codex.is_err())]
        .into_iter()
        .filter_map(|(harness, failed)| failed.then_some(harness))
        .collect();
    let (opencode, codex) = (opencode.unwrap_or_default(), codex.unwrap_or_default());
    let (opencode_chats, codex_chats) = (uses::chats(&opencode), uses::chats(&codex));
    let opened: Vec<_> = opencode.into_iter().chain(codex).collect();
    let used = uses::count(&opened);
    let (proposals, kept) = decide::decide(&decide::Facts {
        request,
        days,
        uses: &used.skills,
        texts: &read::texts(&request.skills),
        failed: &failed,
        rules: &std::fs::read_to_string(home.join("AGENTS.md")).unwrap_or_default(),
    });
    Report {
        window,
        read: Read { opencode: opencode_chats, codex: codex_chats, skipped_reviews: used.reviews, failed },
        proposals,
        kept,
    }
}

#[cfg(test)]
mod tests;
