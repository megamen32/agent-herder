use super::*;
use serde_json::json;

#[test]
fn native_ids_parts_and_truncation() {
    let source = vec![
        json!({"role":"user","parts":[{"type":"text","text":"old"}]}),
        json!({"role":"assistant","parts":[{"type":"thinking","text":"secret"},{"type":"text","text":"reply"}]}),
        json!({"role":"user","id":"u","text":"original"}),
        json!({"role":"assistant","id":"a","content":"original reply"}),
    ];
    let result = judge_context_native(
        "latest",
        "answer",
        Some("u"),
        Some("a"),
        &source,
        4096,
        4096,
    )
    .unwrap();
    assert_eq!(
        result
            .messages
            .iter()
            .map(|m| m.content.as_str())
            .collect::<Vec<_>>(),
        ["old", "reply"]
    );
    assert_eq!(result.duplicate_messages_removed, 2);
    assert_eq!(result.current_turn_omitted, 2);
    assert_eq!(result.input_messages, 4);
    assert!(!result.history_truncated);
}

#[test]
fn metadata_tracks_unsupported_damaged_and_scan_limit() {
    let mut rows = vec![json!({"role":"system","content":"ignored"}); 4100];
    rows.extend([
        json!({"role":"user","content":"question"}),
        json!({"role":"assistant","content":"x".repeat(1025)}),
        json!({"role":"user","content":"ok"}),
        json!({"role":"assistant","content":"done"}),
    ]);
    let result = judge_context_native("latest", "answer", None, None, &rows, 1024, 1024).unwrap();
    assert_eq!(result.scan_limit_messages_omitted, 8);
    assert_eq!(result.oversized_messages_omitted, 1);
    assert_eq!(result.incomplete_messages_omitted, 1);
    assert_eq!(result.messages.len(), 2);
    assert_eq!(result.unsupported_messages_omitted, 4092);
    assert!(result.history_truncated);
}

#[test]
fn completion_evidence_first_and_recent() {
    let source = vec![
        message("user", "старый запрос"),
        message("assistant", "ответ"),
        message("tool", "шум"),
        message("user", "последний запрос"),
    ];
    let result = completion_evidence(&source, 2);
    assert!(result.contains("ПОЛЬЗОВАТЕЛЬ: старый запрос"));
    assert!(result.contains("АГЕНТ: ответ"));
    assert!(result.contains("ПОЛЬЗОВАТЕЛЬ: последний запрос"));
    assert!(!result.contains("шум"));
    let clean = completion_evidence(
        &[message(
            "user",
            "<think>private</think> task password=secretvalue",
        )],
        2,
    );
    assert!(!clean.contains("private"));
    assert!(!clean.contains("secretvalue"));
    assert_eq!(
        completion_evidence(&[message("user", "single task")], 200)
            .matches("ПОЛЬЗОВАТЕЛЬ: single task")
            .count(),
        2
    );
}

#[test]
fn trimming_uses_utf16_units() {
    assert_eq!(trim_chars("ab🧭cd", 3), "�cd");
    assert_eq!(trim_chars("ab🧭cd", 4), "🧭cd");
    assert!(trim_chars("a\nПОСЛЕДНИЙ СМЫСЛОВОЙ КОНТЕКСТ:\nxyz", 1).len() > 1);
}

#[test]
fn mandatory_pair_survives_soft_limit_and_complete_turns_are_evicted() {
    let history = vec![
        message("user", "old"),
        message("assistant", "old answer"),
        message("user", "new"),
        message("assistant", "new answer"),
    ];
    let one = judge_context("latest", "answer", &history[2..], 10000, 10000).unwrap();
    let all = judge_context("latest", "answer", &history, one.bytes, 10000).unwrap();
    assert_eq!(all.messages, history[2..]);
    assert_eq!(all.budget_omitted, 2);
    let soft = judge_context("я🧭", "ответ", &history, 1, 10000).unwrap();
    assert!(soft.soft_exceeded);
    assert!(soft.messages.is_empty());
    assert_eq!(
        judge_context("", "answer", &history, 1, 10000),
        Err(ContextError::MissingUser)
    );
    assert_eq!(
        judge_context("latest", "answer", &history, 1, 10),
        Err(ContextError::TooLarge)
    );
}

fn message(role: &str, content: &str) -> HistoryMessage {
    HistoryMessage {
        role: role.into(),
        content: content.into(),
        id: None,
    }
}

#[test]
fn current_turn_is_deduplicated_without_orphaning_reply() {
    let history = vec![
        message("user", "old"),
        message("assistant", "reply"),
        message("user", "latest"),
        message("assistant", "progress"),
        message("assistant", "answer"),
    ];
    let result = judge_context("latest", "answer", &history, 10000, 10000).unwrap();
    assert_eq!(result.messages, history[..2]);
    assert_eq!(result.current_turn_omitted, 3);
}

#[test]
fn secrets_are_redacted_before_context_is_measured() {
    let result = judge_context(
        "password=not-a-real-password",
        "Bearer test-token",
        &[],
        1024,
        1024,
    )
    .unwrap();
    assert_eq!(result.last_user, "password=[REDACTED_PASSWORD]");
    assert_eq!(result.last_assistant, "[REDACTED_BEARER]");
}

#[test]
fn tool_result_stays_with_its_turn_and_oversized_turn_is_excluded() {
    let history = vec![
        message("user", "old"),
        message("assistant", "answer"),
        message("user", "new"),
        message("tool", "data"),
        message("assistant", "x".repeat(1025).as_str()),
    ];
    let result = judge_context("latest", "answer now", &history, 1024, 1024).unwrap();
    assert_eq!(result.messages, history[..2]);
}

#[test]
fn serialized_request_fits_with_nested_escaping() {
    let tail = format!(
        "ПЕРВЫЙ ПОЛЬЗОВАТЕЛЬСКИЙ ЗАПРОС:\nцель\n\nПОСЛЕДНИЙ СМЫСЛОВОЙ КОНТЕКСТ:\n{}конец",
        "\"\\\n".repeat(7000)
    );
    let sessions = vec![tail; 6];
    let build = |items: &[String]| json!({"model":"MiniMax", "messages":[{"content":serde_json::to_string(items).unwrap()}]});
    let (packed, request, tokens) = fit_serialized(&sessions, 48000, build).unwrap();
    assert_eq!(packed.len(), 6);
    assert_eq!(
        tokens,
        estimate_tokens(&serde_json::to_string(&request).unwrap())
    );
    assert!(tokens <= 48000);
    assert!(
        packed
            .iter()
            .all(|s| s.contains("ПЕРВЫЙ ПОЛЬЗОВАТЕЛЬСКИЙ ЗАПРОС")
                && s.contains("ПОСЛЕДНИЙ СМЫСЛОВОЙ КОНТЕКСТ"))
    );
}

#[test]
fn metadata_over_budget_is_an_error() {
    assert!(fit_serialized(&["tail".into()], 2, |_| json!({"metadata":"too long"})).is_err());
}

#[test]
fn evidence_hash_is_versioned_and_stable() {
    assert_eq!(
        evidence_fingerprint("abc"),
        "4719e93f644e2b399049c5188952b4993bbbf55e866ca94a060d7d2e061aae92"
    );
    assert_ne!(evidence_fingerprint("abc"), evidence_fingerprint("abd"));
    assert_eq!(
        snapshot_fingerprint("tail", 1, "style"),
        snapshot_fingerprint("tail", 1, "style")
    );
    assert_ne!(
        snapshot_fingerprint("tail", 1, "style"),
        snapshot_fingerprint("tail", 2, "style")
    );
}

#[test]
fn token_estimate_counts_unicode_scalars_and_ascii() {
    assert_eq!(estimate_tokens("abcdeя🧭"), 4);
}
