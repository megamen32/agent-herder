#[test]
fn http_owner_accepts_three_trusted_profiles() {
    let args = [
        "herder-http",
        "--listen",
        "127.0.0.1:18787",
        "--trusted-owner-profile",
        "/profiles/codex.json",
        "--trusted-owner-profile",
        "/profiles/zcode.json",
        "--trusted-owner-profile",
        "/profiles/chatgpt.json",
    ];

    assert_eq!(herder_http::profile_paths(&args).unwrap().len(), 3);
}
