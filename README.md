# Codebridge

A Rust CLI for interactive Codex chat with file previews, read-only session
links, one-off tasks, and a Telegram bridge. Requires Rust 1.85 or
newer, Cargo, and an installed, authenticated Codex executable. Codebridge uses
the existing Codex configuration and credentials.

## Install and run

Build from the repository root:

```sh
cargo build --release -p codebridge
./target/release/codebridge --help
```

To install the executable on `PATH` using the checked-in dependency versions:

```sh
cargo install --path . --locked
```

Choose a subcommand for the task you want to run.

```text
codebridge [--cwd <PATH>] [--codex <PATH>] exec <PROMPT>
codebridge [--cwd <PATH>] [--codex <PATH>] share --list [--archived]
codebridge [--cwd <PATH>] [--codex <PATH>] share [SESSION_ID] --interactive [--file <PATH>]... [--allow-network] [--workspace-write] [--command-details <MODE>] [--public] [--port <PORT>] [--expires-in <SECONDS>]
codebridge [--cwd <PATH>] [--codex <PATH>] share <SESSION_ID> [--public [--advertise-ip <IPV4>]] [--port <PORT>] [--expires-in <SECONDS>]
codebridge [--cwd <PATH>] [--codex <PATH>] share <SESSION_ID> --base-url <ORIGIN> --port <PORT> [--expires-in <SECONDS>]
codebridge [--cwd <PATH>] [--codex <PATH>] bridge [--proxy <URL>] [--allowed-user-id <USER_ID>]
```

`--cwd` (also `-C`) defaults to the saved session's working directory when
sharing it interactively. All other commands default to `.`. Explicit relative
paths resolve against the directory where Codebridge starts.
`--codex` defaults to `codex` on `PATH`. Use an
absolute path to select a particular installation. Both options work before or
after the subcommand. `--help` and `--version` are available without starting Codex.

### Codex project trust

If Codex reports that project-local config, hooks, and exec policies are disabled,
add or update the project's entry in your user-level `~/.codex/config.toml`
(`$CODEX_HOME/config.toml` when `CODEX_HOME` is set):

```toml
[projects."/absolute/path/to/project"]
trust_level = "trusted"
```

Use the absolute project path shown in the diagnostic. Update an existing entry
instead of adding a duplicate table, then restart the bridge. Trust enables that
project's local configuration, hooks, and execution policies; set it for projects
you trust. See the [official Codex configuration reference](https://learn.chatgpt.com/docs/config-file/config-reference).

## One-off execution

Pass the entire prompt as one quoted argument:

```sh
cargo run -p codebridge -- exec "Explain the current project"
./target/release/codebridge -C /path/to/project exec "Run the tests"
./target/release/codebridge exec "Review this project" --codex /path/to/codex
```

The prompt must contain non-whitespace text. Codebridge invokes
`codex exec --json --color never --ephemeral -`, writes the prompt to stdin, and
forwards the collected stdout and stderr unchanged to the corresponding terminal
streams. Output appears after the subprocess exits; it is not streamed live.
Codebridge returns the subprocess exit code, or `128 + signal` on Unix when
terminated by a signal. Invalid CLI arguments exit with code 2; startup and
transport failures produce an error on stderr and exit with code 1.
Ctrl-C cancels the task, terminates and waits for the Codex subprocess, and exits
with code 130. Buffered task output is discarded when cancelled.

This mode does not use Telegram and does not require `TELOXIDE_TOKEN`.

## Chat with Codex and preview files

Run the following command from your project and open the printed link.

```sh
codebridge share --interactive
```

Chat on the left and open generated files on the right. Try asking for a
single-page HTML report with a chart, then ask Codex to change the colors.
The viewer updates when the file changes. Click a generated filename in chat
to open its latest version. Expand **Code in this reply** to see the original
code from that message. You can also inspect the source, test the page at
phone width, expand the preview, or download the file. Drag the divider to
resize the panels. On a phone, use the **Chat** and **Files** tabs.

![Interactive chat and a sample HTML report](docs/interactive-desktop.png)

See the mobile examples for [chat](docs/interactive-mobile-chat.png)
and [file preview](docs/interactive-mobile-file.png).

### Start from a saved conversation

```sh
codebridge share --list
codebridge share SESSION_ID --interactive --public --port 8787
```

Replace `SESSION_ID` with the ID from the first column. The page shows the
saved messages immediately. The first prompt creates a separate
[Codex thread](https://developers.openai.com/codex/app-server/) with the
saved history. New messages stay in this branch. The host terminal prints the
new ID under **Interactive session ID**. To reopen those messages and their
exports after a restart, run `codebridge share SESSION_ID --interactive` with
that new ID. As with other Codex threads,
long conversations may use summaries of earlier turns in the model's context.
Omit the ID for a fresh chat.

By default, Codex and the file viewer use the project directory recorded in
the saved session. The terminal prints the resolved directory. In the browser,
open **Session branch** to see where the project selection came from and
whether Codex commands have network access. The UI omits the absolute path.
Use `-C /path/to/project` to override the saved directory or `-C .` to use the
launch directory. If the saved directory is missing or inaccessible, the
command asks for an explicit directory before opening a link.

Copy the entire URL into Feishu. Keep Codebridge running. Everyone with the
link shares one conversation and can see new messages as they arrive.
**Enter** sends, **Shift+Enter** inserts a line break, and **Stop** interrupts
the current turn. Only one turn can run at a time. Reopening the link restores
the conversation and available files while the server is running. **Ctrl-C**
or the time limit (24 hours by default) closes the link and stops active work.
Set `--expires-in 3600` for one hour.

**Give interactive links only to trusted people.** Anyone who can reach one
can send prompts using your Codex account, consume your usage allowance, and
ask about files or context available to Codex. The default requests a
read-only filesystem sandbox. That setting still permits reading files.
For a link that only displays the conversation, omit `--interactive`.

The default listener is `127.0.0.1`. Use `--public` for direct, unencrypted
HTTP on all IPv4 interfaces on a trusted network. Recipients must be able to
reach the chosen computer and port. The same `--advertise-ip` and
[HTTPS proxy options](#use-your-own-https-reverse-proxy) work in both modes.
For a proxy, forward all methods under `/s/`, including the trailing slash,
and allow a response time of at least 20 seconds for chat updates. The browser
uses HTTP long polling for updates and POST requests to send or stop a turn.
It needs no WebSocket upgrade. An idle poll waits up to 18 seconds. Changes
wake the poll immediately and adjacent events are batched for 35 ms.

### Inspect commands in the chat

Expand a command under the prompt that started it to see the command line,
project-relative folder, elapsed time and exit status. A dot in the **Folder**
field means the project root. Each command keeps its own output, including
when several run at once. Use **Copy** to copy the displayed text. The same
controls are available in [Chat on a phone](docs/interactive-commands-mobile.png).

![Expanded command and its output beside a generated report](docs/interactive-commands.png)

Choose the detail level when starting the interactive server.

| `--command-details` | What everyone with the link can see | Default for |
| --- | --- | --- |
| `commands` | Command lines, folders, timing and exit status | `--public` or `--base-url` |
| `full` | All of the above plus captured terminal output | Local links |
| `off` | General progress only | Explicit choice |

To share output on a trusted network, use the following command.

```sh
codebridge share SESSION_ID --interactive --public --port 8787 --command-details full
```

Output appears as Codex reports complete lines. Some commands only return
output when they finish. Codebridge keeps the latest 100 commands from this
live chat in memory, with up to 4 KiB of command text and 16 KiB of output
per command. Reloading the link restores those entries. Opening a saved
session does not publish its historical terminal logs.

**Commands and output can reveal private data.** Codebridge masks common
credentials before sending details to the browser. It abbreviates the host's
home directory as `[home]` and the project directory as `[project]`. File names
and subdirectories remain visible. **Copy** includes those placeholders.
The filter can miss secrets, database rows and other sensitive text. Use `off` to hide
command details. This setting does not hide information included in chat
messages or generated files. It does not grant network or file access.

### Access internal services from Codex

`--public` controls who can connect to the web server. Codex commands start
with network access disabled even if the saved session allowed it. To let
someone you trust run network queries from a shared chat, add `--allow-network`.

```sh
codebridge share SESSION_ID --interactive --public --port 8787 --allow-network
```

This keeps project files read-only unless you also specify `--workspace-write`.
It allows outbound requests, including requests that can change remote data.
Use read-only service credentials for reporting. The host still needs the
necessary VPN, DNS, credentials, and permissions. The flag does not change
the sandbox of generated HTML previews.

### Troubleshoot a sandbox denial

Expand the [failed command](docs/interactive-command-permissions.png) to
check which step failed. Earlier steps in a shell command may have run.
When Codex replaces the final output with a generic sandbox denial,
`--command-details full` keeps complete, filtered lines already shown in chat.

`--workspace-write` allows edits within the project. Tools that update a
configuration file or its permissions in the home directory can still fail
with `Read-only file system`, even for a status query. Network access is
independent of file permissions.

For example, some Unix builds of the Workflow CLI call `chmod` on every
configuration read. A [patch for the Workflow CLI](docs/workflow-cli-readonly.patch)
skips that call when the current user owns the directory or file and its
permissions are already correct. The patch targets the Workflow source tree
with `libc` in its Unix dependencies. It includes a regression test. To use
a compatible CLI for just one share, put its directory first on `PATH`.

```sh
PATH="/path/to/compatible/bin:$PATH" codebridge share SESSION_ID --interactive --allow-network
```

### Preview generated files automatically

Ask Codex to export a result as JSON, CSV or another supported type. The
**Files** panel opens the linked result. Click **Open in Files** in the chat
to return to it, or use the download link to save a copy. JSON previews
preserve long numeric IDs and the exact text of the file.

![A JSON export in the chat and file viewer](docs/interactive-json.png)

By default, Codebridge turns complete files in Codex replies into downloads
and previews in memory. It asks Codex to include a filename on the opening
line of each fenced code block, such as `html filename=report.html`.
Self-contained HTML works best. HTML previews run in a sandboxed frame
with inline scripts and styles enabled. The preview blocks external scripts,
network requests from scripts, and access to the parent chat. The viewer
also handles Markdown, plain text, source code and common raster images.

For exports saved on disk, enable `--workspace-write`. This grants Codex
write access to the project, including files outside the viewer.

```sh
codebridge share SESSION_ID --interactive --workspace-write
```

The viewer follows Codex file changes and local Markdown links in its
answers. For example, a Python script can write `tmp/report.json` and
Codex can reply with `[Download JSON](./tmp/report.json)`. Codebridge
checks that the linked file was written during that turn, then adds it
to the viewer. No filename argument is needed. If a save fails, Codex
is asked to explain the failure and provide a browser-only file.

Reopening a saved conversation can restore several past exports, even in
read-only mode. Review **Files** before sending the link. Restoration
requires the original project, a link in a saved answer, and a modification
time within a completed turn. Files that are missing, changed later, or
lack matching turn timestamps are skipped. Switching to another project
with `-C` disables automatic recovery of disk files from the saved session.

To include additional project files, `--file` remains optional and
repeatable. Codebridge refreshes tracked files about once a second.

```sh
codebridge -C /path/to/demo share --interactive --file index.html --file notes.md
```

The server never lists the project directory.
Hidden and sensitive configuration paths are excluded. Limits are 24 files,
8 MiB per file, 32 MiB total and 64 KiB per prompt. A download preserves
the file on the recipient's device after the link closes.

## Share a saved session on the web

Use `codebridge share` to make a read-only snapshot. The recipient opens a
normal web page on [mobile](docs/share-mobile.png) or [desktop](docs/share-desktop.png).
You can send the link yourself in Feishu or any other messenger. Sharing needs
no bot token, Feishu integration, or running Telegram bridge.

1. Find the ID in the first column. The second column shows the session name
   or a short preview, so run this in a private terminal.

   ```sh
   codebridge share --list
   codebridge share --list --archived
   ```

2. Replace `SESSION_ID` with the chosen ID. Preview the printed
   `http://127.0.0.1:…` URL on this computer, check for sensitive text, and
   press Ctrl-C to stop the preview.

   ```sh
   codebridge share SESSION_ID
   ```

3. For direct access on a trusted network, run the command below.
   `--public` binds to `0.0.0.0` on all IPv4 interfaces. Codebridge prints an
   HTTP link using this computer's network address and the selected port.
   Omit `--port` to choose a free port automatically.

   ```sh
   codebridge share SESSION_ID --public --port 8787
   ```

4. Check the printed URL and copy the whole link, including `/s/…`, into
   Feishu. The recipient needs network access to that IP and TCP port, for
   example over the same LAN or VPN. Keep Codebridge running and the computer
   online. Press **Ctrl-C** to stop sharing. The link expires after
   24 hours by default. Use `--expires-in 3600` for an hour.

**Direct links use unencrypted HTTP.** Codebridge leaves firewall and router
settings unchanged. A private IP address generally works only within the
corresponding network. For access across the internet, you can use
[your own HTTPS reverse proxy](#use-your-own-https-reverse-proxy).

On a computer with multiple network interfaces, the automatically chosen IP
may be unreachable from the recipient's network. Use `--advertise-ip` to
print a link with the appropriate IPv4 address. This changes only the URL.
The listener still accepts connections on all IPv4 interfaces. If Codebridge
cannot detect an address, it warns and prints a local preview link.

```sh
codebridge share SESSION_ID --public --port 8787 --advertise-ip 192.168.1.42
```

Each run reads the saved session again and generates a fresh random link.
The snapshot stays in memory and never updates. Codebridge closes its Codex
connection before serving the page. Readers can follow a numbered message
link to jump to that message, and they can see the entire snapshot. They have
no way to browse other sessions, run commands, or reply.

**Check what you share.** The page includes text prompts and Codex answers.
It omits progress updates marked as commentary, reasoning items, tool output,
file changes, attachments, and session metadata. Any secrets, private paths,
or copied tool output in the visible messages remain visible. Anyone with the
link and network access can read the page, including link-preview services.
Stopping the server cannot recall saved copies.

The list covers sessions saved by Codex across projects, including sessions
created by the bridge. Use the same Codex installation and `CODEX_HOME` as the
original session. One-off `codebridge exec` and Telegram `/exec` tasks are ephemeral
and have no saved session to share.

### Use your own HTTPS reverse proxy

If you already run an HTTPS proxy, forward the original request path under
`/s/` to `http://127.0.0.1:8787` on the same machine. Use a dedicated port,
disable caching, and keep the secret path out of access logs. For example,
with a proxy configured for `share.example.com`, run the following command.

```sh
codebridge share SESSION_ID --port 8787 --base-url https://share.example.com
```

`--base-url` sets the origin in the printed URL and requires `--port`. Supply
your own proxy and TLS certificate. In this mode Codebridge listens on
`127.0.0.1` so only the local proxy and other local clients can reach it
directly. Use `--base-url` and `--public` separately.

## Telegram bridge

Set the bot token in the environment and start the bridge:

```sh
export TELOXIDE_TOKEN='your-telegram-bot-token'
cargo run -p codebridge -- --cwd /path/to/project bridge
```

To accept input only from your Telegram account, supply its positive numeric
user ID with the bridge-only `--allowed-user-id` option:

```sh
cargo run -p codebridge -- --cwd /path/to/project bridge --allowed-user-id 123456789
```

Use the account's Telegram `from.id`, not its `@username`, the bot's ID, or a chat
ID. To find it, temporarily run `cargo run -p tgbot` with the bot token set, send
the bot a private message, and inspect that message's `from` user `id` in the
printed event. Stop the receiver before starting the bridge so they do not poll
the same bot simultaneously.

When set, this option accepts commands, text prompts, `/exec`, interruptions, and
approval button clicks only from that account. Messages without an identifiable
human sender, including anonymous administrator and channel posts, are ignored.
Other accounts' updates are silently ignored; Telegram may still acknowledge
button clicks. Approval decisions also retain the existing turn-owner checks.
The account can use private or group chats; replies remain visible in the
originating chat, including to other group members. Omit the option to preserve
access for all users.

`bridge` requires a nonempty `TELOXIDE_TOKEN`. It validates Telegram proxy
configuration before launching `codex app-server`, initializes the connection,
and polls Telegram. Ctrl-C works during startup, Telegram polling, and Codex RPC
requests. It stops Telegram polling, cancels one-off jobs, invalidates
pending approvals, and closes the app-server's input so it can exit. Codebridge
waits up to one second for the app-server, then terminates and waits for it if
necessary. A successful Ctrl-C shutdown exits with code 0.

Use the bridge-only `--proxy` option to send Telegram requests through an HTTP
or SOCKS proxy:

```sh
cargo run -p codebridge -- bridge --proxy http://127.0.0.1:8080
cargo run -p codebridge -- bridge --proxy socks5h://127.0.0.1:1080
TELOXIDE_PROXY=http://127.0.0.1:8080 cargo run -p codebridge -- bridge
```

`socks5h://` resolves Telegram hostnames through the proxy. Proxy selection is
`--proxy` first, then `TELOXIDE_PROXY`, then the standard `HTTPS_PROXY`/`ALL_PROXY`
environment settings handled by reqwest. The selected client is shared by
Telegram polling, bot identity lookup, command registration, replies, and
approval-button updates. Invalid proxy configuration fails before Codex starts;
proxy errors omit proxy credentials.

An explicit `--proxy` or `TELOXIDE_PROXY` takes precedence over the standard
proxy environment, including `NO_PROXY` exclusions. When neither is set,
reqwest keeps its standard environment proxy and `NO_PROXY` behavior.

`--proxy` and `TELOXIDE_PROXY` configure Telegram requests only; `codebridge exec`
does not read `TELOXIDE_PROXY`. Standard proxy environment variables are inherited
by the Codex subprocess and can also affect its own network requests. Set
`TELOXIDE_PROXY` when only Telegram should use the proxy.

Each Telegram chat has its own active Codex thread and at most one running
conversation turn. The first text prompt creates a session automatically.
Completed agent messages, plans, commands, file changes, and errors are rendered
and sent to the originating chat through `TelegramBot`. Each nonempty completed
entry and each notice is sent once. Incremental deltas and protocol bookkeeping
are omitted. Inline messages with more than five rendered lines appear as an
expandable quote by default. Press Telegram's Expand control to reveal the full
inline message. Entries exceeding 4096 UTF-16 code units are sent as a single
UTF-8 `.txt` attachment containing the full entry. Open the attachment to read
oversized content. Use `codebridge bridge --collapse-lines 10` to change the
inline threshold or `--collapse-lines 0` to disable collapsing.

| Telegram input | Behavior |
| --- | --- |
| `/init` | Create a session if needed, or show the active session ID. |
| `/new` | Create a fresh active thread, retaining earlier IDs in the session list. A running turn must finish or be interrupted first. |
| `/delete` | Remove the active session from this chat's list and make the most recent remaining session active. A running turn must finish or be interrupted first. |
| `/sessions` | List this chat's session IDs and mark the active one. |
| `/interrupt` | Interrupt this chat's active turn and cancel any running one-off task. |
| `/exec <prompt>` | Run an independent, ephemeral Codex task without changing the active session. |
| Ordinary text | Start a turn in the active session. Wait for its completion before submitting another prompt. |

One-off `/exec` tasks run separately from the app-server event loop, so other
chats, server events, and interruption remain available while they execute.
Each chat can run at most one one-off task at a time. Failed tasks report their
exit status and stderr even if Codex produced no JSONL output.

Telegram sends and button edits use a separate FIFO outbox for each chat, so a
slow Telegram request does not block Codex events, incoming commands, or other
chats. Shutdown terminates Codex before allowing up to one second for queued
Telegram deliveries, then cancels and waits for unfinished sends. Delivery errors are logged;
shutdown notices are best effort. A Codex RPC transport timeout or invalid
response stops the bridge to avoid continuing with an uncertain running turn;
explicit server RPC rejections are reported to the chat without disconnecting.

Command and file-change approval requests show Allow and Deny buttons. A decision
applies only to that exact pending request, its Telegram chat and message, and its
current Codex thread and turn. Only the Telegram user who started the turn may
decide. Completed, interrupted, resolved, or already answered requests cannot be
authorized by an old button. Requests that cannot be associated with an initiating
user and turn are declined. Unsupported server requests receive an explicit
protocol rejection and are reported when their chat is known.

Sessions and pending approvals are kept in memory and reset on restart. `/delete`
removes only the current session from the bridge's in-memory list; saved Codex
thread files are retained. If no sessions remain, `/init` or the next text prompt
creates a fresh session. Deleting without an active session reports that there
is nothing to delete. Independent `/exec` tasks are unaffected. The session list
does not offer a command to select an earlier thread; deleting the current
session reactivates the most recent remaining one. Group members share their
chat's session. By default, any member can submit prompts or interrupt it;
`--allowed-user-id` restricts those actions to the selected account. There is no
separate chat allowlist. Use a bot whose access matches the intended audience
and the permissions of the Codex process. Media prompts and interactive server
requests other than command/file approvals are not supported. One-off `/exec` uses the
noninteractive exec transport and does not offer Telegram approval buttons.

## Logging

The `codebridge` and standalone `tgbot` binaries initialize `tracing` and write
timestamped logs to stderr, with levels, module targets, and fields such as chat,
thread, turn, and RPC IDs. Libraries emit events through the caller's subscriber.
The default filter for `exec` and `bridge` is `warn,codebridge=info,codebridge_core=info,tgbot=info,codexbridge=info`. Application
lifecycle events are visible, while dependencies log warnings and errors.
`share` defaults to `warn` and writes its instructions to stderr, leaving stdout
for the session list or a single URL.

Set `RUST_LOG` to override the filter, for example:

```sh
RUST_LOG=warn,codebridge=debug,codebridge_core=debug,codexbridge=debug,tgbot=debug cargo run -p codebridge -- bridge
RUST_LOG=error cargo run -p tgbot
RUST_LOG=off ./target/release/codebridge exec "Explain the project"
```

Missing or invalid filters use the default. Normal `codebridge exec` lifecycle
events use debug level, preserving its raw stdout and stderr forwarding by
default. `RUST_LOG=off` disables application logs, including error diagnostics;
Codex subprocess output and exit codes are still forwarded. The standalone
receiver continues to print incoming events to stdout. Lifecycle events use
metadata without logging prompt text, message bodies, bot tokens, or proxy URLs.

## Workspace and development

- `src/`: CLI, sharing server, and composition of the Telegram and Codex adapters.
- `ui/`: browser HTML, CSS, and JavaScript for chat, file previews, and snapshots.
  Cargo embeds these assets into the executable. Rebuild after editing them.
  There is no frontend build step.
- `crates/core/`: bot/agent traits, session stores, shared events, and the generic session/approval bridge.
- `crates/codexbridge/`: Codex transports, session history, event normalization, and the `CodeAgent` implementation.
- `crates/tgbot/`: Telegram transport, message classification/rendering, and the `Bot` implementation.
- `tests/`: process-level Codebridge CLI tests.

Run from the repository root:

```sh
cargo build --workspace
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all -- --check
```

For the sharing tests, run `cargo test -p codebridge --test share --test interactive`
and `cargo test -p codexbridge --test history --test interactive`. The Unix integration tests use
Python 3 fixtures and synthetic messages. They exercise both loopback and
all-interface listeners. If your environment proxies HTTP, include `127.0.0.1,localhost`
in `NO_PROXY` so the existing Telegram tests reach their local test servers.

The workspace uses Rust's built-in test framework, Rustfmt (`rustfmt.toml`), and
Clippy. Install the development tools with `rustup component add rustfmt clippy`.
To format just the Codebridge implementation, run:

```sh
rustfmt --edition 2024 src/main.rs src/bridge.rs
```

Keep `Cargo.lock` under version control for reproducible executable builds. It
selects `psm` 0.1.28 because the archive writer used by later releases needs
language features unavailable on Rust 1.85. Never commit bot tokens or private
Codex configuration.

The workspace patches `proc-macro-error2` 2.0.1 with a vendored copy containing the
`proc_macro` visibility fix proposed in [upstream PR #14](https://github.com/GnomedDev/proc-macro-error-2/pull/14).
This resolves Rust's future-incompatibility warning without suppressing it. The
vendored crate's `PATCH.md` records its origin and the change.

The standalone Telegram event receiver remains available as `cargo run -p tgbot`;
it also requires `TELOXIDE_TOKEN`. Library callers can use `tgbot::run(bot, sender)`
and `tgbot::send(bot, message)` independently of the Codebridge CLI.

## Core library

`crates/core` is named `codebridge-core` within this workspace and imported
as `codebridge_core`. It defines `Bot` and `CodeAgent`, normalized incoming events
and agent output, and `Bridge<B, A, S>` for composing any implementations of those
traits. The core depends on Tokio and tracing; it contains no Telegram SDK types,
Codex wire messages, credentials, or process-launch configuration.

The CLI composes `tgbot::TelegramBot` and `codexbridge::CodexAgent` through this
bridge. Session management, independent tasks, access checks, approvals, ordered
chat deliveries, and shutdown all run in the shared implementation. Existing
standalone Telegram and raw Codex APIs remain available.

Session history uses an async `Store` trait with a generic associated
`Session<'a>` type for borrowed or owned history handles. `Bridge::new` defaults to `Memory`,
whose clones share histories; `.with_store(store)` accepts another backend.
The bridge restores saved session IDs at startup and persists changes before
acknowledging them. Active turns and approvals remain scoped to the current run.
The CLI uses the default memory store, so its session list resets on restart.

See [the core API guide](docs/core.md) for the adapter contracts, a composition
example, and cancellation requirements. Run the provider-independent tests with
`cargo test -p codebridge-core`.

## Telegram library

Set `TELOXIDE_TOKEN`, then run `cargo run -p tgbot` to poll Telegram and print
incoming events without starting Codex. The library exposes
`tgbot::run(bot, sender)` to forward those events through a bounded Tokio channel
to a consuming application.

The standalone receiver also honors `TELOXIDE_PROXY`, with the same standard
proxy environment fallback:

```sh
TELOXIDE_PROXY=socks5h://127.0.0.1:1080 cargo run -p tgbot
```

Library callers can use `tgbot::create_bot(token, proxy)` to build a bot with the
same configuration. Pass `Some("http://127.0.0.1:8080")` for an explicit proxy or
`None` to use `TELOXIDE_PROXY` and then reqwest's standard proxy settings. The
function returns a result so invalid configuration can be reported before
starting other processes. Pass the resulting bot and its clones to
`tgbot::run`, `tgbot::send`, and other Telegram operations to retain the selected
proxy.

`IncomingMessage` distinguishes three kinds of events:

- `Raw`: ordinary text, media, and unrecognized commands, preserving the Telegram message.
- `Command`: `/sessions`, `/interrupt`, `/init`, `/new`, `/delete`, or `/exec <prompt>`, preserving the command and message.
- `ApprovalSignal`: `Allow` or `Deny`, preserving the Telegram callback query.

Commands addressed to this bot, such as `/sessions@your_bot`, are also recognized.
Approval signals come from inline buttons with callback data `allow` or `deny`;
use `ApprovalSignal::callback_data()` when constructing those buttons. Plain text
`allow` or `deny` remains a raw message. Callback queries are acknowledged, and
unrecognized callback data is ignored. Commands are registered with Telegram at
startup; session behavior and approval authorization belong to the consuming
application.

Run the message classification tests with `cargo test -p tgbot --test messages`.

## Agent output library

`OutgoingMessage` wraps the agent's JSONL stdout together with its destination
Telegram chat ID. Pass complete JSONL records and the originating chat ID to the
send function:

```rust
let message = tgbot::OutgoingMessage::from_stdout(chat_id, stdout);
tgbot::send(&bot, &message).await?;
```

`codexbridge` recognizes completed items from both `codex exec --json` and the
app-server protocol. Agent replies and plans are rendered from Markdown into
Telegram HTML, including bold headings, bold and italic text, strikethrough,
links, lists, quotations, and code blocks. Command results use literal code
blocks; file changes and errors get labeled messages. Raw JSON, protocol
bookkeeping, and incremental deltas are omitted; completed items supply the
authoritative text.

Each nonempty completed entry produces one Telegram message. Inline messages
support up to 4096 UTF-16 code units of visible text and have balanced HTML tags,
intact entities, and complete Unicode characters. Messages with more than five
rendered lines are wrapped in an expandable quote by default. Telegram's Expand
control reveals the full inline message. Trailing blank lines are ignored when
applying the threshold. Any Markdown quotations in a collapsed entry become part
of its expandable quote. Code blocks in a collapsed entry keep their full text
and line breaks as part of the expandable quote.

Entries exceeding the inline text limit are sent as one UTF-8 `.txt` attachment
containing the entire entry. Open the attachment to read the full content.
HTML from agent text is escaped. Empty output sends no messages.
Invalid JSONL reports its line number before anything is sent, and Telegram
send errors propagate to the library caller. Codebridge handles transport,
output buffering, and ordered delivery separately.

Use `tgbot::render_jsonl(&stdout)` to inspect the full HTML preview for each entry,
including oversized entries. The send function selects inline delivery or a text
attachment. Test normalization with `cargo test -p codexbridge` and formatting
with `cargo test -p tgbot --lib`.
