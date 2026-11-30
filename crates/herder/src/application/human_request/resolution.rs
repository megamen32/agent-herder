pub fn delivery_key(request_id: &str) -> String {
    format!("human-request:{request_id}")
}

/// Neither the opaque provider handle nor a secret answer belongs in the transcript.
pub fn continuation(request_id: &str) -> String {
    format!(
        "Human request {request_id} has been answered. Read its canonical result with human_request.get for this session."
    )
}
