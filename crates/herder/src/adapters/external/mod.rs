//! A read override only exists for an opted-in, matching AHAP process.
use herder::{
    adapters::ahap::{AhapClient, AhapConfig, AhapError},
    application::scoped_stop::mcp_read::ScopedMessageReader,
    domain::address::{InstanceRef, SessionAddress},
};
use serde_json::{Value, json};
pub struct ExternalMessages {
    instance: InstanceRef,
    client: AhapClient,
}
impl ExternalMessages {
    pub fn configured(
        instance: InstanceRef,
        config: Option<AhapConfig>,
    ) -> Result<Option<Self>, AhapError> {
        let Some(config) = config else {
            return Ok(None);
        };
        if config.instance_id != instance.instance_id {
            return Err(AhapError::InvalidConfig);
        }
        let client = AhapClient::open(config)?;
        Ok(client
            .supports("getSessionMessages")
            .then_some(Self { instance, client }))
    }
}
impl ScopedMessageReader for ExternalMessages {
    fn read_messages(&mut self, address: &SessionAddress) -> Result<Value, ()> {
        if self.instance != address.instance || address.native_session_id.is_empty() {
            return Err(());
        }
        let rows = self
            .client
            .call(
                "getSessionMessages",
                json!({"id":address.native_session_id,"limit":200}),
            )
            .map_err(|_| ())?;
        if !rows.is_array() {
            return Err(());
        }
        Ok(json!({"messages":rows,"next_cursor":null,"backwards_cursor":null}))
    }
}
