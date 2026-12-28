fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Keep the source next to each balanced HTML fragment for plain retries.
pub fn chunks(mut s: &str) -> Vec<(String, String)> {
    let mut result = vec![];
    let (mut raw, mut html) = (String::new(), String::new());
    while !s.is_empty() {
        let mut n = s.chars().next().unwrap().len_utf8();
        let mut rendered = escape(&s[..n]);
        for (mark, tag) in [
            ("```", "pre"),
            ("`", "code"),
            ("**", "b"),
            ("*", "i"),
            ("_", "i"),
        ] {
            if let Some((inner, _)) = s.strip_prefix(mark).and_then(|v| v.split_once(mark)) {
                let fragment = format!("<{tag}>{}</{tag}>", escape(inner));
                if !inner.is_empty() && fragment.len() < 4096 {
                    n = inner.len() + 2 * mark.len();
                    rendered = fragment;
                }
                break;
            }
        }
        if let Some((label, rest)) = s.strip_prefix('[').and_then(|v| v.split_once("]("))
            && let Some((url, _)) = rest.split_once(')')
            && (url.starts_with("https://") || url.starts_with("http://"))
        {
            let link = format!("<a href=\"{}\">{}</a>", escape(url), escape(label));
            if link.len() < 4096 {
                n = label.len() + url.len() + 4;
                rendered = link;
            }
        }
        if html.len() + rendered.len() >= 4096 {
            result.push((std::mem::take(&mut raw), std::mem::take(&mut html)));
        }
        raw.push_str(&s[..n]);
        html.push_str(&rendered);
        s = &s[n..];
    }
    if !raw.is_empty() {
        result.push((raw, html));
    }
    result
}
