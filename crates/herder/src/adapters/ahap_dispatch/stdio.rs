use super::connection::{Connection, Delivery, Input, Observation, Step};
use super::*;
use std::io::{self, BufRead, Read, Write};

pub(super) const MAX: u64 = 4 * 1024 * 1024;

/// One connection. The supervisor owns the deadline and process lifetime.
pub fn serve(
    profile: &Profile<'_>,
    mut input: impl BufRead,
    output: impl Write,
    mut invoke: impl FnMut(&Call) -> Result<Value, Fault>,
) -> io::Result<()> {
    let frames = std::iter::from_fn(|| {
        let mut line = Vec::new();
        match input.by_ref().take(MAX + 1).read_until(b'\n', &mut line) {
            Ok(0) => None,
            Ok(_) => Some(Ok(Input::Request(line))),
            Err(e) => Some(Err(e)),
        }
    });
    serve_stream(
        profile,
        Delivery::from_setting(std::env::var("AHAP_EVENT_DELIVERY").ok().as_deref()),
        frames,
        output,
        |call| Observation::Reply(invoke(call)),
    )
}

/// Event-capable profiles multiplex bounded stdin frames and provider events
/// onto a fresh stream per connection, including while stdin is idle.
pub fn serve_stream(
    profile: &Profile<'_>,
    mode: Delivery,
    inputs: impl IntoIterator<Item = io::Result<Input>>,
    mut output: impl Write,
    mut invoke: impl FnMut(&Call) -> Observation,
) -> io::Result<()> {
    let mut connection = Connection::new(mode);
    for input in inputs {
        let input = input?;
        if matches!(&input,Input::Request(line) if line.len()>MAX as usize) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let frame = match connection.step(profile, input) {
            Step::Ignore => continue,
            Step::Emit(frame) => frame,
            Step::Invoke(id, call) => {
                let observation = invoke(&call);
                connection.complete(profile, id, call, observation)
            }
        };
        let mut bytes = serde_json::to_vec(&frame)?;
        if bytes.len() >= MAX as usize {
            let id = frame.get("id").cloned().ok_or(io::ErrorKind::InvalidData)?;
            bytes = serde_json::to_vec(&reply(id, Err(fault(-32001, "Frame too large"))))?;
        }
        output.write_all(&bytes)?;
        output.write_all(b"\n")?;
        output.flush()?;
        if connection.closed() {
            return Ok(());
        }
    }
    Ok(())
}
