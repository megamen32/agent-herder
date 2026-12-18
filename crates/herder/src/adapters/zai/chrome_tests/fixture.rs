use super::*;

pub(super) struct Chrome(Child);

impl Drop for Chrome {
    fn drop(&mut self) {
        drop(self.0.stdin.take());
        let _ = self.0.wait();
    }
}

pub(super) async fn fixture(args: &[&str]) -> (Chrome, ZaiReader) {
    let mut chrome = Chrome(
        Command::new("node")
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/src/adapters/zai/chrome_fixture.mjs"
            ))
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("start local Z.ai Chrome fixture"),
    );
    let mut line = String::new();
    BufReader::new(chrome.0.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let info: Value = serde_json::from_str(&line).expect("fixture CDP endpoint and context");
    let scope: String = Sha256::digest(b"fixture-account")
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let reader = ZaiReader::create_new_chat(
        info["endpoint"].as_str().unwrap(),
        "fixture-node",
        "fixture-instance",
        info["browserContextId"].as_str().unwrap(),
        &scope,
        Some(9222),
    )
    .await
    .unwrap();
    (chrome, reader)
}

pub(super) async fn page(reader: &mut ZaiReader, expression: &str) -> Value {
    reader.connection_mut().evaluate(expression).await.unwrap()
}

pub(super) fn file(name: &str, mime_type: &str, data_base64: &str) -> BrowserAttachment {
    BrowserAttachment {
        name: name.into(),
        mime_type: mime_type.into(),
        data_base64: data_base64.into(),
    }
}
