//! A chat that works through commands it writes. The model thinks aloud as long as it likes and ends its answer with one
//! fenced `run` block, a bash script; herder runs it and sends the output as the next message, until an answer ends without
//! a block (`DONE: ...`). Only a message that begins with `@run <host>:<absolute folder>` turns it on: without the word
//! nothing in an answer is ever run.
//!
//! Pure and shared: no adapter is named here. A web chat adapter reads the raw markdown of its messages, asks `turn::next`
//! what comes next, runs `wrap::script` through the shell of the host, answers with `output::message` and paces its sends
//! with `pace::gate`.

pub mod ask;
pub mod blank;
pub mod block;
pub mod checks;
pub mod ledger;
pub mod nudge;
pub mod output;
pub mod pace;
pub mod sent;
pub mod stall;
pub mod turn;
pub mod wrap;
