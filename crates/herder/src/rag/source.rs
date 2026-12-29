//! The one transcript reader of the semantic index. Only a current opaque
//! SourcePermit selects a session; its messages come from herder's own word
//! index, so every harness, moved or archived transcript reads the same way.
use super::{indexing::Message, scope::SourcePermit};

type Error = Box<dyn std::error::Error + Send + Sync>;

pub struct Transcript {
    pub id: String,
    pub title: String,
    pub cwd: String,
    pub messages: Vec<Message>,
}

/// Opaque metadata witness for an unchanged source, not authorization to read
/// or mutate its transcript. The timestamp is used for a quiet period.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceFingerprint {
    pub digest: String,
    pub last_changed_ms: i64,
}

/// No message text is read here: only the word index revision.
pub(super) fn fingerprint(permit:&SourcePermit)->Result<Option<SourceFingerprint>,Error> {
    Ok(permit.metadata_fingerprint()?)
}

/// Read one current, authorized source. Obtain a fresh permit per attempt.
pub fn read(permit: &SourcePermit) -> Result<Transcript, Error> {
    let messages = permit.messages()?;
    Ok(transcript(permit.native_id(), permit.project_label()?, messages))
}

/// Pure: the session as the index embeds it. The word index has no title, so
/// the native ID stands in, as it did for a native rollout without one.
fn transcript(id: &str, project: &str, messages: Vec<Message>) -> Transcript {
    Transcript { id: id.into(), title: id.into(), cwd: project.into(), messages }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_transcript_keeps_the_native_id_project_and_message_order() {
        let message = |id: &str| Message { id: id.into(), role: "user".into(), text: format!("text {id}"), timestamp_ms: 1 };
        let read = transcript("native", "/synthetic/project", vec![message("a"), message("b")]);
        assert_eq!((read.id.as_str(), read.title.as_str(), read.cwd.as_str()), ("native", "native", "/synthetic/project"));
        assert_eq!(read.messages.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["a", "b"]);
    }
}
