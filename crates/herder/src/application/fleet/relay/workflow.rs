use super::*;

impl crate::workflows::WorkflowResourceTransport for Relay {
    fn subscribe<'a>(
        &'a self,
        target: &'a str,
        uri: &'a str,
    ) -> crate::workflows::ResourceFuture<'a, crate::workflows::ResourceSubscription<'a>> {
        Box::pin(async move {
            let descriptor = self
                .managed_descriptor(target)
                .await
                .map_err(str::to_owned)?;
            let capabilities = self
                .managed_rpc(&descriptor, "server/discover", json!({}), None)
                .await
                .map_err(str::to_owned)?;
            if !capabilities
                .pointer("/capabilities/resources")
                .is_some_and(Value::is_object)
            {
                return Err("gptadmin_unsupported".to_owned());
            }
            let mut stream = self
                .managed_listen(&descriptor, uri)
                .await
                .map_err(str::to_owned)?;
            let id = stream.id.to_string();
            let descriptor = std::sync::Arc::new(descriptor);
            let (sender, notifications) = tokio::sync::mpsc::unbounded_channel();
            tokio::spawn(async move {
                // shortcut: the engine receiver is unbounded, close after 64 wakes until it supports bounded coalescing.
                for _ in 0..64 {
                    tokio::select! {
                        _ = sender.closed() => break,
                        update = stream.next_update() => {
                            if update.is_err() || sender.send(()).is_err() { break; }
                        }
                    }
                }
            });
            Ok(crate::workflows::ResourceSubscription {
                id,
                accepted_uris: vec![uri.to_owned()],
                notifications,
                read: Box::new(move || {
                    let descriptor = descriptor.clone();
                    Box::pin(async move {
                        let result = self
                            .managed_rpc(
                                &descriptor,
                                "resources/read",
                                json!({"uri":uri}),
                                Some(uri),
                            )
                            .await
                            .map_err(str::to_owned)?;
                        let contents = result["contents"]
                            .as_array()
                            .ok_or("gptadmin_invalid_response")?;
                        if contents
                            .iter()
                            .any(|content| content["uri"].as_str() != Some(uri))
                        {
                            return Err("gptadmin_invalid_response".into());
                        }
                        Ok((!contents.is_empty()).then_some(result))
                    })
                }),
            })
        })
    }
}
