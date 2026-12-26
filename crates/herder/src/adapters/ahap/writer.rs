//! The writer reports whether the local pipe accepted any bytes. A timeout,
//! lost acknowledgement or failure after a positive write is never proof.
use std::{
    io::{self, Write},
    process::ChildStdin,
    sync::mpsc,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Failure {
    NotWritten,
    MaybeWritten,
}
pub(super) enum Order {
    Write(Vec<u8>, mpsc::SyncSender<Result<(), Failure>>),
    /// Close the pipe: the runner sees the end of its input.
    HangUp,
}
pub(super) type Writer = mpsc::Sender<Order>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FirstDecision {
    RetrySyscall,
    Progress(usize),
    Reject(Failure),
}

/// The Write contract promises that an Err wrote no bytes. An interrupted
/// first syscall may be retried; a zero/error before progress proves absence.
fn classify_first(result: Result<usize, io::ErrorKind>) -> FirstDecision {
    match result {
        Ok(0) => FirstDecision::Reject(Failure::NotWritten),
        Ok(n) => FirstDecision::Progress(n),
        Err(io::ErrorKind::Interrupted) => FirstDecision::RetrySyscall,
        Err(_) => FirstDecision::Reject(Failure::NotWritten),
    }
}

/// After any positive write, even a failed flush or zero-length follow-up
/// cannot prove the frame was never seen.
fn classify_after_progress(result: Result<(), io::ErrorKind>) -> Result<(), Failure> {
    result.map_err(|_| Failure::MaybeWritten)
}

fn first_write(out: &mut impl Write, data: &[u8]) -> Result<usize, Failure> {
    loop {
        let observed = out.write(data).map_err(|e| e.kind());
        match classify_first(observed) {
            FirstDecision::RetrySyscall => continue,
            FirstDecision::Progress(n) => return Ok(n),
            FirstDecision::Reject(failure) => return Err(failure),
        }
    }
}

fn write_frame(out: &mut impl Write, data: &[u8]) -> Result<(), Failure> {
    let n = first_write(out, data)?;
    let observed = out.write_all(&data[n..])
        .and_then(|()| out.flush())
        .map_err(|e| e.kind());
    classify_after_progress(observed)
}

pub(super) fn writes(mut input: ChildStdin, rx: mpsc::Receiver<Order>) {
    while let Ok(Order::Write(data, result)) = rx.recv() {
        let written = write_frame(&mut input, &data);
        let failed = written.is_err();
        let _ = result.send(written);
        if failed {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Pipe { writes: std::vec::IntoIter<io::Result<usize>>, flush: bool }
    impl Write for Pipe {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> { self.writes.next().unwrap() }
        fn flush(&mut self) -> io::Result<()> { if self.flush { Ok(()) } else { Err(io::ErrorKind::BrokenPipe.into()) } }
    }
    #[test]
    fn first_observation_decides_without_io() {
        use FirstDecision::*;
        use io::ErrorKind::{BrokenPipe, Interrupted, Other};
        for (observed, expected) in [
            (Ok(0), Reject(Failure::NotWritten)),
            (Ok(1), Progress(1)),
            (Ok(16), Progress(16)),
            (Err(Interrupted), RetrySyscall),
            (Err(BrokenPipe), Reject(Failure::NotWritten)),
            (Err(Other), Reject(Failure::NotWritten)),
        ] {
            assert_eq!(classify_first(observed), expected);
        }
    }
    #[test]
    fn after_progress_no_error_can_prove_absence() {
        use io::ErrorKind::{BrokenPipe, Interrupted, WriteZero, Other};
        for kind in [BrokenPipe, Interrupted, WriteZero, Other] {
            assert_eq!(classify_after_progress(Err(kind)), Err(Failure::MaybeWritten));
        }
        assert_eq!(classify_after_progress(Ok(())), Ok(()));
    }
    #[test]
    fn only_zero_written_bytes_prove_non_submission() {
        use io::ErrorKind::{BrokenPipe, Interrupted};
        use Failure::*;
        for (steps, flush, expected) in [
            (vec![Err(BrokenPipe.into())], true, Err(NotWritten)),
            (vec![Ok(0)], true, Err(NotWritten)),
            (vec![Err(Interrupted.into()), Err(BrokenPipe.into())], true, Err(NotWritten)),
            (vec![Ok(1), Err(BrokenPipe.into())], true, Err(MaybeWritten)),
            (vec![Ok(1), Ok(0)], true, Err(MaybeWritten)),
            (vec![Ok(3)], false, Err(MaybeWritten)),
            (vec![Ok(3)], true, Ok(())),
        ] {
            assert_eq!(write_frame(&mut Pipe { writes: steps.into_iter(), flush }, b"abc"), expected);
        }
    }
}
