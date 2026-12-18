use super::*;

    #[test]
    fn status_pagination_decision_table() {
        use StatusPaginationObservation::{BeforeRequest, Page};
        let state = |pages_read, cursor: Option<&str>, seen: &[&str]| StatusPaginationState {
            pages_read,
            cursor: cursor.map(str::to_owned),
            seen: seen.iter().map(|value| (*value).to_owned()).collect(),
        };
        let request = |cursor: Value, timeout_ms| {
            json!({
                "request": {"threadId": "thread-exact", "cursor": cursor,
                    "limit": LOOKUP_PAGE_LIMIT, "sortDirection": "desc", "itemsView": "notLoaded"},
                "timeout_ms": timeout_ms,
            })
        };
        let missing_data = json!({"malformed": "thread/turns/list response omitted data array"});
        let page_limit = json!({"malformed": "thread/turns/list pagination limit reached"});
        let cases = [
            (
                "budget is observed only when another page is allowed",
                state(0, None, &[]),
                BeforeRequest(None),
                json!("observe_budget"),
            ),
            (
                "zero budget never requests a page",
                state(0, None, &[]),
                BeforeRequest(Some(Duration::ZERO)),
                json!({"timeout": 0}),
            ),
            (
                "first request preserves protocol fields",
                state(0, None, &[]),
                BeforeRequest(Some(Duration::from_millis(15))),
                request(Value::Null, 15),
            ),
            (
                "continuation request uses exact cursor",
                state(1, Some("page-2"), &["page-2"]),
                BeforeRequest(Some(Duration::from_millis(10))),
                request(json!("page-2"), 10),
            ),
            (
                "page limit needs no clock observation",
                state(LOOKUP_MAX_PAGES, Some("last"), &["last"]),
                BeforeRequest(None),
                page_limit.clone(),
            ),
            (
                "page limit precedes exhausted budget",
                state(LOOKUP_MAX_PAGES, None, &[]),
                BeforeRequest(Some(Duration::ZERO)),
                page_limit,
            ),
            (
                "missing data remains malformed",
                state(0, None, &[]),
                Page(json!({})),
                missing_data.clone(),
            ),
            (
                "nonarray data remains malformed",
                state(0, None, &[]),
                Page(json!({"data": {}})),
                missing_data,
            ),
            (
                "exact turn beats repeated cursor",
                state(1, Some("again"), &["again"]),
                Page(
                    json!({"data": [{"id":"other","status":"completed"},{"id":"turn-exact","status":"inProgress"}], "nextCursor":"again"}),
                ),
                json!({"complete": "inProgress"}),
            ),
            (
                "first matching turn without status ends lookup",
                state(0, None, &[]),
                Page(
                    json!({"data": [{"id":"turn-exact"},{"id":"turn-exact","status":"inProgress"}], "nextCursor":"next"}),
                ),
                json!({"complete": null}),
            ),
            (
                "nonstring status remains absent",
                state(0, None, &[]),
                Page(json!({"data": [{"id":"turn-exact","status":3}]})),
                json!({"complete": null}),
            ),
            (
                "empty string status stays present",
                state(0, None, &[]),
                Page(json!({"data": [{"id":"turn-exact","status":""}]})),
                json!({"complete": ""}),
            ),
            (
                "missing next cursor ends lookup",
                state(0, None, &[]),
                Page(json!({"data": [{"id":"other","status":"inProgress"}]})),
                json!({"complete": null}),
            ),
            (
                "nonstring next cursor ends lookup",
                state(0, None, &[]),
                Page(json!({"data": [], "nextCursor":3})),
                json!({"complete": null}),
            ),
            (
                "empty cursor remains a valid next cursor",
                state(0, None, &[]),
                Page(json!({"data": [], "nextCursor":""})),
                json!({"next_cursor": ""}),
            ),
            (
                "new cursor advances",
                state(1, Some("page-2"), &["page-2"]),
                Page(json!({"data": [], "nextCursor":"page-3"})),
                json!({"next_cursor": "page-3"}),
            ),
            (
                "repeated cursor is malformed",
                state(1, Some("again"), &["again"]),
                Page(json!({"data": [], "nextCursor":"again"})),
                json!({"malformed": "thread/turns/list repeated pagination cursor"}),
            ),
            (
                "last allowed page is still searched",
                state(LOOKUP_MAX_PAGES - 1, Some("last"), &["last"]),
                Page(
                    json!({"data": [{"id":"turn-exact","status":"completed"}], "nextCursor":"last"}),
                ),
                json!({"complete": "completed"}),
            ),
            (
                "last page continuation reaches the limit on the next step",
                state(LOOKUP_MAX_PAGES - 1, Some("last"), &["last"]),
                Page(json!({"data": [], "nextCursor":"beyond"})),
                json!({"next_cursor": "beyond"}),
            ),
        ];
        for (name, state, observed, expected) in cases {
            let actual =
                match decide_status_pagination("thread-exact", "turn-exact", &state, observed) {
                    StatusPaginationDecision::ObserveBudget => json!("observe_budget"),
                    StatusPaginationDecision::Request { params, timeout } => {
                        json!({"request": params, "timeout_ms": timeout.as_millis()})
                    }
                    StatusPaginationDecision::NextCursor(cursor) => json!({"next_cursor": cursor}),
                    StatusPaginationDecision::Complete(Ok(status)) => json!({"complete": status}),
                    StatusPaginationDecision::Complete(Err(RpcError::Timeout { request_id })) => {
                        json!({"timeout": request_id})
                    }
                    StatusPaginationDecision::Complete(Err(RpcError::MalformedResponse {
                        request_id,
                        reason,
                    })) => {
                        assert_eq!(request_id, 0, "{name}");
                        json!({"malformed": reason})
                    }
                    StatusPaginationDecision::Complete(Err(error)) => panic!("{name}: {error:?}"),
                };
            assert_eq!(actual, expected, "{name}");
        }
    }

    #[test]
    fn rpc_submit_error_decision_table() {
        use std::io;
        let cases = [
            ("not running", RpcError::NotRunning, true),
            ("ID exhausted", RpcError::RequestIdExhausted, true),
            (
                "process observation",
                RpcError::Process(io::Error::other("cannot inspect")),
                true,
            ),
            (
                "encode before send",
                RpcError::Encode(serde_json::from_str::<Value>("{").unwrap_err()),
                true,
            ),
            (
                "confirmed pre-admission rejection",
                RpcError::Remote {
                    request_id: 7,
                    code: Some(-32600),
                    message: "rejected".into(),
                },
                true,
            ),
            (
                "other remote rejection",
                RpcError::Remote {
                    request_id: 7,
                    code: Some(-32601),
                    message: "unknown method".into(),
                },
                false,
            ),
            (
                "remote code absent",
                RpcError::Remote {
                    request_id: 7,
                    code: None,
                    message: "unknown".into(),
                },
                false,
            ),
            (
                "partial write",
                RpcError::Write {
                    request_id: 7,
                    source: io::Error::other("partial"),
                },
                false,
            ),
            (
                "notification write",
                RpcError::NotificationWrite {
                    method: "event".into(),
                    source: io::Error::other("partial"),
                },
                false,
            ),
            (
                "read after send",
                RpcError::Read {
                    request_id: 7,
                    source: io::Error::other("read failed"),
                },
                false,
            ),
            (
                "disconnected after send",
                RpcError::Disconnected { request_id: 7 },
                false,
            ),
            (
                "timeout after send",
                RpcError::Timeout { request_id: 7 },
                false,
            ),
            (
                "malformed response",
                RpcError::MalformedResponse {
                    request_id: 7,
                    reason: "missing result".into(),
                },
                false,
            ),
        ];
        for (name, error, expected_not_sent) in cases {
            let expected_reason = error.to_string();
            match map_rpc_error(error) {
                SubmitError::DefinitelyNotSent { reason } => {
                    assert!(expected_not_sent, "{name}");
                    assert_eq!(reason, expected_reason, "{name}");
                }
                SubmitError::OutcomeUnknown { receipt, reason } => {
                    assert!(!expected_not_sent, "{name}");
                    assert!(receipt.is_none(), "{name}");
                    assert_eq!(reason, expected_reason, "{name}");
                }
                other => panic!("unexpected RPC error mapping for {name}: {other:?}"),
            }
        }
    }

    #[test]
    fn status_pages_share_one_deadline_decision_table() {
        let deadline = Duration::from_millis(150);
        let mut observed_now = [0, 70, 140, 150].into_iter();
        let mut deadlines = Vec::new();
        let mut budgets = Vec::new();
        let mut cursors = Vec::new();
        let result = read_turn_status_with(
            "thread-exact",
            "turn-exact",
            deadline,
            |observed_deadline| {
                deadlines.push(observed_deadline.as_millis());
                observed_deadline
                    .saturating_sub(Duration::from_millis(observed_now.next().unwrap()))
            },
            |params, budget| {
                assert_eq!(params["threadId"], "thread-exact");
                assert_eq!(params["limit"], LOOKUP_PAGE_LIMIT);
                assert_eq!(params["sortDirection"], "desc");
                assert_eq!(params["itemsView"], "notLoaded");
                budgets.push(budget.as_millis());
                cursors.push(params["cursor"].clone());
                Ok(json!({"data": [], "nextCursor": format!("page-{}", budgets.len() + 1)}))
            },
        );
        assert!(matches!(result, Err(RpcError::Timeout { request_id: 0 })));
        assert_eq!(deadlines, [150; 4]);
        assert_eq!(budgets, [150, 80, 10]);
        assert_eq!(cursors, [Value::Null, json!("page-2"), json!("page-3")]);
        assert!(observed_now.next().is_none());
    }
