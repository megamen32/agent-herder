//! Claude control is exposed by AHAP when the approved runner advertises it.

pub const METHODS: &[&str] = &[
    "createSession",
    "sendMessage",
    "stopSession",
    "resumeSession",
    "respondPermission",
];
