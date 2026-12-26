//! Pure attachment authority and admission decisions. The verified registry
//! mapping, not a harness name or a client supplied address, is authoritative.
use super::upload::{self, Kind};
use herder::domain::attachment::{MAX_ATTACHMENT_BYTES, MAX_ATTACHMENTS};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Scope {
    pub host: String,
    pub harness: String,
    pub session: String,
    pub instance: String,
    pub session_ref: String,
}
impl Scope {
    pub fn verified(host: &str, harness: &str, session: &str, mapping: &Value) -> Option<Self> {
        let text = |value: &Value| {
            value
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .map(str::to_owned)
        };
        let owner = &mapping["owner"];
        if owner["node_ref"] != host
            || owner["harness"] != harness
            || owner["native_session_id"] != session
        {
            return None;
        }
        Some(Self {
            host: host.into(),
            harness: harness.into(),
            session: session.into(),
            instance: text(&owner["instance_ref"])?,
            session_ref: text(&mapping["session_ref"])?,
        })
    }
    pub fn matches_upload(&self, body: &Value) -> bool {
        body["hostId"] == self.host
            && body["instanceRef"] == self.instance
            && body["sessionRef"] == self.session_ref
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Capabilities {
    pub image: bool,
    pub file: bool,
}
impl Capabilities {
    pub fn declared(scope: &Scope, discovery: &Value) -> Self {
        let Some(rows) = discovery["instances"].as_array() else {
            return Self::default();
        };
        let mut matching = rows.iter().filter(|row| {
            row["node_ref"] == scope.host
                && row["harness"] == scope.harness
                && row["instance_ref"] == scope.instance
        });
        let Some(row) = matching.next() else {
            return Self::default();
        };
        if matching.next().is_some() || row["availability"] == "unavailable" {
            return Self::default();
        }
        let flags = &row["capabilities"]["controlCapabilities"];
        Self {
            image: flags["imageInput"] == true,
            file: flags["fileInput"] == true,
        }
    }
    pub fn accepts(self, kind: Kind) -> bool {
        match kind {
            Kind::Image => self.image,
            Kind::File => self.file,
        }
    }
    pub fn view(self, scope: &Scope) -> Value {
        json!({"target":{"hostId":scope.host,"harness":scope.harness,"sessionId":scope.session},"instanceRef":scope.instance,"sessionRef":scope.session_ref,"available":self.image || self.file,"imageInput":self.image,"fileInput":self.file,"maxBytes":MAX_ATTACHMENT_BYTES,"maxFiles":MAX_ATTACHMENTS,"reason":if self.image || self.file { None } else { Some("attachment_delivery_not_ported") }})
    }
}
/// Unknown is not a refusal: an owner that has not answered in time is treated as
/// taking files, and the delivery itself still refuses what it cannot carry.
pub(super) fn assumed(known: Option<Capabilities>) -> Capabilities {
    known.unwrap_or(Capabilities {
        image: true,
        file: true,
    })
}
/// What the opened chat shows. `None` = the owner has not answered in time.
pub(super) fn detail(scope: &Scope, known: Option<Capabilities>) -> Value {
    let mut view = assumed(known).view(scope);
    if known.is_none() {
        view["reason"] = json!("attachment_capabilities_unknown");
    }
    view
}
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Admission<'a> {
    Text,
    Files(&'a [String]),
    Invalid,
}
pub(super) fn admission(ids: Option<&[String]>) -> Admission<'_> {
    match ids {
        None | Some([]) => Admission::Text,
        Some(ids)
            if ids.len() <= MAX_ATTACHMENTS && ids.iter().all(|id| upload::is_sha256_hex(id)) =>
        {
            Admission::Files(ids)
        }
        _ => Admission::Invalid,
    }
}

/// All metadata and budget decisions are pure. No blob is opened for an old,
/// foreign, malformed or oversized record.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum DeliveryError {
    Reattach,
    TooLarge,
    Unsupported,
}
#[derive(Debug, PartialEq, Eq)]
pub(super) struct BoundRecord<'a> {
    pub kind: Kind,
    pub name: &'a str,
    pub mime: &'a str,
    pub extension: String,
    pub size: usize,
}
pub(super) fn bound_record<'a>(
    id: &str,
    record: &'a Value,
    scope: &Scope,
    remaining: usize,
    caps: Capabilities,
) -> Result<BoundRecord<'a>, DeliveryError> {
    let stored: Scope =
        serde_json::from_value(record["bindingV2"].clone()).map_err(|_| DeliveryError::Reattach)?;
    if &stored != scope || record["id"] != id {
        return Err(DeliveryError::Reattach);
    }
    let kind = match record["kind"].as_str() {
        Some("file") => Kind::File,
        Some("image") => Kind::Image,
        _ => return Err(DeliveryError::Reattach),
    };
    if !caps.accepts(kind) {
        return Err(DeliveryError::Unsupported);
    }
    let name = record["fileName"].as_str().ok_or(DeliveryError::Reattach)?;
    let mime = record["mimeType"].as_str().ok_or(DeliveryError::Reattach)?;
    let extension = upload::extension_for(kind, mime, name).ok_or(DeliveryError::Reattach)?;
    let size = record["bytes"].as_u64().ok_or(DeliveryError::Reattach)?;
    if size == 0 || size > remaining as u64 {
        return Err(DeliveryError::TooLarge);
    }
    Ok(BoundRecord {
        kind,
        name,
        mime,
        extension,
        size: size as usize,
    })
}
pub(super) fn verify_blob(
    rec: &BoundRecord<'_>,
    id: &str,
    scope: &Scope,
    bytes: &[u8],
) -> Result<herder::domain::attachment::InlineAttachment, DeliveryError> {
    if bytes.len() != rec.size
        || !upload::content_matches(rec.kind, rec.mime, bytes)
        || upload::bound_id(scope, rec.kind, rec.name, rec.mime, bytes) != id
    {
        return Err(DeliveryError::Reattach);
    }
    upload::inline(rec.name, rec.mime, bytes).map_err(|_| DeliveryError::Reattach)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn mapping() -> Value {
        json!({"session_ref":"s-ref","owner":{"node_ref":"h","harness":"x","native_session_id":"same","instance_ref":"i"}})
    }
    #[test]
    fn scope_requires_verified_exact_owner_and_upload_binding() {
        let scope = Scope::verified("h", "x", "same", &mapping()).unwrap();
        for (body, expected) in [
            (
                json!({"hostId":"h","instanceRef":"i","sessionRef":"s-ref"}),
                true,
            ),
            (
                json!({"hostId":"other","instanceRef":"i","sessionRef":"s-ref"}),
                false,
            ),
            (json!({"hostId":"h","instanceRef":"i"}), false),
            (
                json!({"hostId":"h","instanceRef":"other","sessionRef":"s-ref"}),
                false,
            ),
        ] {
            assert_eq!(scope.matches_upload(&body), expected);
        }
        assert!(Scope::verified("other", "x", "same", &mapping()).is_none());
    }
    #[test]
    fn exact_declaration_never_borrows_from_another_host_or_instance() {
        let scope = Scope::verified("h", "x", "same", &mapping()).unwrap();
        let row = json!({"node_ref":"h","harness":"x","instance_ref":"i","capabilities":{"controlCapabilities":{"fileInput":true,"imageInput":false}}});
        let mut foreign = row.clone();
        foreign["node_ref"] = json!("other");
        foreign["capabilities"]["controlCapabilities"]["imageInput"] = json!(true);
        let expected = Capabilities {
            image: false,
            file: true,
        };
        assert_eq!(
            Capabilities::declared(&scope, &json!({"instances":[foreign.clone(),row.clone()]})),
            expected
        );
        assert_eq!(
            Capabilities::declared(&scope, &json!({"instances":[foreign]})),
            Capabilities::default()
        );
        assert_eq!(
            Capabilities::declared(&scope, &json!({"instances":[row.clone(),row]})),
            Capabilities::default()
        );
        assert_eq!(expected.view(&scope)["maxBytes"], MAX_ATTACHMENT_BYTES);
        assert!(expected.accepts(Kind::File));
        assert!(!expected.accepts(Kind::Image));
    }
    #[test]
    fn an_owner_that_has_not_answered_keeps_its_controls() {
        let scope = Scope::verified("h", "x", "same", &mapping()).unwrap();
        let file_only = Capabilities {
            image: false,
            file: true,
        };
        let not_ported = json!("attachment_delivery_not_ported");
        let unknown = json!("attachment_capabilities_unknown");
        for (known, image, file, reason) in [
            (Some(file_only), false, true, Value::Null),
            (Some(Capabilities::default()), false, false, not_ported),
            (None, true, true, unknown),
        ] {
            let view = detail(&scope, known);
            assert_eq!(view["imageInput"], image, "{known:?}");
            assert_eq!(view["fileInput"], file, "{known:?}");
            assert_eq!(view["available"], image || file, "{known:?}");
            assert_eq!(view["reason"], reason, "{known:?}");
        }
    }
    #[test]
    fn stored_record_checks_owner_and_budget_before_blob_access() {
        let scope = Scope::verified("h", "x", "same", &mapping()).unwrap();
        let caps = Capabilities {
            image: false,
            file: true,
        };
        let id = upload::bound_id(&scope, Kind::File, "fixture.txt", "text/plain", b"hi");
        let good = json!({"id":id,"kind":"file","fileName":"fixture.txt","mimeType":"text/plain","bytes":2,"bindingV2":scope});
        let mut old = good.clone();
        old.as_object_mut().unwrap().remove("bindingV2");
        let mut foreign = good.clone();
        foreign["bindingV2"]["host"] = json!("other");
        let mut oversize = good.clone();
        oversize["bytes"] = json!(3);
        for (r, remaining, c, expected) in [
            (old, 2, caps, DeliveryError::Reattach),
            (foreign, 2, caps, DeliveryError::Reattach),
            (oversize, 2, caps, DeliveryError::TooLarge),
            (good.clone(), 1, caps, DeliveryError::TooLarge),
            (
                good.clone(),
                2,
                Capabilities::default(),
                DeliveryError::Unsupported,
            ),
        ] {
            assert_eq!(bound_record(&id, &r, &scope, remaining, c), Err(expected));
        }
        let record = bound_record(&id, &good, &scope, 2, caps).unwrap();
        assert_eq!(
            verify_blob(&record, &id, &scope, b"hi")
                .unwrap()
                .data_base64,
            "aGk="
        );
        assert_eq!(
            verify_blob(&record, &id, &scope, b"ho"),
            Err(DeliveryError::Reattach)
        );
    }
    #[test]
    fn message_attachment_intent_is_decided_before_any_io() {
        let good = vec!["a".repeat(64)];
        let too_many = vec!["a".repeat(64); MAX_ATTACHMENTS + 1];
        let bad = vec!["../file".into()];
        for (ids, expected) in [
            (None, Admission::Text),
            (Some(&[][..]), Admission::Text),
            (Some(&good[..]), Admission::Files(&good)),
            (Some(&too_many[..]), Admission::Invalid),
            (Some(&bad[..]), Admission::Invalid),
        ] {
            assert_eq!(admission(ids), expected);
        }
    }
}
