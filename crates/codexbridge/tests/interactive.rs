#![cfg(unix)]

use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    sync::{
        Mutex, MutexGuard,
        atomic::{AtomicU64, Ordering},
    },
};

use codebridge_core::TurnStatus;
use codexbridge::{AppServer, Codex, InteractiveEvent};
use serde_json::{Value, json};

static NEXT_FIXTURE: AtomicU64 = AtomicU64::new(0);
static FIXTURE_LOCK: Mutex<()> = Mutex::new(());

struct Fixture {
    root: PathBuf,
    codex: Codex,
    _guard: MutexGuard<'static, ()>,
}

impl Fixture {
    fn new(body: &str) -> Self {
        let guard = FIXTURE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let root = std::env::temp_dir().join(format!(
            "codexbridge-interactive-{}-{}",
            std::process::id(),
            NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        let executable = root.join("fake-codex");
        let script = format!(
            "#!/bin/sh\nIFS= read -r request || exit 1\nprintf '%s\\n' '{{\"id\":1,\"result\":{{}}}}'\nIFS= read -r initialized || exit 1\n{body}\nwhile IFS= read -r request; do :; done\n"
        );
        fs::write(&executable, script).unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        let codex = Codex::new(&root).with_executable(executable);
        Self {
            root,
            codex,
            _guard: guard,
        }
    }

    fn request(&self, filename: &str) -> Value {
        serde_json::from_slice(&fs::read(self.root.join(filename)).unwrap()).unwrap()
    }

    fn with_events(events: &[Value]) -> Self {
        let mut body = String::new();
        for event in events {
            let line = event.to_string();
            assert!(!line.contains('\''));
            body.push_str("printf '%s\\n' '");
            body.push_str(&line);
            body.push_str("'\n");
        }
        Self::new(&body)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[tokio::test]
async fn starts_read_only_thread_and_turn_with_explicit_policy() {
    let fixture = Fixture::new(
        "IFS= read -r request || exit 1\nprintf '%s' \"$request\" > thread-request\nprintf '%s\\n' '{\"id\":2,\"result\":{\"thread\":{\"id\":\"new-thread\"},\"model\":\"test-model\"}}'\nIFS= read -r request || exit 1\nprintf '%s' \"$request\" > turn-request\nprintf '%s\\n' '{\"id\":3,\"result\":{\"turn\":{\"id\":\"new-turn\"}}}'",
    );
    let mut server = AppServer::start(&fixture.codex).await.unwrap();
    let thread = server
        .interactive_thread(&fixture.codex, None, false)
        .await
        .unwrap();
    assert_eq!(thread.id, "new-thread");
    assert_eq!(thread.model, "test-model");
    assert_eq!(
        server
            .interactive_turn(&fixture.codex, &thread.id, "Create page", false)
            .await
            .unwrap(),
        "new-turn"
    );
    let request = fixture.request("thread-request");
    assert_eq!(request["method"], "thread/start");
    assert_eq!(request["params"]["sandbox"], "read-only");
    assert_eq!(request["params"]["approvalPolicy"], "never");
    assert_eq!(request["params"]["ephemeral"], false);
    assert!(
        request["params"]["developerInstructions"]
            .as_str()
            .unwrap()
            .contains("filename=index.html")
    );
    let request = fixture.request("turn-request");
    assert_eq!(request["method"], "turn/start");
    assert_eq!(
        request["params"]["sandboxPolicy"],
        json!({"type":"readOnly","networkAccess":false})
    );
    assert_eq!(request["params"]["approvalPolicy"], "never");
    assert_eq!(request["params"]["input"][0]["text"], "Create page");
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn forks_without_modifying_source_and_restricts_workspace_write() {
    let fixture = Fixture::new(
        "IFS= read -r request || exit 1\nprintf '%s' \"$request\" > fork-request\nprintf '%s\\n' '{\"id\":2,\"result\":{\"thread\":{\"id\":\"forked\"},\"model\":\"test-model\"}}'\nIFS= read -r request || exit 1\nprintf '%s' \"$request\" > turn-request\nprintf '%s\\n' '{\"id\":3,\"result\":{\"turn\":{\"id\":\"new-turn\"}}}'",
    );
    let mut server = AppServer::start(&fixture.codex).await.unwrap();
    let thread = server
        .interactive_thread(&fixture.codex, Some("original"), true)
        .await
        .unwrap();
    assert_eq!(thread.id, "forked");
    server
        .interactive_turn(&fixture.codex, &thread.id, "Edit", true)
        .await
        .unwrap();
    let request = fixture.request("fork-request");
    assert_eq!(request["method"], "thread/fork");
    assert_eq!(request["params"]["threadId"], "original");
    assert_eq!(request["params"]["excludeTurns"], true);
    assert_eq!(request["params"]["ephemeral"], false);
    assert_eq!(request["params"]["sandbox"], "workspace-write");
    let instructions = request["params"]["developerInstructions"].as_str().unwrap();
    assert!(instructions.contains("[Download JSON](./tmp/report.json)"));
    assert!(instructions.contains("exports written by commands"));
    let request = fixture.request("turn-request");
    let policy = &request["params"]["sandboxPolicy"];
    assert_eq!(policy["type"], "workspaceWrite");
    assert_eq!(policy["networkAccess"], false);
    assert_eq!(policy["writableRoots"], json!([]));
    assert_eq!(policy["excludeSlashTmp"], true);
    assert_eq!(policy["excludeTmpdirEnvVar"], true);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn only_visible_assistant_text_and_file_paths_reach_events() {
    let fixture = Fixture::new(
        "printf '%s\\n' \
        '{\"method\":\"item/started\",\"params\":{\"threadId\":\"t\",\"turnId\":\"v\",\"item\":{\"id\":\"hidden\",\"type\":\"agentMessage\",\"phase\":\"commentary\",\"text\":\"secret\"}}}' \
        '{\"method\":\"item/agentMessage/delta\",\"params\":{\"threadId\":\"t\",\"turnId\":\"v\",\"itemId\":\"hidden\",\"delta\":\"secret\"}}' \
        '{\"method\":\"item/started\",\"params\":{\"threadId\":\"t\",\"turnId\":\"v\",\"item\":{\"id\":\"answer\",\"type\":\"agentMessage\",\"phase\":\"final_answer\",\"text\":\"\"}}}' \
        '{\"method\":\"item/agentMessage/delta\",\"params\":{\"threadId\":\"t\",\"turnId\":\"v\",\"itemId\":\"answer\",\"delta\":\"Hello\"}}' \
        '{\"method\":\"item/completed\",\"params\":{\"threadId\":\"t\",\"turnId\":\"v\",\"item\":{\"id\":\"answer\",\"type\":\"agentMessage\",\"phase\":\"final_answer\",\"text\":\"Hello world\"}}}' \
        '{\"method\":\"item/completed\",\"params\":{\"threadId\":\"t\",\"turnId\":\"v\",\"item\":{\"id\":\"files\",\"type\":\"fileChange\",\"changes\":[{\"path\":\"old.md\",\"kind\":{\"type\":\"update\",\"move_path\":\"new.md\"}},{\"path\":\"gone.md\",\"kind\":{\"type\":\"delete\"}}]}}}' \
        '{\"method\":\"turn/completed\",\"params\":{\"threadId\":\"t\",\"turn\":{\"id\":\"v\",\"status\":\"completed\"}}}' \
        '{\"id\":\"ask\",\"method\":\"item/tool/requestUserInput\",\"params\":{}}'",
    );
    let mut server = AppServer::start(&fixture.codex).await.unwrap();
    assert!(matches!(
        server.next_interactive_event().await.unwrap(),
        Some(InteractiveEvent::Status { .. })
    ));
    assert_eq!(
        server.next_interactive_event().await.unwrap(),
        Some(InteractiveEvent::Delta {
            thread_id: "t".into(),
            turn_id: "v".into(),
            item_id: "answer".into(),
            text: "Hello".into()
        })
    );
    assert_eq!(
        server.next_interactive_event().await.unwrap(),
        Some(InteractiveEvent::Message {
            thread_id: "t".into(),
            turn_id: "v".into(),
            item_id: "answer".into(),
            text: "Hello world".into()
        })
    );
    assert_eq!(
        server.next_interactive_event().await.unwrap(),
        Some(InteractiveEvent::Files {
            thread_id: "t".into(),
            turn_id: "v".into(),
            paths: vec![
                PathBuf::from("old.md"),
                PathBuf::from("new.md"),
                PathBuf::from("gone.md")
            ]
        })
    );
    assert_eq!(
        server.next_interactive_event().await.unwrap(),
        Some(InteractiveEvent::Completed {
            thread_id: "t".into(),
            turn_id: "v".into(),
            status: TurnStatus::Completed,
            sandbox_error: false
        })
    );
    assert_eq!(
        server.next_interactive_event().await.unwrap(),
        Some(InteractiveEvent::Request {
            id: json!("ask"),
            method: "item/tool/requestUserInput".into()
        })
    );
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn command_start_output_finish_and_failure_are_normalized() {
    let event = |method: &str, params: Value| json!({"method":method,"params":params});
    let fixture = Fixture::with_events(&[
        event(
            "item/started",
            json!({"threadId":"t","turnId":"v","item":{"id":"cmd","type":"commandExecution","status":"inProgress","command":"printf hi","cwd":"/sample","aggregatedOutput":null}}),
        ),
        event(
            "item/agentMessage/delta",
            json!({"threadId":"t","turnId":"v","itemId":"cmd","delta":"not an answer"}),
        ),
        event(
            "item/commandExecution/outputDelta",
            json!({"threadId":"t","turnId":"v","itemId":"cmd","delta":"hi\n"}),
        ),
        event(
            "item/completed",
            json!({"threadId":"t","turnId":"v","item":{"id":"cmd","type":"commandExecution","status":"completed","command":"printf hi","cwd":"/sample","aggregatedOutput":"hi\n","exitCode":0,"durationMs":12,"commandActions":[{"private":"ignored"}]}}),
        ),
        event(
            "item/started",
            json!({"threadId":"t","turnId":"v","item":{"id":"bad","type":"commandExecution","command":"exit 7"}}),
        ),
        event(
            "item/completed",
            json!({"threadId":"t","turnId":"v","item":{"id":"bad","type":"commandExecution","status":"completed","command":"exit 7","exitCode":7,"durationMs":3}}),
        ),
        event(
            "item/started",
            json!({"threadId":"t","turnId":"v","item":{"id":"hidden","type":"commandExecution","status":"inProgress","command":"private","moderation":{"moderated":true}}}),
        ),
        event(
            "item/commandExecution/outputDelta",
            json!({"threadId":"t","turnId":"v","itemId":"hidden","delta":"private output"}),
        ),
        event(
            "item/completed",
            json!({"threadId":"t","turnId":"v","item":{"id":"hidden","type":"commandExecution","status":"completed","command":"private","aggregatedOutput":"private output"}}),
        ),
        event(
            "item/terminalInteraction",
            json!({"threadId":"t","turnId":"v","itemId":"cmd","stdin":"private stdin"}),
        ),
        event(
            "turn/completed",
            json!({"threadId":"t","turn":{"id":"v","status":"completed"}}),
        ),
    ]);
    let mut server = AppServer::start(&fixture.codex).await.unwrap();
    assert_eq!(
        server.next_interactive_event().await.unwrap(),
        Some(InteractiveEvent::Command {
            thread_id: "t".into(),
            turn_id: "v".into(),
            item_id: "cmd".into(),
            command: Some("printf hi".into()),
            cwd: Some(PathBuf::from("/sample")),
            status: "running".into(),
            output: None,
            exit_code: None,
            duration_ms: None
        })
    );
    assert_eq!(
        server.next_interactive_event().await.unwrap(),
        Some(InteractiveEvent::CommandOutput {
            thread_id: "t".into(),
            turn_id: "v".into(),
            item_id: "cmd".into(),
            delta: "hi\n".into()
        })
    );
    assert_eq!(
        server.next_interactive_event().await.unwrap(),
        Some(InteractiveEvent::Command {
            thread_id: "t".into(),
            turn_id: "v".into(),
            item_id: "cmd".into(),
            command: Some("printf hi".into()),
            cwd: Some(PathBuf::from("/sample")),
            status: "completed".into(),
            output: Some("hi\n".into()),
            exit_code: Some(0),
            duration_ms: Some(12)
        })
    );
    assert_eq!(
        server.next_interactive_event().await.unwrap(),
        Some(InteractiveEvent::Command {
            thread_id: "t".into(),
            turn_id: "v".into(),
            item_id: "bad".into(),
            command: Some("exit 7".into()),
            cwd: None,
            status: "running".into(),
            output: None,
            exit_code: None,
            duration_ms: None
        })
    );
    assert_eq!(
        server.next_interactive_event().await.unwrap(),
        Some(InteractiveEvent::Command {
            thread_id: "t".into(),
            turn_id: "v".into(),
            item_id: "bad".into(),
            command: Some("exit 7".into()),
            cwd: None,
            status: "failed".into(),
            output: None,
            exit_code: Some(7),
            duration_ms: Some(3)
        })
    );
    assert_eq!(
        server.next_interactive_event().await.unwrap(),
        Some(InteractiveEvent::Completed {
            thread_id: "t".into(),
            turn_id: "v".into(),
            status: TurnStatus::Completed,
            sandbox_error: false
        })
    );
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn malformed_command_item_falls_back_to_generic_status() {
    let fixture = Fixture::with_events(&[
        json!({"method":"item/started","params":{"threadId":"t","turnId":"v","item":{"type":"commandExecution","command":"omitted id"}}}),
        json!({"method":"item/completed","params":{"threadId":"t","turnId":"v","item":{"id":"bad","type":"commandExecution","status":"unexpected","command":"bad"}}}),
        json!({"method":"turn/completed","params":{"threadId":"t","turn":{"id":"v","status":"completed"}}}),
    ]);
    let mut server = AppServer::start(&fixture.codex).await.unwrap();
    for _ in 0..2 {
        assert_eq!(
            server.next_interactive_event().await.unwrap(),
            Some(InteractiveEvent::Status {
                thread_id: "t".into(),
                turn_id: "v".into(),
                text: "Running a command".into()
            })
        );
    }
    assert!(matches!(
        server.next_interactive_event().await.unwrap(),
        Some(InteractiveEvent::Completed { .. })
    ));
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn completed_command_statuses_are_allowlisted() {
    let fixture = Fixture::with_events(&[
        json!({"method":"item/completed","params":{"threadId":"t","turnId":"v","item":{"id":"declined","type":"commandExecution","status":"declined"}}}),
        json!({"method":"item/completed","params":{"threadId":"t","turnId":"v","item":{"id":"interrupted","type":"commandExecution","status":"interrupted","exitCode":130}}}),
        json!({"method":"item/completed","params":{"threadId":"t","turnId":"v","item":{"id":"failed","type":"commandExecution","status":"failed"}}}),
        json!({"method":"turn/completed","params":{"threadId":"t","turn":{"id":"v","status":"completed"}}}),
    ]);
    let mut server = AppServer::start(&fixture.codex).await.unwrap();
    for expected in ["declined", "interrupted", "failed"] {
        let Some(InteractiveEvent::Command {
            status,
            command,
            output,
            ..
        }) = server.next_interactive_event().await.unwrap()
        else {
            panic!("expected command event");
        };
        assert_eq!(status, expected);
        assert_eq!(command, None);
        assert_eq!(output, None);
    }
    assert!(matches!(
        server.next_interactive_event().await.unwrap(),
        Some(InteractiveEvent::Completed { .. })
    ));
    server.shutdown().await.unwrap();
}
