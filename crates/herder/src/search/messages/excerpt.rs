use super::types::*;

/// Sanitize the complete selected message before cropping or adding markers.
/// Neither a cropped credential prefix nor inserted markup may defeat scrub.
pub fn highlighted_excerpt(text: &str, query: &str) -> String {
    let clean = crate::rag::scrub(text);
    let needle = query.trim().to_lowercase();
    if needle.is_empty() {
        return plain_excerpt(&clean);
    }
    let lower = clean.to_lowercase();
    let Some(start) = lower.find(&needle) else {
        return plain_excerpt(&clean);
    };
    let end = start + needle.len();
    let mut normalized = 0;
    let mut original_start = None;
    let mut original_end = None;
    for (offset, character) in clean.char_indices() {
        let next = normalized + character.to_lowercase().map(char::len_utf8).sum::<usize>();
        if normalized <= start && start < next {
            original_start = Some(offset);
        }
        if normalized < end && end <= next {
            original_end = Some(offset + character.len_utf8());
            break;
        }
        normalized = next;
    }
    let (Some(start), Some(end)) = (original_start, original_end) else {
        return plain_excerpt(&clean);
    };
    bounded_highlight(&format!(
        "{}\u{1}{}\u{2}{}",
        &clean[..start],
        &clean[start..end],
        &clean[end..]
    ))
}

pub(super) fn literal_terms(query: &str) -> Result<Vec<&str>, Error> {
    if query.chars().count() > 1024 || query.contains('\0') {
        return Err(Error::InvalidQuery);
    }
    let terms: Vec<_> = query
        .split_whitespace()
        .filter(|term| term.chars().any(char::is_alphanumeric))
        .collect();
    if terms.is_empty() || terms.len() > 32 {
        return Err(Error::InvalidQuery);
    }
    Ok(terms)
}
pub(super) fn quote(term: &str) -> String {
    format!("\"{}\"", term.replace('"', "\"\""))
}

pub(super) fn plain_excerpt(text: &str) -> String {
    let mut chars: Vec<_> = text.chars().take(SNIPPET_CHARS + 1).collect();
    if chars.len() > SNIPPET_CHARS {
        chars.truncate(SNIPPET_CHARS - 1);
        chars.push('…');
    }
    chars.into_iter().collect()
}

/// Crop around an actual FTS hit, counting Unicode scalar values and preserving
/// balanced highlight markers, even when a surrounding token is very long.
pub(super) fn bounded_highlight(marked: &str) -> String {
    let mut active = false;
    let chars: Vec<_> = marked
        .chars()
        .filter_map(|ch| match ch {
            '\u{1}' => {
                active = true;
                None
            }
            '\u{2}' => {
                active = false;
                None
            }
            _ => Some((ch, active)),
        })
        .collect();
    let anchor = chars.iter().position(|(_, marked)| *marked).unwrap_or(0);
    let start = anchor.saturating_sub((SNIPPET_CHARS - 4) / 3);
    let mut output = String::new();
    let mut count = 0;
    if start > 0 {
        output.push('…');
        count += 1;
    }
    let mut highlighted = false;
    let mut consumed = start;
    for &(ch, marked) in &chars[start..] {
        let toggle = usize::from(marked != highlighted);
        let reserve = usize::from(marked) + usize::from(consumed + 1 < chars.len());
        if count + toggle + 1 + reserve > SNIPPET_CHARS {
            break;
        }
        if marked != highlighted {
            output.push(if marked { '‹' } else { '›' });
            count += 1;
            highlighted = marked;
        }
        output.push(ch);
        count += 1;
        consumed += 1;
    }
    if highlighted {
        output.push('›');
    }
    if consumed < chars.len() {
        output.push('…');
    }
    output
}
