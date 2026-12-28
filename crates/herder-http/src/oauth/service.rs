use super::*;

impl OAuthService {
    pub fn new(path: PathBuf, issuer: String, resource: String) -> Self {
        Self {
            path,
            legacy_registry: None,
            issuer,
            resource,
            state: Arc::new(Mutex::new(None)),
            operation: Arc::new(Mutex::new(())),
            owner_subject: Arc::new(Mutex::new("agent-herder-owner".into())),
        }
    }
    pub fn issuer(&self) -> &str {
        &self.issuer
    }
    pub fn resource(&self) -> &str {
        &self.resource
    }
    pub(crate) async fn owner_subject(&self) -> String {
        self.owner_subject.lock().await.clone()
    }
    pub async fn set_owner_subject(&self, subject: String) {
        *self.owner_subject.lock().await = subject;
    }
    /// Absent resource means this server's only resource; a trailing slash is
    /// the same resource (clients normalise the URL the user typed).
    pub(super) fn resource_matches(&self, value: Option<&str>) -> bool {
        value.is_none_or(|v| v.trim_end_matches('/') == self.resource.trim_end_matches('/'))
    }
    pub fn routes(self: Arc<Self>) -> Router {
        Router::new()
            .route("/.well-known/oauth-authorization-server", get(as_metadata))
            // RFC 8414 path-insertion form some clients probe for an issuer
            // derived from the resource URL.
            .route(
                "/.well-known/oauth-authorization-server/mcp",
                get(as_metadata),
            )
            .route("/oauth/register", post(register))
            .route("/oauth/authorize", get(authorize))
            .route("/oauth/consent", post(consent))
            .route("/oauth/token", post(token))
            .route("/oauth/revoke", post(revoke))
            .with_state(self)
    }
    pub(super) async fn load(&self) -> Result<Arc<Store>, String> {
        use tokio::io::AsyncReadExt;
        let mut guard = self.state.lock().await;
        let version = match tokio::fs::metadata(&self.path).await {
            Ok(meta) => StoreVersion::read(&meta).map_err(|_| "oauth_store_unavailable")?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                *guard = None;
                return Ok(Arc::new(Store::default()));
            }
            Err(_) => return Err("oauth_store_unavailable".into()),
        };
        if let Some(cached) = guard.as_ref().filter(|cached| cached.version == version) {
            return Ok(Arc::clone(&cached.state));
        }
        // A writer may have replaced the path after stat. Cache the version of
        // the opened file, which is the one the bytes actually came from.
        let mut file = tokio::fs::File::open(&self.path)
            .await
            .map_err(|_| "oauth_store_unavailable")?;
        let meta = file
            .metadata()
            .await
            .map_err(|_| "oauth_store_unavailable")?;
        let version = StoreVersion::read(&meta).map_err(|_| "oauth_store_unavailable")?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)
            .await
            .map_err(|_| "oauth_store_unavailable")?;
        let state = Arc::new(serde_json::from_slice(&bytes).map_err(|_| "oauth_store_invalid")?);
        *guard = Some(CachedStore {
            version,
            state: Arc::clone(&state),
        });
        Ok(state)
    }

    pub(super) async fn begin_write(&self) -> Result<(File, Store), String> {
        // Lock a stable sidecar: the data inode changes with every commit.
        let mut path = self.path.as_os_str().to_os_string();
        path.push(".lock");
        let path = PathBuf::from(path);
        let lock = tokio::task::spawn_blocking(move || {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let mut options = OpenOptions::new();
            options.read(true).write(true).create(true).truncate(false);
            #[cfg(unix)]
            options.mode(0o600);
            let lock = options.open(path)?;
            lock.lock()?;
            Ok::<_, io::Error>(lock)
        })
        .await
        .map_err(|_| "oauth_store_unavailable")?
        .map_err(|_| "oauth_store_unavailable")?;
        Ok((lock, (*self.load().await?).clone()))
    }

    pub(super) async fn save(&self, lock: File, state: Store) -> Result<(), String> {
        let path = self.path.clone();
        tokio::task::spawn_blocking(move || {
            // Hold the lock through atomic replacement even if the request is cancelled.
            let _lock = lock;
            let bytes = serde_json::to_vec_pretty(&state).map_err(io::Error::other)?;
            let tmp = path.with_extension(format!("tmp-{}", Uuid::new_v4()));
            let mut options = OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            options.mode(0o600);
            let mut file = options.open(&tmp)?;
            let result = file
                .write_all(&bytes)
                .and_then(|()| std::fs::rename(&tmp, path));
            if result.is_err() {
                let _ = std::fs::remove_file(tmp);
            }
            result
        })
        .await
        .map_err(|_| "oauth_store_unavailable")?
        .map_err(|_| "oauth_store_unavailable")?;
        Ok(())
    }
}
