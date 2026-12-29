//! Test-only integration of the actual Codex RPC lifecycle with the proven
//! native owned JobObject and private explicit stdio. The production open()
//! remains fail-closed until verified local owner/profile authority is wired.
use super::*;
use std::os::windows::process::ExitStatusExt;
use windows_job::stdio::RpcFixture;

pub(super) struct FixtureChild {
    fixture: RpcFixture,
    pid: u32,
}
impl FixtureChild {
    pub(super) fn id(&self) -> u32 { self.pid }
    pub(super) fn try_wait(&mut self) -> io::Result<Option<std::process::ExitStatus>> {
        self.fixture.child.wait_exit(0).map(|status| status.map(std::process::ExitStatus::from_raw))
    }
    fn close_owned(&mut self) -> io::Result<()> {
        // CodexConnection drops its writer first below. If the test child
        // does not close, terminate only the privately retained exact job.
        let exited = self.fixture.child.wait_exit(1500)?.is_some();
        if !exited || self.fixture.job.active_processes()? != 0 {
            self.fixture.job.terminate()?;
            if self.fixture.child.wait_exit(1500)?.is_none() {
                return Err(io::Error::other("owned fixture child did not exit"));
            }
            let deadline = Instant::now()+Duration::from_secs(3);
            while self.fixture.job.active_processes()? != 0 {
                if Instant::now() >= deadline {
                    return Err(io::Error::other("owned fixture job not empty"));
                }
                thread::sleep(Duration::from_millis(25));
            }
        }
        Ok(())
    }
}
impl Drop for FixtureChild {
    fn drop(&mut self) { let _ = self.close_owned(); }
}

impl Drop for CodexConnection {
    fn drop(&mut self) {
        self.outgoing.take();
    }
}

impl CodexConnection {
    fn open_owned_rpc_fixture() -> io::Result<Self> {
        let (fixture,input,output,error) = windows_job::stdio::launch_rpc_fixture()?;
        let pid = fixture.child.process_id()?;
        let code_home = fixture.cwd.clone();
        let child = FixtureChild {fixture,pid};
        let (incoming_tx,incoming) = mpsc::channel();
        // Drain fixture stderr without retaining or exposing it.
        thread::Builder::new().name("codex-fixture-stderr".into()).spawn(move || {
            let mut reader = BufReader::new(error);
            let _ = io::copy(&mut reader,&mut io::sink());
        })?;
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        thread::Builder::new().name("codex-fixture-rpc".into()).spawn(move || {
            let mut reader = BufReader::new(output);
            // The test runner, unlike an app-server, emits its own banner.
            // Ignore only this bounded test preamble, then use real parser.
            let mut line = String::new();
            for _ in 0..8 {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(n) if n != 0 && line.trim() == "HERDER-RPC-FIXTURE-READY" => {
                        if ready_tx.send(()).is_ok() { read_responses(reader,incoming_tx); }
                        return;
                    }
                    Ok(n) if n != 0 => {},
                    _ => return,
                }
            }
        })?;
        ready_rx.recv_timeout(Duration::from_secs(8)).map_err(io::Error::other)?;
        let outgoing = Outgoing::WindowsPipe(unsafe {
            windows_pipe::PipeWriter::from_owned_overlapped_pipe(input)
        });
        Ok(Self {
            instance_id:"owned-rpc-fixture".into(),code_home,child,
            outgoing:Some(outgoing),incoming,next_request_id:1,notifications:Vec::new(),
            user_input: user_input::Inbox::new(),
        })
    }
}

#[test]
fn actual_owned_codex_rpc_request_notification_and_graceful_close() {
    let mut connection = CodexConnection::open_owned_rpc_fixture().unwrap();
    let pid = connection.process_id();
    assert_ne!(pid,0);
    assert_eq!(connection.request("initialize",json!({}),Duration::from_secs(3)).unwrap(),json!({"ready":true}));
    assert_eq!(connection.notifications.len(),1);
    assert_eq!(connection.notifications[0]["method"],"fixture/event");
    connection.notify("initialized",json!({})).unwrap();
    assert_eq!(connection.request("thread/list",json!({}),Duration::from_secs(3)).unwrap(),json!({"data":[]}));
    assert_eq!(connection.process_id(),pid);
    assert_eq!(connection.child.fixture.job.active_processes().unwrap(),1);
    connection.outgoing.take(); // EOF must be sufficient for the fixture.
    assert_eq!(connection.child.fixture.child.wait_exit(4000).unwrap(),Some(0));
    assert_eq!(connection.child.fixture.job.active_processes().unwrap(),0);
    assert!(connection.try_wait().unwrap().unwrap().success());
}

#[test]
fn actual_owned_codex_rpc_hung_child_is_stopped_by_exact_job() {
    let mut connection = CodexConnection::open_owned_rpc_fixture().unwrap();
    let timeout = Duration::from_secs(3);
    connection.request("initialize",json!({}),timeout).unwrap();
    connection.notify("initialized",json!({})).unwrap();
    connection.request("thread/list",json!({}),timeout).unwrap();
    connection.request("fixture/hang",json!({}),timeout).unwrap();
    let before = connection.child.fixture.child.wait_exit(0).unwrap();
    assert!(before.is_none());
    connection.outgoing.take();
    connection.child.close_owned().unwrap();
    assert_eq!(connection.child.fixture.job.active_processes().unwrap(),0);
    assert!(!connection.try_wait().unwrap().unwrap().success());
}
