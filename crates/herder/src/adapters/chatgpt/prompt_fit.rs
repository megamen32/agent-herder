//! Pure: what of a long text or list goes into a question that must fit one message of a chat.
use crate::domain::attachment::BROWSER_MESSAGE_UNITS;
use serde::Serialize;

/// The largest question to a role chat, in the units a page counts (UTF-16). A longer message is
/// refused before the send; the difference is left for what is put in front of a question.
pub const QUESTION_UNITS: usize = BROWSER_MESSAGE_UNITS - 1_000;

/// The length of a text as a page counts it.
pub fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

/// The units a value takes inside the JSON of a question.
pub fn cost(value: &impl Serialize) -> usize {
    serde_json::to_string(value).map_or(0, |json| units(&json))
}

/// The text within `max` units of JSON: a longer one loses its middle, and the gap names how much is missing. The
/// end keeps two thirds, because an answer closes with its results.
pub fn elide(text: &str, max: usize) -> String {
    if cost(&text) <= max {
        return text.to_owned();
    }
    let total = text.chars().count();
    let shown = |kept: usize| {
        let head: String = text.chars().take(kept / 3).collect();
        let tail: String = text.chars().skip(total - (kept - kept / 3)).collect();
        format!("{head}\n[… пропущено {} знаков …]\n{tail}", total - kept)
    };
    // The longest kept part that fits: its cost grows with it.
    let (mut fits, mut over) = (0, total);
    while over - fits > 1 {
        let middle = fits + (over - fits) / 2;
        if cost(&shown(middle)) <= max { fits = middle } else { over = middle }
    }
    shown(fits)
}

/// The newest items, at most `count`, that fit `max` units together. Order is kept.
pub fn newest<T: Serialize>(items: &[T], count: usize, max: usize) -> &[T] {
    let mut spent = 0;
    let kept = items.iter().rev().take(count).take_while(|item| { spent += cost(item) + 1; spent <= max }).count();
    &items[items.len() - kept..]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn autopilot_prompt_fit_elide_table() {
        let long = format!("НАЧАЛО{}КОНЕЦ", "ж\n".repeat(5_000));
        for max in [200, 1_000, 9_000] {
            let cut = elide(&long, max);
            assert!(cost(&cut) <= max && cost(&cut) > max - 10, "{max}: {}", cost(&cut));
            assert!(cut.starts_with("НАЧАЛО") && cut.ends_with("КОНЕЦ") && cut.contains("[… пропущено "), "{cut}");
        }
        assert_eq!(elide("коротко", 200), "коротко");
        assert_eq!(elide(&long, usize::MAX), long);
        assert_eq!(elide("", 0), "\n[… пропущено 0 знаков …]\n");
    }

    #[test]
    fn autopilot_prompt_fit_newest_table() {
        let items = ["aa", "bb", "cc"];
        let cases: [(usize, usize, &[&str]); 5] = [(10, 100, &["aa", "bb", "cc"]), (2, 100, &["bb", "cc"]), (10, 10, &["bb", "cc"]), (10, 9, &["cc"]), (10, 0, &[])];
        for (count, max, expected) in cases {
            assert_eq!(newest(&items, count, max), expected, "{count} {max}");
        }
    }
}
