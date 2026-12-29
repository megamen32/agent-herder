//! Choices an asker offers the owner, and how a pressed answer reads in the
//! asking chat. Pure: no store, no delivery.
use super::Result;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const MAX_OPTIONS: usize = 6;
const MAX_LABEL: usize = 200;
const MAX_DESCRIPTION: usize = 500;
const MAX_ANSWER: usize = 4096;
const QUOTE: usize = 200;

/// What an agent may send: a plain string or `{label, description?}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum ChoiceInput {
    Label(String),
    Described {
        label: String,
        #[serde(default)]
        description: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Choice {
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

fn yes() -> bool {
    true
}
fn is_true(value: &bool) -> bool {
    *value
}
fn is_false(value: &bool) -> bool {
    !*value
}

/// A plain question (no options, free text allowed) serializes to nothing,
/// so rows stored before this field existed keep the same body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Choices {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<Choice>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub multi: bool,
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub allow_free_text: bool,
    /// Asked through human_request_create: the owner answers it in the inbox
    /// and herder delivers the answer. Questions herder files itself (chat
    /// binding, permissions, hand-offs) keep their own answer path.
    #[serde(default, skip_serializing_if = "is_false")]
    pub in_inbox: bool,
}

impl Default for Choices {
    fn default() -> Self {
        Self { options: Vec::new(), multi: false, allow_free_text: true, in_inbox: false }
    }
}

impl Choices {
    pub fn is_plain(&self) -> bool {
        *self == Self::default()
    }
}

fn clean(text: &str, limit: usize) -> Option<String> {
    let text = text.trim();
    (!text.is_empty() && text.chars().count() <= limit && !text.chars().any(char::is_control))
        .then(|| text.to_owned())
}

/// Checks what the asker sent: up to six unique short labels, the advised one first.
pub fn choices(
    options: Option<Vec<ChoiceInput>>,
    multi: Option<bool>,
    allow_free_text: Option<bool>,
) -> Result<Choices> {
    // Keep retries of legacy plain requests idempotent: omitted new fields must
    // deserialize and reserialize exactly like pre-options records.
    let legacy_plain = options.is_none() && multi.is_none() && allow_free_text.is_none();
    let options = options.unwrap_or_default();
    if options.len() > MAX_OPTIONS {
        return Err("too_many_options");
    }
    let mut out: Vec<Choice> = Vec::with_capacity(options.len());
    for option in options {
        let (label, description) = match option {
            ChoiceInput::Label(label) => (label, None),
            ChoiceInput::Described { label, description } => (label, description),
        };
        let label = clean(&label, MAX_LABEL).ok_or("invalid_option")?;
        let description = match description.as_deref().map(str::trim) {
            None | Some("") => None,
            Some(text) => Some(clean(text, MAX_DESCRIPTION).ok_or("invalid_option")?),
        };
        if out.iter().any(|c| c.label == label) {
            return Err("duplicate_option");
        }
        out.push(Choice { label, description });
    }
    let multi = multi.unwrap_or(false);
    let allow_free_text = allow_free_text.unwrap_or(true);
    if out.is_empty() && multi {
        return Err("multi_without_options");
    }
    if out.is_empty() && !allow_free_text {
        return Err("answer_impossible");
    }
    Ok(Choices { options: out, multi, allow_free_text, in_inbox: !legacy_plain })
}

/// How the inbox shows an answer kept but not yet confirmed in the chat.
pub const KEPT_UNCONFIRMED: &str = "Ответ сохранён, доставка не подтверждена";

/// The owner's own words: line breaks kept, other control characters refused.
pub fn owner_text_ok(text: &str) -> bool {
    !text.trim().is_empty() && text.len() <= 2 * MAX_ANSWER && !text.chars().any(|c| c.is_control() && c != '\n')
}

fn owner_words(text: &str) -> Option<String> {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let text = text.trim();
    (text.chars().count() <= MAX_ANSWER && owner_text_ok(text)).then(|| text.to_owned())
}

/// One line in the quote: the question's own line breaks become spaces.
fn quote(question: &str) -> String {
    let question = question.split(char::is_control).filter(|part| !part.trim().is_empty())
        .map(str::trim).collect::<Vec<_>>().join(" ");
    let short: String = question.chars().take(QUOTE).collect();
    if short.len() == question.len() { short } else { format!("{short}…") }
}

/// The one message the asking chat gets. Each answer is a pressed label or,
/// when allowed, the owner's own text.
pub fn owner_answer(question: &str, choices: &Choices, answers: &[String]) -> Result<String> {
    let answers: Vec<String> = answers
        .iter()
        .map(|a| owner_words(a).ok_or("empty_answer"))
        .collect::<Result<_>>()?;
    if answers.is_empty() {
        return Err("empty_answer");
    }
    if answers.len() > 1 && !choices.multi {
        return Err("single_choice");
    }
    for (i, answer) in answers.iter().enumerate() {
        if answers[..i].contains(answer) {
            return Err("duplicate_answer");
        }
        let known = choices.options.iter().any(|c| &c.label == answer);
        if !known && !choices.allow_free_text {
            return Err("unknown_option");
        }
    }
    Ok(format!("Ответ владельца на вопрос \"{}\": {}", quote(question), answers.join("; ")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn input(value: serde_json::Value) -> Vec<ChoiceInput> {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn what_an_asker_may_offer() {
        let ok = |o: serde_json::Value, m, f| choices(Some(input(o)), m, f);
        let cases: Vec<(Result<Choices>, Result<usize>)> = vec![
            (choices(None, None, None), Ok(0)),
            (ok(json!(["Да", "Нет"]), None, None), Ok(2)),
            (ok(json!([{"label":"Да","description":"советую"}, "Нет"]), None, Some(false)), Ok(2)),
            (ok(json!(["1", "2", "3", "4", "5", "6"]), Some(true), None), Ok(6)),
            (ok(json!(["1", "2", "3", "4", "5", "6", "7"]), None, None), Err("too_many_options")),
            (ok(json!(["Да", " Да "]), None, None), Err("duplicate_option")),
            (ok(json!(["  "]), None, None), Err("invalid_option")),
            (ok(json!(["a\nb"]), None, None), Err("invalid_option")),
            (ok(json!([{"label":"x".repeat(201)}]), None, None), Err("invalid_option")),
            (choices(None, Some(true), None), Err("multi_without_options")),
            (choices(None, None, Some(false)), Err("answer_impossible")),
        ];
        for (index, (got, want)) in cases.into_iter().enumerate() {
            assert_eq!(got.map(|c| c.options.len()), want, "case {index}");
        }
        let c = ok(json!([{"label":" Да ","description":"  "}, {"label":"Нет","description":" потом "}]), None, None).unwrap();
        assert_eq!(c.options[0], Choice { label: "Да".into(), description: None });
        assert_eq!(c.options[1].description.as_deref(), Some("потом"));
        assert!(c.allow_free_text && !c.multi, "free text is on by default");
        assert!(!choices(None, None, None).unwrap().in_inbox, "legacy plain questions keep their old path");
        assert!(choices(None, Some(false), None).unwrap().in_inbox, "explicit new fields opt into the inbox");
        assert!(!Choices::default().in_inbox, "a question herder files itself is not");
    }

    #[test]
    fn line_breaks_in_the_question_and_in_the_owners_words() {
        let free = Choices::default();
        let s = |v: &str| vec![v.to_string()];
        let cases: Vec<(&str, Vec<String>, Result<&str>)> = vec![
            ("Какой\nцвет?", s("Синий"), Ok("Ответ владельца на вопрос \"Какой цвет?\": Синий")),
            (" Раз\r\n\n два\tтри ", s("ok"), Ok("Ответ владельца на вопрос \"Раз два три\": ok")),
            ("Q?", s("первое\nвторое"), Ok("Ответ владельца на вопрос \"Q?\": первое\nвторое")),
            ("Q?", s("a\r\nb"), Ok("Ответ владельца на вопрос \"Q?\": a\nb")),
            ("Q?", s("a\u{7}b"), Err("empty_answer")),
            ("Q?", s("\n\n"), Err("empty_answer")),
        ];
        for (index, (question, answers, want)) in cases.into_iter().enumerate() {
            let got = owner_answer(question, &free, &answers);
            assert_eq!(got.as_deref().map_err(|e| *e), want, "case {index}");
            if let Ok(text) = got { assert!(owner_text_ok(&text), "case {index}: the store keeps it"); }
        }
        for (text, ok) in [("a\nb", true), ("a\tb", false), ("a\u{0}b", false), ("  ", false), ("ok", true)] {
            assert_eq!(owner_text_ok(text), ok, "{text:?}");
        }
    }

    #[test]
    fn a_plain_question_keeps_its_old_stored_body() {
        assert_eq!(serde_json::to_value(Choices::default()).unwrap(), json!({}));
        assert_eq!(serde_json::from_value::<Choices>(json!({})).unwrap(), Choices::default());
        let strict = choices(Some(input(json!(["A"]))), None, Some(false)).unwrap();
        let body = serde_json::to_value(&strict).unwrap();
        assert_eq!(body, json!({"options":[{"label":"A"}],"allow_free_text":false,"in_inbox":true}));
        assert_eq!(serde_json::from_value::<Choices>(body).unwrap(), strict);
    }

    #[test]
    fn how_a_pressed_answer_reads() {
        let one = choices(Some(input(json!(["Да", "Нет"]))), None, Some(false)).unwrap();
        let many = choices(Some(input(json!(["Красный", "Синий"]))), Some(true), None).unwrap();
        let plain = Choices::default();
        let s = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let cases: Vec<(&Choices, Vec<String>, Result<&str>)> = vec![
            (&one, s(&["Да"]), Ok("Ответ владельца на вопрос \"Q?\": Да")),
            (&one, s(&["Может быть"]), Err("unknown_option")),
            (&one, s(&["Да", "Нет"]), Err("single_choice")),
            (&one, s(&[]), Err("empty_answer")),
            (&one, s(&["  "]), Err("empty_answer")),
            (&many, s(&["Синий", "Красный"]), Ok("Ответ владельца на вопрос \"Q?\": Синий; Красный")),
            (&many, s(&["Синий", "Синий"]), Err("duplicate_answer")),
            (&many, s(&["Зелёный"]), Ok("Ответ владельца на вопрос \"Q?\": Зелёный")),
            (&plain, s(&[" своими словами "]), Ok("Ответ владельца на вопрос \"Q?\": своими словами")),
        ];
        for (index, (c, answers, want)) in cases.into_iter().enumerate() {
            assert_eq!(owner_answer(" Q? ", c, &answers).as_deref().map_err(|e| *e), want, "case {index}");
        }
        let long = "я".repeat(300);
        let text = owner_answer(&long, &Choices::default(), &s(&["ok"])).unwrap();
        assert!(text.contains(&format!("{}…\"", "я".repeat(200))), "a long question is shortened");
    }
}
