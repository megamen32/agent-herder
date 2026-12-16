//! Pure decisions for selecting a ChatGPT model by its picker label, e.g.
//! "6.2 Sol Instant": a model radio ("GPT-6.2 Sol") plus a power level on the
//! slider ("Instant"). `model-picker.js` only performs a step and reports what
//! the picker shows; this module chooses the next step. Best effort, fail open:
//! an unknown picker, model or level ends with the page choice kept.
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Debug, Default, Deserialize)]
pub(super) struct Radio {
    pub text: String,
    pub visible: bool,
    pub checked: bool,
}

/// What `model-picker.js` saw after its step.
#[derive(Debug, Default, Deserialize)]
pub(super) struct Observation {
    pub picker: Option<String>,
    pub open: bool,
    pub heading: Option<String>,
    #[serde(default)]
    pub radios: Vec<Radio>,
    pub level: Option<String>,
    pub value: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Outcome {
    Selected,
    NoPicker,
    UnknownModel,
    UnknownLevel,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Step {
    Open,
    Radio(usize),
    Key(&'static str, u32),
    /// Close the menu, then stop.
    Close(Outcome),
    Done(Outcome),
}

impl Step {
    pub(super) fn request(&self) -> Value {
        match self {
            Step::Open => json!({"kind": "open"}),
            Step::Radio(index) => json!({"kind": "radio", "index": index}),
            Step::Key(key, times) => json!({"kind": "key", "key": key, "times": times}),
            Step::Close(_) => json!({"kind": "close"}),
            Step::Done(_) => Value::Null,
        }
    }
}

/// The original choice, put back when the wanted level does not exist.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Start {
    radio: Option<usize>,
    value: Option<u32>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) enum Progress {
    #[default]
    Begin,
    Opened,
    Picked { level: Option<String>, start: Start },
    Climb { level: String, start: Start, rights: u32 },
    RestoreRadio { start: Start },
    RestoreFloor { start: Start },
    RestoreClimb { start: Start, rights: u32 },
}

const SLIDER_STEPS: u32 = 8;

fn tokens(label: &str) -> Vec<String> {
    label.to_lowercase().replace("gpt-", " ")
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|t| !t.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Every wanted word appears in the current label.
pub(super) fn label_matches(current: &str, wanted: &str) -> bool {
    let have = tokens(current);
    let want = tokens(wanted);
    !want.is_empty() && want.iter().all(|t| have.contains(t))
}

/// The most specific visible radio whose words all belong to the wanted label.
pub(super) fn radio_for(radios: &[Radio], wanted: &str) -> Option<usize> {
    let want = tokens(wanted);
    radios.iter().enumerate()
        .filter(|(_, r)| r.visible)
        .map(|(i, r)| (i, tokens(&r.text)))
        .filter(|(_, t)| !t.is_empty() && t.iter().all(|w| want.contains(w)))
        .max_by_key(|(i, t)| (t.len(), usize::MAX - i))
        .map(|(i, _)| i)
}

/// The wanted words that the radio does not cover: the power level, if any.
pub(super) fn effort(wanted: &str, radio_text: &str) -> Option<String> {
    let used = tokens(radio_text);
    let rest: Vec<String> = tokens(wanted).into_iter().filter(|t| !used.contains(t)).collect();
    (!rest.is_empty()).then(|| rest.join(" "))
}

/// "6.3 Astra\nСредний\n…" → "6.3 Astra Средний".
fn heading(o: &Observation) -> String {
    o.heading.as_deref().unwrap_or("").lines().take(2).collect::<Vec<_>>().join(" ")
}

/// "Instant, 1 из 6." → "Instant".
fn level_name(o: &Observation) -> &str {
    o.level.as_deref().unwrap_or("").split(',').next().unwrap_or("").trim()
}

fn value(o: &Observation) -> Option<u32> {
    o.value.as_deref()?.trim().parse().ok()
}

fn checked(o: &Observation) -> Option<usize> {
    o.radios.iter().position(|r| r.checked)
}

/// `Selected` only when the menu heading shows the whole wanted label,
/// e.g. a radio click that did not land leaves the old model.
fn confirmed(wanted: &str, o: &Observation) -> Outcome {
    if label_matches(&heading(o), wanted) { Outcome::Selected } else { Outcome::UnknownModel }
}

/// The next step towards `wanted`, given what the picker shows now.
pub(super) fn next(wanted: &str, o: &Observation, progress: Progress) -> (Step, Progress) {
    use Progress::*;
    match progress {
        Begin => match o.picker.as_deref() {
            None => (Step::Done(Outcome::NoPicker), Begin),
            Some(label) if label_matches(label, wanted) => (Step::Done(Outcome::Selected), Begin),
            Some(_) if !o.open => (Step::Open, Opened),
            Some(_) => next(wanted, o, Opened),
        },
        Opened if !o.open => (Step::Done(Outcome::NoPicker), Opened),
        Opened if label_matches(&heading(o), wanted) => (Step::Close(Outcome::Selected), Opened),
        Opened => {
            let radio = radio_for(&o.radios, wanted);
            // Several words and no matching radio: an unknown model, leave the page as it is.
            if radio.is_none() && tokens(wanted).len() > 1 {
                return (Step::Close(Outcome::UnknownModel), Opened);
            }
            let level = effort(wanted, radio.map_or("", |i| o.radios[i].text.as_str()));
            let start = Start { radio: checked(o), value: value(o) };
            let picked = Picked { level, start };
            match radio {
                Some(i) if !o.radios[i].checked => (Step::Radio(i), picked),
                _ => next(wanted, o, picked),
            }
        }
        p @ Picked { level: None, .. } => (Step::Close(confirmed(wanted, o)), p),
        Picked { level: Some(level), start } => {
            if label_matches(level_name(o), &level) {
                (Step::Close(confirmed(wanted, o)), Picked { level: Some(level), start })
            } else if o.level.is_none() {
                next(wanted, o, RestoreRadio { start })
            } else {
                (Step::Key("ArrowLeft", SLIDER_STEPS), Climb { level, start, rights: 0 })
            }
        }
        Climb { level, start, rights } => {
            if label_matches(level_name(o), &level) {
                (Step::Close(confirmed(wanted, o)), Climb { level, start, rights })
            } else if rights >= SLIDER_STEPS {
                next(wanted, o, RestoreRadio { start })
            } else {
                (Step::Key("ArrowRight", 1), Climb { level, start, rights: rights + 1 })
            }
        }
        RestoreRadio { start } => match start.radio {
            Some(i) if checked(o) != Some(i) && i < o.radios.len() => (Step::Radio(i), RestoreFloor { start }),
            _ => next(wanted, o, RestoreFloor { start }),
        },
        RestoreFloor { start } => match start.value {
            Some(_) if o.level.is_some() => (Step::Key("ArrowLeft", SLIDER_STEPS), RestoreClimb { start, rights: 0 }),
            _ => (Step::Close(Outcome::UnknownLevel), RestoreFloor { start }),
        },
        RestoreClimb { start, rights } => match (start.value, value(o)) {
            (Some(goal), Some(now)) if now < goal && rights < SLIDER_STEPS => {
                (Step::Key("ArrowRight", 1), RestoreClimb { start, rights: rights + 1 })
            }
            _ => (Step::Close(Outcome::UnknownLevel), RestoreClimb { start, rights }),
        },
    }
}

#[cfg(test)]
#[path = "model_step_tests.rs"]
mod tests;
