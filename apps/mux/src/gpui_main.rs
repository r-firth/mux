#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)]

mod agent_completion;
mod agent_view;
mod backend;
mod chrome;
mod cursor_blink;
mod cursor_click;
mod desktop_notice;
#[cfg(all(target_os = "macos", debug_assertions))]
mod draw_unseen;
mod early_typing;
mod file_drop;
mod find;
mod fleet;
mod gpui_terminal;
mod ground;
mod history_compression;
mod hosts;
mod ime;
mod layout;
mod links;
mod motion;
mod palette;
mod pane_calls;
mod pane_drag;
mod pane_exit;
mod pane_menu;
mod pane_names;
mod pane_parser;
mod ports;
mod progress;
mod prompt_flash;
mod quick_select;
mod run_clock;
mod scrollback;
mod seams;
mod select_extend;
mod select_keys;
mod select_scroll;
mod session_sheet;
mod settings;
mod settings_sheet;
mod sync_input;
mod window_frame;

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::process::Command;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use agent_completion::{
    AgentCommandArgument, AgentCompletionKind, AgentCompletionMenu, AgentCompletionProvider,
};
use anyhow::{Context as _, Result, anyhow};
use backend::{BackendHandle, CloseTarget, CommandMessage};
use bezel::{
    theme::{self as bezel_theme, Appearance as BezelAppearance, Theme as BezelTheme},
    ui::{self as bezel_ui, icons as bezel_icons},
};
use chrome::Ink;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    Animation, AnimationExt as _, App, AppContext as _, AssetSource, Bounds, Context, Entity,
    FocusHandle, FontWeight, Hsla, InteractiveElement as _, IntoElement, KeyBinding, KeyDownEvent,
    KeyUpEvent, Menu, MenuItem, ObjectFit, ParentElement as _, Render, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled, StyledImage as _, SystemMenuType, TitlebarOptions,
    Window, WindowOptions, div, img, linear_color_stop, linear_gradient, point, px, rgb, size,
};
use gpui_component::{
    InteractiveElementExt as _, Sizable as _, Theme as ComponentTheme, ThemeMode, TitleBar,
    WindowExt as _,
    animation::cubic_bezier,
    h_flex,
    input::{Enter, Input, InputEvent, InputState, Position, Textarea, TextareaState},
    v_flex,
};
use gpui_terminal::{GridMetrics, TerminalRenderCache};
use mux_acp::{
    AgentConfigCategory, AgentConfigValue, AgentConfigValueSelection, AgentContext,
    AgentContextKind, AgentEvent, AgentMessageRole, AgentProfile, AgentPrompt,
    AgentSessionSnapshot, AgentSessionStatus, AgentTimelineItem, AgentTool, AgentToolKind,
    ToolStatus, built_in_agent_profiles,
};
use mux_protocol::{PaneAttachment, ProcessExit, ServerEvent, SessionAttachment, SessionSummary};
use mux_terminal::{
    CellWidth, MouseShape, RenderFrame, Rgb, TerminalEngine, TerminalInteraction, TerminalKey,
    TerminalKeyAction, TerminalKeyEvent, TerminalModifiers, TerminalMouseAction,
    TerminalMouseButton, TerminalMouseEvent, TerminalMouseGeometry, TerminalPoint,
    TerminalRenderer, TerminalSelectionGeometry, TerminalSelectionGestureEvent, TerminalSize,
    TerminalSurfacePosition, TerminalViewportScroll, TitleScanner,
};
use mux_terminal_ghostty::{GhosttyEngine, GhosttyFont, GhosttyTheme};
use mux_workspace::{
    Action, AgentSessionId, Direction, InputMode, Key as MuxKey, KeyChord, Keymap, Modifiers,
    PaneId, Session, SessionId, TabId, WorkspaceCommand,
};
use settings::AppSettings;
use tracing::{debug, error, info, warn};

const WINDOW_WIDTH: f32 = 1120.0;
const WINDOW_HEIGHT: f32 = 720.0;
/// gofer's warm ink: the ground the slabs sit on.
const GROUND: u32 = 0x000c_0a09;
/// Pane slabs and the terminal surface inside them.
const SURFACE: u32 = 0x0015_1210;
const TEXT: u32 = 0x00ec_e8df;
const MUTED_TEXT: u32 = 0x00aa_a397;
const FAINT_TEXT: u32 = 0x0084_7d71;
const SAGE: u32 = 0x00a7_b89c;
const SIGNAL: u32 = 0x00f2_9a6b;
/// How tall a pane's legend is; half of it sits above the slab's edge.
const LEGEND_HEIGHT: f32 = 15.0;
const EMBEDDED_TERMINAL_FONT: &str = "JetBrainsMono Nerd Font Mono";
/// One character of the strip's 12.5px mono face: 600 of its 1000 units.
const STRIP_CHAR_WIDTH: f32 = 7.5;
const INITIAL_USER_EVENT_BATCH_CAPACITY: usize = 8;
/// One step of the agent pane's breath; eight make a cycle.
const AGENT_PULSE_MS: u64 = 300;
const MAX_USER_EVENT_BATCH: usize = 256;
/// Terminal output applied in one go before the window gets a turn. Parsing
/// is the slow part of a flood, and this much takes a few milliseconds, so
/// keys and frames still get in while a pane pours out output.
const MAX_USER_EVENT_BATCH_OUTPUT: usize = 256 * 1024;

struct MuxAssets;

impl AssetSource for MuxAssets {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        if let Some(asset) = chrome::embedded_asset(path) {
            return Ok(Some(Cow::Borrowed(asset)));
        }
        let bezel_assets = bezel_icons::Assets;
        if let Some(asset) = bezel_assets.load(path)? {
            return Ok(Some(asset));
        }
        gpui_component_assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> gpui::Result<Vec<SharedString>> {
        let mut assets = bezel_icons::Assets.list(path)?;
        assets.extend(gpui_component_assets::Assets.list(path)?);
        assets.extend(
            chrome::embedded_assets()
                .into_iter()
                .filter(|asset| asset.starts_with(path)),
        );
        assets.sort_unstable();
        assets.dedup();
        Ok(assets)
    }
}

#[cfg(target_os = "macos")]
fn reduce_motion_requested() -> bool {
    use objc2_app_kit::NSWorkspace;

    NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion()
}

#[cfg(not(target_os = "macos"))]
const fn reduce_motion_requested() -> bool {
    false
}

gpui::actions!(
    mux_agent,
    [
        AcceptAgentCompletion,
        CancelAgentTurn,
        ChoosePaletteRow,
        ClearMuxPane,
        CloseFind,
        CloseMuxPane,
        CloseMuxTab,
        ClosePalette,
        DismissAgentCompletion,
        FindNewer,
        FindOlder,
        ForwardTerminalBacktab,
        GrowMuxText,
        ForwardTerminalTab,
        InsertAgentCompletion,
        NavigateAgentDown,
        NavigateAgentLeft,
        NavigateAgentRight,
        NavigateAgentUp,
        NewMuxSession,
        NewMuxTab,
        ReopenMuxTab,
        NextAgentChoice,
        NextMuxTab,
        NextPaletteRow,
        OpenFind,
        FindSelection,
        GoToMuxCall,
        OpenMuxPalette,
        OpenMuxSettings,
        OpenQuickSelect,
        OpenTeleportSheet,
        PastePaletteRow,
        PreviousAgentChoice,
        PreviousMuxTab,
        PreviousPaletteRow,
        QuitMux,
        ResetMuxText,
        SelectMuxTab1,
        SelectMuxTab2,
        SelectMuxTab3,
        SelectMuxTab4,
        SelectMuxTab5,
        SelectMuxTab6,
        SelectMuxTab7,
        SelectMuxTab8,
        SelectLastMuxTab,
        SelectNextAgentCompletion,
        SelectPreviousAgentCompletion,
        ShrinkMuxText,
        SplitMuxDown,
        SplitMuxRight,
        SplitMuxAuto,
        FocusMuxPaneLeft,
        FocusMuxPaneRight,
        FocusMuxPaneUp,
        FocusMuxPaneDown,
        NextMuxPane,
        PreviousMuxPane,
        ResizeMuxPaneLeft,
        ResizeMuxPaneRight,
        ResizeMuxPaneUp,
        ResizeMuxPaneDown,
        EqualizeMuxPanes,
        HideMux,
        HideOtherApps,
        ShowAllApps,
        MinimizeMuxWindow,
        ZoomMuxWindow,
        ToggleMuxFullScreen,
        ToggleAgentPane,
        ToggleMuxFleet,
        ZoomMuxPane
    ]
);

enum UserEvent {
    Attached(SessionAttachment),
    /// A change to the workspace. `output_continues` says each pane's
    /// output stream carries on unbroken past the snapshot.
    WorkspaceUpdated {
        attachment: SessionAttachment,
        output_continues: bool,
    },
    Sessions(Vec<SessionSummary>),
    Server(ServerEvent),
    Agents(Vec<AgentSessionSnapshot>),
    AgentStarted(AgentSessionSnapshot),
    Agent(AgentEvent),
    AgentFiles {
        pane_id: PaneId,
        cwd: PathBuf,
        files: agent_completion::AgentFileIndex,
    },
    BackendError(String),
    /// Something to say in the strip that went wrong.
    StripProblem(String),
    /// What the panes of a close are running, by name; empty when nothing
    /// but their shells.
    RunningChecked {
        target: CloseTarget,
        running: Vec<String>,
    },
    /// A pane's parser has taken in output, or failed to.
    PaneParsed {
        pane_id: PaneId,
        error: Option<String>,
    },
    /// Every agent in a terminal pane, as the daemon has them now.
    Fleet(Vec<mux_fleet::FleetAgent>),
    /// The last of what a pane of another session shows.
    FleetPaneText {
        pane_id: PaneId,
        text: String,
    },
    /// Discovered/probed host catalog update from the backend.
    HostCatalogUpdated(mux_hosts::HostCatalog),
    /// Active host/connection state changed (teleport, connect, RTT update).
    HostChanged(hosts::ActiveHostState),
    /// Active remote host dropped and is reconnecting with backoff.
    RemoteReconnecting {
        host_label: String,
        attempt: u32,
        reason: String,
    },
    /// Listening TCP ports reported by the active remote daemon.
    ListeningPorts(Vec<mux_protocol::ListeningPort>),
    /// Active local-to-remote port forwards owned by this window.
    ForwardedPorts(Vec<ports::ForwardedPort>),
    /// A port forward was opened (optionally with a rewritten URL to launch).
    PortForwardOpened {
        forward: ports::ForwardedPort,
        rewritten_url: Option<String>,
    },
    /// Dropped files finished staging on a remote native `muxd` host.
    StagedFilesReady {
        pane_id: PaneId,
        paths: Vec<PathBuf>,
        notice: String,
    },
    /// OSC 52 clipboard sync event from a pane.
    ClipboardSet {
        pane_id: PaneId,
        text: String,
    },
    /// Snapshot of coding agents from a background peer fleet watcher.
    RemoteFleet {
        host_id: String,
        origin: hosts::HostOrigin,
        agents: Vec<mux_fleet::FleetAgent>,
    },
    /// Incremental fleet event from a background peer fleet watcher.
    RemoteFleetEvent {
        host_id: String,
        origin: hosts::HostOrigin,
        event: mux_fleet::FleetEvent,
    },
    /// A peer fleet watcher disconnected.
    RemoteFleetDisconnected {
        host_id: String,
    },
    /// Quiet non-error status notice for the strip.
    StripNotice(String),
}

struct PaneReplica {
    engine: pane_parser::SharedEngine,
    /// The sequence the next output must carry: the engine's own, past
    /// whatever is still waiting for the parser.
    next_sequence: u64,
    /// Started the first time output is too much to parse in place.
    parser: Option<pane_parser::OutputParser>,
    frame: Rc<RenderFrame>,
    /// Which frame `frame` holds, unique across panes, so a pane's view can
    /// tell whether what it drew is still current.
    frame_serial: u64,
    render_cache: Rc<RefCell<TerminalRenderCache>>,
    title: TitleScanner,
    /// The program in front of the pane's shell, as the daemon last said.
    program: Option<String>,
    /// When that program started, as far as this window saw.
    program_since: Option<Instant>,
    /// Whether the pane is reading a password, which it does not show.
    secret_input: bool,
    /// When the pane is next drawn though no output arrives, for an
    /// animated image or a held screen given up on.
    redraw_at: Option<Instant>,
    /// The pointer the pane's program asked for, as of its last frame.
    mouse_shape: MouseShape,
    /// Whether a full-screen program has the pane on its alternate screen,
    /// as of the output last taken in.
    alternate_screen: bool,
    /// When output last arrived, and whether the history has had any since
    /// it was last compressed.
    output_at: Instant,
    compression_owed: bool,
}

fn next_frame_serial() -> u64 {
    static SERIAL: AtomicU64 = AtomicU64::new(0);
    SERIAL.fetch_add(1, Ordering::Relaxed)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PaneOutputUpdate {
    Applied,
    /// Handed to the pane's parser, which says when it has taken it in.
    Parsing,
    Duplicate,
    Gap {
        expected: u64,
        actual: u64,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum AgentTabActivity {
    Idle,
    Working,
    Attention,
}

impl PaneReplica {
    fn new(engine: GhosttyEngine, frame: RenderFrame) -> Self {
        let alternate_screen = engine.on_alternate_screen();
        Self {
            next_sequence: engine.next_output_sequence(),
            engine: Arc::new(parking_lot::Mutex::new(engine)),
            parser: None,
            frame: Rc::new(frame),
            frame_serial: next_frame_serial(),
            render_cache: Rc::new(RefCell::new(TerminalRenderCache::default())),
            title: TitleScanner::default(),
            program: None,
            program_since: None,
            secret_input: false,
            redraw_at: None,
            mouse_shape: MouseShape::default(),
            alternate_screen,
            output_at: Instant::now(),
            compression_owed: false,
        }
    }

    /// The program in front of the shell, when the pane's title doesn't
    /// already say what is running. Shells that don't set a title while a
    /// program runs, as macOS's zsh doesn't, would otherwise leave the pane
    /// named for its directory; a program that sets its own title, as an
    /// editor or Codex does, is left to say it.
    fn untitled_program(&self) -> Option<&str> {
        let program = self.program.as_deref()?;
        let named = self
            .title
            .title()
            .is_some_and(|title| chrome::title_says_what_runs(title, program));
        (!named).then_some(program)
    }

    /// What the pane's head says: its place, after the program running
    /// there if the title doesn't name it.
    fn head_title(&self) -> Option<String> {
        let place = self.title.title().map(chrome::terminal_place);
        match (self.untitled_program(), place) {
            (Some(program), Some(place)) => Some(format!("{program} · {place}")),
            (Some(program), None) => Some(program.to_owned()),
            // A shell that titles the pane with the command it runs, as
            // Mux's zsh does, still has the directory it ran it in.
            (None, Some(command)) if self.program.is_some() && !chrome::is_path(command) => {
                let ran_in = self
                    .title
                    .previous_title()
                    .map(chrome::terminal_place)
                    .filter(|place| chrome::is_path(place));
                Some(ran_in.map_or_else(
                    || command.to_owned(),
                    |place| format!("{command} · {place}"),
                ))
            }
            (None, place) => place.map(str::to_owned),
        }
    }

    /// Works on the pane's terminal, once the parser is between outputs.
    fn with_engine<R>(&self, work: impl FnOnce(&mut GhosttyEngine) -> R) -> R {
        work(&mut self.engine.lock())
    }

    /// Takes in the next output. A little, with nothing ahead of it, is
    /// parsed here and now; the rest goes to the pane's parser, started by
    /// `start_parser` the first time, so the window carries on meanwhile.
    fn apply_output(
        &mut self,
        sequence: u64,
        bytes: Vec<u8>,
        start_parser: impl FnOnce(&pane_parser::SharedEngine) -> Result<pane_parser::OutputParser>,
    ) -> Result<PaneOutputUpdate> {
        let expected = self.next_sequence;
        if sequence < expected {
            return Ok(PaneOutputUpdate::Duplicate);
        }
        if sequence > expected {
            return Ok(PaneOutputUpdate::Gap {
                expected,
                actual: sequence,
            });
        }
        self.title.scan(&bytes);
        self.output_at = Instant::now();
        self.compression_owed = true;
        if bytes.len() <= pane_parser::PARSE_IN_PLACE_BYTES
            && let Some(mut engine) = self.engine.try_lock()
            && engine.next_output_sequence() == sequence
        {
            engine.apply_output(sequence, &bytes)?;
            self.next_sequence += 1;
            return Ok(PaneOutputUpdate::Applied);
        }
        let parser = match self.parser.take() {
            Some(parser) => parser,
            None => start_parser(&self.engine)?,
        };
        parser.send(sequence, bytes);
        self.parser = Some(parser);
        self.next_sequence += 1;
        Ok(PaneOutputUpdate::Parsing)
    }

    /// The parser has said it took in output; it says so again next time.
    fn parser_heard(&self) {
        if let Some(parser) = &self.parser {
            parser.heard();
        }
    }

    fn publish_frame(&mut self) -> Result<()> {
        // A canvas keeps its frame alive through both prepaint and paint. If a
        // draw is still holding the old snapshot, `make_mut` clones before
        // updating; otherwise libghostty writes into the existing allocation.
        // Either way, a draw can never combine shaped text from one terminal
        // state with backgrounds or a cursor from another.
        let mut engine = self.engine.lock();
        self.frame_serial = next_frame_serial();
        engine.render_frame_into(Rc::make_mut(&mut self.frame))?;
        self.mouse_shape = engine.mouse_shape();
        Ok(())
    }
}

/// The Mac pointer nearest the one a program asked for by its CSS name.
fn pointer_for(shape: MouseShape) -> gpui::CursorStyle {
    use gpui::CursorStyle;
    match shape {
        MouseShape::Text => CursorStyle::IBeam,
        MouseShape::VerticalText => CursorStyle::IBeamCursorForVerticalLayout,
        MouseShape::Pointer => CursorStyle::PointingHand,
        MouseShape::Crosshair | MouseShape::Cell => CursorStyle::Crosshair,
        MouseShape::Grab | MouseShape::Move | MouseShape::AllScroll => CursorStyle::OpenHand,
        MouseShape::Grabbing => CursorStyle::ClosedHand,
        MouseShape::NotAllowed | MouseShape::NoDrop => CursorStyle::OperationNotAllowed,
        MouseShape::Alias => CursorStyle::DragLink,
        MouseShape::Copy => CursorStyle::DragCopy,
        MouseShape::ColResize => CursorStyle::ResizeColumn,
        MouseShape::RowResize => CursorStyle::ResizeRow,
        MouseShape::EwResize => CursorStyle::ResizeLeftRight,
        MouseShape::NsResize => CursorStyle::ResizeUpDown,
        MouseShape::WResize => CursorStyle::ResizeLeft,
        MouseShape::EResize => CursorStyle::ResizeRight,
        MouseShape::NResize => CursorStyle::ResizeUp,
        MouseShape::SResize => CursorStyle::ResizeDown,
        MouseShape::NwseResize | MouseShape::NwResize | MouseShape::SeResize => {
            CursorStyle::ResizeUpLeftDownRight
        }
        MouseShape::NeswResize | MouseShape::NeResize | MouseShape::SwResize => {
            CursorStyle::ResizeUpRightDownLeft
        }
        MouseShape::Default
        | MouseShape::ContextMenu
        | MouseShape::Help
        | MouseShape::Progress
        | MouseShape::Wait
        | MouseShape::ZoomIn
        | MouseShape::ZoomOut => CursorStyle::Arrow,
    }
}

/// How much history the window keeps for each pane: as much as the user's
/// Ghostty does. The daemon keeps less, so a pane restored from it starts
/// with the daemon's share and grows from there while the window has it.
fn pane_history_bytes() -> usize {
    static LIMIT: OnceLock<usize> = OnceLock::new();
    *LIMIT.get_or_init(mux_terminal_ghostty::user_history_limit)
}

/// How much of an unfocused split shows through.
const UNFOCUSED_SPLIT_OPACITY: f32 = 0.7;

fn restore_pane_replica(
    pane: &PaneAttachment,
    ghostty_theme: &GhosttyTheme,
) -> Result<PaneReplica> {
    pane.terminal
        .validate_sequence_contract()
        .with_context(|| format!("invalid terminal attachment for pane {}", pane.pane_id))?;
    let mut engine = if let Some(checkpoint) = pane.terminal.checkpoint.as_ref() {
        GhosttyEngine::restore(checkpoint)
            .with_context(|| format!("restore terminal pane {}", pane.pane_id))?
    } else {
        GhosttyEngine::new(TerminalSize::default())
            .with_context(|| format!("initialize VT replay terminal pane {}", pane.pane_id))?
    };
    engine
        .set_history_limit(pane_history_bytes())
        .with_context(|| format!("set the history of terminal pane {}", pane.pane_id))?;
    // The daemon remembers the title; the sequence that set it may predate
    // the checkpoint, so the replay alone cannot be trusted to carry it.
    let mut title = TitleScanner::seeded(pane.title.clone());
    let mut frame = engine.render_frame()?;
    if frame.background == Rgb::default() && !ghostty_theme.is_empty() {
        engine.apply_theme(ghostty_theme)?;
        engine.render_frame_into(&mut frame)?;
    }
    for chunk in &pane.terminal.replay {
        engine.apply_output(chunk.sequence, &chunk.bytes)?;
        title.scan(&chunk.bytes);
    }
    // The daemon has seen every command end, those before the checkpoint
    // too, and the replay's among them.
    title.seed_command_endings(pane.command_endings.clone());
    // A bell in the replayed history rang long ago, what it copied has
    // likely been copied over since, and its progress is long out of date.
    let _ = engine.take_program_status();
    let _ = title.take_attention();
    let _ = title.take_copied();
    let _ = title.take_progress();
    let restored_next_sequence = engine.next_output_sequence();
    if restored_next_sequence != pane.terminal.next_sequence {
        return Err(anyhow!(
            "inconsistent terminal attachment for pane {}: restored cursor {}, advertised cursor {}",
            pane.pane_id,
            restored_next_sequence,
            pane.terminal.next_sequence
        ));
    }
    if !pane.terminal.replay.is_empty() {
        engine.render_frame_into(&mut frame)?;
    }
    let mut replica = PaneReplica::new(engine, frame);
    replica.title = title;
    replica.program.clone_from(&pane.program);
    Ok(replica)
}

fn restore_pane_replicas(
    attachments: &[PaneAttachment],
    ghostty_theme: &GhosttyTheme,
) -> Result<HashMap<PaneId, PaneReplica>> {
    attachments
        .iter()
        .map(|pane| Ok((pane.pane_id, restore_pane_replica(pane, ghostty_theme)?)))
        .collect()
}

/// A parser for the pane's output that tells the window when to draw it.
fn start_pane_parser(
    pane_id: PaneId,
    engine: &pane_parser::SharedEngine,
    events: async_channel::Sender<UserEvent>,
) -> Result<pane_parser::OutputParser> {
    pane_parser::OutputParser::spawn(
        format!("mux-pane-parse-{pane_id}"),
        Arc::clone(engine),
        Box::new(move |error| {
            let _ = events.send_blocking(UserEvent::PaneParsed { pane_id, error });
        }),
    )
    .context("start a pane's output parser")
}

/// Keep the window's copy of each pane where it can be trusted, restoring
/// the rest from the snapshot. A copy as new as the snapshot is kept; so is
/// one behind it when `output_continues`, since the output it lacks is still
/// on its way. Keeping a copy keeps its history, which can reach back further
/// than the daemon's, along with its selection and where it is scrolled to.
fn reconcile_pane_replicas(
    mut existing: HashMap<PaneId, PaneReplica>,
    attachments: &[PaneAttachment],
    ghostty_theme: &GhosttyTheme,
    output_continues: bool,
) -> Result<HashMap<PaneId, PaneReplica>> {
    let mut reconciled = HashMap::with_capacity(attachments.len());
    for pane in attachments {
        let replica = match existing.remove(&pane.pane_id) {
            Some(replica)
                if replica.next_sequence == pane.terminal.next_sequence
                    || (output_continues
                        && replica.next_sequence < pane.terminal.next_sequence) =>
            {
                let mut replica = replica;
                replica.program.clone_from(&pane.program);
                replica
            }
            Some(_) | None => restore_pane_replica(pane, ghostty_theme)?,
        };
        reconciled.insert(pane.pane_id, replica);
    }
    Ok(reconciled)
}

#[derive(Default)]
struct PaneScrollState {
    fractional_rows: f32,
}

#[derive(Clone, Copy)]
struct TerminalPointerCapture {
    pane_id: PaneId,
    rect: layout::Rect,
}

impl PaneScrollState {
    fn accumulate(&mut self, delta_rows: f32, reset_fraction: bool) -> i64 {
        if reset_fraction
            || (self.fractional_rows != 0.0 && self.fractional_rows.signum() != delta_rows.signum())
        {
            self.fractional_rows = 0.0;
        }
        let accumulated = self.fractional_rows + delta_rows;
        let whole_rows = accumulated.trunc() as i64;
        self.fractional_rows = accumulated - whole_rows as f32;
        whole_rows
    }
}

#[derive(Clone, Copy)]
struct SelectionPointer {
    point: Option<TerminalPoint>,
    clamped_point: TerminalPoint,
    position: TerminalSurfacePosition,
    geometry: TerminalSelectionGeometry,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum AgentContextMode {
    None,
    Tab,
}

/// What became of a line that started with a slash.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SlashOutcome {
    /// Not one of mux's commands: it goes to the agent as typed.
    NotMine,
    /// Carried out: the composer empties.
    Done,
    /// The composer keeps what it now holds: a command to fix, or one
    /// waiting for its value.
    Keep,
}

/// A tab being renamed where its name is shown, in the chip itself.
struct TabRename {
    tab_id: TabId,
    input: Entity<InputState>,
    /// What the chip said before. Entering it unchanged leaves the tab as it
    /// was, so a tab that follows its shell keeps following it.
    shown: String,
    /// The tab's place, which stands for "no name" when the field is cleared.
    number: usize,
    _subscription: gpui::Subscription,
}

/// A line said in the strip where the mode's keys usually are: an error in
/// peach, anything else muted. It goes by itself after a few seconds.
struct StripMessage {
    text: String,
    problem: bool,
    serial: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum MotionPreference {
    Full,
    Reduced,
}

// Each flag is a fact of its own: a clock that runs, a readout that shows.
#[allow(clippy::struct_excessive_bools)]
struct MuxApp {
    focus_handle: FocusHandle,
    /// Where each pane's prompts are, as of the frame it last drew.
    prompt_rows: scrollback::PromptRows,
    /// What a dead key or an input method has composed so far.
    ime_marked: Option<String>,
    /// When the cursor's blink last started over, and since when a timer
    /// has kept it blinking.
    blink_since: Instant,
    blink_timer: Option<Instant>,
    /// Since when the clock in long-running programs' heads has ticked.
    run_clock: Option<Instant>,
    backend: BackendHandle,
    /// Where the window's events arrive, for the panes' parsers to say they
    /// have taken in output.
    events: async_channel::Sender<UserEvent>,
    state_dir: Option<PathBuf>,
    /// Counts the window's moves, so only the last of a run is kept.
    window_frame_serial: u64,
    settings: AppSettings,
    profiles: Vec<AgentProfile>,
    session: Option<Session>,
    panes: HashMap<PaneId, PaneReplica>,
    pane_scrolls: HashMap<PaneId, PaneScrollState>,
    sent_sizes: HashMap<PaneId, TerminalSize>,
    sessions: Vec<SessionSummary>,
    agents: Vec<AgentSessionSnapshot>,
    /// A missing entry selects the first session for that tab. `None` as the
    /// stored value deliberately selects the new-session composer.
    selected_agents: HashMap<TabId, Option<AgentSessionId>>,
    agent_input: Entity<TextareaState>,
    agent_input_tab: Option<TabId>,
    agent_drafts: HashMap<TabId, String>,
    agent_completion: Rc<AgentCompletionProvider>,
    agent_completion_menu: Option<AgentCompletionMenu>,
    _agent_input_subscription: gpui::Subscription,
    pending_agent_prompt: Option<AgentPrompt>,
    agent_panes: HashMap<TabId, PaneId>,
    agent_scrolls: HashMap<TabId, ScrollHandle>,
    agent_follow_tail: HashSet<TabId>,
    agent_scroll_needs_settle: HashSet<TabId>,
    agent_help_tabs: HashSet<TabId>,
    expanded_agent_items: HashSet<String>,
    agent_context: AgentContextMode,
    /// A slow breath for live agent marks. It only steps while a visible
    /// agent is starting, working or waiting, so an idle pane costs nothing.
    agent_pulse: u8,
    agent_pulse_running: bool,
    /// When the timer that compresses quiet panes' history started, while
    /// it runs.
    history_compression_since: Option<Instant>,
    /// Images of panes gone or out of sight, for the window to let go of
    /// when it next draws.
    retired_images: Vec<Arc<gpui::RenderImage>>,
    /// Whether each profile's launcher was found on this machine.
    agent_availability: HashMap<String, bool>,
    /// The launcher's chosen agent while no agent runs in the tab.
    launcher_choice: Option<String>,
    /// The launcher choice whose install command was just copied.
    launcher_copied: Option<String>,
    /// The composer's answer to the last slash command, until a keystroke.
    agent_note: Option<agent_view::ComposerNote>,
    /// The option a pending permission card highlights, by request.
    permission_choice: Option<(String, usize)>,
    agent_placeholder: String,
    /// Sessions that finished a turn while nobody was looking at them. Their
    /// tab's dot turns sage until the session is on screen again.
    agent_unseen: HashSet<AgentSessionId>,
    /// The coding agents in terminal panes, in every session, as the daemon
    /// last said, and the view of them while it is open.
    fleet: Vec<mux_fleet::FleetAgent>,
    /// Coding agents observed on other online Tailnet hosts (and Local when
    /// this window is teleported to a remote host), keyed by host id.
    peer_fleets: HashMap<String, (hosts::HostOrigin, Vec<mux_fleet::FleetAgent>)>,
    /// Currently attached host (Local, Remote native `muxd`, or SSH compat).
    active_host: hosts::ActiveHostState,
    /// Discovered and probed Tailnet / SSH / saved host catalog.
    host_catalog: mux_hosts::HostCatalog,
    /// TCP ports currently listening on the active remote host.
    listening_ports: Vec<mux_protocol::ListeningPort>,
    /// Active local-to-remote TCP port forwards owned by this window.
    forwarded_ports: Vec<ports::ForwardedPort>,
    /// Working directory indexed for the active agent pane's `@` completion.
    agent_file_cwd: Option<PathBuf>,
    fleet_view: Option<fleet::FleetView>,
    /// Finished agents the daemon has been told were looked at, until it
    /// says so itself.
    fleet_seen_sent: HashSet<PaneId>,
    /// Whether Mux's hooks are in each agent it has them for, as last read.
    fleet_hooks: Vec<(mux_fleet::AgentKind, mux_fleet::install::HookStatus)>,
    /// The agents found on this machine, once looked for.
    fleet_launchers: Option<Vec<mux_fleet::AgentKind>>,
    fleet_clock_running: bool,
    /// An agent's pane to go to once its session is attached.
    fleet_goto: Option<PaneId>,
    /// An agent whose command is typed once its new tab has come.
    fleet_start: Option<fleet::FleetStart>,
    /// The metrics the wall's tiles draw their panes with, by face and size.
    fleet_tile_metrics: HashMap<(String, u32), GridMetrics>,
    /// GUI-local tab colours. New tabs take the next ink by position and keep
    /// it, so closing a tab never repaints its neighbours.
    tab_rename: Option<TabRename>,
    pane_rename: Option<pane_names::PaneRename>,
    /// The chips scroll sideways when there are more than fit. They keep the
    /// active tab in view until scrolled by hand, and take it up again when
    /// the tab, or the mode (which widens chips with jump numbers), changes.
    tab_strip_scroll: ScrollHandle,
    tab_strip_active: Cell<Option<(TabId, InputMode)>>,
    tab_strip_follow: Cell<bool>,
    strip_message: Option<StripMessage>,
    strip_serial: u64,
    /// The pane on screen whose bell just rang, flashing its edge, and
    /// which ring it was.
    bell_flash: Option<(PaneId, u64)>,
    bell_serial: u64,
    pane_menu: Option<pane_menu::PaneMenu>,
    /// A close that found something running, and when: closing the same
    /// thing again soon after goes ahead.
    close_armed: Option<(CloseTarget, Instant)>,
    /// A program's clipboard read waiting on a ⌘V: the pane, the clipboard
    /// it named, and the strip message that asks.
    clipboard_read_asked: Option<(PaneId, String, u64)>,
    /// A link to another app waiting on a second ⌘-click, and the strip
    /// message that asks for it.
    app_link_asked: Option<(String, u64)>,
    /// The focused pane's size shows in its head while sizes are changing
    /// (and in resize mode), then gets out of the way.
    size_readout: bool,
    size_readout_pending: bool,
    size_readout_serial: u64,
    /// Tabs whose panes all take what is typed into any one of them.
    synced_tabs: HashSet<TabId>,
    session_sheet: Option<session_sheet::SessionSheet>,
    settings_sheet: Option<settings_sheet::SettingsSheet>,
    palette: Option<palette::Palette>,
    find: Option<find::PaneFind>,
    seam_drag: Option<seams::SeamDrag>,
    thumb_drag: Option<scrollback::ThumbDrag>,
    seam_pointer: Option<seams::SeamPointer>,
    seam_settle: Option<seams::SeamSettle>,
    layout_motion: motion::LayoutMotion,
    /// The grain the slabs sit on, which its own view lays and draws; that
    /// view; and the grain it laid last.
    ground: ground::SharedGround,
    ground_view: Entity<ground::GroundView>,
    grain: Option<Rc<ground::Grain>>,
    /// Each shown pane's terminal view, kept while what it draws is unchanged.
    terminal_views: HashMap<PaneId, Entity<gpui_terminal::TerminalView>>,
    /// Each pane's recent output, to tell a pane at work from one echoing
    /// what is typed, and the pane a key last went to, and when.
    pane_activity: HashMap<PaneId, ground::Activity>,
    last_key: Cell<Option<(PaneId, Instant)>>,
    quick_select: Option<quick_select::QuickSelect>,
    chosen_target: Option<quick_select::ChosenTarget>,
    /// The tab that was active before the one on screen.
    previous_tab: Option<TabId>,
    /// Panes whose program has exited, and how. The daemon keeps them until
    /// they are closed.
    pane_exits: HashMap<PaneId, ProcessExit>,
    pane_restart: Option<pane_exit::PaneRestart>,
    /// Panes out of sight that rang or sent a notification, until seen.
    pane_calls: HashMap<PaneId, mux_terminal::Attention>,
    /// The panes whose call is only news, a program that finished cleanly,
    /// which calls in its tab's ink rather than peach.
    news_calls: HashSet<PaneId>,
    /// The panes that have called, the latest last.
    call_order: Vec<PaneId>,
    /// The prompt row gone to last, washed for a moment.
    prompt_flash: Option<prompt_flash::PromptFlash>,
    keyed_selection: select_keys::KeyedSelection,
    /// How far along each pane's program last said it was, and when.
    pane_progress: HashMap<PaneId, (mux_terminal::Progress, Instant)>,
    /// When stale progress reports will next be looked for, if they will.
    progress_sweep: Option<Instant>,
    /// Long programs that have finished since the calls were last gathered,
    /// with what to say about each and whether they ended cleanly.
    finished_commands: Vec<(PaneId, String, bool)>,
    /// The link under the pointer while ⌘ is held, and where the pointer is.
    link_hover: Option<(PaneId, links::Link)>,
    link_pointer: Option<(PaneId, layout::Rect, gpui::Point<gpui::Pixels>)>,
    selected_pane: Option<PaneId>,
    pending_focused_pane: Option<PaneId>,
    selection_drag: Option<TerminalPointerCapture>,
    /// A selection drag held past its pane's edge, scrolling it.
    selection_edge: Option<select_scroll::SelectionEdge>,
    /// Since when the held pane has been scrolling under a selection.
    selection_scrolling: Option<Instant>,
    /// What was typed into a field before it had the keys, by the field.
    early_typed: Option<(gpui::EntityId, String)>,
    /// An Option-click that will move the cursor if it comes up in place.
    cursor_click: Option<cursor_click::CursorClick>,
    /// The title last given to the window.
    window_title: String,
    mouse_reporting: Option<TerminalPointerCapture>,
    terminal_key_presses: HashMap<String, PaneId>,
    terminal_resync_pending: Option<SessionId>,
    selection_clock_origin: Instant,
    keymap: Keymap,
    mode: InputMode,
    motion: MotionPreference,
    metrics: GridMetrics,
    /// The size Ghostty's config asks for, which actual size goes back to.
    configured_font_size: f32,
    terminal_font: String,
    ghostty_theme: GhosttyTheme,
    clipboard: Option<arboard::Clipboard>,
}

struct MuxLayerHost {
    view: Entity<MuxApp>,
    ground: Entity<ground::GroundView>,
}

fn create_agent_input(
    window: &mut Window,
    cx: &mut Context<MuxApp>,
) -> (Entity<TextareaState>, gpui::Subscription) {
    let input = cx.new(|cx| {
        TextareaState::new(window, cx)
            .auto_grow(1, 6)
            .submit_on_enter(true)
            .placeholder("message an agent")
    });
    let subscription = cx.subscribe_in(
        &input,
        window,
        |this, _, event: &InputEvent, window, cx| match event {
            InputEvent::Change => {
                this.agent_note = None;
                if let Some(tab_id) = this.agent_input_tab {
                    let value = this.agent_input.read(cx).value().to_string();
                    this.agent_drafts.insert(tab_id, value);
                }
                this.refresh_agent_completion_menu(cx);
            }
            InputEvent::PressEnter {
                secondary: false,
                shift: false,
            } if this.agent_completion_menu.is_none() => {
                this.submit_agent_prompt(window, cx);
            }
            InputEvent::PressEnter { .. } | InputEvent::Focus | InputEvent::Blur => {}
        },
    );
    (input, subscription)
}

impl MuxApp {
    #[allow(clippy::too_many_lines)]
    fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        state_dir: Option<PathBuf>,
        initial_host: Option<String>,
        settings: AppSettings,
        settings_error: Option<String>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window, cx);
        let (terminal_font, metrics) = Self::resolve_terminal_font(cx);
        let reduce_motion = reduce_motion_requested();
        info!(reduce_motion, "resolved interface motion preference");
        let motion = if reduce_motion {
            MotionPreference::Reduced
        } else {
            MotionPreference::Full
        };
        let agent_completion = Rc::new(AgentCompletionProvider::default());
        let (agent_input, agent_input_subscription) = create_agent_input(window, cx);
        let (events, receiver) = async_channel::unbounded();
        let backend = backend::spawn(events.clone(), state_dir.clone(), initial_host);
        backend.send(CommandMessage::ListAgents);
        info!("GPUI workspace view initialized");
        Self::spawn_backend_event_loop(receiver, window, cx);
        // This view is kept from frame to frame until told otherwise, and
        // what it shows depends on whether the window is in front.
        cx.observe_window_activation(window, |_, _, cx| cx.notify())
            .detach();
        Self::keep_window_frame(window, cx);
        let ground = ground::SharedGround::default();
        let ground_view = cx.new(|cx| ground::GroundView::new(Rc::clone(&ground), window, cx));

        let profiles = merge_agent_profiles(&settings);
        Self::check_agent_availability(&profiles, window, cx);
        let mut app = Self {
            focus_handle,
            prompt_rows: RefCell::default(),
            ime_marked: None,
            blink_since: Instant::now(),
            blink_timer: None,
            run_clock: None,
            backend,
            events,
            state_dir,
            window_frame_serial: 0,
            settings,
            profiles,
            session: None,
            panes: HashMap::new(),
            pane_scrolls: HashMap::new(),
            sent_sizes: HashMap::new(),
            sessions: Vec::new(),
            agents: Vec::new(),
            selected_agents: HashMap::new(),
            agent_input,
            agent_input_tab: None,
            agent_drafts: HashMap::new(),
            agent_completion,
            agent_completion_menu: None,
            _agent_input_subscription: agent_input_subscription,
            pending_agent_prompt: None,
            agent_panes: HashMap::new(),
            agent_scrolls: HashMap::new(),
            agent_follow_tail: HashSet::new(),
            agent_scroll_needs_settle: HashSet::new(),
            agent_help_tabs: HashSet::new(),
            expanded_agent_items: HashSet::new(),
            agent_context: AgentContextMode::Tab,
            agent_pulse: 0,
            agent_pulse_running: false,
            history_compression_since: None,
            retired_images: Vec::new(),
            agent_availability: HashMap::new(),
            launcher_choice: None,
            launcher_copied: None,
            agent_note: None,
            permission_choice: None,
            agent_placeholder: String::new(),
            agent_unseen: HashSet::new(),
            fleet: Vec::new(),
            peer_fleets: HashMap::new(),
            active_host: hosts::ActiveHostState::local(None),
            host_catalog: mux_hosts::HostCatalog::default(),
            listening_ports: Vec::new(),
            forwarded_ports: Vec::new(),
            agent_file_cwd: None,
            fleet_view: None,
            fleet_seen_sent: HashSet::new(),
            fleet_hooks: Vec::new(),
            fleet_launchers: None,
            fleet_clock_running: false,
            fleet_goto: None,
            fleet_start: None,
            fleet_tile_metrics: HashMap::new(),
            tab_rename: None,
            pane_rename: None,
            tab_strip_scroll: ScrollHandle::new(),
            tab_strip_active: Cell::new(None),
            tab_strip_follow: Cell::new(true),
            strip_message: None,
            strip_serial: 0,
            bell_flash: None,
            bell_serial: 0,
            close_armed: None,
            clipboard_read_asked: None,
            app_link_asked: None,
            pane_menu: None,
            size_readout: false,
            size_readout_pending: false,
            size_readout_serial: 0,
            synced_tabs: HashSet::new(),
            session_sheet: None,
            settings_sheet: None,
            palette: None,
            find: None,
            seam_drag: None,
            thumb_drag: None,
            seam_pointer: None,
            seam_settle: None,
            layout_motion: motion::LayoutMotion::default(),
            ground,
            ground_view,
            grain: None,
            terminal_views: HashMap::new(),
            pane_activity: HashMap::new(),
            last_key: Cell::new(None),
            quick_select: None,
            chosen_target: None,
            previous_tab: None,
            pane_exits: HashMap::new(),
            pane_restart: None,
            pane_calls: HashMap::new(),
            news_calls: HashSet::new(),
            call_order: Vec::new(),
            prompt_flash: None,
            keyed_selection: None,
            pane_progress: HashMap::new(),
            progress_sweep: None,
            finished_commands: Vec::new(),
            link_hover: None,
            link_pointer: None,
            selected_pane: None,
            pending_focused_pane: None,
            selection_drag: None,
            selection_edge: None,
            selection_scrolling: None,
            early_typed: None,
            cursor_click: None,
            window_title: String::new(),
            mouse_reporting: None,
            terminal_key_presses: HashMap::new(),
            terminal_resync_pending: None,
            selection_clock_origin: Instant::now(),
            keymap: Keymap::zellij_default(),
            mode: InputMode::Normal,
            motion,
            metrics,
            configured_font_size: metrics.font_size,
            terminal_font,
            ghostty_theme: GhosttyTheme::load_user().unwrap_or_default(),
            clipboard: arboard::Clipboard::new().ok(),
        };
        if let Some(message) = settings_error {
            app.say_in_strip(message, true, cx);
        }
        app
    }

    /// The user's Ghostty font if this machine has it, else the embedded one,
    /// and the grid it measures out to.
    fn resolve_terminal_font(cx: &mut Context<Self>) -> (String, GridMetrics) {
        let font_config = GhosttyFont::load_user().unwrap_or_default();
        let font_size = font_config
            .size
            .unwrap_or(14.0)
            .clamp(MIN_FONT_SIZE, MAX_FONT_SIZE);
        let requested_font = font_config.family.as_deref().unwrap_or_default().trim();
        let available_fonts = cx.text_system().all_font_names();
        let terminal_font = available_fonts
            .iter()
            .find(|family| family.eq_ignore_ascii_case(requested_font))
            .cloned()
            .unwrap_or_else(|| EMBEDDED_TERMINAL_FONT.to_owned());
        info!(
            requested = requested_font,
            resolved = terminal_font,
            font_size,
            "resolved GPUI terminal font"
        );
        let metrics = GridMetrics::from_font(&terminal_font, font_size, cx.text_system());
        info!(
            cell_width = metrics.cell_width,
            cell_height = metrics.cell_height,
            "measured terminal grid"
        );
        (terminal_font, metrics)
    }

    /// Set the terminal text's size for every pane in the window, within
    /// the range Ghostty's config is held to. The panes take their new grids
    /// at the next frame, and the strip says the size.
    fn set_font_size(&mut self, size: f32, cx: &mut Context<Self>) {
        let size = size.clamp(MIN_FONT_SIZE, MAX_FONT_SIZE);
        if (size - self.metrics.font_size).abs() < f32::EPSILON {
            let edge = if size >= MAX_FONT_SIZE {
                "text is as large as it goes"
            } else if size <= MIN_FONT_SIZE {
                "text is as small as it goes"
            } else {
                return;
            };
            self.say_in_strip(edge, false, cx);
            return;
        }
        self.metrics = GridMetrics::from_font(&self.terminal_font, size, cx.text_system());
        let said = if (size - self.configured_font_size).abs() < f32::EPSILON {
            format!("text back to {}", font_size_words(size))
        } else {
            format!("text {}", font_size_words(size))
        };
        self.say_in_strip(said, false, cx);
        cx.notify();
    }

    fn step_font_size(&mut self, steps: f32, cx: &mut Context<Self>) {
        let size = (self.metrics.font_size + steps).round();
        self.set_font_size(size, cx);
    }

    /// Look for each agent's launcher off the UI thread: finding it can mean
    /// asking a login shell for its PATH.
    fn check_agent_availability(
        profiles: &[AgentProfile],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let specs = profiles
            .iter()
            .map(|profile| (profile.id.clone(), profile.spec.clone()))
            .collect::<Vec<_>>();
        cx.spawn_in(window, async move |entity, cx| {
            let found = cx
                .background_executor()
                .spawn(async move {
                    specs
                        .into_iter()
                        .map(|(id, spec)| (id, spec.command_available()))
                        .collect::<Vec<_>>()
                })
                .await;
            let _ = entity.update(cx, |this, cx| {
                this.agent_availability.extend(found);
                cx.notify();
            });
        })
        .detach();
    }

    /// Keep the slow pulse ticking while anything shows it: a live agent
    /// pane, or a tab chip whose agent is at work behind the scenes. It stops
    /// by itself once nothing is working, so an idle window never redraws.
    /// Keep the timers going that draw what moves on its own: an agent's
    /// pulse and a blinking cursor.
    fn ensure_animations(&mut self, cx: &mut Context<Self>) {
        self.ensure_agent_pulse(cx);
        self.ensure_cursor_blink(cx);
        self.ensure_run_clock(cx);
        self.ensure_selection_scroll(cx);
        self.ensure_history_compression(cx);
        self.ensure_fleet_clock(cx);
    }

    fn ensure_agent_pulse(&mut self, cx: &mut Context<Self>) {
        if self.agent_pulse_running || !self.agent_pulse_wanted() {
            return;
        }
        self.agent_pulse_running = true;
        cx.spawn(async move |entity, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(AGENT_PULSE_MS))
                    .await;
                let live = entity
                    .update(cx, |this, cx| {
                        if this.agent_pulse_wanted() {
                            this.agent_pulse = this.agent_pulse.wrapping_add(1);
                            cx.notify();
                            true
                        } else {
                            this.agent_pulse_running = false;
                            false
                        }
                    })
                    .unwrap_or(false);
                if !live {
                    break;
                }
            }
        })
        .detach();
    }

    /// A turn that ends off screen leaves its tab a quiet sign of it.
    fn note_agent_turn_end(&mut self, event: &AgentEvent) {
        if !matches!(
            event,
            AgentEvent::Completed { .. } | AgentEvent::Failed { .. }
        ) {
            return;
        }
        let session_id = event.session_id();
        let on_screen = self.active_agent_pane().is_some()
            && self
                .active_agent()
                .is_some_and(|agent| agent.id == session_id);
        if !on_screen {
            self.agent_unseen.insert(session_id);
        }
    }

    fn agent_pulse_wanted(&self) -> bool {
        self.agent_pane_is_live()
            || self.fleet_pulse_wanted()
            || (self.motion == MotionPreference::Full
                && (self.agents.iter().any(|agent| {
                    matches!(
                        agent.status,
                        AgentSessionStatus::Starting
                            | AgentSessionStatus::Authenticating
                            | AgentSessionStatus::Working
                    )
                })))
    }

    /// The pulse as an opacity, or a steady 1 when motion is reduced.
    fn agent_pulse_level(&self) -> f32 {
        if self.motion == MotionPreference::Reduced {
            1.0
        } else {
            agent_view::pulse_level(self.agent_pulse)
        }
    }

    fn agent_pane_is_live(&self) -> bool {
        self.active_agent_pane().is_some()
            && self.active_agent().is_some_and(|agent| {
                matches!(
                    agent.status,
                    AgentSessionStatus::Starting
                        | AgentSessionStatus::Authenticating
                        | AgentSessionStatus::Working
                        | AgentSessionStatus::WaitingForPermission
                )
            })
    }

    fn spawn_backend_event_loop(
        receiver: async_channel::Receiver<UserEvent>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.spawn_in(window, async move |entity, cx| {
            while let Ok(first_event) = receiver.recv().await {
                let first_label = first_event.label();
                let mut batch = Vec::with_capacity(INITIAL_USER_EVENT_BATCH_CAPACITY);
                let mut output = first_event.output_len();
                batch.push(first_event);
                while batch.len() < MAX_USER_EVENT_BATCH && output < MAX_USER_EVENT_BATCH_OUTPUT {
                    let Ok(event) = receiver.try_recv() else {
                        break;
                    };
                    output += event.output_len();
                    batch.push(event);
                }
                debug!(
                    event_count = batch.len(),
                    first_event = first_label,
                    "GPUI received backend event batch"
                );
                let _ = cx.update(|window, app| {
                    let _ = entity.update(app, |this, cx| {
                        if this.apply_user_events(batch, window, cx) {
                            cx.notify();
                        }
                    });
                });
                // While more is already waiting, the next receive would carry
                // straight on without the window ever handling a key or
                // drawing; step aside once so both can go first.
                if !receiver.is_empty() {
                    yield_now().await;
                }
            }
        })
        .detach();
    }

    fn apply_user_events(
        &mut self,
        events: Vec<UserEvent>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let mut dirty_panes = HashSet::new();
        let mut needs_render = false;
        for event in events {
            match event {
                UserEvent::Server(ServerEvent::PaneOutput {
                    session_id,
                    pane_id,
                    sequence,
                    bytes,
                }) => {
                    let visible = self.terminal_pane_is_visible(pane_id);
                    let events = self.events.clone();
                    let result = self.panes.get_mut(&pane_id).map_or(
                        Ok(PaneOutputUpdate::Duplicate),
                        |pane| {
                            pane.apply_output(sequence, bytes, |engine| {
                                start_pane_parser(pane_id, engine, events)
                            })
                        },
                    );
                    if matches!(
                        result,
                        Ok(PaneOutputUpdate::Applied | PaneOutputUpdate::Parsing)
                    ) {
                        self.note_pane_output(pane_id);
                    }
                    match result {
                        Ok(PaneOutputUpdate::Applied) if visible => {
                            dirty_panes.insert(pane_id);
                            needs_render = true;
                        }
                        Ok(
                            PaneOutputUpdate::Applied
                            | PaneOutputUpdate::Parsing
                            | PaneOutputUpdate::Duplicate,
                        ) => {}
                        Ok(PaneOutputUpdate::Gap { expected, actual }) => {
                            if self.terminal_resync_pending != Some(session_id) {
                                warn!(
                                    %session_id,
                                    %pane_id,
                                    expected,
                                    actual,
                                    "GUI terminal replica fell behind; requesting a fresh attachment"
                                );
                                self.terminal_resync_pending = Some(session_id);
                                self.backend.send(CommandMessage::AttachSession(session_id));
                            }
                        }
                        Err(error) => self.report_ui_error(&error, cx),
                    }
                }
                UserEvent::PaneParsed { pane_id, error } => {
                    if let Some(pane) = self.panes.get(&pane_id) {
                        pane.parser_heard();
                    }
                    if let Some(error) = error {
                        self.report_ui_error(&anyhow!(error), cx);
                    }
                    if self.terminal_pane_is_visible(pane_id) {
                        dirty_panes.insert(pane_id);
                        needs_render = true;
                    }
                }
                event @ (UserEvent::Attached(_) | UserEvent::WorkspaceUpdated { .. }) => {
                    self.publish_terminal_frames(&mut dirty_panes, cx);
                    self.apply_user_event(event, window, cx);
                    needs_render = true;
                }
                event => {
                    self.apply_user_event(event, window, cx);
                    needs_render = true;
                }
            }
        }
        self.publish_terminal_frames(&mut dirty_panes, cx);
        self.refresh_link_hover(cx);
        self.collect_pane_copies(cx);
        self.collect_program_statuses();
        let progressed = self.collect_pane_progress(cx);
        self.collect_pane_calls(window, cx) || progressed || needs_render
    }

    fn publish_terminal_frames(
        &mut self,
        dirty_panes: &mut HashSet<PaneId>,
        cx: &mut Context<Self>,
    ) {
        for pane_id in dirty_panes.drain() {
            if let Some(pane) = self.panes.get_mut(&pane_id) {
                if let Err(error) = pane.publish_frame() {
                    self.report_ui_error(&error, cx);
                    continue;
                }
                if let Some(wait) = pane.frame.redraw_in {
                    self.redraw_pane_after(pane_id, wait, cx);
                }
            }
        }
    }

    /// Draw a pane again after `wait`, though no output arrives by then: an
    /// animated image's next frame, or a program that held the screen too
    /// long. An earlier redraw already due covers a later one.
    fn redraw_pane_after(&mut self, pane_id: PaneId, wait: Duration, cx: &mut Context<Self>) {
        let Some(pane) = self.panes.get_mut(&pane_id) else {
            return;
        };
        let due = Instant::now() + wait;
        if pane.redraw_at.is_some_and(|at| at <= due) {
            return;
        }
        pane.redraw_at = Some(due);
        cx.spawn(async move |entity, cx| {
            cx.background_executor().timer(wait).await;
            let _ = entity.update(cx, |this, cx| {
                let Some(pane) = this.panes.get_mut(&pane_id) else {
                    return;
                };
                if pane.redraw_at != Some(due) {
                    return;
                }
                pane.redraw_at = None;
                if this.terminal_pane_is_visible(pane_id) {
                    this.publish_terminal_frames(&mut HashSet::from([pane_id]), cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn report_ui_error(&mut self, error: &anyhow::Error, cx: &mut Context<Self>) {
        error!(%error, "Mux UI update failed");
        self.say_in_strip(strip_wording(&error.to_string()), true, cx);
    }

    /// Say something in the strip, where the mode's keys usually are, for
    /// long enough to read it. Clicking it, or the next thing said, clears it.
    fn say_in_strip(&mut self, text: impl Into<String>, problem: bool, cx: &mut Context<Self>) {
        let text = text.into();
        // Long enough to read: problems linger, confirmations don't.
        let length = text.chars().count() as u64;
        let millis = if problem {
            4_000 + (length * 50).min(8_000)
        } else {
            2_000 + (length * 30).min(3_000)
        };
        self.strip_serial += 1;
        let serial = self.strip_serial;
        self.strip_message = Some(StripMessage {
            text,
            problem,
            serial,
        });
        cx.spawn(async move |entity, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(millis))
                .await;
            let _ = entity.update(cx, |this, cx| {
                if this
                    .strip_message
                    .as_ref()
                    .is_some_and(|message| message.serial == serial)
                {
                    this.strip_message = None;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    #[allow(clippy::too_many_lines)]
    fn apply_user_event(&mut self, event: UserEvent, window: &mut Window, cx: &mut Context<Self>) {
        let result = match event {
            UserEvent::Attached(attachment) => {
                self.apply_workspace_attachment(attachment, None, window, cx)
            }
            UserEvent::WorkspaceUpdated {
                attachment,
                output_continues,
            } => self.apply_workspace_attachment(attachment, Some(output_continues), window, cx),
            UserEvent::Sessions(sessions) => {
                self.sessions = sessions;
                Ok(())
            }
            UserEvent::Server(event) => self.apply_server_event(event),
            UserEvent::Agents(agents) => {
                self.agents = agents;
                let valid = self
                    .agents
                    .iter()
                    .filter_map(|agent| agent.tab_id.map(|tab_id| (tab_id, agent.id)))
                    .collect::<HashSet<_>>();
                self.selected_agents.retain(|tab_id, selection| {
                    selection.is_none_or(|session_id| valid.contains(&(*tab_id, session_id)))
                });
                if let Some(tab_id) = self.active_tab_id()
                    && self.agent_follow_tail.contains(&tab_id)
                {
                    self.agent_scroll_needs_settle.insert(tab_id);
                    self.agent_scroll_for(tab_id).scroll_to_bottom();
                }
                Ok(())
            }
            UserEvent::AgentStarted(agent) => {
                let session_id = agent.id;
                if let Some(tab_id) = agent.tab_id {
                    self.selected_agents.insert(tab_id, Some(session_id));
                    self.agent_follow_tail.insert(tab_id);
                    self.agent_scroll_needs_settle.insert(tab_id);
                    self.agent_scroll_for(tab_id).scroll_to_bottom();
                }
                self.agents.push(agent);
                if let Some(prompt) = self.pending_agent_prompt.take() {
                    self.backend.send(CommandMessage::PromptAgent {
                        session_id,
                        pane_id: self.active_agent_pane(),
                        cwd: self.agent_file_cwd.clone(),
                        prompt,
                    });
                }
                Ok(())
            }
            UserEvent::Agent(event) => {
                let tab_id = self
                    .agents
                    .iter()
                    .find(|agent| agent.id == event.session_id())
                    .and_then(|agent| agent.tab_id);
                if let Some(agent) = self
                    .agents
                    .iter_mut()
                    .find(|agent| agent.id == event.session_id())
                {
                    agent.apply(&event);
                } else {
                    self.backend.send(CommandMessage::ListAgents);
                }
                self.note_agent_turn_end(&event);
                if let Some(tab_id) = tab_id
                    && self.agent_follow_tail.contains(&tab_id)
                {
                    self.agent_scroll_for(tab_id).scroll_to_bottom();
                }
                Ok(())
            }
            UserEvent::AgentFiles {
                pane_id,
                cwd,
                files,
            } => {
                if self.active_agent_pane() == Some(pane_id) {
                    self.agent_file_cwd = Some(cwd.clone());
                    self.agent_completion.set_file_index(cwd, files);
                    self.refresh_agent_completion_menu(cx);
                }
                Ok(())
            }
            UserEvent::RunningChecked { target, running } => {
                self.finish_close(target, &running, cx);
                Ok(())
            }
            UserEvent::BackendError(message) => {
                self.pending_agent_prompt = None;
                Err(anyhow!(message))
            }
            UserEvent::StripProblem(said) => {
                self.say_in_strip(said, true, cx);
                Ok(())
            }
            UserEvent::StripNotice(said) => {
                self.say_in_strip(said, false, cx);
                Ok(())
            }
            UserEvent::PaneParsed { pane_id, error } => {
                if let Some(pane) = self.panes.get_mut(&pane_id) {
                    pane.parser_heard();
                    let _ = pane.publish_frame();
                }
                error.map_or(Ok(()), |error| Err(anyhow!(error)))
            }
            UserEvent::Fleet(agents) => {
                self.set_fleet(agents);
                Ok(())
            }
            UserEvent::FleetPaneText { pane_id, text } => {
                self.set_fleet_pane_text(pane_id, text);
                Ok(())
            }
            UserEvent::HostCatalogUpdated(catalog) => {
                self.host_catalog = catalog;
                self.refresh_sheet_server_snapshot();
                Ok(())
            }
            UserEvent::HostChanged(state) => {
                self.active_host = state;
                Ok(())
            }
            UserEvent::RemoteReconnecting {
                host_label,
                attempt,
                reason,
            } => {
                // Keep the last rendered terminal frames visible; only update
                // the quiet warm reconnect status in the strip.
                self.active_host.reconnecting = Some(hosts::ReconnectStatus {
                    host_label,
                    attempt,
                    reason,
                });
                Ok(())
            }
            UserEvent::ListeningPorts(ports) => {
                self.listening_ports = ports;
                Ok(())
            }
            UserEvent::ForwardedPorts(forwards) => {
                self.forwarded_ports = forwards;
                Ok(())
            }
            UserEvent::PortForwardOpened {
                forward,
                rewritten_url,
            } => {
                let mut open_failed = false;
                if let Some(url) = rewritten_url
                    && let Err(error) = links::open_link(&url)
                {
                    self.say_in_strip(format!("couldn't open {url}: {error}"), true, cx);
                    open_failed = true;
                }
                if !open_failed && forward.forward_id != 0 {
                    self.say_in_strip(
                        format!(
                            "forwarded {}:{} -> localhost:{}",
                            forward.host_label, forward.remote_port, forward.local_port
                        ),
                        false,
                        cx,
                    );
                }
                Ok(())
            }
            UserEvent::StagedFilesReady {
                pane_id,
                paths,
                notice,
            } => {
                self.paste_staged_paths(pane_id, &paths, cx);
                self.say_in_strip(notice, false, cx);
                Ok(())
            }
            UserEvent::ClipboardSet { pane_id, text } => {
                self.apply_osc52_clipboard(pane_id, &text, cx);
                Ok(())
            }
            UserEvent::RemoteFleet {
                host_id,
                origin,
                agents,
            } => {
                self.set_peer_fleet(host_id, origin, agents);
                Ok(())
            }
            UserEvent::RemoteFleetEvent {
                host_id,
                origin,
                event,
            } => {
                self.apply_peer_fleet_event(host_id, origin, event);
                Ok(())
            }
            UserEvent::RemoteFleetDisconnected { host_id } => {
                self.clear_peer_fleet(&host_id);
                Ok(())
            }
        };
        if let Err(error) = result {
            self.report_ui_error(&error, cx);
        }
    }

    /// Apply a snapshot of the workspace: a fresh attachment when `update` is
    /// `None`, else a change whose flag says the output carries on past it.
    fn apply_workspace_attachment(
        &mut self,
        mut attachment: SessionAttachment,
        update: Option<bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        // Older live daemons may still hold numeric titles allocated from a
        // stale tab count. Repair the presentation snapshot without touching
        // stable tab IDs or user-authored text titles.
        attachment.session.normalize_numeric_tab_titles();
        let session_id = attachment.session.id;
        let before = self
            .session
            .as_ref()
            .map(|session| (session.id, session.active_tab));
        let was_in_view = self.panes_in_view();
        let exits = attachment
            .panes
            .iter()
            .filter_map(|pane| pane.exit_status.map(|status| (pane.pane_id, status)))
            .collect();
        if let Some(output_continues) = update {
            self.update_workspace(attachment, output_continues)?;
        } else {
            self.attach(attachment)?;
            if self.terminal_resync_pending == Some(session_id) {
                self.terminal_resync_pending = None;
            }
        }
        self.keep_seam_drag();
        self.publish_panes_come_into_view(&was_in_view);
        self.note_pane_exits(exits);
        self.forget_closed_pane_calls();
        self.remember_previous_tab(before);
        self.sync_agent_draft_for_active_tab(window, cx);
        let agent_pane = self.active_agent_pane();
        if let Some(pane_id) = agent_pane
            && Some(pane_id) == self.focused_pane_id()
        {
            self.backend
                .send(CommandMessage::RefreshAgentFiles { pane_id });
            if !self.field_has_keyboard() {
                self.focus_agent_composer(window);
            }
        } else if agent_pane.is_none_or(|pane_id| Some(pane_id) != self.terminal_input_pane_id())
            && gpui::Focusable::focus_handle(self.agent_input.read(cx), cx).is_focused(window)
        {
            // The workspace moved on from the agent pane (a split, or a pane
            // or tab chord typed in it); the keyboard follows it to the shell.
            self.focus_handle.focus(window, cx);
        }
        self.fleet_follow_workspace(window, cx);
        Ok(())
    }

    fn attach(&mut self, attachment: SessionAttachment) -> Result<()> {
        let panes = restore_pane_replicas(&attachment.panes, &self.ghostty_theme)?;
        self.session = Some(attachment.session);
        // Every attachment replaces the local emulators from daemon-owned
        // checkpoints. Force the next layout pass to size both copies again;
        // retaining an old sent size can leave a fresh replica at the
        // checkpoint's previous dimensions indefinitely.
        self.sent_sizes.clear();
        self.pane_scrolls.clear();
        for pane in std::mem::replace(&mut self.panes, panes).into_values() {
            self.retired_images
                .extend(pane.render_cache.borrow_mut().take_images());
        }
        self.selected_pane = None;
        self.pending_focused_pane = None;
        self.selection_drag = None;
        self.mouse_reporting = None;
        self.terminal_key_presses.clear();
        self.reconcile_workspace_ui_state();
        Ok(())
    }

    fn update_workspace(
        &mut self,
        attachment: SessionAttachment,
        output_continues: bool,
    ) -> Result<()> {
        self.remember_departing_panes(&attachment.panes);
        let caches = self
            .panes
            .iter()
            .map(|(pane_id, pane)| (*pane_id, Rc::clone(&pane.render_cache)))
            .collect::<Vec<_>>();
        let panes = reconcile_pane_replicas(
            std::mem::take(&mut self.panes),
            &attachment.panes,
            &self.ghostty_theme,
            output_continues,
        )?;
        self.session = Some(attachment.session);
        self.panes = panes;
        for (pane_id, cache) in caches {
            let kept = self
                .panes
                .get(&pane_id)
                .is_some_and(|pane| Rc::ptr_eq(&pane.render_cache, &cache));
            if !kept {
                self.retired_images.extend(cache.borrow_mut().take_images());
            }
        }
        let pane_ids = self.panes.keys().copied().collect::<HashSet<_>>();
        self.sent_sizes
            .retain(|pane_id, _| pane_ids.contains(pane_id));
        self.pane_scrolls
            .retain(|pane_id, _| pane_ids.contains(pane_id));
        self.selected_pane = self
            .selected_pane
            .filter(|pane_id| pane_ids.contains(pane_id));
        self.pending_focused_pane = self
            .pending_focused_pane
            .filter(|pane_id| pane_ids.contains(pane_id));
        if self.pending_focused_pane == self.focused_pane_id() {
            self.pending_focused_pane = None;
        }
        self.selection_drag = self
            .selection_drag
            .filter(|capture| pane_ids.contains(&capture.pane_id));
        self.mouse_reporting = self
            .mouse_reporting
            .filter(|capture| pane_ids.contains(&capture.pane_id));
        self.terminal_key_presses
            .retain(|_, pane_id| pane_ids.contains(pane_id));
        self.reconcile_workspace_ui_state();
        Ok(())
    }

    fn reconcile_workspace_ui_state(&mut self) {
        let valid_agent_panes = self
            .session
            .as_ref()
            .into_iter()
            .flat_map(|session| &session.tabs)
            .filter_map(|tab| {
                self.agent_panes
                    .get(&tab.id)
                    .copied()
                    .filter(|pane_id| tab.layout.contains(*pane_id))
                    .map(|pane_id| (tab.id, pane_id))
            })
            .collect::<HashMap<_, _>>();
        self.agent_panes = valid_agent_panes;
    }

    /// A tab's colour is kept with the tab by the daemon, so it outlasts a
    /// move along the strip and a restart of the app. A tab from before
    /// colours were kept takes the colour of its place.
    fn tab_ink(&self, tab_id: TabId) -> Ink {
        let Some(session) = &self.session else {
            return Ink::Peach;
        };
        session
            .tabs
            .iter()
            .enumerate()
            .find(|(_, tab)| tab.id == tab_id)
            .map_or(Ink::Peach, |(position, tab)| {
                tab.ink
                    .map_or_else(|| Ink::for_position(position), Ink::from_index)
            })
    }

    fn active_ink(&self) -> Ink {
        // The fleet's view wears the ink of the chosen agent's tab.
        self.fleet_ink_tab()
            .or_else(|| self.active_tab_id())
            .map_or(Ink::Peach, |tab_id| self.tab_ink(tab_id))
    }

    fn cycle_active_tab_ink(&mut self) {
        let Some(tab_id) = self.active_tab_id() else {
            return;
        };
        let next = self.tab_ink(tab_id).next().index();
        // Shown at once; the daemon's answer says the same.
        if let Some(tab) = self.session.as_mut().and_then(Session::active_tab_mut) {
            tab.ink = Some(next);
        }
        self.send_workspace(WorkspaceCommand::SetTabInk(next));
    }

    fn apply_server_event(&mut self, event: ServerEvent) -> Result<()> {
        match event {
            ServerEvent::PaneOutput {
                session_id,
                pane_id,
                sequence,
                bytes,
            } => {
                let events = self.events.clone();
                if let Some(pane) = self.panes.get_mut(&pane_id) {
                    let update = pane.apply_output(sequence, bytes, |engine| {
                        start_pane_parser(pane_id, engine, events)
                    })?;
                    match update {
                        PaneOutputUpdate::Applied => pane.publish_frame()?,
                        PaneOutputUpdate::Parsing | PaneOutputUpdate::Duplicate => {}
                        PaneOutputUpdate::Gap { expected, actual } => {
                            if self.terminal_resync_pending != Some(session_id) {
                                warn!(
                                    %session_id,
                                    %pane_id,
                                    expected,
                                    actual,
                                    "GUI terminal replica fell behind; requesting a fresh attachment"
                                );
                                self.terminal_resync_pending = Some(session_id);
                                self.backend.send(CommandMessage::AttachSession(session_id));
                            }
                        }
                    }
                }
            }
            ServerEvent::PaneExited {
                session_id,
                pane_id,
                status,
            } => self.note_pane_exit(session_id, pane_id, status),
            ServerEvent::ResyncRequired { .. }
            | ServerEvent::WorkspaceChanged { .. }
            | ServerEvent::TunnelOpened { .. }
            | ServerEvent::TunnelData { .. }
            | ServerEvent::TunnelClosed { .. }
            | ServerEvent::ListeningPortsChanged { .. }
            | ServerEvent::ClipboardSet { .. } => {}
            ServerEvent::Agent(event) => {
                if let Some(agent) = self
                    .agents
                    .iter_mut()
                    .find(|agent| agent.id == event.session_id())
                {
                    agent.apply(&event);
                }
                self.note_agent_turn_end(&event);
            }
            ServerEvent::AgentResyncRequired => self.backend.send(CommandMessage::ListAgents),
            ServerEvent::PaneCommandFinished {
                pane_id,
                program,
                seconds,
                ..
            } => {
                if let Some(pane) = self.panes.get_mut(&pane_id) {
                    pane.program = None;
                    pane.program_since = None;
                }
                self.note_finished_command(pane_id, &program, seconds);
            }
            ServerEvent::PaneCommandStarted {
                pane_id, program, ..
            } => {
                if let Some(pane) = self.panes.get_mut(&pane_id) {
                    pane.program = Some(program);
                    pane.program_since = Some(Instant::now());
                }
            }
            ServerEvent::PaneSecretInput {
                pane_id, secret, ..
            } => {
                if let Some(pane) = self.panes.get_mut(&pane_id) {
                    pane.secret_input = secret;
                }
            }
            ServerEvent::Fleet(event) => self.apply_fleet_event(event),
        }
        Ok(())
    }

    /// What a pane of the tab on screen hidden behind the zoomed pane
    /// `shown` has called, if any has.
    fn hidden_call(&self, shown: PaneId) -> Option<String> {
        let tab = self.session.as_ref()?.active_tab()?;
        let mut panes = Vec::new();
        tab.layout.pane_ids(&mut panes);
        panes
            .iter()
            .filter(|pane_id| **pane_id != shown)
            .find_map(|pane_id| self.pane_call(*pane_id))
            .map(|call| pane_calls::call_words(call).to_owned())
    }

    /// The way across the focused pane's longer side: side by side for a
    /// wide pane, one above the other for a tall one.
    fn longer_axis(&self) -> mux_workspace::SplitAxis {
        let tall = self
            .focused_pane_id()
            .and_then(|pane_id| self.panes.get(&pane_id))
            .is_some_and(|pane| {
                self.metrics.cell_height * f32::from(pane.frame.rows)
                    > self.metrics.cell_width * f32::from(pane.frame.cols)
            });
        if tall {
            mux_workspace::SplitAxis::Vertical
        } else {
            mux_workspace::SplitAxis::Horizontal
        }
    }

    fn focused_pane_id(&self) -> Option<PaneId> {
        self.session
            .as_ref()?
            .active_tab()
            .map(|tab| tab.focused_pane)
    }

    fn terminal_input_pane_id(&self) -> Option<PaneId> {
        terminal_input_pane(self.pending_focused_pane, self.focused_pane_id())
    }

    fn active_tab_id(&self) -> Option<TabId> {
        self.session.as_ref().map(|session| session.active_tab)
    }

    fn active_agent_pane(&self) -> Option<PaneId> {
        let tab = self.session.as_ref()?.active_tab()?;
        self.agent_panes
            .get(&tab.id)
            .copied()
            .filter(|pane_id| tab.layout.contains(*pane_id))
    }

    fn panes_in_view(&self) -> HashSet<PaneId> {
        self.panes
            .keys()
            .copied()
            .filter(|pane_id| self.terminal_pane_is_visible(*pane_id))
            .collect()
    }

    /// A pane out of view takes in its output without drawing it, so one
    /// that comes back into view, with its tab or from behind a zoom, is
    /// drawn afresh rather than as it was when it went.
    fn publish_panes_come_into_view(&mut self, was_in_view: &HashSet<PaneId>) {
        for pane_id in self.panes_in_view() {
            if !was_in_view.contains(&pane_id)
                && let Some(pane) = self.panes.get_mut(&pane_id)
            {
                let _ = pane.publish_frame();
            }
        }
    }

    /// Let go of the images of panes gone or out of sight, as Ghostty
    /// frees what hidden surfaces hold on the GPU.
    fn release_hidden_images(&mut self, window: &mut Window) {
        for (pane_id, pane) in &self.panes {
            if !self.terminal_pane_is_visible(*pane_id) {
                self.retired_images
                    .extend(pane.render_cache.borrow_mut().take_images());
            }
        }
        for image in self.retired_images.drain(..) {
            let _ = window.drop_image(image);
        }
    }

    fn terminal_pane_is_visible(&self, pane_id: PaneId) -> bool {
        // The fleet's view shows one pane, whatever its tab.
        if self.fleet_open() {
            return self.fleet_shown_pane() == Some(pane_id) || self.fleet_wall_shows(pane_id);
        }
        let Some(session) = self.session.as_ref() else {
            return false;
        };
        pane_needs_live_frame(session, self.active_agent_pane(), pane_id)
    }

    fn agent_scroll_for(&mut self, tab_id: TabId) -> ScrollHandle {
        self.agent_scrolls.entry(tab_id).or_default().clone()
    }

    fn follow_active_agent_tail(&mut self) {
        if let Some(tab_id) = self.active_tab_id() {
            self.agent_follow_tail.insert(tab_id);
            self.agent_scroll_needs_settle.insert(tab_id);
            self.agent_scroll_for(tab_id).scroll_to_bottom();
        }
    }

    /// A sheet or a chip's rename field is open over the panes. It keeps the
    /// keyboard until it closes, whatever the workspace does meanwhile.
    fn field_has_keyboard(&self) -> bool {
        self.tab_rename.is_some()
            || self.pane_rename.is_some()
            || self.session_sheet.is_some()
            || self.settings_sheet.is_some()
            || self.palette.is_some()
    }

    fn focus_agent_composer(&self, window: &mut Window) {
        let input = self.agent_input.clone();
        window.on_next_frame(move |window, cx| {
            input.update(cx, |input, cx| input.focus(window, cx));
        });
    }

    fn sync_agent_draft_for_active_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let active_tab = self.active_tab_id();
        if self.agent_input_tab == active_tab {
            return;
        }
        if let Some(previous_tab) = self.agent_input_tab {
            let value = self.agent_input.read(cx).value().to_string();
            self.agent_drafts.insert(previous_tab, value);
        }
        self.agent_input_tab = active_tab;
        self.agent_completion_menu = None;
        self.agent_completion.clear_file_index();
        let value = active_tab
            .and_then(|tab_id| self.agent_drafts.get(&tab_id).cloned())
            .unwrap_or_default();
        self.agent_input.update(cx, |input, cx| {
            input.set_value(value, window, cx);
        });
    }

    fn refresh_agent_completion_menu(&mut self, cx: &App) {
        let input = self.agent_input.read(cx);
        let items = self
            .agent_completion
            .completions(input.value().as_ref(), input.cursor());
        if items.is_empty() {
            self.agent_completion_menu = None;
            return;
        }
        let previous = self
            .agent_completion_menu
            .as_ref()
            .and_then(|menu| menu.items.get(menu.selected))
            .map(|item| item.label.as_str());
        let selected = previous
            .and_then(|label| items.iter().position(|item| item.label == label))
            .or_else(|| items.iter().position(|item| item.current))
            .unwrap_or_default();
        self.agent_completion_menu = Some(AgentCompletionMenu { items, selected });
    }

    fn select_agent_completion(&mut self, delta: isize, cx: &mut Context<Self>) -> bool {
        let Some(menu) = self.agent_completion_menu.as_mut() else {
            return false;
        };
        menu.select_relative(delta);
        cx.notify();
        true
    }

    fn dismiss_agent_completion(&mut self, cx: &mut Context<Self>) -> bool {
        if self.agent_completion_menu.take().is_none() {
            return false;
        }
        cx.notify();
        true
    }

    fn accept_agent_completion(
        &mut self,
        index: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(menu) = self.agent_completion_menu.as_ref() else {
            return false;
        };
        let index = index.unwrap_or(menu.selected);
        let Some(completion) = menu.items.get(index).cloned() else {
            return false;
        };
        let value = self.agent_input.read(cx).value().to_string();
        if completion.start > completion.end
            || completion.end > value.len()
            || !value.is_char_boundary(completion.start)
            || !value.is_char_boundary(completion.end)
        {
            self.agent_completion_menu = None;
            return false;
        }
        let mut updated = String::with_capacity(
            value.len() - (completion.end - completion.start) + completion.replacement.len(),
        );
        updated.push_str(&value[..completion.start]);
        updated.push_str(&completion.replacement);
        let cursor = updated.len();
        updated.push_str(&value[completion.end..]);
        let position = input_position_at(&updated, cursor);
        self.agent_completion_menu = None;
        self.agent_input.update(cx, |input, cx| {
            input.set_value(updated, window, cx);
            input.set_cursor_position(position, window, cx);
        });
        cx.notify();
        true
    }

    /// Enter on an open completion menu: a value finishes the command and
    /// runs it, and a token already typed in full runs as it is. Anything
    /// else is completed in place for the user to carry on.
    fn accept_agent_completion_on_enter(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(completion) = self
            .agent_completion_menu
            .as_ref()
            .and_then(|menu| menu.items.get(menu.selected))
            .cloned()
        else {
            return false;
        };
        let value = self.agent_input.read(cx).value().to_string();
        let typed = value
            .get(completion.start..completion.end)
            .unwrap_or_default();
        if typed.eq_ignore_ascii_case(completion.replacement.trim_end()) {
            self.agent_completion_menu = None;
            self.submit_agent_prompt(window, cx);
            return true;
        }
        if !self.accept_agent_completion(None, window, cx) {
            return false;
        }
        if completion.kind == agent_completion::AgentCompletionKind::Value {
            self.submit_agent_prompt(window, cx);
        }
        true
    }

    fn toggle_agent_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab_id) = self.active_tab_id() else {
            return;
        };
        let Some(pane_id) = self.focused_pane_id() else {
            return;
        };
        if self.agent_panes.get(&tab_id) == Some(&pane_id) {
            self.agent_note = None;
            self.agent_panes.remove(&tab_id);
            self.agent_follow_tail.remove(&tab_id);
            self.agent_scroll_needs_settle.remove(&tab_id);
            if let Some(pane) = self.panes.get_mut(&pane_id)
                && let Err(error) = pane.publish_frame()
            {
                self.report_ui_error(&error, cx);
            }
            self.focus_handle.focus(window, cx);
        } else {
            self.agent_panes.insert(tab_id, pane_id);
            self.agent_follow_tail.insert(tab_id);
            self.agent_scroll_needs_settle.insert(tab_id);
            self.agent_scroll_for(tab_id).scroll_to_bottom();
            self.backend.send(CommandMessage::ListAgents);
            self.backend
                .send(CommandMessage::RefreshAgentFiles { pane_id });
            self.recheck_missing_agents(window, cx);
            self.focus_agent_composer(window);
        }
        self.mode = InputMode::Normal;
        cx.notify();
    }

    fn return_agent_pane_to_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab_id) = self.active_tab_id()
            && let Some(pane_id) = self.agent_panes.remove(&tab_id)
        {
            self.agent_follow_tail.remove(&tab_id);
            self.agent_scroll_needs_settle.remove(&tab_id);
            if let Some(pane) = self.panes.get_mut(&pane_id)
                && let Err(error) = pane.publish_frame()
            {
                self.report_ui_error(&error, cx);
            }
        }
        self.focus_handle.focus(window, cx);
        self.mode = InputMode::Normal;
        cx.notify();
    }

    fn navigate_from_agent_pane(
        &mut self,
        direction: Direction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(direction, Direction::Left | Direction::Right)
            && self.select_adjacent_agent(direction)
        {
            self.follow_active_agent_tail();
            self.focus_agent_composer(window);
            cx.notify();
            return;
        }
        let command = if matches!(direction, Direction::Left | Direction::Right) {
            WorkspaceCommand::FocusPaneOrTab(direction)
        } else {
            WorkspaceCommand::FocusPane(direction)
        };
        self.send_workspace(command);
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    /// Treat the tab-local agent sessions as neighboring surfaces within the
    /// agent pane. At either edge, returning `false` lets the same Option-arrow
    /// continue into the terminal pane or tab in that direction.
    fn select_adjacent_agent(&mut self, direction: Direction) -> bool {
        let agents = self
            .agents_for_active_tab()
            .map(|agent| agent.id)
            .collect::<Vec<_>>();
        if agents.is_empty() {
            return false;
        }
        let selected = self.active_agent().map(|agent| agent.id);
        let index = selected
            .and_then(|selected| agents.iter().position(|agent| *agent == selected))
            .unwrap_or(agents.len());
        let next = match direction {
            Direction::Left => index.checked_sub(1),
            Direction::Right if index + 1 < agents.len() => Some(index + 1),
            Direction::Right | Direction::Up | Direction::Down => None,
        };
        let Some(next) = next else {
            return false;
        };
        self.select_active_tab_agent(Some(agents[next]));
        true
    }

    fn agents_for_active_tab(&self) -> impl Iterator<Item = &AgentSessionSnapshot> {
        let tab_id = self.active_tab_id();
        self.agents.iter().filter(move |agent| {
            agent.tab_id == tab_id && tab_id.is_some() && agent_session_is_visible(agent.status)
        })
    }

    fn active_agent(&self) -> Option<&AgentSessionSnapshot> {
        self.tab_agent(self.active_tab_id()?)
    }

    fn select_active_tab_agent(&mut self, selection: Option<AgentSessionId>) {
        if let Some(tab_id) = self.active_tab_id() {
            self.selected_agents.insert(tab_id, selection);
        }
    }

    fn send_workspace(&self, command: WorkspaceCommand) {
        if let Some(session) = &self.session {
            self.backend.send(CommandMessage::Workspace {
                session_id: session.id,
                command,
            });
        }
    }

    fn request_pane_focus(&mut self, pane_id: PaneId) {
        if self.terminal_input_pane_id() == Some(pane_id) {
            return;
        }
        self.pending_focused_pane = Some(pane_id);
        self.send_workspace(WorkspaceCommand::SetFocusedPane(pane_id));
    }

    fn write_focused(&self, bytes: Vec<u8>) {
        if !bytes.is_empty() {
            if let Some(pane_id) = self.terminal_input_pane_id() {
                self.note_pane_key(pane_id);
            }
            self.backend.send(CommandMessage::WriteFocused { bytes });
        }
    }

    fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !event.is_held {
            // A fresh press supersedes any release ownership left behind when
            // the window lost focus before GPUI delivered the prior key-up.
            self.terminal_key_presses.remove(&event.keystroke.key);
        }
        if self.catch_early_typing(&event.keystroke, window, cx) {
            cx.stop_propagation();
            return;
        }
        if window.has_active_dialog(cx)
            || window.has_active_sheet(cx)
            || self.field_has_keyboard()
            || self.find_has_keyboard(window, cx)
        {
            cx.propagate();
            return;
        }
        if self.quick_select_key(&event.keystroke, cx) {
            cx.stop_propagation();
            return;
        }
        if self.pane_menu_open() && self.pane_menu_key(&event.keystroke, window, cx) {
            cx.stop_propagation();
            return;
        }
        if self.active_host.reconnecting.is_some()
            && self.mode == InputMode::Normal
            && !event.keystroke.modifiers.modified()
            && event.keystroke.key == "r"
        {
            self.retry_remote_reconnect(cx);
            cx.stop_propagation();
            return;
        }
        if self.fleet_roster_has_keys() {
            if self.fleet_roster_focused(window) {
                // The roster has taken what keys are its own; none of the
                // rest is for the pane beside it.
                cx.propagate();
            } else {
                // A key struck in the moment before the roster has the
                // focus is the roster's all the same.
                self.fleet_key(event, window, cx);
            }
            return;
        }
        if self.fleet_pane_key(&event.keystroke, window, cx) {
            cx.stop_propagation();
            return;
        }
        if self.active_agent_pane() == self.terminal_input_pane_id() {
            // The focused pane is currently a native agent surface. Its input
            // and modal-key handlers own this event; never leak it through to
            // the live terminal process hidden behind the surface.
            cx.propagate();
            return;
        }

        let Some(chord) = key_chord(&event.keystroke) else {
            self.send_terminal_key_down(&event.keystroke, event.is_held, window.capslock().on, cx);
            cx.stop_propagation();
            return;
        };
        if self.mode == InputMode::Tab && chord == KeyChord::plain(MuxKey::Character('c')) {
            self.cycle_active_tab_ink();
            cx.notify();
            cx.stop_propagation();
            return;
        }
        if let Some(action) = self.keymap.resolve(self.mode, chord).cloned() {
            self.perform_action(action, window, cx);
            cx.stop_propagation();
        } else {
            self.send_terminal_key_down(&event.keystroke, event.is_held, window.capslock().on, cx);
            cx.stop_propagation();
        }
    }

    fn handle_key_up(&mut self, event: &KeyUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pane_id) =
            take_terminal_key_release(&mut self.terminal_key_presses, &event.keystroke.key)
        else {
            // The corresponding key-down belonged to Mux, a dialog, or a
            // native agent surface. Never invent a terminal release for it.
            cx.propagate();
            return;
        };
        self.send_terminal_key_to(pane_id, &event.keystroke, true, false, window.capslock().on);
        cx.stop_propagation();
    }

    fn send_terminal_key_down(
        &mut self,
        keystroke: &gpui::Keystroke,
        held: bool,
        caps_lock: bool,
        cx: &mut Context<Self>,
    ) {
        if keystroke.modifiers.platform && keystroke.key == "c" {
            self.copy_selection(cx);
            return;
        }
        if self.exited_pane_key(keystroke, held)
            || self.scrollback_key_down(keystroke, cx)
            || self.adjust_selection_key(keystroke, cx)
        {
            return;
        }
        if keystroke.modifiers.platform && keystroke.key == "v" {
            self.paste_clipboard(cx);
            return;
        }

        // A key the pane hears ends whatever was being composed: on Linux a
        // dead key's composed letter arrives as a key, not from the input
        // method.
        self.ime_marked = None;
        self.restart_cursor_blink();
        let pane_id = terminal_key_down_target(
            &self.terminal_key_presses,
            &keystroke.key,
            held,
            self.terminal_input_pane_id(),
        );
        let Some(pane_id) = pane_id else {
            return;
        };
        if !keystroke.modifiers.platform {
            self.return_to_latest(pane_id, cx);
            self.clear_selection_on_typing(pane_id);
        }
        if self.send_terminal_key_to(pane_id, keystroke, false, held, caps_lock) && !held {
            self.terminal_key_presses
                .insert(keystroke.key.clone(), pane_id);
        }
    }

    /// Typing into a pane lets go of what was selected in it, as Ghostty
    /// does, so a highlight never sits over text that has since changed.
    fn clear_selection_on_typing(&mut self, pane_id: PaneId) {
        if self.selected_pane != Some(pane_id) {
            return;
        }
        self.selected_pane = None;
        if let Some(pane) = self.panes.get_mut(&pane_id) {
            let _ = pane.with_engine(|engine| engine.set_selection(None));
            let _ = pane.publish_frame();
        }
    }

    /// The selected text, from the pane it was made in.
    fn selected_text(&self) -> Option<String> {
        let selected = self.selected_pane.or_else(|| self.focused_pane_id())?;
        self.panes
            .get(&selected)?
            .with_engine(|engine| engine.selected_text())
            .ok()
            .flatten()
    }

    /// Copy the selection, and say how much in the strip.
    fn copy_selection(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = self.selected_text()
            && let Some(clipboard) = &mut self.clipboard
        {
            let lines = text.lines().count().max(1);
            if clipboard.set_text(text).is_ok() {
                let copied = if lines == 1 {
                    "copied 1 line".to_owned()
                } else {
                    format!("copied {lines} lines")
                };
                self.say_in_strip(copied, false, cx);
            }
        }
    }

    /// Put on the clipboard what programs copied with OSC 52 in the output
    /// just applied, and say how much in the strip.
    fn collect_pane_copies(&mut self, cx: &mut Context<Self>) {
        let mut copied = None;
        let mut reads = Vec::new();
        for (pane_id, pane) in &mut self.panes {
            if let Some(text) = pane.title.take_copied() {
                copied = Some(text);
            }
            if let Some(place) = pane.title.take_clipboard_read() {
                reads.push((*pane_id, place));
            }
        }
        self.answer_clipboard_reads(reads, cx);
        let Some(text) = copied else {
            return;
        };
        if let Some(clipboard) = &mut self.clipboard {
            let lines = text.lines().count().max(1);
            if clipboard.set_text(text).is_ok() {
                let copied = if lines == 1 {
                    "a program copied 1 line".to_owned()
                } else {
                    format!("a program copied {lines} lines")
                };
                self.say_in_strip(copied, false, cx);
            }
        }
    }

    /// Ask in the strip before giving a program that asked to read the
    /// clipboard what is on it, as Ghostty does: a ⌘V hands it over.
    fn answer_clipboard_reads(&mut self, reads: Vec<(PaneId, String)>, cx: &mut Context<Self>) {
        let Some((pane_id, place)) = reads.into_iter().last() else {
            return;
        };
        self.say_in_strip("a program asks for the clipboard · ⌘v gives it", true, cx);
        self.clipboard_read_asked = Some((pane_id, place, self.strip_serial));
    }

    fn give_clipboard(&mut self, pane_id: PaneId, place: &str, cx: &mut Context<Self>) {
        let Some(text) = self
            .clipboard
            .as_mut()
            .and_then(|clipboard| clipboard.get_text().ok())
        else {
            return;
        };
        self.backend.send(CommandMessage::Write {
            pane_id,
            bytes: mux_terminal::clipboard_reply(place, &text),
        });
        self.say_in_strip("a program read the clipboard", false, cx);
    }

    /// A ⌘V while the strip still asks hands the clipboard to the program
    /// that asked, instead of pasting. Returns whether it did.
    fn answer_asked_clipboard_read(&mut self, cx: &mut Context<Self>) -> bool {
        let asking = |serial: u64| {
            self.strip_message
                .as_ref()
                .is_some_and(|message| message.serial == serial)
        };
        let Some((pane_id, place, _)) = self
            .clipboard_read_asked
            .take()
            .filter(|(pane_id, _, serial)| asking(*serial) && self.panes.contains_key(pane_id))
        else {
            return false;
        };
        self.give_clipboard(pane_id, &place, cx);
        true
    }

    /// Paste the clipboard into the pane with the keys, as its program
    /// asks for pastes, and show the pane's latest output.
    fn paste_clipboard(&mut self, cx: &mut Context<Self>) {
        if self.answer_asked_clipboard_read(cx) {
            return;
        }
        if let Some(clipboard) = &mut self.clipboard
            && let Ok(text) = clipboard.get_text()
        {
            self.paste_text(&text, cx);
        }
    }

    fn paste_text(&mut self, text: &str, cx: &mut Context<Self>) {
        if let Some(pane_id) = self.terminal_input_pane_id()
            && let Some(pane) = self.panes.get(&pane_id)
            && let Ok(bytes) = pane.with_engine(|engine| engine.encode_paste(text))
        {
            self.write_focused(bytes);
            self.return_to_latest(pane_id, cx);
            // A synced tab's other panes get the paste too, each as it
            // asks for pastes.
            for target in self.key_targets(pane_id).into_iter().skip(1) {
                if let Some(pane) = self.panes.get(&target)
                    && let Ok(bytes) = pane.with_engine(|engine| engine.encode_paste(text))
                {
                    self.backend.send(CommandMessage::Write {
                        pane_id: target,
                        bytes,
                    });
                }
            }
        }
    }

    fn send_terminal_key_to(
        &self,
        pane_id: PaneId,
        keystroke: &gpui::Keystroke,
        release: bool,
        held: bool,
        caps_lock: bool,
    ) -> bool {
        if !self.panes.contains_key(&pane_id) {
            return false;
        }
        let terminal_event = terminal_key_event(keystroke, release, held, caps_lock);
        // Each pane encodes the key for itself: one shell may have asked
        // for application cursor keys or the kitty protocol, another not.
        for target in self.key_targets(pane_id) {
            let Some(pane) = self.panes.get(&target) else {
                continue;
            };
            match pane.with_engine(|engine| engine.encode_key(&terminal_event)) {
                Ok(bytes) => {
                    if !bytes.is_empty() {
                        self.note_pane_key(target);
                        self.backend.send(CommandMessage::Write {
                            pane_id: target,
                            bytes,
                        });
                    }
                }
                Err(error) => {
                    error!(%error, "encode terminal key");
                    if target == pane_id {
                        return false;
                    }
                }
            }
        }
        true
    }

    fn forward_terminal_tab(&mut self, shift: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_agent_pane() == self.terminal_input_pane_id() {
            return;
        }
        // Quick select keeps Tab from the shell behind it, as it does every
        // key that isn't one of its labels.
        if self.quick_select_open() {
            cx.stop_propagation();
            return;
        }
        let keystroke = terminal_tab_keystroke(shift);
        self.terminal_key_presses.remove(&keystroke.key);
        self.send_terminal_key_down(&keystroke, false, window.capslock().on, cx);
        cx.stop_propagation();
    }

    fn on_forward_terminal_tab(
        &mut self,
        _: &ForwardTerminalTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.forward_terminal_tab(false, window, cx);
    }

    fn on_forward_terminal_backtab(
        &mut self,
        _: &ForwardTerminalBacktab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.forward_terminal_tab(true, window, cx);
    }

    fn perform_action(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        match action {
            Action::Sequence(actions) => {
                for action in actions {
                    self.perform_action(action, window, cx);
                }
            }
            Action::EnterMode(mode) => self.mode = mode,
            Action::WriteTerminal(bytes) => self.write_focused(bytes),
            Action::SplitPane(axis) => self.send_workspace(WorkspaceCommand::SplitPane(axis)),
            Action::SplitPaneAuto => {
                let axis = self.longer_axis();
                self.send_workspace(WorkspaceCommand::SplitPane(axis));
            }
            Action::FocusPane(direction) => {
                self.send_workspace(WorkspaceCommand::FocusPane(direction));
            }
            Action::FocusPaneOrTab(direction) => {
                self.send_workspace(WorkspaceCommand::FocusPaneOrTab(direction));
            }
            Action::ResizePane(direction) => {
                self.send_workspace(WorkspaceCommand::ResizePane(direction));
            }
            // ⌃p x closes the pane at once, whatever is running in it. A
            // tab's only pane closes the tab.
            Action::ClosePane => {
                let lone = self
                    .session
                    .as_ref()
                    .and_then(Session::active_tab)
                    .filter(|tab| matches!(tab.layout, mux_workspace::PaneLayout::Leaf(_)))
                    .map(|tab| tab.id);
                let target = lone
                    .map(CloseTarget::Tab)
                    .or_else(|| self.focused_pane_id().map(CloseTarget::Pane));
                if let Some(target) = target {
                    self.close_without_asking(target);
                }
            }
            Action::TogglePaneZoom => self.send_workspace(WorkspaceCommand::TogglePaneZoom),
            Action::NewTab => self.send_workspace(WorkspaceCommand::NewTab),
            // ⌃t x closes the tab at once, whatever is running in it.
            Action::CloseTab => {
                if let Some(tab_id) = self.active_tab_id() {
                    self.close_without_asking(CloseTarget::Tab(tab_id));
                }
            }
            Action::RenameTab => self.open_rename_tab(window, cx),
            Action::SelectTab(number) => {
                if let Some(tab) = self
                    .session
                    .as_ref()
                    .and_then(|session| session.tabs.get(usize::from(number.saturating_sub(1))))
                {
                    self.send_workspace(WorkspaceCommand::SelectTab(tab.id));
                }
            }
            Action::NextTab => self.send_workspace(WorkspaceCommand::NextTab),
            Action::PreviousTab => self.send_workspace(WorkspaceCommand::PreviousTab),
            Action::OpenSessionSwitcher => self.toggle_session_sheet(window, cx),
            Action::DetachSession => cx.quit(),
            Action::OpenAgentSurface => self.toggle_agents(window, cx),
            Action::OpenSettings => self.toggle_settings_sheet(window, cx),
            Action::OpenCommandPalette => self.toggle_palette(window, cx),
            Action::MoveTab(direction) => self.move_active_tab(direction),
            Action::BreakPaneToTab => self.break_pane_to_tab(cx),
            Action::RenamePane => self.open_rename_pane(window, cx),
            Action::ReopenClosedTab => self.send_workspace(WorkspaceCommand::ReopenClosedTab),
            Action::EqualizePanes => self.send_workspace(WorkspaceCommand::EqualizePanes),
            Action::SwapPane(direction) => {
                self.send_workspace(WorkspaceCommand::SwapPane(direction));
            }
            Action::ToggleSyncTab => {
                self.toggle_sync_tab();
                let said = if self.active_tab_synced() {
                    "typing into every pane in this tab · ⌃t s to stop"
                } else {
                    "typing into one pane again"
                };
                self.say_in_strip(said, false, cx);
            }
        }
        cx.notify();
    }

    /// Close the focused pane or the tab on screen, once the daemon has
    /// said what its panes are running. A second close of the same thing
    /// soon after one that found something running goes ahead at once.
    fn request_close(&mut self, target: CloseTarget) {
        if self
            .close_armed
            .take()
            .is_some_and(|(armed, at)| armed == target && at.elapsed() < CLOSE_AGAIN_WINDOW)
        {
            self.strip_message = None;
            self.close_now(target);
            return;
        }
        let pane_ids = match target {
            CloseTarget::Pane(pane_id) => vec![pane_id],
            CloseTarget::Tab(tab_id) => self
                .session
                .as_ref()
                .and_then(|session| session.tabs.iter().find(|tab| tab.id == tab_id))
                .map(|tab| {
                    let mut panes = Vec::new();
                    tab.layout.pane_ids(&mut panes);
                    panes
                })
                .unwrap_or_default(),
            CloseTarget::OtherTabs(kept) => {
                let mut panes = Vec::new();
                for tab in self.session.iter().flat_map(|session| &session.tabs) {
                    if tab.id != kept {
                        tab.layout.pane_ids(&mut panes);
                    }
                }
                panes
            }
        };
        // A pane whose shell has ended runs nothing.
        let pane_ids = pane_ids
            .into_iter()
            .filter(|pane_id| !self.pane_exits.contains_key(pane_id))
            .collect::<Vec<_>>();
        if pane_ids.is_empty() {
            self.close_now(target);
        } else {
            self.backend
                .send(CommandMessage::CheckRunning { target, pane_ids });
        }
    }

    /// The daemon has said what a close would end. Nothing but shells: it
    /// goes ahead. Otherwise the strip names what would end, and the next
    /// close of the same thing goes ahead.
    fn finish_close(&mut self, target: CloseTarget, running: &[String], cx: &mut Context<Self>) {
        if running.is_empty() {
            self.close_now(target);
            return;
        }
        self.close_armed = Some((target, Instant::now()));
        let what = match target {
            CloseTarget::Pane(_) => "here",
            CloseTarget::Tab(tab_id) if self.active_tab_id() == Some(tab_id) => "in this tab",
            CloseTarget::Tab(_) => "in that tab",
            CloseTarget::OtherTabs(_) => "in the other tabs",
        };
        self.say_in_strip(
            format!(
                "{} {} running {what}  ·  close again to end {}",
                chrome::names_list(running),
                if running.len() == 1 { "is" } else { "are" },
                if running.len() == 1 { "it" } else { "them" },
            ),
            true,
            cx,
        );
    }

    /// Close the pane or tab from the keys, whatever is running in it,
    /// clearing a warning a mouse close left in the strip.
    fn close_without_asking(&mut self, target: CloseTarget) {
        if self.close_armed.take().is_some() {
            self.strip_message = None;
        }
        self.close_now(target);
    }

    /// Close the pane or tab, if it is still the one with the keys.
    fn close_now(&mut self, target: CloseTarget) {
        match target {
            CloseTarget::Pane(pane_id) if self.focused_pane_id() == Some(pane_id) => {
                self.send_workspace(WorkspaceCommand::ClosePane);
            }
            CloseTarget::Tab(tab_id)
                if self
                    .session
                    .as_ref()
                    .is_some_and(|session| session.tabs.iter().any(|tab| tab.id == tab_id)) =>
            {
                self.send_workspace(WorkspaceCommand::CloseTabWithId(tab_id));
            }
            CloseTarget::OtherTabs(kept) => {
                let others = self
                    .session
                    .iter()
                    .flat_map(|session| &session.tabs)
                    .map(|tab| tab.id)
                    .filter(|tab_id| *tab_id != kept)
                    .collect::<Vec<_>>();
                for tab_id in others {
                    self.send_workspace(WorkspaceCommand::CloseTabWithId(tab_id));
                }
            }
            CloseTarget::Pane(_) | CloseTarget::Tab(_) => {}
        }
    }

    /// Clear the terminal pane with the keys, its history too, and show
    /// it from the top. An agent pane has nothing to clear.
    fn clear_pane(&mut self, cx: &mut Context<Self>) {
        let Some(pane_id) = self.terminal_input_pane_id() else {
            return;
        };
        if self.active_agent_pane() == Some(pane_id) {
            return;
        }
        self.return_to_latest(pane_id, cx);
        self.backend.send(CommandMessage::ClearPane { pane_id });
    }

    /// Put the pane's terminal back as it started, as Ghostty's `reset`.
    fn reset_pane(&mut self, cx: &mut Context<Self>) {
        let Some(pane_id) = self
            .terminal_input_pane_id()
            .filter(|pane_id| self.active_agent_pane() != Some(*pane_id))
        else {
            return;
        };
        self.return_to_latest(pane_id, cx);
        self.backend.send(CommandMessage::ResetPane { pane_id });
        self.say_in_strip("reset the terminal", false, cx);
    }

    /// A Mac shortcut does what its Zellij keys do, from whatever mode the
    /// keys were in, and leaves them in Normal; Locked stays locked until
    /// Ctrl+g.
    fn run_shortcut(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        if self.mode != InputMode::Locked {
            self.mode = InputMode::Normal;
        }
        self.perform_action(action, window, cx);
    }

    /// Rename the active tab in its own chip: the name turns into a field
    /// with the text selected, enter keeps it, esc puts it back. Clearing it
    /// hands the name back to whatever the tab's shell shows.
    fn open_rename_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((position, tab)) = self.session.as_ref().and_then(|session| {
            session
                .tabs
                .iter()
                .enumerate()
                .find(|(_, tab)| tab.id == session.active_tab)
        }) else {
            return;
        };
        let tab_id = tab.id;
        let shown = self.tab_label(tab);
        let input = cx.new(|cx| {
            let mut input = InputState::new(window, cx);
            input.set_value(shown.clone(), window, cx);
            input.select_all(window, cx);
            input
        });
        let subscription = cx.subscribe_in(
            &input,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { .. } | InputEvent::Blur => {
                    this.finish_tab_rename(true, window, cx);
                }
                // The chip grows with the name.
                InputEvent::Change => cx.notify(),
                InputEvent::Focus => {}
            },
        );
        let focus = input.clone();
        window.on_next_frame(move |window, cx| {
            focus.update(cx, |input, cx| input.focus(window, cx));
        });
        self.tab_rename = Some(TabRename {
            tab_id,
            input,
            shown,
            number: position + 1,
            _subscription: subscription,
        });
        self.mode = InputMode::Normal;
        cx.notify();
    }

    /// Move the tab on screen one place along the strip; at either end it
    /// stays where it is.
    fn move_active_tab(&mut self, direction: Direction) {
        match direction {
            Direction::Left => self.move_active_tab_by(-1),
            Direction::Right => self.move_active_tab_by(1),
            Direction::Up | Direction::Down => {}
        }
    }

    /// Move the tab on screen `by` places along the strip, right when
    /// positive, stopping at either end.
    fn move_active_tab_by(&mut self, by: isize) {
        let Some(session) = &self.session else {
            return;
        };
        let Some(from) = session
            .tabs
            .iter()
            .position(|tab| tab.id == session.active_tab)
        else {
            return;
        };
        let to = from
            .saturating_add_signed(by)
            .min(session.tabs.len().saturating_sub(1));
        if to != from {
            self.send_workspace(WorkspaceCommand::MoveTab {
                tab: session.active_tab,
                to,
            });
        }
    }

    /// Give the focused pane a tab of its own, next to this one. A pane
    /// alone in its tab already has one, and the strip says so.
    fn break_pane_to_tab(&mut self, cx: &mut Context<Self>) {
        let alone = self
            .session
            .as_ref()
            .and_then(Session::active_tab)
            .is_some_and(|tab| matches!(tab.layout, mux_workspace::PaneLayout::Leaf(_)));
        if alone {
            self.say_in_strip("this pane already has the tab to itself", false, cx);
            return;
        }
        self.send_workspace(WorkspaceCommand::BreakPaneToTab);
    }

    fn finish_tab_rename(&mut self, keep: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(rename) = self.tab_rename.take() else {
            return;
        };
        let value = rename.input.read(cx).value().trim().to_owned();
        if keep && value != rename.shown {
            // The daemon wants a name, and a bare number is what reads as
            // none, so a cleared field gives back the tab's place.
            let title = if value.is_empty() {
                rename.number.to_string()
            } else {
                value
            };
            let selected = self
                .session
                .as_ref()
                .is_some_and(|session| session.active_tab == rename.tab_id);
            if !selected {
                self.send_workspace(WorkspaceCommand::SelectTab(rename.tab_id));
            }
            self.send_workspace(WorkspaceCommand::RenameTab(title));
        }
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    fn toggle_agents(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_agent_pane(window, cx);
    }

    fn submit_agent_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let draft = self.agent_input.read(cx).value().to_string();
        let draft = draft.trim();
        if draft.is_empty() {
            // Enter on an empty composer answers the question on screen: the
            // highlighted permission option, or the launcher's chosen agent.
            if let Some(index) = self
                .active_agent()
                .and_then(AgentSessionSnapshot::pending_permission)
                .map(|permission| self.permission_choice(permission))
            {
                if self.answer_agent_choice(index) {
                    cx.notify();
                }
            } else if self.active_agent().is_none()
                && self.pending_agent_prompt.is_none()
                && let Some(profile) = self.launcher_profile().cloned()
            {
                if self.launcher_profile_still_missing() {
                    self.copy_launcher_install_command(cx);
                } else {
                    self.launch_agent_profile(&profile, window, cx);
                }
            }
            return;
        }
        self.agent_note = None;
        match self.handle_agent_slash_command(draft, window, cx) {
            SlashOutcome::NotMine => {}
            SlashOutcome::Done => {
                self.agent_input.update(cx, |input, cx| {
                    input.set_value("", window, cx);
                });
                cx.notify();
                return;
            }
            SlashOutcome::Keep => {
                cx.notify();
                return;
            }
        }
        if let Some(tab_id) = self.active_tab_id() {
            self.agent_help_tabs.remove(&tab_id);
        }
        let Some(session_id) = self
            .active_agent()
            .filter(|agent| agent.status != AgentSessionStatus::Closed)
            .map(|agent| agent.id)
        else {
            if self.pending_agent_prompt.is_some() {
                // The first message is on its way; this one waits its turn.
                self.note_agent(
                    false,
                    "still starting",
                    Some("send this once it's ready".to_owned()),
                );
                cx.notify();
                return;
            }
            let Some(profile) = self.launcher_profile().cloned() else {
                self.note_agent(
                    false,
                    "no agents are turned on",
                    Some("add one in settings".to_owned()),
                );
                cx.notify();
                return;
            };
            if self.launcher_profile_still_missing() {
                // Enter does what the launcher says: copy how to install it.
                // The draft stays for once it is.
                self.copy_launcher_install_command(cx);
                return;
            }
            self.pending_agent_prompt = Some(self.agent_prompt(draft));
            self.follow_active_agent_tail();
            self.start_agent(profile, None);
            self.agent_input.update(cx, |input, cx| {
                input.set_value("", window, cx);
            });
            return;
        };
        let prompt = self.agent_prompt(draft);
        self.follow_active_agent_tail();
        self.backend.send(CommandMessage::PromptAgent {
            session_id,
            pane_id: self.active_agent_pane(),
            cwd: self.agent_file_cwd.clone(),
            prompt,
        });
        self.agent_input.update(cx, |input, cx| {
            input.set_value("", window, cx);
        });
    }

    /// What a draft sends: its text, what the other panes show when context
    /// is on, and the files it mentions.
    fn agent_prompt(&self, draft: &str) -> AgentPrompt {
        AgentPrompt {
            text: draft.to_owned(),
            context: self.agent_prompt_context().unwrap_or_default(),
            files: self
                .agent_completion
                .reference_paths(draft)
                .into_iter()
                .map(|path| mux_acp::AgentFileReference {
                    path,
                    text: String::new(),
                })
                .collect(),
        }
    }

    /// Carry out one of mux's own slash commands and answer in the
    /// composer. Anything else is the agent's own command, so it goes as
    /// typed.
    fn handle_agent_slash_command(
        &mut self,
        draft: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> SlashOutcome {
        let Some(command) = draft.strip_prefix('/') else {
            return SlashOutcome::NotMine;
        };
        let mut parts = command.split_whitespace();
        let name = parts.next().unwrap_or_default();
        if command_needs_agent(name) && self.active_agent().is_none() {
            let starts = self
                .launcher_profile()
                .map(|profile| format!("enter starts {}", agent_view::profile_title(profile)));
            self.note_agent(false, "no agent in this tab yet", starts);
            return SlashOutcome::Done;
        }
        match name {
            "new" => {
                let requested = parts.next();
                let cwd = parts.collect::<Vec<_>>().join(" ");
                return self.start_named_agent(requested, &cwd);
            }
            "next" | "prev" | "previous" => {
                if self.agents_for_active_tab().count() < 2 {
                    self.note_agent(
                        false,
                        "this is the only session here",
                        Some("/new starts another".to_owned()),
                    );
                } else {
                    self.select_relative_agent(if name == "next" { 1 } else { -1 });
                }
            }
            "use" => return self.select_agent(parts.next(), window, cx),
            "end" | "close" => {
                if let Some(agent) = self.active_agent() {
                    self.backend.send(CommandMessage::CloseAgent(agent.id));
                }
            }
            "cancel" => self.cancel_agent_command(),
            "context" => {
                let mode = match parts.next() {
                    Some("none" | "off") => AgentContextMode::None,
                    Some("tab" | "panes" | "pane" | "screen" | "on") | None => {
                        AgentContextMode::Tab
                    }
                    Some(_) => {
                        self.note_agent(true, "/context takes tab or none", None);
                        return SlashOutcome::Keep;
                    }
                };
                self.agent_context = mode;
                self.note_agent(
                    false,
                    if mode == AgentContextMode::Tab {
                        "messages include the other panes in this tab"
                    } else {
                        "messages leave the other panes out"
                    },
                    None,
                );
            }
            "effort" | "reasoning" => {
                return self.set_agent_option(
                    AgentConfigCategory::ThoughtLevel,
                    parts.next(),
                    window,
                    cx,
                );
            }
            "model" => {
                return self.set_agent_option(AgentConfigCategory::Model, parts.next(), window, cx);
            }
            "mode" => return self.set_agent_mode(parts.next(), window, cx),
            "login" => self.authenticate_agent(parts.next()),
            "allow" => return self.resolve_agent_permission(true, parts.next()),
            "deny" | "reject" => return self.resolve_agent_permission(false, parts.next()),
            "expand" | "details" => {
                self.set_agent_detail_expansion(true, parts.next() == Some("all"));
            }
            "collapse" => {
                self.set_agent_detail_expansion(false, parts.next() == Some("all"));
            }
            "help" => {
                if let Some(tab_id) = self.active_tab_id() {
                    self.agent_help_tabs.insert(tab_id);
                    self.follow_active_agent_tail();
                }
            }
            _ => return SlashOutcome::NotMine,
        }
        SlashOutcome::Done
    }

    /// Answer a slash command on the composer's hint line, in place of a
    /// toast. A problem keeps the command in the composer to be fixed.
    fn note_agent(&mut self, problem: bool, lead: impl Into<String>, rest: Option<String>) {
        if let Some(tab_id) = self.active_tab_id() {
            self.agent_note = Some(agent_view::ComposerNote {
                tab_id,
                lead: lead.into(),
                rest,
                problem,
            });
        }
    }

    /// `/new [agent] [cwd]`: the named agent, else the launcher's choice.
    fn start_named_agent(&mut self, requested: Option<&str>, cwd: &str) -> SlashOutcome {
        let profile = match requested {
            Some(query) => self
                .enabled_profiles()
                .find(|profile| agent_view::profile_answers_to(profile, query)),
            None => self.launcher_profile(),
        }
        .cloned();
        let Some(profile) = profile else {
            let handles = self
                .enabled_profiles()
                .map(agent_view::agent_handle)
                .collect::<Vec<_>>();
            if let Some(query) = requested {
                let rest = (!handles.is_empty()).then(|| format!("try {}", or_list(&handles)));
                self.note_agent(true, format!("no agent called {query}"), rest);
                return SlashOutcome::Keep;
            }
            self.note_agent(
                false,
                "no agents are turned on",
                Some("add one in settings".to_owned()),
            );
            return SlashOutcome::Done;
        };
        if self.agent_availability.get(&profile.id) == Some(&false) {
            // Look once more: it may have been installed in a shell since.
            let available = profile.spec.command_available();
            self.agent_availability
                .insert(profile.id.clone(), available);
            if !available {
                let rest = agent_view::install_command(&profile.id)
                    .map(|command| format!("{command} installs it"));
                let lead = format!("{} isn't installed", agent_view::profile_title(&profile));
                self.note_agent(true, lead, rest);
                return SlashOutcome::Keep;
            }
        }
        self.start_agent(profile, parse_cwd_override(cwd));
        SlashOutcome::Done
    }

    /// `/cancel`: stop the turn in progress, if there is one.
    fn cancel_agent_command(&mut self) {
        let Some(agent) = self.active_agent() else {
            return;
        };
        if matches!(
            agent.status,
            AgentSessionStatus::Working | AgentSessionStatus::WaitingForPermission
        ) {
            self.backend.send(CommandMessage::CancelAgent(agent.id));
        } else {
            let lead = format!(
                "{} isn't working on anything",
                agent_view::agent_short_name(agent)
            );
            self.note_agent(false, lead, None);
        }
    }

    fn set_agent_detail_expansion(&mut self, expanded: bool, all: bool) {
        let Some(agent) = self.active_agent() else {
            return;
        };
        let mut keys = agent_view::expandable_keys(agent);
        if !all {
            keys = keys.into_iter().rev().take(1).collect();
        }
        for key in keys {
            if expanded {
                self.expanded_agent_items.insert(key);
            } else {
                self.expanded_agent_items.remove(&key);
            }
        }
    }

    fn select_relative_agent(&mut self, delta: isize) {
        let agents = self
            .agents_for_active_tab()
            .map(|agent| agent.id)
            .collect::<Vec<_>>();
        if agents.is_empty() {
            return;
        }
        let selected = self.active_agent().map(|agent| agent.id);
        let index = selected
            .and_then(|selected| agents.iter().position(|agent| *agent == selected))
            .unwrap_or(0);
        let next = if delta < 0 {
            index.checked_sub(1).unwrap_or(agents.len() - 1)
        } else if delta > 0 && index + 1 == agents.len() {
            0
        } else if delta > 0 {
            index + 1
        } else {
            index
        };
        self.select_active_tab_agent(Some(agents[next]));
        self.follow_active_agent_tail();
    }

    /// `/use [n|name]`: switch session. Bare, it opens the list to choose
    /// from.
    fn select_agent(
        &mut self,
        requested: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> SlashOutcome {
        let Some(requested) = requested else {
            self.prefill_agent_draft("/use ", window, cx);
            return SlashOutcome::Keep;
        };
        let agents = self.agents_for_active_tab().collect::<Vec<_>>();
        let index = requested
            .parse::<usize>()
            .ok()
            .and_then(|index| index.checked_sub(1))
            .filter(|index| *index < agents.len())
            .or_else(|| {
                agents.iter().position(|agent| {
                    agent.name.eq_ignore_ascii_case(requested)
                        || agent_view::agent_short_name(agent).eq_ignore_ascii_case(requested)
                        || agent
                            .agent_name
                            .as_deref()
                            .is_some_and(|name| name.eq_ignore_ascii_case(requested))
                })
            });
        if let Some(index) = index {
            let session_id = agents[index].id;
            self.select_active_tab_agent(Some(session_id));
            self.follow_active_agent_tail();
            return SlashOutcome::Done;
        }
        let sessions = agents
            .iter()
            .enumerate()
            .map(|(index, agent)| format!("{} {}", index + 1, agent_view::agent_short_name(agent)))
            .collect::<Vec<_>>()
            .join(" · ");
        self.note_agent(
            true,
            format!("no session {requested} in this tab"),
            Some(format!("sessions here: {sessions}")),
        );
        SlashOutcome::Keep
    }

    fn authenticate_agent(&mut self, requested: Option<&str>) {
        let Some(agent) = self.active_agent() else {
            return;
        };
        let method = requested
            .and_then(|requested| {
                agent.auth_methods.iter().find(|method| {
                    method.id.eq_ignore_ascii_case(requested)
                        || method.name.eq_ignore_ascii_case(requested)
                })
            })
            .or_else(|| agent.auth_methods.first());
        if let Some(method) = method {
            self.backend.send(CommandMessage::AuthenticateAgent {
                session_id: agent.id,
                method_id: method.id.clone(),
            });
        } else {
            let lead = format!(
                "{} isn't asking you to sign in",
                agent_view::agent_short_name(agent)
            );
            self.note_agent(false, lead, None);
        }
    }

    fn resolve_agent_permission(&mut self, allow: bool, requested: Option<&str>) -> SlashOutcome {
        let Some(agent) = self.active_agent() else {
            return SlashOutcome::Done;
        };
        let Some(permission) = agent.pending_permission() else {
            self.note_agent(false, "nothing is waiting on you", None);
            return SlashOutcome::Done;
        };
        let always = requested.is_some_and(|value| value.eq_ignore_ascii_case("always"));
        let kind = match (allow, always) {
            (true, false) => mux_acp::PermissionKind::AllowOnce,
            (true, true) => mux_acp::PermissionKind::AllowAlways,
            (false, false) => mux_acp::PermissionKind::RejectOnce,
            (false, true) => mux_acp::PermissionKind::RejectAlways,
        };
        let Some(option) = permission.options.iter().find(|option| option.kind == kind) else {
            let offered = permission
                .options
                .iter()
                .map(|option| permission_command(option.kind).to_owned())
                .collect::<Vec<_>>();
            let lead = format!("{} didn't offer that", agent_view::agent_short_name(agent));
            let rest = (!offered.is_empty()).then(|| format!("try {}", or_list(&offered)));
            self.note_agent(true, lead, rest);
            return SlashOutcome::Keep;
        };
        self.backend.send(CommandMessage::ResolveAgentPermission {
            session_id: agent.id,
            request_id: permission.request_id.clone(),
            option_id: Some(option.id.clone()),
        });
        SlashOutcome::Done
    }

    /// `/model` and `/effort`: set the session's choice. Bare, they open the
    /// agent's choices to pick from.
    fn set_agent_option(
        &mut self,
        category: AgentConfigCategory,
        requested: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> SlashOutcome {
        let Some(agent) = self.active_agent() else {
            return SlashOutcome::Done;
        };
        let what = if category == AgentConfigCategory::Model {
            "model"
        } else {
            "effort"
        };
        let who = agent_view::agent_short_name(agent);
        let session_id = agent.id;
        let Some(option) = agent
            .config_options
            .iter()
            .find(|option| option.category == category)
            .cloned()
        else {
            self.note_agent(
                false,
                format!("{who} doesn't offer a choice of {what}"),
                None,
            );
            return SlashOutcome::Done;
        };
        let Some(requested) = requested else {
            if let AgentConfigValue::Boolean(on) = option.value {
                let lead = format!("{what} is {}", if on { "on" } else { "off" });
                self.note_agent(false, lead, Some(format!("/{what} on or off")));
                return SlashOutcome::Done;
            }
            self.prefill_agent_draft(&format!("/{what} "), window, cx);
            return SlashOutcome::Keep;
        };
        let selection = match &option.value {
            AgentConfigValue::Select { choices, .. } => choices
                .iter()
                .find(|choice| {
                    choice.id.eq_ignore_ascii_case(requested)
                        || choice.name.eq_ignore_ascii_case(requested)
                })
                .map(|choice| AgentConfigValueSelection::Choice(choice.id.clone())),
            AgentConfigValue::Boolean(_) => match requested {
                "on" | "true" | "1" => Some(AgentConfigValueSelection::Boolean(true)),
                "off" | "false" | "0" => Some(AgentConfigValueSelection::Boolean(false)),
                _ => None,
            },
        };
        if let Some(value) = selection {
            self.backend.send(CommandMessage::SetAgentConfig {
                session_id,
                config_id: option.id.clone(),
                value,
            });
            return SlashOutcome::Done;
        }
        let choices = match &option.value {
            AgentConfigValue::Select { choices, .. } => choices
                .iter()
                .take(3)
                .map(|choice| choice.id.clone())
                .collect::<Vec<_>>(),
            AgentConfigValue::Boolean(_) => vec!["on".to_owned(), "off".to_owned()],
        };
        self.note_agent(
            true,
            format!("{who} has no {what} {requested}"),
            Some(format!("try {}", or_list(&choices))),
        );
        SlashOutcome::Keep
    }

    /// `/mode`: switch the session's mode. Bare, it opens the modes to pick
    /// from.
    fn set_agent_mode(
        &mut self,
        requested: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> SlashOutcome {
        let Some(agent) = self.active_agent() else {
            return SlashOutcome::Done;
        };
        let who = agent_view::agent_short_name(agent);
        if agent.modes.is_empty() {
            self.note_agent(false, format!("{who} has no modes to switch"), None);
            return SlashOutcome::Done;
        }
        let Some(requested) = requested else {
            self.prefill_agent_draft("/mode ", window, cx);
            return SlashOutcome::Keep;
        };
        if let Some(mode) = agent.modes.iter().find(|mode| {
            mode.id.eq_ignore_ascii_case(requested) || mode.name.eq_ignore_ascii_case(requested)
        }) {
            self.backend.send(CommandMessage::SetAgentMode {
                session_id: agent.id,
                mode_id: mode.id.clone(),
            });
            return SlashOutcome::Done;
        }
        let modes = agent
            .modes
            .iter()
            .take(4)
            .map(|mode| mode.id.clone())
            .collect::<Vec<_>>();
        self.note_agent(
            true,
            format!("{who} has no mode {requested}"),
            Some(format!("try {}", or_list(&modes))),
        );
        SlashOutcome::Keep
    }

    fn enabled_profiles(&self) -> impl Iterator<Item = &AgentProfile> {
        self.profiles
            .iter()
            .filter(|profile| self.settings.agent_enabled(&profile.id))
    }

    /// The agent typing goes to when none runs in this tab: the one last
    /// started (here first), else the first one installed.
    fn default_agent_profile(&self) -> Option<&AgentProfile> {
        let tab_id = self.active_tab_id();
        self.agents
            .iter()
            .max_by_key(|agent| (agent.tab_id == tab_id, agent.started_at))
            .and_then(|agent| {
                self.enabled_profiles()
                    .find(|profile| profile.spec.name == agent.name)
            })
            .or_else(|| {
                self.enabled_profiles()
                    .find(|profile| self.agent_availability.get(&profile.id) == Some(&true))
            })
            .or_else(|| self.enabled_profiles().next())
    }

    /// The launcher's current choice: what enter starts.
    fn launcher_profile(&self) -> Option<&AgentProfile> {
        self.launcher_choice
            .as_deref()
            .and_then(|id| self.enabled_profiles().find(|profile| profile.id == id))
            .or_else(|| self.default_agent_profile())
    }

    fn move_launcher_choice(&mut self, delta: isize) {
        let ids = self
            .enabled_profiles()
            .map(|profile| profile.id.clone())
            .collect::<Vec<_>>();
        if ids.is_empty() {
            return;
        }
        let current = self
            .launcher_profile()
            .and_then(|profile| ids.iter().position(|id| *id == profile.id))
            .unwrap_or_default();
        let next = wrapping_step(current, delta, ids.len());
        self.launcher_choice = Some(ids[next].clone());
        self.launcher_copied = None;
    }

    /// Whether the launcher's choice is known not to be installed here.
    fn launcher_profile_missing(&self) -> bool {
        self.launcher_profile()
            .is_some_and(|profile| self.agent_availability.get(&profile.id) == Some(&false))
    }

    /// Whether the launcher's choice is still missing after one more look: it
    /// may have been installed in a shell since. The login shell's PATH was
    /// learned by the first look, so this is a few file checks, quick enough
    /// for a keypress.
    fn launcher_profile_still_missing(&mut self) -> bool {
        if !self.launcher_profile_missing() {
            return false;
        }
        let Some(profile) = self.launcher_profile().cloned() else {
            return false;
        };
        let available = profile.spec.command_available();
        self.agent_availability.insert(profile.id, available);
        !available
    }

    /// Look again, off the UI thread, for agents last seen missing, so the
    /// launcher catches up with whatever was installed in the meantime.
    fn recheck_missing_agents(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.launcher_copied = None;
        let missing = self
            .profiles
            .iter()
            .filter(|profile| self.agent_availability.get(&profile.id) == Some(&false))
            .cloned()
            .collect::<Vec<_>>();
        if !missing.is_empty() {
            Self::check_agent_availability(&missing, window, cx);
        }
    }

    /// Put the command that installs the launcher's choice on the clipboard,
    /// ready to paste into the shell behind ⌃a.
    fn copy_launcher_install_command(&mut self, cx: &mut Context<Self>) {
        let Some(profile) = self.launcher_profile() else {
            return;
        };
        let id = profile.id.clone();
        let Some(command) = agent_view::install_command(&id) else {
            return;
        };
        if let Some(clipboard) = &mut self.clipboard
            && clipboard.set_text(command).is_ok()
        {
            self.launcher_copied = Some(id);
            cx.notify();
        }
    }

    /// Move the highlight of whatever the empty composer is choosing: a
    /// permission card's option, or the launcher's agent.
    fn move_agent_choice(&mut self, delta: isize) -> bool {
        if self.move_permission_choice(delta) {
            return true;
        }
        if self.active_agent().is_none() {
            self.move_launcher_choice(delta);
            return true;
        }
        false
    }

    fn launch_agent_profile(
        &mut self,
        profile: &AgentProfile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.launcher_choice = Some(profile.id.clone());
        self.follow_active_agent_tail();
        self.start_agent(profile.clone(), None);
        self.focus_agent_composer(window);
        cx.notify();
    }

    fn prefill_agent_draft(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let value = text.to_owned();
        let position = input_position_at(&value, value.len());
        self.agent_input.update(cx, |input, cx| {
            input.set_value(value, window, cx);
            input.set_cursor_position(position, window, cx);
        });
        if let Some(tab_id) = self.active_tab_id() {
            self.agent_drafts.insert(tab_id, text.to_owned());
        }
        self.refresh_agent_completion_menu(cx);
        self.focus_agent_composer(window);
        cx.notify();
    }

    /// Step the session's mode on, the way ⇧tab does in the agents' own CLIs.
    fn cycle_agent_mode(&self) {
        let Some(agent) = self.active_agent() else {
            return;
        };
        if agent.modes.len() < 2 {
            return;
        }
        let current = agent
            .current_mode
            .as_deref()
            .and_then(|current| agent.modes.iter().position(|mode| mode.id == current))
            .unwrap_or_default();
        let next = &agent.modes[(current + 1) % agent.modes.len()];
        self.backend.send(CommandMessage::SetAgentMode {
            session_id: agent.id,
            mode_id: next.id.clone(),
        });
    }

    /// The option enter answers a pending permission with.
    fn permission_choice(&self, permission: &mux_acp::AgentPermission) -> usize {
        match &self.permission_choice {
            Some((request, index)) if *request == permission.request_id => *index,
            _ => agent_view::default_choice(permission),
        }
    }

    /// Move the permission card's highlight. False when nothing is asking.
    fn move_permission_choice(&mut self, delta: isize) -> bool {
        let Some(permission) = self
            .active_agent()
            .and_then(AgentSessionSnapshot::pending_permission)
        else {
            return false;
        };
        let count = permission.options.len().min(4);
        if count == 0 {
            return false;
        }
        let current = self.permission_choice(permission);
        let next = wrapping_step(current, delta, count);
        self.permission_choice = Some((permission.request_id.clone(), next));
        true
    }

    fn sync_agent_placeholder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let placeholder =
            agent_view::composer_placeholder(self.active_agent(), self.launcher_profile());
        if self.agent_placeholder != placeholder {
            self.agent_placeholder.clone_from(&placeholder);
            self.agent_input.update(cx, |input, cx| {
                input.set_placeholder(placeholder, window, cx);
            });
        }
    }

    /// Answer what the pane is asking with the option at `index`: a pending
    /// permission, or a sign-in. False when nothing is asking.
    fn answer_agent_choice(&self, index: usize) -> bool {
        let Some(agent) = self.active_agent() else {
            return false;
        };
        if let Some(permission) = agent.pending_permission() {
            let Some(option) = permission.options.get(index) else {
                return false;
            };
            self.backend.send(CommandMessage::ResolveAgentPermission {
                session_id: agent.id,
                request_id: permission.request_id.clone(),
                option_id: Some(option.id.clone()),
            });
            return true;
        }
        if agent.status == AgentSessionStatus::WaitingForAuthentication {
            let Some(method) = agent.auth_methods.get(index) else {
                return false;
            };
            self.backend.send(CommandMessage::AuthenticateAgent {
                session_id: agent.id,
                method_id: method.id.clone(),
            });
            return true;
        }
        false
    }

    fn agent_command_arguments(&self) -> Vec<AgentCommandArgument> {
        let mut arguments = self
            .enabled_profiles()
            .map(|profile| AgentCommandArgument {
                command: "new".to_owned(),
                value: agent_view::agent_handle(profile),
                detail: "Agent".to_owned(),
                description: agent_view::profile_title(profile),
                current: false,
            })
            .collect::<Vec<_>>();
        arguments.extend(
            [
                ("tab", AgentContextMode::Tab),
                ("none", AgentContextMode::None),
            ]
            .into_iter()
            .map(|(value, mode)| AgentCommandArgument {
                command: "context".to_owned(),
                value: value.to_owned(),
                detail: "Context".to_owned(),
                description: if mode == AgentContextMode::Tab {
                    "Attach terminal context from the other panes in this tab"
                } else {
                    "Do not attach terminal context"
                }
                .to_owned(),
                current: self.agent_context == mode,
            }),
        );
        let active_id = self.active_agent().map(|agent| agent.id);
        arguments.extend(
            self.agents_for_active_tab()
                .enumerate()
                .map(|(index, agent)| AgentCommandArgument {
                    command: "use".to_owned(),
                    value: (index + 1).to_string(),
                    detail: "Session".to_owned(),
                    description: agent
                        .agent_name
                        .clone()
                        .unwrap_or_else(|| agent.name.clone()),
                    current: Some(agent.id) == active_id,
                }),
        );
        if let Some(agent) = self.active_agent() {
            arguments.extend(agent.modes.iter().map(|mode| {
                AgentCommandArgument {
                    command: "mode".to_owned(),
                    value: mode.id.clone(),
                    detail: "Mode".to_owned(),
                    description: mode
                        .description
                        .clone()
                        .unwrap_or_else(|| mode.name.clone()),
                    current: agent.current_mode.as_deref() == Some(mode.id.as_str()),
                }
            }));
            for option in &agent.config_options {
                let command = match option.category {
                    AgentConfigCategory::Model => "model",
                    AgentConfigCategory::ThoughtLevel => "effort",
                    AgentConfigCategory::Mode
                    | AgentConfigCategory::ModelConfig
                    | AgentConfigCategory::Other => continue,
                };
                let AgentConfigValue::Select { current, choices } = &option.value else {
                    continue;
                };
                arguments.extend(choices.iter().map(|choice| {
                    AgentCommandArgument {
                        command: command.to_owned(),
                        value: choice.id.clone(),
                        detail: option.name.clone(),
                        description: choice
                            .description
                            .clone()
                            .unwrap_or_else(|| choice.name.clone()),
                        current: choice.id == *current,
                    }
                }));
            }
            arguments.extend(agent.auth_methods.iter().map(|method| {
                AgentCommandArgument {
                    command: "login".to_owned(),
                    value: method.id.clone(),
                    detail: "Auth".to_owned(),
                    description: method
                        .description
                        .clone()
                        .unwrap_or_else(|| method.name.clone()),
                    current: false,
                }
            }));
        }
        arguments
    }

    fn start_agent(&self, profile: AgentProfile, cwd_override: Option<PathBuf>) {
        if let Some(pane_id) = self.focused_pane_id() {
            self.backend.send(CommandMessage::StartAgent {
                spec: profile.spec,
                pane_id,
                cwd_override,
            });
        }
    }

    fn agent_prompt_context(&self) -> Result<Vec<AgentContext>> {
        if self.agent_context == AgentContextMode::None {
            return Ok(Vec::new());
        }
        let tab = self
            .session
            .as_ref()
            .and_then(Session::active_tab)
            .ok_or_else(|| anyhow!("No active tab is available"))?;
        let agent_pane = self.agent_panes.get(&tab.id).copied();
        let mut pane_ids = Vec::new();
        tab.layout.pane_ids(&mut pane_ids);
        let pane_ids = pane_ids
            .into_iter()
            .filter(|pane_id| Some(*pane_id) != agent_pane)
            .collect::<Vec<_>>();
        let pane_count = pane_ids.len();
        Ok(pane_ids
            .into_iter()
            .enumerate()
            .filter_map(|(index, pane_id)| {
                self.panes.get(&pane_id).map(|pane| AgentContext {
                    kind: AgentContextKind::TerminalViewport,
                    pane_id,
                    label: format!("terminal pane {} of {pane_count} in active tab", index + 1),
                    text: terminal_frame_text(&pane.frame),
                })
            })
            .collect())
    }

    fn selection_pointer(
        &self,
        rect: layout::Rect,
        frame: &RenderFrame,
        position: gpui::Point<gpui::Pixels>,
    ) -> SelectionPointer {
        let x = f32::from(position.x);
        let y = f32::from(position.y);
        let padding =
            self.metrics
                .balanced_padding(rect.width, rect.height, frame.cols, frame.rows);
        let grid_x = x - rect.x - padding.left;
        let grid_y = y - rect.y - padding.top;
        let max_column = frame.cols.saturating_sub(1);
        let max_row = frame.rows.saturating_sub(1);
        let clamped_point = TerminalPoint {
            column: (grid_x / self.metrics.cell_width)
                .floor()
                .clamp(0.0, f32::from(max_column)) as u16,
            row: (grid_y / self.metrics.cell_height)
                .floor()
                .clamp(0.0, f32::from(max_row)) as u16,
        };
        let inside = grid_x >= 0.0
            && grid_y >= 0.0
            && grid_x < self.metrics.cell_width * f32::from(frame.cols)
            && grid_y < self.metrics.cell_height * f32::from(frame.rows);
        SelectionPointer {
            point: inside.then_some(clamped_point),
            clamped_point,
            position: TerminalSurfacePosition {
                x: f64::from(x - rect.x),
                y: f64::from(y - rect.y),
            },
            geometry: TerminalSelectionGeometry {
                columns: u32::from(frame.cols),
                cell_width: self.metrics.cell_width.round().max(1.0) as u32,
                padding_left: padding.left.round().max(0.0) as u32,
                screen_height: rect.height.round().max(1.0) as u32,
            },
        }
    }

    fn apply_selection_gesture(
        &mut self,
        pane_id: PaneId,
        event: TerminalSelectionGestureEvent,
    ) -> Result<()> {
        let pane = self
            .panes
            .get_mut(&pane_id)
            .ok_or_else(|| anyhow!("selection pane is unavailable"))?;
        let status = pane.with_engine(|engine| engine.selection_gesture(event))?;
        pane.publish_frame()?;
        self.selected_pane = status.has_selection.then_some(pane_id);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn report_mouse_event(
        &mut self,
        pane_id: PaneId,
        rect: layout::Rect,
        position: gpui::Point<gpui::Pixels>,
        action: TerminalMouseAction,
        button: Option<TerminalMouseButton>,
        modifiers: gpui::Modifiers,
        any_button_pressed: bool,
    ) -> bool {
        let Some(frame) = self.panes.get(&pane_id).map(|pane| Rc::clone(&pane.frame)) else {
            return false;
        };
        let padding =
            self.metrics
                .balanced_padding(rect.width, rect.height, frame.cols, frame.rows);
        let event = TerminalMouseEvent {
            action,
            button,
            modifiers: terminal_modifiers(modifiers),
            x: f32::from(position.x) - rect.x,
            y: f32::from(position.y) - rect.y,
            geometry: TerminalMouseGeometry {
                screen_width: rect.width.round().max(1.0) as u32,
                screen_height: rect.height.round().max(1.0) as u32,
                cell_width: self.metrics.cell_width.round().max(1.0) as u32,
                cell_height: self.metrics.cell_height.round().max(1.0) as u32,
                padding_top: padding.top.round().max(0.0) as u32,
                padding_bottom: padding.bottom.round().max(0.0) as u32,
                padding_right: padding.right.round().max(0.0) as u32,
                padding_left: padding.left.round().max(0.0) as u32,
            },
            any_button_pressed,
        };
        let bytes = self
            .panes
            .get_mut(&pane_id)
            .and_then(|pane| pane.with_engine(|engine| engine.encode_mouse(&event)).ok())
            .unwrap_or_default();
        if bytes.is_empty() {
            false
        } else {
            self.backend.send(CommandMessage::Write { pane_id, bytes });
            true
        }
    }

    fn pointer_down(&mut self, pane_id: PaneId, rect: layout::Rect, event: &gpui::MouseDownEvent) {
        let had_keys = self.terminal_input_pane_id() == Some(pane_id);
        self.request_pane_focus(pane_id);
        let button = terminal_mouse_button(event.button);
        if !event.modifiers.shift
            && self.report_mouse_event(
                pane_id,
                rect,
                event.position,
                TerminalMouseAction::Press,
                Some(button),
                event.modifiers,
                true,
            )
        {
            self.mouse_reporting = Some(TerminalPointerCapture { pane_id, rect });
            self.selection_drag = None;
            return;
        }
        match event.button {
            gpui::MouseButton::Left if self.extend_selection(pane_id, rect, event) => {}
            gpui::MouseButton::Left => {
                self.begin_cursor_click(pane_id, rect, event, had_keys);
                self.begin_selection(pane_id, rect, event);
            }
            gpui::MouseButton::Right => self.open_pane_menu(pane_id, rect, event.position),
            _ => {}
        }
    }

    fn pointer_move(&mut self, event: &gpui::MouseMoveEvent) -> bool {
        if event.pressed_button.is_none() && self.end_missed_release(event) {
            return true;
        }
        if self.drag_seam(event) || self.drag_scroll_thumb(event.position) {
            return true;
        }
        if let Some(capture) = self.mouse_reporting {
            let _ = self.report_mouse_event(
                capture.pane_id,
                capture.rect,
                event.position,
                TerminalMouseAction::Motion,
                event.pressed_button.map(terminal_mouse_button),
                event.modifiers,
                event.pressed_button.is_some(),
            );
            return true;
        }
        let Some(capture) = self.selection_drag else {
            return false;
        };
        self.follow_cursor_click(event.position);
        self.drag_selection(capture, event);
        true
    }

    /// A drag holds the pointer until its button comes up. If that release
    /// never arrives, as when the window loses the pointer part-way through,
    /// the hold would swallow every later move and no new drag could start.
    /// A move with no button down means the release was missed: end
    /// whatever was held, as the release would have. Returns whether
    /// anything was.
    fn end_missed_release(&mut self, event: &gpui::MouseMoveEvent) -> bool {
        let mut ended = self.end_seam_drag() | self.release_scroll_thumb();
        if let Some(capture) = self.mouse_reporting.take() {
            let _ = self.report_mouse_event(
                capture.pane_id,
                capture.rect,
                event.position,
                TerminalMouseAction::Release,
                Some(TerminalMouseButton::Left),
                event.modifiers,
                false,
            );
            ended = true;
        }
        if let Some(capture) = self.selection_drag.take() {
            let _ = self.apply_selection_gesture(
                capture.pane_id,
                TerminalSelectionGestureEvent::Release { point: None },
            );
            ended = true;
        }
        ended
    }

    fn pointer_hover(
        &mut self,
        pane_id: PaneId,
        rect: layout::Rect,
        event: &gpui::MouseMoveEvent,
    ) -> bool {
        if self.mouse_reporting.is_some()
            || self.selection_drag.is_some()
            || self.seam_dragging()
            || self.thumb_drag.is_some()
            || event.modifiers.shift
        {
            return false;
        }
        self.report_mouse_event(
            pane_id,
            rect,
            event.position,
            TerminalMouseAction::Motion,
            event.pressed_button.map(terminal_mouse_button),
            event.modifiers,
            event.pressed_button.is_some(),
        )
    }

    fn pointer_up(&mut self, event: &gpui::MouseUpEvent) -> bool {
        if event.button == gpui::MouseButton::Left
            && (self.end_seam_drag() || self.release_scroll_thumb())
        {
            return true;
        }
        if let Some(capture) = self.mouse_reporting.take() {
            let _ = self.report_mouse_event(
                capture.pane_id,
                capture.rect,
                event.position,
                TerminalMouseAction::Release,
                Some(terminal_mouse_button(event.button)),
                event.modifiers,
                false,
            );
            return true;
        }
        if event.button == gpui::MouseButton::Left
            && let Some(capture) = self.selection_drag.take()
        {
            self.end_selection(capture, event);
            self.finish_cursor_click();
            return true;
        }
        false
    }

    fn begin_selection(
        &mut self,
        pane_id: PaneId,
        rect: layout::Rect,
        event: &gpui::MouseDownEvent,
    ) {
        if self.selected_pane != Some(pane_id)
            && let Some(previous) = self.selected_pane.take()
            && let Some(pane) = self.panes.get_mut(&previous)
        {
            let _ = pane.with_engine(|engine| engine.set_selection(None));
            let _ = pane.publish_frame();
        }
        let Some(frame) = self.panes.get(&pane_id).map(|pane| Rc::clone(&pane.frame)) else {
            return;
        };
        let pointer = self.selection_pointer(rect, &frame, event.position);
        let Some(point) = pointer.point else {
            return;
        };
        let time_ns = Instant::now()
            .duration_since(self.selection_clock_origin)
            .as_nanos()
            .min(u128::from(u64::MAX)) as u64;
        if self
            .apply_selection_gesture(
                pane_id,
                TerminalSelectionGestureEvent::Press {
                    point,
                    position: pointer.position,
                    time_ns,
                    repeat_distance: f64::from(self.metrics.cell_width),
                    repeat_interval_ns: 500_000_000,
                },
            )
            .is_ok()
        {
            self.selection_drag = Some(TerminalPointerCapture { pane_id, rect });
        }
    }

    fn drag_selection(&mut self, capture: TerminalPointerCapture, event: &gpui::MouseMoveEvent) {
        if !event.dragging() {
            return;
        }
        let TerminalPointerCapture { pane_id, rect } = capture;
        let Some(frame) = self.panes.get(&pane_id).map(|pane| Rc::clone(&pane.frame)) else {
            return;
        };
        let pointer = self.selection_pointer(rect, &frame, event.position);
        let _ = self.apply_selection_gesture(
            pane_id,
            TerminalSelectionGestureEvent::Drag {
                point: pointer.clamped_point,
                position: pointer.position,
                rectangular: event.modifiers.alt,
                geometry: pointer.geometry,
            },
        );
        self.note_selection_edge(event.position, event.modifiers.alt);
    }

    fn end_selection(&mut self, capture: TerminalPointerCapture, event: &gpui::MouseUpEvent) {
        let TerminalPointerCapture { pane_id, rect } = capture;
        let point = self.panes.get(&pane_id).and_then(|pane| {
            self.selection_pointer(rect, &pane.frame, event.position)
                .point
        });
        let _ =
            self.apply_selection_gesture(pane_id, TerminalSelectionGestureEvent::Release { point });
    }

    fn scroll_pane(
        &mut self,
        pane_id: PaneId,
        rect: layout::Rect,
        event: &gpui::ScrollWheelEvent,
    ) -> bool {
        let (delta_rows, reset_fraction) = match event.delta {
            gpui::ScrollDelta::Lines(delta) => (-delta.y * 3.0, true),
            gpui::ScrollDelta::Pixels(delta) => (
                -f32::from(delta.y) / self.metrics.cell_height,
                matches!(event.touch_phase, gpui::TouchPhase::Started),
            ),
        };
        let rows = self
            .pane_scrolls
            .entry(pane_id)
            .or_default()
            .accumulate(delta_rows, reset_fraction);
        if rows == 0 {
            return false;
        }
        let wheel_button = if rows < 0 {
            TerminalMouseButton::Four
        } else {
            TerminalMouseButton::Five
        };
        if !event.modifiers.shift {
            let mut reported = false;
            for _ in 0..rows.unsigned_abs() {
                reported |= self.report_mouse_event(
                    pane_id,
                    rect,
                    event.position,
                    TerminalMouseAction::Press,
                    Some(wheel_button),
                    event.modifiers,
                    false,
                );
            }
            if reported {
                return false;
            }
        }

        let Some(pane) = self.panes.get_mut(&pane_id) else {
            self.pane_scrolls.remove(&pane_id);
            return false;
        };
        if let Err(error) =
            pane.with_engine(|engine| engine.scroll_viewport(TerminalViewportScroll::Delta(rows)))
        {
            error!(pane_id = %pane_id, %error, "could not scroll terminal viewport");
            return false;
        }
        if let Err(error) = pane.publish_frame() {
            error!(pane_id = %pane_id, %error, "could not render scrolled terminal viewport");
            return false;
        }
        true
    }

    fn sync_terminal_sizes(&mut self, width: f32, height: f32) -> layout::WorkspaceGeometry {
        // Only what sits in a head row keeps one: an agent, or the find bar.
        let agent_pane = self.active_agent_pane();
        let find_pane = self.find.as_ref().map(|find| find.pane_id);
        let headed = |pane_id| Some(pane_id) == agent_pane || Some(pane_id) == find_pane;
        let Some(session) = &self.session else {
            return layout::WorkspaceGeometry::default();
        };
        let geometry = match self.fleet_layout(width, height) {
            // The fleet's view shows one pane, the chosen agent's, which
            // takes the view's size once it has been chosen a moment.
            Some(fleet) => {
                let geometry = layout::WorkspaceGeometry {
                    panes: fleet.pane.into_iter().collect(),
                    seams: Vec::new(),
                };
                self.publish_fleet_pane();
                self.publish_fleet_wall(&fleet);
                if !self.fleet_pane_settled() {
                    return geometry;
                }
                geometry
            }
            None => layout::calculate(session, width, height, headed),
        };
        let sizes = terminal_sizes_for_geometry(&geometry, self.metrics);
        for (pane_id, size) in sizes {
            if self.sent_sizes.get(&pane_id) != Some(&size) {
                let Some(replica) = self.panes.get_mut(&pane_id) else {
                    continue;
                };
                let resized = replica.with_engine(|engine| engine.resize(size));
                if let Err(error) = resized {
                    error!(%pane_id, %error, "could not resize terminal replica");
                    continue;
                }
                if let Err(error) = replica.publish_frame() {
                    error!(%pane_id, %error, "could not render resized terminal replica");
                    continue;
                }
                // A pane's first size is its birth, not a resize.
                if self.sent_sizes.insert(pane_id, size).is_some() {
                    self.size_readout_pending = true;
                }
                self.backend.send(CommandMessage::Resize { pane_id, size });
            }
        }
        geometry
    }

    /// State that follows from what this frame shows: a size that changed
    /// is read out, and a call from the pane in front has been seen.
    fn settle_frame_state(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.size_readout_pending) {
            self.show_size_readout(cx);
        }
        self.clear_seen_pane_call(window);
        self.mark_fleet_seen(window);
        self.release_hidden_images(window);
    }

    /// Show the focused pane's size for a moment, as a window or split
    /// settles; each change restarts the moment.
    fn show_size_readout(&mut self, cx: &mut Context<Self>) {
        self.size_readout = true;
        self.size_readout_serial += 1;
        let serial = self.size_readout_serial;
        cx.spawn(async move |entity, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1600))
                .await;
            let _ = entity.update(cx, |this, cx| {
                if this.size_readout_serial == serial {
                    this.size_readout = false;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// What a tab is called: the name someone gave it, or else what its
    /// focused pane is showing. A bare number says nothing the tab's position
    /// does not already say, so a numeric default is never shown as a name.
    fn tab_label(&self, tab: &mux_workspace::Tab) -> String {
        let title = tab.title.trim();
        if !title.is_empty() && title.parse::<u64>().is_err() {
            return chrome::truncate_chars(title, 24);
        }
        if let Some(name) = self.pane_name(tab.focused_pane) {
            return chrome::truncate_chars(name, 24);
        }
        let pane = self.panes.get(&tab.focused_pane);
        if let Some(program) = pane.and_then(PaneReplica::untitled_program) {
            return chrome::truncate_chars(program, 24);
        }
        pane.and_then(|pane| pane.title.title())
            .map_or_else(|| "shell".to_owned(), chrome::tab_label)
    }

    /// A tab's name as its tooltip gives it: the chip's short name, then
    /// in full what its focused pane's head says, when that says more.
    fn tab_tooltip_name(&self, tab: &mux_workspace::Tab, label: &str) -> String {
        self.panes
            .get(&tab.focused_pane)
            .and_then(PaneReplica::head_title)
            .filter(|full| full != label)
            .map_or_else(|| label.to_owned(), |full| format!("{label} — {full}"))
    }

    /// One tab in gofer's strip voice: an ink dot, then the name. The active
    /// tab is lifted onto a wash and set bold; the rest stay quiet until
    /// hovered. Jump numbers only appear while tab mode is listening for them.
    #[allow(clippy::too_many_lines)]
    fn render_tab_chip(
        &self,
        position: usize,
        tab: &mux_workspace::Tab,
        active: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let tab_id = tab.id;
        let tab_mode = self.mode == InputMode::Tab;
        let ink = self.tab_ink(tab_id);
        let label = self.tab_label(tab);
        let activity = agent_tab_activity(
            self.agents
                .iter()
                .filter(|agent| agent.tab_id == Some(tab_id))
                .map(|agent| agent.status),
        );
        let group = SharedString::from(format!("tab-chip-{tab_id}"));
        let unseen = self
            .agents
            .iter()
            .any(|agent| agent.tab_id == Some(tab_id) && self.agent_unseen.contains(&agent.id));
        // The tab on screen shows its panes' calls in their own heads.
        let call = self.tab_call(tab).filter(|_| !active);
        let named = self.tab_tooltip_name(tab, &label);
        // You are looking at the tab on screen, so only one out of sight
        // says what it runs.
        let running = self
            .tab_running_program(tab)
            .filter(|_| !active)
            .map(str::to_owned);
        let tooltip: SharedString = match (activity, call, &running) {
            (_, Some(call), _) => format!("{named} · {}", pane_calls::call_words(call)),
            (Some(AgentTabActivity::Idle), None, _) if unseen => {
                format!("{named} · agent finished")
            }
            (Some(activity), None, _) => {
                format!("{named} · {}", agent_tab_activity_label(activity))
            }
            (None, None, Some(program)) => format!("{named} · running {program}"),
            (None, None, None) => named,
        }
        .into();
        let chip = h_flex()
            .id(SharedString::from(format!("tab-{tab_id}")))
            .group(group.clone())
            .flex_none()
            .h(px(26.0))
            .px(px(10.0))
            .gap(px(8.0))
            .items_center()
            .rounded(px(6.0))
            .cursor_pointer()
            // A menu open by the chip keeps its tooltip from covering it.
            .when(self.pane_menu.is_none(), |chip| {
                chip.tooltip(move |_, cx| strip_tooltip(tooltip.clone(), None, cx))
            })
            .on_click(
                cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                    // A second click on the tab, now on screen, names it.
                    if event.click_count() == 2 && active {
                        this.open_rename_tab(window, cx);
                    } else {
                        this.leave_fleet_for_tab(window, cx);
                        this.send_workspace(WorkspaceCommand::SelectTab(tab_id));
                    }
                }),
            );
        let chip = Self::with_chip_pane_drop(chip, tab_id, active, cx);
        let mut chip = Self::with_tab_drag(chip, tab_id, position, label.clone(), ink, cx);
        // Tab mode names each tab's key beside it.
        if let Some(number) = (position < 9 && tab_mode).then_some(position + 1) {
            chip = chip.child(kbd(
                number.to_string(),
                if active { ink.color() } else { color(TEXT) },
            ));
        }
        // The tab's ink dot carries its agent's state: it breathes while an
        // agent works, turns peach when one needs you (or a pane rang), and
        // sage when one has finished out of sight. A program running in a tab
        // out of sight is told by the ground around its chip instead.
        let news = self.tab_call_is_news(tab);
        let dot = match activity {
            Some(AgentTabActivity::Attention) => color(SIGNAL),
            _ if !active && self.fleet_waits_in_tab(tab_id) => color(SIGNAL),
            _ if call.is_some() => Self::call_color(news, ink),
            Some(AgentTabActivity::Working) => ink.color().opacity(self.agent_pulse_level()),
            _ if unseen => color(SAGE),
            _ if active => ink.color(),
            _ => ink.color().opacity(0.72),
        };
        chip = Self::with_tab_close(chip, tab_id, dot, &group, cx);
        chip = chip.child(self.render_tab_label(tab_id, label, active, group, cx));
        // Said in words as well, since a peach-inked tab's dot is peach
        // anyway: what its agent or a pane of it wants.
        let wants = if activity == Some(AgentTabActivity::Attention)
            || (!active && self.fleet_waits_in_tab(tab_id))
        {
            Some(("needs you".to_owned(), color(SIGNAL)))
        } else {
            call.map(|call| {
                (
                    chrome::truncate_chars(pane_calls::call_words(call), 18),
                    Self::call_color(news, ink),
                )
            })
        };
        if let Some((wants, tone)) = wants {
            chip = chip.child(div().flex_none().text_color(tone).child(wants));
        }
        chip = chip
            .children(self.render_tab_listening_ports(tab, cx))
            .relative()
            .children(self.render_chip_progress(tab, active));
        if active {
            chip.bg(wash(0.10))
        } else {
            chip.hover(|style| style.bg(wash(0.05)))
                .active(|style| style.bg(wash(0.10)))
        }
    }

    fn render_tab_listening_ports(
        &self,
        tab: &mux_workspace::Tab,
        cx: &mut Context<Self>,
    ) -> Vec<gpui::AnyElement> {
        if !self.active_host.is_remote_native() {
            return Vec::new();
        }
        let tab_id = tab.id;
        let mut pane_ids = Vec::new();
        tab.layout.pane_ids(&mut pane_ids);
        let mut tab_ports = self
            .listening_ports
            .iter()
            .filter(|port| {
                port.pane_id
                    .is_some_and(|pane_id| pane_ids.contains(&pane_id))
            })
            .map(|port| port.port)
            .collect::<Vec<_>>();
        tab_ports.sort_unstable();
        tab_ports.dedup();
        tab_ports
            .into_iter()
            .take(2)
            .map(|port| {
                let forwarded = self
                    .forwarded_ports
                    .iter()
                    .any(|fwd| fwd.remote_port == port);
                div()
                    .id(SharedString::from(format!("tab-port-{tab_id}-{port}")))
                    .flex_none()
                    .px(px(4.0))
                    .rounded(px(4.0))
                    .bg(if forwarded {
                        color(SAGE).opacity(0.18)
                    } else {
                        wash(0.06)
                    })
                    .text_size(px(11.0))
                    .text_color(color(if forwarded { SAGE } else { MUTED_TEXT }))
                    .hover(|style| style.bg(wash(0.14)).text_color(color(TEXT)))
                    .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, _, _| {
                        this.backend.send(CommandMessage::ForwardPort {
                            remote_port: port,
                            open_url: Some(format!("http://localhost:{port}")),
                        });
                    }))
                    .child(format!(":{port}"))
                    .into_any_element()
            })
            .collect()
    }

    /// The tab's name in its chip, or the field naming it.
    fn render_tab_label(
        &self,
        tab_id: TabId,
        label: String,
        active: bool,
        group: SharedString,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        if let Some(rename) = self
            .tab_rename
            .as_ref()
            .filter(|rename| rename.tab_id == tab_id)
        {
            return Self::render_tab_rename_field(rename, cx).into_any_element();
        }
        div()
            .min_w_0()
            .max_w(px(200.0))
            .truncate()
            .font_weight(if active {
                FontWeight::BOLD
            } else {
                FontWeight::NORMAL
            })
            .text_color(color(if active { TEXT } else { MUTED_TEXT }))
            .group_hover(group, |style| style.text_color(color(TEXT)))
            .child(label)
            .into_any_element()
    }

    /// The tab's dot, which turns into a close mark while the pointer is
    /// over the chip, as a Safari tab's icon does; a middle click on the
    /// chip closes it too. Closing a tab with something running asks first,
    /// as closing a pane does.
    fn with_tab_close(
        chip: gpui::Stateful<gpui::Div>,
        tab_id: TabId,
        dot: Hsla,
        group: &SharedString,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let mark = div().size(px(6.0)).rounded_full().bg(dot);
        let close = div()
            .id(SharedString::from(format!("tab-close-{tab_id}")))
            .relative()
            .flex_none()
            .size(px(14.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(3.0))
            .hover(|style| style.bg(wash(0.12)))
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.request_close(CloseTarget::Tab(tab_id));
                cx.notify();
            }))
            .child(mark.group_hover(group.clone(), |style| style.opacity(0.0)))
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(12.0))
                    .line_height(px(12.0))
                    .text_color(color(MUTED_TEXT))
                    .opacity(0.0)
                    .group_hover(group.clone(), |style| style.opacity(1.0))
                    .child("×"),
            );
        chip.child(close)
            .on_mouse_down(
                gpui::MouseButton::Middle,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.request_close(CloseTarget::Tab(tab_id));
                    cx.notify();
                }),
            )
            .on_mouse_down(
                gpui::MouseButton::Right,
                cx.listener(move |this, event: &gpui::MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    this.open_tab_menu(tab_id, event.position);
                    cx.notify();
                }),
            )
    }

    /// A chip dragged along the strip takes the place of the one it is
    /// dropped on, and is shown. The chip it is over shows an edge in the
    /// dragged tab's ink on the side it will land.
    fn with_tab_drag(
        chip: gpui::Stateful<gpui::Div>,
        tab_id: TabId,
        position: usize,
        label: String,
        ink: Ink,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        chip.on_drag(
            DraggedTab {
                tab_id,
                from: position,
                label,
                ink,
            },
            |dragged, _, _, cx| cx.new(|_| dragged.clone()),
        )
        .drag_over::<DraggedTab>(move |style, dragged, _, _| {
            let edge = dragged.ink.color();
            match dragged.from.cmp(&position) {
                std::cmp::Ordering::Greater => style.bg(wash(0.08)).border_l_2().border_color(edge),
                std::cmp::Ordering::Less => style.bg(wash(0.08)).border_r_2().border_color(edge),
                std::cmp::Ordering::Equal => style,
            }
        })
        .on_drop(cx.listener(move |this, dragged: &DraggedTab, _, _| {
            if dragged.tab_id != tab_id {
                this.send_workspace(WorkspaceCommand::MoveTab {
                    tab: dragged.tab_id,
                    to: position,
                });
            }
            this.send_workspace(WorkspaceCommand::SelectTab(dragged.tab_id));
        }))
    }

    /// The chip's name as a field while it is being renamed, set exactly
    /// where the name was and as wide as what is typed.
    fn render_tab_rename_field(rename: &TabRename, cx: &mut Context<Self>) -> impl IntoElement {
        #[allow(clippy::cast_precision_loss)]
        let chars = rename.input.read(cx).value().chars().count().clamp(6, 32) as f32;
        div()
            .flex_none()
            // The field pads its text by 4px; shift it back onto the name.
            // (A negative margin here would drop the field from the chip's
            // width.)
            .relative()
            .left(px(-4.0))
            // Room for the text, the caret after it, and the field's own
            // padding on both sides, so it never has to scroll.
            .w(px((chars + 2.0) * STRIP_CHAR_WIDTH + 8.0))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" {
                    this.finish_tab_rename(false, window, cx);
                    cx.stop_propagation();
                }
            }))
            .child(
                Input::new(&rename.input)
                    .appearance(false)
                    .xsmall()
                    .font_family(EMBEDDED_TERMINAL_FONT)
                    .text_size(px(12.5))
                    .font_weight(FontWeight::BOLD)
                    .text_color(color(TEXT)),
            )
    }

    #[allow(clippy::too_many_lines)]
    fn render_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        // Past what fits, the chips scroll rather than push the session's
        // name off the end of the strip.
        let mut tabs = h_flex()
            .id("tab-chips")
            .min_w(px(0.0))
            .overflow_x_scroll()
            .track_scroll(&self.tab_strip_scroll)
            .on_scroll_wheel(cx.listener(|this, _, _, _| this.tab_strip_follow.set(false)))
            .items_center()
            .gap(px(2.0));
        if let Some(session) = &self.session {
            // While the fleet is on screen its chip is the tab in front,
            // and every real tab is one out of sight.
            let fleet = self.fleet_open();
            for (position, tab) in session.tabs.iter().enumerate() {
                let active = tab.id == session.active_tab && !fleet;
                tabs = tabs.child(self.render_tab_chip(position, tab, active, cx));
            }
            // With the fleet open the strip keeps the chosen agent's tab
            // in sight: it is the one the view is showing.
            let followed = self
                .fleet_chosen_tab()
                .filter(|_| fleet)
                .unwrap_or(session.active_tab);
            let shown = Some((followed, self.mode));
            if self.tab_strip_active.replace(shown) != shown {
                self.tab_strip_follow.set(true);
            }
            if self.tab_strip_follow.get()
                && let Some(position) = session.tabs.iter().position(|tab| tab.id == followed)
            {
                self.tab_strip_scroll.scroll_to_item(position);
            }
        }

        let ground = color(GROUND);
        let mut strip = h_flex()
            .h(px(layout::TAB_BAR_HEIGHT))
            .w_full()
            .flex_none()
            .items_center()
            .gap(px(6.0))
            .pl(px(10.0))
            .pr(px(10.0))
            .bg(linear_gradient(
                180.0,
                linear_color_stop(ground.opacity(0.72), 0.0),
                linear_color_stop(ground.opacity(0.36), 1.0),
            ))
            .font_family(EMBEDDED_TERMINAL_FONT)
            .text_size(px(12.5))
            .text_color(color(MUTED_TEXT))
            .whitespace_nowrap();
        if cfg!(target_os = "macos") {
            // Room for the traffic lights, which sit inside the strip, and
            // a clear gap after the green one: the lights are wider on
            // macOS 26 than they were, and the first tab sat against them.
            strip = strip.child(div().flex_none().w(px(72.0)).h_full());
        }
        strip
            .children(self.render_fleet_chip(cx))
            .child(tabs)
            .child(Self::with_new_tab_pane_drop(
                div()
                    .id("tab-new")
                    .flex_none()
                    .h(px(26.0))
                    .px(px(8.0))
                    .flex()
                    .items_center()
                    .rounded(px(6.0))
                    .cursor_pointer()
                    .text_color(color(FAINT_TEXT))
                    .hover(|style| style.text_color(color(TEXT)).bg(wash(0.05)))
                    .active(|style| style.bg(wash(0.10)))
                    .tooltip(|_, cx| strip_tooltip("new tab", Some("⌃t n"), cx))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.leave_fleet_for_tab(window, cx);
                        this.send_workspace(WorkspaceCommand::NewTab);
                    }))
                    .child("+"),
                cx,
            ))
            .child(
                div()
                    .id("window-drag-region")
                    .flex_1()
                    .min_w(px(24.0))
                    .h_full()
                    .on_mouse_down(gpui::MouseButton::Left, |_, window, cx| {
                        cx.stop_propagation();
                        window.start_window_move();
                    })
                    .on_double_click(|_, window, cx| {
                        cx.stop_propagation();
                        window.zoom_window();
                    }),
            )
            .child(
                match (
                    self.render_link_target(),
                    self.render_reconnecting_banner(cx),
                    &self.strip_message,
                ) {
                    (Some(target), _, _) => target,
                    (None, Some(banner), _) => banner,
                    (None, None, Some(message)) => {
                        Self::render_strip_message(message, cx).into_any_element()
                    }
                    (None, None, None) => self.render_mode_hints(cx).into_any_element(),
                },
            )
            .children(self.render_strip_port_pills(cx))
            .child(self.render_mode_pill())
            .child(self.render_session_mark(cx))
    }

    /// What the strip is saying, in place of the mode's keys. It has room
    /// before a long row of tabs, which scrolls for the moment it shows. A
    /// click clears it; hovering shows all of it when it still doesn't fit.
    fn render_strip_message(message: &StripMessage, cx: &mut Context<Self>) -> impl IntoElement {
        let full = SharedString::from(message.text.clone());
        h_flex()
            .id("strip-message")
            .min_w(px(0.0))
            .flex_none()
            .max_w(gpui::relative(0.72))
            .h(px(24.0))
            .px(px(6.0))
            .items_center()
            .rounded(px(6.0))
            .cursor_pointer()
            .hover(|style| style.bg(wash(0.05)))
            .text_color(color(if message.problem { SIGNAL } else { MUTED_TEXT }))
            .tooltip(move |_, cx| strip_tooltip(full.clone(), None, cx))
            .on_click(cx.listener(|this, _, _, cx| {
                this.strip_message = None;
                cx.notify();
            }))
            .child(div().min_w(px(0.0)).truncate().child(message.text.clone()))
    }

    /// The keys that matter in the current mode, in gofer's `[key] label`
    /// form. In normal mode each hint is also the button for what it names,
    /// and the row runs leftward from the session's name: "go to" sits next
    /// to it, apart from ⌃p, and is the last hint to give way to a narrow
    /// window.
    fn render_mode_hints(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let selecting = self.quick_select_open();
        let normal = self.mode == InputMode::Normal && !selecting;
        let hints: &[(&str, &str)] = if selecting {
            &[("a-z", "copy"), ("⇧", "paste"), ("esc", "close")]
        } else {
            match self.mode {
                // The roster's own keys are at its foot.
                InputMode::Normal if self.fleet_roster_has_keys() => &[("⌘p", "go to")],
                InputMode::Normal => &[
                    ("⌘p", "go to"),
                    ("⌃a", "agent"),
                    ("⌃t", "tab"),
                    ("⌃p", "pane"),
                ],
                InputMode::Pane => &[
                    ("hjkl", "focus"),
                    ("⇧hjkl", "move"),
                    ("r", "right"),
                    ("d", "down"),
                    ("x", "close"),
                    ("f", "zoom"),
                    ("c", "name"),
                    ("⌃n", "resize"),
                    ("⌃g", "lock"),
                ],
                InputMode::Tab => &[
                    ("hl", "go"),
                    ("1-9", "jump"),
                    ("n", "new"),
                    ("r", "rename"),
                    ("⇧hl", "move"),
                    ("b", "break out"),
                    ("c", "ink"),
                    ("s", "sync"),
                    ("x", "close"),
                    ("⌃g", "lock"),
                ],
                InputMode::Session => &[("w", "switch"), ("d", "detach")],
                InputMode::Resize => &[("hjkl", "resize"), ("=", "even"), ("enter", "done")],
                InputMode::Locked => &[("⌃g", "unlock")],
            }
        };
        let key_color = if normal {
            color(TEXT)
        } else {
            self.active_ink().color()
        };
        // When the strip is short of room, hints that don't fit wrap onto a
        // second line that is clipped away, so none is ever cut in half.
        // In a mode its keys are what the strip is for, so a long row of
        // tabs scrolls rather than crowd them out.
        let mut row = h_flex()
            .min_w(px(0.0))
            .when(!normal, |row| row.flex_none().max_w(gpui::relative(0.72)))
            // One hint alone has nothing to give way to, so it keeps its
            // width and the tabs scroll: wrapping would leave it cut.
            .when(normal && hints.len() == 1, Styled::flex_none)
            .h(px(24.0))
            .flex_wrap()
            .when(normal, Styled::flex_row_reverse)
            .justify_end()
            .overflow_hidden()
            .gap(px(4.0))
            .text_color(color(FAINT_TEXT));
        for (key, label) in hints {
            let mut hint = h_flex()
                .id(SharedString::from(format!("hint-{label}")))
                .flex_none()
                .h(px(24.0))
                .px(px(6.0))
                .gap(px(6.0))
                .items_center()
                .rounded(px(6.0))
                .child(kbd(*key, key_color))
                .child(*label);
            if normal {
                let label = *label;
                hint = hint
                    .cursor_pointer()
                    .hover(|style| style.bg(wash(0.05)).text_color(color(TEXT)))
                    .active(|style| style.bg(wash(0.10)))
                    .on_click(cx.listener(move |this, _, window, cx| match label {
                        "go to" => this.toggle_palette(window, cx),
                        "agent" => this.toggle_agents(window, cx),
                        "pane" => this.mode = InputMode::Pane,
                        _ => this.mode = InputMode::Tab,
                    }));
            }
            row = row.child(hint);
        }
        row
    }

    fn render_mode_pill(&self) -> gpui::AnyElement {
        let label = if self.quick_select_open() {
            "SELECT"
        } else {
            match self.mode {
                InputMode::Normal => return gpui::Empty.into_any_element(),
                InputMode::Pane => "PANE",
                InputMode::Tab => "TAB",
                InputMode::Session => "SESSION",
                InputMode::Resize => "RESIZE",
                InputMode::Locked => "LOCKED",
            }
        };
        let pill = h_flex()
            .flex_none()
            .h(px(22.0))
            .px(px(8.0))
            .items_center()
            .rounded(px(4.0))
            .font_weight(FontWeight::BOLD)
            .bg(self.active_ink().color())
            .text_color(color(GROUND))
            .child(label);
        if self.motion == MotionPreference::Reduced {
            pill.into_any_element()
        } else {
            pill.with_animation(
                SharedString::from(format!("mode-pill-{label}")),
                interface_animation(160),
                |pill, delta| pill.opacity(0.4 + delta * 0.6),
            )
            .into_any_element()
        }
    }

    /// Quiet warm strip status shown while a remote connection is recovering
    /// from sleep/wake or a network drop. Clicking or pressing `r` retries now.
    fn render_reconnecting_banner(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let status = self.active_host.reconnecting.as_ref()?;
        let detail = SharedString::from(format!("attempt {} · {}", status.attempt, status.reason));
        Some(
            h_flex()
                .id("strip-reconnecting")
                .flex_none()
                .h(px(24.0))
                .px(px(8.0))
                .gap(px(8.0))
                .items_center()
                .rounded(px(6.0))
                .bg(color(SIGNAL).opacity(0.14))
                .text_color(color(SIGNAL))
                .cursor_pointer()
                .hover(|style| style.bg(color(SIGNAL).opacity(0.22)))
                .tooltip(move |_, cx| strip_tooltip(detail.clone(), None, cx))
                .on_click(cx.listener(|this, _, _, cx| this.retry_remote_reconnect(cx)))
                .child(div().size(px(6.0)).rounded_full().bg(color(SIGNAL)))
                .child(format!("reconnecting to {}…", status.host_label))
                .child(div().text_color(color(FAINT_TEXT)).child("·"))
                .child(kbd("r", color(TEXT)))
                .child(div().text_color(color(MUTED_TEXT)).child("retry"))
                .into_any_element(),
        )
    }

    /// Compact port-forwarding / listening-port pills in the strip when on a
    /// remote native `muxd` host.
    fn render_strip_port_pills(&self, cx: &mut Context<Self>) -> Vec<gpui::AnyElement> {
        if !self.active_host.is_remote_native() {
            return Vec::new();
        }
        let mut pills = Vec::new();
        if self.forwarded_ports.is_empty() {
            // Surface unattached listening ports (e.g. background daemons) cleanly.
            let mut ports = self
                .listening_ports
                .iter()
                .filter(|port| port.pane_id.is_none())
                .map(|port| port.port)
                .collect::<Vec<_>>();
            ports.sort_unstable();
            ports.dedup();
            for port in ports.into_iter().take(2) {
                pills.push(
                    h_flex()
                        .id(SharedString::from(format!("strip-port-{port}")))
                        .flex_none()
                        .h(px(22.0))
                        .px(px(6.0))
                        .items_center()
                        .rounded(px(5.0))
                        .bg(wash(0.06))
                        .text_size(px(11.5))
                        .text_color(color(MUTED_TEXT))
                        .cursor_pointer()
                        .hover(|style| style.bg(wash(0.12)).text_color(color(TEXT)))
                        .tooltip(move |_, cx| {
                            strip_tooltip(format!("forward and open localhost:{port}"), None, cx)
                        })
                        .on_click(cx.listener(move |this, _, _, _| {
                            this.backend.send(CommandMessage::ForwardPort {
                                remote_port: port,
                                open_url: Some(format!("http://localhost:{port}")),
                            });
                        }))
                        .child(format!(":{port}"))
                        .into_any_element(),
                );
            }
        } else {
            let summary = self
                .forwarded_ports
                .iter()
                .map(|fwd| format!(":{}→:{}", fwd.remote_port, fwd.local_port))
                .collect::<Vec<_>>()
                .join(", ");
            let label = if self.forwarded_ports.len() == 1 {
                format!("fwd :{}", self.forwarded_ports[0].remote_port)
            } else {
                format!("fwd {}", self.forwarded_ports.len())
            };
            pills.push(
                h_flex()
                    .id("strip-forwarded-ports")
                    .flex_none()
                    .h(px(22.0))
                    .px(px(7.0))
                    .gap(px(5.0))
                    .items_center()
                    .rounded(px(5.0))
                    .bg(color(SAGE).opacity(0.14))
                    .text_size(px(11.5))
                    .text_color(color(SAGE))
                    .cursor_pointer()
                    .hover(|style| style.bg(color(SAGE).opacity(0.22)))
                    .tooltip(move |_, cx| {
                        strip_tooltip(
                            format!("active forwards: {summary} · click to stop all"),
                            None,
                            cx,
                        )
                    })
                    .on_click(cx.listener(|this, _, _, _| {
                        this.backend.send(CommandMessage::StopAllPortForwards);
                    }))
                    .child(div().size(px(5.0)).rounded_full().bg(color(SAGE)))
                    .child(label)
                    .into_any_element(),
            );
        }
        pills
    }

    /// The session name (or `<host> · <session>` when remote) in gofer's
    /// dot-matrix face: "where" you are. It is also the way to the Teleport
    /// sheet (Hosts & Sessions), which drops down from it.
    fn render_session_mark(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let session_name = self
            .session
            .as_ref()
            .map_or("mux", |session| session.name.as_str());
        let remote = self.active_host.target.is_remote();
        let display_text = if remote {
            format!("{} · {session_name}", self.active_host.target.label())
        } else {
            session_name.to_owned()
        };
        let ink_color = self
            .active_host
            .target
            .ink()
            .map(|idx| Ink::from_index(idx).color());
        let led_color = if self.active_host.reconnecting.is_some() {
            color(SIGNAL)
        } else if self.active_host.is_compat_ssh() {
            Ink::Gold.color()
        } else if remote {
            ink_color.unwrap_or_else(|| color(SAGE))
        } else {
            color(TEXT)
        };
        let mark_lit = if remote {
            if self.active_host.reconnecting.is_some() {
                color(SIGNAL)
            } else {
                ink_color.unwrap_or_else(|| color(TEXT))
            }
        } else {
            color(TEXT)
        };
        let mark =
            chrome::dot_matrix_limited(&display_text, 26, 2.5, mark_lit).unwrap_or_else(|| {
                div()
                    .text_color(mark_lit)
                    .child(display_text.clone())
                    .into_any_element()
            });
        let open = self.session_sheet.is_some();
        let mut chip = h_flex()
            .id("session-mark")
            .flex_none()
            .h(px(26.0))
            .ml(px(2.0))
            .px(px(6.0))
            .gap(px(6.0))
            .items_center()
            .rounded(px(6.0))
            .cursor_pointer()
            .when(open, |mark| mark.bg(wash(0.08)))
            .when(!open, |mark| mark.hover(|style| style.bg(wash(0.05))))
            .active(|style| style.bg(wash(0.10)))
            // The sheet's backdrop closes it on mouse down; let the click
            // that would reopen it fall through to nothing.
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|this, _, window, cx| this.toggle_session_sheet(window, cx)));
        if remote {
            chip = chip.child(div().flex_none().size(px(6.0)).rounded_full().bg(led_color));
        }
        chip = chip.child(mark);
        if self.active_host.is_compat_ssh() {
            chip = chip.child(
                div()
                    .flex_none()
                    .px(px(5.0))
                    .py(px(1.0))
                    .rounded(px(4.0))
                    .bg(Ink::Gold.color().opacity(0.16))
                    .text_size(px(10.5))
                    .text_color(Ink::Gold.color())
                    .child("ssh"),
            );
        } else if let Some(rtt_ms) = self.active_host.rtt_ms.filter(|_| remote) {
            chip = chip.child(
                div()
                    .flex_none()
                    .px(px(5.0))
                    .py(px(1.0))
                    .rounded(px(4.0))
                    .bg(wash(0.06))
                    .text_size(px(10.5))
                    .text_color(color(FAINT_TEXT))
                    .child(format!("{rtt_ms}ms")),
            );
        }
        chip.into_any_element()
    }

    fn retry_remote_reconnect(&mut self, cx: &mut Context<Self>) {
        if let Some(status) = &self.active_host.reconnecting {
            let label = status.host_label.clone();
            self.backend.send(CommandMessage::RetryReconnect);
            self.say_in_strip(format!("retrying {label}…"), false, cx);
        }
    }

    fn teleport_to_host(
        &mut self,
        target: hosts::HostTarget,
        session_id: Option<SessionId>,
        focus_pane: Option<PaneId>,
        cx: &mut Context<Self>,
    ) {
        if let Some(pane_id) = focus_pane {
            self.fleet_goto = Some(pane_id);
        }
        let label = target.label().to_owned();
        self.backend
            .send(CommandMessage::Teleport { target, session_id });
        self.say_in_strip(format!("teleporting to {label}…"), false, cx);
    }

    fn apply_osc52_clipboard(&mut self, pane_id: PaneId, text: &str, cx: &mut Context<Self>) {
        const MAX_OSC52_CLIPBOARD_BYTES: usize = 1024 * 1024;
        let capped = cap_utf8_bytes(text, MAX_OSC52_CLIPBOARD_BYTES).to_owned();
        debug!(%pane_id, bytes = capped.len(), "applying OSC 52 clipboard sync");
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(capped.clone()));
        if let Some(clipboard) = &mut self.clipboard {
            let _ = clipboard.set_text(capped);
        }
        let notice = if self.active_host.target.is_remote() {
            format!("clipboard synced from {}", self.active_host.target.label())
        } else {
            "copied to clipboard".to_owned()
        };
        self.say_in_strip(notice, false, cx);
    }

    /// The warm, dithered ground in the active tab's ink. It shows in the
    /// gaps between slabs and under the strip.
    /// The root's pointer listeners. A drag or a mouse report that started
    /// in a pane follows the pointer wherever it goes and ends on a release
    /// anywhere; ⌘ pressed or let go over a link shows or hides it.
    /// The Mac shortcuts' actions, which work from anywhere in the window.
    fn with_shortcut_actions(
        root: gpui::Stateful<gpui::Div>,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        root.on_action(cx.listener(|this, _: &GrowMuxText, _, cx| this.step_font_size(1.0, cx)))
            .on_action(cx.listener(|this, _: &ShrinkMuxText, _, cx| {
                this.step_font_size(-1.0, cx);
            }))
            .on_action(cx.listener(|this, _: &ResetMuxText, _, cx| {
                this.set_font_size(this.configured_font_size, cx);
            }))
            .on_action(cx.listener(|this, _: &ClearMuxPane, _, cx| this.clear_pane(cx)))
            .on_action(cx.listener(|this, _: &NewMuxTab, window, cx| {
                this.run_shortcut(Action::NewTab, window, cx);
            }))
            .on_action(cx.listener(|this, _: &SplitMuxRight, window, cx| {
                this.run_shortcut(
                    Action::SplitPane(mux_workspace::SplitAxis::Horizontal),
                    window,
                    cx,
                );
            }))
            .on_action(cx.listener(|this, _: &SplitMuxAuto, window, cx| {
                this.run_shortcut(Action::SplitPaneAuto, window, cx);
            }))
            .on_action(cx.listener(|this, _: &SplitMuxDown, window, cx| {
                this.run_shortcut(
                    Action::SplitPane(mux_workspace::SplitAxis::Vertical),
                    window,
                    cx,
                );
            }))
            .on_action(cx.listener(|this, _: &ZoomMuxPane, window, cx| {
                this.run_shortcut(Action::TogglePaneZoom, window, cx);
            }))
            .on_action(cx.listener(|this, _: &CloseMuxPane, window, cx| {
                this.run_shortcut(Action::ClosePane, window, cx);
            }))
            .on_action(cx.listener(|this, _: &CloseMuxTab, window, cx| {
                this.run_shortcut(Action::CloseTab, window, cx);
            }))
            .on_action(cx.listener(|this, _: &NewMuxSession, _, _| this.start_session_here()))
            .on_action(cx.listener(|this, _: &NextMuxTab, window, cx| {
                this.run_shortcut(Action::NextTab, window, cx);
            }))
            .on_action(cx.listener(|this, _: &PreviousMuxTab, window, cx| {
                this.run_shortcut(Action::PreviousTab, window, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectMuxTab1, window, cx| {
                this.run_shortcut(Action::SelectTab(1), window, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectMuxTab2, window, cx| {
                this.run_shortcut(Action::SelectTab(2), window, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectMuxTab3, window, cx| {
                this.run_shortcut(Action::SelectTab(3), window, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectMuxTab4, window, cx| {
                this.run_shortcut(Action::SelectTab(4), window, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectMuxTab5, window, cx| {
                this.run_shortcut(Action::SelectTab(5), window, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectMuxTab6, window, cx| {
                this.run_shortcut(Action::SelectTab(6), window, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectMuxTab7, window, cx| {
                this.run_shortcut(Action::SelectTab(7), window, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectMuxTab8, window, cx| {
                this.run_shortcut(Action::SelectTab(8), window, cx);
            }))
            .on_action(cx.listener(|this, _: &NextMuxPane, _, cx| this.cycle_pane(true, cx)))
            .on_action(cx.listener(|this, _: &PreviousMuxPane, _, cx| {
                this.cycle_pane(false, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectLastMuxTab, window, cx| {
                let last = this
                    .session
                    .as_ref()
                    .map_or(0, |session| session.tabs.len());
                this.run_shortcut(
                    Action::SelectTab(u8::try_from(last).unwrap_or(u8::MAX)),
                    window,
                    cx,
                );
            }))
    }

    /// The keys iTerm moves between panes and resizes them with.
    fn with_pane_shortcut_actions(
        root: gpui::Stateful<gpui::Div>,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        root.on_action(cx.listener(|this, _: &FocusMuxPaneLeft, window, cx| {
            this.run_shortcut(Action::FocusPane(Direction::Left), window, cx);
        }))
        .on_action(cx.listener(|this, _: &FocusMuxPaneRight, window, cx| {
            this.run_shortcut(Action::FocusPane(Direction::Right), window, cx);
        }))
        .on_action(cx.listener(|this, _: &FocusMuxPaneUp, window, cx| {
            this.run_shortcut(Action::FocusPane(Direction::Up), window, cx);
        }))
        .on_action(cx.listener(|this, _: &FocusMuxPaneDown, window, cx| {
            this.run_shortcut(Action::FocusPane(Direction::Down), window, cx);
        }))
        .on_action(cx.listener(|this, _: &ResizeMuxPaneLeft, window, cx| {
            this.run_shortcut(Action::ResizePane(Direction::Left), window, cx);
        }))
        .on_action(cx.listener(|this, _: &ResizeMuxPaneRight, window, cx| {
            this.run_shortcut(Action::ResizePane(Direction::Right), window, cx);
        }))
        .on_action(cx.listener(|this, _: &ResizeMuxPaneUp, window, cx| {
            this.run_shortcut(Action::ResizePane(Direction::Up), window, cx);
        }))
        .on_action(cx.listener(|this, _: &ResizeMuxPaneDown, window, cx| {
            this.run_shortcut(Action::ResizePane(Direction::Down), window, cx);
        }))
        .on_action(cx.listener(|this, _: &EqualizeMuxPanes, window, cx| {
            this.run_shortcut(Action::EqualizePanes, window, cx);
        }))
    }

    /// Name the window for the tab on screen and its session, as the
    /// Window menu, Mission Control and the Dock list it.
    fn sync_window_title(&mut self, window: &mut Window) {
        let title = self.window_title_for_tab();
        if title != self.window_title {
            window.set_window_title(&title);
            self.window_title = title;
        }
    }

    fn window_title_for_tab(&self) -> String {
        let place = |session: &Session| {
            if self.active_host.target.is_remote() {
                format!("{} · {}", self.active_host.target.label(), session.name)
            } else {
                session.name.clone()
            }
        };
        self.session.as_ref().map_or_else(
            || "Mux".to_owned(),
            |session| {
                let where_at = place(session);
                session.active_tab().map_or(where_at.clone(), |tab| {
                    format!("{} — {where_at}", self.tab_label(tab))
                })
            },
        )
    }

    /// What the Window menu does to the window itself.
    fn with_find_actions(
        root: gpui::Stateful<gpui::Div>,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        root.on_action(cx.listener(|this, _: &OpenFind, window, cx| this.open_find(window, cx)))
            .on_action(cx.listener(|this, _: &FindSelection, window, cx| {
                this.find_selection(window, cx);
            }))
            .on_action(cx.listener(|this, _: &FindOlder, _, cx| this.step_find(true, cx)))
            .on_action(cx.listener(|this, _: &FindNewer, _, cx| this.step_find(false, cx)))
    }

    fn with_window_actions(
        root: gpui::Stateful<gpui::Div>,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        root.on_action(cx.listener(|this, _: &ReopenMuxTab, window, cx| {
            this.run_shortcut(Action::ReopenClosedTab, window, cx);
        }))
        .on_action(cx.listener(|_, _: &MinimizeMuxWindow, window, _| {
            window.minimize_window();
        }))
        .on_action(cx.listener(|_, _: &ZoomMuxWindow, window, _| window.zoom_window()))
        .on_action(cx.listener(|_, _: &ToggleMuxFullScreen, window, _| {
            window.toggle_fullscreen();
        }))
    }

    /// Show the next pane of the tab, or the one before, in the order the
    /// layout reads, coming round at the ends.
    fn cycle_pane(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(tab) = self.session.as_ref().and_then(Session::active_tab) else {
            return;
        };
        let mut panes = Vec::new();
        tab.layout.pane_ids(&mut panes);
        let Some(at) = panes
            .iter()
            .position(|pane_id| *pane_id == tab.focused_pane)
        else {
            return;
        };
        let next = if forward {
            (at + 1) % panes.len()
        } else {
            (at + panes.len() - 1) % panes.len()
        };
        if next != at {
            self.mode = InputMode::Normal;
            self.request_pane_focus(panes[next]);
            cx.notify();
        }
    }

    fn with_pointer_capture(
        root: gpui::Stateful<gpui::Div>,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let move_app = cx.weak_entity();
        let release_app = move_app.clone();
        let release_out_app = move_app.clone();
        root.on_mouse_move(move |event, _, cx| {
            let handled = move_app
                .update(cx, |this, cx| {
                    this.track_link_pointer(event.position, cx);
                    let handled = this.pointer_move(event);
                    if handled {
                        cx.notify();
                    }
                    handled
                })
                .unwrap_or(false);
            if handled {
                cx.stop_propagation();
            }
        })
        .capture_any_mouse_up(move |event, _, cx| {
            let handled = release_app
                .update(cx, |this, cx| {
                    let handled = this.pointer_up(event);
                    if handled {
                        cx.notify();
                    }
                    handled
                })
                .unwrap_or(false);
            if handled {
                cx.stop_propagation();
            }
        })
        .on_mouse_up_out(gpui::MouseButton::Left, move |event, _, cx| {
            let handled = release_out_app
                .update(cx, |this, cx| {
                    let handled = this.pointer_up(event);
                    if handled {
                        cx.notify();
                    }
                    handled
                })
                .unwrap_or(false);
            if handled {
                cx.stop_propagation();
            }
        })
        .on_modifiers_changed(cx.listener(
            |this, event: &gpui::ModifiersChangedEvent, _, cx| {
                this.link_modifiers_changed(event.modifiers.platform, cx);
            },
        ))
    }

    /// The slab behind a pane: a rounded card with a slim head. The focused
    /// slab takes the tab's ink as its border, ring and glow.
    fn active_tab_zoomed(&self) -> bool {
        self.session
            .as_ref()
            .and_then(Session::active_tab)
            .is_some_and(|tab| tab.zoomed_pane.is_some())
    }

    /// How much of a pane's text shows: as in Ghostty, a split without the
    /// keys fades back a little; every pane of a synced tab has them.
    fn pane_content_opacity(
        &self,
        geometry: &layout::PaneGeometry,
        opacity: f32,
        pane_count: usize,
    ) -> f32 {
        if pane_count > 1
            && !geometry.focused
            && !self.pane_synced(self.active_tab_id(), geometry.pane_id)
        {
            opacity * UNFOCUSED_SPLIT_OPACITY
        } else {
            opacity
        }
    }

    #[allow(clippy::too_many_lines)]
    fn render_pane_slab(
        &self,
        pane: motion::DrawnPane,
        zoomed: bool,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let motion::DrawnPane {
            index,
            geometry,
            opacity,
            ringed,
        } = pane;
        let number = index + 1;
        let ink = self.active_ink();
        let frame = geometry.frame;
        let focused = geometry.focused;
        let pane = self.panes.get(&geometry.pane_id);
        let agent_pane = !self.fleet_open() && self.active_agent_pane() == Some(geometry.pane_id);
        let agent = self.active_agent().filter(|_| agent_pane);
        // A coding agent run in the pane's shell names the pane, and says
        // what it was asked and how it is getting on.
        let fleet_head = self.fleet_head(geometry.pane_id).filter(|_| !agent_pane);
        // Every pane of a synced tab takes the keys, so each wears the ink.
        let synced = self.pane_synced(self.active_tab_id(), geometry.pane_id);
        let edge = |rest: f32| {
            if ringed {
                ink.color().opacity(0.55)
            } else if synced {
                ink.color().opacity(0.3)
            } else {
                hairline(rest)
            }
        };
        let title: SharedString = if agent_pane {
            agent.map_or_else(
                || "agent".into(),
                |agent| agent_view::agent_title(agent).into(),
            )
        } else if let Some(name) = self.pane_name(geometry.pane_id) {
            name.to_owned().into()
        } else if let Some((name, _, _)) = &fleet_head {
            name.clone().into()
        } else {
            pane.and_then(PaneReplica::timed_head_title)
                .map_or_else(|| format!("pane {number}").into(), Into::into)
        };
        // A named pane still says what its shell does, beside the name; an
        // agent's pane, what the agent was asked.
        let beside = match &fleet_head {
            Some((name, task, _)) => match (self.pane_name(geometry.pane_id), task) {
                (Some(_), Some(task)) => Some(format!("{name} · {task}")),
                (Some(_), None) => Some(name.clone()),
                (None, task) => task.clone(),
            },
            None => self
                .pane_name(geometry.pane_id)
                .and(pane)
                .and_then(PaneReplica::timed_head_title),
        };
        let call = self
            .pane_call(geometry.pane_id)
            .filter(|_| !focused && !agent_pane);
        let call_tone = Self::call_color(self.call_is_news(geometry.pane_id), ink);
        // A pane with nothing sitting in its head wears a legend instead: the
        // same words, small, set into the slab's top edge.
        let legend = geometry.legended();
        let pane_id = geometry.pane_id;
        let mut head = h_flex()
            .id(SharedString::from(format!("pane-head-{pane_id}")))
            .flex_none()
            .items_center()
            // A double click on a terminal pane's head names the pane.
            .when(!agent_pane, |head| {
                Self::with_pane_drag(head, pane_id, title.clone(), ink).on_click(cx.listener(
                    move |this, event: &gpui::ClickEvent, window, cx| {
                        if event.click_count() == 2 {
                            this.request_pane_focus(pane_id);
                            this.open_rename_pane(window, cx);
                        }
                    },
                ))
            })
            .map(|head| {
                if legend {
                    head.absolute()
                        .left(px(frame.x + 12.0))
                        .top(px(frame.y - LEGEND_HEIGHT / 2.0))
                        .h(px(LEGEND_HEIGHT))
                        .max_w(px((frame.width - 24.0).max(0.0)))
                        .gap(px(6.0))
                        .px(px(6.0))
                        .rounded(px(5.0))
                        .border_1()
                        .border_color(edge(0.10))
                        .bg(color(SURFACE))
                        .overflow_hidden()
                        .font_family(EMBEDDED_TERMINAL_FONT)
                        .whitespace_nowrap()
                        .text_size(px(10.5))
                        .when(opacity < 1.0, |head| head.opacity(opacity))
                } else {
                    head.h(px(layout::PANE_HEAD_HEIGHT))
                        .gap(px(10.0))
                        .px(px(12.0))
                        .border_b_1()
                        .border_color(hairline(0.07))
                        .text_size(px(12.0))
                }
            })
            .child(
                div()
                    .flex_none()
                    .size(px(if legend { 5.0 } else { 6.0 }))
                    .rounded_full()
                    .map(|dot| {
                        if focused {
                            dot.bg(ink.color())
                        } else if call.is_some() {
                            dot.bg(call_tone)
                        } else {
                            dot.border_1().border_color(color(FAINT_TEXT))
                        }
                    }),
            )
            .child(
                self.render_pane_rename_field(
                    geometry.pane_id,
                    if legend { 10.5 } else { 12.0 },
                    cx,
                )
                .unwrap_or_else(|| {
                    div()
                        .min_w(px(0.0))
                        .truncate()
                        // An agent's name is short, and is what the rest
                        // of the head is about: it is never the part cut.
                        .when(fleet_head.is_some(), Styled::flex_none)
                        .font_weight(FontWeight::BOLD)
                        .text_color(color(if focused { TEXT } else { MUTED_TEXT }))
                        .child(title)
                        .into_any_element()
                }),
            )
            .when_some(beside, |head, beside| {
                head.child(
                    div()
                        .min_w(px(0.0))
                        .truncate()
                        .text_color(color(FAINT_TEXT))
                        .child(beside),
                )
            })
            .when_some(agent, |head, agent| {
                head.child(
                    div()
                        .min_w(px(0.0))
                        .truncate()
                        .text_color(color(FAINT_TEXT))
                        .child(agent_view::home_relative(&agent.cwd)),
                )
            })
            .when(!legend, |head| head.child(div().flex_1()));
        if let Some(mux_terminal::Attention::Notification(said)) = call {
            head = head.child(
                div()
                    .min_w(px(0.0))
                    .max_w(px(frame.width * 0.6))
                    .truncate()
                    .text_color(call_tone)
                    .child(self.fleet_said_in(pane_id, said)),
            );
        }
        if let Some((state, tone)) = agent.and_then(|agent| agent_view::agent_state(agent.status)) {
            head = head.child(div().flex_none().text_color(color(tone)).child(state));
        }
        // An agent's state, unless the pane's call is already saying it.
        if let Some((state, tone)) = fleet_head
            .as_ref()
            .and_then(|(_, _, state)| *state)
            .filter(|_| call.is_none())
        {
            head = head.child(div().flex_none().text_color(tone).child(state));
        }
        if agent_pane && focused {
            head = head.child(
                h_flex()
                    .flex_none()
                    .gap(px(6.0))
                    .text_color(color(FAINT_TEXT))
                    .child(kbd("⌃a", color(MUTED_TEXT)))
                    .child("shell"),
            );
        }
        if zoomed {
            head = head.child(div().flex_none().text_color(ink.color()).child("zoom"));
            // The panes the zoom hides have no heads of their own to say
            // they called.
            if let Some(said) = self.hidden_call(pane_id) {
                head = head.child(
                    div()
                        .min_w(px(0.0))
                        .truncate()
                        .text_color(color(SIGNAL))
                        .child(format!("· behind: {said}")),
                );
            }
        }
        if synced {
            head = head.child(div().flex_none().text_color(ink.color()).child("sync"));
        }
        // What is typed into a password prompt doesn't show, so the head
        // says it is going somewhere.
        if pane.is_some_and(|pane| pane.secret_input) {
            head = head.child(
                div()
                    .flex_none()
                    .text_color(color(SIGNAL))
                    .child("password hidden"),
            );
        }
        // A dragged seam resizes every pane on either side of it, so each
        // says its size while it moves.
        let sizing = (focused && (self.size_readout || self.mode == InputMode::Resize))
            || self.seam_dragging();
        if let Some(pane) = pane.filter(|_| !agent_pane && sizing) {
            head = head.child(
                div()
                    .flex_none()
                    .text_color(color(FAINT_TEXT))
                    .child(format!("{}×{}", pane.frame.cols, pane.frame.rows)),
            );
        }

        let mut slab = v_flex()
            .absolute()
            .left(px(frame.x))
            .top(px(frame.y))
            .w(px(frame.width))
            .h(px(frame.height))
            .rounded(px(12.0))
            .bg(color(SURFACE))
            .border_1()
            .border_color(edge(0.07))
            // A slab gliding in starts narrower than its head.
            .overflow_hidden()
            .when(opacity < 1.0, |slab| slab.opacity(opacity))
            .font_family(EMBEDDED_TERMINAL_FONT)
            .whitespace_nowrap();
        if legend {
            // The legend straddles the slab's edge, which clips what it
            // holds, so it is drawn beside the slab rather than inside it.
            return div()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .child(slab)
                .child(head)
                .into_any_element();
        }
        if geometry.headed() {
            slab = slab.child(head);
        }
        if ringed {
            slab = slab.child(pane_focus_notch(geometry.pane_id, ink, self.motion));
        }
        slab.into_any_element()
    }

    /// The pane's terminal view: the one it has while nothing it draws has
    /// changed, so what it drew is kept, or else a new one.
    fn terminal_view(
        &mut self,
        geometry: layout::PaneGeometry,
        opacity: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<gpui_terminal::TerminalView>> {
        // Behind other windows the pane with the keys shows a hollow
        // cursor, as in Ghostty.
        let has_keys = geometry.focused && window.is_window_active();
        let pane_id = geometry.pane_id;
        let pane = self.panes.get(&pane_id)?;
        let props = gpui_terminal::TerminalProps {
            frame_serial: pane.frame_serial,
            font_family: self.terminal_font.clone(),
            metrics: self.metrics,
            // A dead shell has no cursor to show.
            focused: has_keys && !self.pane_has_exited(pane_id) && self.cursor_lit(pane_id),
            chrome: gpui_terminal::TerminalChrome {
                surface: color(SURFACE),
                cursor: self.active_ink().color(),
                // A blink's dark half shows nothing, and a dead shell has
                // no cursor at all.
                hollow_cursor: !has_keys && !self.pane_has_exited(pane_id),
            },
            marks: self
                .quick_select_marks(pane_id)
                .unwrap_or_else(|| self.find_marks(pane_id)),
            opacity,
        };
        if let Some(view) = self.terminal_views.get(&pane_id)
            && view.read(cx).props() == &props
        {
            return Some(view.clone());
        }
        let frame = Rc::clone(&pane.frame);
        let cache = Rc::clone(&pane.render_cache);
        let view = cx.new(|_| gpui_terminal::TerminalView::new(props, &frame, cache));
        self.terminal_views.insert(pane_id, view.clone());
        Some(view)
    }

    fn render_terminal_pane(
        &self,
        geometry: layout::PaneGeometry,
        opacity: f32,
        terminal: Entity<gpui_terminal::TerminalView>,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let pane_id = geometry.pane_id;
        // The grid, which pointer maths use, and the slab's body it shows
        // through: the same settled, but while the slab glides the grid
        // keeps the size it settles at.
        let rect = geometry.rect;
        let body = geometry.surface();
        let pointer_app = cx.weak_entity();
        let hover_app = pointer_app.clone();
        let scroll_app = pointer_app.clone();
        let surface = Self::with_pane_drop(div(), pane_id, body, cx)
            .absolute()
            .left(px(body.x))
            .top(px(body.y))
            .w(px(body.width))
            .h(px(body.height))
            .overflow_hidden()
            .bg(rgb(SURFACE))
            .when(opacity < 1.0, |surface| surface.opacity(opacity))
            // Text takes the I-beam, as in any Mac terminal, unless the
            // program asked for another pointer (OSC 22); a link under ⌘
            // the pointing hand.
            .map(|surface| {
                if self.pane_link_hovered(pane_id) {
                    surface.cursor_pointer()
                } else {
                    let shape = self
                        .panes
                        .get(&pane_id)
                        .map_or(MouseShape::Text, |pane| pane.mouse_shape);
                    surface.cursor(pointer_for(shape))
                }
            })
            .on_any_mouse_down(move |event, window, cx| {
                let _ = pointer_app.update(cx, |this, cx| {
                    if this.grab_scroll_thumb(pane_id, body, event) {
                        cx.notify();
                        return;
                    }
                    if this.open_link_under(pane_id, rect, event, cx) {
                        return;
                    }
                    this.focus_handle.focus(window, cx);
                    this.enter_fleet_pane_by_pointer(pane_id, window, cx);
                    this.pointer_down(pane_id, rect, event);
                    cx.notify();
                });
                cx.stop_propagation();
            })
            .on_mouse_move(move |event, _, cx| {
                let handled = hover_app
                    .update(cx, |this, cx| {
                        let command = event.modifiers.platform;
                        this.hover_link(pane_id, rect, event.position, command, cx);
                        this.pointer_hover(pane_id, rect, event)
                    })
                    .unwrap_or(false);
                if handled {
                    cx.stop_propagation();
                }
            })
            .on_scroll_wheel(move |event, _, cx| {
                let _ = scroll_app.update(cx, |this, cx| {
                    if this.scroll_pane(pane_id, rect, event) {
                        cx.notify();
                    }
                });
                cx.stop_propagation();
            })
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .w(px(rect.width))
                    .h(px(rect.height))
                    .child(terminal.cached(gpui::StyleRefinement::default().size_full())),
            )
            .children(self.render_quick_select_labels(pane_id, rect))
            .children(self.bell_flash_overlay(pane_id))
            .children(self.prompt_flash_overlay(pane_id, rect))
            .children(self.render_thumb_grip(pane_id, body))
            .child(self.file_drop_target(pane_id, cx));
        surface.into_any_element()
    }
}

/// Let everything else waiting on the main thread run before carrying on.
async fn yield_now() {
    let mut yielded = false;
    std::future::poll_fn(|cx| {
        if yielded {
            std::task::Poll::Ready(())
        } else {
            yielded = true;
            cx.waker().wake_by_ref();
            std::task::Poll::Pending
        }
    })
    .await;
}

impl UserEvent {
    /// The terminal output this event carries, in bytes.
    fn output_len(&self) -> usize {
        match self {
            Self::Server(ServerEvent::PaneOutput { bytes, .. }) => bytes.len(),
            _ => 0,
        }
    }

    const fn label(&self) -> &'static str {
        match self {
            Self::Attached(_) => "attached",
            Self::WorkspaceUpdated { .. } => "workspace-updated",
            Self::Sessions(_) => "sessions",
            Self::Server(_) => "server",
            Self::Agents(_) => "agents",
            Self::AgentStarted(_) => "agent-started",
            Self::Agent(_) => "agent",
            Self::AgentFiles { .. } => "agent-files",
            Self::BackendError(_) => "backend-error",
            Self::StripProblem(_) => "strip-problem",
            Self::RunningChecked { .. } => "running-checked",
            Self::PaneParsed { .. } => "pane-parsed",
            Self::Fleet(_) => "fleet",
            Self::FleetPaneText { .. } => "fleet-pane-text",
            Self::HostCatalogUpdated(_) => "host-catalog",
            Self::HostChanged(_) => "host-changed",
            Self::RemoteReconnecting { .. } => "remote-reconnecting",
            Self::ListeningPorts(_) => "listening-ports",
            Self::ForwardedPorts(_) => "forwarded-ports",
            Self::PortForwardOpened { .. } => "port-forward-opened",
            Self::StagedFilesReady { .. } => "staged-files-ready",
            Self::ClipboardSet { .. } => "clipboard-set",
            Self::RemoteFleet { .. } => "remote-fleet",
            Self::RemoteFleetEvent { .. } => "remote-fleet-event",
            Self::RemoteFleetDisconnected { .. } => "remote-fleet-disconnected",
            Self::StripNotice(_) => "strip-notice",
        }
    }
}

fn cap_utf8_bytes(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

impl Render for MuxApp {
    #[allow(clippy::too_many_lines)]
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.ensure_animations(cx);
        self.sync_window_title(window);
        let theme = BezelTheme::of(cx).clone();
        let viewport = window.viewport_size();
        let geometry =
            self.sync_terminal_sizes(f32::from(viewport.width), f32::from(viewport.height));
        self.settle_frame_state(window, cx);
        self.refresh_find(window, cx);
        self.refresh_quick_select(window, cx);
        let pane_count = geometry.panes.len();
        let root = div()
            .id("mux-root")
            .key_context("MuxTerminal")
            .relative()
            .size_full()
            .overflow_hidden()
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::on_forward_terminal_tab))
            .on_action(cx.listener(Self::on_forward_terminal_backtab))
            .on_action(cx.listener(|this, _: &OpenMuxSettings, window, cx| {
                this.toggle_settings_sheet(window, cx);
            }))
            .on_action(cx.listener(|this, _: &OpenMuxPalette, window, cx| {
                this.toggle_palette(window, cx);
            }))
            .on_action(cx.listener(|this, _: &OpenQuickSelect, window, cx| {
                this.toggle_quick_select(window, cx);
            }))
            .on_action(cx.listener(|this, _: &OpenTeleportSheet, window, cx| {
                this.toggle_session_sheet(window, cx);
            }))
            .on_action(cx.listener(|this, _: &GoToMuxCall, window, cx| {
                this.go_to_call(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleMuxFleet, window, cx| {
                this.toggle_fleet(window, cx);
            }))
            .on_key_down(cx.listener(Self::handle_key_down))
            .on_key_up(cx.listener(Self::handle_key_up))
            // Quick select is for the keys: a click anywhere puts it away
            // and goes on to do what it does.
            .capture_any_mouse_down(cx.listener(|this, _: &gpui::MouseDownEvent, _, cx| {
                if this.quick_select.take().is_some() {
                    cx.notify();
                }
            }));
        let fleet = self.fleet_layout(f32::from(viewport.width), f32::from(viewport.height));
        let drawn = if fleet.is_some() {
            // The view's one pane is simply there: nothing glides.
            motion::DrawnLayout {
                panes: geometry
                    .panes
                    .iter()
                    .enumerate()
                    .map(|(index, geometry)| motion::DrawnPane {
                        index,
                        geometry: *geometry,
                        opacity: 1.0,
                        ringed: geometry.focused,
                    })
                    .collect(),
                ..motion::DrawnLayout::default()
            }
        } else {
            self.draw_layout(&geometry, viewport, window)
        };
        self.publish_ground(&drawn, viewport, window, cx);
        let mut root = Self::with_pointer_capture(
            Self::with_window_actions(
                Self::with_pane_shortcut_actions(
                    Self::with_find_actions(Self::with_shortcut_actions(root, cx), cx),
                    cx,
                ),
                cx,
            ),
            cx,
        )
        .font_family(EMBEDDED_TERMINAL_FONT)
        .text_color(theme.text)
        .child(self.render_tabs(cx));

        let zoomed = fleet.is_none() && self.active_tab_zoomed();
        let hints = if self.mode == InputMode::Pane && pane_count > 1 {
            neighbour_hints(&geometry.panes)
        } else {
            HashMap::new()
        };
        for leaving in drawn.leaving {
            root = root.children(self.render_leaving_pane(leaving));
        }
        let mut shown_terminals = HashSet::new();
        for pane in drawn.panes {
            let geometry = pane.geometry;
            let pane_id = geometry.pane_id;
            let shown = self.pane_content_opacity(&geometry, pane.opacity, pane_count);
            root = root.child(self.render_pane_slab(pane, zoomed, cx));
            if fleet.is_none() && self.active_agent_pane() == Some(pane_id) {
                let (frame, focused) = (geometry.frame, geometry.focused);
                root = root.child(self.render_agent_pane(pane_id, frame, focused, window, cx));
            } else {
                if let Some(terminal) = self.terminal_view(geometry, shown, window, cx) {
                    shown_terminals.insert(pane_id);
                    root = root.child(self.render_terminal_pane(geometry, shown, terminal, cx));
                }
                root = root.children(self.render_pane_exit(geometry));
                root = root.children(self.render_pane_progress(geometry));
                root = root.children(self.render_scrollback_marks(geometry, cx));
                root = root.children(self.render_find_ticks(geometry));
                root = root.children(self.render_pane_find(geometry, cx));
                root = root.children(self.render_link_underline(geometry));
                root = root.children(self.render_ime(geometry, cx));
            }
            if let Some(letter) = hints.get(&pane_id) {
                root = root.child(pane_focus_hint(
                    geometry.surface(),
                    *letter,
                    self.active_ink(),
                ));
            }
        }
        // The wall draws its agents' panes itself, small.
        let tile_panes = match &fleet {
            Some(fleet) => self.fleet_tile_panes(fleet, cx),
            None => HashMap::new(),
        };
        shown_terminals.extend(tile_panes.keys().copied());
        self.terminal_views
            .retain(|pane_id, _| shown_terminals.contains(pane_id));
        for (index, seam) in geometry.seams.into_iter().enumerate() {
            root = root.child(self.render_seam(index, seam, cx));
        }
        if let Some(fleet) = &fleet {
            root = root.children(self.render_fleet(fleet, tile_panes, cx));
        }
        root.children(self.render_seam_drag_shield())
            .children(self.render_session_sheet(cx))
            .children(self.render_settings_sheet(cx))
            .children(self.render_palette(viewport, cx))
            .children(self.render_pane_menu(viewport, cx))
    }
}

/// A tooltip in the strip's own face: a small slab with the label and, when
/// there is one, its keys in brackets.
struct StripTooltip {
    label: SharedString,
    keys: Option<SharedString>,
}

impl Render for StripTooltip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        // The outer box keeps the slab clear of the pointer.
        div().child(
            h_flex()
                .m(px(10.0))
                .gap(px(8.0))
                .px(px(8.0))
                .py(px(3.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(hairline(0.10))
                .bg(color(SURFACE))
                .shadow_md()
                .font_family(EMBEDDED_TERMINAL_FONT)
                .text_size(px(12.0))
                .text_color(color(MUTED_TEXT))
                .child(self.label.clone())
                .when_some(self.keys.clone(), |tip, keys| {
                    tip.child(kbd(keys, color(TEXT)))
                }),
        )
    }
}

/// A tab chip on its way to another place in the strip.
#[derive(Clone)]
struct DraggedTab {
    tab_id: TabId,
    from: usize,
    label: String,
    ink: Ink,
}

impl Render for DraggedTab {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .h(px(26.0))
            .px(px(10.0))
            .gap(px(8.0))
            .items_center()
            .rounded(px(6.0))
            .bg(color(SURFACE))
            .border_1()
            .border_color(self.ink.color().opacity(0.6))
            .shadow_md()
            .font_family(EMBEDDED_TERMINAL_FONT)
            .text_size(px(12.5))
            .text_color(color(TEXT))
            .child(div().size(px(6.0)).rounded_full().bg(self.ink.color()))
            .child(self.label.clone())
    }
}

fn strip_tooltip(
    label: impl Into<SharedString>,
    keys: Option<&'static str>,
    cx: &mut App,
) -> gpui::AnyView {
    let label = label.into();
    cx.new(|_| StripTooltip {
        label,
        keys: keys.map(SharedString::from),
    })
    .into()
}

/// An error as the strip says it: what went wrong, without the transport
/// it came over or the daemon's error code.
fn strip_wording(error: &str) -> String {
    if error == "daemon connection closed" || error.ends_with("unexpected end of file") {
        return "lost the connection to muxd".to_owned();
    }
    let error = error
        .strip_prefix("daemon rejected the request: ")
        .unwrap_or(error);
    [
        "InvalidRequest: ",
        "NotFound: ",
        "Conflict: ",
        "Internal: ",
        "ProtocolMismatch: ",
    ]
    .into_iter()
    .find_map(|code| error.strip_prefix(code))
    .unwrap_or(error)
    .to_owned()
}

fn hairline(alpha: f32) -> Hsla {
    gpui::white().opacity(alpha)
}

/// gofer's wash: the text colour at a low alpha, for hover and selection.
fn wash(alpha: f32) -> Hsla {
    color(TEXT).opacity(alpha)
}

/// A key in gofer's bracketed form: faint brackets around the key itself.
fn kbd(key: impl Into<SharedString>, key_color: Hsla) -> impl IntoElement {
    h_flex()
        .flex_none()
        .text_color(color(FAINT_TEXT))
        .child("[")
        .child(div().text_color(key_color).child(key.into()))
        .child("]")
}

/// A short ink notch on the focused slab's top edge, visible at a glance.
fn pane_focus_notch(pane_id: PaneId, ink: Ink, motion: MotionPreference) -> gpui::AnyElement {
    focus_notch(format!("pane-focus-{pane_id}").into(), ink, motion)
}

/// The notch a slab with the keys wears, growing in when it takes them.
fn focus_notch(id: SharedString, ink: Ink, motion: MotionPreference) -> gpui::AnyElement {
    let notch = div()
        .absolute()
        .top_0()
        .left(px(14.0))
        .w(px(40.0))
        .h(px(2.0))
        .rounded_full()
        .bg(ink.color());
    if motion == MotionPreference::Reduced {
        notch.into_any_element()
    } else {
        notch
            .with_animation(id, interface_animation(220), |notch, delta| {
                notch
                    .w(px(12.0 + delta * 28.0))
                    .opacity(0.35 + delta * 0.65)
            })
            .into_any_element()
    }
}

/// In pane mode, the panes ⌃p h/j/k/l would move to, keyed by that letter.
/// Scores neighbours the way `Tab::focus_neighbor` does, in coordinates
/// normalised to the workspace so the hint matches where focus will go.
fn neighbour_hints(panes: &[layout::PaneGeometry]) -> HashMap<PaneId, char> {
    let mut hints = HashMap::new();
    let Some(focused) = panes.iter().find(|pane| pane.focused) else {
        return hints;
    };
    let left = panes
        .iter()
        .map(|pane| pane.frame.x)
        .fold(f32::MAX, f32::min);
    let top = panes
        .iter()
        .map(|pane| pane.frame.y)
        .fold(f32::MAX, f32::min);
    let right = panes
        .iter()
        .map(|pane| pane.frame.x + pane.frame.width)
        .fold(f32::MIN, f32::max);
    let bottom = panes
        .iter()
        .map(|pane| pane.frame.y + pane.frame.height)
        .fold(f32::MIN, f32::max);
    let width = (right - left).max(1.0);
    let height = (bottom - top).max(1.0);
    let center = |frame: layout::Rect| {
        (
            (frame.x + frame.width / 2.0 - left) / width,
            (frame.y + frame.height / 2.0 - top) / height,
        )
    };
    let (focused_x, focused_y) = center(focused.frame);
    for (letter, along_x, along_y) in [
        ('h', -1.0, 0.0),
        ('j', 0.0, 1.0),
        ('k', 0.0, -1.0),
        ('l', 1.0, 0.0),
    ] {
        let candidate = panes
            .iter()
            .filter(|pane| !pane.focused)
            .filter_map(|pane| {
                let (x, y) = center(pane.frame);
                let (dx, dy) = (x - focused_x, y - focused_y);
                let along = dx * along_x + dy * along_y;
                let across = (dx * along_y).abs() + (dy * along_x).abs();
                (along > 0.0).then_some((pane.pane_id, along + across * 2.0))
            })
            .min_by(|left, right| left.1.total_cmp(&right.1));
        if let Some((pane_id, _)) = candidate {
            hints.entry(pane_id).or_insert(letter);
        }
    }
    hints
}

fn pane_focus_hint(rect: layout::Rect, letter: char, ink: Ink) -> gpui::AnyElement {
    let mut card = v_flex()
        .items_center()
        .gap(px(8.0))
        .px(px(18.0))
        .py(px(14.0))
        .rounded(px(10.0))
        .bg(color(GROUND).opacity(0.72))
        .border_1()
        .border_color(hairline(0.12))
        .font_family(EMBEDDED_TERMINAL_FONT)
        .text_size(px(12.0))
        .text_color(color(MUTED_TEXT));
    if let Some(mark) = chrome::dot_matrix(&letter.to_string(), 5.0, ink.color()) {
        card = card.child(mark);
    }
    div()
        .absolute()
        .left(px(rect.x))
        .top(px(rect.y))
        .w(px(rect.width))
        .h(px(rect.height))
        .flex()
        .items_center()
        .justify_center()
        .child(card.child("focus"))
        .into_any_element()
}

impl Render for MuxLayerHost {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut root = div()
            .relative()
            .size_full()
            .overflow_hidden()
            // The ground under everything, then the panes. The panes' view is
            // not kept whole from one frame to the next: GPUI draws again
            // every view inside one it draws again, so each pane's terminal
            // is kept instead, and output in one pane draws only that pane.
            .child(self.ground.clone())
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .child(self.view.clone()),
            );
        if let Some(sheet) = gpui_component::Root::render_sheet_layer(window, cx) {
            root = root.child(sheet);
        }
        if let Some(dialog) = gpui_component::Root::render_dialog_layer(window, cx) {
            root = root.child(dialog);
        }
        if let Some(notifications) = gpui_component::Root::render_notification_layer(window, cx) {
            root = root.child(notifications);
        }
        root
    }
}

fn return_agent_pane(app: &gpui::WeakEntity<MuxApp>, window: &mut Window, cx: &mut App) {
    let _ = app.update(cx, |this, cx| {
        this.return_agent_pane_to_terminal(window, cx);
    });
}

fn navigate_agent_pane(
    app: &gpui::WeakEntity<MuxApp>,
    direction: Direction,
    window: &mut Window,
    cx: &mut App,
) {
    let _ = app.update(cx, |this, cx| {
        this.navigate_from_agent_pane(direction, window, cx);
    });
}

fn handle_agent_pane_key_down(
    app: &gpui::WeakEntity<MuxApp>,
    event: &KeyDownEvent,
    window: &mut Window,
    cx: &mut App,
) {
    let control_a = event.keystroke.key.eq_ignore_ascii_case("a")
        && event.keystroke.modifiers.control
        && !event.keystroke.modifiers.alt
        && !event.keystroke.modifiers.shift
        && !event.keystroke.modifiers.platform;
    if control_a {
        return_agent_pane(app, window, cx);
        cx.stop_propagation();
        return;
    }
    let alt_direction = event
        .keystroke
        .modifiers
        .alt
        .then_some(match event.keystroke.key.as_str() {
            "left" | "h" => Some(Direction::Left),
            "right" | "l" => Some(Direction::Right),
            "up" | "k" => Some(Direction::Up),
            "down" | "j" => Some(Direction::Down),
            _ => None,
        })
        .flatten()
        .filter(|_| {
            !event.keystroke.modifiers.control
                && !event.keystroke.modifiers.shift
                && !event.keystroke.modifiers.platform
        });
    if let Some(direction) = alt_direction {
        let _ = app.update(cx, |this, cx| {
            this.navigate_from_agent_pane(direction, window, cx);
        });
        cx.stop_propagation();
        return;
    }
    if let Some(chord) = key_chord(&event.keystroke) {
        let action = app
            .update(cx, |this, _| this.keymap.resolve(this.mode, chord).cloned())
            .ok()
            .flatten();
        if let Some(action) = action {
            let _ = app.update(cx, |this, cx| {
                this.perform_action(action, window, cx);
            });
            cx.stop_propagation();
            return;
        }
    }
    if handle_agent_choice_key(app, event, cx) {
        cx.stop_propagation();
        return;
    }
    if event.keystroke.key != "escape"
        || event.keystroke.modifiers.control
        || event.keystroke.modifiers.alt
        || event.keystroke.modifiers.shift
        || event.keystroke.modifiers.platform
    {
        return;
    }
    cancel_agent_turn(app, window, cx);
}

/// Keys the pane answers itself while the composer is empty: a–d pick from
/// whatever it is asking, ↑↓ move the launcher's choice, and ⇧tab steps the
/// session's mode as the agents' own CLIs do.
fn handle_agent_choice_key(
    app: &gpui::WeakEntity<MuxApp>,
    event: &KeyDownEvent,
    cx: &mut App,
) -> bool {
    let modifiers = event.keystroke.modifiers;
    if modifiers.control || modifiers.alt || modifiers.platform || modifiers.function {
        return false;
    }
    let key = event.keystroke.key.as_str();
    app.update(cx, |this, cx| {
        if this.agent_completion_menu.is_some() {
            return false;
        }
        if modifiers.shift {
            if key == "tab" && this.active_agent().is_some() {
                this.cycle_agent_mode();
                cx.notify();
                return true;
            }
            return false;
        }
        if !this.agent_input.read(cx).value().is_empty() {
            return false;
        }
        let asking = this
            .active_agent()
            .and_then(AgentSessionSnapshot::pending_permission)
            .map(|permission| this.permission_choice(permission));
        match key {
            "a" | "b" | "c" | "d" => {
                let index = usize::from(key.as_bytes()[0] - b'a');
                let answered = this.answer_agent_choice(index);
                if answered {
                    cx.notify();
                }
                answered
            }
            // Enter reaches submit_agent_prompt through the text field.
            "up" | "down" if asking.is_some() => {
                this.move_permission_choice(if key == "up" { -1 } else { 1 });
                cx.notify();
                true
            }
            "up" | "down" if this.active_agent().is_none() => {
                this.move_launcher_choice(if key == "up" { -1 } else { 1 });
                cx.notify();
                true
            }
            _ => false,
        }
    })
    .unwrap_or(false)
}

fn cancel_agent_turn(app: &gpui::WeakEntity<MuxApp>, window: &mut Window, cx: &mut App) {
    let _ = app.update(cx, |this, cx| {
        // Esc leaves a pane or tab mode first, as it does over a shell.
        if this.mode != InputMode::Normal
            && let Some(action) = this
                .keymap
                .resolve(this.mode, KeyChord::plain(MuxKey::Escape))
                .cloned()
        {
            this.perform_action(action, window, cx);
            cx.notify();
            return;
        }
        // Esc also sets aside whatever the composer last said.
        this.agent_note = None;
        let running = this
            .active_agent()
            .filter(|agent| {
                matches!(
                    agent.status,
                    AgentSessionStatus::Working | AgentSessionStatus::WaitingForPermission
                )
            })
            .map(|agent| agent.id);
        if let Some(session_id) = running {
            this.backend.send(CommandMessage::CancelAgent(session_id));
        }
        cx.notify();
    });
    cx.stop_propagation();
}

const fn agent_session_is_visible(status: AgentSessionStatus) -> bool {
    !matches!(status, AgentSessionStatus::Closed)
}

fn format_agent_context_usage(used: Option<u64>, size: Option<u64>) -> Option<String> {
    let (used, size) = (used?, size?);
    (size > 0).then(|| format!("context {}%", used.min(size).saturating_mul(100) / size))
}

fn format_session_pane_count(panes: usize) -> String {
    format!("{panes} {}", if panes == 1 { "pane" } else { "panes" })
}

fn input_position_at(text: &str, offset: usize) -> Position {
    let offset = offset.min(text.len());
    let prefix = &text[..offset];
    let line = prefix.bytes().filter(|byte| *byte == b'\n').count() as u32;
    let character = prefix
        .rsplit_once('\n')
        .map_or(prefix, |(_, line)| line)
        .encode_utf16()
        .count() as u32;
    Position::new(line, character)
}

fn agent_scroll_is_near_bottom(scroll: &ScrollHandle) -> bool {
    let offset = f32::from(scroll.offset().y);
    let maximum = f32::from(scroll.max_offset().y);
    maximum + offset <= 48.0
}

/// Move `delta` places through a list of `len`, wrapping at either end.
fn wrapping_step(current: usize, delta: isize, len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    (current.cast_signed() + delta)
        .rem_euclid(len.cast_signed())
        .unsigned_abs()
}

fn agent_tab_activity(
    statuses: impl IntoIterator<Item = AgentSessionStatus>,
) -> Option<AgentTabActivity> {
    let mut activity = None;
    for status in statuses {
        let candidate = match status {
            AgentSessionStatus::WaitingForAuthentication
            | AgentSessionStatus::WaitingForPermission
            | AgentSessionStatus::Failed => AgentTabActivity::Attention,
            AgentSessionStatus::Starting
            | AgentSessionStatus::Authenticating
            | AgentSessionStatus::Working => AgentTabActivity::Working,
            AgentSessionStatus::Idle => AgentTabActivity::Idle,
            AgentSessionStatus::Closed => continue,
        };
        if candidate == AgentTabActivity::Attention {
            return Some(candidate);
        }
        if candidate == AgentTabActivity::Working || activity.is_none() {
            activity = Some(candidate);
        }
    }
    activity
}

const fn agent_tab_activity_label(activity: AgentTabActivity) -> &'static str {
    match activity {
        AgentTabActivity::Idle => "agent ready",
        AgentTabActivity::Working => "agent working",
        AgentTabActivity::Attention => "agent needs attention",
    }
}

fn interface_animation(duration_ms: u64) -> Animation {
    Animation::new(Duration::from_millis(duration_ms))
        .with_easing(cubic_bezier(0.16, 1.0, 0.3, 1.0))
}

fn pane_needs_live_frame(
    session: &Session,
    active_agent_pane: Option<PaneId>,
    pane_id: PaneId,
) -> bool {
    let Some(tab) = session.active_tab() else {
        return false;
    };
    let included = tab
        .zoomed_pane
        .map_or_else(|| tab.layout.contains(pane_id), |zoomed| zoomed == pane_id);
    included && active_agent_pane != Some(pane_id)
}

fn terminal_frame_text(frame: &RenderFrame) -> String {
    let columns = usize::from(frame.cols);
    let mut text = String::new();
    for row in 0..usize::from(frame.rows) {
        let start = row * columns;
        let mut line = String::new();
        for cell in &frame.cells[start..start + columns] {
            if cell.width == CellWidth::SpacerTail {
                continue;
            }
            if cell.style.invisible || cell.grapheme.is_empty() {
                line.push(' ');
            } else {
                line.push_str(&cell.grapheme);
            }
        }
        text.push_str(line.trim_end());
        if !frame
            .row_metadata
            .get(row)
            .is_some_and(|metadata| metadata.wrapped)
        {
            text.push('\n');
        }
    }
    text.trim_end_matches('\n').to_owned()
}

/// "a", "a or b", "a, b or c".
fn or_list(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [only] => only.clone(),
        [rest @ .., last] => format!("{} or {last}", rest.join(", ")),
    }
}

/// The slash command that picks a permission option of this kind.
fn permission_command(kind: mux_acp::PermissionKind) -> &'static str {
    match kind {
        mux_acp::PermissionKind::AllowOnce => "/allow",
        mux_acp::PermissionKind::AllowAlways => "/allow always",
        mux_acp::PermissionKind::RejectOnce => "/deny",
        mux_acp::PermissionKind::RejectAlways => "/deny always",
    }
}

/// Whether a slash command acts on the tab's running session.
fn command_needs_agent(name: &str) -> bool {
    matches!(
        name,
        "next"
            | "prev"
            | "previous"
            | "use"
            | "end"
            | "close"
            | "cancel"
            | "effort"
            | "reasoning"
            | "model"
            | "mode"
            | "login"
            | "allow"
            | "deny"
            | "reject"
            | "expand"
            | "details"
            | "collapse"
    )
}

fn merge_agent_profiles(settings: &AppSettings) -> Vec<AgentProfile> {
    let custom = settings.custom_agent_profiles();
    let custom_ids = custom
        .iter()
        .map(|profile| profile.id.as_str())
        .collect::<HashSet<_>>();
    let mut profiles = built_in_agent_profiles()
        .into_iter()
        .filter(|profile| !custom_ids.contains(profile.id.as_str()))
        .collect::<Vec<_>>();
    profiles.extend(custom);
    profiles
}

fn parse_cwd_override(value: &str) -> Option<PathBuf> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    if value == "~" {
        return directories::BaseDirs::new().map(|dirs| dirs.home_dir().to_path_buf());
    }
    if let Some(relative) = value.strip_prefix("~/")
        && let Some(dirs) = directories::BaseDirs::new()
    {
        return Some(dirs.home_dir().join(relative));
    }
    Some(PathBuf::from(value))
}

fn key_chord(keystroke: &gpui::Keystroke) -> Option<KeyChord> {
    let key = match keystroke.key.as_str() {
        "escape" => MuxKey::Escape,
        "enter" => MuxKey::Enter,
        "tab" => MuxKey::Tab,
        "backspace" => MuxKey::Backspace,
        "left" => MuxKey::ArrowLeft,
        "right" => MuxKey::ArrowRight,
        "up" => MuxKey::ArrowUp,
        "down" => MuxKey::ArrowDown,
        value => MuxKey::Character(value.chars().next()?.to_ascii_lowercase()),
    };
    Some(KeyChord {
        key,
        modifiers: mux_modifiers(keystroke.modifiers),
    })
}

fn terminal_input_pane(pending: Option<PaneId>, focused: Option<PaneId>) -> Option<PaneId> {
    pending.or(focused)
}

fn terminal_key_down_target(
    presses: &HashMap<String, PaneId>,
    key: &str,
    held: bool,
    focused: Option<PaneId>,
) -> Option<PaneId> {
    if held {
        presses.get(key).copied()
    } else {
        focused
    }
}

fn take_terminal_key_release(presses: &mut HashMap<String, PaneId>, key: &str) -> Option<PaneId> {
    presses.remove(key)
}

fn mux_modifiers(modifiers: gpui::Modifiers) -> Modifiers {
    let mut result = Modifiers::EMPTY;
    if modifiers.control {
        result = result.union(Modifiers::CONTROL);
    }
    if modifiers.alt {
        result = result.union(Modifiers::ALT);
    }
    if modifiers.shift {
        result = result.union(Modifiers::SHIFT);
    }
    if modifiers.platform {
        result = result.union(Modifiers::SUPER);
    }
    result
}

fn terminal_modifiers(modifiers: gpui::Modifiers) -> TerminalModifiers {
    TerminalModifiers {
        shift: modifiers.shift,
        control: modifiers.control,
        alt: modifiers.alt,
        super_key: modifiers.platform,
    }
}

fn terminal_mouse_button(button: gpui::MouseButton) -> TerminalMouseButton {
    match button {
        gpui::MouseButton::Left => TerminalMouseButton::Left,
        gpui::MouseButton::Right => TerminalMouseButton::Right,
        gpui::MouseButton::Middle => TerminalMouseButton::Middle,
        gpui::MouseButton::Navigate(gpui::NavigationDirection::Back) => TerminalMouseButton::Four,
        gpui::MouseButton::Navigate(gpui::NavigationDirection::Forward) => {
            TerminalMouseButton::Five
        }
    }
}

fn terminal_key_event(
    keystroke: &gpui::Keystroke,
    release: bool,
    held: bool,
    caps_lock: bool,
) -> TerminalKeyEvent {
    let raw_text = (!release)
        .then(|| keystroke.key_char.clone())
        .flatten()
        .filter(|text| !text.is_empty());
    let text = raw_text
        .as_deref()
        .map(|text| terminal_text_with_caps_lock(text, &keystroke.key, caps_lock));
    let key = terminal_key(&keystroke.key);
    let modifiers = terminal_modifiers(keystroke.modifiers);
    let consumed_modifiers = TerminalModifiers {
        shift: raw_text
            .as_ref()
            .is_some_and(|text| text != &keystroke.key && keystroke.modifiers.shift),
        alt: raw_text.is_some() && keystroke.modifiers.alt,
        ..TerminalModifiers::default()
    };
    TerminalKeyEvent {
        action: if release {
            TerminalKeyAction::Release
        } else if held {
            TerminalKeyAction::Repeat
        } else {
            TerminalKeyAction::Press
        },
        key,
        modifiers,
        consumed_modifiers,
        unshifted_codepoint: terminal_codepoint(&keystroke.key, key),
        text,
        composing: false,
    }
}

fn terminal_tab_keystroke(shift: bool) -> gpui::Keystroke {
    gpui::Keystroke {
        modifiers: gpui::Modifiers {
            shift,
            ..gpui::Modifiers::default()
        },
        key: "tab".to_owned(),
        key_char: (!shift).then(|| "\t".to_owned()),
    }
}

#[cfg(target_os = "macos")]
fn terminal_text_with_caps_lock(text: &str, key: &str, caps_lock: bool) -> String {
    if !caps_lock
        || text.len() != 1
        || !text.as_bytes()[0].is_ascii_alphabetic()
        || key.len() != 1
        || !key.as_bytes()[0].is_ascii_alphabetic()
    {
        return text.to_owned();
    }
    let character = char::from(text.as_bytes()[0]);
    if character.is_ascii_lowercase() {
        character.to_ascii_uppercase().to_string()
    } else {
        character.to_ascii_lowercase().to_string()
    }
}

#[cfg(not(target_os = "macos"))]
fn terminal_text_with_caps_lock(text: &str, _key: &str, _caps_lock: bool) -> String {
    text.to_owned()
}

fn terminal_key(key: &str) -> TerminalKey {
    match key {
        "backspace" => TerminalKey::Backspace,
        "enter" => TerminalKey::Enter,
        "tab" => TerminalKey::Tab,
        "space" => TerminalKey::Space,
        "delete" => TerminalKey::Delete,
        "insert" => TerminalKey::Insert,
        "home" => TerminalKey::Home,
        "end" => TerminalKey::End,
        "pageup" => TerminalKey::PageUp,
        "pagedown" => TerminalKey::PageDown,
        "up" => TerminalKey::ArrowUp,
        "down" => TerminalKey::ArrowDown,
        "left" => TerminalKey::ArrowLeft,
        "right" => TerminalKey::ArrowRight,
        "escape" => TerminalKey::Escape,
        "`" => TerminalKey::Backquote,
        "\\" => TerminalKey::Backslash,
        "[" => TerminalKey::BracketLeft,
        "]" => TerminalKey::BracketRight,
        "," => TerminalKey::Comma,
        "=" => TerminalKey::Equal,
        "-" => TerminalKey::Minus,
        "." => TerminalKey::Period,
        "'" => TerminalKey::Quote,
        ";" => TerminalKey::Semicolon,
        "/" => TerminalKey::Slash,
        value if value.len() == 1 => {
            let character = value.chars().next().unwrap_or_default();
            if character.is_ascii_alphabetic() {
                TerminalKey::Letter(character.to_ascii_lowercase())
            } else if character.is_ascii_digit() {
                TerminalKey::Digit(character.to_digit(10).unwrap_or_default() as u8)
            } else {
                TerminalKey::Unidentified
            }
        }
        value if value.starts_with('f') => value[1..]
            .parse::<u8>()
            .map_or(TerminalKey::Unidentified, TerminalKey::Function),
        _ => TerminalKey::Unidentified,
    }
}

fn terminal_codepoint(key: &str, terminal_key: TerminalKey) -> Option<char> {
    match terminal_key {
        TerminalKey::Backspace => Some('\u{8}'),
        TerminalKey::Enter => Some('\r'),
        TerminalKey::Tab => Some('\t'),
        TerminalKey::Space => Some(' '),
        TerminalKey::Escape => Some('\u{1b}'),
        _ => key.chars().next(),
    }
}

/// How soon a second close must follow one that found something running.
const CLOSE_AGAIN_WINDOW: Duration = Duration::from_secs(5);

/// The range of terminal text sizes, in points.
const MIN_FONT_SIZE: f32 = 8.0;
const MAX_FONT_SIZE: f32 = 36.0;

/// A text size as the strip says it: whole points without a fraction.
fn font_size_words(size: f32) -> String {
    if size.fract().abs() < f32::EPSILON {
        format!("{size:.0} pt")
    } else {
        format!("{size:.1} pt")
    }
}

fn quit_mux(_: &QuitMux, cx: &mut App) {
    // The daemon owns terminal and ACP process lifetime. Quitting this native
    // client deliberately detaches the GUI without touching the workspace.
    cx.quit();
}

fn configure_application_menu(cx: &mut App) {
    cx.set_menus(vec![
        Menu {
            name: "Mux".into(),
            disabled: false,
            items: vec![
                MenuItem::action("Go to…", OpenMuxPalette),
                MenuItem::action("Settings…", OpenMuxSettings),
                MenuItem::separator(),
                MenuItem::os_submenu("Services", SystemMenuType::Services),
                MenuItem::separator(),
                MenuItem::action("Hide Mux", HideMux),
                MenuItem::action("Hide Others", HideOtherApps),
                MenuItem::action("Show All", ShowAllApps),
                MenuItem::separator(),
                MenuItem::action("Quit Mux", QuitMux),
            ],
        },
        Menu {
            name: "Shell".into(),
            disabled: false,
            items: vec![
                MenuItem::action("New Tab", NewMuxTab),
                MenuItem::action("New Session", NewMuxSession),
                MenuItem::action("Reopen Closed Tab or Pane", ReopenMuxTab),
                MenuItem::separator(),
                MenuItem::action("Split Right", SplitMuxRight),
                MenuItem::action("Split Down", SplitMuxDown),
                MenuItem::action("Zoom Pane", ZoomMuxPane),
                MenuItem::action("Even Out Panes", EqualizeMuxPanes),
                MenuItem::separator(),
                MenuItem::action("Find…", OpenFind),
                MenuItem::action("Use Selection for Find", FindSelection),
                MenuItem::action("Quick Select", OpenQuickSelect),
                MenuItem::action("Clear", ClearMuxPane),
                MenuItem::separator(),
                MenuItem::action("Close Pane", CloseMuxPane),
                MenuItem::action("Close Tab", CloseMuxTab),
            ],
        },
        Menu {
            name: "Window".into(),
            disabled: false,
            items: vec![
                MenuItem::action("Teleport (Hosts & Sessions)", OpenTeleportSheet),
                MenuItem::action("Show the Fleet", ToggleMuxFleet),
                MenuItem::action("Go to the Pane That Called", GoToMuxCall),
                MenuItem::separator(),
                MenuItem::action("Minimize", MinimizeMuxWindow),
                MenuItem::action("Zoom", ZoomMuxWindow),
                MenuItem::separator(),
                MenuItem::action("Bigger Text", GrowMuxText),
                MenuItem::action("Smaller Text", ShrinkMuxText),
                MenuItem::action("Actual Size", ResetMuxText),
                MenuItem::separator(),
                MenuItem::action("Show Next Tab", NextMuxTab),
                MenuItem::action("Show Previous Tab", PreviousMuxTab),
                MenuItem::separator(),
                MenuItem::action("Select Next Pane", NextMuxPane),
                MenuItem::action("Select Previous Pane", PreviousMuxPane),
            ],
        },
    ]);
}

/// The keys of the palette's and find's fields.
fn bind_field_keys(cx: &mut App) {
    // The palette's field keeps typing; the keys that move through the
    // list, choose from it and close it are the palette's.
    let palette = Some("MuxPalette > Input");
    cx.bind_keys([
        KeyBinding::new("up", PreviousPaletteRow, palette),
        KeyBinding::new("ctrl-p", PreviousPaletteRow, palette),
        KeyBinding::new("shift-tab", PreviousPaletteRow, palette),
        KeyBinding::new("down", NextPaletteRow, palette),
        KeyBinding::new("ctrl-n", NextPaletteRow, palette),
        KeyBinding::new("tab", NextPaletteRow, palette),
        KeyBinding::new("enter", ChoosePaletteRow, palette),
        KeyBinding::new("shift-enter", PastePaletteRow, palette),
        KeyBinding::new("escape", ClosePalette, palette),
    ]);
    let find = Some("MuxFind > Input");
    cx.bind_keys([
        KeyBinding::new("enter", FindOlder, find),
        KeyBinding::new("up", FindOlder, find),
        KeyBinding::new("shift-enter", FindNewer, find),
        KeyBinding::new("down", FindNewer, find),
        KeyBinding::new("escape", CloseFind, find),
    ]);
}

fn configure_application_actions(cx: &mut App) {
    cx.on_action(quit_mux);
    cx.on_action(|_: &HideMux, cx| cx.hide());
    cx.on_action(|_: &HideOtherApps, cx| cx.hide_other_apps());
    cx.on_action(|_: &ShowAllApps, cx| cx.unhide_other_apps());
    cx.bind_keys([
        KeyBinding::new("cmd-q", QuitMux, None),
        KeyBinding::new("cmd-,", OpenMuxSettings, None),
        KeyBinding::new("cmd-p", OpenMuxPalette, None),
        KeyBinding::new("cmd-shift-p", OpenMuxPalette, None),
        KeyBinding::new("cmd-f", OpenFind, None),
        KeyBinding::new("cmd-g", FindOlder, None),
        KeyBinding::new("cmd-shift-g", FindNewer, None),
        KeyBinding::new("cmd-shift-space", OpenQuickSelect, None),
        KeyBinding::new("cmd-shift-h", OpenTeleportSheet, None),
        KeyBinding::new("cmd-shift-a", ToggleMuxFleet, None),
        KeyBinding::new("cmd-j", GoToMuxCall, None),
    ]);
    bind_field_keys(cx);
    // Terminal panes own Tab; the component root must not turn it into focus traversal.
    cx.bind_keys([
        KeyBinding::new("tab", ForwardTerminalTab, Some("MuxTerminal")),
        KeyBinding::new("shift-tab", ForwardTerminalBacktab, Some("MuxTerminal")),
    ]);
    // gpui-component's Input owns some Option-arrow combinations for text
    // navigation. Bind all four explicitly in the agent pane and composer so
    // pane navigation behaves identically regardless of which child has focus.
    for context in ["MuxAgentPane", "MuxAgentPane > Input"] {
        cx.bind_keys([
            KeyBinding::new("alt-left", NavigateAgentLeft, Some(context)),
            KeyBinding::new("alt-right", NavigateAgentRight, Some(context)),
            KeyBinding::new("alt-up", NavigateAgentUp, Some(context)),
            KeyBinding::new("alt-down", NavigateAgentDown, Some(context)),
        ]);
    }
    cx.bind_keys([KeyBinding::new(
        "ctrl-a",
        ToggleAgentPane,
        Some("MuxAgentPane"),
    )]);
    cx.bind_keys([KeyBinding::new(
        "ctrl-a",
        ToggleAgentPane,
        Some("MuxAgentPane > Input"),
    )]);
    cx.bind_keys([
        KeyBinding::new(
            "up",
            SelectPreviousAgentCompletion,
            Some("MuxAgentPane > MuxAgentCompletion > Input"),
        ),
        KeyBinding::new(
            "down",
            SelectNextAgentCompletion,
            Some("MuxAgentPane > MuxAgentCompletion > Input"),
        ),
        KeyBinding::new(
            "tab",
            InsertAgentCompletion,
            Some("MuxAgentPane > MuxAgentCompletion > Input"),
        ),
        KeyBinding::new(
            "enter",
            AcceptAgentCompletion,
            Some("MuxAgentPane > MuxAgentCompletion > Input"),
        ),
        KeyBinding::new(
            "escape",
            DismissAgentCompletion,
            Some("MuxAgentPane > MuxAgentCompletion > Input"),
        ),
        // The launcher's agents and a permission card's options take the
        // arrows while the composer is empty, before the text field does.
        KeyBinding::new(
            "up",
            PreviousAgentChoice,
            Some("MuxAgentPane > MuxAgentChoice > Input"),
        ),
        KeyBinding::new(
            "down",
            NextAgentChoice,
            Some("MuxAgentPane > MuxAgentChoice > Input"),
        ),
    ]);
    configure_application_menu(cx);
}

fn mux_bezel_palette(appearance: BezelAppearance) -> BezelTheme {
    let mut theme = BezelTheme::for_appearance(appearance);
    theme.accent = color(if appearance.is_dark() {
        SIGNAL
    } else {
        0x0018_719b
    });
    theme.accent_strong = theme.accent;
    theme.on_accent = color(if appearance.is_dark() {
        GROUND
    } else {
        0x00f6_fbfe
    });
    theme.caret = theme.accent;
    theme.selection = theme
        .accent
        .opacity(if appearance.is_dark() { 0.28 } else { 0.18 });
    if appearance.is_dark() {
        // gofer's warm neutrals in place of Bezel's cool greys.
        theme.bg = color(GROUND);
        theme.surface = color(SURFACE);
        theme.surface_raised = color(0x001c_1815);
        theme.surface_raised_hover = color(0x0023_1e1a);
        theme.surface_card = color(0x0018_1412);
        theme.surface_dialog = color(0x0018_1412);
        theme.surface_overlay = color(0x001d_1916);
        theme.input_bg = color(0x0010_0d0c);
        theme.border = hairline(0.08);
        theme.border_strong = hairline(0.16);
        theme.text = color(TEXT);
        theme.text_muted = color(MUTED_TEXT);
        theme.text_faint = color(FAINT_TEXT);
        theme.text_dim = color(MUTED_TEXT);
        theme.success = color(SAGE);
    }
    theme
}

fn configure_theme(cx: &mut App) {
    ComponentTheme::change(ThemeMode::Dark, None, cx);
    let bezel = BezelTheme::of(cx).clone();
    let theme = ComponentTheme::global_mut(cx);
    theme.font_family = EMBEDDED_TERMINAL_FONT.into();
    theme.font_size = px(14.0);
    theme.radius = px(BezelTheme::CONTROL_RADIUS);
    theme.radius_lg = px(BezelTheme::SURFACE_RADIUS);
    theme.background = bezel.surface;
    theme.foreground = bezel.text;
    theme.muted = bezel.surface_raised;
    theme.muted_foreground = bezel.text_muted;
    theme.primary = bezel.accent_strong;
    theme.primary_hover = bezel.accent_strong.opacity(0.88);
    theme.primary_active = bezel.accent_strong.opacity(0.72);
    theme.primary_foreground = bezel.on_accent;
    theme.secondary = bezel.surface_raised;
    theme.secondary_hover = bezel.surface_raised_hover;
    theme.secondary_active = bezel.element_active;
    theme.secondary_foreground = bezel.text;
    theme.accent = bezel.element_hover;
    theme.accent_foreground = bezel.text;
    theme.popover = bezel.surface_overlay;
    theme.popover_foreground = bezel.text;
    theme.border = bezel.border;
    theme.input = bezel.border_strong;
    theme.ring = bezel.accent;
    theme.switch = bezel.border_strong;
    theme.switch_thumb = bezel.text;
    theme.tab_bar = bezel.glass();
    theme.tab = bezel.glass();
    theme.tab_active = bezel.element_active;
    theme.tab_foreground = bezel.text_muted;
    theme.tab_active_foreground = bezel.text;
    theme.title_bar = bezel.glass();
    theme.title_bar_border = bezel.border;
    theme.overlay = bezel.scrim();
    theme.danger = bezel.danger;
    theme.danger_foreground = bezel.on_accent;
    theme.warning = bezel.warning;
    theme.warning_foreground = bezel.on_accent;
    theme.success = bezel.success;
    theme.success_foreground = bezel.on_accent;
    theme.info = bezel.accent;
    theme.info_foreground = bezel.on_accent;
    theme.caret = color(SIGNAL);
    theme.selection = color(SIGNAL).opacity(0.28);
}

fn color(value: u32) -> Hsla {
    rgb(value).into()
}

fn terminal_sizes_for_geometry(
    geometry: &layout::WorkspaceGeometry,
    metrics: GridMetrics,
) -> Vec<(PaneId, TerminalSize)> {
    geometry
        .panes
        .iter()
        .map(|pane| {
            let usable_width = (pane.rect.width - metrics.padding_x * 2.0).max(1.0);
            let usable_height = (pane.rect.height - metrics.padding_y * 2.0).max(1.0);
            (
                pane.pane_id,
                TerminalSize {
                    cols: (usable_width / metrics.cell_width)
                        .floor()
                        .clamp(1.0, f32::from(u16::MAX)) as u16,
                    rows: (usable_height / metrics.cell_height)
                        .floor()
                        .clamp(1.0, f32::from(u16::MAX)) as u16,
                    cell_width_px: metrics.cell_width.round() as u32,
                    cell_height_px: metrics.cell_height.round() as u32,
                },
            )
        })
        .collect()
}

fn parse_state_dir() -> Option<PathBuf> {
    let mut arguments = std::env::args_os().skip(1);
    while let Some(argument) = arguments.next() {
        if argument == "--state-dir" {
            return arguments.next().map(PathBuf::from);
        }
    }
    std::env::var_os("MUX_STATE_DIR").map(PathBuf::from)
}

fn application_state_dir() -> Option<PathBuf> {
    parse_state_dir()
        .or_else(|| {
            option_env!("MUX_DEFAULT_STATE_APPLICATION").and_then(mux_client::state_dir_for)
        })
        .or_else(mux_client::default_state_dir)
}

fn initialize_graphical_application(cx: &mut App) {
    gpui_component::init(cx);
    bezel_theme::set_palette(mux_bezel_palette, cx);
    bezel_theme::appearance::init(bezel_theme::appearance::AppearanceMode::Dark, cx);
    if let Err(error) = bezel_ui::register_fonts(cx) {
        error!(%error, "failed to register Bezel interface fonts");
    }
    configure_application_actions(cx);
    cx.bind_keys([KeyBinding::new(
        "shift-enter",
        Enter {
            secondary: true,
            shift: true,
        },
        Some("Input"),
    )]);
    cx.bind_keys([KeyBinding::new(
        "escape",
        CancelAgentTurn,
        Some("MuxAgentPane"),
    )]);
    configure_theme(cx);
    if let Err(error) = cx.text_system().add_fonts(vec![
        Cow::Borrowed(
            include_bytes!("../assets/fonts/JetBrainsMonoNerdFontMono-Regular.ttf").as_slice(),
        ),
        Cow::Borrowed(
            include_bytes!("../assets/fonts/JetBrainsMonoNerdFontMono-Bold.ttf").as_slice(),
        ),
        Cow::Borrowed(
            include_bytes!("../assets/fonts/JetBrainsMonoNerdFontMono-Italic.ttf").as_slice(),
        ),
        Cow::Borrowed(
            include_bytes!("../assets/fonts/JetBrainsMonoNerdFontMono-BoldItalic.ttf").as_slice(),
        ),
    ]) {
        error!(%error, "failed to register embedded terminal fonts");
    }
}

fn run_graphical_application(
    state_dir: Option<PathBuf>,
    initial_host: Option<String>,
    settings: AppSettings,
    settings_error: Option<String>,
) {
    gpui_platform::application()
        .with_assets(MuxAssets)
        .run(move |cx: &mut App| {
            initialize_graphical_application(cx);
            let bounds = window_frame::opening_bounds(state_dir.as_deref(), cx);
            let window = cx.open_window(
                WindowOptions {
                    window_bounds: Some(bounds),
                    window_min_size: Some(size(
                        px(window_frame::MIN_WIDTH),
                        px(window_frame::MIN_HEIGHT),
                    )),
                    // Keep a native titled/resizable AppKit window while drawing content through
                    // its transparent titlebar. A missing GPUI titlebar drops the standard
                    // resizable/minimizable/closable style masks on macOS, which also prevents
                    // window managers such as Rectangle from applying a requested frame.
                    titlebar: Some(TitlebarOptions {
                        // Centre the traffic lights in the single top strip.
                        traffic_light_position: Some(point(px(14.0), px(11.0))),
                        // Until a session is shown, which names it after
                        // the tab on screen.
                        title: Some("Mux".into()),
                        ..TitleBar::title_bar_options()
                    }),
                    window_background: BezelTheme::of(cx).window_background_appearance(),
                    app_id: Some("dev.mux.terminal".to_owned()),
                    ..Default::default()
                },
                {
                    let state_dir = state_dir.clone();
                    let initial_host = initial_host.clone();
                    move |window, cx| {
                        bezel_theme::appearance::observe_window(window, cx).detach();
                        #[cfg(all(target_os = "macos", debug_assertions))]
                        draw_unseen::keep_drawing(window, cx);
                        let view = cx.new(|cx| {
                            MuxApp::new(
                                window,
                                cx,
                                state_dir,
                                initial_host,
                                settings,
                                settings_error,
                            )
                        });
                        let ground = view.read(cx).ground_view.clone();
                        let host = cx.new(|_| MuxLayerHost { view, ground });
                        // The ground is the window's background, and on
                        // the GPU it lies under GPUI altogether: the root
                        // paints none of its own.
                        cx.new(|cx| {
                            gpui_component::Root::new(host, window, cx)
                                .bg(gpui::transparent_black())
                        })
                    }
                },
            );
            match window {
                Ok(_) => cx.activate(true),
                Err(error) => {
                    error!(%error, "failed to open GPUI window");
                    cx.quit();
                }
            }
        });
}

/// `mux hook <agent> <event>`: what a coding agent's hook runs when there is
/// no `muxctl` beside this executable. It reports and goes, saying nothing.
fn run_agent_hook(arguments: &[std::ffi::OsString]) {
    let Some(agent) = arguments.get(2).and_then(|agent| agent.to_str()) else {
        return;
    };
    let event = arguments.get(3).and_then(|event| event.to_str());
    if let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        runtime.block_on(mux_client::hook::run(agent, event));
    }
}

fn main() -> Result<()> {
    // A hook runs inside an agent's turn: before anything else, so that it
    // prints nothing and always succeeds.
    let arguments = std::env::args_os().collect::<Vec<_>>();
    if arguments.get(1).is_some_and(|argument| argument == "hook") {
        run_agent_hook(&arguments);
        return Ok(());
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "mux=info".into()),
        )
        .init();

    if std::env::args_os().any(|argument| argument == "--daemon") {
        let state_dir =
            application_state_dir().ok_or_else(|| anyhow!("no application data directory"))?;
        info!(state_dir = %state_dir.display(), "starting persistent workspace daemon");
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()?;
        return runtime.block_on(backend::run_daemon(state_dir));
    }

    let state_dir = application_state_dir();
    let (settings, settings_error) = state_dir.as_deref().map_or_else(
        || {
            (
                AppSettings::default(),
                Some("No application data directory for settings".to_owned()),
            )
        },
        |state_dir| match AppSettings::load(state_dir) {
            Ok(settings) => (settings, None),
            Err(error) => (
                AppSettings::default(),
                Some(format!("Could not load settings: {error:#}")),
            ),
        },
    );

    let initial_host = hosts::parse_cli_host_arg();
    run_graphical_application(state_dir, initial_host, settings, settings_error);
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::rc::Rc;

    use mux_protocol::PaneAttachment;
    use mux_terminal::{
        TerminalEngine as _, TerminalInteraction as _, TerminalRenderer as _, TerminalSelection,
        TerminalSize,
    };
    use mux_terminal_ghostty::{GhosttyEngine, GhosttyTheme};
    use mux_workspace::{PaneId, Session};

    use super::{
        AgentTabActivity, GridMetrics, PaneOutputUpdate, PaneReplica, PaneScrollState,
        agent_session_is_visible, agent_tab_activity, agent_tab_activity_label,
        command_needs_agent, format_agent_context_usage, format_session_pane_count,
        input_position_at, layout, or_list, pane_needs_live_frame, pane_parser,
        reconcile_pane_replicas, strip_wording, take_terminal_key_release, terminal_frame_text,
        terminal_input_pane, terminal_key_down_target, terminal_key_event,
        terminal_sizes_for_geometry, terminal_tab_keystroke,
    };
    use mux_acp::AgentSessionStatus;

    /// A little output with nothing ahead of it is parsed in place.
    fn no_parser(_: &pane_parser::SharedEngine) -> anyhow::Result<pane_parser::OutputParser> {
        panic!("a little output with nothing ahead of it is parsed in place")
    }

    #[test]
    fn a_lot_of_output_is_parsed_elsewhere_then_published() {
        let mut engine = GhosttyEngine::new(TerminalSize {
            cols: 20,
            rows: 4,
            ..TerminalSize::default()
        })
        .expect("new terminal");
        let frame = engine.render_frame().expect("initial frame");
        let mut pane = PaneReplica::new(engine, frame);
        let (said, heard) = std::sync::mpsc::channel();
        let start = |engine: &pane_parser::SharedEngine| {
            let parser = pane_parser::OutputParser::spawn(
                "test-parser".into(),
                std::sync::Arc::clone(engine),
                Box::new(move |error| {
                    let _ = said.send(error);
                }),
            )?;
            Ok(parser)
        };
        let mut flood = vec![b'x'; pane_parser::PARSE_IN_PLACE_BYTES];
        flood.extend_from_slice(b"\r\nend");

        assert_eq!(
            pane.apply_output(1, flood, start).expect("flood"),
            PaneOutputUpdate::Parsing
        );
        // What follows is taken in after it, wherever it is parsed.
        let after = pane
            .apply_output(2, b" after".to_vec(), no_parser)
            .expect("output after the flood");
        assert!(matches!(
            after,
            PaneOutputUpdate::Applied | PaneOutputUpdate::Parsing
        ));
        assert_eq!(pane.next_sequence, 3);

        let waited = std::time::Instant::now();
        while pane.with_engine(|engine| engine.next_output_sequence()) < 3 {
            assert!(waited.elapsed() < std::time::Duration::from_secs(10));
            std::thread::yield_now();
        }
        assert_eq!(
            heard.recv_timeout(std::time::Duration::from_secs(10)),
            Ok(None)
        );
        pane.publish_frame().expect("publish frame");
        assert!(terminal_frame_text(&pane.frame).contains("end after"));
    }

    #[test]
    fn composer_notes_list_choices_the_way_people_say_them() {
        let names = |items: &[&str]| {
            items
                .iter()
                .map(|item| (*item).to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(or_list(&[]), "");
        assert_eq!(or_list(&names(&["claude"])), "claude");
        assert_eq!(or_list(&names(&["claude", "codex"])), "claude or codex");
        assert_eq!(
            or_list(&names(&["claude", "codex", "copilot"])),
            "claude, codex or copilot"
        );
    }

    #[test]
    fn the_strip_says_what_went_wrong_not_how_it_travelled() {
        assert_eq!(
            strip_wording("daemon rejected the request: Conflict: session already exists: work"),
            "session already exists: work"
        );
        assert_eq!(
            strip_wording("daemon rejected the request: something new"),
            "something new"
        );
        assert_eq!(
            strip_wording("protocol codec failed: I/O error: unexpected end of file"),
            "lost the connection to muxd"
        );
        assert_eq!(
            strip_wording("daemon connection failed: permission denied"),
            "daemon connection failed: permission denied"
        );
    }

    #[test]
    fn only_session_commands_wait_for_an_agent() {
        for command in ["model", "mode", "use", "allow", "cancel"] {
            assert!(command_needs_agent(command), "/{command}");
        }
        for command in ["new", "help", "context", "compact"] {
            assert!(!command_needs_agent(command), "/{command}");
        }
    }

    #[test]
    fn agent_completion_cursor_positions_use_utf16_columns() {
        let position = input_position_at("first\n😀x", "first\n😀".len());
        assert_eq!(position.line, 1);
        assert_eq!(position.character, 2);
    }

    #[test]
    fn agent_context_usage_is_bounded_and_omits_unknown_capacity() {
        assert_eq!(
            format_agent_context_usage(Some(25), Some(100)).as_deref(),
            Some("context 25%")
        );
        assert_eq!(format_agent_context_usage(Some(25), Some(0)), None);
        assert_eq!(format_agent_context_usage(None, Some(100)), None);
        assert_eq!(
            format_agent_context_usage(Some(u64::MAX), Some(1)).as_deref(),
            Some("context 100%")
        );
    }

    #[test]
    fn session_switcher_uses_human_pane_counts() {
        assert_eq!(format_session_pane_count(1), "1 pane");
        assert_eq!(format_session_pane_count(4), "4 panes");
    }

    #[test]
    fn tab_agent_activity_rolls_up_the_most_urgent_state() {
        assert_eq!(agent_tab_activity([]), None);
        assert_eq!(agent_tab_activity([AgentSessionStatus::Closed]), None);
        assert_eq!(
            agent_tab_activity([AgentSessionStatus::Idle, AgentSessionStatus::Working]),
            Some(AgentTabActivity::Working)
        );
        assert_eq!(
            agent_tab_activity([
                AgentSessionStatus::Working,
                AgentSessionStatus::WaitingForPermission,
                AgentSessionStatus::Idle,
            ]),
            Some(AgentTabActivity::Attention)
        );
        assert_eq!(
            agent_tab_activity_label(AgentTabActivity::Attention),
            "agent needs attention"
        );
    }

    #[test]
    fn ended_agent_sessions_are_hidden_from_the_picker() {
        assert!(agent_session_is_visible(AgentSessionStatus::Idle));
        assert!(agent_session_is_visible(AgentSessionStatus::Failed));
        assert!(!agent_session_is_visible(AgentSessionStatus::Closed));
    }

    #[test]
    fn terminal_tab_actions_still_use_libghostty_encoding() {
        let engine = GhosttyEngine::new(TerminalSize::default()).expect("new terminal");
        let tab = terminal_key_event(&terminal_tab_keystroke(false), false, false, false);
        let backtab = terminal_key_event(&terminal_tab_keystroke(true), false, false, false);

        assert_eq!(engine.encode_key(&tab).expect("encode Tab"), b"\t");
        assert_eq!(
            engine.encode_key(&backtab).expect("encode Backtab"),
            b"\x1b[Z",
        );
    }

    #[test]
    fn terminal_releases_return_to_the_pane_that_owned_the_press() {
        let original = PaneId::new();
        let newly_focused = PaneId::new();
        let mut presses = HashMap::from([("a".to_owned(), original)]);

        assert_eq!(
            terminal_key_down_target(&presses, "a", true, Some(newly_focused)),
            Some(original),
        );
        assert_eq!(take_terminal_key_release(&mut presses, "a"), Some(original));
        assert_eq!(take_terminal_key_release(&mut presses, "a"), None);
    }

    #[test]
    fn unmatched_mux_key_releases_never_acquire_a_terminal_target() {
        let mut presses = HashMap::new();
        let focused = PaneId::new();

        assert_eq!(
            terminal_key_down_target(&presses, "a", true, Some(focused)),
            None
        );
        assert_eq!(take_terminal_key_release(&mut presses, "a"), None);
    }

    #[test]
    fn a_clicked_pane_owns_input_while_its_focus_update_is_in_flight() {
        let focused = PaneId::new();
        let clicked = PaneId::new();

        assert_eq!(
            terminal_input_pane(Some(clicked), Some(focused)),
            Some(clicked)
        );
        assert_eq!(terminal_input_pane(None, Some(focused)), Some(focused));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn terminal_text_applies_macos_caps_lock_without_inventing_shift() {
        let engine = GhosttyEngine::new(TerminalSize::default()).expect("new terminal");
        let lower = gpui::Keystroke {
            modifiers: gpui::Modifiers::default(),
            key: "a".to_owned(),
            key_char: Some("a".to_owned()),
        };
        let upper = gpui::Keystroke {
            modifiers: gpui::Modifiers {
                shift: true,
                ..gpui::Modifiers::default()
            },
            key: "a".to_owned(),
            key_char: Some("A".to_owned()),
        };

        let caps = terminal_key_event(&lower, false, false, true);
        assert_eq!(caps.text.as_deref(), Some("A"));
        assert!(!caps.modifiers.shift);
        assert_eq!(engine.encode_key(&caps).expect("encode Caps+A"), b"A");

        let shift_caps = terminal_key_event(&upper, false, false, true);
        assert_eq!(shift_caps.text.as_deref(), Some("a"));
        assert!(shift_caps.modifiers.shift);
        assert!(shift_caps.consumed_modifiers.shift);
        assert_eq!(
            engine.encode_key(&shift_caps).expect("encode Shift+Caps+A"),
            b"a",
        );
    }

    #[test]
    fn pane_splits_get_independent_terminal_sizes() {
        let pane = PaneId::new();
        let mut session = Session::with_panes("release-check", &[pane]).expect("session");
        session
            .active_tab_mut()
            .expect("tab")
            .split_focused(PaneId::new(), mux_workspace::SplitAxis::Vertical)
            .expect("split pane");
        let geometry = layout::calculate(&session, 1_120.0, 720.0, |_| false);
        let sizes = terminal_sizes_for_geometry(
            &geometry,
            GridMetrics {
                cell_width: 9.6,
                cell_height: 22.5,
                font_size: 16.0,
                padding_x: 4.0,
                padding_y: 3.0,
            },
        );

        assert_eq!(sizes.len(), 2);
        assert!(sizes.iter().all(|(_, size)| size.cols == 112));
        assert!(sizes.iter().all(|(_, size)| size.rows == 13));
    }

    #[test]
    fn terminal_output_is_published_as_one_immutable_snapshot() {
        let mut engine = GhosttyEngine::new(TerminalSize {
            cols: 20,
            rows: 4,
            ..TerminalSize::default()
        })
        .expect("new terminal");
        let frame = engine.render_frame().expect("initial frame");
        let mut pane = PaneReplica::new(engine, frame);
        let displayed = Rc::clone(&pane.frame);

        assert_eq!(
            pane.apply_output(1, b"one ".to_vec(), no_parser)
                .expect("first output"),
            PaneOutputUpdate::Applied
        );
        assert_eq!(
            pane.apply_output(2, b"two".to_vec(), no_parser)
                .expect("second output"),
            PaneOutputUpdate::Applied
        );

        assert!(Rc::ptr_eq(&displayed, &pane.frame));
        assert!(!terminal_frame_text(&displayed).contains("one two"));

        pane.publish_frame().expect("publish frame");

        assert!(!Rc::ptr_eq(&displayed, &pane.frame));
        assert!(!terminal_frame_text(&displayed).contains("one two"));
        assert!(terminal_frame_text(&pane.frame).contains("one two"));
    }

    #[test]
    fn workspace_updates_preserve_gui_local_terminal_selection() {
        let pane_id = PaneId::new();
        let mut local_engine = GhosttyEngine::new(TerminalSize {
            cols: 20,
            rows: 4,
            ..TerminalSize::default()
        })
        .expect("local terminal");
        local_engine
            .apply_output(1, b"hello world")
            .expect("local output");
        local_engine
            .set_selection(Some(TerminalSelection {
                anchor: mux_terminal::TerminalPoint { column: 0, row: 0 },
                focus: mux_terminal::TerminalPoint { column: 4, row: 0 },
                rectangular: false,
            }))
            .expect("local selection");
        let local_frame = local_engine.render_frame().expect("local frame");
        let local_replica = PaneReplica::new(local_engine, local_frame);
        let displayed = Rc::clone(&local_replica.frame);

        let mut daemon_engine = GhosttyEngine::new(TerminalSize {
            cols: 20,
            rows: 4,
            ..TerminalSize::default()
        })
        .expect("daemon terminal");
        daemon_engine
            .apply_output(1, b"hello world")
            .expect("daemon output");
        let attachment = PaneAttachment {
            pane_id,
            terminal: daemon_engine.attachment().expect("daemon attachment"),
            exit_status: None,
            title: None,
            program: None,
            command_endings: Vec::new(),
        };
        let reconciled = reconcile_pane_replicas(
            HashMap::from([(pane_id, local_replica)]),
            &[attachment],
            &GhosttyTheme::default(),
            false,
        )
        .expect("reconcile workspace update");
        let preserved = reconciled.get(&pane_id).expect("preserved pane");

        assert!(Rc::ptr_eq(&displayed, &preserved.frame));
        assert_eq!(
            preserved
                .with_engine(|engine| engine.selected_text())
                .expect("selected text"),
            Some("hello".to_owned())
        );
    }

    #[test]
    fn workspace_updates_rebuild_a_terminal_replica_that_fell_behind() {
        let pane_id = PaneId::new();
        let size = TerminalSize {
            cols: 20,
            rows: 4,
            ..TerminalSize::default()
        };
        let mut local_engine = GhosttyEngine::new(size).expect("local terminal");
        local_engine.apply_output(1, b"one ").expect("local output");
        let local_frame = local_engine.render_frame().expect("local frame");
        let local_replica = PaneReplica::new(local_engine, local_frame);
        let displayed = Rc::clone(&local_replica.frame);

        let mut daemon_engine = GhosttyEngine::new(size).expect("daemon terminal");
        daemon_engine
            .apply_output(1, b"one ")
            .expect("first daemon output");
        daemon_engine
            .apply_output(2, b"two")
            .expect("second daemon output");
        let attachment = PaneAttachment {
            pane_id,
            terminal: daemon_engine.attachment().expect("daemon attachment"),
            exit_status: None,
            title: None,
            program: None,
            command_endings: Vec::new(),
        };

        let mut reconciled = reconcile_pane_replicas(
            HashMap::from([(pane_id, local_replica)]),
            &[attachment],
            &GhosttyTheme::default(),
            false,
        )
        .expect("reconcile workspace update");
        let repaired = reconciled.get_mut(&pane_id).expect("repaired pane");

        assert!(!Rc::ptr_eq(&displayed, &repaired.frame));
        assert!(terminal_frame_text(&repaired.frame).contains("one two"));
        assert_eq!(
            repaired
                .apply_output(3, b" three".to_vec(), no_parser)
                .expect("next live output"),
            PaneOutputUpdate::Applied
        );
    }

    #[test]
    fn workspace_updates_keep_a_replica_whose_output_is_still_coming() {
        let pane_id = PaneId::new();
        let size = TerminalSize {
            cols: 20,
            rows: 4,
            ..TerminalSize::default()
        };
        let mut local_engine = GhosttyEngine::new(size).expect("local terminal");
        local_engine.apply_output(1, b"one ").expect("local output");
        let local_frame = local_engine.render_frame().expect("local frame");
        let local_replica = PaneReplica::new(local_engine, local_frame);
        let displayed = Rc::clone(&local_replica.frame);

        let mut daemon_engine = GhosttyEngine::new(size).expect("daemon terminal");
        daemon_engine
            .apply_output(1, b"one ")
            .expect("first daemon output");
        daemon_engine
            .apply_output(2, b"two")
            .expect("second daemon output");
        let attachment = PaneAttachment {
            pane_id,
            terminal: daemon_engine.attachment().expect("daemon attachment"),
            exit_status: None,
            title: None,
            program: None,
            command_endings: Vec::new(),
        };

        let mut reconciled = reconcile_pane_replicas(
            HashMap::from([(pane_id, local_replica)]),
            &[attachment],
            &GhosttyTheme::default(),
            true,
        )
        .expect("reconcile workspace update");
        let kept = reconciled.get_mut(&pane_id).expect("kept pane");

        assert!(Rc::ptr_eq(&displayed, &kept.frame));
        assert_eq!(
            kept.apply_output(2, b"two".to_vec(), no_parser)
                .expect("output still coming"),
            PaneOutputUpdate::Applied
        );
        kept.publish_frame().expect("frame");
        assert!(terminal_frame_text(&kept.frame).contains("one two"));
    }

    #[test]
    fn terminal_replicas_ignore_already_applied_output() {
        let mut engine = GhosttyEngine::new(TerminalSize::default()).expect("terminal");
        engine.apply_output(1, b"once").expect("initial output");
        let frame = engine.render_frame().expect("frame");
        let mut pane = PaneReplica::new(engine, frame);

        assert_eq!(
            pane.apply_output(1, b"once".to_vec(), no_parser)
                .expect("duplicate output"),
            PaneOutputUpdate::Duplicate
        );
        assert_eq!(pane.with_engine(|engine| engine.next_output_sequence()), 2);
    }

    #[test]
    fn terminal_replicas_report_a_gap_without_advancing_the_engine() {
        let mut engine = GhosttyEngine::new(TerminalSize::default()).expect("terminal");
        let frame = engine.render_frame().expect("frame");
        let mut pane = PaneReplica::new(engine, frame);

        assert_eq!(
            pane.apply_output(2, b"late".to_vec(), no_parser)
                .expect("detect gap"),
            PaneOutputUpdate::Gap {
                expected: 1,
                actual: 2,
            }
        );
        assert_eq!(pane.with_engine(|engine| engine.next_output_sequence()), 1);
        assert_eq!(
            pane.apply_output(1, b"on time".to_vec(), no_parser)
                .expect("recover in order"),
            PaneOutputUpdate::Applied
        );
        assert_eq!(pane.with_engine(|engine| engine.next_output_sequence()), 2);
    }

    #[test]
    fn inconsistent_attachment_sequence_is_rejected() {
        let pane_id = PaneId::new();
        let mut engine = GhosttyEngine::new(TerminalSize::default()).expect("terminal");
        engine.apply_output(1, b"checkpointed").expect("output");
        let mut terminal = engine.attachment().expect("attachment");
        terminal.next_sequence = 1;
        let pane = PaneAttachment {
            pane_id,
            terminal,
            exit_status: None,
            title: None,
            program: None,
            command_endings: Vec::new(),
        };

        let Err(error) = super::restore_pane_replica(&pane, &GhosttyTheme::default()) else {
            panic!("an attachment cursor that disagrees with its checkpoint must be rejected");
        };
        assert!(error.to_string().contains("invalid terminal attachment"));
    }

    #[test]
    fn precise_scroll_accumulates_sub_row_motion() {
        let mut scroll = PaneScrollState::default();

        assert_eq!(scroll.accumulate(0.35, true), 0);
        assert_eq!(scroll.accumulate(0.35, false), 0);
        assert_eq!(scroll.accumulate(0.35, false), 1);
        assert!((scroll.fractional_rows - 0.05).abs() < f32::EPSILON * 4.0);
    }

    #[test]
    fn precise_scroll_reversal_drops_opposing_residue() {
        let mut scroll = PaneScrollState::default();

        assert_eq!(scroll.accumulate(0.8, true), 0);
        assert_eq!(scroll.accumulate(-0.25, false), 0);
        assert!((scroll.fractional_rows + 0.25).abs() < f32::EPSILON);
        assert_eq!(scroll.accumulate(-0.8, false), -1);
    }

    #[test]
    fn a_new_scroll_gesture_does_not_inherit_old_residue() {
        let mut scroll = PaneScrollState::default();

        assert_eq!(scroll.accumulate(0.8, true), 0);
        assert_eq!(scroll.accumulate(0.25, true), 0);
        assert!((scroll.fractional_rows - 0.25).abs() < f32::EPSILON);
    }

    #[test]
    fn hidden_and_replaced_panes_do_not_request_live_frames() {
        let left = mux_workspace::PaneId::new();
        let right = mux_workspace::PaneId::new();
        let mut session =
            mux_workspace::Session::with_panes("performance", &[left, right]).expect("session");

        assert!(!pane_needs_live_frame(&session, Some(left), left));
        assert!(pane_needs_live_frame(&session, Some(left), right));

        session.active_tab_mut().expect("active tab").zoomed_pane = Some(left);
        assert!(!pane_needs_live_frame(&session, None, right));
        assert!(pane_needs_live_frame(&session, None, left));
    }

    #[test]
    fn text_sizes_read_in_whole_points() {
        assert_eq!(super::font_size_words(14.0), "14 pt");
        assert_eq!(super::font_size_words(13.5), "13.5 pt");
    }
}
