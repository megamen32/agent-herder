//! Verify access tokens against the configured issuer's published signing keys.
use jsonwebtoken::{
    Algorithm, DecodingKey, Validation, decode, decode_header,
    jwk::{AlgorithmParameters, EllipticCurve, JwkSet, KeyAlgorithm, KeyOperations, PublicKeyUse},
};
use reqwest::{Client, Url};
use serde::{Deserialize, de::DeserializeOwned};
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub issuer: String,
    pub audience: String,
    pub subject: String,
    pub email: Option<String>,
    pub required_scope: Option<String>,
    pub resource: String,
    #[serde(default = "default_ttl")]
    pub jwks_ttl_seconds: u64,
}
fn default_ttl() -> u64 {
    300
}

pub fn endpoint(raw: &str) -> Result<Url, ()> {
    let url = Url::parse(raw).map_err(|_| ())?;
    let loopback = url.host_str().is_some_and(|s| {
        s.trim_matches(['[', ']'])
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
    });
    if !(url.scheme() == "https" || url.scheme() == "http" && loopback)
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || url.query().is_some()
    {
        return Err(());
    }
    Ok(url)
}

struct Cache {
    keys: Option<(Instant, JwkSet)>,
    last_miss: Option<Instant>,
}
pub struct Verifier {
    pub config: Config,
    client: Client,
    cache: Mutex<Cache>,
}
#[derive(Deserialize)]
struct Discovery {
    issuer: String,
    jwks_uri: String,
}
#[derive(Deserialize)]
struct Claims {
    #[serde(rename = "nbf")]
    _not_before: Option<u64>,
    #[serde(rename = "iss")]
    _issuer: String,
    sub: String,
    email: Option<String>,
    email_verified: Option<bool>,
    scope: Option<String>,
}

impl Verifier {
    pub fn new(config: Config) -> Result<Self, ()> {
        endpoint(&config.issuer)?;
        endpoint(&config.resource)?;
        let empty = |s: &str| s.trim().is_empty();
        if empty(&config.audience)
            || empty(&config.subject)
            || config.email.as_deref().is_some_and(empty)
            || config.required_scope.as_deref().is_some_and(|s| {
                s.is_empty()
                    || s.bytes()
                        .any(|b| !(0x21..=0x7e).contains(&b) || matches!(b, b'"' | b'\\'))
            })
            || !(1..=86400).contains(&config.jwks_ttl_seconds)
        {
            return Err(());
        }
        let client = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(3))
            .no_proxy()
            .build()
            .map_err(|_| ())?;
        Ok(Self {
            config,
            client,
            cache: Mutex::new(Cache {
                keys: None,
                last_miss: None,
            }),
        })
    }
    async fn get<T: DeserializeOwned>(&self, url: Url) -> Result<T, ()> {
        let mut response = self.client.get(url).send().await.map_err(|_| ())?;
        if !response.status().is_success() {
            return Err(());
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| ())? {
            if body.len() + chunk.len() > 256 * 1024 {
                return Err(());
            }
            body.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&body).map_err(|_| ())
    }
    async fn refresh(&self) -> Result<JwkSet, ()> {
        let discovery: Discovery = self
            .get(endpoint(&format!(
                "{}/.well-known/openid-configuration",
                self.config.issuer.trim_end_matches('/')
            ))?)
            .await?;
        if discovery.issuer != self.config.issuer {
            return Err(());
        }
        let url = endpoint(&discovery.jwks_uri)?;
        if self.config.issuer.starts_with("https:") && url.scheme() != "https" {
            return Err(());
        }
        self.get(url).await
    }
    pub async fn verify(&self, token: &str) -> Result<bool, ()> {
        let header = decode_header(token).map_err(|_| ())?;
        let kid = header.kid.filter(|s| !s.is_empty()).ok_or(())?;
        if !matches!(header.alg, Algorithm::RS256 | Algorithm::ES256) {
            return Err(());
        }
        let mut cache = self.cache.lock().await;
        let fresh = cache.keys.as_ref().is_some_and(|(at, _)| {
            at.elapsed() < Duration::from_secs(self.config.jwks_ttl_seconds)
        });
        let missing = cache
            .keys
            .as_ref()
            .is_none_or(|(_, k)| k.find(&kid).is_none());
        if !fresh || missing {
            if cache
                .last_miss
                .is_some_and(|at| at.elapsed() < Duration::from_secs(2))
            {
                return Err(());
            }
            cache.last_miss = Some(Instant::now());
            let keys = self.refresh().await?;
            if !fresh && keys.find(&kid).is_some() {
                cache.last_miss = None;
            }
            cache.keys = Some((Instant::now(), keys));
        }
        let keys = &cache.keys.as_ref().ok_or(())?.1;
        let mut matches = keys
            .keys
            .iter()
            .filter(|k| k.common.key_id.as_deref() == Some(&kid));
        let key = matches.next().ok_or(())?;
        let expected = match (&key.algorithm, header.alg) {
            (AlgorithmParameters::RSA(_), Algorithm::RS256) => KeyAlgorithm::RS256,
            (AlgorithmParameters::EllipticCurve(p), Algorithm::ES256)
                if p.curve == EllipticCurve::P256 =>
            {
                KeyAlgorithm::ES256
            }
            _ => return Err(()),
        };
        if matches.next().is_some()
            || key.common.key_algorithm.is_some_and(|a| a != expected)
            || key
                .common
                .public_key_use
                .as_ref()
                .is_some_and(|u| *u != PublicKeyUse::Signature)
            || key
                .common
                .key_operations
                .as_ref()
                .is_some_and(|ops| !ops.contains(&KeyOperations::Verify))
        {
            return Err(());
        }
        let key = DecodingKey::from_jwk(key).map_err(|_| ())?;
        drop(cache);
        let mut rules = Validation::new(header.alg);
        rules.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
        rules.set_audience(&[&self.config.audience]);
        rules.set_issuer(&[&self.config.issuer]);
        rules.leeway = 5;
        rules.validate_nbf = true;
        let claims = decode::<Claims>(token, &key, &rules)
            .map_err(|_| ())?
            .claims;
        Ok(claims.sub == self.config.subject
            && self.config.email.as_ref().is_none_or(|email| {
                claims.email.as_ref() == Some(email) && claims.email_verified == Some(true)
            })
            && self.config.required_scope.as_ref().is_none_or(|s| {
                claims
                    .scope
                    .as_deref()
                    .unwrap_or_default()
                    .split_ascii_whitespace()
                    .any(|item| item == s)
            }))
    }
}
