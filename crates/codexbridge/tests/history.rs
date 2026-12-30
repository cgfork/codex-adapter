#![cfg(unix)]

use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    sync::{
        Mutex, MutexGuard,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime},
};

use codexbridge::{AppServer, Codex, SessionMessage, TimedMessage};

static NEXT_FIXTURE: AtomicU64 = AtomicU64::new(0);
static FIXTURE_LOCK: Mutex<()> = Mutex::new(());

struct Fixture {
    root: PathBuf,
    codex: Codex,
    _guard: MutexGuard<'static, ()>,
}

impl Fixture {
    fn new(responses: &[&str]) -> Self {
        let guard = FIXTURE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let root = std::env::temp_dir().join(format!(
            "codexbridge-history-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        let executable = root.join("fake-codex");
        let mut script = String::from(
            "#!/bin/sh\nIFS= read -r line || exit 1\nprintf '%s\\n' '{\"id\":1,\"result\":{}}'\nIFS= read -r line || exit 1\n",
        );
        for response in responses {
            script.push_str("IFS= read -r line || exit 1\nprintf '%s\\n' '");
            script.push_str(response);
            script.push_str("'\n");
        }
        script.push_str("while IFS= read -r line; do :; done\n");
        fs::write(&executable, script).unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        let codex = Codex::new(&root).with_executable(executable);
        Self {
            root,
            codex,
            _guard: guard,
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[tokio::test]
async fn reads_all_item_pages_in_order() {
    let fixture = Fixture::new(&[
        r#"{"id":2,"result":{"thread":{"id":"selected","historyMode":"paginated","cwd":"/missing/saved/workspace"}}}"#,
        r#"{"id":3,"result":{"data":[{"turnId":"t1","item":{"type":"userMessage","content":[{"type":"text","text":"prompt"}]}},{"turnId":"t1","item":{"type":"agentMessage","phase":"commentary","text":"progress"}}],"nextCursor":"page2"}}"#,
        r#"{"id":4,"result":{"data":[{"turnId":"t1","item":{"type":"agentMessage","phase":"final_answer","text":"reply"}}],"nextCursor":null}}"#,
    ]);
    let mut server = AppServer::start(&fixture.codex).await.unwrap();
    assert_eq!(
        server.read_session_with_cwd("selected").await.unwrap(),
        (
            vec![
                SessionMessage::User("prompt".into()),
                SessionMessage::Assistant("reply".into())
            ],
            Some(PathBuf::from("/missing/saved/workspace"))
        )
    );
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn uses_legacy_read_when_item_paging_is_unavailable() {
    let fixture = Fixture::new(&[
        r#"{"id":2,"result":{"thread":{"id":"selected","historyMode":"paginated"}}}"#,
        r#"{"id":3,"error":{"code":-32601,"message":"private detail"}}"#,
        r#"{"id":4,"result":{"thread":{"id":"selected","cwd":"/legacy/workspace","turns":[{"items":[{"type":"userMessage","content":[{"type":"text","text":"old prompt"}]},{"type":"agentMessage","text":"old answer"}]}]}}}"#,
    ]);
    let mut server = AppServer::start(&fixture.codex).await.unwrap();
    assert_eq!(
        server.read_session_with_cwd("selected").await.unwrap(),
        (
            vec![
                SessionMessage::User("old prompt".into()),
                SessionMessage::Assistant("old answer".into())
            ],
            Some(PathBuf::from("/legacy/workspace"))
        )
    );
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn lists_all_pages_with_safe_labels() {
    let fixture = Fixture::new(&[
        r#"{"id":2,"result":{"data":[{"id":"a","name":"Named\nthread","preview":"ignored"}],"nextCursor":"page2"}}"#,
        r#"{"id":3,"result":{"data":[{"id":"b","preview":"Preview"}],"nextCursor":null}}"#,
    ]);
    let mut server = AppServer::start(&fixture.codex).await.unwrap();
    let sessions = server.list_sessions(true).await.unwrap();
    assert_eq!(sessions.len(), 2);
    assert_eq!(sessions[0].id, "a");
    assert_eq!(sessions[0].label, "Named thread");
    assert_eq!(sessions[1].label, "Preview");
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn rejects_a_different_thread_before_reading_items() {
    let fixture = Fixture::new(&[r#"{"id":2,"result":{"thread":{"id":"other"}}}"#]);
    let mut server = AppServer::start(&fixture.codex).await.unwrap();
    let error = server.read_session("selected").await.unwrap_err();
    assert!(error.to_string().contains("different thread ID"));
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn rejects_sessions_without_shareable_messages() {
    let fixture = Fixture::new(&[
        r#"{"id":2,"result":{"thread":{"id":"selected","historyMode":"paginated"}}}"#,
        r#"{"id":3,"result":{"data":[{"turnId":"t1","item":{"type":"agentMessage","phase":"commentary","text":"progress"}}],"nextCursor":null}}"#,
    ]);
    let mut server = AppServer::start(&fixture.codex).await.unwrap();
    let error = server.read_session("selected").await.unwrap_err();
    assert!(error.to_string().contains("no shareable messages"));
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn retries_listing_with_older_source_kinds() {
    let fixture = Fixture::new(&[
        r#"{"id":2,"error":{"code":-32602,"message":"unsupported source kind"}}"#,
        r#"{"id":3,"result":{"data":[{"id":"old","preview":"Older session"}],"nextCursor":null}}"#,
    ]);
    let mut server = AppServer::start(&fixture.codex).await.unwrap();
    let sessions = server.list_sessions(false).await.unwrap();
    assert_eq!(sessions[0].id, "old");
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn legacy_rollouts_do_not_require_the_paging_rpc() {
    let fixture = Fixture::new(&[
        r#"{"id":2,"result":{"thread":{"id":"selected","historyMode":"legacy"}}}"#,
        r#"{"id":3,"result":{"thread":{"id":"selected","turns":[{"items":[{"type":"userMessage","content":[{"type":"text","text":"prompt"}]}]}]}}}"#,
    ]);
    let mut server = AppServer::start(&fixture.codex).await.unwrap();
    assert_eq!(
        server.read_session_with_cwd("selected").await.unwrap(),
        (vec![SessionMessage::User("prompt".into())], None)
    );
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn read_session_keeps_its_messages_only_api() {
    let fixture = Fixture::new(&[
        r#"{"id":2,"result":{"thread":{"id":"selected","historyMode":"paginated","cwd":"/saved/workspace"}}}"#,
        r#"{"id":3,"result":{"data":[{"item":{"type":"agentMessage","text":"answer"}}],"nextCursor":null}}"#,
    ]);
    let mut server = AppServer::start(&fixture.codex).await.unwrap();
    assert_eq!(
        server.read_session("selected").await.unwrap(),
        vec![SessionMessage::Assistant("answer".into())]
    );
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn rejects_repeated_cursors_instead_of_publishing_a_partial_session() {
    let fixture = Fixture::new(&[
        r#"{"id":2,"result":{"thread":{"id":"selected","historyMode":"paginated"}}}"#,
        r#"{"id":3,"result":{"data":[{"turnId":"t","item":{"type":"agentMessage","text":"partial"}}],"nextCursor":"a"}}"#,
        r#"{"id":4,"result":{"data":[],"nextCursor":"a"}}"#,
    ]);
    let mut server = AppServer::start(&fixture.codex).await.unwrap();
    let error = server.read_session("selected").await.unwrap_err();
    assert!(error.to_string().contains("cursor repeated"));
    server.shutdown().await.unwrap();
}

fn seconds_window(start: u64, end_exclusive: u64) -> std::ops::Range<SystemTime> {
    (SystemTime::UNIX_EPOCH + Duration::from_secs(start))
        ..(SystemTime::UNIX_EPOCH + Duration::from_secs(end_exclusive))
}

fn millis_window(start: u64, end_exclusive: u64) -> std::ops::Range<SystemTime> {
    (SystemTime::UNIX_EPOCH + Duration::from_millis(start))
        ..(SystemTime::UNIX_EPOCH + Duration::from_millis(end_exclusive))
}

#[tokio::test]
async fn legacy_timing_requires_completed_turn_and_valid_seconds() {
    let fixture = Fixture::new(&[
        r#"{"id":2,"result":{"thread":{"id":"selected","historyMode":"legacy","cwd":"/nonexistent/workspace"}}}"#,
        r#"{"id":3,"result":{"thread":{"id":"selected","turns":[{"id":"t1","status":"completed","startedAt":100,"completedAt":104,"items":[{"type":"userMessage","content":[{"type":"text","text":"prompt"}]},{"type":"agentMessage","text":"answer"}]},{"id":"t2","status":"failed","startedAt":200,"completedAt":205,"items":[{"type":"agentMessage","text":"failed answer"}]},{"id":"t3","status":"completed","startedAt":null,"completedAt":250,"items":[{"type":"agentMessage","text":"missing time"}]},{"id":"t4","status":"completed","startedAt":300,"completedAt":299,"items":[{"type":"agentMessage","text":"inverted"}]},{"id":"t5","status":"completed","startedAt":-1,"completedAt":400,"items":[{"type":"agentMessage","text":"negative"}]}]}}}"#,
    ]);
    let mut server = AppServer::start(&fixture.codex).await.unwrap();
    let (messages, cwd) = server.read_session_with_turns("selected").await.unwrap();
    assert_eq!(cwd, Some(PathBuf::from("/nonexistent/workspace")));
    assert_eq!(
        messages,
        vec![
            TimedMessage {
                message: SessionMessage::User("prompt".into()),
                turn_window: None
            },
            TimedMessage {
                message: SessionMessage::Assistant("answer".into()),
                turn_window: Some(seconds_window(100, 105))
            },
            TimedMessage {
                message: SessionMessage::Assistant("failed answer".into()),
                turn_window: None
            },
            TimedMessage {
                message: SessionMessage::Assistant("missing time".into()),
                turn_window: None
            },
            TimedMessage {
                message: SessionMessage::Assistant("inverted".into()),
                turn_window: None
            },
            TimedMessage {
                message: SessionMessage::Assistant("negative".into()),
                turn_window: None
            },
        ]
    );
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn paged_timing_groups_across_pages_and_requires_completed_turns() {
    let fixture = Fixture::new(&[
        r#"{"id":2,"result":{"thread":{"id":"selected","historyMode":"paginated","cwd":"/paged/project"}}}"#,
        r#"{"id":3,"result":{"data":[{"turnId":"t1","startedAtMs":1000,"item":{"type":"userMessage","content":[{"type":"text","text":"first"}]}},{"turnId":"t1","item":{"type":"agentMessage","phase":"partial_answer","text":"part","completedAtMs":1500}},{"turnId":"t2","startedAtMs":2000,"item":{"type":"userMessage","content":[{"type":"text","text":"second"}]}},{"turnId":"t2","completedAtMs":2400,"item":{"type":"agentMessage","text":"not completed"}}],"nextCursor":"items-next"}}"#,
        r#"{"id":4,"result":{"data":[{"turnId":"t1","completedAtMs":1800,"item":{"type":"agentMessage","phase":"final_answer","text":"final"}},{"turnId":"t3","completedAtMs":3000,"item":{"type":"agentMessage","text":"no user start"}},{"turnId":"t4","startedAtMs":4000,"item":{"type":"userMessage","content":[{"type":"text","text":"late"}]}},{"turnId":"t4","completedAtMs":3900,"item":{"type":"agentMessage","text":"inverted"}}],"nextCursor":null}}"#,
        r#"{"id":5,"result":{"data":[{"id":"t1","status":"completed"},{"id":"t2","status":"failed"}],"nextCursor":"turns-next"}}"#,
        r#"{"id":6,"result":{"data":[{"id":"t3","status":"completed"},{"id":"t4","status":"completed"}],"nextCursor":null}}"#,
    ]);
    let mut server = AppServer::start(&fixture.codex).await.unwrap();
    let (messages, cwd) = server.read_session_with_turns("selected").await.unwrap();
    assert_eq!(cwd, Some(PathBuf::from("/paged/project")));
    assert_eq!(
        messages,
        vec![
            TimedMessage {
                message: SessionMessage::User("first".into()),
                turn_window: None
            },
            TimedMessage {
                message: SessionMessage::Assistant("part".into()),
                turn_window: Some(millis_window(1000, 1501))
            },
            TimedMessage {
                message: SessionMessage::User("second".into()),
                turn_window: None
            },
            TimedMessage {
                message: SessionMessage::Assistant("not completed".into()),
                turn_window: None
            },
            TimedMessage {
                message: SessionMessage::Assistant("final".into()),
                turn_window: Some(millis_window(1000, 1801))
            },
            TimedMessage {
                message: SessionMessage::Assistant("no user start".into()),
                turn_window: None
            },
            TimedMessage {
                message: SessionMessage::User("late".into()),
                turn_window: None
            },
            TimedMessage {
                message: SessionMessage::Assistant("inverted".into()),
                turn_window: None
            },
        ]
    );
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn paged_timing_without_turn_status_never_opens_a_window() {
    let fixture = Fixture::new(&[
        r#"{"id":2,"result":{"thread":{"id":"selected","historyMode":"paginated"}}}"#,
        r#"{"id":3,"result":{"data":[{"turnId":"t","startedAtMs":1000,"item":{"type":"userMessage","content":[{"type":"text","text":"prompt"}]}},{"turnId":"t","completedAtMs":2000,"item":{"type":"agentMessage","text":"reply"}}],"nextCursor":null}}"#,
        r#"{"id":4,"error":{"code":-32601,"message":"private detail"}}"#,
    ]);
    let mut server = AppServer::start(&fixture.codex).await.unwrap();
    let (messages, cwd) = server.read_session_with_turns("selected").await.unwrap();
    assert_eq!(cwd, None);
    assert_eq!(
        messages,
        vec![
            TimedMessage {
                message: SessionMessage::User("prompt".into()),
                turn_window: None
            },
            TimedMessage {
                message: SessionMessage::Assistant("reply".into()),
                turn_window: None
            },
        ]
    );
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn missing_or_foreign_paged_turn_ids_keep_text_without_windows() {
    let fixture = Fixture::new(&[
        r#"{"id":2,"result":{"thread":{"id":"selected","historyMode":"paginated"}}}"#,
        r#"{"id":3,"result":{"data":[{"startedAtMs":1000,"item":{"type":"userMessage","content":[{"type":"text","text":"prompt"}]}},{"completedAtMs":2000,"item":{"type":"agentMessage","text":"no id"}},{"turnId":"t","threadId":"foreign","completedAtMs":2000,"item":{"type":"agentMessage","text":"foreign"}}],"nextCursor":null}}"#,
    ]);
    let mut server = AppServer::start(&fixture.codex).await.unwrap();
    let (messages, _) = server.read_session_with_turns("selected").await.unwrap();
    assert_eq!(
        messages,
        vec![
            TimedMessage {
                message: SessionMessage::User("prompt".into()),
                turn_window: None
            },
            TimedMessage {
                message: SessionMessage::Assistant("no id".into()),
                turn_window: None
            },
            TimedMessage {
                message: SessionMessage::Assistant("foreign".into()),
                turn_window: None
            },
        ]
    );
    server.shutdown().await.unwrap();
}
