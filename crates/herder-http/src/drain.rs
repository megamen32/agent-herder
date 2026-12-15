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

fn remaining(elapsed: Duration) -> (Duration, Duration) {
    // Keep five seconds for runtime teardown, then five more before systemd's SIGKILL.
    (
        Duration::from_secs(20).saturating_sub(elapsed),
        Duration::from_secs(25).saturating_sub(elapsed),
    )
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
        eprintln!(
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
                let mut warning = Some((pending, metrics));
                loop {
                    let left = remaining(started.elapsed()).1;
                    let wait = if warning.is_some() {
                        left.saturating_sub(Duration::from_secs(1))
                    } else {
                        left
                    };
                    match rx.recv_timeout(wait) {
                        Ok(next) => phase = next,
                        Err(mpsc::RecvTimeoutError::Disconnected) => return,
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            let Some((pending, metrics)) = warning.take() else {
                                std::process::exit(0);
                            };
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
        match tokio::time::timeout(remaining(started.elapsed()).0, server).await {
            Ok(result) => result,
            Err(_) => {
                counts.report(
                    "HTTP deadline; cancelling runtime",
                    Handle::current().metrics().num_alive_tasks(),
                );
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
