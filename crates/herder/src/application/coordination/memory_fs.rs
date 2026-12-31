//! Descriptor-relative operations: swapping a project path cannot redirect a write.
use std::{
    ffi::{CStr, CString},
    fs::File,
    io::{self, Write},
    os::fd::{AsRawFd, FromRawFd},
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
};

pub(super) struct Dir(File);

impl Dir {
    pub(super) fn project(root: &Path, project: &str, create: bool) -> io::Result<Self> {
        if create {
            std::fs::create_dir_all(root)?;
        }
        let root = File::open(root)?;
        let name = CString::new(project)?;
        if create {
            // The configured root is trusted; its project children must be real directories.
            let result = unsafe { libc::mkdirat(root.as_raw_fd(), name.as_ptr(), 0o700) };
            if result < 0 {
                let error = io::Error::last_os_error();
                if error.kind() != io::ErrorKind::AlreadyExists {
                    return Err(error);
                }
            }
        }
        open_at(&root, &name, libc::O_RDONLY | libc::O_DIRECTORY).map(Self)
    }

    pub(super) fn read(&self, name: &str) -> io::Result<File> {
        let file = open_at(
            &self.0,
            CString::new(name)?.as_c_str(),
            libc::O_RDONLY | libc::O_NONBLOCK,
        )?;
        if !file.metadata()?.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "not a regular memory file",
            ));
        }
        Ok(file)
    }

    /// The lock file is never replaced. Locking MEMORY.md would lock a stale inode after rename.
    pub(super) fn lock(&self) -> io::Result<File> {
        let file = open_at(
            &self.0,
            c".memory.lock",
            libc::O_RDWR | libc::O_CREAT | libc::O_NONBLOCK,
        )?;
        if !file.metadata()?.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "not a regular memory lock",
            ));
        }
        file.lock()?;
        Ok(file)
    }

    pub(super) fn stage(&self, data: &[u8]) -> io::Result<Staged<'_>> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        loop {
            let name = CString::new(format!(
                ".herder-{}-{}.tmp",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ))?;
            match open_at(
                &self.0,
                &name,
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
            ) {
                Ok(mut file) => {
                    let staged = Staged {
                        dir: self,
                        name: Some(name),
                    };
                    file.write_all(data)?;
                    return Ok(staged);
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
    }

    pub(super) fn remove(&self, name: &str) -> io::Result<()> {
        self.unlink(&CString::new(name)?)
    }

    fn unlink(&self, name: &CString) -> io::Result<()> {
        // unlinkat removes a link itself, never its target.
        let result = unsafe { libc::unlinkat(self.0.as_raw_fd(), name.as_ptr(), 0) };
        if result < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }
}

fn open_at(dir: &File, name: &CStr, flags: libc::c_int) -> io::Result<File> {
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            name.as_ptr(),
            flags | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600 as libc::c_uint,
        )
    };
    if fd < 0 {
        Err(io::Error::last_os_error())
    } else {
        // The descriptor is new and owned by this File.
        Ok(unsafe { File::from_raw_fd(fd) })
    }
}

pub(super) struct Staged<'a> {
    dir: &'a Dir,
    name: Option<CString>,
}

impl Staged<'_> {
    pub(super) fn publish(mut self, name: &str) -> io::Result<()> {
        let dest = CString::new(name)?;
        let fd = self.dir.0.as_raw_fd();
        // A destination link, including one introduced after read, is not followed.
        let source = self.name.as_ref().expect("staged file");
        let result = unsafe { libc::renameat(fd, source.as_ptr(), fd, dest.as_ptr()) };
        if result < 0 {
            Err(io::Error::last_os_error())
        } else {
            self.name = None;
            Ok(())
        }
    }
}

impl Drop for Staged<'_> {
    fn drop(&mut self) {
        if let Some(name) = &self.name {
            let _ = self.dir.unlink(name);
        }
    }
}
