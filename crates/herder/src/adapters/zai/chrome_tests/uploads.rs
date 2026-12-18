use super::*;

#[tokio::test]
#[ignore = "requires local Google Chrome and Node.js"]
async fn captioned_uploads_and_attachment_only_history_keep_their_originals_scoped() {
    let (_chrome, mut reader) = fixture(&[]).await;
    let files = [
        file("снимок & 1.png", "image/png", "iVBORw0KGgo="),
        file("original.bin", "application/octet-stream", "APEJ/w=="),
    ];
    let operations = "[fixture.calls.length, fixture.uploads, fixture.input, fixture.clicks, fixture.navigations]";
    let before = page(&mut reader, operations).await;
    assert_eq!(
        reader.submit_with_attachments(None, " \n", &files).await,
        Err(BrowserSubmitError::BeforeSend)
    );
    assert_eq!(page(&mut reader, operations).await, before);
    let caption = "Two files";
    let (chat, mid) = reader
        .submit_with_attachments(None, caption, &files)
        .await
        .unwrap();
    let rows = reader.read_chat(&chat).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, mid);
    assert_eq!(rows[0].text, caption);
    assert_eq!(rows[0].attachments.len(), 2);
    for (meta, original) in rows[0].attachments.iter().zip(&files) {
        assert_eq!(
            (&meta.name, &meta.mime_type),
            (&original.name, &original.mime_type)
        );
        assert_eq!(
            reader.read_attachment(&chat, &mid, &meta.id).await.unwrap(),
            *original
        );
    }
    page(&mut reader, "fixture.mode = 'generic-image'").await;
    let (_, image_mid) = reader
        .submit_with_attachments(Some(&chat), "image", &files[..1])
        .await
        .unwrap();
    let image = reader
        .read_chat(&chat)
        .await
        .unwrap()
        .pop()
        .unwrap()
        .attachments
        .remove(0);
    assert!(image.image);
    assert_eq!(image.mime_type, "application/octet-stream");
    assert_eq!(
        reader
            .read_attachment(&chat, &image_mid, &image.id)
            .await
            .unwrap()
            .data_base64,
        files[0].data_base64
    );
    page(&mut reader, "fixture.mode = ''").await;
    // No outbound request can be constructed from a caller-provided URL,
    // unrelated file id, wrong message, or user-written link.
    page(
        &mut reader,
        r#"
        fixture.calls = [];
        fixture.messages[fixture.old]['old-user'].content =
            'https://chat.z.ai/api/v1/files/file-1/content';
        fixture.originals.historical = {type: 'application/octet-stream', bytes: new Uint8Array([65])};
        fixture.messages[fixture.old].archive = {id: 'archive', role: 'user', content: '',
            files: [{id: 'historical', name: 'archive.bin', mime_type: 'application/octet-stream'}]};
        fixture.messages[fixture.old].inline = {id: 'inline', role: 'assistant', content_blocks: [
            {type: 'image', name: 'answer.png', content: 'data:image/png;base64,AP//'},
            {type: 'image', name: 'broken.png', content: 'data:image/png;base64,??'},
            {type: 'image', url: 'https://example.invalid/preview'}
        ]};
    "#,
    )
    .await;
    for (chat, msg, id) in [
        (OLD, "old-user", "file-1"),
        (FRESH, "missing", "file-2"),
        (
            FRESH,
            mid.as_str(),
            "https://chat.z.ai/api/v1/files/file-1/content",
        ),
    ] {
        assert!(reader.read_attachment(chat, msg, id).await.is_err());
    }
    assert_eq!(
        page(
            &mut reader,
            "fixture.calls.filter(p => p.startsWith('/api/v1/files/'))"
        )
        .await,
        json!([])
    );
    let history = reader.read_chat(OLD).await.unwrap();
    let archive = history.iter().find(|row| row.id == "archive").unwrap();
    assert_eq!(archive.role, Role::User);
    assert!(archive.text.is_empty());
    assert_eq!(archive.attachments.len(), 1);
    assert_eq!(
        reader
            .read_attachment(OLD, &archive.id, &archive.attachments[0].id)
            .await
            .unwrap(),
        file("archive.bin", "application/octet-stream", "QQ==")
    );
    let inline = history.iter().find(|row| row.id == "inline").unwrap();
    assert_eq!(inline.role, Role::Assistant);
    assert!(inline.text.is_empty());
    assert_eq!(inline.attachments.len(), 1);
    assert_eq!(
        reader
            .read_attachment(OLD, "inline", &inline.attachments[0].id)
            .await
            .unwrap(),
        file("answer.png", "image/png", "AP//")
    );
    page(&mut reader, "fixture.messages[fixture.old].inline.content_blocks[0].content = 'data:image/png;base64,AA=='").await;
    assert!(
        reader
            .read_attachment(OLD, "inline", &inline.attachments[0].id)
            .await
            .is_err()
    );

    page(
        &mut reader,
        "void (fixture.originals['file-2'].bytes = new Uint8Array(2 * 1024 * 1024 + 1))",
    )
    .await;
    assert!(reader.read_attachment(FRESH, &mid, "file-2").await.is_err());
    page(&mut reader, "fixture.mode = 'switch-on-download'").await;
    assert_eq!(
        reader.read_attachment(FRESH, &mid, "file-1").await,
        Err(ZaiReadError::AccountMismatch)
    );
}

#[tokio::test]
#[ignore = "requires local Google Chrome and Node.js"]
async fn malformed_files_preserve_text_and_valid_siblings_but_ambiguous_ids_cannot_download() {
    let (_chrome, mut reader) = fixture(&[]).await;
    page(&mut reader, r#"
        const rows = fixture.messages[fixture.old];
        rows['old-user'].files = [
            {id:'good', name:'same.txt', file:{id:'good', meta:{content_type:'Text/Plain; charset=utf-8'}}},
            {id:'second-good', name:'same.txt', mime_type:'text/plain'},
            {id:'image-mime-unknown', type:'image', name:'picture', mime_type:'application/octet-stream'},
            {id:'file-mime-unknown', type:'file', name:'document'},
            {id:'conflict', name:'first.txt', mime_type:'text/plain'},
            {id:'conflict', name:'second.txt', mime_type:'text/plain'},
            {id:'bad-name', name:'../bad', mime_type:'text/plain'},
            {id:'bad-mime', name:'ok.txt', mime_type:{unknown:true}},
            {id:'inconsistent', name:'ok.txt', file:{id:'other-id'}},
            null
        ];
        rows.another = {id:'another', role:'assistant', content:'still readable', files:{unknown:true}};
        fixture.originals.good = {type:'text/plain; charset=utf-8', bytes:new Uint8Array([65])};
        fixture.calls = [];
    "#).await;
    let rows = reader.read_chat(OLD).await.unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].text, TEXT);
    assert_eq!(rows[1].text, "still readable");
    assert!(rows[1].attachments.is_empty());
    assert_eq!(
        rows[0]
            .attachments
            .iter()
            .map(|f| (
                f.id.as_str(),
                f.name.as_str(),
                f.mime_type.as_str(),
                f.image
            ))
            .collect::<Vec<_>>(),
        [
            ("good", "same.txt", "text/plain", false),
            ("second-good", "same.txt", "text/plain", false),
            (
                "image-mime-unknown",
                "picture",
                "application/octet-stream",
                true
            ),
            (
                "file-mime-unknown",
                "document",
                "application/octet-stream",
                false
            ),
        ]
    );
    for denied in [
        "conflict",
        "bad-name",
        "bad-mime",
        "inconsistent",
        "other-id",
    ] {
        assert!(
            reader
                .read_attachment(OLD, "old-user", denied)
                .await
                .is_err()
        );
    }
    assert_eq!(
        page(
            &mut reader,
            "fixture.calls.filter(p => p.startsWith('/api/v1/files/'))"
        )
        .await,
        json!([])
    );
    assert_eq!(
        reader
            .read_attachment(OLD, "old-user", "good")
            .await
            .unwrap(),
        file("same.txt", "text/plain", "QQ==")
    );
}

#[tokio::test]
#[ignore = "requires local Google Chrome and Node.js"]
async fn refuse_extra_chips_and_never_replay_a_send_with_wrong_original_bytes() {
    let (_chrome, mut reader) = fixture(&[]).await;
    reader.open_conversation(OLD).await.unwrap();
    let files = [file("a.bin", "application/octet-stream", "AP8=")];
    page(&mut reader, "fixture.mode = 'extra-chip'").await;
    assert_eq!(
        reader
            .submit_with_attachments(Some(OLD), TEXT, &files)
            .await,
        Err(BrowserSubmitError::BeforeSend)
    );
    assert_eq!(page(&mut reader, "fixture.clicks").await, 0);

    page(
        &mut reader,
        "fixture.mode = 'corrupt-original'; dispatchEvent(new PopStateEvent('popstate'))",
    )
    .await;
    assert_eq!(
        reader
            .submit_with_attachments(Some(OLD), TEXT, &files)
            .await,
        Err(BrowserSubmitError::Unknown)
    );
    assert_eq!(
        reader
            .submit_with_attachments(Some(OLD), TEXT, &files)
            .await,
        Err(BrowserSubmitError::BeforeSend)
    );
    assert_eq!(
        page(&mut reader, "[fixture.clicks, fixture.uploads]").await,
        json!([1, 2])
    );
}

#[tokio::test]
#[ignore = "requires local Google Chrome and Node.js"]
async fn stop_requires_one_active_assistant_with_the_exact_user_parent() {
    let (_chrome, mut reader) = fixture(&[]).await;
    reader.open_conversation(OLD).await.unwrap();
    assert!(!reader.cancel_turn(OLD, "old-user").await.unwrap());
    page(&mut reader, "fixture.activate(fixture.old, 'old-user')").await;
    assert!(!reader.cancel_turn(OLD, "unrelated").await.unwrap());
    assert!(!reader.cancel_turn(FRESH, "old-user").await.unwrap());
    page(&mut reader, "document.body.insertAdjacentHTML('beforeend', '<article class=user-message data-message-id=wrong>other input</article>')").await;
    assert!(reader.cancel_turn(OLD, "old-user").await.is_err());
    page(&mut reader, "document.querySelector('article').remove()").await;
    page(&mut reader, "fixture.messages[fixture.old].branch = {id:'branch', role:'assistant', parentId:'old-user', done:false}").await;
    assert!(reader.cancel_turn(OLD, "old-user").await.is_err());
    page(
        &mut reader,
        "delete fixture.messages[fixture.old].branch; fixture.mode = 'switch-branch'",
    )
    .await;
    assert!(reader.cancel_turn(OLD, "old-user").await.is_err());
    page(&mut reader, "fixture.mode = ''; fixture.current[fixture.old] = 'assistant-for-old-user'; fixture.user = 'other'").await;
    assert_eq!(
        reader.cancel_turn(OLD, "old-user").await,
        Err(ZaiReadError::AccountMismatch)
    );
    assert_eq!(page(&mut reader, "fixture.stops").await, 0);
    page(&mut reader, "fixture.user = fixture.owner").await;
    assert!(reader.cancel_turn(OLD, "old-user").await.unwrap());
    assert!(!reader.cancel_turn(OLD, "old-user").await.unwrap());
    assert_eq!(page(&mut reader, "fixture.stops").await, 1);
}

#[tokio::test]
#[ignore = "requires local Google Chrome and Node.js"]
async fn an_unconfirmed_stop_is_not_clicked_twice() {
    let (_chrome, mut reader) = fixture(&[]).await;
    reader.open_conversation(OLD).await.unwrap();
    page(
        &mut reader,
        "fixture.activate(fixture.old, 'old-user'); fixture.mode = 'stuck-stop'",
    )
    .await;
    assert!(reader.cancel_turn(OLD, "old-user").await.is_err());
    assert!(reader.cancel_turn(OLD, "old-user").await.is_err());
    assert_eq!(page(&mut reader, "fixture.stops").await, 1);
}
