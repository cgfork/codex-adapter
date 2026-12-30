use std::{
    collections::{HashMap, HashSet},
    io,
    ops::Range,
    path::PathBuf,
    time::{Duration, SystemTime},
};

use codebridge_core::BridgeError;
use serde_json::{Value, json};

use crate::{AppServer, AppServerError, BridgeResult};

/// A text message visible in a conversation, without its raw Codex metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionMessage {
    User(String),
    Assistant(String),
}

/// A shared message with an optional creation window for linked files.
/// Only visible assistant messages from completed turns receive a window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimedMessage {
    pub message: SessionMessage,
    pub turn_window: Option<Range<SystemTime>>,
}

/// A local selection hint. Neither field belongs in the shared page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedSession {
    pub id: String,
    pub label: String,
}

impl AppServer {
    /// Read visible history with conservative creation windows for completed turns.
    pub async fn read_session_with_turns(
        &mut self,
        thread_id: &str,
    ) -> BridgeResult<(Vec<TimedMessage>, Option<PathBuf>)> {
        self.read_history(thread_id, true).await
    }

    /// Read an existing thread without resuming it or starting a turn.
    pub async fn read_session(&mut self, thread_id: &str) -> BridgeResult<Vec<SessionMessage>> {
        self.read_session_with_cwd(thread_id)
            .await
            .map(|(messages, _)| messages)
    }

    /// Read shareable text and the saved working directory of an existing thread.
    pub async fn read_session_with_cwd(
        &mut self,
        thread_id: &str,
    ) -> BridgeResult<(Vec<SessionMessage>, Option<PathBuf>)> {
        self.read_history(thread_id, false)
            .await
            .map(|(messages, cwd)| (messages.into_iter().map(|item| item.message).collect(), cwd))
    }

    async fn read_history(
        &mut self,
        thread_id: &str,
        timed: bool,
    ) -> BridgeResult<(Vec<TimedMessage>, Option<PathBuf>)> {
        if thread_id.trim().is_empty() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "empty session ID").into());
        }
        let thread = self.read_thread(thread_id, false).await?;
        let cwd = thread_cwd(&thread);
        // Legacy rollouts reject thread/items/list. Conversely, requesting a
        // full thread is deprecated for paginated sessions and can be very large.
        let (messages, fallback_cwd) = if thread["historyMode"] == "paginated" {
            self.paged_history(thread_id, timed).await?
        } else {
            self.legacy_history(thread_id, timed).await?
        };
        if messages.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "saved session has no shareable messages",
            )
            .into());
        }
        Ok((messages, cwd.or(fallback_cwd)))
    }

    async fn read_thread(&mut self, thread_id: &str, include_turns: bool) -> BridgeResult<Value> {
        let mut response = self
            .request(
                "thread/read",
                json!({ "threadId": thread_id, "includeTurns": include_turns }),
            )
            .await
            .map_err(history_error)?;
        if response["thread"]["id"].as_str() != Some(thread_id) {
            return Err(invalid("thread/read", "missing or different thread ID"));
        }
        Ok(response["thread"].take())
    }

    async fn legacy_history(
        &mut self,
        thread_id: &str,
        timed: bool,
    ) -> BridgeResult<(Vec<TimedMessage>, Option<PathBuf>)> {
        const METHOD: &str = "thread/read";
        let thread = self.read_thread(thread_id, true).await?;
        let cwd = thread_cwd(&thread);
        let turns = thread["turns"]
            .as_array()
            .ok_or_else(|| invalid(METHOD, "response has no turns"))?;
        let mut messages = Vec::new();
        for turn in turns {
            let items = turn["items"]
                .as_array()
                .ok_or_else(|| invalid(METHOD, "turn has no items"))?;
            let window = (timed && turn["status"] == "completed")
                .then(|| time_range_seconds(&turn["startedAt"], &turn["completedAt"]))
                .flatten();
            for item in items {
                if let Some(message) = parse_item(item, METHOD)? {
                    let turn_window = matches!(message, SessionMessage::Assistant(_))
                        .then(|| window.clone())
                        .flatten();
                    messages.push(TimedMessage {
                        message,
                        turn_window,
                    });
                }
            }
        }
        Ok((messages, cwd))
    }

    async fn paged_history(
        &mut self,
        thread_id: &str,
        timed: bool,
    ) -> BridgeResult<(Vec<TimedMessage>, Option<PathBuf>)> {
        const METHOD: &str = "thread/items/list";
        let mut cursor = Cursor::default();
        let mut starts = HashMap::<String, u64>::new();
        let mut pending = Vec::new();
        loop {
            let response = self
                .request(
                    METHOD,
                    json!({ "threadId": thread_id, "sortDirection": "asc", "cursor": cursor.next }),
                )
                .await;
            let response = match response {
                Ok(value) => value,
                Err(error) if cursor.next.is_none() && rpc_code(&error) == Some(-32601) => {
                    return self.legacy_history(thread_id, timed).await;
                }
                Err(error) => return Err(history_error(error)),
            };
            for entry in data(&response, METHOD)? {
                // Older servers may omit turnId. Keep their visible text but
                // never infer file timing from an unscoped item.
                let same_thread = entry.get("threadId").is_none()
                    || entry["threadId"].as_str() == Some(thread_id);
                let turn_id = entry["turnId"]
                    .as_str()
                    .filter(|id| !id.is_empty())
                    .filter(|_| timed && same_thread);
                let item = entry
                    .get("item")
                    .ok_or_else(|| invalid(METHOD, "entry has no item"))?;
                if let Some(message) = parse_item(item, METHOD)? {
                    match message {
                        SessionMessage::User(_) => {
                            if let Some((turn_id, start)) =
                                turn_id.zip(item_time(entry, item, "startedAtMs"))
                            {
                                starts
                                    .entry(turn_id.to_owned())
                                    .and_modify(|current| *current = (*current).min(start))
                                    .or_insert(start);
                            }
                            pending.push((message, None, None));
                        }
                        SessionMessage::Assistant(_) => {
                            let end = timed
                                .then(|| item_time(entry, item, "completedAtMs"))
                                .flatten();
                            pending.push((message, turn_id.map(str::to_owned), end));
                        }
                    }
                }
            }
            if !cursor.advance(&response, METHOD)? {
                break;
            }
        }
        let completed = if starts.is_empty() {
            HashSet::new()
        } else {
            self.completed_turns(thread_id).await?
        };
        let messages = pending
            .into_iter()
            .map(|(message, turn_id, end)| {
                let turn_window = turn_id
                    .as_ref()
                    .filter(|id| completed.contains(*id))
                    .and_then(|id| starts.get(id))
                    .copied()
                    .zip(end)
                    .and_then(|(start, end)| time_range_millis(start, end));
                TimedMessage {
                    message,
                    turn_window,
                }
            })
            .collect();
        Ok((messages, None))
    }

    async fn completed_turns(&mut self, thread_id: &str) -> BridgeResult<HashSet<String>> {
        const METHOD: &str = "thread/turns/list";
        let mut cursor = Cursor::default();
        let mut status = HashMap::<String, bool>::new();
        loop {
            let response = self
                .request(
                    METHOD,
                    json!({
                        "threadId": thread_id, "itemsView": "notLoaded",
                        "sortDirection": "asc", "cursor": cursor.next
                    }),
                )
                .await;
            let response = match response {
                Ok(response) => response,
                Err(error)
                    if cursor.next.is_none()
                        && matches!(rpc_code(&error), Some(-32601 | -32602)) =>
                {
                    return Ok(HashSet::new());
                }
                Err(error) => return Err(history_error(error)),
            };
            for turn in data(&response, METHOD)? {
                if turn.get("threadId").is_some() && turn["threadId"].as_str() != Some(thread_id) {
                    continue;
                }
                let Some(id) = turn["id"].as_str().filter(|id| !id.is_empty()) else {
                    continue;
                };
                let completed = turn["status"] == "completed";
                status
                    .entry(id.to_owned())
                    .and_modify(|prior| *prior &= completed)
                    .or_insert(completed);
            }
            if !cursor.advance(&response, METHOD)? {
                break;
            }
        }
        Ok(status
            .into_iter()
            .filter_map(|(id, complete)| complete.then_some(id))
            .collect())
    }

    /// List saved sessions across projects and providers, including app-server threads.
    pub async fn list_sessions(&mut self, archived: bool) -> BridgeResult<Vec<SavedSession>> {
        const METHOD: &str = "thread/list";
        // An empty source filter selects only interactive clients. Older
        // versions may not recognize the more specific subagent kinds.
        const SOURCES: &[&str] = &[
            "cli",
            "vscode",
            "exec",
            "appServer",
            "subAgent",
            "unknown",
            "subAgentReview",
            "subAgentCompact",
            "subAgentThreadSpawn",
            "subAgentOther",
        ];
        let legacy = &["cli", "vscode", "exec", "appServer", "subAgent", "unknown"][..];
        let mut filters = [SOURCES, legacy].into_iter();
        let mut filter = filters.next();
        let mut sessions = Vec::new();
        let mut cursor = Cursor::default();
        loop {
            let mut params =
                json!({ "archived": archived, "cursor": cursor.next, "modelProviders": [] });
            if let Some(sources) = filter {
                params["sourceKinds"] = json!(sources);
            }
            let response = match self.request(METHOD, params).await {
                Ok(response) => response,
                Err(error)
                    if cursor.next.is_none()
                        && filter.is_some()
                        && rpc_code(&error) == Some(-32602) =>
                {
                    filter = filters.next();
                    continue;
                }
                Err(error) => return Err(history_error(error)),
            };
            for thread in data(&response, METHOD)? {
                let id = thread["id"]
                    .as_str()
                    .filter(|id| {
                        !id.is_empty() && !id.chars().any(|c| c.is_control() || c.is_whitespace())
                    })
                    .ok_or_else(|| invalid(METHOD, "entry has no safe thread ID"))?;
                let title = ["name", "preview"]
                    .into_iter()
                    .filter_map(|key| thread[key].as_str())
                    .find(|text| !text.trim().is_empty())
                    .unwrap_or(id);
                sessions.push(SavedSession {
                    id: id.to_owned(),
                    label: safe_label(title),
                });
            }
            if !cursor.advance(&response, METHOD)? {
                return Ok(sessions);
            }
        }
    }
}

#[derive(Default)]
struct Cursor {
    next: Option<String>,
    seen: HashSet<String>,
}

impl Cursor {
    fn advance(&mut self, response: &Value, method: &str) -> BridgeResult<bool> {
        match &response["nextCursor"] {
            Value::Null => Ok(false),
            Value::String(next) if !next.is_empty() => {
                if !self.seen.insert(next.clone()) {
                    return Err(invalid(method, "pagination cursor repeated"));
                }
                self.next = Some(next.clone());
                Ok(true)
            }
            _ => Err(invalid(method, "invalid pagination cursor")),
        }
    }
}

fn thread_cwd(thread: &Value) -> Option<PathBuf> {
    thread["cwd"]
        .as_str()
        .filter(|cwd| !cwd.is_empty())
        .map(PathBuf::from)
}

fn item_time(entry: &Value, item: &Value, key: &str) -> Option<u64> {
    entry[key].as_u64().or_else(|| item[key].as_u64())
}

fn time_range_seconds(start: &Value, end: &Value) -> Option<Range<SystemTime>> {
    let start = start.as_u64()?;
    let end = end.as_u64()?;
    if end < start {
        return None;
    }
    let lower = SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(start))?;
    let upper = SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(end.checked_add(1)?))?;
    Some(lower..upper)
}

fn time_range_millis(start: u64, end: u64) -> Option<Range<SystemTime>> {
    if end < start {
        return None;
    }
    let lower = SystemTime::UNIX_EPOCH.checked_add(Duration::from_millis(start))?;
    let upper = SystemTime::UNIX_EPOCH.checked_add(Duration::from_millis(end.checked_add(1)?))?;
    Some(lower..upper)
}

fn invalid(method: &str, message: &'static str) -> BridgeError {
    AppServerError::InvalidResponse {
        method: method.to_owned(),
        message,
    }
    .into()
}

fn rpc_code(error: &BridgeError) -> Option<i64> {
    match error.downcast_ref::<AppServerError>()? {
        AppServerError::Rpc { error, .. } => error["code"].as_i64(),
        _ => None,
    }
}

// Codex can include file paths and raw content in RPC errors.
fn history_error(error: BridgeError) -> BridgeError {
    let Some(AppServerError::Rpc { method, .. }) = error.downcast_ref::<AppServerError>() else {
        return error;
    };
    let message = match rpc_code(&error) {
        Some(-32601) => format!("{method} is unavailable in this Codex version"),
        Some(code) => format!("{method} failed (RPC code {code})"),
        None => format!("{method} failed"),
    };
    io::Error::other(message).into()
}

fn data<'a>(response: &'a Value, method: &str) -> BridgeResult<&'a [Value]> {
    response["data"]
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| invalid(method, "response has no data array"))
}

// Allowlist the two visible message types rather than rendering raw JSON,
// which can include reasoning, terminal output, attachments and local paths.
fn parse_item(item: &Value, method: &str) -> BridgeResult<Option<SessionMessage>> {
    match item["type"].as_str() {
        Some("userMessage") => {
            let content = item["content"]
                .as_array()
                .ok_or_else(|| invalid(method, "user message has no content"))?;
            let parts = content
                .iter()
                .filter(|part| part["type"] == "text")
                .map(|part| {
                    part["text"]
                        .as_str()
                        .ok_or_else(|| invalid(method, "text input has no text"))
                })
                .collect::<BridgeResult<Vec<_>>>()?;
            let text = parts.join("\n");
            Ok((!text.trim().is_empty()).then_some(SessionMessage::User(text)))
        }
        Some("agentMessage") => {
            if !visible_agent_message(item) {
                return Ok(None);
            }
            let text = item["text"]
                .as_str()
                .ok_or_else(|| invalid(method, "assistant message has no text"))?;
            Ok((!text.trim().is_empty()).then(|| SessionMessage::Assistant(text.to_owned())))
        }
        _ => Ok(None),
    }
}

// Both live and saved responses use the same visibility rules.
pub(crate) fn visible_agent_message(item: &Value) -> bool {
    let phase = &item["phase"];
    let moderation = &item["moderation"];
    (phase.is_null() || phase == "final_answer" || phase == "partial_answer")
        && moderation["moderated"] != true
        && !matches!(
            moderation["display"]["mode"].as_str(),
            Some("hide" | "block")
        )
}

fn safe_label(value: &str) -> String {
    value
        .split(|c: char| c.is_control() || c.is_whitespace())
        .filter(|word| !word.is_empty())
        .flat_map(|word| word.chars().chain(std::iter::once(' ')))
        .take(80)
        .collect::<String>()
        .trim_end()
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_only_visible_prompt_and_answer_text() {
        let items = [
            json!({"type":"userMessage","content":[{"type":"text","text":"Hello"},{"type":"image","url":"private"},{"type":"text","text":"World"}]}),
            json!({"type":"agentMessage","phase":"commentary","text":"progress"}),
            json!({"type":"reasoning","text":"secret"}),
            json!({"type":"agentMessage","phase":"partial_answer","text":"part"}),
            json!({"type":"agentMessage","phase":"final_answer","text":"answer"}),
            json!({"type":"agentMessage","text":"legacy"}),
            json!({"type":"agentMessage","phase":42,"text":"invalid phase"}),
            json!({"type":"agentMessage","phase":"final_answer","text":"moderated","moderation":{"moderated":true}}),
            json!({"type":"agentMessage","phase":"final_answer","text":"hidden","moderation":{"display":{"mode":"hide"}}}),
            json!({"type":"agentMessage","phase":"final_answer","text":"  "}),
            json!({"type":"userMessage","content":[{"type":"text","text":"  "}]}),
        ];
        let actual = items
            .iter()
            .filter_map(|item| parse_item(item, "test").unwrap())
            .collect::<Vec<_>>();
        assert_eq!(
            actual,
            vec![
                SessionMessage::User("Hello\nWorld".into()),
                SessionMessage::Assistant("part".into()),
                SessionMessage::Assistant("answer".into()),
                SessionMessage::Assistant("legacy".into())
            ]
        );
    }

    #[test]
    fn label_is_single_line_and_bounded() {
        let label = safe_label(&format!("  a\n\tb {}", "x".repeat(200)));
        assert!(label.starts_with("a b "));
        assert!(!label.contains('\n'));
        assert_eq!(label.chars().count(), 80);
    }
}
