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
pub(super) type PendingWrite = (Vec<u8>, mpsc::SyncSender<Result<(), Failure>>);
pub(super) type Writer = mpsc::Sender<PendingWrite>;

fn first_write(out: &mut impl Write, data: &[u8]) -> Result<usize, Failure> {
    loop {
        match out.write(data) {
            Ok(0) => return Err(Failure::NotWritten),
            Ok(n) => return Ok(n),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return Err(Failure::NotWritten),
        }
    }
}

fn write_frame(out: &mut impl Write, data: &[u8]) -> Result<(), Failure> {
    let n = first_write(out, data)?;
    out.write_all(&data[n..])
        .and_then(|()| out.flush())
        .map_err(|_| Failure::MaybeWritten)
}

pub(super) fn writes(mut input: ChildStdin, rx: mpsc::Receiver<PendingWrite>) {
    while let Ok((data, result)) = rx.recv() {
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
