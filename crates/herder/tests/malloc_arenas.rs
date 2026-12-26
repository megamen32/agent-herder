//! The heaps of the real allocator. A test binary of its own: the limit is per
//! process, and heaps that other tests opened would be counted too.
#![cfg(all(target_os = "linux", target_env = "gnu"))]
use herder::process::arenas::{ARENAS, limit_arenas};
use std::sync::{Arc, Barrier};

const THREADS: usize = 100;

fn heaps() -> usize {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("malloc.xml");
    let name = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
    unsafe {
        let file = libc::fopen(name.as_ptr(), c"w".as_ptr());
        assert!(!file.is_null());
        assert_eq!(libc::malloc_info(0, file), 0);
        libc::fclose(file);
    }
    std::fs::read_to_string(path).unwrap().matches("<heap nr=").count()
}

#[test]
fn many_threads_share_a_few_heaps() {
    assert!(limit_arenas());
    let everyone_allocated = Arc::new(Barrier::new(THREADS + 1));
    let threads: Vec<_> = (0..THREADS).map(|n| {
        let everyone_allocated = everyone_allocated.clone();
        std::thread::spawn(move || {
            let kept: Vec<Vec<u8>> = (0..100).map(|size| vec![n as u8; 100 + size]).collect();
            everyone_allocated.wait();
            everyone_allocated.wait();
            kept.len()
        })
    }).collect();
    everyone_allocated.wait();
    let heaps = heaps();
    everyone_allocated.wait();
    for thread in threads { assert_eq!(thread.join().unwrap(), 100); }
    assert!(heaps <= ARENAS as usize, "{THREADS} threads opened {heaps} heaps");
}
