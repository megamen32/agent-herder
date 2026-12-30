//! A prompt typed as literal text.
//!
//! The site's editor sends typed text as markdown: `*.rs` leaves as `\*.rs`, an address leaves twice (`[x](x)`). Text that was
//! pasted it keeps as literal and sends as it is (pro100, 25.12). One paste of 5,000 characters becomes a file, so a long text
//! is pasted in pieces.

/// UTF-16 units of one paste, as the page counts them.
const PIECE_UNITS: usize = 4_000;

/// Pastes the pieces into the focused editor. `false` when it takes no paste (it leaves the event alone): nothing was typed, and
/// the caller may type another way. A later piece that did not arrive is found by the check of the whole text before the click.
/// The ticket of a send is pasted once while the box holds that paste: the bridge can run the script and still answer
/// `LEASE_LOST` (live 30.12), and the command is then repeated under the new lease. A box emptied since (the runner takes
/// out text the page did not take) is written again.
const PASTE: &str = r"((ticket, pieces) => {
  const editor = document.activeElement;
  if (globalThis.__herderCdpInsertTextTicket !== ticket || !editor?.isContentEditable) return false;
  const pasted = Symbol.for('agent-herder.chatgpt.pastedTicket');
  if (globalThis[pasted] === ticket && editor.textContent.trim()) return true;
  const paste = piece => {
    const clipboardData = new DataTransfer();
    clipboardData.setData('text/plain', piece);
    return !editor.dispatchEvent(new ClipboardEvent('paste', {clipboardData, bubbles: true, cancelable: true}));
  };
  const [first, ...rest] = pieces;
  if (!paste(first)) return false;
  globalThis[pasted] = ticket;
  rest.forEach(paste);
  return true;
})";

/// Pure: `text` in pieces of at most `units` UTF-16 units, never cut inside a character.
fn pieces(text: &str, units: usize) -> Vec<&str> {
    let mut found = Vec::new();
    let (mut start, mut held) = (0, 0);
    for (at, char) in text.char_indices() {
        if held + char.len_utf16() > units && at > start {
            found.push(&text[start..at]);
            (start, held) = (at, 0);
        }
        held += char.len_utf16();
    }
    if start < text.len() {
        found.push(&text[start..]);
    }
    found
}

/// Pure: the script that pastes `text` for the holder of `ticket` (already written as JSON).
pub(super) fn paste(ticket: &str, text: &str) -> String {
    format!("{PASTE}({ticket},{})", serde_json::json!(pieces(text, PIECE_UNITS)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_is_cut_between_characters_and_nothing_is_lost() {
        for (text, expected) in [
            ("", vec![]),
            ("abcd", vec!["abcd"]),
            ("abcde", vec!["abcd", "e"]),
            // An emoji takes two units: it does not fit after three letters.
            ("abc😀d", vec!["abc", "😀d"]),
            ("a\n\nяж\n", vec!["a\n\nя", "ж\n"]),
        ] {
            assert_eq!(pieces(text, 4), expected, "{text:?}");
        }
        let long = "слово 😀\n".repeat(3_000);
        let cut = pieces(&long, PIECE_UNITS);
        assert_eq!(cut.concat(), long);
        assert!(cut.iter().all(|piece| piece.encode_utf16().count() <= PIECE_UNITS));
    }

    #[test]
    fn the_script_carries_the_text_as_data() {
        let script = paste("\"mine\"", "a\"b\n</script>");
        assert!(script.ends_with(r#"("mine",["a\"b\n</script>"])"#), "{script}");
    }
}
