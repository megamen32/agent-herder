//! Coordinator mailbox and Notice producer both require a supported
//! protected owner-local profile store.
#[cfg(unix)]
use serde_json::json;

#[cfg(unix)]
pub(crate) fn notify_deepseek(node: &str, chat: &str, reason: &str, since: u64) {
    use crate::application::coordination::{channel_store::ChannelStore, mailbox};
    let action = if reason == "captcha" { "пройдите капчу" } else { "войдите в аккаунт" };
    let tab = if chat.is_empty() { "новый чат".to_owned() } else { format!("https://chat.deepseek.com/a/chat/s/{chat}") };
    let message = format!("DeepSeek приостановлен ({tab}). Откройте вкладку DeepSeek в первом профиле Chrome на server-100 и {action}. Работа продолжится автоматически.");
    if let (Some(store), Ok(ctx)) = (ChannelStore::from_env(), mailbox::Context::now("deepseek".into())) {
        let letter = json!({"topic":"agent-herder","me":"deepseek","to":["coordinator"],"tag":"important","text":message});
        if mailbox::call(&store, "mailbox_post", letter, &ctx).is_err() {
            crate::adapters::chatgpt::diag_emit("deepseek coordinator letter unavailable");
        }
    }
    super::sessions::notify_deepseek_notice(node,chat,reason,since,message);
}

#[cfg(not(unix))]
pub(crate) fn notify_deepseek(_node: &str, _chat: &str, _reason: &str, _since: u64) {
    // The owner-local channel store and Notice producer require a protected
    // profile write path. Do not invent a successful notification.
    crate::adapters::chatgpt::diag_emit("deepseek owner notice delivery requires a supported private profile store");
}
