//! How a goal or a direction is measured: what is read, where it started,
//! the last real reading and where it should get. A new measure changes only
//! the parts it names; an empty text clears a part.

use super::decide::Code;
use super::task::Task;
use serde::{Deserialize, Serialize};

/// Each part is a short reading, not a report.
pub const MAX_MEASURE_BYTES: usize = 256;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Measure {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub what: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub now: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
}

impl Measure {
    fn parts(&self) -> [&Option<String>; 4] {
        [&self.what, &self.start, &self.now, &self.target]
    }

    pub fn check(&self) -> Result<(), Code> {
        let fine = |part: &&Option<String>| {
            part.as_deref().is_none_or(|text| text.len() <= MAX_MEASURE_BYTES && !text.chars().any(char::is_control))
        };
        if self.parts().iter().all(fine) { Ok(()) } else { Err("invalid_measure") }
    }
}

fn merged(new: Option<String>, old: Option<String>) -> Option<String> {
    match new {
        Some(text) => Some(text.trim().to_owned()).filter(|text| !text.is_empty()),
        None => old,
    }
}

/// The measure after a line: the named parts replace the old ones.
pub fn next_measure(current: Option<&Task>, new: Option<Measure>) -> Option<Measure> {
    let old = current.and_then(|task| task.measure.clone());
    let Some(new) = new else { return old };
    let old = old.unwrap_or_default();
    let measure = Measure {
        what: merged(new.what, old.what),
        start: merged(new.start, old.start),
        now: merged(new.now, old.now),
        target: merged(new.target, old.target),
    };
    (measure != Measure::default()).then_some(measure)
}

#[cfg(test)]
#[path = "measure_tests.rs"]
mod tests;
