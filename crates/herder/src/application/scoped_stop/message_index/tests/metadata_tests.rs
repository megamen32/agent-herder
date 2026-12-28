use super::*;

    #[tokio::test]
    async fn unchanged_message_read_reuses_native_finality_without_extra_metadata_rpc() {
        struct MetadataReader {
            calls: Arc<AtomicUsize>,
            metadata: Arc<AtomicUsize>,
        }
        impl ScopedMessageReader for MetadataReader {
            fn read_messages(&mut self, _: &SessionAddress) -> Result<Value, ()> {
                self.calls.fetch_add(1, Ordering::Relaxed);
                Ok(
                    json!({"messages":[{"id":"a","turn_id":"t","role":"assistant","text":"done"}],"next_cursor":null,"complete":false}),
                )
            }
            fn read_index_observation(
                &mut self,
                _: &SessionAddress,
                _: std::time::Instant,
            ) -> Result<Option<Value>, ()> {
                self.metadata.fetch_add(1, Ordering::Relaxed);
                Ok(Some(
                    json!({"turns":[{"id":"t","status":"completed","items":[{"id":"a","type":"agentMessage","phase":"final_answer","text":"done"}]}]}),
                ))
            }
        }
        let fixture = Fixture::new();
        let calls = Arc::new(AtomicUsize::new(0));
        let metadata = Arc::new(AtomicUsize::new(0));
        let app = ScopedReadApplication::new(
            fixture.authority.clone(),
            fixture.instance.clone(),
            fixture.grants.clone(),
            MetadataReader {
                calls: calls.clone(),
                metadata: metadata.clone(),
            },
        );
        let read = || {
            catalog::Request::Session(catalog::Session::Messages {
                session_ref: fixture.session.0.clone(),
                cursor: None,
                last: None,
            })
        };
        let first = payload(app.call(&fixture.identity, read()).await.unwrap());
        app.finish_index_observation().await;
        let second = payload(app.call(&fixture.identity, read()).await.unwrap());
        app.finish_index_observation().await;
        assert_eq!(
            first, second,
            "private terminal metadata cannot change public pages"
        );
        assert_eq!(
            payload(app.call(&fixture.identity, fixture.last()).await.unwrap())["text"],
            "done"
        );
        assert_eq!(calls.load(Ordering::Relaxed), 2);
        assert_eq!(metadata.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn ready_page_does_not_wait_for_enrichment_and_late_metadata_cannot_overwrite_a_newer_row()
     {
        struct GatedMetadata {
            entered: Option<tokio::sync::oneshot::Sender<()>>,
            release: std::sync::mpsc::Receiver<()>,
            returned: Arc<AtomicUsize>,
        }
        impl ScopedMessageReader for GatedMetadata {
            fn read_messages(&mut self, _: &SessionAddress) -> Result<Value, ()> {
                Ok(
                    json!({"messages":[{"id":"a","role":"assistant","text":"old"}],"next_cursor":null,"complete":false}),
                )
            }
            fn read_index_observation(
                &mut self,
                _: &SessionAddress,
                _: std::time::Instant,
            ) -> Result<Option<Value>, ()> {
                self.entered.take().unwrap().send(()).unwrap();
                let released = self
                    .release
                    .recv_timeout(std::time::Duration::from_secs(30));
                self.returned.store(1, Ordering::SeqCst);
                released.map_err(|_| ())?;
                Ok(Some(
                    json!({"turns":[{"id":"t","status":"completed","items":[{"id":"a","type":"agentMessage","phase":"final_answer","text":"old"}]}]}),
                ))
            }
        }
        struct SecondApplication(Arc<AtomicUsize>);
        impl ScopedMessageReader for SecondApplication {
            fn read_messages(&mut self, _: &SessionAddress) -> Result<Value, ()> {
                Ok(
                    json!({"messages":[{"id":"a","role":"assistant","text":"old"}],"next_cursor":null,"complete":false}),
                )
            }
            fn read_index_observation(
                &mut self,
                _: &SessionAddress,
                _: std::time::Instant,
            ) -> Result<Option<Value>, ()> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Ok(None)
            }
        }
        let fixture = Fixture::new();
        let slot = crate::application::scoped_stop::mcp_read::IndexObservationSlot::default();
        let (entered, started) = tokio::sync::oneshot::channel();
        let (release, blocked) = std::sync::mpsc::channel();
        let returned = Arc::new(AtomicUsize::new(0));
        let app = ScopedReadApplication::new(
            fixture.authority.clone(),
            fixture.instance.clone(),
            fixture.grants.clone(),
            GatedMetadata {
                entered: Some(entered),
                release: blocked,
                returned: Arc::clone(&returned),
            },
        )
        .with_index_observation_slot(slot.clone());
        let page = payload(
            app.call(
                &fixture.identity,
                catalog::Request::Session(catalog::Session::Messages {
                    session_ref: fixture.session.0.clone(),
                    cursor: None,
                    last: None,
                }),
            )
            .await
            .unwrap(),
        );
        assert_eq!(page["page"]["messages"][0]["text"], "old");
        started.await.unwrap();
        assert_eq!(
            returned.load(Ordering::SeqCst),
            0,
            "a ready page must be returned before optional metadata"
        );
        let repeated = Arc::new(AtomicUsize::new(0));
        let next_app = ScopedReadApplication::new(
            fixture.authority.clone(),
            fixture.instance.clone(),
            fixture.grants.clone(),
            SecondApplication(Arc::clone(&repeated)),
        )
        .with_index_observation_slot(slot);
        let second = payload(
            next_app
                .call(
                    &fixture.identity,
                    catalog::Request::Session(catalog::Session::Messages {
                        session_ref: fixture.session.0.clone(),
                        cursor: None,
                        last: None,
                    }),
                )
                .await
                .unwrap(),
        );
        assert_eq!(second, page);
        let mut newer = row("a");
        newer.role = "assistant".into();
        newer.text = "new needle".into();
        fixture
            .authority
            .observe_session_messages(
                &fixture.identity,
                &fixture.grants,
                &fixture.session,
                &fixture.instance,
                &[newer],
                false,
            )
            .unwrap();
        release.send(()).unwrap();
        app.finish_index_observation().await;
        next_app.finish_index_observation().await;
        assert_eq!(
            repeated.load(Ordering::SeqCst),
            0,
            "owner slot must survive application recreation"
        );
        let result = payload(
            app.call(&fixture.identity, fixture.search(&fixture.session.0))
                .await
                .unwrap(),
        );
        assert_eq!(result["matches"].as_array().unwrap().len(), 1);
        assert_eq!(
            payload(app.call(&fixture.identity, fixture.last()).await.unwrap())["code"],
            "no_completed_assistant"
        );
    }
