//! Tools for the DeepSeek web chat. The BezHands bridge (a userscript of the browser) runs the calls; here is only what
//! herder tells the model and when. Pure.

use std::borrow::Cow;

/// A message that begins with this word gives the model the tools until its answer. Without it nothing in an answer is
/// run: a chat that rates somebody's text may well quote a call.
const WORD: &str = "@mcp";
/// How many calls the model may make for one message.
const ROUNDS: u32 = 30;

const INSTRUCTIONS: &str = r#"You have tools. The normal way to work is code mode: write ONE program for the whole step (look, change, test), run it with hub `exec`, and return only what you need to decide the next step. This chat may send only a few messages a minute and every block costs one, so plan ahead instead of looking at one thing at a time. End your answer with exactly one fenced block; its result comes in the next message, which begins with [MCP Result: ...] or [MCP Error: ...]. Never invent one. A single call of another tool stays possible in the same form.
```mcp
{"target":"hub","tool":"exec","args":{"code":"const run=c=>mcp.sh('shell:server-100','cd /path/of/project && '+c).then(x=>({cmd:c,exit:x.exit_code,out:(x.stdout+x.stderr).slice(-1500)}),e=>({cmd:c,error:String(e)})); const files=await Promise.all(['AGENTS.md','README.md'].map(f=>run('head -c 1500 '+f))); const test=await run('git diff --check && git status --short'); return {files,test}"}}
```
The host and the folder in it are placeholders: put in those the task's names, or find the host first with discover.
Independent calls go together in Promise.all; calls that need each other are awaited in order in the same program. Put loops, filters and conditions in the program too (for example: change a file, run its test, return only the test's last lines). Other tools: await mcp.call(target, tool, args). A call that is still running answers with next_call: use that in the next program instead of starting the command again.
To find things, inside the program or as a single call on hub: discover {query}, search {query, target}, schema {target, tool}. When the task is done, answer without such a block.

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

    fn example_call() -> serde_json::Value {
        let start = INSTRUCTIONS.find("```mcp\n").expect("fenced mcp block") + "```mcp\n".len();
        let rest = &INSTRUCTIONS[start..];
        let end = rest.find("\n```").expect("closing fence");
        serde_json::from_str(&rest[..end]).expect("the example is JSON")
    }

    #[test]
    fn table_the_example_is_one_code_mode_call_on_hub_exec() {
        let call = example_call();
        assert_eq!(call["target"], "hub");
        assert_eq!(call["tool"], "exec");
        let code = call["args"]["code"].as_str().expect("code string");
        assert!(code.contains("Promise.all"), "{code}");
        assert!(code.contains(".slice("), "{code}");
        assert!(code.contains("return "), "{code}");
    }

    #[test]
    fn table_code_mode_is_told_instead_of_one_call_per_answer() {
        assert!(!INSTRUCTIONS.contains("one call per answer"));
        assert!(INSTRUCTIONS.contains("code mode"));
        assert!(INSTRUCTIONS.contains("next_call"));
        assert!(INSTRUCTIONS.contains("The host and the folder in it are placeholders: put in those the task's names, or find the host first with discover."));
    }
}
