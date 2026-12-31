use super::*;

#[derive(Debug, PartialEq)]
pub(super) enum Outcome {
    Unclaimed,
    Resume,
    Count,
    Rejected,
    HeldByManual,
    Ask(&'static str),
}

pub(super) fn should_ask(rejected: bool, question: bool, waiting: bool) -> bool {
    rejected && !question && !waiting
}

pub(super) fn superseded(outcome: Outcome, displaced: bool) -> Outcome {
    match (displaced, outcome) {
        (true, Outcome::Resume) => Outcome::Ask(
            "Появился другой ввод. Продолжение остановленного ответа не отправлено. Как поступить?",
        ),
        (true, Outcome::Count | Outcome::Rejected | Outcome::HeldByManual) => Outcome::Unclaimed,
        (_, other) => other,
    }
}

#[test]
fn watchdog_escalation_guards() {
    for (reject, question, waiting, expected) in [
        (true, false, false, true),
        (true, true, false, false),
        (true, false, true, false),
        (false, false, false, false),
    ] {
        assert_eq!(should_ask(reject, question, waiting), expected);
    }
    assert!(matches!(superseded(Outcome::Resume, true), Outcome::Ask(_)));
    assert_eq!(superseded(Outcome::Resume, false), Outcome::Resume);
    assert_eq!(superseded(Outcome::Count, true), Outcome::Unclaimed);
    assert_eq!(superseded(Outcome::Rejected, true), Outcome::Unclaimed);
    assert_eq!(superseded(Outcome::Rejected, false), Outcome::Rejected);
    assert_eq!(superseded(Outcome::HeldByManual, true), Outcome::Unclaimed);
    for displaced in [true, false] {
        assert_eq!(
            superseded(Outcome::Ask("uncertain"), displaced),
            Outcome::Ask("uncertain")
        );
    }
}

fn decide_pending(
    interrupt: Option<&str>,
    delivery: Option<&str>,
    receipt: bool,
    changed: bool,
) -> Outcome {
    use Outcome::*;
    match (interrupt, delivery) {
        (None, None) => Unclaimed,
        (Some("not_sent"), None) => Count,
        (Some("manual"), None) => HeldByManual,
        (Some("acknowledged"), None) if changed => Ask(
            "После остановки ChatGPT человек изменил разрешение на работу. Старое продолжение отменено. Как поступить?",
        ),
        (Some("acknowledged"), None) => Resume,
        (Some("acknowledged"), Some("confirmed" | "admitted")) if receipt => Count,
        (_, Some("rejected")) => Rejected,
        (_, Some("prepared")) => {
            Ask("ChatGPT остановлен, но продолжение не передано. Как поступить?")
        }
        (_, Some(_)) => Ask(
            "Не удалось подтвердить доставку продолжения в ChatGPT. Проверьте чат перед повтором.",
        ),
        _ => Ask("Не удалось подтвердить остановку ChatGPT. Как продолжить работу?"),
    }
}

pub(super) fn inspect(
    writer: &Writer,
    human: &Scope,
    address: &SessionAddress,
    key: &str,
    changed: bool,
) -> Result<Outcome> {
    let c = writer.connection();
    // A fence without an automatic interrupt is normally inconclusive. An exact
    // prior manual stop explains the missing automatic effect: leave it alone.
    let interrupt: Option<String> = c
        .query_row(
            "SELECT CASE WHEN i.setting_key IS NULL AND EXISTS (
                SELECT 1 FROM humanstop_interrupts m WHERE m.session_ref=?2
                  AND m.intent_id=json_extract(f.value_json,'$[4]')
             ) THEN 'manual' ELSE COALESCE(json_extract(i.value_json,'$.state'),'unknown') END
             FROM settings f
             LEFT JOIN settings i ON i.scope='stall:interrupt' AND i.setting_key=f.setting_key
             WHERE f.scope='stall:fence' AND f.setting_key=?1",
            rusqlite::params![key, human.session_ref],
            |r| r.get(0),
        )
        .optional()
        .map_err(|_| "store_unavailable")?;
    let delivery:Option<(String,String)>=c.query_row(
        "SELECT intent_id,state FROM intents WHERE principal=?1 AND target=?2 AND request_key=?3",
        rusqlite::params![human.principal,human.session_ref,key],|r|Ok((r.get(0)?,r.get(1)?))).optional().map_err(|_|"store_unavailable")?;
    let Some((intent, state)) = delivery else {
        return Ok(decide_pending(interrupt.as_deref(), None, false, changed));
    };
    let binding = ReceiptBinding {
        intent_id: &intent,
        principal: &human.principal,
        target_ref: &human.session_ref,
        request_key: key,
        address,
    };
    let receipt = load_native_receipt(c, &binding).map_err(|_| "store_unavailable")?;
    Ok(decide_pending(
        interrupt.as_deref(),
        Some(&state),
        matches!(receipt, StoredReceipt::Found(_)),
        changed,
    ))
}

#[test]
fn watchdog_pending_outcomes_require_evidence() {
    use Outcome::*;
    assert_eq!(
        decide_pending(Some("manual"), None, false, false),
        HeldByManual
    );
    for (state, receipt, changed, expected) in [
        (None, false, false, Some(Resume)),
        (None, false, true, None),
        (Some("prepared"), false, false, None),
        (Some("rejected"), false, false, Some(Rejected)),
        (Some("unknown"), true, false, None),
        (Some("admitted"), false, false, None),
        (Some("admitted"), true, false, Some(Count)),
        (Some("confirmed"), true, false, Some(Count)),
    ] {
        let result = decide_pending(Some("acknowledged"), state, receipt, changed);
        if let Some(expected) = expected {
            assert_eq!(result, expected)
        } else {
            assert!(matches!(result, Ask(_)))
        }
    }
}
