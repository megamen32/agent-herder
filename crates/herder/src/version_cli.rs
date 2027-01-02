//! A version probe must exit before config, stores, or a child process are opened.
use std::ffi::OsStr;

fn requested<T: AsRef<OsStr>>(mut args: impl Iterator<Item = T>) -> bool {
    args.next().is_some_and(|arg| arg.as_ref() == "--version") && args.next().is_none()
}

pub fn print_if_requested() -> bool {
    if !requested(std::env::args_os().skip(1)) {
        return false;
    }
    println!("{}", crate::VERSION);
    true
}

#[cfg(test)]
#[test]
fn the_probe_is_not_confused_with_a_subcommand_argument() {
    assert!(requested(["--version"].into_iter()));
    assert!(!requested(["run", "--version"].into_iter()));
    assert!(!requested(["--version", "run"].into_iter()));
    assert!(!requested(std::iter::empty::<&str>()));
}
