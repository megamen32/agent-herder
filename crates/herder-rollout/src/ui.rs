//! The web UI: one folder that nginx and herder read, a release per version, the link `current` to the served one, and
//! `retained/assets`, where a page opened before a rollout still finds its files. The folder belongs to the user who
//! rolls out. A failure leaves the UI that is there; it never undoes the rollout.
use crate::edge::{self, Place, Res};
use std::fs::{self, Permissions};
use std::io::ErrorKind;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};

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
    let current = edge::at(&place.ui, fs::read_link(place.ui.join("current")))?;
    let current = edge::text(&current);
    match step(&current, sha, release.exists()) {
        Step::Nothing => return Ok(()),
        Step::Switch => {}
        Step::Install => install(files, &place.ui, sha)?,
    }
    switch(&place.ui, sha)?;
    let served = edge::read(&place.ui.join("current/index.html"))?;
    let missing = unserved(&edge::read(&release.join("index.html"))?, &served).join(", ");
    if missing.is_empty() {
        return Ok(());
    }
    switch(&place.ui, &current)?;
    Err(format!("the served page does not load {missing}; switched back to {current}"))
}

/// Laid out beside the releases and renamed, so a release that exists is a whole one.
fn install(files: &Path, ui: &Path, sha: &str) -> Res<()> {
    let part = ui.join(format!(".part-{sha}"));
    let _ = fs::remove_dir_all(&part);
    folder(&part.join("assets"))?;
    folder(&part)?;
    for file in listed(&files.join("assets"))?.into_iter().chain([files.join("index.html")]) {
        let to = part.join(edge::at(&file, file.strip_prefix(files).map_err(std::io::Error::other))?);
        edge::at(&file, fs::copy(&file, &to))?;
        edge::at(&to, fs::set_permissions(&to, Permissions::from_mode(0o644)))?;
    }
    retain(ui, &part)?;
    edge::at(&part, fs::rename(&part, ui.join(sha)))
}

/// A folder that nginx, another user, can read.
fn folder(path: &Path) -> Res<()> {
    edge::at(path, fs::create_dir_all(path))?;
    edge::at(path, fs::set_permissions(path, Permissions::from_mode(0o755)))
}

fn listed(path: &Path) -> Res<Vec<PathBuf>> {
    Ok(edge::at(path, fs::read_dir(path))?.flatten().map(|file| file.path()).collect())
}

/// File names carry a hash of the content, so one that lies there already is the same file.
fn retain(ui: &Path, release: &Path) -> Res<()> {
    let kept = ui.join("retained/assets");
    folder(&kept)?;
    folder(&ui.join("retained"))?;
    for file in listed(&release.join("assets"))? {
        let to = kept.join(file.file_name().unwrap_or_default());
        match fs::hard_link(&file, &to) {
            Err(e) if e.kind() != ErrorKind::AlreadyExists => return edge::at(&to, Err(e)),
            _ => {}
        }
    }
    Ok(())
}

/// The new link replaces the old one in one step.
fn switch(ui: &Path, sha: &str) -> Res<()> {
    let part = ui.join(".part-current");
    let _ = fs::remove_file(&part);
    edge::at(&part, symlink(sha, &part))?;
    edge::at(&part, fs::rename(&part, ui.join("current")))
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
