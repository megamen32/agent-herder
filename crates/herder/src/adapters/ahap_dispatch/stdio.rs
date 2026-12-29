use super::connection::{Connection, Delivery, Input, Observation, Step};
use super::*;
use std::io::{self, BufRead, Read, Write};

pub(crate) const MAX: u64 = 4 * 1024 * 1024;

/// One connection. The supervisor owns the deadline and process lifetime.
pub fn serve(
    profile: &Profile<'_>,
    input: impl BufRead,
    output: impl Write,
    mut invoke: impl FnMut(&Call) -> Result<Value, Fault>,
) -> io::Result<()> {
    serve_stream(
        profile,
        Delivery::from_setting(std::env::var("AHAP_EVENT_DELIVERY").ok().as_deref()),
        frames(input),
        output,
        |call| Observation::Reply(invoke(call)),
    )
}

pub(crate) fn frames(mut input: impl BufRead) -> impl Iterator<Item = io::Result<Input>> {
    std::iter::from_fn(move || {
        let mut line = Vec::new();
        match input.by_ref().take(MAX + 1).read_until(b'\n', &mut line) {
            Ok(0) => None,
            Ok(n) if n > MAX as usize => Some(Err(io::ErrorKind::InvalidData.into())),
            Ok(_) => Some(Ok(Input::Request(line))),
            Err(e) => Some(Err(e)),
        }
    })
}

/// Event-capable profiles multiplex bounded stdin frames and provider events
/// onto a fresh stream per connection, including while stdin is idle.
pub fn serve_stream(
    profile: &Profile<'_>,
    mode: Delivery,
    inputs: impl IntoIterator<Item = io::Result<Input>>,
    output: impl Write,
    invoke: impl FnMut(&Call) -> Observation,
) -> io::Result<()> {
    serve_with_private(profile,mode,inputs,output,invoke, |_| None)
}

/// Private native Claude owner path; no public MethodSpec was added.
pub(in crate::adapters) fn serve_owned_claude_stream(
    profile:&Profile<'_>, inputs:impl IntoIterator<Item=io::Result<Input>>,
    output:impl Write, invoke:impl FnMut(&Call)->Observation,
    private:impl FnMut(&[u8])->Option<Value>,
)->io::Result<()>{
    serve_with_private(profile,Delivery::Push,inputs,output,invoke,private)
}

fn serve_with_private(
    profile:&Profile<'_>, mode:Delivery, inputs:impl IntoIterator<Item=io::Result<Input>>,
    mut output:impl Write, mut invoke:impl FnMut(&Call)->Observation,
    mut private:impl FnMut(&[u8])->Option<Value>,
)->io::Result<()>{
    let mut connection = Connection::new(mode);
    for input in inputs {
        let input = input?;
        if matches!(&input,Input::Request(line) if line.len()>MAX as usize) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        if connection.private_owner_ready() && let Input::Request(line)=&input
            && let Some(frame)=private(line) {
            write_frame(&mut output,frame)?;
            continue;
        }
        let frame = match connection.step(profile, input) {
            Step::Ignore => continue,
            Step::Emit(frame) => frame,
            Step::Invoke(id, call) => {
                let observation = invoke(&call);
                connection.complete(profile, id, call, observation)
            }
        };
        write_frame(&mut output, frame)?;
        if connection.closed() {
            return Ok(());
        }
    }
    Ok(())
}

pub(crate) fn write_frame(mut output: impl Write, frame: Value) -> io::Result<()> {
    let mut bytes = serde_json::to_vec(&frame)?;
    if bytes.len() >= MAX as usize {
        let id = frame.get("id").cloned().ok_or(io::ErrorKind::InvalidData)?;
        bytes = serde_json::to_vec(&reply(id, Err(fault(-32001, "Frame too large"))))?;
    }
    output.write_all(&bytes)?;
    output.write_all(b"\n")?;
    output.flush()
}
