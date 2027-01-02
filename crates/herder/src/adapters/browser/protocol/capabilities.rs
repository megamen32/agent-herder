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
    let manifest = json!({"protocolVersion":crate::adapters::ahap_contract::negotiation::VERSION,
        "buildVersion":crate::VERSION,"harness":provider.name(),"name":match provider { Provider::ChatGpt => "ChatGPT", Provider::DeepSeek => "DeepSeek", Provider::Zai => "Z.ai" },
        "capabilities":{"concurrentReads":true,"singleTurn":false,"liveEmptyValid":matches!(provider, Provider::ChatGpt | Provider::Zai),"liveCache":matches!(provider, Provider::ChatGpt | Provider::Zai),"noSessionConvert":matches!(provider, Provider::ChatGpt | Provider::Zai),"quotaFallback":true,"nativeProtocol":transport,"methods":&methods,"deliveryModes":["queue"],
        "accountSync":config.has_session_waits(),
        "createInsideSession":provider == Provider::ChatGpt && transport == "bezbrowser",
        "registryArchive":methods::registry_archive(provider),
        "controlCapabilities":provider.control_capabilities(),
        "browserFeatures":{"projects":false,"modelSwitch":matches!(provider, Provider::ChatGpt),"attachments":provider.supports_attachments(),
            "accountArchiveViaCdp":methods.contains(&"archiveSession"),
            "guardedRecovery":provider.supports_guarded_recovery(),
            "attachmentCaptionRequired":provider.requires_attachment_caption(),
            "maxAttachments":crate::domain::attachment::MAX_ATTACHMENTS,"maxAttachmentBytes":super::super::MAX_ATTACHMENT_BYTES}}});
    crate::adapters::ahap_dispatch::manifest::browser_init(manifest)
}

#[test]
fn chatgpt_archive_is_declared_as_a_registry_hide() {
    for provider in [Provider::ChatGpt, Provider::Zai, Provider::DeepSeek] {
        let manifest = capabilities(&super::tests::config(provider));
        assert_eq!(manifest["protocolVersion"], crate::adapters::ahap_contract::negotiation::VERSION);
        assert_eq!(manifest["buildVersion"], crate::VERSION);
        let declared = &manifest["capabilities"];
        let native: Vec<&str> = declared["methods"]
            .as_array()
            .unwrap()
            .iter()
            .map(|method| method.as_str().unwrap())
            .collect();
        assert_eq!(declared["registryArchive"], provider == Provider::ChatGpt);
        // A direct-cdp adapter archives nothing natively, on any provider.
        assert!(!native.contains(&"archiveSession"));
        assert_eq!(declared["browserFeatures"]["accountArchiveViaCdp"], false);
        assert!(native.contains(&"sendMessage"));
        assert_eq!(declared["browserFeatures"]["attachments"], provider != Provider::DeepSeek);
    }
}
