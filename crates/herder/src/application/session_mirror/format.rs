//! Markdown as agents write it, as Telegram HTML in messages of a permitted size.

/// UTF-16 units of one message; Telegram takes 4096.
const LIMIT: usize = 4000;
/// Characters of one piece of a long code block.
const CODE: usize = 3000;

/// A piece that is never cut: its source and its balanced HTML.
type Atom = (String, String);

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn size(s: &str) -> usize {
    s.encode_utf16().count()
}

/// The text inside a pair of `mark` at the start of `s`: on one line, tight, and
/// not a part of a word, so `snake_case` and a list with `*` stay as they are.
fn emphasis<'a>(before: Option<char>, s: &'a str, mark: &str) -> Option<&'a str> {
    let outside = |c: Option<char>| c.is_none_or(|c| !c.is_alphanumeric() && !mark.contains(c));
    let line = s.strip_prefix(mark)?.split('\n').next()?;
    let (inner, _) = line.split_once(mark)?;
    let tight = !inner.is_empty() && inner.trim() == inner;
    (tight && outside(before) && outside(line[inner.len() + mark.len()..].chars().next())).then_some(inner)
}

/// The label and address of `[label](https://…)` at the start of `s`.
fn link(s: &str) -> Option<(&str, &str)> {
    let (label, rest) = s.strip_prefix('[')?.split_once("](")?;
    let (url, _) = rest.split_once(')')?;
    let web = url.starts_with("https://") || url.starts_with("http://");
    (web && !label.contains('\n') && !url.contains(char::is_whitespace)).then_some((label, url))
}

fn inline(line: &str) -> Vec<Atom> {
    let (mut atoms, mut at) = (vec![], 0);
    while let Some(first) = line[at..].chars().next() {
        let s = &line[at..];
        let before = line[..at].chars().next_back();
        let code = s.strip_prefix('`').and_then(|v| v.split_once('`')).map(|(inner, _)| inner).filter(|v| !v.is_empty());
        let (len, html) = if let Some(inner) = code {
            (inner.len() + 2, format!("<code>{}</code>", escape(inner)))
        } else if let Some((label, url)) = link(s) {
            (label.len() + url.len() + 4, format!("<a href=\"{}\">{}</a>", escape(url), escape(label)))
        } else if let Some(inner) = emphasis(before, s, "**") {
            (inner.len() + 4, format!("<b>{}</b>", html(&inline(inner))))
        } else if let Some(inner) = emphasis(before, s, "*").or_else(|| emphasis(before, s, "_")) {
            (inner.len() + 2, format!("<i>{}</i>", escape(inner)))
        } else {
            (first.len_utf8(), escape(&s[..first.len_utf8()]))
        };
        if size(&s[..len]) > LIMIT {
            atoms.extend(s[..len].chars().map(|c| (c.to_string(), escape(&c.to_string()))));
        } else {
            atoms.push((s[..len].to_owned(), html));
        }
        at += len;
    }
    atoms
}

fn html(atoms: &[Atom]) -> String {
    atoms.iter().map(|(_, html)| html.as_str()).collect()
}

fn code_block(lines: &[&str]) -> Vec<Atom> {
    let text: Vec<char> = lines.join("\n").chars().collect();
    let mut rest = text.as_slice();
    let mut atoms = vec![];
    while !rest.is_empty() {
        let room = rest.len().min(CODE);
        let cut = (room < rest.len()).then(|| rest[..room].iter().rposition(|c| *c == '\n')).flatten();
        let part: String = rest[..cut.map_or(room, |i| i + 1)].iter().collect();
        rest = &rest[part.chars().count()..];
        atoms.push((part.clone(), format!("<pre>{}</pre>", escape(&part))));
    }
    atoms
}

fn atoms(text: &str) -> Vec<Atom> {
    let lines: Vec<&str> = text.split('\n').collect();
    let (mut out, mut i) = (vec![], 0);
    while i < lines.len() {
        let line = lines[i];
        let words = line.trim_start();
        let indent = &line[..line.len() - words.len()];
        if words.starts_with("```") {
            let end = lines[i + 1..].iter().position(|l| l.trim() == "```").map(|n| i + 1 + n);
            if let Some(end) = end {
                out.extend(code_block(&lines[i + 1..end]));
                i = end;
            } else {
                out.extend(inline(line));
            }
        } else if let Some(title) = words.strip_prefix('#').map(|t| t.trim_start_matches('#')).filter(|t| t.starts_with(' ')) {
            out.push((line.to_owned(), format!("<b>{}</b>", html(&inline(title.trim())))));
        } else if let Some(item) = words.strip_prefix("* ").or_else(|| words.strip_prefix("- ")) {
            out.push((format!("{indent}• "), format!("{indent}• ")));
            out.extend(inline(item));
        } else {
            out.extend(inline(line));
        }
        i += 1;
        if i < lines.len() {
            out.push(("\n".into(), "\n".into()));
        }
    }
    out
}

/// The messages of a text: the source of each for a plain retry, and its HTML.
/// They are cut after a line, else after a word, when that leaves at least half.
pub fn chunks(text: &str) -> Vec<(String, String)> {
    let atoms = atoms(text);
    let (mut result, mut rest) = (vec![], atoms.as_slice());
    while !rest.is_empty() {
        let mut used = 0;
        let fits = rest.iter().take_while(|(raw, _)| { used += size(raw); used <= LIMIT }).count().max(1);
        let after = |mark: &str| rest[..fits].iter().rposition(|(raw, _)| raw == mark).map(|i| i + 1).filter(|n| *n > fits / 2);
        let cut = if fits == rest.len() { fits } else { after("\n").or_else(|| after(" ")).unwrap_or(fits) };
        let raw: String = rest[..cut].iter().map(|(raw, _)| raw.as_str()).collect();
        if !raw.trim().is_empty() {
            result.push((raw, html(&rest[..cut])));
        }
        rest = &rest[cut..];
    }
    result
}
