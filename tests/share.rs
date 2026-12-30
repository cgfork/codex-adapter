#![cfg(unix)]

use std::{
    fs,
    net::{Ipv4Addr, TcpListener, TcpStream},
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    process::{Output, Stdio},
    time::Duration,
};

use reqwest::{Client, StatusCode, Url};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::{Child, Command},
    time::timeout,
};

const LIMIT: Duration = Duration::from_secs(8);

const CODEX: &str = r#"#!/usr/bin/python3
import json, sys
from pathlib import Path
assert sys.argv[1:] == ["app-server"]
items = [
    {"type":"userMessage","content":[{"type":"text","text":"Prompt <img> 雪"},{"type":"localImage","path":"private.png"}]},
    {"type":"commandExecution","aggregatedOutput":"private terminal output"},
    {"type":"fileChange","changes":[{"path":"private file"}]},
    {"type":"agentMessage","phase":"commentary","text":"private progress"},
    {"type":"reasoning","text":"private reasoning"},
    {"type":"agentMessage","phase":"final_answer","text":"**Final reply** <script>bad()</script>"},
]
for line in sys.stdin:
    request = json.loads(line)
    method, params = request["method"], request.get("params", {})
    if method == "initialized":
        continue
    if method == "initialize":
        result = {}
    elif method == "thread/list":
        assert "appServer" in params["sourceKinds"]
        label = "Archived thread" if params["archived"] else "Current thread"
        result = {"data":[{"id":"session-id", "name":label}]}
    elif method == "thread/read":
        if params["threadId"] != "session-id":
            print(json.dumps({"id":request["id"],"error":{"code":-32600,"message":"private error detail"}}), flush=True)
            continue
        result = {"thread":{"id":"session-id","historyMode":"legacy","cwd":"private path",
                  "turns":[{"items":items}] if params["includeTurns"] else []}}
    else:
        raise AssertionError("unexpected method: " + method)
    print(json.dumps({"id":request["id"],"result":result}), flush=True)
Path("codex-stopped").touch()
"#;

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let root =
            std::env::temp_dir().join(format!("codebridge-share-{}", getrandom::u64().unwrap()));
        fs::create_dir(&root).unwrap();
        let path = root.join("codex");
        fs::write(&path, CODEX).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        Self(root)
    }

    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_codebridge"));
        command
            .env_clear()
            .env("PATH", &self.0)
            .current_dir(&self.0)
            .kill_on_drop(true)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .arg("share");
        command
    }

    async fn launch(&self, args: &[&str]) -> (Child, Url) {
        let mut child = self.command().arg("session-id").args(args).spawn().unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let Some(line) = timeout(LIMIT, lines.next_line()).await.unwrap().unwrap() else {
            let output = finish(child).await;
            panic!("no share URL: {}", String::from_utf8_lossy(&output.stderr));
        };
        let url = Url::parse(&line).unwrap();
        let token = url.path().strip_prefix("/s/").unwrap();
        assert_eq!(token.len(), 32);
        assert!(token.bytes().all(|c| c.is_ascii_hexdigit()));
        assert!(self.0.join("codex-stopped").exists());
        (child, url)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn client() -> Client {
    Client::builder().no_proxy().timeout(LIMIT).build().unwrap()
}

fn assert_listener(port: u16, public: bool) {
    // Check another local address without depending on an external network.
    // Some systems only configure 127.0.0.1 on their loopback interface.
    let other = Ipv4Addr::new(127, 0, 0, 2);
    if TcpListener::bind((other, 0)).is_ok() {
        let address = (other, port).into();
        assert_eq!(TcpStream::connect_timeout(&address, LIMIT).is_ok(), public);
    }
}

async fn finish(child: Child) -> Output {
    timeout(LIMIT, child.wait_with_output())
        .await
        .unwrap()
        .unwrap()
}

async fn interrupt(child: Child) {
    stop(child, "-INT").await;
}

async fn stop(child: Child, signal: &str) {
    let status = Command::new("/bin/kill")
        .args([signal, &child.id().unwrap().to_string()])
        .status()
        .await
        .unwrap();
    assert!(status.success());
    let output = finish(child).await;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8(output.stderr).unwrap();
    for text in ["/s/", "Prompt", "Final reply", "private"] {
        assert!(!stderr.contains(text), "sensitive diagnostics: {stderr}");
    }
}

#[tokio::test]
async fn list_is_local_and_includes_archived_sessions_on_request() {
    let fixture = Fixture::new();
    for (args, expected) in [
        (&["--list"][..], "Current thread"),
        (&["--list", "--archived"][..], "Archived thread"),
    ] {
        let output = finish(fixture.command().args(args).spawn().unwrap()).await;
        assert!(output.status.success());
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            format!("session-id\t{expected}\n")
        );
    }
}

#[tokio::test]
async fn preview_exposes_only_the_single_read_only_snapshot_and_revokes_on_shutdown() {
    let fixture = Fixture::new();
    let (child, url) = fixture.launch(&[]).await;
    assert_eq!(url.host_str(), Some("127.0.0.1"));
    let http = client();
    let response = http.get(url.clone()).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let headers = response.headers();
    assert_eq!(headers["content-type"], "text/html; charset=utf-8");
    assert_eq!(headers["cache-control"], "private, no-store");
    assert_eq!(headers["referrer-policy"], "no-referrer");
    assert!(
        headers["content-security-policy"]
            .to_str()
            .unwrap()
            .contains("default-src 'none'")
    );
    assert!(
        headers["x-robots-tag"]
            .to_str()
            .unwrap()
            .contains("noindex")
    );
    let html = response.text().await.unwrap();
    assert!(html.contains("Prompt &lt;img&gt; 雪"));
    assert!(html.contains("<strong>Final reply</strong>"));
    for omitted in [
        "session-id",
        "private.png",
        "private terminal",
        "private file",
        "private progress",
        "private reasoning",
        "private path",
        "<script>",
    ] {
        assert!(!html.contains(omitted), "unexpected content {omitted}");
    }
    for path in [
        "/",
        "/s/wrong",
        "/s/session-id",
        "/sessions",
        "/codex",
        "/api",
        "/.env",
    ] {
        let response = http.get(url.join(path).unwrap()).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert!(!response.text().await.unwrap().contains("Prompt"));
    }
    let head = http.head(url.clone()).send().await.unwrap();
    assert_eq!(head.status(), StatusCode::OK);
    assert!(head.bytes().await.unwrap().is_empty());
    assert_eq!(
        http.post(url.clone()).send().await.unwrap().status(),
        StatusCode::METHOD_NOT_ALLOWED
    );
    assert_eq!(
        http.get(url.clone())
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap(),
        html
    );
    interrupt(child).await;
    assert!(client().get(url.clone()).send().await.is_err());
    let (new_child, new_url) = fixture.launch(&[]).await;
    assert_ne!(url.path(), new_url.path());
    interrupt(new_child).await;
}

#[tokio::test]
async fn custom_https_origin_uses_known_port_and_expires() {
    let fixture = Fixture::new();
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let (child, url) = fixture
        .launch(&[
            "--base-url",
            "https://share.example.org/",
            "--port",
            &port.to_string(),
            "--expires-in",
            "1",
        ])
        .await;
    assert_eq!(
        url.origin().ascii_serialization(),
        "https://share.example.org"
    );
    assert_listener(port, false);
    let local = format!("http://127.0.0.1:{port}{}", url.path());
    assert!(
        client()
            .get(&local)
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );
    assert!(finish(child).await.status.success());
    assert!(client().get(&local).send().await.is_err());
}

#[tokio::test]
async fn public_link_serves_directly_on_an_ipv4_listener_and_stops_on_sigterm() {
    let fixture = Fixture::new();
    let port = TcpListener::bind("0.0.0.0:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let (child, url) = fixture
        .launch(&["--public", "--port", &port.to_string()])
        .await;
    assert_eq!(url.scheme(), "http");
    assert_eq!(url.port(), Some(port));
    let advertised_ip: Ipv4Addr = url.host_str().unwrap().parse().unwrap();
    assert_ne!(advertised_ip, Ipv4Addr::UNSPECIFIED);
    assert_listener(port, true);
    let local = format!("http://127.0.0.1:{port}{}", url.path());
    let response = client().get(&local).send().await.unwrap();
    assert!(response.text().await.unwrap().contains("Final reply"));
    stop(child, "-TERM").await;
    assert!(client().get(&local).send().await.is_err());
}

#[tokio::test]
async fn preview_uses_loopback_only_even_with_a_custom_port() {
    let fixture = Fixture::new();
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let (child, url) = fixture.launch(&["--port", &port.to_string()]).await;
    assert_eq!(url.host_str(), Some("127.0.0.1"));
    assert_eq!(url.port(), Some(port));
    assert_listener(port, false);
    interrupt(child).await;
}

#[tokio::test]
async fn public_advertise_ip_changes_only_the_link_host() {
    let fixture = Fixture::new();
    let (child, url) = fixture
        .launch(&["--public", "--advertise-ip", "192.0.2.10"])
        .await;
    assert_eq!(url.host_str(), Some("192.0.2.10"));
    assert_eq!(url.scheme(), "http");
    let port = url.port().unwrap();
    assert_listener(port, true);
    let local = format!("http://127.0.0.1:{port}{}", url.path());
    assert_eq!(
        client().get(local).send().await.unwrap().status(),
        StatusCode::OK
    );
    interrupt(child).await;
}

#[tokio::test]
async fn failed_session_never_prints_a_public_link() {
    let fixture = Fixture::new();
    let output = finish(
        fixture
            .command()
            .args(["missing", "--public"])
            .spawn()
            .unwrap(),
    )
    .await;
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(!String::from_utf8_lossy(&output.stderr).contains("private error detail"));
}

#[tokio::test]
async fn occupied_public_port_fails_without_printing_a_link() {
    let fixture = Fixture::new();
    let occupied = TcpListener::bind("0.0.0.0:0").unwrap();
    let port = occupied.local_addr().unwrap().port();
    let output = finish(
        fixture
            .command()
            .args(["session-id", "--public", "--port", &port.to_string()])
            .spawn()
            .unwrap(),
    )
    .await;
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(!String::from_utf8_lossy(&output.stderr).contains("session-id"));
}
