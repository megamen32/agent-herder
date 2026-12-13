use super::*;
use std::io::{self, BufRead, Read, Write};

const MAX: u64 = 4 * 1024 * 1024;

/// One connection. The supervisor owns the deadline and process lifetime.
pub fn serve(
    profile: &Profile<'_>,
    mut input: impl BufRead,
    mut output: impl Write,
    mut invoke: impl FnMut(&Call) -> Result<Value, Fault>,
) -> io::Result<()> {
    let mut phase = Phase::New;
    let mut line = Vec::new();
    loop {
        line.clear();
        match input.by_ref().take(MAX + 1).read_until(b'\n', &mut line)? as u64 {
            0 => return Ok(()),
            n if n > MAX => return Err(io::ErrorKind::InvalidData.into()),
            _ => (),
        }
        let (id, action) = profile.dispatch(phase, &line);
        let stop = matches!(action, Ok(Action::Shutdown));
        let result = action.and_then(|a| {
            let result = match &a {
                Action::Initialized(v) => Ok(v.clone()),
                Action::Invoke(call) => call.finish(invoke(call)),
                Action::Shutdown => Ok(Value::Null),
            };
            phase = profile.advance(phase, &a, result.is_ok());
            result
        });
        let mut bytes = serde_json::to_vec(&reply(id.clone(), result))?;
        if bytes.len() >= MAX as usize {
            bytes = serde_json::to_vec(&reply(id, Err(fault(-32001, "Frame too large"))))?;
        }
        output.write_all(&bytes)?;
        output.write_all(b"\n")?;
        output.flush()?;
        if stop {
            return Ok(());
        }
    }
}
