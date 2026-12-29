//! Keep the read running across short AHAP calls. A repeated link polls the
//! same job. After a runner restart replay private pages up to the last cursor.
use super::{super::web, *};
use sha2::{Digest, Sha256};
use std::{
    fs, io,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::Duration,
};

fn key(value: &str) -> String {
    Sha256::digest(value)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

async fn cached<F: Future<Output = Page>>(
    cache: &Path,
    account: &str,
    path: String,
    read: impl FnOnce(String) -> F,
) -> Page {
    let file = cache.join(key(&format!("{account}\n{path}")));
    if let Ok(bytes) = fs::read(&file) {
        return serde_json::from_slice(&bytes).map_err(|_| Failure::Invalid);
    }
    let page = read(path).await?;
    let tmp = file.with_extension("tmp");
    let _ = fs::remove_file(&tmp);
    files::save(
        &tmp,
        &serde_json::to_vec(&page).map_err(|_| Failure::Invalid)?,
    )
    .and_then(|_| fs::rename(tmp, &file))
    .map_err(|_| Failure::Unavailable)?;
    Ok(page)
}

async fn collect(
    api: &str,
    dirs: &[PathBuf],
    root: &Path,
    id: &str,
    cache: &Path,
) -> io::Result<Value> {
    let accounts: Vec<_> = dirs
        .iter()
        .map(|d| d.to_str().unwrap_or("unknown"))
        .collect();
    let clients: Vec<_> = dirs.iter().map(|_| tokio::sync::Mutex::new(None)).collect();
    export(root, id, &accounts, &mut |i, path| {
        let client = &clients[i];
        let dir = &dirs[i];
        cached(
            cache,
            dir.to_str().unwrap_or("unknown"),
            path,
            move |url| async move {
                let mut slot = client.lock().await;
                if slot.is_none() {
                    *slot = Some(web::web(api, dir).await.map_err(|_| Failure::Expired)?);
                }
                let web = slot.as_ref().unwrap();
                let result = tokio::time::timeout(
                    Duration::from_secs(30),
                    web.fetch_checked(&url, &[], false),
                )
                .await
                .unwrap_or(Err(Failure::Unavailable));
                // The next attempt goes through the runner's normal CLI renewal again.
                if matches!(result, Err(Failure::Expired)) {
                    *slot = None;
                }
                result
            },
        )
    })
    .await
}

fn pending() -> Value {
    json!({"code":"claude_export_running","message":"Repeat session_export with this link for the result. The read continues in the background."})
}

async fn start(api: &'static str, dirs: Vec<PathBuf>, id: &str, root: &Path) -> io::Result<Value> {
    if !web_id(id) && channels::address(id).is_none() {
        return Ok(json!({"code":"invalid_claude_link"}));
    }
    if root.ancestors().any(|d| d.join(".git").exists()) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    files::private(root)?;
    let job = root.join(format!(".resume-{id}"));
    files::private(&job)?;
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(job.join("lock"))?;
    match lock.try_lock() {
        Err(std::fs::TryLockError::WouldBlock) => return Ok(pending()),
        Err(std::fs::TryLockError::Error(e)) => return Err(e),
        Ok(()) => {}
    }
    let receipt = job.join("receipt.json");
    if receipt.exists() {
        let result = serde_json::from_slice(&fs::read(&receipt)?)?;
        fs::remove_file(receipt)?;
        return Ok(result);
    }
    let cache = job.join("sensitive-pages");
    files::private(&cache)?;
    let (id, root) = (id.to_owned(), root.to_owned());
    let task = tokio::spawn(async move {
        let result = collect(api, &dirs, &root, &id, &cache).await?;
        let tmp = job.join("receipt.tmp");
        let _ = fs::remove_file(&tmp);
        files::save(&tmp, &serde_json::to_vec(&result)?)?;
        if result["resumable"] != true {
            fs::remove_dir_all(cache)?;
        }
        fs::rename(tmp, &receipt)?;
        Ok::<_, io::Error>((result, receipt, lock))
    });
    match tokio::time::timeout(Duration::from_secs(3), task).await {
        Err(_) => Ok(pending()),
        Ok(joined) => {
            let (result, receipt, _lock) = joined??;
            fs::remove_file(receipt)?;
            Ok(result)
        }
    }
}

fn owner_observed(home: Option<u32>, process: Option<u32>) -> bool {
    matches!((home, process), (Some(home), Some(process)) if home == process)
}

pub(in crate::adapters::claude) async fn run(
    api: &'static str,
    dirs: Vec<PathBuf>,
    id: &str,
) -> Value {
    let home = Path::new("/home/roomhacker");
    if !owner_observed(
        fs::metadata(home).ok().map(|m| m.uid()),
        fs::metadata("/proc/self").ok().map(|m| m.uid()),
    ) {
        return json!({"code":"claude_export_requires_roomhacker"});
    }
    start(api, dirs, id, &home.join("claude-export"))
        .await
        .unwrap_or_else(|_| json!({"code":"claude_export_storage_error"}))
}

#[tokio::test(start_paused = true)]
async fn link_resume_replays_only_completed_pages_for_this_account() {
    let tmp = tempfile::tempdir().unwrap();
    let calls = std::cell::Cell::new(0);
    let mut read = |_: usize, path: String| {
        cached(tmp.path(), "account", path, |url| {
            let n = calls.get();
            calls.set(n + 1);
            std::future::ready(match n {
                0 => Ok(json!({"data":[1],"next_cursor":"older"})),
                1 => Err(Failure::Wait(45)),
                2 => {
                    assert_eq!(url, "older");
                    Ok(json!({"data":[2]}))
                }
                _ => panic!(),
            })
        })
    };
    get(&mut read, 0, "first".into()).await.unwrap();
    let first = get(&mut read, 0, "first".into()).await.unwrap();
    let before = tokio::time::Instant::now();
    let next = get(&mut read, 0, cursor(&first).unwrap().unwrap())
        .await
        .unwrap();
    assert!(before.elapsed() >= Duration::from_secs(45));
    assert_eq!(next["data"][0], 2);
    assert!(
        cached(tmp.path(), "other", "first".into(), |_| std::future::ready(
            Err(Failure::Expired)
        ))
        .await
        .is_err()
    );
}

#[test]
fn missing_owner_observations_are_not_authority() {
    assert!(owner_observed(Some(1001), Some(1001)));
    assert!(!owner_observed(Some(1001), Some(1002)));
    assert!(!owner_observed(None, None));
    assert!(!owner_observed(Some(1001), None));
    assert!(!owner_observed(None, Some(1001)));
}
