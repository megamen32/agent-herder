//! Launcher compatibility keys. Neither a matching event nor a key proves delivery.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fmt::Write;

fn text(s: &str) -> Option<&str> {
    let s = s.trim_matches(|c: char| c == '\u{feff}' || (c.is_whitespace() && c != '\u{85}'));
    (!s.is_empty()).then_some(s)
}

fn bounded(s: &str) -> Option<&str> {
    text(s).filter(|_| s.encode_utf16().count() <= 1024)
}

// Node path.posix.normalize preserves trailing slashes and unresolved relative parents.
pub(super) fn normalize(path: &str) -> String {
    let absolute = path.starts_with('/');
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => (),
            ".." if parts.last().is_some_and(|p| *p != "..") => {
                parts.pop();
            }
            ".." if absolute => (),
            _ => parts.push(part),
        }
    }
    let mut out = if absolute {
        String::from("/")
    } else {
        String::new()
    };
    out.push_str(&parts.join("/"));
    if out.is_empty() {
        out.push('.');
    }
    if path.ends_with('/') && out != "/" {
        out.push('/');
    }
    out
}

#[derive(Debug, PartialEq, Eq)]
pub struct SessionKeys {
    pub base: String,
    pub workspace: String,
    pub source: String,
    pub cohort: String,
}

pub fn session_keys(
    harness: &str,
    id: &str,
    cwd: &str,
    configured: Option<&str>,
) -> Option<SessionKeys> {
    if !matches!(
        harness,
        "codex"
            | "opencode"
            | "claude"
            | "qoder"
            | "hermes"
            | "zcode"
            | "fast-agent"
            | "chatgpt"
            | "zai"
    ) {
        return None;
    }
    let base = format!("{harness}:{}", bounded(id)?);
    let workspace = normalize(configured.filter(|s| text(s).is_some()).unwrap_or(cwd));
    let source = format!("{base}:{}", normalize(bounded(&workspace)?));
    let digest = Sha256::digest(format!("{harness}:{workspace}"));
    let cohort = hex(&digest[..16]);
    Some(SessionKeys {
        base,
        workspace,
        source,
        cohort,
    })
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeIdentity {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_id: Option<String>,
}

impl NativeIdentity {
    pub fn event(data: &serde_json::Value, message_id: Option<&str>) -> Self {
        let get = |key: &str| data.get(key)?.as_str().and_then(text);
        Self {
            turn_id: get("turnId")
                .or_else(|| get("nativeTurnId"))
                .map(str::to_owned),
            input_id: get("inputId")
                .or_else(|| get("promptId"))
                .or_else(|| message_id.and_then(text))
                .map(str::to_owned),
        }
    }

    pub fn matches_event(&self, other: &Self) -> bool {
        if let Some(pair) = self.turn_id.as_ref().zip(other.turn_id.as_ref()) {
            return pair.0 == pair.1;
        }
        self.input_id.is_some() && self.input_id == other.input_id
    }

    pub fn fence(&self, session: &SessionKeys) -> Option<String> {
        let (kind, id) = match self.turn_id.as_deref() {
            Some(turn) => ("turn", turn),
            None => ("input", self.input_id.as_deref()?),
        };
        let mut key = format!("{}:{kind}:", session.base);
        for b in id.bytes() {
            if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
                key.push(b as char);
            } else {
                write!(key, "%{b:02X}").unwrap();
            }
        }
        Some(key)
    }
}

/// None means preserve the existing record without dispatching anything.
pub fn cold_failure(
    active: Option<&NativeIdentity>,
    admission_held: bool,
    failed: NativeIdentity,
) -> Option<NativeIdentity> {
    if admission_held
        || failed.turn_id.is_none()
        || active.is_some_and(|a| !a.matches_event(&failed))
    {
        return None;
    }
    Some(failed)
}

pub(super) fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        write!(out, "{b:02x}").unwrap();
    }
    out
}

fn dispatch_input(kind: &str, facts: &[&str]) -> String {
    let digest = Sha256::digest(serde_json::to_vec(facts).unwrap());
    format!("herder-{kind}-{}", hex(&digest[..24]))
}

pub fn continuation_input(session: &str, turn: &str, root: &str, activity: &str) -> String {
    dispatch_input("continuation", &[session, turn, root, activity])
}

pub fn reboot_input(session: &str, turn: &str, message: &str) -> String {
    dispatch_input("reboot", &[session, turn, message])
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Admission {
    Accepted,
    Pending,
    Unknown,
    NotSubmitted,
}

#[derive(Default)]
pub struct SendFacts<'a> {
    pub ok: bool,
    pub admission: Option<Admission>,
    pub admitted: bool,
    pub pending: bool,
    pub admission_unknown: bool,
    pub not_submitted: bool,
    pub turn_id: Option<&'a str>,
    pub native_input_message_id: Option<&'a str>,
}

/// Caller input IDs are deliberately absent: they are not native evidence.
pub fn admission(f: &SendFacts<'_>) -> Admission {
    use Admission::*;
    if f.pending || f.admission == Some(Pending) {
        Pending
    } else if f.admitted
        || f.admission == Some(Accepted)
        || [f.turn_id, f.native_input_message_id]
            .into_iter()
            .flatten()
            .any(|s| !s.is_empty())
    {
        Accepted
    } else if f.admission_unknown || f.admission == Some(Unknown) {
        Unknown
    } else if f.not_submitted || f.admission == Some(NotSubmitted) {
        NotSubmitted
    } else if f.ok {
        Accepted
    } else {
        Unknown
    }
}

/// Exact operation equality is stricter than event correlation. The returned
/// turn belongs to the receipt, not to the original failure boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Operation<'a> {
    pub source: &'a str,
    pub boundary: &'a NativeIdentity,
    pub dispatch_input: &'a str,
}

impl Operation<'_> {
    pub fn prior_result<'a>(
        &self,
        prior: &Self,
        result: &'a SendFacts<'a>,
    ) -> Option<&'a SendFacts<'a>> {
        (self == prior && text(self.source).is_some() && text(self.dispatch_input).is_some())
            .then_some(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn workspace_overrides_cwd_and_scopes_source_only() {
        let keys = session_keys("codex", " s ", "/alias", Some("//repo/./x/..")).unwrap();
        assert_eq!(keys.source, "codex:s:/repo");
        assert_eq!(keys.cohort, "364e9ca8cf46557dae49de6ad446ff27");
        assert_eq!(Some(keys), session_keys("codex", "s", "/repo", Some(" \t")));
        for (path, expected) in [("/../", "/"), ("a/../", "./"), ("../../x/", "../../x/")] {
            assert_eq!(normalize(path), expected);
        }
        assert!(session_keys("bad", "s", "/", None).is_none());
        assert!(bounded("\u{feff} ").is_none());
        assert!(bounded(&"🙂".repeat(512)).is_some());
        assert!(bounded(&"🙂".repeat(513)).is_none());
        assert_eq!(
            reboot_input("s", "t", "m"),
            "herder-reboot-32bfcda11a4d8e1eef629714329d86c862400a47862f6409"
        );
    }

    #[test]
    fn native_event_precedence_and_fences() {
        let keys = session_keys("zcode", "s", "/repo", None).unwrap();
        let event = json!({"turnId":" ","nativeTurnId":" т/! ","inputId":42,"promptId":"p"});
        let id = NativeIdentity::event(&event, Some("m"));
        assert_eq!(id.fence(&keys).unwrap(), "zcode:s:turn:%D1%82%2F!");
        let partial = NativeIdentity::event(&json!({}), Some(" p "));
        assert!(partial.matches_event(&id));
        assert_eq!(partial.fence(&keys).unwrap(), "zcode:s:input:p");
        let empty = NativeIdentity::default();
        assert!(!empty.matches_event(&empty));
        assert_eq!(empty.fence(&keys), None);
    }

    #[test]
    fn active_then_failed_round_trip_and_lagging_cold_scan() {
        let event = json!({"turnId":"t1","inputId":"i1"});
        let active = NativeIdentity::event(&event, None);
        let restored = serde_json::from_value(serde_json::to_value(&active).unwrap()).unwrap();
        let failed = cold_failure(Some(&restored), false, active.clone()).unwrap();
        assert_eq!(serde_json::to_value(&failed).unwrap(), event);
        let newer = NativeIdentity::event(&json!({"turnId":"t2","inputId":"i1"}), None);
        assert_eq!(cold_failure(Some(&newer), false, failed.clone()), None);
        assert_eq!(cold_failure(None, true, failed), None);
        assert_eq!(cold_failure(None, false, NativeIdentity::default()), None);
    }

    #[test]
    fn receipt_is_for_exact_operation_even_after_timeout_or_restart() {
        let boundary = NativeIdentity::event(&json!({"turnId":"t1"}), None);
        let prior = Operation {
            source: "codex:owned:/a",
            boundary: &boundary,
            dispatch_input: "failure-1",
        };
        let newer = NativeIdentity::event(&json!({"turnId":"t2"}), None);
        for (ok, admitted, turn_id, admission_unknown, expected) in [
            (
                true,
                true,
                Some("native-turn-1"),
                false,
                Admission::Accepted,
            ),
            (
                false,
                true,
                Some("native-turn-1"),
                false,
                Admission::Accepted,
            ),
            (false, false, None, true, Admission::Unknown),
            (false, true, None, true, Admission::Accepted),
        ] {
            let result = SendFacts {
                ok,
                admitted,
                turn_id,
                admission_unknown,
                ..Default::default()
            };
            let saved = prior.clone().prior_result(&prior, &result).unwrap();
            assert_eq!(admission(saved), expected);
            assert_eq!(saved.turn_id, turn_id);
            assert_eq!(saved.admission_unknown, admission_unknown);
            for next in [
                Operation {
                    boundary: &newer,
                    ..prior
                },
                Operation {
                    dispatch_input: "failure-2",
                    ..prior
                },
                Operation {
                    source: "codex:owned:/b",
                    ..prior
                },
            ] {
                assert!(next.prior_result(&prior, &result).is_none());
            }
        }
    }

    #[test]
    fn native_evidence_beats_refusal_and_pending_beats_acceptance() {
        use Admission::*;
        let mut f = SendFacts::default();
        assert_eq!(admission(&f), Unknown);
        f.ok = true;
        assert_eq!(admission(&f), Accepted);
        f.not_submitted = true;
        assert_eq!(admission(&f), NotSubmitted);
        f.admission = Some(Unknown);
        assert_eq!(admission(&f), Unknown);
        f.native_input_message_id = Some("m");
        assert_eq!(admission(&f), Accepted);
        f.pending = true;
        assert_eq!(admission(&f), Pending);
    }

    #[test]
    fn continuation_survives_crash_but_not_a_new_boundary() {
        let recover = |turn, root, activity| {
            continuation_input("codex-continuation-input-id", turn, root, activity)
        };
        let first = recover("continuation-turn", "original-turn", "activity-1");
        assert_eq!(
            first,
            "herder-continuation-ee1375056f9d6d46b5cfb7b15ab07e87d8df67c729b9417a"
        );
        assert_eq!(
            first,
            recover("continuation-turn", "original-turn", "activity-1")
        );
        assert_ne!(
            first,
            recover("continuation-turn", "original-turn", "activity-2")
        );
        assert_ne!(first, recover("continuation-turn", "other", "activity-1"));
        assert_ne!(first, recover("new", "original-turn", "activity-1"));
    }
}
