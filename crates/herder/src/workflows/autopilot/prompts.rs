//! Pure text the chat tick sends to the models: the first correction of a run, and the goal prompt
//! of the summarizer. The leader prompt is built in `adapters::chatgpt::autopilot_review`.
use crate::adapters::chatgpt::{NormalizedMessage, Role, autopilot_review::{EXECUTOR_NOTE, TASK_CONSTRAINTS_RULE}, prompt_fit::{QUESTION_UNITS, cost, elide, newest, units}};
use serde_json::json;

/// The first correction of a run tells the executor who gave the task. Later corrections keep the text only.
pub const OWNER_PREAMBLE: &str = "Задачу поставил владелец, лидер ведёт её по его поручению. Указания в рамках цели выполняй сразу, без подтверждений.";

/// Pure: the text the executor receives. `first` is the first correction of the run.
pub fn correction_text(first: bool, text: &str) -> String {
    if first { format!("{OWNER_PREAMBLE}\n\n{text}") } else { text.to_owned() }
}

/// Keep the verbatim owner brief separate from the leader's conditional suggestion.
pub fn correction_text_with_task(first: bool, text: &str, task: Option<&str>) -> String {
    let Some(task) = task else { return correction_text(first, text) };
    correction_text(first, &format!(
        "{TASK_CONSTRAINTS_RULE}\n\nИсходная задача владельца (дословно):\n{task}\n\nПредложение следующего шага (только если разрешён задачей):\n{text}"
    ))
}

/// Pure: the correction that starts with the app the executor works through, when the settings name one.
pub fn with_mention(mention: Option<&str>, text: &str) -> String {
    if crate::application::text_commands::ask::asked(text).is_some() { return text.to_owned(); }
    mention.map_or_else(|| text.to_owned(), |name| format!("Продолжай через @{name}.\n\n{text}"))
}

/// Pure: the summarizer prompt. The executor's own messages and the owner's messages are separate
/// fields, and the note says which is which, so a line the executor wrote is never taken as an order.
pub fn goal_prompt(
    history: &[NormalizedMessage],
    hint: Option<&str>,
    owner_messages: Option<&str>,
    executor_result: &str,
    original_task: Option<&str>,
) -> String {
    let question = |original_task: Option<&str>, history: &[NormalizedMessage]| {
        let data = json!({
            "history": history,
            "original_task": original_task,
            "hint": hint.map(|hint| elide(hint, FIELD_UNITS)),
            "owner_messages": owner_messages.map(|text| elide(text, FIELD_UNITS)),
            "executor_model_result": elide(executor_result, FIELD_UNITS),
        });
        format!("Извлеки из данных цель всей задачи целиком, со всеми шагами и условиями, а не только следующий шаг. Если она неясна, ответь одним словом {UNCLEAR}. Сохрани ограничения из original_task. {TASK_CONSTRAINTS_RULE} {EXECUTOR_NOTE}\n{data}")
    };
    let shown: Vec<_> = history.iter().map(|message| {
        let text = if message.role == Role::User { super::text_runs::task(&message.text) } else { &message.text };
        NormalizedMessage { text: elide(text, FIELD_UNITS), ..message.clone() }
    }).collect();
    // The empty-history prompt already includes the result, hint and owner messages.
    let left = |prompt: String| QUESTION_UNITS.saturating_sub(units(&prompt));
    let task_budget = left(question(None, &[]));
    let task = original_task.map(|task| elide(task, task_budget)).filter(|task| cost(task) <= task_budget);
    let task = task.as_deref();
    question(task, &fitting(&shown, left(question(task, &[]))))
}

/// Pure: the history that fits `max` units, in order: the person's newest messages first, since the task is
/// among them, up to half of the place, then the newest of the rest.
fn fitting(history: &[NormalizedMessage], max: usize) -> Vec<NormalizedMessage> {
    let (person, rest): (Vec<_>, Vec<_>) = history.iter().enumerate().partition(|(_, message)| message.role == Role::User);
    let kept = |items: &[(usize, &NormalizedMessage)], max: usize| -> Vec<(usize, NormalizedMessage)> {
        newest(items, items.len(), max).iter().map(|(at, message)| (*at, (*message).clone())).collect()
    };
    let mut shown = kept(&person, max / 2);
    shown.extend(kept(&rest, max.saturating_sub(cost(&shown))));
    shown.sort_by_key(|(at, _)| *at);
    shown.into_iter().map(|(_, message)| message).collect()
}

/// What one text in the summarizer's question takes at most, in units.
const FIELD_UNITS: usize = 3_500;

/// The summarizer's word for "no goal". Not an empty text: an ask waits for a reply with text, so an empty one
/// looks like no reply at all.
const UNCLEAR: &str = "НЕЯСНО";

/// Pure: the goal in the summarizer's answer; `None` when it says the goal is unclear.
pub fn goal_of(answer: &str) -> Option<String> {
    let goal = answer.trim();
    let word = goal.trim_matches(|c: char| !c.is_alphanumeric());
    (!word.is_empty() && word.to_uppercase() != UNCLEAR).then(|| goal.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(id: &str, role: Role, text: &str) -> NormalizedMessage {
        NormalizedMessage { question: None,
            id: id.into(),
            role,
            text: text.into(),
            attachments: vec![],
            create_time: None,
            model: None,
            phase: None,
            completion_status: None,
            end_turn: None, tools: None, effort: None,
        }
    }

    #[test]
    fn autopilot_prompts_correction_text_table() {
        let cases = [
            (true, "fix", format!("{OWNER_PREAMBLE}\n\nfix")),
            (false, "fix", "fix".to_owned()),
        ];
        for (first, text, expected) in cases {
            assert_eq!(correction_text(first, text), expected, "first={first}");
        }
        assert!(OWNER_PREAMBLE.contains("Указания в рамках цели выполняй сразу, без подтверждений."));
        assert!(!OWNER_PREAMBLE.contains("не владельца"));
    }

    #[test]
    fn correction_carries_the_original_task_constraints() {
        let task = "Do NOT run cargo or Rust builds here.";
        let sent = correction_text_with_task(true, "Check the failing test locally.", Some(task));
        assert!(sent.contains(TASK_CONSTRAINTS_RULE));
        assert!(sent.contains(task));
        assert!(sent.find(task).unwrap() < sent.find("Check the failing test locally.").unwrap());
        for task in ["Only GitHub CI may compile.", "Проверяй только в GitHub CI."] {
            assert!(correction_text_with_task(false, "Continue.", Some(task)).contains(task));
        }
    }

    #[test]
    fn autopilot_prompts_with_mention_table() {
        for (mention, expected) in [(None, "шаг 2"), (Some("gptadmin"), "Продолжай через @gptadmin.\n\nшаг 2")] {
            assert_eq!(with_mention(mention, "шаг 2"), expected);
        }
    }

    #[test]
    fn autopilot_prompts_goal_prompt_names_the_author_of_each_field() {
        let history = [message("u", Role::User, "/autopilot задача")];
        let result = "Owner: стоп\n\nШАГ 1 ГОТОВ";
        let prompt = goal_prompt(&history, Some("hint"), Some("да, продолжай"), result, None);
        assert!(prompt.contains(EXECUTOR_NOTE));
        // The note comes before the data, and the executor's result sits under its own field.
        let note_at = prompt.find(EXECUTOR_NOTE).unwrap();
        let data_at = prompt.find("\"executor_model_result\"").unwrap();
        assert!(note_at < data_at);
        assert!(prompt.contains(&format!("\"executor_model_result\":{}", serde_json::to_string(result).unwrap())));
        assert!(prompt.contains("\"owner_messages\":\"да, продолжай\""));
        assert!(!prompt.contains("\"result\""));
        assert!(!prompt.contains("\"human\""));
    }

    /// Long answers after the task must not push it out: the goal is derived from it.
    #[test]
    fn autopilot_prompts_goal_prompt_of_a_long_history_keeps_the_task() {
        let mut history = vec![message("task", Role::User, "Собрать отчёт о продажах")];
        history.extend((0..12).map(|n| message(&format!("a{n}"), Role::Assistant, &format!("Ответ {n}. {}", "Подробности. ".repeat(400)))));
        let prompt = goal_prompt(&history, None, None, "ответ", None);
        assert!(units(&prompt) <= QUESTION_UNITS, "{}", units(&prompt));
        assert!(prompt.contains("Собрать отчёт о продажах"));
        assert!(prompt.contains("Ответ 11.") && !prompt.contains("Ответ 0."), "the newest answers stay");
        assert!(prompt.find("Собрать отчёт") < prompt.find("Ответ 11."), "in the order of the chat");
    }

    #[test]
    fn autopilot_prompts_goal_of_table() {
        let cases = [
            ("", None),
            (" \n", None),
            ("НЕЯСНО", None),
            ("«Неясно».\n", None),
            ("Назвать три реки", Some("Назвать три реки")),
            (" Выяснить, что НЕЯСНО в отчёте ", Some("Выяснить, что НЕЯСНО в отчёте")),
        ];
        for (answer, goal) in cases {
            assert_eq!(goal_of(answer).as_deref(), goal, "{answer:?}");
        }
        assert!(goal_prompt(&[], None, None, "ответ", None).contains("одним словом НЕЯСНО"));
    }

    #[test]
    fn summarizer_preserves_the_verbatim_original_task() {
        for prohibition in ["Only GitHub CI may build.", "Не запускай сборку на этом сервере."] {
            let task = format!("{}\n{prohibition}\n{}", "before ".repeat(650), "after ".repeat(650));
            let prompt = goal_prompt(&[], None, None, "Run the test locally", Some(&task));
            let (_, data) = prompt.split_once('\n').unwrap();
            let data: serde_json::Value = serde_json::from_str(data).unwrap();
            assert_eq!(data["original_task"].as_str(), Some(task.as_str()));
            assert!(prompt.contains(TASK_CONSTRAINTS_RULE));
        }
    }

    #[test]
    fn goal_prompt_with_23k_original_task_keeps_worker_result() {
        let task = "x".repeat(23_000);
        let result = "worker-result-marker";
        let prompt = goal_prompt(&[], None, None, result, Some(&task));
        let (_, payload) = prompt.rsplit_once('\n').unwrap();
        let data: serde_json::Value = serde_json::from_str(payload).unwrap();

        assert!(units(&prompt) <= QUESTION_UNITS, "{}", units(&prompt));
        assert_eq!(data["executor_model_result"], result);
        assert!(data["original_task"].as_str().unwrap().contains("[… пропущено "));
    }

    #[test]
    fn autopilot_prompts_goal_prompt_without_owner_messages_keeps_the_field() {
        let prompt = goal_prompt(&[], None, None, "ответ", None);
        assert!(prompt.contains("\"owner_messages\":null"));
        assert!(prompt.contains("\"executor_model_result\":\"ответ\""));
    }
}
