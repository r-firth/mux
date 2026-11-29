//! Files dropped on a pane, as from the Finder: on a local host their paths
//! are typed at the pane's cursor, each escaped for the shell and followed by
//! a space; on a remote native `muxd` host they are uploaded in the background
//! via `stage_file_from_path` and the remote staged paths are pasted instead.

use std::path::PathBuf;

use gpui::ExternalPaths;

use super::*;

/// How a set of dropped Finder paths should be delivered to a pane.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum FileDropRoute {
    Local(Vec<PathBuf>),
    RemoteStage(Vec<PathBuf>),
}

/// Partition dropped paths into safe vs control-character paths and route them
/// either to instant local paste or remote `muxd` file staging.
#[must_use]
pub(super) fn route_dropped_paths(
    paths: &[PathBuf],
    remote_native: bool,
) -> (FileDropRoute, usize) {
    // A name with control characters in it can't be typed safely in any shell:
    // a Ctrl+u and a Return in it would run a command. Such a file is left out.
    let mut safe = Vec::with_capacity(paths.len());
    let mut refused = 0usize;
    for path in paths {
        if path.to_string_lossy().chars().any(char::is_control) {
            refused += 1;
        } else {
            safe.push(path.clone());
        }
    }
    let route = if remote_native {
        FileDropRoute::RemoteStage(safe)
    } else {
        FileDropRoute::Local(safe)
    };
    (route, refused)
}

impl MuxApp {
    /// A frame over the pane that lights in the active tab's ink while files
    /// are held over it, and takes them when they are let go.
    pub(super) fn file_drop_target(&self, pane_id: PaneId, cx: &mut Context<Self>) -> gpui::Div {
        let ink = self.active_ink().color();
        div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .border_2()
            .border_color(gpui::transparent_black())
            .drag_over::<ExternalPaths>(move |style, _, _, _| {
                style.border_color(ink).bg(ink.opacity(0.06))
            })
            .on_drop(cx.listener(move |this, paths: &ExternalPaths, window, cx| {
                this.drop_paths(pane_id, paths.paths(), window, cx);
            }))
    }

    fn drop_paths(
        &mut self,
        pane_id: PaneId,
        paths: &[PathBuf],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (route, refused) = route_dropped_paths(paths, self.active_host.is_remote_native());
        if refused > 0 {
            self.say_in_strip(
                "left out a file whose name holds control characters",
                true,
                cx,
            );
        }
        match route {
            FileDropRoute::Local(typed) => {
                if typed.is_empty() {
                    return;
                }
                self.focus_handle.focus(window, cx);
                self.request_pane_focus(pane_id);
                self.paste_staged_paths(pane_id, &typed, cx);
                cx.notify();
            }
            FileDropRoute::RemoteStage(to_upload) => {
                if to_upload.is_empty() {
                    return;
                }
                let count = to_upload.len();
                let noun = if count == 1 { "file" } else { "files" };
                let host = self.active_host.target.label().to_owned();
                self.focus_handle.focus(window, cx);
                self.request_pane_focus(pane_id);
                self.backend.send(CommandMessage::UploadDroppedFiles {
                    pane_id,
                    paths: to_upload,
                });
                self.say_in_strip(format!("uploading {count} {noun} to {host}…"), false, cx);
                cx.notify();
            }
        }
    }

    /// Paste shell-escaped local or remote staged paths into `pane_id`.
    pub(super) fn paste_staged_paths(
        &mut self,
        pane_id: PaneId,
        paths: &[PathBuf],
        cx: &mut Context<Self>,
    ) {
        let text = dropped_paths_text(paths);
        if text.is_empty() {
            return;
        }
        if let Some(pane) = self.panes.get(&pane_id)
            && let Ok(bytes) = pane.with_engine(|engine| engine.encode_paste(&text))
            && !bytes.is_empty()
        {
            self.note_pane_key(pane_id);
            self.backend.send(CommandMessage::Write { pane_id, bytes });
            self.return_to_latest(pane_id, cx);
        }
    }
}

/// The paths as they would be typed: each escaped for the shell, with a
/// space after each.
fn dropped_paths_text<'a>(paths: impl IntoIterator<Item = &'a PathBuf>) -> String {
    let mut text = String::new();
    for path in paths {
        text.push_str(&shell_escaped(&path.to_string_lossy()));
        text.push(' ');
    }
    text
}

/// `text` with a backslash before each character a shell would read as
/// more than itself, as the Finder's drops into Terminal are.
fn shell_escaped(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        let plain = character.is_alphanumeric()
            || matches!(
                character,
                '/' | '.' | '_' | '-' | '+' | ',' | ':' | '@' | '%' | '='
            );
        if !plain {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    escaped
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::{FileDropRoute, dropped_paths_text, route_dropped_paths, shell_escaped};

    #[test]
    fn a_dropped_path_is_escaped_for_the_shell() {
        assert_eq!(
            shell_escaped("/Users/ryan/notes.md"),
            "/Users/ryan/notes.md"
        );
        assert_eq!(
            shell_escaped("/Users/ryan/My Drive/it's (final).txt"),
            r"/Users/ryan/My\ Drive/it\'s\ \(final\).txt"
        );
        assert_eq!(shell_escaped("~/a&b;$c*"), r"\~/a\&b\;\$c\*");
        assert_eq!(shell_escaped("/tmp/café"), "/tmp/café");
    }

    #[test]
    fn dropped_paths_are_typed_one_after_another() {
        let paths = [PathBuf::from("/tmp/a b"), PathBuf::from("/tmp/c")];
        assert_eq!(dropped_paths_text(&paths), r"/tmp/a\ b /tmp/c ");
        assert_eq!(dropped_paths_text(&[] as &[PathBuf]), "");
    }

    #[test]
    fn remote_file_drop_routes_to_stage_and_filters_control_chars() {
        let paths = vec![
            PathBuf::from("/tmp/diagram.png"),
            PathBuf::from("/tmp/bad\nname.txt"),
            PathBuf::from("/tmp/spec.md"),
        ];
        let (local_route, local_refused) = route_dropped_paths(&paths, false);
        assert_eq!(local_refused, 1);
        assert_eq!(
            local_route,
            FileDropRoute::Local(vec![
                PathBuf::from("/tmp/diagram.png"),
                PathBuf::from("/tmp/spec.md"),
            ])
        );

        let (remote_route, remote_refused) = route_dropped_paths(&paths, true);
        assert_eq!(remote_refused, 1);
        assert_eq!(
            remote_route,
            FileDropRoute::RemoteStage(vec![
                PathBuf::from("/tmp/diagram.png"),
                PathBuf::from("/tmp/spec.md"),
            ])
        );
    }
}
