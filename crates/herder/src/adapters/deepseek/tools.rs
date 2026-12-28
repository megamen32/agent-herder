//! Tools for the DeepSeek web chat. The BezHands bridge (a userscript of the browser) runs the calls; here is only what
//! herder tells the model and when. Pure.

use std::borrow::Cow;

/// A message that begins with this word gives the model the tools until its answer. Without it nothing in an answer is
/// run: a chat that rates somebody's text may well quote a call.
const WORD: &str = "@mcp";
/// How many calls the model may make for one message.
const ROUNDS: u32 = 30;

const INSTRUCTIONS: &str = r#"You have tools. To call one, end your answer with exactly one fenced block:
```mcp
{"target":"hub","tool":"discover","args":{"query":"shell"}}
```
The result comes in the next message, which begins with [MCP Result: ...] or [MCP Error: ...]. Make one call per answer and wait for its result; never invent one. On the target `hub`: discover {query} finds targets, search {query, target} finds tools, schema {target, tool} gives a tool's arguments; then call that target and tool by their exact names, or several at once with hub's exec {code}, JavaScript that returns await mcp.call(target, tool, args). When the task is done, answer without such a block.

The task:"#;

fn asked(text: &str) -> Option<&str> {
    text.trim_start().strip_prefix(WORD).filter(|rest| rest.starts_with(char::is_whitespace))
}

/// The text as it is sent: a message that asks for the tools also tells how to use them.
pub(super) fn with_instructions(text: &str) -> Cow<'_, str> {
    match asked(text) {
        Some(task) => Cow::Owned(format!("{WORD} {INSTRUCTIONS}\n{}", task.trim())),
        None => Cow::Borrowed(text),
    }
}

pub(super) fn rounds(text: &str) -> u32 {
    asked(text).map_or(0, |_| ROUNDS)
}

/// The bridge sends what a call returned as a message of the user.
pub(super) fn is_result(text: &str) -> bool {
    ["[MCP Result:", "[MCP Error:"].iter().any(|head| text.trim_start().starts_with(head))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_only_a_message_that_begins_with_the_word_gives_tools() {
        for (text, given) in [("@mcp посмотри диск", true), ("\n@mcp\nпосмотри", true), ("Оцени: @mcp сделай", false), ("@mcpx", false), ("@mcp", false), ("", false)] {
            assert_eq!(rounds(text) > 0, given, "{text}");
            assert_eq!(with_instructions(text) != text, given, "{text}");
        }
        let sent = with_instructions("@mcp посмотри диск");
        assert!(sent.starts_with("@mcp You have tools") && sent.ends_with("The task:\nпосмотри диск"));
    }

    #[test]
    fn table_a_result_of_a_tool_is_told_from_a_question() {
        for (text, expected) in [("[MCP Result: hub/discover]\n{}", true), ("[MCP Error: hub/exec]", true), ("Что такое [MCP Result: x]?", false)] {
            assert_eq!(is_result(text), expected, "{text}");
        }
    }
}
