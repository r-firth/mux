pub mod auth;
mod files;
mod osc52;
mod pane;
mod pane_environment;
mod ports;
mod server;
mod shell_integration;
mod staging;
mod state;
mod tunnels;
pub mod web;

pub use auth::{ServerMetadata, resolve_tailscale_bind_addr};
pub use server::{DaemonConfig, DaemonServer, ServerError, default_socket_path};
pub use state::DaemonState;
pub use web::DaemonWebBackend;
