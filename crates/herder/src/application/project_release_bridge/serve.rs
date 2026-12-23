use super::*;

/// One bounded JSON line produces one envelope. No request or credential is
/// copied into error text. EOF deliberately leaves a held guard unresolved.
pub fn serve_json_lines(
    config_path: &Path,
    mut input: impl BufRead,
    mut output: impl Write,
) -> io::Result<()> {
    let mut bridge = Bridge::open(config_path);
    let dir = super::super::lease_queue::directory();
    let mut last_resource = config_path.to_string_lossy().into_owned();
    loop {
        let mut line = Vec::new();
        let count = input
            .by_ref()
            .take((MAX_LINE + 1) as u64)
            .read_until(b'\n', &mut line)?;
        if count == 0 {
            return Ok(());
        }
        if count > MAX_LINE {
            write_lease_envelope(
                &mut output,
                Err(invalid()),
                &super::super::lease_queue::files(&dir, &last_resource),
            )?;
            return Ok(());
        }
        let request = serde_json::from_slice::<BridgeRequest>(&line);
        let finished = request
            .as_ref()
            .is_ok_and(|r| r.action == BridgeAction::Finished);
        let resource = request.as_ref().ok().and_then(|r| {
            bridge
                .as_ref()
                .ok()
                .and_then(|b| b.mapping(r).ok())
                .map(|m| m.resource_ref.0.clone())
                .or_else(|| r.project.as_ref().map(|p| p.to_string_lossy().into_owned()))
        });
        if let Some(resource) = resource {
            last_resource = resource;
        }
        let paths = super::super::lease_queue::files(&dir, &last_resource);
        let result = request
            .map_err(|_| invalid())
            .and_then(|r| match &mut bridge {
                Ok(b) => b.handle(r),
                Err(error) => Err(*error),
            });
        let result = match result {
            Err(BridgeError("io_unavailable")) => {
                crate::qlog!("release lease unavailable_proceeding");
                Ok(json!({"lease":"unavailable_proceeding"}))
            }
            other => other,
        };
        let success = result.is_ok();
        write_lease_envelope(&mut output, result, &paths)?;
        if finished && success {
            return Ok(());
        }
    }
}
pub(crate) fn write_lease_envelope(
    output: &mut impl Write,
    result: Result<Value>,
    paths: &Value,
) -> io::Result<()> {
    let envelope = match result {
        Ok(mut result) => {
            result["files"] = paths.clone();
            json!({"ok":true,"result":result})
        }
        Err(error) => json!({"ok":false,"error":error.0,"files":paths}),
    };
    write_line(output, envelope)
}

pub(crate) fn write_envelope(output: &mut impl Write, result: Result<Value>) -> io::Result<()> {
    let envelope = match result {
        Ok(result) => json!({"ok":true,"result":result}),
        Err(error) => json!({"ok":false,"error":error.0}),
    };
    write_line(output, envelope)
}

pub(crate) fn write_line(output: &mut impl Write, envelope: Value) -> io::Result<()> {
    serde_json::to_writer(&mut *output, &envelope).map_err(io::Error::other)?;
    output.write_all(b"\n")?;
    output.flush()
}
