//! Reads processes of macOS. `ps` sees the CPU of everyone; disk, folder and
//! arguments are given only for processes of the same user. Effects only.

use crate::classify::{session_of, Facts};
use crate::delta::{Disk, Snapshot};
use crate::parse;
use std::ffi::CStr;
use std::mem::{size_of, MaybeUninit};
use std::process::Command;

#[derive(Default)]
pub struct Host;

fn disk(pid: i32) -> Option<Disk> {
    let mut info = MaybeUninit::<libc::rusage_info_v4>::zeroed();
    // SAFETY: the buffer has the type this flavor fills.
    let ok = unsafe { libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V4, info.as_mut_ptr().cast()) } == 0;
    // SAFETY: zeroed is valid for this plain struct, and the call succeeded.
    ok.then(|| unsafe { info.assume_init() })
        .map(|i| Disk { read: i.ri_diskio_bytesread, written: i.ri_diskio_byteswritten })
}

fn cwd(pid: i32) -> Option<String> {
    let mut info = MaybeUninit::<libc::proc_vnodepathinfo>::zeroed();
    let size = size_of::<libc::proc_vnodepathinfo>() as libc::c_int;
    // SAFETY: the buffer is as large as the size passed.
    let got = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDVNODEPATHINFO, 0, info.as_mut_ptr().cast(), size) };
    if got != size {
        return None;
    }
    // SAFETY: the kernel filled the struct; the path ends with a zero byte.
    let path = unsafe { CStr::from_ptr(info.assume_init_ref().pvi_cdir.vip_path.as_ptr().cast()) };
    Some(path.to_string_lossy().into_owned())
}

fn procargs(pid: i32) -> Option<Vec<u8>> {
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
    let mut size = 1usize << 20;
    let mut buf = vec![0u8; size];
    // SAFETY: the buffer is `size` bytes long, and the kernel writes back how much it used.
    let ok = unsafe { libc::sysctl(mib.as_mut_ptr(), 3, buf.as_mut_ptr().cast(), &mut size, std::ptr::null_mut(), 0) } == 0;
    buf.truncate(size);
    ok.then_some(buf)
}

impl Host {
    pub fn snapshot(&self) -> Snapshot {
        let out = Command::new("/bin/ps")
            .args(["-axo", "pid=,ppid=,rss=,time=,lstart=,comm="])
            .env("LC_ALL", "C")
            .output();
        let text = out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
        text.lines()
            .filter_map(parse::ps_line)
            .map(|(pid, mut p)| {
                p.disk = disk(pid);
                (pid, p)
            })
            .collect()
    }

    pub fn busy_us(&self) -> Option<u64> {
        None
    }

    pub fn facts(&mut self, pid: i32, comm: &str, _ppid: i32) -> Facts {
        let (args, env) = procargs(pid).and_then(|b| parse::procargs2(&b)).unwrap_or_default();
        let session = session_of(&parse::session_env(env.iter().map(Vec::as_slice)), &args);
        let args = if args.is_empty() { vec![comm.to_string()] } else { args };
        // The path in `comm` names the app even when the process renamed itself.
        let args = if comm.contains(".app/") { vec![comm.to_string()] } else { args };
        let comm = comm.rsplit('/').next().unwrap_or(comm).to_string();
        Facts { comm, args, cwd: cwd(pid).unwrap_or_default(), session, ..Facts::default() }
    }
}
