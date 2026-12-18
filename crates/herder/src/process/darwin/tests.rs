//! Darwin supervisor tests.

use super::ffi::*;
use std::process::Command;

#[test]
fn stale_generation_cannot_signal_an_owned_child() {
    let mut child = Command::new("/bin/sleep").arg("5").spawn().unwrap();
    let info = process_info(child.id()).unwrap();
    let mut token = [0_u32; 8];
    token[5] = child.id();
    token[7] = (info.unique.idversion as u32) ^ 0x0100_0000;
    assert_eq!(
        unsafe { (native_apis().unwrap().signal)(&token, libc::SIGTERM) },
        libc::ESRCH
    );
    assert!(child.try_wait().unwrap().is_none());
    token[7] = info.unique.idversion as u32;
    assert_eq!(
        unsafe { (native_apis().unwrap().signal)(&token, libc::SIGTERM) },
        0
    );
    use std::os::unix::process::ExitStatusExt;
    assert_eq!(child.wait().unwrap().signal(), Some(libc::SIGTERM));
}
