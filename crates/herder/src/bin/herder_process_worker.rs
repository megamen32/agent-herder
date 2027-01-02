#[cfg(any(target_os = "linux", target_os = "macos"))]
fn main() {
    if herder::wire_versions::version_requested(std::env::args_os().skip(1)) {
        println!("{}", herder::VERSION);
        return;
    }
    herder::process::worker_cli::worker_main();
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn main() {
    eprintln!("Herder process worker currently requires a verified Linux or macOS executor");
    std::process::exit(2);
}
