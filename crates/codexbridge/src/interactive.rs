use std::{io, path::PathBuf};

use codebridge_core::TurnStatus;
use serde_json::{Value, json};

use crate::{AppServer, AppServerError, BridgeResult, Codex, history::visible_agent_message};

const PREVIEW_INSTRUCTIONS: &str = "This chat has a file preview. When asked to create or update a file, \
    provide a complete file for the viewer. For a browser-only file, use a fenced Markdown code block \
    with a language and filename on the opening line, for example ```html filename=index.html, \
    ```json filename=report.json or ```markdown filename=README.md. Use a simple filename without \
    directories. On later edits, reuse that name and include the entire updated file. For HTML \
    previews, inline all CSS, JavaScript and other resources so the page works by itself.";
const WRITE_INSTRUCTIONS: &str = "Save requested files inside the working directory. Use apply_patch for edits. \
    Include a relative Markdown download link in the final answer for each file you generated for \
    the recipient, including exports written by commands, e.g. [Download JSON](./tmp/report.json). \
    Only link files intended for the recipient. If you cannot save a requested file, \
    explain that it was not saved and provide the browser-only version instead.";

/// Host-selected permissions for a shared chat. An existing thread's permissions
/// must not silently transfer to everyone who receives the link.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InteractivePermissions {
    pub workspace_write: bool,
    pub allow_network: bool,
}

// Preserve the original write-only toggle for library callers.
impl From<bool> for InteractivePermissions {
    fn from(workspace_write: bool) -> Self {
        Self {
            workspace_write,
            allow_network: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InteractiveThread {
    pub id: String,
    pub model: String,
}

// Associate deltas only with a visible start of the correct kind. Keep a
// suppressed start private even if the final notification omits that flag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ItemKind {
    AgentMessage,
    Command,
    Suppressed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InteractiveEvent {
    Delta {
        thread_id: String,
        turn_id: String,
        item_id: String,
        text: String,
    },
    Message {
        thread_id: String,
        turn_id: String,
        item_id: String,
        text: String,
    },
    Command {
        thread_id: String,
        turn_id: String,
        item_id: String,
        command: Option<String>,
        cwd: Option<PathBuf>,
        status: String,
        output: Option<String>,
        exit_code: Option<i32>,
        duration_ms: Option<u64>,
    },
    CommandOutput {
        thread_id: String,
        turn_id: String,
        item_id: String,
        delta: String,
    },
    Files {
        thread_id: String,
        turn_id: String,
        paths: Vec<PathBuf>,
    },
    Status {
        thread_id: String,
        turn_id: String,
        text: String,
    },
    Completed {
        thread_id: String,
        turn_id: String,
        status: TurnStatus,
        sandbox_error: bool,
    },
    Request {
        id: Value,
        method: String,
    },
}

impl AppServer {
    pub async fn interactive_thread(
        &mut self,
        codex: &Codex,
        source: Option<&str>,
        permissions: impl Into<InteractivePermissions>,
    ) -> BridgeResult<InteractiveThread> {
        let InteractivePermissions {
            workspace_write,
            allow_network,
        } = permissions.into();
        let (method, mut params) = if let Some(source) = source {
            if source.trim().is_empty() {
                return Err(invalid("thread/fork", "source thread ID is empty"));
            }
            // excludeTurns reduces the RPC response, not the copied history.
            // The transcript has already been loaded with thread/read.
            (
                "thread/fork",
                json!({ "threadId": source, "excludeTurns": true, "ephemeral": false }),
            )
        } else {
            ("thread/start", json!({ "ephemeral": false }))
        };
        params["cwd"] = json!(codex.working_directory());
        params["approvalPolicy"] = json!("never");
        params["sandbox"] = json!(if workspace_write {
            "workspace-write"
        } else {
            "read-only"
        });
        let mode = if workspace_write {
            WRITE_INSTRUCTIONS
        } else {
            "This workspace is read-only. Provide requested files as browser-only files in your final answer."
        };
        params["developerInstructions"] = json!(format!("{PREVIEW_INSTRUCTIONS} {mode}"));
        if workspace_write {
            params["config"] = json!({ "sandbox_workspace_write": {
                "network_access": allow_network,
                "writable_roots": [],
                "exclude_slash_tmp": true,
                "exclude_tmpdir_env_var": true
            }});
        }
        let response = self
            .request(method, params)
            .await
            .map_err(|error| safe_rpc_error(error, method))?;
        let id = response
            .pointer("/thread/id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .ok_or_else(|| invalid(method, "response has no thread ID"))?;
        if source == Some(id) {
            return Err(invalid(method, "fork returned the source thread ID"));
        }
        let model = response
            .get("model")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid(method, "response has no model"))?;
        Ok(InteractiveThread {
            id: id.to_owned(),
            model: model.to_owned(),
        })
    }

    pub async fn interactive_turn(
        &mut self,
        codex: &Codex,
        thread_id: &str,
        prompt: &str,
        permissions: impl Into<InteractivePermissions>,
    ) -> BridgeResult<String> {
        let InteractivePermissions {
            workspace_write,
            allow_network,
        } = permissions.into();
        if thread_id.trim().is_empty() || prompt.trim().is_empty() {
            return Err(invalid(
                "turn/start",
                "thread ID and prompt must be nonempty",
            ));
        }
        let sandbox_policy = if workspace_write {
            json!({ "type": "workspaceWrite", "writableRoots": [], "networkAccess": allow_network,
                "excludeSlashTmp": true, "excludeTmpdirEnvVar": true })
        } else {
            json!({ "type": "readOnly", "networkAccess": allow_network })
        };
        let response = self
            .request(
                "turn/start",
                json!({
                    "threadId": thread_id,
                    "input": [{ "type": "text", "text": prompt }],
                    "cwd": codex.working_directory(),
                    "approvalPolicy": "never",
                    "sandboxPolicy": sandbox_policy
                }),
            )
            .await
            .map_err(|error| safe_rpc_error(error, "turn/start"))?;
        response
            .pointer("/turn/id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| invalid("turn/start", "response has no turn ID"))
    }

    pub async fn next_interactive_event(&mut self) -> BridgeResult<Option<InteractiveEvent>> {
        loop {
            let Some(event) = self.next_event().await? else {
                return Ok(None);
            };
            if let (Some(id), Some(method)) =
                (event.get("id"), event.get("method").and_then(Value::as_str))
            {
                return Ok(Some(InteractiveEvent::Request {
                    id: id.clone(),
                    method: method.to_owned(),
                }));
            }
            let Some(method) = event.get("method").and_then(Value::as_str) else {
                continue;
            };
            let params = event.get("params").unwrap_or(&Value::Null);
            let Some(thread_id) = params.get("threadId").and_then(Value::as_str) else {
                continue;
            };
            let turn_id = params
                .get("turnId")
                .and_then(Value::as_str)
                .or_else(|| params.pointer("/turn/id").and_then(Value::as_str));
            let Some(turn_id) = turn_id else { continue };
            let (thread_id, turn_id) = (thread_id.to_owned(), turn_id.to_owned());
            let result = match method {
                "item/started" => {
                    let item = params.get("item").unwrap_or(&Value::Null);
                    let item_id = item.get("id").and_then(Value::as_str);
                    if item.get("type").and_then(Value::as_str) == Some("commandExecution") {
                        let id = item_id.unwrap_or_default();
                        if suppressed(item) {
                            if !id.is_empty() {
                                self.interactive_items.insert(
                                    (thread_id, turn_id, id.to_owned()),
                                    ItemKind::Suppressed,
                                );
                            }
                            None
                        } else if let Some(command) =
                            command_event(item, &thread_id, &turn_id, id, true)
                        {
                            self.interactive_items
                                .insert((thread_id, turn_id, id.to_owned()), ItemKind::Command);
                            Some(command)
                        } else {
                            Some(command_progress(thread_id, turn_id))
                        }
                    } else if item.get("type").and_then(Value::as_str) == Some("agentMessage") {
                        if visible_agent_message(item) {
                            if let Some(item_id) = item_id {
                                self.interactive_items.insert(
                                    (thread_id.clone(), turn_id.clone(), item_id.to_owned()),
                                    ItemKind::AgentMessage,
                                );
                            }
                            None
                        } else if item.get("phase").and_then(Value::as_str) == Some("commentary") {
                            Some(InteractiveEvent::Status {
                                thread_id,
                                turn_id,
                                text: "Working".into(),
                            })
                        } else {
                            None
                        }
                    } else {
                        item_status(item).map(|text| InteractiveEvent::Status {
                            thread_id,
                            turn_id,
                            text: text.into(),
                        })
                    }
                }
                "item/agentMessage/delta" | "item/commandExecution/outputDelta" => {
                    let Some(item_id) = params.get("itemId").and_then(Value::as_str) else {
                        continue;
                    };
                    let Some(delta) = params
                        .get("delta")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    else {
                        continue;
                    };
                    let key = (thread_id.clone(), turn_id.clone(), item_id.to_owned());
                    match (method, self.interactive_items.get(&key)) {
                        ("item/agentMessage/delta", Some(ItemKind::AgentMessage)) => {
                            Some(InteractiveEvent::Delta {
                                thread_id,
                                turn_id,
                                item_id: key.2,
                                text: delta.to_owned(),
                            })
                        }
                        ("item/commandExecution/outputDelta", Some(ItemKind::Command)) => {
                            Some(InteractiveEvent::CommandOutput {
                                thread_id,
                                turn_id,
                                item_id: key.2,
                                delta: delta.to_owned(),
                            })
                        }
                        _ => None,
                    }
                }
                "item/completed" => {
                    let item = params.get("item").unwrap_or(&Value::Null);
                    let item_id = item.get("id").and_then(Value::as_str).unwrap_or_default();
                    let started = self.interactive_items.remove(&(
                        thread_id.clone(),
                        turn_id.clone(),
                        item_id.to_owned(),
                    ));
                    if started == Some(ItemKind::Suppressed) {
                        continue;
                    }
                    match item.get("type").and_then(Value::as_str) {
                        Some("commandExecution") if !suppressed(item) => {
                            command_event(item, &thread_id, &turn_id, item_id, false)
                                .or_else(|| Some(command_progress(thread_id, turn_id)))
                        }
                        Some("commandExecution") => None,
                        Some("agentMessage") if visible_agent_message(item) => item
                            .get("text")
                            .and_then(Value::as_str)
                            .filter(|text| !text.trim().is_empty())
                            .map(|text| InteractiveEvent::Message {
                                thread_id,
                                turn_id,
                                item_id: item_id.to_owned(),
                                text: text.to_owned(),
                            }),
                        Some("agentMessage")
                            if item.get("phase").and_then(Value::as_str) == Some("commentary") =>
                        {
                            Some(InteractiveEvent::Status {
                                thread_id,
                                turn_id,
                                text: "Working".into(),
                            })
                        }
                        Some("fileChange") => {
                            let mut paths = Vec::new();
                            if let Some(changes) = item.get("changes").and_then(Value::as_array) {
                                for change in changes {
                                    for path in
                                        [change.get("path"), change.pointer("/kind/move_path")]
                                    {
                                        if let Some(path) = path
                                            .and_then(Value::as_str)
                                            .filter(|path| !path.is_empty())
                                        {
                                            let path = PathBuf::from(path);
                                            if !paths.contains(&path) {
                                                paths.push(path);
                                            }
                                        }
                                    }
                                }
                            }
                            if paths.is_empty() {
                                None
                            } else {
                                Some(InteractiveEvent::Files {
                                    thread_id,
                                    turn_id,
                                    paths,
                                })
                            }
                        }
                        _ => item_status(item).map(|text| InteractiveEvent::Status {
                            thread_id,
                            turn_id,
                            text: text.into(),
                        }),
                    }
                }
                "turn/started" => Some(InteractiveEvent::Status {
                    thread_id,
                    turn_id,
                    text: "Working".into(),
                }),
                "turn/plan/updated" => Some(InteractiveEvent::Status {
                    thread_id,
                    turn_id,
                    text: "Planning".into(),
                }),
                "turn/completed" => {
                    self.interactive_items
                        .retain(|(thread, turn, _), _| thread != &thread_id || turn != &turn_id);
                    let status = match params.pointer("/turn/status").and_then(Value::as_str) {
                        Some("completed") => TurnStatus::Completed,
                        Some("interrupted") => TurnStatus::Interrupted,
                        Some("failed") => TurnStatus::Failed,
                        _ => {
                            return Err(invalid(
                                "turn/completed",
                                "response has invalid turn status",
                            ));
                        }
                    };
                    Some(InteractiveEvent::Completed {
                        thread_id,
                        turn_id,
                        status,
                        // Do not forward arbitrary server messages or local paths.
                        sandbox_error: params
                            .pointer("/turn/error/codexErrorInfo")
                            .and_then(Value::as_str)
                            == Some("sandboxError"),
                    })
                }
                _ => None,
            };
            if result.is_some() {
                return Ok(result);
            }
        }
    }
}

fn command_progress(thread_id: String, turn_id: String) -> InteractiveEvent {
    InteractiveEvent::Status {
        thread_id,
        turn_id,
        text: "Running a command".into(),
    }
}

fn command_event(
    item: &Value,
    thread_id: &str,
    turn_id: &str,
    item_id: &str,
    started: bool,
) -> Option<InteractiveEvent> {
    if item_id.is_empty() {
        return None;
    }
    let exit_code = item
        .get("exitCode")
        .and_then(Value::as_i64)
        .and_then(|code| i32::try_from(code).ok());
    let status = match item.get("status") {
        Some(Value::String(status)) => match status.as_str() {
            "inProgress" => "running",
            "completed" => "completed",
            "failed" => "failed",
            "declined" => "declined",
            "interrupted" => "interrupted",
            _ => return None,
        },
        None | Some(Value::Null) => {
            if started {
                "running"
            } else {
                "completed"
            }
        }
        _ => return None,
    };
    let status = if status == "completed" && exit_code.is_some_and(|code| code != 0) {
        "failed"
    } else {
        status
    };
    Some(InteractiveEvent::Command {
        thread_id: thread_id.to_owned(),
        turn_id: turn_id.to_owned(),
        item_id: item_id.to_owned(),
        command: item
            .get("command")
            .and_then(Value::as_str)
            .map(str::to_owned),
        cwd: item
            .get("cwd")
            .and_then(Value::as_str)
            .filter(|cwd| !cwd.is_empty())
            .map(PathBuf::from),
        status: status.to_owned(),
        output: item
            .get("aggregatedOutput")
            .and_then(Value::as_str)
            .map(str::to_owned),
        exit_code,
        duration_ms: item.get("durationMs").and_then(Value::as_u64),
    })
}

fn suppressed(item: &Value) -> bool {
    item.get("hidden").and_then(Value::as_bool) == Some(true)
        || item.get("moderated").and_then(Value::as_bool) == Some(true)
        || item
            .pointer("/moderation/moderated")
            .and_then(Value::as_bool)
            == Some(true)
        || matches!(
            item.pointer("/moderation/display/mode")
                .and_then(Value::as_str),
            Some("hide" | "block")
        )
}

fn item_status(item: &Value) -> Option<&'static str> {
    match item.get("type").and_then(Value::as_str) {
        Some("fileChange") => Some("Editing files"),
        Some("webSearch") => Some("Searching"),
        Some("mcpToolCall" | "dynamicToolCall") => Some("Using a tool"),
        _ => None,
    }
}

fn invalid(method: &str, message: &'static str) -> codebridge_core::BridgeError {
    AppServerError::InvalidResponse {
        method: method.to_owned(),
        message,
    }
    .into()
}

fn safe_rpc_error(
    error: codebridge_core::BridgeError,
    method: &str,
) -> codebridge_core::BridgeError {
    if let Some(AppServerError::Rpc { error: rpc, .. }) = error.downcast_ref::<AppServerError>() {
        let message = match rpc.get("code").and_then(Value::as_i64) {
            Some(code) => format!("{method} failed (RPC code {code})"),
            None => format!("{method} failed"),
        };
        return io::Error::other(message).into();
    }
    error
}
