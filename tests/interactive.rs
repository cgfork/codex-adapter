#![cfg(unix)]

use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf, process::Stdio, time::Duration};

use reqwest::{Client, Response, StatusCode, Url};
use serde_json::Value;
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::{Child, Command},
    time::{sleep, timeout},
};

const LIMIT: Duration = Duration::from_secs(8);
const JSON_RELATIVE: &str = "tmp/case-rerun-20261230/123456789_run_110687603.json";

struct Project(PathBuf);

impl Project {
    fn new() -> Self {
        let root =
            std::env::temp_dir().join(format!("codebridge-web-{}", getrandom::u64().unwrap()));
        fs::create_dir(&root).unwrap();
        let script = root.join("codex");
        fs::write(&script, include_bytes!("fixtures/interactive.py")).unwrap();
        fs::set_permissions(script, fs::Permissions::from_mode(0o700)).unwrap();
        Self(root)
    }

    fn start(&self, args: &[&str]) -> Child {
        self.start_with_source(args, None)
    }

    fn start_with_source(&self, args: &[&str], source_cwd: Option<&str>) -> Child {
        let mut command = Command::new(env!("CARGO_BIN_EXE_codebridge"));
        command
            .env_clear()
            .env("PATH", &self.0)
            .env("FIXTURE_LOG_ROOT", &self.0)
            .current_dir(&self.0)
            .args(["share", "--interactive"])
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if let Some(source_cwd) = source_cwd {
            command.env("FIXTURE_SOURCE_CWD", source_cwd);
        }
        command.spawn().unwrap()
    }

    async fn launch(&self, args: &[&str]) -> Browser {
        self.launch_with_source(args, None).await
    }

    async fn launch_with_source(&self, args: &[&str], source_cwd: Option<&str>) -> Browser {
        let mut process = self.start_with_source(args, source_cwd);
        let mut lines = BufReader::new(process.stdout.take().unwrap()).lines();
        let Some(url) = timeout(LIMIT, lines.next_line()).await.unwrap().unwrap() else {
            let output = process.wait_with_output().await.unwrap();
            panic!(
                "link unavailable: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        let base = Url::parse(&url).unwrap();
        assert_eq!(base.path().len(), "/s/".len() + 32 + 1);
        assert!(base.path().ends_with('/'));
        Browser {
            process,
            base,
            http: Client::builder().no_proxy().timeout(LIMIT).build().unwrap(),
        }
    }

    fn calls(&self) -> Vec<Value> {
        fs::read_to_string(self.0.join("calls.jsonl"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Browser {
    process: Child,
    base: Url,
    http: Client,
}

impl Browser {
    async fn get(&self, path: &str) -> Response {
        self.http
            .get(self.base.join(path).unwrap())
            .send()
            .await
            .unwrap()
    }

    async fn state(&self) -> Value {
        let body = self
            .get("state")
            .await
            .error_for_status()
            .unwrap()
            .bytes()
            .await
            .unwrap();
        serde_json::from_slice(&body).unwrap()
    }

    async fn wait(&self, ready: impl Fn(&Value) -> bool) -> Value {
        timeout(LIMIT, async {
            loop {
                let state = self.state().await;
                if ready(&state) {
                    return state;
                }
                sleep(Duration::from_millis(30)).await;
            }
        })
        .await
        .expect("state change timed out")
    }

    async fn post(&self, route: &str, text: &str) -> StatusCode {
        self.http
            .post(self.base.join(route).unwrap())
            .header("x-codebridge", "1")
            .header("origin", self.base.origin().ascii_serialization())
            .body(text.to_owned())
            .send()
            .await
            .unwrap()
            .status()
    }

    async fn close(self) {
        assert!(
            Command::new("/bin/kill")
                .args(["-INT", &self.process.id().unwrap().to_string()])
                .status()
                .await
                .unwrap()
                .success()
        );
        let output = timeout(LIMIT, self.process.wait_with_output())
            .await
            .unwrap()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        assert!(!stderr.contains(self.base.path()));
        assert!(!stderr.contains("private"));
        assert!(self.http.get(self.base).send().await.is_err());
    }
}

#[tokio::test]
async fn new_chat_streams_one_turn_at_a_time_and_can_stop_and_continue() {
    let project = Project::new();
    let browser = project.launch(&[]).await;
    let initial = browser.state().await;
    assert_eq!(initial["messages"], serde_json::json!([]));
    assert_eq!(initial["phase"], "idle");
    assert!(!project.0.join("opened").exists());
    assert_eq!(browser.post("stop", "").await, StatusCode::CONFLICT);
    assert_eq!(browser.post("turn", "hold").await, StatusCode::ACCEPTED);
    let running = browser
        .wait(|v| v["messages"][1]["text"] == "Preparing the report")
        .await;
    assert_eq!(
        fs::read_to_string(project.0.join("opened")).unwrap(),
        "thread/start"
    );
    assert_eq!(running["phase"], "running");
    assert!(running["messages"][1].get("html").is_none());
    assert_eq!(
        browser.post("turn", "duplicate").await,
        StatusCode::CONFLICT
    );
    let pending = format!("state?after={}&from=1", running["revision"]);
    let (poll, stopped) = tokio::join!(browser.get(&pending), browser.post("stop", ""));
    assert_eq!(stopped, StatusCode::ACCEPTED);
    let update: Value = serde_json::from_slice(&poll.bytes().await.unwrap()).unwrap();
    assert_eq!(update["offset"], 1);
    assert_eq!(update["messages"].as_array().unwrap().len(), 1);
    browser.wait(|v| v["phase"] == "idle").await;
    assert!(project.0.join("interrupted").exists());
    assert_eq!(browser.post("turn", "approval").await, StatusCode::ACCEPTED);
    browser.wait(|v| v["phase"] == "idle").await;
    assert!(project.0.join("declined").exists());
    browser.close().await;
    assert!(project.0.join("closed").exists());
}

#[tokio::test]
async fn saved_chat_forks_on_first_prompt_and_generated_html_has_its_own_url() {
    let project = Project::new();
    let browser = project.launch(&["source-id"]).await;
    let initial = browser.state().await;
    assert_eq!(initial["messages"].as_array().unwrap().len(), 2);
    assert!(!initial.to_string().contains("private"));
    assert!(!project.0.join("opened").exists());
    assert_eq!(browser.post("turn", "generate").await, StatusCode::ACCEPTED);
    let state = browser.wait(|v| v["phase"] == "idle").await;
    assert_eq!(
        fs::read_to_string(project.0.join("opened")).unwrap(),
        "thread/fork"
    );
    assert_eq!(state["messages"].as_array().unwrap().len(), 4);
    assert!(!state.to_string().contains("private"));
    assert!(!state.to_string().contains("source-id"));
    assert!(!state.to_string().contains("live-thread-id"));
    let html = state["messages"][3]["html"].as_str().unwrap();
    assert!(html.contains("<strong>report</strong>"));
    assert!(!html.contains("<button"));
    let file = &state["files"][0];
    assert_eq!(file["name"], "report.html");
    assert_eq!(file["origin"], "answer");
    assert_eq!(state["messages"][3]["attachments"][0]["id"], file["id"]);
    assert_eq!(state["messages"][3]["attachments"][0]["block"], 0);
    assert!(!project.0.join("report.html").exists());
    let path = file["url"].as_str().unwrap();
    assert_ne!(path, browser.base.path().trim_end_matches('/'));
    let preview = browser.get(&format!("{path}/preview")).await;
    assert!(
        preview.headers()["content-security-policy"]
            .to_str()
            .unwrap()
            .contains("sandbox allow-scripts")
    );
    assert_eq!(preview.headers()["referrer-policy"], "no-referrer");
    let content = preview.text().await.unwrap();
    assert!(content.contains("<h1>Build results</h1>"));
    let source = browser.get(&format!("{path}/source")).await;
    assert!(
        source.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/plain")
    );
    assert_eq!(source.text().await.unwrap(), content);
    let download = browser.get(&format!("{path}/download")).await;
    assert!(
        download.headers()["content-disposition"]
            .to_str()
            .unwrap()
            .contains("attachment")
    );
    assert_eq!(download.text().await.unwrap(), content);
    assert_eq!(
        browser.get(&format!("{path}/state")).await.status(),
        StatusCode::NOT_FOUND
    );
    browser.close().await;
}

#[tokio::test]
async fn web_controls_require_the_correct_link_and_same_origin() {
    let project = Project::new();
    let browser = project.launch(&[]).await;
    let without_slash = browser.base.path().trim_end_matches('/');
    let redirected = browser.get(without_slash).await;
    assert_eq!(redirected.status(), StatusCode::OK);
    assert_eq!(redirected.url(), &browser.base);
    let page = browser.get("").await;
    assert_eq!(page.headers()["cache-control"], "private, no-store");
    assert!(
        page.headers()["content-security-policy"]
            .to_str()
            .unwrap()
            .contains("frame-ancestors 'none'")
    );
    let html = page.text().await.unwrap();
    assert!(html.contains("app.js") && html.contains("styles.css"));
    for asset in ["styles.css", "app.js"] {
        assert_eq!(browser.get(asset).await.status(), StatusCode::OK);
    }
    for unknown in [
        "/",
        "/s/bad/state",
        "report.md",
        "secrets",
        "preview",
        "download",
    ] {
        assert_eq!(browser.get(unknown).await.status(), StatusCode::NOT_FOUND);
    }
    let url = browser.base.join("turn").unwrap();
    let missing_header = browser
        .http
        .post(url.clone())
        .body("generate")
        .send()
        .await
        .unwrap();
    assert_eq!(missing_header.status(), StatusCode::FORBIDDEN);
    for origin in ["null", "http://external.invalid"] {
        let cross = browser
            .http
            .post(url.clone())
            .body("generate")
            .header("x-codebridge", "1")
            .header("origin", origin)
            .send()
            .await
            .unwrap();
        assert_eq!(cross.status(), StatusCode::FORBIDDEN);
    }
    assert_eq!(
        browser.get("turn").await.status(),
        StatusCode::METHOD_NOT_ALLOWED
    );
    assert_eq!(browser.post("turn", "   ").await, StatusCode::BAD_REQUEST);
    assert_eq!(
        browser.post("turn", &"x".repeat(65537)).await,
        StatusCode::PAYLOAD_TOO_LARGE
    );
    assert!(!project.0.join("opened").exists());
    browser.close().await;
}

#[tokio::test]
async fn selected_files_refresh_and_disappear_without_sharing_the_directory() {
    let project = Project::new();
    let path = project.0.join("report.md");
    fs::write(&path, "# Version one").unwrap();
    fs::write(project.0.join("unrelated.md"), "private").unwrap();
    let browser = project
        .launch(&["--file", "report.md", "--file", "future.txt"])
        .await;
    let initial = browser.state().await;
    assert_eq!(initial["files"].as_array().unwrap().len(), 1);
    let url = initial["files"][0]["url"].as_str().unwrap();
    assert_eq!(
        browser
            .get(&format!("{url}/source"))
            .await
            .text()
            .await
            .unwrap(),
        "# Version one"
    );
    fs::write(&path, "# Version two updated").unwrap();
    fs::write(project.0.join("future.txt"), "New").unwrap();
    let updated = browser
        .wait(|v| {
            v["files"][0]["version"] != initial["files"][0]["version"]
                && v["files"].as_array().unwrap().len() == 2
        })
        .await;
    assert_eq!(updated["files"][0]["url"], url);
    assert!(
        browser
            .get(&format!("{url}/preview"))
            .await
            .text()
            .await
            .unwrap()
            .contains("<h1>Version two updated</h1>")
    );
    fs::remove_file(path).unwrap();
    browser
        .wait(|v| v["files"].as_array().unwrap().len() == 1)
        .await;
    assert_eq!(
        browser.get(&format!("{url}/source")).await.status(),
        StatusCode::NOT_FOUND
    );
    browser.close().await;
}

#[tokio::test]
async fn write_mode_publishes_only_files_changed_by_the_active_turn() {
    let project = Project::new();
    let browser = project.launch(&["--workspace-write"]).await;
    assert_eq!(browser.post("turn", "write").await, StatusCode::ACCEPTED);
    let updated = browser.wait(|v| v["phase"] == "idle").await;
    assert_eq!(updated["files"].as_array().unwrap().len(), 1);
    assert_eq!(updated["files"][0]["name"], "report.md");
    assert_eq!(updated["access"], "Workspace write");
    browser.close().await;
}

#[tokio::test]
async fn rpc_failure_allows_retry_but_transport_failure_closes_the_composer() {
    let project = Project::new();
    let browser = project.launch(&[]).await;
    assert_eq!(browser.post("turn", "reject").await, StatusCode::ACCEPTED);
    let rejected = browser.wait(|v| v["error"].is_string()).await;
    assert_eq!(rejected["phase"], "idle");
    assert!(!rejected.to_string().contains("private diagnostics"));
    assert_eq!(
        browser.post("turn", "disconnect").await,
        StatusCode::ACCEPTED
    );
    browser.wait(|v| v["phase"] == "offline").await;
    assert_eq!(
        browser.post("turn", "generate").await,
        StatusCode::SERVICE_UNAVAILABLE
    );
    browser.close().await;
}

#[tokio::test]
async fn expiry_interrupts_live_turn_and_closes_the_codex_connection() {
    let project = Project::new();
    let browser = project.launch(&["--expires-in", "2"]).await;
    assert_eq!(browser.post("turn", "hold").await, StatusCode::ACCEPTED);
    browser.wait(|v| v["messages"][1].is_object()).await;
    assert!(
        timeout(LIMIT, browser.process.wait_with_output())
            .await
            .unwrap()
            .unwrap()
            .status
            .success()
    );
    assert!(project.0.join("interrupted").exists());
    assert!(project.0.join("closed").exists());
    assert!(browser.http.get(browser.base).send().await.is_err());
}

#[tokio::test]
async fn invalid_selected_paths_never_print_a_url() {
    let project = Project::new();
    for file in ["../escape.md", "/etc/passwd", ".env", ".git/config"] {
        let result = timeout(LIMIT, project.start(&["--file", file]).wait_with_output())
            .await
            .unwrap()
            .unwrap();
        assert!(!result.status.success(), "{file}");
        assert!(result.stdout.is_empty());
    }
}

#[tokio::test]
async fn saved_chat_uses_its_stored_project_for_fork_turn_and_files() {
    let project = Project::new();
    let saved_dir = project.0.join("saved-project");
    fs::create_dir(&saved_dir).unwrap();
    fs::write(saved_dir.join("report.md"), "# Stored project report").unwrap();
    fs::write(project.0.join("report.md"), "# Wrong project report").unwrap();
    let browser = project
        .launch_with_source(
            &["source-id", "--file", "report.md"],
            Some(saved_dir.to_str().unwrap()),
        )
        .await;
    let initial = browser.state().await;
    assert_eq!(initial["context"], "fork");
    assert_eq!(initial["messages"].as_array().unwrap().len(), 2);
    assert_eq!(
        initial["messages"][0]["text"],
        "Can you summarize the build results?"
    );
    let file_url = initial["files"][0]["url"].as_str().unwrap();
    assert_eq!(
        browser
            .get(&format!("{file_url}/source"))
            .await
            .text()
            .await
            .unwrap(),
        "# Stored project report"
    );
    for secret in [
        "source-id",
        "live-thread-id",
        saved_dir.to_str().unwrap(),
        project.0.to_str().unwrap(),
    ] {
        assert!(!initial.to_string().contains(secret));
    }
    assert_eq!(browser.post("turn", "continue").await, StatusCode::ACCEPTED);
    let continued = browser.wait(|v| v["phase"] == "idle").await;
    assert_eq!(continued["messages"][0], initial["messages"][0]);
    assert_eq!(continued["messages"][1], initial["messages"][1]);
    assert_eq!(continued["messages"].as_array().unwrap().len(), 4);
    assert_eq!(
        browser.post("turn", "another follow-up").await,
        StatusCode::ACCEPTED
    );
    let second = browser
        .wait(|v| {
            v["phase"] == "idle"
                && v["messages"]
                    .as_array()
                    .is_some_and(|items| items.len() == 6)
        })
        .await;
    assert_eq!(second["messages"][0], initial["messages"][0]);
    assert_eq!(second["messages"][1], initial["messages"][1]);
    for secret in ["source-id", "live-thread-id", saved_dir.to_str().unwrap()] {
        assert!(!second.to_string().contains(secret));
    }
    assert!(saved_dir.join("opened").exists());
    assert!(!project.0.join("opened").exists());
    let saved = saved_dir.to_str().unwrap();
    for call in project
        .calls()
        .iter()
        .filter(|call| matches!(call["method"].as_str(), Some("thread/fork" | "turn/start")))
    {
        assert_eq!(call["processCwd"], saved);
        assert_eq!(call["cwd"], saved);
    }
    browser.close().await;
}

#[tokio::test]
async fn explicit_cwd_overrides_saved_cwd_including_dot() {
    for flag in ["--cwd", "-C"] {
        let project = Project::new();
        let saved_dir = project.0.join("saved-project");
        fs::create_dir(&saved_dir).unwrap();
        fs::write(saved_dir.join("report.md"), "# Stored report").unwrap();
        fs::write(project.0.join("report.md"), "# Explicit report").unwrap();
        let value = if flag == "-C" {
            "."
        } else {
            project.0.to_str().unwrap()
        };
        let browser = project
            .launch_with_source(
                &["source-id", flag, value, "--file", "report.md"],
                Some(saved_dir.to_str().unwrap()),
            )
            .await;
        let state = browser.state().await;
        let url = state["files"][0]["url"].as_str().unwrap();
        assert_eq!(
            browser
                .get(&format!("{url}/source"))
                .await
                .text()
                .await
                .unwrap(),
            "# Explicit report"
        );
        assert_eq!(browser.post("turn", "continue").await, StatusCode::ACCEPTED);
        browser.wait(|v| v["phase"] == "idle").await;
        assert!(project.0.join("opened").exists());
        assert!(!saved_dir.join("opened").exists());
        for call in project
            .calls()
            .iter()
            .filter(|call| matches!(call["method"].as_str(), Some("thread/fork" | "turn/start")))
        {
            assert_eq!(call["processCwd"], project.0.to_str().unwrap());
            assert_eq!(call["cwd"], project.0.to_str().unwrap());
        }
        browser.close().await;
    }
}

#[tokio::test]
async fn missing_or_invalid_saved_cwd_requires_explicit_override() {
    for source_cwd in ["missing", "relative", "nonexistent"] {
        let project = Project::new();
        let output = timeout(
            LIMIT,
            project
                .start_with_source(&["source-id"], Some(source_cwd))
                .wait_with_output(),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(!output.status.success(), "{source_cwd}");
        assert!(output.stdout.is_empty(), "{source_cwd}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("--cwd"),
            "{source_cwd}"
        );

        let browser = project
            .launch_with_source(&["source-id", "-C", "."], Some(source_cwd))
            .await;
        assert_eq!(
            browser.state().await["messages"].as_array().unwrap().len(),
            2
        );
        browser.close().await;
    }
}

#[tokio::test]
async fn network_is_disabled_by_default_and_explicitly_enabled_in_both_access_modes() {
    for (args, expected, policy, context) in [
        (vec![], false, "readOnly", "new"),
        (vec!["--allow-network"], true, "readOnly", "new"),
        (vec!["--workspace-write"], false, "workspaceWrite", "new"),
        (
            vec!["--workspace-write", "--allow-network"],
            true,
            "workspaceWrite",
            "new",
        ),
        (
            vec!["source-id", "--allow-network"],
            true,
            "readOnly",
            "fork",
        ),
    ] {
        let project = Project::new();
        let browser = project.launch(&args).await;
        assert_eq!(browser.state().await["network"], expected);
        assert_eq!(browser.state().await["context"], context);
        assert_eq!(browser.post("turn", "continue").await, StatusCode::ACCEPTED);
        browser.wait(|v| v["phase"] == "idle").await;
        let calls = project.calls();
        let start = calls
            .iter()
            .find(|call| call["method"] == "turn/start")
            .unwrap();
        assert_eq!(start["networkAccess"], expected);
        assert_eq!(start["sandboxType"], policy);
        if policy == "workspaceWrite" {
            assert_eq!(
                calls
                    .iter()
                    .find(|call| call["method"] == "thread/start")
                    .unwrap()["startNetworkConfig"],
                expected
            );
        }
        browser.close().await;
    }
}

#[tokio::test]
async fn live_commands_are_grouped_by_turn_and_scrubbed_before_delivery() {
    let project = Project::new();
    let browser = project.launch(&["source-id"]).await;
    let initial = browser.state().await;
    // A saved session includes a private historical tool item. Don't expose
    // that item, even when a host enables live command output.
    assert_eq!(initial["commands"], serde_json::json!([]));
    assert_eq!(initial["commandDetails"], "full");
    assert!(!initial.to_string().contains("private"));
    assert_eq!(browser.post("turn", "checks").await, StatusCode::ACCEPTED);
    let state = browser.wait(|state| state["phase"] == "idle").await;
    let rows = state["commands"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0]["messageIndex"], 2);
    assert_eq!(
        rows[0]["command"],
        "python3 check.py --token [REDACTED] --verbose"
    );
    assert_eq!(rows[0]["status"], "completed");
    assert_eq!(rows[0]["exitCode"], 0);
    assert_eq!(rows[0]["durationMs"], 172);
    assert_eq!(rows[0]["cwd"], "tools");
    let first = rows[0]["output"].as_str().unwrap();
    assert_eq!(first.matches("开始检查").count(), 1);
    assert!(first.contains("4 checks passed") && first.contains("[REDACTED]"));
    assert_eq!(rows[1]["status"], "failed");
    assert_eq!(rows[1]["exitCode"], 1);
    assert_eq!(rows[1]["durationMs"], 3056);
    assert_eq!(rows[1]["output"], "starting tests\n1 failed\n");
    assert_eq!(rows[1]["cwd"], ".");
    assert_eq!(rows[2]["status"], "declined");
    assert!(rows[2]["cwd"].is_null() && rows[2]["exitCode"].is_null());
    for forbidden in [
        "foreign-command",
        "stale-command",
        "hidden-argument",
        "private",
        "unfinished",
        "/outside-project",
        project.0.to_str().unwrap(),
    ] {
        assert!(!state.to_string().contains(forbidden), "leaked {forbidden}");
    }
    // Polling without command changes must avoid resending prior logs.
    assert_eq!(
        browser.post("turn", "next message").await,
        StatusCode::ACCEPTED
    );
    browser.wait(|state| state["phase"] == "idle").await;
    let poll = browser
        .get(&format!("state?after={}&from=3", state["revision"]))
        .await;
    let update: Value = serde_json::from_slice(&poll.bytes().await.unwrap()).unwrap();
    assert!(update.get("commands").is_none());
    assert!(update.get("commandUpdates").is_none());
    assert_eq!(browser.post("turn", "checks").await, StatusCode::ACCEPTED);
    let next = browser.wait(|state| state["phase"] == "idle").await;
    let later = next["commands"].as_array().unwrap();
    assert_eq!(later.len(), 6);
    assert_eq!(&later[..3], rows);
    assert_ne!(later[0]["id"], later[3]["id"]);
    assert_eq!(later[3]["messageIndex"], 6);
    let poll = browser
        .get(&format!("state?after={}&from=5", update["revision"]))
        .await;
    let delta: Value = serde_json::from_slice(&poll.bytes().await.unwrap()).unwrap();
    assert!(delta.get("commands").is_none());
    assert_eq!(delta["firstCommandId"], rows[0]["id"]);
    assert_eq!(delta["commandUpdates"].as_array().unwrap(), &later[3..]);
    browser.close().await;
}

#[tokio::test]
async fn command_stream_buffers_partial_secrets_and_stops_on_interrupt_or_disconnect() {
    for disconnect in [false, true] {
        let project = Project::new();
        let browser = project.launch(&[]).await;
        let prompt = if disconnect {
            "disconnect checks"
        } else {
            "hold checks"
        };
        assert_eq!(browser.post("turn", prompt).await, StatusCode::ACCEPTED);
        if !disconnect {
            let running = browser
                .wait(|s| {
                    s["commands"][0]["output"]
                        .as_str()
                        .is_some_and(|s| s.contains("[REDACTED]"))
                })
                .await;
            assert_eq!(running["commands"][0]["status"], "running");
            assert_eq!(running["commands"][1]["output"], "starting tests\n");
            assert!(!running.to_string().contains("unfinished"));
            assert!(!running.to_string().contains("private"));
            assert_eq!(browser.post("stop", "").await, StatusCode::ACCEPTED);
        }
        let finished = browser
            .wait(|s| s["phase"] == if disconnect { "offline" } else { "idle" })
            .await;
        assert_eq!(finished["commands"].as_array().unwrap().len(), 2);
        for row in finished["commands"].as_array().unwrap() {
            assert_eq!(
                row["status"],
                if disconnect {
                    "disconnected"
                } else {
                    "interrupted"
                }
            );
            assert!(row["durationMs"].is_number());
        }
        assert!(
            finished["commands"][0]["output"]
                .as_str()
                .unwrap()
                .ends_with("unfinished")
        );
        assert!(!finished.to_string().contains("private"));
        browser.close().await;
    }
}

#[tokio::test]
async fn command_detail_modes_are_enforced_by_the_host_and_output_is_bounded() {
    for (mode, count) in [("off", 0), ("commands", 1), ("full", 1)] {
        let project = Project::new();
        let browser = project.launch(&["--command-details", mode]).await;
        assert_eq!(
            browser.post("turn", "large command").await,
            StatusCode::ACCEPTED
        );
        let state = browser.wait(|state| state["phase"] == "idle").await;
        assert_eq!(state["commandDetails"], mode);
        assert_eq!(state["commands"].as_array().unwrap().len(), count);
        assert_eq!(state.to_string().contains("printf large"), mode != "off");
        if mode == "full" {
            let output = state["commands"][0]["output"].as_str().unwrap();
            assert!(output.starts_with('雪') && output.len() <= 16 * 1024);
            assert_eq!(state["commands"][0]["truncated"], true);
        } else {
            // Query strings cannot elevate the host-selected detail level.
            let raw = browser
                .get("state?commandDetails=full")
                .await
                .text()
                .await
                .unwrap();
            assert!(!raw.contains('雪'));
            assert!(state["commands"][0]["output"].is_null());
        }
        browser.close().await;
    }
}

#[tokio::test]
async fn sandbox_denials_keep_only_published_lines_and_respect_output_visibility() {
    for mode in ["full", "commands", "off"] {
        let project = Project::new();
        let browser = project
            .launch(&[
                "--workspace-write",
                "--allow-network",
                "--command-details",
                mode,
            ])
            .await;
        assert_eq!(
            browser.post("turn", "configuration check").await,
            StatusCode::ACCEPTED
        );
        let snapshot = browser.wait(|s| s["phase"] == "idle").await;
        let rows = snapshot["commands"].as_array().unwrap();
        let text = snapshot.to_string();
        for secret in ["private-token", "private fragment", "/home/demo"] {
            assert!(!text.contains(secret));
        }
        if mode != "off" {
            assert_eq!(rows.len(), 3);
            assert!(rows[0]["command"].as_str().unwrap().contains(
                "cat [home]/.agents/skills/workflow-cli/references/commands.md; workflow --version;"
            ));
        } else {
            assert!(rows.is_empty());
        }
        if mode == "full" {
            assert_eq!(rows[0]["issue"], "readOnlyFilesystem");
            assert_eq!(
                rows[0]["output"],
                "workflow is [home]/go/bin/workflow\nAPI_TOKEN=[REDACTED]\nError: Read-only file system (os error 30)\n"
            );
            assert_eq!(rows[1]["issue"], "sandboxDenied");
            assert_eq!(rows[1]["output"], "Command denied by sandbox");
            assert!(rows[2].get("issue").is_none());
            assert_eq!(rows[2]["output"], "Error: no namespace selected");
        } else {
            assert!(
                rows.iter()
                    .all(|r| r.get("issue").is_none() && r["output"].is_null())
            );
            assert!(!text.contains("denied by sandbox"));
            assert!(!text.contains("Read-only file system"));
        }
        browser.close().await;
    }
}

#[tokio::test]
async fn sandbox_turn_error_uses_a_safe_message_and_allows_another_turn() {
    let project = Project::new();
    let browser = project.launch(&[]).await;
    assert_eq!(
        browser.post("turn", "sandbox failure").await,
        StatusCode::ACCEPTED
    );
    let snapshot = browser.wait(|s| s["phase"] == "idle").await;
    assert!(
        snapshot["error"]
            .as_str()
            .unwrap()
            .contains("sandbox error")
    );
    assert!(!snapshot.to_string().contains("private"));
    assert_eq!(browser.post("turn", "retry").await, StatusCode::ACCEPTED);
    let next = browser.wait(|s| s["phase"] == "idle").await;
    assert!(next["error"].is_null());
    browser.close().await;
}

#[tokio::test]
async fn successful_command_json_link_becomes_a_download_without_file_change() {
    let project = Project::new();
    fs::write(project.0.join("unrelated.json"), b"private unrelated JSON").unwrap();
    let browser = project.launch(&["--workspace-write"]).await;
    assert_eq!(
        browser.post("turn", "json link").await,
        StatusCode::ACCEPTED
    );
    let state = browser
        .wait(|state| {
            state["phase"] == "idle"
                && state["files"]
                    .as_array()
                    .is_some_and(|files| files.len() == 1)
        })
        .await;
    let disk = project.0.join(JSON_RELATIVE);
    let original = fs::read(&disk).unwrap();
    let original_text = String::from_utf8(original.clone()).unwrap();
    assert!(original_text.contains("900719925474099312345"));
    assert!(original_text.contains("中文结果 · 雪"));
    assert_eq!(state["commands"][0]["status"], "completed");
    assert_eq!(state["commands"][0]["exitCode"], 0);
    let file = &state["files"][0];
    assert_eq!(file["name"], "123456789_run_110687603.json");
    assert_eq!(file["origin"], "project");
    assert_eq!(file["kind"], "text");
    let url = file["url"].as_str().unwrap();
    assert!(url.starts_with("/s/") && url.len() >= "/s/".len() + 32);
    assert_eq!(file["id"], url.trim_start_matches("/s/"));
    assert!(!state.to_string().contains(disk.to_str().unwrap()));
    assert!(!state.to_string().contains("unrelated.json"));
    let answer = state["messages"].as_array().unwrap().last().unwrap();
    assert!(
        answer["html"]
            .as_str()
            .unwrap()
            .contains(&format!("href=\"{url}/download\""))
    );
    assert_eq!(answer["attachments"][0]["id"], file["id"]);
    assert_eq!(answer["attachments"][0]["link"], true);
    for action in ["preview", "source", "download"] {
        let response = browser.get(&format!("{url}/{action}")).await;
        assert_eq!(response.status(), StatusCode::OK);
        if action == "download" {
            assert!(
                response.headers()["content-disposition"]
                    .to_str()
                    .unwrap()
                    .contains("attachment")
            );
        } else {
            assert!(
                response.headers()["content-type"]
                    .to_str()
                    .unwrap()
                    .starts_with("text/plain")
            );
        }
        assert_eq!(
            response.bytes().await.unwrap().as_ref(),
            original.as_slice()
        );
    }

    let revised = "{\"id\":900719925474099312346,\"label\":\"更新 · 雪\"}\n";
    fs::write(&disk, revised.as_bytes()).unwrap();
    let updated = browser
        .wait(|value| value["files"][0]["version"] != file["version"])
        .await;
    assert_eq!(updated["files"][0]["url"], file["url"]);
    assert_eq!(
        browser
            .get(&format!("{url}/source"))
            .await
            .bytes()
            .await
            .unwrap()
            .as_ref(),
        revised.as_bytes()
    );
    fs::remove_file(disk).unwrap();
    browser
        .wait(|value| value["files"].as_array().is_some_and(Vec::is_empty))
        .await;
    assert_eq!(
        browser.get(&format!("{url}/download")).await.status(),
        StatusCode::NOT_FOUND
    );
    browser.close().await;
}

#[tokio::test]
async fn untimed_link_cannot_grant_access_to_an_unselected_project_file() {
    let project = Project::new();
    fs::write(project.0.join("history-json-link"), "").unwrap();
    let disk = project.0.join(JSON_RELATIVE);
    fs::create_dir_all(disk.parent().unwrap()).unwrap();
    let bytes = "{\"id\":900719925474099312345,\"label\":\"历史 · 雪\"}\n".as_bytes();
    fs::write(&disk, bytes).unwrap();
    fs::write(project.0.join("unrelated.json"), b"private unrelated JSON").unwrap();

    let first = project.launch(&["source-id"]).await;
    let state = first.state().await;
    assert!(state["files"].as_array().unwrap().is_empty());
    assert!(
        state["messages"][1]["text"]
            .as_str()
            .unwrap()
            .contains(JSON_RELATIVE)
    );
    assert!(
        state["messages"][1]["attachments"]
            .as_array()
            .is_none_or(Vec::is_empty)
    );
    assert!(
        !state["messages"][1]["html"]
            .as_str()
            .unwrap()
            .contains("/s/")
    );
    first.close().await;

    let second = project
        .launch(&["source-id", "--file", JSON_RELATIVE])
        .await;
    let state = second.state().await;
    assert_eq!(state["files"].as_array().unwrap().len(), 1);
    let file = &state["files"][0];
    assert_eq!(file["kind"], "text");
    assert_eq!(file["origin"], "project");
    let url = file["url"].as_str().unwrap();
    assert!(
        state["messages"][1]["html"]
            .as_str()
            .unwrap()
            .contains(&format!("href=\"{url}/download\""))
    );
    assert_eq!(state["messages"][1]["attachments"][0]["id"], file["id"]);
    assert_eq!(state["messages"][1]["attachments"][0]["link"], true);
    assert!(!state.to_string().contains("unrelated.json"));
    assert_eq!(
        second
            .get(&format!("{url}/download"))
            .await
            .bytes()
            .await
            .unwrap()
            .as_ref(),
        bytes
    );
    second.close().await;
}

#[tokio::test]
async fn completed_saved_turn_recovers_only_its_timed_json_artifact_without_file_flag() {
    let project = Project::new();
    fs::write(project.0.join("history-json-timed"), "").unwrap();
    let valid = project.0.join(JSON_RELATIVE);
    fs::create_dir_all(valid.parent().unwrap()).unwrap();
    let bytes = "{\"id\":900719925474099312345,\"label\":\"历史 · 雪\"}\n".as_bytes();
    fs::write(&valid, bytes).unwrap();
    fs::write(
        valid.parent().unwrap().join("old-result.json"),
        b"old private result",
    )
    .unwrap();
    fs::write(
        valid.parent().unwrap().join("later-result.json"),
        b"later private result",
    )
    .unwrap();
    fs::write(
        project.0.join("unrelated.json"),
        b"unrelated private result",
    )
    .unwrap();

    let browser = project.launch(&["source-id"]).await;
    let state = browser.state().await;
    assert_eq!(state["context"], "fork");
    assert_eq!(state["access"], "Read-only workspace");
    assert_eq!(state["files"].as_array().unwrap().len(), 1);
    let file = &state["files"][0];
    assert_eq!(file["name"], "123456789_run_110687603.json");
    assert_eq!(file["origin"], "project");
    assert_eq!(file["kind"], "text");
    let url = file["url"].as_str().unwrap();
    let message = &state["messages"][1];
    assert!(
        message["html"]
            .as_str()
            .unwrap()
            .contains(&format!("href=\"{url}/download\""))
    );
    assert_eq!(message["attachments"][0]["id"], file["id"]);
    assert_eq!(message["attachments"][0]["link"], true);
    assert!(
        !message["html"]
            .as_str()
            .unwrap()
            .contains("href=\"./tmp/case-rerun-20261230/old-result.json")
    );
    assert!(
        !message["html"]
            .as_str()
            .unwrap()
            .contains("href=\"./tmp/case-rerun-20261230/later-result.json")
    );
    assert_eq!(
        browser
            .get(&format!("{url}/source"))
            .await
            .bytes()
            .await
            .unwrap()
            .as_ref(),
        bytes
    );
    assert_eq!(
        browser
            .get(&format!("{url}/download"))
            .await
            .bytes()
            .await
            .unwrap()
            .as_ref(),
        bytes
    );
    assert!(!state.to_string().contains("old private result"));
    assert!(!state.to_string().contains("later private result"));
    assert!(!state.to_string().contains("unrelated private result"));
    browser.close().await;

    // A filename and timestamp match in an override directory is not proof
    // that the file came from the original conversation.
    let saved_dir = project.0.join("another-project");
    fs::create_dir(&saved_dir).unwrap();
    let overridden = project
        .launch_with_source(&["source-id", "-C", "."], Some(saved_dir.to_str().unwrap()))
        .await;
    let state = overridden.state().await;
    assert_eq!(state["workspaceSource"], "override");
    assert!(state["files"].as_array().unwrap().is_empty());
    assert!(
        !state["messages"][1]["html"]
            .as_str()
            .unwrap()
            .contains("/s/")
    );
    overridden.close().await;
}

#[tokio::test]
async fn prompts_read_only_answers_and_outside_links_cannot_share_project_files() {
    let project = Project::new();
    let disk = project.0.join(JSON_RELATIVE);
    fs::create_dir_all(disk.parent().unwrap()).unwrap();
    fs::write(&disk, b"private preexisting JSON").unwrap();
    let outside_name = format!(
        "{}-outside.json",
        project.0.file_name().unwrap().to_string_lossy()
    );
    let outside = project.0.parent().unwrap().join(&outside_name);
    fs::write(&outside, b"private outside JSON").unwrap();

    let browser = project.launch(&[]).await;
    for (index, prompt) in [
        format!("Please inspect [JSON](./{JSON_RELATIVE})"),
        "json link".to_owned(),
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(browser.post("turn", &prompt).await, StatusCode::ACCEPTED);
        let expected_messages = (index + 1) * 2;
        let state = browser
            .wait(|state| {
                state["phase"] == "idle"
                    && state["messages"]
                        .as_array()
                        .is_some_and(|messages| messages.len() == expected_messages)
            })
            .await;
        assert!(state["files"].as_array().unwrap().is_empty());
    }
    browser.close().await;

    let browser = project.launch(&["--workspace-write"]).await;
    assert_eq!(
        browser.post("turn", "json outside").await,
        StatusCode::ACCEPTED
    );
    let state = browser
        .wait(|state| {
            state["phase"] == "idle"
                && state["messages"]
                    .as_array()
                    .is_some_and(|messages| messages.len() == 2)
        })
        .await;
    assert!(state["files"].as_array().unwrap().is_empty());
    assert!(!state.to_string().contains("private outside JSON"));
    browser.close().await;
    fs::remove_file(outside).unwrap();
}
