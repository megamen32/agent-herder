use super::{phrase, ranking::*, types::*};
use rusqlite::{Connection, OptionalExtension, params};

/// Date-filtered excerpts for the existing transcript search. Bounds are Unix
/// milliseconds, lower inclusive and upper exclusive. Unknown timestamps never
/// satisfy a date filter; legacy raw rows use the existing legacy decoder.
pub fn dated_excerpt(
    connection: &Connection,
    session_ref: &str,
    query: &str,
    from_ms: Option<i64>,
    to_ms: Option<i64>,
) -> rusqlite::Result<Option<String>> {
    if !phrase::valid_phrase(query) { return Err(rusqlite::Error::InvalidQuery); }
    let expression = quote(query.trim());
    let mut best: Option<(f64, String)> = None;
    for tokenizer in [Tokenizer::Words, Tokenizer::Trigrams] {
        let table = tokenizer.table();
        let candidate = connection
            .query_row(
                &format!(
                    "SELECT bm25({table}),m.content \
             FROM {table} JOIN session_search_messages m ON m.rowid={table}.rowid \
             WHERE {table} MATCH ?1 AND m.session_ref=?2 AND m.message_no>0 \
             AND m.role IN ('user','assistant') AND m.timestamp_ms IS NOT NULL \
             AND (?3 IS NULL OR m.timestamp_ms>=?3) AND (?4 IS NULL OR m.timestamp_ms<?4) \
             ORDER BY bm25({table}),m.message_no LIMIT 1"
                ),
                params![expression, session_ref, from_ms, to_ms],
                |row| Ok((row.get::<_, f64>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?;
        if let Some(candidate) = candidate
            && best.as_ref().is_none_or(|old| candidate.0 < old.0)
        {
            best = Some(candidate);
        }
    }
    Ok(best.map(|(_, text)| scrubbed_dated_excerpt(&text, query)))
}
/// Sanitize the complete selected message before cropping or adding markers.
/// Neither a cropped credential prefix nor inserted markup may defeat scrub.
pub(super) fn scrubbed_dated_excerpt(text: &str, query: &str) -> String {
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
