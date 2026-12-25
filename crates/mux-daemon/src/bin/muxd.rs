use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::{Context, Result, anyhow};
use clap::Parser;
use directories::ProjectDirs;
use mux_daemon::{DaemonConfig, DaemonServer, resolve_tailscale_bind_addr};
use tracing_subscriber::EnvFilter;

#[derive(Debug, Parser)]
#[command(name = "muxd", about = "Persistent mux workspace daemon")]
struct Arguments {
    /// Directory for the local socket and daemon metadata.
    #[arg(long)]
    state_dir: Option<PathBuf>,

    /// Maximum raw replay retained per pane between terminal checkpoints.
    #[arg(long, default_value_t = 4 * 1024 * 1024)]
    replay_bytes_per_pane: usize,

    /// Optional TCP address to listen on for authenticated remote Mux clients.
    #[arg(long, conflicts_with = "listen_tailscale")]
    listen: Option<SocketAddr>,

    /// Bind the TCP listener on the local Tailscale IPv4 address.
    #[arg(long, conflicts_with = "listen")]
    listen_tailscale: bool,

    /// Port used with `--listen-tailscale` (defaults to 4800).
    #[arg(long, default_value_t = mux_hosts::DEFAULT_MUX_PORT)]
    port: u16,

    /// Optional HTTP+WebSocket address for the embedded Mobile PWA gateway.
    #[arg(long)]
    web_listen: Option<SocketAddr>,

    /// Explicit bearer auth token for TCP/Web listeners (overrides `MUX_AUTH_TOKEN`
    /// and `<state_dir>/server-token`).
    #[arg(long)]
    auth_token: Option<String>,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("mux_daemon=info")),
        )
        .with_target(false)
        .init();

    let arguments = Arguments::parse();
    let state_dir = arguments
        .state_dir
        .or_else(default_state_dir)
        .context("could not determine a per-user state directory")?;

    let tcp_listen = if arguments.listen_tailscale {
        Some(resolve_tailscale_bind_addr(arguments.port).map_err(|msg| anyhow!(msg))?)
    } else {
        arguments.listen
    };

    let auth_token = arguments
        .auth_token
        .or_else(|| std::env::var("MUX_AUTH_TOKEN").ok())
        .map(|token| token.trim().to_owned())
        .filter(|token| !token.is_empty());

    let mut config = DaemonConfig::in_state_dir(state_dir);
    config.replay_bytes_per_pane = arguments.replay_bytes_per_pane;
    config.tcp_listen = tcp_listen;
    config.web_listen = arguments.web_listen;
    config.require_auth_token = !arguments.listen_tailscale || auth_token.is_some();
    config.auth_token = auth_token;

    DaemonServer::new(config).run().await?;
    Ok(())
}

fn default_state_dir() -> Option<PathBuf> {
    ProjectDirs::from("io", "mux", "Mux").map(|dirs| dirs.data_local_dir().to_path_buf())
}
