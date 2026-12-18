use super::*;

pub(crate) const HTTP_REQUEST_LIMIT: usize = 1024 * 1024;

pub(crate) const HTTP_RESPONSE_LIMIT: usize = 4 * 1024 * 1024;

pub(crate) const HTTP_RETRY_LIMIT: u64 = 3;

pub(crate) const HTTP_REDIRECT_LIMIT: u64 = 10;

pub(crate) const HTTP_TIMEOUT_LIMIT_MS: u64 = 120_000;

pub(crate) struct RawHttpResponse {
    pub(crate) status: u16,
    pub(crate) headers: BTreeMap<String, Vec<String>>,
    pub(crate) cookies: Vec<(String, String)>,
    pub(crate) text: String,
    pub(crate) secrets: Vec<String>,
}

pub(crate) fn http_failure_outcome(error: String, possible_mutation: bool) -> String {
    if possible_mutation { UNCONFIRMED_EXTERNAL_EFFECT.to_owned() } else { error }
}

pub(crate) fn http_method_is_replayable(method: &reqwest::Method) -> bool {
    matches!(*method, reqwest::Method::GET | reqwest::Method::HEAD | reqwest::Method::OPTIONS)
}

pub(crate) async fn execute_http_request(
    request: WorkflowHttpRequest,
    resolve_secret: impl FnMut(&str) -> Result<String, String>,
    allow_private: bool,
) -> Result<RawHttpResponse, String> {
    let request = materialize_http_request(request, resolve_secret, allow_private)?;
    let retries = if http_method_is_replayable(&request.method) { request.retries } else { 0 };
    for attempt in 0..=retries {
        let possible_mutation = AtomicBool::new(false);
        let result = tokio::time::timeout(
            request.timeout,
            execute_http_attempt(&request, allow_private, &possible_mutation),
        )
        .await
        .unwrap_or_else(|_| Err("HTTP request timed out".to_owned()))
        .map_err(|error| http_failure_outcome(error, possible_mutation.load(Ordering::Relaxed)));
        match result {
            Ok(response) if http_policy::uncertain_response(response.status, possible_mutation.load(Ordering::Relaxed)) => return Err(UNCONFIRMED_EXTERNAL_EFFECT.to_owned()),
            Ok(response)
                if attempt < retries
                    && (response.status == 429 || response.status >= 500) => {}
            Ok(response) => return Ok(response),
            Err(_) if attempt < retries => {}
            Err(error) => return Err(error),
        }
    }
    Err("HTTP request failed".into())
}

pub(crate) async fn execute_http_attempt(
    request: &MaterializedHttpRequest,
    allow_private: bool,
    possible_mutation: &AtomicBool,
) -> Result<RawHttpResponse, String> {
    let mut url = request.url.clone();
    let mut method = request.method.clone();
    let mut body = request.body.clone();
    let mut forward_sensitive = true;
    for redirect in 0..=request.redirects {
        let (host, address) = pinned_target(&url, allow_private).await?;
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .resolve(&host, address)
            .build()
            .map_err(|_| "HTTP client could not be created".to_owned())?;
        let mut builder = client.request(method.clone(), url.clone());
        for (name, value) in &request.headers {
            if forward_sensitive || !sensitive_header(name.as_str()) {
                builder = builder.header(name, value);
            }
        }
        if let Some(body) = &body {
            builder = builder.body(body.clone());
        }
        // URL/DNS/client validation above proves no request was sent. From
        // send onward, cancellation or a lost response may hide a mutation.
        // Keep this fact across redirects, including POST -> GET transitions.
        let previous_mutation = possible_mutation.load(Ordering::Relaxed);
        if !http_method_is_replayable(&method) {
            possible_mutation.store(true, Ordering::Relaxed);
        }
        let response = builder.send().await.map_err(|error| {
            // These errors prove the current request never reached dispatch.
            // A previous mutating redirect still requires reconciliation.
            if error.is_builder() || error.is_connect() {
                possible_mutation.store(previous_mutation, Ordering::Relaxed);
            }
            "HTTP transport failed".to_owned()
        })?;
        let status = response.status();
        if matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308) {
            if redirect == request.redirects {
                return Err("HTTP redirect limit reached".into());
            }
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .ok_or_else(|| "HTTP redirect has no valid location".to_owned())?;
            let next = url
                .join(location)
                .map_err(|_| "HTTP redirect location is invalid".to_owned())?;
            validate_http_url_with_policy(next.as_str(), allow_private)?;
            if !same_origin(&url, &next) && (!request.secrets.is_empty() || request.capture_cookies) {
                return Err("HTTP cross-origin redirect blocked for credentials or cookie capture".into());
            }
            forward_sensitive &= same_origin(&url, &next);
            if status == reqwest::StatusCode::SEE_OTHER
                || ((status == reqwest::StatusCode::MOVED_PERMANENTLY
                    || status == reqwest::StatusCode::FOUND)
                    && method == reqwest::Method::POST)
            {
                method = reqwest::Method::GET;
                body = None;
            }
            url = next;
            continue;
        }
        let mut headers = BTreeMap::<String, Vec<String>>::new();
        for (name, value) in response.headers() {
            let value = value.to_str().unwrap_or("[non-text header]").to_owned();
            headers
                .entry(name.as_str().to_ascii_lowercase())
                .or_default()
                .push(value);
        }
        let cookies = headers
            .get("set-cookie")
            .into_iter()
            .flatten()
            .filter_map(|header| parse_set_cookie(header))
            .collect();
        let mut bytes = Vec::new();
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|_| "HTTP response body failed".to_owned())?;
            if bytes.len().saturating_add(chunk.len()) > request.response_limit {
                return Err("HTTP response exceeds configured size limit".into());
            }
            bytes.extend_from_slice(&chunk);
        }
        return Ok(RawHttpResponse {
            status: status.as_u16(),
            headers,
            cookies,
            text: String::from_utf8_lossy(&bytes).into_owned(),
            secrets: request.secrets.clone(),
        });
    }
    Err("HTTP redirect limit reached".into())
}

pub(crate) fn same_origin(left: &reqwest::Url, right: &reqwest::Url) -> bool {
    left.scheme() == right.scheme()
        && left.host_str() == right.host_str()
        && left.port_or_known_default() == right.port_or_known_default()
}

pub(crate) fn parse_set_cookie(header: &str) -> Option<(String, String)> {
    let pair = header.split(';').next()?;
    let (name, value) = pair.split_once('=')?;
    (!name.trim().is_empty()).then(|| (name.trim().to_owned(), value.trim().to_owned()))
}

pub(crate) fn sensitive_header(name: &str) -> bool {
    let name = name.to_ascii_lowercase().replace('_', "-");
    matches!(
        name.as_str(),
        "authorization" | "proxy-authorization" | "cookie" | "set-cookie" | "x-api-key" | "api-key"
    ) || name.contains("token")
        || name.contains("secret")
        || name.contains("password")
        || name.contains("api-key")
}

pub(crate) fn response_redactor(secrets: &[String]) -> impl Fn(String) -> String + use<> {
    let patterns: Vec<String> = secrets.iter().filter(|secret| !secret.is_empty()).flat_map(|secret| {
        let encoded = serde_json::to_string(secret).unwrap_or_default();
        [secret.clone(), encoded.get(1..encoded.len().saturating_sub(1)).unwrap_or("").to_owned()]
    }).filter(|pattern| !pattern.is_empty()).collect();
    let mut patterns = patterns;
    patterns.sort_by_key(|item| std::cmp::Reverse(item.len()));
    let pattern = patterns.iter().map(|pattern| regex::escape(pattern)).collect::<Vec<_>>();
    let pattern = (!pattern.is_empty()).then(|| regex::RegexBuilder::new(&pattern.join("|")).size_limit(16 * 1024 * 1024).build());
    move |text| match &pattern {
        None => text,
        Some(Ok(pattern)) => redact_text(text, pattern),
        Some(Err(_)) => "[REDACTED]".into(),
    }
}

pub(crate) fn redact_text(text: String, pattern: &regex::Regex) -> String {
    let mut redacted = String::new();
    let mut end = 0;
    for found in pattern.find_iter(&text) {
        redacted.push_str(&text[end..found.start()]);
        redacted.push_str("[REDACTED]");
        if redacted.len() > HTTP_RESPONSE_LIMIT { return "[REDACTED]".into(); }
        end = found.end();
    }
    redacted.push_str(&text[end..]);
    if redacted.len() > HTTP_RESPONSE_LIMIT { "[REDACTED]".into() } else { redacted }
}

pub(crate) fn redact_json(value: Value, redact: &impl Fn(String) -> String) -> Value {
    match value {
        Value::String(text) => Value::String(redact(text)),
        Value::Array(items) => Value::Array(items.into_iter().map(|item| redact_json(item, redact)).collect()),
        Value::Object(items) => Value::Object(items.into_iter().map(|(key, value)| (redact(key), redact_json(value, redact))).collect()),
        Value::Number(_) | Value::Bool(_) => {
            let text = value.to_string();
            if redact(text.clone()) != text { json!("[REDACTED]") } else { value }
        }
        other => other,
    }
}
