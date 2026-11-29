//! The warm "slabs" chrome: tab inks, the dot-matrix face, and terminal titles.

use gpui::{Hsla, IntoElement, Styled, canvas, fill, point, px, rgb, size};

/// The colour a tab carries. It tints the focused pane, the mode pill and the
/// grain ground, so the active tab can be told apart at a glance.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Ink {
    Peach,
    Rose,
    Teal,
    Gold,
}

impl Ink {
    pub const ALL: [Self; 4] = [Self::Peach, Self::Rose, Self::Teal, Self::Gold];

    #[must_use]
    pub const fn for_position(index: usize) -> Self {
        Self::ALL[index % Self::ALL.len()]
    }

    /// The ink at a place in [`Self::ALL`], as tabs keep it.
    #[must_use]
    pub const fn from_index(index: u8) -> Self {
        Self::ALL[index as usize % Self::ALL.len()]
    }

    /// This ink's place in [`Self::ALL`].
    #[must_use]
    pub const fn index(self) -> u8 {
        self as u8
    }

    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::Peach => Self::Rose,
            Self::Rose => Self::Teal,
            Self::Teal => Self::Gold,
            Self::Gold => Self::Peach,
        }
    }

    #[must_use]
    pub const fn rgb(self) -> u32 {
        match self {
            Self::Peach => 0x00f2_9a6b,
            Self::Rose => 0x00d0_708b,
            Self::Teal => 0x003f_b3b5,
            Self::Gold => 0x00d8_a35c,
        }
    }

    #[must_use]
    pub fn color(self) -> Hsla {
        rgb(self.rgb()).into()
    }
}

/// gofer's warm glow behind a question, baked with dithering so its faint
/// ramp never bands.
pub const GLOW: &str = "mux/glow.png";

/// Images embedded in the binary, served through the application's asset
/// source.
#[must_use]
pub fn embedded_asset(path: &str) -> Option<&'static [u8]> {
    (path == GLOW).then_some(include_bytes!("../assets/glow.png").as_slice())
}

#[must_use]
pub fn embedded_assets() -> Vec<gpui::SharedString> {
    vec![gpui::SharedString::from(GLOW)]
}

const GLYPH_ROWS: usize = 7;
/// One blank row of unlit dots above and below the glyphs, like an LED panel.
const PANEL_ROWS: usize = GLYPH_ROWS + 2;
const GLYPH_COLUMNS: usize = 5;

/// 5×7 glyphs, one byte per row, leftmost dot in bit 4.
fn glyph(character: char) -> Option<[u8; GLYPH_ROWS]> {
    Some(match character.to_ascii_lowercase() {
        'a' => [0x00, 0x00, 0x0e, 0x01, 0x0f, 0x11, 0x0f],
        'b' => [0x10, 0x10, 0x16, 0x19, 0x11, 0x11, 0x1e],
        'c' => [0x00, 0x00, 0x0e, 0x10, 0x10, 0x11, 0x0e],
        'd' => [0x01, 0x01, 0x0d, 0x13, 0x11, 0x11, 0x0f],
        'e' => [0x00, 0x00, 0x0e, 0x11, 0x1f, 0x10, 0x0e],
        'f' => [0x06, 0x09, 0x08, 0x1c, 0x08, 0x08, 0x08],
        'g' => [0x00, 0x0f, 0x11, 0x11, 0x0f, 0x01, 0x0e],
        'h' => [0x10, 0x10, 0x16, 0x19, 0x11, 0x11, 0x11],
        'i' => [0x04, 0x00, 0x0c, 0x04, 0x04, 0x04, 0x0e],
        'j' => [0x02, 0x00, 0x06, 0x02, 0x02, 0x12, 0x0c],
        'k' => [0x10, 0x10, 0x12, 0x14, 0x18, 0x14, 0x12],
        'l' => [0x0c, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0e],
        'm' => [0x00, 0x00, 0x1a, 0x15, 0x15, 0x15, 0x15],
        'n' => [0x00, 0x00, 0x16, 0x19, 0x11, 0x11, 0x11],
        'o' => [0x00, 0x00, 0x0e, 0x11, 0x11, 0x11, 0x0e],
        'p' => [0x00, 0x1e, 0x11, 0x11, 0x1e, 0x10, 0x10],
        'q' => [0x00, 0x0f, 0x11, 0x11, 0x0f, 0x01, 0x01],
        'r' => [0x00, 0x00, 0x16, 0x19, 0x10, 0x10, 0x10],
        's' => [0x00, 0x00, 0x0f, 0x10, 0x0e, 0x01, 0x1e],
        't' => [0x08, 0x08, 0x1c, 0x08, 0x08, 0x09, 0x06],
        'u' => [0x00, 0x00, 0x11, 0x11, 0x11, 0x13, 0x0d],
        'v' => [0x00, 0x00, 0x11, 0x11, 0x11, 0x0a, 0x04],
        'w' => [0x00, 0x00, 0x11, 0x11, 0x15, 0x15, 0x0a],
        'x' => [0x00, 0x00, 0x11, 0x0a, 0x04, 0x0a, 0x11],
        'y' => [0x00, 0x11, 0x11, 0x11, 0x0f, 0x01, 0x0e],
        'z' => [0x00, 0x00, 0x1f, 0x02, 0x04, 0x08, 0x1f],
        '0' => [0x0e, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0e],
        '1' => [0x04, 0x0c, 0x04, 0x04, 0x04, 0x04, 0x0e],
        '2' => [0x0e, 0x11, 0x01, 0x02, 0x04, 0x08, 0x1f],
        '3' => [0x1f, 0x02, 0x04, 0x02, 0x01, 0x11, 0x0e],
        '4' => [0x02, 0x06, 0x0a, 0x12, 0x1f, 0x02, 0x02],
        '5' => [0x1f, 0x10, 0x1e, 0x01, 0x01, 0x11, 0x0e],
        '6' => [0x06, 0x08, 0x10, 0x1e, 0x11, 0x11, 0x0e],
        '7' => [0x1f, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0e, 0x11, 0x11, 0x0e, 0x11, 0x11, 0x0e],
        '9' => [0x0e, 0x11, 0x11, 0x0f, 0x01, 0x02, 0x0c],
        '-' => [0x00, 0x00, 0x00, 0x1f, 0x00, 0x00, 0x00],
        '_' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x1f],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01],
        '·' => [0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00],
        ':' => [0x00, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00],
        ' ' => [0x00; GLYPH_ROWS],
        _ => return None,
    })
}

/// How many columns a glyph takes: punctuation is set narrow, as in gofer's
/// face, so a clock reads `12:04` and not `12 : 04`.
fn glyph_width(character: char) -> usize {
    match character {
        ':' | '.' | '·' => 1,
        ' ' => 2,
        _ => GLYPH_COLUMNS,
    }
}

/// Lit/unlit dots for `text`, column by column, or `None` when a character
/// has no glyph and the caller should fall back to ordinary type.
fn dot_columns(text: &str, max_characters: usize) -> Option<Vec<[bool; GLYPH_ROWS]>> {
    let mut columns = Vec::new();
    for (index, character) in text.chars().take(max_characters).enumerate() {
        let rows = glyph(character)?;
        if index > 0 {
            columns.push([false; GLYPH_ROWS]);
        }
        let width = glyph_width(character);
        for column in 0..width {
            let bit = 1 << (width - 1 - column);
            columns.push(rows.map(|row| row & bit != 0));
        }
    }
    (!columns.is_empty()).then_some(columns)
}

/// gofer's dot-matrix face, used for "where" (the session) and nothing else.
/// Returns `None` for text it cannot draw.
#[must_use]
pub fn dot_matrix(text: &str, pitch: f32, lit: Hsla) -> Option<gpui::AnyElement> {
    dot_matrix_limited(text, 16, pitch, lit)
}

/// Dot-matrix panel allowing up to `max_characters` (used for `<host> · <session>`).
#[must_use]
pub fn dot_matrix_limited(
    text: &str,
    max_characters: usize,
    pitch: f32,
    lit: Hsla,
) -> Option<gpui::AnyElement> {
    let columns = dot_columns(text, max_characters)?;
    let width = pitch * columns.len() as f32;
    let height = pitch * PANEL_ROWS as f32;
    let radius = pitch * 0.4;
    // gofer keeps unlit cells at 5%: present enough to read as a panel, quiet
    // enough that the lit glyph is all the eye takes in. Small panels drop
    // them: at a couple of pixels a dot, the panel reads as noise.
    let unlit = lit.opacity(if pitch < 4.0 { 0.0 } else { 0.05 });
    Some(
        canvas(
            |_, _, _| (),
            move |bounds, (), window, _| {
                for (x, column) in columns.iter().enumerate() {
                    for y in 0..PANEL_ROWS {
                        let on = (1..=GLYPH_ROWS).contains(&y) && column[y - 1];
                        let center = point(
                            bounds.origin.x + px(pitch * (x as f32 + 0.5)),
                            bounds.origin.y + px(pitch * (y as f32 + 0.5)),
                        );
                        let dot = gpui::Bounds::new(
                            point(center.x - px(radius), center.y - px(radius)),
                            size(px(radius * 2.0), px(radius * 2.0)),
                        );
                        window.paint_quad(
                            fill(dot, if on { lit } else { unlit }).corner_radii(px(radius)),
                        );
                    }
                }
            },
        )
        .w(px(width))
        .h(px(height))
        .into_any_element(),
    )
}

/// The place a terminal title names. Shells commonly title a window
/// `user@host:~/path`; the user and host repeat in every pane and say nothing
/// a terminal on this machine needs, so only the place is kept.
#[must_use]
pub fn terminal_place(title: &str) -> &str {
    let title = title.trim();
    if let Some((who, place)) = title.split_once(':')
        && let Some((user, host)) = who.split_once('@')
        && !user.is_empty()
        && !host.is_empty()
        && !who.contains(char::is_whitespace)
    {
        let place = place.trim();
        if !place.is_empty() {
            return place;
        }
    }
    title
}

/// Whether a title's place reads as a directory: `~/src`, `/etc`, or a
/// deep one cut as Ghostty's shell integration cuts it, `…/c/d/e`.
#[must_use]
pub fn is_path(place: &str) -> bool {
    (place.starts_with('~') || place.starts_with('/') || place.starts_with("…/"))
        && !place.contains(char::is_whitespace)
}

/// Whether a pane's title says what is running in it: it names the program,
/// or is anything but the directory a shell titles its pane with, as the
/// command line a shell's integration shows or a title the program set.
#[must_use]
pub fn title_says_what_runs(title: &str, program: &str) -> bool {
    title.to_lowercase().contains(&program.to_lowercase()) || !is_path(terminal_place(title))
}

/// A tab-sized name for a terminal title: the last component of a directory,
/// or the command that is running, cut to fit.
#[must_use]
pub fn tab_label(title: &str) -> String {
    let place = terminal_place(title);
    let label = if is_path(place) {
        place
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .filter(|component| !component.is_empty())
            .unwrap_or(place)
    } else {
        place
    };
    truncate_chars(label, 24)
}

/// `text` cut to at most `limit` characters, marking the cut with an ellipsis.
#[must_use]
pub fn truncate_chars(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    let mut cut = text
        .chars()
        .take(limit.saturating_sub(1))
        .collect::<String>()
        .trim_end()
        .to_owned();
    cut.push('…');
    cut
}

/// Names as a sentence lists them, each once: `a`, `a and b`, `a, b and
/// c`, and past three, the first two and how many more.
#[must_use]
pub fn names_list(names: &[String]) -> String {
    let mut unique: Vec<&str> = Vec::new();
    for name in names {
        if !unique.contains(&name.as_str()) {
            unique.push(name);
        }
    }
    match unique.as_slice() {
        [] => String::new(),
        [only] => (*only).to_owned(),
        [first, second] => format!("{first} and {second}"),
        [first, second, third] => format!("{first}, {second} and {third}"),
        [first, second, rest @ ..] => format!("{first}, {second} and {} more", rest.len()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_read_as_a_sentence() {
        let names = |list: &[&str]| {
            list.iter()
                .map(|name| (*name).to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(names_list(&names(&["cargo"])), "cargo");
        assert_eq!(names_list(&names(&["cargo", "cargo"])), "cargo");
        assert_eq!(names_list(&names(&["cargo", "nvim"])), "cargo and nvim");
        assert_eq!(names_list(&names(&["a", "b", "c"])), "a, b and c");
        assert_eq!(names_list(&names(&["a", "b", "c", "d"])), "a, b and 2 more");
    }

    #[test]
    fn dot_matrix_draws_session_names_and_refuses_unknown_glyphs() {
        let columns = dot_columns("main", 16).expect("glyphs");
        assert_eq!(columns.len(), 4 * GLYPH_COLUMNS + 3);
        // Punctuation is narrow: four digits, a colon and four gaps.
        let clock = dot_columns("12:04", 16).expect("glyphs");
        assert_eq!(clock.len(), 4 * GLYPH_COLUMNS + 1 + 4);
        assert!(dot_columns("✨", 16).is_none());
    }

    #[test]
    fn shell_titles_lose_the_user_and_host() {
        assert_eq!(terminal_place("ryanfirth@Personal-Mac:~"), "~");
        assert_eq!(terminal_place("me@box: ~/projects/mux"), "~/projects/mux");
        assert_eq!(terminal_place("nvim layout.rs"), "nvim layout.rs");
        assert_eq!(terminal_place("ssh me@box: test"), "ssh me@box: test");
    }

    #[test]
    fn a_title_other_than_a_directory_says_what_runs() {
        assert!(title_says_what_runs(
            "Wait 10 seconds | swarm-frontend",
            "node"
        ));
        assert!(title_says_what_runs("cargo test", "cargo"));
        assert!(title_says_what_runs("~/src/node-app", "node"));
        assert!(!title_says_what_runs("~/src", "node"));
        assert!(!title_says_what_runs("ryan@mac:~/projects", "node"));
        assert!(!title_says_what_runs("…/mux/crates/mux-daemon", "sleep"));
    }

    #[test]
    fn tab_labels_name_the_directory_or_the_command() {
        assert_eq!(tab_label("ryanfirth@Personal-Mac:~"), "~");
        assert_eq!(tab_label("ryanfirth@Personal-Mac:~/projects/mux"), "mux");
        assert_eq!(tab_label("/"), "/");
        assert_eq!(tab_label("cargo test -p mux"), "cargo test -p mux");
        assert_eq!(
            tab_label("vim apps/mux/src/gpui_main.rs"),
            "vim apps/mux/src/gpui_m…"
        );
    }

    #[test]
    fn inks_cycle_through_every_colour() {
        let mut ink = Ink::Peach;
        for expected in [Ink::Rose, Ink::Teal, Ink::Gold, Ink::Peach] {
            ink = ink.next();
            assert_eq!(ink, expected);
        }
        assert_eq!(Ink::for_position(5), Ink::Rose);
    }
}
