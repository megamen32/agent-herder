//! Fixed Notice Place protocol; only trusted process composition supplies an
//! origin and worker Bearer. There is no workflow-provided callback target.
use super::{Authority, Binding, Grant, GrantFuture, MAX_GRANT_MS};
use reqwest::{header, redirect, retry, Client, Url};
use std::time::Duration;

pub struct NoticePlaceAuthority {
    origin: Url,
    client: Client,
}

const MAX_REPLY: usize = 8192;

fn origin(base: &str) -> Option<Url> {
    let url = Url::parse(base).ok()?;
    (url.scheme() == "https"
        && url.has_host()
        && url.username().is_empty()
        && url.password().is_none()
        && url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none())
    .then_some(url)
}

impl NoticePlaceAuthority {
    pub fn new(base: &str, worker_bearer: &str) -> Option<Self> {
        let origin = origin(base)?;
        let mut authorization =
            header::HeaderValue::from_str(&format!("Bearer {worker_bearer}")).ok()?;
        authorization.set_sensitive(true);
        let mut headers = header::HeaderMap::new();
        headers.insert(header::AUTHORIZATION, authorization);
        let client = Client::builder()
            .no_proxy()
            .redirect(redirect::Policy::none())
            .retry(retry::never())
            .timeout(Duration::from_millis(MAX_GRANT_MS))
            .default_headers(headers)
            .build()
            .ok()?;
        Some(Self { origin, client })
    }

    async fn admit(&self, job: &str, binding: &Binding) -> Option<Grant> {
        let mut url = self.origin.clone();
        url.path_segments_mut()
            .ok()?
            .clear()
            .extend(["v1", "repair-jobs", job, "native-start"]);
        let mut response = self.client.post(url).json(binding).send().await.ok()?;
        if response.status() != reqwest::StatusCode::OK {
            return None;
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.ok()? {
            if body.len() + chunk.len() > MAX_REPLY {
                return None;
            }
            body.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&body).ok()
    }
}

impl Authority for NoticePlaceAuthority {
    fn check<'a>(&'a self, job: &'a str, binding: &'a Binding) -> GrantFuture<'a> {
        Box::pin(self.admit(job, binding))
    }
}

#[test]
fn origin_is_only_a_trusted_https_service_not_a_callback() {
    assert!(origin("https://fixture.invalid:8443").is_some());
    for base in [
        "http://fixture.invalid",
        "https://u@fixture.invalid",
        "https://fixture.invalid/a",
        "https://fixture.invalid/?q=x",
        "https://fixture.invalid/#x",
    ] {
        assert!(origin(base).is_none(), "{base}");
    }
}
