//! One stop budget covers HTTP, Tokio teardown (including blocking tasks) and lease cleanup.
use axum::{
    Router,
    body::{Body, Bytes},
    extract::Request,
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
use tokio::{net::TcpListener, runtime::Handle, sync::oneshot};

/// Pure: how long HTTP may go on before the runners are dismissed beside it. An open page can hold it to its own limit, and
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

#[derive(Debug, PartialEq)]
enum Watch {
    Wait(&'static str, Duration),
    Warn(&'static str),
    Exit,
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
        Watch::Exit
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
struct ResponseBody(Body, Arc<Counts>);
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

#[derive(Default)]
pub struct Drain {
    // Dropped after Ownership::finish, not when the HTTP future returns.
    phase: Option<mpsc::Sender<&'static str>>,
}

impl Drain {
    pub fn phase(&self, phase: &'static str) {
        if let Some(tx) = &self.phase {
            let _ = tx.send(phase);
        }
    }

    pub async fn serve(
        &mut self,
        listener: TcpListener,
        app: Router,
        signal: impl Future<Output = ()>,
        dismiss: impl FnOnce(Duration) + Send + 'static,
    ) -> io::Result<()> {
        let counts = Arc::new(Counts::default());
        let requests = counts.clone();
        let app = app.layer(middleware::from_fn(move |req: Request, next: Next| {
            let counts = requests.clone();
            async move {
                counts.handlers.fetch_add(1, Ordering::Relaxed);
                let _handler = Handler(counts.clone());
                next.run(req).await.map(|body| {
                    counts.bodies.fetch_add(1, Ordering::Relaxed);
                    Body::new(ResponseBody(body, counts))
                })
            }
        }));
        let (stop, stopped) = oneshot::channel();
        let server = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(async {
            let _ = stopped.await;
        })
        .into_future();
        tokio::pin!(server);
        tokio::select! {
            result = &mut server => return result,
            _ = signal => {}
        }
        let started = Instant::now();
        let _ = stop.send(());
        let metrics = Handle::current().metrics();
        let (tx, rx) = mpsc::channel();
        self.phase = Some(tx);
        let pending = counts.clone();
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
                        Watch::Exit => std::process::exit(0),
                        Watch::Warn(next) => {
                            warned = true;
                            phase = next;
                            event = Ok(phase);
                            let pending = pending.clone();
                            let metrics = metrics.clone();
                            // The deadline must not wait for a full stderr pipe.
                            let _ = std::thread::Builder::new().spawn(move || {
                                pending.report(
                                    &format!("hard deadline approaching during {phase}"),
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
            (25, true, Err(Timeout), Exit),
            (26, false, Ok("runtime"), Exit),
            (25, true, Err(Disconnected), Done),
        ] {
            assert_eq!(
                watch(Duration::from_secs(elapsed), "http", warned, event),
                expected
            );
        }
    }

    #[test]
    fn the_runners_get_what_http_left_before_the_hard_limit() {
        for (elapsed, left) in [(0, 23), (2, 21), (20, 3), (23, 0), (30, 0)] {
            assert_eq!(for_runners(Duration::from_secs(elapsed)), Duration::from_secs(left));
        }
    }

    #[test]
    fn an_open_page_never_takes_the_time_of_the_runners() {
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
