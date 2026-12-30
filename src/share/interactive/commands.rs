//! The driver owns the Codex item IDs and partial terminal output. Only the
//! sanitized, bounded command rows below are ever copied to the web view.
use std::{
    collections::VecDeque,
    path::{Component, Path, PathBuf},
    sync::Arc,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use codexbridge::InteractiveEvent;
use serde::Serialize;

use super::{CommandDetails, redact::scrub};

const MAX_COMMANDS: usize = 100;
const MAX_COMMAND_BYTES: usize = 4096;
const MAX_OUTPUT_BYTES: usize = 16 * 1024;
const SANDBOX_DENIED: &str = "Command denied by sandbox";

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
enum CommandIssue {
    SandboxDenied,
    ReadOnlyFilesystem,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CommandRow {
    pub(super) id: u64,
    #[serde(skip)]
    pub(super) changed_at: u64,
    message_index: usize,
    command: String,
    command_truncated: bool,
    cwd: Option<String>,
    status: String,
    exit_code: Option<i32>,
    duration_ms: Option<u64>,
    started_at: u64,
    output: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    issue: Option<CommandIssue>,
    truncated: bool,
}

impl CommandRow {
    // The next snapshot will stamp the new, immutable version with its
    // actual workspace revision while holding the view lock.
    fn edit(row: &mut Arc<Self>) -> &mut Self {
        let row = Arc::make_mut(row);
        row.changed_at = 0;
        row
    }
}

struct Tracked {
    item_id: String,
    started: Instant,
    raw_output: String,
    row: Arc<CommandRow>,
}

pub(super) struct CommandLog {
    mode: CommandDetails,
    root: PathBuf,
    last_id: u64,
    entries: VecDeque<Tracked>,
}

impl CommandLog {
    pub(super) fn new(mode: CommandDetails, root: &Path) -> Self {
        Self {
            mode,
            root: root.to_owned(),
            last_id: 0,
            entries: VecDeque::new(),
        }
    }

    pub(super) fn snapshot(&mut self, revision: u64) -> Vec<Arc<CommandRow>> {
        self.entries
            .iter_mut()
            .map(|entry| {
                if entry.row.changed_at == 0 {
                    Arc::make_mut(&mut entry.row).changed_at = revision;
                }
                entry.row.clone()
            })
            .collect()
    }

    pub(super) fn running(&self) -> bool {
        self.entries
            .iter()
            .any(|entry| entry.row.status == "running")
    }

    // The caller has already checked the thread and turn. An item ID is
    // scoped to a turn and may be reused in a later one.
    pub(super) fn update(&mut self, prompt: usize, event: InteractiveEvent) -> bool {
        use InteractiveEvent::{Command, CommandOutput};
        if self.mode == CommandDetails::Off {
            return false;
        }
        let id = match &event {
            Command { item_id, .. } | CommandOutput { item_id, .. } => item_id,
            _ => return false,
        };
        let position = self
            .entries
            .iter()
            .rposition(|entry| entry.row.message_index == prompt && entry.item_id == *id);
        let entry = if let Some(index) = position {
            &mut self.entries[index]
        } else {
            // Never show an unassociated delta. Some Codex versions only send
            // the completed item, which is sufficient to render a command.
            let Command {
                command: Some(command),
                ..
            } = &event
            else {
                return false;
            };
            if command.trim().is_empty() {
                return false;
            }
            if self.entries.len() == MAX_COMMANDS {
                self.entries.pop_front();
            }
            self.last_id += 1;
            self.entries.push_back(Tracked {
                item_id: id.clone(),
                started: Instant::now(),
                raw_output: String::new(),
                row: Arc::new(CommandRow {
                    id: self.last_id,
                    changed_at: 0,
                    message_index: prompt,
                    command: String::new(),
                    command_truncated: false,
                    cwd: None,
                    status: "running".to_owned(),
                    exit_code: None,
                    duration_ms: None,
                    started_at: SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_millis() as u64,
                    output: None,
                    issue: None,
                    truncated: false,
                }),
            });
            self.entries.back_mut().unwrap()
        };
        if entry.row.status != "running" {
            return false;
        }
        match event {
            Command {
                command,
                cwd,
                status,
                output,
                exit_code,
                duration_ms,
                ..
            } => {
                let row = CommandRow::edit(&mut entry.row);
                if let Some(line) = command.filter(|s| !s.trim().is_empty()) {
                    let (line, cut) = display_text(&line, &self.root, MAX_COMMAND_BYTES);
                    row.command = line;
                    row.command_truncated = cut;
                }
                if let Some(path) = cwd {
                    row.cwd = relative_directory(&path, &self.root);
                }
                if self.mode == CommandDetails::Full {
                    if let Some(text) = output.filter(|s| !s.is_empty()) {
                        // Codex sometimes replaces the entire result with a
                        // generic denial. Keep any complete, already scrubbed
                        // lines in that case. Discard the unfinished fragment.
                        if matches!(status.as_str(), "failed" | "declined")
                            && text.trim() == SANDBOX_DENIED
                        {
                            row.issue = Some(CommandIssue::SandboxDenied);
                            entry.raw_output.clear();
                            if row.output.as_ref().is_none_or(|s| s.trim().is_empty()) {
                                row.output = Some(SANDBOX_DENIED.to_owned());
                            }
                        } else {
                            // A normal aggregate replaces the stream in full.
                            let limited = prefix(&text, MAX_OUTPUT_BYTES);
                            row.truncated = limited.len() < text.len();
                            entry.raw_output = limited.to_owned();
                        }
                    }
                    if status == "running" {
                        entry.publish_lines(&self.root);
                    }
                }
                if status != "running" {
                    entry.finish(
                        &self.root,
                        &status,
                        exit_code,
                        duration_ms,
                        position.is_some(),
                    );
                }
                true
            }
            CommandOutput { delta, .. } if self.mode == CommandDetails::Full => {
                // Once a code point would cross the byte limit, no later
                // fragment may fill the gap and change the visible prefix.
                if entry.row.truncated {
                    return false;
                }
                let room = MAX_OUTPUT_BYTES - entry.raw_output.len();
                let fragment = prefix(&delta, room);
                entry.raw_output.push_str(fragment);
                let cut = fragment.len() < delta.len();
                if cut {
                    CommandRow::edit(&mut entry.row).truncated = true;
                }
                // A token may span any two notifications. Never expose an
                // unfinished line before there is enough context to scrub it.
                if fragment.contains('\n') {
                    entry.publish_lines(&self.root);
                    true
                } else {
                    cut
                }
            }
            _ => false,
        }
    }

    pub(super) fn close_running(&mut self, status: &str) -> bool {
        let mut updated = false;
        for entry in &mut self.entries {
            if entry.row.status == "running" {
                entry.finish(&self.root, status, None, None, true);
                updated = true;
            }
        }
        updated
    }
}

impl Tracked {
    fn publish_lines(&mut self, root: &Path) {
        if let Some(end) = self.raw_output.rfind('\n') {
            let row = CommandRow::edit(&mut self.row);
            let (text, cut) = display_text(&self.raw_output[..=end], root, MAX_OUTPUT_BYTES);
            row.output = Some(text);
            row.truncated |= cut;
        }
    }

    fn finish(
        &mut self,
        root: &Path,
        status: &str,
        code: Option<i32>,
        duration: Option<u64>,
        saw_start: bool,
    ) {
        let row = CommandRow::edit(&mut self.row);
        row.status = status.to_owned();
        row.exit_code = code;
        row.duration_ms =
            duration.or_else(|| saw_start.then(|| self.started.elapsed().as_millis() as u64));
        if !self.raw_output.is_empty() {
            let raw = std::mem::take(&mut self.raw_output);
            let (text, cut) = display_text(&raw, root, MAX_OUTPUT_BYTES);
            row.output = Some(text);
            row.truncated |= cut;
        }
        // Derive hints only from details the host has chosen to publish.
        if matches!(status, "failed" | "declined") {
            if let Some(output) = &row.output {
                if output.contains("Read-only file system") {
                    row.issue = Some(CommandIssue::ReadOnlyFilesystem);
                } else if output.trim() == SANDBOX_DENIED {
                    row.issue = Some(CommandIssue::SandboxDenied);
                }
            }
        }
    }
}

fn prefix(text: &str, limit: usize) -> &str {
    let mut end = text.len().min(limit);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn display_text(raw: &str, root: &Path, limit: usize) -> (String, bool) {
    let cleaned = scrub(prefix(raw, MAX_OUTPUT_BYTES), root);
    let shown = prefix(&cleaned, limit);
    (
        shown.to_owned(),
        raw.len() > MAX_OUTPUT_BYTES || shown.len() < cleaned.len(),
    )
}

fn relative_directory(path: &Path, root: &Path) -> Option<String> {
    let path = if path.is_absolute() {
        path.strip_prefix(root).ok()?
    } else {
        path
    };
    if path
        .components()
        .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
    {
        return None;
    }
    if path.as_os_str().is_empty() {
        return Some(".".to_owned());
    }
    Some(display_text(&path.to_string_lossy(), root, 512).0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(id: usize, line: String, status: &str) -> InteractiveEvent {
        InteractiveEvent::Command {
            thread_id: "t".to_owned(),
            turn_id: "v".to_owned(),
            item_id: id.to_string(),
            command: Some(line),
            cwd: None,
            status: status.to_owned(),
            output: None,
            exit_code: None,
            duration_ms: None,
        }
    }

    fn output(delta: String) -> InteractiveEvent {
        InteractiveEvent::CommandOutput {
            thread_id: "t".to_owned(),
            turn_id: "v".to_owned(),
            item_id: "1".to_owned(),
            delta,
        }
    }

    #[test]
    fn bounds_history_and_ignores_unassociated_or_late_output() {
        let mut log = CommandLog::new(CommandDetails::Full, Path::new("/project"));
        assert!(!log.update(0, output("unassociated\n".into())));
        for id in 1..=MAX_COMMANDS + 5 {
            assert!(log.update(0, command(id, format!("echo {id}"), "completed")));
            assert!(!log.update(0, output("late\n".into())));
        }
        let rows = log.snapshot(1);
        assert_eq!(rows.len(), MAX_COMMANDS);
        assert_eq!(rows.first().unwrap().command, "echo 6");
        assert_eq!(rows.last().unwrap().id, (MAX_COMMANDS + 5) as u64);
        assert!(rows.iter().all(|row| row.output.is_none()));
    }

    #[test]
    fn bounds_command_and_output_independently_at_utf8_boundaries() {
        let mut log = CommandLog::new(CommandDetails::Full, Path::new("/project"));
        assert!(log.update(0, command(1, "雪".repeat(MAX_COMMAND_BYTES), "running")));
        let line = log.snapshot(1)[0].clone();
        assert!(line.command_truncated && !line.truncated);
        assert_eq!(line.command.len(), MAX_COMMAND_BYTES / 3 * 3);
        let prefix = "x".repeat(MAX_OUTPUT_BYTES - 1);
        assert!(log.update(0, output(format!("{prefix}雪"))));
        assert!(!log.update(0, output("y".into())));
        assert!(log.close_running("interrupted"));
        let row = log.snapshot(2)[0].clone();
        assert!(row.truncated);
        assert_eq!(row.output.as_deref(), Some(prefix.as_str()));
    }
}
