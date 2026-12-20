//! Effect edge for Hermes AHAP events: the job shell sends events into the same
//! ordered queue that carries stdin frames, so `serve_stream` multiplexes both.
use crate::adapters::ahap_contract::HarnessEvent;
use crate::adapters::ahap_dispatch::connection::Input;
use std::{io, sync::mpsc};

pub(super) type Tx = mpsc::Sender<Option<io::Result<Input>>>;

/// Sends one event to the stream. A closed queue means the connection ended; the event is dropped.
pub(super) fn emit(tx: Option<&Tx>, event: HarnessEvent) {
    if let Some(tx) = tx {
        let _ = tx.send(Some(Ok(Input::Event(event))));
    }
}
