//! A single interactive conversation shared by the holders of one link.
//! Only this driver talks to the app-server. Browsers cannot supply a thread,
//! turn, working directory, sandbox policy, or approval decision.

mod commands;
mod redact;
mod web;

use std::{
    collections::HashSet,
    future::Future,
    io,
    ops::Range,
    path::PathBuf,
    sync::Arc,
    time::{Duration, SystemTime},
};

use codebridge_core::{BridgeError, BridgeResult, TurnStatus};
use codexbridge::{
    AppServer, AppServerError, Codex, InteractiveEvent, InteractivePermissions, InteractiveThread,
    SessionMessage,
};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::{
    sync::{Mutex, mpsc, watch},
    time::{MissedTickBehavior, interval, timeout},
};

use self::commands::{CommandLog, CommandRow};
use super::{
    CommandDetails, Options,
    files::{Attachment, Files},
    page, serve,
};

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Phase {
    Idle,
    Running,
    Stopping,
    Offline,
}

#[derive(Serialize)]
struct Message {
    role: &'static str,
    text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    html: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    attachments: Vec<MessageAttachment>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum MessageAttachment {
    Block(Attachment),
    Link { id: String, link: bool },
}

impl Message {
    fn new(role: &'static str, text: String) -> Self {
        Self {
            role,
            text,
            html: None,
            attachments: Vec::new(),
        }
    }

    fn answer(text: String, files: &mut Files, generated: Option<Range<SystemTime>>) -> Self {
        let mut html = String::new();
        let mut attachments: Vec<_> = files
            .capture_answer(&text)
            .into_iter()
            .map(MessageAttachment::Block)
            .collect();
        let mut linked = HashSet::new();
        page::render_markdown_with_files(&mut html, &text, |destination| {
            let id = files.resolve_link(destination, generated.as_ref())?;
            if linked.insert(id.clone()) {
                attachments.push(MessageAttachment::Link {
                    id: id.clone(),
                    link: true,
                });
            }
            Some(id)
        });
        Self {
            role: "assistant",
            attachments,
            text,
            html: Some(html),
        }
    }
}

struct View {
    revision: u64,
    phase: Phase,
    status: String,
    error: Option<&'static str>,
    model: String,
    access: &'static str,
    context: &'static str,
    workspace_source: &'static str,
    network: bool,
    command_details: CommandDetails,
    commands: Vec<Arc<CommandRow>>,
    messages: Vec<Message>,
    files: Value,
}

impl View {
    fn update_commands(&mut self, log: &mut CommandLog) {
        self.commands = log.snapshot(self.revision + 1);
    }

    fn finish(&mut self, error: Option<&'static str>) {
        self.phase = Phase::Idle;
        self.error = error;
        self.status.clear();
    }
}

#[derive(Clone)]
struct Workspace {
    view: watch::Sender<View>,
    files: Arc<Mutex<Files>>,
}

enum FileUpdate {
    Refresh,
    Changed(Vec<PathBuf>),
    Answer {
        text: String,
        replace: bool,
        generated: Option<Range<SystemTime>>,
    },
}

impl Workspace {
    fn change(&self, update: impl FnOnce(&mut View)) {
        self.view.send_modify(|view| {
            update(view);
            view.revision += 1;
        });
    }

    // Never hold the view lock during disk I/O. Readers of the chat and
    // streaming Codex notifications remain independent of the file watcher.
    async fn update_files(&self, update: FileUpdate) {
        let workspace = self.clone();
        let result = tokio::task::spawn_blocking(move || {
            let mut files = workspace.files.blocking_lock();
            let answer = match update {
                FileUpdate::Answer {
                    text,
                    replace,
                    generated,
                } => {
                    files.refresh();
                    Some((Message::answer(text, &mut files, generated), replace))
                }
                FileUpdate::Refresh if !files.refresh() => return,
                FileUpdate::Changed(paths) if !files.changed(&paths) => return,
                _ => None,
            };
            // Publish a completed reply together with all its attachments so
            // that the viewer and the conversation agree on every revision.
            let entries = files.list();
            workspace.change(|view| {
                if let Some((message, replace)) = answer {
                    if replace {
                        view.messages.pop();
                    }
                    view.messages.push(message);
                }
                view.files = entries;
            });
        })
        .await;
        if result.is_err() {
            self.change(|view| view.error = Some("Could not refresh the file viewer."));
        }
    }

    async fn watch_files(&self) {
        let mut timer = interval(Duration::from_secs(1));
        timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            timer.tick().await;
            self.update_files(FileUpdate::Refresh).await;
        }
    }
}

enum Action {
    Prompt(String),
    Stop,
}

fn saved_project(cwd: Option<PathBuf>) -> io::Result<PathBuf> {
    let path = cwd.filter(|path| path.is_absolute()).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "the session has no absolute working directory. Set --cwd to the project to share",
        )
    })?;
    let root = path.canonicalize().map_err(|error| {
        io::Error::new(error.kind(), format!(
            "the saved working directory {path:?} is unavailable ({error}). Set --cwd to the project to share"
        ))
    })?;
    if !root.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotADirectory,
            format!(
                "the saved path {path:?} is not a directory. Set --cwd to the project to share"
            ),
        ));
    }
    Ok(root)
}

pub(super) async fn run(
    server: &mut AppServer,
    mut codex: Codex,
    options: &Options,
    cwd_explicit: bool,
    shutdown: impl Future<Output = io::Result<()>>,
) -> BridgeResult<()> {
    tokio::pin!(shutdown);
    let (saved, saved_cwd) = if let Some(source) = &options.session_id {
        tokio::select! {
            result = &mut shutdown => return Ok(result?),
            history = server.read_session_with_turns(source) => history?,
        }
    } else {
        (Vec::new(), None)
    };
    let workspace_source = if cwd_explicit {
        "override"
    } else if options.session_id.is_some() {
        let project = saved_project(saved_cwd.clone())?;
        if project != codex.working_directory() {
            // Restart in the resolved project so the process, local config,
            // thread/fork, every turn and the viewer all use the same root.
            server.shutdown().await?;
            codex = codex.with_working_directory(project);
            let Some(active) = AppServer::start_with_shutdown(&codex, shutdown.as_mut()).await?
            else {
                return Ok(());
            };
            *server = active;
        }
        "session"
    } else {
        "current"
    };
    eprintln!(
        "Working directory ({workspace_source}): {:?}",
        codex.working_directory()
    );
    let mut files = Files::new(codex.working_directory().to_owned(), &options.file)?;
    // An override can point at a different project with the same filenames.
    let same_project = !cwd_explicit
        || saved_project(saved_cwd).is_ok_and(|root| root == codex.working_directory());
    let messages = saved
        .into_iter()
        .map(|saved| match saved.message {
            SessionMessage::User(text) => Message::new("user", text),
            SessionMessage::Assistant(text) => {
                Message::answer(text, &mut files, saved.turn_window.filter(|_| same_project))
            }
        })
        .collect();

    let watch_files = options.workspace_write || files.has_disk_files();
    let initial_files = files.list();
    if let Some(entries) = initial_files
        .as_array()
        .filter(|entries| !entries.is_empty())
    {
        eprintln!("Files visible to recipients at startup: {}", entries.len());
    }
    let (view, _) = watch::channel(View {
        revision: 1,
        phase: Phase::Idle,
        status: String::new(),
        error: None,
        model: String::new(),
        context: if options.session_id.is_some() {
            "fork"
        } else {
            "new"
        },
        workspace_source,
        network: options.allow_network,
        command_details: options.command_details(),
        commands: Vec::new(),
        access: if options.workspace_write {
            "Workspace write"
        } else {
            "Read-only workspace"
        },
        messages,
        files: initial_files,
    });
    let workspace = Workspace {
        view,
        files: Arc::new(Mutex::new(files)),
    };
    // Send and Stop are the only possible pending actions. A phase transition
    // and its enqueue happen under the same lock, even across multiple tabs.
    let (send, receive) = mpsc::channel(2);
    let mut session = Session {
        codex: &codex,
        options,
        workspace: &workspace,
        thread: None,
        active: None,
        commands: CommandLog::new(options.command_details(), codex.working_directory()),
    };
    let result = tokio::select! {
        biased;
        result = &mut shutdown => result,
        result = serve(options, |path| web::router(path, workspace.clone(), send, options.base_url.clone())) => result,
        () = session.drive(server, receive) => Ok(()),
        () = workspace.watch_files(), if watch_files => Ok(()),
    };
    // Stop work before closing the local app-server, even when a link expires
    // while a turn is running. Never wait indefinitely for the interrupt RPC.
    if let (Some(thread), Some(turn)) = (&session.thread, &session.active) {
        let _ = timeout(
            Duration::from_secs(1),
            server.interrupt(&thread.id, &turn.id),
        )
        .await;
    }
    Ok(result?)
}

struct ActiveTurn {
    id: String,
    started_at: SystemTime,
    prompt_index: usize,
    streaming: Option<String>,
}

struct Session<'a> {
    codex: &'a Codex,
    options: &'a Options,
    workspace: &'a Workspace,
    thread: Option<InteractiveThread>,
    active: Option<ActiveTurn>,
    commands: CommandLog,
}

impl Session<'_> {
    async fn drive(&mut self, server: &mut AppServer, mut actions: mpsc::Receiver<Action>) {
        loop {
            let result = tokio::select! {
                biased;
                action = actions.recv() => match action {
                    Some(Action::Prompt(prompt)) => self.start(server, &prompt).await,
                    Some(Action::Stop) => self.stop(server).await,
                    None => return,
                },
                event = server.next_interactive_event() => match event {
                    Ok(Some(InteractiveEvent::Request { id, method })) => {
                        // A web link never grants the power to escalate access.
                        match method.as_str() {
                            "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" =>
                                server.respond(id, json!({"decision":"decline"})).await,
                            _ => server.reject_request(id).await,
                        }
                    }
                    Ok(Some(event)) => {
                        self.event(event).await;
                        Ok(())
                    }
                    Ok(None) => break,
                    Err(error) => Err(error),
                }
            };
            if result.is_err() {
                break;
            }
        }

        // Preserve the transcript and downloads if the child exits. Retrying
        // a prompt automatically could duplicate a turn with an unknown result.
        tracing::warn!("Interactive Codex connection lost");
        let changed = self.commands.close_running("disconnected");
        self.workspace.change(|view| {
            if changed {
                view.update_commands(&mut self.commands);
            }
            view.phase = Phase::Offline;
            view.status.clear();
            view.error = Some("Codex disconnected. Restart Codebridge to send more messages.");
        });
        std::future::pending::<()>().await;
    }

    async fn start(&mut self, server: &mut AppServer, prompt: &str) -> BridgeResult<()> {
        let permissions = InteractivePermissions {
            workspace_write: self.options.workspace_write,
            allow_network: self.options.allow_network,
        };
        if self.thread.is_none() {
            let result = server
                .interactive_thread(self.codex, self.options.session_id.as_deref(), permissions)
                .await;
            let thread = match result {
                Ok(thread) => thread,
                Err(error) => return self.rejected(error, "Codex could not open the conversation. Check Codex sign-in and session access, then try again."),
            };
            // Only the host needs the ID to reopen this branch and its exports.
            eprintln!("Interactive session ID: {:?}", thread.id);
            self.workspace
                .change(|view| view.model.clone_from(&thread.model));
            self.thread = Some(thread);
        }
        if self.workspace.view.borrow().phase == Phase::Stopping {
            self.workspace.change(|view| view.finish(None));
            return Ok(());
        }
        let thread = self
            .thread
            .as_ref()
            .expect("interactive thread is initialized");
        let started_at = SystemTime::now();
        match server.interactive_turn(self.codex, &thread.id, prompt, permissions).await {
            Ok(id) => {
                self.active = Some(ActiveTurn {
                    id,
                    started_at,
                    prompt_index: self.workspace.view.borrow().messages.len().saturating_sub(1),
                    streaming: None,
                });
                Ok(())
            }
            Err(error) => self.rejected(error, "Codex could not start this turn. Check the project and Codex configuration, then try again."),
        }
    }

    fn rejected(&self, error: BridgeError, message: &'static str) -> BridgeResult<()> {
        if error
            .downcast_ref::<AppServerError>()
            .is_some_and(AppServerError::is_connection_fatal)
        {
            return Err(error);
        }
        self.workspace.change(|view| view.finish(Some(message)));
        Ok(())
    }

    async fn stop(&mut self, server: &mut AppServer) -> BridgeResult<()> {
        let (Some(thread), Some(turn)) = (&self.thread, &self.active) else {
            return Ok(());
        };
        if let Err(error) = server.interrupt(&thread.id, &turn.id).await {
            if !matches!(
                error.downcast_ref::<AppServerError>(),
                Some(AppServerError::Rpc { .. })
            ) {
                return Err(error);
            }
            self.workspace.change(|view| {
                view.phase = Phase::Running;
                view.status = "Working".into();
                view.error = Some("Codex could not stop the turn. Please try again.");
            });
        }
        Ok(())
    }

    async fn event(&mut self, event: InteractiveEvent) {
        use InteractiveEvent::*;
        let (Some(thread), Some(turn)) = (&self.thread, &mut self.active) else {
            return;
        };
        let (source, id) = match &event {
            Delta {
                thread_id, turn_id, ..
            }
            | Message {
                thread_id, turn_id, ..
            }
            | Command {
                thread_id, turn_id, ..
            }
            | CommandOutput {
                thread_id, turn_id, ..
            }
            | Files {
                thread_id, turn_id, ..
            }
            | Status {
                thread_id, turn_id, ..
            }
            | Completed {
                thread_id, turn_id, ..
            } => (thread_id, turn_id),
            Request { .. } => return,
        };
        if *source != thread.id || *id != turn.id {
            return;
        }
        let workspace = self.workspace;
        match event {
            Command { .. } | CommandOutput { .. } => {
                let running = matches!(&event, Command { status, .. } if status == "running");
                let command = matches!(&event, Command { .. });
                // Do all parsing and scrubbing outside the watch lock. A
                // partial line or hidden output needs no HTTP update.
                let changed = self.commands.update(turn.prompt_index, event);
                if changed || command {
                    workspace.change(|view| {
                        if changed {
                            view.update_commands(&mut self.commands);
                        }
                        if view.phase == Phase::Running {
                            view.status = if running || self.commands.running() {
                                "Running a command"
                            } else {
                                "Working"
                            }
                            .into();
                        }
                    });
                }
            }
            Delta { item_id, text, .. } => {
                workspace.change(|view| {
                    if turn.streaming.as_ref() != Some(&item_id) {
                        turn.streaming = Some(item_id);
                        view.messages
                            .push(self::Message::new("assistant", String::new()));
                    }
                    if let Some(message) = view.messages.last_mut() {
                        message.text.push_str(&text);
                    }
                    if view.phase == Phase::Running {
                        view.status = "Writing".into();
                    }
                });
            }
            Message { item_id, text, .. } => {
                workspace
                    .update_files(FileUpdate::Answer {
                        text,
                        replace: turn.streaming.take() == Some(item_id),
                        generated: self
                            .options
                            .workspace_write
                            .then(|| turn.started_at..SystemTime::now()),
                    })
                    .await;
            }
            Files { paths, .. } if self.options.workspace_write => {
                workspace.update_files(FileUpdate::Changed(paths)).await;
            }
            Status { text, .. } => workspace.change(|view| {
                if view.phase == Phase::Running {
                    view.status = text;
                }
            }),
            Completed {
                status,
                sandbox_error,
                ..
            } => {
                self.active = None;
                let changed = self.commands.close_running(match status {
                    TurnStatus::Failed => "failed",
                    TurnStatus::Interrupted => "interrupted",
                    TurnStatus::Completed => "completed",
                });
                workspace.change(|view| {
                    if changed {
                        view.update_commands(&mut self.commands);
                    }
                    view.finish(match status {
                        TurnStatus::Failed if sandbox_error => Some("Codex reported a sandbox error. Check the host’s workspace and command permissions."),
                        TurnStatus::Failed => Some("Codex could not finish this turn. Check the command details and try again."),
                        _ => None,
                    });
                    if status == TurnStatus::Interrupted {
                        view.status = "Stopped".into();
                    }
                });
            }
            Files { .. } | Request { .. } => {}
        }
    }
}
