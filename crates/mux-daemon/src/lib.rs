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

pub use auth::{
    DesiredListeners, ServerMetadata, load_or_create_auth_token, read_desired_listeners,
    read_server_metadata, resolve_tailscale_bind_addr, rotate_auth_token, write_desired_listeners,
};
pub use server::{DaemonConfig, DaemonServer, ServerError, default_socket_path};
pub use state::DaemonState;
pub use web::DaemonWebBackend;
