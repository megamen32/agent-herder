use crate::auth_trace::RequestId;
use axum::{
    Form, Json, Router,
    extract::{
        Query, RawQuery, State,
        rejection::{BytesRejection, FormRejection, QueryRejection},
    },
    http::{HeaderMap, StatusCode, header},
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, post},
};

const REGISTER: (&str, &str) = ("register", "/oauth/register");
const AUTHORIZE: (&str, &str) = ("authorize", "/oauth/authorize");
const CONSENT: (&str, &str) = ("consent", "/oauth/consent");
const TOKEN: (&str, &str) = ("token", "/oauth/token");
const REVOKE: (&str, &str) = ("revoke", "/oauth/revoke");
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::{
    collections::HashMap,
    fs::{File, Metadata, OpenOptions},
    io::{self, Write},
    path::PathBuf,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::sync::Mutex;
use uuid::Uuid;

pub const OWNER_SCOPE: &str = "agent-herder:owner";
pub const OFFLINE_SCOPE: &str = "offline_access";
// Opaque and checked in the store on every call, so revoking a grant ends its tokens at once whatever
// their life. Connectors renew late: claude.ai left herder unreachable for 20 to 30 minutes after a token ended.
const ACCESS_TTL: u64 = 8 * 60 * 60;
const REFRESH_TTL: u64 = 30 * 24 * 60 * 60;
const CODE_TTL: u64 = 120;
const TRANSACTION_TTL: u64 = 600;
const LOCAL_ACCESS_TTL: u64 = 365 * 24 * 60 * 60;
pub(crate) const OWNER_SSO_CHECK: &str = "http://127.0.0.1:18991/check";
const OWNER_SSO_LOGIN: &str = "https://auth.bezrabotnyi.com/login";

#[derive(Clone)]
pub struct OAuthService {
    path: PathBuf,
    pub(crate) legacy_registry: Option<PathBuf>,
    issuer: String,
    resource: String,
    state: Arc<Mutex<Option<CachedStore>>>,
    operation: Arc<Mutex<()>>,
    owner_subject: Arc<Mutex<String>>,
}

#[cfg(test)]
mod tests;

mod flows;
mod handlers;
mod helpers;
mod service;
mod types;

pub(crate) use self::handlers::oauth_error;
pub(crate) use self::types::Denied;
use self::{handlers::*, helpers::*, types::*};
