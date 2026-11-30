#[cfg(not(windows))]
#[path = "os_input_output_unix.rs"]
mod os_input_output_unix;
#[cfg(windows)]
#[path = "os_input_output_windows.rs"]
mod os_input_output_windows;

pub mod host_query;
pub mod os_input_output;
pub mod output;
pub mod panes;
pub mod tab;
pub mod vt_parser;

pub mod background_jobs;
mod global_async_runtime;
mod pty;
mod pty_writer;
mod route;
mod screen;
mod session_layout_metadata;
pub mod shell_integration;
mod terminal_bytes;
mod thread_bus;
mod ui;

use background_jobs::{background_jobs_main, BackgroundJob};
use log::info;
use pty_writer::{pty_writer_main, PtyWriteInstruction};
use std::collections::{HashMap, HashSet};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, RwLock},
    thread,
};
use zellij_utils::envs;
use zellij_utils::pane_size::Size;

use zellij_utils::input::cli_assets::CliAssets;
use zellij_utils::input::options::{PaneFrameStyle, DEFAULT_WORD_SEPARATORS};

use crate::{
    os_input_output::{env_value, PaneEnv, ServerOsApi},
    output::RenderPayload,
    panes::PaneId,
    pty::{pty_thread_main, Pty, PtyInstruction},
    screen::{screen_thread_main, ScreenInstruction},
    thread_bus::{Bus, ThreadSenders},
};
use route::{route_thread_main, NotificationEnd};
use zellij_utils::{
    channels::{self, ChannelWithContext, SenderWithContext},
    consts::{DEFAULT_SCROLL_BUFFER_SIZE, SCROLL_BUFFER_SIZE},
    data::{ConnectToSession, HostTerminalThemeMode, InputMode, Style, Styling},
    errors::{prelude::*, ContextType, ErrorInstruction, FatalError, ServerContext},
    home::default_layout_dir,
    input::{
        command::{RunCommand, TerminalAction},
        config::{watch_config_file_changes, Config},
        keybinds::Keybinds,
        layout::Layout,
        options::Options,
    },
    ipc::{
        ClientAttributes, ClientToServerMsg, ExitReason, IpcReceiveError, IpcReceiverWithContext,
        ServerToClientMsg,
    },
};

pub use zellij_utils::data::ClientId;

pub(crate) type SharedKeybinds = Arc<zellij_utils::data::KeybindsVec>;

#[cfg(not(windows))]
const ACCEPT_ERROR_BACKOFF: std::time::Duration = std::time::Duration::from_millis(100);

const PRE_HANDSHAKE_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
const UNREADABLE_FIRST_MESSAGE_ERROR: &str = "This session could not read the request. It may be running a different version of uzellij that does not support it.";

/// Instructions related to server-side application
#[derive(Debug, Clone)]
pub enum ServerInstruction {
    FirstClientConnected(CliAssets, ClientId),
    Render(Option<HashMap<ClientId, RenderPayload>>),
    UnblockInputThread,
    ClientExit(ClientId, Option<NotificationEnd>),
    RemoveClient(ClientId),
    Error(String),
    KillSession,
    DetachSession(Vec<ClientId>, Option<NotificationEnd>),
    AttachClient(
        CliAssets,
        Option<usize>, // tab position to focus
        Option<u32>,   // pane_id to focus
        ClientId,
    ),
    ConnStatus(ClientId),
    Log(Vec<String>, ClientId, Option<NotificationEnd>),
    LogError(Vec<String>, ClientId, Option<NotificationEnd>),
    SwitchSession(ConnectToSession, ClientId, Option<NotificationEnd>),
    SwitchSessionAndCloseCurrent(ConnectToSession, ClientId, Option<NotificationEnd>),
    HistoryMove(
        zellij_utils::session_history::HistoryMove,
        ClientId,
        Option<NotificationEnd>,
    ),
    SessionRenamed(String),
    DisconnectAllClientsExcept(ClientId, ExitReason),
    ChangeMode(ClientId, InputMode, Option<NotificationEnd>),
    ChangeModeForAllClients(InputMode),
    HostTerminalThemeModeChanged(Option<ClientId>, HostTerminalThemeMode),
    ConfigFileChanged(Config),
    ClearCommandOutputFlash(PaneId),
    /// Relay a forwarded-query dispatch from Screen to the server main
    /// loop. The main loop writes `ServerToClientMsg::ForwardQueryToHost`
    ForwardQueryToHost(u32, Vec<u8>, bool),
}

impl From<&ServerInstruction> for ServerContext {
    fn from(server_instruction: &ServerInstruction) -> Self {
        match *server_instruction {
            ServerInstruction::FirstClientConnected(..) => ServerContext::NewClient,
            ServerInstruction::Render(..) => ServerContext::Render,
            ServerInstruction::UnblockInputThread => ServerContext::UnblockInputThread,
            ServerInstruction::ClientExit(..) => ServerContext::ClientExit,
            ServerInstruction::RemoveClient(..) => ServerContext::RemoveClient,
            ServerInstruction::Error(_) => ServerContext::Error,
            ServerInstruction::KillSession => ServerContext::KillSession,
            ServerInstruction::DetachSession(..) => ServerContext::DetachSession,
            ServerInstruction::AttachClient(..) => ServerContext::AttachClient,
            ServerInstruction::ConnStatus(..) => ServerContext::ConnStatus,
            ServerInstruction::Log(..) => ServerContext::Log,
            ServerInstruction::LogError(..) => ServerContext::LogError,
            ServerInstruction::SwitchSession(..) => ServerContext::SwitchSession,
            ServerInstruction::SwitchSessionAndCloseCurrent(..) => {
                ServerContext::SwitchSessionAndCloseCurrent
            },
            ServerInstruction::HistoryMove(..) => ServerContext::HistoryMove,
            ServerInstruction::SessionRenamed(..) => ServerContext::SessionRenamed,
            ServerInstruction::DisconnectAllClientsExcept(..) => {
                ServerContext::DisconnectAllClientsExcept
            },
            ServerInstruction::ChangeMode(..) => ServerContext::ChangeMode,
            ServerInstruction::ChangeModeForAllClients(..) => {
                ServerContext::ChangeModeForAllClients
            },
            ServerInstruction::ConfigFileChanged(..) => ServerContext::ConfigFileChanged,
            ServerInstruction::HostTerminalThemeModeChanged(..) => {
                ServerContext::HostTerminalThemeModeChanged
            },
            ServerInstruction::ClearCommandOutputFlash(..) => {
                ServerContext::ClearCommandOutputFlash
            },
            ServerInstruction::ForwardQueryToHost(..) => ServerContext::ForwardQueryToHost,
        }
    }
}

impl ErrorInstruction for ServerInstruction {
    fn error(err: String) -> Self {
        ServerInstruction::Error(err)
    }
}

/// The configuration every client of the session runs with.
///
/// `saved_config` is the config file as last read. Each client gets its own runtime copy so that
/// command line keybinding overrides (`--keybinds-preset` and friends) and runtime mode changes
/// stay per-client; when the file changes, every client is rebased on the new file.
#[derive(Debug, Clone, Default)]
pub(crate) struct SessionConfiguration {
    command_line_keybinds: HashMap<ClientId, Options>,
    base_modes: HashMap<ClientId, InputMode>,
    runtime_config: HashMap<ClientId, Config>,
    saved_config: Config,
}

impl SessionConfiguration {
    pub fn take_base_mode_change(&mut self, client_id: ClientId, base_mode: InputMode) -> bool {
        match self.base_modes.insert(client_id, base_mode) {
            Some(previous_base_mode) => previous_base_mode != base_mode,
            None => false,
        }
    }
    pub fn client_ids(&self) -> Vec<ClientId> {
        let mut client_ids: Vec<ClientId> = self.runtime_config.keys().copied().collect();
        client_ids.sort();
        client_ids
    }
    /// The config file changed on disk: rebase every client on it. Returns the clients whose
    /// configuration actually changed.
    pub fn change_saved_config(&mut self, new_saved_config: Config) -> Vec<(ClientId, Config)> {
        self.saved_config = new_saved_config.clone();
        let mut config_changes = vec![];
        for client_id in self.client_ids() {
            let Some(current) = self.runtime_config.get(&client_id).cloned() else {
                continue;
            };
            let mut rebased = new_saved_config.clone();
            if let Some(command_line_keybinds) = self.command_line_keybinds.get(&client_id) {
                rebased.apply_command_line_keybinds(command_line_keybinds);
            }
            self.share_keybinds(&mut rebased);
            if rebased != current {
                self.runtime_config.insert(client_id, rebased.clone());
                config_changes.push((client_id, rebased));
            }
        }
        config_changes
    }
    pub fn set_saved_configuration(&mut self, config: Config) {
        self.saved_config = config;
    }
    pub fn set_client_runtime_configuration(
        &mut self,
        client_id: ClientId,
        mut client_config: Config,
    ) {
        let mut command_line_keybinds = Options::default();
        command_line_keybinds.keybinds_preset = client_config.options.keybinds_preset.clone();
        command_line_keybinds.keybinds_primary = client_config.options.keybinds_primary.clone();
        command_line_keybinds.keybinds_secondary = client_config.options.keybinds_secondary.clone();
        command_line_keybinds.keybinds_unlock = client_config.options.keybinds_unlock.clone();
        self.command_line_keybinds
            .insert(client_id, command_line_keybinds);
        if client_config.has_command_line_keybinds() {
            client_config.resolve_keybinds();
        }
        self.share_keybinds(&mut client_config);
        self.base_modes.insert(
            client_id,
            client_config.options.default_mode.unwrap_or_default(),
        );
        self.runtime_config.insert(client_id, client_config);
    }
    fn share_keybinds(&self, config: &mut Config) {
        let known_configs =
            || std::iter::once(&self.saved_config).chain(self.runtime_config.values());
        if known_configs().any(|known| Arc::ptr_eq(&known.keybinds, &config.keybinds)) {
            return;
        }
        if let Some(known) = known_configs().find(|known| known.keybinds == config.keybinds) {
            config.keybinds = known.keybinds.clone();
        }
    }
    pub fn remove_client(&mut self, client_id: &ClientId) {
        self.command_line_keybinds.remove(client_id);
        self.base_modes.remove(client_id);
        self.runtime_config.remove(client_id);
    }
    pub fn get_client_keybinds(&self, client_id: &ClientId) -> &Keybinds {
        self.runtime_config
            .get(client_id)
            .map(|c| c.keybinds.as_ref())
            .unwrap_or(self.saved_config.keybinds.as_ref())
    }
    pub fn get_client_default_input_mode(&self, client_id: &ClientId) -> InputMode {
        self.runtime_config
            .get(client_id)
            .or_else(|| Some(&self.saved_config))
            .and_then(|c| c.options.default_mode.clone())
            .unwrap_or_default()
    }
    pub fn get_client_configuration(&self, client_id: &ClientId) -> Config {
        self.runtime_config
            .get(client_id)
            .or_else(|| Some(&self.saved_config))
            .cloned()
            .unwrap_or_default()
    }
}

pub(crate) struct SessionMetaData {
    pub senders: ThreadSenders,
    pub default_shell: Option<TerminalAction>,
    pub current_input_modes: HashMap<ClientId, InputMode>,
    pub session_configuration: SessionConfiguration,
    pub terminal_command_submitted: Arc<std::sync::atomic::AtomicBool>,
    screen_thread: Option<thread::JoinHandle<()>>,
    pty_thread: Option<thread::JoinHandle<()>>,
    pty_writer_thread: Option<thread::JoinHandle<()>>,
    background_jobs_thread: Option<thread::JoinHandle<()>>,
    applied_env: AppliedEnv,
}

impl SessionMetaData {
    fn sync_pane_env(&mut self, env: &HashMap<String, String>) {
        self.applied_env.sync(env);
    }
    pub fn get_client_keybinds_and_mode(
        &self,
        client_id: &ClientId,
    ) -> Option<(&Keybinds, &InputMode, InputMode)> {
        // (keybinds, current_input_mode,
        // default_input_mode)
        let client_keybinds = self.session_configuration.get_client_keybinds(client_id);
        let default_input_mode = self
            .session_configuration
            .get_client_default_input_mode(client_id);
        match self.current_input_modes.get(client_id) {
            Some(client_input_mode) => {
                Some((client_keybinds, client_input_mode, default_input_mode))
            },
            _ => None,
        }
    }
    pub fn change_mode_for_all_clients(&mut self, input_mode: InputMode) {
        let all_clients: Vec<ClientId> = self.current_input_modes.keys().copied().collect();
        for client_id in all_clients {
            self.current_input_modes.insert(client_id, input_mode);
        }
    }
    pub fn propagate_configuration_changes(&mut self, config_changes: Vec<(ClientId, Config)>) {
        let mut converted_keybinds: Vec<(Arc<Keybinds>, SharedKeybinds)> = vec![];
        for (client_id, new_config) in config_changes {
            self.sync_pane_env(new_config.env.inner());
            let pane_env = self.applied_env.pane_env();
            let base_mode = new_config.options.default_mode.unwrap_or_default();
            let base_mode_changed = self
                .session_configuration
                .take_base_mode_change(client_id, base_mode);

            self.default_shell = new_config.options.default_shell.as_ref().map(|shell| {
                TerminalAction::RunCommand(RunCommand {
                    command: shell.clone(),
                    cwd: new_config.options.default_cwd.clone(),
                    use_terminal_title: true,
                    ..Default::default()
                })
            });
            let host_theme_dark = new_config.theme_dark().map(|theme| theme.palette);
            let host_theme_light = new_config.theme_light().map(|theme| theme.palette);
            if new_config.options.theme_dark.is_some() && host_theme_dark.is_none() {
                log::warn!(
                    "theme_dark='{}' not found in themes; auto-theme switch disabled for dark.",
                    new_config.options.theme_dark.as_deref().unwrap_or("?")
                );
            }
            if new_config.options.theme_light.is_some() && host_theme_light.is_none() {
                log::warn!(
                    "theme_light='{}' not found in themes; auto-theme switch disabled for light.",
                    new_config.options.theme_light.as_deref().unwrap_or("?")
                );
            }
            let pane_frame_style = PaneFrameStyle::from_options(&new_config.options);
            let shared_keybinds = match converted_keybinds
                .iter()
                .find(|(keybinds, _)| Arc::ptr_eq(keybinds, &new_config.keybinds))
            {
                Some((_, shared_keybinds)) => shared_keybinds.clone(),
                None => {
                    let shared_keybinds: SharedKeybinds =
                        Arc::new(new_config.keybinds.to_keybinds_vec());
                    converted_keybinds.push((new_config.keybinds.clone(), shared_keybinds.clone()));
                    shared_keybinds
                },
            };
            self.senders
                .send_to_screen(ScreenInstruction::UpdateMousebinds(
                    client_id,
                    new_config.mousebinds.clone(),
                ))
                .unwrap();
            self.senders
                .send_to_screen(ScreenInstruction::Reconfigure {
                    client_id,
                    keybinds: shared_keybinds.clone(),
                    default_mode: new_config
                        .options
                        .default_mode
                        .unwrap_or_else(Default::default),
                    theme: new_config
                        .theme_config(new_config.options.theme.as_ref())
                        .unwrap_or_else(Styling::default),
                    host_theme_dark,
                    host_theme_light,
                    explicit_theme_hue: new_config.options.explicit_theme_hue,
                    simplified_ui: new_config.options.simplified_ui.unwrap_or(false),
                    default_shell: new_config
                        .options
                        .default_shell
                        .or_else(|| env_value(&pane_env, "SHELL").map(PathBuf::from)),
                    pane_frame_style,
                    copy_command: new_config.options.copy_command,
                    copy_to_clipboard: new_config.options.copy_clipboard,
                    copy_on_select: new_config.options.copy_on_select.unwrap_or(true),
                    rounded_corners: new_config.ui.pane_frames.rounded_corners,
                    hide_session_name: new_config.ui.pane_frames.hide_session_name,
                    border_style: new_config.ui.pane_frames.resolved_border_style(),
                    default_editor: new_config.options.scrollback_editor.clone().or_else(|| {
                        env_value(&pane_env, "EDITOR")
                            .or_else(|| env_value(&pane_env, "VISUAL"))
                            .map(PathBuf::from)
                    }),
                    mouse_scroll_resize: new_config.options.mouse_scroll_resize.unwrap_or(true),
                    scroll_mode_sync: new_config.options.scroll_mode_sync.unwrap_or(true),
                    visual_bell: new_config.options.visual_bell.unwrap_or(true),
                    focus_follows_mouse: new_config.options.focus_follows_mouse.unwrap_or(false),
                    mouse_click_through: new_config.options.mouse_click_through.unwrap_or(false),
                    osc133_command_selection: new_config
                        .options
                        .osc133_command_selection
                        .unwrap_or(true),
                    dangerously_enable_paste_buffer_read: new_config
                        .options
                        .dangerously_enable_paste_buffer_read
                        .unwrap_or(false),
                    word_separators: new_config
                        .options
                        .word_separators
                        .clone()
                        .unwrap_or_else(|| DEFAULT_WORD_SEPARATORS.to_owned()),
                })
                .unwrap();
            let _ = self
                .senders
                .send_to_screen(ScreenInstruction::SetGraphemeClusters(
                    new_config.options.grapheme_clusters.unwrap_or(true),
                ));
            let _ = self.senders.send_to_screen(ScreenInstruction::SetOnQuit(
                new_config.options.on_quit.unwrap_or_default(),
            ));
            if base_mode_changed {
                self.current_input_modes.insert(client_id, base_mode);
                self.senders
                    .send_to_screen(ScreenInstruction::ChangeMode(
                        base_mode,
                        Some(base_mode),
                        client_id,
                        None,
                    ))
                    .unwrap();
            }
            self.senders
                .send_to_pty(PtyInstruction::Reconfigure {
                    client_id,
                    default_editor: new_config.options.scrollback_editor,
                    pane_env: pane_env.clone(),
                })
                .unwrap();
        }
    }
}

impl Drop for SessionMetaData {
    fn drop(&mut self) {
        let _ = self
            .senders
            .send_to_screen(ScreenInstruction::SessionEnding);
        let _ = self.senders.send_to_pty(PtyInstruction::Exit);
        let _ = self.senders.send_to_screen(ScreenInstruction::Exit);
        let _ = self.senders.send_to_pty_writer(PtyWriteInstruction::Exit);
        let _ = self.senders.send_to_background_jobs(BackgroundJob::Exit);
        if let Some(screen_thread) = self.screen_thread.take() {
            let _ = screen_thread.join();
        }
        if let Some(pty_thread) = self.pty_thread.take() {
            let _ = pty_thread.join();
        }
        if let Some(pty_writer_thread) = self.pty_writer_thread.take() {
            let _ = pty_writer_thread.join();
        }
        if let Some(background_jobs_thread) = self.background_jobs_thread.take() {
            let _ = background_jobs_thread.join();
        }
    }
}

/// Remove a client from session state and synthesize empty
/// `ForwardedReplyFromHost` instructions for any host-query forwards
/// that had been dispatched to it. Without this, a client that goes
/// away while holding an in-flight forward leaves `Screen`'s
/// `forward_in_flight` flag stuck — the flag is only released by
/// replies, and no reply will ever come.
fn remove_client_and_flush_forwards(
    client_id: ClientId,
    os_input: &mut Box<dyn ServerOsApi>,
    session_state: &Arc<RwLock<SessionState>>,
    session_data: &Arc<RwLock<Option<SessionMetaData>>>,
) {
    let _ = os_input.remove_client(client_id);
    let stuck_tokens = session_state.write().unwrap().remove_client(client_id);
    if stuck_tokens.is_empty() {
        return;
    }
    if let Some(session) = session_data.read().unwrap().as_ref() {
        for token in stuck_tokens {
            let _ = session
                .senders
                .send_to_screen(ScreenInstruction::ForwardedReplyFromHost {
                    token,
                    reply_bytes: Vec::new(),
                });
        }
    }
}

macro_rules! remove_client {
    ($client_id:expr, $os_input:expr, $session_state:expr, $session_data:expr) => {
        $crate::remove_client_and_flush_forwards(
            $client_id,
            &mut $os_input,
            &$session_state,
            &$session_data,
        );
    };
}

macro_rules! send_to_client {
    ($client_id:expr, $os_input:expr, $msg:expr, $session_state:expr, $session_data:expr) => {
        let send_to_client_res = $os_input.send_to_client($client_id, $msg);
        if let Err(e) = send_to_client_res {
            // Try to recover the message
            let context = match e.downcast_ref::<ZellijError>() {
                Some(ZellijError::ClientTooSlow { .. }) => {
                    format!(
                        "client {} is processing server messages too slow",
                        $client_id
                    )
                },
                _ => {
                    format!("failed to route server message to client {}", $client_id)
                },
            };
            // Log it so it isn't lost
            Err::<(), _>(e).context(context).non_fatal();
            // failed to send to client, remove it
            remove_client!($client_id, $os_input, $session_state, $session_data);
        }
    };
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SessionState {
    clients: HashMap<ClientId, Option<Size>>,
    pipes: HashMap<String, ClientId>,     // String => pipe_id
    last_active_client: Option<ClientId>, // last client that sent a Key message
    /// Host-query forward tokens that have been dispatched to a
    /// specific client and are waiting for a reply. Used to clean up
    /// when that client disconnects (or when there's no client to
    /// dispatch to in the first place) — each stuck token gets an
    /// empty synthetic reply so `Screen`'s `forward_in_flight` slot
    /// releases and the queued forwards keep moving.
    forwards_in_flight: HashMap<u32, ClientId>,
    next_client_id: ClientId,
}

impl SessionState {
    pub fn other_clients_are_attached(&self, client_id: ClientId) -> bool {
        let pipe_ids: HashSet<ClientId> = self.pipes.values().copied().collect();
        self.clients
            .iter()
            .any(|(id, data)| *id != client_id && data.is_some() && !pipe_ids.contains(id))
    }
    pub fn new() -> Self {
        SessionState {
            clients: HashMap::new(),
            pipes: HashMap::new(),
            last_active_client: None,
            forwards_in_flight: HashMap::new(),
            next_client_id: 1,
        }
    }
    pub fn new_client(&mut self) -> ClientId {
        let client_id = match self.next_client_id.checked_add(1) {
            Some(following_client_id) => {
                let client_id = self.next_client_id;
                self.next_client_id = following_client_id;
                client_id
            },
            None => self.lowest_unused_client_id(),
        };
        self.clients.insert(client_id, None);
        client_id
    }
    fn lowest_unused_client_id(&self) -> ClientId {
        let taken: HashSet<ClientId> = self.clients.keys().copied().collect();
        let mut client_id = 1;
        while taken.contains(&client_id) {
            client_id += 1;
        }
        client_id
    }
    /// Remove a client and return any host-query tokens that had
    /// been dispatched to this client and were still awaiting a
    /// reply. Callers must synthesize an empty reply for each token
    /// (via `ScreenInstruction::ForwardedReplyFromHost`) so
    /// `Screen`'s in-flight slot releases and any queued forwards
    /// can proceed.
    pub fn remove_client(&mut self, client_id: ClientId) -> Vec<u32> {
        self.clients.remove(&client_id);
        self.pipes.retain(|_p_id, c_id| c_id != &client_id);
        self.clear_last_active_client(client_id);
        let stuck: Vec<u32> = self
            .forwards_in_flight
            .iter()
            .filter_map(|(token, owner)| (*owner == client_id).then_some(*token))
            .collect();
        for token in &stuck {
            self.forwards_in_flight.remove(token);
        }
        stuck
    }
    pub fn set_client_size(&mut self, client_id: ClientId, size: Size) {
        self.clients
            .entry(client_id)
            .or_insert_with(Default::default)
            .as_mut()
            .map(|s| *s = size);
    }
    pub fn set_client_data(&mut self, client_id: ClientId, size: Size) {
        self.clients.insert(client_id, Some(size));
    }
    pub fn client_ids(&self) -> Vec<ClientId> {
        self.clients.keys().copied().collect()
    }
    pub fn active_clients_are_connected(&self) -> bool {
        let ids_of_pipe_clients: HashSet<ClientId> = self.pipes.values().copied().collect();
        let mut active_clients_connected = false;
        for client_id in self.clients.keys() {
            if ids_of_pipe_clients.contains(client_id) {
                continue;
            }
            active_clients_connected = true;
        }
        active_clients_connected
    }
    pub fn set_last_active_client(&mut self, client_id: ClientId) {
        self.last_active_client = Some(client_id);
    }
    pub fn get_last_active_client(&self) -> Option<ClientId> {
        self.last_active_client
    }
    pub fn clear_last_active_client(&mut self, client_id: ClientId) {
        if self.last_active_client == Some(client_id) {
            self.last_active_client = None;
        }
    }
    pub fn mark_forward_in_flight(&mut self, token: u32, client_id: ClientId) {
        self.forwards_in_flight.insert(token, client_id);
    }
    pub fn clear_forward_in_flight(&mut self, token: u32) {
        self.forwards_in_flight.remove(&token);
    }
    /// Client to route a host-query forward to. Prefers whichever
    /// client most recently interacted with the session; falls back
    /// to any currently-connected client. Returns `None`
    /// only when no regular client is connected.
    pub fn pick_forward_target(&self) -> Option<ClientId> {
        if let Some(candidate) = self.last_active_client {
            if self.clients.contains_key(&candidate) {
                return Some(candidate);
            }
        }
        self.clients.keys().copied().next()
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct AppliedEnv {
    config: HashMap<String, String>,
    original_values: HashMap<String, Option<String>>,
}

impl AppliedEnv {
    fn at_startup(env: &HashMap<String, String>) -> Self {
        let values_before_config = zellij_utils::envs::take_env_values_before_config();
        Self::at_startup_with(env, values_before_config)
    }
    fn at_startup_with(
        env: &HashMap<String, String>,
        values_before_config: HashMap<String, Option<String>>,
    ) -> Self {
        let original_values = env
            .iter()
            .map(|(name, value)| {
                let original = match values_before_config.get(name) {
                    Some(before) => before.clone(),
                    None => std::env::var(name).ok().filter(|current| current != value),
                };
                (name.clone(), original)
            })
            .collect();
        AppliedEnv {
            config: env.clone(),
            original_values,
        }
    }
    fn sync(&mut self, wanted: &HashMap<String, String>) {
        self.config = wanted.clone();
    }
    pub(crate) fn pane_env(&self) -> PaneEnv {
        let mut pane_env: PaneEnv = self
            .original_values
            .iter()
            .filter(|(name, _)| !self.config.contains_key(*name))
            .map(|(name, original)| (name.clone(), original.clone()))
            .collect();
        for (name, value) in &self.config {
            pane_env.insert(name.clone(), Some(value.clone()));
        }
        pane_env
    }
}

#[cfg(test)]
#[path = "unit/golden.rs"]
pub(crate) mod golden;

#[cfg(test)]
#[path = "unit/mouse_event_ext.rs"]
pub(crate) mod mouse_event_ext;

#[cfg(test)]
mod env_sync_tests {
    use super::*;

    fn wanted(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect()
    }

    #[test]
    fn config_env_changes_reach_new_panes_without_touching_the_server_environment() {
        let name = "ZELLIJ_SESSION_12_ENV_PANE_TEST";
        let inherited = "ZELLIJ_SESSION_12_ENV_PANE_INHERITED";
        std::env::remove_var(name);
        std::env::set_var(inherited, "from the shell");
        let mut applied = AppliedEnv::default();
        applied.sync(&wanted(&[(name, "first"), (inherited, "from the config")]));
        assert_eq!(
            applied.pane_env().get(inherited),
            Some(&Some("from the config".to_owned()))
        );
        assert!(std::env::var(name).is_err());
        assert_eq!(std::env::var(inherited).unwrap(), "from the shell");
        assert_eq!(
            applied.pane_env().get(name),
            Some(&Some("first".to_owned()))
        );
        applied.sync(&wanted(&[(name, "second")]));
        assert_eq!(
            applied.pane_env().get(name),
            Some(&Some("second".to_owned()))
        );
        applied.sync(&HashMap::new());
        assert_eq!(applied.pane_env().get(name), None);
        assert_eq!(applied.pane_env().get(inherited), None);
        assert!(std::env::var(name).is_err());
        assert_eq!(std::env::var(inherited).unwrap(), "from the shell");
        std::env::remove_var(inherited);
    }

    #[test]
    fn a_variable_set_at_startup_gets_its_earlier_value_in_new_panes_when_removed() {
        let set_by_the_config = "ZELLIJ_SESSION_12_ENV_STARTUP_CONFIG";
        let set_before = "ZELLIJ_SESSION_12_ENV_STARTUP_BEFORE";
        let startup_env = wanted(&[
            (set_by_the_config, "config value"),
            (set_before, "config value"),
        ]);
        let mut values_before_config = HashMap::new();
        values_before_config.insert(set_by_the_config.to_owned(), None);
        values_before_config.insert(set_before.to_owned(), Some("earlier value".to_owned()));
        let mut applied = AppliedEnv::at_startup_with(&startup_env, values_before_config);
        assert_eq!(
            applied.pane_env().get(set_before),
            Some(&Some("config value".to_owned()))
        );
        applied.sync(&HashMap::new());
        let pane_env = applied.pane_env();
        assert_eq!(pane_env.get(set_by_the_config), Some(&None));
        assert_eq!(
            pane_env.get(set_before),
            Some(&Some("earlier value".to_owned()))
        );
        applied.sync(&wanted(&[(set_before, "again")]));
        assert_eq!(
            applied.pane_env().get(set_before),
            Some(&Some("again".to_owned()))
        );
    }

    #[test]
    fn a_startup_variable_without_an_earlier_value_is_unset_in_new_panes_when_removed() {
        let name = "ZELLIJ_SESSION_12_ENV_STARTUP_NEW";
        let mut applied = AppliedEnv::at_startup_with(&wanted(&[(name, "new")]), HashMap::new());
        applied.sync(&HashMap::new());
        assert_eq!(applied.pane_env().get(name), Some(&None));
    }
}

#[cfg(test)]
mod session_state_tests {
    use super::*;
    use zellij_utils::data::KeyWithModifier;
    use zellij_utils::input::actions::Action;

    fn with_client(id: ClientId) -> SessionState {
        let mut s = SessionState::new();
        s.clients.insert(id, None);
        s
    }

    #[test]
    fn pick_forward_target_prefers_last_active_when_still_connected() {
        let mut s = SessionState::new();
        s.clients.insert(1, None);
        s.clients.insert(2, None);
        s.set_last_active_client(2);
        assert_eq!(s.pick_forward_target(), Some(2));
    }

    #[test]
    fn pick_forward_target_falls_back_when_last_active_disconnected() {
        let mut s = SessionState::new();
        s.clients.insert(1, None);
        s.clients.insert(2, None);
        // Client 3 was last active but has since disconnected — not in
        // `clients` map anymore. Must fall through to any connected
        // client rather than returning None.
        s.last_active_client = Some(3);
        let picked = s
            .pick_forward_target()
            .expect("some client still connected");
        assert!(picked == 1 || picked == 2);
    }

    #[test]
    fn session_configuration_remove_client_drops_runtime_config() {
        let mut session_configuration = SessionConfiguration::default();
        session_configuration.set_client_runtime_configuration(1, Config::default());
        session_configuration.set_client_runtime_configuration(2, Config::default());
        session_configuration.remove_client(&1);
        assert!(!session_configuration.runtime_config.contains_key(&1));
        assert!(session_configuration.runtime_config.contains_key(&2));
    }

    #[test]
    fn session_configuration_shares_keybinds_across_clients_and_reloads() {
        let config = Config::from_default_assets().unwrap();
        assert!(Arc::ptr_eq(&config.keybinds, &config.clone().keybinds));
        let mut session_configuration = SessionConfiguration::default();
        session_configuration.set_saved_configuration(config.clone());
        session_configuration.set_client_runtime_configuration(1, config.clone());
        session_configuration.set_client_runtime_configuration(2, config.clone());
        let keybinds_of = |session_configuration: &SessionConfiguration, client_id: ClientId| {
            session_configuration.runtime_config[&client_id]
                .keybinds
                .clone()
        };
        let saved_keybinds = session_configuration.saved_config.keybinds.clone();
        assert!(Arc::ptr_eq(
            &keybinds_of(&session_configuration, 1),
            &saved_keybinds
        ));
        assert!(Arc::ptr_eq(
            &keybinds_of(&session_configuration, 2),
            &saved_keybinds
        ));

        let file_binding = r#"
            keybinds {
                normal {
                    bind "Alt F2" { NewTab; }
                }
            }
        "#;
        let new_saved_config = Config::from_kdl(file_binding, Some(config.clone())).unwrap();
        let config_changes = session_configuration.change_saved_config(new_saved_config);
        assert!(config_changes.iter().any(|(client_id, _)| *client_id == 1));
        assert!(config_changes.iter().any(|(client_id, _)| *client_id == 2));
        let saved_keybinds = session_configuration.saved_config.keybinds.clone();
        assert!(Arc::ptr_eq(
            &keybinds_of(&session_configuration, 1),
            &saved_keybinds
        ));
        assert!(Arc::ptr_eq(
            &keybinds_of(&session_configuration, 2),
            &saved_keybinds
        ));
        let alt_f2: KeyWithModifier = "Alt F2".parse().unwrap();
        assert!(session_configuration
            .get_client_keybinds(&1)
            .get_actions_for_key_in_mode(&InputMode::Normal, &alt_f2)
            .is_some());
    }

    #[test]
    fn reloading_an_unchanged_config_file_reports_no_changes() {
        let config = Config::from_default_assets().unwrap();
        let mut session_configuration = SessionConfiguration::default();
        session_configuration.set_saved_configuration(config.clone());
        session_configuration.set_client_runtime_configuration(1, config.clone());
        assert!(session_configuration
            .change_saved_config(config.clone())
            .is_empty());
    }

    fn session_configuration_with_one_client(file_contents: &str) -> SessionConfiguration {
        let saved_config =
            Config::from_kdl(file_contents, Some(Config::from_default_assets().unwrap())).unwrap();
        let mut session_configuration = SessionConfiguration::default();
        session_configuration.set_saved_configuration(saved_config.clone());
        session_configuration.set_client_runtime_configuration(1, saved_config);
        session_configuration
    }

    fn locked_mode_action(
        session_configuration: &SessionConfiguration,
        key: &str,
    ) -> Option<Vec<Action>> {
        session_configuration
            .get_client_keybinds(&1)
            .get_actions_for_key_in_mode(&InputMode::Locked, &key.parse().unwrap())
            .cloned()
    }

    #[test]
    fn a_change_in_the_keybinds_folder_is_picked_up() {
        let config_dir = tempfile::tempdir().unwrap();
        let keybinds_dir = config_dir.path().join("keybinds");
        std::fs::create_dir_all(&keybinds_dir).unwrap();
        let preset_path = keybinds_dir.join("mine.kdl");
        let preset_with_unlock_key = |unlock_key: &str| {
            format!(
                "keybinds {{\n locked {{\n bind \"{}\" {{ SwitchToMode \"Normal\"; }}\n }}\n}}",
                unlock_key
            )
        };
        let load = || {
            let mut base = Config::from_default_assets().unwrap();
            base.keybinds_layers.config_dir = Some(config_dir.path().to_path_buf());
            Config::from_kdl("keybinds preset=\"mine\"", Some(base)).unwrap()
        };
        std::fs::write(&preset_path, preset_with_unlock_key("Ctrl y")).unwrap();
        let mut session_configuration = SessionConfiguration::default();
        session_configuration.set_saved_configuration(load());
        session_configuration.set_client_runtime_configuration(1, load());
        assert!(locked_mode_action(&session_configuration, "Ctrl y").is_some());

        std::fs::write(&preset_path, preset_with_unlock_key("Ctrl t")).unwrap();
        let config_changes = session_configuration.change_saved_config(load());

        assert_eq!(config_changes.len(), 1);
        assert_eq!(locked_mode_action(&session_configuration, "Ctrl y"), None);
        assert!(locked_mode_action(&session_configuration, "Ctrl t").is_some());
    }

    fn runtime_config_with_command_line_preset(saved_config: &Config, preset: &str) -> Config {
        let mut runtime_config = saved_config.clone();
        runtime_config.options.keybinds_preset = Some(preset.to_owned());
        runtime_config
    }

    #[test]
    fn a_client_attaching_with_a_command_line_preset_gets_it_alone() {
        let mut session_configuration = session_configuration_with_one_client("mouse_mode false");
        let saved_config = session_configuration.saved_config.clone();
        session_configuration.set_client_runtime_configuration(
            2,
            runtime_config_with_command_line_preset(&saved_config, "unlock-first"),
        );

        assert!(session_configuration
            .get_client_keybinds(&2)
            .get_actions_for_key_in_mode(&InputMode::Locked, &"Alt n".parse().unwrap())
            .is_some());
        assert_eq!(locked_mode_action(&session_configuration, "Alt n"), None);
        assert_eq!(
            session_configuration.get_client_default_input_mode(&2),
            InputMode::Locked
        );
        assert_eq!(
            session_configuration.get_client_default_input_mode(&1),
            InputMode::Normal
        );
    }

    #[test]
    fn a_command_line_preset_survives_a_config_file_reload() {
        let mut session_configuration = SessionConfiguration::default();
        let saved_config = Config::from_default_assets().unwrap();
        session_configuration.set_saved_configuration(saved_config.clone());
        session_configuration.set_client_runtime_configuration(
            1,
            runtime_config_with_command_line_preset(&saved_config, "unlock-first"),
        );
        let new_saved_config = Config::from_kdl(
            "scroll_buffer_size 5000\nkeybinds {\n normal {\n bind \"Alt F2\" { NewTab; }\n }\n}",
            Some(Config::from_default_assets().unwrap()),
        )
        .unwrap();

        session_configuration.change_saved_config(new_saved_config);

        let config = session_configuration.get_client_configuration(&1);
        assert_eq!(config.keybinds_layers.active.info.name, "unlock-first");
        assert!(locked_mode_action(&session_configuration, "Alt n").is_some());
        assert_eq!(config.options.scroll_buffer_size, Some(5000));
    }

    #[test]
    fn pick_forward_target_none_when_no_clients() {
        let s = SessionState::new();
        assert_eq!(s.pick_forward_target(), None);
    }

    #[test]
    fn remove_client_returns_stuck_forward_tokens() {
        let mut s = with_client(1);
        s.mark_forward_in_flight(10, 1);
        s.mark_forward_in_flight(11, 1);
        // A forward dispatched to a *different* client — must not be
        // returned when we remove client 1.
        s.clients.insert(2, None);
        s.mark_forward_in_flight(12, 2);

        let mut stuck = s.remove_client(1);
        stuck.sort_unstable();
        assert_eq!(stuck, vec![10, 11]);
        assert_eq!(s.forwards_in_flight.get(&12), Some(&2));
    }

    #[test]
    fn remove_client_returns_empty_when_no_forwards_in_flight() {
        let mut s = with_client(1);
        assert!(s.remove_client(1).is_empty());
    }

    #[test]
    fn clear_forward_in_flight_removes_entry() {
        let mut s = with_client(1);
        s.mark_forward_in_flight(42, 1);
        s.clear_forward_in_flight(42);
        // After clear, removing the client yields no stuck tokens.
        assert!(s.remove_client(1).is_empty());
    }
}

pub fn start_server(os_input: Box<dyn ServerOsApi>, socket_path: PathBuf) {
    info!("Starting uzellij server!");

    #[cfg(unix)]
    {
        use nix::sys::stat::{umask, Mode};
        // preserve the current umask: read current value by setting to another mode, and then restoring it
        let current_umask = umask(Mode::all());
        umask(current_umask);
        daemonize::Daemonize::new()
            .working_directory(std::env::current_dir().unwrap())
            .umask(current_umask.bits() as u32)
            .start()
            .expect("could not daemonize the server process");
    }

    #[cfg(windows)]
    {
        // The server is spawned with CREATE_NEW_PROCESS_GROUP, which disables
        // Ctrl+C handling for the process.  Child processes inherit this
        // disabled state, so ConPTY children (shells, commands) would silently
        // ignore CTRL_C_EVENT signals.  Re-enable Ctrl+C here so that
        // descendants get the normal default handler (terminate on Ctrl+C).
        //
        use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;
        unsafe {
            SetConsoleCtrlHandler(None, 0);
        }
    }

    start_server_impl(os_input, socket_path, true);
}

fn handle_new_connection(
    session_data: Arc<RwLock<Option<SessionMetaData>>>,
    session_state: Arc<RwLock<SessionState>>,
    os_input: Box<dyn ServerOsApi>,
    to_server: SenderWithContext<ServerInstruction>,
    stream: interprocess::local_socket::Stream,
    #[cfg(windows)] reply_stream: interprocess::local_socket::Stream,
) -> Result<()> {
    let mut receiver: IpcReceiverWithContext<ClientToServerMsg> =
        IpcReceiverWithContext::new(stream);

    let _ = receiver.set_read_timeout(Some(PRE_HANDSHAKE_READ_TIMEOUT));
    let first_instruction = match receiver.try_recv_client_msg() {
        Ok((instruction, _err_ctx)) => instruction,
        Err(IpcReceiveError::Undecodable) => {
            answer_before_registration(
                &receiver,
                #[cfg(windows)]
                reply_stream,
                ServerToClientMsg::LogError {
                    lines: vec![UNREADABLE_FIRST_MESSAGE_ERROR.to_owned()],
                },
            );
            return Ok(());
        },
        Err(IpcReceiveError::Disconnected) => return Ok(()),
    };
    let _ = receiver.set_read_timeout(None);

    match first_instruction {
        ClientToServerMsg::ConnStatus => {
            answer_before_registration(
                &receiver,
                #[cfg(windows)]
                reply_stream,
                ServerToClientMsg::Connected,
            );
            return Ok(());
        },
        first_instruction => {
            return handle_client_connection(
                session_data,
                session_state,
                os_input,
                to_server,
                receiver,
                first_instruction,
                #[cfg(windows)]
                reply_stream,
            );
        },
    }
}

fn answer_before_registration(
    receiver: &IpcReceiverWithContext<ClientToServerMsg>,
    #[cfg(windows)] reply_stream: interprocess::local_socket::Stream,
    message: ServerToClientMsg,
) {
    #[cfg(windows)]
    let mut sender = {
        let _ = receiver;
        zellij_utils::ipc::IpcSenderWithContext::<ServerToClientMsg>::new(reply_stream)
    };
    #[cfg(not(windows))]
    let mut sender = receiver.get_sender::<ServerToClientMsg>();
    let _ = sender.send_server_msg(message);
}

fn handle_client_connection(
    session_data: Arc<RwLock<Option<SessionMetaData>>>,
    session_state: Arc<RwLock<SessionState>>,
    mut os_input: Box<dyn ServerOsApi>,
    to_server: SenderWithContext<ServerInstruction>,
    receiver: IpcReceiverWithContext<ClientToServerMsg>,
    first_instruction: ClientToServerMsg,
    #[cfg(windows)] reply_stream: interprocess::local_socket::Stream,
) -> Result<()> {
    let client_id = session_state.write().unwrap().new_client();

    #[cfg(windows)]
    let registered = os_input.register_client_with_reply(client_id, reply_stream);
    #[cfg(not(windows))]
    let registered = os_input.register_client(client_id, &receiver);

    if let Err(err) = registered {
        log::error!("Failed to register client {}: {:?}", client_id, err);
        let _ = session_state.write().unwrap().remove_client(client_id);
        return Ok(());
    }

    route_thread_main(
        session_data,
        session_state,
        os_input,
        to_server,
        receiver,
        client_id,
        Some(first_instruction),
    )
}

/// Proof that this server owns the session socket. Only the owner may delete the socket file.
#[cfg(unix)]
struct SocketOwnership {
    lock: nix::fcntl::Flock<std::fs::File>,
    lock_path: PathBuf,
}

#[cfg(unix)]
impl SocketOwnership {
    // Binding a Unix socket requires deleting any leftover socket file first, so without a lock a
    // second server could delete the socket of a live one. The OS releases the lock if we crash.
    fn acquire(socket_path: &Path) -> std::io::Result<Self> {
        use nix::fcntl::{Flock, FlockArg};
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
        let lock_path = Self::lock_path(socket_path)?;
        loop {
            let file = std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .mode(0o600)
                .open(&lock_path)?;
            let lock = Flock::lock(file, FlockArg::LockExclusiveNonblock).map_err(
                |(_, errno)| match errno {
                    nix::errno::Errno::EWOULDBLOCK => std::io::Error::new(
                        std::io::ErrorKind::AddrInUse,
                        format!(
                            "another server is already running on {}",
                            socket_path.display()
                        ),
                    ),
                    errno => std::io::Error::from(errno),
                },
            )?;
            // An exiting owner may have deleted the lock file between our open and lock. Retry,
            // otherwise two servers could each hold a lock on a different file.
            let held = lock.metadata()?;
            match std::fs::metadata(&lock_path) {
                Ok(current) if current.dev() == held.dev() && current.ino() == held.ino() => {
                    return Ok(SocketOwnership { lock, lock_path });
                },
                _ => continue,
            }
        }
    }

    // The lock file is deleted while the lock is still held, so no new server can lock it in
    // between.
    fn release(self) {
        drop(std::fs::remove_file(&self.lock_path));
        drop(self.lock);
    }

    fn lock_path(socket_path: &Path) -> std::io::Result<PathBuf> {
        let file_name = socket_path.file_name().ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!(
                    "session socket path {} has no file name",
                    socket_path.display()
                ),
            )
        })?;
        let mut lock_name = std::ffi::OsString::from(".");
        lock_name.push(file_name);
        lock_name.push(".lock");
        Ok(socket_path.with_file_name(lock_name))
    }
}

#[cfg(not(unix))]
struct SocketOwnership;

#[cfg(not(unix))]
impl SocketOwnership {
    // Windows refuses to create a second pipe with the same name and writes the marker file only
    // after a successful bind, so no lock is needed.
    fn acquire(_socket_path: &Path) -> std::io::Result<Self> {
        Ok(SocketOwnership)
    }

    fn release(self) {}
}

/// The server's socket path. Only a server that bound the socket may remove it on exit: a server
/// that lost a bind race to another server must leave the winner's socket alone.
#[derive(Clone)]
struct ServerSocket {
    path: Arc<std::sync::Mutex<PathBuf>>,
    ownership: Arc<std::sync::Mutex<Option<SocketOwnership>>>,
}

impl ServerSocket {
    fn new(path: PathBuf) -> Self {
        ServerSocket {
            path: Arc::new(std::sync::Mutex::new(path)),
            ownership: Arc::new(std::sync::Mutex::new(None)),
        }
    }

    fn path(&self) -> PathBuf {
        self.path.lock().unwrap().clone()
    }

    fn bind(&self) -> std::io::Result<interprocess::local_socket::Listener> {
        let path = self.path();
        let ownership = SocketOwnership::acquire(&path)?;
        drop(std::fs::remove_file(&path));
        let listener = zellij_utils::consts::ipc_bind(&path)?;
        *self.ownership.lock().unwrap() = Some(ownership);
        Ok(listener)
    }

    fn rename(&self, new_path: PathBuf) -> std::io::Result<()> {
        let mut ownership = self.ownership.lock().unwrap();
        let mut path = self.path.lock().unwrap();
        if *path == new_path {
            return Ok(());
        }
        if ownership.is_none() {
            *path = new_path;
            return Ok(());
        }
        if cfg!(windows) {
            // A pipe keeps the name it was created with. Moving only its marker file would list
            // the session under a name nobody can connect to, so it stays at its old path.
            return Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "a named pipe can't be renamed, so the session keeps its socket",
            ));
        }
        let new_ownership = SocketOwnership::acquire(&new_path)?;
        if let Err(e) = std::fs::rename(&*path, &new_path) {
            new_ownership.release();
            return Err(e);
        }
        if let Some(old_ownership) = ownership.replace(new_ownership) {
            old_ownership.release();
        }
        *path = new_path;
        Ok(())
    }

    fn remove_on_exit(&self) {
        if let Some(ownership) = self.ownership.lock().unwrap().take() {
            drop(std::fs::remove_file(self.path()));
            ownership.release();
        }
    }
}

#[cfg(test)]
mod server_socket_tests {
    use super::*;

    #[test]
    fn a_server_that_never_bound_the_socket_leaves_the_winners_socket_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session");
        let winner = ServerSocket::new(path.clone());
        let _winner_listener = winner.bind().unwrap();

        let loser = ServerSocket::new(path.clone());
        loser.remove_on_exit();

        assert!(path.exists());
    }

    #[test]
    fn the_server_that_bound_the_socket_removes_it_on_exit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session");
        let server = ServerSocket::new(path.clone());
        let _listener = server.bind().unwrap();
        assert!(path.exists());

        server.remove_on_exit();

        assert!(!path.exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_second_server_cannot_take_over_the_socket_of_a_running_server() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session");
        let winner = ServerSocket::new(path.clone());
        let _winner_listener = winner.bind().unwrap();

        let loser = ServerSocket::new(path.clone());
        let error = loser.bind().unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::AddrInUse);
        loser.remove_on_exit();

        assert!(path.exists());
        assert!(zellij_utils::consts::ipc_connect(&path).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn a_leftover_socket_file_without_a_running_server_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session");
        std::fs::write(&path, "").unwrap();

        let server = ServerSocket::new(path.clone());
        let _listener = server.bind().unwrap();

        assert!(zellij_utils::consts::ipc_connect(&path).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn a_new_server_can_bind_after_the_previous_one_exits() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session");
        let first = ServerSocket::new(path.clone());
        let first_listener = first.bind().unwrap();
        drop(first_listener);
        first.remove_on_exit();
        assert!(!SocketOwnership::lock_path(&path).unwrap().exists());

        let second = ServerSocket::new(path.clone());
        let _second_listener = second.bind().unwrap();

        assert!(zellij_utils::consts::ipc_connect(&path).is_ok());
    }

    #[cfg(windows)]
    #[test]
    fn a_renamed_server_keeps_its_pipe_and_marker_where_they_are() {
        let dir = tempfile::tempdir().unwrap();
        let old_path = dir.path().join("old-name");
        let new_path = dir.path().join("new-name");
        let server = ServerSocket::new(old_path.clone());
        let _listener = server.bind().unwrap();

        assert!(server.rename(new_path.clone()).is_err());

        assert_eq!(server.path(), old_path);
        assert!(old_path.exists());
        assert!(!new_path.exists());
        assert!(zellij_utils::consts::ipc_connect(&old_path).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn a_renamed_server_moves_its_socket_and_lock_and_removes_them_on_exit() {
        let dir = tempfile::tempdir().unwrap();
        let old_path = dir.path().join("old-name");
        let new_path = dir.path().join("new-name");
        let server = ServerSocket::new(old_path.clone());
        let _listener = server.bind().unwrap();

        server.rename(new_path.clone()).unwrap();

        assert!(!old_path.exists());
        assert!(!SocketOwnership::lock_path(&old_path).unwrap().exists());
        assert!(new_path.exists());
        assert!(SocketOwnership::lock_path(&new_path).unwrap().exists());
        let other = ServerSocket::new(new_path.clone());
        assert_eq!(
            other.bind().unwrap_err().kind(),
            std::io::ErrorKind::AddrInUse
        );

        server.remove_on_exit();

        assert!(!old_path.exists());
        assert!(!new_path.exists());
        assert!(!SocketOwnership::lock_path(&new_path).unwrap().exists());
    }
}

pub fn start_server_impl(
    mut os_input: Box<dyn ServerOsApi>,
    socket_path: PathBuf,
    install_panic_hook: bool,
) {
    envs::set_zellij("0".to_string());

    // The socket/pipe filename is the stable session id, decoupled from the
    // (renameable) display name. It is threaded into the per-session threads
    // (screen / pty / background_jobs) so they key the session-info cache and
    // the session index by id — NOT via a process-global, which would collide
    // between the many sessions an integration test runs in one process.
    let session_id = socket_path
        .file_name()
        .map(|f| f.to_string_lossy().to_string())
        .unwrap_or_default();
    envs::set_session_id(&session_id);
    let session_was_resurrected = !session_id.is_empty()
        && zellij_utils::consts::session_layout_cache_file_name(&session_id).exists();

    let (to_server, server_receiver): ChannelWithContext<ServerInstruction> = channels::bounded(50);
    let to_server = SenderWithContext::new(to_server);
    let session_data: Arc<RwLock<Option<SessionMetaData>>> = Arc::new(RwLock::new(None));
    let session_state = Arc::new(RwLock::new(SessionState::new()));

    if install_panic_hook {
        std::panic::set_hook({
            use zellij_utils::errors::handle_panic;
            let to_server = to_server.clone();
            Box::new(move |info| {
                handle_panic(info, Some(&to_server));
            })
        });
    }

    let server_socket = ServerSocket::new(socket_path.clone());

    let _ = thread::Builder::new()
        .name("server_listener".to_string())
        .spawn({
            #[cfg(not(windows))]
            use interprocess::local_socket::prelude::*;
            #[cfg(unix)]
            use zellij_utils::shared::set_permissions;

            let os_input = os_input.clone();
            let session_data = session_data.clone();
            let session_state = session_state.clone();
            let to_server = to_server.clone();
            let socket_path = socket_path.clone();
            let server_socket = server_socket.clone();
            move || {
                let listener = match server_socket.bind() {
                    Ok(listener) => listener,
                    Err(err) => {
                        let message = format!(
                            "Failed to bind the session socket {}: {}",
                            socket_path.display(),
                            err
                        );
                        log::error!("{}", message);
                        let _ = to_server.send(ServerInstruction::Error(message));
                        return;
                    },
                };
                // set the sticky bit to avoid the socket file being potentially cleaned up
                // https://specifications.freedesktop.org/basedir-spec/basedir-spec-latest.html states that for XDG_RUNTIME_DIR:
                // "To ensure that your files are not removed, they should have their access time timestamp modified at least once every 6 hours of monotonic time or the 'sticky' bit should be set on the file. "
                // It is not guaranteed that all platforms allow setting the sticky bit on sockets!
                #[cfg(unix)]
                drop(set_permissions(&socket_path, 0o1700));

                let route = |stream: interprocess::local_socket::Stream,
                             #[cfg(windows)] reply_stream: interprocess::local_socket::Stream| {
                    let os_input = os_input.clone();
                    let session_data = session_data.clone();
                    let session_state = session_state.clone();
                    let to_server = to_server.clone();
                    let spawn_result = thread::Builder::new()
                        .name("server_router".to_string())
                        .spawn(move || {
                            handle_new_connection(
                                session_data,
                                session_state,
                                os_input,
                                to_server,
                                stream,
                                #[cfg(windows)]
                                reply_stream,
                            )
                            .fatal()
                        });
                    if let Err(err) = spawn_result {
                        log::error!("Failed to spawn router thread: {:?}", err);
                    }
                };

                // On Windows, named pipes are half-duplex, so a connection has a separate reply
                // pipe for server→client messages. Its two pipes are accepted separately and
                // paired by the client process that connected them.
                #[cfg(windows)]
                {
                    let reply_listener =
                        zellij_utils::consts::ipc_bind_reply(&socket_path).unwrap();
                    for (stream, reply_stream) in
                        zellij_utils::pipe_pairs::accept_pairs(listener, reply_listener)
                    {
                        route(stream, reply_stream);
                    }
                }

                #[cfg(not(windows))]
                for stream in listener.incoming() {
                    match stream {
                        Ok(stream) => route(stream),
                        Err(err) => {
                            log::error!("Failed to accept connection: {:?}", err);
                            thread::sleep(ACCEPT_ERROR_BACKOFF);
                        },
                    }
                }
            }
        });

    let mut delete_session_on_exit = false;
    // The socket filename is the session id, not the (renameable) display name.
    let mut own_session_name = zellij_utils::sessions::display_name_for_session_id(&session_id);
    let mut client_histories: HashMap<ClientId, zellij_utils::session_history::SessionHistory> =
        HashMap::new();
    loop {
        let (instruction, mut err_ctx) = server_receiver.recv().unwrap();
        err_ctx.add_call(ContextType::IPCServer((&instruction).into()));
        match instruction {
            ServerInstruction::FirstClientConnected(cli_assets, client_id) => {
                let host_terminal_env = cli_assets.host_terminal_env.clone();
                let switch_context = cli_assets.switch_context.clone().unwrap_or_default();
                let mut initial_panes = cli_assets.initial_panes.clone();
                let (config, layout) = cli_assets.load_config_and_layout();

                if zellij_utils::distribution::bundled_config().is_none() {
                    Config::write_config_to_disk_if_it_does_not_exist(
                        config.to_string(true),
                        &cli_assets.config_file_path,
                    );
                }
                let runtime_config_options = match &cli_assets.configuration_options {
                    Some(configuration_options) => {
                        config.options.merge(configuration_options.clone())
                    },
                    None => config.options.clone(),
                };

                let client_attributes = ClientAttributes {
                    size: cli_assets.terminal_window_size,
                    style: Style {
                        colors: config
                            .theme_config(runtime_config_options.theme.as_ref())
                            .unwrap_or_else(Styling::default),
                        rounded_corners: config.ui.pane_frames.rounded_corners,
                        hide_session_name: config.ui.pane_frames.hide_session_name,
                        border_style: config.ui.pane_frames.resolved_border_style(),
                    },
                };

                info!("FirstClientConnected: initializing session");
                let mut session = init_session(
                    os_input.clone(),
                    to_server.clone(),
                    client_attributes.clone(),
                    Box::new(runtime_config_options.clone()), // TODO: no box
                    Box::new(layout.clone()),                 // TODO: no box
                    cli_assets.clone(),
                    config.clone(),
                    session_id.clone(),
                );
                info!("FirstClientConnected: session initialized, spawning tabs");
                let mut runtime_configuration = config.clone();
                runtime_configuration.options = runtime_config_options.clone();
                session
                    .session_configuration
                    .set_saved_configuration(config.clone());
                session
                    .session_configuration
                    .set_client_runtime_configuration(client_id, runtime_configuration);
                let default_input_mode = session
                    .session_configuration
                    .get_client_default_input_mode(&client_id);
                session
                    .current_input_modes
                    .insert(client_id, default_input_mode);

                *session_data.write().unwrap() = Some(session);
                session_state
                    .write()
                    .unwrap()
                    .set_client_data(client_id, client_attributes.size);

                session_data
                    .read()
                    .unwrap()
                    .as_ref()
                    .unwrap()
                    .senders
                    .send_to_screen(ScreenInstruction::RecomputeTabSize(
                        client_id,
                        client_attributes.size,
                    ))
                    .unwrap();

                let default_shell = runtime_config_options.default_shell.map(|shell| {
                    TerminalAction::RunCommand(RunCommand {
                        command: shell,
                        cwd: config.options.default_cwd.clone(),
                        use_terminal_title: true,
                        ..Default::default()
                    })
                });
                let cwd = cli_assets
                    .cwd
                    .or_else(|| runtime_config_options.default_cwd);

                let mut spawn_tabs = |tab_layout, tab_name, should_focus_tab| {
                    let initial_panes = if should_focus_tab {
                        initial_panes.take()
                    } else {
                        None
                    };
                    session_data
                        .read()
                        .unwrap()
                        .as_ref()
                        .unwrap()
                        .senders
                        .send_to_screen(ScreenInstruction::NewTab(
                            cwd.clone(),
                            default_shell.clone(),
                            tab_layout,
                            tab_name,
                            initial_panes,
                            false, // block_on_first_terminal
                            should_focus_tab,
                            client_id,
                            None,
                        ))
                        .unwrap()
                };

                if layout.has_tabs() {
                    let focused_tab_index = layout.focused_tab_index().unwrap_or(0);
                    for (tab_index, (tab_name, tab_layout)) in layout.tabs().into_iter().enumerate()
                    {
                        let should_focus_tab = tab_index == focused_tab_index;
                        spawn_tabs(Some(tab_layout.clone()), tab_name, should_focus_tab);
                    }
                } else {
                    spawn_tabs(None, None, true);
                }
                {
                    let rlock = session_data.read().unwrap();
                    let session_data = rlock.as_ref().unwrap();
                    report_attached_client_history(
                        &mut client_histories,
                        client_id,
                        Some(&switch_context),
                    );
                    session_data
                        .senders
                        .send_to_screen(ScreenInstruction::SetClientHostTerminalEnv(
                            client_id,
                            host_terminal_env,
                        ))
                        .unwrap();
                }
            },
            ServerInstruction::AttachClient(
                cli_assets,
                tab_position_to_focus,
                pane_id_to_focus,
                client_id,
            ) => {
                let mut rlock = session_data.write().unwrap();
                let Some(session_data) = rlock.as_mut() else {
                    drop(rlock);
                    log::error!(
                        "Client {} tried to attach before the session finished starting",
                        client_id
                    );
                    let _ = os_input.send_to_client(
                        client_id,
                        ServerToClientMsg::Exit {
                            exit_reason: ExitReason::Error(
                                "The session is not ready yet, please try attaching again."
                                    .to_owned(),
                            ),
                        },
                    );
                    remove_client!(client_id, os_input, session_state, session_data);
                    continue;
                };
                let config = session_data.session_configuration.saved_config.clone();
                let host_terminal_env = cli_assets.host_terminal_env.clone();
                report_attached_client_history(
                    &mut client_histories,
                    client_id,
                    cli_assets.switch_context.as_ref(),
                );
                if cli_assets
                    .switch_context
                    .as_ref()
                    .map(|c| c.disconnect_others)
                    .unwrap_or(false)
                {
                    let _ = to_server.send(ServerInstruction::DisconnectAllClientsExcept(
                        client_id,
                        ExitReason::KickedByHost,
                    ));
                }
                let runtime_config_options = match cli_assets.configuration_options {
                    Some(configuration_options) => config.options.merge(configuration_options),
                    None => config.options.clone(),
                };

                let client_attributes = ClientAttributes {
                    size: cli_assets.terminal_window_size,
                    style: Style {
                        colors: config
                            .theme_config(runtime_config_options.theme.as_ref())
                            .unwrap_or_else(Styling::default),
                        rounded_corners: config.ui.pane_frames.rounded_corners,
                        hide_session_name: config.ui.pane_frames.hide_session_name,
                        border_style: config.ui.pane_frames.resolved_border_style(),
                    },
                };

                let mut runtime_configuration = config.clone();
                runtime_configuration.options = runtime_config_options.clone();
                session_data
                    .session_configuration
                    .set_client_runtime_configuration(client_id, runtime_configuration);

                let default_input_mode = session_data
                    .session_configuration
                    .get_client_default_input_mode(&client_id);
                session_data
                    .current_input_modes
                    .insert(client_id, default_input_mode);

                session_state
                    .write()
                    .unwrap()
                    .set_client_data(client_id, client_attributes.size);

                session_data
                    .senders
                    .send_to_screen(ScreenInstruction::SetClientHostTerminalEnv(
                        client_id,
                        host_terminal_env,
                    ))
                    .unwrap();
                session_data
                    .senders
                    .send_to_screen(ScreenInstruction::AddClient(
                        client_id,
                        client_attributes.size,
                        tab_position_to_focus,
                        pane_id_to_focus,
                    ))
                    .unwrap();
                let client_configuration = session_data
                    .session_configuration
                    .get_client_configuration(&client_id);
                if client_configuration.has_command_line_keybinds() {
                    session_data
                        .propagate_configuration_changes(vec![(client_id, client_configuration)]);
                }
                let default_mode = default_input_mode;
                // ModeUpdate broadcast is handled by the screen thread via
                // change_mode() -> update_input_modes()
                session_data
                    .senders
                    .send_to_screen(ScreenInstruction::ChangeMode(
                        default_mode,
                        Some(default_mode),
                        client_id,
                        None,
                    ))
                    .unwrap();
            },
            ServerInstruction::UnblockInputThread => {
                let client_ids = session_state.read().unwrap().client_ids();
                for client_id in client_ids {
                    send_to_client!(
                        client_id,
                        os_input,
                        ServerToClientMsg::UnblockInputThread,
                        session_state,
                        session_data
                    );
                }
            },
            ServerInstruction::ClientExit(client_id, completion_tx) => {
                client_histories.remove(&client_id);
                let _ = os_input.send_to_client(
                    client_id,
                    ServerToClientMsg::Exit {
                        exit_reason: ExitReason::Normal,
                    },
                );

                remove_client!(client_id, os_input, session_state, session_data);
                drop(completion_tx); // prevent deadlock with route thread
                if let Some(session_data) = session_data.write().unwrap().as_mut() {
                    session_data.session_configuration.remove_client(&client_id);
                    let _ = session_data
                        .senders
                        .send_to_screen(ScreenInstruction::RemoveClient(client_id));
                }
                if !session_state.read().unwrap().active_clients_are_connected() {
                    *session_data.write().unwrap() = None;
                    let client_ids_to_cleanup: Vec<ClientId> = session_state
                        .read()
                        .unwrap()
                        .clients
                        .keys()
                        .copied()
                        .collect();
                    // these are just the pipes
                    for client_id in client_ids_to_cleanup {
                        remove_client!(client_id, os_input, session_state, session_data);
                    }

                    break;
                }
            },
            ServerInstruction::RemoveClient(client_id) => {
                client_histories.remove(&client_id);
                remove_client!(client_id, os_input, session_state, session_data);
                if let Some(session_data) = session_data.write().unwrap().as_mut() {
                    session_data.session_configuration.remove_client(&client_id);
                    let _ = session_data
                        .senders
                        .send_to_screen(ScreenInstruction::RemoveClient(client_id));
                }
            },
            ServerInstruction::KillSession => {
                let client_ids = session_state.read().unwrap().client_ids();
                for client_id in client_ids {
                    let _ = os_input.send_to_client(
                        client_id,
                        ServerToClientMsg::Exit {
                            exit_reason: ExitReason::Normal,
                        },
                    );
                    remove_client!(client_id, os_input, session_state, session_data);
                }
                break;
            },
            ServerInstruction::DisconnectAllClientsExcept(client_id, exit_reason) => {
                let client_ids: Vec<ClientId> = session_state
                    .read()
                    .unwrap()
                    .client_ids()
                    .iter()
                    .copied()
                    .filter(|c| c != &client_id)
                    .collect();
                for client_id in client_ids {
                    let _ = os_input.send_to_client(
                        client_id,
                        ServerToClientMsg::Exit {
                            exit_reason: exit_reason.clone(),
                        },
                    );
                    remove_client!(client_id, os_input, session_state, session_data);
                }
            },
            ServerInstruction::DetachSession(client_ids, completion_tx) => {
                for client_id in &client_ids {
                    let _ = os_input.send_to_client(
                        *client_id,
                        ServerToClientMsg::Exit {
                            exit_reason: ExitReason::Normal,
                        },
                    );
                    remove_client!(*client_id, os_input, session_state, session_data);
                }
                drop(completion_tx); // we do this here explicitly to signal that the clients have
                                     // already disconnected and to prevent a deadlock below caused
                                     // by us having to wait for session_data to send cleanup
                                     // signals to the various threads
                for client_id in client_ids {
                    if let Some(session_data) = session_data.write().unwrap().as_mut() {
                        session_data.session_configuration.remove_client(&client_id);
                        let _ = session_data
                            .senders
                            .send_to_screen(ScreenInstruction::RemoveClient(client_id));
                    }
                }
            },
            ServerInstruction::Render(serialized_output) => {
                let client_ids = session_state.read().unwrap().client_ids();
                // If `Some(_)`- unwrap it and forward it to the clients to render.
                // If `None`- Send an exit instruction. This is the case when a user closes the last Tab/Pane.
                if let Some(output) = serialized_output {
                    for (client_id, client_render_instruction) in output {
                        let msg = match client_render_instruction {
                            RenderPayload::Ansi(content) => ServerToClientMsg::Render { content },
                        };
                        send_to_client!(client_id, os_input, msg, session_state, session_data);
                    }
                } else {
                    // Session is exiting - disconnect all regular clients
                    for client_id in client_ids {
                        let _ = os_input.send_to_client(
                            client_id,
                            ServerToClientMsg::Exit {
                                exit_reason: ExitReason::Normal,
                            },
                        );
                        remove_client!(client_id, os_input, session_state, session_data);
                    }
                    break;
                }
            },
            ServerInstruction::Error(backtrace) => {
                let client_ids = session_state.read().unwrap().client_ids();
                for client_id in client_ids {
                    let _ = os_input.send_to_client(
                        client_id,
                        ServerToClientMsg::Exit {
                            exit_reason: ExitReason::Error(backtrace.clone()),
                        },
                    );
                    remove_client!(client_id, os_input, session_state, session_data);
                }
                break;
            },
            ServerInstruction::ConnStatus(client_id) => {
                let _ = os_input.send_to_client(client_id, ServerToClientMsg::Connected);
            },
            ServerInstruction::Log(
                lines_to_log,
                client_id,
                _completion_tx, // the action ends here, dropping this will release anything waiting
                                // for it
            ) => {
                send_to_client!(
                    client_id,
                    os_input,
                    ServerToClientMsg::Log {
                        lines: lines_to_log
                    },
                    session_state,
                    session_data
                );
            },
            ServerInstruction::LogError(
                lines_to_log,
                client_id,
                _completion_tx, // the action ends here, dropping this will release anything waiting
                                // for it
            ) => {
                send_to_client!(
                    client_id,
                    os_input,
                    ServerToClientMsg::LogError {
                        lines: lines_to_log
                    },
                    session_state,
                    session_data
                );
            },
            ServerInstruction::SessionRenamed(new_name) => {
                if let Err(e) =
                    server_socket.rename(zellij_utils::consts::session_socket_path(&new_name))
                {
                    log::error!("Failed to rename ipc socket: {:?}", e);
                }
                rename_in_client_histories(&mut client_histories, &own_session_name, &new_name);
                own_session_name = new_name;
            },
            ServerInstruction::SwitchSessionAndCloseCurrent(
                connect_to_session,
                client_id,
                completion_tx,
            ) => {
                let switching_away = connect_to_session.name.is_some()
                    && connect_to_session.name.as_deref() != Some(own_session_name.as_str());
                let command_was_run = session_data
                    .read()
                    .unwrap()
                    .as_ref()
                    .map(|s| {
                        s.terminal_command_submitted
                            .load(std::sync::atomic::Ordering::SeqCst)
                    })
                    .unwrap_or(true);
                let other_clients_attached = session_state
                    .read()
                    .unwrap()
                    .other_clients_are_attached(client_id);
                let _ = to_server.send(ServerInstruction::SwitchSession(
                    connect_to_session,
                    client_id,
                    completion_tx,
                ));
                if switching_away
                    && !command_was_run
                    && !other_clients_attached
                    && !session_was_resurrected
                {
                    delete_session_on_exit = true;
                    let _ = to_server.send(ServerInstruction::KillSession);
                }
            },
            ServerInstruction::HistoryMove(history_move, client_id, completion_tx) => {
                match history_move_switch(
                    &mut client_histories,
                    &own_session_name,
                    history_move,
                    client_id,
                ) {
                    Ok(connect_to_session) => {
                        let _ = to_server.send(ServerInstruction::SwitchSession(
                            connect_to_session,
                            client_id,
                            completion_tx,
                        ));
                    },
                    Err(_) => {
                        drop(completion_tx);
                    },
                }
            },
            ServerInstruction::SwitchSession(mut connect_to_session, client_id, completion_tx) => {
                if connect_to_session.name.as_deref() == Some(own_session_name.as_str()) {
                    log::error!("Cannot attach to same session");
                } else {
                    attach_switch_context(
                        &mut connect_to_session,
                        &mut client_histories,
                        &own_session_name,
                        client_id,
                    );
                    let layout_dir = session_data
                        .read()
                        .unwrap()
                        .as_ref()
                        .unwrap()
                        .session_configuration
                        .get_client_configuration(&client_id)
                        .options
                        .layout_dir
                        .or_else(|| default_layout_dir());
                    if let Some(layout_dir) = layout_dir {
                        connect_to_session.apply_layout_dir(&layout_dir);
                    }

                    send_to_client!(
                        client_id,
                        os_input,
                        ServerToClientMsg::SwitchSession { connect_to_session },
                        session_state,
                        session_data
                    );
                    remove_client!(client_id, os_input, session_state, session_data);
                    drop(completion_tx); // do not deadlock with route thread

                    if let Some(session_data) = session_data.write().unwrap().as_mut() {
                        session_data.session_configuration.remove_client(&client_id);
                    }
                    session_data
                        .write()
                        .unwrap()
                        .as_ref()
                        .unwrap()
                        .senders
                        .send_to_screen(ScreenInstruction::RemoveClient(client_id))
                        .unwrap();
                }
            },
            ServerInstruction::ChangeMode(client_id, input_mode, completion) => {
                let mut session_data = session_data.write().unwrap();
                let session_data = session_data.as_mut().unwrap();
                let base_mode = session_data
                    .session_configuration
                    .get_client_default_input_mode(&client_id);
                session_data
                    .current_input_modes
                    .insert(client_id, input_mode);
                session_data
                    .senders
                    .send_to_screen(ScreenInstruction::ChangeMode(
                        input_mode,
                        Some(base_mode),
                        client_id,
                        completion,
                    ))
                    .unwrap();
            },
            ServerInstruction::ChangeModeForAllClients(input_mode) => {
                session_data
                    .write()
                    .unwrap()
                    .as_mut()
                    .unwrap()
                    .change_mode_for_all_clients(input_mode);
            },
            ServerInstruction::HostTerminalThemeModeChanged(client_id, mode) => {
                let client_ids = match client_id {
                    Some(client_id) => vec![client_id],
                    None => session_state.read().unwrap().client_ids(),
                };
                for client_id in client_ids {
                    send_to_client!(
                        client_id,
                        os_input,
                        ServerToClientMsg::HostTerminalThemeChanged { mode },
                        session_state,
                        session_data
                    );
                }
            },
            ServerInstruction::ConfigFileChanged(new_config) => {
                apply_new_saved_config(new_config, &session_data);
                let client_ids = session_state.read().unwrap().client_ids();
                for client_id in client_ids {
                    send_to_client!(
                        client_id,
                        os_input,
                        ServerToClientMsg::ConfigFileUpdated,
                        session_state,
                        session_data
                    );
                }
            },
            ServerInstruction::ClearCommandOutputFlash(pane_id) => {
                session_data
                    .write()
                    .unwrap()
                    .as_ref()
                    .unwrap()
                    .senders
                    .send_to_screen(ScreenInstruction::ClearCommandOutputFlash(pane_id))
                    .unwrap();
            },
            ServerInstruction::ForwardQueryToHost(token, query_bytes, resolve_async) => {
                // Pick a regular client to carry the
                // forward. Preference is the most recently active
                // client (whichever last sent input); falls back to
                // any connected client. When the host terminals of
                // attached clients differ, the recently-active one
                // is the best proxy for "what the user is currently
                // looking at".
                let target_client_id = {
                    let mut session = session_state.write().unwrap();
                    let picked = session.pick_forward_target();
                    if let Some(cid) = picked {
                        session.mark_forward_in_flight(token, cid);
                    }
                    picked
                };
                if let Some(client_id) = target_client_id {
                    send_to_client!(
                        client_id,
                        os_input,
                        ServerToClientMsg::ForwardQueryToHost {
                            token,
                            query_bytes,
                            resolve_async
                        },
                        session_state,
                        session_data
                    );
                } else {
                    // No client to ask — synthesize an empty reply
                    // so `Screen`'s in-flight slot releases. Without
                    // this, a detached session (apps still running)
                    // accumulates forwards in `forward_queue` with
                    // no way for them to drain until someone
                    // reattaches.
                    log::warn!(
                        "No connected client to forward host query (token={}); returning empty reply",
                        token
                    );
                    if let Some(session) = session_data.read().unwrap().as_ref() {
                        let _ = session.senders.send_to_screen(
                            ScreenInstruction::ForwardedReplyFromHost {
                                token,
                                reply_bytes: Vec::new(),
                            },
                        );
                    }
                }
            },
        }
    }

    // Drop cached session data before exit.
    *session_data.write().unwrap() = None;

    server_socket.remove_on_exit();
    if delete_session_on_exit {
        delete_unused_session_after_exit(&session_id, &own_session_name);
    }
}

// The session-info cache folder is named by session id; the session index row by name.
fn delete_unused_session_after_exit(session_id: &str, session_name: &str) {
    if session_id.is_empty() {
        return;
    }
    if let Ok(index) = zellij_utils::session_index::SessionIndex::open_default() {
        let _ = index.delete(session_name);
    }
    let _ = std::fs::remove_dir_all(zellij_utils::consts::session_info_folder_for_session(
        session_id,
    ));
}

fn init_session(
    os_input: Box<dyn ServerOsApi>,
    to_server: SenderWithContext<ServerInstruction>,
    client_attributes: ClientAttributes,
    config_options: Box<Options>,
    layout: Box<Layout>,
    cli_assets: CliAssets,
    mut config: Config,
    session_id: String,
) -> SessionMetaData {
    config.options = config.options.merge(*config_options.clone());
    if config.has_command_line_keybinds() {
        config.resolve_keybinds();
    }

    let _ = SCROLL_BUFFER_SIZE.set(
        config_options
            .scroll_buffer_size
            .unwrap_or(DEFAULT_SCROLL_BUFFER_SIZE),
    );

    let (to_screen, screen_receiver): ChannelWithContext<ScreenInstruction> = channels::unbounded();
    let (to_screen_priority, screen_priority_receiver): ChannelWithContext<ScreenInstruction> =
        channels::unbounded();
    let to_screen_priority = SenderWithContext::new(to_screen_priority);
    let to_screen = SenderWithContext::new(to_screen);

    let (to_screen_bounded, bounded_screen_receiver): ChannelWithContext<ScreenInstruction> =
        channels::bounded(50);
    let to_screen_bounded = SenderWithContext::new(to_screen_bounded);

    let (to_pty, pty_receiver): ChannelWithContext<PtyInstruction> = channels::unbounded();
    let to_pty = SenderWithContext::new(to_pty);

    let (to_pty_writer, pty_writer_receiver): ChannelWithContext<PtyWriteInstruction> =
        channels::unbounded();
    let to_pty_writer = SenderWithContext::new(to_pty_writer);

    let (to_background_jobs, background_jobs_receiver): ChannelWithContext<BackgroundJob> =
        channels::unbounded();
    let to_background_jobs = SenderWithContext::new(to_background_jobs);

    let serialization_interval = config_options.serialization_interval;
    let disable_session_metadata = config_options.disable_session_metadata.unwrap_or(false);

    let default_shell = config_options.default_shell.clone().map(|command| {
        TerminalAction::RunCommand(RunCommand {
            command,
            use_terminal_title: true,
            ..Default::default()
        })
    });
    let default_keybinds: SharedKeybinds = Arc::new(config.keybinds.to_keybinds_vec());
    let applied_env = AppliedEnv::at_startup(config.env.inner());

    let pty_thread = thread::Builder::new()
        .name("pty".to_string())
        .spawn({
            let layout = layout.clone();
            let pty = Pty::new(
                Bus::new(
                    vec![pty_receiver],
                    Some(&to_screen_bounded),
                    None,
                    Some(&to_server),
                    Some(&to_pty_writer),
                    Some(&to_background_jobs),
                    Some(os_input.clone()),
                ),
                cli_assets.is_debug,
                config_options.scrollback_editor.clone(),
                applied_env.pane_env(),
            );

            let session_id = session_id.clone();
            move || pty_thread_main(pty, layout.clone(), session_id).fatal()
        })
        .unwrap();

    let screen_thread = thread::Builder::new()
        .name("screen".to_string())
        .spawn({
            let screen_bus = Bus::new(
                vec![screen_receiver, bounded_screen_receiver],
                Some(&to_screen), // there are certain occasions (eg. caching) where the screen
                // needs to send messages to itself
                Some(&to_pty),
                Some(&to_server),
                Some(&to_pty_writer),
                Some(&to_background_jobs),
                Some(os_input.clone()),
            )
            .with_priority(screen_priority_receiver, &to_screen_priority);
            let max_panes = cli_assets.max_panes;

            let client_attributes_clone = client_attributes.clone();
            let debug = cli_assets.is_debug;
            let layout = layout.clone();
            let config = config.clone();
            let default_keybinds = default_keybinds.clone();
            let session_id = session_id.clone();
            move || {
                screen_thread_main(
                    screen_bus,
                    max_panes,
                    client_attributes_clone,
                    config,
                    debug,
                    layout,
                    default_keybinds,
                    session_id,
                )
                .fatal();
            }
        })
        .unwrap();

    let pty_writer_thread = thread::Builder::new()
        .name("pty_writer".to_string())
        .spawn({
            let pty_writer_bus = Bus::new(
                vec![pty_writer_receiver],
                Some(&to_screen),
                Some(&to_pty),
                Some(&to_server),
                None,
                Some(&to_background_jobs),
                Some(os_input.clone()),
            );
            || pty_writer_main(pty_writer_bus).fatal()
        })
        .unwrap();

    let background_jobs_thread = thread::Builder::new()
        .name("background_jobs".to_string())
        .spawn({
            let background_jobs_bus = Bus::new(
                vec![background_jobs_receiver],
                Some(&to_screen),
                Some(&to_pty),
                Some(&to_server),
                Some(&to_pty_writer),
                None,
                Some(os_input.clone()),
            );
            let session_id = session_id.clone();
            move || {
                background_jobs_main(
                    background_jobs_bus,
                    serialization_interval,
                    disable_session_metadata,
                    session_id,
                )
                .fatal()
            }
        })
        .unwrap();
    if let Some(config_file_path) = cli_assets.config_file_path.clone() {
        report_changes_in_config_file(
            config_file_path,
            cli_assets.config_dir.as_deref(),
            to_server.clone(),
        );
    }
    SessionMetaData {
        senders: ThreadSenders {
            to_screen: Some(to_screen),
            to_screen_priority: Some(to_screen_priority),
            to_pty: Some(to_pty),
            to_pty_writer: Some(to_pty_writer),
            to_background_jobs: Some(to_background_jobs),
            to_server: Some(to_server),
            should_silently_fail: false,
        },
        default_shell,
        session_configuration: Default::default(),
        current_input_modes: HashMap::new(),
        screen_thread: Some(screen_thread),
        pty_thread: Some(pty_thread),
        pty_writer_thread: Some(pty_writer_thread),
        background_jobs_thread: Some(background_jobs_thread),

        terminal_command_submitted: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        applied_env,
    }
}

fn report_changes_in_config_file(
    config_file_path: PathBuf,
    config_dir: Option<&Path>,
    to_server: SenderWithContext<ServerInstruction>,
) {
    let config_dir = config_dir.map(Path::to_path_buf);
    global_async_runtime::get_tokio_runtime().spawn(async move {
        watch_config_file_changes(config_file_path, config_dir.as_deref(), move |new_config| {
            let to_server = to_server.clone();
            async move {
                let _ = to_server.send(ServerInstruction::ConfigFileChanged(new_config));
            }
        })
        .await;
    });
}

fn apply_new_saved_config(
    new_saved_config: Config,
    session_data: &Arc<RwLock<Option<SessionMetaData>>>,
) -> bool {
    let mut session_data = session_data.write().unwrap();
    let Some(session_data) = session_data.as_mut() else {
        return false;
    };
    let changes = session_data
        .session_configuration
        .change_saved_config(new_saved_config);
    let propagated_changes = !changes.is_empty();
    session_data.propagate_configuration_changes(changes);
    propagated_changes
}

#[inline(never)]
fn history_move_switch(
    client_histories: &mut HashMap<ClientId, zellij_utils::session_history::SessionHistory>,
    own_session_name: &str,
    history_move: zellij_utils::session_history::HistoryMove,
    client_id: ClientId,
) -> std::result::Result<ConnectToSession, zellij_utils::session_history::SessionHistory> {
    let mut history = client_histories
        .get(&client_id)
        .cloned()
        .unwrap_or_default();
    history.remove_session(own_session_name);
    loop {
        let Some(target) = history.target(history_move).map(|t| t.to_owned()) else {
            if history_move == zellij_utils::session_history::HistoryMove::Toggle {
                if let Some(target) = next_live_session(own_session_name) {
                    let context = zellij_utils::session_history::SwitchContext::local_switch(
                        &history,
                        own_session_name,
                        &target,
                        zellij_utils::session_history::SessionArrival::Toggle,
                    );
                    return Ok(ConnectToSession {
                        name: Some(target),
                        switch_context: Some(context),
                        ..Default::default()
                    });
                }
            }
            client_histories.insert(client_id, history.clone());
            return Err(history);
        };
        let is_live = zellij_utils::consts::session_socket_path(&target).exists();
        if is_live {
            history.apply(history_move, own_session_name);
            return Ok(ConnectToSession {
                name: Some(target),
                switch_context: Some(zellij_utils::session_history::SwitchContext {
                    history,
                    arrival: Some(history_move.into()),
                    from_session: Some(own_session_name.to_owned()),
                    disconnect_others: false,
                }),
                ..Default::default()
            });
        }
        history.remove_session(&target);
    }
}

fn next_live_session(own_session_name: &str) -> Option<String> {
    let names: std::collections::BTreeSet<String> =
        zellij_utils::session_index::running_session_names_in(
            &zellij_utils::consts::ZELLIJ_SOCK_DIR,
            &zellij_utils::session_index::session_names_by_id(),
        )
        .into_iter()
        .collect();
    zellij_utils::session_history::next_session_after(names.iter(), own_session_name)
}

#[inline(never)]
fn rename_in_client_histories(
    client_histories: &mut HashMap<ClientId, zellij_utils::session_history::SessionHistory>,
    old_name: &str,
    new_name: &str,
) {
    for history in client_histories.values_mut() {
        history.rename_session(old_name, new_name);
    }
}

#[inline(never)]
fn attach_switch_context(
    connect_to_session: &mut ConnectToSession,
    client_histories: &mut HashMap<ClientId, zellij_utils::session_history::SessionHistory>,
    own_session_name: &str,
    client_id: ClientId,
) {
    let mut switch_context = connect_to_session.switch_context.take().unwrap_or_default();
    if switch_context.from_session.is_none() {
        let mut history = client_histories
            .get(&client_id)
            .cloned()
            .unwrap_or_default();
        history.record_switch(
            own_session_name,
            connect_to_session.name.as_deref().unwrap_or_default(),
        );
        switch_context.history = history;
        switch_context.from_session = Some(own_session_name.to_owned());
        if switch_context.arrival.is_none() {
            switch_context.arrival = Some(zellij_utils::session_history::SessionArrival::Switch);
        }
    }
    connect_to_session.switch_context = Some(switch_context);
    client_histories.remove(&client_id);
}

#[inline(never)]
fn report_attached_client_history(
    client_histories: &mut HashMap<ClientId, zellij_utils::session_history::SessionHistory>,
    client_id: ClientId,
    switch_context: Option<&zellij_utils::session_history::SwitchContext>,
) {
    let switch_context = switch_context.cloned().unwrap_or_default();
    client_histories.insert(client_id, switch_context.history.clone());
}
