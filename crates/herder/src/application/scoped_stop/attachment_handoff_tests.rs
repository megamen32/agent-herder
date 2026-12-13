use super::*;
use crate::domain::attachment::InlineAttachment;

struct Handoff {
    refusal: Option<&'static str>,
    caption: bool,
}

impl BoundedNativeHandoff for Handoff {
    fn attachment_refusal_reason(&self) -> Option<&'static str> {
        self.refusal
    }
    fn requires_attachment_caption(&self) -> bool {
        self.caption
    }
    fn submit_bounded(
        &self,
        _: DispatchPlan,
        _: &str,
        _: &RequestKey,
    ) -> Result<Admission, SubmitError> {
        panic!("admission fixture must not perform I/O")
    }
}

#[test]
fn automatic_handoff_file_admission_and_diagnostics() {
    let file = InlineAttachment {
        name: "handoff.txt".into(),
        mime_type: "text/plain".into(),
        data_base64: "aGk=".into(),
    };
    let files = [file];
    let payload = SendPayload::new("handoff", &files).unwrap();
    let cases = [
        (
            Handoff {
                refusal: None,
                caption: false,
            },
            Ok(()),
        ),
        (
            Handoff {
                refusal: Some("missing_send_message"),
                caption: false,
            },
            Err(GateError::AttachmentsUnsupported("missing_send_message")),
        ),
    ];
    for (handoff, expected) in cases {
        assert_eq!(handoff.check_attachment_support(payload), expected);
    }
    let handoff = Handoff {
        refusal: None,
        caption: true,
    };
    assert_eq!(
        handoff.check_attachment_support(SendPayload::new(" ", &files).unwrap()),
        Err(GateError::InvalidAttachments(
            "the provider requires nonempty text with attachments"
        ))
    );
    assert_eq!(
        Handoff {
            refusal: Some("missing_init"),
            caption: true
        }
        .check_attachment_support("text only".into()),
        Ok(())
    );
    assert!(
        SendPayload::new(
            "handoff",
            &[InlineAttachment {
                name: "../secret".into(),
                ..files[0].clone()
            }]
        )
        .is_err()
    );
}
