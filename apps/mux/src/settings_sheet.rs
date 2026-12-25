//! Settings, as a slab.
//!
//! What mux lets you set from the window is which agents ⌃a offers and whether
//! this Mac shares its embedded daemon over Tailnet and the Mobile PWA gateway.
//! Changes save as they are made. The file behind it sits at the foot, with how
//! to add an agent of your own. The sheet reads the file each time it opens, so
//! an edit made by hand shows up without a restart, and a toggle never writes
//! over an edit.

use super::*;

const SHEET_WIDTH: f32 = 620.0;
const ROW_HEIGHT: f32 = 30.0;
/// The name column, shared with the file line so every section reads as one table.
const NAME_WIDTH: f32 = 136.0;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SettingsRow {
    Agent(usize),
    ServerEnabled,
    WebEnabled,
    CopyPwaUrl,
    CopyToken,
    RotateToken,
}

pub(super) struct SettingsSheet {
    focus: FocusHandle,
    selected: usize,
    /// What went wrong reading, saving or showing the file, when something did.
    problem: Option<String>,
    /// Quiet confirmation for inline actions (copying URL/token, rotating, toggling).
    notice: Option<String>,
    /// settings.json doesn't parse. Toggles would write over whatever the
    /// person is in the middle of, so they wait until it reads again.
    unreadable: bool,
    /// Live `<state_dir>/server.json` metadata snapshot read when opening the sheet.
    server_meta: Option<mux_daemon::ServerMetadata>,
    /// Whether `<state_dir>/server-token` already exists on disk.
    token_configured: bool,
    /// Cached local Tailscale IPv4 or `MagicDNS` host from the catalog.
    tailscale_host: Option<String>,
}

impl MuxApp {
    /// Open settings, or close them if they are open: ⌘, does both.
    pub(super) fn toggle_settings_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings_sheet.is_some() {
            self.close_settings_sheet(window, cx);
            return;
        }
        self.finish_tab_rename(true, window, cx);
        self.session_sheet = None;
        self.palette = None;
        let focus = cx.focus_handle();
        let deferred = focus.clone();
        window.on_next_frame(move |window, cx| deferred.focus(window, cx));
        let server_meta = self.live_server_metadata();
        let token_configured = self.server_token_configured();
        let tailscale_host = self.local_tailscale_host();
        self.settings_sheet = Some(SettingsSheet {
            focus,
            selected: 0,
            problem: None,
            notice: None,
            unreadable: false,
            server_meta,
            token_configured,
            tailscale_host,
        });
        self.backend.send(CommandMessage::DiscoverHosts);
        self.reload_settings(window, cx);
        self.recheck_missing_agents(window, cx);
        self.mode = InputMode::Normal;
        cx.notify();
    }

    /// Pick up edits made to settings.json since it was last read: agents
    /// added under `agent_servers`, server flags, or toggles changed by hand.
    fn reload_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state_dir) = self.state_dir.as_ref() else {
            return;
        };
        let loaded = AppSettings::load(state_dir);
        if let Some(sheet) = self.settings_sheet.as_mut() {
            sheet.unreadable = loaded.is_err();
            sheet.problem = loaded.as_ref().err().map(|error| {
                format!(
                    "settings.json doesn't read ({}); fix it, then open this again",
                    error.root_cause()
                )
            });
        }
        if let Ok(settings) = loaded
            && settings != self.settings
        {
            self.profiles = merge_agent_profiles(&settings);
            self.settings = settings;
            Self::check_agent_availability(&self.profiles, window, cx);
        }
    }

    pub(super) fn close_settings_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings_sheet.take().is_some() {
            self.restore_keyboard(window, cx);
            cx.notify();
        }
    }

    fn settings_rows(&self) -> Vec<SettingsRow> {
        let meta = self
            .settings_sheet
            .as_ref()
            .and_then(|sheet| sheet.server_meta.as_ref());
        let show_token_rows = self.settings.server.mobile_pwa_requires_token(meta);
        let mut rows = Vec::with_capacity(self.profiles.len() + 5);
        for index in 0..self.profiles.len() {
            rows.push(SettingsRow::Agent(index));
        }
        rows.push(SettingsRow::ServerEnabled);
        rows.push(SettingsRow::WebEnabled);
        rows.push(SettingsRow::CopyPwaUrl);
        if show_token_rows {
            rows.push(SettingsRow::CopyToken);
            rows.push(SettingsRow::RotateToken);
        }
        rows
    }

    fn settings_sheet_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.as_str();
        if key == "escape" {
            self.close_settings_sheet(window, cx);
            cx.stop_propagation();
            return;
        }
        if event.keystroke.modifiers.modified() {
            return;
        }
        let rows = self.settings_rows();
        let count = rows.len();
        let Some(sheet) = self.settings_sheet.as_mut() else {
            return;
        };
        match key {
            "up" | "k" => sheet.selected = wrapping_step(sheet.selected, -1, count),
            "down" | "j" => sheet.selected = wrapping_step(sheet.selected, 1, count),
            "space" | "enter" => {
                if let Some(&row) = rows.get(sheet.selected) {
                    self.activate_settings_row(row, cx);
                }
            }
            "o" => self.show_settings_file(),
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn activate_settings_row(&mut self, row: SettingsRow, cx: &mut Context<Self>) {
        match row {
            SettingsRow::Agent(index) => self.toggle_agent_setting(index),
            SettingsRow::ServerEnabled => self.toggle_server_enabled(cx),
            SettingsRow::WebEnabled => self.toggle_web_enabled(cx),
            SettingsRow::CopyPwaUrl => match self.copy_mobile_pwa_link(cx) {
                Ok(notice) => {
                    self.refresh_sheet_server_snapshot();
                    if let Some(sheet) = self.settings_sheet.as_mut() {
                        sheet.problem = None;
                        sheet.notice = Some(notice);
                    }
                }
                Err(error) => {
                    if let Some(sheet) = self.settings_sheet.as_mut() {
                        sheet.notice = None;
                        sheet.problem = Some(format!("{error:#}"));
                    }
                }
            },
            SettingsRow::CopyToken => match self.copy_server_auth_token(cx) {
                Ok(notice) => {
                    self.refresh_sheet_server_snapshot();
                    if let Some(sheet) = self.settings_sheet.as_mut() {
                        sheet.problem = None;
                        sheet.notice = Some(notice);
                    }
                }
                Err(error) => {
                    if let Some(sheet) = self.settings_sheet.as_mut() {
                        sheet.notice = None;
                        sheet.problem = Some(format!("{error:#}"));
                    }
                }
            },
            SettingsRow::RotateToken => match self.rotate_server_auth_token(cx) {
                Ok(notice) => {
                    self.refresh_sheet_server_snapshot();
                    if let Some(sheet) = self.settings_sheet.as_mut() {
                        sheet.problem = None;
                        sheet.notice = Some(notice);
                    }
                }
                Err(error) => {
                    if let Some(sheet) = self.settings_sheet.as_mut() {
                        sheet.notice = None;
                        sheet.problem = Some(format!("{error:#}"));
                    }
                }
            },
        }
    }

    fn toggle_agent_setting(&mut self, row: usize) {
        let Some(profile_id) = self.profiles.get(row).map(|profile| profile.id.clone()) else {
            return;
        };
        if self
            .settings_sheet
            .as_ref()
            .is_some_and(|sheet| sheet.unreadable)
        {
            return;
        }
        let enabled = !self.settings.agent_enabled(&profile_id);
        self.settings.set_agent_enabled(&profile_id, enabled);
        self.persist_settings_for_sheet(None);
    }

    fn toggle_server_enabled(&mut self, cx: &mut Context<Self>) {
        if self
            .settings_sheet
            .as_ref()
            .is_some_and(|sheet| sheet.unreadable)
        {
            return;
        }
        self.settings.server.enabled = !self.settings.server.enabled;
        let notice = if self.settings.server.enabled {
            format!(
                "tailnet server enabled (:{} / web :{})",
                self.settings.server.tcp_port, self.settings.server.web_port
            )
        } else {
            "tailnet server disabled".to_owned()
        };
        if self.persist_settings_for_sheet(Some(notice.clone())) {
            self.apply_server_listeners_live(cx);
            self.say_in_strip(notice, false, cx);
        }
    }

    fn toggle_web_enabled(&mut self, cx: &mut Context<Self>) {
        if self
            .settings_sheet
            .as_ref()
            .is_some_and(|sheet| sheet.unreadable)
        {
            return;
        }
        self.settings.server.web_enabled = !self.settings.server.web_enabled;
        let notice = if self.settings.server.web_enabled {
            format!("mobile pwa enabled (:{})", self.settings.server.web_port)
        } else {
            "mobile pwa disabled".to_owned()
        };
        if self.persist_settings_for_sheet(Some(notice.clone())) {
            self.apply_server_listeners_live(cx);
            self.say_in_strip(notice, false, cx);
        }
    }

    /// Push updated TCP/Web listener config to the running local daemon live
    /// via `<state_dir>/server-listeners.json` + `SIGHUP`, then refresh the
    /// Settings sheet snapshot so status updates without restarting shells.
    fn apply_server_listeners_live(&mut self, cx: &mut Context<Self>) {
        let Some(state_dir) = self.state_dir.as_ref() else {
            return;
        };
        let ts_ip = self
            .host_catalog
            .self_node
            .as_ref()
            .and_then(|node| node.ipv4.as_deref())
            .and_then(|raw| raw.parse::<std::net::IpAddr>().ok())
            .or_else(|| mux_hosts::local_tailscale_ipv4().map(std::net::IpAddr::V4));
        let resolved = self.settings.server.resolve_listeners(ts_ip);
        let desired = mux_daemon::DesiredListeners {
            tcp_listen: resolved.tcp_listen,
            web_listen: resolved.web_listen,
            require_auth_token: resolved.require_auth_token,
        };
        if let Err(error) = mux_daemon::write_desired_listeners(state_dir, &desired) {
            error!(%error, "write server-listeners.json");
            return;
        }
        if let Some(meta) = self.live_server_metadata() {
            signal_daemon_reload(meta.pid);
        }
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(250))
                .await;
            let _ = this.update(cx, |this, cx| {
                this.refresh_sheet_server_snapshot();
                cx.notify();
            });
        })
        .detach();
    }

    fn persist_settings_for_sheet(&mut self, success_notice: Option<String>) -> bool {
        let saved = self
            .state_dir
            .as_ref()
            .map_or(Ok(()), |state_dir| self.settings.save(state_dir));
        match saved {
            Ok(()) => {
                self.refresh_sheet_server_snapshot();
                if let Some(sheet) = self.settings_sheet.as_mut() {
                    sheet.problem = None;
                    sheet.notice = success_notice;
                }
                true
            }
            Err(error) => {
                error!(%error, "save settings");
                if let Some(sheet) = self.settings_sheet.as_mut() {
                    sheet.notice = None;
                    sheet.problem = Some(format!("couldn't save: {error:#}"));
                }
                false
            }
        }
    }

    pub(super) fn refresh_sheet_server_snapshot(&mut self) {
        let meta = self.live_server_metadata();
        let token_configured = self.server_token_configured();
        let tailscale_host = self.local_tailscale_host();
        if let Some(sheet) = self.settings_sheet.as_mut() {
            sheet.server_meta = meta;
            sheet.token_configured = token_configured;
            sheet.tailscale_host = tailscale_host;
        }
    }

    /// Read live `<state_dir>/server.json`, ignoring stale files whose PID has exited.
    pub(super) fn live_server_metadata(&self) -> Option<mux_daemon::ServerMetadata> {
        let state_dir = self.state_dir.as_ref()?;
        let meta = mux_daemon::read_server_metadata(state_dir).ok()??;
        if daemon_pid_is_alive(meta.pid) {
            Some(meta)
        } else {
            None
        }
    }

    fn server_token_configured(&self) -> bool {
        self.state_dir.as_ref().is_some_and(|dir| {
            std::fs::read_to_string(dir.join(mux_daemon::auth::SERVER_TOKEN_FILE))
                .is_ok_and(|raw| !raw.trim().is_empty())
        })
    }

    /// Local short Tailscale `MagicDNS` name (e.g. `mac-personal`, preferred),
    /// Tailscale host name, or IPv4 address, falling back immediately to local
    /// tunnel interface inspection.
    pub(super) fn local_tailscale_host(&self) -> Option<String> {
        self.host_catalog
            .self_node
            .as_ref()
            .and_then(|node| {
                let dns = node.dns_name.trim_end_matches('.');
                let short = dns.split('.').next().unwrap_or(dns).trim();
                if !short.is_empty() {
                    return Some(short.to_owned());
                }
                let host = node.host_name.trim();
                if !host.is_empty() && host.parse::<std::net::IpAddr>().is_err() {
                    return Some(host.to_owned());
                }
                node.ipv4.clone()
            })
            .or_else(|| mux_hosts::local_tailscale_ipv4().map(|ip| ip.to_string()))
    }

    /// Copy `http://<host>:<web_port>` (or `/#token=<token>` only when token
    /// auth is required) to clipboard.
    pub(super) fn copy_mobile_pwa_link(&mut self, cx: &mut Context<Self>) -> Result<String> {
        let state_dir = self
            .state_dir
            .as_ref()
            .ok_or_else(|| anyhow!("there's no settings folder"))?
            .clone();
        let meta = self.live_server_metadata();
        let ts_host = self.local_tailscale_host();
        let needs_token = self
            .settings
            .server
            .mobile_pwa_requires_token(meta.as_ref());
        let token = if needs_token {
            Some(
                mux_daemon::load_or_create_auth_token(&state_dir, None)
                    .context("read or create server-token")?,
            )
        } else {
            None
        };
        let (full_url, display_url) = self.settings.server.mobile_pwa_handoff_url(
            meta.as_ref(),
            ts_host.as_deref(),
            token.as_deref(),
        )?;
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(full_url));
        let notice = if meta.as_ref().and_then(|m| m.web_listen).is_some() {
            format!("copied mobile pwa link ({display_url})")
        } else {
            format!("copied mobile pwa link ({display_url}) · applying…")
        };
        self.say_in_strip(notice.clone(), false, cx);
        Ok(notice)
    }

    /// Copy `<state_dir>/server-token` to clipboard (creating it `0600` if absent).
    pub(super) fn copy_server_auth_token(&mut self, cx: &mut Context<Self>) -> Result<String> {
        let state_dir = self
            .state_dir
            .as_ref()
            .ok_or_else(|| anyhow!("there's no settings folder"))?
            .clone();
        let token = mux_daemon::load_or_create_auth_token(&state_dir, None)
            .context("read or create server-token")?;
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(token));
        let notice = "copied server auth token".to_owned();
        self.say_in_strip(notice.clone(), false, cx);
        Ok(notice)
    }

    /// Rotate `<state_dir>/server-token` (mode `0600`) and copy the new token.
    pub(super) fn rotate_server_auth_token(&mut self, cx: &mut Context<Self>) -> Result<String> {
        let state_dir = self
            .state_dir
            .as_ref()
            .ok_or_else(|| anyhow!("there's no settings folder"))?
            .clone();
        let token = mux_daemon::rotate_auth_token(&state_dir).context("rotate server-token")?;
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(token));
        let notice = "rotated & copied server auth token · restart daemon to enforce".to_owned();
        self.say_in_strip(notice.clone(), false, cx);
        Ok(notice)
    }

    /// Concise live status line for the Command Palette (`server status`) and strip.
    pub(super) fn server_status_summary(&self) -> String {
        let meta = self.live_server_metadata();
        format_server_status_summary(&self.settings.server, meta.as_ref())
    }

    /// Show settings.json in Finder, writing it out first when there is no
    /// file yet to show.
    fn show_settings_file(&mut self) {
        let shown = self
            .state_dir
            .as_ref()
            .ok_or_else(|| anyhow!("there's no settings folder"))
            .and_then(|state_dir| {
                let path = state_dir.join("settings.json");
                if !path.exists() {
                    self.settings.save(state_dir)?;
                }
                Command::new("/usr/bin/open").arg("-R").arg(path).spawn()?;
                Ok(())
            });
        if let Err(error) = shown
            && let Some(sheet) = self.settings_sheet.as_mut()
        {
            sheet.notice = None;
            sheet.problem = Some(format!("couldn't show it: {error:#}"));
        }
    }

    /// The sheet, centred under the strip, over a clear backdrop that closes
    /// it when clicked.
    #[allow(clippy::too_many_lines)]
    pub(super) fn render_settings_sheet(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let sheet = self.settings_sheet.as_ref()?;
        let mut agent_rows = v_flex().gap(px(2.0));
        for (index, profile) in self.profiles.iter().enumerate() {
            agent_rows = agent_rows.child(self.settings_agent_line(
                index,
                profile,
                index == sheet.selected,
                cx,
            ));
        }

        let server_offset = self.profiles.len();
        let server_rows = self.render_server_section_rows(sheet, server_offset, cx);
        let (server_badge, server_badge_tone) =
            server_section_badge(&self.settings.server, sheet.server_meta.as_ref());

        let panel = v_flex()
            .id("settings-sheet")
            .track_focus(&sheet.focus)
            .on_key_down(cx.listener(Self::settings_sheet_key))
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .relative()
            .w(px(SHEET_WIDTH))
            .max_w(gpui::relative(0.92))
            .p(px(6.0))
            .pb(px(10.0))
            .gap(px(8.0))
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
                    .child(div().font_weight(FontWeight::BOLD).child("settings"))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(color(if sheet.unreadable { SIGNAL } else { FAINT_TEXT }))
                            .child(if sheet.unreadable {
                                "not saving"
                            } else {
                                "saved as you go"
                            }),
                    ),
            )
            .child(
                v_flex()
                    .child(
                        div()
                            .h(px(22.0))
                            .pl(px(24.0))
                            .text_size(px(12.0))
                            .text_color(color(FAINT_TEXT))
                            .child("agents ⌃a offers"),
                    )
                    .child(agent_rows),
            )
            .child(
                v_flex()
                    .pt(px(4.0))
                    .border_t_1()
                    .border_color(hairline(0.07))
                    .child(
                        h_flex()
                            .h(px(22.0))
                            .pl(px(24.0))
                            .pr(px(10.0))
                            .justify_between()
                            .text_size(px(12.0))
                            .child(
                                div()
                                    .text_color(color(FAINT_TEXT))
                                    .child("tailnet server & mobile pwa"),
                            )
                            .child(
                                div()
                                    .text_color(color(server_badge_tone))
                                    .child(server_badge),
                            ),
                    )
                    .child(server_rows),
            )
            .child(self.settings_file_line(sheet))
            .child(settings_sheet_hints());
        let panel = if self.motion == MotionPreference::Reduced {
            panel.into_any_element()
        } else {
            panel
                .with_animation(
                    "settings-sheet-in",
                    interface_animation(140),
                    |panel, delta| panel.opacity(delta).top(px(-6.0 * (1.0 - delta))),
                )
                .into_any_element()
        };
        Some(
            div()
                .id("settings-sheet-backdrop")
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .occlude()
                .flex()
                .justify_center()
                .items_start()
                .pt(px(layout::TAB_BAR_HEIGHT + 40.0))
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(|this, _, window, cx| this.close_settings_sheet(window, cx)),
                )
                .child(panel)
                .into_any_element(),
        )
    }

    #[allow(clippy::too_many_lines)]
    fn render_server_section_rows(
        &self,
        sheet: &SettingsSheet,
        offset: usize,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let server = &self.settings.server;
        let live_tcp = sheet.server_meta.as_ref().and_then(|meta| meta.tcp_listen);
        let live_web = sheet.server_meta.as_ref().and_then(|meta| meta.web_listen);
        let display_endpoint = |addr: std::net::SocketAddr| -> String {
            if mux_hosts::is_tailscale_ip(addr.ip())
                && let Some(host) = sheet
                    .tailscale_host
                    .as_deref()
                    .filter(|h| !h.is_empty() && h.parse::<std::net::IpAddr>().is_err())
            {
                format!("{host}:{}", addr.port())
            } else {
                addr.to_string()
            }
        };

        let (share_detail, share_detail_tone) = match (server.enabled, live_tcp) {
            (true, Some(addr)) => (format!("listening {}", display_endpoint(addr)), SAGE),
            (true, None) => (
                format!("restart daemon to listen on :{}", server.tcp_port),
                SIGNAL,
            ),
            (false, Some(addr)) => (
                format!(
                    "still listening {} · restart to stop",
                    display_endpoint(addr)
                ),
                SIGNAL,
            ),
            (false, None) => (
                format!("share this Mac on Tailnet (:{})", server.tcp_port),
                FAINT_TEXT,
            ),
        };

        let (web_detail, web_detail_tone) = match (server.enabled, server.web_enabled, live_web) {
            (_, true, Some(addr)) => (format!("listening {}", display_endpoint(addr)), SAGE),
            (true, true, None) => (
                format!("restart daemon for mobile pwa :{}", server.web_port),
                SIGNAL,
            ),
            (_, false, Some(addr)) => (
                format!(
                    "still listening {} · restart to stop",
                    display_endpoint(addr)
                ),
                SIGNAL,
            ),
            _ => (
                format!("android & web gateway (:{})", server.web_port),
                FAINT_TEXT,
            ),
        };

        let pwa_preview =
            server.mobile_pwa_base_url(sheet.server_meta.as_ref(), sheet.tailscale_host.as_deref());
        let show_token_rows = server.mobile_pwa_requires_token(sheet.server_meta.as_ref());
        let (pwa_detail, pwa_detail_tone) = pwa_preview.map_or_else(
            || {
                if server.enabled && server.web_enabled && server.listen_tailscale {
                    (
                        "tailscale not detected — connect tailscale".to_owned(),
                        SIGNAL,
                    )
                } else {
                    ("enable server & mobile pwa first".to_owned(), FAINT_TEXT)
                }
            },
            |base| {
                if show_token_rows {
                    (format!("{base}/#token=•••"), MUTED_TEXT)
                } else {
                    (base, MUTED_TEXT)
                }
            },
        );

        let token_detail = if sheet.token_configured {
            "server-token (0600, hidden)".to_owned()
        } else {
            "creates private 0600 server-token on copy".to_owned()
        };

        let mut rows = v_flex()
            .gap(px(2.0))
            .child(Self::settings_action_line(
                "settings-server-enabled",
                offset,
                SettingsRow::ServerEnabled,
                "share on tailnet",
                share_detail,
                share_detail_tone,
                if server.enabled { "on" } else { "off" },
                if server.enabled { SAGE } else { FAINT_TEXT },
                sheet.selected == offset,
                cx,
            ))
            .child(Self::settings_action_line(
                "settings-server-web",
                offset + 1,
                SettingsRow::WebEnabled,
                "mobile pwa",
                web_detail,
                web_detail_tone,
                if server.web_enabled { "on" } else { "off" },
                if server.web_enabled && server.enabled {
                    SAGE
                } else {
                    FAINT_TEXT
                },
                sheet.selected == offset + 1,
                cx,
            ))
            .child(Self::settings_action_line(
                "settings-server-pwa-url",
                offset + 2,
                SettingsRow::CopyPwaUrl,
                "mobile pwa link",
                pwa_detail,
                pwa_detail_tone,
                "copy",
                if sheet.selected == offset + 2 {
                    SIGNAL
                } else {
                    MUTED_TEXT
                },
                sheet.selected == offset + 2,
                cx,
            ));

        if show_token_rows {
            rows = rows
                .child(Self::settings_action_line(
                    "settings-server-copy-token",
                    offset + 3,
                    SettingsRow::CopyToken,
                    "auth token",
                    token_detail,
                    FAINT_TEXT,
                    "copy",
                    if sheet.selected == offset + 3 {
                        SIGNAL
                    } else {
                        MUTED_TEXT
                    },
                    sheet.selected == offset + 3,
                    cx,
                ))
                .child(Self::settings_action_line(
                    "settings-server-rotate-token",
                    offset + 4,
                    SettingsRow::RotateToken,
                    "rotate token",
                    "generate a fresh 256-bit bearer token".to_owned(),
                    FAINT_TEXT,
                    "rotate",
                    if sheet.selected == offset + 4 {
                        SIGNAL
                    } else {
                        MUTED_TEXT
                    },
                    sheet.selected == offset + 4,
                    cx,
                ));
        }
        rows.into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn settings_action_line(
        id: &'static str,
        index: usize,
        row: SettingsRow,
        name: &'static str,
        detail: String,
        detail_tone: u32,
        right_label: &'static str,
        right_tone: u32,
        chosen: bool,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        h_flex()
            .id(id)
            .relative()
            .h(px(ROW_HEIGHT))
            .pl(px(24.0))
            .pr(px(10.0))
            .gap(px(16.0))
            .rounded(px(6.0))
            .cursor_pointer()
            .when(chosen, |line| line.bg(wash(0.08)))
            .when(!chosen, |line| line.hover(|line| line.bg(wash(0.04))))
            .on_click(cx.listener(move |this, _, _, cx| {
                if let Some(sheet) = this.settings_sheet.as_mut() {
                    sheet.selected = index;
                }
                this.activate_settings_row(row, cx);
                cx.notify();
            }))
            .child(
                div()
                    .absolute()
                    .left(px(8.0))
                    .text_color(color(SIGNAL))
                    .when(!chosen, gpui::Styled::invisible)
                    .child("›"),
            )
            .child(
                div()
                    .flex_none()
                    .w(px(NAME_WIDTH))
                    .truncate()
                    .when(chosen, |label| label.font_weight(FontWeight::BOLD))
                    .text_color(color(TEXT))
                    .child(name),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(color(detail_tone))
                    .child(detail),
            )
            .child(
                h_flex()
                    .flex_none()
                    .min_w(px(44.0))
                    .justify_end()
                    .text_color(color(right_tone))
                    .child(right_label),
            )
            .into_any_element()
    }

    fn settings_agent_line(
        &self,
        index: usize,
        profile: &AgentProfile,
        chosen: bool,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let enabled = self.settings.agent_enabled(&profile.id);
        let missing = self.agent_availability.get(&profile.id) == Some(&false);
        // What it runs, or, when it can't run here yet, what it needs.
        let detail = if missing {
            h_flex()
                .flex_1()
                .min_w_0()
                .gap(px(8.0))
                .overflow_hidden()
                .child(
                    div()
                        .flex_none()
                        .text_color(color(SIGNAL))
                        .child(agent_view::install_hint(&profile.id)),
                )
                .when_some(
                    agent_view::install_command(&profile.id),
                    |detail, command| detail.child(agent_view::inline_command(command)),
                )
                .into_any_element()
        } else {
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_color(color(FAINT_TEXT))
                .child(profile.description.clone())
                .into_any_element()
        };
        h_flex()
            .id(SharedString::from(format!("settings-agent-{}", profile.id)))
            .relative()
            .h(px(ROW_HEIGHT))
            .pl(px(24.0))
            .pr(px(10.0))
            .gap(px(16.0))
            .rounded(px(6.0))
            .cursor_pointer()
            .when(chosen, |line| line.bg(wash(0.08)))
            .when(!chosen, |line| line.hover(|line| line.bg(wash(0.04))))
            .on_click(cx.listener(move |this, _, _, cx| {
                if let Some(sheet) = this.settings_sheet.as_mut() {
                    sheet.selected = index;
                }
                this.toggle_agent_setting(index);
                cx.notify();
            }))
            .child(
                div()
                    .absolute()
                    .left(px(8.0))
                    .text_color(color(SIGNAL))
                    .when(!chosen, gpui::Styled::invisible)
                    .child("›"),
            )
            .child(
                div()
                    .flex_none()
                    .w(px(NAME_WIDTH))
                    .truncate()
                    .when(chosen, |name| name.font_weight(FontWeight::BOLD))
                    .text_color(color(if enabled { TEXT } else { MUTED_TEXT }))
                    .child(agent_view::profile_title(profile)),
            )
            .child(detail)
            .child(
                h_flex()
                    .flex_none()
                    .min_w(px(44.0))
                    .justify_end()
                    .text_color(color(if enabled { SAGE } else { FAINT_TEXT }))
                    .child(if enabled { "on" } else { "off" }),
            )
            .into_any_element()
    }

    /// Where the settings live and how to add an agent there, or what went
    /// wrong with the file.
    fn settings_file_line(&self, sheet: &SettingsSheet) -> impl IntoElement {
        let path = self.state_dir.as_ref().map_or_else(
            || "nowhere yet".to_owned(),
            |state_dir| agent_view::home_relative(&state_dir.join("settings.json")),
        );
        let note = if let Some(problem) = sheet.problem.as_ref() {
            div().text_color(color(SIGNAL)).child(problem.clone())
        } else if let Some(notice) = sheet.notice.as_ref() {
            div().text_color(color(SAGE)).child(notice.clone())
        } else {
            div()
                .text_color(color(FAINT_TEXT))
                .child("add your own under agent_servers, as in zed, then open this again")
        };
        h_flex()
            .items_start()
            .pl(px(24.0))
            .pr(px(10.0))
            .pt(px(6.0))
            .border_t_1()
            .border_color(hairline(0.07))
            .gap(px(16.0))
            .text_size(px(12.0))
            .child(
                div()
                    .flex_none()
                    .w(px(NAME_WIDTH))
                    .text_color(color(FAINT_TEXT))
                    .child("file"),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.0))
                    .child(div().truncate().text_color(color(MUTED_TEXT)).child(path))
                    .child(note.whitespace_normal()),
            )
    }
}

fn daemon_pid_is_alive(pid: u32) -> bool {
    Command::new("/bin/kill")
        .arg("-0")
        .arg(pid.to_string())
        .status()
        .is_ok_and(|status| status.success())
}

fn signal_daemon_reload(pid: u32) {
    if pid == 0 {
        return;
    }
    let _ = Command::new("/bin/kill")
        .arg("-HUP")
        .arg(pid.to_string())
        .status();
}

fn server_section_badge(
    settings: &settings::ServerSettings,
    meta: Option<&mux_daemon::ServerMetadata>,
) -> (String, u32) {
    let tcp = meta.and_then(|m| m.tcp_listen);
    let web = meta.and_then(|m| m.web_listen);
    match (tcp, web) {
        (Some(tcp_addr), Some(web_addr)) => {
            if !settings.enabled || !settings.web_enabled {
                ("restart daemon to apply".to_owned(), SIGNAL)
            } else {
                (format!("{tcp_addr} · web :{}", web_addr.port()), SAGE)
            }
        }
        (Some(tcp_addr), None) => {
            if !settings.enabled || settings.web_enabled {
                ("restart daemon to apply".to_owned(), SIGNAL)
            } else {
                (tcp_addr.to_string(), SAGE)
            }
        }
        (None, Some(web_addr)) => (format!("web {web_addr}"), SAGE),
        (None, None) if settings.enabled => ("restart daemon to listen".to_owned(), SIGNAL),
        (None, None) => ("local socket only".to_owned(), FAINT_TEXT),
    }
}

fn format_server_status_summary(
    settings: &settings::ServerSettings,
    meta: Option<&mux_daemon::ServerMetadata>,
) -> String {
    let tcp = meta.and_then(|m| m.tcp_listen);
    let web = meta.and_then(|m| m.web_listen);
    match (tcp, web) {
        (Some(tcp_addr), Some(web_addr)) => {
            if !settings.enabled || !settings.web_enabled {
                format!(
                    "server live · {tcp_addr} · web :{} (restart daemon to apply changes)",
                    web_addr.port()
                )
            } else {
                format!("server live · {tcp_addr} · web :{}", web_addr.port())
            }
        }
        (Some(tcp_addr), None) => {
            if !settings.enabled || settings.web_enabled {
                format!("server live · {tcp_addr} · web off (restart daemon to apply changes)")
            } else {
                format!("server live · {tcp_addr} · web off")
            }
        }
        (None, Some(web_addr)) => format!("server live · web {web_addr}"),
        (None, None) if settings.enabled => format!(
            "server enabled · restart daemon to listen on :{}",
            settings.tcp_port
        ),
        (None, None) => "server off · local socket only · open ⌘, to share on Tailnet".to_owned(),
    }
}

/// The sheet's keys, in gofer's `[key] label` form.
fn settings_sheet_hints() -> impl IntoElement {
    h_flex()
        .gap(px(12.0))
        .pl(px(24.0))
        .text_size(px(12.0))
        .text_color(color(FAINT_TEXT))
        .children(
            [
                ("↑↓", "choose"),
                ("space", "toggle / run"),
                ("o", "show in finder"),
                ("esc", "close"),
            ]
            .into_iter()
            .map(|(key, label)| {
                h_flex()
                    .flex_none()
                    .gap(px(6.0))
                    .child(kbd(key, color(MUTED_TEXT)))
                    .child(label)
            }),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_status_summary_and_badge_reflect_live_and_pending_states() {
        let mut settings = settings::ServerSettings::default();
        assert_eq!(
            server_section_badge(&settings, None),
            ("local socket only".to_owned(), FAINT_TEXT)
        );
        assert!(format_server_status_summary(&settings, None).contains("server off"));

        settings.enabled = true;
        assert_eq!(
            server_section_badge(&settings, None),
            ("restart daemon to listen".to_owned(), SIGNAL)
        );
        assert!(format_server_status_summary(&settings, None).contains("restart daemon"));

        let live = mux_daemon::ServerMetadata {
            pid: 99,
            host_id: "h1".to_owned(),
            hostname: "studio".to_owned(),
            tcp_listen: Some("100.64.0.5:4800".parse().expect("tcp")),
            web_listen: Some("100.64.0.5:4801".parse().expect("web")),
        };
        assert_eq!(
            server_section_badge(&settings, Some(&live)),
            ("100.64.0.5:4800 · web :4801".to_owned(), SAGE)
        );
        assert_eq!(
            format_server_status_summary(&settings, Some(&live)),
            "server live · 100.64.0.5:4800 · web :4801"
        );

        settings.web_enabled = false;
        assert_eq!(
            server_section_badge(&settings, Some(&live)),
            ("restart daemon to apply".to_owned(), SIGNAL)
        );
    }
}
