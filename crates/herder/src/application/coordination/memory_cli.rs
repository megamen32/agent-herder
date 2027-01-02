//! Offline memory subcommands in the existing fleet executables.
use super::{memory_files, memory_import};

const PROFILES: [&str; 3] = [".claude", ".claude-rc", ".claude-rc2"];

fn home() -> io::Result<std::path::PathBuf> {
    std::env::home_dir()
        .filter(|path| path.is_absolute())
        .ok_or_else(|| io::Error::other("an absolute home directory is required"))
}

mod install;
mod link;
use std::{
    ffi::OsString,
    io::{self, Write},
    path::Path,
    time::Instant,
};

enum Command<'a> {
    Brief(&'a Path),
    Import(&'a Path),
    Link(&'a Path),
    Install,
    Undo,
}

fn parse(args: &[OsString]) -> io::Result<Command<'_>> {
    match args {
        [verb, flag, path] if verb == "brief" && flag == "--cwd" => {
            Ok(Command::Brief(Path::new(path)))
        }
        [verb, flag, path] if verb == "import-legacy" && flag == "--channels" => {
            Ok(Command::Import(Path::new(path)))
        }
        [verb, flag, path] if verb == "link" && flag == "--cwd" => {
            Ok(Command::Link(Path::new(path)))
        }
        [verb] if verb == "install" => Ok(Command::Install),
        [verb, flag] if verb == "install" && flag == "--undo" => Ok(Command::Undo),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "usage: memory brief --cwd DIR | memory import-legacy --channels DIR | \
             memory link --cwd DIR | memory install [--undo]",
        )),
    }
}

/// The same brief as the CLI. For Claude, first try linking the active
/// profile, and let its native loader supply the project index if linked.
pub(in crate::application) fn session_brief(
    cwd: &Path,
    claude_profile: Option<&Path>,
    deadline: Instant,
) -> io::Result<String> {
    let root = memory_files::root()?;
    session_brief_in(&root, cwd, claude_profile, deadline)
}

fn session_brief_in(
    root: &Path,
    cwd: &Path,
    claude_profile: Option<&Path>,
    deadline: Instant,
) -> io::Result<String> {
    let checkout = memory_files::Checkout::resolve(cwd)?;
    let common_only = match claude_profile {
        Some(profile) => link::LinkPlan::prepare(root, &checkout)?.apply(
            root,
            &checkout,
            profile,
            Some(deadline),
            &mut io::sink(),
        )?,
        None => false,
    };
    let brief = memory_files::brief_in(root, &checkout.project, common_only, 8000)?;
    if Instant::now() >= deadline {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "memory brief timed out",
        ));
    }
    Ok(brief)
}

pub fn run(mut args: impl Iterator<Item = OsString>) -> Option<io::Result<()>> {
    if args.next()? != "memory" {
        return None;
    }
    Some((|| {
        let args: Vec<_> = args.collect();
        let mut stdout = io::stdout().lock();
        match parse(&args)? {
            Command::Brief(cwd) => stdout.write_all(memory_files::brief(cwd, 8000)?.as_bytes()),
            Command::Import(channels) => {
                let [project, common] = memory_import::run(channels)?;
                writeln!(stdout, "Imported files: project={project}, common={common}")
            }
            Command::Link(cwd) => link::run(cwd, &mut stdout),
            Command::Install => install::run(false, &mut stdout),
            Command::Undo => install::run(true, &mut stdout),
        }
    })())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_only_supported_exact_offline_commands() {
        let args = |input: &[&str]| input.iter().map(OsString::from).collect::<Vec<_>>();
        assert!(matches!(parse(&args(&["brief", "--cwd", "/work/sample"])),
            Ok(Command::Brief(path)) if path == Path::new("/work/sample")));
        assert!(
            matches!(parse(&args(&["import-legacy", "--channels", "/example/channels"])),
            Ok(Command::Import(path)) if path == Path::new("/example/channels"))
        );
        assert!(matches!(parse(&args(&["link", "--cwd", "."])),
            Ok(Command::Link(path)) if path == Path::new(".")));
        assert!(matches!(parse(&args(&["install"])), Ok(Command::Install)));
        assert!(matches!(
            parse(&args(&["install", "--undo"])),
            Ok(Command::Undo)
        ));
        assert!(parse(&args(&["brief", "--cwd"])).is_err());
        assert!(parse(&args(&["brief", "--cwd", ".", "extra"])).is_err());
    }

    #[test]
    fn session_brief_uses_the_worktrees_project_and_defers_to_claudes_links() {
        use std::{fs, process::Command, time::Duration};

        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let main = base.join("main-checkout");
        let worktree = base.join("unrelated-worktree-name");
        let profile = base.join("custom-claude-profile");
        let root = base.join("memory");
        fs::create_dir(&main).unwrap();
        let git = |args: &[&str]| {
            let output = Command::new("git")
                .arg("-C")
                .arg(&main)
                .args([
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=t@example.invalid",
                    "-c",
                    "commit.gpgSign=false",
                ])
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "{args:?}: {:?}", output.stderr);
        };
        git(&["init", "-q"]);
        git(&["commit", "-qm", "test", "--allow-empty"]);
        git(&[
            "remote",
            "add",
            "origin",
            "https://example.invalid/team/sample.git",
        ]);
        git(&["worktree", "add", "--detach", worktree.to_str().unwrap()]);
        for (folder, line) in [
            ("sample", "- [Bell](bell.md): the bell is Glass Finch"),
            ("common", "- [Clock](clock.md): the clock is Copper Fern"),
        ] {
            let dir = root.join(folder);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("MEMORY.md"), line).unwrap();
        }

        let brief = |profile: Option<&Path>| {
            session_brief_in(
                &root,
                &worktree,
                profile,
                Instant::now() + Duration::from_secs(10),
            )
            .unwrap()
        };
        let codex = brief(None);
        assert!(
            codex.contains("Glass Finch") && codex.contains("Copper Fern"),
            "{codex}"
        );
        assert!(!profile.exists());
        assert_eq!(brief(Some(&profile)), codex);
        let claude = brief(Some(&profile));
        assert!(
            claude.contains("Copper Fern") && !claude.contains("Glass Finch"),
            "{claude}"
        );
        assert_eq!(brief(Some(&profile)), claude);
        let directories: Vec<_> = fs::read_dir(profile.join("projects"))
            .unwrap()
            .map(|entry| entry.unwrap().path().join("memory"))
            .collect();
        assert_eq!(directories.len(), 2);
        for dir in &directories {
            assert_eq!(fs::read_link(dir).unwrap(), root.join("sample"));
        }

        // A pre-existing local memory is kept, so the hook supplies the project brief.
        let local = &directories[0];
        fs::remove_file(local).unwrap();
        fs::create_dir(local).unwrap();
        fs::write(local.join("MEMORY.md"), "local note").unwrap();
        assert_eq!(brief(Some(&profile)), codex);
        assert_eq!(
            fs::read_to_string(local.join("MEMORY.md")).unwrap(),
            "local note"
        );
    }
}
