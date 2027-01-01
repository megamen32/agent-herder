use super::*;
use serde_json::json;

fn fixture() -> (Target, Value, Value, Value, Value) {
    let target: Target = serde_json::from_value(json!({
        "kind":"k3s","namespace":"synthetic","deployment":"worker","container":"app",
        "receipt":"/synthetic/image-receipt.json"
    }))
    .unwrap();
    let deployment = json!({
        "metadata":{"name":"worker","namespace":"synthetic","uid":"deploy-uid","generation":2},
        "spec":{"replicas":2,"selector":{"matchLabels":{"app":"worker"}}},
        "status":{"observedGeneration":2,"replicas":2,"updatedReplicas":2,
                  "readyReplicas":2,"availableReplicas":2}
    });
    let image = format!("sha256:{}", "a".repeat(64));
    let pod = |name: &str| {
        json!({
            "metadata":{"name":name,"namespace":"synthetic","labels":{"app":"worker"},
                        "ownerReferences":[{"kind":"ReplicaSet","name":"worker-rs","uid":"rs-uid","controller":true}]},
            "status":{"phase":"Running","conditions":[{"type":"Ready","status":"True"}],
                      "containerStatuses":[{"name":"app","ready":true,"state":{"running":{}},
                                           "imageID":format!("registry.example/app@{image}")}]}
        })
    };
    let pods = json!({"items":[pod("worker-a"),pod("worker-b")]});
    let rs = json!({
        "metadata":{"name":"worker-rs","namespace":"synthetic","uid":"rs-uid",
                    "ownerReferences":[{"kind":"Deployment","name":"worker","uid":"deploy-uid","controller":true}]}
    });
    let receipt = json!({"source_sha":"b".repeat(40),"image_id":image});
    (target, deployment, pods, rs, receipt)
}

#[test]
fn only_the_designated_ready_running_replicas_prove_a_source_revision() {
    let (t, d, p, r, receipt) = fixture();
    assert_eq!(
        running_revision(&t, &d, &p, &r, &receipt),
        Some("b".repeat(40))
    );
    // A wanted template, release tag, or deployment revision is not a running image.
    let mut mutable = p.clone();
    mutable["items"][0]["status"]["containerStatuses"][0]["imageID"] =
        json!("registry.example/app:latest");
    mutable["items"][0]["spec"]["containers"] =
        json!([{"name":"app","image":"registry.example/app@sha256:desired"}]);
    assert_eq!(running_revision(&t, &d, &mutable, &r, &receipt), None);
    let mut other_receipt = receipt.clone();
    other_receipt["image_id"] = json!(format!("sha256:{}", "c".repeat(64)));
    assert_eq!(running_revision(&t, &d, &p, &r, &other_receipt), None);
    assert_eq!(running_revision(&t, &d, &p, &r, &Value::Null), None);
}

#[test]
fn mixed_stale_unready_or_unowned_replicas_never_look_live() {
    let (t, d, p, r, receipt) = fixture();
    let mut wrong = d.clone();
    wrong["status"]["observedGeneration"] = json!(1);
    assert_eq!(running_revision(&t, &wrong, &p, &r, &receipt), None);
    let mut wrong = d.clone();
    wrong["status"]["updatedReplicas"] = json!(1);
    assert_eq!(running_revision(&t, &wrong, &p, &r, &receipt), None);
    let mut wrong = p.clone();
    wrong["items"][1]["status"]["containerStatuses"][0]["imageID"] =
        json!(format!("sha256:{}", "c".repeat(64)));
    assert_eq!(running_revision(&t, &d, &wrong, &r, &receipt), None);
    let mut wrong = p.clone();
    wrong["items"][1]["status"]["containerStatuses"][0]["ready"] = json!(false);
    assert_eq!(running_revision(&t, &d, &wrong, &r, &receipt), None);
    let mut wrong = p.clone();
    wrong["items"][1]["metadata"]["deletionTimestamp"] = json!("2026-12-31T00:00:00Z");
    assert_eq!(running_revision(&t, &d, &wrong, &r, &receipt), None);
    let mut wrong = r.clone();
    wrong["metadata"]["ownerReferences"][0]["uid"] = json!("unrelated");
    assert_eq!(running_revision(&t, &d, &p, &wrong, &receipt), None);
    let mut wrong = p.clone();
    wrong["items"].as_array_mut().unwrap().pop();
    assert_eq!(running_revision(&t, &d, &wrong, &r, &receipt), None);
}

#[test]
fn malformed_or_broad_target_selection_is_not_admitted() {
    let (mut t, mut d, _, _, _) = fixture();
    assert_eq!(selector(&t, &d).as_deref(), Some("app=worker"));
    d["spec"]["selector"]["matchExpressions"] = json!([{"key":"x","operator":"Exists"}]);
    assert!(selector(&t, &d).is_none());
    t.namespace = "--all-namespaces".into();
    assert!(!t.valid());
}
