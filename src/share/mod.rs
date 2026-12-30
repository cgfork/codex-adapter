mod files;
mod interactive;
mod page;

use std::{
    future::Future,
    io::{self, Write},
    net::{Ipv4Addr, SocketAddr, UdpSocket},
    path::PathBuf,
    time::Duration,
};

use axum::{Router, body::Bytes, response::Html, routing::get};
use clap::{ArgGroup, Args, ValueEnum, builder::TypedValueParser, error::ErrorKind};
use codebridge_core::BridgeResult;
use codexbridge::{AppServer, Codex, SessionMessage};
use tokio::net::TcpListener;
use url::Url;

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum, serde::Serialize)]
#[serde(rename_all = "lowercase")]
enum CommandDetails {
    /// Show generic progress only
    Off,
    /// Show command lines, relative directories, status, exit codes and timing
    Commands,
    /// Also show terminal output, which can contain private data
    Full,
}

#[derive(Args, Debug)]
#[command(group(
    ArgGroup::new("listing")
        .args(["list", "archived"])
        .multiple(true)
        .conflicts_with_all(["session_id", "public", "advertise_ip", "base_url", "port", "expires_in",
            "interactive", "file", "workspace_write", "allow_network", "command_details"])
))]
#[command(after_help = "\
Examples:
  codebridge share --list
  codebridge share <SESSION_ID>
  codebridge share <SESSION_ID> --public --port 8787
  codebridge share --interactive
  codebridge share <SESSION_ID> --interactive --workspace-write
  codebridge share <SESSION_ID> --interactive --allow-network
  codebridge share <SESSION_ID> --interactive --public --command-details full

The default is a local read-only snapshot. Interactive sharing branches the
saved history in its original project. Generated files linked by Codex can
appear in the viewer automatically. Use -C to choose another directory.
Command network access and project edits are disabled by default.
Anyone with an interactive link can send prompts using your Codex account.
Share only with trusted people. Direct HTTP is unencrypted. Keep Codebridge
running while sharing.")]
pub(crate) struct Options {
    /// Saved session to share or branch from. Omit for a new interactive chat
    #[arg(
        value_name = "SESSION_ID",
        required_unless_present_any = ["list", "archived", "interactive"],
        value_parser = session_id
    )]
    session_id: Option<String>,

    /// List saved session IDs and titles locally, then exit
    #[arg(long)]
    list: bool,

    /// List archived sessions instead of active sessions
    #[arg(long, requires = "list")]
    archived: bool,

    /// Open a live Codex chat with a generated-file viewer
    #[arg(long)]
    interactive: bool,

    /// Also show a file under the active project directory (repeatable)
    #[arg(long, value_name = "PATH", requires = "interactive")]
    file: Vec<PathBuf>,

    /// Let interactive prompts edit files in the active project
    #[arg(long, requires = "interactive")]
    workspace_write: bool,

    /// Allow Codex commands to reach the network, including internal services
    #[arg(long, requires = "interactive")]
    allow_network: bool,

    /// Live commands (default: full locally, commands for --public or --base-url)
    #[arg(long, value_enum, requires = "interactive", value_name = "MODE")]
    command_details: Option<CommandDetails>,

    /// Serve HTTP on all IPv4 interfaces (0.0.0.0) and print a direct link
    #[arg(long, conflicts_with = "base_url")]
    public: bool,

    /// Choose the IPv4 address printed in the --public URL (e.g. a VPN address)
    #[arg(long, value_name = "IPV4", requires = "public", conflicts_with = "base_url", value_parser = advertised_ip)]
    advertise_ip: Option<Ipv4Addr>,

    /// HTTPS origin of your reverse proxy forwarding to --port
    #[arg(long, value_name = "ORIGIN", requires = "port", value_parser = HttpsOrigin)]
    base_url: Option<String>,

    /// Listen on this TCP port (default: automatically chosen)
    #[arg(long, value_parser = clap::value_parser!(u16).range(1..))]
    port: Option<u16>,

    /// Stop serving after this many seconds
    #[arg(
        long,
        value_name = "SECONDS",
        default_value_t = 86_400,
        value_parser = clap::value_parser!(u32).range(1..)
    )]
    expires_in: u32,
}

impl Options {
    fn command_details(&self) -> CommandDetails {
        self.command_details.unwrap_or_else(|| {
            if self.public || self.base_url.is_some() {
                CommandDetails::Commands
            } else {
                CommandDetails::Full
            }
        })
    }
}

fn session_id(value: &str) -> Result<String, &'static str> {
    if value.is_empty() || value.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("select a session ID from codebridge share --list");
    }
    Ok(value.to_owned())
}

fn usable_host(ip: &Ipv4Addr) -> bool {
    !ip.is_unspecified() && !ip.is_loopback() && !ip.is_multicast() && !ip.is_broadcast()
}

fn advertised_ip(value: &str) -> Result<Ipv4Addr, &'static str> {
    value
        .parse()
        .ok()
        .filter(usable_host)
        .ok_or("expected a non-loopback unicast IPv4 address")
}

// A plain clap value parser echoes the rejected input, including credentials.
#[derive(Clone)]
struct HttpsOrigin;

impl TypedValueParser for HttpsOrigin {
    type Value = String;

    fn parse_ref(
        &self,
        _: &clap::Command,
        _: Option<&clap::Arg>,
        value: &std::ffi::OsStr,
    ) -> Result<String, clap::Error> {
        value
            .to_str()
            .and_then(|s| Url::parse(s).ok())
            .filter(|url| {
                url.scheme() == "https"
                    && url.host().is_some()
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.path() == "/"
                    && url.query().is_none()
                    && url.fragment().is_none()
            })
            .map(|url| url.origin().ascii_serialization())
            .ok_or_else(|| {
                clap::Error::raw(
                    ErrorKind::ValueValidation,
                    "--base-url requires an HTTPS origin such as https://share.example.com",
                )
            })
    }
}

pub(crate) async fn run(
    codex: Codex,
    options: Options,
    cwd_explicit: bool,
    shutdown: impl Future<Output = io::Result<()>>,
) -> BridgeResult<()> {
    // Service managers commonly stop processes with SIGTERM.
    #[cfg(unix)]
    let shutdown = async move {
        use tokio::signal::unix::{SignalKind, signal};
        let mut terminate = signal(SignalKind::terminate())?;
        tokio::select! {
            result = shutdown => result,
            _ = terminate.recv() => Ok(()),
        }
    };
    tokio::pin!(shutdown);
    let Some(mut server) = AppServer::start_with_shutdown(&codex, shutdown.as_mut()).await? else {
        return Ok(());
    };
    if options.interactive {
        let result = interactive::run(
            &mut server,
            codex,
            &options,
            cwd_explicit,
            shutdown.as_mut(),
        )
        .await;
        let stopped = server.shutdown().await;
        result?;
        return stopped;
    }
    let result = tokio::select! {
        biased;
        status = &mut shutdown => {
            server.shutdown().await?;
            return Ok(status?);
        }
        result = load(&mut server, &options) => result,
    };
    // No Codex connection or access to other sessions is needed by the web server.
    let stopped = server.shutdown().await;
    drop(server);
    let messages = result?;
    stopped?;
    let Some(messages) = messages else {
        return Ok(());
    };
    let page = Bytes::from(page::render(&messages));
    drop(messages);
    tokio::select! {
        biased;
        status = &mut shutdown => status,
        result = serve(&options, |path| snapshot(path, page)) => result,
    }?;
    Ok(())
}

async fn load(
    server: &mut AppServer,
    options: &Options,
) -> BridgeResult<Option<Vec<SessionMessage>>> {
    if let Some(id) = &options.session_id {
        let messages = server.read_session(id).await.map_err(|error| {
            io::Error::other(format!(
                "could not read saved Codex session: {error}. Check the ID with codebridge share --list"
            ))
        })?;
        return Ok(Some(messages));
    }
    let sessions = server.list_sessions(options.archived).await?;
    if sessions.is_empty() {
        eprintln!("No saved Codex sessions found.");
    }
    let mut out = io::stdout().lock();
    for session in sessions {
        writeln!(out, "{}\t{}", session.id, session.label)?;
    }
    out.flush()?;
    Ok(None)
}

// Ask the OS which source address it would use for a route to TEST-NET-1.
// UDP connect selects a route locally. No DNS lookup or datagram is needed.
fn network_ipv4() -> Option<Ipv4Addr> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket.connect((Ipv4Addr::new(192, 0, 2, 1), 9)).ok()?;
    match socket.local_addr().ok()? {
        SocketAddr::V4(addr) if usable_host(addr.ip()) => Some(*addr.ip()),
        _ => None,
    }
}

async fn serve(options: &Options, build: impl FnOnce(&str) -> Router) -> io::Result<()> {
    let bind_ip = if options.public {
        Ipv4Addr::UNSPECIFIED
    } else {
        Ipv4Addr::LOCALHOST
    };
    let listener = TcpListener::bind((bind_ip, options.port.unwrap_or(0))).await?;
    let address = listener.local_addr()?;
    if options.interactive {
        eprintln!(
            "Interactive link. Anyone with access can use your Codex account and ask about project files."
        );
        match options.command_details() {
            CommandDetails::Off => {}
            CommandDetails::Commands => eprintln!(
                "Live command lines are visible. Use --command-details full for output or --command-details off to hide commands."
            ),
            CommandDetails::Full => eprintln!(
                "Live commands and output are visible to everyone with the link. Automatic redaction can miss sensitive data."
            ),
        }
        if options.allow_network {
            eprintln!(
                "Command network access requested. Link holders can ask Codex to contact services reachable from this computer."
            );
        } else {
            eprintln!(
                "Codex command network access is off. Use --allow-network for trusted network tasks."
            );
        }
        if options.workspace_write {
            eprintln!(
                "Workspace writes enabled. People with the link can ask Codex to edit your project."
            );
        }
    } else if options.public || options.base_url.is_some() {
        eprintln!("Anyone who can reach this link can read the snapshot. Check it before sharing.");
    }
    let origin = if options.public {
        eprintln!(
            "Listening on {address} (all IPv4 interfaces). HTTP is unencrypted. Use a trusted network."
        );
        let host = options.advertise_ip.or_else(network_ipv4).unwrap_or_else(|| {
            eprintln!("No network address detected. For a shareable URL, replace 127.0.0.1 with this computer's IPv4 address or restart with --advertise-ip.");
            Ipv4Addr::LOCALHOST
        });
        format!("http://{host}:{}", address.port())
    } else if let Some(origin) = &options.base_url {
        origin.clone()
    } else {
        eprintln!("Local access only. Use --public for direct access from other devices.");
        format!("http://{address}")
    };
    let mut random = [0; 16];
    getrandom::fill(&mut random).map_err(io::Error::other)?;
    let mut path = format!("/s/{:032x}", u128::from_be_bytes(random));
    if options.interactive {
        path.push('/');
    }
    let app = build(&path);

    let lifetime = match options.expires_in {
        86_400 => "24 hours".to_owned(),
        1 => "1 second".to_owned(),
        seconds => format!("{seconds} seconds"),
    };
    eprintln!(
        "Keep Codebridge running. The link expires in {lifetime}. Press Ctrl-C to stop early."
    );
    writeln!(io::stdout().lock(), "{origin}{path}")?;
    io::stdout().flush()?;
    tokio::select! {
        result = axum::serve(listener, app) => result,
        () = tokio::time::sleep(Duration::from_secs(options.expires_in.into())) => Ok(()),
    }
}

fn snapshot(path: &str, page: Bytes) -> Router {
    Router::new().route(
        path,
        get(async move || {
            (
                [
                    ("cache-control", "private, no-store"),
                    ("referrer-policy", "no-referrer"),
                    ("x-content-type-options", "nosniff"),
                    ("x-robots-tag", "noindex, nofollow, noarchive"),
                    ("content-security-policy", "default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'"),
                ],
                Html(page),
            )
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::CommandDetails;
    use crate::{Cli, Command};
    use clap::Parser;

    #[test]
    fn shared_links_require_an_explicit_choice_to_show_command_output() {
        for (args, expected) in [
            (&[][..], CommandDetails::Full),
            (&["--public"], CommandDetails::Commands),
            (
                &["--base-url", "https://example.org", "--port", "8080"],
                CommandDetails::Commands,
            ),
            (
                &["--public", "--command-details", "full"],
                CommandDetails::Full,
            ),
            (&["--command-details", "off"], CommandDetails::Off),
        ] {
            let cli = Cli::try_parse_from(
                ["codebridge", "share", "--interactive"]
                    .into_iter()
                    .chain(args.iter().copied()),
            )
            .unwrap();
            let Command::Share(options) = cli.command else {
                unreachable!()
            };
            assert_eq!(options.command_details(), expected, "{args:?}");
        }
    }
}
