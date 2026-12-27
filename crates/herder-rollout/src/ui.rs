//! The web UI: one folder that nginx and herder read, a release per version, and the pointer `current` that a
//! reviewed root script moves. A failure leaves the UI that is there; it never undoes the rollout.
use crate::edge::{self, Place, Res};
use std::path::Path;

const SWITCH: &str = "/usr/local/sbin/bezharness-dev-ui-switch";

/// The scripts and styles a page loads from `/assets/`.
fn assets(html: &str) -> Vec<&str> {
    let quoted = html.split(['"', '\'']);
    quoted.filter_map(|part| part.strip_prefix("/assets/")).filter(|f| f.ends_with(".js") || f.ends_with(".css")).collect()
}

/// What the served page does not load, though the published one does.
fn unserved<'a>(published: &'a str, served: &str) -> Vec<&'a str> {
    let served = assets(served);
    assets(published).into_iter().filter(|file| !served.contains(file)).collect()
}

#[derive(Debug, PartialEq)]
enum Step {
    Nothing,
    /// The files of this version lie there already.
    Switch,
    Install,
}

fn step(current: &str, sha: &str, installed: bool) -> Step {
    match (current == sha, installed) {
        (true, _) => Step::Nothing,
        (false, true) => Step::Switch,
        (false, false) => Step::Install,
    }
}

/// Makes the UI of `sha` the served one; `files` is the UI as CI built it. A mismatch is switched back.
pub fn publish(place: &Place, sha: &str, files: &Path) -> Res<()> {
    let release = place.ui.join(sha);
    let current = edge::at(&place.ui, std::fs::read_link(place.ui.join("current")))?;
    let current = edge::text(&current);
    match step(&current, sha, release.exists()) {
        Step::Nothing => return Ok(()),
        Step::Switch => {}
        Step::Install => install(files, &release)?,
    }
    switch(sha, &current)?;
    let served = edge::read(&place.ui.join("current/index.html"))?;
    let missing = unserved(&edge::read(&release.join("index.html"))?, &served).join(", ");
    if missing.is_empty() {
        return Ok(());
    }
    switch(&current, sha)?;
    Err(format!("the served page does not load {missing}; switched back to {current}"))
}

fn install(files: &Path, release: &Path) -> Res<()> {
    let folder = edge::text(&release.join("assets"));
    // The page first: without it nothing is installed that a later try would take for complete.
    let index = files.join("index.html");
    edge::read(&index)?;
    sudo(&["install", "-d", "-m", "755", &edge::text(release), &folder])?;
    let list = edge::at(files, std::fs::read_dir(files.join("assets")))?;
    let list: Vec<String> = list.flatten().map(|f| edge::text(&f.path())).collect();
    let words = ["install", "-m", "644"].into_iter().chain(list.iter().map(String::as_str)).chain([folder.as_str()]);
    sudo(&words.collect::<Vec<_>>())?;
    sudo(&["install", "-m", "644", &edge::text(&index), &edge::text(&release.join("index.html"))])
}

fn switch(sha: &str, from: &str) -> Res<()> {
    sudo(&[SWITCH, "--sha", sha, "--expect", from])
}

fn sudo(words: &[&str]) -> Res<()> {
    edge::run("sudo", &[&["-n"], words].concat()).map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_served_page_must_load_every_script_and_style_of_the_published_one() {
        let page = r#"<script src="/assets/a-1.js"></script><link href='/assets/b-2.css'><img src="/assets/c.png"><a href="https://x/assets/d.js">"#;
        assert_eq!(assets(page), ["a-1.js", "b-2.css"]);
        assert!(unserved(page, page).is_empty());
        assert_eq!(unserved(page, r#"<link href="/assets/b-2.css">"#), ["a-1.js"]);
    }

    #[test]
    fn files_are_installed_once_and_the_current_version_is_left_alone() {
        assert_eq!(step("a", "a", true), Step::Nothing);
        assert_eq!(step("a", "b", true), Step::Switch);
        assert_eq!(step("a", "b", false), Step::Install);
    }
}
