//! Standalone dev/mock HTTP + WebSocket server hosting the embedded Mux Mobile PWA.
//!
//! Usage:
//!   `cargo run --manifest-path crates/mux-web/Cargo.toml --example mock_server -- [--bind 127.0.0.1:4801] [--token secret]`

use std::net::SocketAddr;
use std::sync::Arc;

use mux_web::mock::MockBackend;
use mux_web::{WebServer, WebServerConfig};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut bind_str =
        std::env::var("MUX_WEB_BIND").unwrap_or_else(|_| "127.0.0.1:4801".to_owned());
    let mut token = std::env::var("MUX_WEB_TOKEN").ok();

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--bind" => {
                if let Some(val) = args.next() {
                    bind_str = val;
                }
            }
            "--token" => {
                if let Some(val) = args.next() {
                    token = Some(val);
                }
            }
            "--help" | "-h" => {
                eprintln!("Usage: mock_server [--bind ADDR] [--token SECRET]");
                return Ok(());
            }
            other => {
                eprintln!("Unknown argument: {other}");
                return Ok(());
            }
        }
    }

    let bind_addr: SocketAddr = bind_str.parse()?;
    let config = WebServerConfig {
        bind_addr,
        auth_token: token.clone(),
    };

    let backend = Arc::new(MockBackend::new());
    let server = WebServer::bind(config, backend).await?;
    let addr = server.local_addr();
    eprintln!("Mux Mobile PWA mock server listening on http://{addr}/");
    if let Some(tok) = &token {
        eprintln!("Bearer auth enabled. Quick handoff URL: http://{addr}/#token={tok}");
    } else {
        eprintln!("Bearer auth disabled (pass --token <secret> to test the auth gate).");
    }

    server
        .serve_until(async {
            let _ = tokio::signal::ctrl_c().await;
            eprintln!("\nShutting down mock server…");
        })
        .await?;
    Ok(())
}
