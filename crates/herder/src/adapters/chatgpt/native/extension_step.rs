//! Runs one step of `extensions_page.rs` in the page (effects only; decisions live in `chatgpt/extensions.rs`).
use super::super::{ChatGptReadError, ChatGptReader};
use super::{NATIVE, rendered};
use serde_json::{Value, json};

const STEPS: &str = super::extensions_page::PAGE;

impl ChatGptReader {
    /// The page makes every provider request itself, so no gate of our own reads applies here.
    pub(crate) async fn extension_step(&mut self, op: &str, mut args: Value) -> Result<Value, ChatGptReadError> {
        args["op"] = json!(op);
        args["scope"] = json!(self.account_scope);
        let expression = || format!("/* herder.chatgpt.{op} */\n({NATIVE})({STEPS},\n{args})");
        let mut result = self.cdp.site(op, args.clone(), expression).await.map_err(ChatGptReadError::Cdp)?;
        rendered::validate(&result, &self.account_scope)?;
        match result["error"].is_null() {
            true => result.get_mut("value").map(Value::take).ok_or(ChatGptReadError::InvalidResponse),
            false => Err(ChatGptReadError::InvalidResponse),
        }
    }
}
