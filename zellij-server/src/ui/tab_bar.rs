//! The compact tab bar: a single row at the bottom of the screen, drawn by the server itself.
//!
//! ` session  NORMAL   1 editor   2 logs [FULLSCREEN]   3 build `

use crate::panes::{AnsiCode, RcCharacterStyles, TerminalCharacter};
use zellij_utils::data::{InputMode, PaletteColor, Style};
use zellij_utils::graphemes;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabBarTab {
    pub name: String,
    pub active: bool,
    pub fullscreen: bool,
    pub sync: bool,
    pub bell: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabBarState {
    pub session_name: String,
    pub mode: InputMode,
    pub tabs: Vec<TabBarTab>,
    pub cols: usize,
}

struct Segment {
    text: String,
    fg: PaletteColor,
    bg: PaletteColor,
    bold: bool,
}

fn mode_label(mode: InputMode) -> &'static str {
    match mode {
        InputMode::Normal => "NORMAL",
        InputMode::Locked => "LOCKED",
        InputMode::Resize => "RESIZE",
        InputMode::Pane => "PANE",
        InputMode::Tab => "TAB",
        InputMode::Scroll => "SCROLL",
        InputMode::EnterSearch => "SEARCH",
        InputMode::Search => "SEARCH",
        InputMode::RenameTab => "RENAME",
        InputMode::RenamePane => "RENAME",
        InputMode::RenameSession => "RENAME",
        InputMode::Session => "SESSION",
        InputMode::Move => "MOVE",
        InputMode::Prompt => "PROMPT",
        InputMode::Tmux => "TMUX",
    }
}

fn tab_label(index: usize, tab: &TabBarTab) -> String {
    let mut label = format!(" {} {}", index + 1, tab.name);
    if tab.fullscreen {
        label.push_str(" [FULLSCREEN]");
    }
    if tab.sync {
        label.push_str(" [SYNC]");
    }
    if tab.bell {
        label.push_str(" [!]");
    }
    label.push(' ');
    label
}

fn to_characters(segment: &Segment) -> Vec<TerminalCharacter> {
    let mut styles = RcCharacterStyles::reset();
    styles.update(|styles| {
        styles.foreground = Some(AnsiCode::from(segment.fg));
        styles.background = Some(AnsiCode::from(segment.bg));
        if segment.bold {
            styles.bold = Some(AnsiCode::On);
        }
    });
    graphemes::clusters(&segment.text)
        .filter(|(_, width)| *width > 0)
        .filter_map(|(cluster, width)| {
            TerminalCharacter::from_cluster(cluster, width, styles.clone())
        })
        .collect()
}

fn width_of(segments: &[Segment]) -> usize {
    segments
        .iter()
        .map(|s| graphemes::display_width(&s.text))
        .sum()
}

/// Render the bar to exactly `state.cols` columns.
///
/// When the tabs do not fit, the ones furthest from the active tab are dropped and replaced by
/// `<` / `>` markers, so the active tab always stays visible.
pub fn render_tab_bar(state: &TabBarState, style: &Style) -> Vec<TerminalCharacter> {
    let colors = &style.colors;
    let bar_bg = colors.text_unselected.background;
    let head = vec![
        Segment {
            text: format!(" {} ", state.session_name),
            fg: colors.text_unselected.emphasis_0,
            bg: bar_bg,
            bold: true,
        },
        Segment {
            text: format!(" {} ", mode_label(state.mode)),
            fg: colors.ribbon_selected.base,
            bg: if state.mode == InputMode::Locked {
                colors.ribbon_unselected.background
            } else {
                colors.ribbon_selected.background
            },
            bold: true,
        },
        Segment {
            text: " ".to_owned(),
            fg: colors.text_unselected.base,
            bg: bar_bg,
            bold: false,
        },
    ];
    let tab_segments: Vec<Segment> = state
        .tabs
        .iter()
        .enumerate()
        .map(|(i, tab)| {
            let ribbon = if tab.active {
                colors.ribbon_selected
            } else {
                colors.ribbon_unselected
            };
            Segment {
                text: tab_label(i, tab),
                fg: if tab.bell && !tab.active {
                    colors.exit_code_error.base
                } else {
                    ribbon.base
                },
                bg: ribbon.background,
                bold: tab.active,
            }
        })
        .collect();

    let budget = state.cols.saturating_sub(width_of(&head));
    let active = state.tabs.iter().position(|t| t.active).unwrap_or(0);
    // grow a window of tabs around the active one while it fits
    let (mut first, mut last) = (active, active);
    let marker_room = 3;
    let fits = |first: usize, last: usize| {
        let mut width = width_of(&tab_segments[first..=last]);
        if first > 0 {
            width += marker_room;
        }
        if last + 1 < tab_segments.len() {
            width += marker_room;
        }
        width <= budget
    };
    if !tab_segments.is_empty() {
        loop {
            let mut grew = false;
            if last + 1 < tab_segments.len() && fits(first, last + 1) {
                last += 1;
                grew = true;
            }
            if first > 0 && fits(first - 1, last) {
                first -= 1;
                grew = true;
            }
            if !grew {
                break;
            }
        }
    }

    let mut characters: Vec<TerminalCharacter> = head.iter().flat_map(to_characters).collect();
    let marker = |text: &str| Segment {
        text: text.to_owned(),
        fg: colors.text_unselected.emphasis_1,
        bg: bar_bg,
        bold: true,
    };
    if !tab_segments.is_empty() {
        if first > 0 {
            characters.extend(to_characters(&marker(" < ")));
        }
        for segment in &tab_segments[first..=last] {
            characters.extend(to_characters(segment));
        }
        if last + 1 < tab_segments.len() {
            characters.extend(to_characters(&marker(" > ")));
        }
    }

    // pad (or truncate) to the full width so stale content never shows through
    let mut width: usize = characters.iter().map(|c| c.width()).sum();
    while width > state.cols {
        match characters.pop() {
            Some(c) => width -= c.width(),
            None => break,
        }
    }
    let filler = to_characters(&Segment {
        text: " ".repeat(state.cols.saturating_sub(width)),
        fg: colors.text_unselected.base,
        bg: bar_bg,
        bold: false,
    });
    characters.extend(filler);
    characters
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text_of(characters: &[TerminalCharacter]) -> String {
        characters.iter().map(|c| c.text().into_owned()).collect()
    }

    fn tab(name: &str, active: bool) -> TabBarTab {
        TabBarTab {
            name: name.to_owned(),
            active,
            fullscreen: false,
            sync: false,
            bell: false,
        }
    }

    #[test]
    fn renders_session_mode_and_tabs_padded_to_width() {
        let state = TabBarState {
            session_name: "work".to_owned(),
            mode: InputMode::Locked,
            tabs: vec![tab("editor", true), tab("logs", false)],
            cols: 50,
        };
        let characters = render_tab_bar(&state, &Style::default());
        let text = text_of(&characters);
        assert_eq!(characters.iter().map(|c| c.width()).sum::<usize>(), 50);
        assert!(
            text.starts_with(" work  LOCKED   1 editor  2 logs "),
            "{text:?}"
        );
    }

    #[test]
    fn keeps_the_active_tab_visible_when_tabs_do_not_fit() {
        let tabs = (0..20).map(|i| tab(&format!("tab-{i}"), i == 15)).collect();
        let state = TabBarState {
            session_name: "s".to_owned(),
            mode: InputMode::Normal,
            tabs,
            cols: 40,
        };
        let text = text_of(&render_tab_bar(&state, &Style::default()));
        assert!(text.contains("16 tab-15"), "{text:?}");
        assert!(text.contains(" < "), "{text:?}");
        assert_eq!(text.chars().count(), 40);
    }

    #[test]
    fn marks_fullscreen_sync_and_bell() {
        let state = TabBarState {
            session_name: "s".to_owned(),
            mode: InputMode::Normal,
            tabs: vec![
                TabBarTab {
                    name: "a".to_owned(),
                    active: true,
                    fullscreen: true,
                    sync: true,
                    bell: false,
                },
                TabBarTab {
                    name: "b".to_owned(),
                    active: false,
                    fullscreen: false,
                    sync: false,
                    bell: true,
                },
            ],
            cols: 80,
        };
        let text = text_of(&render_tab_bar(&state, &Style::default()));
        assert!(text.contains("1 a [FULLSCREEN] [SYNC]"), "{text:?}");
        assert!(text.contains("2 b [!]"), "{text:?}");
    }
}
