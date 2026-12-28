//! The HTML page of `GET /api/sessions/{harness}/{id}/visualization`. It lists
//! the session's messages in order, escaped. The interactive graph of the TS
//! server is not ported; the page says so instead of pretending to be it.
use serde_json::Value;

/// Escapes text for an HTML element or a quoted attribute.
pub(super) fn escape_html(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '&' => "&amp;".to_owned(),
            '<' => "&lt;".to_owned(),
            '>' => "&gt;".to_owned(),
            '"' => "&quot;".to_owned(),
            '\'' => "&#39;".to_owned(),
            other => other.to_string(),
        })
        .collect()
}

/// One message as a block: its role as a class and label, its text as body.
fn message_block(message: &Value) -> String {
    let role = message["role"].as_str().unwrap_or("unknown");
    let text = message["text"].as_str().unwrap_or("");
    format!(
        "<article class=\"message {role}\"><h2>{label}</h2><pre>{body}</pre></article>\n",
        role = escape_html(role),
        label = escape_html(role),
        body = escape_html(text),
    )
}

/// The whole page for one session.
pub(super) fn visualization_page(session: &Value, messages: &[Value]) -> String {
    let title = session["title"]
        .as_str()
        .filter(|t| !t.is_empty())
        .or(session["id"].as_str())
        .unwrap_or("");
    let blocks: String = messages.iter().map(message_block).collect();
    format!(
        "<!doctype html>\n<html lang=\"ru\">\n<head>\n<meta charset=\"utf-8\">\n<title>История сессии · {title}</title>\n</head>\n<body>\n<h1>История сессии</h1>\n<p>Сообщений: {count}. Интерактивная визуализация пока не перенесена в Rust-сервер; ниже полный текст сообщений по порядку.</p>\n{blocks}</body>\n</html>\n",
        title = escape_html(title),
        count = messages.len(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn text_is_escaped_for_html() {
        assert_eq!(
            escape_html(r#"<a href="x">'&'</a>"#),
            "&lt;a href=&quot;x&quot;&gt;&#39;&amp;&#39;&lt;/a&gt;"
        );
        assert_eq!(escape_html("plain текст"), "plain текст");
    }

    #[test]
    fn page_lists_messages_and_escapes_them() {
        let session = json!({"id": "s1", "title": "<b>T</b>"});
        let messages = [json!({"role": "user", "text": "<script>x</script>"})];
        let page = visualization_page(&session, &messages);
        assert!(page.contains("История сессии · &lt;b&gt;T&lt;/b&gt;"));
        assert!(page.contains("Сообщений: 1."));
        assert!(page.contains("&lt;script&gt;x&lt;/script&gt;"));
        assert!(!page.contains("<script>"));
        assert!(
            visualization_page(&json!({"id": "s2"}), &[])
                .contains("<title>История сессии · s2</title>")
        );
    }
}
