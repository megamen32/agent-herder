use super::*;
use serde_json::json;

fn envelope() -> Value {
    json!({"commandId": "c", "type": "sendText", "payload": {"text": "t", "requestedDelivery": "queue"}})
}

#[test]
fn absent_or_empty_images_keep_the_envelope_byte_for_byte() {
    for images in [Value::Null, json!([])] {
        assert_eq!(with_attachments(envelope(), &images), Ok(envelope()));
    }
}

#[test]
fn images_become_payload_attachments_with_native_field_names() {
    let images =
        json!([{"path": "/tmp/a.png", "fileName": "a.png", "mimeType": "image/png", "bytes": 3}]);
    let out = with_attachments(envelope(), &images).unwrap();
    assert_eq!(
        out["payload"]["attachments"],
        json!([{"ref": "/tmp/a.png", "fileName": "a.png", "mime": "image/png", "bytes": 3}])
    );
    assert_eq!(out["payload"]["text"], "t");
}

#[test]
fn an_image_without_a_path_refuses_by_index() {
    let images = json!([{"path": "/ok.png"}, {"path": "  "}]);
    assert_eq!(
        with_attachments(envelope(), &images),
        Err(Error::Images(send_plan::Fault::Attachment(1)))
    );
    assert_eq!(
        with_attachments(envelope(), &json!("x")),
        Err(Error::Images(send_plan::Fault::NotAList))
    );
}

#[test]
fn an_envelope_without_payload_object_is_refused() {
    let images = json!([{"path": "/a.png"}]);
    assert_eq!(
        with_attachments(json!({"commandId": "c"}), &images),
        Err(Error::NoPayload)
    );
}

#[test]
fn each_refusal_names_what_is_wrong() {
    use super::{Error, refusal_reason};
    use crate::adapters::zcode::send_plan::Fault;
    assert!(refusal_reason(&Error::Images(Fault::Attachment(2))).contains("Вложение 2"));
    assert!(refusal_reason(&Error::Images(Fault::NotAList)).contains("списком"));
    assert!(refusal_reason(&Error::NoPayload).contains("payload"));
}

#[test]
fn the_pre_send_check_agrees_with_the_envelope_seam() {
    let cases = [
        (Value::Null, Ok(())),
        (json!([]), Ok(())),
        (json!([{"path": "/a.png"}]), Ok(())),
        (json!([{"path": "/a.png"}, {}]), Err(Error::Images(send_plan::Fault::Attachment(1)))),
        (json!([{}]), Err(Error::Images(send_plan::Fault::Attachment(0)))),
        (json!("x"), Err(Error::Images(send_plan::Fault::NotAList))),
    ];
    for (images, expected) in cases {
        assert_eq!(check(&images), expected, "{images}");
        assert_eq!(check(&images).is_ok(), with_attachments(envelope(), &images).is_ok(), "{images}");
    }
}
