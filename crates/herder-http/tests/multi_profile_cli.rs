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

#[test]
fn public_mcp_flags_do_not_hide_the_trusted_owner_profile() {
    let owner = "/profiles/owner.json";
    let args = [
        "herder-http",
        "--public-origin",
        "https://tls-home.t.became.bezrabotnyi.com",
        "--mcp-ingress",
        "managed@127.0.0.1:18788",
        "--mcp-bezhook",
        "/profiles/mcp-bezhook.json",
        "--trusted-owner-profile",
        owner,
    ];

    assert_eq!(
        herder_http::profile_paths(&args).unwrap(),
        vec![std::path::PathBuf::from(owner)],
    );
}
