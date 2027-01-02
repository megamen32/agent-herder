#[cfg(any(target_os = "linux", target_os = "macos"))]
fn main() {
    if herder::version_cli::print_if_requested() {
        return;
    }
    herder::process::worker_cli::worker_main();
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn main() {
    if herder::version_cli::print_if_requested() {
        return;
    }
    eprintln!("Herder process worker currently requires a verified Linux or macOS executor");
    std::process::exit(2);
}
