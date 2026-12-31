//! The native answer stream belongs to the same detached worker as the turn.
//! Only one actor owns CLI stdin; typed IPC requests and native stdout are
//! handled sequentially, and no user form is answered by generic text.
use super::idle::{supervise_until, OutputPulse};
use super::{ended, event, observe_frame, only_lost_jobs, CliExit, IdleLimit, Outcome};
use crate::adapters::claude::{
    native_questions::MAX_STREAM_FRAME,
    native_stream::{NativeStream, StreamEvent},
    owner_ipc::{ChildChannel, OwnerCommand},
};
use serde_json::Value;
use std::{
    io::{self, BufRead, BufReader, Read},
    path::Path,
    process::{Child, ChildStdout},
    sync::{
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc, OnceLock,
    },
    thread,
    time::{Duration, Instant},
};
const MAX_FRAME: u64 = MAX_STREAM_FRAME as u64;
const POLL: Duration = Duration::from_millis(50);
const POST_RESULT_DRAIN: Duration = Duration::from_secs(60);

pub(super) fn drive(
    mut child: Child,
    stdout: ChildStdout,
    channel: ChildChannel,
    prompt: String,
    session: &str,
    usage: &Path,
    stop: &Path,
) -> io::Result<Outcome> {
    let scope = channel.dispatcher_scope();
    let input = child.stdin.take().ok_or(io::ErrorKind::BrokenPipe)?;
    let pulse = OutputPulse::default();
    let stdout = pulse.reader(stdout);
    let (send, receive) = mpsc::sync_channel::<io::Result<Vec<u8>>>(8);
    // Bounded reader; the turn actor never blocks on a partial CLI frame.
    thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        loop {
            let mut line = Vec::new();
            match (&mut reader)
                .take(MAX_FRAME + 1)
                .read_until(b'\n', &mut line)
            {
                Ok(0) => break,
                Ok(n) if n as u64 <= MAX_FRAME && line.last() == Some(&b'\n') => {
                    if send.send(Ok(line)).is_err() {
                        break;
                    }
                }
                Ok(_) => {
                    let _ = send.send(Err(io::ErrorKind::InvalidData.into()));
                    break;
                }
                Err(error) => {
                    let _ = send.send(Err(error));
                    break;
                }
            }
        }
    });

    let limit = IdleLimit::configured();
    let waiting_for_owner = AtomicBool::new(false);
    let cancel = AtomicBool::new(false);
    let terminal_at = OnceLock::<Instant>::new();
    let drain_expired = || {
        terminal_at
            .get()
            .is_some_and(|at| at.elapsed() >= POST_RESULT_DRAIN)
    };
    thread::scope(|threads| {
        // Supervise independently so a CLI that stops reading its input
        // cannot block timeout/stop handling in the native stream actor.
        let watch = threads.spawn(|| {
            supervise_until(
                &mut child,
                || stop.exists() || cancel.load(Relaxed) || drain_expired(),
                limit,
                || pulse.take() || waiting_for_owner.load(Relaxed) || terminal_at.get().is_some(),
            )
        });
        let outcome = (|| -> io::Result<Outcome> {
            let mut native = NativeStream::begin(scope.clone(), prompt, input)
                .map_err(|_| io::ErrorKind::InvalidData)?;
            let mut result = Outcome::Unknown;
            let mut terminal = false;
            let mut drain_until = None;
            // A turn works on without its owner, as a herder restart replaces it.
            // Only an open form needs one: such a turn is cut and asks again.
            let mut owner = Some(channel);
            loop {
                if stop.exists() {
                    return Ok(Outcome::Stopped);
                }
                if !terminal {
                    let command = owner.as_mut().and_then(|channel| match channel.ready() {
                        Ok(false) => None,
                        Ok(true) => Some(channel.receive().ok().flatten()),
                        Err(_) => Some(None),
                    });
                    if let Some(command) = command {
                        // Once a choice arrives, writing it is CLI work again.
                        waiting_for_owner.store(false, Relaxed);
                        let submitted = match command {
                            Some(OwnerCommand::Answer { id, selections }) => {
                                let dispatch = native
                                    .answer(&scope, &id, &selections)
                                    .map_err(|_| io::ErrorKind::InvalidData)?;
                                Some((id, dispatch))
                            }
                            Some(OwnerCommand::Decline { id }) => {
                                let dispatch = native
                                    .decline(&scope, &id)
                                    .map_err(|_| io::ErrorKind::InvalidData)?;
                                Some((id, dispatch))
                            }
                            None => None,
                        };
                        owner = owner
                            .zip(submitted)
                            .and_then(|(mut channel, (id, dispatch))| {
                                channel.submitted(&id, dispatch).ok().map(|_| channel)
                            });
                    }
                    let pending = !native.pending().is_empty();
                    if owner.is_none() && pending {
                        return Ok(Outcome::Cut);
                    }
                    // An open question is intentional inactivity, not a hung CLI.
                    waiting_for_owner.store(pending, Relaxed);
                }
                if watch.is_finished() {
                    let deadline =
                        *drain_until.get_or_insert_with(|| Instant::now() + Duration::from_secs(1));
                    if Instant::now() >= deadline {
                        return Ok(result);
                    }
                }
                match receive.recv_timeout(POLL) {
                    Ok(Ok(line)) if !terminal => {
                        let value: Value = serde_json::from_slice(&line)
                            .map_err(|_| io::ErrorKind::InvalidData)?;
                        if let StreamEvent::Question(event) = native
                            .receive(&line)
                            .map_err(|_| io::ErrorKind::InvalidData)?
                        {
                            match owner.as_mut().map(|channel| channel.publish(event)) {
                                Some(Err(error)) if error.kind() == io::ErrorKind::InvalidData => {
                                    return Err(error);
                                }
                                Some(Err(_)) => owner = None,
                                _ => {}
                            }
                        }
                        let text =
                            std::str::from_utf8(&line).map_err(|_| io::ErrorKind::InvalidData)?;
                        observe_frame(text, &value, session, usage);
                        result = event(result, &value, session);
                        if value["type"] == "result"
                            && value["session_id"].as_str().is_none_or(|s| s == session)
                            && !only_lost_jobs(&result, &value)
                        {
                            native.close();
                            let _ = terminal_at.set(Instant::now());
                            waiting_for_owner.store(false, Relaxed);
                            terminal = true;
                        }
                    }
                    Ok(Err(error)) if !terminal => return Err(error),
                    Err(mpsc::RecvTimeoutError::Disconnected) if watch.is_finished() => {
                        return Ok(result);
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => thread::sleep(POLL),
                    _ => {}
                }
            }
        })();
        cancel.store(true, Relaxed);
        match watch
            .join()
            .map_err(|_| io::Error::other("CLI supervisor panicked"))??
        {
            CliExit::Idle => Ok(limit.failure()),
            CliExit::Exited(status) => outcome.map(|result| ended(result, status)),
            CliExit::Stopped if stop.exists() => Ok(Outcome::Stopped),
            // A valid terminal frame remains authoritative if only exit hooks hung.
            CliExit::Stopped if drain_expired() => outcome,
            CliExit::Stopped => outcome.map(|result| match result {
                Outcome::Answer(_) => Outcome::Unknown,
                other => other,
            }),
        }
    })
}
