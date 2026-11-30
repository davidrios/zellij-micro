//! Things related to [`Screen`]s.
//!
//! # Tab Identification
//!
//! Tabs have two distinct identifiers:
//!
//! - **ID** (`tab.id`): Stable, unique identifier that never changes after creation.
//!   Used as BTreeMap key and for internal tracking. Monotonically increasing.
//!
//! - **Position** (`tab.position`): Current display order (0-based index in tab bar).
//!   Changes when tabs are moved or closed. Used for user-facing operations.
//!
//! # Terminology Convention
//!
//! - **"id"**: Always means stable identifier
//! - **"position"**: Always means 0-based display order
//! - **"index"**: Synonym for "position" (used in public/plugin APIs)
//!
//! Examples:
//! - `close_tab_by_id(5)` - Closes tab with stable ID 5
//! - `CloseTabWithIndex(2)` - Closes tab at position 2 (3rd tab visually)
//! - `get_tab_by_position(0)` - Gets first tab in display order
//! - `PluginInstruction::NewTab(tab_id, ...)` - Uses ID for async communication
//!
//! # Key Data Structures
//!
//! - `tabs: BTreeMap<usize, Tab>`: Keyed by tab.id (stable identifier)
//! - `active_tab_ids: BTreeMap<ClientId, usize>`: Maps clients to active tab ID
//! - `tab_history: BTreeMap<ClientId, Vec<usize>>`: History of tab IDs per client

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

use std::path::PathBuf;
use std::rc::Rc;
use std::str;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::route::NotificationEnd;
use crate::SharedKeybinds;

use log::{debug, warn};
use zellij_utils::data::{
    BorderStyle, BorderStyleOverride, Direction, GetFocusedPaneInfoResponse, HostTerminalThemeMode,
    KeyWithModifier, LayoutInfo, LayoutWithError, ListPanesResponse, ListTabsResponse,
    NewPanePlacement, PaneInfo, PaneListEntry, PaneManifest, Resize, ResizeStrategy, SessionInfo,
    Styling, TabInfo, ThemeHue,
};
use zellij_utils::errors::prelude::*;
use zellij_utils::input::actions::Action;
use zellij_utils::input::command::{RunCommand, RunCommandAction};
use zellij_utils::input::config::Config;
use zellij_utils::input::keybinds::Keybinds;
use zellij_utils::input::mouse::{MouseEvent, MouseEventType};
use zellij_utils::input::mousebinds::Mousebinds;
use zellij_utils::input::options::{Clipboard, PaneFrameStyle, DEFAULT_WORD_SEPARATORS};
use zellij_utils::ipc::ServerToClientMsg;
use zellij_utils::pane_size::{Size, SizeInPixels};
use zellij_utils::shared::{clean_string_from_control_and_linebreak, detect_theme_hue};
use zellij_utils::{
    envs::set_session_name,
    input::command::TerminalAction,
    input::layout::{Layout, Run, TabLayoutInfo, TiledPaneLayout},
    position::Position,
};

use crate::background_jobs::BackgroundJob;
use crate::os_input_output::ResizeCache;
use crate::panes::alacritty_functions::xparse_color;

use crate::panes::terminal_character::AnsiCode;
use crate::panes::terminal_pane::{BRACKETED_PASTE_BEGIN, BRACKETED_PASTE_END};
use crate::session_layout_metadata::{PaneLayoutMetadata, SessionLayoutMetadata};

use crate::{
    output::{HostKittyState, Output},
    panes::kitty_graphics::{KittyHostCapability, KittyHostSupport, KittyImageStore},
    panes::sixel::SixelImageStore,
    panes::PaneId,
    pty::{get_default_shell, ClientTabIndexOrPaneId, PtyInstruction, VteBytes},
    pty_writer::PtyWriteInstruction,
    tab::{Pane, PaneLocation, PaneNotCreatedReason, SuppressedPanes, Tab},
    thread_bus::Bus,
    ClientId, ServerInstruction,
};
use zellij_utils::{
    data::{InputMode, ModeInfo, Palette, PaletteColor, Style},
    errors::{ContextType, ScreenContext},
    input::get_mode_info,
    ipc::{ClientAttributes, PixelDimensions},
};

/// Get the active tab and call a closure on it
///
/// If no active tab can be found, an error is logged instead.
///
/// # Parameters
///
/// - screen: An instance of `Screen` to operate on
/// - client_id: The client_id, usually taken from the `ScreenInstruction` that's being processed
/// - closure: A closure satisfying `|tab: &mut Tab| -> ()` OR `|tab: &mut Tab| -> Result<T>` (see
///   '?' below)
/// - ?: A literal "?", to append a `?` to the closure when it returns a `Result` type. This
///   argument is optional and not needed when the closure returns `()`
macro_rules! active_tab {
    ($screen:ident, $client_id:ident, $closure:expr) => {
        match $screen.get_active_tab_mut($client_id) {
            Ok(active_tab) => {
                // This could be made more ergonomic by declaring the type of 'active_tab' in the
                // closure, known as "Type Ascription". Then we could hint the type here and forego the
                // "&mut Tab" in all the closures below...
                // See: https://github.com/rust-lang/rust/issues/23416
                $closure(active_tab);
            },
            Err(err) => Err::<(), _>(err).non_fatal(),
        };
    };
    // Same as above, but with an added `?` for when the close returns a `Result` type.
    ($screen:ident, $client_id:ident, $closure:expr, ?) => {
        match $screen.get_active_tab_mut($client_id) {
            Ok(active_tab) => {
            $closure(active_tab)?;
            },
            Err(err) => Err::<(), _>(err).non_fatal(),
        };
    };
}

macro_rules! active_tab_and_connected_client_id {
    ($screen:ident, $client_id:ident, $closure:expr) => {
        match $screen.get_active_tab_mut($client_id) {
            Ok(active_tab) => {
                $closure(active_tab, $client_id);
            },
            Err(_) => {
                if let Some(client_id) = $screen.get_first_client_id() {
                    match $screen.get_active_tab_mut(client_id) {
                        Ok(active_tab) => {
                            $closure(active_tab, client_id);
                        },
                        Err(err) => Err::<(), _>(err).non_fatal(),
                    }
                } else {
                    log::error!("No client ids in screen found");
                };
            },
        }
    };
    // Same as above, but with an added `?` for when the closure returns a `Result` type.
    ($screen:ident, $client_id:ident, $closure:expr, ?) => {
        match $screen.get_active_tab_mut($client_id) {
            Ok(active_tab) => {
                $closure(active_tab, $client_id).non_fatal();
            },
            Err(_) => {
                if let Some(client_id) = $screen.get_first_client_id() {
                    match $screen.get_active_tab_mut(client_id) {
                        Ok(active_tab) => {
                            $closure(active_tab, client_id).non_fatal();
                        },
                        Err(err) => Err::<(), _>(err).non_fatal(),
                    }
                } else {
                    log::error!("No client ids in screen found");
                };
            },
        }
    };
}

macro_rules! active_tab_and_connected_client_id_with_first_tab_fallback {
    ($screen:ident, $client_id:ident, $closure:expr) => {
        match $screen.get_active_tab_mut($client_id) {
            Ok(active_tab) => {
                $closure(active_tab, Some($client_id));
            },
            Err(_) => {
                if let Some(client_id) = $screen.get_first_client_id() {
                    match $screen.get_active_tab_mut(client_id) {
                        Ok(active_tab) => {
                            $closure(active_tab, Some(client_id));
                        },
                        Err(err) => Err::<(), _>(err).non_fatal(),
                    }
                } else {
                    match $screen.get_indexed_tab_mut(0) {
                        Some(first_tab) => {
                            $closure(first_tab, None);
                        },
                        None => {
                            log::error!("Not tabs found!");
                        },
                    }
                };
            },
        }
    };
    // Same as above, but with an added `?` for when the closure returns a `Result` type.
    ($screen:ident, $client_id:ident, $closure:expr, ?) => {
        match $screen.get_active_tab_mut($client_id) {
            Ok(active_tab) => {
                $closure(active_tab, Some($client_id)).non_fatal();
            },
            Err(_) => {
                if let Some(client_id) = $screen.get_first_client_id() {
                    match $screen.get_active_tab_mut(client_id) {
                        Ok(active_tab) => {
                            $closure(active_tab, Some(client_id)).non_fatal();
                        },
                        Err(err) => Err::<(), _>(err).non_fatal(),
                    }
                } else {
                    match $screen.get_indexed_tab_mut(0) {
                        Some(first_tab) => {
                            $closure(first_tab, None).non_fatal();
                        },
                        None => {
                            log::error!("Not tabs found!");
                        },
                    }
                };
            },
        }
    };
}

type InitialTitle = String;
type HoldForCommand = Option<RunCommand>;

/// Result of overriding a single tab's layout
#[derive(Debug, Clone)]
pub struct TabOverrideResult {
    pub tab_index: usize,
    pub tab_name: Option<String>,
    pub tiled_layout: TiledPaneLayout,
    pub new_terminal_pids: Vec<(u32, HoldForCommand)>,
}

/// Instructions that can be sent to the [`Screen`].
#[derive(Debug, Clone)]
pub enum ScreenInstruction {
    PtyBytes(u32, VteBytes),
    Render,
    RenderToClients,
    SendVteInstructionToClients(Vec<ClientId>, String),
    NewPane(
        PaneId,
        Option<InitialTitle>,
        HoldForCommand,
        Option<Run>, // invoked with
        NewPanePlacement,
        bool, // start suppressed
        ClientTabIndexOrPaneId,
        Option<NotificationEnd>, // completion signal
        bool,                    // set_blocking
    ),
    OpenInPlaceEditor(PaneId, ClientTabIndexOrPaneId),
    WriteCharacter(
        Option<KeyWithModifier>,
        Vec<u8>,
        bool,
        ClientId,
        Option<NotificationEnd>,
    ), // bool ->
    // is_kitty_keyboard_protocol
    Resize(ClientId, ResizeStrategy, Option<NotificationEnd>),
    SwitchFocus(ClientId, Option<NotificationEnd>),
    FocusNextPane(ClientId, Option<NotificationEnd>),
    FocusPreviousPane(ClientId, Option<NotificationEnd>),
    FocusLastPane(ClientId, Option<NotificationEnd>),
    MoveFocusLeft(ClientId, Option<NotificationEnd>),
    MoveFocusLeftOrPreviousTab(ClientId, Option<NotificationEnd>),
    MoveFocusDown(ClientId, Option<NotificationEnd>),
    MoveFocusUp(ClientId, Option<NotificationEnd>),
    MoveFocusRight(ClientId, Option<NotificationEnd>),
    MoveFocusRightOrNextTab(ClientId, Option<NotificationEnd>),
    MovePane(ClientId, Option<NotificationEnd>),
    MovePaneBackwards(ClientId, Option<NotificationEnd>),
    MovePaneUp(ClientId, Option<NotificationEnd>),
    MovePaneDown(ClientId, Option<NotificationEnd>),
    MovePaneRight(ClientId, Option<NotificationEnd>),
    MovePaneLeft(ClientId, Option<NotificationEnd>),
    Exit,
    SessionEnding,
    ClearScreen(ClientId, Option<NotificationEnd>),
    DumpScreen(
        Option<String>,
        ClientId,
        bool,
        Option<PaneId>,
        Option<NotificationEnd>,
        Option<ClientId>, // cli_client_id - used to send output to the CLI client's STDOUT
        bool,             // ansi - preserve ANSI styling in the dump output
    ),
    DumpLayout(Option<PathBuf>, ClientId, Option<NotificationEnd>), // PathBuf is the default configured
    // shell
    SaveSession(ClientId, Option<NotificationEnd>),
    GetFocusedPaneInfo {
        client_id: ClientId,
        response_channel: crossbeam::channel::Sender<GetFocusedPaneInfoResponse>,
    },
    EditScrollback(ClientId, bool, Option<NotificationEnd>),
    ScrollUp(ClientId, Option<NotificationEnd>),
    ScrollUpAt(Position, ClientId, Option<NotificationEnd>),
    ScrollDown(ClientId, Option<NotificationEnd>),
    ScrollDownAt(Position, ClientId, Option<NotificationEnd>),
    ScrollToBottom(ClientId, Option<NotificationEnd>),
    ScrollToTop(ClientId, Option<NotificationEnd>),
    ScrollToPreviousPrompt(ClientId, Option<NotificationEnd>),
    ScrollToNextPrompt(ClientId, Option<NotificationEnd>),
    SelectCommandAtScrollPosition(ClientId, Option<NotificationEnd>),
    CopyLastCommandOutput(ClientId, Option<NotificationEnd>),
    ClearCommandOutputFlash(PaneId),
    PageScrollUp(ClientId, Option<NotificationEnd>),
    PageScrollDown(ClientId, Option<NotificationEnd>),
    HalfPageScrollUp(ClientId, Option<NotificationEnd>),
    HalfPageScrollDown(ClientId, Option<NotificationEnd>),
    ClearScroll(ClientId),
    CloseFocusedPane(ClientId, Option<NotificationEnd>),
    ToggleActiveTerminalFullscreen(ClientId, Option<NotificationEnd>),
    ToggleActiveTerminalNoUiFullscreen(ClientId, Option<NotificationEnd>),
    TogglePaneFrames(Option<NotificationEnd>),
    SetPaneFrameStyle(PaneFrameStyle, Option<NotificationEnd>),
    ClosePane(
        PaneId,
        Option<ClientId>,
        Option<NotificationEnd>,
        Option<i32>,
    ), // i32 -> optional exit
    // status
    HoldPane(PaneId, Option<i32>, RunCommand),
    UpdatePaneName(Vec<u8>, ClientId, Option<NotificationEnd>),
    UndoRenamePane(ClientId, Option<NotificationEnd>),
    NewTab(
        Option<PathBuf>,
        Option<TerminalAction>,
        Option<TiledPaneLayout>,
        Option<String>,
        Option<Vec<RunCommandAction>>, // initial_panes
        bool,                          // block_on_first_terminal
        bool,                          // should_change_focus_to_new_tab
        ClientId,
        Option<NotificationEnd>, // completion signal
    ),
    /// Apply layout to tab with given stable ID.
    ///
    /// The sixth parameter (usize) is a stable identifier (not position) from the
    /// NewTab → ApplyLayout async flow that passes IDs between threads.
    ApplyLayout(
        TiledPaneLayout,
        Vec<(u32, HoldForCommand)>, // new pane pids
        usize,                      // tab_id - stable identifier from NewTab instruction
        bool,                       // should change focus to new tab
        ClientId,
        Option<NotificationEnd>,        // regular completion signal
        Option<(u32, NotificationEnd)>, // blocking_terminal (terminal_id, completion_tx)
    ),
    SwitchTabNext(ClientId, Option<NotificationEnd>),
    SwitchTabPrev(ClientId, Option<NotificationEnd>),
    ToggleActiveSyncTab(ClientId, Option<NotificationEnd>),
    CloseTab(ClientId, Option<NotificationEnd>),
    GoToTab(u32, Option<ClientId>, Option<NotificationEnd>), // this Option is a hacky workaround, please do not copy this behaviour
    GoToTabName(
        String,
        Option<TerminalAction>, // default_shell
        bool,
        Option<ClientId>,
        Option<NotificationEnd>,
    ),
    ToggleTab(ClientId, Option<NotificationEnd>),
    UpdateTabName(Vec<u8>, ClientId, Option<NotificationEnd>),
    UndoRenameTab(ClientId, Option<NotificationEnd>),
    MoveTabLeft(ClientId, Option<NotificationEnd>),
    MoveTabRight(ClientId, Option<NotificationEnd>),
    GoToTabWithId(usize, Option<ClientId>, Option<NotificationEnd>),
    CloseTabWithId(usize, Option<NotificationEnd>),
    RenameTabWithId(usize, Vec<u8>, Option<NotificationEnd>),
    RecomputeTabSize(ClientId, Size),
    TerminalPixelDimensions(ClientId, PixelDimensions),
    TerminalBackgroundColor(String),
    TerminalForegroundColor(String),
    TerminalColorRegisters(Vec<(usize, String)>),
    SetKittyGraphicsSupport {
        client_id: ClientId,
        supported: bool,
        local_media: bool,
    },
    SetKittyZlibSupport {
        client_id: ClientId,
        supported: bool,
    },
    SetSixelSupport {
        client_id: ClientId,
        supported: bool,
    },
    /// A pane's Grid intercepted an app-in-pane whitelisted query; Screen
    /// assigns a token, queues the forward, and dispatches to the client.
    /// `query` carries the classified form so Screen can match on it
    /// directly (for cache-fallback synthesis) without re-parsing bytes.
    ForwardHostQuery {
        pane_id: PaneId,
        query: crate::host_query::HostQuery,
    },
    ConfirmQuit(ClientId),
    SetOnQuit(zellij_utils::input::options::OnQuit),
    /// The client observed the host's reply to a previously forwarded
    /// query (closed by the Primary-DA barrier or the 500 ms timeout).
    /// The reply bytes are written verbatim to the originating pane.
    ForwardedReplyFromHost {
        token: u32,
        reply_bytes: Vec<u8>,
    },
    /// The host terminal reported a color-palette theme mode (DSR 997 reply
    /// to `CSI ? 996 n`, or unsolicited notification while `CSI ? 2031 h`
    /// is enabled). Triggers auto-theme switch (when configured), the
    /// `HostTerminalThemeChanged` plugin event, and per-pane DSR forwarding
    /// for panes that opted in via `CSI ? 2031 h`.
    HostTerminalThemeChanged(HostTerminalThemeMode),
    /// Manual theme actions issued via the CLI (e.g. `zellij action set-dark-theme`)
    /// or a keybinding. They share the same convergence point as
    /// `HostTerminalThemeChanged`, but additionally surface a CLI-friendly error
    /// via `NotificationEnd` if `theme_dark` and `theme_light` are not both set
    /// (the auto-switch gate). "Last one wins": these compete naively with
    /// terminal-driven notifications via the dedupe in
    /// `update_host_terminal_theme_mode`.
    SetDarkTheme(Option<NotificationEnd>),
    SetLightTheme(Option<NotificationEnd>),
    ToggleTheme(Option<NotificationEnd>),
    ChangeMode(
        InputMode,
        Option<InputMode>,
        ClientId,
        Option<NotificationEnd>,
    ),
    ChangeModeForAllClients(InputMode, Option<InputMode>, Option<NotificationEnd>),
    MouseEvent(MouseEvent, ClientId, Option<NotificationEnd>),
    Copy(ClientId, Option<NotificationEnd>),
    AddClient(
        ClientId,
        Size,          // client viewport size
        Option<usize>, // tab position to focus
        Option<u32>,   // pane_id to focus
    ),
    RemoveClient(ClientId),
    UpdateSearch(Vec<u8>, ClientId, Option<NotificationEnd>),
    SearchDown(ClientId, Option<NotificationEnd>),
    SearchUp(ClientId, Option<NotificationEnd>),
    SearchToggleCaseSensitivity(ClientId, Option<NotificationEnd>),
    SearchToggleWholeWord(ClientId, Option<NotificationEnd>),
    SearchToggleWrap(ClientId, Option<NotificationEnd>),
    AddRedPaneFrameColorOverride(Vec<PaneId>, Option<String>), // Option<String> => optional error text
    ClearPaneFrameColorOverride(Vec<PaneId>),
    SetTabBellFlash(usize, bool), // tab_id, is_flashing
    HostTerminalFocusChanged(ClientId, bool),
    SetClientHostTerminalEnv(ClientId, BTreeMap<String, String>),
    OverrideLayout(
        Option<PathBuf>,        // cwd (applies to all tabs)
        Option<TerminalAction>, // default_shell (applies to all tabs)
        Vec<TabLayoutInfo>,     // layouts for each tab to override
        bool,                   // retain_existing_terminal_panes
        bool,                   // apply_only_to_focused_tab
        ClientId,
        Option<NotificationEnd>,
    ),
    OverrideLayoutComplete(
        Vec<TabOverrideResult>, // results for each tab
        bool,                   // retain_existing_terminal_panes
        ClientId,
        Option<NotificationEnd>,
    ),
    QueryTabNames(ClientId, Option<NotificationEnd>),
    // optional pane title, bool is skip cache, Option<PathBuf> is an optional cwd
    // optional pane title, bool
    // is skip cache, Option<PathBuf> is an optional cwd
    // optional pane title, first bool is skip cache, second bool is close_replaced_pane
    FocusPaneWithId(PaneId, bool, bool, ClientId, Option<NotificationEnd>), // bools:
    // should_float_if_hidden,
    // should_be_in_place_if_hidden
    RenamePane(PaneId, Vec<u8>, Option<NotificationEnd>),
    RenameActivePane(Vec<u8>, ClientId, Option<NotificationEnd>),
    RenameTab(usize, Vec<u8>, Option<NotificationEnd>),
    BreakPane(Option<TerminalAction>, ClientId, Option<NotificationEnd>),
    BreakPaneRight(ClientId, Option<NotificationEnd>),
    BreakPaneLeft(ClientId, Option<NotificationEnd>),
    ReplacePane(
        PaneId,
        HoldForCommand,
        Option<InitialTitle>,
        Option<Run>,
        bool, // close replaced pane
        ClientTabIndexOrPaneId,
        Option<NotificationEnd>, // completion signal
    ),
    SerializeLayoutForResurrection,
    RenameSession(String, ClientId, Option<NotificationEnd>), // String -> new name
    UpdateSessionNameDraft(Vec<u8>, ClientId, Option<NotificationEnd>),
    UndoRenameSession(ClientId, Option<NotificationEnd>),
    ListClientsMetadata(Option<PathBuf>, ClientId, Option<NotificationEnd>), // Option<PathBuf> - default shell
    ListPanes {
        show_all: bool,
        response_channel: crossbeam::channel::Sender<ListPanesResponse>,
    },
    ListTabs {
        client_id: ClientId,
        response_channel: crossbeam::channel::Sender<ListTabsResponse>,
    },
    GetCurrentTabInfo {
        client_id: ClientId,
        response_channel: crossbeam::channel::Sender<Option<TabInfo>>,
    },
    Reconfigure {
        client_id: ClientId,
        keybinds: SharedKeybinds,
        default_mode: InputMode,
        theme: Styling,
        /// Resolved styling for `theme_dark`. When both this and
        /// `host_theme_light` are `Some`, Screen auto-switches the active
        /// palette in response to host CSI 2031 / DSR 997 notifications.
        host_theme_dark: Option<Styling>,
        /// Resolved styling for `theme_light`. See `host_theme_dark`.
        host_theme_light: Option<Styling>,
        explicit_theme_hue: Option<ThemeHue>,
        simplified_ui: bool,
        default_shell: Option<PathBuf>,
        pane_frame_style: PaneFrameStyle,
        copy_command: Option<String>,
        copy_to_clipboard: Option<Clipboard>,
        copy_on_select: bool,
        rounded_corners: bool,
        hide_session_name: bool,
        border_style: BorderStyle,
        default_editor: Option<PathBuf>,
        mouse_scroll_resize: bool,
        scroll_mode_sync: bool,
        visual_bell: bool,
        focus_follows_mouse: bool,
        mouse_click_through: bool,
        osc133_command_selection: bool,
        word_separators: String,
        dangerously_enable_paste_buffer_read: bool,
    },
    WriteToPaneId(Vec<u8>, PaneId, Option<NotificationEnd>),
    Paste(Vec<u8>, Option<PaneId>, ClientId, Option<NotificationEnd>),
    SetPaneColor(
        PaneId,
        Option<String>,
        Option<String>,
        Option<NotificationEnd>,
    ),
    TogglePaneBorderless(PaneId, Option<NotificationEnd>),
    SetPaneBorderless(PaneId, bool, Option<NotificationEnd>),
    SetPaneBorderStyle(PaneId, BorderStyleOverride, Option<NotificationEnd>),
    AddHighlightPaneFrameColorOverride(Vec<PaneId>, Option<String>), // Option<String> => optional
    // message
    SetMouseSelectionSupport(PaneId, bool),
    StartRenamePaneWithPaneId(PaneId, ClientId),
    StartRenameTabWithTabId(usize, ClientId),
    WaitForPaneExit(PaneId, NotificationEnd),
    SetGraphemeClusters(bool),
    UpdateMousebinds(ClientId, Arc<Mousebinds>),
    // Pane-targeting CLI variants
    ScrollUpWithPaneId(PaneId, Option<NotificationEnd>),
    ScrollDownWithPaneId(PaneId, Option<NotificationEnd>),
    ScrollToTopWithPaneId(PaneId, Option<NotificationEnd>),
    ScrollToBottomWithPaneId(PaneId, Option<NotificationEnd>),
    PageScrollUpWithPaneId(PaneId, Option<NotificationEnd>),
    PageScrollDownWithPaneId(PaneId, Option<NotificationEnd>),
    HalfPageScrollUpWithPaneId(PaneId, Option<NotificationEnd>),
    HalfPageScrollDownWithPaneId(PaneId, Option<NotificationEnd>),
    ResizeWithPaneId(PaneId, ResizeStrategy, Option<NotificationEnd>),
    MovePaneWithPaneIdCli(PaneId, Option<Direction>, Option<NotificationEnd>),
    MovePaneBackwardsWithPaneId(PaneId, Option<NotificationEnd>),
    ClearScreenWithPaneId(PaneId, Option<NotificationEnd>),
    EditScrollbackWithPaneId(PaneId, bool, Option<NotificationEnd>),
    ToggleFullscreenWithPaneId(PaneId, Option<NotificationEnd>),
    ToggleNoUiFullscreenWithPaneId(PaneId, Option<NotificationEnd>),
    CloseFocusWithPaneId(PaneId, Option<NotificationEnd>),
    RenamePaneWithPaneId(PaneId, Vec<u8>, Option<NotificationEnd>),
    UndoRenamePaneWithPaneId(PaneId, Option<NotificationEnd>),
    // Tab-targeting CLI variants
    UndoRenameTabWithTabId(usize, Option<NotificationEnd>),
    ToggleActiveSyncTabWithTabId(usize, Option<NotificationEnd>),
    MoveTabWithTabId(usize, Direction, Option<NotificationEnd>),
    MoveTabToPosition(usize, usize, Option<NotificationEnd>),
}

impl From<&ScreenInstruction> for ScreenContext {
    fn from(screen_instruction: &ScreenInstruction) -> Self {
        match *screen_instruction {
            ScreenInstruction::PtyBytes(..) => ScreenContext::HandlePtyBytes,
            ScreenInstruction::Render => ScreenContext::Render,
            ScreenInstruction::RenderToClients => ScreenContext::RenderToClients,
            ScreenInstruction::SendVteInstructionToClients(..) => {
                ScreenContext::SendVteInstructionToClients
            },
            ScreenInstruction::NewPane(..) => ScreenContext::NewPane,
            ScreenInstruction::OpenInPlaceEditor(..) => ScreenContext::OpenInPlaceEditor,
            ScreenInstruction::WriteCharacter(..) => ScreenContext::WriteCharacter,
            ScreenInstruction::Resize(.., strategy, _) => match strategy {
                ResizeStrategy {
                    resize: Resize::Increase,
                    direction,
                    ..
                } => match direction {
                    Some(Direction::Left) => ScreenContext::ResizeIncreaseLeft,
                    Some(Direction::Down) => ScreenContext::ResizeIncreaseDown,
                    Some(Direction::Up) => ScreenContext::ResizeIncreaseUp,
                    Some(Direction::Right) => ScreenContext::ResizeIncreaseRight,
                    None => ScreenContext::ResizeIncreaseAll,
                },
                ResizeStrategy {
                    resize: Resize::Decrease,
                    direction,
                    ..
                } => match direction {
                    Some(Direction::Left) => ScreenContext::ResizeDecreaseLeft,
                    Some(Direction::Down) => ScreenContext::ResizeDecreaseDown,
                    Some(Direction::Up) => ScreenContext::ResizeDecreaseUp,
                    Some(Direction::Right) => ScreenContext::ResizeDecreaseRight,
                    None => ScreenContext::ResizeDecreaseAll,
                },
            },
            ScreenInstruction::SwitchFocus(..) => ScreenContext::SwitchFocus,
            ScreenInstruction::FocusNextPane(..) => ScreenContext::FocusNextPane,
            ScreenInstruction::FocusPreviousPane(..) => ScreenContext::FocusPreviousPane,
            ScreenInstruction::FocusLastPane(..) => ScreenContext::FocusLastPane,
            ScreenInstruction::MoveFocusLeft(..) => ScreenContext::MoveFocusLeft,
            ScreenInstruction::MoveFocusLeftOrPreviousTab(..) => {
                ScreenContext::MoveFocusLeftOrPreviousTab
            },
            ScreenInstruction::MoveFocusDown(..) => ScreenContext::MoveFocusDown,
            ScreenInstruction::MoveFocusUp(..) => ScreenContext::MoveFocusUp,
            ScreenInstruction::MoveFocusRight(..) => ScreenContext::MoveFocusRight,
            ScreenInstruction::MoveFocusRightOrNextTab(..) => {
                ScreenContext::MoveFocusRightOrNextTab
            },
            ScreenInstruction::MovePane(..) => ScreenContext::MovePane,
            ScreenInstruction::MovePaneBackwards(..) => ScreenContext::MovePaneBackwards,
            ScreenInstruction::MovePaneDown(..) => ScreenContext::MovePaneDown,
            ScreenInstruction::MovePaneUp(..) => ScreenContext::MovePaneUp,
            ScreenInstruction::MovePaneRight(..) => ScreenContext::MovePaneRight,
            ScreenInstruction::MovePaneLeft(..) => ScreenContext::MovePaneLeft,
            ScreenInstruction::Exit => ScreenContext::Exit,
            ScreenInstruction::SessionEnding => ScreenContext::SessionEnding,
            ScreenInstruction::ClearScreen(..) => ScreenContext::ClearScreen,
            ScreenInstruction::DumpScreen(..) => ScreenContext::DumpScreen,
            ScreenInstruction::DumpLayout(..) => ScreenContext::DumpLayout,
            ScreenInstruction::SaveSession(..) => ScreenContext::SaveSession,
            ScreenInstruction::GetFocusedPaneInfo { .. } => ScreenContext::GetFocusedPaneInfo,
            ScreenInstruction::EditScrollback(..) => ScreenContext::EditScrollback,
            ScreenInstruction::ScrollUp(..) => ScreenContext::ScrollUp,
            ScreenInstruction::ScrollDown(..) => ScreenContext::ScrollDown,
            ScreenInstruction::ScrollToBottom(..) => ScreenContext::ScrollToBottom,
            ScreenInstruction::ScrollToTop(..) => ScreenContext::ScrollToTop,
            ScreenInstruction::ScrollToPreviousPrompt(..) => ScreenContext::ScrollToPreviousPrompt,
            ScreenInstruction::ScrollToNextPrompt(..) => ScreenContext::ScrollToNextPrompt,
            ScreenInstruction::SelectCommandAtScrollPosition(..) => {
                ScreenContext::SelectCommandAtScrollPosition
            },
            ScreenInstruction::CopyLastCommandOutput(..) => ScreenContext::CopyLastCommandOutput,
            ScreenInstruction::ClearCommandOutputFlash(..) => {
                ScreenContext::ClearCommandOutputFlash
            },
            ScreenInstruction::PageScrollUp(..) => ScreenContext::PageScrollUp,
            ScreenInstruction::PageScrollDown(..) => ScreenContext::PageScrollDown,
            ScreenInstruction::HalfPageScrollUp(..) => ScreenContext::HalfPageScrollUp,
            ScreenInstruction::HalfPageScrollDown(..) => ScreenContext::HalfPageScrollDown,
            ScreenInstruction::ClearScroll(..) => ScreenContext::ClearScroll,
            ScreenInstruction::CloseFocusedPane(..) => ScreenContext::CloseFocusedPane,
            ScreenInstruction::ToggleActiveTerminalFullscreen(..) => {
                ScreenContext::ToggleActiveTerminalFullscreen
            },
            ScreenInstruction::ToggleActiveTerminalNoUiFullscreen(..) => {
                ScreenContext::ToggleActiveTerminalNoUiFullscreen
            },
            ScreenInstruction::TogglePaneFrames(..) => ScreenContext::TogglePaneFrames,
            ScreenInstruction::SetPaneFrameStyle(..) => ScreenContext::SetPaneFrameStyle,
            ScreenInstruction::ClosePane(..) => ScreenContext::ClosePane,
            ScreenInstruction::HoldPane(..) => ScreenContext::HoldPane,
            ScreenInstruction::UpdatePaneName(..) => ScreenContext::UpdatePaneName,
            ScreenInstruction::UndoRenamePane(..) => ScreenContext::UndoRenamePane,
            ScreenInstruction::NewTab(..) => ScreenContext::NewTab,
            ScreenInstruction::ApplyLayout(..) => ScreenContext::ApplyLayout,
            ScreenInstruction::SwitchTabNext(..) => ScreenContext::SwitchTabNext,
            ScreenInstruction::SwitchTabPrev(..) => ScreenContext::SwitchTabPrev,
            ScreenInstruction::CloseTab(..) => ScreenContext::CloseTab,
            ScreenInstruction::GoToTab(..) => ScreenContext::GoToTab,
            ScreenInstruction::GoToTabName(..) => ScreenContext::GoToTabName,
            ScreenInstruction::UpdateTabName(..) => ScreenContext::UpdateTabName,
            ScreenInstruction::UndoRenameTab(..) => ScreenContext::UndoRenameTab,
            ScreenInstruction::MoveTabLeft(..) => ScreenContext::MoveTabLeft,
            ScreenInstruction::MoveTabRight(..) => ScreenContext::MoveTabRight,
            ScreenInstruction::GoToTabWithId(..) => ScreenContext::GoToTabWithId,
            ScreenInstruction::CloseTabWithId(..) => ScreenContext::CloseTabWithId,
            ScreenInstruction::RenameTabWithId(..) => ScreenContext::RenameTabWithId,
            ScreenInstruction::RecomputeTabSize(..) => ScreenContext::RecomputeTabSize,
            ScreenInstruction::TerminalPixelDimensions(..) => {
                ScreenContext::TerminalPixelDimensions
            },
            ScreenInstruction::TerminalBackgroundColor(..) => {
                ScreenContext::TerminalBackgroundColor
            },
            ScreenInstruction::TerminalForegroundColor(..) => {
                ScreenContext::TerminalForegroundColor
            },
            ScreenInstruction::TerminalColorRegisters(..) => ScreenContext::TerminalColorRegisters,
            ScreenInstruction::SetKittyGraphicsSupport { .. } => {
                ScreenContext::SetKittyGraphicsSupport
            },
            ScreenInstruction::SetKittyZlibSupport { .. } => ScreenContext::SetKittyZlibSupport,
            ScreenInstruction::SetSixelSupport { .. } => ScreenContext::SetSixelSupport,
            ScreenInstruction::ForwardHostQuery { .. } => ScreenContext::ForwardHostQuery,
            ScreenInstruction::ConfirmQuit(..) => ScreenContext::ConfirmQuit,
            ScreenInstruction::SetOnQuit(..) => ScreenContext::SetOnQuit,
            ScreenInstruction::ForwardedReplyFromHost { .. } => {
                ScreenContext::ForwardedReplyFromHost
            },
            ScreenInstruction::HostTerminalThemeChanged(..) => {
                ScreenContext::HostTerminalThemeChanged
            },
            ScreenInstruction::SetDarkTheme(..) => ScreenContext::SetDarkTheme,
            ScreenInstruction::SetLightTheme(..) => ScreenContext::SetLightTheme,
            ScreenInstruction::ToggleTheme(..) => ScreenContext::ToggleTheme,
            ScreenInstruction::ChangeMode(..) => ScreenContext::ChangeMode,
            ScreenInstruction::ChangeModeForAllClients(..) => {
                ScreenContext::ChangeModeForAllClients
            },
            ScreenInstruction::ToggleActiveSyncTab(..) => ScreenContext::ToggleActiveSyncTab,
            ScreenInstruction::ScrollUpAt(..) => ScreenContext::ScrollUpAt,
            ScreenInstruction::ScrollDownAt(..) => ScreenContext::ScrollDownAt,
            ScreenInstruction::MouseEvent(..) => ScreenContext::MouseEvent,
            ScreenInstruction::Copy(..) => ScreenContext::Copy,
            ScreenInstruction::ToggleTab(..) => ScreenContext::ToggleTab,
            ScreenInstruction::AddClient(..) => ScreenContext::AddClient,
            ScreenInstruction::RemoveClient(..) => ScreenContext::RemoveClient,
            ScreenInstruction::UpdateSearch(..) => ScreenContext::UpdateSearch,
            ScreenInstruction::SearchDown(..) => ScreenContext::SearchDown,
            ScreenInstruction::SearchUp(..) => ScreenContext::SearchUp,
            ScreenInstruction::SearchToggleCaseSensitivity(..) => {
                ScreenContext::SearchToggleCaseSensitivity
            },
            ScreenInstruction::SearchToggleWholeWord(..) => ScreenContext::SearchToggleWholeWord,
            ScreenInstruction::SearchToggleWrap(..) => ScreenContext::SearchToggleWrap,
            ScreenInstruction::AddRedPaneFrameColorOverride(..) => {
                ScreenContext::AddRedPaneFrameColorOverride
            },
            ScreenInstruction::ClearPaneFrameColorOverride(..) => {
                ScreenContext::ClearPaneFrameColorOverride
            },
            ScreenInstruction::SetTabBellFlash(..) => ScreenContext::SetTabBellFlash,
            ScreenInstruction::HostTerminalFocusChanged(..) => {
                ScreenContext::HostTerminalFocusChanged
            },
            ScreenInstruction::SetClientHostTerminalEnv(..) => {
                ScreenContext::SetClientHostTerminalEnv
            },
            ScreenInstruction::OverrideLayout(..) => ScreenContext::OverrideLayout,
            ScreenInstruction::OverrideLayoutComplete(..) => ScreenContext::OverrideLayoutComplete,
            ScreenInstruction::QueryTabNames(..) => ScreenContext::QueryTabNames,
            ScreenInstruction::FocusPaneWithId(..) => ScreenContext::FocusPaneWithId,
            ScreenInstruction::RenamePane(..) => ScreenContext::RenamePane,
            ScreenInstruction::RenameActivePane(..) => ScreenContext::RenameActivePane,
            ScreenInstruction::RenameTab(..) => ScreenContext::RenameTab,
            ScreenInstruction::BreakPane(..) => ScreenContext::BreakPane,
            ScreenInstruction::BreakPaneRight(..) => ScreenContext::BreakPaneRight,
            ScreenInstruction::BreakPaneLeft(..) => ScreenContext::BreakPaneLeft,
            ScreenInstruction::ReplacePane(..) => ScreenContext::ReplacePane,
            ScreenInstruction::SerializeLayoutForResurrection => {
                ScreenContext::SerializeLayoutForResurrection
            },
            ScreenInstruction::RenameSession(..) => ScreenContext::RenameSession,
            ScreenInstruction::UpdateSessionNameDraft(..) => ScreenContext::UpdateSessionNameDraft,
            ScreenInstruction::UndoRenameSession(..) => ScreenContext::UndoRenameSession,
            ScreenInstruction::ListClientsMetadata(..) => ScreenContext::ListClientsMetadata,
            ScreenInstruction::ListPanes { .. } => ScreenContext::ListPanes,
            ScreenInstruction::ListTabs { .. } => ScreenContext::ListTabs,
            ScreenInstruction::GetCurrentTabInfo { .. } => ScreenContext::GetCurrentTabInfo,
            ScreenInstruction::Reconfigure { .. } => ScreenContext::Reconfigure,
            ScreenInstruction::WriteToPaneId(..) => ScreenContext::WriteToPaneId,
            ScreenInstruction::Paste(..) => ScreenContext::Paste,
            ScreenInstruction::SetPaneColor(..) => ScreenContext::SetPaneColor,
            ScreenInstruction::TogglePaneBorderless(..) => ScreenContext::TogglePaneBorderless,
            ScreenInstruction::SetPaneBorderless(..) => ScreenContext::SetPaneBorderless,
            ScreenInstruction::SetPaneBorderStyle(..) => ScreenContext::SetPaneBorderStyle,
            ScreenInstruction::AddHighlightPaneFrameColorOverride(..) => {
                ScreenContext::AddHighlightPaneFrameColorOverride
            },
            ScreenInstruction::SetMouseSelectionSupport(..) => {
                ScreenContext::SetMouseSelectionSupport
            },
            ScreenInstruction::StartRenamePaneWithPaneId(..) => {
                ScreenContext::StartRenamePaneWithPaneId
            },
            ScreenInstruction::StartRenameTabWithTabId(..) => {
                ScreenContext::StartRenameTabWithTabId
            },
            ScreenInstruction::WaitForPaneExit(..) => ScreenContext::WaitForPaneExit,
            ScreenInstruction::SetGraphemeClusters(..) => ScreenContext::SetGraphemeClusters,
            ScreenInstruction::UpdateMousebinds(..) => ScreenContext::UpdateMousebinds,
            // Pane-targeting CLI variants
            ScreenInstruction::ScrollUpWithPaneId(..) => ScreenContext::ScrollUpWithPaneId,
            ScreenInstruction::ScrollDownWithPaneId(..) => ScreenContext::ScrollDownWithPaneId,
            ScreenInstruction::ScrollToTopWithPaneId(..) => ScreenContext::ScrollToTopWithPaneId,
            ScreenInstruction::ScrollToBottomWithPaneId(..) => {
                ScreenContext::ScrollToBottomWithPaneId
            },
            ScreenInstruction::PageScrollUpWithPaneId(..) => ScreenContext::PageScrollUpWithPaneId,
            ScreenInstruction::PageScrollDownWithPaneId(..) => {
                ScreenContext::PageScrollDownWithPaneId
            },
            ScreenInstruction::HalfPageScrollUpWithPaneId(..) => {
                ScreenContext::HalfPageScrollUpWithPaneId
            },
            ScreenInstruction::HalfPageScrollDownWithPaneId(..) => {
                ScreenContext::HalfPageScrollDownWithPaneId
            },
            ScreenInstruction::ResizeWithPaneId(..) => ScreenContext::ResizeWithPaneId,
            ScreenInstruction::MovePaneWithPaneIdCli(..) => ScreenContext::MovePaneWithPaneIdCli,
            ScreenInstruction::MovePaneBackwardsWithPaneId(..) => {
                ScreenContext::MovePaneBackwardsWithPaneId
            },
            ScreenInstruction::ClearScreenWithPaneId(..) => ScreenContext::ClearScreenWithPaneId,
            ScreenInstruction::EditScrollbackWithPaneId(..) => {
                ScreenContext::EditScrollbackWithPaneId
            },
            ScreenInstruction::ToggleFullscreenWithPaneId(..) => {
                ScreenContext::ToggleFullscreenWithPaneId
            },
            ScreenInstruction::ToggleNoUiFullscreenWithPaneId(..) => {
                ScreenContext::ToggleNoUiFullscreenWithPaneId
            },
            ScreenInstruction::CloseFocusWithPaneId(..) => ScreenContext::CloseFocusWithPaneId,
            ScreenInstruction::RenamePaneWithPaneId(..) => ScreenContext::RenamePaneWithPaneId,
            ScreenInstruction::UndoRenamePaneWithPaneId(..) => {
                ScreenContext::UndoRenamePaneWithPaneId
            },
            // Tab-targeting CLI variants
            ScreenInstruction::UndoRenameTabWithTabId(..) => ScreenContext::UndoRenameTabWithTabId,
            ScreenInstruction::ToggleActiveSyncTabWithTabId(..) => {
                ScreenContext::ToggleActiveSyncTabWithTabId
            },
            ScreenInstruction::MoveTabWithTabId(..) => ScreenContext::MoveTabWithTabId,
            ScreenInstruction::MoveTabToPosition(..) => ScreenContext::MoveTabToPosition,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct CopyOptions {
    pub command: Option<String>,
    pub clipboard: Clipboard,
    pub copy_on_select: bool,
}

impl CopyOptions {
    pub(crate) fn new(
        copy_command: Option<String>,
        copy_clipboard: Clipboard,
        copy_on_select: bool,
    ) -> Self {
        Self {
            command: copy_command,
            clipboard: copy_clipboard,
            copy_on_select,
        }
    }

    #[cfg(test)]
    pub(crate) fn default() -> Self {
        Self {
            command: None,
            clipboard: Clipboard::default(),
            copy_on_select: true,
        }
    }
}

// We use this to delay rendering when a new tab opens so that we make sure all plugins
// (representing portions of the UI) have been fully loaded before the tab is first rendered (with
// a sensible timeout of 100ms)
/// A [`Screen`] holds multiple [`Tab`]s, each one holding multiple [`panes`](crate::client::panes).
/// It only directly controls which tab is active, delegating the rest to the individual `Tab`.

pub(crate) struct Screen {
    /// A Bus for sending and receiving messages with the other threads.
    pub bus: Bus<ScreenInstruction>,
    /// An optional maximal amount of panes allowed per [`Tab`] in this [`Screen`] instance.
    max_panes: Option<usize>,
    /// A map between this [`Screen`]'s tabs and their ID/key.
    tabs: BTreeMap<usize, Tab>,
    last_single_pane_tab_names: HashMap<usize, Option<String>>,
    tab_bar_enabled: bool,
    last_tab_bars: HashMap<ClientId, crate::ui::tab_bar::TabBarState>,
    pixel_dimensions: PixelDimensions,
    character_cell_size: Rc<RefCell<Option<SizeInPixels>>>,
    sixel_image_store: Rc<RefCell<SixelImageStore>>,
    kitty_image_store: Rc<RefCell<KittyImageStore>>,
    kitty_host_capabilities: Rc<RefCell<HashMap<ClientId, KittyHostCapability>>>,
    kitty_local_media: Rc<RefCell<HashMap<ClientId, bool>>>,
    sixel_host_capabilities: Rc<RefCell<HashMap<ClientId, bool>>>,
    client_kitty_host_state: Rc<RefCell<HashMap<ClientId, HostKittyState>>>,
    pending_client_vte_instructions: HashMap<ClientId, Vec<String>>,
    terminal_emulator_colors: Rc<RefCell<Palette>>,
    terminal_emulator_color_codes: Rc<RefCell<HashMap<usize, String>>>,
    connected_clients: Rc<RefCell<HashSet<ClientId>>>,
    client_display_slots: Rc<RefCell<HashMap<ClientId, usize>>>,
    recently_disconnected_clients: VecDeque<ClientId>,
    /// The indices of this [`Screen`]'s active [`Tab`]s.
    active_tab_ids: BTreeMap<ClientId, usize>,
    client_sizes: HashMap<ClientId, Size>,
    global_last_active_tab_id: usize,
    tab_history: BTreeMap<ClientId, Vec<usize>>,
    pane_history: BTreeMap<ClientId, Vec<PaneId>>,
    mode_info: BTreeMap<ClientId, ModeInfo>,
    default_mode_info: ModeInfo, // TODO: restructure ModeInfo to prevent this duplication
    default_keybinds: SharedKeybinds,
    client_keybinds: BTreeMap<ClientId, SharedKeybinds>,
    default_mousebinds: Arc<Mousebinds>,
    configured_default_shell: Option<PathBuf>,
    client_mousebinds: HashMap<ClientId, Arc<Mousebinds>>,
    last_client_input: HashMap<ClientId, std::time::Instant>,
    rename_pane_targets: HashMap<ClientId, PaneId>,
    rename_tab_targets: HashMap<ClientId, usize>,
    session_rename_drafts: HashMap<ClientId, String>,
    style: Style,
    pane_frame_style: PaneFrameStyle,
    session_serialization: bool,
    serialize_pane_viewport: bool,
    scrollback_lines_to_serialize: Option<usize>,
    session_is_mirrored: bool,
    copy_options: CopyOptions,
    debug: bool,
    session_name: String,
    /// Stable session id (socket/pipe filename), decoupled from `session_name`.
    session_id: String,
    peer_sessions_cache: BTreeMap<String, SessionInfo>, // String is the session name, can
    // also be this session
    resurrectable_sessions_cache: BTreeMap<String, Duration>, // String is the session name,
    // duration is its creation time
    default_layout: Box<Layout>,
    default_shell: PathBuf,
    styled_underlines: bool,
    osc8_hyperlinks: bool,
    arrow_fonts: bool,
    #[cfg_attr(test, allow(dead_code))]
    layout_dir: Option<PathBuf>,
    #[cfg_attr(test, allow(dead_code))]
    default_layout_name: Option<String>,
    explicitly_disable_kitty_keyboard_protocol: bool,
    support_kitty_graphics_protocol: bool,
    default_editor: Option<PathBuf>,
    osc133_command_selection: bool,
    word_separators: String,
    mouse_scroll_resize: bool,
    scroll_mode_sync: bool,
    visual_bell: bool,
    focus_follows_mouse: bool,
    mouse_click_through: bool,
    cached_layouts: Vec<LayoutInfo>,
    cached_layout_errors: Vec<LayoutWithError>,
    grapheme_clusters: bool,
    pub(crate) on_quit: zellij_utils::input::options::OnQuit,
    pending_selectable_panes: HashMap<PaneId, bool>,
    next_forward_token: u32,
    pending_forwarded_queries: HashMap<u32, PendingForwardEntry>,
    forward_queue: VecDeque<PendingForward>,
    forward_in_flight_token: Option<u32>,
    pending_clipboard_forwards: HashMap<u32, PendingForwardEntry>,
    clipboard_forward_queue: VecDeque<PendingForward>,
    clipboard_forward_in_flight_token: Option<u32>,
    paste_buffer_read_enabled: bool,
    dimmed_clients: HashSet<ClientId>,
    host_terminal_theme_mode: Option<HostTerminalThemeMode>,
    last_host_reported_theme_mode: Option<HostTerminalThemeMode>,
    theme_policy: ThemePolicy,
    configured_explicit_theme_hue: Option<ThemeHue>,
    host_theme_dark_styling: Option<Styling>,
    host_theme_light_styling: Option<Styling>,
    pane_output_activity: HashMap<PaneId, Instant>,
    pane_ids_never_created: BTreeSet<PaneId>,
    pane_not_created_reasons: HashMap<PaneId, PaneNotCreatedReason>,
    client_host_focused: HashMap<ClientId, bool>,
    client_host_terminal_env: HashMap<ClientId, BTreeMap<String, String>>,
    last_forwarded_osc7: HashMap<ClientId, Option<String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ThemePolicy {
    Auto,
    Pinned(HostTerminalThemeMode),
}

/// A pending forward waiting to be dispatched once the current in-flight
/// forward's barrier reply (or timeout) arrives.
#[derive(Debug, Clone)]
struct PendingForward {
    token: u32,
    pane_id: PaneId,
    query: crate::host_query::HostQuery,
}

/// A forward currently in flight (dispatched to the client, waiting
/// for a reply). Retains the `HostQuery` classification so we can
/// fall back to cache-synthesized replies when the live reply is
/// empty (no client attached, client-side timeout, etc.) without
/// re-parsing byte strings.
#[derive(Debug, Clone)]
struct PendingForwardEntry {
    pane_id: PaneId,
    query: crate::host_query::HostQuery,
}

/// Reserved sentinel token for Zellij's own startup batch of host
/// queries (pixel dims, bg/fg, sync-output, palette registers). The
/// existing fire-and-forget startup plumbing is unchanged today; the
/// sentinel exists so a future migration can route the startup batch
/// through the same forwarded-query mechanism as per-pane queries
/// while keeping its replies routable to `Screen`'s cached state
/// rather than to a pane's pty. Reserved value 0 is excluded from
/// `next_forward_token` allocation by the wrap-skip in
/// `forward_host_query`.
const STARTUP_SENTINEL_TOKEN: u32 = 0;

/// Server-side deadline for a forwarded host query. If no
/// `ForwardedReplyFromHost` arrives within this window, the server
/// synthesizes an empty reply for itself so the in-flight slot
/// releases and queued forwards continue to drain.
///
/// This recovers the worst-case where the connected client doesn't
/// understand `ServerToClientMsg::ForwardQueryToHost` (an old client
/// against a new server) — without it the slot would deadlock and
/// every app-issued host query would hang. The window is generous
/// relative to the 500 ms client-side deadline so a well-behaved new
/// client always replies first; only the old-client and
/// network-pathological cases ever see this fire.
const SERVER_FORWARD_TIMEOUT_MS: u64 = 1000;

const SERVER_CLIPBOARD_FORWARD_TIMEOUT_MS: u64 = 35_000;

const RECENTLY_DISCONNECTED_CLIENTS_LIMIT: usize = 256;

pub(crate) const ECHO_WINDOW: Duration = Duration::from_millis(50);

pub(crate) fn answers_typed_input(last_input: Option<Instant>, now: Instant) -> bool {
    match last_input {
        Some(last_input) => now.saturating_duration_since(last_input) <= ECHO_WINDOW,
        None => false,
    }
}

#[derive(Debug, Default)]
pub(crate) struct TypedInput {
    last_input: HashMap<u32, Instant>,
}

impl TypedInput {
    pub fn record(&mut self, terminal_id: u32, now: Instant) {
        self.last_input.insert(terminal_id, now);
    }

    pub fn forget(&mut self, terminal_id: u32) {
        self.last_input.remove(&terminal_id);
    }

    pub fn output_answers_input(&mut self, terminal_id: u32, now: Instant) -> bool {
        answers_typed_input(self.last_input.remove(&terminal_id), now)
    }
}

#[cfg(test)]
mod typed_input_tests {
    use super::*;

    #[test]
    fn output_within_the_echo_window_answers_typed_input() {
        let typed_at = Instant::now();
        assert!(answers_typed_input(
            Some(typed_at),
            typed_at + ECHO_WINDOW - Duration::from_millis(1)
        ));
    }

    #[test]
    fn output_after_the_echo_window_does_not_answer_typed_input() {
        let typed_at = Instant::now();
        assert!(!answers_typed_input(
            Some(typed_at),
            typed_at + ECHO_WINDOW + Duration::from_millis(1)
        ));
    }

    #[test]
    fn output_without_typed_input_does_not_answer_it() {
        assert!(!answers_typed_input(None, Instant::now()));
    }

    #[test]
    fn only_the_first_output_after_a_keystroke_answers_it() {
        let typed_at = Instant::now();
        let mut typed_input = TypedInput::default();
        typed_input.record(7, typed_at);
        let now = typed_at + Duration::from_millis(1);
        assert!(typed_input.output_answers_input(7, now));
        assert!(!typed_input.output_answers_input(7, now));
    }

    #[test]
    fn a_keystroke_only_counts_for_the_terminal_it_was_written_to() {
        let typed_at = Instant::now();
        let mut typed_input = TypedInput::default();
        typed_input.record(7, typed_at);
        let now = typed_at + Duration::from_millis(1);
        assert!(!typed_input.output_answers_input(8, now));
        assert!(typed_input.output_answers_input(7, now));
    }

    #[test]
    fn a_forgotten_terminal_no_longer_answers_typed_input() {
        let typed_at = Instant::now();
        let mut typed_input = TypedInput::default();
        typed_input.record(7, typed_at);
        typed_input.forget(7);
        assert!(!typed_input.output_answers_input(7, typed_at));
    }
}

impl Screen {
    /// Creates and returns a new [`Screen`].
    pub fn new(
        bus: Bus<ScreenInstruction>,
        client_attributes: &ClientAttributes,
        max_panes: Option<usize>,
        mut mode_info: ModeInfo,
        pane_frame_style: PaneFrameStyle,
        session_is_mirrored: bool,
        copy_options: CopyOptions,
        debug: bool,
        default_layout: Box<Layout>,
        default_layout_name: Option<String>,
        default_shell: PathBuf,
        session_serialization: bool,
        serialize_pane_viewport: bool,
        scrollback_lines_to_serialize: Option<usize>,
        styled_underlines: bool,
        osc8_hyperlinks: bool,
        arrow_fonts: bool,
        layout_dir: Option<PathBuf>,
        explicitly_disable_kitty_keyboard_protocol: bool,
        support_kitty_graphics_protocol: bool,
        default_editor: Option<PathBuf>,
        osc133_command_selection: bool,
        word_separators: String,
        mouse_scroll_resize: bool,
        scroll_mode_sync: bool,
        visual_bell: bool,
        focus_follows_mouse: bool,
        mouse_click_through: bool,
        session_id: String,
    ) -> Self {
        let session_name = mode_info.session_name.clone().unwrap_or_default();
        let session_info = SessionInfo::new(session_name.clone());
        let mut peer_sessions_cache = BTreeMap::new();
        let resurrectable_sessions_cache = BTreeMap::new();
        peer_sessions_cache.insert(session_name.clone(), session_info);
        Screen {
            bus,
            max_panes,
            pixel_dimensions: Default::default(),
            character_cell_size: Rc::new(RefCell::new(None)),
            sixel_image_store: Rc::new(RefCell::new(SixelImageStore::default())),
            kitty_image_store: Rc::new(RefCell::new(KittyImageStore::default())),
            kitty_host_capabilities: Rc::new(RefCell::new(HashMap::new())),
            kitty_local_media: Rc::new(RefCell::new(HashMap::new())),
            sixel_host_capabilities: Rc::new(RefCell::new(HashMap::new())),
            client_kitty_host_state: Rc::new(RefCell::new(HashMap::new())),
            pending_client_vte_instructions: HashMap::new(),
            style: client_attributes.style,
            connected_clients: Rc::new(RefCell::new(HashSet::new())),
            client_display_slots: Rc::new(RefCell::new(HashMap::new())),
            recently_disconnected_clients: VecDeque::new(),
            active_tab_ids: BTreeMap::new(),
            client_sizes: HashMap::new(),
            global_last_active_tab_id: 0,
            tabs: BTreeMap::new(),
            last_single_pane_tab_names: HashMap::new(),
            tab_bar_enabled: true,
            last_tab_bars: HashMap::new(),
            terminal_emulator_colors: Rc::new(RefCell::new(Palette::default())),
            terminal_emulator_color_codes: Rc::new(RefCell::new(HashMap::new())),
            tab_history: BTreeMap::new(),
            pane_history: BTreeMap::new(),
            mode_info: BTreeMap::new(),
            default_keybinds: Arc::new(std::mem::take(&mut mode_info.keybinds)),
            client_keybinds: BTreeMap::new(),
            configured_default_shell: None,
            default_mousebinds: zellij_utils::input::config::default_config()
                .mousebinds
                .clone(),
            client_mousebinds: HashMap::new(),
            last_client_input: HashMap::new(),
            rename_pane_targets: HashMap::new(),
            rename_tab_targets: HashMap::new(),
            session_rename_drafts: HashMap::new(),
            default_mode_info: mode_info,
            pane_frame_style,
            session_is_mirrored,
            copy_options,
            debug,
            session_name,
            session_id,
            peer_sessions_cache,
            default_layout,
            default_layout_name,
            default_shell,
            session_serialization,
            serialize_pane_viewport,
            scrollback_lines_to_serialize,
            styled_underlines,
            osc8_hyperlinks,
            arrow_fonts,
            resurrectable_sessions_cache,
            layout_dir,
            explicitly_disable_kitty_keyboard_protocol,
            support_kitty_graphics_protocol,
            default_editor,
            osc133_command_selection,
            word_separators,
            mouse_scroll_resize,
            scroll_mode_sync,
            visual_bell,
            focus_follows_mouse,
            mouse_click_through,
            cached_layouts: vec![],
            cached_layout_errors: vec![],
            grapheme_clusters: false,
            on_quit: Default::default(),
            pending_selectable_panes: HashMap::new(),
            next_forward_token: 1, // 0 is reserved as the startup sentinel
            pending_forwarded_queries: HashMap::new(),
            forward_queue: VecDeque::new(),
            forward_in_flight_token: None,
            pending_clipboard_forwards: HashMap::new(),
            clipboard_forward_queue: VecDeque::new(),
            clipboard_forward_in_flight_token: None,
            paste_buffer_read_enabled: false,
            dimmed_clients: HashSet::new(),
            host_terminal_theme_mode: None,
            last_host_reported_theme_mode: None,
            theme_policy: ThemePolicy::Auto,
            configured_explicit_theme_hue: None,
            host_theme_dark_styling: None,
            host_theme_light_styling: None,
            pane_output_activity: HashMap::new(),
            pane_ids_never_created: BTreeSet::new(),
            pane_not_created_reasons: HashMap::new(),
            client_host_focused: HashMap::new(),
            client_host_terminal_env: HashMap::new(),
            last_forwarded_osc7: HashMap::new(),
        }
    }

    fn client_location(&self, client_id: ClientId) -> Option<String> {
        let empty = BTreeMap::new();
        zellij_utils::input::cli_assets::client_location(
            self.client_host_terminal_env
                .get(&client_id)
                .unwrap_or(&empty),
        )
    }

    fn get_new_tab_id(&self) -> usize {
        if let Some(id) = self.tabs.keys().last() {
            *id + 1
        } else {
            0
        }
    }

    /// Gets a tab by its stable ID (BTreeMap key).
    ///
    /// Use this when you have a tab ID from active_tab_ids, tab_history, or tab.id.
    fn get_tab_by_id(&self, id: usize) -> Option<&Tab> {
        self.tabs.get(&id)
    }

    /// Gets a mutable tab by its stable ID (BTreeMap key).
    fn get_tab_by_id_mut(&mut self, id: usize) -> Option<&mut Tab> {
        self.tabs.get_mut(&id)
    }

    /// Gets a mutable tab by its display position (0-based).
    fn get_tab_by_position_mut(&mut self, position: usize) -> Option<&mut Tab> {
        self.tabs.values_mut().find(|t| t.position == position)
    }

    /// Gets the display position of the tab with the given ID.
    ///
    /// Use this to convert ID → position for user-facing operations.
    fn get_tab_position_by_id(&self, id: usize) -> Option<usize> {
        self.tabs.get(&id).map(|t| t.position)
    }

    fn move_clients_from_closed_tab(
        &mut self,
        client_ids_and_mode_infos: Vec<(ClientId, ModeInfo)>,
    ) -> Result<()> {
        let err_context = || "failed to move clients from closed tab".to_string();

        if self.tabs.is_empty() {
            Err::<(), _>(anyhow!(
                "No tabs left, cannot move clients: {:?} from closed tab",
                client_ids_and_mode_infos
            ))
            .with_context(err_context)
            .non_fatal();

            return Ok(());
        }
        let first_tab_index = *self
            .tabs
            .keys()
            .next()
            .context("screen contained no tabs")
            .with_context(err_context)?;
        let mut arriving_client_ids: HashMap<usize, Vec<ClientId>> = HashMap::new();
        for (client_id, client_mode_info) in client_ids_and_mode_infos {
            let client_tab_history = self.tab_history.entry(client_id).or_insert_with(Vec::new);
            if let Some(client_previous_tab) = client_tab_history.pop() {
                if let Some(client_active_tab) = self.tabs.get_mut(&client_previous_tab) {
                    self.active_tab_ids.insert(client_id, client_previous_tab);
                    client_active_tab
                        .add_client(client_id, Some(client_mode_info))
                        .with_context(err_context)?;
                    arriving_client_ids
                        .entry(client_previous_tab)
                        .or_default()
                        .push(client_id);
                    continue;
                }
            }
            self.active_tab_ids.insert(client_id, first_tab_index);
            self.tabs
                .get_mut(&first_tab_index)
                .with_context(err_context)?
                .add_client(client_id, Some(client_mode_info))
                .with_context(err_context)?;
            arriving_client_ids
                .entry(first_tab_index)
                .or_default()
                .push(client_id);
        }
        let destinations_overflowed_by_arriving_clients: HashSet<usize> = arriving_client_ids
            .iter()
            .filter(|(destination_tab_id, client_ids)| {
                self.clients_are_larger_than_tab(**destination_tab_id, client_ids)
            })
            .map(|(destination_tab_id, _client_ids)| *destination_tab_id)
            .collect();
        for destination_tab_id in arriving_client_ids.keys() {
            if let Some(destination_tab) = self.tabs.get_mut(destination_tab_id) {
                destination_tab
                    .update_input_modes()
                    .with_context(err_context)?;
                if destinations_overflowed_by_arriving_clients.contains(destination_tab_id) {
                    destination_tab.set_should_clear_display_before_rendering();
                }
            }
        }
        Ok(())
    }

    fn move_suppressed_panes_from_closed_tab(
        &mut self,
        suppressed_panes: SuppressedPanes,
    ) -> Result<()> {
        // TODO: this is not entirely accurate, these also sometimes contain a pane who's
        // scrollback is being edited - in this case we need to close it or to move it to the
        // appropriate tab
        let err_context = || "Failed to move suppressed panes from closed tab";
        let first_tab_index = *self
            .tabs
            .keys()
            .next()
            .context("screen contains no tabs")
            .with_context(err_context)?;
        self.tabs
            .get_mut(&first_tab_index)
            .with_context(err_context)?
            .add_suppressed_panes(suppressed_panes);
        Ok(())
    }

    fn move_clients_between_tabs(
        &mut self,
        source_tab_index: usize,
        destination_tab_index: usize,
        update_mode_infos: bool,
        clients_to_move: Option<Vec<ClientId>>,
    ) -> Result<()> {
        let err_context = || {
            format!(
                "failed to move clients from tab {source_tab_index} to tab {destination_tab_index}"
            )
        };

        // None ==> move all clients
        let drained_clients = self
            .get_indexed_tab_mut(source_tab_index)
            .map(|t| t.drain_connected_clients(clients_to_move));

        if let Some(client_mode_info_in_source_tab) = drained_clients {
            let arriving_client_ids: Vec<ClientId> = client_mode_info_in_source_tab
                .iter()
                .map(|(client_id, _mode_info)| *client_id)
                .collect();
            let arriving_clients_overflow_destination =
                self.clients_are_larger_than_tab(destination_tab_index, &arriving_client_ids);
            let destination_tab = self
                .get_indexed_tab_mut(destination_tab_index)
                .context("failed to get destination tab by index")
                .with_context(err_context)?;
            destination_tab
                .add_multiple_clients(client_mode_info_in_source_tab)
                .with_context(err_context)?;
            if update_mode_infos {
                destination_tab
                    .update_input_modes()
                    .with_context(err_context)?;
            }
            destination_tab.set_force_render();
            if arriving_clients_overflow_destination {
                destination_tab.set_should_clear_display_before_rendering();
            }
            destination_tab.visible(true).with_context(err_context)?;
        }
        Ok(())
    }

    fn update_client_tab_focus(&mut self, client_id: ClientId, new_tab_index: usize) {
        match self.active_tab_ids.get(&client_id).copied() {
            Some(old_tab_index) if old_tab_index != new_tab_index => {},
            None => {},
            _ => {},
        }
        match self.active_tab_ids.remove(&client_id) {
            Some(old_active_index) => {
                self.active_tab_ids.insert(client_id, new_tab_index);
                let client_tab_history = self.tab_history.entry(client_id).or_insert_with(Vec::new);
                client_tab_history.retain(|&e| e != new_tab_index);
                client_tab_history.push(old_active_index);
            },
            None => {
                self.active_tab_ids.insert(client_id, new_tab_index);
            },
        }
        self.clear_bell_for_focused_pane(client_id);
    }

    /// A helper function to switch to a new tab at specified position.
    fn switch_active_tab(
        &mut self,
        new_tab_pos: usize,
        should_change_pane_focus: Option<Direction>,
        update_mode_infos: bool,
        client_id: ClientId,
    ) -> Result<()> {
        let err_context = || {
            format!(
            "Failed to switch to active tab at position {new_tab_pos} for client id: {client_id:?}"
        )
        };

        if let Some(new_tab) = self.tabs.values().find(|t| t.position == new_tab_pos) {
            match self.get_active_tab(client_id) {
                Ok(current_tab) => {
                    // If new active tab is same as the current one, do nothing.
                    if current_tab.position == new_tab_pos {
                        return Ok(());
                    }

                    let current_tab_index = current_tab.id;
                    let new_tab_index = new_tab.id;
                    let affected_client_ids: Vec<ClientId> = if self.session_is_mirrored {
                        self.connected_clients.borrow().iter().copied().collect()
                    } else {
                        vec![client_id]
                    };
                    let old_focused_panes: Vec<(ClientId, Option<PaneId>)> = affected_client_ids
                        .iter()
                        .map(|c| (*c, self.get_active_pane_id(c)))
                        .collect();
                    if self.session_is_mirrored {
                        self.move_clients_between_tabs(
                            current_tab_index,
                            new_tab_index,
                            update_mode_infos,
                            None,
                        )
                        .with_context(err_context)?;
                        let all_connected_clients: Vec<ClientId> =
                            self.connected_clients.borrow().iter().copied().collect();
                        for client_id in all_connected_clients {
                            self.update_client_tab_focus(client_id, new_tab_index);
                            match (
                                should_change_pane_focus,
                                self.get_indexed_tab_mut(new_tab_index),
                            ) {
                                (Some(direction), Some(new_tab)) => {
                                    new_tab.focus_pane_on_edge(direction, client_id);
                                },
                                _ => {},
                            }
                        }
                    } else {
                        self.move_clients_between_tabs(
                            current_tab_index,
                            new_tab_index,
                            update_mode_infos,
                            Some(vec![client_id]),
                        )
                        .with_context(err_context)?;
                        match (
                            should_change_pane_focus,
                            self.get_indexed_tab_mut(new_tab_index),
                        ) {
                            (Some(direction), Some(new_tab)) => {
                                new_tab.focus_pane_on_edge(direction, client_id);
                            },
                            _ => {},
                        }
                        self.update_client_tab_focus(client_id, new_tab_index);
                    }

                    if let Some(current_tab) = self.get_indexed_tab_mut(current_tab_index) {
                        if current_tab.has_no_connected_clients() {
                            current_tab.visible(false).with_context(err_context)?;
                        }
                    } else {
                        Err::<(), _>(anyhow!("Tab index {:?} not found", current_tab_index))
                            .with_context(err_context)
                            .non_fatal();
                    }

                    // Clear tab bell notification for the newly active tab
                    if let Some(new_tab) = self.tabs.get_mut(&new_tab_index) {
                        let tab_id = new_tab.id;
                        new_tab.clear_tab_bell_notification();
                        let _ = self
                            .bus
                            .senders
                            .send_to_background_jobs(BackgroundJob::StopFlashTabBell(tab_id));
                    }

                    self.recompute_tab_size(current_tab_index)
                        .with_context(err_context)?;
                    self.recompute_tab_size(new_tab_index)
                        .with_context(err_context)?;

                    self.log_and_report_session_state()
                        .with_context(err_context)?;
                    for (affected_client_id, _old_pane_id) in old_focused_panes {
                        let _ = self.sync_scroll_mode_on_focus(affected_client_id);
                    }
                    return self.render().with_context(err_context);
                },
                Err(err) => Err::<(), _>(err).with_context(err_context).non_fatal(),
            }
        }
        Ok(())
    }

    /// A helper function to switch to a new tab with specified name. Return true if tab [name] has
    /// been created, else false.
    fn switch_active_tab_name(&mut self, name: String, client_id: ClientId) -> Result<bool> {
        match self.tabs.values().find(|t| t.name == name) {
            Some(new_tab) => {
                self.switch_active_tab(new_tab.position, None, true, client_id)?;
                Ok(true)
            },
            None => Ok(false),
        }
    }

    /// Sets this [`Screen`]'s active [`Tab`] to the next tab.
    pub fn switch_tab_next(
        &mut self,
        should_change_pane_focus: Option<Direction>,
        update_mode_infos: bool,
        client_id: ClientId,
    ) -> Result<()> {
        let err_context = || format!("failed to switch to next tab for client {client_id}");

        let client_id = if self.get_active_tab(client_id).is_ok() {
            Some(client_id)
        } else {
            self.get_first_client_id()
        };

        if let Some(client_id) = client_id {
            match self.get_active_tab(client_id) {
                Ok(active_tab) => {
                    let active_tab_pos = active_tab.position;
                    let new_tab_pos = (active_tab_pos + 1) % self.tabs.len();
                    return self.switch_active_tab(
                        new_tab_pos,
                        should_change_pane_focus,
                        update_mode_infos,
                        client_id,
                    );
                },
                Err(err) => Err::<(), _>(err).with_context(err_context).non_fatal(),
            }
        }
        Ok(())
    }

    /// Sets this [`Screen`]'s active [`Tab`] to the previous tab.
    pub fn switch_tab_prev(
        &mut self,
        should_change_pane_focus: Option<Direction>,
        update_mode_infos: bool,
        client_id: ClientId,
    ) -> Result<()> {
        let err_context = || format!("failed to switch to previous tab for client {client_id}");

        let client_id = if self.get_active_tab(client_id).is_ok() {
            Some(client_id)
        } else {
            self.get_first_client_id()
        };

        if let Some(client_id) = client_id {
            match self.get_active_tab(client_id) {
                Ok(active_tab) => {
                    let active_tab_pos = active_tab.position;
                    let new_tab_pos = if active_tab_pos == 0 {
                        self.tabs.len() - 1
                    } else {
                        active_tab_pos - 1
                    };

                    return self.switch_active_tab(
                        new_tab_pos,
                        should_change_pane_focus,
                        update_mode_infos,
                        client_id,
                    );
                },
                Err(err) => Err::<(), _>(err).with_context(err_context).non_fatal(),
            }
        }
        Ok(())
    }

    pub fn go_to_tab(&mut self, tab_index: usize, client_id: ClientId) -> Result<()> {
        self.switch_active_tab(tab_index.saturating_sub(1), None, true, client_id)
    }

    pub fn go_to_tab_name(&mut self, name: String, client_id: ClientId) -> Result<bool> {
        self.switch_active_tab_name(name, client_id)
    }

    fn close_tab_by_id(&mut self, tab_id: usize) -> Result<()> {
        let err_context = || format!("failed to close tab at index {tab_id:?}");

        let mut tab_to_close = self.tabs.remove(&tab_id).with_context(err_context)?;
        let mut pane_ids = tab_to_close.get_all_pane_ids();

        // here we extract the suppressed panes (these are background panes that don't care which
        // tab they are in, and in the future we should probably make them global to screen rather
        // than to each tab) and move them to another tab if there is one
        let suppressed_panes = tab_to_close.extract_suppressed_panes();
        for suppressed_pane_id in suppressed_panes.keys() {
            pane_ids.retain(|p| p != suppressed_pane_id);
        }

        // below we don't check the result of sending the CloseTab instruction to the pty thread
        // because this might be happening when the app is closing, at which point the pty thread
        // has already closed and this would result in an error
        self.bus
            .senders
            .send_to_pty(PtyInstruction::CloseTab(pane_ids))
            .with_context(err_context)?;
        if self.tabs.is_empty() {
            self.active_tab_ids.clear();
            self.bus
                .senders
                .send_to_server(ServerInstruction::Render(None))
                .with_context(err_context)
        } else {
            let client_mode_infos_in_closed_tab = tab_to_close.drain_connected_clients(None);
            self.move_clients_from_closed_tab(client_mode_infos_in_closed_tab)
                .with_context(err_context)?;
            self.move_suppressed_panes_from_closed_tab(suppressed_panes)
                .with_context(err_context)?;
            let visible_tab_indices: HashSet<usize> =
                self.active_tab_ids.values().copied().collect();
            for t in self.tabs.values_mut() {
                if visible_tab_indices.contains(&t.id) {
                    t.set_force_render();
                    t.visible(true).with_context(err_context)?;
                }
                if t.position > tab_to_close.position {
                    t.position -= 1;
                }
            }
            for tab_id in visible_tab_indices {
                self.recompute_tab_size(tab_id).with_context(err_context)?;
            }
            self.log_and_report_session_state()
                .with_context(err_context)?;
            self.render().with_context(err_context)
        }
    }

    // Closes the client_id's focused tab
    pub fn close_tab(&mut self, client_id: ClientId) -> Result<()> {
        let err_context = || format!("failed to close tab for client {client_id:?}");

        let client_id = if self.get_active_tab(client_id).is_ok() {
            Some(client_id)
        } else {
            self.get_first_client_id()
        };

        match client_id {
            Some(client_id) => {
                let active_tab_index = *self
                    .active_tab_ids
                    .get(&client_id)
                    .with_context(err_context)?;
                self.close_tab_by_id(active_tab_index)
                    .with_context(err_context)
            },
            None => Ok(()),
        }
    }

    pub fn set_client_size(&mut self, client_id: ClientId, size: Size) {
        self.client_sizes.insert(client_id, size);
    }

    /// The part of a client's terminal that tabs may use: everything but the tab bar row.
    fn tab_area(&self, size: Size) -> Size {
        if self.tab_bar_enabled && size.rows > 1 {
            Size {
                rows: size.rows - 1,
                cols: size.cols,
            }
        } else {
            size
        }
    }

    fn render_tab_bars(&mut self, output: &mut Output) {
        if !self.tab_bar_enabled {
            return;
        }
        let mut tabs: Vec<&Tab> = self.tabs.values().collect();
        tabs.sort_by_key(|tab| tab.position);
        let client_ids: Vec<ClientId> = self.active_tab_ids.keys().copied().collect();
        for client_id in client_ids {
            let Some(active_tab_id) = self.active_tab_ids.get(&client_id).copied() else {
                continue;
            };
            let Some(client_size) = self.client_sizes.get(&client_id).copied() else {
                continue;
            };
            let Some(row) = self.tabs.get(&active_tab_id).map(|tab| tab.size.rows) else {
                continue;
            };
            if row >= client_size.rows {
                continue;
            }
            let state = crate::ui::tab_bar::TabBarState {
                session_name: self.session_name.clone(),
                mode: self
                    .mode_info
                    .get(&client_id)
                    .unwrap_or(&self.default_mode_info)
                    .mode,
                tabs: tabs
                    .iter()
                    .map(|tab| crate::ui::tab_bar::TabBarTab {
                        name: if tab.name.is_empty() {
                            format!("Tab #{}", tab.position + 1)
                        } else {
                            tab.name.clone()
                        },
                        active: tab.id == active_tab_id,
                        fullscreen: tab.is_fullscreen_active(),
                        sync: tab.is_sync_panes_active(),
                        bell: tab.tab_has_pending_bell && tab.id != active_tab_id,
                    })
                    .collect(),
                cols: client_size.cols,
            };
            let changed = self.last_tab_bars.get(&client_id) != Some(&state);
            if !changed && !output.is_dirty() {
                continue;
            }
            let characters = crate::ui::tab_bar::render_tab_bar(&state, &self.style);
            let chunk = crate::output::CharacterChunk::new(characters, 0, row);
            output
                .add_character_chunks_to_client(client_id, vec![chunk])
                .non_fatal();
            self.last_tab_bars.insert(client_id, state);
        }
    }

    fn size_for_client(&self, client_id: Option<ClientId>) -> Size {
        let size = client_id
            .and_then(|client_id| self.client_sizes.get(&client_id).copied())
            .or_else(|| {
                self.get_first_client_id()
                    .and_then(|client_id| self.client_sizes.get(&client_id).copied())
            })
            .or_else(|| self.client_sizes.values().next().copied())
            .unwrap_or_default();
        self.tab_area(size)
    }

    fn clients_are_larger_than_tab(&self, tab_id: usize, client_ids: &[ClientId]) -> bool {
        let Some(tab_size) = self.tabs.get(&tab_id).map(|tab| tab.size) else {
            return false;
        };
        client_ids.iter().any(|client_id| {
            self.client_sizes
                .get(client_id)
                .map(|client_size| {
                    let client_size = self.tab_area(*client_size);
                    client_size.rows > tab_size.rows || client_size.cols > tab_size.cols
                })
                .unwrap_or(false)
        })
    }

    pub fn recompute_tab_size(&mut self, tab_id: usize) -> Result<()> {
        let err_context = || format!("failed to recompute size for tab {tab_id}");

        let mut rows: Vec<usize> = Vec::new();
        let mut cols: Vec<usize> = Vec::new();
        let fit_disabled_clients: Vec<ClientId> = Vec::new();
        for (client_id, active_tab) in self.active_tab_ids.iter() {
            if *active_tab == tab_id {
                if let Some(size) = self.client_sizes.get(client_id) {
                    let size = self.tab_area(*size);
                    rows.push(size.rows);
                    cols.push(size.cols);
                }
            }
        }
        for client_id in fit_disabled_clients {
            if let Some(reference) = self.reference_size_for_client(client_id) {
                rows.push(reference.rows);
                cols.push(reference.cols);
            }
        }
        if rows.is_empty() || cols.is_empty() {
            return Ok(());
        }
        rows.sort_unstable();
        cols.sort_unstable();
        let new_size = Size {
            rows: rows[0],
            cols: cols[0],
        };
        if let Some(tab) = self.tabs.get_mut(&tab_id) {
            if tab.size != new_size {
                tab.resize_whole_tab(new_size).with_context(err_context)?;
                tab.set_force_render();
            }
        }
        Ok(())
    }

    // Only clients viewing the same tab are relevant: fullscreen and tab sizing are per-tab, so a
    // client on another tab is neither disturbed by nor a useful size reference for this one.
    fn shares_tab_with(&self, client_id: ClientId, other_id: ClientId) -> bool {
        if other_id == client_id {
            return false;
        }
        match (
            self.active_tab_ids.get(&client_id),
            self.active_tab_ids.get(&other_id),
        ) {
            (Some(tab_id), Some(other_tab_id)) => tab_id == other_tab_id,
            _ => false,
        }
    }

    fn reference_size_for_client(&self, client_id: ClientId) -> Option<Size> {
        let connected = self.connected_clients.borrow();
        connected
            .iter()
            .filter(|other_id| self.shares_tab_with(client_id, **other_id))
            .filter_map(|other_id| self.client_sizes.get(other_id).copied())
            .max_by_key(|size| size.rows * size.cols)
    }

    pub fn update_pixel_dimensions(
        &mut self,
        client_id: ClientId,
        pixel_dimensions: PixelDimensions,
    ) -> bool {
        let previous_character_cell_size = *self.character_cell_size.borrow();
        self.pixel_dimensions.merge(pixel_dimensions);
        if let Some(character_cell_size) = self.pixel_dimensions.character_cell_size {
            *self.character_cell_size.borrow_mut() = Some(character_cell_size);
        } else if let Some(text_area_size) = self.pixel_dimensions.text_area_size {
            let Some(client_size) = self.client_sizes.get(&client_id).copied() else {
                return false;
            };
            if client_size.rows == 0 || client_size.cols == 0 {
                return false;
            }
            let character_cell_size = SizeInPixels {
                height: text_area_size.height / client_size.rows,
                width: text_area_size.width / client_size.cols,
            };
            *self.character_cell_size.borrow_mut() = Some(character_cell_size);
        }
        *self.character_cell_size.borrow() != previous_character_cell_size
    }

    pub fn resize_pty_all_panes(&mut self) -> Result<()> {
        for tab in self.tabs.values_mut() {
            tab.resize_pty_all_panes()
                .context("failed to re-apply pty sizes")?;
        }
        Ok(())
    }

    pub fn update_grapheme_clusters(&mut self, grapheme_clusters: bool) {
        self.grapheme_clusters = grapheme_clusters;
        for tab in self.tabs.values_mut() {
            tab.update_grapheme_clusters(grapheme_clusters);
        }
    }

    pub fn update_kitty_graphics_support(
        &mut self,
        client_id: ClientId,
        supported: bool,
        local_media: bool,
    ) {
        let supported = supported && self.support_kitty_graphics_protocol;
        self.kitty_host_capabilities
            .borrow_mut()
            .entry(client_id)
            .or_default()
            .graphics = supported;
        self.kitty_local_media
            .borrow_mut()
            .insert(client_id, supported && local_media);
        self.push_kitty_host_support_to_tabs();
    }

    pub fn update_kitty_zlib_support(&mut self, client_id: ClientId, supported: bool) {
        if let Some(capability) = self
            .kitty_host_capabilities
            .borrow_mut()
            .get_mut(&client_id)
        {
            capability.zlib = supported;
        }
    }

    fn release_kitty_host_state(&mut self, client_id: ClientId) {
        if let Some(mut state) = self.client_kitty_host_state.borrow_mut().remove(&client_id) {
            state.release_media();
        }
    }

    fn kitty_host_support_aggregate(&self) -> Option<KittyHostSupport> {
        if !self.support_kitty_graphics_protocol {
            return Some(KittyHostSupport::ProtocolDisabled);
        }
        let capabilities = self.kitty_host_capabilities.borrow();
        if capabilities.is_empty() {
            None
        } else {
            Some(KittyHostSupport::from_host_capability(
                capabilities.values().any(|capability| capability.graphics),
            ))
        }
    }

    fn push_kitty_host_support_to_tabs(&mut self) {
        if let Some(aggregate) = self.kitty_host_support_aggregate() {
            for tab in self.tabs.values_mut() {
                tab.update_kitty_host_support(aggregate);
            }
        }
    }

    pub fn queue_vte_instruction_for_clients(
        &mut self,
        client_ids: Vec<ClientId>,
        vte_instruction: String,
    ) {
        for client_id in client_ids {
            self.pending_client_vte_instructions
                .entry(client_id)
                .or_default()
                .push(vte_instruction.clone());
        }
    }

    pub fn update_sixel_support(&mut self, client_id: ClientId, supported: bool) {
        self.sixel_host_capabilities
            .borrow_mut()
            .insert(client_id, supported);
        self.push_sixel_host_support_to_tabs();
    }

    fn sixel_host_support_aggregate(&self) -> Option<bool> {
        let capabilities = self.sixel_host_capabilities.borrow();
        if capabilities.is_empty() {
            None
        } else {
            Some(capabilities.values().any(|supported| *supported))
        }
    }

    fn push_sixel_host_support_to_tabs(&mut self) {
        if let Some(aggregate) = self.sixel_host_support_aggregate() {
            for tab in self.tabs.values_mut() {
                tab.update_sixel_host_support(aggregate);
            }
        }
    }

    pub fn update_terminal_background_color(&mut self, background_color_instruction: String) {
        if let Some(AnsiCode::RgbCode((r, g, b))) =
            xparse_color(background_color_instruction.as_bytes())
        {
            let bg_palette_color = PaletteColor::Rgb((r, g, b));
            self.terminal_emulator_colors.borrow_mut().bg = bg_palette_color;
        }
    }

    pub fn update_terminal_foreground_color(&mut self, foreground_color_instruction: String) {
        if let Some(AnsiCode::RgbCode((r, g, b))) =
            xparse_color(foreground_color_instruction.as_bytes())
        {
            let fg_palette_color = PaletteColor::Rgb((r, g, b));
            self.terminal_emulator_colors.borrow_mut().fg = fg_palette_color;
        }
    }

    pub fn update_terminal_color_registers(&mut self, color_registers: Vec<(usize, String)>) {
        let mut terminal_emulator_color_codes = self.terminal_emulator_color_codes.borrow_mut();
        for (color_register, color_sequence) in color_registers {
            terminal_emulator_color_codes.insert(color_register, color_sequence);
        }
    }

    /// Enqueue a whitelisted host-terminal query from pane `pane_id`.
    /// Queries are serialized globally: at most one is in flight to the
    /// client at a time; the rest wait in `forward_queue`. Returns the
    /// allocated token so callers (tests) can observe it if useful.
    pub fn forward_host_query(
        &mut self,
        pane_id: PaneId,
        query: crate::host_query::HostQuery,
    ) -> u32 {
        // ColorPaletteMode is answered locally — Zellij already knows
        // the host's mode from its own startup query and from
        // unsolicited DSR 997 updates. Skip the entire forwarding
        // machinery (no token, no in-flight slot, no host round-trip)
        // and write the reply straight to the originating pane's pty.
        if let crate::host_query::HostQuery::ColorPaletteMode = query {
            self.answer_color_palette_mode_query_locally(pane_id);
            return STARTUP_SENTINEL_TOKEN; // sentinel: no real forward happened
        }
        if let crate::host_query::HostQuery::ClipboardContent { .. } = query {
            if !self.paste_buffer_read_enabled {
                let _ = self.resume_pane_after_forward(pane_id, Vec::new());
                return STARTUP_SENTINEL_TOKEN;
            }
            return self.enqueue_clipboard_forward(pane_id, query);
        }
        let token = self.next_forward_token;
        // Skip over the reserved sentinel (0) on wrap; allocate a fresh
        // u32 for every forward.
        self.next_forward_token = self.next_forward_token.wrapping_add(1);
        if self.next_forward_token == STARTUP_SENTINEL_TOKEN {
            self.next_forward_token = 1;
        }
        if self.forward_in_flight_token.is_some() {
            self.forward_queue.push_back(PendingForward {
                token,
                pane_id,
                query,
            });
        } else {
            self.dispatch_forward(token, pane_id, query);
        }
        token
    }

    fn enqueue_clipboard_forward(
        &mut self,
        pane_id: PaneId,
        query: crate::host_query::HostQuery,
    ) -> u32 {
        let token = self.next_forward_token;
        self.next_forward_token = self.next_forward_token.wrapping_add(1);
        if self.next_forward_token == STARTUP_SENTINEL_TOKEN {
            self.next_forward_token = 1;
        }
        if self.clipboard_forward_in_flight_token.is_some() {
            self.clipboard_forward_queue.push_back(PendingForward {
                token,
                pane_id,
                query,
            });
        } else {
            self.dispatch_clipboard_forward(token, pane_id, query);
        }
        token
    }

    fn dispatch_clipboard_forward(
        &mut self,
        token: u32,
        pane_id: PaneId,
        query: crate::host_query::HostQuery,
    ) {
        let query_bytes = query.to_query_bytes();
        self.pending_clipboard_forwards
            .insert(token, PendingForwardEntry { pane_id, query });
        self.clipboard_forward_in_flight_token = Some(token);
        let _ = self
            .bus
            .senders
            .send_to_server(ServerInstruction::ForwardQueryToHost(
                token,
                query_bytes,
                true,
            ));
        let senders = self.bus.senders.clone();
        crate::global_async_runtime::get_tokio_runtime().spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(
                SERVER_CLIPBOARD_FORWARD_TIMEOUT_MS,
            ))
            .await;
            let _ = senders.send_to_screen(ScreenInstruction::ForwardedReplyFromHost {
                token,
                reply_bytes: Vec::new(),
            });
        });
    }

    fn handle_clipboard_reply(&mut self, token: u32, reply_bytes: Vec<u8>) -> Result<()> {
        if let Some(PendingForwardEntry { pane_id, query }) =
            self.pending_clipboard_forwards.remove(&token)
        {
            let payload = if reply_bytes.is_empty() {
                query.empty_reply_bytes()
            } else {
                reply_bytes
            };
            self.resume_pane_after_forward(pane_id, payload)?;
        }
        self.clipboard_forward_in_flight_token = None;
        while let Some(next) = self.clipboard_forward_queue.pop_front() {
            if !self.pane_exists(&next.pane_id) {
                continue;
            }
            self.dispatch_clipboard_forward(next.token, next.pane_id, next.query);
            break;
        }
        Ok(())
    }

    fn pane_exists(&self, pane_id: &PaneId) -> bool {
        self.tabs.values().any(|tab| tab.has_pane_with_pid(pane_id))
    }

    fn answer_color_palette_mode_query_locally(&mut self, pane_id: PaneId) {
        let code: u8 = match self.effective_host_terminal_theme_mode() {
            HostTerminalThemeMode::Dark => 1,
            HostTerminalThemeMode::Light => 2,
        };
        let reply = format!("\u{1b}[?997;{}n", code).into_bytes();
        // Route via Tab so the reply lands on the pane in the correct
        // stream position and any PTY input the app emitted while
        // waiting is replayed.
        let _ = self.resume_pane_after_forward(pane_id, reply);
    }

    fn effective_host_terminal_theme_mode(&self) -> HostTerminalThemeMode {
        self.host_terminal_theme_mode.unwrap_or_else(|| {
            match detect_theme_hue(self.style.colors.text_unselected.background) {
                ThemeHue::Dark => HostTerminalThemeMode::Dark,
                ThemeHue::Light => HostTerminalThemeMode::Light,
            }
        })
    }

    /// Dispatch a forward to the client and mark the slot as in-flight.
    /// Spawns a one-shot timeout task on the global tokio runtime that
    /// synthesizes an empty reply for `token` after
    /// `SERVER_FORWARD_TIMEOUT_MS`. The handler's token-equality guard
    /// makes the timeout a no-op if a real reply arrived first, so no
    /// explicit cancellation is needed.
    fn dispatch_forward(
        &mut self,
        token: u32,
        pane_id: PaneId,
        query: crate::host_query::HostQuery,
    ) {
        let query_bytes = query.to_query_bytes();
        self.pending_forwarded_queries
            .insert(token, PendingForwardEntry { pane_id, query });
        self.forward_in_flight_token = Some(token);
        let _ = self
            .bus
            .senders
            .send_to_server(ServerInstruction::ForwardQueryToHost(
                token,
                query_bytes,
                false,
            ));
        let senders = self.bus.senders.clone();
        crate::global_async_runtime::get_tokio_runtime().spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(SERVER_FORWARD_TIMEOUT_MS)).await;
            let _ = senders.send_to_screen(ScreenInstruction::ForwardedReplyFromHost {
                token,
                reply_bytes: Vec::new(),
            });
        });
    }

    /// Handle a host-reply observed by the client for token `token`.
    /// Writes the bytes to the originating pane's pty (if still present)
    /// and releases the in-flight slot so the next queued forward can
    /// dispatch.
    ///
    /// An empty `reply_bytes` is treated as "nobody answered" — either
    /// because no client was attached to forward the query, or the
    /// chosen client's host timed out. In that case we try to answer
    /// from Zellij's cached view of the host (pixel dims, bg/fg,
    /// palette) so the pane still gets a well-formed reply instead of
    /// zero bytes. If the cache has nothing relevant either, the pane
    /// receives an empty write and the app decides what to do.
    pub fn handle_forwarded_reply_from_host(
        &mut self,
        token: u32,
        reply_bytes: Vec<u8>,
    ) -> Result<()> {
        if self.clipboard_forward_in_flight_token == Some(token) {
            return self.handle_clipboard_reply(token, reply_bytes);
        }
        if self.pending_clipboard_forwards.contains_key(&token) {
            log::debug!(
                "Dropping stale clipboard reply (token={}, len={} bytes)",
                token,
                reply_bytes.len(),
            );
            return Ok(());
        }
        // Stale-reply guard. Both the real `ForwardedReplyFromHost`
        // path and the server-side timeout path land here. If a real
        // reply landed first (releasing the slot AND dispatching the
        // next queued forward), the late timeout's empty reply for the
        // already-cleared token must be a no-op — releasing the slot
        // again would clobber the new in-flight forward. The same
        // logic also rejects duplicate replies and replies for tokens
        // belonging to a previously-closed pane.
        if self.forward_in_flight_token != Some(token) {
            log::debug!(
                "Dropping stale forwarded reply (token={}, in-flight={:?}, len={} bytes)",
                token,
                self.forward_in_flight_token,
                reply_bytes.len(),
            );
            return Ok(());
        }
        if let Some(entry) = self.pending_forwarded_queries.remove(&token) {
            let PendingForwardEntry { pane_id, query } = entry;
            match pane_id {
                PaneId::Terminal(_) => {
                    let payload = if reply_bytes.is_empty() {
                        self.synthesize_cached_reply(&query)
                    } else {
                        reply_bytes
                    };
                    // Route via Tab so the reply lands on the pane in
                    // the correct stream position and any PTY input
                    // the app emitted while waiting is replayed.
                    self.resume_pane_after_forward(pane_id, payload)?;
                },
            }
        }
        // Release the slot and dispatch the next queued forward, if any.
        self.forward_in_flight_token = None;
        if let Some(next) = self.forward_queue.pop_front() {
            self.dispatch_forward(next.token, next.pane_id, next.query);
        }
        Ok(())
    }

    /// Deliver a forwarded reply (or cache-fallback synthesis, or a
    /// locally-answered query payload) to the originating pane via
    /// the owning Tab. The Tab handler writes the bytes to PTY and
    /// then re-feeds any PTY input that was buffered while the pane
    /// was forward-paused, preserving query/reply ordering.
    pub fn resume_pane_after_forward(
        &mut self,
        pane_id: PaneId,
        reply_bytes: Vec<u8>,
    ) -> Result<()> {
        let terminal_id = match pane_id {
            PaneId::Terminal(id) => id,
        };
        let mut found = false;
        for tab in self.tabs.values_mut() {
            if tab.has_pane_with_pid(&pane_id) {
                tab.resume_pane_after_forward(terminal_id, reply_bytes.clone())
                    .non_fatal();
                found = true;
                break;
            }
        }
        if !found {
            // No tab owns the pane — the pane was closed between the
            // forward dispatch and the reply arrival. The terminal id
            // is probably defunct; the write goes to the PTY writer
            // anyway because an empty payload is the canonical "host
            // declined" reply some apps rely on, and a non-empty
            // payload may still be deliverable until the pty drains.
            let _ = self
                .bus
                .senders
                .send_to_pty_writer(PtyWriteInstruction::Write(reply_bytes, terminal_id, None));
            log::debug!(
                "ResumePaneAfterForward: pane {:?} not in any tab, fell back to direct PTY write",
                pane_id
            );
        }
        Ok(())
    }

    fn detach_client(&self, client_id: ClientId) {
        let _ = self
            .bus
            .senders
            .send_to_server(ServerInstruction::DetachSession(vec![client_id], None));
    }

    fn quit_client(&self, client_id: ClientId) {
        let _ = self
            .bus
            .senders
            .send_to_server(ServerInstruction::ClientExit(client_id, None));
    }

    /// Write the session metadata and its resurrection layout to disk right away, from the pty
    /// thread (so it happens before an exit that is queued after it).
    fn save_session_to_disk(&mut self, completion_tx: Option<NotificationEnd>) -> Result<()> {
        let err_context = || "Failed to save session";

        self.update_active_pane_ids();
        let pane_manifest = self.generate_and_report_pane_state()?;
        let tab_infos = self.generate_and_report_tab_state()?;

        #[cfg(not(test))]
        let (available_layouts, _layout_errors) =
            Layout::list_available_layouts(self.layout_dir.clone(), &self.default_layout_name);
        #[cfg(test)]
        let available_layouts = vec![];

        let creation_time = {
            // The socket is named by the stable session id, not the display name.
            let sock_path = zellij_utils::consts::session_id_socket_path(&self.session_id);
            std::fs::metadata(&sock_path)
                .ok()
                .and_then(|f| f.created().ok().or_else(|| f.modified().ok()))
                .and_then(|d| d.elapsed().ok())
                .map(|d| Duration::from_secs(d.as_secs()))
                .unwrap_or_default()
        };
        let session_info = SessionInfo {
            name: self.session_name.clone(),
            tabs: tab_infos,
            panes: pane_manifest,
            connected_clients: self.active_tab_ids.keys().len(),
            is_current_session: true,
            available_layouts,
            tab_history: self.tab_history.clone(),
            pane_history: self
                .pane_history
                .iter()
                .map(|(k, v)| (*k, v.iter().map(|v| (*v).into()).collect()))
                .collect(),
            creation_time,
        };

        let session_layout_metadata = if self.session_serialization {
            self.get_layout_metadata(Some(self.default_shell.clone()), None)
        } else {
            // Create empty metadata if serialization is disabled
            SessionLayoutMetadata::new(self.default_layout.clone())
        };

        self.bus
            .senders
            .send_to_pty(PtyInstruction::SaveSessionToDisk {
                session_name: self.session_name.clone(),
                session_info,
                session_layout_metadata,
                completion_tx,
            })
            .with_context(err_context)?;
        Ok(())
    }

    fn end_session(&mut self) {
        if self.session_serialization {
            self.save_session_to_disk(None).non_fatal();
        }
        let _ = self
            .bus
            .senders
            .send_to_server(ServerInstruction::KillSession);
    }

    pub fn confirm_quit(&mut self, client_id: ClientId) {
        use zellij_utils::input::options::OnQuit;
        if self.get_active_tab(client_id).is_err() {
            self.quit_client(client_id);
            return;
        }
        match self.on_quit {
            OnQuit::AskQuit | OnQuit::Quit => self.end_session(),
            OnQuit::AskDetach | OnQuit::Detach => self.detach_client(client_id),
        }
    }

    fn set_client_dimmed(&mut self, client_id: ClientId, dimmed: bool) {
        let changed = if dimmed {
            self.dimmed_clients.insert(client_id)
        } else {
            self.dimmed_clients.remove(&client_id)
        };
        let ascend_keys: Vec<KeyWithModifier> = vec![];
        let ascend_keys_changed = self
            .mode_info
            .get(&client_id)
            .map(|mode_info| mode_info.nested_ascend_keys != ascend_keys)
            .unwrap_or_else(|| !ascend_keys.is_empty());
        if !changed && !ascend_keys_changed {
            return;
        }
        self.ensure_client_keybinds(client_id);
        let mode_info = self
            .mode_info
            .entry(client_id)
            .or_insert_with(|| self.default_mode_info.clone());
        mode_info.session_dimmed = if dimmed { Some(true) } else { None };
        mode_info.nested_ascend_keys = ascend_keys;
        let mode_info = mode_info.clone();
        for tab in self.tabs.values_mut() {
            tab.change_mode_info(mode_info.clone(), client_id);
            tab.mark_active_pane_for_rerender(client_id);
            tab.set_client_dimmed(client_id, dimmed);
        }
        for tab in self.tabs.values_mut() {
            let _ = tab.update_input_modes();
        }
        let _ = self.render();
    }

    fn base_input_mode(&self) -> InputMode {
        self.default_mode_info.base_mode.unwrap_or_default()
    }

    /// Build a reply for `query` from whatever host state Zellij has
    /// cached, or an empty `Vec` if nothing relevant is cached. The
    /// classification happened at intercept time (Grid produces a
    /// [`HostQuery`]), so this method is pure structural dispatch —
    /// no re-parsing of bytes.
    fn synthesize_cached_reply(&self, query: &crate::host_query::HostQuery) -> Vec<u8> {
        use crate::host_query::HostQuery;
        match query {
            HostQuery::TextAreaPixelSize => self
                .pixel_dimensions
                .text_area_size
                .map(|dims| format!("\x1b[4;{};{}t", dims.height, dims.width).into_bytes())
                .unwrap_or_default(),
            HostQuery::CharacterCellPixelSize => self
                .pixel_dimensions
                .character_cell_size
                .map(|dims| format!("\x1b[6;{};{}t", dims.height, dims.width).into_bytes())
                .unwrap_or_default(),
            HostQuery::DefaultForeground { terminator }
            | HostQuery::DefaultBackground { terminator } => {
                let palette = self.terminal_emulator_colors.borrow();
                let (channel, color) = if matches!(query, HostQuery::DefaultForeground { .. }) {
                    (10u32, palette.fg)
                } else {
                    (11u32, palette.bg)
                };
                if let PaletteColor::Rgb((r, g, b)) = color {
                    let mut out = format!(
                        "\x1b]{};rgb:{:04x}/{:04x}/{:04x}",
                        channel,
                        (r as u16) * 0x0101,
                        (g as u16) * 0x0101,
                        (b as u16) * 0x0101,
                    )
                    .into_bytes();
                    out.extend_from_slice(terminator.as_bytes());
                    out
                } else {
                    Vec::new()
                }
            },
            HostQuery::PaletteRegister { index, terminator } => {
                let codes = self.terminal_emulator_color_codes.borrow();
                if let Some(color) = codes.get(&(*index as usize)) {
                    let mut out = format!("\x1b]4;{};{}", index, color).into_bytes();
                    out.extend_from_slice(terminator.as_bytes());
                    out
                } else {
                    Vec::new()
                }
            },
            HostQuery::ClipboardContent { .. } => query.empty_reply_bytes(),
            // Should not reach here: ColorPaletteMode short-circuits in
            // `forward_host_query` before any cache-fallback path runs.
            HostQuery::ColorPaletteMode => match self.effective_host_terminal_theme_mode() {
                HostTerminalThemeMode::Dark => b"\x1b[?997;1n".to_vec(),
                HostTerminalThemeMode::Light => b"\x1b[?997;2n".to_vec(),
            },
        }
    }

    pub fn render(&mut self) -> Result<()> {
        // here we schedule the RenderToClients background job which debounces renders every 10ms
        // rather than actually rendering
        //
        // when this job decides to render, it sends back the ScreenInstruction::RenderToClients
        // message, triggering our render_to_clients method which does the actual rendering
        let _ = self
            .bus
            .senders
            .send_to_background_jobs(BackgroundJob::RenderToClients);
        Ok(())
    }

    pub fn render_to_clients(&mut self) -> Result<()> {
        // this method does the actual rendering and is triggered by a debounced BackgroundJob (see
        // the render method for more details)
        let err_context = "failed to render screen";

        let output_was_dirty;
        let has_clients = !self.connected_clients.borrow().is_empty();

        let mut tabs_to_close = vec![];

        if has_clients {
            let mut output = Output::new(
                self.sixel_image_store.clone(),
                self.character_cell_size.clone(),
                self.styled_underlines,
                self.osc8_hyperlinks,
                self.kitty_image_store.clone(),
                self.kitty_host_capabilities.clone(),
                self.kitty_local_media.clone(),
                self.client_kitty_host_state.clone(),
                self.sixel_host_capabilities.clone(),
            );

            for (tab_index, tab) in &mut self.tabs {
                if tab.has_selectable_tiled_panes() {
                    // Pass None for normal client rendering
                    tab.render(&mut output, None)
                        .context(err_context)
                        .non_fatal();
                } else if !tab.is_pending() {
                    tabs_to_close.push(*tab_index);
                }
            }
            self.render_tab_bars(&mut output);

            for (client_id, vte_instructions) in self.pending_client_vte_instructions.drain() {
                for vte_instruction in vte_instructions {
                    output.add_post_vte_instruction_to_multiple_clients(
                        std::iter::once(client_id),
                        &vte_instruction,
                    );
                }
            }

            output_was_dirty = output.is_dirty();

            if let Some(deadline) = output.synchronized_render_deadline {
                let _ = self
                    .bus
                    .senders
                    .send_to_background_jobs(BackgroundJob::RenderToClientsAt(deadline));
            }

            let mut bell_state_changed = false;
            let mut has_bell = false;

            if self.visual_bell {
                let mut panes_to_flash: Vec<PaneId> = vec![];
                let mut tabs_to_flash: Vec<usize> = vec![];

                let active_tab_ids_snapshot: Vec<usize> =
                    self.active_tab_ids.values().copied().collect();

                for tab in self.tabs.values_mut() {
                    let is_active = active_tab_ids_snapshot.contains(&tab.id);
                    let (new_panes, tab_newly_set) =
                        tab.check_and_handle_bell_notifications(is_active);
                    if !new_panes.is_empty() {
                        panes_to_flash.extend(new_panes);
                        bell_state_changed = true;
                    }
                    if tab_newly_set {
                        tabs_to_flash.push(tab.id);
                        bell_state_changed = true;
                    }
                }

                has_bell = !panes_to_flash.is_empty() || !tabs_to_flash.is_empty();
                if !panes_to_flash.is_empty() {
                    let _ = self
                        .bus
                        .senders
                        .send_to_background_jobs(BackgroundJob::FlashPaneBell(panes_to_flash));
                }
                for tab_id in tabs_to_flash {
                    let _ = self
                        .bus
                        .senders
                        .send_to_background_jobs(BackgroundJob::FlashTabBell(tab_id));
                }
            } else {
                // visual_bell disabled: still detect bell for ANSI BEL forwarding only
                for tab in self.tabs.values_mut() {
                    if tab.check_and_consume_bells_without_visual_notification() {
                        has_bell = true;
                    }
                }
            }

            if has_bell {
                output.add_post_vte_instruction_to_multiple_clients(
                    self.active_tab_ids.keys().copied(),
                    "\u{7}", // ANSI BEL
                );
            }

            for (client_id, tab_index) in &self.active_tab_ids {
                if let Some(tab) = self.tabs.get(tab_index) {
                    output.set_kitty_visible_panes(*client_id, tab.kitty_visible_pane_ids());
                }
            }

            let mut has_osc7_update = false;

            // Forward OSC 7 (working directory) for each client's focused pane
            for (&client_id, &tab_index) in &self.active_tab_ids {
                if let Some(tab) = self.tabs.get(&tab_index) {
                    let current_osc7 = tab
                        .get_active_pane(client_id)
                        .and_then(|pane| pane.osc7_payload());
                    let last = self
                        .last_forwarded_osc7
                        .get(&client_id)
                        .and_then(|s| s.as_deref());
                    if current_osc7 != last {
                        if let Some(uri) = current_osc7 {
                            output.add_post_vte_instruction_to_client(
                                client_id,
                                &format!("\x1b]7;{}\x1b\\", uri),
                            );
                            has_osc7_update = true;
                        }
                        self.last_forwarded_osc7
                            .insert(client_id, current_osc7.map(|s| s.to_owned()));
                    }
                }
            }

            if output_was_dirty || has_bell || has_osc7_update {
                let serialized_output = output.serialize().context(err_context)?;
                if !serialized_output.is_empty() {
                    let _ = self
                        .bus
                        .senders
                        .send_to_server(ServerInstruction::Render(Some(serialized_output)))
                        .context(err_context);
                }
            }

            let single_pane_names_changed = self.update_single_pane_tab_names();
            if bell_state_changed || single_pane_names_changed {
                self.log_and_report_session_state()?;
            }
        } else {
            self.pending_client_vte_instructions.clear();
        }

        for tab_index in tabs_to_close {
            self.close_tab_by_id(tab_index)
                .context(err_context)
                .non_fatal();
        }

        Ok(())
    }

    /// Returns a mutable reference to this [`Screen`]'s tabs.
    pub fn get_tabs_mut(&mut self) -> &mut BTreeMap<usize, Tab> {
        &mut self.tabs
    }

    /// Returns an immutable reference to this [`Screen`]'s active [`Tab`].
    pub fn get_active_tab(&self, client_id: ClientId) -> Result<&Tab> {
        match self.active_tab_ids.get(&client_id) {
            Some(tab) => self
                .tabs
                .get(tab)
                .ok_or_else(|| anyhow!("active tab {} does not exist", tab)),
            None => Err(anyhow!("active tab not found for client {:?}", client_id)),
        }
    }

    pub fn get_client_input_mode(&self, client_id: ClientId) -> Option<InputMode> {
        self.get_active_tab(client_id)
            .ok()
            .and_then(|tab| tab.get_client_input_mode(client_id))
    }

    pub fn get_first_client_id(&self) -> Option<ClientId> {
        self.active_tab_ids.keys().next().copied()
    }

    pub fn has_no_client_to_act_for(&self, client_id: ClientId) -> bool {
        self.get_active_tab(client_id).is_err() && self.get_first_client_id().is_none()
    }

    pub fn report_no_client_to_act_for(
        &self,
        client_id: ClientId,
        message: String,
        completion_tx: Option<NotificationEnd>,
    ) {
        log::error!("{}", &message);
        let _ = self.bus.senders.send_to_server(ServerInstruction::LogError(
            vec![message],
            client_id,
            completion_tx,
        ));
    }

    /// Returns an immutable reference to this [`Screen`]'s previous active [`Tab`].
    /// Consumes the last entry in tab history.
    pub fn get_previous_tab(&mut self, client_id: ClientId) -> Result<Option<&Tab>> {
        Ok(
            match self
                .tab_history
                .get_mut(&client_id)
                .with_context(|| {
                    format!("failed to retrieve tab history for client {client_id:?}")
                })?
                .pop()
            {
                Some(tab) => self.tabs.get(&tab),
                None => None,
            },
        )
    }

    /// Returns a mutable reference to this [`Screen`]'s active [`Tab`].
    pub fn get_active_tab_mut(&mut self, client_id: ClientId) -> Result<&mut Tab> {
        match self.active_tab_ids.get(&client_id) {
            Some(tab) => self
                .tabs
                .get_mut(tab)
                .ok_or_else(|| anyhow!("active tab {} does not exist", tab)),
            None => Err(anyhow!("active tab not found for client {:?}", client_id)),
        }
    }

    /// Returns a mutable reference to this [`Screen`]'s indexed [`Tab`].
    pub fn get_indexed_tab_mut(&mut self, tab_index: usize) -> Option<&mut Tab> {
        self.get_tabs_mut().get_mut(&tab_index)
    }

    pub fn host_terminal_focus_changed(&mut self, client_id: ClientId, focused: bool) {
        let was_focused = self.client_host_is_focused(&client_id);
        self.client_host_focused.insert(client_id, focused);
        if was_focused == focused {
            return;
        }
        let Some(pane_id) = self.get_active_pane_id(&client_id) else {
            return;
        };
        if self.pane_is_held_focused_by_another_client(&client_id, pane_id) {
            return;
        }
        if let Ok(tab) = self.get_active_tab_mut(client_id) {
            tab.send_host_focus_event_to_pane(pane_id, focused);
        }
    }

    fn pane_is_held_focused_by_another_client(
        &self,
        client_id: &ClientId,
        pane_id: PaneId,
    ) -> bool {
        self.active_tab_ids
            .keys()
            .filter(|other_client_id| *other_client_id != client_id)
            .any(|other_client_id| {
                self.client_host_is_focused(other_client_id)
                    && self.get_active_pane_id(other_client_id) == Some(pane_id)
            })
    }

    pub(crate) fn client_host_is_focused(&self, client_id: &ClientId) -> bool {
        self.client_host_focused
            .get(client_id)
            .copied()
            .unwrap_or(true)
    }

    pub fn set_client_host_terminal_env(
        &mut self,
        client_id: ClientId,
        host_terminal_env: BTreeMap<String, String>,
    ) {
        self.client_host_terminal_env
            .insert(client_id, host_terminal_env);
        let remote = self.client_location(client_id);
        self.ensure_client_keybinds(client_id);
        let mode_info = self
            .mode_info
            .entry(client_id)
            .or_insert_with(|| self.default_mode_info.clone());
        let updated = if mode_info.remote_client != remote {
            mode_info.remote_client = remote;
            Some(mode_info.clone())
        } else {
            None
        };
        if let Some(mode_info) = updated {
            for tab in self.tabs.values_mut() {
                tab.change_mode_info(mode_info.clone(), client_id);
                let _ = tab.update_input_modes();
            }
        }
    }

    /// Clear bell notification for the currently focused pane of the given client.
    /// Also cancels any running flash jobs if applicable.
    pub fn clear_bell_for_focused_pane(&mut self, client_id: ClientId) {
        let tab_id_and_pane_id: Option<(usize, PaneId)> =
            self.get_active_tab_mut(client_id).ok().and_then(|tab| {
                tab.get_active_pane_id(client_id)
                    .map(|pane_id| (tab.id, pane_id))
            });
        if let Some((tab_id, focused_pane_id)) = tab_id_and_pane_id {
            if let Some(tab) = self.tabs.get_mut(&tab_id) {
                if tab.panes_with_pending_bell.contains(&focused_pane_id) {
                    let tab_had_bell = tab.tab_has_pending_bell;
                    tab.clear_bell_notification_for_pane(focused_pane_id);
                    let tab_bell_now_cleared = tab_had_bell && !tab.tab_has_pending_bell;
                    let _ =
                        self.bus
                            .senders
                            .send_to_background_jobs(BackgroundJob::StopFlashPaneBell(vec![
                                focused_pane_id,
                            ]));
                    if tab_bell_now_cleared {
                        let _ = self
                            .bus
                            .senders
                            .send_to_background_jobs(BackgroundJob::StopFlashTabBell(tab_id));
                    }
                }
            }
        }
    }

    /// Clear bell notification for a specific pane ID in the given client's active tab.
    pub fn clear_bell_for_pane_id(&mut self, pane_id: PaneId, client_id: ClientId) {
        let tab_id: Option<usize> = self.get_active_tab_mut(client_id).ok().map(|tab| tab.id);
        if let Some(tab_id) = tab_id {
            if let Some(tab) = self.tabs.get_mut(&tab_id) {
                if tab.panes_with_pending_bell.contains(&pane_id) {
                    let tab_had_bell = tab.tab_has_pending_bell;
                    tab.clear_bell_notification_for_pane(pane_id);
                    let tab_bell_now_cleared = tab_had_bell && !tab.tab_has_pending_bell;
                    let _ = self
                        .bus
                        .senders
                        .send_to_background_jobs(BackgroundJob::StopFlashPaneBell(vec![pane_id]));
                    if tab_bell_now_cleared {
                        let _ = self
                            .bus
                            .senders
                            .send_to_background_jobs(BackgroundJob::StopFlashTabBell(tab_id));
                    }
                }
            }
        }
    }

    /// Creates a new [`Tab`] in this [`Screen`]
    pub fn new_tab(
        &mut self,
        tab_id: usize,
        tab_name: Option<String>,
        client_id: Option<ClientId>,
    ) -> Result<()> {
        let err_context = || format!("failed to create new tab for client {client_id:?}",);

        let client_id = client_id.map(|client_id| {
            if self.get_active_tab(client_id).is_ok() {
                client_id
            } else if let Some(first_client_id) = self.get_first_client_id() {
                first_client_id
            } else {
                client_id
            }
        });

        let tab_name = tab_name.unwrap_or_else(|| String::new());

        let position = self.tabs.len();
        let tab_size = self.size_for_client(client_id);
        let mut tab = Tab::new(
            tab_id,
            position,
            tab_name,
            tab_size,
            self.character_cell_size.clone(),
            self.sixel_image_store.clone(),
            self.kitty_image_store.clone(),
            self.bus
                .os_input
                .as_ref()
                .with_context(err_context)?
                .clone(),
            self.bus.senders.clone(),
            self.max_panes,
            self.style,
            self.default_mode_info.clone(),
            self.pane_frame_style,
            self.connected_clients.clone(),
            self.client_display_slots.clone(),
            self.session_is_mirrored,
            client_id,
            self.copy_options.clone(),
            self.terminal_emulator_colors.clone(),
            self.terminal_emulator_color_codes.clone(),
            self.default_shell.clone(),
            self.debug,
            self.arrow_fonts,
            self.styled_underlines,
            self.osc8_hyperlinks,
            self.explicitly_disable_kitty_keyboard_protocol,
            self.default_editor.clone(),
            self.mouse_scroll_resize,
            self.focus_follows_mouse,
            self.mouse_click_through,
        );
        for (client_id, mode_info) in &self.mode_info {
            tab.change_mode_info(mode_info.clone(), *client_id);
        }
        for dimmed_client_id in &self.dimmed_clients {
            tab.set_client_dimmed(*dimmed_client_id, true);
        }
        if let Some(aggregate) = self.kitty_host_support_aggregate() {
            tab.update_kitty_host_support(aggregate);
        }
        if let Some(aggregate) = self.sixel_host_support_aggregate() {
            tab.update_sixel_host_support(aggregate);
        }
        tab.update_selection_options(self.osc133_command_selection, self.word_separators.clone());
        tab.update_grapheme_clusters(self.grapheme_clusters);
        self.tabs.insert(tab_id, tab);
        Ok(())
    }
    pub fn apply_layout(
        &mut self,
        layout: TiledPaneLayout,
        new_terminal_ids: Vec<(u32, HoldForCommand)>,
        tab_id: usize,
        should_change_client_focus: bool,
        client_id: ClientId,
        blocking_terminal: Option<(u32, NotificationEnd)>,
    ) -> Result<()> {
        if self.tabs.get(&tab_id).is_none() {
            // TODO: we should prevent this situation with a UI - eg. cannot close tabs with a
            // pending state
            log::error!("Tab with index {tab_id} not found. Cannot apply layout!");
            let blocking_terminal_id = blocking_terminal.as_ref().map(|(id, _)| *id);
            for (terminal_id, _) in new_terminal_ids.iter() {
                if Some(*terminal_id) == blocking_terminal_id {
                    continue;
                }
                self.close_pane_that_was_not_created_without_reporting(
                    PaneId::Terminal(*terminal_id),
                    None,
                    PaneNotCreatedReason::TabNotFound,
                );
            }
            if let Some((blocking_terminal_id, notification_end)) = blocking_terminal {
                self.close_pane_that_was_not_created_without_reporting(
                    PaneId::Terminal(blocking_terminal_id),
                    Some(notification_end),
                    PaneNotCreatedReason::TabNotFound,
                );
            }
            return Ok(());
        }
        let client_id = if self.get_active_tab(client_id).is_ok() {
            client_id
        } else if let Some(first_client_id) = self.get_first_client_id() {
            first_client_id
        } else {
            client_id
        };
        let err_context = || format!("failed to apply layout for tab {tab_id:?}",);

        let affected_client_ids: Vec<ClientId> = if should_change_client_focus {
            if self.session_is_mirrored {
                self.connected_clients.borrow().iter().copied().collect()
            } else {
                vec![client_id]
            }
        } else {
            vec![]
        };
        let mut vacated_tab_ids: Vec<usize> = affected_client_ids
            .iter()
            .filter_map(|affected_client_id| self.active_tab_ids.get(affected_client_id).copied())
            .filter(|vacated_tab_id| *vacated_tab_id != tab_id)
            .collect();
        vacated_tab_ids.sort_unstable();
        vacated_tab_ids.dedup();

        // move the relevant clients out of the current tab and place them in the new one
        let drained_clients = if should_change_client_focus {
            if self.session_is_mirrored {
                let client_mode_infos_in_source_tab = if let Ok(active_tab) =
                    self.get_active_tab_mut(client_id)
                {
                    let client_mode_infos_in_source_tab = active_tab.drain_connected_clients(None);
                    if active_tab.has_no_connected_clients() {
                        active_tab
                            .visible(false)
                            .with_context(err_context)
                            .non_fatal();
                    }
                    Some(client_mode_infos_in_source_tab)
                } else {
                    None
                };
                let all_connected_clients: Vec<ClientId> =
                    self.connected_clients.borrow().iter().copied().collect();
                for client_id in all_connected_clients {
                    self.update_client_tab_focus(client_id, tab_id);
                }
                client_mode_infos_in_source_tab
            } else if let Ok(active_tab) = self.get_active_tab_mut(client_id) {
                let client_mode_info_in_source_tab =
                    active_tab.drain_connected_clients(Some(vec![client_id]));
                if active_tab.has_no_connected_clients() {
                    active_tab
                        .visible(false)
                        .with_context(err_context)
                        .non_fatal();
                }
                self.update_client_tab_focus(client_id, tab_id);
                Some(client_mode_info_in_source_tab)
            } else {
                None
            }
        } else {
            None
        };

        if !self.active_tab_ids.contains_key(&client_id) {
            self.connected_clients.borrow_mut().insert(client_id);
        }

        // apply the layout to the new tab
        self.tabs
            .get_mut(&tab_id)
            .context("couldn't find tab with index {tab_id}")
            .and_then(|tab| {
                tab.apply_layout(layout, new_terminal_ids, client_id, blocking_terminal)?;
                if let Some(drained_clients) = drained_clients {
                    tab.visible(true)?;
                    tab.add_multiple_clients(drained_clients)?;
                }
                tab.update_input_modes()?;
                let tab_size = tab.size;
                tab.resize_whole_tab(tab_size).with_context(err_context)?;
                tab.set_force_render();
                Ok(())
            })
            .with_context(err_context)?;

        let client_has_since_disconnected = self.recently_disconnected_clients.contains(&client_id);
        if !self.active_tab_ids.contains_key(&client_id) && !client_has_since_disconnected {
            self.add_client(client_id).with_context(err_context)?;
        }

        self.recompute_tab_size(tab_id).with_context(err_context)?;
        for vacated_tab_id in vacated_tab_ids {
            self.recompute_tab_size(vacated_tab_id)
                .with_context(err_context)?;
        }

        self.log_and_report_session_state()
            .and_then(|_| self.render())
            .with_context(err_context)
    }

    pub fn add_client(&mut self, client_id: ClientId) -> Result<()> {
        let err_context = |tab_index| {
            format!("failed to attach client {client_id} to tab with index {tab_index}")
        };

        let mut tab_history = vec![];
        if let Some((_first_client, first_tab_history)) = self.tab_history.iter().next() {
            tab_history = first_tab_history.clone();
        }

        let tab_index = if let Some((_first_client, first_active_tab_index)) =
            self.active_tab_ids.iter().next()
        {
            *first_active_tab_index
        } else if self.tabs.contains_key(&self.global_last_active_tab_id) {
            self.global_last_active_tab_id
        } else if self.tabs.contains_key(&0) {
            0
        } else if let Some(tab_index) = self.tabs.keys().next() {
            tab_index.to_owned()
        } else {
            bail!("Can't find a valid tab to attach client to!");
        };

        self.recently_disconnected_clients
            .retain(|disconnected| *disconnected != client_id);
        self.active_tab_ids.insert(client_id, tab_index);
        self.release_kitty_host_state(client_id);
        self.connected_clients.borrow_mut().insert(client_id);
        self.assign_display_slot(client_id);
        self.tab_history.insert(client_id, tab_history);
        let mut client_mode_info = self
            .mode_info
            .get(&client_id)
            .cloned()
            .unwrap_or_else(|| self.default_mode_info.clone());
        client_mode_info.remote_client = self.client_location(client_id);
        let tab = self
            .tabs
            .get_mut(&tab_index)
            .with_context(|| err_context(tab_index))?;
        let tab_was_empty = tab.has_no_connected_clients();
        tab.add_client(client_id, Some(client_mode_info))
            .with_context(|| err_context(tab_index))?;
        if tab_was_empty {
            tab.visible(true).with_context(|| err_context(tab_index))?;
        }
        self.recompute_tab_size(tab_index)
            .with_context(|| err_context(tab_index))?;
        if let Some(mode) = self.host_terminal_theme_mode {
            let _ =
                self.bus
                    .senders
                    .send_to_server(ServerInstruction::HostTerminalThemeModeChanged(
                        Some(client_id),
                        mode,
                    ));
        }
        Ok(())
    }

    pub fn remove_client(&mut self, client_id: ClientId) -> Result<()> {
        let err_context = || format!("failed to remove client {client_id}");
        if !self.recently_disconnected_clients.contains(&client_id) {
            if self.recently_disconnected_clients.len() >= RECENTLY_DISCONNECTED_CLIENTS_LIMIT {
                self.recently_disconnected_clients.pop_front();
            }
            self.recently_disconnected_clients.push_back(client_id);
        }

        self.set_client_dimmed(client_id, false);
        self.rename_pane_targets.remove(&client_id);
        self.rename_tab_targets.remove(&client_id);
        self.session_rename_drafts.remove(&client_id);
        self.client_mousebinds.remove(&client_id);
        self.last_client_input.remove(&client_id);

        for tab in self.tabs.values_mut() {
            tab.remove_client(client_id);
            if tab.has_no_connected_clients() {
                tab.visible(false).with_context(err_context)?;
            }
        }

        let previously_active_tab_id = self.active_tab_ids.get(&client_id).copied();
        if let Some(prev_tab_id) = previously_active_tab_id {
            self.global_last_active_tab_id = prev_tab_id;
            self.active_tab_ids.remove(&client_id);
        }
        if self.tab_history.contains_key(&client_id) {
            self.tab_history.remove(&client_id);
        }
        self.connected_clients.borrow_mut().remove(&client_id);
        self.release_kitty_host_state(client_id);
        self.kitty_local_media.borrow_mut().remove(&client_id);
        let removed_kitty_capability = self
            .kitty_host_capabilities
            .borrow_mut()
            .remove(&client_id)
            .is_some();
        if removed_kitty_capability {
            self.push_kitty_host_support_to_tabs();
        }
        let removed_sixel_capability = self
            .sixel_host_capabilities
            .borrow_mut()
            .remove(&client_id)
            .is_some();
        if removed_sixel_capability {
            self.push_sixel_host_support_to_tabs();
        }
        self.client_sizes.remove(&client_id);
        self.client_display_slots.borrow_mut().remove(&client_id);
        self.last_forwarded_osc7.remove(&client_id);
        self.client_host_focused.remove(&client_id);
        self.client_host_terminal_env.remove(&client_id);
        if let Some(prev_tab_id) = previously_active_tab_id {
            self.recompute_tab_size(prev_tab_id)
                .with_context(err_context)?;
        }
        self.mode_info.remove(&client_id);
        self.client_keybinds.remove(&client_id);
        self.log_and_report_session_state().non_fatal();
        Ok(())
    }

    pub fn generate_and_report_tab_state(&mut self) -> Result<Vec<TabInfo>> {
        let mut tab_infos_for_screen_state = BTreeMap::new();
        for tab in self.tabs.values() {
            let all_focused_clients: Vec<ClientId> = self
                .active_tab_ids
                .iter()
                .filter(|(_c_id, tab_position)| **tab_position == tab.id)
                .map(|(c_id, _)| c_id)
                .copied()
                .collect();
            let tab_viewport = tab.get_viewport();
            let tab_display_area = tab.get_display_area();
            let selectable_tiled_panes_count = tab.get_selectable_tiled_panes_count();
            let tab_info_for_screen = TabInfo {
                position: tab.position,
                name: tab.name.clone(),
                active: self.active_tab_ids.values().any(|i| i == &tab.id),
                panes_to_hide: tab.panes_to_hide_count(),
                is_fullscreen_active: tab.is_fullscreen_active(),
                is_sync_panes_active: tab.is_sync_panes_active(),
                other_focused_client_slots: self.display_slots_of_clients(&all_focused_clients),
                other_focused_clients: all_focused_clients,
                viewport_rows: tab_viewport.rows,
                viewport_columns: tab_viewport.cols,
                display_area_rows: tab_display_area.rows,
                display_area_columns: tab_display_area.cols,
                selectable_tiled_panes_count,
                tab_id: tab.id,
                has_bell_notification: tab.tab_has_pending_bell
                    && !self.active_tab_ids.values().any(|i| i == &tab.id),
                is_flashing_bell: tab.tab_bell_flash
                    && !self.active_tab_ids.values().any(|i| i == &tab.id),
            };
            tab_infos_for_screen_state.insert(tab.position, tab_info_for_screen);
        }
        Ok(tab_infos_for_screen_state.values().cloned().collect())
    }
    fn generate_and_report_pane_state(&mut self) -> Result<PaneManifest> {
        let mut pane_manifest = PaneManifest::default();
        for tab in self.tabs.values() {
            let pane_infos = tab.pane_infos();
            pane_manifest.panes.insert(tab.position, pane_infos);
        }
        Ok(pane_manifest)
    }

    fn collect_pane_list(&self, show_all: bool) -> Result<ListPanesResponse> {
        fn should_include_pane(pane_info: &PaneInfo, show_all: bool) -> bool {
            pane_info.is_selectable || show_all
        }

        fn create_pane_list_entry(pane_info: PaneInfo, tab: &crate::tab::Tab) -> PaneListEntry {
            PaneListEntry {
                pane_info,
                tab_id: tab.id,
                tab_position: tab.position,
                tab_name: tab.name.clone(),
                pane_command: None,
                pane_cwd: None,
            }
        }

        fn sort_panes_by_tab_and_type(pane_entries: &mut [PaneListEntry]) {
            pane_entries.sort_by_key(|e| (e.tab_position, e.pane_info.id));
        }

        let mut pane_entries = Vec::new();

        for tab in self.tabs.values() {
            let pane_infos = tab.pane_infos();

            for pane_info in pane_infos {
                if should_include_pane(&pane_info, show_all) {
                    pane_entries.push(create_pane_list_entry(pane_info, tab));
                }
            }
        }

        sort_panes_by_tab_and_type(&mut pane_entries);
        Ok(pane_entries)
    }

    fn collect_tab_list(&self, _client_id: ClientId) -> Result<ListTabsResponse> {
        let mut tab_infos = Vec::new();

        for tab in self.tabs.values() {
            if let Some(tab_info) = self.get_tab_info(tab.id) {
                tab_infos.push(tab_info);
            }
        }

        // Sort by position (display order)
        tab_infos.sort_by_key(|t| t.position);

        Ok(tab_infos)
    }

    fn get_current_tab_info(&self, client_id: ClientId) -> Result<Option<TabInfo>> {
        match self.active_tab_ids.get(&client_id) {
            Some(active_tab_id) => Ok(self.get_tab_info(*active_tab_id)),
            None => Ok(None),
        }
    }

    fn update_single_pane_tab_names(&mut self) -> bool {
        let current: HashMap<usize, Option<String>> = self
            .tabs
            .values()
            .map(|tab| (tab.id, tab.single_pane_tab_name()))
            .collect();
        if current != self.last_single_pane_tab_names {
            self.last_single_pane_tab_names = current;
            true
        } else {
            false
        }
    }
    fn assign_display_slot(&mut self, client_id: ClientId) {
        let mut display_slots = self.client_display_slots.borrow_mut();
        if display_slots.contains_key(&client_id) {
            return;
        }
        let taken: HashSet<usize> = display_slots.values().copied().collect();
        let mut slot = 1;
        while taken.contains(&slot) {
            slot += 1;
        }
        display_slots.insert(client_id, slot);
    }
    fn display_slots_of_clients(&self, client_ids: &[ClientId]) -> Vec<usize> {
        let display_slots = self.client_display_slots.borrow();
        client_ids
            .iter()
            .map(|client_id| display_slots.get(client_id).copied().unwrap_or(0))
            .collect()
    }
    fn apply_pending_selectable_panes(&mut self) {
        if self.pending_selectable_panes.is_empty() {
            return;
        }
        let pending: Vec<(PaneId, bool)> = self.pending_selectable_panes.drain().collect();
        for (pane_id, selectable) in pending {
            let tab = self
                .tabs
                .values_mut()
                .find(|tab| tab.has_pane_with_pid(&pane_id));
            match tab {
                Some(tab) => tab.set_pane_selectable(pane_id, selectable),
                None => {
                    self.pending_selectable_panes.insert(pane_id, selectable);
                },
            }
        }
    }
    fn log_and_report_session_state(&mut self) -> Result<()> {
        let err_context = || format!("Failed to log and report session state");
        self.apply_pending_selectable_panes();

        self.update_active_pane_ids();
        // generate own session info
        let pane_manifest = self.generate_and_report_pane_state()?;
        let tab_infos = self.generate_and_report_tab_state()?;

        // Lazy-load layouts on first call if cache is empty
        // After that, cache is updated by watcher via UpdateAvailableLayouts instruction
        if self.cached_layouts.is_empty() {
            #[cfg(not(test))]
            {
                let (layouts, errors) = Layout::list_available_layouts(
                    self.layout_dir.clone(),
                    &self.default_layout_name,
                );
                self.cached_layouts = layouts;
                self.cached_layout_errors = errors;
            }
            #[cfg(test)]
            {
                self.cached_layouts = vec![];
                self.cached_layout_errors = vec![];
            }
        }
        let available_layouts = self.cached_layouts.clone();
        let creation_time = {
            // The socket is named by the stable session id, not the display name.
            let sock_path = zellij_utils::consts::session_id_socket_path(&self.session_id);
            std::fs::metadata(&sock_path)
                .ok()
                .and_then(|f| f.created().ok().or_else(|| f.modified().ok()))
                .and_then(|d| d.elapsed().ok())
                .map(|d| Duration::from_secs(d.as_secs()))
                .unwrap_or_default()
        };
        let session_info = SessionInfo {
            name: self.session_name.clone(),
            tabs: tab_infos,
            panes: pane_manifest,
            connected_clients: self.active_tab_ids.keys().len(),
            is_current_session: true,
            available_layouts, // these are filled in by the wasm thread
            tab_history: self.tab_history.clone(),
            pane_history: self
                .pane_history
                .iter()
                .map(|(k, v)| (*k, v.iter().map(|v| (*v).into()).collect()))
                .collect(),
            creation_time,
        };
        self.bus
            .senders
            .send_to_background_jobs(BackgroundJob::ReportSessionInfo(
                self.session_name.to_owned(),
                session_info.clone(),
            ))
            .with_context(err_context)?;

        self.peer_sessions_cache
            .insert(self.session_name.clone(), session_info);

        Ok(())
    }
    fn dump_layout_to_hd(&mut self) -> Result<()> {
        let err_context = || format!("Failed to log and report session state");
        let session_layout_metadata =
            self.get_layout_metadata(Some(self.default_shell.clone()), None);
        self.bus
            .senders
            .send_to_pty(PtyInstruction::LogLayoutToHd(session_layout_metadata))
            .with_context(err_context)?;
        Ok(())
    }

    pub fn start_rename_pane_with_pane_id(&mut self, pane_id: PaneId, client_id: ClientId) {
        let already_focused = self.get_active_pane_id(&client_id) == Some(pane_id);
        if !already_focused {
            self.focus_pane_with_id(pane_id, true, false, client_id)
                .non_fatal();
        }
        let mut found = false;
        for tab in self.tabs.values_mut() {
            if let Some(pane) = tab.get_pane_with_id_mut(pane_id) {
                pane.store_pane_name();
                pane.update_name("\0");
                pane.set_should_render(true);
                found = true;
                break;
            }
        }
        if found {
            self.rename_pane_targets.insert(client_id, pane_id);
            self.log_and_report_session_state().non_fatal();
        }
    }
    pub fn start_rename_tab_with_tab_id(&mut self, tab_id: usize, client_id: ClientId) {
        if let Some(tab) = self.tabs.get_mut(&tab_id) {
            tab.prev_name = tab.name.clone();
            tab.name = String::new();
            self.rename_tab_targets.insert(client_id, tab_id);
            self.log_and_report_session_state().non_fatal();
        }
    }
    fn update_rename_target_pane_name(&mut self, buf: Vec<u8>, client_id: ClientId) -> bool {
        let Some(pane_id) = self.rename_pane_targets.get(&client_id).copied() else {
            return false;
        };
        let Ok(s) = str::from_utf8(&buf) else {
            return true;
        };
        let to_update = match s {
            "\0" | "\u{007F}" | "\u{0008}" => s.to_owned(),
            _ => clean_string_from_control_and_linebreak(s).to_string(),
        };
        for tab in self.tabs.values_mut() {
            if let Some(pane) = tab.get_pane_with_id_mut(pane_id) {
                pane.update_name(&to_update);
                pane.set_should_render(true);
                break;
            }
        }
        true
    }
    fn undo_rename_of_target_pane(&mut self, client_id: ClientId) -> bool {
        let Some(pane_id) = self.rename_pane_targets.get(&client_id).copied() else {
            return false;
        };
        for tab in self.tabs.values_mut() {
            if let Some(pane) = tab.get_pane_with_id_mut(pane_id) {
                pane.load_pane_name();
                pane.set_should_render(true);
                break;
            }
        }
        true
    }
    pub fn update_active_tab_name(&mut self, buf: Vec<u8>, client_id: ClientId) -> Result<()> {
        let err_context =
            || format!("failed to update active tabs name for client id: {client_id:?}");
        if let Some(tab_id) = self.rename_tab_targets.get(&client_id).copied() {
            let s = str::from_utf8(&buf)
                .with_context(|| format!("failed to construct tab name from buf: {buf:?}"))
                .with_context(err_context)?;
            if let Some(tab) = self.tabs.get_mut(&tab_id) {
                match s {
                    "\0" => {
                        tab.name = String::new();
                    },
                    "\u{007F}" | "\u{0008}" => {
                        zellij_utils::graphemes::pop_cluster(&mut tab.name);
                    },
                    c => {
                        tab.name
                            .push_str(&clean_string_from_control_and_linebreak(c));
                    },
                }
            }
            return self
                .log_and_report_session_state()
                .with_context(err_context);
        }

        let client_id = if self.get_active_tab(client_id).is_ok() {
            Some(client_id)
        } else {
            self.get_first_client_id()
        };

        match client_id {
            Some(client_id) => {
                let s = str::from_utf8(&buf)
                    .with_context(|| format!("failed to construct tab name from buf: {buf:?}"))
                    .with_context(err_context)?;
                match self.get_active_tab_mut(client_id) {
                    Ok(active_tab) => {
                        match s {
                            "\0" => {
                                active_tab.name = String::new();
                            },
                            "\u{007F}" | "\u{0008}" => {
                                // delete and backspace keys
                                zellij_utils::graphemes::pop_cluster(&mut active_tab.name);
                            },
                            c => {
                                active_tab
                                    .name
                                    .push_str(&clean_string_from_control_and_linebreak(c));
                            },
                        }
                        self.log_and_report_session_state()
                            .with_context(err_context)
                    },
                    Err(err) => {
                        Err::<(), _>(err).with_context(err_context).non_fatal();
                        Ok(())
                    },
                }
            },
            None => Ok(()),
        }
    }
    pub fn undo_active_rename_tab(&mut self, client_id: ClientId) -> Result<()> {
        let err_context = || format!("failed to undo active tab rename for client {}", client_id);
        if let Some(tab_id) = self.rename_tab_targets.get(&client_id).copied() {
            if let Some(tab) = self.tabs.get_mut(&tab_id) {
                if tab.name != tab.prev_name {
                    tab.name = tab.prev_name.clone();
                }
            }
            return self
                .log_and_report_session_state()
                .context("failed to undo renaming of target tab");
        }

        let client_id = if self.get_active_tab(client_id).is_ok() {
            Some(client_id)
        } else {
            self.get_first_client_id()
        };
        match client_id {
            Some(client_id) => {
                match self.get_active_tab_mut(client_id) {
                    Ok(active_tab) => {
                        if active_tab.name != active_tab.prev_name {
                            active_tab.name = active_tab.prev_name.clone();
                            self.log_and_report_session_state()
                                .context("failed to undo renaming of active tab")?;
                        }
                    },
                    Err(err) => Err::<(), _>(err).with_context(err_context).non_fatal(),
                };
                Ok(())
            },
            None => Ok(()),
        }
    }

    pub fn move_active_tab_to_left(&mut self, client_id: ClientId) -> Result<()> {
        let err_context = || "Failed to move active tab left";
        if self.tabs.len() < 2 {
            debug!("cannot move tab to left: only one tab exists");
            return Ok(());
        }
        let Some(client_id) = self.client_id(client_id) else {
            return Ok(());
        };

        match self.get_active_tab(client_id) {
            Ok(active_tab) => {
                let active_tab_pos = active_tab.position;
                if active_tab_pos == 0 {
                    self.rotate_tab_positions_left();
                } else {
                    self.switch_tabs(active_tab_pos, active_tab_pos.saturating_sub(1));
                }
                self.log_and_report_session_state()
                    .context("failed to move tab to left")?;
            },
            Err(err) => Err::<(), _>(err).with_context(err_context).non_fatal(),
        }
        Ok(())
    }

    fn client_id(&mut self, client_id: ClientId) -> Option<ClientId> {
        if self.get_active_tab(client_id).is_ok() {
            Some(client_id)
        } else {
            self.get_first_client_id()
        }
    }

    /// Switches tabs at two positions, swapping their display order.
    ///
    /// # Arguments
    /// * `active_tab_pos` - Current position of active tab (0-based)
    /// * `other_tab_pos` - Position to swap with (0-based)
    ///
    /// NOTE: this expects positions rather than IDs (see distinction at top of file)
    fn switch_tabs(&mut self, active_tab_pos: usize, other_tab_pos: usize) {
        let Some(active_tab_id) = self
            .tabs
            .values()
            .find(|t| t.position == active_tab_pos)
            .map(|t| t.id)
        else {
            log::error!("Failed to find active tab at position: {}", active_tab_pos);
            return;
        };
        let Some(other_tab_id) = self
            .tabs
            .values()
            .find(|t| t.position == other_tab_pos)
            .map(|t| t.id)
        else {
            log::error!(
                "Failed to find tab to switch to at position: {}",
                other_tab_pos
            );
            return;
        };

        if active_tab_id == other_tab_id {
            log::error!("Cannot switch tab {} with itself", active_tab_id);
            return;
        }
        let Some(mut active_tab) = self.tabs.remove(&active_tab_id) else {
            warn!("failed to switch tabs: tab {} not found", active_tab_id);
            return;
        };
        let Some(mut other_tab) = self.tabs.remove(&other_tab_id) else {
            warn!("failed to switch tabs: tab {} not found", other_tab_id);
            self.tabs.insert(active_tab_id, active_tab);
            return;
        };

        std::mem::swap(&mut active_tab.position, &mut other_tab.position);

        self.tabs.insert(active_tab_id, active_tab);
        self.tabs.insert(other_tab_id, other_tab);
    }

    fn rotate_tab_positions_left(&mut self) {
        let last_position = self.tabs.len().saturating_sub(1);
        for tab in self.tabs.values_mut() {
            tab.position = if tab.position == 0 {
                last_position
            } else {
                tab.position.saturating_sub(1)
            };
        }
    }

    fn rotate_tab_positions_right(&mut self) {
        let num_tabs = self.tabs.len();
        for tab in self.tabs.values_mut() {
            tab.position = (tab.position + 1) % num_tabs;
        }
    }

    pub fn move_active_tab_to_right(&mut self, client_id: ClientId) -> Result<()> {
        let err_context = || "Failed to move active tab right ";
        if self.tabs.len() < 2 {
            debug!("cannot move tab to right: only one tab exists");
            return Ok(());
        }
        let Some(client_id) = self.client_id(client_id) else {
            return Ok(());
        };

        match self.get_active_tab(client_id) {
            Ok(active_tab) => {
                let active_tab_pos = active_tab.position;
                if active_tab_pos == self.tabs.len().saturating_sub(1) {
                    self.rotate_tab_positions_right();
                } else {
                    self.switch_tabs(active_tab_pos, active_tab_pos + 1);
                }
                self.log_and_report_session_state()
                    .context("failed to move tab to the right")?;
            },
            Err(err) => Err::<(), _>(err).with_context(err_context).non_fatal(),
        }
        Ok(())
    }

    pub fn move_tab_by_id(&mut self, tab_id: usize, direction: Direction) -> Result<bool> {
        if !self.tabs.contains_key(&tab_id) {
            log::error!("Tab with id {} not found", tab_id);
            return Ok(false);
        }
        if self.tabs.len() < 2 {
            return Ok(true);
        }
        if let Some(tab) = self.tabs.get(&tab_id) {
            let tab_pos = tab.position;
            let num_tabs = self.tabs.len();
            match direction {
                Direction::Left => {
                    if tab_pos == 0 {
                        self.rotate_tab_positions_left();
                    } else {
                        self.switch_tabs(tab_pos, tab_pos.saturating_sub(1));
                    }
                },
                Direction::Right => {
                    if tab_pos == num_tabs.saturating_sub(1) {
                        self.rotate_tab_positions_right();
                    } else {
                        self.switch_tabs(tab_pos, tab_pos + 1);
                    }
                },
                _ => return Ok(true),
            }
            self.log_and_report_session_state().non_fatal();
        }
        Ok(true)
    }

    pub fn move_tab_to_position(&mut self, tab_id: usize, position: usize) -> bool {
        let Some(current_position) = self.tabs.get(&tab_id).map(|t| t.position) else {
            log::error!("Tab with id {} not found", tab_id);
            return false;
        };
        let target = position.min(self.tabs.len().saturating_sub(1));
        if target == current_position {
            return true;
        }
        for tab in self.tabs.values_mut() {
            if tab.id == tab_id {
                tab.position = target;
            } else if current_position < target
                && tab.position > current_position
                && tab.position <= target
            {
                tab.position -= 1;
            } else if target < current_position
                && tab.position >= target
                && tab.position < current_position
            {
                tab.position += 1;
            }
        }
        self.log_and_report_session_state().non_fatal();
        true
    }

    pub fn change_mode(
        &mut self,
        new_mode: InputMode,
        base_mode: Option<InputMode>,
        client_id: ClientId,
    ) -> Result<()> {
        self.ensure_client_keybinds(client_id);
        let mut mode_info = self
            .mode_info
            .get(&client_id)
            .cloned()
            .unwrap_or_else(|| self.default_mode_info.clone());
        let previous_mode = mode_info.mode;
        mode_info.mode = new_mode;
        mode_info.base_mode = base_mode;
        let pending_session_rename = if new_mode == InputMode::RenameSession {
            if !self.session_rename_drafts.contains_key(&client_id) {
                self.session_rename_drafts
                    .insert(client_id, self.session_name.clone());
            }
            None
        } else {
            self.session_rename_drafts.remove(&client_id)
        };
        let session_rename_error = match pending_session_rename {
            Some(new_name) if new_name != self.session_name => self.rename_session(new_name)?.err(),
            _ => None,
        };
        let displayed_session_name = self.displayed_session_name(client_id);
        if mode_info.session_name.as_ref() != Some(&displayed_session_name) {
            mode_info.session_name = Some(displayed_session_name);
        }
        mode_info.remote_client = self.client_location(client_id);

        // If we leave the Search-related modes, we need to clear all previous searches
        let search_related_modes = [InputMode::EnterSearch, InputMode::Search, InputMode::Scroll];
        if search_related_modes.contains(&previous_mode)
            && !search_related_modes.contains(&mode_info.mode)
        {
            active_tab!(self, client_id, |tab: &mut Tab| tab.clear_search(client_id));
        }

        if mode_info.mode != InputMode::RenameTab {
            self.rename_tab_targets.remove(&client_id);
        }
        if mode_info.mode != InputMode::RenamePane {
            self.rename_pane_targets.remove(&client_id);
        }

        if mode_info.mode == InputMode::RenameTab
            && !self.rename_tab_targets.contains_key(&client_id)
        {
            if let Ok(active_tab) = self.get_active_tab_mut(client_id) {
                active_tab.prev_name = active_tab.name.clone();
            }
        }

        if mode_info.mode == InputMode::RenamePane
            && !self.rename_pane_targets.contains_key(&client_id)
        {
            if let Ok(active_tab) = self.get_active_tab_mut(client_id) {
                if let Some(active_pane) = active_tab.get_active_pane_mut(client_id) {
                    active_pane.store_pane_name();
                }
            }
        }

        self.style = mode_info.style;
        self.propagate_mode_info(mode_info, client_id)?;
        if let Some(error_text) = session_rename_error {
            log::error!("{}", error_text);
        }
        Ok(())
    }

    fn displayed_session_name(&self, client_id: ClientId) -> String {
        self.session_rename_drafts
            .get(&client_id)
            .cloned()
            .unwrap_or_else(|| self.session_name.clone())
    }

    fn refresh_displayed_session_name(&mut self, client_id: ClientId) -> Result<()> {
        let mut mode_info = self
            .mode_info
            .get(&client_id)
            .cloned()
            .unwrap_or_else(|| self.default_mode_info.clone());
        mode_info.session_name = Some(self.displayed_session_name(client_id));
        self.propagate_mode_info(mode_info, client_id)
    }

    pub fn update_session_name_draft(&mut self, buf: Vec<u8>, client_id: ClientId) -> Result<()> {
        let in_rename_mode = self
            .mode_info
            .get(&client_id)
            .map(|mode_info| mode_info.mode == InputMode::RenameSession)
            .unwrap_or(false);
        if !in_rename_mode {
            return Ok(());
        }
        let Ok(s) = str::from_utf8(&buf) else {
            return Ok(());
        };
        let current_name = self.session_name.clone();
        let draft = self
            .session_rename_drafts
            .entry(client_id)
            .or_insert(current_name);
        match s {
            "\0" => draft.clear(),
            "\u{007F}" | "\u{0008}" => {
                zellij_utils::graphemes::pop_cluster(draft);
            },
            c => draft.push_str(&clean_string_from_control_and_linebreak(c)),
        }
        self.refresh_displayed_session_name(client_id)
    }

    pub fn undo_session_rename(&mut self, client_id: ClientId) -> Result<()> {
        if self.session_rename_drafts.remove(&client_id).is_some() {
            self.refresh_displayed_session_name(client_id)?;
        }
        Ok(())
    }

    pub fn rename_session(&mut self, name: String) -> Result<std::result::Result<(), String>> {
        if let Err(error_text) = zellij_utils::sessions::validate_session_name(&name) {
            return Ok(Err(error_text));
        }
        let (_, resurrectable_sessions) =
            crate::background_jobs::scan_session_list_default_dirs(&self.session_name, &[]);
        let running_session_exists = zellij_utils::sessions::get_sessions()
            .map(|sessions| sessions.iter().any(|(session, _)| session == &name))
            .unwrap_or(false);
        if self.peer_sessions_cache.contains_key(&name) || running_session_exists {
            return Ok(Err("A session by this name already exists.".to_owned()));
        }
        if self.resurrectable_sessions_cache.contains_key(&name)
            || resurrectable_sessions.contains_key(&name)
        {
            return Ok(Err(
                "A resurrectable session by this name exists, cannot use this name.".to_owned(),
            ));
        }
        let err_context = || format!("Failed to rename session");
        let old_session_name = self.session_name.clone();

        self.session_name = name.clone();
        self.default_mode_info.session_name = Some(name.clone());
        for (_client_id, mode_info) in self.mode_info.iter_mut() {
            mode_info.session_name = Some(name.clone());
        }
        for (_, tab) in self.tabs.iter_mut() {
            tab.rename_session(name.clone()).with_context(err_context)?;
        }
        let clients_with_drafts: Vec<ClientId> =
            self.session_rename_drafts.keys().copied().collect();
        for client_id in clients_with_drafts {
            self.refresh_displayed_session_name(client_id)
                .with_context(err_context)?;
        }

        zellij_utils::sessions::rename_session(&self.session_id, &name);

        self.peer_sessions_cache.remove(&old_session_name);
        self.log_and_report_session_state()
            .with_context(err_context)?;

        let _ = self
            .bus
            .senders
            .send_to_server(ServerInstruction::SessionRenamed(name.clone()));

        set_session_name(name.clone());
        let connected_client_ids: Vec<ClientId> = self.active_tab_ids.keys().copied().collect();
        for client_id in connected_client_ids {
            if let Some(os_input) = &mut self.bus.os_input {
                let _ = os_input.send_to_client(
                    client_id,
                    ServerToClientMsg::RenamedSession { name: name.clone() },
                );
            }
        }
        Ok(Ok(()))
    }

    fn propagate_mode_info(&mut self, mode_info: ModeInfo, client_id: ClientId) -> Result<()> {
        self.mode_info.insert(client_id, mode_info.clone());
        for tab in self.tabs.values_mut() {
            tab.change_mode_info(mode_info.clone(), client_id);
            tab.mark_active_pane_for_rerender(client_id);
            tab.update_input_modes()?;
        }
        Ok(())
    }

    fn update_keybinds(&mut self, new_keybinds: SharedKeybinds, client_id: ClientId) {
        self.default_keybinds = new_keybinds.clone();
        if self.connected_clients_contains(&client_id) {
            self.client_keybinds.insert(client_id, new_keybinds);
        }
    }

    fn ensure_client_keybinds(&mut self, client_id: ClientId) {
        if !self.client_keybinds.contains_key(&client_id) {
            self.client_keybinds
                .insert(client_id, self.default_keybinds.clone());
        }
    }

    // Keep the client's mode in sync with the pane it just focused: entering a scrolled
    // pane switches to Scroll so its position is navigable, leaving it returns to the
    // default mode. Only the default<->Scroll pair is touched (Normal by default, Locked
    // under unlock-first), so a client in another mode (Pane, Tab, Search, ...) is never
    // pulled out of it. See #638.
    fn sync_scroll_mode_on_focus(&mut self, client_id: ClientId) -> Result<()> {
        if !self.scroll_mode_sync {
            return Ok(());
        }
        // base_mode is the default config reloads keep current; .mode is the fallback.
        let default_mode = self
            .default_mode_info
            .base_mode
            .unwrap_or(self.default_mode_info.mode);
        if default_mode == InputMode::Scroll {
            return Ok(());
        }
        let current_mode = match self.mode_info.get(&client_id) {
            Some(mode_info) => mode_info.mode,
            None if self.active_tab_ids.contains_key(&client_id) => default_mode,
            None => return Ok(()),
        };
        let active_pane_is_scrolled = self.active_pane_is_scrolled(client_id);
        let new_mode = match (current_mode, active_pane_is_scrolled) {
            (mode, true) if mode == default_mode => InputMode::Scroll,
            (InputMode::Scroll, false) => default_mode,
            _ => return Ok(()),
        };
        // Route through the server like SwitchToMode does, so the client's authoritative
        // input mode (current_input_modes, used for keybind resolution) is updated and not
        // just the mode_info used for rendering. A direct change_mode() would desync the
        // two: the status line would show Scroll while keys still resolved in Normal.
        self.bus
            .senders
            .send_to_server(ServerInstruction::ChangeMode(client_id, new_mode, None))
            .with_context(|| format!("failed to sync scroll mode on focus for client {client_id}"))
    }
    fn active_pane_is_scrolled(&self, client_id: ClientId) -> bool {
        self.get_active_tab(client_id)
            .map(|tab| tab.active_pane_is_scrolled(client_id))
            .unwrap_or(false)
    }
    fn sync_scroll_mode_if_scroll_changed(
        &mut self,
        client_id: ClientId,
        was_scrolled: bool,
    ) -> Result<()> {
        if self.active_pane_is_scrolled(client_id) == was_scrolled {
            return Ok(());
        }
        self.sync_scroll_mode_on_focus(client_id)
    }
    fn sync_scroll_mode_for_pane_id(&mut self, pane_id: PaneId) -> Result<()> {
        let client_ids: Vec<ClientId> = self.active_tab_ids.keys().copied().collect();
        for client_id in client_ids {
            if self.get_active_pane_id(&client_id) == Some(pane_id) {
                self.sync_scroll_mode_on_focus(client_id)?;
            }
        }
        Ok(())
    }
    pub fn change_mode_for_all_clients(
        &mut self,
        new_mode: InputMode,
        base_mode: Option<InputMode>,
    ) -> Result<()> {
        let err_context = || {
            format!(
                "failed to change input mode to {:?} for all clients",
                new_mode
            )
        };

        let connected_client_ids: Vec<ClientId> = self.active_tab_ids.keys().copied().collect();
        for client_id in connected_client_ids {
            self.change_mode(new_mode, base_mode, client_id)
                .with_context(err_context)?;
        }
        Ok(())
    }
    pub fn move_focus_left_or_previous_tab(&mut self, client_id: ClientId) -> Result<()> {
        let err_context = || {
            format!(
                "failed to move focus left or to previous tab for client {}",
                client_id
            )
        };

        let client_id = if self.get_active_tab(client_id).is_ok() {
            Some(client_id)
        } else {
            self.get_first_client_id()
        };
        if let Some(client_id) = client_id {
            match self.get_active_tab_mut(client_id) {
                Ok(active_tab) => {
                    active_tab
                        .move_focus_left(client_id)
                        .and_then(|success| {
                            if !success {
                                if self.tabs.len() == 1 {
                                    Ok(())
                                } else {
                                    self.switch_tab_prev(Some(Direction::Left), true, client_id)
                                        .context("failed to move focus to previous tab")
                                }
                            } else {
                                Ok(())
                            }
                        })
                        .with_context(err_context)?;
                },
                Err(err) => Err::<(), _>(err).with_context(err_context).non_fatal(),
            };
        }
        self.log_and_report_session_state()
            .with_context(err_context)?;
        Ok(())
    }
    pub fn move_focus_right_or_next_tab(&mut self, client_id: ClientId) -> Result<()> {
        let err_context = || {
            format!(
                "failed to move focus right or to next tab for client {}",
                client_id
            )
        };

        let client_id = if self.get_active_tab(client_id).is_ok() {
            Some(client_id)
        } else {
            self.get_first_client_id()
        };

        if let Some(client_id) = client_id {
            match self.get_active_tab_mut(client_id) {
                Ok(active_tab) => {
                    active_tab
                        .move_focus_right(client_id)
                        .and_then(|success| {
                            if !success {
                                if self.tabs.len() == 1 {
                                    Ok(())
                                } else {
                                    self.switch_tab_next(Some(Direction::Right), true, client_id)
                                        .context("failed to move focus to next tab")
                                }
                            } else {
                                Ok(())
                            }
                        })
                        .with_context(err_context)?;
                },
                Err(err) => Err::<(), _>(err).with_context(err_context).non_fatal(),
            };
        }
        self.log_and_report_session_state()
            .with_context(err_context)?;
        Ok(())
    }
    pub fn toggle_tab(&mut self, client_id: ClientId) -> Result<()> {
        let tab = self
            .get_previous_tab(client_id)
            .context("failed to toggle tabs")?;
        if let Some(t) = tab {
            let position = t.position;
            self.go_to_tab(position + 1, client_id)
                .context("failed to toggle tabs")?;
        };

        self.log_and_report_session_state()
            .context("failed to toggle tabs")?;
        self.render()
    }

    pub fn focus_pane_with_id(
        &mut self,
        pane_id: PaneId,
        should_float_if_hidden: bool,
        should_open_in_place: bool,
        client_id: ClientId,
    ) -> Result<()> {
        let err_context = || format!("failed to focus_plugin_pane");
        let tab_index = self
            .tabs
            .iter()
            .find(|(_tab_index, tab)| tab.has_pane_with_pid(&pane_id))
            .map(|(_tab_index, tab)| tab.position);
        match tab_index {
            Some(tab_index) => {
                self.go_to_tab(tab_index + 1, client_id)?;
                self.tabs
                    .iter_mut()
                    .find(|(_, t)| t.position == tab_index)
                    .map(|(_, t)| {
                        t.focus_pane_with_id(
                            pane_id,
                            should_float_if_hidden,
                            should_open_in_place,
                            client_id,
                        )
                    })
                    .with_context(err_context)
                    .non_fatal();
            },
            None => {
                log::error!("Could not find pane with id: {:?}", pane_id);
            },
        };
        Ok(())
    }
    pub fn break_pane(
        &mut self,
        default_shell: Option<TerminalAction>,
        default_layout: Box<Layout>,
        client_id: ClientId,
    ) -> Result<()> {
        let err_context = || "failed break pane out of tab".to_string();
        let active_tab = self.get_active_tab_mut(client_id)?;
        let source_tab_id = active_tab.id;
        let active_pane_id = active_tab
            .get_active_pane_id(client_id)
            .with_context(err_context)?;
        if active_tab.get_selectable_tiled_panes_count() > 1 {
            let pane_location = active_tab.pane_location(&active_pane_id);
            let active_pane = active_tab
                .extract_pane(active_pane_id, false)
                .with_context(err_context)?;
            let active_pane_run_instruction = active_pane.invoked_with().clone();
            let tab_index = self.get_new_tab_id();
            if let Err(e) = self.new_tab(tab_index, None, Some(client_id)) {
                self.return_pane_to_tab(source_tab_id, active_pane, pane_location);
                return Err(e).with_context(err_context);
            }
            let Some(tab) = self.tabs.get_mut(&tab_index) else {
                self.return_pane_to_tab(source_tab_id, active_pane, pane_location);
                return Err(anyhow!("new tab {} not found", tab_index)).with_context(err_context);
            };
            let mut tiled_panes_layout = default_layout.new_tab();
            let without_relayout = true;
            tab.add_tiled_pane(
                active_pane,
                active_pane_id,
                without_relayout,
                Some(client_id),
            )?;
            tiled_panes_layout.ignore_run_instruction(active_pane_run_instruction.clone());
            let should_change_focus_to_new_tab = true;
            self.request_new_tab(
                None,
                default_shell,
                Some(tiled_panes_layout),
                tab_index,
                None,
                false,
                should_change_focus_to_new_tab,
                client_id,
                None,
            )?;
        } else {
            self.bus
                .senders
                .send_to_background_jobs(BackgroundJob::DisplayPaneError(
                    vec![active_pane_id],
                    "Cannot break single pane out!".into(),
                ))
                .with_context(err_context)?;
        }
        Ok(())
    }
    pub fn break_pane_to_new_tab(
        &mut self,
        direction: Direction,
        client_id: ClientId,
    ) -> Result<()> {
        let err_context = || "failed break pane out of tab".to_string();
        if self.tabs.len() > 1 {
            let (source_tab_id, active_pane_id, active_pane, pane_location) = {
                let active_tab = self.get_active_tab_mut(client_id)?;
                let active_pane_id = active_tab
                    .get_active_pane_id(client_id)
                    .with_context(err_context)?;
                let pane_location = active_tab.pane_location(&active_pane_id);
                let active_pane = active_tab
                    .extract_pane(active_pane_id, false)
                    .with_context(err_context)?;
                (active_tab.id, active_pane_id, active_pane, pane_location)
            };
            let update_mode_infos = true;
            let switch_result = match direction {
                Direction::Right | Direction::Down => {
                    self.switch_tab_next(None, update_mode_infos, client_id)
                },
                Direction::Left | Direction::Up => {
                    self.switch_tab_prev(None, update_mode_infos, client_id)
                },
            };
            if let Err(e) = switch_result {
                self.return_pane_to_tab(source_tab_id, active_pane, pane_location);
                return Err(e).with_context(err_context);
            }
            let new_active_tab = match self.get_active_tab_mut(client_id) {
                Ok(new_active_tab) => new_active_tab,
                Err(e) => {
                    self.return_pane_to_tab(source_tab_id, active_pane, pane_location);
                    return Err(e).with_context(err_context);
                },
            };

            new_active_tab.add_tiled_pane(active_pane, active_pane_id, false, Some(client_id))?;

            self.log_and_report_session_state()?;
        } else {
            let active_pane_id = {
                let active_tab = self.get_active_tab_mut(client_id)?;
                active_tab
                    .get_active_pane_id(client_id)
                    .with_context(err_context)?
            };
            self.bus
                .senders
                .send_to_background_jobs(BackgroundJob::DisplayPaneError(
                    vec![active_pane_id],
                    "No other tabs to add pane to!".into(),
                ))
                .with_context(err_context)?;
        }
        self.render()?;
        Ok(())
    }
    fn handle_break_pane_result(
        &mut self,
        result: Result<()>,
        completion: &mut Option<NotificationEnd>,
    ) {
        if let Err(e) = result {
            let error_message = format!("Failed to break pane: {}", e);
            Err::<(), _>(e).non_fatal();
            mark_action_as_failed(completion, &error_message);
            self.render().non_fatal();
            self.log_and_report_session_state().non_fatal();
        }
    }
    fn return_pane_to_tab(&mut self, tab_id: usize, pane: Box<dyn Pane>, location: PaneLocation) {
        let pane_id = pane.pid();
        log::error!("Returning pane {:?} to tab {}", pane_id, tab_id);
        let fallback_tab_id = self
            .tabs
            .values()
            .find(|t| !t.is_pending())
            .or_else(|| self.tabs.values().next())
            .map(|t| t.id);
        let tab_id = if self.tabs.contains_key(&tab_id) {
            Some(tab_id)
        } else {
            fallback_tab_id
        };
        match tab_id.and_then(|tab_id| self.tabs.get_mut(&tab_id)) {
            Some(tab) => tab.return_pane(pane, location),
            None => {
                log::error!("No tab to return pane {:?} to, closing it", pane_id);
                let mut pane = pane;
                let notification_end = pane.take_notification_end();
                drop(pane);
                self.close_pane_that_was_not_created_without_reporting(
                    pane_id,
                    notification_end,
                    PaneNotCreatedReason::TabNotFound,
                );
            },
        }
    }
    pub fn replace_pane(
        &mut self,
        new_pane_id: PaneId,
        hold_for_command: HoldForCommand,
        run: Option<Run>,
        pane_title: Option<InitialTitle>,
        close_replaced_pane: bool,
        client_id_tab_index_or_pane_id: ClientTabIndexOrPaneId,
    ) -> Result<()> {
        let suppress_pane = |tab: &mut Tab, pane_id: PaneId, new_pane_id: PaneId| {
            let _ = tab.suppress_pane_and_replace_with_pid(
                pane_id,
                new_pane_id,
                close_replaced_pane,
                run,
                None,
                None,
            );
            if let Some(pane_title) = pane_title {
                let _ = tab.rename_pane(pane_title.as_bytes().to_vec(), new_pane_id);
            }
            if let Some(hold_for_command) = hold_for_command {
                let is_first_run = true;
                tab.hold_pane(new_pane_id, None, is_first_run, hold_for_command)
            }
        };
        match client_id_tab_index_or_pane_id {
            ClientTabIndexOrPaneId::ClientId(client_id)
            | ClientTabIndexOrPaneId::ClientIdNoFocus(client_id) => {
                let failure_reason = match self.get_active_tab_mut(client_id) {
                    Ok(tab) => match tab.get_active_pane_id(client_id) {
                        Some(pane_id) => {
                            suppress_pane(tab, pane_id, new_pane_id);
                            None
                        },
                        None => {
                            log::error!(
                                "Failed to find active pane for client id: {:?}",
                                client_id
                            );
                            Some(PaneNotCreatedReason::PaneToReplaceNotFound)
                        },
                    },
                    Err(err) => {
                        Err::<(), _>(err).non_fatal();
                        Some(PaneNotCreatedReason::TabNotFound)
                    },
                };
                if let Some(failure_reason) = failure_reason {
                    self.close_pane_that_was_not_created(new_pane_id, None, failure_reason);
                }
            },
            ClientTabIndexOrPaneId::PaneId(pane_id) => {
                let tab_index = self
                    .tabs
                    .iter()
                    .find(|(_tab_index, tab)| tab.has_pane_with_pid(&pane_id))
                    .map(|(_tab_index, tab)| tab.position);
                match tab_index {
                    Some(tab_index) => {
                        if let Some(tab) =
                            self.tabs.iter_mut().find(|(_, t)| t.position == tab_index)
                        {
                            suppress_pane(tab.1, pane_id, new_pane_id);
                        }
                    },
                    None => {
                        log::error!("Could not find pane with id: {:?}", pane_id);
                        self.close_pane_that_was_not_created(
                            new_pane_id,
                            None,
                            PaneNotCreatedReason::PaneToReplaceNotFound,
                        );
                    },
                };
            },
            ClientTabIndexOrPaneId::TabIndex(_tab_index)
            | ClientTabIndexOrPaneId::TabIndexNoFocus(_tab_index) => {
                log::error!("Cannot replace pane with tab index");
                self.close_pane_that_was_not_created(
                    new_pane_id,
                    None,
                    PaneNotCreatedReason::PaneToReplaceNotFound,
                );
            },
        }
        Ok(())
    }
    pub fn has_pane_with_pid(&self, pane_id: &PaneId) -> bool {
        self.tabs.values().any(|tab| tab.has_pane_with_pid(pane_id))
    }
    fn close_pane_that_was_not_created(
        &mut self,
        pid: PaneId,
        completion: Option<NotificationEnd>,
        reason: PaneNotCreatedReason,
    ) {
        self.close_pane_that_was_not_created_without_reporting(pid, completion, reason);
        self.pane_not_created_reasons.insert(pid, reason);
    }
    fn close_pane_that_was_not_created_without_reporting(
        &mut self,
        pid: PaneId,
        mut completion: Option<NotificationEnd>,
        reason: PaneNotCreatedReason,
    ) {
        log::error!(
            "Pane {:?} was not created ({}), closing it",
            pid,
            reason.message()
        );
        reason.mark_completion(&mut completion);
        self.remember_pane_never_created(pid);
        self.bus
            .senders
            .send_to_pty(PtyInstruction::ClosePaneThatWasNotCreated(pid, completion))
            .non_fatal();
    }
    fn take_pane_not_created_reason(&mut self, pid: &PaneId) -> PaneNotCreatedReason {
        let reason_from_tabs = self
            .tabs
            .values_mut()
            .filter_map(|tab| tab.take_pane_not_created_reason(pid))
            .last();
        self.pane_not_created_reasons
            .remove(pid)
            .or(reason_from_tabs)
            .unwrap_or(PaneNotCreatedReason::Unknown)
    }
    fn apply_pty_bytes(&mut self, pid: u32, vte_bytes: VteBytes) -> Result<Option<VteBytes>> {
        self.pane_output_activity
            .insert(PaneId::Terminal(pid), Instant::now());
        let mut vte_bytes = Some(vte_bytes);
        let mut title_changed = false;
        let mut answers_typed_input = false;
        for tab in self.get_tabs_mut().values_mut() {
            if tab.has_terminal_pid(pid) {
                if let Some(bytes) = vte_bytes.take() {
                    let title_before = tab
                        .get_pane_with_id(PaneId::Terminal(pid))
                        .map(|pane| pane.current_title());
                    tab.handle_pty_bytes(pid, bytes)
                        .context("failed to process pty bytes")?;
                    let title_after = tab
                        .get_pane_with_id(PaneId::Terminal(pid))
                        .map(|pane| pane.current_title());
                    title_changed = title_before != title_after;
                    answers_typed_input = tab.output_answers_typed_input(pid, Instant::now());
                }
                break;
            }
        }
        if title_changed {
            if let Err(e) = self.generate_and_report_pane_state() {
                Err::<(), _>(e).non_fatal();
            }
        }
        if vte_bytes.is_none() {}
        let render_request = if answers_typed_input {
            BackgroundJob::RenderToClientsNow
        } else {
            BackgroundJob::RenderToClients
        };
        let _ = self.bus.senders.send_to_background_jobs(render_request);
        Ok(vte_bytes)
    }
    fn finish_pane_creation(
        &mut self,
        pid: PaneId,
        completion: &mut Option<NotificationEnd>,
        pending_events_waiting_for_pane: &mut HashMap<PaneId, Vec<ScreenInstruction>>,
    ) {
        if self.has_pane_with_pid(&pid) {
            self.pane_not_created_reasons.remove(&pid);
            for tab in self.tabs.values_mut() {
                tab.take_pane_not_created_reason(&pid);
            }
            if let Some(pending_events) = pending_events_waiting_for_pane.remove(&pid) {
                for event in pending_events {
                    match event {
                        ScreenInstruction::PtyBytes(terminal_id, vte_bytes) => {
                            self.apply_pty_bytes(terminal_id, vte_bytes).non_fatal();
                        },
                        event => {
                            self.bus.senders.send_to_screen(event).non_fatal();
                        },
                    }
                }
            }
        } else {
            pending_events_waiting_for_pane.remove(&pid);
            let reason = self.take_pane_not_created_reason(&pid);
            reason.mark_completion(completion);
            if reason == PaneNotCreatedReason::Unknown {
                self.bus
                    .senders
                    .send_to_pty(PtyInstruction::ClosePaneThatWasNotCreated(pid, None))
                    .non_fatal();
            }
            self.remember_pane_never_created(pid);
        }
        self.pane_not_created_reasons.clear();
        for tab in self.tabs.values_mut() {
            tab.clear_pane_not_created_reasons();
        }
    }
    fn remember_pane_never_created(&mut self, pid: PaneId) {
        {
            let PaneId::Terminal(_) = pid;
            self.pane_ids_never_created.insert(pid);
            while self.pane_ids_never_created.len() > MAX_REMEMBERED_PANES_NEVER_CREATED {
                self.pane_ids_never_created.pop_first();
            }
        }
    }
    fn pane_will_never_be_created(&self, pid: &PaneId) -> bool {
        self.pane_ids_never_created.contains(pid)
    }
    pub fn reconfigure(
        &mut self,
        new_keybinds: SharedKeybinds,
        new_default_mode: InputMode,
        theme: Styling,
        simplified_ui: bool,
        default_shell: Option<PathBuf>,
        pane_frame_style: PaneFrameStyle,
        copy_command: Option<String>,
        copy_to_clipboard: Option<Clipboard>,
        copy_on_select: bool,
        rounded_corners: bool,
        hide_session_name: bool,
        border_style: BorderStyle,
        default_editor: Option<PathBuf>,
        mouse_scroll_resize: bool,
        scroll_mode_sync: bool,
        visual_bell: bool,
        focus_follows_mouse: bool,
        mouse_click_through: bool,
        osc133_command_selection: bool,
        word_separators: String,
        dangerously_enable_paste_buffer_read: bool,
        client_id: ClientId,
    ) -> Result<()> {
        let should_support_arrow_fonts = !simplified_ui;
        self.arrow_fonts = should_support_arrow_fonts;

        // global configuration
        self.style.colors = theme;
        self.default_mode_info.update_theme(theme);
        self.default_mode_info
            .update_rounded_corners(rounded_corners);
        self.default_mode_info.update_border_styles(border_style);
        self.style.border_style = border_style;
        // `default_mode_info` is the fallback used by `change_mode` for
        // clients that don't yet have a per-client `mode_info` entry, so its
        // keybinds and base mode must be kept in sync with reconfigures.
        self.update_keybinds(new_keybinds, client_id);
        self.default_mode_info.update_default_mode(new_default_mode);
        self.default_shell = default_shell.clone().unwrap_or_else(|| get_default_shell());
        self.configured_default_shell = default_shell.clone();
        self.default_editor = default_editor.clone().or_else(|| get_default_editor());
        self.copy_options.command = copy_command.clone();
        self.copy_options.copy_on_select = copy_on_select;
        self.pane_frame_style = pane_frame_style;
        self.mouse_scroll_resize = mouse_scroll_resize;
        self.scroll_mode_sync = scroll_mode_sync;
        self.visual_bell = visual_bell;
        self.focus_follows_mouse = focus_follows_mouse;
        self.mouse_click_through = mouse_click_through;
        self.osc133_command_selection = osc133_command_selection;
        self.word_separators = word_separators;
        self.paste_buffer_read_enabled = dangerously_enable_paste_buffer_read;
        self.default_mode_info
            .update_hide_session_name(hide_session_name);
        if let Some(copy_to_clipboard) = copy_to_clipboard {
            self.copy_options.clipboard = copy_to_clipboard;
        }
        for tab in self.tabs.values_mut() {
            tab.update_theme(theme);
            tab.update_rounded_corners(rounded_corners);
            tab.update_border_styles(border_style);
            tab.update_default_shell(default_shell.clone());
            tab.update_default_editor(self.default_editor.clone());
            tab.update_copy_options(&self.copy_options);
            tab.set_pane_frames(pane_frame_style);
            tab.update_arrow_fonts(should_support_arrow_fonts);
            tab.update_mouse_scroll_resize(mouse_scroll_resize);
            tab.update_focus_follows_mouse(focus_follows_mouse);
            tab.update_mouse_click_through(mouse_click_through);
            tab.update_selection_options(osc133_command_selection, self.word_separators.clone());
        }

        // client specific configuration
        if self.connected_clients_contains(&client_id) {
            let mode_info = self
                .mode_info
                .entry(client_id)
                .or_insert_with(|| self.default_mode_info.clone());
            mode_info.update_default_mode(new_default_mode);
            mode_info.update_theme(theme);
            mode_info.update_hide_session_name(hide_session_name);
            for tab in self.tabs.values_mut() {
                tab.change_mode_info(mode_info.clone(), client_id);
                tab.mark_active_pane_for_rerender(client_id);
            }
        }

        // this needs to be done separately at the end because it applies some of the above changes
        // and propagates them to plugins
        for tab in self.tabs.values_mut() {
            tab.update_input_modes()?;
        }
        Ok(())
    }
    pub fn update_host_terminal_theme_mode(&mut self, mode: HostTerminalThemeMode) -> Result<()> {
        self.last_host_reported_theme_mode = Some(mode);
        if matches!(self.theme_policy, ThemePolicy::Pinned(_)) {
            return Ok(());
        }
        self.apply_theme_mode(mode)
    }
    fn apply_theme_mode(&mut self, mode: HostTerminalThemeMode) -> Result<()> {
        let err_context = || "Failed to update host terminal theme mode".to_string();

        // dedupe
        if self.host_terminal_theme_mode == Some(mode) {
            return Ok(());
        }
        self.host_terminal_theme_mode = Some(mode);

        // resolve target styling
        let resolved = match mode {
            HostTerminalThemeMode::Dark => self.host_theme_dark_styling,
            HostTerminalThemeMode::Light => self.host_theme_light_styling,
        };

        // theme propagation when both keys configured and the resolved
        // styling exists. (If only one of theme_dark/theme_light is set,
        // skip auto-switch; the static `theme` stays authoritative.)
        let auto_switch_enabled =
            self.host_theme_dark_styling.is_some() && self.host_theme_light_styling.is_some();
        if auto_switch_enabled {
            if let Some(theme) = resolved {
                self.style.colors = theme;
                self.default_mode_info.update_theme(theme);
                for tab in self.tabs.values_mut() {
                    tab.update_theme(theme);
                }
                // Iterate every connected client (active_tab_ids is the
                // canonical "who is connected" map). Iterating
                // self.mode_info.keys() would skip any client that has
                // never manually changed mode
                let client_ids: Vec<ClientId> = self.active_tab_ids.keys().copied().collect();
                let default_for_new = self.default_mode_info.clone();
                for client_id in client_ids {
                    self.ensure_client_keybinds(client_id);
                    let mode_info = self
                        .mode_info
                        .entry(client_id)
                        .or_insert_with(|| default_for_new.clone());
                    mode_info.update_theme(theme);
                    let mode_info_clone = mode_info.clone();
                    // Push the freshly-themed mode_info into every tab's
                    // per-client mode_info map. `update_input_modes` below
                    // reads from THAT map (not Screen's) when fanning out
                    // ModeUpdate to plugins, so without this step plugins
                    // receive ModeUpdate carrying the *old* style and the
                    // status-bar / tab-bar do not repaint. Also mark the
                    // active pane for rerender so terminal panes refresh
                    // their borders/title using the new palette.
                    for tab in self.tabs.values_mut() {
                        tab.change_mode_info(mode_info_clone.clone(), client_id);
                        tab.mark_active_pane_for_rerender(client_id);
                    }
                }
                for tab in self.tabs.values_mut() {
                    tab.update_input_modes().with_context(err_context)?;
                }
            } else {
                log::warn!(
                    "host theme auto-switch enabled but resolved styling missing for {:?}",
                    mode
                );
            }
        }

        let _ = self
            .bus
            .senders
            .send_to_server(ServerInstruction::HostTerminalThemeModeChanged(None, mode));

        // forward DSR to opted-in terminal panes
        let mut pty_writes: Vec<(Vec<u8>, u32)> = vec![];
        for tab in self.tabs.values_mut() {
            for pane_id in tab.get_all_pane_ids() {
                {
                    let PaneId::Terminal(terminal_id) = pane_id;
                    if let Some(pane) = tab.get_pane_with_id_mut(pane_id) {
                        pane.push_color_palette_dsr(mode);
                        for bytes in pane.drain_messages_to_pty() {
                            pty_writes.push((bytes, terminal_id));
                        }
                    }
                }
            }
        }
        for (bytes, terminal_id) in pty_writes {
            let _ = self
                .bus
                .senders
                .send_to_pty_writer(PtyWriteInstruction::Write(bytes, terminal_id, None));
        }

        self.render()?;
        Ok(())
    }
    /// Apply a manual host-terminal theme mode change requested via the CLI or a
    /// keybinding. Surfaces a clear error to the CLI if the auto-switch gate
    /// (both `theme_dark` and `theme_light` configured) is not satisfied;
    /// otherwise delegates to `update_host_terminal_theme_mode`, which dedupes,
    /// repaints, fans out the plugin event, and forwards DSR to opted-in panes.
    pub fn apply_manual_host_terminal_theme_mode(
        &mut self,
        mode: HostTerminalThemeMode,
        completion_tx: &mut Option<NotificationEnd>,
    ) -> Result<()> {
        let auto_switch_enabled =
            self.host_theme_dark_styling.is_some() && self.host_theme_light_styling.is_some();
        if !auto_switch_enabled {
            if let Some(c) = completion_tx.as_mut() {
                c.set_exit_status(1);
                c.set_error_message(
                    "Manual theme switching requires both `theme_dark` and `theme_light` to be configured."
                        .to_string(),
                );
            }
            return Ok(());
        }
        self.theme_policy = ThemePolicy::Pinned(mode);
        self.apply_theme_mode(mode)
    }
    fn resolve_default_theme_mode(&mut self) -> Result<()> {
        if self.host_terminal_theme_mode.is_some() {
            return Ok(());
        }
        if !matches!(self.theme_policy, ThemePolicy::Auto) {
            return Ok(());
        }
        if self.host_theme_dark_styling.is_some() && self.host_theme_light_styling.is_some() {
            self.apply_theme_mode(HostTerminalThemeMode::Dark)?;
        }
        Ok(())
    }
    fn reapply_effective_theme_mode(&mut self) -> Result<()> {
        let known_mode = match self.theme_policy {
            ThemePolicy::Pinned(mode) => Some(mode),
            ThemePolicy::Auto => self.host_terminal_theme_mode,
        };
        if let Some(mode) = known_mode {
            self.host_terminal_theme_mode = None;
            self.apply_theme_mode(mode)?;
        }
        Ok(())
    }
    fn apply_configured_explicit_theme_hue(
        &mut self,
        explicit_theme_hue: Option<ThemeHue>,
    ) -> Result<()> {
        self.configured_explicit_theme_hue = explicit_theme_hue;
        self.host_terminal_theme_mode = None;
        match explicit_theme_hue {
            Some(hue) => {
                let mode = HostTerminalThemeMode::from(hue);
                self.theme_policy = ThemePolicy::Pinned(mode);
                self.apply_theme_mode(mode)
            },
            None => {
                self.theme_policy = ThemePolicy::Auto;
                match self.last_host_reported_theme_mode {
                    Some(mode) => self.apply_theme_mode(mode),
                    None => Ok(()),
                }
            },
        }
    }
    pub fn toggle_pane_borderless(&mut self, pane_id: PaneId) {
        for (_tab_id, tab) in self.tabs.iter_mut() {
            if tab.has_pane_with_pid(&pane_id) {
                tab.toggle_pane_borderless(&pane_id).non_fatal();
                break;
            }
        }
    }
    pub fn set_pane_borderless(&mut self, pane_id: PaneId, borderless: bool) {
        for (_tab_id, tab) in self.tabs.iter_mut() {
            if tab.has_pane_with_pid(&pane_id) {
                tab.set_pane_borderless(&pane_id, borderless).non_fatal();
                break;
            }
        }
    }
    pub fn set_pane_border_style(
        &mut self,
        pane_id: PaneId,
        border_style: BorderStyleOverride,
    ) -> bool {
        for (_tab_id, tab) in self.tabs.iter_mut() {
            if tab.has_pane_with_pid(&pane_id) {
                return tab.set_pane_border_style(pane_id, border_style);
            }
        }
        false
    }
    /// Ask the pty thread to spawn the terminals for a freshly created tab.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn request_new_tab(
        &self,
        cwd: Option<PathBuf>,
        terminal_action: Option<TerminalAction>,
        tab_layout: Option<TiledPaneLayout>,
        tab_id: usize,
        initial_panes: Option<Vec<RunCommandAction>>,
        block_on_first_terminal: bool,
        should_change_focus_to_new_tab: bool,
        client_id: ClientId,
        completion_tx: Option<NotificationEnd>,
    ) -> Result<()> {
        let mut tab_layout = tab_layout.unwrap_or_else(|| self.default_layout.new_tab());
        if let Some(cwd) = cwd.as_ref() {
            tab_layout.add_cwd_to_layout(cwd);
        }
        self.bus.senders.send_to_pty(PtyInstruction::NewTab(
            cwd,
            terminal_action,
            Some(tab_layout),
            tab_id,
            initial_panes,
            block_on_first_terminal,
            should_change_focus_to_new_tab,
            client_id,
            completion_tx,
        ))
    }
    pub(crate) fn wait_for_pane_exit(&mut self, pane_id: PaneId, waiter: NotificationEnd) {
        let mut waiter = Some(waiter);
        for tab in self.tabs.values_mut() {
            if let Some(pane) = tab.get_pane_with_id_mut(pane_id) {
                if let Some(mut refused) = waiter.take().and_then(|w| pane.attach_exit_waiter(w)) {
                    refused.set_error_message(format!(
                        "Something else is already waiting for pane {:?}",
                        pane_id
                    ));
                }
                return;
            }
        }
        if let Some(mut waiter) = waiter {
            waiter.set_error_message(format!("There is no pane {:?} in this session", pane_id));
        }
    }
    pub fn handle_mouse_event(&mut self, event: MouseEvent, client_id: ClientId) {
        let is_bare_motion = event.event_type == MouseEventType::Motion
            && !event.left
            && !event.right
            && !event.middle
            && !event.wheel_up
            && !event.wheel_down;
        let active_pane_id_before = self
            .get_active_tab(client_id)
            .ok()
            .and_then(|tab| tab.get_active_pane_id(client_id));
        let active_pane_was_scrolled = self.active_pane_is_scrolled(client_id);
        let mousebinds = self
            .client_mousebinds
            .get(&client_id)
            .unwrap_or(&self.default_mousebinds)
            .clone();
        match self.get_active_tab_mut(client_id).and_then(|tab| {
            tab.handle_mouse_event_with_passthrough(&event, client_id, None, mousebinds)
        }) {
            Ok(mouse_effect) => {
                let mut should_render = false;
                if let Some(actions) = mouse_effect.run_actions.clone() {
                    self.run_mouse_bound_actions(actions, client_id);
                }
                if mouse_effect.state_changed {
                    if !is_bare_motion {
                        let _ = self.log_and_report_session_state();
                    }
                    let active_pane_id_after = self
                        .get_active_tab(client_id)
                        .ok()
                        .and_then(|tab| tab.get_active_pane_id(client_id));
                    if active_pane_id_before.is_some()
                        && active_pane_id_before != active_pane_id_after
                    {
                        self.clear_bell_for_focused_pane(client_id);
                        // A mouse focus change (click, click-through, focus-follows-mouse)
                        // syncs the scroll mode too, same as a keyboard focus move.
                        let _ = self.sync_scroll_mode_on_focus(client_id);
                    }
                    should_render = true;
                }
                if !mouse_effect.leave_clipboard_message && !is_bare_motion {
                    should_render = true;
                }
                let _ =
                    self.sync_scroll_mode_if_scroll_changed(client_id, active_pane_was_scrolled);
                if should_render {
                    self.render().non_fatal();
                }
            },
            Err(e) => {
                log::error!("Failed to process MouseEvent: {}", e);
            },
        }
    }
    fn run_mouse_bound_actions(&self, actions: Vec<Action>, client_id: ClientId) {
        let senders = self.bus.senders.clone();
        let default_mode = self
            .mode_info
            .get(&client_id)
            .and_then(|mode_info| mode_info.base_mode)
            .unwrap_or_else(|| self.base_input_mode());
        let default_shell = self.configured_default_shell.clone().map(|command| {
            TerminalAction::RunCommand(RunCommand {
                command,
                use_terminal_title: true,
                ..Default::default()
            })
        });
        std::thread::spawn(move || {
            for action in actions {
                if let Err(e) = crate::route::route_bound_mouse_action(
                    action,
                    client_id,
                    senders.clone(),
                    default_shell.clone(),
                    default_mode,
                ) {
                    log::error!("Failed to run a mouse-bound action: {:?}", e);
                }
            }
        });
    }
    fn get_layout_metadata(
        &self,
        default_shell: Option<PathBuf>,
        tab_index: Option<usize>,
    ) -> SessionLayoutMetadata {
        let mut session_layout_metadata = SessionLayoutMetadata::new(self.default_layout.clone());
        if let Some(default_shell) = default_shell {
            session_layout_metadata.update_default_shell(default_shell);
        }
        let first_client_id = self.get_first_client_id();
        let active_tab_index =
            first_client_id.and_then(|client_id| self.active_tab_ids.get(&client_id));

        // Filter tabs based on optional tab_index parameter
        let mut tabs_to_process: Vec<_> = self
            .tabs
            .iter()
            .filter(|(idx, _)| tab_index.map_or(true, |target| **idx == target))
            .collect();
        tabs_to_process.sort_by_key(|(_, tab)| tab.position);

        for (tab_index, tab) in tabs_to_process {
            let tab_is_focused = active_tab_index == Some(&tab_index);
            let mut suppressed_panes = HashMap::new();
            for (triggering_pane_id, p) in tab.get_suppressed_panes() {
                suppressed_panes.insert(*triggering_pane_id, p);
            }

            let all_connected_clients: Vec<ClientId> = self
                .connected_clients
                .borrow()
                .iter()
                .copied()
                .filter(|c| self.active_tab_ids.get(&c) == Some(&tab_index))
                .collect();

            let mut active_pane_ids: HashMap<ClientId, Option<PaneId>> = HashMap::new();
            for connected_client_id in &all_connected_clients {
                active_pane_ids.insert(
                    *connected_client_id,
                    tab.get_active_pane_id(*connected_client_id),
                );
            }

            let tiled_panes: Vec<PaneLayoutMetadata> = tab
                .get_tiled_panes()
                .map(|(pane_id, p)| {
                    // here we look to see if this pane triggers any suppressed pane,
                    // and if so we take that suppressed pane - we do this because this
                    // is currently only the case the scrollback editing panes, and
                    // when dumping the layout we want the "real" pane and not the
                    // editor pane
                    let (pane_id, p) = match suppressed_panes.remove(pane_id) {
                        Some((is_scrollback_editor, suppressed_pane)) if *is_scrollback_editor => {
                            (suppressed_pane.pid(), suppressed_pane)
                        },
                        _ => (*pane_id, p),
                    };
                    (pane_id, p, p.position_and_size())
                })
                .map(|(pane_id, p, geom)| {
                    let focused_clients: Vec<ClientId> = active_pane_ids
                        .iter()
                        .filter_map(|(c_id, p_id)| {
                            p_id.and_then(|p_id| if p_id == pane_id { Some(*c_id) } else { None })
                        })
                        .collect();
                    let (default_fg, default_bg) = p.get_pane_default_colors();
                    PaneLayoutMetadata::new(
                        pane_id,
                        geom,
                        p.borderless(),
                        p.invoked_with().clone(),
                        p.custom_title(),
                        !focused_clients.is_empty(),
                        if self.serialize_pane_viewport {
                            p.serialize(self.scrollback_lines_to_serialize)
                        } else {
                            None
                        },
                        focused_clients,
                        default_fg,
                        default_bg,
                        p.border_style_override(),
                    )
                })
                .collect();
            session_layout_metadata.add_tab(tab.name.clone(), tab_is_focused, tiled_panes);
        }
        session_layout_metadata
    }
    fn connected_clients_contains(&self, client_id: &ClientId) -> bool {
        self.connected_clients.borrow().contains(client_id)
    }
    fn get_active_pane_id(&self, client_id: &ClientId) -> Option<PaneId> {
        let active_tab = self.get_active_tab(*client_id).ok()?;
        active_tab.get_active_pane_id(*client_id)
    }

    fn pane_title(&self, pane_id: PaneId) -> Option<String> {
        self.tabs
            .values()
            .find_map(|tab| tab.get_pane_with_id(pane_id))
            .map(|pane| pane.current_title())
    }

    fn get_tab_info(&self, tab_id: usize) -> Option<TabInfo> {
        // Look up tab by its stable ID
        self.tabs.get(&tab_id).map(|tab| {
            let all_focused_clients: Vec<ClientId> = self
                .active_tab_ids
                .iter()
                .filter(|(_c_id, active_tab_id)| **active_tab_id == tab.id)
                .map(|(c_id, _)| c_id)
                .copied()
                .collect();
            let tab_viewport = tab.get_viewport();
            let tab_display_area = tab.get_display_area();
            let selectable_tiled_panes_count = tab.get_selectable_tiled_panes_count();

            TabInfo {
                position: tab.position,
                name: tab.name.clone(),
                active: self.active_tab_ids.values().any(|i| i == &tab.id),
                panes_to_hide: tab.panes_to_hide_count(),
                is_fullscreen_active: tab.is_fullscreen_active(),
                is_sync_panes_active: tab.is_sync_panes_active(),
                other_focused_client_slots: self.display_slots_of_clients(&all_focused_clients),
                other_focused_clients: all_focused_clients,
                viewport_rows: tab_viewport.rows,
                viewport_columns: tab_viewport.cols,
                display_area_rows: tab_display_area.rows,
                display_area_columns: tab_display_area.cols,
                selectable_tiled_panes_count,
                tab_id: tab.id,
                has_bell_notification: tab.tab_has_pending_bell
                    && !self.active_tab_ids.values().any(|i| i == &tab.id),
                is_flashing_bell: tab.tab_bell_flash
                    && !self.active_tab_ids.values().any(|i| i == &tab.id),
            }
        })
    }

    fn update_active_pane_ids(&mut self) {
        let connected_clients: Vec<ClientId> =
            self.connected_clients.borrow().iter().copied().collect();
        for client_id in connected_clients {
            if let Some(active_pane_id) = self.get_active_pane_id(&client_id) {
                let active_pane_id: PaneId = active_pane_id.into();
                let history = self.pane_history.entry(client_id).or_insert_with(|| vec![]);
                history.retain(|e| e != &active_pane_id);
                history.push(active_pane_id.into());
            }
        }
    }
}

#[cfg(not(test))]
fn get_default_editor() -> Option<PathBuf> {
    std::env::var("EDITOR")
        .or_else(|_| std::env::var("VISUAL"))
        .map(|e| PathBuf::from(e))
        .ok()
}

#[cfg(test)]
fn get_default_editor() -> Option<PathBuf> {
    None
}

fn find_already_running_panes(
    tiled_layout: &TiledPaneLayout,
    active_tab: &Tab,
) -> Vec<Option<Run>> {
    let mut layout_tiled_instructions = tiled_layout.extract_run_instructions();
    let running_tiled_instructions: Vec<Option<Run>> = active_tab
        .get_tiled_panes()
        .map(|(_, pane)| pane.invoked_with().clone())
        .collect();

    let mut tiled_to_ignore = Vec::new();
    for running_instr in running_tiled_instructions {
        if let Some(pos) = layout_tiled_instructions
            .iter()
            .position(|layout_instr| layout_instr == &running_instr)
        {
            layout_tiled_instructions.remove(pos);
            tiled_to_ignore.push(running_instr);
        }
    }

    tiled_to_ignore
}

const MAX_REMEMBERED_PANES_NEVER_CREATED: usize = 1024;

fn mark_action_as_failed(completion: &mut Option<NotificationEnd>, error_message: &str) {
    if let Some(completion) = completion.as_mut() {
        completion.set_exit_status(1);
        completion.set_error_message(error_message.to_owned());
    }
}

// The box is here in order to make the
// NewClient enum smaller
#[allow(clippy::boxed_local)]
fn ui_update_needed(result: Result<bool>) -> bool {
    match result {
        Ok(should_update_ui) => should_update_ui,
        Err(e) => {
            Err::<(), _>(e).non_fatal();
            false
        },
    }
}

pub(crate) fn screen_thread_main(
    bus: Bus<ScreenInstruction>,
    max_panes: Option<usize>,
    client_attributes: ClientAttributes,
    config: Config,
    debug: bool,
    default_layout: Box<Layout>,
    default_keybinds: SharedKeybinds,
    session_id: String,
) -> Result<()> {
    // Resolve `theme_dark` / `theme_light` to concrete `Styling` from the
    // bundled themes BEFORE `config.options` is moved out below. These
    // populate Screen's auto-switch state at startup; runtime updates
    // continue to flow through `propagate_configuration_changes`.
    let host_theme_dark_styling = config.theme_dark().map(|theme| theme.palette);
    let host_theme_light_styling = config.theme_light().map(|theme| theme.palette);
    if config.options.theme_dark.is_some() && host_theme_dark_styling.is_none() {
        log::warn!(
            "theme_dark='{}' not found in themes; auto-theme switch disabled for dark.",
            config.options.theme_dark.as_deref().unwrap_or("?")
        );
    }
    if config.options.theme_light.is_some() && host_theme_light_styling.is_none() {
        log::warn!(
            "theme_light='{}' not found in themes; auto-theme switch disabled for light.",
            config.options.theme_light.as_deref().unwrap_or("?")
        );
    }

    let explicit_theme_hue = config.options.explicit_theme_hue;

    let config_options = config.options;
    let arrow_fonts = !config_options.simplified_ui.unwrap_or_default();
    let pane_frame_style = PaneFrameStyle::from_options(&config_options);
    let session_serialization = config_options.session_serialization.unwrap_or(true);
    let serialize_pane_viewport = config_options.serialize_pane_viewport.unwrap_or(false);
    let scrollback_lines_to_serialize = config_options.scrollback_lines_to_serialize;
    let session_is_mirrored = config_options.mirror_session.unwrap_or(false);
    let layout_dir = config_options.layout_dir;
    let configured_default_shell = config_options.default_shell.clone();
    #[cfg(test)]
    let default_shell = config_options
        .default_shell
        .clone()
        .unwrap_or(PathBuf::from("/bin/sh"));
    #[cfg(not(test))]
    let default_shell = config_options
        .default_shell
        .clone()
        .unwrap_or_else(|| get_default_shell());
    let default_editor = config_options
        .scrollback_editor
        .clone()
        .or_else(|| get_default_editor());
    let default_layout_name = config_options
        .default_layout
        .map(|l| format!("{}", l.display()));
    let copy_options = CopyOptions::new(
        config_options.copy_command,
        config_options.copy_clipboard.unwrap_or_default(),
        config_options.copy_on_select.unwrap_or(true),
    );
    let styled_underlines = config_options.styled_underlines.unwrap_or(true);
    let osc8_hyperlinks = config_options.osc8_hyperlinks.unwrap_or(true);
    let explicitly_disable_kitty_keyboard_protocol = config_options
        .support_kitty_keyboard_protocol
        .map(|e| !e) // this is due to the config options wording, if
        // "support_kitty_keyboard_protocol" is true,
        // explicitly_disable_kitty_keyboard_protocol is false and vice versa
        .unwrap_or(false); // by default, we try to support this if the terminal supports it and
                           // the program running inside a pane requests it
    let support_kitty_graphics_protocol = config_options
        .support_kitty_graphics_protocol
        .unwrap_or(true);
    let osc133_command_selection = config_options.osc133_command_selection.unwrap_or(true);
    let word_separators = config_options
        .word_separators
        .clone()
        .unwrap_or_else(|| DEFAULT_WORD_SEPARATORS.to_owned());
    let mouse_scroll_resize = config_options.mouse_scroll_resize.unwrap_or(true);
    let scroll_mode_sync = config_options.scroll_mode_sync.unwrap_or(true);
    let visual_bell = config_options.visual_bell.unwrap_or(true);
    let focus_follows_mouse = config_options.focus_follows_mouse.unwrap_or(false);
    let mouse_click_through = config_options.mouse_click_through.unwrap_or(false);
    let dangerously_enable_paste_buffer_read = config_options
        .dangerously_enable_paste_buffer_read
        .unwrap_or(false);

    let thread_senders = bus.senders.clone();
    let mut screen = Screen::new(
        bus,
        &client_attributes,
        max_panes,
        get_mode_info(
            config_options.default_mode.unwrap_or_default(),
            &client_attributes,
            &Keybinds::default(),
            config_options.default_mode,
        ),
        pane_frame_style,
        session_is_mirrored,
        copy_options,
        debug,
        default_layout,
        default_layout_name,
        default_shell,
        session_serialization,
        serialize_pane_viewport,
        scrollback_lines_to_serialize,
        styled_underlines,
        osc8_hyperlinks,
        arrow_fonts,
        layout_dir,
        explicitly_disable_kitty_keyboard_protocol,
        support_kitty_graphics_protocol,
        default_editor,
        osc133_command_selection,
        word_separators,
        mouse_scroll_resize,
        scroll_mode_sync,
        visual_bell,
        focus_follows_mouse,
        mouse_click_through,
        session_id,
    );
    screen.default_keybinds = default_keybinds;
    screen.default_mousebinds = config.mousebinds.clone();
    screen.configured_default_shell = configured_default_shell;
    screen.host_theme_dark_styling = host_theme_dark_styling;
    screen.host_theme_light_styling = host_theme_light_styling;
    screen.paste_buffer_read_enabled = dangerously_enable_paste_buffer_read;
    screen.update_grapheme_clusters(config_options.grapheme_clusters.unwrap_or(true));
    screen.on_quit = config_options.on_quit.unwrap_or_default();
    if explicit_theme_hue.is_some() {
        screen
            .apply_configured_explicit_theme_hue(explicit_theme_hue)
            .non_fatal();
    } else {
        screen.resolve_default_theme_mode().non_fatal();
    }

    let mut pending_tab_ids: HashSet<usize> = HashSet::new();
    let mut pending_tab_switches: HashSet<(usize, ClientId)> = HashSet::new(); // usize is the
                                                                               // tab_index
    let mut pending_events_waiting_for_tab: Vec<ScreenInstruction> = vec![];
    let mut pending_events_waiting_for_client: Vec<ScreenInstruction> = vec![];
    let mut pending_events_waiting_for_pane: HashMap<PaneId, Vec<ScreenInstruction>> =
        HashMap::new();
    loop {
        let (event, mut err_ctx) = screen
            .bus
            .recv()
            .context("failed to receive event on channel")?;
        let screen_context: ScreenContext = (&event).into();
        err_ctx.add_call(ContextType::Screen(screen_context));

        // here we start caching resizes, so that we'll send them in bulk at the end of each event
        // when this cache is Dropped, for more information, see the comments in PtyWriter
        let _resize_cache = ResizeCache::new(thread_senders.clone());

        match event {
            ScreenInstruction::PtyBytes(pid, vte_bytes) => {
                if let Some(vte_bytes) = screen.apply_pty_bytes(pid, vte_bytes)? {
                    if !screen.pane_will_never_be_created(&PaneId::Terminal(pid)) {
                        pending_events_waiting_for_pane
                            .entry(PaneId::Terminal(pid))
                            .or_default()
                            .push(ScreenInstruction::PtyBytes(pid, vte_bytes));
                    }
                }
            },
            ScreenInstruction::Render => {
                screen.render()?;
            },
            ScreenInstruction::SendVteInstructionToClients(client_ids, vte_instruction) => {
                screen.queue_vte_instruction_for_clients(client_ids, vte_instruction);
                screen.render()?;
            },
            ScreenInstruction::RenderToClients => {
                // render_blocker.can_render() returning true means that either all pending plugins
                // (only those waiting for a new tab layout to be applied!) have been rendered or
                // that a 100ms timeout has been reached (more info in the RenderBlocker comment)
                screen.render_to_clients()?;
            },
            ScreenInstruction::NewPane(
                pid,
                initial_pane_title,
                hold_for_command,
                invoked_with,
                new_pane_placement,
                start_suppressed,
                client_or_tab_index,
                mut completion_tx,
                set_blocking,
            ) => {
                completion_tx.as_mut().map(|c| c.set_affected_pane_id(pid));

                let (blocking_notification, mut completion_tx) = if set_blocking {
                    (completion_tx, None)
                } else {
                    (None, completion_tx)
                };

                match client_or_tab_index {
                    ClientTabIndexOrPaneId::ClientId(client_id)
                    | ClientTabIndexOrPaneId::ClientIdNoFocus(client_id) => {
                        let should_focus_pane =
                            matches!(client_or_tab_index, ClientTabIndexOrPaneId::ClientId(_));
                        let mut blocking_notification = blocking_notification;
                        let mut found_tab = false;
                        active_tab_and_connected_client_id_with_first_tab_fallback!(screen, client_id, |tab: &mut Tab, client_id: Option<ClientId>| {
                            found_tab = true;
                            tab.new_pane(pid,
                               initial_pane_title,
                               invoked_with,
                               start_suppressed,
                               should_focus_pane,
                               new_pane_placement,
                               client_id,
                               blocking_notification.take()
                           )
                        }, ?);
                        if !found_tab {
                            screen.close_pane_that_was_not_created(
                                pid,
                                blocking_notification.take(),
                                PaneNotCreatedReason::TabNotFound,
                            );
                        }
                        if let Some(hold_for_command) = hold_for_command {
                            let is_first_run = true;
                            active_tab_and_connected_client_id_with_first_tab_fallback!(
                                screen,
                                client_id,
                                |tab: &mut Tab, _client_id: Option<ClientId>| tab.hold_pane(
                                    pid,
                                    None,
                                    is_first_run,
                                    hold_for_command
                                )
                            )
                        }
                        if should_focus_pane {
                            screen.sync_scroll_mode_on_focus(client_id)?;
                        }
                    },
                    ClientTabIndexOrPaneId::TabIndex(tab_index)
                    | ClientTabIndexOrPaneId::TabIndexNoFocus(tab_index) => {
                        let should_focus_pane =
                            matches!(client_or_tab_index, ClientTabIndexOrPaneId::TabIndex(_));
                        // Some placements (directional split) need a client_id to
                        // know which pane to split relative to. Only resolve one
                        // when required.
                        let needs_client_id = matches!(
                            new_pane_placement,
                            NewPanePlacement::Tiled {
                                direction: Some(_),
                                ..
                            }
                        );
                        let client_id = if needs_client_id {
                            screen
                                .active_tab_ids
                                .iter()
                                .find(|(_, tid)| **tid == tab_index)
                                .map(|(cid, _)| *cid)
                                .or_else(|| screen.active_tab_ids.keys().next().copied())
                        } else {
                            None
                        };
                        if let Some(active_tab) = screen.tabs.get_mut(&tab_index) {
                            active_tab.new_pane(
                                pid,
                                initial_pane_title,
                                invoked_with,
                                start_suppressed,
                                should_focus_pane,
                                new_pane_placement,
                                client_id,
                                blocking_notification,
                            )?;
                            if let Some(hold_for_command) = hold_for_command {
                                let is_first_run = true;
                                active_tab.hold_pane(pid, None, is_first_run, hold_for_command);
                            }
                        } else {
                            log::error!("Tab index not found: {:?}", tab_index);
                            screen.close_pane_that_was_not_created(
                                pid,
                                blocking_notification,
                                PaneNotCreatedReason::TabNotFound,
                            );
                        }
                    },
                    ClientTabIndexOrPaneId::PaneId(pane_id) => {
                        let mut blocking_notification = blocking_notification;
                        let mut found = false;
                        let all_tabs = screen.get_tabs_mut();
                        let should_focus_pane = false;
                        for tab in all_tabs.values_mut() {
                            if tab.has_pane_with_pid(&pane_id) {
                                match new_pane_placement {
                                    NewPanePlacement::Tiled {
                                        direction: Some(direction),
                                        borderless,
                                        border_style: None,
                                    } => {
                                        if direction == Direction::Left
                                            || direction == Direction::Right
                                        {
                                            tab.vertical_split_of_pane_id(
                                                pid,
                                                initial_pane_title,
                                                invoked_with,
                                                pane_id,
                                                blocking_notification.take(),
                                                borderless,
                                            )?;
                                        } else {
                                            tab.horizontal_split_of_pane_id(
                                                pid,
                                                initial_pane_title,
                                                invoked_with,
                                                pane_id,
                                                blocking_notification.take(),
                                                borderless,
                                            )?;
                                        }
                                    },
                                    _ => {
                                        tab.new_pane(
                                            pid,
                                            initial_pane_title,
                                            invoked_with,
                                            start_suppressed,
                                            should_focus_pane,
                                            new_pane_placement,
                                            None,
                                            blocking_notification.take(),
                                        )?;
                                    },
                                }
                                if let Some(hold_for_command) = hold_for_command {
                                    let is_first_run = true;
                                    tab.hold_pane(pid, None, is_first_run, hold_for_command);
                                }
                                found = true;
                                break;
                            }
                        }
                        if !found {
                            log::error!(
                                "Failed to find tab containing pane with id: {:?}",
                                pane_id
                            );
                            screen.close_pane_that_was_not_created(
                                pid,
                                blocking_notification,
                                PaneNotCreatedReason::TargetPaneNotFound,
                            );
                        }
                    },
                };
                screen.finish_pane_creation(
                    pid,
                    &mut completion_tx,
                    &mut pending_events_waiting_for_pane,
                );
                drop(completion_tx);
                screen.log_and_report_session_state()?;

                screen.render()?;
            },
            ScreenInstruction::OpenInPlaceEditor(pid, client_tab_index_or_pane_id) => {
                match client_tab_index_or_pane_id {
                    ClientTabIndexOrPaneId::ClientId(client_id)
                    | ClientTabIndexOrPaneId::ClientIdNoFocus(client_id) => {
                        match screen.get_active_tab_mut(client_id) {
                            Ok(tab) => tab
                                .replace_active_pane_with_editor_pane(pid, client_id)
                                .non_fatal(),
                            Err(err) => {
                                Err::<(), _>(err).non_fatal();
                                screen.close_pane_that_was_not_created(
                                    pid,
                                    None,
                                    PaneNotCreatedReason::TabNotFound,
                                );
                            },
                        }
                        screen.log_and_report_session_state()?;
                    },
                    ClientTabIndexOrPaneId::TabIndex(_tab_index)
                    | ClientTabIndexOrPaneId::TabIndexNoFocus(_tab_index) => {
                        log::error!("Cannot OpenInPlaceEditor with a TabIndex");
                        screen.close_pane_that_was_not_created(
                            pid,
                            None,
                            PaneNotCreatedReason::PaneToReplaceNotFound,
                        );
                    },
                    ClientTabIndexOrPaneId::PaneId(pane_id_to_replace) => {
                        let mut found = false;
                        let all_tabs = screen.get_tabs_mut();
                        for tab in all_tabs.values_mut() {
                            if tab.has_pane_with_pid(&pane_id_to_replace) {
                                tab.replace_pane_with_editor_pane(pid, pane_id_to_replace)
                                    .non_fatal();
                                found = true;
                                break;
                            }
                        }
                        if found {
                            screen.log_and_report_session_state()?;
                        } else {
                            log::error!(
                                "Could not find pane with id {:?} to replace",
                                pane_id_to_replace
                            );
                            screen.close_pane_that_was_not_created(
                                pid,
                                None,
                                PaneNotCreatedReason::PaneToReplaceNotFound,
                            );
                        }
                    },
                }

                screen.finish_pane_creation(pid, &mut None, &mut pending_events_waiting_for_pane);

                screen.render()?;
            },
            ScreenInstruction::WriteCharacter(
                key_with_modifier,
                raw_bytes,
                is_kitty_keyboard_protocol,
                client_id,
                _completion_tx, // the action ends here, dropping this will release anything
                                // waiting for it
            ) => {
                let mut state_changed = false;
                let client_input_mode = screen.get_client_input_mode(client_id);
                match client_input_mode {
                    Some(InputMode::RenameTab) => {
                        if !(raw_bytes == BRACKETED_PASTE_BEGIN || raw_bytes == BRACKETED_PASTE_END)
                        {
                            screen.update_active_tab_name(raw_bytes, client_id)?;
                            state_changed = true;
                        }
                    },
                    Some(InputMode::RenameSession) => {
                        if !(raw_bytes == BRACKETED_PASTE_BEGIN || raw_bytes == BRACKETED_PASTE_END)
                        {
                            screen.update_session_name_draft(raw_bytes, client_id)?;
                            state_changed = true;
                        }
                    },
                    Some(InputMode::RenamePane)
                        if screen.rename_pane_targets.contains_key(&client_id) =>
                    {
                        if !(raw_bytes == BRACKETED_PASTE_BEGIN || raw_bytes == BRACKETED_PASTE_END)
                        {
                            screen.update_rename_target_pane_name(raw_bytes, client_id);
                            state_changed = true;
                        }
                    },
                    _ => {
                        active_tab_and_connected_client_id!(
                            screen,
                            client_id,
                            |tab: &mut Tab, client_id: ClientId| {
                                match client_input_mode {
                                    Some(InputMode::EnterSearch) => {
                                        if !(raw_bytes == BRACKETED_PASTE_BEGIN
                                            || raw_bytes == BRACKETED_PASTE_END)
                                        {
                                            if let Err(e) =
                                                tab.update_search_term(raw_bytes, client_id)
                                            {
                                                log::error!("{}", e);
                                            }
                                        }
                                        state_changed = true;
                                    },
                                    Some(InputMode::RenamePane) => {
                                        if !(raw_bytes == BRACKETED_PASTE_BEGIN
                                            || raw_bytes == BRACKETED_PASTE_END)
                                        {
                                            if let Err(e) =
                                                tab.update_active_pane_name(raw_bytes, client_id)
                                            {
                                                log::error!("{}", e);
                                            }
                                            state_changed = true;
                                        }
                                    },
                                    _ => {
                                        let write_result = match tab.is_sync_panes_active() {
                                            true => tab.write_to_terminals_on_current_tab(
                                                &key_with_modifier,
                                                raw_bytes,
                                                is_kitty_keyboard_protocol,
                                                client_id,
                                            ),
                                            false => tab.write_to_active_terminal(
                                                &key_with_modifier,
                                                raw_bytes,
                                                is_kitty_keyboard_protocol,
                                                client_id,
                                            ),
                                        };
                                        if let Ok(true) = write_result {
                                            state_changed = true;
                                        }
                                    },
                                }
                            }
                        );
                    },
                };
                if state_changed {
                    screen.log_and_report_session_state()?;
                }
                screen.render()?;
            },
            ScreenInstruction::Resize(client_id, strategy, mut completion_tx) => {
                let mut resize_result = Ok(());
                active_tab_and_connected_client_id!(
                    screen,
                    client_id,
                    |tab: &mut Tab, client_id: ClientId| {
                        resize_result = tab.resize(client_id, strategy);
                    }
                );
                if let Err(e) = resize_result {
                    let error_message = format!("Failed to resize pane: {}", e);
                    Err::<(), _>(e).non_fatal();
                    if let Some(completion_tx) = completion_tx.as_mut() {
                        completion_tx.set_exit_status(1);
                        completion_tx.set_error_message(error_message);
                    }
                }
                drop(completion_tx);
                screen.render()?;
                screen.log_and_report_session_state()?;
            },
            ScreenInstruction::SwitchFocus(client_id, _completion_tx) => {
                active_tab_and_connected_client_id!(
                    screen,
                    client_id,
                    |tab: &mut Tab, client_id: ClientId| tab.focus_next_pane(client_id)
                );
                screen.sync_scroll_mode_on_focus(client_id)?;
                screen.render()?;
                screen.log_and_report_session_state()?;
            },
            ScreenInstruction::FocusNextPane(client_id, mut _completion_tx) => {
                if screen.get_first_client_id().is_none() {
                    log::error!("No connected clients to change focus for");
                    if let Some(ref mut c) = _completion_tx {
                        c.set_exit_status(1);
                        c.set_error_message("No connected clients to change focus for".to_string());
                    }
                } else {
                    let old_pane_id = screen.get_active_pane_id(&client_id);
                    active_tab_and_connected_client_id!(
                        screen,
                        client_id,
                        |tab: &mut Tab, client_id: ClientId| tab.focus_next_pane(client_id)
                    );
                    let new_pane_id = screen.get_active_pane_id(&client_id);
                    screen.sync_scroll_mode_on_focus(client_id)?;
                    screen.render()?;
                    if old_pane_id != new_pane_id {
                        screen.log_and_report_session_state()?;
                    }
                }
            },
            ScreenInstruction::FocusPreviousPane(client_id, mut _completion_tx) => {
                if screen.get_first_client_id().is_none() {
                    log::error!("No connected clients to change focus for");
                    if let Some(ref mut c) = _completion_tx {
                        c.set_exit_status(1);
                        c.set_error_message("No connected clients to change focus for".to_string());
                    }
                } else {
                    active_tab_and_connected_client_id!(
                        screen,
                        client_id,
                        |tab: &mut Tab, client_id: ClientId| tab.focus_previous_pane(client_id)
                    );
                    screen.sync_scroll_mode_on_focus(client_id)?;
                    screen.render()?;
                    screen.log_and_report_session_state()?;
                }
            },
            ScreenInstruction::FocusLastPane(client_id, _completion_tx) => {
                active_tab_and_connected_client_id!(
                    screen,
                    client_id,
                    |tab: &mut Tab, client_id: ClientId| tab.focus_last_pane(client_id)
                );
                screen.sync_scroll_mode_on_focus(client_id)?;
                screen.render()?;
                screen.log_and_report_session_state()?;
            },
            ScreenInstruction::MoveFocusLeft(client_id, mut _completion_tx) => {
                if screen.get_first_client_id().is_none() {
                    log::error!("No connected clients to move focus for");
                    if let Some(ref mut c) = _completion_tx {
                        c.set_exit_status(1);
                        c.set_error_message("No connected clients to move focus for".to_string());
                    }
                } else {
                    let old_pane_id = screen.get_active_pane_id(&client_id);
                    active_tab_and_connected_client_id!(
                        screen,
                        client_id,
                        |tab: &mut Tab, client_id: ClientId| tab.move_focus_left(client_id),
                        ?
                    );
                    let new_pane_id = screen.get_active_pane_id(&client_id);
                    if let (Some(old), Some(new)) = (old_pane_id, new_pane_id) {
                        if old == new {
                        } else {
                        }
                    }
                    screen.clear_bell_for_focused_pane(client_id);
                    screen.sync_scroll_mode_on_focus(client_id)?;
                    screen.render()?;
                    screen.log_and_report_session_state()?;
                }
            },
            ScreenInstruction::MoveFocusLeftOrPreviousTab(client_id, mut _completion_tx) => {
                if screen.get_first_client_id().is_none() {
                    log::error!("No connected clients to move focus for");
                    if let Some(ref mut c) = _completion_tx {
                        c.set_exit_status(1);
                        c.set_error_message("No connected clients to move focus for".to_string());
                    }
                } else {
                    let old_pane_id = screen.get_active_pane_id(&client_id);
                    screen.move_focus_left_or_previous_tab(client_id)?;
                    let new_pane_id = screen.get_active_pane_id(&client_id);
                    if let (Some(old), Some(new)) = (old_pane_id, new_pane_id) {
                        if old != new {}
                    }
                    screen.clear_bell_for_focused_pane(client_id);
                    screen.sync_scroll_mode_on_focus(client_id)?;
                    screen.render()?;
                    screen.log_and_report_session_state()?;
                }
            },
            ScreenInstruction::MoveFocusDown(client_id, mut _completion_tx) => {
                if screen.get_first_client_id().is_none() {
                    log::error!("No connected clients to move focus for");
                    if let Some(ref mut c) = _completion_tx {
                        c.set_exit_status(1);
                        c.set_error_message("No connected clients to move focus for".to_string());
                    }
                } else {
                    let old_pane_id = screen.get_active_pane_id(&client_id);
                    active_tab_and_connected_client_id!(
                        screen,
                        client_id,
                        |tab: &mut Tab, client_id: ClientId| tab.move_focus_down(client_id),
                        ?
                    );
                    let new_pane_id = screen.get_active_pane_id(&client_id);
                    if let (Some(old), Some(new)) = (old_pane_id, new_pane_id) {
                        if old == new {
                        } else {
                        }
                    }
                    screen.clear_bell_for_focused_pane(client_id);
                    screen.sync_scroll_mode_on_focus(client_id)?;
                    screen.render()?;
                    screen.log_and_report_session_state()?;
                }
            },
            ScreenInstruction::MoveFocusRight(client_id, mut _completion_tx) => {
                if screen.get_first_client_id().is_none() {
                    log::error!("No connected clients to move focus for");
                    if let Some(ref mut c) = _completion_tx {
                        c.set_exit_status(1);
                        c.set_error_message("No connected clients to move focus for".to_string());
                    }
                } else {
                    let old_pane_id = screen.get_active_pane_id(&client_id);
                    active_tab_and_connected_client_id!(
                        screen,
                        client_id,
                        |tab: &mut Tab, client_id: ClientId| tab.move_focus_right(client_id),
                        ?
                    );
                    let new_pane_id = screen.get_active_pane_id(&client_id);
                    if let (Some(old), Some(new)) = (old_pane_id, new_pane_id) {
                        if old == new {
                        } else {
                        }
                    }
                    screen.clear_bell_for_focused_pane(client_id);
                    screen.sync_scroll_mode_on_focus(client_id)?;
                    screen.render()?;
                    screen.log_and_report_session_state()?;
                }
            },
            ScreenInstruction::MoveFocusRightOrNextTab(client_id, mut _completion_tx) => {
                if screen.get_first_client_id().is_none() {
                    log::error!("No connected clients to move focus for");
                    if let Some(ref mut c) = _completion_tx {
                        c.set_exit_status(1);
                        c.set_error_message("No connected clients to move focus for".to_string());
                    }
                } else {
                    let old_pane_id = screen.get_active_pane_id(&client_id);
                    screen.move_focus_right_or_next_tab(client_id)?;
                    let new_pane_id = screen.get_active_pane_id(&client_id);
                    if let (Some(old), Some(new)) = (old_pane_id, new_pane_id) {
                        if old != new {}
                    }
                    screen.clear_bell_for_focused_pane(client_id);
                    screen.sync_scroll_mode_on_focus(client_id)?;
                    screen.render()?;
                    screen.log_and_report_session_state()?;
                }
            },
            ScreenInstruction::MoveFocusUp(client_id, mut _completion_tx) => {
                if screen.get_first_client_id().is_none() {
                    log::error!("No connected clients to move focus for");
                    if let Some(ref mut c) = _completion_tx {
                        c.set_exit_status(1);
                        c.set_error_message("No connected clients to move focus for".to_string());
                    }
                } else {
                    let old_pane_id = screen.get_active_pane_id(&client_id);
                    active_tab_and_connected_client_id!(
                        screen,
                        client_id,
                        |tab: &mut Tab, client_id: ClientId| tab.move_focus_up(client_id),
                        ?
                    );
                    let new_pane_id = screen.get_active_pane_id(&client_id);
                    if let (Some(old), Some(new)) = (old_pane_id, new_pane_id) {
                        if old == new {
                        } else {
                        }
                    }
                    screen.clear_bell_for_focused_pane(client_id);
                    screen.sync_scroll_mode_on_focus(client_id)?;
                    screen.render()?;
                    screen.log_and_report_session_state()?;
                }
            },
            ScreenInstruction::ClearScreen(
                client_id,
                _completion_tx, // the action ends here, dropping this will release anything
                                // waiting for it
            ) => {
                active_tab_and_connected_client_id!(
                    screen,
                    client_id,
                    |tab: &mut Tab, client_id: ClientId| tab.clear_active_terminal_screen(
                        client_id,
                    ),
                    ?
                );
                screen.render()?;
            },
            ScreenInstruction::DumpScreen(
                file,
                client_id,
                full,
                pane_id,
                completion_tx,
                cli_client_id,
                ansi,
            ) => {
                match file {
                    Some(file_path) => {
                        // Write dump to file (existing behavior)
                        match pane_id {
                            Some(pane_id) => {
                                for tab in screen.get_tabs_mut().values_mut() {
                                    if tab.has_pane_with_pid(&pane_id) {
                                        if ansi {
                                            tab.dump_with_ansi_terminal_screen(
                                                Some(file_path.clone()),
                                                pane_id,
                                                full,
                                            )?;
                                        } else {
                                            tab.dump_terminal_screen(
                                                Some(file_path.clone()),
                                                pane_id,
                                                full,
                                            )?;
                                        }
                                        break;
                                    }
                                }
                            },
                            None => {
                                if ansi {
                                    active_tab_and_connected_client_id!(
                                        screen,
                                        client_id,
                                        |tab: &mut Tab, client_id: ClientId| tab.dump_with_ansi_active_terminal_screen(
                                            Some(file_path.to_string()),
                                            client_id,
                                            full
                                        ),
                                        ?
                                    );
                                } else {
                                    active_tab_and_connected_client_id!(
                                        screen,
                                        client_id,
                                        |tab: &mut Tab, client_id: ClientId| tab.dump_active_terminal_screen(
                                            Some(file_path.to_string()),
                                            client_id,
                                            full
                                        ),
                                        ?
                                    );
                                }
                            },
                        }
                        screen.render()?;
                        drop(completion_tx);
                    },
                    None => {
                        // Dump to STDOUT via Log
                        let dump = match pane_id {
                            Some(pane_id) => {
                                let mut result = String::new();
                                for tab in screen.get_tabs_mut().values_mut() {
                                    if tab.has_pane_with_pid(&pane_id) {
                                        if ansi {
                                            if let Some(dump) = tab
                                                .get_dump_with_ansi_terminal_screen(pane_id, full)
                                            {
                                                result = dump;
                                            }
                                        } else {
                                            if let Some(dump) =
                                                tab.get_dump_terminal_screen(pane_id, full)
                                            {
                                                result = dump;
                                            }
                                        }
                                        break;
                                    }
                                }
                                result
                            },
                            None => {
                                let mut result = String::new();
                                if ansi {
                                    active_tab_and_connected_client_id!(
                                        screen,
                                        client_id,
                                        |tab: &mut Tab, client_id: ClientId| {
                                            result = tab.get_dump_with_ansi_active_terminal_screen(client_id, full);
                                            Ok::<(), anyhow::Error>(())
                                        },
                                        ?
                                    );
                                } else {
                                    active_tab_and_connected_client_id!(
                                        screen,
                                        client_id,
                                        |tab: &mut Tab, client_id: ClientId| {
                                            result = tab.get_dump_active_terminal_screen(client_id, full);
                                            Ok::<(), anyhow::Error>(())
                                        },
                                        ?
                                    );
                                }
                                result
                            },
                        };
                        screen.bus.senders.send_to_server(ServerInstruction::Log(
                            vec![dump],
                            cli_client_id.unwrap_or(client_id),
                            completion_tx,
                        ))?;
                    },
                }
            },
            ScreenInstruction::DumpLayout(default_shell, client_id, completion_tx) => {
                let session_layout_metadata = screen.get_layout_metadata(default_shell, None);
                screen
                    .bus
                    .senders
                    .send_to_pty(PtyInstruction::DumpLayout(
                        session_layout_metadata,
                        client_id,
                        completion_tx,
                    ))
                    .context("failed to dump layout")?;
            },
            ScreenInstruction::ListClientsMetadata(default_shell, client_id, completion_tx) => {
                let session_layout_metadata = screen.get_layout_metadata(default_shell, None);
                screen
                    .bus
                    .senders
                    .send_to_pty(PtyInstruction::ListClientsMetadata(
                        session_layout_metadata,
                        client_id,
                        completion_tx,
                    ))
                    .context("failed to list clients")?;
            },
            ScreenInstruction::ListPanes {
                show_all,
                response_channel,
            } => {
                let err_context = || "Failed to list panes";
                let pane_entries = screen
                    .collect_pane_list(show_all)
                    .with_context(err_context)?;
                let _ = response_channel.send(pane_entries);
            },
            ScreenInstruction::ListTabs {
                client_id,
                response_channel,
            } => {
                let err_context = || "Failed to list tabs";
                let tab_infos = screen
                    .collect_tab_list(client_id)
                    .with_context(err_context)?;
                let _ = response_channel.send(tab_infos);
            },
            ScreenInstruction::GetCurrentTabInfo {
                client_id,
                response_channel,
            } => {
                let err_context = || "Failed to get current tab info";
                let tab_info = screen
                    .get_current_tab_info(client_id)
                    .with_context(err_context)?;
                let _ = response_channel.send(tab_info);
            },
            ScreenInstruction::GetFocusedPaneInfo {
                client_id,
                response_channel,
            } => {
                let response = match screen.active_tab_ids.get(&client_id) {
                    Some(&focused_tab_index) => match screen.get_active_pane_id(&client_id) {
                        Some(focused_pane_id) => GetFocusedPaneInfoResponse::Ok {
                            tab_index: focused_tab_index,
                            pane_id: focused_pane_id.into(),
                        },
                        None => GetFocusedPaneInfoResponse::Err(format!(
                            "No active pane found for client {:?}",
                            client_id
                        )),
                    },
                    None => GetFocusedPaneInfoResponse::Err(format!(
                        "Client {:?} not found in active_tab_indices",
                        client_id
                    )),
                };
                let _ = response_channel.send(response);
            },
            ScreenInstruction::EditScrollback(client_id, ansi, completion_tx) => {
                active_tab_and_connected_client_id!(
                    screen,
                    client_id,
                    |tab: &mut Tab, client_id: ClientId| {
                        if ansi {
                            tab.edit_scrollback_raw(client_id, completion_tx)
                        } else {
                            tab.edit_scrollback(client_id, completion_tx)
                        }
                    },
                    ?
                );
                screen.render()?;
                screen.log_and_report_session_state()?;
            },
            ScreenInstruction::ScrollUp(
                client_id,
                _completion_tx, // the action ends here, dropping this will release anything
                                // waiting for it
            ) => {
                let was_scrolled = screen.active_pane_is_scrolled(client_id);
                active_tab_and_connected_client_id!(
                    screen,
                    client_id,
                    |tab: &mut Tab, client_id: ClientId| tab.scroll_active_terminal_up(client_id)
                );
                screen.sync_scroll_mode_if_scroll_changed(client_id, was_scrolled)?;
                screen.render()?;
            },
            ScreenInstruction::ScrollToPreviousPrompt(client_id, _completion_tx) => {
                active_tab_and_connected_client_id!(
                    screen,
                    client_id,
                    |tab: &mut Tab, client_id: ClientId| tab
                        .scroll_active_terminal_to_previous_prompt(client_id)
                );
                screen.render()?;
            },
            ScreenInstruction::ScrollToNextPrompt(client_id, _completion_tx) => {
                active_tab_and_connected_client_id!(
                    screen,
                    client_id,
                    |tab: &mut Tab, client_id: ClientId| tab
                        .scroll_active_terminal_to_next_prompt(client_id)
                );
                screen.render()?;
            },
            ScreenInstruction::SelectCommandAtScrollPosition(client_id, _completion_tx) => {
                active_tab_and_connected_client_id!(
                    screen,
                    client_id,
                    |tab: &mut Tab, client_id: ClientId| tab
                        .select_command_at_scroll_position(client_id)
                );
                screen.render()?;
            },
            ScreenInstruction::CopyLastCommandOutput(client_id, _completion_tx) => {
                active_tab_and_connected_client_id!(
                    screen,
                    client_id,
                    |tab: &mut Tab, client_id: ClientId| tab.copy_last_command_output(client_id),
                    ?
                );
                screen.render()?;
            },
            ScreenInstruction::ClearCommandOutputFlash(pane_id) => {
                let all_tabs = screen.get_tabs_mut();
                for tab in all_tabs.values_mut() {
                    if tab.has_pane_with_pid(&pane_id) {
                        tab.clear_command_output_flash(pane_id);
                        break;
                    }
                }
                screen.render()?;
            },
            ScreenInstruction::MovePane(
                client_id,
                _completion_tx, // the action ends here, dropping this will release anything
                                // waiting for it
            ) => {
                active_tab_and_connected_client_id!(
                    screen,
                    client_id,
                    |tab: &mut Tab, client_id: ClientId| tab.move_active_pane(client_id)
                );
                screen.render()?;
                screen.log_and_report_session_state()?;
            },
            ScreenInstruction::MovePaneBackwards(
                client_id,
                _completion_tx, // the action ends here, dropping this will release anything
                                // waiting for it
            ) => {
                active_tab_and_connected_client_id!(
                    screen,
                    client_id,
                    |tab: &mut Tab, client_id: ClientId| tab.move_active_pane_backwards(client_id)
                );
                screen.render()?;
                screen.log_and_report_session_state()?;
            },
            ScreenInstruction::MovePaneDown(
                client_id,
                _completion_tx, // the action ends here, dropping this will release anything
                                // waiting for it
            ) => {
                active_tab_and_connected_client_id!(
                    screen,
                    client_id,
                    |tab: &mut Tab, client_id: ClientId| tab.move_active_pane_down(client_id)
                );
                screen.render()?;
                screen.log_and_report_session_state()?;
            },
            ScreenInstruction::MovePaneUp(
                client_id,
                _completion_tx, // the action ends here, dropping this will release anything
                                // waiting for it
            ) => {
                active_tab_and_connected_client_id!(
                    screen,
                    client_id,
                    |tab: &mut Tab, client_id: ClientId| tab.move_active_pane_up(client_id)
                );
                screen.render()?;
                screen.log_and_report_session_state()?;
            },
            ScreenInstruction::MovePaneRight(
                client_id,
                _completion_tx, // the action ends here, dropping this will release anything
                                // waiting for it
            ) => {
                active_tab_and_connected_client_id!(
                    screen,
                    client_id,
                    |tab: &mut Tab, client_id: ClientId| tab.move_active_pane_right(client_id)
                );
                screen.render()?;
                screen.log_and_report_session_state()?;
            },
            ScreenInstruction::MovePaneLeft(
                client_id,
                _completion_tx, // the action ends here, dropping this will release anything
                                // waiting for it
            ) => {
                active_tab_and_connected_client_id!(
                    screen,
                    client_id,
                    |tab: &mut Tab, client_id: ClientId| tab.move_active_pane_left(client_id)
                );
                screen.render()?;
                screen.log_and_report_session_state()?;
            },
            ScreenInstruction::ScrollUpAt(
                point,
                client_id,
                _completion_tx, // the action ends here, dropping this will release anything
                                // waiting for it
            ) => {
                let was_scrolled = screen.active_pane_is_scrolled(client_id);
                active_tab_and_connected_client_id!(
                    screen,
                    client_id,
                    |tab: &mut Tab, client_id: ClientId| tab
                        .handle_scrollwheel_up(&point, 3, client_id), ?
                );
                screen.sync_scroll_mode_if_scroll_changed(client_id, was_scrolled)?;
                screen.render()?;
            },
            ScreenInstruction::ScrollDown(
                client_id,
                _completion_tx, // the action ends here, dropping this will release anything
                                // waiting for it
            ) => {
                let was_scrolled = screen.active_pane_is_scrolled(client_id);
                active_tab_and_connected_client_id!(
                    screen,
                    client_id,
                    |tab: &mut Tab, client_id: ClientId| tab.scroll_active_terminal_down(client_id), ?
                );
                screen.sync_scroll_mode_if_scroll_changed(client_id, was_scrolled)?;
                screen.render()?;
            },
            ScreenInstruction::ScrollDownAt(
                point,
                client_id,
                _completion_tx, // the action ends here, dropping this will release anything
                                // waiting for it
            ) => {
                let was_scrolled = screen.active_pane_is_scrolled(client_id);
                active_tab_and_connected_client_id!(
                    screen,
                    client_id,
                    |tab: &mut Tab, client_id: ClientId| tab
                        .handle_scrollwheel_down(&point, 3, client_id), ?
                );
                screen.sync_scroll_mode_if_scroll_changed(client_id, was_scrolled)?;
                screen.render()?;
            },
            ScreenInstruction::ScrollToBottom(
                client_id,
                _completion_tx, // the action ends here, dropping this will release anything
                                // waiting for it
            ) => {
                let was_scrolled = screen.active_pane_is_scrolled(client_id);
                active_tab_and_connected_client_id!(
                    screen,
                    client_id,
                    |tab: &mut Tab, client_id: ClientId| tab
                        .scroll_active_terminal_to_bottom(client_id), ?
                );
                screen.sync_scroll_mode_if_scroll_changed(client_id, was_scrolled)?;
                screen.render()?;
            },
            ScreenInstruction::ScrollToTop(
                client_id,
                _completion_tx, // the action ends here, dropping this will release anything
                                // waiting for it
            ) => {
                let was_scrolled = screen.active_pane_is_scrolled(client_id);
                active_tab_and_connected_client_id!(
                    screen,
                    client_id,
                    |tab: &mut Tab, client_id: ClientId| tab
                        .scroll_active_terminal_to_top(client_id), ?
                );
                screen.sync_scroll_mode_if_scroll_changed(client_id, was_scrolled)?;
                screen.render()?;
            },
            ScreenInstruction::PageScrollUp(
                client_id,
                _completion_tx, // the action ends here, dropping this will release anything
                                // waiting for it
            ) => {
                let was_scrolled = screen.active_pane_is_scrolled(client_id);
                active_tab_and_connected_client_id!(
                    screen,
                    client_id,
                    |tab: &mut Tab, client_id: ClientId| tab
                        .scroll_active_terminal_up_page(client_id)
                );
                screen.sync_scroll_mode_if_scroll_changed(client_id, was_scrolled)?;
                screen.render()?;
            },
            ScreenInstruction::PageScrollDown(
                client_id,
                _completion_tx, // the action ends here, dropping this will release anything
                                // waiting for it
            ) => {
                let was_scrolled = screen.active_pane_is_scrolled(client_id);
                active_tab_and_connected_client_id!(
                    screen,
                    client_id,
                    |tab: &mut Tab, client_id: ClientId| tab
                        .scroll_active_terminal_down_page(client_id), ?
                );
                screen.sync_scroll_mode_if_scroll_changed(client_id, was_scrolled)?;
                screen.render()?;
            },
            ScreenInstruction::HalfPageScrollUp(
                client_id,
                _completion_tx, // the action ends here, dropping this will release anything
                                // waiting for it
            ) => {
                let was_scrolled = screen.active_pane_is_scrolled(client_id);
                active_tab_and_connected_client_id!(
                    screen,
                    client_id,
                    |tab: &mut Tab, client_id: ClientId| tab
                        .scroll_active_terminal_up_half_page(client_id)
                );
                screen.sync_scroll_mode_if_scroll_changed(client_id, was_scrolled)?;
                screen.render()?;
            },
            ScreenInstruction::HalfPageScrollDown(
                client_id,
                _completion_tx, // the action ends here, dropping this will release anything
                                // waiting for it
            ) => {
                let was_scrolled = screen.active_pane_is_scrolled(client_id);
                active_tab_and_connected_client_id!(
                    screen,
                    client_id,
                    |tab: &mut Tab, client_id: ClientId| tab
                        .scroll_active_terminal_down_half_page(client_id), ?
                );
                screen.sync_scroll_mode_if_scroll_changed(client_id, was_scrolled)?;
                screen.render()?;
            },
            ScreenInstruction::ClearScroll(client_id) => {
                let was_scrolled = screen.active_pane_is_scrolled(client_id);
                active_tab_and_connected_client_id!(
                    screen,
                    client_id,
                    |tab: &mut Tab, client_id: ClientId| tab
                        .clear_active_terminal_scroll(client_id), ?
                );
                screen.sync_scroll_mode_if_scroll_changed(client_id, was_scrolled)?;
                screen.render()?;
            },
            ScreenInstruction::CloseFocusedPane(client_id, completion_tx) => {
                active_tab_and_connected_client_id!(
                    screen,
                    client_id,
                    |tab: &mut Tab, client_id: ClientId| tab.close_focused_pane(client_id, completion_tx), ?
                );
                screen.sync_scroll_mode_on_focus(client_id)?;
                screen.render()?;
                screen.log_and_report_session_state()?;
            },
            ScreenInstruction::SetMouseSelectionSupport(pid, selection_support) => {
                let all_tabs = screen.get_tabs_mut();
                let mut found_plugin = false;
                for tab in all_tabs.values_mut() {
                    if tab.has_pane_with_pid(&pid) {
                        tab.set_mouse_selection_support(pid, selection_support);
                        found_plugin = true;
                        break;
                    }
                }
                if !found_plugin {
                    pending_events_waiting_for_tab.push(
                        ScreenInstruction::SetMouseSelectionSupport(pid, selection_support),
                    );
                }
                screen.render()?;
                screen.log_and_report_session_state()?;
            },
            ScreenInstruction::ClosePane(
                id,
                client_id,
                _completion_tx, // the action ends here, dropping this will release anything
                // waiting for it
                exit_status,
            ) => {
                let mut closed_pane_was_never_created = false;
                match client_id {
                    Some(client_id) => {
                        active_tab!(screen, client_id, |tab: &mut Tab| tab.close_pane(
                            id,
                            false,
                            exit_status
                        ));
                    },
                    None => {
                        let mut found = false;
                        for tab in screen.tabs.values_mut() {
                            if tab.get_all_pane_ids().contains(&id) {
                                tab.close_pane(id, false, exit_status);
                                found = true;
                                break;
                            }
                        }
                        if !found {
                            if screen.pane_ids_never_created.remove(&id) {
                                pending_events_waiting_for_pane.remove(&id);
                                closed_pane_was_never_created = true;
                            } else {
                                pending_events_waiting_for_pane.entry(id).or_default().push(
                                    ScreenInstruction::ClosePane(id, None, None, exit_status),
                                );
                            }
                        }
                    },
                }

                // Clean up PTY-side resources (async reader task, child PID mapping,
                // terminal_id_to_raw_fd entry). This is needed because the natural
                // child exit path (quit_cb) only sends ScreenInstruction::ClosePane
                // and never sends PtyInstruction::ClosePane. The handler in Pty is
                // idempotent, so this is safe even if ClosePane was already sent.
                let pty_cleanup = if closed_pane_was_never_created {
                    PtyInstruction::ClosePaneThatWasNotCreated(id, None)
                } else {
                    PtyInstruction::ClosePane(id, None)
                };
                let _ = screen.bus.senders.send_to_pty(pty_cleanup);

                let connected_client_ids: Vec<ClientId> =
                    screen.active_tab_ids.keys().copied().collect();
                for connected_client_id in connected_client_ids {
                    screen.sync_scroll_mode_on_focus(connected_client_id)?;
                }
                screen.log_and_report_session_state().non_fatal();
            },
            ScreenInstruction::HoldPane(id, exit_status, run_command) => {
                let is_first_run = false;
                let mut found = false;
                for tab in screen.tabs.values_mut() {
                    if tab.get_all_pane_ids().contains(&id) {
                        tab.hold_pane(id, exit_status, is_first_run, run_command.clone());
                        found = true;
                        break;
                    }
                }
                if found {}
                if !found && screen.pane_ids_never_created.remove(&id) {
                    pending_events_waiting_for_pane.remove(&id);
                } else if !found {
                    pending_events_waiting_for_pane
                        .entry(id)
                        .or_default()
                        .push(ScreenInstruction::HoldPane(id, exit_status, run_command));
                }
                screen.log_and_report_session_state()?;
            },
            ScreenInstruction::UpdatePaneName(
                c,
                client_id,
                _completion_tx, // the action ends here, dropping this will release anything
                                // waiting for it
            ) => {
                if screen.update_rename_target_pane_name(c.clone(), client_id) {
                    screen.render()?;
                    screen.log_and_report_session_state()?;
                    continue;
                }
                active_tab_and_connected_client_id!(
                    screen,
                    client_id,
                    |tab: &mut Tab, client_id: ClientId| tab.update_active_pane_name(c, client_id), ?
                );
                screen.render()?;
                screen.log_and_report_session_state()?;
            },
            ScreenInstruction::UndoRenamePane(
                client_id,
                _completion_tx, // the action ends here, dropping this will release anything
                                // waiting for it
            ) => {
                let renamed_pane_id = screen
                    .rename_pane_targets
                    .get(&client_id)
                    .copied()
                    .or_else(|| screen.get_active_pane_id(&client_id));
                let title_before = renamed_pane_id.and_then(|p| screen.pane_title(p));
                if !screen.undo_rename_of_target_pane(client_id) {
                    active_tab_and_connected_client_id!(
                        screen,
                        client_id,
                        |tab: &mut Tab, client_id: ClientId| tab
                            .undo_active_rename_pane(client_id),
                        ?
                    );
                }
                screen.render()?;
                if renamed_pane_id.and_then(|p| screen.pane_title(p)) != title_before {
                    screen.log_and_report_session_state()?;
                }
            },
            ScreenInstruction::ToggleActiveTerminalFullscreen(
                client_id,
                _completion_tx, // the action ends here, dropping this will release anything
                                // waiting for it
            ) => {
                active_tab_and_connected_client_id!(
                    screen,
                    client_id,
                    |tab: &mut Tab, client_id: ClientId| tab
                        .toggle_active_pane_fullscreen(client_id)
                );
                screen.render()?;
                screen.log_and_report_session_state()?;
            },
            ScreenInstruction::ToggleActiveTerminalNoUiFullscreen(client_id, _completion_tx) => {
                active_tab_and_connected_client_id!(
                    screen,
                    client_id,
                    |tab: &mut Tab, client_id: ClientId| tab
                        .toggle_active_pane_no_ui_fullscreen(client_id)
                );
                screen.render()?;
                screen.log_and_report_session_state()?;
            },
            ScreenInstruction::TogglePaneFrames(
                _completion_tx, // the action ends here, dropping this will release anything
                                // waiting for it
            ) => {
                screen.pane_frame_style = match screen.pane_frame_style {
                    PaneFrameStyle::Full => PaneFrameStyle::Titles,
                    PaneFrameStyle::Titles => PaneFrameStyle::None,
                    PaneFrameStyle::None => PaneFrameStyle::Full,
                };
                for tab in screen.tabs.values_mut() {
                    tab.set_pane_frames(screen.pane_frame_style);
                    tab.update_input_modes()?;
                }
                screen.render()?;
                screen.log_and_report_session_state()?;
            },
            ScreenInstruction::SetPaneFrameStyle(pane_frame_style, _completion_tx) => {
                screen.pane_frame_style = pane_frame_style;
                for tab in screen.tabs.values_mut() {
                    tab.set_pane_frames(screen.pane_frame_style);
                    tab.update_input_modes()?;
                }
                screen.render()?;
                screen.log_and_report_session_state()?;
            },
            ScreenInstruction::SwitchTabNext(
                client_id,
                _completion_tx, // the action ends here, dropping this will release anything
                                // waiting for it
            ) => {
                screen.switch_tab_next(None, true, client_id)?;
                screen.render()?;
            },
            ScreenInstruction::SwitchTabPrev(
                client_id,
                _completion_tx, // the action ends here, dropping this will release anything
                                // waiting for it
            ) => {
                screen.switch_tab_prev(None, true, client_id)?;
                screen.render()?;
            },
            ScreenInstruction::CloseTab(
                client_id,
                _completion_tx, // the action ends here, dropping this will release anything
                                // waiting for it
            ) => {
                screen.close_tab(client_id)?;
                let connected_client_ids: Vec<ClientId> =
                    screen.active_tab_ids.keys().copied().collect();
                for connected_client_id in connected_client_ids {
                    screen.sync_scroll_mode_on_focus(connected_client_id)?;
                }
                screen.render()?;
            },
            ScreenInstruction::NewTab(
                cwd,
                default_shell,
                layout,
                tab_name,
                initial_panes,
                block_on_first_terminal,
                should_change_focus_to_new_tab,
                client_id,
                completion_tx,
            ) => {
                let tab_index = screen.get_new_tab_id();
                pending_tab_ids.insert(tab_index);
                let client_id_for_new_tab = if should_change_focus_to_new_tab {
                    Some(client_id)
                } else {
                    None
                };
                screen.new_tab(tab_index, tab_name.clone(), client_id_for_new_tab)?;
                screen.request_new_tab(
                    cwd,
                    default_shell,
                    layout,
                    tab_index,
                    initial_panes,
                    block_on_first_terminal,
                    should_change_focus_to_new_tab,
                    client_id,
                    completion_tx,
                )?;
            },
            ScreenInstruction::ApplyLayout(
                layout,
                new_pane_pids,
                tab_id,
                should_change_focus_to_new_tab,
                client_id,
                mut completion_tx,
                blocking_terminal,
            ) => {
                log::info!(
                    "ScreenInstruction::ApplyLayout: applying layout for tab {}",
                    tab_id
                );
                if screen.tabs.contains_key(&tab_id) {
                    completion_tx
                        .as_mut()
                        .map(|c| c.set_affected_tab_id(tab_id));
                } else {
                    mark_action_as_failed(&mut completion_tx, "Tab not found");
                }
                screen.apply_layout(
                    layout,
                    new_pane_pids.clone(),
                    tab_id,
                    should_change_focus_to_new_tab,
                    client_id,
                    blocking_terminal,
                )?;
                let tab_of_layout = screen.tabs.get(&tab_id);
                let pane_exists_in_tab = |pane_id: &PaneId| {
                    tab_of_layout
                        .map(|tab| tab.has_pane_with_pid(pane_id))
                        .unwrap_or(false)
                };
                let affected_pane_id = new_pane_pids
                    .iter()
                    .map(|(terminal_id, _)| PaneId::Terminal(*terminal_id))
                    .find(|pane_id| pane_exists_in_tab(pane_id));
                if let (Some(affected_pane_id), Some(completion_tx)) =
                    (affected_pane_id, completion_tx.as_mut())
                {
                    completion_tx.set_affected_pane_id(affected_pane_id);
                }
                pending_tab_ids.remove(&tab_id);
                if pending_tab_ids.is_empty() {
                    for (tab_index, client_id) in pending_tab_switches.drain() {
                        screen.go_to_tab(tab_index as usize + 1, client_id)?;
                    }
                    if should_change_focus_to_new_tab {
                        // Convert ID → position for go_to_tab (which expects 1-based position)
                        if let Some(tab_position) = screen.get_tab_position_by_id(tab_id) {
                            screen.go_to_tab(tab_position + 1, client_id)?;
                        }
                    }
                } else if should_change_focus_to_new_tab {
                    let client_id_to_switch = if screen.active_tab_ids.contains_key(&client_id) {
                        Some(client_id)
                    } else {
                        screen.active_tab_ids.keys().next().copied()
                    };
                    if let Some(client_id_to_switch) = client_id_to_switch {
                        // Convert ID → position for pending_tab_switches (which stores positions)
                        if let Some(tab_position) = screen.get_tab_position_by_id(tab_id) {
                            pending_tab_switches.insert((tab_position, client_id_to_switch));
                        }
                    }
                }

                for event in pending_events_waiting_for_client.drain(..) {
                    screen.bus.senders.send_to_screen(event).non_fatal();
                }

                for event in pending_events_waiting_for_tab.drain(..) {
                    screen.bus.senders.send_to_screen(event).non_fatal();
                }

                screen.render()?;
            },
            ScreenInstruction::GoToTab(
                tab_index,
                client_id,
                _completion_tx, // the action ends here, dropping this will release anything
                                // waiting for it
            ) => {
                let client_id_to_switch = match client_id {
                    None => None,
                    Some(client_id) if screen.active_tab_ids.contains_key(&client_id) => {
                        Some(client_id)
                    },
                    Some(_) => screen.active_tab_ids.keys().next().copied(),
                };
                match client_id_to_switch {
                    // we must make sure pending_tab_ids is empty because otherwise we cannot be
                    // sure this instruction is applied at the right time (eg. we might have a
                    // pending tab that will become not-pending after this instruction and change
                    // the client focus, which should have happened before this instruction and not
                    // after)
                    Some(client_id) if pending_tab_ids.is_empty() => {
                        screen.go_to_tab(tab_index as usize, client_id)?;
                        screen.render()?;
                    },
                    _ => {
                        if let Some(client_id) = client_id {
                            pending_tab_switches.insert((tab_index as usize, client_id));
                        }
                    },
                }
            },
            ScreenInstruction::GoToTabName(
                tab_name,
                default_shell,
                create,
                client_id,
                mut completion_tx,
            ) => {
                let client_id = match client_id {
                    None => None,
                    Some(client_id) if screen.active_tab_ids.contains_key(&client_id) => {
                        Some(client_id)
                    },
                    Some(_) => screen.active_tab_ids.keys().next().copied(),
                };
                if let Some(client_id) = client_id {
                    if let Ok(tab_exists) = screen.go_to_tab_name(tab_name.clone(), client_id) {
                        screen.render()?;
                        if tab_exists {
                            // Tab already exists - find its ID and set in completion
                            if let Some(existing_tab) =
                                screen.tabs.values().find(|t| t.name == tab_name)
                            {
                                completion_tx
                                    .as_mut()
                                    .map(|c| c.set_affected_tab_id(existing_tab.id));
                            }
                        }
                        if create && !tab_exists {
                            let tab_index = screen.get_new_tab_id();
                            let should_change_focus_to_new_tab = true;
                            screen.new_tab(tab_index, Some(tab_name), Some(client_id))?;
                            screen.request_new_tab(
                                None,
                                default_shell,
                                None,
                                tab_index,
                                None,
                                false,
                                should_change_focus_to_new_tab,
                                client_id,
                                completion_tx,
                            )?;
                            continue; // so we don't get to the completion signalling below
                        }
                    }
                }
            },
            ScreenInstruction::UpdateTabName(c, client_id, completion_tx) => {
                if screen.has_no_client_to_act_for(client_id) {
                    screen.report_no_client_to_act_for(
                        client_id,
                        "Cannot rename the focused tab: no client is attached to this session. Target a tab explicitly with --tab-id.".to_owned(),
                        completion_tx,
                    );
                } else {
                    screen.update_active_tab_name(c, client_id)?;
                    screen.render()?;
                }
            },
            ScreenInstruction::UndoRenameTab(
                client_id,
                _completion_tx, // the action ends here, dropping this will release anything
                                // waiting for it
            ) => {
                screen.undo_active_rename_tab(client_id)?;
                screen.render()?;
            },
            ScreenInstruction::MoveTabLeft(client_id, completion_tx) => {
                if pending_tab_ids.is_empty() {
                    screen.move_active_tab_to_left(client_id)?;
                    screen.render()?;
                } else {
                    // Defer execution, forward completion_tx
                    pending_events_waiting_for_tab
                        .push(ScreenInstruction::MoveTabLeft(client_id, completion_tx));
                }
            },
            ScreenInstruction::MoveTabRight(client_id, completion_tx) => {
                if pending_tab_ids.is_empty() {
                    screen.move_active_tab_to_right(client_id)?;
                    screen.render()?;
                } else {
                    // Defer execution, forward completion_tx
                    pending_events_waiting_for_tab
                        .push(ScreenInstruction::MoveTabRight(client_id, completion_tx));
                }
            },
            ScreenInstruction::RecomputeTabSize(client_id, new_size) => {
                screen.set_client_size(client_id, new_size);
                if screen.tabs.is_empty() {
                    continue;
                }
                let active_tab_id = screen.active_tab_ids.get(&client_id).copied();
                if let Some(tab_id) = active_tab_id {
                    screen.recompute_tab_size(tab_id)?;
                }
                screen.log_and_report_session_state()?;
                screen.render()?;
            },
            ScreenInstruction::TerminalPixelDimensions(client_id, pixel_dimensions) => {
                let character_cell_size_changed =
                    screen.update_pixel_dimensions(client_id, pixel_dimensions);
                if character_cell_size_changed {
                    screen.resize_pty_all_panes()?;
                }
            },
            ScreenInstruction::TerminalBackgroundColor(background_color_instruction) => {
                screen.update_terminal_background_color(background_color_instruction);
            },
            ScreenInstruction::TerminalForegroundColor(background_color_instruction) => {
                screen.update_terminal_foreground_color(background_color_instruction);
            },
            ScreenInstruction::TerminalColorRegisters(color_registers) => {
                screen.update_terminal_color_registers(color_registers);
            },
            ScreenInstruction::SetKittyGraphicsSupport {
                client_id,
                supported,
                local_media,
            } => {
                screen.update_kitty_graphics_support(client_id, supported, local_media);
            },
            ScreenInstruction::SetKittyZlibSupport {
                client_id,
                supported,
            } => {
                screen.update_kitty_zlib_support(client_id, supported);
            },
            ScreenInstruction::SetSixelSupport {
                client_id,
                supported,
            } => {
                screen.update_sixel_support(client_id, supported);
            },
            ScreenInstruction::ForwardHostQuery { pane_id, query } => {
                screen.forward_host_query(pane_id, query);
            },
            ScreenInstruction::ConfirmQuit(client_id) => {
                screen.confirm_quit(client_id);
            },
            ScreenInstruction::ForwardedReplyFromHost { token, reply_bytes } => {
                screen.handle_forwarded_reply_from_host(token, reply_bytes)?;
                // The handler's replay of `pending_pty_input` mutates the
                // grid. Without a render scheduling here the clients
                // keep displaying the pre-reply frame
                screen.render()?;
            },
            ScreenInstruction::HostTerminalThemeChanged(mode) => {
                screen.update_host_terminal_theme_mode(mode)?;
            },
            ScreenInstruction::SetDarkTheme(mut completion_tx) => {
                screen.apply_manual_host_terminal_theme_mode(
                    HostTerminalThemeMode::Dark,
                    &mut completion_tx,
                )?;
            },
            ScreenInstruction::SetLightTheme(mut completion_tx) => {
                screen.apply_manual_host_terminal_theme_mode(
                    HostTerminalThemeMode::Light,
                    &mut completion_tx,
                )?;
            },
            ScreenInstruction::ToggleTheme(mut completion_tx) => {
                let next = match screen.host_terminal_theme_mode {
                    Some(HostTerminalThemeMode::Dark) => HostTerminalThemeMode::Light,
                    Some(HostTerminalThemeMode::Light) => HostTerminalThemeMode::Dark,
                    // No prior mode: treat as Dark and toggle to Light.
                    None => HostTerminalThemeMode::Light,
                };
                screen.apply_manual_host_terminal_theme_mode(next, &mut completion_tx)?;
            },
            ScreenInstruction::ChangeMode(
                input_mode,
                base_mode,
                client_id,
                _completion_tx, // the action ends here, dropping this will release anything
                                // waiting for it
            ) => {
                screen.change_mode(input_mode, base_mode, client_id)?;
                screen.render()?;
            },
            ScreenInstruction::ChangeModeForAllClients(
                input_mode,
                base_mode,
                _completion_tx, // the action ends here, dropping this will release anything
                                // waiting for it
            ) => {
                screen.change_mode_for_all_clients(input_mode, base_mode)?;
                screen.render()?;
            },
            ScreenInstruction::ToggleActiveSyncTab(
                client_id,
                _completion_tx, // the action ends here, dropping this will release anything
                                // waiting for it
            ) => {
                active_tab_and_connected_client_id!(
                    screen,
                    client_id,
                    |tab: &mut Tab, _client_id: ClientId| tab.toggle_sync_panes_is_active()
                );
                screen.log_and_report_session_state()?;
                screen.render()?;
            },
            ScreenInstruction::MouseEvent(
                event,
                client_id,
                _completion_tx, // the action ends here, dropping this will release anything
                                // waiting for it
            ) => {
                screen.handle_mouse_event(event, client_id);
            },
            ScreenInstruction::Copy(
                client_id,
                _completion_tx, // the action ends here, dropping this will release anything
                                // waiting for it
            ) => {
                active_tab!(screen, client_id, |tab: &mut Tab| tab
                    .copy_selection(client_id), ?);
                screen.render()?;
            },
            ScreenInstruction::SessionEnding => {},
            ScreenInstruction::Exit => {
                break;
            },
            ScreenInstruction::ToggleTab(
                client_id,
                _completion_tx, // the action ends here, dropping this will release anything
                                // waiting for it
            ) => {
                screen.toggle_tab(client_id)?;
                screen.render()?;
            },
            ScreenInstruction::AddClient(
                client_id,
                client_size,
                tab_position_to_focus,
                pane_id_to_focus,
            ) => {
                screen.set_client_size(client_id, client_size);
                screen.add_client(client_id)?;
                let pane_id = pane_id_to_focus.map(PaneId::Terminal);
                if let Some(pane_id) = pane_id {
                    screen.focus_pane_with_id(pane_id, true, false, client_id)?;
                } else if let Some(tab_position_to_focus) = tab_position_to_focus {
                    screen.go_to_tab(tab_position_to_focus, client_id)?;
                }
                screen.sync_scroll_mode_on_focus(client_id)?;
                for event in pending_events_waiting_for_client.drain(..) {
                    screen.bus.senders.send_to_screen(event).non_fatal();
                }
                screen.log_and_report_session_state()?;

                screen.render()?;
            },
            ScreenInstruction::RemoveClient(client_id) => {
                let was_attached = screen.connected_clients.borrow().contains(&client_id);
                screen.remove_client(client_id).non_fatal();
                if was_attached {
                    screen.log_and_report_session_state().non_fatal();
                    screen.render().non_fatal();
                }
            },
            ScreenInstruction::UpdateSearch(
                c,
                client_id,
                _completion_tx, // the action ends here, dropping this will release anything
                                // waiting for it
            ) => {
                active_tab_and_connected_client_id!(
                    screen,
                    client_id,
                    |tab: &mut Tab, client_id: ClientId| tab.update_search_term(c, client_id), ?
                );
                screen.render()?;
            },
            ScreenInstruction::SearchDown(
                client_id,
                _completion_tx, // the action ends here, dropping this will release anything
                                // waiting for it
            ) => {
                active_tab_and_connected_client_id!(
                    screen,
                    client_id,
                    |tab: &mut Tab, client_id: ClientId| tab.search_down(client_id)
                );
                screen.render()?;
            },
            ScreenInstruction::SearchUp(
                client_id,
                _completion_tx, // the action ends here, dropping this will release anything
                                // waiting for it
            ) => {
                active_tab_and_connected_client_id!(
                    screen,
                    client_id,
                    |tab: &mut Tab, client_id: ClientId| tab.search_up(client_id)
                );
                screen.render()?;
            },
            ScreenInstruction::SearchToggleCaseSensitivity(
                client_id,
                _completion_tx, // the action ends here, dropping this will release anything
                                // waiting for it
            ) => {
                active_tab_and_connected_client_id!(
                    screen,
                    client_id,
                    |tab: &mut Tab, client_id: ClientId| tab
                        .toggle_search_case_sensitivity(client_id)
                );
                screen.render()?;
            },
            ScreenInstruction::SearchToggleWrap(
                client_id,
                _completion_tx, // the action ends here, dropping this will release anything
                                // waiting for it
            ) => {
                active_tab_and_connected_client_id!(
                    screen,
                    client_id,
                    |tab: &mut Tab, client_id: ClientId| tab.toggle_search_wrap(client_id)
                );
                screen.render()?;
            },
            ScreenInstruction::SearchToggleWholeWord(
                client_id,
                _completion_tx, // the action ends here, dropping this will release anything
                                // waiting for it
            ) => {
                active_tab_and_connected_client_id!(
                    screen,
                    client_id,
                    |tab: &mut Tab, client_id: ClientId| tab.toggle_search_whole_words(client_id)
                );
                screen.render()?;
            },
            ScreenInstruction::AddRedPaneFrameColorOverride(pane_ids, error_text) => {
                let all_tabs = screen.get_tabs_mut();
                for pane_id in pane_ids {
                    for tab in all_tabs.values_mut() {
                        if tab.has_pane_with_pid(&pane_id) {
                            tab.add_red_pane_frame_color_override(pane_id, error_text.clone());
                            break;
                        }
                    }
                }
                screen.render()?;
            },
            ScreenInstruction::AddHighlightPaneFrameColorOverride(pane_ids, error_text) => {
                let all_tabs = screen.get_tabs_mut();
                for pane_id in pane_ids {
                    for tab in all_tabs.values_mut() {
                        if tab.has_pane_with_pid(&pane_id) {
                            tab.add_highlight_pane_frame_color_override(
                                pane_id,
                                error_text.clone(),
                                None,
                            );
                            break;
                        }
                    }
                }
                screen.render()?;
            },
            ScreenInstruction::ClearPaneFrameColorOverride(pane_ids) => {
                let all_tabs = screen.get_tabs_mut();
                for pane_id in pane_ids {
                    for tab in all_tabs.values_mut() {
                        if tab.has_pane_with_pid(&pane_id) {
                            tab.clear_pane_frame_color_override(pane_id, None);
                            break;
                        }
                    }
                }
                screen.render()?;
            },
            ScreenInstruction::SetTabBellFlash(tab_id, is_flashing) => {
                if let Some(tab) = screen.tabs.values_mut().find(|t| t.id == tab_id) {
                    tab.tab_bell_flash = is_flashing;
                    tab.clear_tab_bell_ring();
                }
                screen.render()?;
                screen.log_and_report_session_state()?;
            },
            ScreenInstruction::HostTerminalFocusChanged(client_id, focused) => {
                screen.host_terminal_focus_changed(client_id, focused);
            },
            ScreenInstruction::SetClientHostTerminalEnv(client_id, host_terminal_env) => {
                screen.set_client_host_terminal_env(client_id, host_terminal_env);
            },
            ScreenInstruction::OverrideLayout(
                cwd,
                default_shell,
                mut tab_layouts,
                retain_existing_terminal_panes,
                apply_only_to_focused_tab,
                client_id,
                mut completion_tx,
            ) => {
                if tab_layouts.is_empty() {
                    log::error!("No tab layouts found, cannot override.");
                    mark_action_as_failed(&mut completion_tx, "No tab layouts found");
                    continue;
                }
                // 1. Determine which tabs to close (exist but not in layout)
                let existing_tab_indices: HashSet<usize> = screen.tabs.keys().copied().collect();
                let layout_tab_indices: HashSet<usize> =
                    tab_layouts.iter().map(|tl| tl.tab_index).collect();
                let tabs_to_close: Vec<usize> = existing_tab_indices
                    .difference(&layout_tab_indices)
                    .copied()
                    .collect();

                // 2. Process each tab layout
                let mut processed_tab_layouts = Vec::new();

                if apply_only_to_focused_tab {
                    match screen.get_active_tab_mut(client_id) {
                        Ok(active_tab) => {
                            let mut tab_layout_info = tab_layouts.remove(0);
                            tab_layout_info.tab_index = active_tab.id;
                            // Set the tab name if provided
                            if let Some(name) = tab_layout_info.tab_name.take() {
                                active_tab.name = name;
                            }

                            // Find already-running panes for this tab
                            let tiled_to_ignore = find_already_running_panes(
                                &tab_layout_info.tiled_layout,
                                active_tab,
                            );

                            // Mark run instructions to ignore (prevents re-spawning)
                            for run_instruction in tiled_to_ignore {
                                tab_layout_info
                                    .tiled_layout
                                    .ignore_run_instruction(run_instruction);
                            }

                            processed_tab_layouts.push(tab_layout_info);
                        },
                        Err(e) => {
                            log::error!("Failed to override layout of active tab: {}", e);
                            mark_action_as_failed(&mut completion_tx, "No active tab found");
                            continue;
                        },
                    }
                } else {
                    for mut tab_layout_info in tab_layouts {
                        // Get the tab by index
                        let tab = match screen.tabs.get_mut(&tab_layout_info.tab_index) {
                            Some(t) => t,
                            None => {
                                // no corresponding tab exists, we'll create it
                                processed_tab_layouts.push(tab_layout_info);
                                continue;
                            },
                        };

                        // Set the tab name if provided
                        if let Some(name) = tab_layout_info.tab_name.take() {
                            tab.name = name;
                        }

                        // Find already-running panes for this tab
                        let tiled_to_ignore =
                            find_already_running_panes(&tab_layout_info.tiled_layout, tab);

                        // Mark run instructions to ignore (prevents re-spawning)
                        for run_instruction in tiled_to_ignore {
                            tab_layout_info
                                .tiled_layout
                                .ignore_run_instruction(run_instruction);
                        }

                        processed_tab_layouts.push(tab_layout_info);
                    }
                }
                screen
                    .bus
                    .senders
                    .send_to_pty(PtyInstruction::OverrideLayout(
                        cwd,
                        default_shell,
                        processed_tab_layouts,
                        retain_existing_terminal_panes,
                        client_id,
                        completion_tx,
                    ))?;

                // 4. Close tabs that aren't in the layout
                if !apply_only_to_focused_tab {
                    for tab_index in tabs_to_close {
                        screen.close_tab_by_id(tab_index)?;
                    }
                }
            },
            ScreenInstruction::OverrideLayoutComplete(
                tab_results,
                retain_existing_terminal_panes,
                client_id,
                completion_tx,
            ) => {
                // Process each tab result
                for tab_result in tab_results {
                    if let Some(tab) = screen.tabs.get_mut(&tab_result.tab_index) {
                        if let Err(e) = tab.override_layout(
                            tab_result.tiled_layout,
                            tab_result.new_terminal_pids,
                            retain_existing_terminal_panes,
                            client_id,
                            None,
                        ) {
                            log::error!(
                                "Failed to override layout for tab {}: {:?}",
                                tab_result.tab_index,
                                e
                            );
                        }
                    } else {
                        // Tab doesn't exist - create it
                        if let Err(e) =
                            screen.new_tab(tab_result.tab_index, tab_result.tab_name.clone(), None)
                        {
                            log::error!(
                                "Failed to create new tab {} during override completion: {:?}",
                                tab_result.tab_index,
                                e
                            );
                            continue;
                        }

                        // Now override the newly created tab's layout
                        if let Some(tab) = screen.tabs.get_mut(&tab_result.tab_index) {
                            if let Err(e) = tab.override_layout(
                                tab_result.tiled_layout,
                                tab_result.new_terminal_pids,
                                retain_existing_terminal_panes,
                                client_id,
                                None,
                            ) {
                                log::error!(
                                    "Failed to override layout for new tab {}: {:?}",
                                    tab_result.tab_index,
                                    e
                                );
                            }
                        }
                    }
                }

                for event in pending_events_waiting_for_client.drain(..) {
                    screen.bus.senders.send_to_screen(event).non_fatal();
                }

                for event in pending_events_waiting_for_tab.drain(..) {
                    screen.bus.senders.send_to_screen(event).non_fatal();
                }

                // Single render and log after all tabs are updated (performance optimization)
                screen.log_and_report_session_state()?;
                let _ = screen.render();
                drop(completion_tx); // action ends here, notify the action initiator
            },
            ScreenInstruction::QueryTabNames(client_id, completion_tx) => {
                let tab_names = screen
                    .get_tabs_mut()
                    .values()
                    .map(|tab| tab.name.clone())
                    .collect::<Vec<String>>();
                screen.bus.senders.send_to_server(ServerInstruction::Log(
                    tab_names,
                    client_id,
                    completion_tx,
                ))?;
            },
            ScreenInstruction::FocusPaneWithId(
                pane_id,
                should_float_if_hidden,
                should_be_in_place_if_hidden,
                client_id,
                mut completion_tx,
            ) => {
                let pane_exists = screen
                    .tabs
                    .iter()
                    .any(|(_, tab)| tab.has_pane_with_pid(&pane_id));
                if !pane_exists {
                    if let Some(c) = completion_tx.as_mut() {
                        c.set_exit_status(1);
                        c.set_error_message(format!("Pane with id {:?} not found", pane_id));
                    }
                } else {
                    let already_focused = screen
                        .get_active_pane_id(&client_id)
                        .map(|active| active == pane_id)
                        .unwrap_or(false);
                    if already_focused {
                        if let Some(c) = completion_tx.as_mut() {
                            c.set_exit_status(1);
                            c.set_error_message(format!("Pane {:?} is already focused", pane_id));
                        }
                    } else {
                        screen.focus_pane_with_id(
                            pane_id,
                            should_float_if_hidden,
                            should_be_in_place_if_hidden,
                            client_id,
                        )?;
                        screen.clear_bell_for_pane_id(pane_id, client_id);
                        screen.sync_scroll_mode_on_focus(client_id)?;
                        screen.log_and_report_session_state()?;
                    }
                }
            },
            ScreenInstruction::RenamePane(
                pane_id,
                new_name,
                _completion_tx, // the action ends here, dropping this will release anything
                                // waiting for it
            ) => {
                let all_tabs = screen.get_tabs_mut();
                for tab in all_tabs.values_mut() {
                    if tab.has_pane_with_pid(&pane_id) {
                        match tab.rename_pane(new_name, pane_id) {
                            Ok(()) => drop(screen.render()),
                            Err(e) => log::error!("Failed to rename pane: {:?}", e),
                        }
                        break;
                    }
                }
                screen.log_and_report_session_state()?;
            },
            ScreenInstruction::RenameActivePane(new_name, client_id, completion_tx) => {
                if screen.has_no_client_to_act_for(client_id) {
                    screen.report_no_client_to_act_for(
                        client_id,
                        "Cannot rename the focused pane: no client is attached to this session. Target a pane explicitly with --pane-id.".to_owned(),
                        completion_tx,
                    );
                } else {
                    active_tab_and_connected_client_id!(
                        screen,
                        client_id,
                        |tab: &mut Tab, client_id: ClientId| tab
                            .rename_active_pane(new_name, client_id),
                        ?
                    );
                    screen.render()?;
                    screen.log_and_report_session_state()?;
                }
            },
            ScreenInstruction::RenameTab(
                tab_index,
                new_name,
                _completion_tx, // the action ends here, dropping this will release anything
                                // waiting for it
            ) => {
                // tab_index here is 1-based user input representing display position
                let tab_position = tab_index.saturating_sub(1); // Convert to 0-based

                match screen.get_tab_by_position_mut(tab_position) {
                    Some(tab) => {
                        tab.name = clean_string_from_control_and_linebreak(
                            &String::from_utf8_lossy(&new_name),
                        );
                    },
                    None => {
                        log::error!("Failed to find tab at position: {}", tab_position);
                    },
                }
                screen.log_and_report_session_state()?;
            },
            ScreenInstruction::GoToTabWithId(tab_id, client_id, _completion_tx) => {
                let client_id_to_switch = client_id
                    .and_then(|cid| {
                        if screen.active_tab_ids.contains_key(&cid) {
                            Some(cid)
                        } else {
                            screen.active_tab_ids.keys().next().copied()
                        }
                    })
                    .or_else(|| screen.active_tab_ids.keys().next().copied());

                if let Some(client_id) = client_id_to_switch {
                    // Get the position from the ID
                    if let Some(tab_position) = screen.get_tab_position_by_id(tab_id) {
                        // switch_active_tab expects 0-based position
                        screen.switch_active_tab(tab_position, None, true, client_id)?;
                        screen.render()?;

                        screen
                            .tab_history
                            .entry(client_id)
                            .or_insert_with(Vec::new)
                            .push(tab_id);
                    } else {
                        log::error!("Tab with ID {} not found", tab_id);
                    }
                }
            },
            ScreenInstruction::RenameTabWithId(tab_id, new_name, _completion_tx) => {
                // Use get_tab_by_id_mut() helper method
                if let Some(tab) = screen.get_tab_by_id_mut(tab_id) {
                    tab.name = clean_string_from_control_and_linebreak(&String::from_utf8_lossy(
                        &new_name,
                    ));
                    screen.log_and_report_session_state()?;
                } else {
                    log::error!("Failed to find tab with ID: {}", tab_id);
                }
            },
            ScreenInstruction::CloseTabWithId(tab_id, _completion_tx) => {
                if screen.get_tab_by_id(tab_id).is_some() {
                    screen.close_tab_by_id(tab_id).non_fatal();
                } else {
                    log::error!("Failed to find tab with ID: {}", tab_id);
                }
            },
            ScreenInstruction::BreakPane(default_shell, client_id, mut completion_tx) => {
                let default_layout = screen.default_layout.clone();
                let result = screen.break_pane(default_shell, default_layout, client_id);
                screen.handle_break_pane_result(result, &mut completion_tx);
            },
            ScreenInstruction::BreakPaneRight(client_id, mut completion_tx) => {
                let result = screen.break_pane_to_new_tab(Direction::Right, client_id);
                screen.handle_break_pane_result(result, &mut completion_tx);
            },
            ScreenInstruction::BreakPaneLeft(client_id, mut completion_tx) => {
                let result = screen.break_pane_to_new_tab(Direction::Left, client_id);
                screen.handle_break_pane_result(result, &mut completion_tx);
            },
            ScreenInstruction::ReplacePane(
                new_pane_id,
                hold_for_command,
                pane_title,
                invoked_with,
                close_replaced_pane,
                client_id_tab_index_or_pane_id,
                mut completion_tx,
            ) => {
                completion_tx
                    .as_mut()
                    .map(|c| c.set_affected_pane_id(new_pane_id));
                screen.replace_pane(
                    new_pane_id,
                    hold_for_command,
                    invoked_with,
                    pane_title,
                    close_replaced_pane,
                    client_id_tab_index_or_pane_id,
                )?;
                screen.finish_pane_creation(
                    new_pane_id,
                    &mut completion_tx,
                    &mut pending_events_waiting_for_pane,
                );
                drop(completion_tx);

                screen.log_and_report_session_state()?;
            },
            ScreenInstruction::SerializeLayoutForResurrection => {
                if screen.session_serialization {
                    screen.dump_layout_to_hd()?;
                }
            },
            ScreenInstruction::SaveSession(_client_id, completion_tx) => {
                screen.save_session_to_disk(completion_tx)?;
            },
            ScreenInstruction::RenameSession(name, client_id, _completion_tx) => {
                if let Err(error_text) = screen.rename_session(name)? {
                    log::error!("{}", error_text);
                    if let Some(os_input) = &mut screen.bus.os_input {
                        let _ = os_input.send_to_client(
                            client_id,
                            ServerToClientMsg::LogError {
                                lines: vec![error_text],
                            },
                        );
                    }
                }
            },
            ScreenInstruction::UpdateSessionNameDraft(input, client_id, _completion_tx) => {
                screen.update_session_name_draft(input, client_id)?;
                screen.render()?;
            },
            ScreenInstruction::UndoRenameSession(client_id, _completion_tx) => {
                screen.undo_session_rename(client_id)?;
                screen.render()?;
            },
            ScreenInstruction::Reconfigure {
                client_id,
                keybinds,
                default_mode,
                theme,
                host_theme_dark,
                host_theme_light,
                explicit_theme_hue,
                simplified_ui,
                default_shell,
                pane_frame_style,
                copy_to_clipboard,
                copy_command,
                copy_on_select,
                rounded_corners,
                hide_session_name,
                border_style,
                default_editor,
                mouse_scroll_resize,
                scroll_mode_sync,
                visual_bell,
                focus_follows_mouse,
                mouse_click_through,
                osc133_command_selection,
                word_separators,
                dangerously_enable_paste_buffer_read,
            } => {
                screen.host_theme_dark_styling = host_theme_dark;
                screen.host_theme_light_styling = host_theme_light;
                screen
                    .reconfigure(
                        keybinds,
                        default_mode,
                        theme,
                        simplified_ui,
                        default_shell,
                        pane_frame_style,
                        copy_command,
                        copy_to_clipboard,
                        copy_on_select,
                        rounded_corners,
                        hide_session_name,
                        border_style,
                        default_editor,
                        mouse_scroll_resize,
                        scroll_mode_sync,
                        visual_bell,
                        focus_follows_mouse,
                        mouse_click_through,
                        osc133_command_selection,
                        word_separators,
                        dangerously_enable_paste_buffer_read,
                        client_id,
                    )
                    .non_fatal();
                if explicit_theme_hue != screen.configured_explicit_theme_hue {
                    screen
                        .apply_configured_explicit_theme_hue(explicit_theme_hue)
                        .non_fatal();
                } else {
                    screen.reapply_effective_theme_mode().non_fatal();
                }
                screen.resolve_default_theme_mode().non_fatal();
            },
            ScreenInstruction::WriteToPaneId(bytes, pane_id, _completion) => {
                let mut should_update_ui = false;
                let all_tabs = screen.get_tabs_mut();
                for tab in all_tabs.values_mut() {
                    if tab.has_pane_with_pid(&pane_id) {
                        should_update_ui = ui_update_needed(
                            tab.write_to_pane_id(&None, bytes, false, pane_id, None, None),
                        );
                        break;
                    }
                }
                screen.render()?;
                if should_update_ui {
                    screen.log_and_report_session_state()?;
                }
            },
            ScreenInstruction::Paste(bytes, pane_id, client_id, _completion) => {
                let mut should_update_ui = false;
                match pane_id {
                    Some(pane_id) => {
                        let all_tabs = screen.get_tabs_mut();
                        for tab in all_tabs.values_mut() {
                            if tab.has_pane_with_pid(&pane_id) {
                                should_update_ui = ui_update_needed(tab.paste_to_pane_id(
                                    bytes,
                                    pane_id,
                                    _completion,
                                ));
                                break;
                            }
                        }
                    },
                    None => {
                        active_tab_and_connected_client_id!(
                            screen,
                            client_id,
                            |tab: &mut Tab, _client_id: ClientId| {
                                should_update_ui = ui_update_needed(tab.paste_to_active_terminal(
                                    bytes,
                                    client_id,
                                    _completion,
                                ));
                            }
                        );
                    },
                }
                screen.render()?;
                if should_update_ui {
                    screen.log_and_report_session_state()?;
                }
            },
            ScreenInstruction::SetPaneColor(pane_id, fg, bg, _completion) => {
                let all_tabs = screen.get_tabs_mut();
                for tab in all_tabs.values_mut() {
                    if tab.has_pane_with_pid(&pane_id) {
                        tab.set_pane_color(pane_id, fg, bg).non_fatal();
                        break;
                    }
                }
                screen.render()?;
            },
            ScreenInstruction::TogglePaneBorderless(pane_id, _completion_tx) => {
                screen.toggle_pane_borderless(pane_id);
                let _ = screen.render();
            },
            ScreenInstruction::SetPaneBorderless(pane_id, borderless, _completion_tx) => {
                screen.set_pane_borderless(pane_id, borderless);
                let _ = screen.render();
            },
            ScreenInstruction::SetPaneBorderStyle(pane_id, border_style, mut completion_tx) => {
                if !screen.set_pane_border_style(pane_id, border_style) {
                    log::error!("Pane with id {:?} not found", pane_id);
                    if let Some(c) = completion_tx.as_mut() {
                        c.set_exit_status(1);
                        c.set_error_message(format!("Pane with id {:?} not found", pane_id));
                    }
                }
                let _ = screen.render();
            },
            ScreenInstruction::StartRenamePaneWithPaneId(pane_id, client_id) => {
                screen.start_rename_pane_with_pane_id(pane_id, client_id);
                screen.render()?;
            },
            ScreenInstruction::StartRenameTabWithTabId(tab_id, client_id) => {
                screen.start_rename_tab_with_tab_id(tab_id, client_id);
                screen.render()?;
            },
            ScreenInstruction::WaitForPaneExit(pane_id, waiter) => {
                screen.wait_for_pane_exit(pane_id, waiter);
            },
            ScreenInstruction::SetGraphemeClusters(enabled) => {
                screen.update_grapheme_clusters(enabled);
            },
            ScreenInstruction::SetOnQuit(on_quit) => {
                screen.on_quit = on_quit;
            },
            ScreenInstruction::UpdateMousebinds(client_id, mousebinds) => {
                screen.client_mousebinds.insert(client_id, mousebinds);
            },
            // Pane-targeting CLI handlers
            ScreenInstruction::ScrollUpWithPaneId(pane_id, mut _completion_tx) => {
                let all_tabs = screen.get_tabs_mut();
                let mut found = false;
                for tab in all_tabs.values_mut() {
                    if tab.has_pane_with_pid(&pane_id) {
                        tab.scroll_up_by_pane_id(pane_id);
                        found = true;
                        break;
                    }
                }
                if !found {
                    log::error!("Pane with id {:?} not found", pane_id);
                    if let Some(ref mut c) = _completion_tx {
                        c.set_exit_status(1);
                        c.set_error_message(format!("Pane with id {:?} not found", pane_id));
                    }
                }
                screen.sync_scroll_mode_for_pane_id(pane_id)?;
                screen.render()?;
            },
            ScreenInstruction::ScrollDownWithPaneId(pane_id, mut _completion_tx) => {
                let all_tabs = screen.get_tabs_mut();
                let mut found = false;
                for tab in all_tabs.values_mut() {
                    if tab.has_pane_with_pid(&pane_id) {
                        tab.scroll_down_by_pane_id(pane_id).non_fatal();
                        found = true;
                        break;
                    }
                }
                if !found {
                    log::error!("Pane with id {:?} not found", pane_id);
                    if let Some(ref mut c) = _completion_tx {
                        c.set_exit_status(1);
                        c.set_error_message(format!("Pane with id {:?} not found", pane_id));
                    }
                }
                screen.sync_scroll_mode_for_pane_id(pane_id)?;
                screen.render()?;
            },
            ScreenInstruction::ScrollToTopWithPaneId(pane_id, mut _completion_tx) => {
                let all_tabs = screen.get_tabs_mut();
                let mut found = false;
                for tab in all_tabs.values_mut() {
                    if tab.has_pane_with_pid(&pane_id) {
                        tab.scroll_to_top_by_pane_id(pane_id).non_fatal();
                        found = true;
                        break;
                    }
                }
                if !found {
                    log::error!("Pane with id {:?} not found", pane_id);
                    if let Some(ref mut c) = _completion_tx {
                        c.set_exit_status(1);
                        c.set_error_message(format!("Pane with id {:?} not found", pane_id));
                    }
                }
                screen.sync_scroll_mode_for_pane_id(pane_id)?;
                screen.render()?;
            },
            ScreenInstruction::ScrollToBottomWithPaneId(pane_id, mut _completion_tx) => {
                let all_tabs = screen.get_tabs_mut();
                let mut found = false;
                for tab in all_tabs.values_mut() {
                    if tab.has_pane_with_pid(&pane_id) {
                        tab.scroll_to_bottom_by_pane_id(pane_id).non_fatal();
                        found = true;
                        break;
                    }
                }
                if !found {
                    log::error!("Pane with id {:?} not found", pane_id);
                    if let Some(ref mut c) = _completion_tx {
                        c.set_exit_status(1);
                        c.set_error_message(format!("Pane with id {:?} not found", pane_id));
                    }
                }
                screen.sync_scroll_mode_for_pane_id(pane_id)?;
                screen.render()?;
            },
            ScreenInstruction::PageScrollUpWithPaneId(pane_id, mut _completion_tx) => {
                let all_tabs = screen.get_tabs_mut();
                let mut found = false;
                for tab in all_tabs.values_mut() {
                    if tab.has_pane_with_pid(&pane_id) {
                        tab.page_scroll_up_by_pane_id(pane_id);
                        found = true;
                        break;
                    }
                }
                if !found {
                    log::error!("Pane with id {:?} not found", pane_id);
                    if let Some(ref mut c) = _completion_tx {
                        c.set_exit_status(1);
                        c.set_error_message(format!("Pane with id {:?} not found", pane_id));
                    }
                }
                screen.sync_scroll_mode_for_pane_id(pane_id)?;
                screen.render()?;
            },
            ScreenInstruction::PageScrollDownWithPaneId(pane_id, mut _completion_tx) => {
                let all_tabs = screen.get_tabs_mut();
                let mut found = false;
                for tab in all_tabs.values_mut() {
                    if tab.has_pane_with_pid(&pane_id) {
                        tab.page_scroll_down_by_pane_id(pane_id).non_fatal();
                        found = true;
                        break;
                    }
                }
                if !found {
                    log::error!("Pane with id {:?} not found", pane_id);
                    if let Some(ref mut c) = _completion_tx {
                        c.set_exit_status(1);
                        c.set_error_message(format!("Pane with id {:?} not found", pane_id));
                    }
                }
                screen.sync_scroll_mode_for_pane_id(pane_id)?;
                screen.render()?;
            },
            ScreenInstruction::HalfPageScrollUpWithPaneId(pane_id, mut _completion_tx) => {
                let all_tabs = screen.get_tabs_mut();
                let mut found = false;
                for tab in all_tabs.values_mut() {
                    if tab.has_pane_with_pid(&pane_id) {
                        tab.half_page_scroll_up_by_pane_id(pane_id);
                        found = true;
                        break;
                    }
                }
                if !found {
                    log::error!("Pane with id {:?} not found", pane_id);
                    if let Some(ref mut c) = _completion_tx {
                        c.set_exit_status(1);
                        c.set_error_message(format!("Pane with id {:?} not found", pane_id));
                    }
                }
                screen.sync_scroll_mode_for_pane_id(pane_id)?;
                screen.render()?;
            },
            ScreenInstruction::HalfPageScrollDownWithPaneId(pane_id, mut _completion_tx) => {
                let all_tabs = screen.get_tabs_mut();
                let mut found = false;
                for tab in all_tabs.values_mut() {
                    if tab.has_pane_with_pid(&pane_id) {
                        tab.half_page_scroll_down_by_pane_id(pane_id).non_fatal();
                        found = true;
                        break;
                    }
                }
                if !found {
                    log::error!("Pane with id {:?} not found", pane_id);
                    if let Some(ref mut c) = _completion_tx {
                        c.set_exit_status(1);
                        c.set_error_message(format!("Pane with id {:?} not found", pane_id));
                    }
                }
                screen.sync_scroll_mode_for_pane_id(pane_id)?;
                screen.render()?;
            },
            ScreenInstruction::ResizeWithPaneId(pane_id, strategy, mut _completion_tx) => {
                let all_tabs = screen.get_tabs_mut();
                let mut found = false;
                for tab in all_tabs.values_mut() {
                    if tab.has_pane_with_pid(&pane_id) {
                        tab.resize_by_pane_id(pane_id, strategy);
                        found = true;
                        break;
                    }
                }
                if !found {
                    log::error!("Pane with id {:?} not found", pane_id);
                    if let Some(ref mut c) = _completion_tx {
                        c.set_exit_status(1);
                        c.set_error_message(format!("Pane with id {:?} not found", pane_id));
                    }
                }
                screen.render()?;
                screen.log_and_report_session_state()?;
            },
            ScreenInstruction::MovePaneWithPaneIdCli(pane_id, direction, mut _completion_tx) => {
                let all_tabs = screen.get_tabs_mut();
                let mut found = false;
                for tab in all_tabs.values_mut() {
                    if tab.has_pane_with_pid(&pane_id) {
                        tab.move_pane_by_pane_id(pane_id, direction);
                        found = true;
                        break;
                    }
                }
                if !found {
                    log::error!("Pane with id {:?} not found", pane_id);
                    if let Some(ref mut c) = _completion_tx {
                        c.set_exit_status(1);
                        c.set_error_message(format!("Pane with id {:?} not found", pane_id));
                    }
                }
                screen.render()?;
                screen.log_and_report_session_state()?;
            },
            ScreenInstruction::MovePaneBackwardsWithPaneId(pane_id, mut _completion_tx) => {
                let all_tabs = screen.get_tabs_mut();
                let mut found = false;
                for tab in all_tabs.values_mut() {
                    if tab.has_pane_with_pid(&pane_id) {
                        tab.move_pane_backwards_by_pane_id(pane_id);
                        found = true;
                        break;
                    }
                }
                if !found {
                    log::error!("Pane with id {:?} not found", pane_id);
                    if let Some(ref mut c) = _completion_tx {
                        c.set_exit_status(1);
                        c.set_error_message(format!("Pane with id {:?} not found", pane_id));
                    }
                }
                screen.render()?;
                screen.log_and_report_session_state()?;
            },
            ScreenInstruction::ClearScreenWithPaneId(pane_id, mut _completion_tx) => {
                let all_tabs = screen.get_tabs_mut();
                let mut found = false;
                for tab in all_tabs.values_mut() {
                    if tab.has_pane_with_pid(&pane_id) {
                        tab.clear_screen_by_pane_id(pane_id).non_fatal();
                        found = true;
                        break;
                    }
                }
                if !found {
                    log::error!("Pane with id {:?} not found", pane_id);
                    if let Some(ref mut c) = _completion_tx {
                        c.set_exit_status(1);
                        c.set_error_message(format!("Pane with id {:?} not found", pane_id));
                    }
                }
                screen.render()?;
            },
            ScreenInstruction::EditScrollbackWithPaneId(pane_id, ansi, completion_tx) => {
                let all_tabs = screen.get_tabs_mut();
                let mut found = false;
                for tab in all_tabs.values_mut() {
                    if tab.has_pane_with_pid(&pane_id) {
                        if ansi {
                            tab.edit_scrollback_raw_for_pane_with_id(pane_id, completion_tx)
                                .non_fatal();
                        } else {
                            tab.edit_scrollback_for_pane_with_id(pane_id, completion_tx)
                                .non_fatal();
                        }
                        found = true;
                        break;
                    }
                }
                if !found {
                    log::error!("Pane with id {:?} not found", pane_id);
                }
                screen.render()?;
            },
            ScreenInstruction::ToggleFullscreenWithPaneId(pane_id, mut _completion_tx) => {
                let all_tabs = screen.get_tabs_mut();
                let mut found = false;
                for tab in all_tabs.values_mut() {
                    if tab.has_pane_with_pid(&pane_id) {
                        tab.toggle_fullscreen_by_pane_id(pane_id);
                        found = true;
                        break;
                    }
                }
                if !found {
                    log::error!("Pane with id {:?} not found", pane_id);
                    if let Some(ref mut c) = _completion_tx {
                        c.set_exit_status(1);
                        c.set_error_message(format!("Pane with id {:?} not found", pane_id));
                    }
                }
                screen.render()?;
                screen.log_and_report_session_state()?;
            },
            ScreenInstruction::ToggleNoUiFullscreenWithPaneId(pane_id, mut _completion_tx) => {
                let all_tabs = screen.get_tabs_mut();
                let mut found = false;
                for tab in all_tabs.values_mut() {
                    if tab.has_pane_with_pid(&pane_id) {
                        tab.toggle_no_ui_fullscreen_by_pane_id(pane_id);
                        found = true;
                        break;
                    }
                }
                if !found {
                    log::error!("Pane with id {:?} not found", pane_id);
                    if let Some(ref mut c) = _completion_tx {
                        c.set_exit_status(1);
                        c.set_error_message(format!("Pane with id {:?} not found", pane_id));
                    }
                }
                screen.render()?;
                screen.log_and_report_session_state()?;
            },
            ScreenInstruction::CloseFocusWithPaneId(pane_id, completion_tx) => {
                let all_tabs = screen.get_tabs_mut();
                let mut found = false;
                for tab in all_tabs.values_mut() {
                    if tab.has_pane_with_pid(&pane_id) {
                        tab.close_pane_by_pane_id(pane_id, completion_tx)
                            .non_fatal();
                        found = true;
                        break;
                    }
                }
                if !found {
                    log::error!("Pane with id {:?} not found", pane_id);
                }
                screen.render()?;
                screen.log_and_report_session_state()?;
            },
            ScreenInstruction::RenamePaneWithPaneId(pane_id, name, mut _completion_tx) => {
                let all_tabs = screen.get_tabs_mut();
                let mut found = false;
                for tab in all_tabs.values_mut() {
                    if tab.has_pane_with_pid(&pane_id) {
                        tab.rename_pane_by_pane_id(pane_id, name).non_fatal();
                        found = true;
                        break;
                    }
                }
                if !found {
                    log::error!("Pane with id {:?} not found", pane_id);
                    if let Some(ref mut c) = _completion_tx {
                        c.set_exit_status(1);
                        c.set_error_message(format!("Pane with id {:?} not found", pane_id));
                    }
                }
                screen.render()?;
                screen.log_and_report_session_state()?;
            },
            ScreenInstruction::UndoRenamePaneWithPaneId(pane_id, mut _completion_tx) => {
                let title_before = screen.pane_title(pane_id);
                let all_tabs = screen.get_tabs_mut();
                let mut found = false;
                for tab in all_tabs.values_mut() {
                    if tab.has_pane_with_pid(&pane_id) {
                        tab.undo_rename_pane_by_pane_id(pane_id);
                        found = true;
                        break;
                    }
                }
                if !found {
                    log::error!("Pane with id {:?} not found", pane_id);
                    if let Some(ref mut c) = _completion_tx {
                        c.set_exit_status(1);
                        c.set_error_message(format!("Pane with id {:?} not found", pane_id));
                    }
                }
                screen.render()?;
                if found && screen.pane_title(pane_id) != title_before {
                    screen.log_and_report_session_state()?;
                }
            },
            // Tab-targeting CLI handlers
            ScreenInstruction::UndoRenameTabWithTabId(tab_id, mut _completion_tx) => {
                if let Some(tab) = screen.tabs.get_mut(&tab_id) {
                    if tab.name != tab.prev_name {
                        tab.name = tab.prev_name.clone();
                        screen.log_and_report_session_state()?;
                    }
                } else {
                    log::error!("Tab with id {} not found", tab_id);
                    if let Some(ref mut c) = _completion_tx {
                        c.set_exit_status(1);
                        c.set_error_message(format!("Tab with id {} not found", tab_id));
                    }
                }
                screen.render()?;
            },
            ScreenInstruction::ToggleActiveSyncTabWithTabId(tab_id, mut _completion_tx) => {
                if let Some(tab) = screen.tabs.get_mut(&tab_id) {
                    tab.toggle_sync_panes_is_active();
                } else {
                    log::error!("Tab with id {} not found", tab_id);
                    if let Some(ref mut c) = _completion_tx {
                        c.set_exit_status(1);
                        c.set_error_message(format!("Tab with id {} not found", tab_id));
                    }
                }
                screen.log_and_report_session_state()?;
                screen.render()?;
            },
            ScreenInstruction::MoveTabWithTabId(tab_id, direction, mut _completion_tx) => {
                if pending_tab_ids.is_empty() {
                    let tab_found = screen.move_tab_by_id(tab_id, direction).unwrap_or(true);
                    if !tab_found {
                        mark_action_as_failed(
                            &mut _completion_tx,
                            &format!("Tab with id {} not found", tab_id),
                        );
                    }
                    screen.render()?;
                } else {
                    pending_events_waiting_for_tab.push(ScreenInstruction::MoveTabWithTabId(
                        tab_id,
                        direction,
                        _completion_tx,
                    ));
                }
            },
            ScreenInstruction::MoveTabToPosition(tab_id, position, mut _completion_tx) => {
                if pending_tab_ids.is_empty() {
                    let tab_found = screen.move_tab_to_position(tab_id, position);
                    if !tab_found {
                        mark_action_as_failed(
                            &mut _completion_tx,
                            &format!("Tab with id {} not found", tab_id),
                        );
                    }
                    screen.render()?;
                } else {
                    pending_events_waiting_for_tab.push(ScreenInstruction::MoveTabToPosition(
                        tab_id,
                        position,
                        _completion_tx,
                    ));
                }
            },
        }
    }
    Ok(())
}

#[path = "./unit/screen_tests.rs"]
#[cfg(test)]
mod screen_tests;
