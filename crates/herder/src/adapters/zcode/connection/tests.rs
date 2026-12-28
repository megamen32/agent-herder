use super::*;
use crate::domain::address::NodeRef;
use serde_json::json;

#[test]
fn listen_frames_carry_the_listen_type_and_channel_header() {
    let bytes = encode_message(
        LISTEN_TYPE,
        9,
        "zcode-agent",
        "onDynamicSessionEvent",
        json!({"sessionId": "ses_a"}),
    )
    .unwrap();
    let (header, payload) = decode_frame(&bytes).unwrap();
    assert_eq!(bytes[0], 1);
    assert_eq!(
        header,
        vec![
            json!(102),
            json!(9),
            json!("zcode-agent"),
            json!("onDynamicSessionEvent")
        ]
    );
    assert_eq!(payload, json!({"sessionId": "ses_a"}));
}

#[test]
fn instance_requires_absolute_profile_and_explicit_identity() {
    let valid = InstanceRef {
        node: NodeRef("local".into()),
        instance_id: "profile-a".into(),
    };
    assert!(ZcodeInstance::new(valid.clone(), PathBuf::from("relative")).is_err());
    assert!(
        ZcodeInstance::new(
            InstanceRef {
                instance_id: " ".into(),
                ..valid.clone()
            },
            PathBuf::from("/srv/zcode-a"),
        )
        .is_err()
    );
    assert_eq!(
        ZcodeInstance::new(valid, PathBuf::from("/srv/zcode-a"))
            .unwrap()
            .server_root,
        PathBuf::from("/srv/zcode-a")
    );
}
