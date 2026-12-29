//! Test-only native proof of creation-time JOB_LIST + HANDLE_LIST, using the
//! existing Windows owner descriptor, anchored fixture paths and bounded pipe
//! writer. No production arbitrary executable/owner launch constructor.
use super::*;
use std::{
    ffi::OsString,
    fs::{File, OpenOptions},
    io::{Read, Write},
    os::windows::{ffi::OsStringExt, fs::{MetadataExt, OpenOptionsExt}},
    path::PathBuf, time::{Duration, Instant},
};

#[path = "../../windows_private_fs.rs"]
mod private_fs;
#[path = "../../adapters/codex/connection/windows_pipe.rs"]
mod pipe_writer;

const PROC_THREAD_ATTRIBUTE_HANDLE_LIST: usize = 0x0002_0002;
const STARTF_USESTDHANDLES: u32 = 0x100;
const CREATE_UNICODE_ENVIRONMENT: u32 = 0x400;
const FILE_FLAG_OVERLAPPED: u32 = 0x4000_0000;
const FILE_FLAG_FIRST_PIPE_INSTANCE: u32 = 0x0008_0000;
const PIPE_ACCESS_INBOUND: u32 = 1;
const PIPE_ACCESS_OUTBOUND: u32 = 2;
const PIPE_REJECT_REMOTE_CLIENTS: u32 = 8;
const GENERIC_READ: u32 = 0x8000_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;
const OPEN_EXISTING: u32 = 3;
const ERROR_PIPE_CONNECTED: i32 = 535;
const ERROR_IO_PENDING: i32 = 997;
const INVALID_HANDLE: Handle = (-1isize) as Handle;
const HANDLE_FLAG_INHERIT: u32 = 1;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
const INPUT: &[u8] = b"parent-message";
const OUTPUT: &str = "owned-child-stdout-marker";
const ERROR_OUTPUT: &str = "owned-child-stderr-marker";

#[repr(C)]
struct ConnectOverlapped {
    internal: usize, internal_high: usize, offset: u32, offset_high: u32, event: Handle,
}
#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateNamedPipeW(name: *const u16, open_mode: u32, pipe_mode: u32,
        max_instances: u32, output_size: u32, input_size: u32, default_timeout: u32,
        attributes: *const c_void) -> Handle;
    fn CreateFileW(name: *const u16, access: u32, share: u32, attr: *const c_void,
        creation: u32, flags: u32, template: Handle) -> Handle;
    fn ConnectNamedPipe(pipe: Handle, overlapped: *mut ConnectOverlapped) -> i32;
    fn GetNamedPipeClientProcessId(pipe: Handle, pid: *mut u32) -> i32;
    fn CreateEventW(attr: *const c_void, manual_reset: i32, initial: i32, name: *const u16) -> Handle;
    fn CancelIoEx(file: Handle, overlapped: *mut ConnectOverlapped) -> i32;
    fn GetOverlappedResult(file: Handle, overlapped: *mut ConnectOverlapped,
        written: *mut u32, wait: i32) -> i32;
    fn GetHandleInformation(handle: Handle, flags: *mut u32) -> i32;
    fn SetHandleInformation(handle: Handle, mask: u32, flags: u32) -> i32;
    fn CreateDirectoryW(path: *const u16, attrs: *const c_void) -> i32;
    fn GetFinalPathNameByHandleW(file: Handle, output: *mut u16, size: u32, flags: u32) -> u32;
    fn QueryFullProcessImageNameW(process: Handle, flags: u32, output: *mut u16, size: *mut u32) -> i32;
}
#[link(name = "bcrypt")]
unsafe extern "system" {
    fn BCryptGenRandom(algorithm: Handle, bytes: *mut u8, size: u32, flags: u32) -> i32;
}

fn nonce() -> io::Result<String> {
    let mut random = [0u8; 16];
    if unsafe { BCryptGenRandom(null_mut(), random.as_mut_ptr(), 16, 2) } != 0 {
        return Err(io::Error::other("fixture nonce unavailable"));
    }
    Ok(random.iter().map(|n| format!("{n:02x}")).collect())
}
fn wide_z(value: &OsStr) -> io::Result<Vec<u16>> {
    let mut data = wide(value)?;
    data.push(0);
    Ok(data)
}
fn owned(raw: Handle) -> io::Result<OwnedHandle> {
    if raw.is_null() || raw == INVALID_HANDLE { return Err(io::Error::last_os_error()); }
    Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
}
fn inherit_flag(handle: &OwnedHandle) -> io::Result<bool> {
    let mut flags = 0;
    bool_result(unsafe { GetHandleInformation(handle.as_raw_handle(), &mut flags) })?;
    Ok(flags & HANDLE_FLAG_INHERIT != 0)
}
fn enable_child_inheritance(handle: &OwnedHandle) -> io::Result<()> {
    bool_result(unsafe { SetHandleInformation(handle.as_raw_handle(), HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) })?;
    if !inherit_flag(handle)? {
        return Err(io::Error::other("intended child pipe not inheritable"));
    }
    Ok(())
}

// Limit the temporary inheritance flag window to this specific launch. A
// production caller must additionally serialize all concurrent native
// launches; this focused witness is selected with one test thread.
struct Inheritance<'a> { handles: &'a [OwnedHandle;3] }
impl<'a> Inheritance<'a> {
    fn new(handles: &'a [OwnedHandle;3]) -> io::Result<Self> {
        let guard=Self{handles};
        for handle in handles { enable_child_inheritance(handle)?; }
        Ok(guard)
    }
    fn clear(&self) -> io::Result<()> {
        let mut failure=None;
        for handle in self.handles {
            if let Err(error)=bool_result(unsafe { SetHandleInformation(handle.as_raw_handle(),
                HANDLE_FLAG_INHERIT,0) }).and_then(|_| {
                    if inherit_flag(handle)? { Err(io::Error::other("child handle still inheritable")) }
                    else { Ok(()) }
                })
            {
                failure.get_or_insert(error);
            }
        }
        match failure { Some(error)=>Err(error),None=>Ok(()) }
    }
}
impl Drop for Inheritance<'_> {
    fn drop(&mut self) { let _=self.clear(); }
}


fn private_pair(parent_writes: bool) -> io::Result<(OwnedHandle, OwnedHandle)> {
    let name = wide_z(OsStr::new(&format!(r"\\.\pipe\herder-job-stdio-{}",nonce()?)))?;
    let mode = (if parent_writes { PIPE_ACCESS_OUTBOUND | FILE_FLAG_OVERLAPPED }
        else { PIPE_ACCESS_INBOUND }) | FILE_FLAG_FIRST_PIPE_INSTANCE;
    // Explicit owner security descriptor from the same verified filesystem
    // helper, not the broad default pipe DACL. No public/network peer.
    let server = private_fs::with_owner_private_security_attributes(|attrs| {
        owned(unsafe { CreateNamedPipeW(name.as_ptr(), mode, PIPE_REJECT_REMOTE_CLIENTS,
            1, 8192, 8192, 0, attrs) })
    })?;
    let client = owned(unsafe { CreateFileW(name.as_ptr(),
        if parent_writes { GENERIC_READ } else { GENERIC_WRITE },
        0, null(), OPEN_EXISTING, 0, null_mut()) })?;
    // Independent descriptor readback from the exact endpoints, no path
    // reopen/ACL repair. Named pipe DACL is shared by the connected pair.
    let server = File::from(server);
    let client = File::from(client);
    private_fs::verify_owner_private_pipe(&server)?;
    private_fs::verify_owner_private_pipe(&client)?;
    let server = OwnedHandle::from(server);
    let client = OwnedHandle::from(client);
    if inherit_flag(&server)? || inherit_flag(&client)? {
        return Err(io::Error::other("pipe pair unexpectedly inheritable"));
    }
    if parent_writes {
        let event = owned(unsafe { CreateEventW(null(), 1, 0, null()) })?;
        let mut ov = Box::new(ConnectOverlapped {
            internal:0,internal_high:0,offset:0,offset_high:0,event:event.as_raw_handle(),
        });
        let result = unsafe { ConnectNamedPipe(server.as_raw_handle(), &mut *ov) };
        if result == 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(ERROR_IO_PENDING) {
                if unsafe { WaitForSingleObject(event.as_raw_handle(), 2000) } != WAIT_OBJECT_0 {
                    unsafe { CancelIoEx(server.as_raw_handle(), &mut *ov) };
                    // This is the exceptional test-only path: preserve any
                    // kernel-owned OVERLAPPED, event and pipe on unknown
                    // cancellation completion rather than risk free/use race.
                    if unsafe { WaitForSingleObject(event.as_raw_handle(), 2000) } != WAIT_OBJECT_0 {
                        std::mem::forget((server,event,ov));
                    }
                    return Err(io::Error::other("fixture pipe connect did not complete"));
                }
                let mut bytes=0;
                bool_result(unsafe { GetOverlappedResult(server.as_raw_handle(),&mut *ov,&mut bytes,0) })?;
            } else if error.raw_os_error() != Some(ERROR_PIPE_CONNECTED) {
                return Err(error);
            }
        }
    } else {
        let result = unsafe { ConnectNamedPipe(server.as_raw_handle(), null_mut()) };
        if result == 0 {
            let e = io::Error::last_os_error();
            if e.raw_os_error() != Some(ERROR_PIPE_CONNECTED) { return Err(e); }
        }
    }
    let mut pid = 0;
    bool_result(unsafe { GetNamedPipeClientProcessId(server.as_raw_handle(), &mut pid) })?;
    if pid != std::process::id() {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied,"foreign fixture pipe client"));
    }
    Ok((server, client))
}

struct StdioBundle {
    child: [OwnedHandle;3],
    input: OwnedHandle,
    output: File,
    error: File,
}
impl StdioBundle {
    fn new() -> io::Result<Self> {
        let (input,stdin) = private_pair(true)?;
        let (output,stdout) = private_pair(false)?;
        let (error,stderr) = private_pair(false)?;
        Ok(Self {
            child:[stdin,stdout,stderr],
            input,
            output:File::from(output), error:File::from(error),
        })
    }
}

/// A verified *fixture* only: current executable and fresh owner-private
/// fixture cwd, not a caller-supplied executable/path/command. Pin handles
/// against replacement during launch; verify native image before resume.
struct Fixture {
    exe: PathBuf,
    cwd: PathBuf,
    _exe_guard: File,
    _cwd_guard: File,
    env: Vec<u16>,
}
struct TempDir(PathBuf);
impl Drop for TempDir { fn drop(&mut self) { let _ = std::fs::remove_dir(&self.0); } }

fn final_path(file: &File) -> io::Result<PathBuf> {
    let mut path = vec![0u16;32768];
    let len = unsafe { GetFinalPathNameByHandleW(file.as_raw_handle(), path.as_mut_ptr(), path.len() as u32, 0) };
    if len == 0 || len as usize >= path.len() { return Err(io::Error::other("fixture final path unavailable")); }
    path.truncate(len as usize);
    Ok(PathBuf::from(OsString::from_wide(&path)))
}
fn pin(path: &Path, directory: bool) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).share_mode(1).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT |
        if directory { FILE_FLAG_BACKUP_SEMANTICS } else { 0 });
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 ||
        (directory && !metadata.is_dir()) || (!directory && !metadata.is_file()) ||
        final_path(&file)? != path
    {
        return Err(io::Error::other("fixture path identity mismatch"));
    }
    Ok(file)
}
fn env_entry(block: &mut Vec<u16>, name: &str, value: &OsStr) -> io::Result<()> {
    block.extend(name.encode_utf16());
    block.push(b'=' as u16);
    block.extend(wide(value)?);
    block.push(0);
    Ok(())
}
impl Fixture {
    fn new() -> io::Result<(TempDir,Self)> {
        let path = std::env::temp_dir().join(format!("herder-job-stdio-{}",nonce()?));
        let path_z = wide_z(path.as_os_str())?;
        private_fs::with_owner_private_security_attributes(|attrs| {
            bool_result(unsafe { CreateDirectoryW(path_z.as_ptr(), attrs) })
        })?;
        let temporary = TempDir(path.clone());
        let cwd = path.canonicalize()?;
        let exe = std::env::current_exe()?.canonicalize()?;
        let exe_guard = pin(&exe,false)?;
        let cwd_guard = pin(&cwd,true)?;
        private_fs::verify_owner_private_descriptor(&cwd_guard)?;
        // Explicit minimum environment, no inherited PATH/CODEX_HOME or
        // provider tokens. Required Windows system root is read and verified.
        let root = std::env::var_os("SystemRoot").ok_or_else(||io::Error::other("SystemRoot absent"))?;
        if !Path::new(&root).is_absolute() || !Path::new(&root).is_dir() {
            return Err(io::Error::other("fixture system root invalid"));
        }
        let mut env = Vec::new();
        env_entry(&mut env,"HERDER_STDIO_CWD",cwd.as_os_str())?;
        env_entry(&mut env,"HERDER_STDIO_PROBE",OsStr::new("owned-stdio-fixture"))?;
        env_entry(&mut env,"SystemRoot",&root)?;
        env.push(0); // environment block double NUL
        Ok((temporary,Self{exe,cwd,_exe_guard:exe_guard,_cwd_guard:cwd_guard,env}))
    }

    fn verify_image(&self, raw: Handle) -> io::Result<()> {
        let mut path = vec![0u16;32768];
        let mut len = path.len() as u32;
        bool_result(unsafe { QueryFullProcessImageNameW(raw,0,path.as_mut_ptr(),&mut len) })?;
        if len as usize >= path.len() { return Err(io::Error::other("fixture image path invalid")); }
        let native = PathBuf::from(OsString::from_wide(&path[..len as usize])).canonicalize()?;
        if native != self.exe || final_path(&self._exe_guard)? != self.exe {
            return Err(io::Error::other("suspended child image not the pinned fixture executable"));
        }
        Ok(())
    }
}

impl OwnedJob {
    fn launch_stdio_fixture_named(&mut self, fixture: &Fixture, bundle: &StdioBundle, test: &str) -> io::Result<OwnedChild> {
        if self.launch_attempted {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists,"job launch already attempted"));
        }
        // Fixed test executable and fixed arguments only.
        let application = wide_z(fixture.exe.as_os_str())?;
        let directory = wide_z(fixture.cwd.as_os_str())?;
        if final_path(&fixture._cwd_guard)? != fixture.cwd {
            return Err(io::Error::other("pinned fixture cwd changed"));
        }
        let mut command = command_line(&fixture.exe,&[
            OsStr::new("--ignored"),OsStr::new("--exact"),
            OsStr::new(test),OsStr::new("--nocapture")
        ])?;
        let mut jobs = [self.handle.as_raw_handle()];
        let mut stdio = [
            bundle.child[0].as_raw_handle(),bundle.child[1].as_raw_handle(),bundle.child[2].as_raw_handle(),
        ];
        let inheritance = Inheritance::new(&bundle.child)?;
        let mut attrs = Attributes::new(2)?;
        attrs.job_list(&mut jobs)?;
        bool_result(unsafe { UpdateProcThreadAttribute(attrs.ptr(),0,PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
            stdio.as_mut_ptr().cast(),std::mem::size_of_val(&stdio),null_mut(),null_mut()) })?;
        let mut startup: StartupInfoEx = unsafe { zeroed() };
        startup.startup.size = size_of::<StartupInfoEx>() as u32;
        startup.attributes = attrs.ptr();
        startup.startup.flags = STARTF_USESTDHANDLES;
        startup.startup.stdin = stdio[0];
        startup.startup.stdout = stdio[1];
        startup.startup.stderr = stdio[2];
        let mut process: ProcessInfo = unsafe { zeroed() };
        self.launch_attempted = true;
        let created=bool_result(unsafe { CreateProcessW(application.as_ptr(),command.as_mut_ptr(),null(),null(),1,
            EXTENDED_STARTUPINFO_PRESENT|CREATE_SUSPENDED|CREATE_UNICODE_ENVIRONMENT,
            fixture.env.as_ptr().cast(),directory.as_ptr(),&mut startup.startup,&mut process) });
        let cleared=inheritance.clear();
        created?;
        // Same proven job-membership/resume/abort boundary as original job.
        // Both explicit parent flag restoration and exact image verification
        // must succeed before the first child instruction.
        self.finish_suspended_launch_with(process,|raw|{cleared?;fixture.verify_image(raw)})
    }
}

#[test]
#[ignore]
fn fixture_stdio_child() {
    assert!(matches!(std::env::var("HERDER_STDIO_PROBE").as_deref(),Ok("owned-stdio-fixture")));
    assert!(std::env::var_os("PATH").is_none());
    assert!(std::env::var_os("CODEX_HOME").is_none());
    let cwd = PathBuf::from(std::env::var_os("HERDER_STDIO_CWD").unwrap()).canonicalize().unwrap();
    assert_eq!(std::env::current_dir().unwrap().canonicalize().unwrap(),cwd);
    let mut bytes = vec![0;INPUT.len()];
    std::io::stdin().read_exact(&mut bytes).unwrap();
    assert_eq!(bytes,INPUT);
    writeln!(std::io::stdout(),"{OUTPUT}").unwrap();
    std::io::stdout().flush().unwrap();
    writeln!(std::io::stderr(),"{ERROR_OUTPUT}").unwrap();
    std::io::stderr().flush().unwrap();
}

#[test]
fn actual_owned_child_bidirectional_stdio_with_private_explicit_handles() {
    let (_temp,fixture) = Fixture::new().unwrap();
    let bundle = StdioBundle::new().unwrap();
    let mut job = OwnedJob::new().unwrap();
    let name = fixture_test_name("fixture_stdio_child");
    let child = job.launch_stdio_fixture_named(&fixture,&bundle,&name).unwrap();
    assert!(job.contains(child.handle.as_raw_handle()).unwrap());
    for handle in &bundle.child { assert!(!inherit_flag(handle).unwrap()); }
    // Drop the exact parent copies of the inherited child handles before I/O.
    let StdioBundle{child:child_ends,input,mut output,mut error}=bundle;
    drop(child_ends);
    let mut input = unsafe { pipe_writer::PipeWriter::from_owned_overlapped_pipe(input) };
    input.write_before_deadline(INPUT,Instant::now()+Duration::from_secs(3)).unwrap();
    drop(input);
    assert_eq!(child.wait_exit(8000).unwrap(),Some(0));
    let deadline=Instant::now()+Duration::from_secs(5);
    while job.active_processes().unwrap()!=0 {
        assert!(Instant::now()<deadline,"owned fixture job not empty");
        std::thread::sleep(Duration::from_millis(25));
    }
    // Fixed fixture yields < pipe capacity output; job emptiness and closed
    // child copies establish EOF before synchronous fixture-only reads.
    let mut stdout=String::new();
    let mut stderr=String::new();
    output.read_to_string(&mut stdout).unwrap();
    error.read_to_string(&mut stderr).unwrap();
    assert!(stdout.contains(OUTPUT));
    assert!(stderr.contains(ERROR_OUTPUT));
    drop(fixture);
    drop(_temp);
}

fn fixture_test_name(leaf: &str) -> String {
    let path = module_path!().split_once("::").map(|(_, p)| p).unwrap_or("");
    format!("{path}::{leaf}")
}

/// Test-only transfer of the exact native Job-owned RPC fixture handles.
/// The caller receives the same pipe / child objects, never reopens a PID.
pub(crate) struct RpcFixture {
    pub(crate) job: OwnedJob,
    pub(crate) child: OwnedChild,
    pub(crate) cwd: PathBuf,
    // Preserve exact pin leases while the owner exists.
    _fixture: Fixture,
    _temp: TempDir,
}

pub(crate) fn launch_rpc_fixture() -> io::Result<(RpcFixture, OwnedHandle, File, File)> {
    let (temp, fixture) = Fixture::new()?;
    let bundle = StdioBundle::new()?;
    let mut job = OwnedJob::new()?;
    let child = job.launch_stdio_fixture_named(&fixture,&bundle,&fixture_test_name("fixture_rpc_child"))?;
    let StdioBundle{child:ends,input,output,error}=bundle;
    drop(ends);
    Ok((RpcFixture{job,child,cwd:fixture.cwd.clone(),_fixture:fixture,_temp:temp},input,output,error))
}

#[test]
#[ignore]
fn fixture_rpc_child() {
    // Rust harness emits a banner on stdout; the parent test waits for this
    // exact marker before handing the stream to the unmodified RPC parser.
    use std::io::BufRead;
    assert_eq!(std::env::var("HERDER_STDIO_PROBE").unwrap(),"owned-stdio-fixture");
    let mut out = std::io::stdout().lock();
    writeln!(out,"\nHERDER-RPC-FIXTURE-READY").unwrap();
    out.flush().unwrap();
    let mut line = String::new();
    let mut input = std::io::stdin().lock();
    input.read_line(&mut line).unwrap();
    assert_eq!(line.trim(),r#"{"id":1,"method":"initialize","params":{}}"#);
    writeln!(out,"{{\"method\":\"fixture/event\",\"params\":{{}}}}").unwrap();
    writeln!(out,"{{\"id\":1,\"result\":{{\"ready\":true}}}}").unwrap();
    out.flush().unwrap();
    line.clear();
    input.read_line(&mut line).unwrap();
    assert_eq!(line.trim(),r#"{"method":"initialized","params":{}}"#);
    line.clear();
    input.read_line(&mut line).unwrap();
    assert_eq!(line.trim(),r#"{"id":2,"method":"thread/list","params":{}}"#);
    writeln!(out,"{{\"id\":2,\"result\":{{\"data\":[]}}}}").unwrap();
    out.flush().unwrap();
    line.clear();
    // Graceful close is EOF, not a second invocation or provider mutation.
    if input.read_line(&mut line).unwrap() == 0 { return; }
    assert_eq!(line.trim(),r#"{"id":3,"method":"fixture/hang","params":{}}"#);
    writeln!(out,"{{\"id\":3,\"result\":{{}}}}").unwrap();
    out.flush().unwrap();
    // Exercise bounded same-job shutdown, not a provider process.
    std::thread::sleep(Duration::from_secs(30));
}
