use crate::home::default_layout_dir;
use crate::input::actions::Action;
use crate::input::config::{ConversionError, KdlError};
use crate::input::keybinds::Keybinds;
use crate::input::layout::{Layout, Run};
pub use crate::input::options::PaneFrameStyle;

use crate::position::Position;
use crate::shared::{colors as ansi_colors, default_theme_colors as default_colors};
use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::fs::Metadata;
use std::hash::{Hash, Hasher};

use std::path::{Path, PathBuf};
use std::str::{self, FromStr};
use std::time::Duration;
use strum_macros::{Display, EnumIter};
use unicode_width::UnicodeWidthChar;

#[cfg(not(target_family = "wasm"))]
use crate::vendored::termwiz::input::{KeyCode, KeyCodeEncodeModes, KeyboardEncoding, Modifiers};

pub type ClientId = u32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum UnblockCondition {
    /// Unblock only when exit status is 0 (success)
    OnExitSuccess,
    /// Unblock only when exit status is non-zero (failure)
    OnExitFailure,
    /// Unblock on any exit (success or failure)
    OnAnyExit,
}

impl UnblockCondition {
    /// Check if the condition is met for the given exit status
    pub fn is_met(&self, exit_status: i32) -> bool {
        match self {
            UnblockCondition::OnExitSuccess => exit_status == 0,
            UnblockCondition::OnExitFailure => exit_status != 0,
            UnblockCondition::OnAnyExit => true,
        }
    }
}

pub fn client_slot_to_colors(
    display_slot: usize,
    colors: MultiplayerColors,
) -> Option<(PaletteColor, PaletteColor)> {
    // (primary color, secondary color)
    let black = PaletteColor::EightBit(ansi_colors::BLACK);
    match display_slot {
        1 => Some((colors.player_1, black)),
        2 => Some((colors.player_2, black)),
        3 => Some((colors.player_3, black)),
        4 => Some((colors.player_4, black)),
        5 => Some((colors.player_5, black)),
        6 => Some((colors.player_6, black)),
        7 => Some((colors.player_7, black)),
        8 => Some((colors.player_8, black)),
        9 => Some((colors.player_9, black)),
        10 => Some((colors.player_10, black)),
        _ => None,
    }
}

impl FromStr for KeyWithModifier {
    type Err = Box<dyn std::error::Error>;
    fn from_str(key_str: &str) -> Result<Self, Self::Err> {
        let mut key_string_parts: Vec<&str> = key_str.split_ascii_whitespace().collect();
        let bare_key: BareKey = BareKey::from_str(key_string_parts.pop().ok_or("empty key")?)?;
        let mut key_modifiers: BTreeSet<KeyModifier> = BTreeSet::new();
        for stringified_modifier in key_string_parts {
            key_modifiers.insert(KeyModifier::from_str(stringified_modifier)?);
        }
        Ok(KeyWithModifier {
            bare_key,
            key_modifiers,
        })
    }
}

#[derive(Debug, Clone, Eq, Serialize, Deserialize, PartialOrd, Ord)]
pub struct KeyWithModifier {
    pub bare_key: BareKey,
    pub key_modifiers: BTreeSet<KeyModifier>,
}

impl PartialEq for KeyWithModifier {
    fn eq(&self, other: &Self) -> bool {
        match (self.bare_key, other.bare_key) {
            (BareKey::Char(self_char), BareKey::Char(other_char))
                if self_char.to_ascii_lowercase() == other_char.to_ascii_lowercase() =>
            {
                let mut self_cloned = self.clone();
                let mut other_cloned = other.clone();
                if self_char.is_ascii_uppercase() {
                    self_cloned.bare_key = BareKey::Char(self_char.to_ascii_lowercase());
                    self_cloned.key_modifiers.insert(KeyModifier::Shift);
                }
                if other_char.is_ascii_uppercase() {
                    other_cloned.bare_key = BareKey::Char(self_char.to_ascii_lowercase());
                    other_cloned.key_modifiers.insert(KeyModifier::Shift);
                }
                self_cloned.bare_key == other_cloned.bare_key
                    && self_cloned.key_modifiers == other_cloned.key_modifiers
            },
            _ => self.bare_key == other.bare_key && self.key_modifiers == other.key_modifiers,
        }
    }
}

impl Hash for KeyWithModifier {
    fn hash<H: Hasher>(&self, state: &mut H) {
        match self.bare_key {
            BareKey::Char(character) if character.is_ascii_uppercase() => {
                let mut to_hash = self.clone();
                to_hash.bare_key = BareKey::Char(character.to_ascii_lowercase());
                to_hash.key_modifiers.insert(KeyModifier::Shift);
                to_hash.bare_key.hash(state);
                to_hash.key_modifiers.hash(state);
            },
            _ => {
                self.bare_key.hash(state);
                self.key_modifiers.hash(state);
            },
        }
    }
}

impl fmt::Display for KeyWithModifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.key_modifiers.is_empty() {
            write!(f, "{}", self.bare_key)
        } else {
            write!(
                f,
                "{} {}",
                self.key_modifiers
                    .iter()
                    .map(|m| m.to_string())
                    .collect::<Vec<_>>()
                    .join(" "),
                self.bare_key
            )
        }
    }
}

#[cfg(not(target_family = "wasm"))]
impl Into<Modifiers> for &KeyModifier {
    fn into(self) -> Modifiers {
        match self {
            KeyModifier::Shift => Modifiers::SHIFT,
            KeyModifier::Alt => Modifiers::ALT,
            KeyModifier::Ctrl => Modifiers::CTRL,
            KeyModifier::Super => Modifiers::SUPER,
        }
    }
}

#[derive(Eq, Clone, Copy, Debug, PartialEq, Hash, Deserialize, Serialize, PartialOrd, Ord)]
pub enum BareKey {
    PageDown,
    PageUp,
    Left,
    Down,
    Up,
    Right,
    Home,
    End,
    Backspace,
    Delete,
    Insert,
    F(u8),
    Char(char),
    Tab,
    Esc,
    Enter,
    CapsLock,
    ScrollLock,
    NumLock,
    PrintScreen,
    Pause,
    Menu,
}

impl fmt::Display for BareKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BareKey::PageDown => write!(f, "PgDn"),
            BareKey::PageUp => write!(f, "PgUp"),
            BareKey::Left => write!(f, "←"),
            BareKey::Down => write!(f, "↓"),
            BareKey::Up => write!(f, "↑"),
            BareKey::Right => write!(f, "→"),
            BareKey::Home => write!(f, "HOME"),
            BareKey::End => write!(f, "END"),
            BareKey::Backspace => write!(f, "BACKSPACE"),
            BareKey::Delete => write!(f, "DEL"),
            BareKey::Insert => write!(f, "INS"),
            BareKey::F(index) => write!(f, "F{}", index),
            BareKey::Char(' ') => write!(f, "SPACE"),
            BareKey::Char(character) => write!(f, "{}", character),
            BareKey::Tab => write!(f, "TAB"),
            BareKey::Esc => write!(f, "ESC"),
            BareKey::Enter => write!(f, "ENTER"),
            BareKey::CapsLock => write!(f, "CAPSlOCK"),
            BareKey::ScrollLock => write!(f, "SCROLLlOCK"),
            BareKey::NumLock => write!(f, "NUMLOCK"),
            BareKey::PrintScreen => write!(f, "PRINTSCREEN"),
            BareKey::Pause => write!(f, "PAUSE"),
            BareKey::Menu => write!(f, "MENU"),
        }
    }
}

impl FromStr for BareKey {
    type Err = Box<dyn std::error::Error>;
    fn from_str(key_str: &str) -> Result<Self, Self::Err> {
        match key_str.to_ascii_lowercase().as_str() {
            "pagedown" => Ok(BareKey::PageDown),
            "pageup" => Ok(BareKey::PageUp),
            "left" => Ok(BareKey::Left),
            "down" => Ok(BareKey::Down),
            "up" => Ok(BareKey::Up),
            "right" => Ok(BareKey::Right),
            "home" => Ok(BareKey::Home),
            "end" => Ok(BareKey::End),
            "backspace" => Ok(BareKey::Backspace),
            "delete" => Ok(BareKey::Delete),
            "del" => Ok(BareKey::Delete),
            "insert" => Ok(BareKey::Insert),
            "f1" => Ok(BareKey::F(1)),
            "f2" => Ok(BareKey::F(2)),
            "f3" => Ok(BareKey::F(3)),
            "f4" => Ok(BareKey::F(4)),
            "f5" => Ok(BareKey::F(5)),
            "f6" => Ok(BareKey::F(6)),
            "f7" => Ok(BareKey::F(7)),
            "f8" => Ok(BareKey::F(8)),
            "f9" => Ok(BareKey::F(9)),
            "f10" => Ok(BareKey::F(10)),
            "f11" => Ok(BareKey::F(11)),
            "f12" => Ok(BareKey::F(12)),
            "tab" => Ok(BareKey::Tab),
            "esc" => Ok(BareKey::Esc),
            "enter" => Ok(BareKey::Enter),
            "capslock" => Ok(BareKey::CapsLock),
            "scrolllock" => Ok(BareKey::ScrollLock),
            "numlock" => Ok(BareKey::NumLock),
            "printscreen" => Ok(BareKey::PrintScreen),
            "pause" => Ok(BareKey::Pause),
            "menu" => Ok(BareKey::Menu),
            "space" => Ok(BareKey::Char(' ')),
            _ => {
                if key_str.chars().count() == 1 {
                    if let Some(character) = key_str.chars().next() {
                        return Ok(BareKey::Char(character));
                    }
                }
                Err("unsupported key".into())
            },
        }
    }
}

#[derive(
    Eq, Clone, Copy, Debug, PartialEq, Hash, Deserialize, Serialize, PartialOrd, Ord, Display,
)]
pub enum KeyModifier {
    Ctrl,
    Alt,
    Shift,
    Super,
}

impl FromStr for KeyModifier {
    type Err = Box<dyn std::error::Error>;
    fn from_str(key_str: &str) -> Result<Self, Self::Err> {
        match key_str.to_ascii_lowercase().as_str() {
            "shift" => Ok(KeyModifier::Shift),
            "alt" => Ok(KeyModifier::Alt),
            "ctrl" => Ok(KeyModifier::Ctrl),
            "super" => Ok(KeyModifier::Super),
            _ => Err("unsupported modifier".into()),
        }
    }
}

impl BareKey {
    pub fn from_bytes_with_u(bytes: &[u8]) -> Option<Self> {
        match str::from_utf8(bytes) {
            Ok("27") => Some(BareKey::Esc),
            Ok("13") => Some(BareKey::Enter),
            Ok("9") => Some(BareKey::Tab),
            Ok("127") => Some(BareKey::Backspace),
            Ok("57358") => Some(BareKey::CapsLock),
            Ok("57359") => Some(BareKey::ScrollLock),
            Ok("57360") => Some(BareKey::NumLock),
            Ok("57361") => Some(BareKey::PrintScreen),
            Ok("57362") => Some(BareKey::Pause),
            Ok("57363") => Some(BareKey::Menu),
            Ok("57399") => Some(BareKey::Char('0')),
            Ok("57400") => Some(BareKey::Char('1')),
            Ok("57401") => Some(BareKey::Char('2')),
            Ok("57402") => Some(BareKey::Char('3')),
            Ok("57403") => Some(BareKey::Char('4')),
            Ok("57404") => Some(BareKey::Char('5')),
            Ok("57405") => Some(BareKey::Char('6')),
            Ok("57406") => Some(BareKey::Char('7')),
            Ok("57407") => Some(BareKey::Char('8')),
            Ok("57408") => Some(BareKey::Char('9')),
            Ok("57409") => Some(BareKey::Char('.')),
            Ok("57410") => Some(BareKey::Char('/')),
            Ok("57411") => Some(BareKey::Char('*')),
            Ok("57412") => Some(BareKey::Char('-')),
            Ok("57413") => Some(BareKey::Char('+')),
            Ok("57414") => Some(BareKey::Enter),
            Ok("57415") => Some(BareKey::Char('=')),
            Ok("57417") => Some(BareKey::Left),
            Ok("57418") => Some(BareKey::Right),
            Ok("57419") => Some(BareKey::Up),
            Ok("57420") => Some(BareKey::Down),
            Ok("57421") => Some(BareKey::PageUp),
            Ok("57422") => Some(BareKey::PageDown),
            Ok("57423") => Some(BareKey::Home),
            Ok("57424") => Some(BareKey::End),
            Ok("57425") => Some(BareKey::Insert),
            Ok("57426") => Some(BareKey::Delete),
            Ok(num) => u32::from_str_radix(num, 10)
                .ok()
                .and_then(char::from_u32)
                .map(BareKey::Char),
            _ => None,
        }
    }
    pub fn from_bytes_with_tilde(bytes: &[u8]) -> Option<Self> {
        match str::from_utf8(bytes) {
            Ok("2") => Some(BareKey::Insert),
            Ok("3") => Some(BareKey::Delete),
            Ok("5") => Some(BareKey::PageUp),
            Ok("6") => Some(BareKey::PageDown),
            Ok("7") => Some(BareKey::Home),
            Ok("8") => Some(BareKey::End),
            Ok("11") => Some(BareKey::F(1)),
            Ok("12") => Some(BareKey::F(2)),
            Ok("13") => Some(BareKey::F(3)),
            Ok("14") => Some(BareKey::F(4)),
            Ok("15") => Some(BareKey::F(5)),
            Ok("17") => Some(BareKey::F(6)),
            Ok("18") => Some(BareKey::F(7)),
            Ok("19") => Some(BareKey::F(8)),
            Ok("20") => Some(BareKey::F(9)),
            Ok("21") => Some(BareKey::F(10)),
            Ok("23") => Some(BareKey::F(11)),
            Ok("24") => Some(BareKey::F(12)),
            _ => None,
        }
    }
    pub fn from_bytes_with_no_ending_byte(bytes: &[u8]) -> Option<Self> {
        match str::from_utf8(bytes) {
            Ok("1D") | Ok("D") => Some(BareKey::Left),
            Ok("1C") | Ok("C") => Some(BareKey::Right),
            Ok("1A") | Ok("A") => Some(BareKey::Up),
            Ok("1B") | Ok("B") => Some(BareKey::Down),
            Ok("1H") | Ok("H") => Some(BareKey::Home),
            Ok("1F") | Ok("F") => Some(BareKey::End),
            Ok("1P") | Ok("P") => Some(BareKey::F(1)),
            Ok("1Q") | Ok("Q") => Some(BareKey::F(2)),
            Ok("1S") | Ok("S") => Some(BareKey::F(4)),
            _ => None,
        }
    }
}

bitflags::bitflags! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    struct ModifierFlags: u8 {
        const SHIFT   = 0b0000_0001;
        const ALT     = 0b0000_0010;
        const CONTROL = 0b0000_0100;
        const SUPER   = 0b0000_1000;
        // we don't actually use the below, left here for completeness in case we want to add them
        // later
        const HYPER = 0b0001_0000;
        const META = 0b0010_0000;
        const CAPS_LOCK = 0b0100_0000;
        const NUM_LOCK = 0b1000_0000;
    }
}

impl KeyModifier {
    pub fn from_bytes(bytes: &[u8]) -> BTreeSet<KeyModifier> {
        let modifier_flags = str::from_utf8(bytes)
            .ok() // convert to string: (eg. "16")
            .and_then(|s| u8::from_str_radix(&s, 10).ok()) // convert to u8: (eg. 16)
            .map(|s| s.saturating_sub(1)) // subtract 1: (eg. 15)
            .and_then(|b| ModifierFlags::from_bits(b)); // bitflags: (0b0000_1111: Shift, Alt, Control, Super)
        let mut key_modifiers = BTreeSet::new();
        if let Some(modifier_flags) = modifier_flags {
            for name in modifier_flags.iter() {
                match name {
                    ModifierFlags::SHIFT => key_modifiers.insert(KeyModifier::Shift),
                    ModifierFlags::ALT => key_modifiers.insert(KeyModifier::Alt),
                    ModifierFlags::CONTROL => key_modifiers.insert(KeyModifier::Ctrl),
                    ModifierFlags::SUPER => key_modifiers.insert(KeyModifier::Super),
                    _ => false,
                };
            }
        }
        key_modifiers
    }
}

impl KeyWithModifier {
    pub fn new(bare_key: BareKey) -> Self {
        KeyWithModifier {
            bare_key,
            key_modifiers: BTreeSet::new(),
        }
    }
    pub fn new_with_modifiers(bare_key: BareKey, key_modifiers: BTreeSet<KeyModifier>) -> Self {
        KeyWithModifier {
            bare_key,
            key_modifiers,
        }
    }
    pub fn with_shift_modifier(mut self) -> Self {
        self.key_modifiers.insert(KeyModifier::Shift);
        self
    }
    pub fn with_alt_modifier(mut self) -> Self {
        self.key_modifiers.insert(KeyModifier::Alt);
        self
    }
    pub fn with_ctrl_modifier(mut self) -> Self {
        self.key_modifiers.insert(KeyModifier::Ctrl);
        self
    }
    pub fn with_super_modifier(mut self) -> Self {
        self.key_modifiers.insert(KeyModifier::Super);
        self
    }
    pub fn from_bytes_with_u(number_bytes: &[u8], modifier_bytes: &[u8]) -> Option<Self> {
        // CSI number ; modifiers u
        let bare_key = BareKey::from_bytes_with_u(number_bytes);
        match bare_key {
            Some(bare_key) => {
                let key_modifiers = KeyModifier::from_bytes(modifier_bytes);
                Some(KeyWithModifier {
                    bare_key,
                    key_modifiers,
                })
            },
            _ => None,
        }
    }
    pub fn from_bytes_with_tilde(number_bytes: &[u8], modifier_bytes: &[u8]) -> Option<Self> {
        // CSI number ; modifiers ~
        let bare_key = BareKey::from_bytes_with_tilde(number_bytes);
        match bare_key {
            Some(bare_key) => {
                let key_modifiers = KeyModifier::from_bytes(modifier_bytes);
                Some(KeyWithModifier {
                    bare_key,
                    key_modifiers,
                })
            },
            _ => None,
        }
    }
    pub fn from_bytes_with_no_ending_byte(
        number_bytes: &[u8],
        modifier_bytes: &[u8],
    ) -> Option<Self> {
        // CSI 1; modifiers [ABCDEFHPQS]
        let bare_key = BareKey::from_bytes_with_no_ending_byte(number_bytes);
        match bare_key {
            Some(bare_key) => {
                let key_modifiers = KeyModifier::from_bytes(modifier_bytes);
                Some(KeyWithModifier {
                    bare_key,
                    key_modifiers,
                })
            },
            _ => None,
        }
    }
    pub fn is_key_without_modifier(&self, key: BareKey) -> bool {
        self.bare_key == key && self.key_modifiers.is_empty()
    }
    pub fn is_key_with_ctrl_modifier(&self, key: BareKey) -> bool {
        self.bare_key == key && self.key_modifiers.contains(&KeyModifier::Ctrl)
    }
    #[cfg(not(target_family = "wasm"))]
    pub fn to_termwiz_modifiers(&self) -> Modifiers {
        let mut modifiers = Modifiers::empty();
        for modifier in &self.key_modifiers {
            modifiers.set(modifier.into(), true);
        }
        modifiers
    }
    #[cfg(not(target_family = "wasm"))]
    pub fn to_termwiz_keycode(&self) -> KeyCode {
        match self.bare_key {
            BareKey::PageDown => KeyCode::PageDown,
            BareKey::PageUp => KeyCode::PageUp,
            BareKey::Left => KeyCode::LeftArrow,
            BareKey::Down => KeyCode::DownArrow,
            BareKey::Up => KeyCode::UpArrow,
            BareKey::Right => KeyCode::RightArrow,
            BareKey::Home => KeyCode::Home,
            BareKey::End => KeyCode::End,
            BareKey::Backspace => KeyCode::Backspace,
            BareKey::Delete => KeyCode::Delete,
            BareKey::Insert => KeyCode::Insert,
            BareKey::F(index) => KeyCode::Function(index),
            BareKey::Char(character) => KeyCode::Char(character),
            BareKey::Tab => KeyCode::Tab,
            BareKey::Esc => KeyCode::Escape,
            BareKey::Enter => KeyCode::Enter,
            BareKey::CapsLock => KeyCode::CapsLock,
            BareKey::ScrollLock => KeyCode::ScrollLock,
            BareKey::NumLock => KeyCode::NumLock,
            BareKey::PrintScreen => KeyCode::PrintScreen,
            BareKey::Pause => KeyCode::Pause,
            BareKey::Menu => KeyCode::Menu,
        }
    }
    #[cfg(not(target_family = "wasm"))]
    pub fn serialize_non_kitty(&self) -> Option<String> {
        let modifiers = self.to_termwiz_modifiers();
        let key_code_encode_modes = KeyCodeEncodeModes {
            encoding: KeyboardEncoding::Xterm,
            // all these flags are false because they have been dealt with before this
            // serialization
            application_cursor_keys: false,
            newline_mode: false,
            modify_other_keys: None,
        };
        self.to_termwiz_keycode()
            .encode(modifiers, key_code_encode_modes, true)
            .ok()
    }
    #[cfg(not(target_family = "wasm"))]
    pub fn serialize_kitty(&self) -> Option<String> {
        let shift = self.key_modifiers.contains(&KeyModifier::Shift);
        let alt = self.key_modifiers.contains(&KeyModifier::Alt);
        let ctrl = self.key_modifiers.contains(&KeyModifier::Ctrl);
        let sup = self.key_modifiers.contains(&KeyModifier::Super);
        let modifier_value = |shift: bool| -> u8 {
            1 + shift as u8 + 2 * alt as u8 + 4 * ctrl as u8 + 8 * sup as u8
        };
        let mods = modifier_value(shift);
        let csi_u = |code: u32, mods: u8| {
            if mods > 1 {
                format!("\u{1b}[{};{}u", code, mods)
            } else {
                format!("\u{1b}[{}u", code)
            }
        };
        let csi_letter = |letter: char| {
            if mods > 1 {
                format!("\u{1b}[1;{}{}", mods, letter)
            } else {
                format!("\u{1b}[{}", letter)
            }
        };
        let ss3_or_csi_letter = |letter: char| {
            if mods > 1 {
                format!("\u{1b}[1;{}{}", mods, letter)
            } else {
                format!("\u{1b}O{}", letter)
            }
        };
        let csi_tilde = |number: u8| {
            if mods > 1 {
                format!("\u{1b}[{};{}~", number, mods)
            } else {
                format!("\u{1b}[{}~", number)
            }
        };
        let plain_or_csi_u = |plain: &str, code: u32| {
            if mods > 1 {
                csi_u(code, mods)
            } else {
                plain.to_owned()
            }
        };
        let encoded = match self.bare_key {
            BareKey::Char(c) if !(alt || ctrl || sup) => {
                if shift {
                    c.to_uppercase().collect()
                } else {
                    c.to_string()
                }
            },
            BareKey::Char(c) => {
                let mut lowercase = c.to_lowercase();
                match (lowercase.next(), lowercase.next()) {
                    (Some(lower), None) if lower != c => csi_u(lower as u32, modifier_value(true)),
                    _ => csi_u(c as u32, mods),
                }
            },
            BareKey::Enter => plain_or_csi_u("\r", 13),
            BareKey::Tab => plain_or_csi_u("\t", 9),
            BareKey::Backspace => plain_or_csi_u("\u{7f}", 127),
            BareKey::Esc => csi_u(27, mods),
            BareKey::Up => csi_letter('A'),
            BareKey::Down => csi_letter('B'),
            BareKey::Right => csi_letter('C'),
            BareKey::Left => csi_letter('D'),
            BareKey::Home => csi_letter('H'),
            BareKey::End => csi_letter('F'),
            BareKey::F(1) => ss3_or_csi_letter('P'),
            BareKey::F(2) => ss3_or_csi_letter('Q'),
            BareKey::F(3) => csi_tilde(13),
            BareKey::F(4) => ss3_or_csi_letter('S'),
            BareKey::F(5) => csi_tilde(15),
            BareKey::F(6) => csi_tilde(17),
            BareKey::F(7) => csi_tilde(18),
            BareKey::F(8) => csi_tilde(19),
            BareKey::F(9) => csi_tilde(20),
            BareKey::F(10) => csi_tilde(21),
            BareKey::F(11) => csi_tilde(23),
            BareKey::F(12) => csi_tilde(24),
            BareKey::F(n @ 13..=35) => csi_u(57376 + (n as u32 - 13), mods),
            BareKey::F(_) => return None,
            BareKey::Insert => csi_tilde(2),
            BareKey::Delete => csi_tilde(3),
            BareKey::PageUp => csi_tilde(5),
            BareKey::PageDown => csi_tilde(6),
            BareKey::PrintScreen => csi_u(57361, mods),
            BareKey::Pause => csi_u(57362, mods),
            BareKey::Menu => csi_u(57363, mods),
            BareKey::CapsLock | BareKey::ScrollLock | BareKey::NumLock => return None,
        };
        Some(encoded)
    }
    pub fn has_no_modifiers(&self) -> bool {
        self.key_modifiers.is_empty()
    }
}

#[derive(Eq, Clone, Copy, Debug, PartialEq, Hash, Deserialize, Serialize, PartialOrd, Ord)]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

impl Default for Direction {
    fn default() -> Self {
        Direction::Left
    }
}

impl Direction {
    pub fn invert(&self) -> Direction {
        match *self {
            Direction::Left => Direction::Right,
            Direction::Down => Direction::Up,
            Direction::Up => Direction::Down,
            Direction::Right => Direction::Left,
        }
    }

    pub fn is_horizontal(&self) -> bool {
        matches!(self, Direction::Left | Direction::Right)
    }

    pub fn is_vertical(&self) -> bool {
        matches!(self, Direction::Down | Direction::Up)
    }
}

impl fmt::Display for Direction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Direction::Left => write!(f, "←"),
            Direction::Right => write!(f, "→"),
            Direction::Up => write!(f, "↑"),
            Direction::Down => write!(f, "↓"),
        }
    }
}

impl FromStr for Direction {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "Left" | "left" => Ok(Direction::Left),
            "Right" | "right" => Ok(Direction::Right),
            "Up" | "up" => Ok(Direction::Up),
            "Down" | "down" => Ok(Direction::Down),
            _ => Err(format!(
                "Failed to parse Direction. Unknown Direction: {}",
                s
            )),
        }
    }
}

/// Resize operation to perform.
#[derive(Debug, Clone, Copy, Eq, PartialEq, Hash, Deserialize, Serialize)]
pub enum Resize {
    Increase,
    Decrease,
}

impl Default for Resize {
    fn default() -> Self {
        Resize::Increase
    }
}

impl Resize {
    pub fn invert(&self) -> Self {
        match self {
            Resize::Increase => Resize::Decrease,
            Resize::Decrease => Resize::Increase,
        }
    }
}

impl fmt::Display for Resize {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Resize::Increase => write!(f, "+"),
            Resize::Decrease => write!(f, "-"),
        }
    }
}

impl FromStr for Resize {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "Increase" | "increase" | "+" => Ok(Resize::Increase),
            "Decrease" | "decrease" | "-" => Ok(Resize::Decrease),
            _ => Err(format!(
                "failed to parse resize type. Unknown specifier '{}'",
                s
            )),
        }
    }
}

/// Container type that fully describes resize operations.
///
/// This is best thought of as follows:
///
/// - `resize` commands how the total *area* of the pane will change as part of this resize
///   operation.
/// - `direction` has two meanings:
///     - `None` means to resize all borders equally
///     - Anything else means to move the named border to achieve the change in area
#[derive(Debug, Clone, Copy, Eq, PartialEq, Hash, Deserialize, Serialize)]
pub struct ResizeStrategy {
    /// Whether to increase or resize total area
    pub resize: Resize,
    /// With which border, if any, to change area
    pub direction: Option<Direction>,
    /// If set to true (default), increasing resizes towards a viewport border will be inverted.
    /// I.e. a scenario like this ("increase right"):
    ///
    /// ```text
    /// +---+---+
    /// |   | X |->
    /// +---+---+
    /// ```
    ///
    /// turns into this ("decrease left"):
    ///
    /// ```text
    /// +---+---+
    /// |   |-> |
    /// +---+---+
    /// ```
    pub invert_on_boundaries: bool,
}

impl From<Direction> for ResizeStrategy {
    fn from(direction: Direction) -> Self {
        ResizeStrategy::new(Resize::Increase, Some(direction))
    }
}

impl From<Resize> for ResizeStrategy {
    fn from(resize: Resize) -> Self {
        ResizeStrategy::new(resize, None)
    }
}

impl ResizeStrategy {
    pub fn new(resize: Resize, direction: Option<Direction>) -> Self {
        ResizeStrategy {
            resize,
            direction,
            invert_on_boundaries: true,
        }
    }

    pub fn invert(&self) -> ResizeStrategy {
        let resize = match self.resize {
            Resize::Increase => Resize::Decrease,
            Resize::Decrease => Resize::Increase,
        };
        let direction = match self.direction {
            Some(direction) => Some(direction.invert()),
            None => None,
        };

        ResizeStrategy::new(resize, direction)
    }

    pub fn direction(&self) -> Option<Direction> {
        self.direction
    }

    pub fn resize_increase(&self) -> bool {
        self.resize == Resize::Increase
    }

    pub fn resize_decrease(&self) -> bool {
        self.resize == Resize::Decrease
    }
}

impl fmt::Display for ResizeStrategy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let resize = match self.resize {
            Resize::Increase => "increase",
            Resize::Decrease => "decrease",
        };
        let border = match self.direction {
            Some(Direction::Left) => "left",
            Some(Direction::Down) => "bottom",
            Some(Direction::Up) => "top",
            Some(Direction::Right) => "right",
            None => "every",
        };

        write!(f, "{} size on {} border", resize, border)
    }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
// FIXME: This should be extended to handle different button clicks (not just
// left click) and the `ScrollUp` and `ScrollDown` events could probably be
// merged into a single `Scroll(isize)` event.
pub enum Mouse {
    ScrollUp(usize),   // number of lines
    ScrollDown(usize), // number of lines
    ScrollLeft(usize),
    ScrollRight(usize),
    LeftClick(isize, usize),  // line and column
    RightClick(isize, usize), // line and column
    Hold(isize, usize),       // line and column
    Release(isize, usize),    // line and column
    Hover(isize, usize),      // line and column
    DoubleClick(isize, usize),
}

impl Mouse {
    pub fn position(&self) -> Option<(usize, usize)> {
        // (line, column)
        match self {
            Mouse::LeftClick(line, column) => Some((*line as usize, *column as usize)),
            Mouse::DoubleClick(line, column) => Some((*line as usize, *column as usize)),
            Mouse::RightClick(line, column) => Some((*line as usize, *column as usize)),
            Mouse::Hold(line, column) => Some((*line as usize, *column as usize)),
            Mouse::Release(line, column) => Some((*line as usize, *column as usize)),
            Mouse::Hover(line, column) => Some((*line as usize, *column as usize)),
            _ => None,
        }
    }
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, EnumIter,
)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
    ScrollUp,
    ScrollDown,
    ScrollLeft,
    ScrollRight,
}

impl MouseButton {
    pub fn is_wheel(&self) -> bool {
        matches!(
            self,
            MouseButton::ScrollUp
                | MouseButton::ScrollDown
                | MouseButton::ScrollLeft
                | MouseButton::ScrollRight
        )
    }
    pub fn name(&self) -> &'static str {
        match self {
            MouseButton::Left => "Left",
            MouseButton::Right => "Right",
            MouseButton::Middle => "Middle",
            MouseButton::ScrollUp => "ScrollUp",
            MouseButton::ScrollDown => "ScrollDown",
            MouseButton::ScrollLeft => "ScrollLeft",
            MouseButton::ScrollRight => "ScrollRight",
        }
    }
    pub fn from_name(name: &str) -> Option<MouseButton> {
        use strum::IntoEnumIterator;
        MouseButton::iter().find(|button| button.name().eq_ignore_ascii_case(name))
    }
}

#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    PartialOrd,
    Ord,
    Default,
    Serialize,
    Deserialize,
    EnumIter,
)]
pub enum MouseTarget {
    #[default]
    Any,
    Content,
    Frame,
}

impl MouseTarget {
    pub fn name(&self) -> &'static str {
        match self {
            MouseTarget::Any => "any",
            MouseTarget::Content => "content",
            MouseTarget::Frame => "frame",
        }
    }
    pub fn from_name(name: &str) -> Option<MouseTarget> {
        use strum::IntoEnumIterator;
        MouseTarget::iter().find(|target| target.name().eq_ignore_ascii_case(name))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct MouseTrigger {
    pub button: MouseButton,
    pub modifiers: BTreeSet<KeyModifier>,
    pub click_count: u8,
    pub target: MouseTarget,
}

impl MouseTrigger {
    pub fn new(button: MouseButton) -> Self {
        MouseTrigger {
            button,
            modifiers: BTreeSet::new(),
            click_count: 1,
            target: MouseTarget::Any,
        }
    }
    pub fn parse(text: &str, target: MouseTarget) -> Result<MouseTrigger, String> {
        let mut parts: Vec<&str> = text.split_ascii_whitespace().collect();
        let button_text = parts
            .pop()
            .ok_or_else(|| "A mouse trigger needs a button".to_owned())?;
        let button = MouseButton::from_name(button_text).ok_or_else(|| {
            format!(
                "Unknown mouse button '{}'; use Left, Right, Middle, ScrollUp, ScrollDown, ScrollLeft or ScrollRight",
                button_text
            )
        })?;
        let mut modifiers = BTreeSet::new();
        let mut click_count = 1;
        for part in parts {
            match part.to_ascii_lowercase().as_str() {
                "ctrl" => {
                    modifiers.insert(KeyModifier::Ctrl);
                },
                "alt" => {
                    modifiers.insert(KeyModifier::Alt);
                },
                "shift" => {
                    modifiers.insert(KeyModifier::Shift);
                },
                "super" => {
                    return Err(
                        "Super cannot be used with the mouse, because terminals do not report it for mouse events"
                            .to_owned(),
                    )
                },
                "double" => click_count = 2,
                "triple" => click_count = 3,
                _ => {
                    return Err(format!(
                        "Unknown word '{}' in the mouse trigger '{}'",
                        part, text
                    ))
                },
            }
        }
        if click_count > 1 && button.is_wheel() {
            return Err(format!(
                "Double and Triple can only be used with Left, Right and Middle, not {}",
                button.name()
            ));
        }
        Ok(MouseTrigger {
            button,
            modifiers,
            click_count,
            target,
        })
    }
    pub fn to_kdl(&self) -> String {
        let mut parts: Vec<String> = self.modifiers.iter().map(|m| m.to_string()).collect();
        match self.click_count {
            2 => parts.push("Double".to_owned()),
            3 => parts.push("Triple".to_owned()),
            _ => {},
        }
        parts.push(self.button.name().to_owned());
        parts.join(" ")
    }
}

impl fmt::Display for MouseTrigger {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.target {
            MouseTarget::Any => write!(f, "{}", self.to_kdl()),
            target => write!(f, "{} · {}", self.to_kdl(), target.name()),
        }
    }
}

#[derive(Debug, Default, Copy, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FileMetadata {
    pub is_dir: bool,
    pub is_file: bool,
    pub is_symlink: bool,
    pub len: u64,
}

impl From<Metadata> for FileMetadata {
    fn from(metadata: Metadata) -> Self {
        FileMetadata {
            is_dir: metadata.is_dir(),
            is_file: metadata.is_file(),
            is_symlink: metadata.is_symlink(),
            len: metadata.len(),
        }
    }
}

#[derive(Default, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StyledText {
    pub text: String,
    pub indices: Vec<Vec<usize>>,
}

impl StyledText {
    pub fn plain(text: impl Into<String>) -> Self {
        StyledText {
            text: text.into(),
            indices: vec![],
        }
    }
}

impl From<&str> for StyledText {
    fn from(text: &str) -> Self {
        StyledText::plain(text)
    }
}

impl From<String> for StyledText {
    fn from(text: String) -> Self {
        StyledText::plain(text)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PreviewAnchor {
    Bottom,
    LastCommandOutput,
    NewOutputStart,
}

impl PreviewAnchor {
    pub fn as_str(&self) -> &'static str {
        match self {
            PreviewAnchor::Bottom => "bottom",
            PreviewAnchor::LastCommandOutput => "last_command_output",
            PreviewAnchor::NewOutputStart => "new_output_start",
        }
    }
    pub fn from_str(value: &str) -> Option<Self> {
        match value {
            "bottom" => Some(PreviewAnchor::Bottom),
            "last_command_output" => Some(PreviewAnchor::LastCommandOutput),
            "new_output_start" => Some(PreviewAnchor::NewOutputStart),
            _ => None,
        }
    }
}

pub const OPEN_PLUGIN_SETTINGS_MESSAGE: &str = "zellij:open_plugin_settings";

pub const OPEN_PLUGIN_SETTINGS_CLIENT_ID_ARG: &str = "client_id";

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum HostTerminalThemeMode {
    Dark,
    Light,
}

/// Describes the different input modes, which change the way that keystrokes will be interpreted.
#[derive(
    Debug,
    PartialEq,
    Eq,
    Hash,
    Copy,
    Clone,
    EnumIter,
    Serialize,
    Deserialize,
    ValueEnum,
    PartialOrd,
    Ord,
)]
pub enum InputMode {
    /// In `Normal` mode, input is always written to the terminal, except for the shortcuts leading
    /// to other modes
    #[serde(alias = "normal")]
    Normal,
    /// In `Locked` mode, input is always written to the terminal and all shortcuts are disabled
    /// except the one leading back to normal mode
    #[serde(alias = "locked")]
    Locked,
    /// `Resize` mode allows resizing the different existing panes.
    #[serde(alias = "resize")]
    Resize,
    /// `Pane` mode allows creating and closing panes, as well as moving between them.
    #[serde(alias = "pane")]
    Pane,
    /// `Tab` mode allows creating and closing tabs, as well as moving between them.
    #[serde(alias = "tab")]
    Tab,
    /// `Scroll` mode allows scrolling up and down within a pane.
    #[serde(alias = "scroll")]
    Scroll,
    /// `EnterSearch` mode allows for typing in the needle for a search in the scroll buffer of a pane.
    #[serde(alias = "entersearch")]
    EnterSearch,
    /// `Search` mode allows for searching a term in a pane (superset of `Scroll`).
    #[serde(alias = "search")]
    Search,
    /// `RenameTab` mode allows assigning a new name to a tab.
    #[serde(alias = "renametab")]
    RenameTab,
    /// `RenamePane` mode allows assigning a new name to a pane.
    #[serde(alias = "renamepane")]
    RenamePane,
    /// `Session` mode allows detaching sessions
    #[serde(alias = "session")]
    Session,
    /// `Move` mode allows moving the different existing panes within a tab
    #[serde(alias = "move")]
    Move,
    /// `Prompt` mode allows interacting with active prompts.
    #[serde(alias = "prompt")]
    Prompt,
    /// `Tmux` mode allows for basic tmux keybindings functionality
    #[serde(alias = "tmux")]
    Tmux,
    #[serde(alias = "renamesession")]
    RenameSession,
}

impl Default for InputMode {
    fn default() -> InputMode {
        InputMode::Normal
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Hash, ValueEnum)]
pub enum ThemeHue {
    #[serde(alias = "light")]
    Light,
    #[serde(alias = "dark")]
    Dark,
}
impl Default for ThemeHue {
    fn default() -> ThemeHue {
        ThemeHue::Dark
    }
}

impl FromStr for ThemeHue {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_lowercase().as_str() {
            "light" => Ok(ThemeHue::Light),
            "dark" => Ok(ThemeHue::Dark),
            e => Err(format!(
                "Unknown theme hue: '{}' (expected 'dark' or 'light')",
                e
            )),
        }
    }
}

impl fmt::Display for ThemeHue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ThemeHue::Light => write!(f, "light"),
            ThemeHue::Dark => write!(f, "dark"),
        }
    }
}

impl From<ThemeHue> for HostTerminalThemeMode {
    fn from(hue: ThemeHue) -> Self {
        match hue {
            ThemeHue::Light => HostTerminalThemeMode::Light,
            ThemeHue::Dark => HostTerminalThemeMode::Dark,
        }
    }
}

impl From<HostTerminalThemeMode> for ThemeHue {
    fn from(mode: HostTerminalThemeMode) -> Self {
        match mode {
            HostTerminalThemeMode::Light => ThemeHue::Light,
            HostTerminalThemeMode::Dark => ThemeHue::Dark,
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub enum PaletteColor {
    Rgb((u8, u8, u8)),
    EightBit(u8),
}
impl Default for PaletteColor {
    fn default() -> PaletteColor {
        PaletteColor::EightBit(0)
    }
}

/// Priority layer for plugin-supplied regex highlights.
/// Higher-priority layers take visual precedence over lower ones
/// when highlights overlap.  Built-in highlights (mouse selection,
/// search results) always take precedence over all plugin layers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum HighlightLayer {
    Hint,           // lowest: pure pattern matching (paths, URLs, IPs)
    Tool,           // middle: backed by runtime domain knowledge (git, docker, k8s)
    ActionFeedback, // highest: result of an explicit user action (search, bookmarks)
}

impl Default for HighlightLayer {
    fn default() -> Self {
        HighlightLayer::Hint
    }
}

impl PaletteColor {}

impl FromStr for InputMode {
    type Err = ConversionError;

    fn from_str(s: &str) -> Result<Self, ConversionError> {
        match s {
            "normal" | "Normal" => Ok(InputMode::Normal),
            "locked" | "Locked" => Ok(InputMode::Locked),
            "resize" | "Resize" => Ok(InputMode::Resize),
            "pane" | "Pane" => Ok(InputMode::Pane),
            "tab" | "Tab" => Ok(InputMode::Tab),
            "search" | "Search" => Ok(InputMode::Search),
            "scroll" | "Scroll" => Ok(InputMode::Scroll),
            "renametab" | "RenameTab" => Ok(InputMode::RenameTab),
            "renamepane" | "RenamePane" => Ok(InputMode::RenamePane),
            "renamesession" | "RenameSession" => Ok(InputMode::RenameSession),
            "session" | "Session" => Ok(InputMode::Session),
            "move" | "Move" => Ok(InputMode::Move),
            "prompt" | "Prompt" => Ok(InputMode::Prompt),
            "tmux" | "Tmux" => Ok(InputMode::Tmux),
            "entersearch" | "Entersearch" | "EnterSearch" => Ok(InputMode::EnterSearch),
            e => Err(ConversionError::UnknownInputMode(e.into())),
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub enum PaletteSource {
    Default,
    Xresources,
}
impl Default for PaletteSource {
    fn default() -> PaletteSource {
        PaletteSource::Default
    }
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Hash, Default)]
pub struct Palette {
    pub source: PaletteSource,
    pub theme_hue: ThemeHue,
    pub fg: PaletteColor,
    pub bg: PaletteColor,
    pub black: PaletteColor,
    pub red: PaletteColor,
    pub green: PaletteColor,
    pub yellow: PaletteColor,
    pub blue: PaletteColor,
    pub magenta: PaletteColor,
    pub cyan: PaletteColor,
    pub white: PaletteColor,
    pub orange: PaletteColor,
    pub gray: PaletteColor,
    pub purple: PaletteColor,
    pub gold: PaletteColor,
    pub silver: PaletteColor,
    pub pink: PaletteColor,
    pub brown: PaletteColor,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum LineStyle {
    #[default]
    Single,
    Double,
    Heavy,
    Dashed,
    HeavyDashed,
}

impl LineStyle {}

impl FromStr for LineStyle {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_lowercase().as_str() {
            "single" | "light" | "normal" => Ok(LineStyle::Single),
            "double" => Ok(LineStyle::Double),
            "heavy" | "bold" | "thick" => Ok(LineStyle::Heavy),
            "dashed" => Ok(LineStyle::Dashed),
            "heavy_dashed" | "heavy-dashed" | "heavydashed" => Ok(LineStyle::HeavyDashed),
            _ => Err(format!(
                "Unknown line style: '{}', expected one of: single, double, heavy, dashed, heavy_dashed",
                s
            )),
        }
    }
}

impl fmt::Display for LineStyle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            LineStyle::Single => "single",
            LineStyle::Double => "double",
            LineStyle::Heavy => "heavy",
            LineStyle::Dashed => "dashed",
            LineStyle::HeavyDashed => "heavy_dashed",
        };
        write!(f, "{}", name)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct BorderStyle {
    pub top: LineStyle,
    pub right: LineStyle,
    pub bottom: LineStyle,
    pub left: LineStyle,
    pub rounded_corners: bool,
}

impl BorderStyle {
    pub fn with_rounded_corners(rounded_corners: bool) -> Self {
        BorderStyle {
            rounded_corners,
            ..Default::default()
        }
    }
    pub fn uniform_style(&self) -> Option<LineStyle> {
        if self.top == self.right && self.right == self.bottom && self.bottom == self.left {
            Some(self.top)
        } else {
            None
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct BorderStyleOverride {
    pub all: Option<LineStyle>,
    pub top: Option<LineStyle>,
    pub right: Option<LineStyle>,
    pub bottom: Option<LineStyle>,
    pub left: Option<LineStyle>,
    pub rounded_corners: Option<bool>,
}

impl BorderStyleOverride {
    pub fn is_empty(&self) -> bool {
        self.all.is_none()
            && self.top.is_none()
            && self.right.is_none()
            && self.bottom.is_none()
            && self.left.is_none()
            && self.rounded_corners.is_none()
    }
    pub fn none_if_empty(self) -> Option<Self> {
        if self.is_empty() {
            None
        } else {
            Some(self)
        }
    }
    pub fn from_cli_string(value: &str) -> Result<Self, String> {
        let mut border_style_override = BorderStyleOverride::default();
        for token in value.split(',') {
            let token = token.trim();
            if token.is_empty() {
                continue;
            }
            let (key, value) = match token.split_once(|c| c == ':' || c == '=') {
                Some((key, value)) => (key.trim().to_lowercase(), Some(value.trim())),
                None => (token.to_lowercase(), None),
            };
            match (key.as_str(), value) {
                ("rounded" | "rounded_corners" | "rounded-corners", value) => {
                    let rounded = match value {
                        None => true,
                        Some(value) => value.parse::<bool>().map_err(|_| {
                            format!("Expected true or false for rounded corners, got '{}'", value)
                        })?,
                    };
                    border_style_override.rounded_corners = Some(rounded);
                },
                ("all", Some(value)) => border_style_override.all = Some(LineStyle::from_str(value)?),
                ("top", Some(value)) => border_style_override.top = Some(LineStyle::from_str(value)?),
                ("right", Some(value)) => {
                    border_style_override.right = Some(LineStyle::from_str(value)?)
                },
                ("bottom", Some(value)) => {
                    border_style_override.bottom = Some(LineStyle::from_str(value)?)
                },
                ("left", Some(value)) => {
                    border_style_override.left = Some(LineStyle::from_str(value)?)
                },
                (_, Some(_)) => {
                    return Err(format!(
                        "Unknown border side: '{}', expected one of: all, top, right, bottom, left, rounded",
                        key
                    ))
                },
                (line_style, None) => border_style_override.all = Some(LineStyle::from_str(line_style)?),
            }
        }
        Ok(border_style_override)
    }
    pub fn from_optional_cli_string(value: Option<&str>) -> Result<Option<Self>, String> {
        match value {
            Some(value) => Self::from_cli_string(value).map(|b| b.none_if_empty()),
            None => Ok(None),
        }
    }
    pub fn apply_to(&self, base: BorderStyle) -> BorderStyle {
        let all = self.all;
        BorderStyle {
            top: self.top.or(all).unwrap_or(base.top),
            right: self.right.or(all).unwrap_or(base.right),
            bottom: self.bottom.or(all).unwrap_or(base.bottom),
            left: self.left.or(all).unwrap_or(base.left),
            rounded_corners: self.rounded_corners.unwrap_or(base.rounded_corners),
        }
    }
    pub fn merge(&self, other: &BorderStyleOverride) -> BorderStyleOverride {
        BorderStyleOverride {
            all: other.all.or(self.all),
            top: other.top.or(self.top),
            right: other.right.or(self.right),
            bottom: other.bottom.or(self.bottom),
            left: other.left.or(self.left),
            rounded_corners: other.rounded_corners.or(self.rounded_corners),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct Style {
    pub colors: Styling,
    pub rounded_corners: bool,
    pub hide_session_name: bool,
    pub border_style: BorderStyle,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, Deserialize, Serialize)]
pub struct Styling {
    pub text_unselected: StyleDeclaration,
    pub text_selected: StyleDeclaration,
    pub ribbon_unselected: StyleDeclaration,
    pub ribbon_selected: StyleDeclaration,
    #[serde(default)]
    pub ribbon_hover: Option<StyleDeclaration>,
    pub table_title: StyleDeclaration,
    pub table_cell_unselected: StyleDeclaration,
    pub table_cell_selected: StyleDeclaration,
    pub list_unselected: StyleDeclaration,
    pub list_selected: StyleDeclaration,
    pub frame_unselected: Option<StyleDeclaration>,
    pub frame_selected: StyleDeclaration,
    pub frame_highlight: StyleDeclaration,
    pub exit_code_success: StyleDeclaration,
    pub exit_code_error: StyleDeclaration,
    pub multiplayer_user_colors: MultiplayerColors,
}

#[derive(Debug, Copy, Default, Clone, PartialEq, Eq, Hash, Deserialize, Serialize)]
pub struct StyleDeclaration {
    pub base: PaletteColor,
    pub background: PaletteColor,
    pub emphasis_0: PaletteColor,
    pub emphasis_1: PaletteColor,
    pub emphasis_2: PaletteColor,
    pub emphasis_3: PaletteColor,
}

#[derive(Debug, Copy, Default, Clone, PartialEq, Eq, Hash, Deserialize, Serialize)]
pub struct MultiplayerColors {
    pub player_1: PaletteColor,
    pub player_2: PaletteColor,
    pub player_3: PaletteColor,
    pub player_4: PaletteColor,
    pub player_5: PaletteColor,
    pub player_6: PaletteColor,
    pub player_7: PaletteColor,
    pub player_8: PaletteColor,
    pub player_9: PaletteColor,
    pub player_10: PaletteColor,
}

pub const DEFAULT_STYLES: Styling = Styling {
    text_unselected: StyleDeclaration {
        base: PaletteColor::Rgb(default_colors::FOREGROUND),
        background: PaletteColor::Rgb(default_colors::BACKGROUND),
        emphasis_0: PaletteColor::Rgb(default_colors::ORANGE),
        emphasis_1: PaletteColor::Rgb(default_colors::BLUE),
        emphasis_2: PaletteColor::Rgb(default_colors::GREEN),
        emphasis_3: PaletteColor::Rgb(default_colors::VIOLET),
    },
    text_selected: StyleDeclaration {
        base: PaletteColor::Rgb(default_colors::FOREGROUND),
        background: PaletteColor::Rgb(default_colors::SURFACE),
        emphasis_0: PaletteColor::Rgb(default_colors::ORANGE),
        emphasis_1: PaletteColor::Rgb(default_colors::BLUE),
        emphasis_2: PaletteColor::Rgb(default_colors::GREEN),
        emphasis_3: PaletteColor::Rgb(default_colors::VIOLET),
    },
    ribbon_unselected: StyleDeclaration {
        base: PaletteColor::Rgb(default_colors::BACKGROUND),
        background: PaletteColor::Rgb(default_colors::RIBBON),
        emphasis_0: PaletteColor::Rgb(default_colors::WINE),
        emphasis_1: PaletteColor::Rgb(default_colors::PLUM),
        emphasis_2: PaletteColor::Rgb(default_colors::NAVY),
        emphasis_3: PaletteColor::Rgb(default_colors::BELL),
    },
    ribbon_selected: StyleDeclaration {
        base: PaletteColor::Rgb(default_colors::BACKGROUND),
        background: PaletteColor::Rgb(default_colors::GREEN),
        emphasis_0: PaletteColor::Rgb(default_colors::WINE),
        emphasis_1: PaletteColor::Rgb(default_colors::WINE),
        emphasis_2: PaletteColor::Rgb(default_colors::BACKGROUND),
        emphasis_3: PaletteColor::Rgb(default_colors::BELL),
    },
    ribbon_hover: Some(StyleDeclaration {
        base: PaletteColor::Rgb(default_colors::BACKGROUND),
        background: PaletteColor::Rgb(default_colors::RIBBON_HOVER),
        emphasis_0: PaletteColor::Rgb(default_colors::WINE),
        emphasis_1: PaletteColor::Rgb(default_colors::PLUM),
        emphasis_2: PaletteColor::Rgb(default_colors::NAVY),
        emphasis_3: PaletteColor::Rgb(default_colors::BELL),
    }),
    exit_code_success: StyleDeclaration {
        base: PaletteColor::Rgb(default_colors::GREEN),
        background: PaletteColor::Rgb(default_colors::BACKGROUND),
        emphasis_0: PaletteColor::Rgb(default_colors::TEAL),
        emphasis_1: PaletteColor::Rgb(default_colors::BACKGROUND),
        emphasis_2: PaletteColor::Rgb(default_colors::PINK),
        emphasis_3: PaletteColor::Rgb(default_colors::BLUE),
    },
    exit_code_error: StyleDeclaration {
        base: PaletteColor::Rgb(default_colors::ROSE),
        background: PaletteColor::Rgb(default_colors::BACKGROUND),
        emphasis_0: PaletteColor::Rgb(default_colors::GOLD),
        emphasis_1: PaletteColor::Rgb(default_colors::ORANGE),
        emphasis_2: PaletteColor::Rgb(default_colors::MUTED),
        emphasis_3: PaletteColor::Rgb(default_colors::PURPLE),
    },
    frame_unselected: Some(StyleDeclaration {
        base: PaletteColor::Rgb(default_colors::DIM),
        background: PaletteColor::Rgb(default_colors::BACKGROUND),
        emphasis_0: PaletteColor::Rgb(default_colors::GOLD),
        emphasis_1: PaletteColor::Rgb(default_colors::BLUE),
        emphasis_2: PaletteColor::Rgb(default_colors::PURPLE),
        emphasis_3: PaletteColor::Rgb(default_colors::VIOLET),
    }),
    frame_selected: StyleDeclaration {
        base: PaletteColor::Rgb(default_colors::GREEN),
        background: PaletteColor::Rgb(default_colors::BACKGROUND),
        emphasis_0: PaletteColor::Rgb(default_colors::GOLD),
        emphasis_1: PaletteColor::Rgb(default_colors::BLUE),
        emphasis_2: PaletteColor::Rgb(default_colors::PINK),
        emphasis_3: PaletteColor::Rgb(default_colors::ORANGE),
    },
    frame_highlight: StyleDeclaration {
        base: PaletteColor::Rgb(default_colors::GOLD),
        background: PaletteColor::Rgb(default_colors::BACKGROUND),
        emphasis_0: PaletteColor::Rgb(default_colors::TEAL),
        emphasis_1: PaletteColor::Rgb(default_colors::PURPLE),
        emphasis_2: PaletteColor::Rgb(default_colors::GOLD),
        emphasis_3: PaletteColor::Rgb(default_colors::GOLD),
    },
    table_title: StyleDeclaration {
        base: PaletteColor::Rgb(default_colors::GREEN),
        background: PaletteColor::Rgb(default_colors::BACKGROUND),
        emphasis_0: PaletteColor::Rgb(default_colors::ORANGE),
        emphasis_1: PaletteColor::Rgb(default_colors::BLUE),
        emphasis_2: PaletteColor::Rgb(default_colors::GREEN),
        emphasis_3: PaletteColor::Rgb(default_colors::VIOLET),
    },
    table_cell_unselected: StyleDeclaration {
        base: PaletteColor::Rgb(default_colors::FOREGROUND),
        background: PaletteColor::Rgb(default_colors::BACKGROUND),
        emphasis_0: PaletteColor::Rgb(default_colors::ORANGE),
        emphasis_1: PaletteColor::Rgb(default_colors::BLUE),
        emphasis_2: PaletteColor::Rgb(default_colors::GREEN),
        emphasis_3: PaletteColor::Rgb(default_colors::VIOLET),
    },
    table_cell_selected: StyleDeclaration {
        base: PaletteColor::Rgb(default_colors::FOREGROUND),
        background: PaletteColor::Rgb(default_colors::SURFACE),
        emphasis_0: PaletteColor::Rgb(default_colors::ORANGE),
        emphasis_1: PaletteColor::Rgb(default_colors::BLUE),
        emphasis_2: PaletteColor::Rgb(default_colors::GREEN),
        emphasis_3: PaletteColor::Rgb(default_colors::VIOLET),
    },
    list_unselected: StyleDeclaration {
        base: PaletteColor::Rgb(default_colors::FOREGROUND),
        background: PaletteColor::Rgb(default_colors::BACKGROUND),
        emphasis_0: PaletteColor::Rgb(default_colors::ORANGE),
        emphasis_1: PaletteColor::Rgb(default_colors::BLUE),
        emphasis_2: PaletteColor::Rgb(default_colors::GREEN),
        emphasis_3: PaletteColor::Rgb(default_colors::VIOLET),
    },
    list_selected: StyleDeclaration {
        base: PaletteColor::Rgb(default_colors::FOREGROUND),
        background: PaletteColor::Rgb(default_colors::SURFACE),
        emphasis_0: PaletteColor::Rgb(default_colors::ORANGE),
        emphasis_1: PaletteColor::Rgb(default_colors::BLUE),
        emphasis_2: PaletteColor::Rgb(default_colors::GREEN),
        emphasis_3: PaletteColor::Rgb(default_colors::VIOLET),
    },
    multiplayer_user_colors: MultiplayerColors {
        player_1: PaletteColor::Rgb(default_colors::PINK),
        player_2: PaletteColor::Rgb(default_colors::BLUE),
        player_3: PaletteColor::Rgb(default_colors::PURPLE),
        player_4: PaletteColor::Rgb(default_colors::GOLD),
        player_5: PaletteColor::Rgb(default_colors::TEAL),
        player_6: PaletteColor::Rgb(default_colors::ORANGE),
        player_7: PaletteColor::Rgb(default_colors::ROSE),
        player_8: PaletteColor::Rgb(default_colors::MUTED),
        player_9: PaletteColor::Rgb(default_colors::GREEN),
        player_10: PaletteColor::Rgb(default_colors::SAND),
    },
};

impl Default for Styling {
    fn default() -> Self {
        DEFAULT_STYLES
    }
}

impl Styling {}

impl From<Styling> for Palette {
    fn from(styling: Styling) -> Self {
        Palette {
            theme_hue: ThemeHue::Dark,
            source: PaletteSource::Default,
            fg: styling.ribbon_unselected.background,
            bg: styling.text_unselected.background,
            red: styling.exit_code_error.base,
            green: styling.text_unselected.emphasis_2,
            yellow: styling.exit_code_error.emphasis_0,
            blue: styling.ribbon_unselected.emphasis_2,
            magenta: styling.text_unselected.emphasis_3,
            orange: styling.text_unselected.emphasis_0,
            cyan: styling.text_unselected.emphasis_1,
            black: styling.ribbon_unselected.base,
            white: styling.ribbon_unselected.emphasis_1,
            gray: styling.list_unselected.background,
            purple: styling.multiplayer_user_colors.player_3,
            gold: styling.multiplayer_user_colors.player_6,
            silver: styling.multiplayer_user_colors.player_8,
            pink: styling.multiplayer_user_colors.player_9,
            brown: styling.multiplayer_user_colors.player_10,
        }
    }
}

impl From<Palette> for Styling {
    fn from(palette: Palette) -> Self {
        let (fg, bg) = match palette.theme_hue {
            ThemeHue::Light => (palette.black, palette.white),
            ThemeHue::Dark => (palette.white, palette.black),
        };
        Styling {
            text_unselected: StyleDeclaration {
                base: fg,
                emphasis_0: palette.orange,
                emphasis_1: palette.cyan,
                emphasis_2: palette.green,
                emphasis_3: palette.magenta,
                background: bg,
            },
            text_selected: StyleDeclaration {
                base: fg,
                emphasis_0: palette.orange,
                emphasis_1: palette.cyan,
                emphasis_2: palette.green,
                emphasis_3: palette.magenta,
                background: palette.bg,
            },
            ribbon_unselected: StyleDeclaration {
                base: palette.black,
                emphasis_0: palette.red,
                emphasis_1: palette.white,
                emphasis_2: palette.blue,
                emphasis_3: palette.magenta,
                background: palette.fg,
            },
            ribbon_selected: StyleDeclaration {
                base: palette.black,
                emphasis_0: palette.red,
                emphasis_1: palette.orange,
                emphasis_2: palette.magenta,
                emphasis_3: palette.blue,
                background: palette.green,
            },
            ribbon_hover: None,
            exit_code_success: StyleDeclaration {
                base: palette.green,
                emphasis_0: palette.cyan,
                emphasis_1: palette.black,
                emphasis_2: palette.magenta,
                emphasis_3: palette.blue,
                background: Default::default(),
            },
            exit_code_error: StyleDeclaration {
                base: palette.red,
                emphasis_0: palette.yellow,
                emphasis_1: palette.gold,
                emphasis_2: palette.silver,
                emphasis_3: palette.purple,
                background: Default::default(),
            },
            frame_unselected: None,
            frame_selected: StyleDeclaration {
                base: palette.green,
                emphasis_0: palette.orange,
                emphasis_1: palette.cyan,
                emphasis_2: palette.magenta,
                emphasis_3: palette.brown,
                background: Default::default(),
            },
            frame_highlight: StyleDeclaration {
                base: palette.orange,
                emphasis_0: palette.magenta,
                emphasis_1: palette.purple,
                emphasis_2: palette.orange,
                emphasis_3: palette.orange,
                background: Default::default(),
            },
            table_title: StyleDeclaration {
                base: palette.green,
                emphasis_0: palette.orange,
                emphasis_1: palette.cyan,
                emphasis_2: palette.green,
                emphasis_3: palette.magenta,
                background: palette.gray,
            },
            table_cell_unselected: StyleDeclaration {
                base: fg,
                emphasis_0: palette.orange,
                emphasis_1: palette.cyan,
                emphasis_2: palette.green,
                emphasis_3: palette.magenta,
                background: palette.black,
            },
            table_cell_selected: StyleDeclaration {
                base: fg,
                emphasis_0: palette.orange,
                emphasis_1: palette.cyan,
                emphasis_2: palette.green,
                emphasis_3: palette.magenta,
                background: palette.bg,
            },
            list_unselected: StyleDeclaration {
                base: palette.white,
                emphasis_0: palette.orange,
                emphasis_1: palette.cyan,
                emphasis_2: palette.green,
                emphasis_3: palette.magenta,
                background: palette.black,
            },
            list_selected: StyleDeclaration {
                base: palette.white,
                emphasis_0: palette.orange,
                emphasis_1: palette.cyan,
                emphasis_2: palette.green,
                emphasis_3: palette.magenta,
                background: palette.bg,
            },
            multiplayer_user_colors: MultiplayerColors {
                player_1: palette.magenta,
                player_2: palette.blue,
                player_3: palette.purple,
                player_4: palette.yellow,
                player_5: palette.cyan,
                player_6: palette.gold,
                player_7: palette.red,
                player_8: palette.silver,
                player_9: palette.pink,
                player_10: palette.brown,
            },
        }
    }
}

// FIXME: Poor devs hashtable since HashTable can't derive `Default`...
pub type KeybindsVec = Vec<(InputMode, Vec<(KeyWithModifier, Vec<Action>)>)>;

/// Provides information helpful in rendering the Zellij controls for UI bars
#[derive(Default, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModeInfo {
    pub mode: InputMode,
    pub base_mode: Option<InputMode>,
    pub keybinds: KeybindsVec,
    pub style: Style,
    pub session_name: Option<String>,
    pub editor: Option<PathBuf>,
    pub shell: Option<PathBuf>,
    pub pane_frame_style: Option<PaneFrameStyle>,
    pub session_dimmed: Option<bool>,
    pub session_ancestry: Vec<String>,
    pub host_fullscreen: Option<bool>,
    pub nested_ascend_keys: Vec<KeyWithModifier>,
    pub session_ascended: Option<bool>,
    pub nested_descend_keys: Vec<KeyWithModifier>,
    #[serde(default)]
    pub remote_client: Option<String>,
    #[serde(default)]
    pub hidden_bars: HiddenBars,
}

pub const ALL_BARS: &str = "all";
pub const TAB_BAR: &str = "tab-bar";
pub const STATUS_BAR: &str = "status-bar";
pub const COMPACT_BAR: &str = "compact-bar";

#[derive(Default, Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum HiddenBars {
    #[default]
    None,
    All,
    Named(BTreeSet<String>),
}

impl HiddenBars {
    pub fn from_names<S: AsRef<str>>(names: &[S]) -> Self {
        if names.iter().any(|name| name.as_ref() == ALL_BARS) {
            return HiddenBars::All;
        }
        let names: BTreeSet<String> = names
            .iter()
            .map(|name| name.as_ref().trim().to_owned())
            .filter(|name| !name.is_empty())
            .collect();
        if names.is_empty() {
            HiddenBars::None
        } else {
            HiddenBars::Named(names)
        }
    }
    pub fn names(&self) -> Vec<String> {
        match self {
            HiddenBars::None => vec![],
            HiddenBars::All => vec![ALL_BARS.to_owned()],
            HiddenBars::Named(names) => names.iter().cloned().collect(),
        }
    }
    pub fn is_empty(&self) -> bool {
        matches!(self, HiddenBars::None)
    }
    pub fn union(&self, other: &HiddenBars) -> HiddenBars {
        match (self, other) {
            (HiddenBars::All, _) | (_, HiddenBars::All) => HiddenBars::All,
            (HiddenBars::None, other) | (other, HiddenBars::None) => other.clone(),
            (HiddenBars::Named(a), HiddenBars::Named(b)) => {
                HiddenBars::Named(a.union(b).cloned().collect())
            },
        }
    }
}

impl FromStr for HiddenBars {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let names: Vec<&str> = s
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter(|name| !name.is_empty())
            .collect();
        if names.len() == 1 && names[0] == "none" {
            return Ok(HiddenBars::None);
        }
        Ok(HiddenBars::from_names(&names))
    }
}

impl ModeInfo {
    pub fn update_keybinds(&mut self, keybinds: Keybinds) {
        self.keybinds = keybinds.to_keybinds_vec();
    }
    pub fn update_default_mode(&mut self, new_default_mode: InputMode) {
        self.base_mode = Some(new_default_mode);
    }
    pub fn update_theme(&mut self, theme: Styling) {
        self.style.colors = theme.into();
    }
    pub fn update_rounded_corners(&mut self, rounded_corners: bool) {
        self.style.rounded_corners = rounded_corners;
    }
    pub fn update_border_styles(&mut self, border_style: BorderStyle) {
        self.style.border_style = border_style;
    }
    pub fn update_hide_session_name(&mut self, hide_session_name: bool) {
        self.style.hide_session_name = hide_session_name;
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct SessionInfo {
    pub name: String,
    pub tabs: Vec<TabInfo>,
    pub panes: PaneManifest,
    pub connected_clients: usize,
    pub is_current_session: bool,
    pub available_layouts: Vec<LayoutInfo>,
    pub tab_history: BTreeMap<ClientId, Vec<usize>>,
    pub pane_history: BTreeMap<ClientId, Vec<PaneId>>,
    pub creation_time: Duration,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub enum LayoutInfo {
    BuiltIn(String),
    File(String, LayoutMetadata),
    Stringified(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Deserialize, Serialize)]
pub enum KeybindPresetSource {
    #[default]
    BuiltIn,
    Folder,
    File,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct KeybindPresetInfo {
    pub name: String,
    pub display_name: String,
    pub description: Option<String>,
    pub source: KeybindPresetSource,
    pub placeholders: Vec<String>,
    pub path: Option<String>,
    pub examples: Vec<(String, String)>,
}

impl KeybindPresetInfo {}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct KeybindPresetWithError {
    pub name: String,
    pub path: String,
    pub error: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct LayoutWithError {
    pub layout_name: String,
    pub error: LayoutParsingError,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub enum LayoutParsingError {
    KdlError {
        kdl_error: KdlError,
        file_name: String,
        source_code: String,
    },
    SyntaxError,
}

impl AsRef<LayoutInfo> for LayoutInfo {
    fn as_ref(&self) -> &LayoutInfo {
        self
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct LayoutMetadata {
    pub tabs: Vec<TabMetadata>,
    pub creation_time: String,
    pub update_time: String,
}

impl From<&PathBuf> for LayoutMetadata {
    fn from(path: &PathBuf) -> LayoutMetadata {
        match Layout::stringified_from_path(path) {
            Ok((path_str, stringified_layout)) => {
                match Layout::from_kdl(&stringified_layout, Some(path_str), None) {
                    Ok(layout) => {
                        let layout_tabs = layout.tabs();
                        let tabs = if layout_tabs.is_empty() {
                            let tiled_pane_layout = layout.new_tab();
                            vec![TabMetadata::from(&(None, tiled_pane_layout))]
                        } else {
                            layout
                                .tabs()
                                .into_iter()
                                .map(|tab| TabMetadata::from(&tab))
                                .collect()
                        };

                        // Get file metadata for creation and modification times as Unix epochs
                        let (creation_time, update_time) =
                            LayoutMetadata::creation_and_update_times(&path);

                        LayoutMetadata {
                            tabs,
                            creation_time,
                            update_time,
                        }
                    },
                    Err(e) => {
                        log::error!("Failed to parse layout: {}", e);
                        LayoutMetadata::default()
                    },
                }
            },
            Err(e) => {
                log::error!("Failed to read layout file: {}", e);
                LayoutMetadata::default()
            },
        }
    }
}

impl LayoutMetadata {
    fn creation_and_update_times(path: &PathBuf) -> (String, String) {
        // (creation_time, update_time) returns stringified unix epoch
        match std::fs::metadata(path) {
            Ok(metadata) => {
                let creation_time = metadata
                    .created()
                    .ok()
                    .and_then(|t| {
                        t.duration_since(std::time::UNIX_EPOCH)
                            .ok()
                            .map(|d| d.as_secs().to_string())
                    })
                    .unwrap_or_default();

                let update_time = metadata
                    .modified()
                    .ok()
                    .and_then(|t| {
                        t.duration_since(std::time::UNIX_EPOCH)
                            .ok()
                            .map(|d| d.as_secs().to_string())
                    })
                    .unwrap_or_default();

                (creation_time, update_time)
            },
            Err(_) => (String::new(), String::new()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct TabMetadata {
    pub panes: Vec<PaneMetadata>,
    pub name: Option<String>,
}

impl From<&(Option<String>, crate::input::layout::TiledPaneLayout)> for TabMetadata {
    fn from(tab: &(Option<String>, crate::input::layout::TiledPaneLayout)) -> Self {
        let (tab_name, tiled_pane_layout) = tab;

        // Collect panes from tiled layout (only leaf nodes are real panes)
        let mut panes = Vec::new();
        collect_leaf_panes(&tiled_pane_layout, &mut panes);

        TabMetadata {
            panes,
            name: tab_name.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct PaneMetadata {
    pub name: Option<String>,
}

impl From<&crate::input::layout::TiledPaneLayout> for PaneMetadata {
    fn from(pane: &crate::input::layout::TiledPaneLayout) -> Self {
        // Try to get the name from the pane's name field first
        let name = if let Some(ref name) = pane.name {
            Some(name.clone())
        } else if let Some(ref run) = pane.run {
            // If no explicit name, glean it from the run configuration
            match run {
                Run::Command(cmd) => {
                    // Use the command name
                    Some(cmd.command.to_string_lossy().to_string())
                },
                Run::EditFile(path, _line, _cwd) => {
                    // Use the file name
                    path.file_name().map(|n| n.to_string_lossy().to_string())
                },
                Run::Cwd(_) => None,
            }
        } else {
            None
        };

        PaneMetadata { name }
    }
}

// Helper function to recursively collect leaf panes from TiledPaneLayout
fn collect_leaf_panes(
    pane: &crate::input::layout::TiledPaneLayout,
    result: &mut Vec<PaneMetadata>,
) {
    if pane.children.is_empty() {
        // This is a leaf node (actual pane)
        result.push(PaneMetadata::from(pane));
    } else {
        // This is a container, recurse into children
        for child in &pane.children {
            collect_leaf_panes(child, result);
        }
    }
}

impl LayoutInfo {
    pub fn name(&self) -> &str {
        match self {
            LayoutInfo::BuiltIn(name) => &name,
            LayoutInfo::File(name, _) => &name,
            LayoutInfo::Stringified(layout) => &layout,
        }
    }
    pub fn from_cli(
        layout_dir: &Option<PathBuf>,
        maybe_layout_path: &Option<PathBuf>,
        cwd: PathBuf,
    ) -> Option<Self> {
        // If we're not given a layout path, fall back to "default". Since we cannot tell ahead of
        // time whether the user has a layout named "default.kdl" in their layout directory, we
        // cannot blindly assume that this is indeed the builtin default layout. The layout
        // resolution below will correctly handle this.
        // The docs promise this behavior, so we have to abide:
        // <https://zellij.dev/documentation/layouts.html#layout-default-directory>
        let layout_path = maybe_layout_path
            .clone()
            .unwrap_or(PathBuf::from("default"));

        if layout_path.extension().is_some() || layout_path.components().count() > 1 {
            let layout_dir = cwd;
            let file_path = layout_dir.join(layout_path);
            Some(LayoutInfo::File(
                // layout_dir.join(layout_path).display().to_string(),
                file_path.display().to_string(),
                LayoutMetadata::from(&file_path),
            ))
        } else {
            // Attempt to interpret the layout as bare layout name from the layout application
            // directory. This is described in the docs:
            // <https://zellij.dev/documentation/layouts.html#layout-default-directory>
            if let Some(layout_dir) = layout_dir
                .as_ref()
                .map(|l| l.clone())
                .or_else(default_layout_dir)
            {
                let file_path = layout_dir.join(&layout_path);
                if file_path.exists() {
                    return Some(LayoutInfo::File(
                        file_path.display().to_string(),
                        LayoutMetadata::from(&file_path),
                    ));
                }
                let file_path_with_ext = file_path.with_extension("kdl");
                if file_path_with_ext.exists() {
                    return Some(LayoutInfo::File(
                        file_path_with_ext.display().to_string(),
                        LayoutMetadata::from(&file_path_with_ext),
                    ));
                }
            }
            // Assume a builtin layout by default
            Some(LayoutInfo::BuiltIn(layout_path.display().to_string()))
        }
    }
    pub fn from_config(
        layout_dir: &Option<PathBuf>,
        maybe_layout_path: &Option<PathBuf>,
    ) -> Option<Self> {
        // If we're not given a layout path, fall back to "default". Since we cannot tell ahead of
        // time whether the user has a layout named "default.kdl" in their layout directory, we
        // cannot blindly assume that this is indeed the builtin default layout. The layout
        // resolution below will correctly handle this.
        // The docs promise this behavior, so we have to abide:
        // <https://zellij.dev/documentation/layouts.html#layout-default-directory>
        let layout_path = maybe_layout_path
            .clone()
            .unwrap_or(PathBuf::from("default"));

        if layout_path.extension().is_some() || layout_path.components().count() > 1 {
            let Some(layout_dir) = layout_dir
                .as_ref()
                .map(|l| l.clone())
                .or_else(default_layout_dir)
            else {
                return None;
            };
            let file_path = layout_dir.join(layout_path);
            Some(LayoutInfo::File(
                // layout_dir.join(layout_path).display().to_string(),
                file_path.display().to_string(),
                LayoutMetadata::from(&file_path),
            ))
        } else {
            // Attempt to interpret the layout as bare layout name from the layout application
            // directory. This is described in the docs:
            // <https://zellij.dev/documentation/layouts.html#layout-default-directory>
            if let Some(layout_dir) = layout_dir
                .as_ref()
                .map(|l| l.clone())
                .or_else(default_layout_dir)
            {
                let file_path = layout_dir.join(&layout_path);
                if file_path.exists() {
                    return Some(LayoutInfo::File(
                        file_path.display().to_string(),
                        LayoutMetadata::from(&file_path),
                    ));
                }
                let file_path_with_ext = file_path.with_extension("kdl");
                if file_path_with_ext.exists() {
                    return Some(LayoutInfo::File(
                        file_path_with_ext.display().to_string(),
                        LayoutMetadata::from(&file_path_with_ext),
                    ));
                }
            }
            // Assume a builtin layout by default
            Some(LayoutInfo::BuiltIn(layout_path.display().to_string()))
        }
    }
}

#[allow(clippy::derive_hash_xor_eq)]
impl Hash for SessionInfo {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.name.hash(state);
    }
}

impl SessionInfo {
    pub fn new(name: String) -> Self {
        SessionInfo {
            name,
            ..Default::default()
        }
    }
}

/// Contains all the information for a currently opened tab.
#[derive(Debug, Default, Clone, PartialEq, Eq, Hash, Deserialize, Serialize)]
pub struct TabInfo {
    /// The Tab's 0 indexed position
    pub position: usize,
    /// The name of the tab as it appears in the UI (if there's enough room for it)
    pub name: String,
    /// Whether this tab is focused
    pub active: bool,
    /// The number of suppressed panes this tab has
    pub panes_to_hide: usize,
    /// Whether there's one pane taking up the whole display area on this tab
    pub is_fullscreen_active: bool,
    /// Whether input sent to this tab will be synced to all panes in it
    pub is_sync_panes_active: bool,
    pub other_focused_clients: Vec<ClientId>,
    pub other_focused_client_slots: Vec<usize>,
    /// Row count in the viewport (including all non-ui panes, eg. will exclude the status bar)
    pub viewport_rows: usize,
    /// Column count in the viewport (including all non-ui panes, eg. will exclude the status bar)
    pub viewport_columns: usize,
    /// Row count in the display area (including all panes, will typically be larger than the
    /// viewport)
    pub display_area_rows: usize,
    /// Column count in the display area (including all panes, will typically be larger than the
    /// viewport)
    pub display_area_columns: usize,
    /// The number of selectable (eg. not the UI bars) tiled panes currently in this tab
    pub selectable_tiled_panes_count: usize,
    /// The stable identifier for this tab
    pub tab_id: usize,
    /// Whether this tab has an active (persistent) bell notification
    pub has_bell_notification: bool,
    /// Whether this tab is currently flashing its bell (transient 400ms state)
    pub is_flashing_bell: bool,
}

/// The `PaneManifest` contains a dictionary of panes, indexed by the tab position (0 indexed).
/// Panes include all panes in the relevant tab, including `tiled` panes, `floating` panes and
/// `suppressed` panes.
#[derive(Debug, Default, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct PaneManifest {
    pub panes: HashMap<usize, Vec<PaneInfo>>, // usize is the tab position
}

/// Contains all the information for a currently open pane
///
/// # Difference between coordinates/size and content coordinates/size
///
/// The pane basic coordinates and size (eg. `pane_x` or `pane_columns`) are the entire space taken
/// up by this pane - including its frame and title if it has a border.
///
/// The pane content coordinates and size (eg. `pane_content_x` or `pane_content_columns`)
/// represent the area taken by the pane's content, excluding its frame and title if it has a
/// border.
#[derive(Debug, Default, Clone, PartialEq, Eq, Hash, Deserialize, Serialize)]
pub struct PaneInfo {
    /// The id of the pane, unique to all panes of this kind (eg. id in terminals or id in panes)
    pub id: u32,
    /// Whether the pane is focused in its layer (tiled or floating)
    pub is_focused: bool,
    pub is_fullscreen: bool,
    /// Whether a pane is suppressed - suppressed panes are not visible to the user, but still run
    /// in the background
    pub is_suppressed: bool,
    pub is_collapsed: bool,
    /// The full title of the pane as it appears in the UI (if there is room for it)
    pub title: String,
    /// Whether a pane exited or not, note that most panes close themselves before setting this
    /// flag, so this is only relevant to command panes
    pub exited: bool,
    /// The exit status of a pane if it did exit and is still in the UI
    pub exit_status: Option<i32>,
    /// A "held" pane is a paused pane that is waiting for user input (eg. a command pane that
    /// exited and is waiting to be re-run or closed)
    pub is_held: bool,
    pub pane_x: usize,
    pub pane_content_x: usize,
    pub pane_y: usize,
    pub pane_content_y: usize,
    pub pane_rows: usize,
    pub pane_content_rows: usize,
    pub pane_columns: usize,
    pub pane_content_columns: usize,
    /// The coordinates of the cursor - if this pane is focused - relative to the pane's
    /// coordinates
    pub cursor_coordinates_in_pane: Option<(usize, usize)>, // x, y if cursor is visible
    /// If this is a command pane, this will show the stringified version of the command and its
    /// arguments
    pub terminal_command: Option<String>,
    /// Unselectable panes are often used for UI elements that do not have direct user interaction
    /// (eg. the default `status-bar` or `tab-bar`).
    pub is_selectable: bool,
    /// Grouped panes (usually through an explicit user action) that are staged for a bulk action
    /// the index is kept track of in order to preserve the pane group order
    /// The default foreground color of this pane, if set (e.g. "#00e000")
    pub default_fg: Option<String>,
    /// The default background color of this pane, if set (e.g. "#001a3a")
    pub default_bg: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct PaneListEntry {
    #[serde(flatten)]
    pub pane_info: PaneInfo,
    pub tab_id: usize,
    pub tab_position: usize,
    pub tab_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pane_command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pane_cwd: Option<String>,
}

pub type ListPanesResponse = Vec<PaneListEntry>;
pub type ListTabsResponse = Vec<TabInfo>;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct ClientInfo {
    pub client_id: ClientId,
    pub pane_id: PaneId,
    pub running_command: String,
    pub is_current_client: bool,
}

impl ClientInfo {
    pub fn new(
        client_id: ClientId,
        pane_id: PaneId,
        running_command: String,
        is_current_client: bool,
    ) -> Self {
        ClientInfo {
            client_id,
            pane_id,
            running_command,
            is_current_client,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PaneRenderReport {
    pub all_pane_contents: HashMap<ClientId, HashMap<PaneId, PaneContents>>,
    pub all_pane_contents_with_ansi: HashMap<ClientId, HashMap<PaneId, PaneContents>>,
}

impl PaneRenderReport {
    pub fn add_pane_contents(
        &mut self,
        client_ids: &[ClientId],
        pane_id: PaneId,
        pane_contents: PaneContents,
    ) {
        for client_id in client_ids {
            let p = self
                .all_pane_contents
                .entry(*client_id)
                .or_insert_with(|| HashMap::new());
            p.insert(pane_id, pane_contents.clone());
        }
    }
    pub fn add_pane_contents_with_ansi(
        &mut self,
        client_ids: &[ClientId],
        pane_id: PaneId,
        pane_contents: PaneContents,
    ) {
        for client_id in client_ids {
            let p = self
                .all_pane_contents_with_ansi
                .entry(*client_id)
                .or_insert_with(|| HashMap::new());
            p.insert(pane_id, pane_contents.clone());
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PaneContents {
    // NOTE: both lines_above_viewport and lines_below_viewport are only populated if explicitly
    // requested (eg. with get_full_scrollback true in the plugin command) this is for performance
    // reasons
    pub lines_above_viewport: Vec<String>,
    pub lines_below_viewport: Vec<String>,
    pub viewport: Vec<String>,
    pub selected_text: Option<SelectedText>,
    pub cursor: Option<(usize, usize)>,
}

fn extract_text_by_columns(line: &str, start_col: usize, end_col: usize) -> String {
    let mut current_col = 0;
    let mut result = String::new();
    let mut capturing_current = false;
    for ch in line.chars() {
        let char_width = ch.width().unwrap_or(0);
        if char_width == 0 {
            if capturing_current {
                result.push(ch);
            }
            continue;
        }
        capturing_current = current_col >= start_col && current_col < end_col;
        if current_col >= end_col {
            break;
        }
        if capturing_current {
            result.push(ch);
        }
        current_col += char_width;
    }
    result
}

fn extract_text_from_column(line: &str, start_col: usize) -> String {
    extract_text_by_columns(line, start_col, usize::MAX)
}

fn extract_text_to_column(line: &str, end_col: usize) -> String {
    extract_text_by_columns(line, 0, end_col)
}

impl PaneContents {
    pub fn new(viewport: Vec<String>, selection_start: Position, selection_end: Position) -> Self {
        PaneContents {
            viewport,
            selected_text: SelectedText::from_positions(selection_start, selection_end),
            ..Default::default()
        }
    }
    pub fn new_with_scrollback(
        viewport: Vec<String>,
        selection_start: Position,
        selection_end: Position,
        lines_above_viewport: Vec<String>,
        lines_below_viewport: Vec<String>,
    ) -> Self {
        PaneContents {
            viewport,
            selected_text: SelectedText::from_positions(selection_start, selection_end),
            lines_above_viewport,
            lines_below_viewport,
            cursor: None,
        }
    }

    /// Returns the actual text content of the selection, if any exists.
    /// Selection only occurs within the viewport.
    pub fn get_selected_text(&self) -> Option<String> {
        let selected_text = self.selected_text?;

        let start_line = selected_text.start.line() as usize;
        let start_col = selected_text.start.column();
        let end_line = selected_text.end.line() as usize;
        let end_col = selected_text.end.column();

        // Handle out of bounds
        if start_line >= self.viewport.len() || end_line >= self.viewport.len() {
            return None;
        }

        if start_line == end_line {
            // Single line selection
            let line = &self.viewport[start_line];
            Some(extract_text_by_columns(line, start_col, end_col))
        } else {
            // Multi-line selection
            let mut result = String::new();

            // First line - from start column to end of line
            let first_line = &self.viewport[start_line];
            result.push_str(&extract_text_from_column(first_line, start_col));
            result.push('\n');

            // Middle lines - complete lines
            for i in (start_line + 1)..end_line {
                result.push_str(&self.viewport[i]);
                result.push('\n');
            }

            // Last line - from start to end column
            let last_line = &self.viewport[end_line];
            result.push_str(&extract_text_to_column(last_line, end_col));

            Some(result)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum GetPaneRunningCommandResponse {
    Ok(Vec<String>),
    Err(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum GetPaneCwdResponse {
    Ok(PathBuf),
    Err(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum GetFocusedPaneInfoResponse {
    Ok { tab_index: usize, pane_id: PaneId },
    Err(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelectedText {
    pub start: Position,
    pub end: Position,
}

impl SelectedText {
    pub fn new(start: Position, end: Position) -> Self {
        // Normalize: ensure start <= end
        let (normalized_start, normalized_end) = if start <= end {
            (start, end)
        } else {
            (end, start)
        };

        // Normalize negative line values to 0
        // (column is already usize so can't be negative)
        let normalized_start = Position::new(
            normalized_start.line().max(0) as i32,
            normalized_start.column() as u16,
        );
        let normalized_end = Position::new(
            normalized_end.line().max(0) as i32,
            normalized_end.column() as u16,
        );

        SelectedText {
            start: normalized_start,
            end: normalized_end,
        }
    }

    pub fn from_positions(start: Position, end: Position) -> Option<Self> {
        if start == end {
            None
        } else {
            Some(Self::new(start, end))
        }
    }
}

pub type SlotId = u32;

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub enum RenderResponse {
    #[default]
    Nothing,
    All,
    Client(ClientId),
    Slots(Vec<SlotId>),
}

impl RenderResponse {
    pub fn merge(self, other: RenderResponse) -> RenderResponse {
        match (self, other) {
            (RenderResponse::Nothing, other) => other,
            (this, RenderResponse::Nothing) => this,
            (RenderResponse::All, _) | (_, RenderResponse::All) => RenderResponse::All,
            (RenderResponse::Client(a), RenderResponse::Client(b)) if a == b => {
                RenderResponse::Client(a)
            },
            (RenderResponse::Slots(mut a), RenderResponse::Slots(b)) => {
                for slot_id in b {
                    if !a.contains(&slot_id) {
                        a.push(slot_id);
                    }
                }
                RenderResponse::Slots(a)
            },
            _ => RenderResponse::All,
        }
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileToOpen {
    pub path: PathBuf,
    pub line_number: Option<usize>,
    pub cwd: Option<PathBuf>,
    #[serde(default)]
    pub border_style: Option<BorderStyleOverride>,
}

impl FileToOpen {
    pub fn new<P: AsRef<Path>>(path: P) -> Self {
        FileToOpen {
            path: path.as_ref().to_path_buf(),
            ..Default::default()
        }
    }
    pub fn with_cwd(mut self, cwd: PathBuf) -> Self {
        self.cwd = Some(cwd);
        self
    }
    pub fn with_border_style(mut self, border_style: BorderStyleOverride) -> Self {
        self.border_style = Some(border_style);
        self
    }
}

#[derive(Debug, Default, Clone)]
pub struct CommandToRun {
    pub path: PathBuf,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub border_style: Option<BorderStyleOverride>,
}

impl CommandToRun {
    pub fn new<P: AsRef<Path>>(path: P) -> Self {
        CommandToRun {
            path: path.as_ref().to_path_buf(),
            ..Default::default()
        }
    }
    pub fn with_border_style(mut self, border_style: BorderStyleOverride) -> Self {
        self.border_style = Some(border_style);
        self
    }
}

#[derive(Debug, Default, Clone)]
pub struct NewPluginArgs {
    pub should_float: Option<bool>,
    pub pane_id_to_replace: Option<PaneId>,
    pub pane_title: Option<String>,
    pub cwd: Option<PathBuf>,
    pub skip_cache: bool,
    pub should_focus: Option<bool>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PaneId {
    Terminal(u32),
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct HostId(pub String);

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PaneAddress {
    pub host: Option<HostId>,
    pub session: String,
    pub pane_id: PaneId,
}

impl PaneAddress {
    pub fn local(session: impl Into<String>, pane_id: PaneId) -> Self {
        PaneAddress {
            host: None,
            session: session.into(),
            pane_id,
        }
    }
    pub fn is_local(&self) -> bool {
        self.host.is_none()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LiveView {
    pub target: PaneAddress,
    pub x: usize,
    pub y: usize,
    pub cols: usize,
    pub rows: usize,
    pub resize_allowed: Option<bool>,
    pub view_only: bool,
}

impl LiveView {
    pub fn new(target: PaneAddress, x: usize, y: usize, cols: usize, rows: usize) -> Self {
        LiveView {
            target,
            x,
            y,
            cols,
            rows,
            resize_allowed: None,
            view_only: false,
        }
    }
}

pub const LIVE_VIEW_DOUBLE_PRESS_MS: u64 = 400;

impl Default for PaneId {
    fn default() -> Self {
        PaneId::Terminal(0)
    }
}

impl FromStr for PaneId {
    type Err = Box<dyn std::error::Error>;
    fn from_str(stringified_pane_id: &str) -> Result<Self, Self::Err> {
        if let Some(terminal_stringified_pane_id) = stringified_pane_id.strip_prefix("terminal_") {
            u32::from_str_radix(terminal_stringified_pane_id, 10)
                .map(|id| PaneId::Terminal(id))
                .map_err(|e| e.into())
        } else if stringified_pane_id.starts_with("plugin_") {
            Err("plugin panes are not supported".into())
        } else {
            u32::from_str_radix(&stringified_pane_id, 10)
                .map(|id| PaneId::Terminal(id))
                .map_err(|e| e.into())
        }
    }
}

impl std::fmt::Display for PaneId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PaneId::Terminal(id) => write!(f, "terminal_{}", id),
        }
    }
}

#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq)]
pub struct SessionTerminalRequest {
    pub session_name: Option<String>,
    pub new_window: bool,
    pub pane_id: Option<PaneId>,
    pub layout: Option<LayoutInfo>,
    pub cwd: Option<PathBuf>,
}

impl SessionTerminalRequest {
    pub fn existing(session_name: &str, pane_id: Option<PaneId>, new_window: bool) -> Self {
        SessionTerminalRequest {
            session_name: Some(session_name.to_owned()),
            new_window,
            pane_id,
            ..Default::default()
        }
    }
}

#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq)]
pub struct ConnectToSession {
    pub name: Option<String>,
    pub tab_position: Option<usize>,
    pub pane_id: Option<u32>,
    pub layout: Option<LayoutInfo>,
    pub cwd: Option<PathBuf>,
    #[serde(default)]
    pub switch_context: Option<crate::session_history::SwitchContext>,
}

impl ConnectToSession {
    pub fn apply_layout_dir(&mut self, layout_dir: &PathBuf) {
        if let Some(LayoutInfo::File(file_path, _layout_metadata)) = self.layout.as_mut() {
            *file_path = Path::join(layout_dir, &file_path)
                .to_string_lossy()
                .to_string();
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum PipeSource {
    Cli(String), // String is the pipe_id of the CLI pipe (used for blocking/unblocking)
    Plugin(u32), // u32 is the lugin id
    Keybind,     // TODO: consider including the actual keybind here?
    PromptRequest {
        caller_plugin_id: u32,
        request_id: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PipeMessage {
    pub source: PipeSource,
    pub name: String,
    pub payload: Option<String>,
    pub args: BTreeMap<String, String>,
    pub is_private: bool,
}

impl PipeMessage {
    pub fn new(
        source: PipeSource,
        name: impl Into<String>,
        payload: &Option<String>,
        args: &Option<BTreeMap<String, String>>,
        is_private: bool,
    ) -> Self {
        PipeMessage {
            source,
            name: name.into(),
            payload: payload.clone(),
            args: args.clone().unwrap_or_else(|| Default::default()),
            is_private,
        }
    }
}

pub const TAB_POSITION_END: u64 = u64::MAX;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum NewPanePlacement {
    NoPreference {
        borderless: Option<bool>,
        border_style: Option<BorderStyleOverride>,
    },
    Tiled {
        direction: Option<Direction>,
        borderless: Option<bool>,
        border_style: Option<BorderStyleOverride>,
    },
    InPlace {
        pane_id_to_replace: Option<PaneId>,
        close_replaced_pane: bool,
        borderless: Option<bool>,
        border_style: Option<BorderStyleOverride>,
    },
}

impl Default for NewPanePlacement {
    fn default() -> Self {
        NewPanePlacement::NoPreference {
            borderless: None,
            border_style: None,
        }
    }
}

impl NewPanePlacement {
    pub fn should_float(&self) -> Option<bool> {
        match self {
            NewPanePlacement::Tiled { .. } => Some(false),
            _ => None,
        }
    }
    pub fn get_border_style(&self) -> Option<BorderStyleOverride> {
        match self {
            NewPanePlacement::NoPreference { border_style, .. } => *border_style,
            NewPanePlacement::Tiled { border_style, .. } => *border_style,
            NewPanePlacement::InPlace { border_style, .. } => *border_style,
        }
    }
    pub fn with_border_style(self, border_style: Option<BorderStyleOverride>) -> Self {
        if border_style.is_none() {
            return self;
        }
        match self {
            NewPanePlacement::NoPreference { borderless, .. } => NewPanePlacement::NoPreference {
                borderless,
                border_style,
            },
            NewPanePlacement::Tiled {
                direction,
                borderless,
                ..
            } => NewPanePlacement::Tiled {
                direction,
                borderless,
                border_style,
            },
            NewPanePlacement::InPlace {
                pane_id_to_replace,
                close_replaced_pane,
                borderless,
                ..
            } => NewPanePlacement::InPlace {
                pane_id_to_replace,
                close_replaced_pane,
                borderless,
                border_style,
            },
        }
    }
}

#[test]
fn line_style_names_round_trip() {
    for line_style in [
        LineStyle::Single,
        LineStyle::Double,
        LineStyle::Heavy,
        LineStyle::Dashed,
        LineStyle::HeavyDashed,
    ] {
        assert_eq!(LineStyle::from_str(&line_style.to_string()), Ok(line_style));
    }
    assert!(LineStyle::from_str("squiggly").is_err());
}

#[test]
fn border_style_override_from_a_bare_cli_style() {
    assert_eq!(
        BorderStyleOverride::from_cli_string("double"),
        Ok(BorderStyleOverride {
            all: Some(LineStyle::Double),
            ..Default::default()
        })
    );
}

#[test]
fn border_style_override_from_a_compound_cli_string() {
    assert_eq!(
        BorderStyleOverride::from_cli_string("top:double, left=heavy ,rounded"),
        Ok(BorderStyleOverride {
            top: Some(LineStyle::Double),
            left: Some(LineStyle::Heavy),
            rounded_corners: Some(true),
            ..Default::default()
        })
    );
    assert_eq!(
        BorderStyleOverride::from_cli_string("all:dashed,rounded:false"),
        Ok(BorderStyleOverride {
            all: Some(LineStyle::Dashed),
            rounded_corners: Some(false),
            ..Default::default()
        })
    );
}

#[test]
fn border_style_override_rejects_unknown_cli_input() {
    assert!(BorderStyleOverride::from_cli_string("diagonal:double").is_err());
    assert!(BorderStyleOverride::from_cli_string("top:squiggly").is_err());
    assert!(BorderStyleOverride::from_cli_string("rounded:maybe").is_err());
}

#[test]
fn empty_cli_border_style_is_treated_as_no_override() {
    assert_eq!(
        BorderStyleOverride::from_optional_cli_string(Some("")),
        Ok(None)
    );
    assert_eq!(
        BorderStyleOverride::from_optional_cli_string(None),
        Ok(None)
    );
}

#[test]
fn border_style_override_applies_per_side_over_the_shorthand() {
    let base = BorderStyle::with_rounded_corners(true);
    let applied = BorderStyleOverride {
        all: Some(LineStyle::Double),
        top: Some(LineStyle::Heavy),
        ..Default::default()
    }
    .apply_to(base);
    assert_eq!(
        applied,
        BorderStyle {
            top: LineStyle::Heavy,
            right: LineStyle::Double,
            bottom: LineStyle::Double,
            left: LineStyle::Double,
            rounded_corners: true,
        }
    );
}

#[test]
fn an_empty_border_style_override_leaves_the_base_untouched() {
    let base = BorderStyle {
        top: LineStyle::Double,
        right: LineStyle::Heavy,
        bottom: LineStyle::Dashed,
        left: LineStyle::Single,
        rounded_corners: true,
    };
    assert!(BorderStyleOverride::default().is_empty());
    assert_eq!(BorderStyleOverride::default().apply_to(base), base);
}

#[test]
fn border_style_overrides_merge_with_the_later_one_winning() {
    let merged = BorderStyleOverride {
        all: Some(LineStyle::Single),
        top: Some(LineStyle::Single),
        ..Default::default()
    }
    .merge(&BorderStyleOverride {
        top: Some(LineStyle::Double),
        rounded_corners: Some(true),
        ..Default::default()
    });
    assert_eq!(
        merged,
        BorderStyleOverride {
            all: Some(LineStyle::Single),
            top: Some(LineStyle::Double),
            rounded_corners: Some(true),
            ..Default::default()
        }
    );
}

#[test]
fn a_uniform_border_style_reports_its_line_style() {
    assert_eq!(
        BorderStyle {
            top: LineStyle::Double,
            right: LineStyle::Double,
            bottom: LineStyle::Double,
            left: LineStyle::Double,
            rounded_corners: false,
        }
        .uniform_style(),
        Some(LineStyle::Double)
    );
    assert_eq!(
        BorderStyle {
            top: LineStyle::Double,
            ..Default::default()
        }
        .uniform_style(),
        None
    );
}

#[test]
fn new_pane_placement_carries_a_border_style() {
    let placement = NewPanePlacement::Tiled {
        direction: None,
        borderless: None,
        border_style: None,
    }
    .with_border_style(Some(BorderStyleOverride {
        all: Some(LineStyle::Heavy),
        ..Default::default()
    }));
    assert_eq!(
        placement.get_border_style(),
        Some(BorderStyleOverride {
            all: Some(LineStyle::Heavy),
            ..Default::default()
        })
    );
}

#[cfg(test)]
mod extract_text_cluster_tests {
    use super::*;

    #[test]
    fn column_extraction_keeps_combining_marks_with_their_base() {
        let line = "ae\u{0301}b\u{1F468}\u{200D}\u{1F469}c";
        assert_eq!(extract_text_by_columns(line, 1, 2), "e\u{0301}");
        assert_eq!(
            extract_text_from_column(line, 2),
            "b\u{1F468}\u{200D}\u{1F469}c"
        );
        assert_eq!(extract_text_to_column(line, 2), "ae\u{0301}");
        assert_eq!(extract_text_by_columns(line, 3, 5), "\u{1F468}\u{200D}");
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod kitty_serialization_tests {
    use super::*;

    fn kitty(key: &str) -> Option<String> {
        KeyWithModifier::from_str(key).unwrap().serialize_kitty()
    }

    #[test]
    fn text_keys_stay_text() {
        assert_eq!(kitty("a").as_deref(), Some("a"));
        assert_eq!(kitty("A").as_deref(), Some("A"));
        assert_eq!(kitty("Shift a").as_deref(), Some("A"));
        assert_eq!(kitty("Space").as_deref(), Some(" "));
        assert_eq!(
            KeyWithModifier::new(BareKey::Char('é'))
                .serialize_kitty()
                .as_deref(),
            Some("é")
        );
    }

    #[test]
    fn modified_characters_use_csi_u_with_the_unshifted_codepoint() {
        assert_eq!(kitty("Ctrl a").as_deref(), Some("\u{1b}[97;5u"));
        assert_eq!(kitty("Alt a").as_deref(), Some("\u{1b}[97;3u"));
        assert_eq!(kitty("Super a").as_deref(), Some("\u{1b}[97;9u"));
        assert_eq!(kitty("Ctrl Alt Shift a").as_deref(), Some("\u{1b}[97;8u"));
        assert_eq!(kitty("Ctrl Shift v").as_deref(), Some("\u{1b}[118;6u"));
        assert_eq!(kitty("Ctrl V").as_deref(), Some("\u{1b}[118;6u"));
        assert_eq!(kitty("Ctrl v").as_deref(), Some("\u{1b}[118;5u"));
        assert_eq!(kitty("Ctrl Space").as_deref(), Some("\u{1b}[32;5u"));
        assert_eq!(kitty("Alt !").as_deref(), Some("\u{1b}[33;3u"));
    }

    #[test]
    fn enter_tab_and_backspace_are_legacy_only_when_unmodified() {
        assert_eq!(kitty("Enter").as_deref(), Some("\r"));
        assert_eq!(kitty("Tab").as_deref(), Some("\t"));
        assert_eq!(kitty("Backspace").as_deref(), Some("\u{7f}"));
        assert_eq!(kitty("Shift Enter").as_deref(), Some("\u{1b}[13;2u"));
        assert_eq!(kitty("Shift Tab").as_deref(), Some("\u{1b}[9;2u"));
        assert_eq!(kitty("Ctrl Backspace").as_deref(), Some("\u{1b}[127;5u"));
    }

    #[test]
    fn escape_is_always_disambiguated() {
        assert_eq!(kitty("Esc").as_deref(), Some("\u{1b}[27u"));
        assert_eq!(kitty("Alt Esc").as_deref(), Some("\u{1b}[27;3u"));
    }

    #[test]
    fn functional_keys_use_the_kitty_forms() {
        assert_eq!(kitty("Up").as_deref(), Some("\u{1b}[A"));
        assert_eq!(kitty("Ctrl Left").as_deref(), Some("\u{1b}[1;5D"));
        assert_eq!(kitty("Home").as_deref(), Some("\u{1b}[H"));
        assert_eq!(kitty("Shift End").as_deref(), Some("\u{1b}[1;2F"));
        assert_eq!(kitty("F1").as_deref(), Some("\u{1b}OP"));
        assert_eq!(kitty("Alt F2").as_deref(), Some("\u{1b}[1;3Q"));
        assert_eq!(kitty("F3").as_deref(), Some("\u{1b}[13~"));
        assert_eq!(kitty("Ctrl F3").as_deref(), Some("\u{1b}[13;5~"));
        assert_eq!(kitty("F5").as_deref(), Some("\u{1b}[15~"));
        assert_eq!(kitty("Shift F12").as_deref(), Some("\u{1b}[24;2~"));
        assert_eq!(kitty("Insert").as_deref(), Some("\u{1b}[2~"));
        assert_eq!(kitty("Shift Insert").as_deref(), Some("\u{1b}[2;2~"));
        assert_eq!(kitty("Delete").as_deref(), Some("\u{1b}[3~"));
        assert_eq!(kitty("PageUp").as_deref(), Some("\u{1b}[5~"));
        assert_eq!(kitty("Ctrl PageDown").as_deref(), Some("\u{1b}[6;5~"));
    }

    #[test]
    fn lock_keys_are_not_reported() {
        assert_eq!(
            KeyWithModifier::new(BareKey::CapsLock).serialize_kitty(),
            None
        );
        assert_eq!(
            KeyWithModifier::new(BareKey::NumLock).serialize_kitty(),
            None
        );
    }

    #[test]
    fn csi_u_encodings_decode_back_to_the_same_key() {
        for key in [
            "Ctrl a",
            "Ctrl Shift v",
            "Alt Esc",
            "Shift Enter",
            "Super Tab",
        ] {
            let encoded = kitty(key).unwrap();
            let body = encoded
                .strip_prefix("\u{1b}[")
                .and_then(|rest| rest.strip_suffix('u'))
                .unwrap();
            let (number, modifiers) = body.split_once(';').unwrap();
            let parsed =
                KeyWithModifier::from_bytes_with_u(number.as_bytes(), modifiers.as_bytes());
            assert_eq!(
                parsed,
                Some(KeyWithModifier::from_str(key).unwrap()),
                "{key}"
            );
        }
    }
}

#[cfg(test)]
mod hidden_bars_tests {
    use super::*;

    #[test]
    fn no_names_means_nothing_is_hidden_and_all_means_everything() {
        assert_eq!(HiddenBars::from_names::<&str>(&[]), HiddenBars::None);
        assert_eq!(HiddenBars::from_names(&["all"]), HiddenBars::All);
    }

    #[test]
    fn hiding_more_bars_adds_to_what_is_hidden() {
        let hidden_bars =
            HiddenBars::from_names(&[TAB_BAR]).union(&HiddenBars::from_names(&[STATUS_BAR]));
        assert_eq!(hidden_bars, HiddenBars::from_names(&[TAB_BAR, STATUS_BAR]));
        assert_eq!(hidden_bars.union(&HiddenBars::All), HiddenBars::All);
        assert_eq!(HiddenBars::None.union(&hidden_bars), hidden_bars);
    }

    #[test]
    fn hidden_bars_parse_from_a_comma_separated_list() {
        assert_eq!(
            "tab-bar,status-bar".parse::<HiddenBars>().unwrap(),
            HiddenBars::from_names(&[TAB_BAR, STATUS_BAR])
        );
        assert_eq!("none".parse::<HiddenBars>().unwrap(), HiddenBars::None);
        assert_eq!("all".parse::<HiddenBars>().unwrap(), HiddenBars::All);
        assert_eq!(
            HiddenBars::from_names(&[TAB_BAR, STATUS_BAR])
                .names()
                .join(",")
                .parse::<HiddenBars>()
                .unwrap(),
            HiddenBars::from_names(&[TAB_BAR, STATUS_BAR])
        );
    }
}
