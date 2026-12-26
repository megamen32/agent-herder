"""Provider-specific proof for a reviewed fresh browser registration."""
import hashlib


def binding_proof(kind, env, bundle, *, validate_browser_transport, validate_herder_extension, canonical, digest):
    if kind == "chatgpt":
        if not isinstance(env, dict) or env.get("AHAP_BROWSER_TRANSPORT") != "bezbrowser":
            raise ValueError("retired ChatGPT extension transport; use bezbrowser")
        validate_browser_transport(env)
        config_path = canonical(env["AHAP_BEZBROWSER_CONFIG"])
        if config_path.is_relative_to(bundle):
            raise ValueError("browser registration config must be independent of the candidate")
        return {"bezbrowser_config_sha256": digest(config_path)}, None, None
    token, port = validate_herder_extension(env)
    if canonical(env["AHAP_BROWSER_EXTENSION_TOKEN_FILE"]).is_relative_to(bundle):
        raise ValueError("browser registration token must be independent of the candidate")
    return {"token_sha256": hashlib.sha256(token).hexdigest()}, token, port
