use std::fmt;
use std::io::Write as _;
use std::path::PathBuf;
use std::str::FromStr as _;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand, ValueEnum};
use mux_acp::{
    AgentConfigValueSelection, AgentContext, AgentContextKind, AgentPrompt, AgentSessionStatus,
    AgentSpec, AgentTimelineItem,
};
use mux_client::Client;
use mux_protocol::{CreateSession, HostInfo, ServerEvent, SessionSelector, SpawnCommand};
use mux_terminal::TerminalSize;
use mux_workspace::{AgentSessionId, Direction, PaneId, SessionId, SplitAxis, WorkspaceCommand};
use serde::Serialize;
use tokio::io::AsyncReadExt as _;

mod fleet;
mod forward;
mod hosts;
mod pane_ops;
mod server;
mod stdio;
mod target;

#[derive(Parser)]
#[command(
    name = "muxctl",
    about = "Drive the Mux workspace daemon: sessions, panes, hosts, tunnels, and coding agents"
)]
struct Arguments {
    /// Override the per-user state directory (for local socket, hosts.json, server-token).
    #[arg(long, global = true)]
    state_dir: Option<PathBuf>,

    /// Target host: saved alias, Tailscale peer, `~/.ssh/config` alias, or URI
    /// (`ssh://...`, `mux://...`, `tailscale://...`). Falls back to `MUX_HOST`.
    #[arg(short = 'H', long, global = true, value_name = "TARGET")]
    host: Option<String>,

    /// Bearer authentication token for TCP/Tailscale daemons. Falls back to
    /// `MUX_AUTH_TOKEN`, saved host token, or `<state_dir>/server-token` on loopback.
    #[arg(long, global = true, value_name = "TOKEN")]
    auth_token: Option<String>,

    /// Emit machine-readable JSON output.
    #[arg(long, global = true)]
    json: bool,

    #[command(subcommand)]
    command: Command,
}

impl fmt::Debug for Arguments {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Arguments")
            .field("state_dir", &self.state_dir)
            .field("host", &self.host)
            .field(
                "auth_token",
                &self.auth_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field("json", &self.json)
            .field("command", &self.command)
            .finish()
    }
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Verify that the daemon is accepting requests.
    Health,
    /// List live sessions.
    List,
    /// Create a session containing independent PTYs.
    New {
        #[arg(long)]
        name: String,
        #[arg(long, default_value_t = 2)]
        panes: u16,
        #[arg(long)]
        cwd: Option<PathBuf>,
        #[arg(long)]
        program: Option<PathBuf>,
        #[arg(last = true)]
        args: Vec<String>,
    },
    /// Print the current attach snapshot as JSON.
    Inspect { session: String },
    /// Attach stdin/stdout to one pane as a development harness.
    Attach {
        session: String,
        #[arg(long)]
        pane: Option<PaneId>,
    },
    /// Capture recent plain-text lines from a pane.
    Capture {
        session: String,
        /// Target pane id or prefix (defaults to the focused pane).
        #[arg(long)]
        pane: Option<String>,
        /// Number of recent lines to capture.
        #[arg(long, default_value_t = 100)]
        lines: u32,
    },
    /// Split a pane horizontally (`right`) or vertically (`down`).
    Split {
        session: String,
        /// Target pane id or prefix to split (defaults to the focused pane).
        #[arg(long)]
        pane: Option<String>,
        /// Direction to place the new pane.
        #[arg(long, value_enum, default_value_t = pane_ops::SplitDirection::Right)]
        axis: pane_ops::SplitDirection,
    },
    /// Run a command in a pane, optionally waiting for it to finish.
    Run {
        session: String,
        /// Target pane id or prefix (defaults to the focused pane).
        #[arg(long)]
        pane: Option<String>,
        /// Wait for the command to finish (`PaneCommandFinished` / pane exit).
        #[arg(long)]
        wait: bool,
        /// Maximum seconds to wait when `--wait` is set.
        #[arg(long, default_value_t = 300)]
        timeout_secs: u64,
        /// Command and arguments to execute in the pane.
        #[arg(required = true, trailing_var_arg = true)]
        command: Vec<String>,
    },
    /// Upload a local file to the daemon host's staging directory.
    Upload {
        /// Path to the local regular file to upload.
        local_path: PathBuf,
    },
    /// Type text into a pane (the focused one unless --pane is given).
    Type {
        session: String,
        #[arg(long)]
        pane: Option<PaneId>,
        /// Pause between characters, as if typed by hand.
        #[arg(long, default_value_t = 0)]
        delay_ms: u64,
        /// Press Return after the text.
        #[arg(long)]
        enter: bool,
        text: String,
    },
    /// Change the workspace as the window's keys would.
    Do { session: String, action: Action },
    /// Rename the active tab.
    RenameTab { session: String, name: String },
    /// Rename a live session.
    Rename { session: SessionId, name: String },
    /// Kill a live session and all of its PTYs.
    Kill { session: SessionId },
    /// Bridge raw Mux protocol bytes between stdin/stdout and the local `daemon.sock`
    /// (used by SSH stdio tunneling; auto-starts local `muxd` if needed).
    Stdio,
    /// Manage saved hosts, discover Tailscale/`~/.ssh/config` hosts, and ping remotes.
    Hosts {
        #[command(subcommand)]
        command: Option<hosts::HostsCommand>,
    },
    /// List listening TCP ports detected on the daemon host.
    Ports,
    /// Forward TCP ports over the Mux connection (`-L` local, `-R` reverse).
    Forward {
        /// Local forward: `[bind_addr:]local_port:target_host:target_port` (repeatable).
        #[arg(short = 'L', long = "local", value_name = "SPEC")]
        local: Vec<String>,
        /// Reverse forward: `[bind_addr:]remote_port:local_host:local_port` (repeatable).
        #[arg(short = 'R', long = "remote", value_name = "SPEC")]
        reverse: Vec<String>,
    },
    /// Inspect local daemon server status or manage `<state_dir>/server-token`.
    Server {
        #[command(subcommand)]
        command: Option<server::ServerCommand>,
    },
    /// List daemon-owned ACP agent sessions.
    AgentList,
    /// Turn a pane (the focused one unless --pane is given) into an agent pane.
    AgentPane {
        session: String,
        #[arg(long)]
        pane: Option<PaneId>,
        #[arg(long, value_enum, default_value_t = Agent::Claude)]
        agent: Agent,
        /// Working directory for the agent (the pane's own by default).
        #[arg(long)]
        cwd: Option<PathBuf>,
    },
    /// Wait until an agent is idle, having ended at least --turns prompt turns.
    AgentWait {
        session: AgentSessionId,
        #[arg(long, default_value_t = 0)]
        turns: usize,
        #[arg(long, default_value_t = 60)]
        timeout_secs: u64,
    },
    /// Start a persistent Codex ACP session.
    AgentNew {
        #[arg(long)]
        cwd: Option<PathBuf>,
    },
    /// Send a prompt to a persistent ACP agent session.
    AgentPrompt {
        session: AgentSessionId,
        /// Diagnostic terminal context attached as a separate ACP content block.
        #[arg(long)]
        terminal_context: Option<String>,
        prompt: String,
    },
    /// Cancel the active turn in an ACP agent session.
    AgentCancel { session: AgentSessionId },
    /// Run an agent-advertised ACP authentication method.
    AgentLogin {
        session: AgentSessionId,
        method: String,
    },
    /// Set an ACP session mode.
    AgentMode {
        session: AgentSessionId,
        mode: String,
    },
    /// Set an ACP session configuration option.
    AgentConfig {
        session: AgentSessionId,
        config: String,
        value: String,
        #[arg(long)]
        boolean: bool,
    },
    /// End the external process for an ACP agent session.
    AgentEnd { session: AgentSessionId },
    /// The coding agents running in terminal panes: list them, wait on
    /// them, prompt them and read them.
    Fleet {
        #[command(subcommand)]
        command: Option<fleet::FleetCommand>,
    },
    /// Put Mux's hooks into coding agents, or take them out.
    Hooks {
        #[command(subcommand)]
        command: Option<fleet::HooksCommand>,
    },
    /// What an installed hook runs. Reads the agent's hook input from
    /// standard input and reports it for this pane; prints nothing.
    #[command(hide = true)]
    Hook {
        agent: String,
        event: Option<String>,
    },
}

#[derive(Serialize)]
struct HealthOutput<'a> {
    healthy: bool,
    daemon_pid: u32,
    host_info: &'a HostInfo,
    target: &'a str,
}

#[tokio::main]
#[allow(clippy::too_many_lines)] // Flat CLI dispatch is clearer than one wrapper per subcommand.
async fn main() -> Result<()> {
    let arguments = Arguments::parse();
    let json = arguments.json;

    // Commands that need no daemon connection upfront.
    let command = match arguments.command {
        Command::Hook { agent, event } => {
            mux_client::hook::run(&agent, event.as_deref()).await;
            return Ok(());
        }
        Command::Hooks { command } => return fleet::hooks(command),
        Command::Stdio => {
            let (state_dir, socket) = target::resolve_local_paths(
                arguments.state_dir.as_deref(),
                std::env::var_os("MUX_SOCKET").as_deref(),
            )?;
            return stdio::run(&state_dir, &socket).await;
        }
        Command::Hosts { command } => {
            let (state_dir, socket) = target::resolve_local_paths(
                arguments.state_dir.as_deref(),
                std::env::var_os("MUX_SOCKET").as_deref(),
            )?;
            let auth_token = target::effective_auth_token(arguments.auth_token.as_deref());
            return hosts::run(command, &state_dir, &socket, auth_token.as_deref(), json).await;
        }
        Command::Server { command } => {
            let (state_dir, socket) = target::resolve_local_paths(
                arguments.state_dir.as_deref(),
                std::env::var_os("MUX_SOCKET").as_deref(),
            )?;
            return server::run(command, &state_dir, &socket, json).await;
        }
        command => command,
    };

    // Resolve local state_dir/socket and optional remote `-H`/`MUX_HOST` target.
    let (state_dir, local_socket) = target::resolve_local_paths(
        arguments.state_dir.as_deref(),
        std::env::var_os("MUX_SOCKET").as_deref(),
    )?;
    let host_arg = target::effective_host_arg(arguments.host.as_deref());
    let auth_token = target::effective_auth_token(arguments.auth_token.as_deref());
    let resolved = target::resolve_target(
        host_arg.as_deref(),
        auth_token.as_deref(),
        &state_dir,
        &local_socket,
    )
    .await?;

    let mut client = Client::connect_target(&resolved.transport, "muxctl")
        .await
        .with_context(|| format!("connect to daemon at {}", resolved.display))?;

    match command {
        Command::Health => {
            client.health().await?;
            if json {
                let out = HealthOutput {
                    healthy: true,
                    daemon_pid: client.daemon_pid(),
                    host_info: client.host_info(),
                    target: &resolved.display,
                };
                println!("{}", serde_json::to_string_pretty(&out)?);
            } else {
                println!("muxd {} is healthy", client.daemon_pid());
            }
        }
        Command::List => {
            let sessions = client.list_sessions().await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&sessions)?);
            } else {
                for session in sessions {
                    println!(
                        "{}\t{}\t{} panes",
                        session.id, session.name, session.pane_count
                    );
                }
            }
        }
        Command::New {
            name,
            panes,
            cwd,
            program,
            args,
        } => {
            let cwd = cwd.unwrap_or(std::env::current_dir()?);
            let program = program
                .or_else(|| std::env::var_os("SHELL").map(PathBuf::from))
                .unwrap_or_else(|| PathBuf::from("/bin/sh"));
            let session = client
                .create_session(CreateSession {
                    name,
                    cwd,
                    command: SpawnCommand {
                        program,
                        args,
                        environment: Vec::new(),
                    },
                    initial_panes: panes,
                    initial_size: TerminalSize::default(),
                })
                .await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&session)?);
            } else {
                println!(
                    "{}\t{}\t{} panes",
                    session.id, session.name, session.pane_count
                );
            }
        }
        Command::Inspect { session } => {
            let attachment = client.attach(parse_session_selector(&session)).await?;
            println!("{}", serde_json::to_string_pretty(&attachment)?);
        }
        Command::Attach { session, pane } => {
            attach(&mut client, parse_session_selector(&session), pane).await?;
        }
        Command::Capture {
            session,
            pane,
            lines,
        } => {
            pane_ops::run_capture(
                &mut client,
                parse_session_selector(&session),
                pane.as_deref(),
                lines,
                json,
            )
            .await?;
        }
        Command::Split {
            session,
            pane,
            axis,
        } => {
            pane_ops::run_split(
                &mut client,
                parse_session_selector(&session),
                pane.as_deref(),
                axis,
                json,
            )
            .await?;
        }
        Command::Run {
            session,
            pane,
            wait,
            timeout_secs,
            command,
        } => {
            pane_ops::run_command_cli(
                &mut client,
                parse_session_selector(&session),
                pane.as_deref(),
                wait,
                timeout_secs,
                &command,
                json,
            )
            .await?;
        }
        Command::Upload { local_path } => {
            pane_ops::run_upload(&mut client, &local_path, json).await?;
        }
        Command::Ports => {
            forward::run_ports(&mut client, json).await?;
        }
        Command::Forward { local, reverse } => {
            forward::run_forward(&mut client, &local, &reverse, json).await?;
        }
        Command::Type {
            session,
            pane,
            delay_ms,
            enter,
            text,
        } => {
            let attachment = client.attach(parse_session_selector(&session)).await?;
            let pane_id = match pane {
                Some(pane) => pane,
                None => {
                    attachment
                        .session
                        .active_tab()
                        .context("attached session has no active tab")?
                        .focused_pane
                }
            };
            let mut text = text;
            if enter {
                text.push('\r');
            }
            if delay_ms == 0 {
                client.write_input(pane_id, text.into_bytes()).await?;
            } else {
                let delay = std::time::Duration::from_millis(delay_ms);
                for character in text.chars() {
                    client
                        .write_input(pane_id, character.to_string().into_bytes())
                        .await?;
                    tokio::time::sleep(delay).await;
                }
            }
            // The input is sent unacknowledged; a request after it returns
            // once the daemon has taken it.
            client.health().await?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "pane_id": pane_id,
                        "sent": true,
                    }))?
                );
            }
        }
        Command::Do { session, action } => {
            let attachment = client.attach(parse_session_selector(&session)).await?;
            let updated = client
                .workspace_command(attachment.session.id, action.command())
                .await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&updated)?);
            }
        }
        Command::RenameTab { session, name } => {
            let attachment = client.attach(parse_session_selector(&session)).await?;
            let updated = client
                .workspace_command(attachment.session.id, WorkspaceCommand::RenameTab(name))
                .await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&updated)?);
            }
        }
        Command::Rename { session, name } => {
            client.rename_session(session, name.clone()).await?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "session_id": session,
                        "name": name,
                    }))?
                );
            } else {
                println!("session renamed to {name}");
            }
        }
        Command::Kill { session } => {
            client.kill_session(session).await?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "session_id": session,
                        "killed": true,
                    }))?
                );
            } else {
                println!("session killed");
            }
        }
        Command::AgentList => {
            println!(
                "{}",
                serde_json::to_string_pretty(&client.list_agent_sessions().await?)?
            );
        }
        Command::AgentPane {
            session,
            pane,
            agent,
            cwd,
        } => {
            let attachment = client.attach(parse_session_selector(&session)).await?;
            let pane_id = match pane {
                Some(pane) => pane,
                None => {
                    attachment
                        .session
                        .active_tab()
                        .context("attached session has no active tab")?
                        .focused_pane
                }
            };
            let spec = agent.spec().resolve_runtime_environment();
            let agent = client.start_agent_for_pane(spec, pane_id, cwd).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&agent)?);
            } else {
                println!("{}", agent.id);
            }
        }
        Command::AgentWait {
            session,
            turns,
            timeout_secs,
        } => {
            agent_wait(&mut client, session, turns, timeout_secs).await?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "session_id": session,
                        "idle": true,
                    }))?
                );
            }
        }
        Command::AgentNew { cwd } => {
            let cwd = cwd.unwrap_or(std::env::current_dir()?);
            let agent = client.start_agent(AgentSpec::codex(), cwd).await?;
            println!("{}", serde_json::to_string_pretty(&agent)?);
        }
        Command::AgentPrompt {
            session,
            terminal_context,
            prompt,
        } => {
            let context = terminal_context.map_or_else(Vec::new, |text| {
                vec![AgentContext {
                    kind: AgentContextKind::TerminalViewport,
                    pane_id: PaneId::new(),
                    label: "muxctl diagnostic terminal context".to_owned(),
                    text,
                }]
            });
            client
                .prompt_agent_with_context(
                    session,
                    AgentPrompt {
                        text: prompt,
                        context,
                        files: Vec::new(),
                    },
                )
                .await?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "session_id": session,
                        "accepted": true,
                    }))?
                );
            } else {
                println!("prompt accepted");
            }
        }
        Command::AgentCancel { session } => {
            client.cancel_agent(session).await?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "session_id": session,
                        "cancelled": true,
                    }))?
                );
            } else {
                println!("cancel requested");
            }
        }
        Command::AgentLogin { session, method } => {
            client.authenticate_agent(session, method).await?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "session_id": session,
                        "authentication_started": true,
                    }))?
                );
            } else {
                println!("authentication started");
            }
        }
        Command::AgentMode { session, mode } => {
            client.set_agent_mode(session, mode).await?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "session_id": session,
                        "mode_updated": true,
                    }))?
                );
            } else {
                println!("mode update requested");
            }
        }
        Command::AgentConfig {
            session,
            config,
            value,
            boolean,
        } => {
            let value = if boolean {
                AgentConfigValueSelection::Boolean(value.parse()?)
            } else {
                AgentConfigValueSelection::Choice(value)
            };
            client.set_agent_config(session, config, value).await?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "session_id": session,
                        "config_updated": true,
                    }))?
                );
            } else {
                println!("configuration update requested");
            }
        }
        Command::AgentEnd { session } => {
            client.close_agent(session).await?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "session_id": session,
                        "ended": true,
                    }))?
                );
            } else {
                println!("agent session ended");
            }
        }
        Command::Fleet { command } => fleet::run(&mut client, command, json).await?,
        Command::Hook { .. }
        | Command::Hooks { .. }
        | Command::Stdio
        | Command::Hosts { .. }
        | Command::Server { .. } => unreachable!("handled before connecting"),
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum Agent {
    Claude,
    Codex,
    Gemini,
    Copilot,
}

impl Agent {
    fn spec(self) -> AgentSpec {
        match self {
            Self::Claude => AgentSpec::claude(),
            Self::Codex => AgentSpec::codex(),
            Self::Gemini => AgentSpec::gemini(),
            Self::Copilot => AgentSpec::copilot(),
        }
    }
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum Action {
    SplitRight,
    SplitDown,
    FocusLeft,
    FocusRight,
    FocusUp,
    FocusDown,
    ClosePane,
    Zoom,
    NewTab,
    CloseTab,
    NextTab,
    PreviousTab,
}

impl Action {
    const fn command(self) -> WorkspaceCommand {
        match self {
            Self::SplitRight => WorkspaceCommand::SplitPane(SplitAxis::Horizontal),
            Self::SplitDown => WorkspaceCommand::SplitPane(SplitAxis::Vertical),
            Self::FocusLeft => WorkspaceCommand::FocusPane(Direction::Left),
            Self::FocusRight => WorkspaceCommand::FocusPane(Direction::Right),
            Self::FocusUp => WorkspaceCommand::FocusPane(Direction::Up),
            Self::FocusDown => WorkspaceCommand::FocusPane(Direction::Down),
            Self::ClosePane => WorkspaceCommand::ClosePane,
            Self::Zoom => WorkspaceCommand::TogglePaneZoom,
            Self::NewTab => WorkspaceCommand::NewTab,
            Self::CloseTab => WorkspaceCommand::CloseTab,
            Self::NextTab => WorkspaceCommand::NextTab,
            Self::PreviousTab => WorkspaceCommand::PreviousTab,
        }
    }
}

async fn agent_wait(
    client: &mut Client,
    session: AgentSessionId,
    turns: usize,
    timeout_secs: u64,
) -> Result<()> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(timeout_secs);
    loop {
        let sessions = client.list_agent_sessions().await?;
        let agent = sessions
            .iter()
            .find(|agent| agent.id == session)
            .with_context(|| format!("agent session not found: {session}"))?;
        let ended = agent
            .timeline
            .iter()
            .filter(|item| matches!(item, AgentTimelineItem::TurnEnded { .. }))
            .count();
        match agent.status {
            AgentSessionStatus::Idle if ended >= turns => return Ok(()),
            AgentSessionStatus::Starting
            | AgentSessionStatus::Authenticating
            | AgentSessionStatus::Idle
            | AgentSessionStatus::Working => {}
            status => bail!("agent is {status:?}"),
        }
        if std::time::Instant::now() >= deadline {
            bail!("agent still {:?} after {timeout_secs}s", agent.status);
        }
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    }
}

async fn attach(
    client: &mut Client,
    selector: SessionSelector,
    requested_pane: Option<PaneId>,
) -> Result<()> {
    let attachment = client.attach(selector).await?;
    let focused = attachment
        .session
        .active_tab()
        .context("attached session has no active tab")?
        .focused_pane;
    let pane_id = requested_pane.unwrap_or(focused);
    let pane = attachment
        .panes
        .iter()
        .find(|pane| pane.pane_id == pane_id)
        .with_context(|| format!("pane {pane_id} is not in the session"))?;

    let stdout = std::io::stdout();
    let mut output = stdout.lock();
    for chunk in &pane.terminal.replay {
        output.write_all(&chunk.bytes)?;
    }
    output.flush()?;
    drop(output);

    let mut stdin = tokio::io::stdin();
    let mut input = vec![0_u8; 16 * 1024];
    loop {
        enum Next {
            Input(std::io::Result<usize>),
            Event(Box<ServerEvent>),
            EventError(mux_client::ClientError),
        }

        let next = tokio::select! {
            result = stdin.read(&mut input) => Next::Input(result),
            result = client.next_event() => match result {
                Ok(event) => Next::Event(Box::new(event)),
                Err(error) => Next::EventError(error),
            },
        };

        match next {
            Next::Input(Ok(0)) => return Ok(()),
            Next::Input(Ok(length)) => {
                client
                    .write_input(pane_id, input[..length].to_vec())
                    .await?;
            }
            Next::Input(Err(error)) => return Err(error.into()),
            Next::Event(event) => match *event {
                ServerEvent::PaneOutput {
                    pane_id: event_pane,
                    bytes,
                    ..
                } if event_pane == pane_id => {
                    let stdout = std::io::stdout();
                    let mut output = stdout.lock();
                    output.write_all(&bytes)?;
                    output.flush()?;
                }
                ServerEvent::PaneExited {
                    pane_id: event_pane,
                    status,
                    ..
                } if event_pane == pane_id => {
                    eprintln!(
                        "\n[pane exited: code={:?}, success={}]",
                        status.code, status.success
                    );
                    return Ok(());
                }
                ServerEvent::ResyncRequired { .. } => {
                    bail!("client fell behind the daemon stream; reattach to resynchronize");
                }
                _ => {}
            },
            Next::EventError(error) => return Err(error.into()),
        }
    }
}

fn parse_session_selector(value: &str) -> SessionSelector {
    SessionId::from_str(value).map_or_else(
        |_| SessionSelector::Name(value.to_owned()),
        SessionSelector::Id,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_global_host_auth_token_and_json_flags_across_commands() {
        let parsed = Arguments::try_parse_from([
            "muxctl",
            "-H",
            "studio",
            "--auth-token",
            "secret-tok",
            "--json",
            "health",
        ])
        .expect("parse health");
        assert_eq!(parsed.host.as_deref(), Some("studio"));
        assert_eq!(parsed.auth_token.as_deref(), Some("secret-tok"));
        assert!(parsed.json);
        assert!(matches!(parsed.command, Command::Health));
        assert!(!format!("{parsed:?}").contains("secret-tok"));

        // Global flags also work after the subcommand.
        let fleet = Arguments::try_parse_from(["muxctl", "fleet", "list", "--json", "-H", "dev"])
            .expect("parse fleet");
        assert!(fleet.json);
        assert_eq!(fleet.host.as_deref(), Some("dev"));
        assert!(matches!(fleet.command, Command::Fleet { .. }));
    }

    #[test]
    fn parses_forward_hosts_and_server_subcommands() {
        let fwd = Arguments::try_parse_from([
            "muxctl",
            "forward",
            "-L",
            "3000:localhost:3000",
            "-L",
            "[::1]:8080:127.0.0.1:80",
            "-R",
            "9000:localhost:9000",
            "--json",
        ])
        .expect("parse forward");
        assert!(fwd.json);
        let Command::Forward { local, reverse } = fwd.command else {
            panic!("expected Forward");
        };
        assert_eq!(
            local,
            vec!["3000:localhost:3000", "[::1]:8080:127.0.0.1:80"]
        );
        assert_eq!(reverse, vec!["9000:localhost:9000"]);

        let add = Arguments::try_parse_from([
            "muxctl",
            "hosts",
            "add",
            "studio",
            "mux://100.64.0.2:7878",
            "--label",
            "Studio",
            "--token",
            "tok",
            "--ink",
            "2",
            "--compat-ssh",
            "--json",
        ])
        .expect("parse hosts add");
        assert!(add.json);
        assert!(matches!(
            add.command,
            Command::Hosts {
                command: Some(hosts::HostsCommand::Add {
                    ink: Some(2),
                    compat_ssh: true,
                    ..
                })
            }
        ));

        let srv = Arguments::try_parse_from(["muxctl", "server", "token", "--rotate", "--json"])
            .expect("server token");
        assert!(srv.json);
        assert!(matches!(
            srv.command,
            Command::Server {
                command: Some(server::ServerCommand::Token { rotate: true })
            }
        ));

        let stdio = Arguments::try_parse_from(["muxctl", "stdio"]).expect("stdio");
        assert!(matches!(stdio.command, Command::Stdio));

        let ports = Arguments::try_parse_from(["muxctl", "ports", "--json"]).expect("ports");
        assert!(ports.json);
        assert!(matches!(ports.command, Command::Ports));
    }

    #[test]
    fn parses_rex_parity_pane_and_upload_subcommands() {
        let run = Arguments::try_parse_from([
            "muxctl",
            "run",
            "main",
            "--pane",
            "abcd",
            "--wait",
            "--timeout-secs",
            "30",
            "--",
            "cargo",
            "test",
            "--lib",
        ])
        .expect("parse run");
        let Command::Run {
            session,
            pane,
            wait,
            timeout_secs,
            command,
        } = run.command
        else {
            panic!("expected Run");
        };
        assert_eq!(session, "main");
        assert_eq!(pane.as_deref(), Some("abcd"));
        assert!(wait);
        assert_eq!(timeout_secs, 30);
        assert_eq!(command, vec!["cargo", "test", "--lib"]);

        let split = Arguments::try_parse_from(["muxctl", "split", "main", "--axis", "down"])
            .expect("parse split");
        assert!(matches!(
            split.command,
            Command::Split {
                axis: pane_ops::SplitDirection::Down,
                ..
            }
        ));

        let cap = Arguments::try_parse_from(["muxctl", "capture", "main", "--lines", "200"])
            .expect("parse capture");
        assert!(matches!(cap.command, Command::Capture { lines: 200, .. }));

        let upload = Arguments::try_parse_from(["muxctl", "upload", "/tmp/a.txt", "--json"])
            .expect("upload");
        assert!(upload.json);
        assert!(matches!(upload.command, Command::Upload { .. }));
    }
}
