use super::{Draft, Provider};

fn title(native: &str, prompt: &str, remote: &str) -> String {
    let name = native.trim();
    if !name.is_empty()
        && name != remote
        && !name.starts_with("chatgpt::")
        && !matches!(
            name.to_lowercase().as_str(),
            "herder" | "chatgpt" | "new chat" | "новый чат" | "новый чат chatgpt"
        )
    {
        return name.to_owned();
    }
    prompt
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(60)
        .collect()
}

pub(super) fn draft(provider: Provider, d: &Draft, native: Option<&str>) -> String {
    if provider != Provider::ChatGpt {
        return d.title.clone();
    }
    let prompt = d.chatgpt_attempt.as_ref().map_or("", |a| a.text.as_str());
    title(
        native.unwrap_or(&d.title),
        prompt,
        d.remote_id.as_deref().unwrap_or_default(),
    )
}

pub(super) fn remote(provider: Provider, id: &str, native: &str) -> String {
    if provider == Provider::ChatGpt {
        title(native, "", id)
    } else {
        id.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conversation_titles() {
        for (native, prompt, expected) in [
            ("  Real title ", "Different prompt", "Real title"),
            ("Herder", "  Первый\n вопрос", "Первый вопрос"),
            ("New chat", "Prompt", "Prompt"),
            ("chatgpt::abc", "Prompt", "Prompt"),
            ("abc", "Prompt", "Prompt"),
            ("", "", ""),
        ] {
            assert_eq!(title(native, prompt, "abc"), expected);
        }
        assert_eq!(title("", &"💡".repeat(65), "abc"), "💡".repeat(60));
    }
}
