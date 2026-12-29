use super::link::*;
use serde_json::json;
#[cfg(target_os = "linux")]
use std::fs;

const CHANNEL: &str = "chan_01PPPPPPPPPPPPPPPPPPPPPP";
const THREAD: &str = "cmsg_01PPPPPPPPPPPPPPPPPPPPPPA";

#[cfg(target_os = "linux")]
#[tokio::test]
async fn project_link_writes_every_page_and_resolved_thread_after_backoff() {
    let dir = tempfile::tempdir().unwrap();
    let link =
        format!("https://claude.ai/code/project/{CHANNEL}?thread={THREAD}&overviewTab=threads");
    let target = parse(&link).unwrap();
    let mut calls = 1;
    let mut read = |account: usize, path: String| {
        if account == 0 {
            return std::future::ready(Err(Failure::Expired));
        }
        calls += 1;
        let result = match calls {
            2 => {
                assert_eq!(account, 1);
                assert!(path.ends_with(CHANNEL));
                Ok(json!({"channel":{"id":CHANNEL,"name":"Example"}}))
            }
            3 => Ok(
                json!({"data":[{"body":"latest sk-ant-secret","created_at":"2"}],"next_cursor":"old"}),
            ),
            4 => {
                assert!(path.ends_with("cursor=old"));
                Err(Failure::Wait(0))
            }
            5 => {
                assert!(path.ends_with("cursor=old"));
                Ok(json!({"data":[{"body":"first","created_at":"1"}]}))
            }
            6 => Ok(json!({"sections":[{"status":"resolved","data":[],"next_cursor":"r"}]})),
            7 => {
                assert!(path.contains("status=resolved"));
                Ok(
                    json!({"sections":[{"status":"resolved","data":[{"id":THREAD,"body":"Question"}]}]}),
                )
            }
            8 => {
                assert!(path.contains(THREAD));
                Ok(json!({"data":[{"body":"Answer","created_at":"3"}]}))
            }
            _ => panic!("{path}"),
        };
        std::future::ready(result)
    };
    let receipt = export(dir.path(), &target, &["old", "active"], &mut read)
        .await
        .unwrap();
    assert_eq!(receipt["chats"], 2, "{receipt}");
    let folder = std::path::Path::new(receipt["directory"].as_str().unwrap());
    let load = |name: &str| fs::read_to_string(folder.join(name)).unwrap();
    let chat = load("coordinator.md");
    assert!(chat.find("first").unwrap() < chat.find("latest").unwrap());
    assert!(!chat.contains("sk-ant-secret"));
    assert!(load("coordinator.json").contains("sk-ant-secret"));
    assert!(load(&format!("{THREAD}.md")).contains("Answer"));
    assert!(load("index.md").contains("sensitive"));
}

#[test]
fn link_contract_and_targets() {
    use crate::mcp::catalog;
    let link = "https://claude.ai/code/cse_01Ab";
    let input = json!({"session_ref":link});
    let tool = catalog::discovery()
        .into_iter()
        .find(|t| t.name == "session_export")
        .unwrap();
    assert!(
        jsonschema::validator_for(&tool.input_schema)
            .unwrap()
            .is_valid(&input)
    );
    assert!(catalog::dispatch("session_export", input).is_ok());
    assert_eq!(parse(link).unwrap(), "session_01Ab");
    assert_eq!(
        parse(&format!("https://claude.ai/code/thread/{THREAD}")).unwrap(),
        THREAD
    );
    assert_eq!(
        parse(&format!("https://claude.ai/duet/{CHANNEL}")).unwrap(),
        CHANNEL
    );
    assert!(parse("https://claude.ai.example/code/session_1").is_none());
}
#[cfg(target_os = "linux")]
#[tokio::test]
async fn account_errors_are_actionable_and_empty_is_not_success() {
    let dir = tempfile::tempdir().unwrap();
    let result = export(
        dir.path(),
        "session_A",
        &["old", "free", "empty"],
        &mut |i, path| {
            std::future::ready(match i {
                0 => Err(Failure::Expired),
                1 => Err(Failure::Refused),
                _ if path == "session_A" => Ok(json!({"id":"session_A"})),
                _ => Ok(json!({"data":[]})),
            })
        },
    )
    .await
    .unwrap();
    assert_eq!(result["code"], "claude_export_unreadable");
    assert_eq!(result["tried"].as_array().unwrap().len(), 3);
    assert!(result.to_string().contains("sign-in expired"));
    assert!(result.to_string().contains("no plan"));
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn session_events_reach_the_oldest_numeric_cursor_and_preserve_full_text() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let long = "Ж".repeat(90000);
    let mut read = |_, url: String| {
        std::future::ready(Ok(match url.as_str() {
            "session_A" => json!({"id":"session_A","title":"Long"}),
            "../code/sessions/cse_A/events?limit=100&sort_order=desc" => {
                json!({"next_cursor":1,"data":[{"created_at":"today","payload":{"type":"assistant","message":{"content":"newest"}}}]})
            }
            "../code/sessions/cse_A/events?limit=100&sort_order=desc&cursor=1" => {
                json!({"data":[{"created_at":"yesterday","payload":{"type":"user","message":{"content":long}}}]})
            }
            _ => panic!("{url}"),
        }))
    };
    let receipt = export(tmp.path(), "session_A", &["me"], &mut read)
        .await
        .unwrap();
    let dir = std::path::Path::new(receipt["directory"].as_str().unwrap());
    assert_eq!(
        fs::metadata(dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
    let text = fs::read_to_string(dir.join("session_A.md")).unwrap();
    assert!(text.contains("yesterday · user"));
    assert!(text.find(&long).unwrap() < text.find("newest").unwrap());
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn duet_discovers_threads_on_old_pages_and_reports_unread_replies() {
    let tmp = tempfile::tempdir().unwrap();
    let mut read = |_, url: String| {
        std::future::ready(match url.as_str() {
            s if s.ends_with(CHANNEL) => {
                Ok(json!({"channel":{"id":CHANNEL,"template":"aibo_room","name":"Room"}}))
            }
            s if s.contains("/threads/") => Err(Failure::Refused),
            s if s.ends_with("cursor=a%26b") => {
                Ok(json!({"data":[{"id":THREAD,"has_thread":true,"body":"root"}]}))
            }
            s if s.contains("timeline") => {
                Ok(json!({"data":[{"body":"today"}],"next_cursor":"a&b"}))
            }
            _ => panic!("{url}"),
        })
    };
    let receipt = export(tmp.path(), CHANNEL, &["me"], &mut read)
        .await
        .unwrap();
    assert_eq!(receipt["code"], "claude_export_incomplete");
    let dir = std::path::Path::new(receipt["directory"].as_str().unwrap());
    let index = fs::read_to_string(dir.join("index.md")).unwrap();
    assert!(index.contains(THREAD) && index.contains("access refused"));
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn link_project_includes_unlisted_timeline_branches_once() {
    let tmp = tempfile::tempdir().unwrap();
    let mut read = |_, url: String| {
        std::future::ready(Ok(match url.as_str() {
            s if s.ends_with(CHANNEL) => json!({"channel":{"id":CHANNEL,"name":"project"}}),
            s if s.contains("timeline") => {
                json!({"data":[{"id":THREAD,"has_thread":true,"body":"root"}]})
            }
            s if s.ends_with("/threads?limit=100") => json!({"sections":[]}),
            s if s.contains(THREAD) => {
                json!({"data":[{"id":THREAD,"body":"root"},{"body":"unlisted reply"}]})
            }
            _ => panic!("{url}"),
        }))
    };
    let receipt = export(tmp.path(), CHANNEL, &["me"], &mut read)
        .await
        .unwrap();
    assert_eq!(receipt["chats"], 2);
    assert_eq!(receipt["messages"], 3);
}

#[cfg(target_os = "linux")]
#[tokio::test(start_paused = true)]
async fn link_retries_transient_errors_and_reopens_once_after_expiry() {
    let tmp = tempfile::tempdir().unwrap();
    let mut n = 0;
    let mut read = |_, url: String| {
        n += 1;
        std::future::ready(match n {
            1 => Ok(json!({"id":"session_A"})),
            2 => Err(Failure::Expired),
            3 | 4 => Err(Failure::Unavailable),
            5 => {
                assert!(url.contains("events"));
                Ok(json!({"data":[{"payload":{"type":"user","message":{"content":"yes"}}}]}))
            }
            _ => panic!(),
        })
    };
    let receipt = export(tmp.path(), "session_A", &["me"], &mut read)
        .await
        .unwrap();
    assert_eq!(receipt["messages"], 1);
    assert_eq!(n, 5)
}

#[cfg(target_os = "linux")]
#[tokio::test(start_paused = true)]
async fn link_transient_exhaustion_preserves_saved_pages() {
    let tmp = tempfile::tempdir().unwrap();
    for failure in [Failure::Expired, Failure::Unavailable] {
        let mut read = |_, url: String| {
            std::future::ready(if url == "session_A" {
                Ok(json!({"id":"session_A"}))
            } else {
                Err(failure)
            })
        };
        let receipt = export(tmp.path(), "session_A", &["me"], &mut read)
            .await
            .unwrap();
        assert_eq!(receipt["resumable"], true);
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn link_existing_owner_directory_is_private() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o755)).unwrap();
    let mut read = |_, url: String| {
        std::future::ready(Ok(if url == "session_A" {
            json!({"id":"session_A"})
        } else {
            json!({"data":[{"payload":{"type":"user","message":{"content":"yes"}}}]})
        }))
    };
    let result = export(tmp.path(), "session_A", &["me"], &mut read)
        .await
        .unwrap();
    assert_eq!(result["messages"], 1);
    assert_eq!(
        fs::metadata(tmp.path()).unwrap().permissions().mode() & 0o777,
        0o700
    );
}
