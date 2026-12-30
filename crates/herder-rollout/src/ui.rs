//! The web UI: one folder that nginx and herder read, a release per version, the link `current` to the served one, and
//! `retained/assets`, where a page opened before a rollout still finds its files. The folder belongs to the user who
//! rolls out. A failure leaves the UI that is there; it never undoes the rollout.
use crate::edge::{self, Place, Res};
use std::fs::{self, Permissions};
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};

/// The files a page loads from `/assets/`.
fn assets(html: &str) -> Vec<&str> {
    html.split(['"', '\'']).filter_map(|part| part.strip_prefix("/assets/")).collect()
}

/// What the page loads though it is not among the files.
fn lost<'a>(page: &'a str, files: &[String]) -> Vec<&'a str> {
    assets(page).into_iter().filter(|name| !files.iter().any(|file| file == name)).collect()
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

/// Makes the UI of `sha` the served one; `files` is the UI as CI built it.
pub fn publish(place: &Place, sha: &str, files: &Path) -> Res<()> {
    let current = edge::at(&place.ui, fs::read_link(place.ui.join("current")))?;
    match step(&edge::text(&current), sha, place.ui.join(sha).join("index.html").exists()) {
        Step::Nothing => return Ok(()),
        Step::Switch => {}
        Step::Install => install(files, &place.ui, sha)?,
    }
    switch(&place.ui, sha)
}

/// Laid out beside the releases and renamed, so a release that exists is a whole one.
fn install(files: &Path, ui: &Path, sha: &str) -> Res<()> {
    let built = listed(&files.join("assets"))?;
    let names: Vec<String> = built.iter().filter_map(|file| file.file_name()).map(|n| n.to_string_lossy().into()).collect();
    let lost = lost(&edge::read(&files.join("index.html"))?, &names).join(", ");
    if !lost.is_empty() {
        return Err(format!("the page needs {lost}, which CI did not build"));
    }
    let part = ui.join(format!(".part-{sha}"));
    let _ = fs::remove_dir_all(&part);
    folder(&part.join("assets"))?;
    folder(&part)?;
    // Beside the page lie the other files of the root: the manifest and the service worker of the installable app.
    let root = listed(files)?.into_iter().filter(|file| file.is_file());
    for file in built.into_iter().chain(root) {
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
        if !to.exists() {
            edge::at(&to, fs::hard_link(&file, &to))?;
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
    fn every_file_of_a_page_must_have_been_built() {
        let page = r#"<script src="/assets/a-1.js"></script><link href='/assets/b-2.css'><img src="/assets/c.png"><a href="https://x/assets/d.js">"#;
        assert_eq!(assets(page), ["a-1.js", "b-2.css", "c.png"]);
        assert!(lost(page, &["a-1.js".into(), "b-2.css".into(), "c.png".into()]).is_empty());
        assert_eq!(lost(page, &["b-2.css".into()]), ["a-1.js", "c.png"]);
    }

    /// The installable web app: the manifest and the service worker lie beside the page, not under `assets`.
    #[test]
    fn a_release_holds_the_files_beside_the_page() {
        let root = tempfile::tempdir().unwrap();
        let (files, ui) = (root.path().join("files"), root.path().join("ui"));
        fs::create_dir_all(files.join("assets")).unwrap();
        fs::create_dir_all(&ui).unwrap();
        for name in ["index.html", "questions-sw.js", "manifest.webmanifest", "assets/a-1.js"] {
            fs::write(files.join(name), "x").unwrap();
        }
        install(&files, &ui, "abc").unwrap();
        for name in ["index.html", "questions-sw.js", "manifest.webmanifest", "assets/a-1.js"] {
            assert!(ui.join("abc").join(name).is_file(), "{name} is missing");
        }
    }

    #[test]
    fn files_are_installed_once_and_the_current_version_is_left_alone() {
        assert_eq!(step("a", "a", true), Step::Nothing);
        assert_eq!(step("a", "b", true), Step::Switch);
        assert_eq!(step("a", "b", false), Step::Install);
    }
}
