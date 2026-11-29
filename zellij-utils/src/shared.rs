//! Some general utility functions.

use crate::data::{Palette, PaletteColor, PaletteSource, ThemeHue};
use crate::envs::get_session_name;

#[cfg(unix)]
pub use unix_only::*;

#[cfg(unix)]
mod unix_only {
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::{fs, io};

    pub fn set_permissions(path: &Path, mode: u32) -> io::Result<()> {
        let mut permissions = fs::metadata(path)?.permissions();
        permissions.set_mode(mode);
        fs::set_permissions(path, permissions)
    }
}

#[cfg(not(unix))]
pub fn set_permissions(_path: &std::path::Path, _mode: u32) -> std::io::Result<()> {
    Ok(())
}

pub fn clean_string_from_control_and_linebreak(input: &str) -> String {
    input
        .chars()
        .filter(|c| {
            !c.is_control() &&
            *c != '\n' &&      // line feed
            *c != '\r' &&      // carriage return
            *c != '\u{2028}' && // line separator
            *c != '\u{2029}' // paragraph separator
        })
        .collect()
}

pub fn make_terminal_title(pane_title: &str) -> String {
    let pane_title = crate::graphemes::strip_control_characters(pane_title);
    format!(
        "\u{1b}]0;{}{}\u{07}",
        get_session_name()
            .map(|n| {
                let n = crate::graphemes::strip_control_characters(&n).into_owned();
                if pane_title.is_empty() {
                    format!("{}", n)
                } else {
                    format!("{} | ", n)
                }
            })
            .unwrap_or_default(),
        pane_title
    )
}

// Colors
pub mod colors {
    pub const WHITE: u8 = 255;
    pub const GREEN: u8 = 154;
    pub const GRAY: u8 = 238;
    pub const BRIGHT_GRAY: u8 = 245;
    pub const RED: u8 = 124;
    pub const ORANGE: u8 = 166;
    pub const BLACK: u8 = 16;
    pub const MAGENTA: u8 = 201;
    pub const CYAN: u8 = 51;
    pub const YELLOW: u8 = 226;
    pub const BLUE: u8 = 45;
    pub const PURPLE: u8 = 99;
    pub const GOLD: u8 = 136;
    pub const SILVER: u8 = 245;
    pub const PINK: u8 = 207;
    pub const BROWN: u8 = 215;
}

pub mod default_theme_colors {
    pub const BACKGROUND: (u8, u8, u8) = (11, 11, 11);
    pub const SURFACE: (u8, u8, u8) = (56, 56, 56);
    pub const SHADOW: (u8, u8, u8) = (32, 32, 32);
    pub const RIBBON: (u8, u8, u8) = (152, 152, 152);
    pub const RIBBON_HOVER: (u8, u8, u8) = (220, 220, 220);
    pub const FOREGROUND: (u8, u8, u8) = (215, 215, 215);
    pub const MUTED: (u8, u8, u8) = (137, 137, 137);
    pub const DIM: (u8, u8, u8) = (105, 105, 105);
    pub const GREEN: (u8, u8, u8) = (150, 220, 90);
    pub const GOLD: (u8, u8, u8) = (255, 205, 80);
    pub const BLUE: (u8, u8, u8) = (70, 175, 255);
    pub const ROSE: (u8, u8, u8) = (255, 95, 110);
    pub const VIOLET: (u8, u8, u8) = (217, 140, 255);
    pub const TEAL: (u8, u8, u8) = (60, 215, 200);
    pub const PINK: (u8, u8, u8) = (255, 130, 200);
    pub const PURPLE: (u8, u8, u8) = (160, 150, 255);
    pub const ORANGE: (u8, u8, u8) = (255, 145, 70);
    pub const SAND: (u8, u8, u8) = (240, 190, 140);
    pub const WINE: (u8, u8, u8) = (79, 26, 34);
    pub const NAVY: (u8, u8, u8) = (20, 49, 79);
    pub const BELL: (u8, u8, u8) = (99, 11, 20);
    pub const PLUM: (u8, u8, u8) = (60, 20, 70);
}

pub fn default_palette() -> Palette {
    Palette {
        source: PaletteSource::Default,
        theme_hue: ThemeHue::Dark,
        fg: PaletteColor::Rgb(default_theme_colors::FOREGROUND),
        bg: PaletteColor::Rgb(default_theme_colors::BACKGROUND),
        black: PaletteColor::Rgb(default_theme_colors::BACKGROUND),
        red: PaletteColor::Rgb(default_theme_colors::ROSE),
        green: PaletteColor::Rgb(default_theme_colors::GREEN),
        yellow: PaletteColor::Rgb(default_theme_colors::GOLD),
        blue: PaletteColor::Rgb(default_theme_colors::BLUE),
        magenta: PaletteColor::Rgb(default_theme_colors::PINK),
        cyan: PaletteColor::Rgb(default_theme_colors::TEAL),
        white: PaletteColor::Rgb(default_theme_colors::FOREGROUND),
        orange: PaletteColor::Rgb(default_theme_colors::ORANGE),
        gray: PaletteColor::Rgb(default_theme_colors::SURFACE),
        purple: PaletteColor::Rgb(default_theme_colors::PURPLE),
        gold: PaletteColor::Rgb(default_theme_colors::GOLD),
        silver: PaletteColor::Rgb(default_theme_colors::MUTED),
        pink: PaletteColor::Rgb(default_theme_colors::PINK),
        brown: PaletteColor::Rgb(default_theme_colors::SAND),
    }
}

// Dark magic
pub fn detect_theme_hue(bg: PaletteColor) -> ThemeHue {
    match bg {
        PaletteColor::Rgb((r, g, b)) => {
            // HSP, P stands for perceived brightness
            let hsp: f64 = (0.299 * (r as f64 * r as f64)
                + 0.587 * (g as f64 * g as f64)
                + 0.114 * (b as f64 * b as f64))
                .sqrt();
            match hsp > 127.5 {
                true => ThemeHue::Light,
                false => ThemeHue::Dark,
            }
        },
        _ => ThemeHue::Dark,
    }
}

// (this was shamelessly copied from alacritty)
//
// This returns the current terminal version as a unique number based on the
// semver version. The different versions are padded to ensure that a higher semver version will
// always report a higher version number.
pub fn version_number(mut version: &str) -> usize {
    if let Some(separator) = version.rfind('-') {
        version = &version[..separator];
    }

    let mut version_number = 0;

    let semver_versions = version.split('.');
    for (i, semver_version) in semver_versions.rev().enumerate() {
        let semver_number = semver_version.parse::<usize>().unwrap_or(0);
        version_number += usize::pow(100, i as u32) * semver_number;
    }

    version_number
}

#[cfg(test)]
mod adjust_to_size_tests {
    use super::*;

    #[test]
    fn terminal_title_has_no_control_characters() {
        let title = make_terminal_title("a\u{7}b\u{1b}c");
        assert!(title.ends_with("abc\u{7}"));
        assert_eq!(title.matches('\u{1b}').count(), 1);
    }
}
