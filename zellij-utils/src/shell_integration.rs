//! Types reported by shell integration (OSC 133 command marks, cwd reports).

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CommandTextSource {
    Shell,
    Screen,
    Process,
}

impl CommandTextSource {
    pub fn as_str(&self) -> &'static str {
        match self {
            CommandTextSource::Shell => "shell",
            CommandTextSource::Screen => "screen",
            CommandTextSource::Process => "process",
        }
    }
    pub fn from_str(value: &str) -> Option<Self> {
        match value {
            "shell" => Some(CommandTextSource::Shell),
            "screen" => Some(CommandTextSource::Screen),
            "process" => Some(CommandTextSource::Process),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CommandText {
    pub text: String,
    pub source: CommandTextSource,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CwdSource {
    Osc7,
    KittyShellCwd,
    ConEmu,
    ITerm2,
    Vscode,
    Poll,
}

impl CwdSource {
    pub fn as_str(&self) -> &'static str {
        match self {
            CwdSource::Osc7 => "osc7",
            CwdSource::KittyShellCwd => "kitty_shell_cwd",
            CwdSource::ConEmu => "conemu",
            CwdSource::ITerm2 => "iterm2",
            CwdSource::Vscode => "vscode",
            CwdSource::Poll => "poll",
        }
    }
    pub fn from_str(value: &str) -> Option<Self> {
        Some(match value {
            "osc7" => CwdSource::Osc7,
            "kitty_shell_cwd" => CwdSource::KittyShellCwd,
            "conemu" => CwdSource::ConEmu,
            "iterm2" => CwdSource::ITerm2,
            "vscode" => CwdSource::Vscode,
            "poll" => CwdSource::Poll,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ReportedCwd {
    pub path: String,
    pub source: CwdSource,
    pub host: Option<String>,
    pub is_local: bool,
}

pub fn is_invisible_formatting(c: char) -> bool {
    matches!(
        c,
        '\u{061C}'
            | '\u{00AD}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{FFF9}'..='\u{FFFB}'
    )
}
