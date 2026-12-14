use super::super::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_policy_checks_scheme_credentials_and_private_addresses() {
        for (url, allow_private, allowed) in [
            ("https://example.com/path", false, true),
            ("ftp://example.com/path", false, false),
            ("https://user@example.com/", false, false),
            ("http://127.0.0.1/", false, false),
            ("http://127.0.0.1/", true, true),
        ] {
            assert_eq!(validate_http_url_with_policy(url, allow_private).is_ok(), allowed, "{url}");
        }
    }

    #[test]
    fn address_policy_covers_ipv4_ipv6_and_mapped_addresses() {
        for (ip, allowed) in [
            ("10.0.0.1", false), ("9.255.255.255", true),
            ("172.16.0.1", false), ("172.32.0.1", true),
            ("192.168.0.1", false), ("192.169.0.1", true),
            ("127.0.0.1", false), ("126.255.255.255", true),
            ("169.254.0.1", false), ("169.255.0.1", true),
            ("0.1.2.3", false), ("1.0.0.0", true),
            ("100.64.0.1", false), ("100.128.0.1", true),
            ("198.18.0.1", false), ("198.20.0.1", true),
            ("192.0.2.1", false), ("192.0.3.0", true),
            ("198.51.100.1", false), ("198.51.101.0", true),
            ("203.0.113.1", false), ("203.0.114.0", true),
            ("224.0.0.1", false), ("223.255.255.255", true),
            ("240.0.0.1", false), ("255.255.255.255", false),
            ("::", false), ("::1", false), ("::2", true), ("fc00::1", false), ("fe00::", true),
            ("fe80::1", false), ("fec0::", true), ("ff00::1", false), ("feff:ffff:ffff:ffff:ffff:ffff:ffff:ffff", true),
            ("2001:db8::1", false), ("2001:db9::", true),
            ("::ffff:10.0.0.1", false), ("::ffff:1.1.1.1", true),
        ] {
            assert_eq!(public_ip(ip.parse().unwrap()), allowed, "{ip}");
        }
        for ipv4 in ["10.0.0.1", "127.0.0.1", "192.0.2.1", "1.1.1.1"] {
            let ipv4: Ipv4Addr = ipv4.parse().unwrap();
            assert_eq!(public_ip(IpAddr::V6(ipv4.to_ipv6_mapped())), public_ip(IpAddr::V4(ipv4)));
        }
    }

    #[test]
    fn address_selection_checks_the_complete_dns_answer() {
        let public: SocketAddr = "1.1.1.1:443".parse().unwrap();
        let private: SocketAddr = "127.0.0.1:443".parse().unwrap();
        for (addresses, allow_private, expected) in [
            (vec![], false, None), (vec![], true, None),
            (vec![public], false, Some(public)),
            (vec![public, private], false, None),
            (vec![public, private], true, Some(public)),
            (vec![private, public], true, Some(private)),
        ] {
            assert_eq!(select_target(&addresses, allow_private).ok(), expected);
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(in crate::workflows) struct WorkflowHttpRequest {
    #[serde(default = "default_http_method")]
    pub(in crate::workflows) method: String,
    pub(in crate::workflows) url: String,
    #[serde(default)]
    pub(in crate::workflows) query: BTreeMap<String, Value>,
    #[serde(default)]
    pub(in crate::workflows) headers: BTreeMap<String, Value>,
    #[serde(default)]
    pub(in crate::workflows) cookies: BTreeMap<String, Value>,
    #[serde(default)]
    pub(in crate::workflows) capture_cookies: bool,
    pub(in crate::workflows) body: Option<Value>,
    pub(in crate::workflows) timeout_ms: Option<u64>,
    pub(in crate::workflows) retries: Option<u64>,
    pub(in crate::workflows) redirects: Option<u64>,
    pub(in crate::workflows) max_response_bytes: Option<usize>,
}
fn default_http_method() -> String {
    "GET".into()
}

pub(in crate::workflows) struct MaterializedHttpRequest {
    pub(in crate::workflows) method: reqwest::Method,
    pub(in crate::workflows) url: reqwest::Url,
    pub(in crate::workflows) headers: reqwest::header::HeaderMap,
    pub(in crate::workflows) body: Option<Vec<u8>>,
    pub(in crate::workflows) timeout: Duration,
    pub(in crate::workflows) retries: u64,
    pub(in crate::workflows) redirects: u64,
    pub(in crate::workflows) response_limit: usize,
    pub(in crate::workflows) secrets: Vec<String>,
    pub(in crate::workflows) capture_cookies: bool,
}

pub fn validate_http_url(raw: &str) -> Result<reqwest::Url, String> {
    validate_http_url_with_policy(raw, false)
}

pub(in crate::workflows) fn validate_http_url_with_policy(raw: &str, allow_private: bool) -> Result<reqwest::Url, String> {
    let url = reqwest::Url::parse(raw).map_err(|_| "HTTP URL is invalid".to_owned())?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err("HTTP URL must be an http(s) URL without credentials".into());
    }
    if !allow_private
        && let Some(ip) = url.host_str().and_then(|host| host.parse::<IpAddr>().ok())
        && !public_ip(ip)
    {
        return Err("HTTP target is blocked by SSRF policy".into());
    }
    Ok(url)
}

pub(in crate::workflows) fn public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => public_ipv4(ip),
        IpAddr::V6(ip) => public_ipv6(ip),
    }
}

pub(in crate::workflows) fn public_ipv4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_documentation()
        || ip.is_unspecified()
        || ip.is_multicast()
        || octets[0] == 0
        || (octets[0] == 100 && (64..=127).contains(&octets[1]))
        || (octets[0] == 198 && (18..=19).contains(&octets[1]))
        || octets[0] >= 240)
}

pub(in crate::workflows) fn public_ipv6(ip: Ipv6Addr) -> bool {
    let segments = ip.segments();
    !(ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        || (segments[0] & 0xfe00) == 0xfc00
        || (segments[0] & 0xffc0) == 0xfe80
        || (segments[0] == 0x2001 && segments[1] == 0x0db8))
        && ip.to_ipv4_mapped().is_none_or(public_ipv4)
}

fn select_target(addresses: &[SocketAddr], allow_private: bool) -> Result<SocketAddr, String> {
    if addresses.is_empty() || (!allow_private && addresses.iter().any(|address| !public_ip(address.ip()))) {
        return Err("HTTP target is blocked by SSRF policy".into());
    }
    Ok(addresses[0])
}

pub(in crate::workflows) async fn pinned_target(
    url: &reqwest::Url,
    allow_private: bool,
) -> Result<(String, SocketAddr), String> {
    let host = url
        .host_str()
        .ok_or_else(|| "HTTP target has no host".to_owned())?;
    let port = url
        .port_or_known_default()
        .ok_or_else(|| "HTTP target has no port".to_owned())?;
    let addresses: Vec<_> = tokio::net::lookup_host((host, port))
        .await
        .map_err(|_| "HTTP target DNS lookup failed".to_owned())?
        .collect();
    Ok((host.to_owned(), select_target(&addresses, allow_private)?))
}

pub(in crate::workflows) fn resolve_http_value(
    value: &Value,
    resolve_secret: &mut impl FnMut(&str) -> Result<String, String>,
    secrets: &mut Vec<String>,
) -> Result<String, String> {
    if let Some(value) = value.as_str() {
        return Ok(value.to_owned());
    }
    if let Some(secret_ref) = value
        .as_object()
        .filter(|object| object.len() == 1)
        .and_then(|object| object.get("secretRef"))
        .and_then(Value::as_str)
    {
        let secret = resolve_secret(secret_ref)?;
        if secret.is_empty() {
            return Err("HTTP secret reference resolved to an empty value".into());
        }
        secrets.push(secret.clone());
        return Ok(secret);
    }
    match value {
        Value::Bool(value) => Ok(value.to_string()),
        Value::Number(value) => Ok(value.to_string()),
        _ => Err("HTTP value must be a scalar or secret reference".into()),
    }
}

pub(in crate::workflows) fn resolve_body_secrets(
    value: Value,
    resolve_secret: &mut impl FnMut(&str) -> Result<String, String>,
    secrets: &mut Vec<String>,
) -> Result<Value, String> {
    match value {
        Value::Array(values) => values
            .into_iter()
            .map(|value| resolve_body_secrets(value, resolve_secret, secrets))
            .collect::<Result<Vec<_>, _>>()
            .map(Value::Array),
        Value::Object(object) if object.len() == 1 && object.contains_key("secretRef") => {
            resolve_http_value(&Value::Object(object), resolve_secret, secrets).map(Value::String)
        }
        Value::Object(object) => object
            .into_iter()
            .map(|(key, value)| {
                resolve_body_secrets(value, resolve_secret, secrets).map(|value| (key, value))
            })
            .collect::<Result<serde_json::Map<_, _>, _>>()
            .map(Value::Object),
        value => Ok(value),
    }
}

pub(in crate::workflows) fn materialize_http_request(
    request: WorkflowHttpRequest,
    mut resolve_secret: impl FnMut(&str) -> Result<String, String>,
    allow_private: bool,
) -> Result<MaterializedHttpRequest, String> {
    let method = request
        .method
        .parse::<reqwest::Method>()
        .map_err(|_| "HTTP method is invalid".to_owned())?;
    if !matches!(
        method,
        reqwest::Method::GET
            | reqwest::Method::POST
            | reqwest::Method::PUT
            | reqwest::Method::PATCH
            | reqwest::Method::DELETE
            | reqwest::Method::HEAD
            | reqwest::Method::OPTIONS
    ) {
        return Err("HTTP method is not supported".into());
    }
    let mut url = validate_http_url_with_policy(&request.url, allow_private)?;
    let mut secrets: Vec<String> = url.query_pairs()
        .filter(|(key, value)| sensitive_header(key) && !value.is_empty())
        .map(|(_, value)| value.into_owned()).collect();
    {
        let mut query = url.query_pairs_mut();
        for (key, value) in request.query {
            if let Some(values) = value.as_array() {
                for value in values {
                    let value = resolve_http_value(value, &mut resolve_secret, &mut secrets)?;
                    if sensitive_header(&key) && !value.is_empty() {
                        secrets.push(value.clone());
                    }
                    query.append_pair(&key, &value);
                }
            } else {
                let value = resolve_http_value(&value, &mut resolve_secret, &mut secrets)?;
                if sensitive_header(&key) && !value.is_empty() {
                    secrets.push(value.clone());
                }
                query.append_pair(&key, &value);
            }
        }
    }
    let mut headers = reqwest::header::HeaderMap::new();
    for (name, value) in request.headers {
        let name = reqwest::header::HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| "HTTP header name is invalid".to_owned())?;
        if name == reqwest::header::HOST {
            return Err("HTTP Host header overrides are not allowed".into());
        }
        let value = resolve_http_value(&value, &mut resolve_secret, &mut secrets)?;
        if sensitive_header(name.as_str()) && !value.is_empty() {
            secrets.push(value.clone());
            if matches!(name.as_str(), "authorization" | "proxy-authorization") {
                if let Some((_, credential)) = value.split_once(' ') {
                    secrets.push(credential.trim().to_owned());
                }
            } else if name == reqwest::header::COOKIE {
                secrets.extend(value.split(';').filter_map(|pair| {
                    pair.split_once('=').map(|(_, value)| value.trim().to_owned())
                }));
            }
        }
        let value = reqwest::header::HeaderValue::from_str(&value)
            .map_err(|_| "HTTP header value is invalid".to_owned())?;
        headers.append(name, value);
    }
    if !request.cookies.is_empty() {
        let mut cookies = Vec::new();
        for (name, value) in request.cookies {
            if name.is_empty()
                || name
                    .bytes()
                    .any(|byte| byte <= b' ' || matches!(byte, b';' | b',' | b'='))
            {
                return Err("HTTP cookie name is invalid".into());
            }
            let value = resolve_http_value(&value, &mut resolve_secret, &mut secrets)?;
            if value
                .bytes()
                .any(|byte| byte < b' ' || matches!(byte, b';' | b','))
            {
                return Err("HTTP cookie value is invalid".into());
            }
            if !value.is_empty() {
                secrets.push(value.clone());
            }
            cookies.push(format!("{name}={value}"));
        }
        headers.insert(
            reqwest::header::COOKIE,
            reqwest::header::HeaderValue::from_str(&cookies.join("; "))
                .map_err(|_| "HTTP cookies are invalid".to_owned())?,
        );
    }
    let body = request
        .body
        .map(|value| resolve_body_secrets(value, &mut resolve_secret, &mut secrets))
        .transpose()?
        .map(|value| match value {
            Value::String(value) => value.into_bytes(),
            value => {
                headers.entry(reqwest::header::CONTENT_TYPE).or_insert(
                    reqwest::header::HeaderValue::from_static("application/json"),
                );
                serde_json::to_vec(&value).expect("JSON body serializes")
            }
        });
    if !allow_private && url.scheme() != "https" && !secrets.is_empty() {
        return Err("HTTP requests containing credentials require HTTPS".into());
    }
    let request_bytes = url.as_str().len()
        + headers
            .iter()
            .map(|(name, value)| name.as_str().len() + value.as_bytes().len())
            .sum::<usize>()
        + body.as_ref().map_or(0, Vec::len);
    if request_bytes > HTTP_REQUEST_LIMIT {
        return Err("HTTP request exceeds 1 MiB".into());
    }
    let timeout_ms = request.timeout_ms.unwrap_or(30_000);
    if timeout_ms == 0 || timeout_ms > HTTP_TIMEOUT_LIMIT_MS {
        return Err("HTTP timeout must be between 1 and 120000 ms".into());
    }
    let retries = request.retries.unwrap_or(0);
    if retries > HTTP_RETRY_LIMIT {
        return Err("HTTP retries exceed the limit of 3".into());
    }
    let redirects = request.redirects.unwrap_or(5);
    if redirects > HTTP_REDIRECT_LIMIT {
        return Err("HTTP redirects exceed the limit of 10".into());
    }
    let response_limit = request.max_response_bytes.unwrap_or(HTTP_RESPONSE_LIMIT);
    if response_limit == 0 || response_limit > HTTP_RESPONSE_LIMIT {
        return Err("HTTP response limit must be between 1 byte and 4 MiB".into());
    }
    Ok(MaterializedHttpRequest {
        method,
        url,
        headers,
        body,
        timeout: Duration::from_millis(timeout_ms),
        retries,
        redirects,
        response_limit,
        secrets,
        capture_cookies: request.capture_cookies,
    })
}

