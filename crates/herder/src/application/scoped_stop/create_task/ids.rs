use super::*;

pub(in crate::application::scoped_stop) fn random_task_id() -> Result<String, GateError> {
    let mut bytes = [0u8; 16];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .map_err(|_| GateError::Unavailable)?;
    Ok(format!(
        "create-operation:{}",
        bytes.iter().map(|b| format!("{b:02x}")).collect::<String>()
    ))
}
pub(in crate::application::scoped_stop) fn queue_process() -> Result<&'static str, GateError> {
    static PROCESS: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    if let Some(id) = PROCESS.get() {
        return Ok(id);
    }
    let id = random_task_id()?;
    Ok(PROCESS.get_or_init(|| id))
}
