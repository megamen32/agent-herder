//! How many heaps glibc may keep for one process.

/// glibc gives nearly every thread a heap of its own, up to eight per core, and
/// what a thread freed in one is seldom given back to the system or used by
/// another thread. `herder-http` has about 140 threads, and each of them parses
/// stores and chats of several MB now and then: on server-100 (88 cores) about
/// 130 heaps held 7.6 GB, nearly all of it freed.
pub const ARENAS: i32 = 8;

/// Effect: call it first in `main`, a heap that already exists stays.
/// `false` when this system has no such limit; nothing else changes then.
pub fn limit_arenas() -> bool {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: mallopt only changes a setting of the allocator, under its own lock.
    return unsafe { libc::mallopt(libc::M_ARENA_MAX, ARENAS) == 1 };
    #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
    false
}
