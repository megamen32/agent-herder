//! Browser RPC capability manifest for one provider and transport.

use super::super::{Config, Provider};
use super::*;
use serde_json::{Value, json};

pub(super) fn capabilities(config: &Config) -> Value {
    let provider = config.provider;
    let transport = if config.extension.is_some() {
        "herder-extension"
    } else if config.bezbrowser.is_some() {
        "bezbrowser"
    } else {
        "direct-cdp"
    };
    let methods = methods::available(provider, transport == "bezbrowser");
    crate::adapters::ahap_dispatch::manifest::browser_init(
        json!({"harness":provider.name(),"name":match provider { Provider::ChatGpt => "ChatGPT", Provider::DeepSeek => "DeepSeek", Provider::Zai => "Z.ai" },
        "capabilities":{"concurrentReads":true,"singleTurn":false,"liveEmptyValid":matches!(provider, Provider::ChatGpt | Provider::Zai),"liveCache":matches!(provider, Provider::ChatGpt | Provider::Zai),"noSessionConvert":matches!(provider, Provider::ChatGpt | Provider::Zai),"quotaFallback":true,"nativeProtocol":transport,"methods":methods,"deliveryModes":["queue"],
        "controlCapabilities":{"cancelTurn":true,"permissionReply":false,"steer":false},
        "browserFeatures":{"projects":false,"modelSwitch":matches!(provider, Provider::ChatGpt),"attachments":true,
            "accountArchiveViaCdp":methods.contains(&"archiveSession"),
            "guardedRecovery":provider.supports_guarded_recovery(),
            "attachmentCaptionRequired":provider.requires_attachment_caption(),
            "maxAttachments":crate::domain::attachment::MAX_ATTACHMENTS,"maxAttachmentBytes":super::super::MAX_ATTACHMENT_BYTES}}}),
    )
}
