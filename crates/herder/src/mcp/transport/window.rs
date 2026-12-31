//! The progress window (MCP Apps, `io.modelcontextprotocol/ui`): `progress_show`
//! names this page, the chat draws it, and the page reads its data itself with
//! the ordinary read-only tools. The model spends one short answer on it.
use rmcp::model::{CallToolResult, ContentBlock, MetaObject, Resource, ResourceContents};
use serde_json::{Value, json};

pub const TOOL: &str = "progress_show";
/// Clients may cache the page by its address: change the number with a page they must reload.
pub const URI: &str = "ui://agent-herder/progress-6.html";
pub const MIME: &str = "text/html;profile=mcp-app";
pub const PAGE: &str = concat!(
    include_str!("progress.html"),
    include_str!("progress-view.html"),
    include_str!("item-inspector.html"),
    include_str!("progress-board.html"),
    include_str!("waits.html")
);

fn meta(value: Value) -> MetaObject {
    MetaObject(value.as_object().cloned().unwrap_or_default())
}

/// `_meta` of a listed tool; only the tool of the window has one.
pub fn tool_meta(name: &str) -> Option<MetaObject> {
    (name == TOOL).then(|| meta(json!({"ui":{"resourceUri":URI,"visibility":["model","app"]}})))
}

pub fn resource() -> Resource {
    Resource::new(URI, "progress")
        .with_title("Прогресс пастуха")
        .with_mime_type(MIME)
}

pub fn contents() -> ResourceContents {
    ResourceContents::text(PAGE, URI)
        .with_mime_type(MIME)
        .with_meta(meta(json!({"ui":{"prefersBorder":true}})))
}

/// What the model reads after opening the window.
pub fn opened() -> CallToolResult {
    CallToolResult::success(vec![ContentBlock::text(
        "The progress window is open and refreshes itself; do not poll or retell it. If this client draws no windows (MCP Apps), use goal_list.",
    )])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_window_tool_names_the_page() {
        assert_eq!(tool_meta(TOOL).unwrap().0["ui"]["resourceUri"], URI);
        assert_eq!(tool_meta("goal_list"), None);
    }

    #[test]
    fn the_page_and_its_listing_agree() {
        let (listed, read) = (serde_json::to_value(resource()).unwrap(), serde_json::to_value(contents()).unwrap());
        assert_eq!((&listed["uri"], &listed["mimeType"]), (&read["uri"], &read["mimeType"]));
        assert_eq!(read["text"], PAGE);
    }
}
