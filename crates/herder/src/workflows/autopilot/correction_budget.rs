//! Fit only the leader's proposed step, before a fresh correction is persisted and handed out.
//! The complete owner brief and the transport prefixes cannot be shortened.
use super::{ChatRecord, prompts, text_runs, tick::Effect};
use crate::{
    adapters::chatgpt::autopilot_loop::delivery_key,
    application::text_commands::ask,
    domain::attachment::BROWSER_MESSAGE_UNITS,
};

const MARK: &str = "\n\n[Предложение сокращено; не додумывай пропущенную часть.]";
const TOO_LONG: &str = "Поправка не отправлена: исходная задача и обязательное пояснение не помещаются. Сократите исходную задачу, сохранив ограничения.";
const NO_SOURCE: &str = "Поправка не отправлена: не удалось подтвердить исходную задачу и предложенный шаг.";

fn units(text: &str) -> usize { text.encode_utf16().count() }

/// The result contains both the precise outgoing message and the proposed step it really carries.
fn fit(suggestion: &str, render: impl Fn(&str) -> String, limit: usize) -> Option<(String, String)> {
    let full = render(suggestion);
    if units(&full) <= limit { return Some((full, suggestion.to_owned())); }
    let marker_only = render(MARK);
    let room = limit.checked_sub(units(&marker_only))?;
    let (mut used, mut end) = (0, 0);
    for (at, ch) in suggestion.char_indices() {
        let n = ch.len_utf16();
        if used + n > room { break; }
        used += n;
        end = at + ch.len_utf8();
    }
    let fitted = format!("{}{MARK}", suggestion[..end].trim_end());
    let message = render(&fitted);
    // The formatting may depend on the input (for example an @run prefix).
    if units(&message) <= limit { Some((message, fitted)) }
    else { Some((marker_only, MARK.to_owned())) }
}

fn message(first: bool, suggestion: &str, task: Option<&str>, opening: Option<&str>, mention: Option<&str>) -> String {
    let message = prompts::with_mention(
        mention,
        &text_runs::followup(opening, &prompts::correction_text_with_task(first, suggestion, task)),
    );
    ask::with_instruction(&message).into_owned()
}

/// Effects here are new, not old persisted intents. A shortened suggestion is also saved in the
/// correction history, so a later leader cannot be told that an omitted step was sent.
pub(super) fn prepare(chat: &mut ChatRecord, effects: &mut [Effect], mention: Option<&str>) -> Result<(), &'static str> {
    for effect in effects {
        let Effect::SendCorrection { text, delivery_key: key } = effect else { continue };
        let mentioned = prompts::with_mention(mention, text);
        let full = ask::with_instruction(&mentioned).into_owned();
        if units(&full) <= BROWSER_MESSAGE_UNITS {
            *text = full;
            continue;
        }
        let active = chat.active.as_ref().ok_or(NO_SOURCE)?;
        let run = chat.runtime.run.as_mut().ok_or(NO_SOURCE)?;
        let first = run.state.corrections.len() == 1;
        let correction = run.state.corrections.last_mut().ok_or(NO_SOURCE)?;
        if delivery_key(&run.state.run_key, &correction.result_id) != *key { return Err(NO_SOURCE); }
        let task = active.start.task();
        let opening = text_runs::opening(&active.start);
        let render = |step: &str| message(first, step, task.as_deref(), opening, mention);
        let (fitted, suggestion) = fit(&correction.text, render, BROWSER_MESSAGE_UNITS).ok_or(TOO_LONG)?;
        *text = fitted;
        correction.text = suggestion;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_exact_and_utf16_budget_with_transport_prefixes() {
        let task = format!("{}\nDo not run cargo.", "x".repeat(20_000));
        let suggestion = "🧪 Проверь CI. ".repeat(600);
        for (opening, mention) in [(None, Some("gptadmin")), (Some("@run host:/work\nbuild"), Some("gptadmin")), (None, None)] {
            let render = |step: &str| message(true, step, Some(&task), opening, mention);
            let short = render("Check CI");
            assert_eq!(fit("Check CI", render, BROWSER_MESSAGE_UNITS), Some((short, "Check CI".into())));
            let (sent, kept) = fit(&suggestion, render, BROWSER_MESSAGE_UNITS).unwrap();
            assert!(units(&sent) <= BROWSER_MESSAGE_UNITS);
            assert!(units(&ask::with_instruction(&sent)) <= BROWSER_MESSAGE_UNITS);
            assert!(sent.contains(&task) && sent.contains(&kept) && kept.ends_with(MARK));
            assert_ne!(kept, suggestion);
        }
    }

    #[test]
    fn refuses_when_the_verbatim_brief_alone_cannot_fit() {
        let task = "x".repeat(BROWSER_MESSAGE_UNITS + 1);
        assert!(fit("Check CI", |step| message(false, step, Some(&task), None, None), BROWSER_MESSAGE_UNITS).is_none());
    }
}
