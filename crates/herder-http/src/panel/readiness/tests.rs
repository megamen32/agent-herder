use super::*;

#[test]
fn service_requests_require_one_unambiguous_bearer_and_exact_origin() {
    for (value, site, path, expected) in [
        ("Bearer a", SITE, PATH, 200),
        ("Bearer a", SITE, "/other", 403),
        ("Bearer a", SITE, "/api/rag/qdrant-ready?x", 403),
        ("Bearer a", "https://other.invalid", PATH, 403),
        ("Basic a", SITE, PATH, 400),
        ("Bearer a, Bearer b", SITE, PATH, 400),
    ] {
        let req = Request::builder()
            .uri(path)
            .header(header::AUTHORIZATION, value)
            .body(axum::body::Body::empty())
            .unwrap();
        assert_eq!(
            credential(&req, site)
                .map(|v| if v.is_some() { 200 } else { 401 })
                .unwrap_or_else(|e| e.as_u16()),
            expected
        );
    }
}

#[test]
fn scope_and_identity_are_exact() {
    let reply = json!({"allowed":true,"subject":"service:a.b-1_c","grant_id":"g","audience":SITE,"method":"GET","path":PATH});
    let valid = |value: &serde_json::Value, owner: &str| approved(value.to_string().as_bytes(), owner).is_some();
    assert!(valid(&reply, "owner"));
    assert!(!valid(&reply, "service:a.b-1_c"));
    for (field, value) in [
        ("allowed", json!(false)),
        ("grant_id", json!(" ")),
        ("audience", json!("https://other.invalid")),
        ("method", json!("HEAD")),
        ("path", json!("/api/workflows")),
        ("subject", json!("admin")),
        ("subject", json!("service:")),
        ("subject", json!("service:_bad")),
        ("subject", json!("service:aB")),
        ("subject", json!(format!("service:{}", "x".repeat(65)))),
    ] {
        let mut changed = reply.clone();
        changed[field] = value;
        assert!(!valid(&changed, "owner"), "{changed}");
    }
    assert!(approved(b"{}", "owner").is_none());
    assert!(approved(b"not-json", "owner").is_none());
}

#[test]
fn destination_only_accepts_local_sso_config() {
    assert_eq!(
        destination("http://127.0.0.1:18991/check").unwrap(),
        "http://127.0.0.1:18991/service-grants/verify"
    );
    for url in [
        "http://evil/check",
        "http://127.0.0.1:99@evil/check",
        "http://127.0.0.1:4/check?next=evil",
        "http://127.0.0.1:0/check",
    ] {
        assert!(destination(url).is_none());
    }
}
