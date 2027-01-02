//! One stop budget covers HTTP, Tokio teardown (including blocking tasks) and lease cleanup.
use axum::{
    Router,
    body::{Body, Bytes},
    extract::Request,
    http::{HeaderValue, Method, header::CONTENT_TYPE},
    middleware::{self, Next},
};
use http_body::{Body as HttpBody, Frame, SizeHint};
use std::{
    future::IntoFuture,
    io,
    net::SocketAddr,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    task::{Context, Poll},
    time::{Duration, Instant},
};
use tokio::{
    net::TcpListener,
    runtime::Handle,
    sync::watch,
};

/// Pure: how long HTTP may go on before the runners are dismissed beside it. A long answer can hold it to its own limit, and
/// the runners need up to 12 s (`ahap::patience`) before `for_runners` ends.
fn http_alone(elapsed: Duration) -> Duration {
    Duration::from_secs(11).saturating_sub(elapsed)
}

/// Pure: what is left for the runners when they are dismissed: they are gone two seconds before the hard limit.
fn for_runners(elapsed: Duration) -> Duration {
    Duration::from_secs(23).saturating_sub(elapsed)
}

fn remaining(elapsed: Duration) -> (Duration, Duration) {
    // Keep five seconds for runtime teardown, then five more before systemd's SIGKILL.
    (
        Duration::from_secs(20).saturating_sub(elapsed),
        Duration::from_secs(25).saturating_sub(elapsed),
    )
}

/// Pure: whether an answer is a subscription, which never ends by itself: an event stream that was only read. The stream of
/// a POST carries the result of its work and is waited for.
fn endless(method: &Method, content_type: Option<&HeaderValue>) -> bool {
    method == Method::GET
        && content_type.is_some_and(|kind| kind.as_bytes().starts_with(b"text/event-stream"))
}

#[derive(Debug, PartialEq)]
enum Watch {
    Wait(&'static str, Duration),
    Warn(&'static str),
    Exit(i32),
    Done,
}

fn watch(
    elapsed: Duration,
    phase: &'static str,
    warned: bool,
    event: Result<&'static str, mpsc::RecvTimeoutError>,
) -> Watch {
    let phase = match event {
        Ok(next) => next,
        Err(mpsc::RecvTimeoutError::Disconnected) => return Watch::Done,
        Err(mpsc::RecvTimeoutError::Timeout) => phase,
    };
    let left = remaining(elapsed).1;
    if left.is_zero() {
        Watch::Exit(124)
    } else if warned {
        Watch::Wait(phase, left)
    } else if left <= Duration::from_secs(1) {
        Watch::Warn(phase)
    } else {
        Watch::Wait(phase, left - Duration::from_secs(1))
    }
}

#[derive(Default)]
struct Counts {
    handlers: AtomicUsize,
    bodies: AtomicUsize,
}

struct Handler(Arc<Counts>);
impl Drop for Handler {
    fn drop(&mut self) {
        self.0.handlers.fetch_sub(1, Ordering::Relaxed);
    }
}

// A streaming response outlives its handler. Forward frames (including trailers) unchanged.
// A subscription ends when its third part does: the stop has begun.
struct ResponseBody(Body, Arc<Counts>, Option<Stop>);
type Stop = Pin<Box<dyn Future<Output = ()> + Send>>;

async fn stopping(mut stop: watch::Receiver<bool>) {
    let _ = stop.wait_for(|stopping| *stopping).await;
}
impl Drop for ResponseBody {
    fn drop(&mut self) {
        self.1.bodies.fetch_sub(1, Ordering::Relaxed);
    }
}
impl HttpBody for ResponseBody {
    type Data = Bytes;
    type Error = axum::Error;
    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        if self.2.as_mut().is_some_and(|stop| stop.as_mut().poll(cx).is_ready()) {
            // A finished future is not polled again.
            self.2 = None;
            self.0 = Body::empty();
        }
        Pin::new(&mut self.0).poll_frame(cx)
    }
    fn is_end_stream(&self) -> bool {
        self.0.is_end_stream()
    }
    fn size_hint(&self) -> SizeHint {
        self.0.size_hint()
    }
}

impl Counts {
    fn report(&self, event: &str, tasks: usize) {
        herder::qlog!(
            "herder-http: shutdown {event} handlers={} response_bodies={} tokio_tasks={tasks}",
            self.handlers.load(Ordering::Relaxed),
            self.bodies.load(Ordering::Relaxed)
        );
    }
}

// Cleanup is serial in binding order. Never acquire a lease lock on the watchdog.
#[derive(Default)]
struct Panels {
    names: Vec<String>,
    exited: AtomicUsize,
}

// Journald uses a socket. For pipes open a separate description so O_NONBLOCK
// never changes the flags of a parent or sibling sharing stderr.
#[cfg(target_os = "linux")]
fn deadline_report(line: &str) {
    use rustix::{fs::{Mode, OFlags, open}, net::{SendFlags, send}};
    let stderr = io::stderr();
    if let Err(rustix::io::Errno::NOTSOCK) = send(
        &stderr, line.as_bytes(), SendFlags::DONTWAIT | SendFlags::NOSIGNAL,
    ) {
        use std::os::unix::fs::FileTypeExt;
        let path = "/proc/self/fd/2";
        if std::fs::metadata(path).is_ok_and(|m| m.file_type().is_fifo() || m.file_type().is_char_device()) {
            if let Ok(fd) = open(path, OFlags::WRONLY | OFlags::NONBLOCK | OFlags::NOCTTY, Mode::empty()) {
                let _ = rustix::io::write(fd, line.as_bytes());
            }
        }
    }
}

impl Panels {
    fn expire(&self, code: i32) -> ! {
        let line = format!("herder-http: shutdown deadline expired; PanelActive={:?}\n", self.unfinished());
        #[cfg(target_os = "linux")]
        deadline_report(&line);
        #[cfg(not(target_os = "linux"))]
        herder::qlog!("{}", line.trim_end());
        std::process::exit(code);
    }

    fn unfinished(&self) -> &[String] {
        self.names.get(self.exited.load(Ordering::Acquire)..).unwrap_or_default()
    }
}

#[derive(Default)]
pub struct Drain {
    panels: Arc<Panels>,
    // Dropped after Ownership::finish, not when the HTTP future returns.
    phase: Option<mpsc::Sender<&'static str>>,
}

impl Drain {
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn test_expiry(&self) -> impl FnOnce() + Send + 'static + use<> {
        let panels = self.panels.clone();
        move || {
            let Watch::Exit(code) = watch(Duration::from_secs(25), "owner cleanup", true,
                Err(mpsc::RecvTimeoutError::Timeout)) else { std::process::exit(98) };
            panels.expire(code);
        }
    }

    pub fn track_panels<'a>(&mut self, names: impl IntoIterator<Item = &'a str>) {
        self.panels = Arc::new(Panels {
            names: names.into_iter().map(str::to_owned).collect(),
            exited: AtomicUsize::new(0),
        });
    }

    pub fn panel_exited(&self) {
        self.panels.exited.fetch_add(1, Ordering::Release);
    }

    pub fn phase(&self, phase: &'static str) {
        if let Some(tx) = &self.phase {
            let _ = tx.send(phase);
        }
    }

    pub async fn serve(
        &mut self,
        cabinet: (TcpListener, Router),
        public: Option<(TcpListener, Router)>,
        signal: impl Future<Output = Vec<String>>,
        dismiss: impl FnOnce(Duration) + Send + 'static,
    ) -> io::Result<()> {
        let counts = Arc::new(Counts::default());
        let (end_subscriptions, stop_begun) = watch::channel(false);
        let (stop, stopped) = watch::channel(false);
        let servers = std::iter::once(cabinet).chain(public).map(|(listener, app)| {
            let counts = counts.clone();
            let stop_begun = stop_begun.clone();
            let mut stopped = stopped.clone();
            let app = app.layer(middleware::from_fn(move |req: Request, next: Next| {
                let counts = counts.clone();
                let stop_begun = stop_begun.clone();
                async move {
                    let method = req.method().clone();
                    counts.handlers.fetch_add(1, Ordering::Relaxed);
                    let _handler = Handler(counts.clone());
                    let answer = next.run(req).await;
                    let until = endless(&method, answer.headers().get(CONTENT_TYPE))
                        .then(|| Box::pin(stopping(stop_begun)) as Stop);
                    answer.map(|body| {
                        counts.bodies.fetch_add(1, Ordering::Relaxed);
                        Body::new(ResponseBody(body, counts, until))
                    })
                }
            }));
            axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>())
                .with_graceful_shutdown(async move {
                    let _ = stopped.wait_for(|stopped| *stopped).await;
                })
                .into_future()
        });
        let server = async { futures_util::future::try_join_all(servers).await.map(|_| ()) };
        tokio::pin!(server);
        let active = tokio::select! {
            result = &mut server => return result,
            active = signal => active,
        };
        self.track_panels(active.iter().map(String::as_str));
        let started = Instant::now();
        stop.send_replace(true);
        end_subscriptions.send_replace(true);
        let metrics = Handle::current().metrics();
        let (tx, rx) = mpsc::channel();
        self.phase = Some(tx);
        let pending = counts.clone();
        let panels = self.panels.clone();
        // Runtime drop cannot cancel an already running spawn_blocking call. Never
        // release the owner's leases while that call can still perform effects.
        std::thread::Builder::new()
            .name("http-stop".into())
            .spawn(move || {
                let mut phase = "http";
                let mut warned = false;
                let mut event = Ok(phase);
                loop {
                    match watch(started.elapsed(), phase, warned, event) {
                        Watch::Wait(next, wait) => {
                            phase = next;
                            event = rx.recv_timeout(wait);
                        }
                        Watch::Done => return,
                        Watch::Exit(code) => panels.expire(code),
                        Watch::Warn(next) => {
                            warned = true;
                            phase = next;
                            event = Ok(phase);
                            let pending = pending.clone();
                            let metrics = metrics.clone();
                            let panels = panels.clone();
                            // The deadline must not wait for a full stderr pipe.
                            let _ = std::thread::Builder::new().spawn(move || {
                                pending.report(
                                    &format!("hard deadline approaching during {phase}; PanelActive={:?}", panels.unfinished()),
                                    metrics.num_alive_tasks(),
                                );
                            });
                        }
                    }
                }
            })?;
        counts.report("draining", Handle::current().metrics().num_alive_tasks());
        let http = async {
            match tokio::time::timeout(remaining(started.elapsed()).0, &mut server).await {
                Ok(result) => result,
                Err(_) => {
                    counts.report(
                        "HTTP deadline; cancelling runtime",
                        Handle::current().metrics().num_alive_tasks(),
                    );
                    Ok(())
                }
            }
        };
        tokio::pin!(http);
        let early = tokio::time::timeout(http_alone(started.elapsed()), &mut http).await.ok();
        // While `server` still holds the owners: dropping an owner kills its runner.
        self.phase("runners");
        let left = for_runners(started.elapsed());
        let runners = tokio::task::spawn_blocking(move || dismiss(left));
        match early {
            Some(served) => {
                let _ = runners.await;
                served
            }
            None => tokio::join!(runners, http).1,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn interrupted_cleanup_subprocess() {
        use std::process::{Command, Stdio};
        const CHILD: &str = "HERDER_TEST_DRAIN_CHILD";
        if let Ok(mode) = std::env::var(CHILD) {
            let mut drain = Drain::default();
            drain.track_panels(["done", "stalled", "untouched"]);
            // Hold the logger behind the earlier snapshot until process exit.
            let _guard = io::stderr().lock();
            herder::qlog!("warning {:?}", drain.panels.unfinished());
            drain.panel_exited();
            if mode == "blocked" {
                use std::io::Write;
                use rustix::fs::{Mode, OFlags, open};
                let mut pipe = std::fs::File::from(open("/proc/self/fd/2",
                    OFlags::WRONLY | OFlags::NONBLOCK, Mode::empty()).unwrap());
                while pipe.write_all(&[0; 4096]).is_ok() {}
                assert_eq!(pipe.write_all(b"x").unwrap_err().kind(), io::ErrorKind::WouldBlock);
                std::thread::spawn(|| {
                    std::thread::sleep(Duration::from_secs(2));
                    std::process::exit(99);
                });
            }
            let Watch::Exit(code) = watch(Duration::from_secs(25), "owner cleanup", true,
                Err(mpsc::RecvTimeoutError::Timeout)) else { panic!("expected timeout") };
            drain.panels.expire(code);
        }
        for mode in ["open", "blocked"] {
            let mut child = Command::new(std::env::current_exe().unwrap())
                .args(["interrupted_cleanup_subprocess", "--nocapture"])
                .env(CHILD, mode).stderr(Stdio::piped()).spawn().unwrap();
            if mode == "blocked" {
                assert_eq!(child.wait().unwrap().code(), Some(124));
            } else {
                let output = child.wait_with_output().unwrap();
                assert_eq!(output.status.code(), Some(124));
                assert!(String::from_utf8_lossy(&output.stderr).contains(
                    "shutdown deadline expired; PanelActive=[\"stalled\", \"untouched\"]"));
            }
        }
    }

    #[test]
    fn phase_changes_do_not_extend_the_hard_limit() {
        use Watch::*;
        use mpsc::RecvTimeoutError::*;
        for (elapsed, warned, event, expected) in [
            (0, false, Ok("http"), Wait("http", Duration::from_secs(24))),
            (
                23,
                false,
                Ok("runtime"),
                Wait("runtime", Duration::from_secs(1)),
            ),
            (24, false, Err(Timeout), Warn("http")),
            (24, true, Err(Timeout), Wait("http", Duration::from_secs(1))),
            (
                24,
                true,
                Ok("cleanup"),
                Wait("cleanup", Duration::from_secs(1)),
            ),
            (25, true, Err(Timeout), Exit(124)),
            (26, false, Ok("runtime"), Exit(124)),
            (25, true, Err(Disconnected), Done),
        ] {
            assert_eq!(
                watch(Duration::from_secs(elapsed), "http", warned, event),
                expected
            );
        }
    }

    #[test]
    fn stalled_second_cleanup_leaves_it_and_the_untouched_tail() {
        let mut drain = Drain::default();
        drain.track_panels(["adapter-a", "adapter-b", "adapter-c"]);
        let observer = drain.panels.clone();
        drain.panel_exited();
        assert_eq!(observer.unfinished(), ["adapter-b", "adapter-c"]);
        assert_eq!(watch(Duration::from_secs(25), "owner cleanup", true,
            Err(mpsc::RecvTimeoutError::Timeout)), Watch::Exit(124));
        drain.panel_exited();
        drain.panel_exited();
        assert!(observer.unfinished().is_empty());
    }

    #[test]
    fn the_runners_get_what_http_left_before_the_hard_limit() {
        for (elapsed, left) in [(0, 23), (2, 21), (20, 3), (23, 0), (30, 0)] {
            assert_eq!(for_runners(Duration::from_secs(elapsed)), Duration::from_secs(left));
        }
    }

    #[test]
    fn only_a_subscription_is_ended_by_the_stop() {
        let events = "text/event-stream; charset=utf-8";
        for (method, kind, expected) in [
            (Method::GET, Some("text/event-stream"), true),
            (Method::GET, Some(events), true),
            (Method::POST, Some(events), false),
            (Method::GET, Some("application/json"), false),
            (Method::GET, None, false),
        ] {
            let kind = kind.map(HeaderValue::from_static);
            assert_eq!(endless(&method, kind.as_ref()), expected, "{method} {kind:?}");
        }
    }

    #[test]
    fn a_long_answer_never_takes_the_time_of_the_runners() {
        for (elapsed, alone) in [(0, 11), (4, 7), (11, 0), (30, 0)] {
            assert_eq!(http_alone(Duration::from_secs(elapsed)), Duration::from_secs(alone));
        }
        let left = for_runners(http_alone(Duration::ZERO));
        assert_eq!(herder::adapters::ahap::patience(left), herder::adapters::ahap::patience(Duration::MAX));
    }

    #[test]
    fn drain_deadlines_share_the_signal_epoch() {
        for (elapsed, http, total) in [(0, 20, 25), (19, 1, 6), (20, 0, 5), (24, 0, 1), (30, 0, 0)]
        {
            assert_eq!(
                remaining(Duration::from_secs(elapsed)),
                (Duration::from_secs(http), Duration::from_secs(total))
            );
        }
    }
}
