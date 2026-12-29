//! Tells connected clients to read the tool list again. The list of one herder process never
//! changes, so the only news is a new process: a client that watches the list loses its
//! stream at the restart, opens it again, and hears at once that the list may be different.
use rmcp::{
    ErrorData,
    model::{ServerCapabilities, SubscriptionFilter},
    service::SubscriptionContext,
};
use tokio::sync::watch;

/// Put into the HTTP request extensions; `true` ends the open streams, so they do not hold
/// the shutdown.
#[derive(Clone)]
pub struct Closing(pub watch::Receiver<bool>);

pub fn announce(mut capabilities: ServerCapabilities) -> ServerCapabilities {
    if let Some(tools) = &mut capabilities.tools {
        tools.list_changed = Some(true);
    }
    capabilities
}

/// Only the tool list is watched here; other kinds of news have no source.
pub fn accepted() -> Option<SubscriptionFilter> {
    Some(SubscriptionFilter::builder().tools_list_changed().build())
}

pub async fn listen(subscription: SubscriptionContext) -> Result<(), ErrorData> {
    let closing = subscription
        .request_context()
        .extensions
        .get::<http::request::Parts>()
        .and_then(|parts| parts.extensions.get::<Closing>())
        .cloned();
    // A client that is already gone needs no news.
    let _ = subscription.sink().notify_tool_list_changed().await;
    let closed = async {
        match closing {
            Some(Closing(mut closing)) => drop(closing.wait_for(|closing| *closing).await),
            None => std::future::pending().await,
        }
    };
    tokio::select! {
        () = subscription.cancelled() => {}
        () = closed => {}
    }
    Ok(())
}


/// Internal invalidation edge only: no question text, IDs, or owner credentials.
/// The one authenticated HTTP projection reads its own exact owner scope.
static QUESTIONS: std::sync::OnceLock<watch::Sender<u64>> = std::sync::OnceLock::new();
fn questions() -> &'static watch::Sender<u64> {
    QUESTIONS.get_or_init(||watch::channel(0).0)
}
pub fn question_changed() {
    questions().send_modify(|revision|*revision=revision.wrapping_add(1));
}
pub fn question_changes()->watch::Receiver<u64> {questions().subscribe()}
