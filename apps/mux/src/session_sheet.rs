//! Unified Teleport (Hosts & Sessions) sheet.
//!
//! Drops from the strip's dot-matrix name (`⌃s`, `⌘⇧H`, or clicking the mark).
//! Lists sessions on the active host ("This Mac" or the attached remote) and
//! every Tailnet, `~/.ssh/config`, and saved host in one warm charcoal slab:
//! peach mark on the chosen row, live status dots, RTT ms, `mux`/`ssh` pills,
//! waiting-agent counts in peach, and inline-row actions with zero modal dialogs.

use mux_hosts::{CatalogHost, HostProbeState, HostSource};

use super::*;

const SHEET_WIDTH: f32 = 520.0;
const ROW_HEIGHT: f32 = 30.0;
const MAX_LIST_HEIGHT: f32 = 420.0;

/// A selectable row in the unified Teleport sheet.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum TeleportRow {
    Session(SessionId),
    LocalHost,
    RemoteHost(String),
}

/// Inline confirmation state inside the Teleport sheet (no modal dialogs).
#[derive(Clone, Debug, Eq, PartialEq)]
enum InlineConfirm {
    EndSession(SessionId),
    RemoveHost(String),
}

pub(super) struct SessionSheet {
    focus: FocusHandle,
    /// The row keys act on, tracked by stable identity so live probe updates
    /// or renames do not jump the cursor away. `None` picks the active session.
    selected: Option<TeleportRow>,
    rename: Option<SessionRename>,
    add_host: Option<InlineHostAdd>,
    confirm: Option<InlineConfirm>,
    scroll: ScrollHandle,
}

struct SessionRename {
    session_id: SessionId,
    input: Entity<InputState>,
    _subscription: gpui::Subscription,
}

struct InlineHostAdd {
    input: Entity<InputState>,
    error: Option<String>,
    _subscription: gpui::Subscription,
}

/// Build the flat navigable list of rows for the Teleport sheet.
#[must_use]
fn build_teleport_rows(
    sessions: &[SessionSummary],
    hosts: &[&CatalogHost],
    is_remote: bool,
) -> Vec<TeleportRow> {
    let mut rows = Vec::with_capacity(sessions.len() + hosts.len() + usize::from(is_remote));
    for session in sessions {
        rows.push(TeleportRow::Session(session.id));
    }
    if is_remote {
        rows.push(TeleportRow::LocalHost);
    }
    for host in hosts {
        rows.push(TeleportRow::RemoteHost(host.entry.id.clone()));
    }
    rows
}

/// Resolve the selected index within `rows`, preferring the explicitly chosen
/// row, then the current session, then the first row.
#[must_use]
fn resolve_selected_row(
    rows: &[TeleportRow],
    selected: Option<&TeleportRow>,
    current_session: Option<SessionId>,
) -> Option<usize> {
    if rows.is_empty() {
        return None;
    }
    if let Some(target) = selected
        && let Some(index) = rows.iter().position(|row| row == target)
    {
        return Some(index);
    }
    if let Some(session_id) = current_session
        && let Some(index) = rows
            .iter()
            .position(|row| *row == TeleportRow::Session(session_id))
    {
        return Some(index);
    }
    Some(0)
}

/// Step selection by `delta` with wrap-around across sessions and hosts.
#[must_use]
fn step_teleport_selection(
    rows: &[TeleportRow],
    selected: Option<&TeleportRow>,
    current_session: Option<SessionId>,
    delta: isize,
) -> Option<TeleportRow> {
    let index = resolve_selected_row(rows, selected, current_session)?;
    let next = wrapping_step(index, delta, rows.len());
    rows.get(next).cloned()
}

impl MuxApp {
    /// Open the Teleport sheet, or close it if it is open.
    pub(super) fn toggle_session_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.session_sheet.is_some() {
            self.close_session_sheet(window, cx);
            return;
        }
        self.palette = None;
        self.settings_sheet = None;
        self.backend.send(CommandMessage::ListSessions);
        self.backend.send(CommandMessage::DiscoverHosts);
        let focus = cx.focus_handle();
        let deferred = focus.clone();
        window.on_next_frame(move |window, cx| deferred.focus(window, cx));
        self.session_sheet = Some(SessionSheet {
            focus,
            selected: None,
            rename: None,
            add_host: None,
            confirm: None,
            scroll: ScrollHandle::new(),
        });
        self.mode = InputMode::Normal;
        cx.notify();
    }

    pub(super) fn close_session_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.session_sheet.take().is_some() {
            self.restore_keyboard(window, cx);
            cx.notify();
        }
    }

    /// Give the keyboard back to the focused pane: its composer when it is
    /// showing an agent, else its shell.
    pub(super) fn restore_keyboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.fleet_roster_has_keys() {
            self.focus_fleet_roster(window, cx);
        } else if self
            .active_agent_pane()
            .is_some_and(|pane_id| Some(pane_id) == self.focused_pane_id())
        {
            self.focus_agent_composer(window);
        } else {
            self.focus_handle.focus(window, cx);
        }
    }

    fn teleport_rows(&self) -> Vec<TeleportRow> {
        let sorted_hosts = self.host_catalog.sorted_hosts();
        build_teleport_rows(
            &self.sessions,
            &sorted_hosts,
            self.active_host.target.is_remote(),
        )
    }

    fn session_sheet_choice(&self) -> Option<TeleportRow> {
        let sheet = self.session_sheet.as_ref()?;
        let rows = self.teleport_rows();
        let current = self.session.as_ref().map(|session| session.id);
        let index = resolve_selected_row(&rows, sheet.selected.as_ref(), current)?;
        rows.get(index).cloned()
    }

    fn catalog_host_by_id(&self, host_id: &str) -> Option<&CatalogHost> {
        self.host_catalog
            .hosts
            .iter()
            .find(|host| host.entry.id.eq_ignore_ascii_case(host_id))
    }

    #[allow(clippy::too_many_lines)]
    pub(super) fn session_sheet_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.as_str();
        let Some(sheet) = self.session_sheet.as_mut() else {
            return;
        };
        if sheet.rename.is_some() {
            if key == "escape" {
                sheet.rename = None;
                sheet.focus.focus(window, cx);
                cx.stop_propagation();
                cx.notify();
            }
            return;
        }
        if sheet.add_host.is_some() {
            if key == "escape" {
                sheet.add_host = None;
                sheet.focus.focus(window, cx);
                cx.stop_propagation();
                cx.notify();
            }
            return;
        }
        if let Some(confirm) = sheet.confirm.clone() {
            match key {
                "y" | "enter" => {
                    sheet.confirm = None;
                    match confirm {
                        InlineConfirm::EndSession(session_id) => {
                            self.backend.send(CommandMessage::KillSession(session_id));
                        }
                        InlineConfirm::RemoveHost(host_id) => {
                            self.backend
                                .send(CommandMessage::RemoveHost { id: host_id });
                        }
                    }
                }
                "n" | "escape" => sheet.confirm = None,
                _ => {}
            }
            cx.stop_propagation();
            cx.notify();
            return;
        }

        let toggles = key_chord(&event.keystroke).is_some_and(|chord| {
            self.keymap.resolve(InputMode::Normal, chord) == Some(&Action::OpenSessionSwitcher)
        });
        let cmd_shift_h = event.keystroke.modifiers.platform
            && event.keystroke.modifiers.shift
            && key.eq_ignore_ascii_case("h");
        if toggles || cmd_shift_h || key == "escape" {
            self.close_session_sheet(window, cx);
            cx.stop_propagation();
            return;
        }

        // `Cmd+Return` opens the chosen host in a new Mux window!
        if key == "enter"
            && event.keystroke.modifiers.platform
            && !event.keystroke.modifiers.control
            && !event.keystroke.modifiers.alt
        {
            self.open_teleport_choice_in_new_window(window, cx);
            cx.stop_propagation();
            cx.notify();
            return;
        }

        if event.keystroke.modifiers.modified() {
            return;
        }
        match key {
            "up" | "k" => self.move_session_sheet(-1),
            "down" | "j" => self.move_session_sheet(1),
            "enter" => self.activate_teleport_choice(window, cx),
            "n" => self.new_session_from_sheet(window, cx),
            "r" => self.rename_session_in_sheet(window, cx),
            "a" => self.start_inline_add_host(window, cx),
            "d" => {
                self.backend.send(CommandMessage::DiscoverHosts);
                self.say_in_strip("refreshing Tailnet & SSH hosts…", false, cx);
            }
            "l" => self.jump_to_local_from_sheet(window, cx),
            "x" => self.arm_inline_delete_in_sheet(cx),
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn move_session_sheet(&mut self, delta: isize) {
        let rows = self.teleport_rows();
        let current = self.session.as_ref().map(|session| session.id);
        let selected = self
            .session_sheet
            .as_ref()
            .and_then(|sheet| sheet.selected.as_ref());
        let next = step_teleport_selection(&rows, selected, current, delta);
        if let Some(sheet) = self.session_sheet.as_mut() {
            sheet.selected = next;
        }
    }

    fn activate_teleport_choice(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(choice) = self.session_sheet_choice() else {
            return;
        };
        match choice {
            TeleportRow::Session(session_id) => {
                if self.session.as_ref().map(|session| session.id) != Some(session_id) {
                    self.backend.send(CommandMessage::AttachSession(session_id));
                }
                self.close_session_sheet(window, cx);
            }
            TeleportRow::LocalHost => {
                self.jump_to_local_from_sheet(window, cx);
            }
            TeleportRow::RemoteHost(host_id) => {
                let Some(entry) = self
                    .catalog_host_by_id(&host_id)
                    .map(|host| host.entry.clone())
                else {
                    return;
                };
                if self.active_host.target.id() == Some(entry.id.as_str()) {
                    self.close_session_sheet(window, cx);
                    return;
                }
                self.close_session_sheet(window, cx);
                self.teleport_to_host(hosts::HostTarget::Remote(entry), None, None, cx);
            }
        }
    }

    fn open_teleport_choice_in_new_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(choice) = self.session_sheet_choice() else {
            return;
        };
        match choice {
            TeleportRow::RemoteHost(host_id) => {
                let Some(entry) = self
                    .catalog_host_by_id(&host_id)
                    .map(|host| host.entry.clone())
                else {
                    return;
                };
                let spec = if entry.source == HostSource::Saved {
                    entry.id.clone()
                } else {
                    entry.to_uri()
                };
                match hosts::spawn_window_for_host(&spec, self.state_dir.as_deref()) {
                    Ok(()) => {
                        self.say_in_strip(
                            format!("opened {} in a new window", entry.label),
                            false,
                            cx,
                        );
                        self.close_session_sheet(window, cx);
                    }
                    Err(error) => {
                        self.say_in_strip(format!("couldn't open window: {error}"), true, cx);
                    }
                }
            }
            TeleportRow::LocalHost | TeleportRow::Session(_) => {
                self.activate_teleport_choice(window, cx);
            }
        }
    }

    fn jump_to_local_from_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_session_sheet(window, cx);
        if self.active_host.target.is_remote() {
            self.teleport_to_host(hosts::HostTarget::Local, None, None, cx);
        } else {
            self.say_in_strip("already on This Mac", false, cx);
        }
    }

    fn arm_inline_delete_in_sheet(&mut self, cx: &mut Context<Self>) {
        let Some(choice) = self.session_sheet_choice() else {
            return;
        };
        match choice {
            TeleportRow::Session(session_id) => {
                if let Some(sheet) = self.session_sheet.as_mut() {
                    sheet.confirm = Some(InlineConfirm::EndSession(session_id));
                }
            }
            TeleportRow::RemoteHost(host_id) => {
                let is_saved = self
                    .catalog_host_by_id(&host_id)
                    .is_some_and(|host| host.entry.source == HostSource::Saved);
                if is_saved {
                    if let Some(sheet) = self.session_sheet.as_mut() {
                        sheet.confirm = Some(InlineConfirm::RemoveHost(host_id));
                    }
                } else {
                    self.say_in_strip("only saved hosts can be removed", false, cx);
                }
            }
            TeleportRow::LocalHost => {}
        }
    }

    fn new_session_from_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.start_session_here();
        self.close_session_sheet(window, cx);
    }

    /// A fresh session with one shell, started where the focused pane is.
    pub(super) fn start_session_here(&mut self) {
        let Some(pane_id) = self.focused_pane_id() else {
            return;
        };
        let mut number = self.sessions.len() + 1;
        let name = loop {
            let candidate = format!("session-{number}");
            if !self
                .sessions
                .iter()
                .any(|session| session.name == candidate)
            {
                break candidate;
            }
            number += 1;
        };
        self.backend
            .send(CommandMessage::CreateSessionForPane { name, pane_id });
    }

    fn rename_session_in_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(TeleportRow::Session(session_id)) = self.session_sheet_choice() else {
            return;
        };
        let Some(session) = self
            .sessions
            .iter()
            .find(|session| session.id == session_id)
            .cloned()
        else {
            return;
        };
        let input = cx.new(|cx| {
            let mut input = InputState::new(window, cx);
            input.set_value(session.name.clone(), window, cx);
            input.select_all(window, cx);
            input
        });
        let subscription = cx.subscribe_in(
            &input,
            window,
            move |this, input, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { .. } | InputEvent::Blur => {
                    let name = input.read(cx).value().trim().to_owned();
                    let taken = this.session_name_taken(session_id, &name);
                    if taken && matches!(event, InputEvent::PressEnter { .. }) {
                        return;
                    }
                    let Some(sheet) = this.session_sheet.as_mut() else {
                        return;
                    };
                    if sheet.rename.take().is_none() {
                        return;
                    }
                    if !taken && !name.is_empty() && name != session.name {
                        this.backend
                            .send(CommandMessage::RenameSession { session_id, name });
                    }
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        sheet.focus.focus(window, cx);
                    }
                    cx.notify();
                }
                InputEvent::Change => cx.notify(),
                InputEvent::Focus => {}
            },
        );
        let focus = input.clone();
        window.on_next_frame(move |window, cx| {
            focus.update(cx, |input, cx| input.focus(window, cx));
        });
        if let Some(sheet) = self.session_sheet.as_mut() {
            sheet.selected = Some(TeleportRow::Session(session_id));
            sheet.rename = Some(SessionRename {
                session_id,
                input,
                _subscription: subscription,
            });
        }
    }

    fn start_inline_add_host(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("alias uri (e.g. studio ssh://ryan@studio)")
        });
        let subscription = cx.subscribe_in(
            &input,
            window,
            move |this, input, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { .. } => {
                    let raw = input.read(cx).value().to_string();
                    match hosts::parse_inline_host_input(&raw) {
                        Ok(entry) => {
                            let id = entry.id.clone();
                            this.backend.send(CommandMessage::SaveHost(entry));
                            if let Some(sheet) = this.session_sheet.as_mut() {
                                sheet.add_host = None;
                                sheet.selected = Some(TeleportRow::RemoteHost(id));
                                sheet.focus.focus(window, cx);
                            }
                        }
                        Err(error) => {
                            if let Some(sheet) = this.session_sheet.as_mut()
                                && let Some(add) = sheet.add_host.as_mut()
                            {
                                add.error = Some(error.to_string());
                            }
                        }
                    }
                    cx.notify();
                }
                InputEvent::Blur => {
                    if let Some(sheet) = this.session_sheet.as_mut() {
                        sheet.add_host = None;
                    }
                    cx.notify();
                }
                InputEvent::Change => {
                    if let Some(sheet) = this.session_sheet.as_mut()
                        && let Some(add) = sheet.add_host.as_mut()
                    {
                        add.error = None;
                    }
                    cx.notify();
                }
                InputEvent::Focus => {}
            },
        );
        let focus = input.clone();
        window.on_next_frame(move |window, cx| {
            focus.update(cx, |input, cx| input.focus(window, cx));
        });
        if let Some(sheet) = self.session_sheet.as_mut() {
            sheet.confirm = None;
            sheet.add_host = Some(InlineHostAdd {
                input,
                error: None,
                _subscription: subscription,
            });
        }
    }

    /// Another session already goes by `name`, which the daemon would refuse.
    fn session_name_taken(&self, session_id: SessionId, name: &str) -> bool {
        self.sessions
            .iter()
            .any(|session| session.id != session_id && session.name == name)
    }

    /// The Teleport sheet over everything, under the strip's right end, with a
    /// clear backdrop that closes it when clicked.
    #[allow(clippy::too_many_lines)]
    pub(super) fn render_session_sheet(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let sheet = self.session_sheet.as_ref()?;
        let current_session = self.session.as_ref().map(|session| session.id);
        let chosen = self.session_sheet_choice();
        let sorted_hosts = self.host_catalog.sorted_hosts();
        let is_remote = self.active_host.target.is_remote();

        let mut list = v_flex()
            .id("teleport-sheet-rows")
            .max_h(px(MAX_LIST_HEIGHT))
            .overflow_y_scroll()
            .track_scroll(&sheet.scroll)
            .gap(px(2.0));

        // Section 1: Sessions on the active host.
        let session_header = if is_remote {
            format!("{} · sessions", self.active_host.target.label())
        } else {
            "This Mac · sessions".to_owned()
        };
        list = list.child(section_label(session_header, false));
        if self.sessions.is_empty() {
            list = list.child(
                h_flex()
                    .h(px(ROW_HEIGHT))
                    .pl(px(24.0))
                    .text_color(color(FAINT_TEXT))
                    .child("looking for sessions…"),
            );
        }
        for session in &self.sessions {
            list = list.child(Self::session_sheet_line(
                sheet,
                session,
                chosen == Some(TeleportRow::Session(session.id)),
                current_session == Some(session.id),
                cx,
            ));
        }

        // Section 2: Tailnet & Saved Hosts.
        let hosts_heading = if self.host_catalog.tailscale_available {
            "Tailnet & saved hosts".to_owned()
        } else {
            "SSH & saved hosts".to_owned()
        };
        list = list.child(section_label(hosts_heading, true));

        if is_remote {
            list = list.child(Self::local_host_line(
                chosen == Some(TeleportRow::LocalHost),
                cx,
            ));
        }

        if let Some(add_host) = &sheet.add_host {
            list = list.child(Self::inline_add_host_row(add_host));
        }

        if sorted_hosts.is_empty() && sheet.add_host.is_none() {
            list = list.child(
                h_flex()
                    .h(px(ROW_HEIGHT))
                    .pl(px(24.0))
                    .text_size(px(12.0))
                    .text_color(color(FAINT_TEXT))
                    .child("no remote hosts yet · press a to add one"),
            );
        } else {
            for host in &sorted_hosts {
                let row_chosen = chosen == Some(TeleportRow::RemoteHost(host.entry.id.clone()));
                let active_here = self.active_host.target.id() == Some(host.entry.id.as_str());
                list = list.child(Self::host_sheet_line(
                    sheet,
                    host,
                    row_chosen,
                    active_here,
                    cx,
                ));
            }
        }

        let subtitle = if is_remote {
            format!("on {}", self.active_host.target.label())
        } else {
            "hosts & sessions".to_owned()
        };

        let panel = v_flex()
            .id("session-sheet")
            .track_focus(&sheet.focus)
            .on_key_down(cx.listener(Self::session_sheet_key))
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .absolute()
            .top(px(layout::TAB_BAR_HEIGHT + 2.0))
            .right(px(layout::WORKSPACE_INSET))
            .w(px(SHEET_WIDTH))
            .p(px(6.0))
            .pb(px(10.0))
            .gap(px(6.0))
            .rounded(px(12.0))
            .border_1()
            .border_color(hairline(0.10))
            .bg(color(SURFACE))
            .shadow_lg()
            .font_family(EMBEDDED_TERMINAL_FONT)
            .text_size(px(13.0))
            .text_color(color(TEXT))
            .child(
                h_flex()
                    .h(px(28.0))
                    .pl(px(24.0))
                    .pr(px(10.0))
                    .justify_between()
                    .child(div().font_weight(FontWeight::BOLD).child("teleport"))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(color(FAINT_TEXT))
                            .child(subtitle),
                    ),
            )
            .child(list)
            .child(teleport_sheet_hints(
                sheet,
                chosen.as_ref(),
                is_remote,
                self.session_sheet_taken_name(cx),
            ));

        let panel = if self.motion == MotionPreference::Reduced {
            panel.into_any_element()
        } else {
            panel
                .with_animation(
                    "session-sheet-in",
                    interface_animation(140),
                    |panel, delta| {
                        panel
                            .opacity(delta)
                            .top(px(layout::TAB_BAR_HEIGHT + 2.0 - 6.0 * (1.0 - delta)))
                    },
                )
                .into_any_element()
        };
        Some(
            div()
                .id("session-sheet-backdrop")
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .occlude()
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(|this, _, window, cx| this.close_session_sheet(window, cx)),
                )
                .child(panel)
                .into_any_element(),
        )
    }

    fn session_sheet_taken_name(&self, cx: &App) -> Option<String> {
        let rename = self.session_sheet.as_ref()?.rename.as_ref()?;
        let name = rename.input.read(cx).value().trim().to_owned();
        self.session_name_taken(rename.session_id, &name)
            .then_some(name)
    }

    fn local_host_line(chosen: bool, cx: &mut Context<Self>) -> gpui::AnyElement {
        h_flex()
            .id("teleport-host-local")
            .relative()
            .h(px(ROW_HEIGHT))
            .pl(px(24.0))
            .pr(px(10.0))
            .gap(px(10.0))
            .items_center()
            .rounded(px(6.0))
            .cursor_pointer()
            .when(chosen, |line| line.bg(wash(0.08)))
            .when(!chosen, |line| line.hover(|line| line.bg(wash(0.04))))
            .on_click(cx.listener(|this, _, window, cx| {
                this.jump_to_local_from_sheet(window, cx);
            }))
            .child(
                div()
                    .absolute()
                    .left(px(8.0))
                    .text_color(color(SIGNAL))
                    .when(!chosen, gpui::Styled::invisible)
                    .child("›"),
            )
            .child(div().size(px(6.0)).rounded_full().bg(color(SAGE)))
            .child(
                div()
                    .when(chosen, |name| name.font_weight(FontWeight::BOLD))
                    .child("This Mac"),
            )
            .child(div().flex_1())
            .child(
                div()
                    .flex_none()
                    .text_size(px(11.5))
                    .text_color(color(FAINT_TEXT))
                    .child("local"),
            )
            .into_any_element()
    }

    fn inline_add_host_row(add_host: &InlineHostAdd) -> gpui::AnyElement {
        h_flex()
            .relative()
            .h(px(ROW_HEIGHT))
            .pl(px(24.0))
            .pr(px(10.0))
            .gap(px(8.0))
            .items_center()
            .rounded(px(6.0))
            .bg(wash(0.08))
            .child(
                div()
                    .absolute()
                    .left(px(8.0))
                    .text_color(color(SIGNAL))
                    .child("+"),
            )
            .child(
                div().flex_1().min_w_0().relative().left(px(-4.0)).child(
                    Input::new(&add_host.input)
                        .appearance(false)
                        .xsmall()
                        .font_family(EMBEDDED_TERMINAL_FONT)
                        .text_size(px(13.0))
                        .text_color(color(TEXT)),
                ),
            )
            .into_any_element()
    }

    #[allow(clippy::too_many_lines)]
    fn host_sheet_line(
        sheet: &SessionSheet,
        host: &CatalogHost,
        chosen: bool,
        active_here: bool,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let host_id = host.entry.id.clone();
        let click_id = host_id.clone();
        let removing = sheet.confirm == Some(InlineConfirm::RemoveHost(host_id.clone()));

        let HostProbeBadges {
            dot_color,
            mode_pill,
            rtt_text,
            sessions_text,
            waiting_count,
        } = host_probe_badges(host);

        h_flex()
            .id(SharedString::from(format!("teleport-host-{host_id}")))
            .relative()
            .h(px(ROW_HEIGHT))
            .pl(px(24.0))
            .pr(px(10.0))
            .gap(px(8.0))
            .items_center()
            .rounded(px(6.0))
            .cursor_pointer()
            .when(chosen, |line| line.bg(wash(0.08)))
            .when(!chosen, |line| line.hover(|line| line.bg(wash(0.04))))
            .on_click(
                cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                    if let Some(sheet) = this.session_sheet.as_mut() {
                        sheet.selected = Some(TeleportRow::RemoteHost(click_id.clone()));
                    }
                    if event.modifiers().platform {
                        this.open_teleport_choice_in_new_window(window, cx);
                    } else {
                        this.activate_teleport_choice(window, cx);
                    }
                }),
            )
            .child(
                div()
                    .absolute()
                    .left(px(8.0))
                    .text_color(color(SIGNAL))
                    .when(!chosen, gpui::Styled::invisible)
                    .child("›"),
            )
            .child(div().flex_none().size(px(6.0)).rounded_full().bg(dot_color))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .when(chosen, |name| name.font_weight(FontWeight::BOLD))
                    .when(removing, |name| name.text_color(color(SIGNAL)))
                    .child(if removing {
                        format!("remove {}?", host.entry.label)
                    } else {
                        host.entry.label.clone()
                    }),
            )
            .when(active_here && !removing, |line| {
                line.child(
                    div()
                        .flex_none()
                        .text_size(px(11.5))
                        .text_color(color(SAGE))
                        .child("here"),
                )
            })
            .child(div().flex_1())
            .when(removing, |line| {
                line.child(
                    div()
                        .flex_none()
                        .text_size(px(12.0))
                        .text_color(color(FAINT_TEXT))
                        .child("removes from hosts.json"),
                )
            })
            .when(!removing, |line| {
                line.when(waiting_count > 0, |line| {
                    line.child(
                        div()
                            .flex_none()
                            .px(px(5.0))
                            .py(px(1.0))
                            .rounded(px(4.0))
                            .bg(color(SIGNAL).opacity(0.16))
                            .text_size(px(11.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(color(SIGNAL))
                            .child(format!("{waiting_count} waiting")),
                    )
                })
                .when_some(sessions_text, |line, text| {
                    line.child(
                        div()
                            .flex_none()
                            .text_size(px(11.5))
                            .text_color(color(FAINT_TEXT))
                            .child(text),
                    )
                })
                .when_some(rtt_text, |line, text| {
                    line.child(
                        div()
                            .flex_none()
                            .text_size(px(11.5))
                            .text_color(color(FAINT_TEXT))
                            .child(text),
                    )
                })
                .when_some(mode_pill, |line, (pill, pill_color)| {
                    line.child(
                        div()
                            .flex_none()
                            .px(px(5.0))
                            .py(px(1.0))
                            .rounded(px(4.0))
                            .bg(pill_color.opacity(0.14))
                            .text_size(px(10.5))
                            .text_color(pill_color)
                            .child(pill),
                    )
                })
            })
            .into_any_element()
    }

    fn session_sheet_line(
        sheet: &SessionSheet,
        session: &SessionSummary,
        chosen: bool,
        current: bool,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let session_id = session.id;
        let ending = sheet.confirm == Some(InlineConfirm::EndSession(session_id));
        let mut line = h_flex()
            .id(SharedString::from(format!("session-line-{session_id}")))
            .relative()
            .h(px(ROW_HEIGHT))
            .pl(px(24.0))
            .pr(px(10.0))
            .gap(px(12.0))
            .items_center()
            .rounded(px(6.0))
            .cursor_pointer()
            .when(chosen, |line| line.bg(wash(0.08)))
            .when(!chosen, |line| line.hover(|line| line.bg(wash(0.04))))
            .on_click(cx.listener(move |this, _, window, cx| {
                if let Some(sheet) = this.session_sheet.as_mut() {
                    sheet.selected = Some(TeleportRow::Session(session_id));
                }
                this.activate_teleport_choice(window, cx);
            }))
            .child(
                div()
                    .absolute()
                    .left(px(8.0))
                    .text_color(color(SIGNAL))
                    .when(!chosen, gpui::Styled::invisible)
                    .child("›"),
            );
        if let Some(rename) = sheet
            .rename
            .as_ref()
            .filter(|rename| rename.session_id == session_id)
        {
            line = line.child(
                div().flex_1().min_w_0().relative().left(px(-4.0)).child(
                    Input::new(&rename.input)
                        .appearance(false)
                        .xsmall()
                        .font_family(EMBEDDED_TERMINAL_FONT)
                        .text_size(px(13.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(color(TEXT)),
                ),
            );
        } else {
            line = line
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .when(chosen, |name| name.font_weight(FontWeight::BOLD))
                        .when(ending, |name| name.text_color(color(SIGNAL)))
                        .child(if ending {
                            format!("end {}?", session.name)
                        } else {
                            session.name.clone()
                        }),
                )
                .when(current && !ending, |line| {
                    line.child(div().flex_none().text_color(color(SAGE)).child("current"))
                })
                .child(div().flex_1());
        }
        line.child(
            div()
                .flex_none()
                .text_color(color(FAINT_TEXT))
                .child(if ending {
                    "its shells exit".to_owned()
                } else {
                    format_session_pane_count(session.pane_count)
                }),
        )
        .into_any_element()
    }
}

fn section_label(title: String, spaced: bool) -> impl IntoElement {
    h_flex()
        .h(px(22.0))
        .when(spaced, |row| row.mt(px(6.0)))
        .pl(px(24.0))
        .pr(px(10.0))
        .gap(px(8.0))
        .items_center()
        .text_size(px(11.5))
        .text_color(color(FAINT_TEXT))
        .child(div().flex_none().child(title))
        .child(div().flex_1().h(px(1.0)).bg(hairline(0.05)))
}

struct HostProbeBadges {
    dot_color: Hsla,
    mode_pill: Option<(&'static str, Hsla)>,
    rtt_text: Option<String>,
    sessions_text: Option<String>,
    waiting_count: u32,
}

fn host_probe_badges(host: &CatalogHost) -> HostProbeBadges {
    match &host.probe {
        HostProbeState::NativeMuxd {
            rtt_ms,
            sessions,
            waiting_agents,
            ..
        } => {
            let dot_color = if *waiting_agents > 0 {
                color(SIGNAL)
            } else {
                host.entry
                    .ink
                    .map_or_else(|| color(SAGE), |idx| Ink::from_index(idx).color())
            };
            let sessions_text = if *sessions == 1 {
                "1 session".to_owned()
            } else {
                format!("{sessions} sessions")
            };
            HostProbeBadges {
                dot_color,
                mode_pill: Some(("mux", Ink::Teal.color())),
                rtt_text: Some(format!("{rtt_ms}ms")),
                sessions_text: Some(sessions_text),
                waiting_count: *waiting_agents,
            }
        }
        HostProbeState::CompatSsh { rtt_ms } => HostProbeBadges {
            dot_color: Ink::Gold.color(),
            mode_pill: Some(("ssh", Ink::Gold.color())),
            rtt_text: Some(format!("{rtt_ms}ms")),
            sessions_text: None,
            waiting_count: 0,
        },
        HostProbeState::AuthRequired => HostProbeBadges {
            dot_color: color(SIGNAL),
            mode_pill: Some(("auth", color(SIGNAL))),
            rtt_text: None,
            sessions_text: None,
            waiting_count: 0,
        },
        HostProbeState::ProtocolMismatch { .. } => HostProbeBadges {
            dot_color: color(SIGNAL),
            mode_pill: Some(("mismatch", color(SIGNAL))),
            rtt_text: None,
            sessions_text: None,
            waiting_count: 0,
        },
        HostProbeState::Probing => HostProbeBadges {
            dot_color: color(MUTED_TEXT),
            mode_pill: Some(("probing", color(MUTED_TEXT))),
            rtt_text: None,
            sessions_text: None,
            waiting_count: 0,
        },
        HostProbeState::Offline { .. } => {
            let pill = if host.entry.prefer_compat_ssh {
                ("ssh", color(FAINT_TEXT))
            } else {
                ("offline", color(FAINT_TEXT))
            };
            HostProbeBadges {
                dot_color: color(FAINT_TEXT).opacity(0.45),
                mode_pill: Some(pill),
                rtt_text: None,
                sessions_text: None,
                waiting_count: 0,
            }
        }
        HostProbeState::Unknown => {
            let mode_pill = host
                .entry
                .prefer_compat_ssh
                .then(|| ("ssh", Ink::Gold.color()));
            HostProbeBadges {
                dot_color: color(FAINT_TEXT),
                mode_pill,
                rtt_text: None,
                sessions_text: None,
                waiting_count: 0,
            }
        }
    }
}

/// The keys that work right now, in gofer's `[key] label` form.
fn teleport_sheet_hints(
    sheet: &SessionSheet,
    chosen: Option<&TeleportRow>,
    is_remote: bool,
    taken: Option<String>,
) -> impl IntoElement {
    let add_error = sheet.add_host.as_ref().and_then(|add| add.error.clone());
    let hints: Vec<(&str, &str)> = if let Some(confirm) = &sheet.confirm {
        match confirm {
            InlineConfirm::EndSession(_) => vec![("y", "end"), ("n", "keep")],
            InlineConfirm::RemoveHost(_) => vec![("y", "remove"), ("n", "keep")],
        }
    } else if taken.is_some() {
        vec![("esc", "cancel")]
    } else if sheet.rename.is_some() {
        vec![("↵", "save"), ("esc", "cancel")]
    } else if sheet.add_host.is_some() {
        vec![("↵", "add host"), ("esc", "cancel")]
    } else {
        match chosen {
            Some(TeleportRow::RemoteHost(_)) => {
                let mut h = vec![
                    ("↵", "teleport"),
                    ("⌘↵", "new window"),
                    ("a", "add"),
                    ("d", "discover"),
                    ("x", "remove"),
                ];
                if is_remote {
                    h.push(("l", "local"));
                }
                h
            }
            Some(TeleportRow::LocalHost) => {
                vec![("↵", "local"), ("a", "add"), ("d", "discover")]
            }
            _ => {
                let mut h = vec![
                    ("↵", "open"),
                    ("n", "new"),
                    ("r", "rename"),
                    ("x", "end"),
                    ("a", "add host"),
                    ("d", "discover"),
                ];
                if is_remote {
                    h.push(("l", "local"));
                }
                h
            }
        }
    };

    v_flex()
        .gap(px(4.0))
        .pl(px(24.0))
        .pr(px(10.0))
        .pt(px(4.0))
        .border_t_1()
        .border_color(hairline(0.06))
        .text_size(px(12.0))
        .text_color(color(FAINT_TEXT))
        .child(
            h_flex()
                .flex_wrap()
                .gap_x(px(12.0))
                .gap_y(px(4.0))
                .children(hints.into_iter().map(|(key, label)| {
                    let key_color = if key == "y" { SIGNAL } else { MUTED_TEXT };
                    h_flex()
                        .flex_none()
                        .gap(px(5.0))
                        .child(kbd(key, color(key_color)))
                        .child(label)
                })),
        )
        .when_some(taken, |foot, name| {
            foot.child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(color(SIGNAL))
                    .child(format!("there's already a session called {name}")),
            )
        })
        .when_some(add_error, |foot, error| {
            foot.child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(color(SIGNAL))
                    .child(error),
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use mux_hosts::{HostEndpoint, HostEntry, HostProbeState, HostSource};

    fn session(name: &str) -> SessionSummary {
        SessionSummary {
            id: SessionId::new(),
            name: name.to_owned(),
            pane_count: 1,
        }
    }

    fn catalog_host(id: &str, waiting: u32) -> CatalogHost {
        CatalogHost {
            entry: HostEntry {
                id: id.to_owned(),
                label: id.to_owned(),
                transport: HostEndpoint::Ssh {
                    destination: format!("ryan@{id}"),
                    port: None,
                    user: None,
                    identity_file: None,
                    extra_args: Vec::new(),
                },
                ink: None,
                source: HostSource::Saved,
                prefer_compat_ssh: false,
            },
            tailscale: None,
            ssh_config: None,
            probe: HostProbeState::NativeMuxd {
                rtt_ms: 10,
                sessions: 2,
                waiting_agents: waiting,
                host_id: format!("host-{id}"),
                hostname: id.to_owned(),
                os: "linux".to_owned(),
                arch: "aarch64".to_owned(),
                protocol_version: 13,
            },
        }
    }

    #[test]
    fn teleport_navigation_steps_seamlessly_across_sessions_and_hosts() {
        let s1 = session("main");
        let s2 = session("work");
        let h1 = catalog_host("studio", 1);
        let h2 = catalog_host("gpu", 0);
        let sessions = [s1.clone(), s2.clone()];
        let hosts = [&h1, &h2];

        let rows = build_teleport_rows(&sessions, &hosts, false);
        assert_eq!(
            rows,
            vec![
                TeleportRow::Session(s1.id),
                TeleportRow::Session(s2.id),
                TeleportRow::RemoteHost("studio".to_owned()),
                TeleportRow::RemoteHost("gpu".to_owned()),
            ]
        );

        let mut selected = None;
        selected = step_teleport_selection(&rows, selected.as_ref(), Some(s1.id), 1);
        assert_eq!(selected, Some(TeleportRow::Session(s2.id)));
        selected = step_teleport_selection(&rows, selected.as_ref(), Some(s1.id), 1);
        assert_eq!(selected, Some(TeleportRow::RemoteHost("studio".to_owned())));
        selected = step_teleport_selection(&rows, selected.as_ref(), Some(s1.id), 1);
        assert_eq!(selected, Some(TeleportRow::RemoteHost("gpu".to_owned())));
        // Wraps back to first session.
        selected = step_teleport_selection(&rows, selected.as_ref(), Some(s1.id), 1);
        assert_eq!(selected, Some(TeleportRow::Session(s1.id)));
        // Stepping up from top wraps to last host.
        selected = step_teleport_selection(&rows, selected.as_ref(), Some(s1.id), -1);
        assert_eq!(selected, Some(TeleportRow::RemoteHost("gpu".to_owned())));
    }

    #[test]
    fn remote_mode_includes_local_host_row_between_sessions_and_remote_hosts() {
        let s1 = session("remote-main");
        let h1 = catalog_host("studio", 0);
        let rows = build_teleport_rows(std::slice::from_ref(&s1), &[&h1], true);
        assert_eq!(
            rows,
            vec![
                TeleportRow::Session(s1.id),
                TeleportRow::LocalHost,
                TeleportRow::RemoteHost("studio".to_owned()),
            ]
        );
    }
}
