use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufWriter, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use mux_acp::{
    AgentConfigValueSelection, AgentEvent, AgentManager, AgentPrompt, AgentSessionSnapshot,
    AgentSpec,
};
use mux_protocol::{
    AttachMode, CreateSession, ErrorCode, HostInfo, ListeningPort, RemoteError, RunningProgram,
    ServerEvent, SessionAttachment, SessionSelector, SessionSummary, SpawnCommand,
};
use mux_terminal::TerminalSize;
use mux_workspace::{AgentSessionId, PaneId, Session, SessionId, TabId, WorkspaceCommand};
use parking_lot::{Mutex, RwLock};
use serde::Serialize;
use tokio::sync::broadcast;

use crate::pane::{ForegroundChange, PaneRuntime};

mod fleet;
mod reopen;
mod restore;

pub struct DaemonState {
    state_dir: PathBuf,
    replay_bytes_per_pane: usize,
    host_info: HostInfo,
    sessions: RwLock<HashMap<SessionId, Arc<SessionRuntime>>>,
    agents: AgentManager,
    /// The workspace as last written to disk.
    saved_workspace: Mutex<String>,
    /// What each pane's text was when last written to disk, as a hash.
    saved_pane_text: Mutex<HashMap<PaneId, u64>>,
    /// The coding agents in the panes.
    fleet: Mutex<mux_fleet::Fleet>,
    fleet_events: broadcast::Sender<mux_fleet::FleetEvent>,
    /// The fleet as last written to disk.
    saved_fleet: Mutex<String>,
    /// Latest listening TCP ports detected for pane child processes.
    listening_ports: RwLock<Vec<ListeningPort>>,
    ports_polled_at: Mutex<Option<Instant>>,
    /// Daemon-wide events broadcast to every connected client (e.g. `ListeningPortsChanged`).
    global_events: broadcast::Sender<ServerEvent>,
    /// Tap channel mirroring pane output, exit, and workspace changes across all
    /// sessions for the embedded web gateway (only populated while subscribed).
    pane_tap: broadcast::Sender<ServerEvent>,
}

/// Snapshot of a single pane used by the embedded web gateway.
#[derive(Clone, Debug)]
pub struct WebPaneSnapshot {
    pub pane_id: PaneId,
    pub session_id: SessionId,
    pub tab_id: TabId,
    pub title: String,
    pub cwd: PathBuf,
    pub program: Option<String>,
    pub size: TerminalSize,
    pub active: bool,
}

/// Snapshot of a tab used by the embedded web gateway.
#[derive(Clone, Debug)]
pub struct WebTabSnapshot {
    pub tab_id: TabId,
    pub title: String,
    pub ink: Option<u8>,
    pub active: bool,
    pub panes: Vec<WebPaneSnapshot>,
}

/// Snapshot of a session used by the embedded web gateway.
#[derive(Clone, Debug)]
pub struct WebSessionSnapshot {
    pub session_id: SessionId,
    pub name: String,
    pub active_tab_id: TabId,
    pub created_ms: u64,
    pub tabs: Vec<WebTabSnapshot>,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| {
            u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
        })
}

impl DaemonState {
    #[must_use]
    pub fn new(state_dir: PathBuf, replay_bytes_per_pane: usize) -> Self {
        let host_id = crate::auth::load_or_create_host_id(&state_dir)
            .unwrap_or_else(|_| uuid::Uuid::new_v4().to_string());
        let hostname = crate::auth::system_hostname();
        let host_info = crate::auth::local_host_info(host_id, hostname);
        Self::with_host_info(state_dir, replay_bytes_per_pane, host_info)
    }

    #[must_use]
    pub fn with_host_info(
        state_dir: PathBuf,
        replay_bytes_per_pane: usize,
        host_info: HostInfo,
    ) -> Self {
        Self {
            state_dir,
            replay_bytes_per_pane,
            host_info,
            sessions: RwLock::new(HashMap::new()),
            agents: AgentManager::new(),
            saved_workspace: Mutex::new(String::new()),
            saved_pane_text: Mutex::new(HashMap::new()),
            fleet: Mutex::new(mux_fleet::Fleet::default()),
            fleet_events: broadcast::channel(256).0,
            saved_fleet: Mutex::new(String::new()),
            listening_ports: RwLock::new(Vec::new()),
            ports_polled_at: Mutex::new(None),
            global_events: broadcast::channel(256).0,
            pane_tap: broadcast::channel(2_048).0,
        }
    }

    #[must_use]
    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    #[must_use]
    pub fn host_info(&self) -> HostInfo {
        self.host_info.clone()
    }

    #[must_use]
    pub fn subscribe_global_events(&self) -> broadcast::Receiver<ServerEvent> {
        self.global_events.subscribe()
    }

    #[must_use]
    pub fn subscribe_pane_tap(&self) -> broadcast::Receiver<ServerEvent> {
        self.pane_tap.subscribe()
    }

    /// Snapshot live `(pane_id, shell_pid)` pairs for off-lock port polling.
    #[must_use]
    pub fn pane_shell_pids(&self) -> Vec<(PaneId, u32)> {
        let sessions = self.sessions.read();
        let mut pids = Vec::new();
        for session in sessions.values() {
            for pane in session.panes.read().values() {
                if let Some(pid) = pane.process_id() {
                    pids.push((pane.id, pid));
                }
            }
        }
        pids
    }

    /// Return the latest cached listening TCP ports for pane child processes.
    #[must_use]
    pub fn listening_ports(&self) -> Vec<ListeningPort> {
        self.listening_ports.read().clone()
    }

    /// Replace the cached listening ports and broadcast
    /// `ServerEvent::ListeningPortsChanged` only if the list actually changed.
    pub fn update_listening_ports(&self, ports: Vec<ListeningPort>) -> bool {
        *self.ports_polled_at.lock() = Some(Instant::now());
        let mut current = self.listening_ports.write();
        if *current == ports {
            return false;
        }
        (*current).clone_from(&ports);
        drop(current);
        let _ = self
            .global_events
            .send(ServerEvent::ListeningPortsChanged { ports });
        true
    }

    /// Perform a blocking listening-port scan off the main lock and update the
    /// cache, broadcasting `ListeningPortsChanged` if changed.
    pub fn refresh_listening_ports(&self) -> Vec<ListeningPort> {
        let pane_pids = self.pane_shell_pids();
        let detected = crate::ports::detect_listening_ports(&pane_pids);
        self.update_listening_ports(detected.clone());
        detected
    }

    /// Refresh listening ports if no scan has completed within `max_age`.
    pub fn refresh_listening_ports_if_stale(&self, max_age: Duration) -> Vec<ListeningPort> {
        let is_fresh = self
            .ports_polled_at
            .lock()
            .is_some_and(|at| at.elapsed() < max_age);
        if is_fresh {
            self.listening_ports()
        } else {
            self.refresh_listening_ports()
        }
    }

    /// List bounded relative file paths under a pane's live working directory.
    pub fn list_directory_files(
        &self,
        pane_id: PaneId,
        max_files: u32,
    ) -> Result<Vec<String>, RemoteError> {
        let cwd = self.pane_working_directory(pane_id)?;
        crate::files::list_directory_files(&cwd, max_files)
    }

    /// Read up to `max_bytes` (capped at 1 MiB) from a validated relative path
    /// inside a pane's live working directory.
    pub fn read_pane_file(
        &self,
        pane_id: PaneId,
        relative_path: &str,
        max_bytes: u64,
    ) -> Result<Vec<u8>, RemoteError> {
        let cwd = self.pane_working_directory(pane_id)?;
        crate::files::read_pane_file(&cwd, relative_path, max_bytes)
    }

    /// Resolve which session owns `pane_id`.
    pub fn session_id_for_pane(&self, pane_id: PaneId) -> Result<SessionId, RemoteError> {
        self.sessions
            .read()
            .values()
            .find_map(|session| {
                session
                    .panes
                    .read()
                    .contains_key(&pane_id)
                    .then(|| session.model.read().id)
            })
            .ok_or_else(|| {
                RemoteError::new(ErrorCode::NotFound, format!("pane not found: {pane_id}"))
            })
    }

    /// Resolve session name by ID, if it exists.
    #[must_use]
    pub fn session_name(&self, session_id: SessionId) -> Option<String> {
        self.sessions
            .read()
            .get(&session_id)
            .map(|session| session.model.read().name.clone())
    }

    /// Detailed snapshot of all live sessions for the embedded web gateway.
    #[must_use]
    pub fn web_sessions(&self) -> Vec<WebSessionSnapshot> {
        let mut sessions: Vec<WebSessionSnapshot> = self
            .sessions
            .read()
            .values()
            .map(|session| session.web_snapshot())
            .collect();
        sessions.sort_by(|left, right| left.name.cmp(&right.name));
        sessions
    }

    /// Detailed snapshot of a single session for the embedded web gateway.
    pub fn web_session(
        &self,
        selector: &SessionSelector,
    ) -> Result<WebSessionSnapshot, RemoteError> {
        Ok(self.resolve(selector)?.web_snapshot())
    }

    fn notify_workspace_tap(&self, session_id: SessionId) {
        if self.pane_tap.receiver_count() > 0 {
            let _ = self
                .pane_tap
                .send(ServerEvent::WorkspaceChanged { session_id });
        }
    }

    pub fn list_sessions(&self) -> Vec<SessionSummary> {
        let mut sessions: Vec<_> = self
            .sessions
            .read()
            .values()
            .map(|session| session.summary())
            .collect();
        sessions.sort_by(|left, right| left.name.cmp(&right.name));
        sessions
    }

    #[must_use]
    pub fn subscribe_agent_events(&self) -> broadcast::Receiver<AgentEvent> {
        self.agents.subscribe()
    }

    #[must_use]
    pub fn list_agents(&self) -> Vec<AgentSessionSnapshot> {
        self.agents.list()
    }

    pub fn start_agent(
        &self,
        spec: &AgentSpec,
        cwd: PathBuf,
    ) -> Result<AgentSessionSnapshot, RemoteError> {
        self.agents
            .start(spec, cwd)
            .map_err(|error| agent_error(&error))
    }

    pub fn start_agent_for_pane(
        &self,
        spec: &AgentSpec,
        pane_id: PaneId,
        cwd_override: Option<PathBuf>,
    ) -> Result<AgentSessionSnapshot, RemoteError> {
        let (tab_id, pane_cwd) = self
            .sessions
            .read()
            .values()
            .find_map(|session| session.agent_scope_for_pane(pane_id))
            .ok_or_else(|| {
                RemoteError::new(ErrorCode::NotFound, format!("pane not found: {pane_id}"))
            })?;
        self.agents
            .start_for_tab(spec, cwd_override.unwrap_or(pane_cwd), Some(tab_id))
            .map_err(|error| agent_error(&error))
    }

    pub fn pane_working_directory(&self, pane_id: PaneId) -> Result<PathBuf, RemoteError> {
        self.sessions
            .read()
            .values()
            .find_map(|session| session.cwd_for_pane(pane_id))
            .ok_or_else(|| {
                RemoteError::new(ErrorCode::NotFound, format!("pane not found: {pane_id}"))
            })
    }

    /// Tell each session's clients about programs that have finished in its
    /// panes since the last look.
    pub fn announce_finished_commands(&self) {
        let sessions = self.sessions.read().values().cloned().collect::<Vec<_>>();
        for session in sessions {
            let session_id = session.model.read().id;
            let panes = session.panes.read().values().cloned().collect::<Vec<_>>();
            for pane in panes {
                let Some(change) = pane.look_at_foreground() else {
                    continue;
                };
                self.note_foreground(session_id, &pane, &change);
                let event = match change {
                    ForegroundChange::Started(program) => ServerEvent::PaneCommandStarted {
                        session_id,
                        pane_id: pane.id,
                        program,
                    },
                    ForegroundChange::Finished(program, took) => ServerEvent::PaneCommandFinished {
                        session_id,
                        pane_id: pane.id,
                        program,
                        seconds: took.as_secs(),
                    },
                };
                let _ = session.events.send(event);
            }
        }
    }

    /// Tell each session's clients about panes that have started or
    /// stopped reading a password since the last look.
    pub fn announce_secret_input(&self) {
        let sessions = self.sessions.read().values().cloned().collect::<Vec<_>>();
        for session in sessions {
            let session_id = session.model.read().id;
            let panes = session.panes.read().values().cloned().collect::<Vec<_>>();
            for pane in panes {
                if let Some(secret) = pane.look_at_secret_input() {
                    let _ = session.events.send(ServerEvent::PaneSecretInput {
                        session_id,
                        pane_id: pane.id,
                        secret,
                    });
                }
            }
        }
    }

    pub fn clear_pane(&self, pane_id: PaneId) -> Result<(), RemoteError> {
        self.find_pane(pane_id)?.clear().map_err(internal_error)
    }

    pub fn reset_pane(&self, pane_id: PaneId) -> Result<(), RemoteError> {
        self.find_pane(pane_id)?.reset().map_err(internal_error)
    }

    /// What these panes run in front of their shells, wherever they are.
    pub fn running_programs(&self, pane_ids: &[PaneId]) -> Vec<RunningProgram> {
        let sessions = self.sessions.read();
        pane_ids
            .iter()
            .filter_map(|pane_id| {
                sessions.values().find_map(|session| {
                    let panes = session.panes.read();
                    let name = panes.get(pane_id)?.running_program()?;
                    Some(RunningProgram {
                        pane_id: *pane_id,
                        name,
                    })
                })
            })
            .collect()
    }

    pub fn prompt_agent(
        &self,
        session_id: AgentSessionId,
        prompt: AgentPrompt,
    ) -> Result<(), RemoteError> {
        self.agents
            .prompt(session_id, prompt)
            .map_err(|error| agent_error(&error))
    }

    pub fn authenticate_agent(
        &self,
        session_id: AgentSessionId,
        method_id: String,
    ) -> Result<(), RemoteError> {
        self.agents
            .authenticate(session_id, method_id)
            .map_err(|error| agent_error(&error))
    }

    pub fn set_agent_mode(
        &self,
        session_id: AgentSessionId,
        mode_id: String,
    ) -> Result<(), RemoteError> {
        self.agents
            .set_mode(session_id, mode_id)
            .map_err(|error| agent_error(&error))
    }

    pub fn set_agent_config(
        &self,
        session_id: AgentSessionId,
        config_id: String,
        value: AgentConfigValueSelection,
    ) -> Result<(), RemoteError> {
        self.agents
            .set_config(session_id, config_id, value)
            .map_err(|error| agent_error(&error))
    }

    pub fn resolve_agent_permission(
        &self,
        session_id: AgentSessionId,
        request_id: String,
        option_id: Option<String>,
    ) -> Result<(), RemoteError> {
        self.agents
            .resolve_permission(session_id, request_id, option_id)
            .map_err(|error| agent_error(&error))
    }

    pub fn cancel_agent(&self, session_id: AgentSessionId) -> Result<(), RemoteError> {
        self.agents
            .cancel(session_id)
            .map_err(|error| agent_error(&error))
    }

    pub fn close_agent(&self, session_id: AgentSessionId) -> Result<(), RemoteError> {
        self.agents
            .close(session_id)
            .map_err(|error| agent_error(&error))
    }

    pub fn create_session(&self, request: CreateSession) -> Result<SessionSummary, RemoteError> {
        if request.name.trim().is_empty() {
            return Err(RemoteError::new(
                ErrorCode::InvalidRequest,
                "session name cannot be empty",
            ));
        }
        if request.initial_panes == 0 || request.initial_panes > 32 {
            return Err(RemoteError::new(
                ErrorCode::InvalidRequest,
                "initial pane count must be between 1 and 32",
            ));
        }
        if !request.cwd.is_dir() {
            return Err(RemoteError::new(
                ErrorCode::InvalidRequest,
                format!(
                    "working directory does not exist: {}",
                    request.cwd.display()
                ),
            ));
        }
        request.initial_size.validate().map_err(internal_error)?;

        let mut sessions = self.sessions.write();
        if sessions
            .values()
            .any(|session| session.model.read().name == request.name)
        {
            return Err(RemoteError::new(
                ErrorCode::Conflict,
                format!("session already exists: {}", request.name),
            ));
        }

        let pane_ids: Vec<_> = (0..request.initial_panes).map(|_| PaneId::new()).collect();
        let model = Session::with_panes(request.name, &pane_ids).map_err(internal_error)?;
        let (events, _) = broadcast::channel(2_048);
        let mut panes = HashMap::new();
        for pane_id in pane_ids {
            let pane = PaneRuntime::spawn(
                model.id,
                pane_id,
                &request.cwd,
                &request.command,
                request.initial_size,
                self.replay_bytes_per_pane,
                events.clone(),
                self.pane_tap.clone(),
            )
            .map_err(internal_error)?;
            panes.insert(pane_id, pane);
        }

        let runtime = Arc::new(SessionRuntime {
            model: RwLock::new(model),
            panes: RwLock::new(panes),
            events,
            pane_tap: self.pane_tap.clone(),
            created_ms: now_ms(),
            spawn: SpawnTemplate {
                cwd: request.cwd,
                command: request.command,
                size: request.initial_size,
            },
            mutation: Mutex::new(()),
            closed: Mutex::new(Vec::new()),
        });
        let summary = runtime.summary();
        sessions.insert(summary.id, runtime);
        drop(sessions);
        self.notify_workspace_tap(summary.id);
        self.persist_metadata().map_err(internal_error)?;
        Ok(summary)
    }

    pub fn create_session_for_pane(
        &self,
        name: String,
        pane_id: PaneId,
    ) -> Result<SessionSummary, RemoteError> {
        let source = self
            .sessions
            .read()
            .values()
            .find(|session| session.panes.read().contains_key(&pane_id))
            .cloned()
            .ok_or_else(|| {
                RemoteError::new(ErrorCode::NotFound, format!("pane not found: {pane_id}"))
            })?;
        let cwd = source
            .cwd_for_pane(pane_id)
            .unwrap_or_else(|| source.spawn.cwd.clone());
        self.create_session(CreateSession {
            name,
            cwd,
            command: source.spawn.command.clone(),
            initial_panes: 1,
            initial_size: source.spawn.size,
        })
    }

    pub fn rename_session(&self, session_id: SessionId, name: &str) -> Result<(), RemoteError> {
        let name = validated_name("session", name).map_err(internal_error)?;
        let sessions = self.sessions.read();
        if sessions.values().any(|session| {
            let model = session.model.read();
            model.id != session_id && model.name == name
        }) {
            return Err(RemoteError::new(
                ErrorCode::Conflict,
                format!("session already exists: {name}"),
            ));
        }
        let session = sessions.get(&session_id).cloned().ok_or_else(|| {
            RemoteError::new(
                ErrorCode::NotFound,
                format!("session not found: {session_id}"),
            )
        })?;
        drop(sessions);
        session.model.write().name = name;
        let _ = session
            .events
            .send(ServerEvent::WorkspaceChanged { session_id });
        self.notify_workspace_tap(session_id);
        self.persist_metadata().map_err(internal_error)
    }

    pub fn kill_session(&self, session_id: SessionId) -> Result<(), RemoteError> {
        let session = self.sessions.write().remove(&session_id).ok_or_else(|| {
            RemoteError::new(
                ErrorCode::NotFound,
                format!("session not found: {session_id}"),
            )
        })?;
        let tab_ids = session
            .model
            .read()
            .tabs
            .iter()
            .map(|tab| tab.id)
            .collect::<Vec<_>>();
        session.kill();
        for tab_id in tab_ids {
            self.agents.close_for_tab(tab_id);
        }
        self.notify_workspace_tap(session_id);
        self.persist_metadata().map_err(internal_error)
    }

    pub fn prepare_attach(
        &self,
        selector: &SessionSelector,
        mode: AttachMode,
    ) -> Result<(SessionAttachment, broadcast::Receiver<ServerEvent>), RemoteError> {
        let session = self.resolve(selector)?;
        // Subscribe before taking the snapshot. Sequence cursors let clients
        // discard duplicates that race with snapshot creation.
        let receiver = session.events.subscribe();
        let attachment = session.attachment_with_mode(mode).map_err(internal_error)?;
        Ok((attachment, receiver))
    }

    pub fn write_input(&self, pane_id: PaneId, bytes: &[u8]) -> Result<(), RemoteError> {
        let pane = self.find_pane(pane_id)?;
        pane.write(bytes).map_err(internal_error)?;
        if bytes.contains(&b'\r') {
            self.note_submitted(pane_id);
        }
        Ok(())
    }

    #[must_use]
    pub fn pane_size(&self, pane_id: PaneId) -> Option<mux_terminal::TerminalSize> {
        self.find_pane(pane_id).ok().map(|pane| pane.size())
    }

    pub fn resize_pane(
        &self,
        pane_id: PaneId,
        size: mux_terminal::TerminalSize,
    ) -> Result<(), RemoteError> {
        let pane = self.find_pane(pane_id)?;
        pane.resize(size).map_err(internal_error)
    }

    #[allow(dead_code)]
    pub fn workspace_command(
        &self,
        session_id: SessionId,
        command: WorkspaceCommand,
    ) -> Result<SessionAttachment, RemoteError> {
        self.workspace_command_with_mode(session_id, command, AttachMode::GhosttyCheckpoint)
    }

    pub fn workspace_command_with_mode(
        &self,
        session_id: SessionId,
        command: WorkspaceCommand,
        mode: AttachMode,
    ) -> Result<SessionAttachment, RemoteError> {
        if let WorkspaceCommand::RenameSession(name) = &command {
            self.rename_session(session_id, name)?;
            return self
                .resolve(&SessionSelector::Id(session_id))?
                .attachment_with_mode(mode)
                .map_err(internal_error);
        }
        let session = self.resolve(&SessionSelector::Id(session_id))?;
        let closing_tab = match command {
            WorkspaceCommand::CloseTab => Some(session.model.read().active_tab),
            WorkspaceCommand::CloseTabWithId(tab_id) => Some(tab_id),
            _ => None,
        };
        let attachment = session
            .apply_command(command, self.replay_bytes_per_pane, mode)
            .map_err(internal_error)?;
        if let Some(tab_id) = closing_tab {
            self.agents.close_for_tab(tab_id);
        }
        let _ = session
            .events
            .send(ServerEvent::WorkspaceChanged { session_id });
        self.notify_workspace_tap(session_id);
        self.persist_metadata().map_err(internal_error)?;
        Ok(attachment)
    }

    fn resolve(&self, selector: &SessionSelector) -> Result<Arc<SessionRuntime>, RemoteError> {
        let sessions = self.sessions.read();
        let session = match selector {
            SessionSelector::Id(id) => sessions.get(id),
            SessionSelector::Name(name) => sessions
                .values()
                .find(|session| session.model.read().name == *name),
        };
        session.cloned().ok_or_else(|| {
            RemoteError::new(
                ErrorCode::NotFound,
                format!("session not found: {selector:?}"),
            )
        })
    }

    fn find_pane(&self, pane_id: PaneId) -> Result<Arc<PaneRuntime>, RemoteError> {
        self.sessions
            .read()
            .values()
            .find_map(|session| session.panes.read().get(&pane_id).cloned())
            .ok_or_else(|| {
                RemoteError::new(ErrorCode::NotFound, format!("pane not found: {pane_id}"))
            })
    }

    fn persist_metadata(&self) -> Result<(), std::io::Error> {
        let state = PersistedDaemonState {
            daemon_pid: std::process::id(),
            sessions: self.list_sessions(),
        };
        fs::create_dir_all(&self.state_dir)?;
        let destination = self.state_dir.join("state.json");
        let temporary = self
            .state_dir
            .join(format!("state.json.tmp-{}", std::process::id()));
        let file = File::create(&temporary)?;
        let mut writer = BufWriter::new(file);
        serde_json::to_writer_pretty(&mut writer, &state).map_err(std::io::Error::other)?;
        writer.flush()?;
        writer.get_ref().sync_all()?;
        fs::rename(temporary, destination)?;
        self.save_workspace();
        Ok(())
    }
}

struct SessionRuntime {
    model: RwLock<Session>,
    panes: RwLock<HashMap<PaneId, Arc<PaneRuntime>>>,
    events: broadcast::Sender<ServerEvent>,
    pane_tap: broadcast::Sender<ServerEvent>,
    created_ms: u64,
    spawn: SpawnTemplate,
    mutation: Mutex<()>,
    /// The tabs and panes closed last, the newest at the end.
    closed: Mutex<Vec<reopen::Closed>>,
}

impl SessionRuntime {
    fn summary(&self) -> SessionSummary {
        let model = self.model.read();
        SessionSummary {
            id: model.id,
            name: model.name.clone(),
            pane_count: self.panes.read().len(),
        }
    }

    fn web_snapshot(&self) -> WebSessionSnapshot {
        let model = self.model.read();
        let panes = self.panes.read();
        let session_id = model.id;
        let tabs = model
            .tabs
            .iter()
            .map(|tab| {
                let mut pane_ids = Vec::new();
                tab.layout.pane_ids(&mut pane_ids);
                let tab_panes = pane_ids
                    .into_iter()
                    .filter_map(|pane_id| {
                        let pane = panes.get(&pane_id)?;
                        let title = model
                            .pane_name(pane_id)
                            .map(str::to_owned)
                            .or_else(|| pane.title())
                            .or_else(|| pane.running_program())
                            .unwrap_or_else(|| tab.title.clone());
                        let cwd = pane
                            .current_working_directory()
                            .unwrap_or_else(|| self.spawn.cwd.clone());
                        Some(WebPaneSnapshot {
                            pane_id,
                            session_id,
                            tab_id: tab.id,
                            title,
                            cwd,
                            program: pane.running_program(),
                            size: pane.size(),
                            active: pane_id == tab.focused_pane,
                        })
                    })
                    .collect();
                WebTabSnapshot {
                    tab_id: tab.id,
                    title: tab.title.clone(),
                    ink: tab.ink,
                    active: tab.id == model.active_tab,
                    panes: tab_panes,
                }
            })
            .collect();
        WebSessionSnapshot {
            session_id,
            name: model.name.clone(),
            active_tab_id: model.active_tab,
            created_ms: self.created_ms,
            tabs,
        }
    }

    #[allow(dead_code)]
    fn attachment(&self) -> Result<SessionAttachment, crate::pane::PaneError> {
        self.attachment_with_mode(AttachMode::GhosttyCheckpoint)
    }

    fn attachment_with_mode(
        &self,
        mode: AttachMode,
    ) -> Result<SessionAttachment, crate::pane::PaneError> {
        let model = self.model.read();
        let panes = self.panes.read();
        let mut pane_ids = Vec::new();
        for tab in &model.tabs {
            tab.layout.pane_ids(&mut pane_ids);
        }
        let attachments = pane_ids
            .into_iter()
            .filter_map(|pane_id| panes.get(&pane_id))
            .map(|pane| pane.attachment_with_mode(mode))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(SessionAttachment {
            session: model.clone(),
            panes: attachments,
        })
    }

    // One arm per command; splitting the match would only scatter it.
    #[allow(clippy::too_many_lines)]
    fn apply_command(
        &self,
        command: WorkspaceCommand,
        replay_bytes: usize,
        mode: AttachMode,
    ) -> Result<SessionAttachment, SessionMutationError> {
        let _mutation = self.mutation.lock();
        match command {
            WorkspaceCommand::SplitPane(axis) => {
                let session_id = self.model.read().id;
                let pane_id = PaneId::new();
                let pane = self.spawn_pane_in_focused_cwd(session_id, pane_id, replay_bytes)?;
                let result = self
                    .model
                    .write()
                    .active_tab_mut()
                    .ok_or(SessionMutationError::NoActiveTab)?
                    .split_focused(pane_id, axis);
                if let Err(error) = result {
                    let _ = pane.kill();
                    return Err(error.into());
                }
                self.panes.write().insert(pane_id, pane);
            }
            WorkspaceCommand::FocusPane(direction) => {
                self.model
                    .write()
                    .active_tab_mut()
                    .ok_or(SessionMutationError::NoActiveTab)?
                    .focus_neighbor(direction)?;
            }
            WorkspaceCommand::FocusPaneOrTab(direction) => {
                self.model.write().move_focus_or_tab(direction)?;
            }
            WorkspaceCommand::ResizePane(direction) => {
                let mut model = self.model.write();
                let tab = model
                    .active_tab_mut()
                    .ok_or(SessionMutationError::NoActiveTab)?;
                let focused = tab.focused_pane;
                tab.layout.resize_toward(focused, direction)?;
            }
            WorkspaceCommand::SwapPanes { moved, with } => {
                let mut model = self.model.write();
                let tab = model
                    .active_tab_mut()
                    .ok_or(SessionMutationError::NoActiveTab)?;
                // Both must be in the tab; the moved one ends up focused.
                tab.focus(with)?;
                tab.focus(moved)?;
                tab.layout.swap(moved, with);
            }
            WorkspaceCommand::MovePaneBeside { pane, target, side } => {
                self.model
                    .write()
                    .active_tab_mut()
                    .ok_or(SessionMutationError::NoActiveTab)?
                    .move_pane_beside(pane, target, side)?;
            }
            WorkspaceCommand::MovePaneToTab { pane, tab } => {
                self.model.write().move_pane_to_tab(pane, tab)?;
            }
            WorkspaceCommand::SwapPane(direction) => {
                self.model
                    .write()
                    .active_tab_mut()
                    .ok_or(SessionMutationError::NoActiveTab)?
                    .swap_with_neighbor(direction)?;
            }
            WorkspaceCommand::EqualizePanes => {
                self.model
                    .write()
                    .active_tab_mut()
                    .ok_or(SessionMutationError::NoActiveTab)?
                    .layout
                    .equalize();
            }
            WorkspaceCommand::ResizeSplit {
                first,
                second,
                ratio,
            } => {
                self.model.write().resize_split(first, second, ratio)?;
            }
            WorkspaceCommand::SetFocusedPane(pane_id) => {
                self.model
                    .write()
                    .active_tab_mut()
                    .ok_or(SessionMutationError::NoActiveTab)?
                    .focus(pane_id)?;
            }
            WorkspaceCommand::ClosePane => {
                self.remember_closed_pane();
                let pane_id = self
                    .model
                    .write()
                    .active_tab_mut()
                    .ok_or(SessionMutationError::NoActiveTab)?
                    .close_focused()?;
                self.remove_panes(&[pane_id]);
            }
            WorkspaceCommand::TogglePaneZoom => {
                self.model
                    .write()
                    .active_tab_mut()
                    .ok_or(SessionMutationError::NoActiveTab)?
                    .toggle_zoom();
            }
            WorkspaceCommand::NewTab => {
                let session_id = self.model.read().id;
                let pane_id = PaneId::new();
                let pane = self.spawn_pane_in_focused_cwd(session_id, pane_id, replay_bytes)?;
                if let Err(error) = self.model.write().add_tab(pane_id) {
                    let _ = pane.kill();
                    return Err(error.into());
                }
                self.panes.write().insert(pane_id, pane);
            }
            WorkspaceCommand::CloseTab => {
                let active = self.model.read().active_tab;
                self.remember_closed_tab(active);
                let pane_ids = self.model.write().close_active_tab()?;
                self.remove_panes(&pane_ids);
            }
            WorkspaceCommand::CloseTabWithId(tab_id) => {
                self.remember_closed_tab(tab_id);
                let pane_ids = self.model.write().close_tab(tab_id)?;
                self.remove_panes(&pane_ids);
            }
            WorkspaceCommand::ReopenClosedTab => self.reopen_closed(replay_bytes)?,
            WorkspaceCommand::RenameTab(title) => {
                let title = validated_name("tab", &title)?;
                self.model
                    .write()
                    .active_tab_mut()
                    .ok_or(SessionMutationError::NoActiveTab)?
                    .title = title;
            }
            WorkspaceCommand::SelectTab(tab_id) => self.model.write().select_tab(tab_id)?,
            WorkspaceCommand::RenamePane { pane, name } => {
                self.model.write().rename_pane(pane, &name)?;
            }
            WorkspaceCommand::NextTab => self.model.write().cycle_tab(1)?,
            WorkspaceCommand::PreviousTab => self.model.write().cycle_tab(-1)?,
            WorkspaceCommand::RenameSession(name) => {
                self.model.write().name = validated_name("session", &name)?;
            }
            WorkspaceCommand::MoveTab { tab, to } => self.model.write().move_tab(tab, to)?,
            WorkspaceCommand::BreakPaneToTab => {
                self.model.write().break_focused_pane()?;
            }
            WorkspaceCommand::SetTabInk(ink) => self.model.write().set_active_tab_ink(ink)?,
        }
        Ok(self.attachment_with_mode(mode)?)
    }

    fn spawn_pane_in_focused_cwd(
        &self,
        session_id: SessionId,
        pane_id: PaneId,
        replay_bytes: usize,
    ) -> Result<Arc<PaneRuntime>, crate::pane::PaneError> {
        let cwd = self
            .focused_pane_cwd()
            .unwrap_or_else(|| self.spawn.cwd.clone());
        PaneRuntime::spawn(
            session_id,
            pane_id,
            &cwd,
            &self.spawn.command,
            self.spawn.size,
            replay_bytes,
            self.events.clone(),
            self.pane_tap.clone(),
        )
    }

    fn focused_pane_cwd(&self) -> Option<PathBuf> {
        let focused = self.model.read().active_tab()?.focused_pane;
        self.cwd_for_pane(focused)
    }

    fn cwd_for_pane(&self, pane_id: PaneId) -> Option<PathBuf> {
        self.panes.read().get(&pane_id).map(|pane| {
            pane.current_working_directory()
                .unwrap_or_else(|| self.spawn.cwd.clone())
        })
    }

    fn agent_scope_for_pane(&self, pane_id: PaneId) -> Option<(TabId, PathBuf)> {
        let tab_id = self
            .model
            .read()
            .tabs
            .iter()
            .find(|tab| tab.layout.contains(pane_id))?
            .id;
        self.cwd_for_pane(pane_id).map(|cwd| (tab_id, cwd))
    }

    fn remove_panes(&self, pane_ids: &[PaneId]) {
        let mut panes = self.panes.write();
        for pane_id in pane_ids {
            if let Some(pane) = panes.remove(pane_id) {
                let _ = pane.kill();
            }
        }
    }

    fn kill(&self) {
        let panes = std::mem::take(&mut *self.panes.write());
        for pane in panes.into_values() {
            let _ = pane.kill();
        }
    }
}

#[derive(Clone)]
struct SpawnTemplate {
    cwd: PathBuf,
    command: SpawnCommand,
    size: TerminalSize,
}

#[derive(Debug, thiserror::Error)]
enum SessionMutationError {
    #[error("session has no active tab")]
    NoActiveTab,
    #[error(transparent)]
    Workspace(#[from] mux_workspace::WorkspaceError),
    #[error(transparent)]
    Pane(#[from] crate::pane::PaneError),
    #[error("{kind} name cannot be empty")]
    EmptyName { kind: &'static str },
    #[error("there is no closed tab or pane to reopen")]
    NothingClosed,
}

fn validated_name(kind: &'static str, value: &str) -> Result<String, SessionMutationError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        Err(SessionMutationError::EmptyName { kind })
    } else {
        Ok(trimmed.to_owned())
    }
}

#[derive(Serialize)]
struct PersistedDaemonState {
    daemon_pid: u32,
    sessions: Vec<SessionSummary>,
}

fn internal_error(error: impl std::fmt::Display) -> RemoteError {
    RemoteError::new(ErrorCode::Internal, error.to_string())
}

fn agent_error(error: &mux_acp::AgentError) -> RemoteError {
    let code = match error {
        mux_acp::AgentError::InvalidSpec(_)
        | mux_acp::AgentError::InvalidWorkingDirectory(_)
        | mux_acp::AgentError::RuntimeUnavailable(_)
        | mux_acp::AgentError::EmptyPrompt
        | mux_acp::AgentError::NotAwaitingAuthentication(_) => ErrorCode::InvalidRequest,
        mux_acp::AgentError::SessionNotFound(_) => ErrorCode::NotFound,
        mux_acp::AgentError::SessionClosed(_) => ErrorCode::Conflict,
        mux_acp::AgentError::Protocol(_) => ErrorCode::Internal,
    };
    RemoteError::new(code, error.to_string())
}

#[cfg(all(test, unix))]
mod tests {
    use std::time::{Duration, Instant};

    use mux_workspace::SplitAxis;

    use super::*;

    #[test]
    #[allow(clippy::too_many_lines)]
    fn new_panes_and_tabs_inherit_the_focused_shells_live_working_directory() {
        let state_directory = tempfile::tempdir().expect("state directory");
        let initial_directory = tempfile::tempdir().expect("initial directory");
        let inherited_directory = initial_directory.path().join("nested");
        let tab_directory = inherited_directory.join("tab");
        std::fs::create_dir(&inherited_directory).expect("nested directory");
        std::fs::create_dir(&tab_directory).expect("tab directory");
        let state = DaemonState::new(state_directory.path().to_path_buf(), 64 * 1024);
        let session = state
            .create_session(CreateSession {
                name: "cwd-inheritance".to_owned(),
                cwd: initial_directory.path().to_path_buf(),
                command: SpawnCommand {
                    program: PathBuf::from("/bin/sh"),
                    args: Vec::new(),
                    environment: Vec::new(),
                },
                initial_panes: 1,
                initial_size: TerminalSize::default(),
            })
            .expect("create session");
        let runtime = state
            .resolve(&SessionSelector::Id(session.id))
            .expect("session runtime");
        let original_id = runtime
            .model
            .read()
            .active_tab()
            .expect("active tab")
            .focused_pane;
        let original = runtime
            .panes
            .read()
            .get(&original_id)
            .expect("original pane")
            .clone();
        let original_tab = runtime.model.read().active_tab;
        let (scoped_tab, scoped_cwd) = runtime
            .agent_scope_for_pane(original_id)
            .expect("agent scope for original pane");
        assert_eq!(scoped_tab, original_tab);
        assert_eq!(
            scoped_cwd.canonicalize().expect("canonical scoped cwd"),
            initial_directory
                .path()
                .canonicalize()
                .expect("canonical initial cwd")
        );
        original
            .write(format!("cd '{}'\n", inherited_directory.display()).as_bytes())
            .expect("change shell directory");
        wait_for_cwd(&original, &inherited_directory);

        runtime
            .apply_command(
                WorkspaceCommand::SplitPane(SplitAxis::Horizontal),
                64 * 1024,
                AttachMode::GhosttyCheckpoint,
            )
            .expect("split pane");
        let inherited = runtime
            .panes
            .read()
            .values()
            .find(|pane| pane.id != original_id)
            .expect("new pane")
            .clone();
        wait_for_cwd(&inherited, &inherited_directory);

        inherited
            .write(format!("cd '{}'\n", tab_directory.display()).as_bytes())
            .expect("change focused shell directory before opening a tab");
        wait_for_cwd(&inherited, &tab_directory);
        runtime
            .apply_command(
                WorkspaceCommand::NewTab,
                64 * 1024,
                AttachMode::GhosttyCheckpoint,
            )
            .expect("new tab");
        let tab_pane_id = runtime
            .model
            .read()
            .active_tab()
            .expect("new active tab")
            .focused_pane;
        let tab_pane = runtime
            .panes
            .read()
            .get(&tab_pane_id)
            .expect("new tab pane")
            .clone();
        wait_for_cwd(&tab_pane, &tab_directory);
        let new_tab = runtime.model.read().active_tab;
        let (scoped_tab, scoped_cwd) = runtime
            .agent_scope_for_pane(tab_pane_id)
            .expect("agent scope for new tab pane");
        assert_ne!(new_tab, original_tab);
        assert_eq!(scoped_tab, new_tab);
        assert_eq!(
            scoped_cwd.canonicalize().expect("canonical scoped cwd"),
            tab_directory.canonicalize().expect("canonical tab cwd")
        );

        for pane in runtime.panes.read().values() {
            let _ = pane.kill();
        }
    }

    #[test]
    fn session_lifecycle_is_owned_and_validated_by_the_daemon() {
        let state_directory = tempfile::tempdir().expect("state directory");
        let working_directory = tempfile::tempdir().expect("working directory");
        let state = DaemonState::new(state_directory.path().to_path_buf(), 64 * 1024);
        let first = state
            .create_session(CreateSession {
                name: "first".to_owned(),
                cwd: working_directory.path().to_path_buf(),
                command: SpawnCommand {
                    program: PathBuf::from("/bin/sh"),
                    args: Vec::new(),
                    environment: Vec::new(),
                },
                initial_panes: 1,
                initial_size: TerminalSize::default(),
            })
            .expect("create first session");
        let first_runtime = state
            .resolve(&SessionSelector::Id(first.id))
            .expect("first runtime");
        let source_pane = first_runtime
            .model
            .read()
            .active_tab()
            .expect("active tab")
            .focused_pane;

        let second = state
            .create_session_for_pane("second".to_owned(), source_pane)
            .expect("create inherited session");
        let second_runtime = state
            .resolve(&SessionSelector::Id(second.id))
            .expect("second runtime");
        let second_pane = second_runtime
            .model
            .read()
            .active_tab()
            .expect("active tab")
            .focused_pane;
        let second_process = second_runtime
            .panes
            .read()
            .get(&second_pane)
            .expect("second pane")
            .clone();
        wait_for_cwd(&second_process, working_directory.path());

        state
            .rename_session(second.id, "renamed")
            .expect("rename session");
        assert_eq!(second_runtime.model.read().name, "renamed");
        assert!(state.rename_session(second.id, "first").is_err());

        state.kill_session(second.id).expect("kill second session");
        assert_eq!(state.list_sessions(), vec![first.clone()]);
        state.kill_session(first.id).expect("kill first session");
        assert!(state.list_sessions().is_empty());
    }

    #[test]
    fn a_program_the_shell_runs_is_seen_starting_and_finishing() {
        let state_directory = tempfile::tempdir().expect("state directory");
        let state = DaemonState::new(state_directory.path().to_path_buf(), 64 * 1024);
        let session = state
            .create_session(CreateSession {
                name: "foreground".to_owned(),
                cwd: state_directory.path().to_path_buf(),
                command: SpawnCommand {
                    program: PathBuf::from("/bin/sh"),
                    args: Vec::new(),
                    environment: Vec::new(),
                },
                initial_panes: 1,
                initial_size: TerminalSize::default(),
            })
            .expect("create session");
        let runtime = state
            .resolve(&SessionSelector::Id(session.id))
            .expect("session runtime");
        let pane = runtime.panes.read().values().next().expect("pane").clone();
        pane.write(b"sleep 1\n").expect("run sleep");

        let started = wait_for_change(&pane);
        assert_eq!(started, ForegroundChange::Started("sleep".to_owned()));
        let attachment = runtime.attachment().expect("attachment while it runs");
        assert_eq!(attachment.panes[0].program.as_deref(), Some("sleep"));

        let ForegroundChange::Finished(program, took) = wait_for_change(&pane) else {
            panic!("expected sleep to finish");
        };
        assert_eq!(program, "sleep");
        assert!(took >= Duration::from_millis(500), "ran for {took:?}");
        let attachment = runtime.attachment().expect("attachment at the prompt");
        assert_eq!(attachment.panes[0].program, None);
    }

    fn wait_for_change(pane: &PaneRuntime) -> ForegroundChange {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(change) = pane.look_at_foreground() {
                return change;
            }
            assert!(Instant::now() < deadline, "the foreground never changed");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn wait_for_cwd(pane: &PaneRuntime, expected: &std::path::Path) {
        let deadline = Instant::now() + Duration::from_secs(2);
        let expected = expected.canonicalize().expect("canonical expected cwd");
        loop {
            let actual = pane
                .current_working_directory()
                .and_then(|cwd| cwd.canonicalize().ok());
            if actual.as_deref() == Some(expected.as_path()) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "pane did not enter {}; last cwd was {actual:?}",
                expected.display(),
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}
