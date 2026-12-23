use super::*;
use crate::{
    adapters::opencode::{connection::OpenCodeConnection, control::OpenCodeSessionControl},
    config::Profile,
    test_ports::loopback_listener_async,
};
use std::sync::Arc as StdArc;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::Mutex,
};

const NATIVE_SESSION: &str = "ses_fixture_stop0001";
const NATIVE_MESSAGE: &str = "msg_fixturestop0001";

/// A minimal OpenCode HTTP peer: it serves the OpenAPI probe and answers the
/// native interrupt route with the documented `{"interrupted":true}` reply.
struct FakeOpenCode {
    endpoint: String,
    posts: StdArc<Mutex<Vec<String>>>,
    task: tokio::task::JoinHandle<()>,
}

impl FakeOpenCode {
    async fn start() -> Self {
        let listener = loopback_listener_async();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let posts = StdArc::new(Mutex::new(Vec::new()));
        let seen = posts.clone();
        let task = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                let seen = seen.clone();
                tokio::spawn(serve(stream, seen));
            }
        });
        Self {
            endpoint,
            posts,
            task,
        }
    }

    async fn posts(self) -> Vec<String> {
        self.task.abort();
        self.posts.lock().await.clone()
    }
}

async fn serve(mut stream: TcpStream, seen: StdArc<Mutex<Vec<String>>>) {
    let mut bytes = Vec::new();
    let mut chunk = [0_u8; 4096];
    let header_end = loop {
        let Ok(count) = stream.read(&mut chunk).await else {
            return;
        };
        if count == 0 {
            return;
        }
        bytes.extend_from_slice(&chunk[..count]);
        if let Some(index) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
            break index + 4;
        }
    };
    let headers = String::from_utf8_lossy(&bytes[..header_end]).into_owned();
    let request_line = headers.lines().next().unwrap_or_default().to_owned();
    let content_length = headers
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse::<usize>().ok())
                .flatten()
        })
        .unwrap_or(0);
    while bytes.len() < header_end + content_length {
        let Ok(count) = stream.read(&mut chunk).await else {
            return;
        };
        if count == 0 {
            return;
        }
        bytes.extend_from_slice(&chunk[..count]);
    }
    let path = request_line.split_whitespace().nth(1).unwrap_or_default();
    let (status, body) = if request_line.starts_with("GET /openapi.json ") {
        (
            200,
            r#"{"openapi":"3.1.0","paths":{"/api/session":{"get":{},"post":{}},"/api/event":{"get":{}}}}"#
                .to_owned(),
        )
    } else if request_line.starts_with("POST ") && path.ends_with("/interrupt") {
        seen.lock().await.push(path.to_owned());
        (200, r#"{"interrupted":true}"#.to_owned())
    } else {
        (404, r#"{"error":"not found"}"#.to_owned())
    };
    let response = format!(
        "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes()).await;
}

fn authority(f: &Fixture) -> ScopedAuthority {
    ScopedAuthority::new(
        f.dir.join("state.db"),
        f.dir.join("gate"),
        "authority".into(),
    )
    .unwrap()
}

// The native owner grants read and write for the session, as production does.
fn owner_grants() -> Vec<Grant> {
    [Action::Read, Action::Write]
        .into_iter()
        .map(|action| Grant {
            principal: PrincipalId("owner".into()),
            resource: PrivateResource::Session(SessionRef("s".into())),
            action,
        })
        .collect()
}

#[tokio::test]
async fn session_stop_interrupts_exact_opencode_turn_and_confirms() {
    let server = FakeOpenCode::start().await;
    let f = Fixture::with_native_id(NATIVE_SESSION);
    f.input("stop-me", "owner", Some(NATIVE_MESSAGE), true);
    let profile = Profile {
        runtime_cwd: f.dir.clone(),
        worktree_root: f.dir.clone(),
        endpoint: Some(server.endpoint.clone()),
        secret_ref: None,
    };
    let connection = OpenCodeConnection::open(f.address.instance.clone(), &profile, None)
        .await
        .unwrap();
    let app = Arc::new(ScopedStopApplication::new_with_interrupt(
        authority(&f),
        f.address.instance.clone(),
        owner_grants(),
        Arc::new(OpenCodeSessionControl::new(connection)),
    ));
    let reply = dispatched_stop(app, "arbitrary-stop-key").await;
    assert_eq!(
        reply,
        json!({"session_ref":"s","hold":"active","native_interrupt":"acknowledged","effect":"confirmed"})
    );
    assert_eq!(
        server.posts().await,
        [format!("/api/session/{NATIVE_SESSION}/interrupt")]
    );
}

/// Drive the stop as the MCP dispatch does: on a blocking worker that re-enters
/// the runtime, so the native interrupt may block its own thread.
async fn dispatched_stop<C>(app: Arc<ScopedStopApplication<C>>, key: &'static str) -> Value
where
    C: BoundedNativeInterrupt + Send + Sync + 'static,
{
    let runtime = tokio::runtime::Handle::current();
    tokio::task::spawn_blocking(move || {
        runtime.block_on(async move {
            let request = catalog::Request::Stop(catalog::Stop::Stop {
                session_ref: "s".into(),
                request_key: key.into(),
                expected_delivery_key: None,
            });
            app.call(&identity("owner"), request)
                .await
                .unwrap()
                .structured_content
                .unwrap()
        })
    })
    .await
    .unwrap()
}

/// Another operation holds the shared lock when a human stops the session: the stop waits for it. A refusal
/// here would leave the agent working after "stop". The lock is released once the stop has met it.
#[test]
fn a_stop_waits_for_a_busy_lock_instead_of_refusing() {
    let f = Fixture::new("opencode");
    f.input("delivery", "owner", Some("turn-id"), true);
    let grants = [Action::Read, Action::Write]
        .map(|action| Grant {
            principal: PrincipalId("owner".into()),
            resource: PrivateResource::Session(SessionRef("s".into())),
            action,
        })
        .to_vec();
    let authority = ScopedAuthority::new(f.dir.join("state.db"), f.dir.join("gate"), "authority".into()).unwrap();
    // As the owner does at startup: from here on the store queues its writers.
    authority.enable_wal().unwrap();
    let control = Arc::new(AckInterrupt(AtomicUsize::new(0)));
    let busy = authority.lock().unwrap();
    let app = ScopedStopApplication::new_with_interrupt(
        authority.clone(),
        f.address.instance.clone(),
        grants,
        control.clone(),
    );
    let met = || {
        let stats = authority.pool_stats().expect("the store counts who met a busy lock");
        stats.waits + stats.writer_try_busy
    };
    let before = met();

    let stopped = std::thread::scope(|scope| {
        let stopping = scope.spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .build()
                .unwrap()
                .block_on(stop(&app, "owner", "stop-while-busy"))
        });
        while met() == before && !stopping.is_finished() {
            std::thread::yield_now();
        }
        drop(busy);
        stopping.join().unwrap()
    });

    assert_eq!(
        stopped,
        json!({"session_ref":"s","hold":"active","native_interrupt":"acknowledged","effect":"confirmed"})
    );
    assert_eq!(control.0.load(Ordering::SeqCst), 1);
}
