//! Operator check for browser chat callbacks: sends one message the way a
//! parent callback would, or discovers a project binding with `--discover`.
//!
//! `HERDER_BROWSER_CHAT_CONFIG=/path/config.json cargo run --example browser_chat_send -- session_01… "text"`
use herder::application::{
    browser_chat_parent::CloudCallbackSender, claude_web_parent::CloudSessionSender,
};

fn main() {
    let mut args = std::env::args().skip(1);
    let (session, message) = match (args.next(), args.next(), args.next()) {
        (Some(flag), Some(session), None) if flag == "--discover" => (session, None),
        (Some(session), Some(message), None) => (session, Some(message)),
        _ => {
            eprintln!(
                "usage: browser_chat_send --discover <cloud-session-id> | <cloud-session-id> <message>"
            );
            std::process::exit(2);
        }
    };
    let sender = CloudCallbackSender::default();
    let Some(message) = message else {
        let Some(browser) = &sender.browser else {
            eprintln!("set HERDER_BROWSER_CHAT_CONFIG to a valid browser chat config");
            std::process::exit(2);
        };
        match browser.bootstrap_project_binding(&session) {
            Ok(route) => println!("Saved browser chat binding for {session} to {route}"),
            Err(error) => {
                eprintln!("{}: {}", error.code, error.message);
                std::process::exit(1);
            }
        }
        return;
    };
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
