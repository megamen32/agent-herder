//! Operator check for browser chat callbacks: sends one message the way a
//! parent callback would.
//!
//! `HERDER_BROWSER_CHAT_CONFIG=/path/config.json cargo run --example browser_chat_send -- session_01… "text"`
use herder::application::{
    browser_chat_parent::CloudCallbackSender, claude_web_parent::CloudSessionSender,
};

fn main() {
    let mut args = std::env::args().skip(1);
    let (Some(session), Some(message)) = (args.next(), args.next()) else {
        eprintln!("usage: browser_chat_send <cloud-session-id> <message>");
        std::process::exit(2);
    };
    let sender = CloudCallbackSender::default();
    if !sender.browser.as_ref().is_some_and(|b| b.serves(&session)) {
        eprintln!("no browser chat route for {session}; refusing to fall back to the CLI");
        std::process::exit(2);
    }
    match sender.send_message(&session, &message, "browser-chat-send") {
        Ok(receipt) => println!("{receipt}"),
        Err(error) => {
            eprintln!("{}: {}", error.code, error.message);
            std::process::exit(1);
        }
    }
}
