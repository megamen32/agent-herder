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
}
