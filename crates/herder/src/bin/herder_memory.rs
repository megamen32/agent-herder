use std::path::PathBuf;

fn main() {
    let mut args = std::env::args().skip(1);
    if args.next().as_deref() != Some("memory") || args.next().as_deref() != Some("brief") {
        eprintln!("usage: herder memory brief --cwd DIR");
        std::process::exit(2);
    }
    let cwd = match (args.next().as_deref(), args.next()) {
        (Some("--cwd"), Some(path)) => PathBuf::from(path),
        _ => {
            eprintln!("usage: herder memory brief --cwd DIR");
            std::process::exit(2);
        }
    };
    print!(
        "{}",
        herder::application::coordination::memory_files::brief(&cwd, 8_000)
    );
}
