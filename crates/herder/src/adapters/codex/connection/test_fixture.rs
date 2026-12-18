use serde_json::Value;
use std::{
    io::{self, BufRead, BufReader, Write},
    net::{Shutdown, TcpListener, TcpStream},
    thread::{self, JoinHandle},
    time::Duration,
};

/// A separate test channel; stdout remains exclusively JSON-RPC.
pub struct RpcBarrier {
    listener: TcpListener,
}

impl RpcBarrier {
    pub fn new() -> Self {
        // Each fixture gets its own loopback port, independent of TMPDIR length.
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        Self { listener }
    }

    pub fn python_prelude(&self) -> String {
        let port = self.listener.local_addr().unwrap().port();
        format!(
            "import socket\nbarrier=socket.socket(socket.AF_INET)\nbarrier.settimeout(10)\nbarrier.connect(('127.0.0.1', {port}))\n"
        )
    }

    /// The fake connects before acknowledging initialize, so successful
    /// control setup proves that accept already has a queued connection.
    pub fn accept(&self) -> RpcBarrierPeer {
        let (stream, _) = self.listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        RpcBarrierPeer { stream }
    }
}

pub struct RpcBarrierPeer {
    stream: TcpStream,
}

impl RpcBarrierPeer {
    pub fn request(&mut self) -> io::Result<Value> {
        let mut line = String::new();
        BufReader::new(&self.stream).read_line(&mut line)?;
        serde_json::from_str(&line).map_err(io::Error::other)
    }

    pub fn release(&mut self) -> io::Result<()> {
        self.stream.write_all(b"R")
    }

    pub fn release_in_background(mut self) -> RpcBarrierWorker {
        let cancel = self.stream.try_clone().unwrap();
        let worker = thread::spawn(move || {
            let request = self.request()?;
            self.release()?;
            Ok(request)
        });
        RpcBarrierWorker {
            cancel,
            worker: Some(worker),
        }
    }
}

pub struct RpcBarrierWorker {
    cancel: TcpStream,
    worker: Option<JoinHandle<io::Result<Value>>>,
}

impl RpcBarrierWorker {
    pub fn finish(mut self) -> Value {
        self.worker.take().unwrap().join().unwrap().unwrap()
    }
}

impl Drop for RpcBarrierWorker {
    fn drop(&mut self) {
        let _ = self.cancel.shutdown(Shutdown::Both);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
