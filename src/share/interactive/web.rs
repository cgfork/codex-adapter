use std::time::Duration;

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware,
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::json;
use tokio::{sync::mpsc, time::timeout};

use super::{Action, Message, Phase, Workspace};

const HTML: &str = include_str!("../../../ui/index.html");
const CSS: &str = include_str!("../../../ui/styles.css");
const JS: &str = include_str!("../../../ui/app.js");
const APP_POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'self'; frame-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

#[derive(Clone)]
struct Web {
    workspace: Workspace,
    send: mpsc::Sender<Action>,
    proxy_origin: Option<String>,
}

pub(super) fn router(
    path: &str,
    workspace: Workspace,
    send: mpsc::Sender<Action>,
    proxy_origin: Option<String>,
) -> Router {
    let directory = Redirect::temporary(path);
    Router::new()
        .route(path.trim_end_matches('/'), get(async move || directory))
        .route(path, get(async || Html(HTML)))
        .route(
            &format!("{path}styles.css"),
            get(async || ([(header::CONTENT_TYPE, "text/css; charset=utf-8")], CSS)),
        )
        .route(
            &format!("{path}app.js"),
            get(async || {
                (
                    [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
                    JS,
                )
            }),
        )
        .route(&format!("{path}state"), get(state))
        .route(&format!("{path}turn"), post(turn))
        .route(&format!("{path}stop"), post(stop))
        // Each file has a separate random URL. A sandboxed HTML document
        // must never learn the capability granting control of the chat.
        .route("/s/{token}/{action}", get(file))
        .layer(DefaultBodyLimit::max(64 * 1024))
        .layer(middleware::map_response(headers))
        .with_state(Web {
            workspace,
            send,
            proxy_origin,
        })
}

async fn headers(mut response: Response) -> Response {
    let headers = response.headers_mut();
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        "x-robots-tag",
        HeaderValue::from_static("noindex, nofollow, noarchive"),
    );
    // A file preview supplies a different, sandboxed policy.
    headers
        .entry(header::CONTENT_SECURITY_POLICY)
        .or_insert(HeaderValue::from_static(APP_POLICY));
    response
}

#[derive(Deserialize)]
struct Poll {
    after: Option<u64>,
    from: Option<usize>,
}

async fn state(State(web): State<Web>, Query(poll): Query<Poll>) -> Response {
    let mut view = web.workspace.view.subscribe();
    let current = view.borrow_and_update().revision;
    if poll.after == Some(current) {
        if timeout(Duration::from_secs(18), view.changed())
            .await
            .is_err()
        {
            return StatusCode::NO_CONTENT.into_response();
        }
        // Batch adjacent token deltas into a single browser update.
        tokio::time::sleep(Duration::from_millis(35)).await;
    }
    let view = view.borrow();
    // Only the most recent message can be in progress. Clients re-fetch
    // that tail instead of transferring large saved sessions on every token.
    let offset = poll
        .from
        .unwrap_or(0)
        .min(view.messages.len().saturating_sub(1));
    let mut state = json!({
        "revision": view.revision,
        "phase": view.phase,
        "status": view.status,
        "model": view.model,
        "access": view.access,
        "context": view.context,
        "workspaceSource": view.workspace_source,
        "network": view.network,
        "commandDetails": view.command_details,
        "error": view.error,
        "offset": offset,
        "messages": &view.messages[offset..],
        "files": view.files,
    });
    // Several commands can stream concurrently. Send only rows changed
    // since this viewer's last revision, including a lower bound for eviction.
    let after = poll.after.filter(|revision| *revision <= view.revision);
    let first_id = view.commands.first().map(|row| row.id);
    let commands: Vec<_> = view
        .commands
        .iter()
        .filter(|row| after.is_none_or(|revision| row.changed_at > revision))
        .cloned()
        .collect();
    drop(view);
    if after.is_none() || !commands.is_empty() {
        let field = if after.is_some() {
            state["firstCommandId"] = json!(first_id);
            "commandUpdates"
        } else {
            "commands"
        };
        state[field] =
            serde_json::Value::Array(commands.iter().map(|row| json!(row.as_ref())).collect());
    }
    Json(state).into_response()
}

async fn file(State(web): State<Web>, Path((token, action)): Path<(String, String)>) -> Response {
    web.workspace.files.lock().await.response(&token, &action)
}

async fn turn(State(web): State<Web>, headers: HeaderMap, prompt: String) -> Response {
    if prompt.trim().is_empty() {
        return (StatusCode::BAD_REQUEST, "Enter a message.").into_response();
    }
    web.submit(&headers, Action::Prompt(prompt))
}

async fn stop(State(web): State<Web>, headers: HeaderMap) -> Response {
    web.submit(&headers, Action::Stop)
}

impl Web {
    fn same_origin(&self, headers: &HeaderMap) -> bool {
        // HTML forms cannot supply this header. There is no CORS preflight
        // handler, so a third-party page cannot make this request either.
        if headers.get("x-codebridge").is_none_or(|value| value != "1")
            || headers
                .get("sec-fetch-site")
                .is_some_and(|value| value != "same-origin")
        {
            return false;
        }
        let Some(origin) = headers.get(header::ORIGIN) else {
            return true;
        };
        if let Some(proxy) = &self.proxy_origin {
            return origin == proxy.as_str();
        }
        headers
            .get(header::HOST)
            .and_then(|host| host.to_str().ok())
            .is_some_and(|host| origin == format!("http://{host}").as_str())
    }

    fn submit(&self, headers: &HeaderMap, action: Action) -> Response {
        if !self.same_origin(headers) {
            return (
                StatusCode::FORBIDDEN,
                "Open the interactive link to use this control.",
            )
                .into_response();
        }
        let mut result = (StatusCode::ACCEPTED, "");
        self.workspace.view.send_if_modified(|view| {
            let (phase, status, prompt) = match (&action, view.phase) {
                (Action::Prompt(text), Phase::Idle) => {
                    (Phase::Running, "Working", Some(text.clone()))
                }
                (Action::Stop, Phase::Running) => (Phase::Stopping, "Stopping", None),
                (_, Phase::Offline) => {
                    result = (StatusCode::SERVICE_UNAVAILABLE, "Codex is disconnected.");
                    return false;
                }
                (Action::Prompt(_), _) => {
                    result = (StatusCode::CONFLICT, "A turn is already running.");
                    return false;
                }
                (Action::Stop, _) => {
                    result = (StatusCode::CONFLICT, "There is no running turn to stop.");
                    return false;
                }
            };
            if self.send.try_send(action).is_err() {
                result = (
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Codex is unavailable. Please retry.",
                );
                return false;
            }
            if let Some(text) = prompt {
                view.messages.push(Message::new("user", text));
            }
            view.phase = phase;
            view.status = status.to_owned();
            view.error = None;
            view.revision += 1;
            true
        });
        result.into_response()
    }
}
