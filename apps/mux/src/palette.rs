//! Go to.
//!
//! One line over the dimmed workspace, as in gofer. With nothing typed it is
//! a map of the session: every tab with its number and ink, the panes of a
//! split tab under it with what each is running, then the other sessions,
//! then what mux can do, each command beside the keys that do it, so the
//! palette teaches its own shortcuts. Typing narrows all of it at once by
//! the letters of a name in order (`sr` finds split right), and the letters
//! that matched turn peach. Enter goes there. It opens on the tab you were in
//! before this one, so ⌘P then enter goes back and forth between two tabs.
//! Each agent mux can start is there too, but only once something is typed
//! (`codex`), so agents stay out of the way of the map, and so are the
//! commands run in the pane it opened over (`cargo`): enter scrolls back to
//! one's prompt.

use super::*;
use gpui::{HighlightStyle, StyledText};
use std::{cmp::Reverse, ops::Range};

const PALETTE_WIDTH: f32 = 576.0;
const QUERY_HEIGHT: f32 = 48.0;
const ROW_HEIGHT: f32 = 28.0;
const LIST_PAD: f32 = 8.0;
const ROW_PAD: f32 = 8.0;
/// gofer's gutter: a tab's number, a command's keys, or what a row is.
const GUTTER: f32 = 56.0;
const GUTTER_GAP: f32 = 12.0;
const MARK: f32 = 6.0;
const MARK_GAP: f32 = 10.0;
/// Where the tabs' dots and the panes' rings sit; the prompt sits over them.
const MARK_X: f32 = LIST_PAD + ROW_PAD + GUTTER + GUTTER_GAP;
/// Where names start; what is typed lines up with them.
const LABEL_X: f32 = MARK_X + MARK + MARK_GAP;

pub(super) struct Palette {
    pub(super) input: Entity<InputState>,
    query: String,
    /// The row the keys act on, by where it leads, so the list can change
    /// under it (a title updating, a tab closing) without losing it. `None`
    /// is the row the palette opens on.
    selected: Option<Destination>,
    scroll: ScrollHandle,
    /// Where the pointer last moved, so a list scrolled under a resting
    /// pointer doesn't take the choice away from the keys.
    pointer: Option<gpui::Point<gpui::Pixels>>,
    /// The commands run in the pane it was opened over, found by typing.
    ran: Vec<scrollback::CommandRan>,
    _subscription: gpui::Subscription,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Destination {
    Tab(TabId),
    Pane(TabId, PaneId),
    Session(SessionId),
    Command(Command),
    /// One of the agent profiles, by its place in the list.
    Agent(usize),
    /// A coding agent running in a terminal pane, by its pane and session.
    FleetAgent(PaneId, SessionId),
    /// A command run in a pane, by its prompt's row.
    Ran(PaneId, usize),
    /// Forward a remote port to localhost and open it.
    ForwardPort(u16),
    /// Stop an active local-to-remote port forward.
    StopForwardPort(u16),
    /// What was typed, found in the pane with the keys, when nothing else
    /// matches it.
    FindInPane,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Command {
    GoToCall,
    NewTab,
    SplitRight,
    SplitDown,
    Zoom,
    Resize,
    Lock,
    RenameTab,
    TabInk,
    Find,
    QuickSelect,
    Agent,
    Sessions,
    NewSession,
    Settings,
    ClosePane,
    CloseTab,
    BreakPane,
    SyncTab,
    RenamePane,
    ReopenTab,
    EqualizePanes,
    MoveTabLeft,
    MoveTabRight,
    Clear,
    Reset,
    NextPane,
    BiggerText,
    SmallerText,
    ActualSize,
    SelectOutput,
    CopyOutput,
    OpenHistory,
    RevealDirectory,
    Fleet,
    FleetWall,
    StartFleetAgent,
    FleetHooks,
    ForwardPort,
    ForwardedPorts,
    StopAllPortForwards,
    CopyMobilePwaLink,
    CopyServerAuthToken,
    ServerStatus,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Mark {
    None,
    /// A tab, in its ink, as in the strip.
    Dot(Hsla),
    /// A pane, in its tab's ink, as in an unfocused pane's head.
    Ring(Hsla),
}

struct Row {
    destination: Destination,
    kind: SharedString,
    mark: Mark,
    label: String,
    tone: u32,
    hint: Option<(String, u32)>,
    /// Said where the hint would be once the list is narrowed and a pane no
    /// longer sits under its tab: the tab's name.
    home: Option<String>,
    /// Matched as well, though not shown: a tab's panes, a pane's tab, a
    /// command's other words.
    also: String,
    /// The map leaves a little room between tabs, sessions and commands.
    group: u8,
    /// Left out of the map, and found only by typing.
    quiet: bool,
    score: i32,
    /// Which characters of the label the query matched.
    matched: Vec<usize>,
}

impl Row {
    fn new(
        destination: Destination,
        kind: impl Into<SharedString>,
        label: String,
        group: u8,
    ) -> Self {
        Self {
            destination,
            kind: kind.into(),
            mark: Mark::None,
            label,
            tone: TEXT,
            hint: None,
            home: None,
            also: String::new(),
            group,
            quiet: false,
            score: 0,
            matched: Vec::new(),
        }
    }
}

impl Palette {
    /// What was typed before the field had the keys, as though typed into
    /// it.
    pub(super) fn typed(&mut self, query: &str) {
        query.clone_into(&mut self.query);
        self.selected = None;
    }
}

impl MuxApp {
    /// Open the palette, or close it if it is open: ⌘P does both.
    pub(super) fn toggle_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette.is_some() {
            self.close_palette(window, cx);
            return;
        }
        self.finish_tab_rename(true, window, cx);
        self.session_sheet = None;
        self.settings_sheet = None;
        self.backend.send(CommandMessage::ListSessions);
        let input =
            cx.new(|cx| InputState::new(window, cx).placeholder("tab, pane, session or command"));
        let subscription =
            cx.subscribe_in(&input, window, |this, input, event: &InputEvent, _, cx| {
                if !matches!(event, InputEvent::Change) {
                    return;
                }
                let query = input.read(cx).value().to_string();
                if let Some(palette) = this.palette.as_mut() {
                    palette.query = query;
                    palette.selected = None;
                    palette.scroll.set_offset(gpui::Point::default());
                }
                cx.notify();
            });
        let focus = input.clone();
        window.on_next_frame(move |window, cx| {
            focus.update(cx, |input, cx| input.focus(window, cx));
        });
        let ran = self.commands_ran();
        self.palette = Some(Palette {
            input,
            query: String::new(),
            selected: None,
            scroll: ScrollHandle::new(),
            pointer: None,
            ran,
            _subscription: subscription,
        });
        self.mode = InputMode::Normal;
        cx.notify();
    }

    pub(super) fn close_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette.take().is_some() {
            self.restore_keyboard(window, cx);
            cx.notify();
        }
    }

    /// Remember the tab left behind when another becomes active, for the
    /// palette to open on.
    pub(super) fn remember_previous_tab(&mut self, before: Option<(SessionId, TabId)>) {
        let Some(session) = &self.session else {
            return;
        };
        match before {
            Some((session_id, tab_id)) if session_id == session.id => {
                if tab_id != session.active_tab {
                    self.previous_tab = Some(tab_id);
                }
            }
            _ => self.previous_tab = None,
        }
        if self
            .previous_tab
            .is_some_and(|tab_id| !session.tabs.iter().any(|tab| tab.id == tab_id))
        {
            self.previous_tab = None;
        }
    }

    pub(super) fn move_palette(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Some(query) = self.palette.as_ref().map(|palette| palette.query.clone()) else {
            return;
        };
        let rows = self.palette_rows(&query);
        if rows.is_empty() {
            return;
        }
        let index = wrapping_step(self.palette_choice(&rows), delta, rows.len());
        if let Some(palette) = self.palette.as_mut() {
            palette.selected = Some(rows[index].destination);
            palette.scroll.scroll_to_item(index);
        }
        cx.notify();
    }

    pub(super) fn choose_palette_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(query) = self.palette.as_ref().map(|palette| palette.query.clone()) else {
            return;
        };
        let rows = self.palette_rows(&query);
        if let Some(row) = rows.get(self.palette_choice(&rows)) {
            self.go_to(row.destination, window, cx);
        }
    }

    /// Shift+Return: a command run before is typed at the prompt of the
    /// pane with the keys, to run again or change first; any other row is
    /// chosen as Return chooses it.
    pub(super) fn paste_palette_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(palette) = self.palette.as_ref() else {
            return;
        };
        let rows = self.palette_rows(&palette.query.clone());
        let Some(row) = rows.get(self.palette_choice(&rows)) else {
            return;
        };
        let Destination::Ran(pane_id, prompt) = row.destination else {
            self.go_to(row.destination, window, cx);
            return;
        };
        let command = palette
            .ran
            .iter()
            .find(|ran| ran.pane_id == pane_id && ran.row == prompt)
            .map(|ran| ran.command.clone());
        self.close_palette(window, cx);
        if let Some(command) = command
            && let Some(pane_id) = self.terminal_input_pane_id()
            && let Some(pane) = self.panes.get(&pane_id)
            && let Ok(bytes) = pane.with_engine(|engine| engine.encode_paste(&command))
        {
            self.backend.send(CommandMessage::Write { pane_id, bytes });
            self.return_to_latest(pane_id, cx);
        }
        cx.notify();
    }

    fn go_to(&mut self, destination: Destination, window: &mut Window, cx: &mut Context<Self>) {
        if destination == Destination::Command(Command::ForwardPort) {
            // Inline port entry right inside the palette input — no modal dialog!
            if let Some(palette) = self.palette.as_mut() {
                palette.input.update(cx, |input, cx| {
                    input.set_value("forward ".to_owned(), window, cx);
                });
                "forward ".clone_into(&mut palette.query);
                palette.selected = None;
            }
            cx.notify();
            return;
        }
        let query = self
            .palette
            .as_ref()
            .map(|palette| palette.query.trim().to_owned());
        self.close_palette(window, cx);
        let active = self.active_tab_id();
        match destination {
            Destination::Tab(tab_id) => {
                if Some(tab_id) != active {
                    self.send_workspace(WorkspaceCommand::SelectTab(tab_id));
                }
            }
            Destination::Pane(tab_id, pane_id) => {
                if Some(tab_id) != active {
                    self.send_workspace(WorkspaceCommand::SelectTab(tab_id));
                }
                self.request_pane_focus(pane_id);
            }
            Destination::Session(session_id) => {
                self.backend.send(CommandMessage::AttachSession(session_id));
            }
            Destination::Command(command) => self.run_palette_command(command, window, cx),
            Destination::Agent(index) => self.open_agent_from_palette(index, window, cx),
            Destination::FleetAgent(pane_id, session_id) => {
                self.close_fleet(false, window, cx);
                if let Some(tagged) = self.all_fleet_agents().into_iter().find(|item| {
                    item.agent.pane_id == pane_id && item.agent.session_id == session_id
                }) {
                    self.go_to_tagged_fleet_agent(
                        &fleet::FleetJumpTarget {
                            origin: tagged.origin,
                            session_id,
                            pane_id,
                        },
                        cx,
                    );
                } else {
                    self.go_to_fleet_agent(pane_id, session_id, cx);
                }
            }
            Destination::Ran(pane_id, row) => self.go_to_command(pane_id, row, cx),
            Destination::ForwardPort(port) => {
                self.backend.send(CommandMessage::ForwardPort {
                    remote_port: port,
                    open_url: Some(format!("http://localhost:{port}")),
                });
            }
            Destination::StopForwardPort(port) => {
                self.backend
                    .send(CommandMessage::StopForwardPort { remote_port: port });
            }
            Destination::FindInPane => {
                if let Some(query) = query {
                    self.find_text(query, window, cx);
                }
            }
        }
        cx.notify();
    }

    #[allow(clippy::too_many_lines)]
    fn run_palette_command(
        &mut self,
        command: Command,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let action = match command {
            Command::NewTab => Action::NewTab,
            Command::SplitRight => Action::SplitPane(mux_workspace::SplitAxis::Horizontal),
            Command::SplitDown => Action::SplitPane(mux_workspace::SplitAxis::Vertical),
            Command::Zoom => Action::TogglePaneZoom,
            Command::Resize => Action::EnterMode(InputMode::Resize),
            Command::Lock => Action::EnterMode(InputMode::Locked),
            Command::RenameTab => Action::RenameTab,
            Command::Agent => Action::OpenAgentSurface,
            Command::Sessions => Action::OpenSessionSwitcher,
            Command::Settings => Action::OpenSettings,
            Command::ClosePane => Action::ClosePane,
            Command::CloseTab => Action::CloseTab,
            Command::BreakPane => Action::BreakPaneToTab,
            Command::SyncTab => Action::ToggleSyncTab,
            Command::RenamePane => Action::RenamePane,
            Command::ReopenTab => Action::ReopenClosedTab,
            Command::EqualizePanes => Action::EqualizePanes,
            Command::MoveTabLeft => Action::MoveTab(mux_workspace::Direction::Left),
            Command::MoveTabRight => Action::MoveTab(mux_workspace::Direction::Right),
            Command::TabInk => {
                self.cycle_active_tab_ink();
                return;
            }
            Command::Find => {
                self.open_find(window, cx);
                return;
            }
            Command::QuickSelect => {
                self.toggle_quick_select(window, cx);
                return;
            }
            Command::Clear => {
                self.clear_pane(cx);
                return;
            }
            Command::Reset => {
                self.reset_pane(cx);
                return;
            }
            Command::SelectOutput => {
                self.select_last_output(cx);
                return;
            }
            Command::CopyOutput => {
                self.copy_last_output(cx);
                return;
            }
            Command::GoToCall => {
                self.go_to_call(window, cx);
                return;
            }
            Command::OpenHistory => {
                if let Some(pane_id) = self.focused_pane_id() {
                    self.open_history_in_editor(pane_id, cx);
                }
                return;
            }
            Command::RevealDirectory => {
                if let Some(pane_id) = self.focused_pane_id() {
                    self.reveal_directory(pane_id);
                }
                return;
            }
            Command::NextPane => {
                self.cycle_pane(true, cx);
                return;
            }
            Command::BiggerText => {
                self.step_font_size(1.0, cx);
                return;
            }
            Command::SmallerText => {
                self.step_font_size(-1.0, cx);
                return;
            }
            Command::ActualSize => {
                self.set_font_size(self.configured_font_size, cx);
                return;
            }
            Command::NewSession => {
                self.start_session_here();
                return;
            }
            Command::Fleet => {
                self.toggle_fleet(window, cx);
                return;
            }
            Command::FleetWall => {
                self.open_fleet_wall(window, cx);
                return;
            }
            Command::StartFleetAgent => {
                self.open_fleet_start(true, window, cx);
                return;
            }
            Command::FleetHooks => {
                self.open_fleet_hooks(window, cx);
                return;
            }
            Command::ForwardPort => {
                return;
            }
            Command::ForwardedPorts => {
                if self.forwarded_ports.is_empty() {
                    self.say_in_strip("no active port forwards", false, cx);
                } else {
                    let list = self
                        .forwarded_ports
                        .iter()
                        .map(|fwd| {
                            format!(
                                "{}:{} -> localhost:{}",
                                fwd.host_label, fwd.remote_port, fwd.local_port
                            )
                        })
                        .collect::<Vec<_>>()
                        .join(" · ");
                    self.say_in_strip(format!("forwarded: {list}"), false, cx);
                }
                return;
            }
            Command::StopAllPortForwards => {
                if self.forwarded_ports.is_empty() {
                    self.say_in_strip("no active port forwards", false, cx);
                } else {
                    self.backend.send(CommandMessage::StopAllPortForwards);
                }
                return;
            }
            Command::CopyMobilePwaLink => {
                if let Err(error) = self.copy_mobile_pwa_link(cx) {
                    self.say_in_strip(format!("{error:#}"), true, cx);
                }
                return;
            }
            Command::CopyServerAuthToken => {
                if let Err(error) = self.copy_server_auth_token(cx) {
                    self.say_in_strip(format!("{error:#}"), true, cx);
                }
                return;
            }
            Command::ServerStatus => {
                let summary = self.server_status_summary();
                self.say_in_strip(summary, false, cx);
                return;
            }
        };
        self.perform_action(action, window, cx);
    }

    /// The pointer moved over a row: it becomes the choice, unless the
    /// pointer hasn't really moved and the list scrolled under it instead.
    fn point_at_palette_row(
        &mut self,
        destination: Destination,
        position: gpui::Point<gpui::Pixels>,
        cx: &mut Context<Self>,
    ) {
        let Some(palette) = self.palette.as_mut() else {
            return;
        };
        if palette.pointer.replace(position) == Some(position) {
            return;
        }
        if palette.selected != Some(destination) {
            palette.selected = Some(destination);
            cx.notify();
        }
    }

    /// The row the keys act on: the one chosen while it is listed, else the
    /// best match, or with nothing typed the tab you were in before this one.
    fn palette_choice(&self, rows: &[Row]) -> usize {
        let Some(palette) = self.palette.as_ref() else {
            return 0;
        };
        let position =
            |destination: Destination| rows.iter().position(|row| row.destination == destination);
        if let Some(index) = palette.selected.and_then(position) {
            return index;
        }
        if !palette.query.trim().is_empty() {
            return 0;
        }
        let active = self.active_tab_id();
        self.previous_tab
            .and_then(|tab_id| position(Destination::Tab(tab_id)))
            .or_else(|| {
                rows.iter().position(|row| {
                    matches!(row.destination, Destination::Tab(tab_id) if Some(tab_id) != active)
                })
            })
            .unwrap_or(0)
    }

    /// The map narrowed to what `query` matches, best first.
    fn palette_rows(&self, query: &str) -> Vec<Row> {
        let mut rows = self.palette_map();
        let terms = query.split_whitespace().collect::<Vec<_>>();
        if terms.is_empty() {
            rows.retain(|row| !row.quiet);
            return rows;
        }
        let number = query.trim().parse::<usize>().ok();
        rows.retain_mut(|row| {
            let Some((score, matched)) = match_row(row, &terms, number) else {
                return false;
            };
            row.score = score;
            row.matched = matched;
            if row.hint.is_none() {
                row.hint = row.home.take().map(|home| (home, FAINT_TEXT));
            }
            true
        });
        rank(&mut rows);
        if let Some(port) = parse_forward_port_query(query)
            && !rows
                .iter()
                .any(|row| row.destination == Destination::ForwardPort(port))
        {
            let host = self.active_host.target.label();
            let mut row = Row::new(
                Destination::ForwardPort(port),
                "port",
                format!("forward {host}:{port} → localhost:{port}"),
                1,
            );
            row.mark = Mark::Dot(Ink::Teal.color());
            row.hint = Some(("enter to forward & open".to_owned(), MUTED_TEXT));
            rows.insert(0, row);
        }
        if rows.is_empty()
            && self
                .terminal_input_pane_id()
                .is_some_and(|pane_id| self.active_agent_pane() != Some(pane_id))
        {
            let mut row = Row::new(
                Destination::FindInPane,
                "find",
                format!("find “{}” in this pane", query.trim()),
                3,
            );
            row.tone = MUTED_TEXT;
            row.hint = Some(("⌘f".to_owned(), FAINT_TEXT));
            rows.push(row);
        }
        rows
    }

    /// Everything the palette can go to, in the order of the map.
    fn palette_map(&self) -> Vec<Row> {
        let mut rows = Vec::new();
        if let Some(session) = &self.session {
            for (position, tab) in session.tabs.iter().enumerate() {
                self.push_tab_rows(&mut rows, position, tab, tab.id == session.active_tab);
            }
        }
        self.push_fleet_rows(&mut rows);
        self.push_port_rows(&mut rows);
        let current = self.session.as_ref().map(|session| session.id);
        for session in self
            .sessions
            .iter()
            .filter(|session| Some(session.id) != current)
        {
            let mut row = Row::new(
                Destination::Session(session.id),
                "session",
                session.name.clone(),
                1,
            );
            row.hint = Some((format_session_pane_count(session.pane_count), FAINT_TEXT));
            rows.push(row);
        }
        for (command, keys, label, also) in self.palette_commands() {
            let mut row = Row::new(Destination::Command(command), keys, label.to_owned(), 2);
            row.tone = MUTED_TEXT;
            also.clone_into(&mut row.also);
            rows.push(row);
        }
        self.push_agent_rows(&mut rows);
        self.push_command_rows(&mut rows);
        rows
    }

    /// A row for each command run in the session, the pane the palette
    /// opened over first, found by typing: enter brings its prompt to the
    /// top, in whatever tab it is.
    fn push_command_rows(&self, rows: &mut Vec<Row>) {
        let Some(palette) = &self.palette else {
            return;
        };
        for ran in &palette.ran {
            let mut row = Row::new(
                Destination::Ran(ran.pane_id, ran.row),
                "ran",
                ran.command.clone(),
                3,
            );
            row.tone = MUTED_TEXT;
            row.quiet = true;
            let tone = if ran.ending.failed().is_some() {
                SIGNAL
            } else {
                FAINT_TEXT
            };
            // `failed` lists every command that failed, wherever it ran.
            if ran.ending.failed().is_some() {
                "failed exit error".clone_into(&mut row.also);
            }
            let words = scrollback::ending_words(ran.ending);
            row.hint = match (words, &ran.place) {
                (Some(words), Some(place)) => Some((format!("{words} · {place}"), tone)),
                (words, place) => words
                    .map(|words| (words, tone))
                    .or_else(|| place.clone().map(|place| (place, FAINT_TEXT))),
            };
            rows.push(row);
        }
    }

    /// A row for each coding agent running across the Tailnet, in whatever
    /// host, tab, or session: its name, optional host, and what it was asked.
    fn push_fleet_rows(&self, rows: &mut Vec<Row>) {
        let active_origin = self.active_host.target.origin();
        for tagged in self.all_fleet_agents() {
            let agent = &tagged.agent;
            if !agent.state.is_live() {
                continue;
            }
            let name = fleet::agent_name(agent.kind);
            let host_prefix = tagged
                .origin
                .label()
                .map_or_else(String::new, |host| format!("[{host}] "));
            let label = agent.task.as_ref().map_or_else(
                || format!("{host_prefix}{name}"),
                |task| format!("{host_prefix}{name} · {task}"),
            );
            let mut row = Row::new(
                Destination::FleetAgent(agent.pane_id, agent.session_id),
                "agent",
                label,
                1,
            );
            let wants = agent.state.wants_user();
            let ink = if tagged.origin == active_origin {
                self.session
                    .as_ref()
                    .and_then(|session| {
                        session
                            .tabs
                            .iter()
                            .find(|tab| tab.layout.contains(agent.pane_id))
                    })
                    .map_or(color(MUTED_TEXT), |tab| self.tab_ink(tab.id).color())
            } else {
                tagged
                    .origin
                    .ink()
                    .map_or_else(|| Ink::Teal.color(), |idx| Ink::from_index(idx).color())
            };
            row.mark = if wants {
                Mark::Dot(color(SIGNAL))
            } else {
                Mark::Ring(ink)
            };
            row.tone = MUTED_TEXT;
            row.hint = Some((
                agent.state.word().to_owned(),
                if wants { SIGNAL } else { FAINT_TEXT },
            ));
            row.also = format!(
                "{} {} {} fleet agent",
                agent.kind.command(),
                agent.project.name,
                tagged.origin.label().unwrap_or("local")
            );
            rows.push(row);
        }
    }

    /// Active port forwards and remote listening ports when attached to a
    /// remote native `muxd` host.
    fn push_port_rows(&self, rows: &mut Vec<Row>) {
        if !self.active_host.is_remote_native() {
            return;
        }
        for fwd in &self.forwarded_ports {
            let mut row = Row::new(
                Destination::StopForwardPort(fwd.remote_port),
                "fwd",
                format!(
                    "stop {}:{} → localhost:{}",
                    fwd.host_label, fwd.remote_port, fwd.local_port
                ),
                1,
            );
            row.mark = Mark::Dot(color(SAGE));
            row.tone = MUTED_TEXT;
            row.hint = Some(("enter to stop".to_owned(), FAINT_TEXT));
            row.also = format!(
                "port forward forwarded tunnel stop :{} {}",
                fwd.remote_port, fwd.local_port
            );
            rows.push(row);
        }
        let host = self.active_host.target.label();
        let mut seen = HashSet::new();
        for port in &self.listening_ports {
            if !seen.insert(port.port)
                || self
                    .forwarded_ports
                    .iter()
                    .any(|fwd| fwd.remote_port == port.port)
            {
                continue;
            }
            let proc = port
                .process_name
                .as_deref()
                .map_or_else(String::new, |name| format!(" ({name})"));
            let mut row = Row::new(
                Destination::ForwardPort(port.port),
                "port",
                format!("forward {host}:{}{proc}", port.port),
                1,
            );
            row.mark = Mark::Ring(Ink::Teal.color());
            row.tone = MUTED_TEXT;
            row.quiet = true;
            row.hint = Some(("forward & open".to_owned(), FAINT_TEXT));
            row.also = format!("port forward listen open :{} {}", port.port, host);
            rows.push(row);
        }
    }

    /// A row for each agent ⌃a offers: the one already in this tab to go
    /// back to, else one to start where the keys are.
    fn push_agent_rows(&self, rows: &mut Vec<Row>) {
        for (index, profile) in self.profiles.iter().enumerate() {
            if !self.settings.agent_enabled(&profile.id) {
                continue;
            }
            let name = agent_view::profile_title(profile);
            let running = self
                .agents_for_active_tab()
                .find(|agent| agent.name == profile.spec.name);
            let (label, hint) = match running {
                Some(agent) => (
                    format!("show {name}"),
                    agent_view::agent_state(agent.status)
                        .map(|(state, tone)| (state.to_owned(), tone)),
                ),
                None => (
                    format!("open {name} here"),
                    (self.agent_availability.get(&profile.id) == Some(&false))
                        .then(|| ("not installed".to_owned(), FAINT_TEXT)),
                ),
            };
            let mut row = Row::new(Destination::Agent(index), "agent", label, 2);
            row.tone = MUTED_TEXT;
            row.hint = hint;
            row.quiet = true;
            row.also = format!("{} agent acp", agent_view::agent_handle(profile));
            rows.push(row);
        }
    }

    /// Show an agent in the pane with the keys: the session of it already
    /// in this tab, or a new one. One that isn't installed opens the
    /// launcher on it, which says how to install it.
    fn open_agent_from_palette(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(profile) = self.profiles.get(index).cloned() else {
            return;
        };
        if self
            .active_agent_pane()
            .is_none_or(|pane_id| Some(pane_id) != self.focused_pane_id())
        {
            self.toggle_agent_pane(window, cx);
        }
        let running = self
            .agents_for_active_tab()
            .find(|agent| agent.name == profile.spec.name)
            .map(|agent| agent.id);
        if let Some(session_id) = running {
            self.select_active_tab_agent(Some(session_id));
            self.focus_agent_composer(window);
        } else if self.agent_availability.get(&profile.id) == Some(&false) {
            self.select_active_tab_agent(None);
            self.launcher_choice = Some(profile.id);
        } else {
            self.launch_agent_profile(&profile, window, cx);
        }
        cx.notify();
    }

    /// A tab's row, then a row for each of its panes when it has more than
    /// one.
    fn push_tab_rows(
        &self,
        rows: &mut Vec<Row>,
        position: usize,
        tab: &mux_workspace::Tab,
        active: bool,
    ) {
        let ink = self.tab_ink(tab.id);
        let name = self.tab_label(tab);
        let mut panes = Vec::new();
        tab.layout.pane_ids(&mut panes);
        let places = panes
            .iter()
            .enumerate()
            .map(|(index, pane_id)| self.pane_place(tab.id, *pane_id, index + 1))
            .collect::<Vec<_>>();
        let hint = self.palette_tab_hint(tab, active, &name, &places);
        let mut row = Row::new(
            Destination::Tab(tab.id),
            (position + 1).to_string(),
            name.clone(),
            0,
        );
        let calling = hint.as_ref().is_some_and(|(_, tone)| *tone == SIGNAL);
        row.mark = Mark::Dot(if calling { color(SIGNAL) } else { ink.color() });
        row.hint = hint;
        row.also = places.join(" ");
        rows.push(row);
        if panes.len() < 2 {
            return;
        }
        let focused = self.focused_pane_id();
        for (pane_id, place) in panes.into_iter().zip(places) {
            let mut row = Row::new(Destination::Pane(tab.id, pane_id), "", place, 0);
            row.tone = MUTED_TEXT;
            row.mark = if self.pane_call(pane_id).is_some() {
                Mark::Dot(color(SIGNAL))
            } else if self.pane_exits.contains_key(&pane_id) {
                Mark::Ring(color(FAINT_TEXT))
            } else {
                Mark::Ring(ink.color())
            };
            row.hint = self.palette_pane_hint(tab.id, pane_id, active && focused == Some(pane_id));
            row.home = Some(name.clone());
            row.also.clone_from(&name);
            rows.push(row);
        }
    }

    /// What a pane is showing, as its head says it.
    fn pane_place(&self, tab_id: TabId, pane_id: PaneId, number: usize) -> String {
        if self.agent_panes.get(&tab_id) == Some(&pane_id) {
            return self
                .tab_agent(tab_id)
                .map_or_else(|| "agent".to_owned(), agent_view::agent_title);
        }
        let shown = self.panes.get(&pane_id).and_then(PaneReplica::head_title);
        match (self.pane_name(pane_id), shown) {
            (Some(name), Some(shown)) => format!("{name} · {shown}"),
            (Some(name), None) => name.to_owned(),
            (None, shown) => shown.unwrap_or_else(|| format!("pane {number}")),
        }
    }

    /// The agent a tab's agent pane shows, as `active_agent` finds it for
    /// the tab on screen.
    pub(super) fn tab_agent(&self, tab_id: TabId) -> Option<&AgentSessionSnapshot> {
        let mut agents = self.agents.iter().filter(move |agent| {
            agent.tab_id == Some(tab_id) && agent_session_is_visible(agent.status)
        });
        match self.selected_agents.get(&tab_id) {
            Some(Some(session_id)) => {
                let agents = agents.collect::<Vec<_>>();
                agents
                    .iter()
                    .find(|agent| agent.id == *session_id)
                    .or_else(|| agents.first())
                    .copied()
            }
            Some(None) => None,
            None => agents.next(),
        }
    }

    /// What a tab's row says after its name: what one of its panes or its
    /// agent wants, that it is the tab on screen, or, for a tab with one
    /// pane and a name of its own, what that pane is showing.
    fn palette_tab_hint(
        &self,
        tab: &mux_workspace::Tab,
        active: bool,
        name: &str,
        places: &[String],
    ) -> Option<(String, u32)> {
        // The agent's own row, below, says what it asks.
        if !active && self.fleet_waits_in_tab(tab.id) {
            return Some(("needs you".to_owned(), SIGNAL));
        }
        if let Some(call) = self.tab_call(tab) {
            return Some((pane_calls::call_words(call).to_owned(), SIGNAL));
        }
        let agents = || {
            self.agents
                .iter()
                .filter(|agent| agent.tab_id == Some(tab.id))
        };
        let unseen = agents().any(|agent| self.agent_unseen.contains(&agent.id));
        match agent_tab_activity(agents().map(|agent| agent.status)) {
            Some(AgentTabActivity::Attention) => {
                return Some(("needs you".to_owned(), SIGNAL));
            }
            Some(AgentTabActivity::Working) => {
                return Some(("agent working".to_owned(), MUTED_TEXT));
            }
            Some(AgentTabActivity::Idle) if unseen => {
                return Some(("agent finished".to_owned(), SAGE));
            }
            _ => {}
        }
        if active {
            return Some(("current".to_owned(), SAGE));
        }
        match places {
            [place] if place != name => Some((place.clone(), FAINT_TEXT)),
            _ => None,
        }
    }

    fn palette_pane_hint(
        &self,
        tab_id: TabId,
        pane_id: PaneId,
        current: bool,
    ) -> Option<(String, u32)> {
        if let Some(call) = self.pane_call(pane_id) {
            let said = self.fleet_said_in(pane_id, pane_calls::call_words(call));
            return Some((said, SIGNAL));
        }
        if let Some(status) = self.pane_exits.get(&pane_id) {
            let tone = if status.success { FAINT_TEXT } else { SIGNAL };
            return Some((pane_exit::exit_words(*status), tone));
        }
        if self.agent_panes.get(&tab_id) == Some(&pane_id)
            && let Some((state, tone)) = self
                .tab_agent(tab_id)
                .and_then(|agent| agent_view::agent_state(agent.status))
        {
            return Some((state.to_owned(), tone));
        }
        current.then(|| ("current".to_owned(), SAGE))
    }

    /// What mux can do, each with the keys that do it and other words it
    /// answers to. Some say what they will do to the pane or tab on screen.
    #[allow(clippy::too_many_lines)] // One entry per command.
    fn palette_commands(&self) -> [(Command, &'static str, &'static str, &'static str); 44] {
        let zoomed = self.active_tab_zoomed();
        let agent_here = self
            .active_agent_pane()
            .is_some_and(|pane_id| Some(pane_id) == self.focused_pane_id());
        [
            (Command::NewTab, "⌃t n", "new tab", "create open add"),
            (
                Command::SplitRight,
                "⌃p r",
                "split right",
                "new pane beside vertical",
            ),
            (
                Command::SplitDown,
                "⌃p d",
                "split down",
                "new pane below horizontal",
            ),
            (
                Command::Zoom,
                "⌃p f",
                if zoomed {
                    "show every pane"
                } else {
                    "zoom this pane"
                },
                "maximise maximize fullscreen unzoom",
            ),
            (Command::Resize, "⌃p ⌃n", "resize panes", "size grow shrink"),
            (
                Command::Lock,
                "⌃g",
                "lock: every key to the program",
                "locked passthrough ctrl prefix",
            ),
            (
                Command::EqualizePanes,
                "⌃p ⌃n =",
                "even out panes",
                "equalize balance same size split",
            ),
            (
                Command::NextPane,
                "",
                "next pane",
                "focus switch cycle other",
            ),
            (Command::RenameTab, "⌃t r", "rename this tab", "name title"),
            (
                Command::MoveTabLeft,
                "⌃t ⇧h",
                "move this tab left",
                "reorder order shift earlier",
            ),
            (
                Command::MoveTabRight,
                "⌃t ⇧l",
                "move this tab right",
                "reorder order shift later",
            ),
            (
                Command::BreakPane,
                "⌃t b",
                "move this pane to a new tab",
                "break out detach pop split own",
            ),
            (
                Command::ReopenTab,
                "",
                "reopen the tab or pane closed last",
                "undo restore closed tab pane split back",
            ),
            (
                Command::RenamePane,
                "⌃p c",
                "name this pane",
                "rename title label pane",
            ),
            (
                Command::SyncTab,
                "⌃t s",
                if self.active_tab_synced() {
                    "stop typing into every pane"
                } else {
                    "type into every pane in this tab"
                },
                "sync synchronize broadcast all panes",
            ),
            (
                Command::TabInk,
                "⌃t c",
                "change this tab's ink",
                "colour color",
            ),
            (
                Command::Find,
                "⌘f",
                "find in this pane",
                "search look grep history scrollback",
            ),
            (
                Command::Clear,
                "",
                "clear this pane",
                "clean wipe cls history scrollback",
            ),
            (
                Command::Reset,
                "",
                "reset this pane's terminal",
                "reset garbled broken stuck mouse mode ris stty sane",
            ),
            (
                Command::SelectOutput,
                "",
                "select the last command's output",
                "output result printed prompt",
            ),
            (
                Command::CopyOutput,
                "",
                "copy the last command's output",
                "clipboard result printed",
            ),
            (
                Command::OpenHistory,
                "",
                "open this pane's history in an editor",
                "scrollback export save text file dump",
            ),
            (
                Command::RevealDirectory,
                "",
                "show this pane's directory in Finder",
                "reveal open folder cwd working",
            ),
            (
                Command::GoToCall,
                "⌘j",
                "go to the pane that called",
                "jump bell notification agent waiting needs attention",
            ),
            (
                Command::QuickSelect,
                "⌘⇧space",
                "quick select",
                "copy paste url link path hash hint pick yank",
            ),
            (
                Command::Agent,
                "⌃a",
                if agent_here {
                    "back to the shell"
                } else {
                    "open an agent here"
                },
                "claude code codex copilot acp ai chat",
            ),
            (
                Command::Fleet,
                "⌘⇧a",
                if self.fleet_open() {
                    "hide the fleet"
                } else {
                    "show the fleet"
                },
                "agents roster claude codex copilot running waiting",
            ),
            (
                Command::FleetWall,
                "",
                "show the fleet as a grid",
                "agents wall tiles panes all overview claude codex copilot",
            ),
            (
                Command::StartFleetAgent,
                "",
                "start an agent here",
                "new run launch claude codex copilot gemini fleet tab",
            ),
            (
                Command::FleetHooks,
                "",
                "hook coding agents…",
                "hooks install uninstall claude codex copilot fleet",
            ),
            (
                Command::Sessions,
                "⌘⇧h",
                "teleport: hosts & sessions",
                "sessions hosts switch attach remote tailnet ssh workspace",
            ),
            (
                Command::ForwardPort,
                "",
                "forward port…",
                "port forward tunnel localhost remote open",
            ),
            (
                Command::ForwardedPorts,
                "",
                "forwarded ports",
                "port forwards tunnels active list",
            ),
            (
                Command::StopAllPortForwards,
                "",
                "stop all port forwards",
                "close stop port forwards tunnels",
            ),
            (
                Command::NewSession,
                "",
                "start a session here",
                "new session create workspace",
            ),
            (
                Command::Settings,
                "⌘,",
                "settings",
                "preferences agents config server tailnet",
            ),
            (
                Command::CopyMobilePwaLink,
                "",
                "copy mobile pwa link",
                "pwa android mobile web url tailnet share token",
            ),
            (
                Command::CopyServerAuthToken,
                "",
                "copy server auth token",
                "server token bearer secret tailnet pwa auth",
            ),
            (
                Command::ServerStatus,
                "",
                "server status",
                "tailnet server daemon listen tcp web pwa port status",
            ),
            (
                Command::BiggerText,
                "",
                "bigger text",
                "font size larger increase zoom in",
            ),
            (
                Command::SmallerText,
                "",
                "smaller text",
                "font size decrease zoom out",
            ),
            (
                Command::ActualSize,
                "",
                "actual text size",
                "font size reset default",
            ),
            (Command::ClosePane, "⌃p x", "close this pane", "kill exit"),
            (Command::CloseTab, "⌃t x", "close this tab", "kill exit"),
        ]
    }

    /// The palette over everything, on a scrim that closes it when clicked.
    pub(super) fn render_palette(
        &self,
        viewport: gpui::Size<gpui::Pixels>,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let palette = self.palette.as_ref()?;
        let rows = self.palette_rows(&palette.query);
        let chosen = self.palette_choice(&rows);
        let (width, height) = (f32::from(viewport.width), f32::from(viewport.height));
        let slab_width = PALETTE_WIDTH.min(width - 32.0);

        let list = Self::palette_list(palette, &rows, chosen, cx);
        let pastes = rows
            .get(chosen)
            .is_some_and(|row| matches!(row.destination, Destination::Ran(..)));
        let query = palette_query(&palette.input, pastes);
        let top = height * 0.14;
        let slab = v_flex()
            .id("palette")
            .key_context("MuxPalette")
            .on_action(cx.listener(|this, _: &NextPaletteRow, _, cx| this.move_palette(1, cx)))
            .on_action(cx.listener(|this, _: &PreviousPaletteRow, _, cx| {
                this.move_palette(-1, cx);
            }))
            .on_action(cx.listener(|this, _: &ChoosePaletteRow, window, cx| {
                this.choose_palette_row(window, cx);
            }))
            .on_action(cx.listener(|this, _: &PastePaletteRow, window, cx| {
                this.paste_palette_row(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ClosePalette, window, cx| {
                this.close_palette(window, cx);
            }))
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .absolute()
            .top(px(top))
            .left(px((width - slab_width) / 2.0))
            .w(px(slab_width))
            .max_h(px(height * 0.72))
            .overflow_hidden()
            .rounded(px(12.0))
            .border_1()
            .border_color(hairline(0.10))
            .bg(color(SURFACE))
            .shadow_lg()
            .font_family(EMBEDDED_TERMINAL_FONT)
            .text_size(px(13.0))
            .text_color(color(TEXT))
            .child(query)
            .child(list);
        let scrim = div()
            .id("palette-scrim")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .bg(color(GROUND).opacity(0.66))
            .occlude()
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, _, window, cx| this.close_palette(window, cx)),
            );
        if self.motion == MotionPreference::Reduced {
            return Some(scrim.child(slab).into_any_element());
        }
        let slab = slab.with_animation(
            "palette-drop",
            interface_animation(160),
            move |slab, delta| slab.top(px(top - 6.0 * (1.0 - delta))),
        );
        Some(
            scrim
                .child(slab)
                .with_animation("palette-in", interface_animation(120), |scrim, delta| {
                    scrim.opacity(delta)
                })
                .into_any_element(),
        )
    }

    /// The rows, scrolling once there are more than fit. With nothing typed
    /// a little room opens between tabs, sessions and commands.
    fn palette_list(
        palette: &Palette,
        rows: &[Row],
        chosen: usize,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let narrowed = !palette.query.trim().is_empty();
        let mut list = v_flex()
            .id("palette-rows")
            .flex_initial()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&palette.scroll)
            .p(px(LIST_PAD));
        let mut group = None;
        for (index, row) in rows.iter().enumerate() {
            let gap = !narrowed && group.is_some_and(|group| group != row.group);
            group = Some(row.group);
            list = list.child(Self::palette_line(index, row, index == chosen, gap, cx));
        }
        if rows.is_empty() {
            list = list.child(
                h_flex()
                    .h(px(ROW_HEIGHT))
                    .pl(px(LABEL_X - LIST_PAD))
                    .text_color(color(FAINT_TEXT))
                    .child("nothing matches"),
            );
        }
        list.into_any_element()
    }

    fn palette_line(
        index: usize,
        row: &Row,
        chosen: bool,
        gap: bool,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let destination = row.destination;
        let label = StyledText::new(row.label.clone()).with_highlights(
            highlight_ranges(&row.label, &row.matched)
                .into_iter()
                .map(|range| {
                    (
                        range,
                        HighlightStyle {
                            color: Some(color(SIGNAL)),
                            ..HighlightStyle::default()
                        },
                    )
                }),
        );
        h_flex()
            .id(SharedString::from(format!("palette-row-{index}")))
            .flex_none()
            .h(px(ROW_HEIGHT))
            .when(gap, |line| line.mt(px(8.0)))
            .px(px(ROW_PAD))
            .items_center()
            .rounded(px(6.0))
            .cursor_pointer()
            .when(chosen, |line| line.bg(wash(0.10)))
            .on_mouse_move(
                cx.listener(move |this, event: &gpui::MouseMoveEvent, _, cx| {
                    this.point_at_palette_row(destination, event.position, cx);
                }),
            )
            .on_click(cx.listener(move |this, _, window, cx| this.go_to(destination, window, cx)))
            .child(
                div()
                    .flex_none()
                    .w(px(GUTTER))
                    .truncate()
                    .text_color(color(FAINT_TEXT))
                    .child(row.kind.clone()),
            )
            .child(
                div()
                    .flex_none()
                    .ml(px(GUTTER_GAP))
                    .size(px(MARK))
                    .rounded_full()
                    .map(|mark| match row.mark {
                        Mark::Dot(ink) => mark.bg(ink),
                        Mark::Ring(ink) => mark.border_1().border_color(ink),
                        Mark::None => mark,
                    }),
            )
            .child(
                div()
                    .ml(px(MARK_GAP))
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(color(if chosen { TEXT } else { row.tone }))
                    .child(label),
            )
            .when_some(row.hint.clone(), |line, (hint, tone)| {
                line.child(
                    div()
                        .flex_none()
                        .max_w(px(220.0))
                        .ml(px(16.0))
                        .truncate()
                        .text_color(color(tone))
                        .child(hint),
                )
            })
            .into_any_element()
    }
}

/// The query line: gofer's prompt over the marks, what is typed in line
/// with the names, and the key that closes it.
fn palette_query(input: &Entity<InputState>, pastes: bool) -> impl IntoElement {
    h_flex()
        .relative()
        .flex_none()
        .h(px(QUERY_HEIGHT))
        // The field pads its text by 4px; this puts what is typed in line
        // with the names below.
        .pl(px(LABEL_X - 4.0))
        .pr(px(16.0))
        .gap(px(16.0))
        .items_center()
        .border_b_1()
        .border_color(hairline(0.07))
        .child(
            h_flex()
                .absolute()
                .left(px(MARK_X - 1.0))
                .top_0()
                .h_full()
                .items_center()
                .text_size(px(14.0))
                .font_weight(FontWeight::BOLD)
                .child("›"),
        )
        .child(
            div().flex_1().min_w_0().child(
                Input::new(input)
                    .appearance(false)
                    .xsmall()
                    .font_family(EMBEDDED_TERMINAL_FONT)
                    .text_size(px(14.0))
                    .text_color(color(TEXT)),
            ),
        )
        // A command run before can be typed at the prompt instead of gone
        // back to.
        .when(pastes, |row| {
            row.gap(px(14.0)).child(
                h_flex()
                    .gap(px(4.0))
                    .text_color(color(FAINT_TEXT))
                    .child(kbd("⇧↩", color(MUTED_TEXT)))
                    .child("type it here"),
            )
        })
        .child(kbd("esc", color(FAINT_TEXT)))
}

/// How a row answers what was typed: every word of it in the row's name,
/// or failing that at the start of a word of what the row also stands for,
/// which counts for less. A bare number goes straight to that tab.
fn match_row(row: &Row, terms: &[&str], number: Option<usize>) -> Option<(i32, Vec<usize>)> {
    if matches!(row.destination, Destination::Tab(_))
        && number.is_some_and(|number| row.kind == number.to_string().as_str())
    {
        return Some((10_000, Vec::new()));
    }
    let mut score = 0;
    let mut matched = Vec::new();
    for term in terms {
        if let Some((points, positions)) = fuzzy_match(term, &row.label)
            .filter(|(_, positions)| reads_as_typed(&row.label, positions))
        {
            score += points;
            if is_a_word_of(term, &row.label) {
                score += WHOLE_WORD;
            }
            matched.extend(positions);
        } else {
            score += word_prefix_match(term, &row.also)?;
        }
    }
    matched.sort_unstable();
    matched.dedup();
    Some((score, matched))
}

/// Whether matched letters read as something typed for this text: each run
/// of them after the first starts a word, or goes on in the word the run
/// before it ended in. `sr` reads as split right and `splt` as split, but
/// `palet` is not "reopen the tab closed last", its letters strewn through
/// the middles of four words.
fn reads_as_typed(text: &str, positions: &[usize]) -> bool {
    let chars = text.chars().collect::<Vec<_>>();
    let word = |index: usize| {
        chars[..=index]
            .iter()
            .enumerate()
            .filter(|&(at, _)| word_start_bonus(&chars, at) > 0)
            .count()
    };
    positions.windows(2).all(|pair| {
        let (previous, at) = (pair[0], pair[1]);
        at == previous + 1 || word_start_bonus(&chars, at) > 0 || word(at) == word(previous)
    })
}

/// How well `query` matches `text`, the way fzf finds it: every character
/// of the query in order, with runs, the starts of words and the start of
/// the text worth more, and gaps worth less. Returns the score and which
/// characters of `text` matched.
fn fuzzy_match(query: &str, text: &str) -> Option<(i32, Vec<usize>)> {
    const MATCH: i32 = 16;
    const GAP_START: i32 = -3;
    const GAP_EXTEND: i32 = -1;
    const RUN: i32 = 8;
    const NONE: i32 = i32::MIN / 4;

    let query = query
        .chars()
        .flat_map(char::to_lowercase)
        .collect::<Vec<_>>();
    let chars = text.chars().collect::<Vec<_>>();
    let lower = chars
        .iter()
        .map(|character| character.to_lowercase().next().unwrap_or(*character))
        .collect::<Vec<_>>();
    let (m, n) = (query.len(), chars.len());
    if m == 0 {
        return Some((0, Vec::new()));
    }
    let mut rest = lower.iter();
    if !query
        .iter()
        .all(|wanted| rest.any(|character| character == wanted))
    {
        return None;
    }
    let bonus = (0..n)
        .map(|index| word_start_bonus(&chars, index))
        .collect::<Vec<_>>();
    // score[i * n + j]: the best way to match query[..=i] with query[i] at
    // text[j]; run is the bonus a run of matches carries along; from is the
    // previous match, for reading the positions back.
    let mut score = vec![NONE; m * n];
    let mut run = vec![0; m * n];
    let mut from = vec![usize::MAX; m * n];
    for i in 0..m {
        let (mut gap, mut gap_from) = (NONE, usize::MAX);
        for j in 0..n {
            if i > 0 && j >= 2 {
                let skipped = score[(i - 1) * n + j - 2];
                let extended = if gap > NONE { gap + GAP_EXTEND } else { NONE };
                if skipped > NONE && skipped + GAP_START >= extended {
                    gap = skipped + GAP_START;
                    gap_from = j - 2;
                } else {
                    gap = extended;
                }
            }
            if lower[j] != query[i] {
                continue;
            }
            let cell = i * n + j;
            if i == 0 {
                score[cell] = MATCH + bonus[j] * 2;
                run[cell] = bonus[j];
                continue;
            }
            let after = (j >= 1)
                .then(|| (i - 1) * n + j - 1)
                .filter(|previous| score[*previous] > NONE)
                .map(|previous| {
                    let carried = bonus[j].max(run[previous]);
                    (score[previous] + MATCH + carried.max(RUN), carried)
                });
            let jump = (gap > NONE).then(|| gap + MATCH + bonus[j]);
            match (after, jump) {
                (Some((points, carried)), jump) if jump.is_none_or(|jump| points >= jump) => {
                    score[cell] = points;
                    run[cell] = carried;
                    from[cell] = j - 1;
                }
                (_, Some(points)) => {
                    score[cell] = points;
                    run[cell] = bonus[j];
                    from[cell] = gap_from;
                }
                _ => {}
            }
        }
    }
    let last = (m - 1) * n;
    let (end, best) = (0..n)
        .map(|j| (j, score[last + j]))
        .filter(|(_, points)| *points > NONE)
        .max_by_key(|(j, points)| (*points, Reverse(*j)))?;
    let mut positions = vec![0; m];
    let mut j = end;
    for i in (0..m).rev() {
        positions[i] = j;
        if i > 0 {
            j = from[i * n + j];
        }
    }
    Some((best, positions))
}

/// Best first; between equals, the shorter name, since what was typed is
/// more of it. Otherwise rows keep the order of the map.
fn rank(rows: &mut [Row]) {
    rows.sort_by_key(|row| (Reverse(row.score), row.label.chars().count()));
}

/// What typing a whole word of a name is worth over typing the start of one,
/// so `code` finds claude code before codex.
const WHOLE_WORD: i32 = 8;

fn is_a_word_of(term: &str, text: &str) -> bool {
    text.split(|character: char| !character.is_alphanumeric())
        .any(|word| word.eq_ignore_ascii_case(term))
}

/// Whether `term` starts one of the words of `text`, and what that is
/// worth: less than a match in a name, so names come first. Letters picked
/// out of the middle of other words would only be noise here.
fn word_prefix_match(term: &str, text: &str) -> Option<i32> {
    let term = term.to_lowercase();
    let text = text.to_lowercase();
    let mut previous = None;
    for (offset, character) in text.char_indices() {
        let starts_word = character.is_alphanumeric()
            && previous.is_none_or(|previous: char| !previous.is_alphanumeric());
        if starts_word && text[offset..].starts_with(&term) {
            return Some(6 * i32::try_from(term.chars().count()).unwrap_or(i32::MAX / 12));
        }
        previous = Some(character);
    }
    None
}

/// What a match is worth for where it falls: the start of the text, of a
/// path component, of a word, or a capital inside one.
fn word_start_bonus(chars: &[char], index: usize) -> i32 {
    let Some(&previous) = index
        .checked_sub(1)
        .and_then(|previous| chars.get(previous))
    else {
        return 10;
    };
    let current = chars[index];
    if previous == '/' {
        9
    } else if !previous.is_alphanumeric() && current.is_alphanumeric() {
        8
    } else if previous.is_lowercase() && current.is_uppercase() {
        7
    } else {
        0
    }
}

/// The byte ranges of `label` covering the characters at `matched`, joined
/// where they touch.
fn highlight_ranges(label: &str, matched: &[usize]) -> Vec<Range<usize>> {
    let mut ranges: Vec<Range<usize>> = Vec::new();
    for (index, (offset, character)) in label.char_indices().enumerate() {
        if matched.binary_search(&index).is_err() {
            continue;
        }
        let end = offset + character.len_utf8();
        match ranges.last_mut() {
            Some(range) if range.end == offset => range.end = end,
            _ => ranges.push(offset..end),
        }
    }
    ranges
}

/// Parse an inline port-forward query from the palette:
/// `forward 3000`, `port 8080`, or `:5173`.
fn parse_forward_port_query(query: &str) -> Option<u16> {
    let trimmed = query.trim();
    if let Some(rest) = trimmed.strip_prefix(':') {
        return ports::parse_port_input(rest);
    }
    let parts = trimmed.split_whitespace().collect::<Vec<_>>();
    match parts.as_slice() {
        [verb, port]
            if verb.eq_ignore_ascii_case("forward")
                || verb.eq_ignore_ascii_case("fwd")
                || verb.eq_ignore_ascii_case("port") =>
        {
            ports::parse_port_input(port)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn positions(query: &str, text: &str) -> Option<Vec<usize>> {
        fuzzy_match(query, text).map(|(_, positions)| positions)
    }

    #[test]
    fn letters_match_in_order_at_the_starts_of_words() {
        assert_eq!(positions("sr", "split right"), Some(vec![0, 6]));
        assert_eq!(positions("mux", "~/projects/mux"), Some(vec![11, 12, 13]));
        assert_eq!(positions("CW", "cargo watch"), Some(vec![0, 6]));
        assert_eq!(positions("ba", "abc"), None);
        assert_eq!(positions("", "anything"), Some(vec![]));
    }

    #[test]
    fn strewn_letters_do_not_match() {
        let reads = |query, text| {
            let (_, positions) = fuzzy_match(query, text).unwrap();
            reads_as_typed(text, &positions)
        };
        assert!(reads("sr", "split right"));
        assert!(reads("splt", "split right"));
        assert!(reads("oad", "reload config"));
        assert!(reads("cw", "cargo watch"));
        assert!(!reads("palet", "reopen the tab closed last"));
    }

    #[test]
    fn a_run_beats_scattered_letters() {
        let (run, _) = fuzzy_match("test", "cargo test").unwrap();
        let (scattered, _) = fuzzy_match("test", "the extra step").unwrap();
        assert!(run > scattered);
    }

    #[test]
    fn a_name_outranks_what_a_row_also_stands_for() {
        let tab = TabId::new();
        let mut gofer = Row::new(Destination::Tab(tab), "2", "gofer".to_owned(), 0);
        gofer.also = "cargo watch".to_owned();
        let mut pane = Row::new(
            Destination::Pane(tab, PaneId::new()),
            "",
            "cargo watch".to_owned(),
            0,
        );
        pane.also = "gofer".to_owned();
        let named = |row: &Row, query: &str| match_row(row, &[query], None).unwrap().0;
        assert!(named(&gofer, "gofer") > named(&pane, "gofer"));
        assert!(named(&pane, "cargo") > named(&gofer, "cargo"));
        // Each word may match a different part of the row.
        assert!(match_row(&pane, &["gofer", "watch"], None).is_some());
        assert!(match_row(&pane, &["gofer", "vim"], None).is_none());
        // What a row stands for has to be matched from the start of a word.
        assert!(match_row(&gofer, &["wat"], None).is_some());
        assert!(match_row(&gofer, &["cw"], None).is_none());
        // A bare number is that tab.
        assert_eq!(match_row(&gofer, &["2"], Some(2)).unwrap().0, 10_000);
    }

    #[test]
    fn ties_go_to_the_name_the_typing_covers_more_of() {
        let row = |label: &str| {
            Row::new(
                Destination::Session(SessionId::new()),
                "",
                label.to_owned(),
                0,
            )
        };
        let mut rows = vec![row("open claude code here"), row("open codex here")];
        let best = |rows: &mut Vec<Row>, query: &str| {
            for row in rows.iter_mut() {
                row.score = match_row(row, &[query], None).map_or(i32::MIN, |(score, _)| score);
            }
            rank(rows);
            rows[0].label.clone()
        };
        assert_eq!(best(&mut rows, "cod"), "open codex here");
        assert_eq!(best(&mut rows, "code"), "open claude code here");
    }

    #[test]
    fn highlights_cover_whole_characters() {
        assert_eq!(highlight_ranges("a—bc", &[0, 1, 3]), vec![0..4, 5..6]);
        assert_eq!(highlight_ranges("abc", &[]), Vec::<Range<usize>>::new());
    }

    #[test]
    fn forward_port_palette_query_accepts_verbs_and_colon_ports() {
        assert_eq!(parse_forward_port_query("forward 3000"), Some(3000));
        assert_eq!(parse_forward_port_query("fwd :8080"), Some(8080));
        assert_eq!(parse_forward_port_query("port 5173"), Some(5173));
        assert_eq!(parse_forward_port_query(":9000"), Some(9000));
        assert_eq!(parse_forward_port_query("forward 0"), None);
        assert_eq!(parse_forward_port_query("3000"), None);
    }
}
