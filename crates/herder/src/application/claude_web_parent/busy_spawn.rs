use std::{
    process::{Child, Command},
    time::Duration,
};

/// A fork in another thread can briefly hold a just-written executable open for
/// writing (ETXTBSY); that is transient, so retry a few times before giving up.
pub(super) fn spawn_retrying_busy(command: &mut Command) -> std::io::Result<Child> {
    let mut attempt = 0;
    loop {
        match command.spawn() {
            Err(error) if busy_is_retryable(error.kind(), attempt) => {
                attempt += 1;
                std::thread::sleep(Duration::from_millis(20 * attempt as u64));
            }
            result => return result,
        }
    }
}

fn busy_is_retryable(kind: std::io::ErrorKind, attempt: u32) -> bool {
    kind == std::io::ErrorKind::ExecutableFileBusy && attempt < 5
}

#[test]
fn only_a_busy_executable_is_retried_and_only_a_few_times() {
    use std::io::ErrorKind::{ExecutableFileBusy, NotFound};
    assert!(busy_is_retryable(ExecutableFileBusy, 0));
    assert!(busy_is_retryable(ExecutableFileBusy, 4));
    assert!(!busy_is_retryable(ExecutableFileBusy, 5));
    assert!(!busy_is_retryable(NotFound, 0));
}
