use super::*;

#[derive(Debug, Clone)]
pub struct ObservedMessage {
    pub message: IndexedMessage,
    /// False only when this normalized projection omitted completion evidence.
    pub finality_known: bool,
    /// A native ID was absent; the provisional position is safe only in a full source.
    pub positional_id: bool,
}

#[derive(Debug, Clone)]
pub struct TranscriptObservation {
    pub messages: Vec<ObservedMessage>,
    pub recognized: bool,
}
