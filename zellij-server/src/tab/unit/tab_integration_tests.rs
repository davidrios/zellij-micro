use super::{Output, Tab};
use crate::panes::kitty_graphics::KittyImageStore;
use crate::panes::sixel::SixelImageStore;
use crate::screen::CopyOptions;
use crate::Arc;
use zellij_utils::input::options::PaneFrameStyle;

use crate::{os_input_output::ServerOsApi, panes::PaneId, thread_bus::ThreadSenders, ClientId};
use std::path::PathBuf;
use std::sync::Mutex;

use crate::mouse_event_ext::MouseEventExt;
use zellij_utils::channels::Receiver;
use zellij_utils::data::{BorderStyle, BorderStyleOverride, LineStyle};
use zellij_utils::envs::set_session_name;
use zellij_utils::errors::{prelude::*, ErrorContext};
use zellij_utils::input::layout::{Layout, TiledPaneLayout};
use zellij_utils::input::mouse::MouseEvent;
use zellij_utils::ipc::IpcReceiverWithContext;
use zellij_utils::pane_size::{Size, SizeInPixels};
use zellij_utils::position::Position;

use crate::pty_writer::PtyWriteInstruction;
use zellij_utils::channels::{self, ChannelWithContext, SenderWithContext};

use crate::os_input_output::AsyncReader;
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;

use interprocess::local_socket::Stream as LocalSocketStream;
use zellij_utils::{
    data::{InputMode, ModeInfo, NewPanePlacement, Palette, Style},
    input::command::{RunCommand, TerminalAction},
    ipc::{ClientToServerMsg, ServerToClientMsg},
};

#[derive(Clone, Default)]
struct FakeInputOutput {
    file_dumps: Arc<Mutex<HashMap<String, String>>>,
    pub tty_stdin_bytes: Arc<Mutex<BTreeMap<u32, Vec<u8>>>>,
}

impl ServerOsApi for FakeInputOutput {
    fn set_terminal_size_using_terminal_id(
        &self,
        _id: u32,
        _cols: u16,
        _rows: u16,
        _width_in_pixels: Option<u16>,
        _height_in_pixels: Option<u16>,
    ) -> Result<()> {
        // noop
        Ok(())
    }
    fn spawn_terminal(
        &self,
        _file_to_open: TerminalAction,
        _quit_db: Box<dyn Fn(PaneId, Option<i32>, RunCommand) + Send>,
        _default_editor: Option<PathBuf>,
        _pane_env: &crate::os_input_output::PaneEnv,
    ) -> Result<(u32, Box<dyn AsyncReader>, Option<u32>)> {
        unimplemented!()
    }
    fn write_to_tty_stdin(&self, id: u32, buf: &[u8]) -> Result<usize> {
        self.tty_stdin_bytes
            .lock()
            .unwrap()
            .entry(id)
            .or_insert_with(|| vec![])
            .extend_from_slice(buf);
        Ok(buf.len())
    }
    fn tcdrain(&self, _id: u32) -> Result<()> {
        unimplemented!()
    }
    fn kill(&self, _pid: u32) -> Result<()> {
        unimplemented!()
    }
    fn force_kill(&self, _pid: u32) -> Result<()> {
        unimplemented!()
    }
    fn box_clone(&self) -> Box<dyn ServerOsApi> {
        Box::new((*self).clone())
    }
    fn send_to_client(&self, _client_id: ClientId, _msg: ServerToClientMsg) -> Result<()> {
        unimplemented!()
    }
    fn register_client(
        &mut self,
        _client_id: ClientId,
        _receiver: &IpcReceiverWithContext<ClientToServerMsg>,
    ) -> Result<()> {
        unimplemented!()
    }
    fn register_client_with_reply(
        &mut self,
        _client_id: ClientId,
        _reply_stream: LocalSocketStream,
    ) -> Result<()> {
        unimplemented!()
    }
    fn remove_client(&mut self, _client_id: ClientId) -> Result<()> {
        unimplemented!()
    }
    fn load_palette(&self) -> Palette {
        unimplemented!()
    }
    fn get_cwd(&self, _pid: u32) -> Option<PathBuf> {
        unimplemented!()
    }
    fn write_to_file(&mut self, buf: String, name: Option<String>) -> Result<()> {
        let f: String = match name {
            Some(x) => x,
            None => "tmp-name".to_owned(),
        };
        self.file_dumps.lock().to_anyhow()?.insert(f, buf);
        Ok(())
    }
    fn re_run_command_in_terminal(
        &self,
        _terminal_id: u32,
        _run_command: RunCommand,
        _quit_cb: Box<dyn Fn(PaneId, Option<i32>, RunCommand) + Send>,
        _pane_env: &crate::os_input_output::PaneEnv,
    ) -> Result<(Box<dyn AsyncReader>, Option<u32>)> {
        unimplemented!()
    }
    fn clear_terminal_id(&self, _terminal_id: u32) -> Result<()> {
        unimplemented!()
    }
    fn send_sigint(&self, _pid: u32) -> Result<()> {
        unimplemented!()
    }
}

struct MockPtyInstructionBus {
    output: Arc<Mutex<Vec<String>>>,
    pty_writer_sender: SenderWithContext<PtyWriteInstruction>,
    pty_writer_receiver: Arc<Receiver<(PtyWriteInstruction, ErrorContext)>>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl MockPtyInstructionBus {
    fn new() -> Self {
        let output = Arc::new(Mutex::new(vec![]));
        let (pty_writer_sender, pty_writer_receiver): ChannelWithContext<PtyWriteInstruction> =
            channels::unbounded();
        let pty_writer_sender = SenderWithContext::new(pty_writer_sender);
        let pty_writer_receiver = Arc::new(pty_writer_receiver);

        Self {
            output,
            pty_writer_sender,
            pty_writer_receiver,
            handle: None,
        }
    }

    fn start(&mut self) {
        let output = self.output.clone();
        let pty_writer_receiver = self.pty_writer_receiver.clone();
        let handle = std::thread::Builder::new()
            .name("pty_writer".to_string())
            .spawn({
                move || loop {
                    let (event, _err_ctx) = pty_writer_receiver
                        .recv()
                        .expect("failed to receive event on channel");
                    match event {
                        PtyWriteInstruction::Write(msg, _, _) => output
                            .lock()
                            .unwrap()
                            .push(String::from_utf8_lossy(&msg).to_string()),
                        PtyWriteInstruction::Exit => break,
                        _ => {},
                    }
                }
            })
            .unwrap();
        self.handle = Some(handle);
    }

    fn exit(&mut self) {
        self.pty_writer_sender
            .send(PtyWriteInstruction::Exit)
            .unwrap();
        let handle = self.handle.take().unwrap();
        handle.join().unwrap();
    }

    fn pty_write_sender(&self) -> SenderWithContext<PtyWriteInstruction> {
        self.pty_writer_sender.clone()
    }

    fn clone_output(&self) -> Vec<String> {
        self.output.lock().unwrap().clone()
    }
}

fn silent_senders() -> ThreadSenders {
    ThreadSenders {
        should_silently_fail: true,
        ..Default::default()
    }
}

fn build_tab(
    size: Size,
    mode_info: ModeInfo,
    os_api: Box<dyn ServerOsApi>,
    senders: ThreadSenders,
    pane_frame_style: PaneFrameStyle,
    character_cell_size: Rc<RefCell<Option<SizeInPixels>>>,
    sixel_image_store: Rc<RefCell<SixelImageStore>>,
) -> Tab {
    set_session_name("test".into());
    let client_id = 1;
    let mut connected_clients = HashSet::new();
    connected_clients.insert(client_id);
    Tab::new(
        0, // index
        0, // position
        String::new(),
        size,
        character_cell_size,
        sixel_image_store,
        Rc::new(RefCell::new(KittyImageStore::default())),
        os_api,
        senders,
        None, // max_panes
        Style::default(),
        mode_info,
        pane_frame_style,
        Rc::new(RefCell::new(connected_clients)),
        Rc::new(RefCell::new(HashMap::new())),
        true, // session_is_mirrored
        Some(client_id),
        CopyOptions::default(),
        Rc::new(RefCell::new(Palette::default())),
        Rc::new(RefCell::new(HashMap::new())),
        PathBuf::from("my_default_shell"),
        false, // debug
        true,  // arrow_fonts
        true,  // styled_underlines
        true,  // osc8_hyperlinks
        false, // explicitly_disable_kitty_keyboard_protocol
        None,  // default_editor
        true,  // mouse_scroll_resize
        false, // focus_follows_mouse
        false, // mouse_click_through
    )
}

fn create_new_tab_with_params(
    size: Size,
    mode_info: ModeInfo,
    os_api: Box<dyn ServerOsApi>,
    senders: ThreadSenders,
    pane_frame_style: PaneFrameStyle,
) -> Tab {
    let mut tab = build_tab(
        size,
        mode_info,
        os_api,
        senders,
        pane_frame_style,
        Rc::new(RefCell::new(None)),
        Rc::new(RefCell::new(SixelImageStore::default())),
    );
    tab.apply_layout(TiledPaneLayout::default(), vec![(1, None)], 1, None)
        .unwrap();
    tab
}

fn create_new_tab(size: Size, default_mode: ModeInfo) -> Tab {
    create_new_tab_with_params(
        size,
        default_mode,
        Box::new(FakeInputOutput::default()),
        silent_senders(),
        PaneFrameStyle::Full,
    )
}

fn create_new_tab_with_os_api(
    size: Size,
    default_mode: ModeInfo,
    os_api: &Box<FakeInputOutput>,
) -> Tab {
    create_new_tab_with_params(
        size,
        default_mode,
        os_api.clone(),
        silent_senders(),
        PaneFrameStyle::Full,
    )
}

fn create_new_tab_with_layout(size: Size, default_mode: ModeInfo, layout: &str) -> Tab {
    let layout = Layout::from_str(layout, "layout_file_name".into(), None).unwrap();
    let tab_layout = layout.new_tab();
    let mut tab = build_tab(
        size,
        default_mode,
        Box::new(FakeInputOutput::default()),
        silent_senders(),
        PaneFrameStyle::Full,
        Rc::new(RefCell::new(None)),
        Rc::new(RefCell::new(SixelImageStore::default())),
    );
    let pane_ids = tab_layout
        .extract_run_instructions()
        .iter()
        .enumerate()
        .map(|(i, _)| (i as u32, None))
        .collect();
    tab.apply_layout(tab_layout, pane_ids, 1, None).unwrap();
    tab
}

fn create_new_tab_with_mock_pty_writer(
    size: Size,
    default_mode: ModeInfo,
    mock_pty_writer: SenderWithContext<PtyWriteInstruction>,
) -> Tab {
    let mut senders = silent_senders();
    senders.to_pty_writer = Some(mock_pty_writer);
    create_new_tab_with_params(
        size,
        default_mode,
        Box::new(FakeInputOutput::default()),
        senders,
        PaneFrameStyle::Full,
    )
}

fn read_fixture(fixture_name: &str) -> Vec<u8> {
    let mut path_to_file = std::path::PathBuf::new();
    path_to_file.push("../src");
    path_to_file.push("tests");
    path_to_file.push("fixtures");
    path_to_file.push(fixture_name);
    std::fs::read(path_to_file)
        .unwrap_or_else(|_| panic!("could not read fixture {:?}", &fixture_name))
}

use crate::panes::grid::Grid;
use crate::panes::link_handler::LinkHandler;
use crate::vt_parser;
use insta::assert_snapshot;

fn take_snapshot(ansi_instructions: &str, rows: usize, columns: usize, palette: Palette) -> String {
    let sixel_image_store = Rc::new(RefCell::new(SixelImageStore::default()));
    let terminal_emulator_color_codes = Rc::new(RefCell::new(HashMap::new()));
    let character_cell_size = Rc::new(RefCell::new(Some(SizeInPixels {
        width: 8,
        height: 21,
    })));
    let debug = false;
    let arrow_fonts = true;
    let styled_underlines = true;
    let osc8_hyperlinks = true;
    let explicitly_disable_kitty_keyboard_protocol = false;
    let mut grid = Grid::new(
        rows,
        columns,
        Rc::new(RefCell::new(palette)),
        terminal_emulator_color_codes,
        Rc::new(RefCell::new(LinkHandler::new())),
        character_cell_size,
        sixel_image_store,
        Rc::new(RefCell::new(KittyImageStore::default())),
        Style::default(),
        debug,
        arrow_fonts,
        styled_underlines,
        osc8_hyperlinks,
        explicitly_disable_kitty_keyboard_protocol,
    );
    let mut vte_parser = vt_parser::Parser::new();
    vte_parser.feed(&mut grid, ansi_instructions.as_bytes());
    format!("{:?}", grid)
}

#[test]
fn dump_screen() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = 1;
    let mut tab = create_new_tab(size, ModeInfo::default());
    let map = Arc::new(Mutex::new(HashMap::new()));
    tab.os_api = Box::new(FakeInputOutput {
        file_dumps: map.clone(),
        ..Default::default()
    });
    let new_pane_id = PaneId::Terminal(2);
    tab.new_pane(
        new_pane_id,
        None,
        None,
        false,
        true,
        NewPanePlacement::default(),
        Some(client_id),
        None,
    )
    .unwrap();
    tab.handle_pty_bytes(2, Vec::from("scratch".as_bytes()))
        .unwrap();
    let file = "/tmp/log.sh";
    tab.dump_active_terminal_screen(Some(file.to_string()), client_id, false)
        .unwrap();
    assert_eq!(
        map.lock().unwrap().get(file).unwrap(),
        "scratch",
        "screen was dumped properly"
    );
}

#[test]
fn clear_screen() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = 1;
    let mut tab = create_new_tab(size, ModeInfo::default());
    let map = Arc::new(Mutex::new(HashMap::new()));
    tab.os_api = Box::new(FakeInputOutput {
        file_dumps: map.clone(),
        ..Default::default()
    });
    let new_pane_id = PaneId::Terminal(2);
    tab.new_pane(
        new_pane_id,
        None,
        None,
        false,
        true,
        NewPanePlacement::default(),
        Some(client_id),
        None,
    )
    .unwrap();
    tab.handle_pty_bytes(2, Vec::from("scratch".as_bytes()))
        .unwrap();
    let file = "/tmp/log-clear-screen.sh";
    tab.clear_active_terminal_screen(client_id).unwrap();
    tab.dump_active_terminal_screen(Some(file.to_string()), client_id, false)
        .unwrap();
    assert_eq!(
        map.lock().unwrap().get(file).unwrap(),
        "",
        "screen was cleared properly"
    );
}

#[test]
fn replacing_existing_wide_characters() {
    // this is a real world use case using ncmpcpp with wide characters and scrolling
    // the reason we don't break it down is that it exposes quite a few edge cases with wide
    // characters that we should handle properly
    let size = Size {
        cols: 238,
        rows: 48,
    };
    let client_id = 1;
    let mut tab = create_new_tab(size, ModeInfo::default());
    let mut output = Output::default();
    let pane_content = read_fixture("ncmpcpp-wide-chars");
    tab.handle_pty_bytes(1, pane_content).unwrap();
    tab.render(&mut output, None).unwrap();
    let snapshot = take_snapshot(
        output.serialize().unwrap().get(&client_id).unwrap().ansi(),
        size.rows,
        size.cols,
        Palette::default(),
    );
    assert_snapshot!(snapshot);
}

#[test]
fn wide_characters_in_left_title_side() {
    // this test makes sure the title doesn't overflow when it has wide characters
    let size = Size {
        cols: 238,
        rows: 48,
    };
    let client_id = 1;
    let mut tab = create_new_tab(size, ModeInfo::default());
    let mut output = Output::default();
    let pane_content = read_fixture("title-wide-chars");
    tab.handle_pty_bytes(1, pane_content).unwrap();
    tab.render(&mut output, None).unwrap();
    let snapshot = take_snapshot(
        output.serialize().unwrap().get(&client_id).unwrap().ansi(),
        size.rows,
        size.cols,
        Palette::default(),
    );
    assert_snapshot!(snapshot);
}

#[test]
fn grapheme_clusters_in_left_title_side() {
    let size = Size {
        cols: 121,
        rows: 10,
    };
    let client_id = 1;
    let mut tab = create_new_tab(size, ModeInfo::default());
    let mut output = Output::default();
    let pane_content = read_fixture("title-graphemes");
    tab.handle_pty_bytes(1, pane_content).unwrap();
    tab.render(&mut output, None).unwrap();
    let snapshot = take_snapshot(
        output.serialize().unwrap().get(&client_id).unwrap().ansi(),
        size.rows,
        size.cols,
        Palette::default(),
    );
    assert_snapshot!(snapshot);
}

#[test]
fn panes_opened_after_grapheme_clusters_is_set_count_an_emoji_sequence_as_one_unit() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = 1;
    let mut tab = create_new_tab(size, ModeInfo::default());
    tab.update_grapheme_clusters(true);
    tab.new_pane(
        PaneId::Terminal(2),
        None,
        None,
        false,
        true,
        NewPanePlacement::default(),
        Some(client_id),
        None,
    )
    .unwrap();
    let family = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}x";
    tab.handle_pty_bytes(1, Vec::from(family.as_bytes()))
        .unwrap();
    tab.handle_pty_bytes(2, Vec::from(family.as_bytes()))
        .unwrap();
    let column_after = |tab: &Tab, id: u32| {
        let pane = tab.get_pane_with_id(PaneId::Terminal(id)).unwrap();
        let (x, _, _) = pane.cursor_coordinates(Some(client_id)).unwrap();
        x - (pane.get_content_x() - pane.x())
    };
    assert_eq!(
        column_after(&tab, 1),
        7,
        "the pane opened before keeps its own rule"
    );
    assert_eq!(column_after(&tab, 2), 3);
}

#[test]
fn save_cursor_position_across_resizes() {
    // the save cursor position ANSI instruction (CSI s) needs to point to the same character after we
    // resize the pane
    let size = Size { cols: 100, rows: 5 };
    let client_id = 1;
    let mut tab = create_new_tab(size, ModeInfo::default());
    let mut output = Output::default();

    tab.handle_pty_bytes(
        1,
        Vec::from("\n\n\rI am some text\n\rI am another line of text\n\rLet's save the cursor position here \u{1b}[sI should be ovewritten".as_bytes()),
    ).unwrap();

    // We check cursor and saved cursor are handled separately by:
    // 1. moving real cursor up two lines
    let _ = tab.handle_pty_bytes(1, Vec::from("\u{1b}[2A".as_bytes()));
    // 2. resizing so real cursor gets lost above the viewport, which resets it to row 0
    // The saved cursor ends up on row 1, allowing detection if it (incorrectly) gets reset too
    tab.resize_whole_tab(Size { cols: 35, rows: 4 }).unwrap();

    // Now overwrite
    tab.handle_pty_bytes(1, Vec::from("\u{1b}[uthis overwrote me!".as_bytes()))
        .unwrap();

    tab.resize_whole_tab(Size { cols: 100, rows: 3 }).unwrap();

    tab.render(&mut output, None).unwrap();
    let snapshot = take_snapshot(
        output.serialize().unwrap().get(&client_id).unwrap().ansi(),
        size.rows,
        size.cols,
        Palette::default(),
    );
    assert_snapshot!(snapshot);
}

#[test]
fn suppress_tiled_pane() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = 1;
    let mut tab = create_new_tab(size, ModeInfo::default());
    let new_pane_id = PaneId::Terminal(2);
    let mut output = Output::default();
    tab.replace_active_pane_with_editor_pane(new_pane_id, client_id)
        .unwrap();
    tab.handle_pty_bytes(2, Vec::from("\n\n\nI am an editor pane".as_bytes()))
        .unwrap();
    tab.render(&mut output, None).unwrap();
    let snapshot = take_snapshot(
        output.serialize().unwrap().get(&client_id).unwrap().ansi(),
        size.rows,
        size.cols,
        Palette::default(),
    );
    assert_snapshot!(snapshot);
}

#[test]
fn close_suppressing_tiled_pane() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = 1;
    let mut tab = create_new_tab(size, ModeInfo::default());
    let new_pane_id = PaneId::Terminal(2);
    let mut output = Output::default();
    tab.replace_active_pane_with_editor_pane(new_pane_id, client_id)
        .unwrap();
    tab.handle_pty_bytes(2, Vec::from("\n\n\nI am an editor pane".as_bytes()))
        .unwrap();
    tab.handle_pty_bytes(1, Vec::from("\n\n\nI am the original pane".as_bytes()))
        .unwrap();
    tab.close_pane(new_pane_id, false, None);
    tab.render(&mut output, None).unwrap();
    let snapshot = take_snapshot(
        output.serialize().unwrap().get(&client_id).unwrap().ansi(),
        size.rows,
        size.cols,
        Palette::default(),
    );
    assert_snapshot!(snapshot);
}

#[test]
fn resize_whole_tab_while_tiled_pane_is_suppressed() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = 1;
    let mut tab = create_new_tab(size, ModeInfo::default());
    let new_pane_id = PaneId::Terminal(2);
    let mut output = Output::default();
    tab.replace_active_pane_with_editor_pane(new_pane_id, client_id)
        .unwrap();
    tab.handle_pty_bytes(2, Vec::from("\n\n\nI am an editor pane".as_bytes()))
        .unwrap();
    tab.resize_whole_tab(Size {
        cols: 100,
        rows: 10,
    })
    .unwrap();
    tab.render(&mut output, None).unwrap();
    let snapshot = take_snapshot(
        output.serialize().unwrap().get(&client_id).unwrap().ansi(),
        size.rows,
        size.cols,
        Palette::default(),
    );
    assert_snapshot!(snapshot);
}

#[test]
fn enter_search_pane() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = 1;
    let mode_info = ModeInfo {
        mode: InputMode::Search,
        ..Default::default()
    };
    let mut tab = create_new_tab(size, mode_info);
    let mut output = Output::default();
    let pane_content = read_fixture("grid_copy");
    tab.handle_pty_bytes(1, pane_content).unwrap();
    tab.render(&mut output, None).unwrap();
    let snapshot = take_snapshot(
        output.serialize().unwrap().get(&client_id).unwrap().ansi(),
        size.rows,
        size.cols,
        Palette::default(),
    );
    assert_snapshot!("search_tab_nothing_highlighted", snapshot);

    // Pane title should show 'tortor' as search term
    // Only lines containing 'tortor' get marked as render-targets, so
    // only those are updated (search-styling is not visible here).
    tab.update_search_term("tortor".as_bytes().to_vec(), client_id)
        .unwrap();
    tab.render(&mut output, None).unwrap();
    let snapshot = take_snapshot(
        output.serialize().unwrap().get(&client_id).unwrap().ansi(),
        size.rows,
        size.cols,
        Palette::default(),
    );
    assert_snapshot!("search_tab_highlight_tortor", snapshot);

    // Pane title should show search modifiers
    tab.toggle_search_wrap(client_id);
    tab.toggle_search_whole_words(client_id);
    tab.toggle_search_case_sensitivity(client_id);
    tab.render(&mut output, None).unwrap();
    let snapshot = take_snapshot(
        output.serialize().unwrap().get(&client_id).unwrap().ansi(),
        size.rows,
        size.cols,
        Palette::default(),
    );
    assert_snapshot!("search_tab_highlight_tortor_modified", snapshot);

    // And only the search term again
    tab.toggle_search_wrap(client_id);
    tab.toggle_search_whole_words(client_id);
    tab.toggle_search_case_sensitivity(client_id);

    tab.render(&mut output, None).unwrap();
    let snapshot = take_snapshot(
        output.serialize().unwrap().get(&client_id).unwrap().ansi(),
        size.rows,
        size.cols,
        Palette::default(),
    );
    assert_snapshot!("search_tab_highlight_tortor", snapshot);
}

#[test]
fn pane_in_sgr_button_event_tracking_mouse_mode() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = 1;

    let mut pty_instruction_bus = MockPtyInstructionBus::new();
    let mut tab = create_new_tab_with_mock_pty_writer(
        size,
        ModeInfo::default(),
        pty_instruction_bus.pty_write_sender(),
    );
    pty_instruction_bus.start();

    let sgr_mouse_mode_any_button = String::from("\u{1b}[?1002;1006h"); // button event tracking (1002) with SGR encoding (1006)
    tab.handle_pty_bytes(1, sgr_mouse_mode_any_button.as_bytes().to_vec())
        .unwrap();
    tab.handle_mouse_event(
        &MouseEvent::new_left_press_event(Position::new(5, 71)),
        client_id,
    )
    .unwrap();
    tab.handle_mouse_event(
        &MouseEvent::new_left_motion_event(Position::new(9, 72)),
        client_id,
    )
    .unwrap();
    tab.handle_mouse_event(
        &MouseEvent::new_left_release_event(Position::new(7, 75)),
        client_id,
    )
    .unwrap();
    tab.handle_mouse_event(
        &MouseEvent::new_right_press_event(Position::new(5, 71)),
        client_id,
    )
    .unwrap();
    tab.handle_mouse_event(
        &MouseEvent::new_right_motion_event(Position::new(9, 72)),
        client_id,
    )
    .unwrap();
    // tab.handle_right_mouse_release(&Position::new(7, 75), client_id)
    tab.handle_mouse_event(
        &MouseEvent::new_right_release_event(Position::new(7, 75)),
        client_id,
    )
    .unwrap();
    tab.handle_mouse_event(
        &MouseEvent::new_middle_press_event(Position::new(5, 71)),
        client_id,
    )
    .unwrap();
    tab.handle_mouse_event(
        &MouseEvent::new_middle_motion_event(Position::new(9, 72)),
        client_id,
    )
    .unwrap();
    // tab.handle_middle_mouse_release(&Position::new(7, 75), client_id)
    tab.handle_mouse_event(
        &MouseEvent::new_middle_release_event(Position::new(7, 75)),
        client_id,
    )
    .unwrap();
    tab.handle_scrollwheel_up(&Position::new(5, 71), 1, client_id)
        .unwrap();
    tab.handle_scrollwheel_down(&Position::new(5, 71), 1, client_id)
        .unwrap();

    pty_instruction_bus.exit();

    assert_eq!(
        pty_instruction_bus.clone_output(),
        vec![
            "\u{1b}[<0;71;5M".to_string(),  // SGR left click
            "\u{1b}[<32;72;9M".to_string(), // SGR left click (hold)
            "\u{1b}[<0;75;7m".to_string(),  // SGR left button release
            "\u{1b}[<2;71;5M".to_string(),  // SGR right click
            "\u{1b}[<34;72;9M".to_string(), // SGR right click (hold)
            "\u{1b}[<2;75;7m".to_string(),  // SGR right button release
            "\u{1b}[<1;71;5M".to_string(),  // SGR middle click
            "\u{1b}[<33;72;9M".to_string(), // SGR middle click (hold)
            "\u{1b}[<1;75;7m".to_string(),  // SGR middle button release
            "\u{1b}[<64;71;5M".to_string(), // SGR scroll up
            "\u{1b}[<65;71;5M".to_string(), // SGR scroll down
        ]
    );
}

#[test]
fn pane_in_sgr_normal_event_tracking_mouse_mode() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = 1;

    let mut pty_instruction_bus = MockPtyInstructionBus::new();
    let mut tab = create_new_tab_with_mock_pty_writer(
        size,
        ModeInfo::default(),
        pty_instruction_bus.pty_write_sender(),
    );
    pty_instruction_bus.start();

    let sgr_mouse_mode_any_button = String::from("\u{1b}[?1000;1006h"); // normal event tracking (1000) with sgr encoding (1006)
    tab.handle_pty_bytes(1, sgr_mouse_mode_any_button.as_bytes().to_vec())
        .unwrap();
    tab.handle_mouse_event(
        &MouseEvent::new_left_press_event(Position::new(5, 71)),
        client_id,
    )
    .unwrap();
    tab.handle_mouse_event(
        &MouseEvent::new_left_motion_event(Position::new(9, 72)),
        client_id,
    )
    .unwrap();
    tab.handle_mouse_event(
        &MouseEvent::new_left_release_event(Position::new(7, 75)),
        client_id,
    )
    .unwrap();
    tab.handle_mouse_event(
        &MouseEvent::new_right_press_event(Position::new(5, 71)),
        client_id,
    )
    .unwrap();
    tab.handle_mouse_event(
        &MouseEvent::new_right_motion_event(Position::new(9, 72)),
        client_id,
    )
    .unwrap();
    // tab.handle_right_mouse_release(&Position::new(7, 75), client_id)
    tab.handle_mouse_event(
        &MouseEvent::new_right_release_event(Position::new(7, 75)),
        client_id,
    )
    .unwrap();
    tab.handle_mouse_event(
        &MouseEvent::new_middle_press_event(Position::new(5, 71)),
        client_id,
    )
    .unwrap();
    tab.handle_mouse_event(
        &MouseEvent::new_middle_motion_event(Position::new(9, 72)),
        client_id,
    )
    .unwrap();
    // tab.handle_middle_mouse_release(&Position::new(7, 75), client_id)
    tab.handle_mouse_event(
        &MouseEvent::new_middle_release_event(Position::new(7, 75)),
        client_id,
    )
    .unwrap();
    tab.handle_scrollwheel_up(&Position::new(5, 71), 1, client_id)
        .unwrap();
    tab.handle_scrollwheel_down(&Position::new(5, 71), 1, client_id)
        .unwrap();

    pty_instruction_bus.exit();

    assert_eq!(
        pty_instruction_bus.clone_output(),
        vec![
            "\u{1b}[<0;71;5M".to_string(), // SGR left click
            // no hold event here, as hold events are not reported in normal mode
            "\u{1b}[<0;75;7m".to_string(), // SGR left button release
            "\u{1b}[<2;71;5M".to_string(), // SGR right click
            // no hold event here, as hold events are not reported in normal mode
            "\u{1b}[<2;75;7m".to_string(), // SGR right button release
            "\u{1b}[<1;71;5M".to_string(), // SGR middle click
            // no hold event here, as hold events are not reported in normal mode
            "\u{1b}[<1;75;7m".to_string(),  // SGR middle button release
            "\u{1b}[<64;71;5M".to_string(), // SGR scroll up
            "\u{1b}[<65;71;5M".to_string(), // SGR scroll down
        ]
    );
}

#[test]
fn pane_in_sgr_any_event_tracking_mouse_mode() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = 1;

    let mut pty_instruction_bus = MockPtyInstructionBus::new();
    let mut tab = create_new_tab_with_mock_pty_writer(
        size,
        ModeInfo::default(),
        pty_instruction_bus.pty_write_sender(),
    );
    pty_instruction_bus.start();

    let sgr_mouse_mode_any_button = String::from("\u{1b}[?1003;1006h"); // any event tracking (1003) with SGR encoding (1006)
    tab.handle_pty_bytes(1, sgr_mouse_mode_any_button.as_bytes().to_vec())
        .unwrap();
    tab.handle_mouse_event(
        &MouseEvent::new_left_press_event(Position::new(5, 71)),
        client_id,
    )
    .unwrap();
    tab.handle_mouse_event(
        &MouseEvent::new_left_motion_event(Position::new(9, 72)),
        client_id,
    )
    .unwrap();
    tab.handle_mouse_event(
        &MouseEvent::new_left_release_event(Position::new(7, 75)),
        client_id,
    )
    .unwrap();
    tab.handle_mouse_event(
        &MouseEvent::new_right_press_event(Position::new(5, 71)),
        client_id,
    )
    .unwrap();
    tab.handle_mouse_event(
        &MouseEvent::new_right_motion_event(Position::new(9, 72)),
        client_id,
    )
    .unwrap();
    // tab.handle_right_mouse_release(&Position::new(7, 75), client_id)
    tab.handle_mouse_event(
        &MouseEvent::new_right_release_event(Position::new(7, 75)),
        client_id,
    )
    .unwrap();
    tab.handle_mouse_event(
        &MouseEvent::new_middle_press_event(Position::new(5, 71)),
        client_id,
    )
    .unwrap();
    tab.handle_mouse_event(
        &MouseEvent::new_middle_motion_event(Position::new(9, 72)),
        client_id,
    )
    .unwrap();
    // tab.handle_middle_mouse_release(&Position::new(7, 75), client_id)
    tab.handle_mouse_event(
        &MouseEvent::new_middle_release_event(Position::new(7, 75)),
        client_id,
    )
    .unwrap();
    tab.handle_scrollwheel_up(&Position::new(5, 71), 1, client_id)
        .unwrap();
    tab.handle_scrollwheel_down(&Position::new(5, 71), 1, client_id)
        .unwrap();
    tab.handle_mouse_event(
        &MouseEvent::new_buttonless_motion(Position::new(9, 72)),
        client_id,
    )
    .unwrap();

    pty_instruction_bus.exit();

    assert_eq!(
        pty_instruction_bus.clone_output(),
        vec![
            "\u{1b}[<0;71;5M".to_string(),  // SGR left click
            "\u{1b}[<32;72;9M".to_string(), // SGR left click (hold)
            "\u{1b}[<0;75;7m".to_string(),  // SGR left button release
            "\u{1b}[<2;71;5M".to_string(),  // SGR right click
            "\u{1b}[<34;72;9M".to_string(), // SGR right click (hold)
            "\u{1b}[<2;75;7m".to_string(),  // SGR right button release
            "\u{1b}[<1;71;5M".to_string(),  // SGR middle click
            "\u{1b}[<33;72;9M".to_string(), // SGR middle click (hold)
            "\u{1b}[<1;75;7m".to_string(),  // SGR middle button release
            "\u{1b}[<64;71;5M".to_string(), // SGR scroll up
            "\u{1b}[<65;71;5M".to_string(), // SGR scroll down
            "\u{1b}[<35;72;9M".to_string(), // SGR buttonless motion
        ]
    );
}

#[test]
fn pane_in_utf8_button_event_tracking_mouse_mode() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = 1;

    let mut pty_instruction_bus = MockPtyInstructionBus::new();
    let mut tab = create_new_tab_with_mock_pty_writer(
        size,
        ModeInfo::default(),
        pty_instruction_bus.pty_write_sender(),
    );
    pty_instruction_bus.start();

    let sgr_mouse_mode_any_button = String::from("\u{1b}[?1002;1005h"); // button event tracking (1002) with utf8 encoding (1005)
    tab.handle_pty_bytes(1, sgr_mouse_mode_any_button.as_bytes().to_vec())
        .unwrap();
    tab.handle_mouse_event(
        &MouseEvent::new_left_press_event(Position::new(5, 71)),
        client_id,
    )
    .unwrap();
    tab.handle_mouse_event(
        &MouseEvent::new_left_motion_event(Position::new(9, 72)),
        client_id,
    )
    .unwrap();
    tab.handle_mouse_event(
        &MouseEvent::new_left_release_event(Position::new(7, 75)),
        client_id,
    )
    .unwrap();
    tab.handle_mouse_event(
        &MouseEvent::new_right_press_event(Position::new(5, 71)),
        client_id,
    )
    .unwrap();
    tab.handle_mouse_event(
        &MouseEvent::new_right_motion_event(Position::new(9, 72)),
        client_id,
    )
    .unwrap();
    // tab.handle_right_mouse_release(&Position::new(7, 75), client_id)
    tab.handle_mouse_event(
        &MouseEvent::new_right_release_event(Position::new(7, 75)),
        client_id,
    )
    .unwrap();
    tab.handle_mouse_event(
        &MouseEvent::new_middle_press_event(Position::new(5, 71)),
        client_id,
    )
    .unwrap();
    tab.handle_mouse_event(
        &MouseEvent::new_middle_motion_event(Position::new(9, 72)),
        client_id,
    )
    .unwrap();
    // tab.handle_middle_mouse_release(&Position::new(7, 75), client_id)
    tab.handle_mouse_event(
        &MouseEvent::new_middle_release_event(Position::new(7, 75)),
        client_id,
    )
    .unwrap();
    tab.handle_scrollwheel_up(&Position::new(5, 71), 1, client_id)
        .unwrap();
    tab.handle_scrollwheel_down(&Position::new(5, 71), 1, client_id)
        .unwrap();

    pty_instruction_bus.exit();

    assert_eq!(
        pty_instruction_bus.clone_output(),
        vec![
            "\u{1b}[M g%".to_string(),  // utf8 left click
            "\u{1b}[M@h)".to_string(),  // utf8 left click (hold)
            "\u{1b}[M#k'".to_string(),  // utf8 left button release
            "\u{1b}[M\"g%".to_string(), // utf8 right click
            "\u{1b}[MBh)".to_string(),  // utf8 right click (hold)
            "\u{1b}[M#k'".to_string(),  // utf8 right button release
            "\u{1b}[M!g%".to_string(),  // utf8 middle click
            "\u{1b}[MAh)".to_string(),  // utf8 middle click (hold)
            "\u{1b}[M#k'".to_string(),  // utf8 middle click release
            "\u{1b}[M`g%".to_string(),  // utf8 scroll up
            "\u{1b}[Mag%".to_string(),  // utf8 scroll down
        ]
    );
}

#[test]
fn pane_in_utf8_normal_event_tracking_mouse_mode() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = 1;

    let mut pty_instruction_bus = MockPtyInstructionBus::new();
    let mut tab = create_new_tab_with_mock_pty_writer(
        size,
        ModeInfo::default(),
        pty_instruction_bus.pty_write_sender(),
    );
    pty_instruction_bus.start();

    let sgr_mouse_mode_any_button = String::from("\u{1b}[?1000;1005h"); // normal event tracking (1000) with sgr encoding (1006)
    tab.handle_pty_bytes(1, sgr_mouse_mode_any_button.as_bytes().to_vec())
        .unwrap();
    tab.handle_mouse_event(
        &MouseEvent::new_left_press_event(Position::new(5, 71)),
        client_id,
    )
    .unwrap();
    tab.handle_mouse_event(
        &MouseEvent::new_left_motion_event(Position::new(9, 72)),
        client_id,
    )
    .unwrap();
    tab.handle_mouse_event(
        &MouseEvent::new_left_release_event(Position::new(7, 75)),
        client_id,
    )
    .unwrap();
    tab.handle_mouse_event(
        &MouseEvent::new_right_press_event(Position::new(5, 71)),
        client_id,
    )
    .unwrap();
    tab.handle_mouse_event(
        &MouseEvent::new_right_motion_event(Position::new(9, 72)),
        client_id,
    )
    .unwrap();
    // tab.handle_right_mouse_release(&Position::new(7, 75), client_id)
    tab.handle_mouse_event(
        &MouseEvent::new_right_release_event(Position::new(7, 75)),
        client_id,
    )
    .unwrap();
    tab.handle_mouse_event(
        &MouseEvent::new_middle_press_event(Position::new(5, 71)),
        client_id,
    )
    .unwrap();
    tab.handle_mouse_event(
        &MouseEvent::new_middle_motion_event(Position::new(9, 72)),
        client_id,
    )
    .unwrap();
    // tab.handle_middle_mouse_release(&Position::new(7, 75), client_id)
    tab.handle_mouse_event(
        &MouseEvent::new_middle_release_event(Position::new(7, 75)),
        client_id,
    )
    .unwrap();
    tab.handle_scrollwheel_up(&Position::new(5, 71), 1, client_id)
        .unwrap();
    tab.handle_scrollwheel_down(&Position::new(5, 71), 1, client_id)
        .unwrap();

    pty_instruction_bus.exit();

    assert_eq!(
        pty_instruction_bus.clone_output(),
        vec![
            "\u{1b}[M g%".to_string(), // utf8 left click
            // no hold event here, as hold events are not reported in normal mode
            "\u{1b}[M#k'".to_string(),  // utf8 left button release
            "\u{1b}[M\"g%".to_string(), // utf8 right click
            // no hold event here, as hold events are not reported in normal mode
            "\u{1b}[M#k'".to_string(), // utf8 right button release
            "\u{1b}[M!g%".to_string(), // utf8 middle click
            // no hold event here, as hold events are not reported in normal mode
            "\u{1b}[M#k'".to_string(), // utf8 middle click release
            "\u{1b}[M`g%".to_string(), // utf8 scroll up
            "\u{1b}[Mag%".to_string(), // utf8 scroll down
        ]
    );
}

#[test]
fn pane_in_utf8_any_event_tracking_mouse_mode() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = 1;

    let mut pty_instruction_bus = MockPtyInstructionBus::new();
    let mut tab = create_new_tab_with_mock_pty_writer(
        size,
        ModeInfo::default(),
        pty_instruction_bus.pty_write_sender(),
    );
    pty_instruction_bus.start();

    let sgr_mouse_mode_any_button = String::from("\u{1b}[?1003;1005h"); // any event tracking (1002) with utf8 encoding (1005)
    tab.handle_pty_bytes(1, sgr_mouse_mode_any_button.as_bytes().to_vec())
        .unwrap();
    tab.handle_mouse_event(
        &MouseEvent::new_left_press_event(Position::new(5, 71)),
        client_id,
    )
    .unwrap();
    tab.handle_mouse_event(
        &MouseEvent::new_left_motion_event(Position::new(9, 72)),
        client_id,
    )
    .unwrap();
    tab.handle_mouse_event(
        &MouseEvent::new_left_release_event(Position::new(7, 75)),
        client_id,
    )
    .unwrap();
    tab.handle_mouse_event(
        &MouseEvent::new_right_press_event(Position::new(5, 71)),
        client_id,
    )
    .unwrap();
    tab.handle_mouse_event(
        &MouseEvent::new_right_motion_event(Position::new(9, 72)),
        client_id,
    )
    .unwrap();
    // tab.handle_right_mouse_release(&Position::new(7, 75), client_id)
    tab.handle_mouse_event(
        &MouseEvent::new_right_release_event(Position::new(7, 75)),
        client_id,
    )
    .unwrap();
    tab.handle_mouse_event(
        &MouseEvent::new_middle_press_event(Position::new(5, 71)),
        client_id,
    )
    .unwrap();
    tab.handle_mouse_event(
        &MouseEvent::new_middle_motion_event(Position::new(9, 72)),
        client_id,
    )
    .unwrap();
    // tab.handle_middle_mouse_release(&Position::new(7, 75), client_id)
    tab.handle_mouse_event(
        &MouseEvent::new_middle_release_event(Position::new(7, 75)),
        client_id,
    )
    .unwrap();
    tab.handle_scrollwheel_up(&Position::new(5, 71), 1, client_id)
        .unwrap();
    tab.handle_scrollwheel_down(&Position::new(5, 71), 1, client_id)
        .unwrap();
    tab.handle_mouse_event(
        &MouseEvent::new_buttonless_motion(Position::new(9, 72)),
        client_id,
    )
    .unwrap();

    pty_instruction_bus.exit();

    assert_eq!(
        pty_instruction_bus.clone_output(),
        vec![
            "\u{1b}[M g%".to_string(),  // utf8 left click
            "\u{1b}[M@h)".to_string(),  // utf8 left click (hold)
            "\u{1b}[M#k'".to_string(),  // utf8 left button release
            "\u{1b}[M\"g%".to_string(), // utf8 right click
            "\u{1b}[MBh)".to_string(),  // utf8 right click (hold)
            "\u{1b}[M#k'".to_string(),  // utf8 right button release
            "\u{1b}[M!g%".to_string(),  // utf8 middle click
            "\u{1b}[MAh)".to_string(),  // utf8 middle click (hold)
            "\u{1b}[M#k'".to_string(),  // utf8 middle click release
            "\u{1b}[M`g%".to_string(),  // utf8 scroll up
            "\u{1b}[Mag%".to_string(),  // utf8 scroll down
            "\u{1b}[MCh)".to_string(),  // urf8 buttonless motion
        ]
    );
}

#[test]
fn tab_with_basic_layout() {
    let layout = r#"
        layout {
            pane split_direction="Vertical" {
                pane
                pane split_direction="Horizontal" {
                    pane
                    pane
                }
            }
        }
    "#;
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = 1;
    let mut tab = create_new_tab_with_layout(size, ModeInfo::default(), layout);
    let mut output = Output::default();
    tab.render(&mut output, None).unwrap();
    let snapshot = take_snapshot(
        output.serialize().unwrap().get(&client_id).unwrap().ansi(),
        size.rows,
        size.cols,
        Palette::default(),
    );
    assert_snapshot!(snapshot);
}

#[test]
fn titles_frame_style_with_fixed_size_pane() {
    let layout = r#"
        layout {
            pane split_direction="horizontal" {
                pane name="foo" {
                    size 7
                }
                pane
            }
        }
    "#;
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = 1;
    let mut tab = create_new_tab_with_layout(size, ModeInfo::default(), layout);
    tab.set_pane_frames(PaneFrameStyle::Titles);
    tab.handle_pty_bytes(0, Vec::from("I am the fixed size pane".as_bytes()))
        .unwrap();
    tab.handle_pty_bytes(1, Vec::from("I am the flexible pane".as_bytes()))
        .unwrap();
    let mut output = Output::default();
    tab.render(&mut output, None).unwrap();
    let snapshot = take_snapshot(
        output.serialize().unwrap().get(&client_id).unwrap().ansi(),
        size.rows,
        size.cols,
        Palette::default(),
    );
    assert_snapshot!(snapshot);
}

fn render_split_row_of_ui_panes_at_top(pane_frame_style: PaneFrameStyle) -> String {
    let layout = r#"
        layout {
            pane size=1 split_direction="vertical" {
                pane size=55
                pane
            }
            pane
        }
    "#;
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = 1;
    let mut tab = create_new_tab_with_layout(size, ModeInfo::default(), layout);
    tab.set_pane_frames(pane_frame_style);
    let mut panes_by_position: Vec<(usize, usize, u32)> = tab
        .tiled_panes
        .get_panes()
        .filter_map(|(pane_id, pane)| match pane_id {
            PaneId::Terminal(terminal_id) => Some((pane.y(), pane.x(), *terminal_id)),
        })
        .collect();
    panes_by_position.sort_unstable();
    let [(_, _, left_bar_id), (_, _, right_bar_id), (_, _, main_pane_id)] = panes_by_position[..]
    else {
        panic!("unexpected panes: {:?}", panes_by_position);
    };
    tab.set_pane_selectable(PaneId::Terminal(left_bar_id), false);
    tab.set_pane_selectable(PaneId::Terminal(right_bar_id), false);
    tab.handle_pty_bytes(left_bar_id, Vec::from("I am the left bar".as_bytes()))
        .unwrap();
    tab.handle_pty_bytes(right_bar_id, Vec::from("I am the right bar".as_bytes()))
        .unwrap();
    tab.handle_pty_bytes(main_pane_id, Vec::from("I am the main pane".as_bytes()))
        .unwrap();
    let mut output = Output::default();
    tab.render(&mut output, None).unwrap();
    take_snapshot(
        output.serialize().unwrap().get(&client_id).unwrap().ansi(),
        size.rows,
        size.cols,
        Palette::default(),
    )
}

#[test]
fn titles_frame_style_with_split_row_of_ui_panes_at_top() {
    let snapshot = render_split_row_of_ui_panes_at_top(PaneFrameStyle::Titles);
    assert_snapshot!(snapshot);
}

#[test]
fn no_frame_style_with_split_row_of_ui_panes_at_top() {
    let snapshot = render_split_row_of_ui_panes_at_top(PaneFrameStyle::None);
    assert_snapshot!(snapshot);
}

#[test]
fn pane_bracketed_paste_ignored_when_not_in_bracketed_paste_mode() {
    // regression test for: https://github.com/zellij-org/zellij/issues/1687
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id: ClientId = 1;

    let mut pty_instruction_bus = MockPtyInstructionBus::new();
    let mut tab = create_new_tab_with_mock_pty_writer(
        size,
        ModeInfo::default(),
        pty_instruction_bus.pty_write_sender(),
    );
    pty_instruction_bus.start();

    let bracketed_paste_start = vec![27, 91, 50, 48, 48, 126]; // \u{1b}[200~
    let bracketed_paste_end = vec![27, 91, 50, 48, 49, 126]; // \u{1b}[201
    tab.write_to_active_terminal(&None, bracketed_paste_start, false, client_id)
        .unwrap();
    tab.write_to_active_terminal(&None, "test".as_bytes().to_vec(), false, client_id)
        .unwrap();
    tab.write_to_active_terminal(&None, bracketed_paste_end, false, client_id)
        .unwrap();

    pty_instruction_bus.exit();

    assert_eq!(pty_instruction_bus.clone_output(), vec!["", "test", ""]);
}

#[test]
fn pane_faux_scrolling_in_alternate_mode() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id: ClientId = 1;
    let lines_to_scroll = 3;

    let mut pty_instruction_bus = MockPtyInstructionBus::new();
    let mut tab = create_new_tab_with_mock_pty_writer(
        size,
        ModeInfo::default(),
        pty_instruction_bus.pty_write_sender(),
    );
    pty_instruction_bus.start();

    let enable_alternate_screen = String::from("\u{1b}[?1049h"); // CSI ? 1049 h -> switch to the Alternate Screen Buffer
    let set_application_mode = String::from("\u{1b}[?1h");

    // no output since alternate scren not active yet
    tab.handle_scrollwheel_up(&Position::new(1, 1), lines_to_scroll, client_id)
        .unwrap();
    tab.handle_scrollwheel_down(&Position::new(1, 1), lines_to_scroll, client_id)
        .unwrap();

    tab.handle_pty_bytes(1, enable_alternate_screen.as_bytes().to_vec())
        .unwrap();
    // CSI A * lines_to_scroll, CSI B * lines_to_scroll
    tab.handle_scrollwheel_up(&Position::new(1, 1), lines_to_scroll, client_id)
        .unwrap();
    tab.handle_scrollwheel_down(&Position::new(1, 1), lines_to_scroll, client_id)
        .unwrap();

    tab.handle_pty_bytes(1, set_application_mode.as_bytes().to_vec())
        .unwrap();
    // SS3 A * lines_to_scroll, SS3 B * lines_to_scroll
    tab.handle_scrollwheel_up(&Position::new(1, 1), lines_to_scroll, client_id)
        .unwrap();
    tab.handle_scrollwheel_down(&Position::new(1, 1), lines_to_scroll, client_id)
        .unwrap();

    pty_instruction_bus.exit();

    let mut expected: Vec<&str> = Vec::new();
    expected.append(&mut vec!["\u{1b}[A"; lines_to_scroll]);
    expected.append(&mut vec!["\u{1b}[B"; lines_to_scroll]);
    expected.append(&mut vec!["\u{1b}OA"; lines_to_scroll]);
    expected.append(&mut vec!["\u{1b}OB"; lines_to_scroll]);

    assert_eq!(pty_instruction_bus.clone_output(), expected);
}

fn horizontal_scroll_output_for_mouse_mode(mouse_mode: &str) -> Vec<String> {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = 1;

    let mut pty_instruction_bus = MockPtyInstructionBus::new();
    let mut tab = create_new_tab_with_mock_pty_writer(
        size,
        ModeInfo::default(),
        pty_instruction_bus.pty_write_sender(),
    );
    pty_instruction_bus.start();

    tab.handle_pty_bytes(1, mouse_mode.as_bytes().to_vec())
        .unwrap();
    tab.handle_mouse_event(
        &MouseEvent::new_scroll_left_event(Position::new(5, 71)),
        client_id,
    )
    .unwrap();
    tab.handle_mouse_event(
        &MouseEvent::new_scroll_right_event(Position::new(5, 71)),
        client_id,
    )
    .unwrap();

    pty_instruction_bus.exit();
    pty_instruction_bus.clone_output()
}

#[test]
fn pane_in_sgr_mouse_mode_receives_horizontal_scroll() {
    assert_eq!(
        horizontal_scroll_output_for_mouse_mode("\u{1b}[?1000;1006h"),
        vec![
            "\u{1b}[<66;71;5M".to_string(),
            "\u{1b}[<67;71;5M".to_string(),
        ]
    );
}

#[test]
fn pane_in_utf8_mouse_mode_receives_horizontal_scroll() {
    assert_eq!(
        horizontal_scroll_output_for_mouse_mode("\u{1b}[?1000;1005h"),
        vec!["\u{1b}[Mbg%".to_string(), "\u{1b}[Mcg%".to_string()]
    );
}

#[test]
fn horizontal_scroll_is_not_sent_to_panes_without_mouse_tracking() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id: ClientId = 1;

    let mut pty_instruction_bus = MockPtyInstructionBus::new();
    let mut tab = create_new_tab_with_mock_pty_writer(
        size,
        ModeInfo::default(),
        pty_instruction_bus.pty_write_sender(),
    );
    pty_instruction_bus.start();

    tab.handle_mouse_event(
        &MouseEvent::new_scroll_left_event(Position::new(1, 1)),
        client_id,
    )
    .unwrap();
    tab.handle_mouse_event(
        &MouseEvent::new_scroll_right_event(Position::new(1, 1)),
        client_id,
    )
    .unwrap();

    tab.handle_pty_bytes(1, "\u{1b}[?1049h".as_bytes().to_vec())
        .unwrap();
    tab.handle_mouse_event(
        &MouseEvent::new_scroll_left_event(Position::new(1, 1)),
        client_id,
    )
    .unwrap();
    tab.handle_mouse_event(
        &MouseEvent::new_scroll_right_event(Position::new(1, 1)),
        client_id,
    )
    .unwrap();
    tab.handle_scrollwheel_up(&Position::new(1, 1), 1, client_id)
        .unwrap();

    pty_instruction_bus.exit();

    assert_eq!(pty_instruction_bus.clone_output(), vec!["\u{1b}[A"]);
}

#[test]
fn move_pane_focus_sends_tty_csi_event() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = 1;
    let tty_stdin_bytes = Arc::new(Mutex::new(BTreeMap::new()));
    let os_api = Box::new(FakeInputOutput {
        tty_stdin_bytes: tty_stdin_bytes.clone(),
        ..Default::default()
    });
    let mut tab = create_new_tab_with_os_api(size, ModeInfo::default(), &os_api);
    let new_pane_id_1 = PaneId::Terminal(2);
    tab.new_pane(
        new_pane_id_1,
        None,
        None,
        false,
        true,
        NewPanePlacement::default(),
        Some(client_id),
        None,
    )
    .unwrap();
    tab.handle_pty_bytes(
        1,
        // subscribe to focus events
        Vec::from("\u{1b}[?1004h".as_bytes()),
    )
    .unwrap();
    tab.handle_pty_bytes(
        2,
        // subscribe to focus events
        Vec::from("\u{1b}[?1004h".as_bytes()),
    )
    .unwrap();
    tab.move_focus_left(client_id).unwrap();
    assert_snapshot!(format!("{:?}", *tty_stdin_bytes.lock().unwrap()));
}

#[test]
fn test_left_click_on_inactive_tiled_pane_changes_focus() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = 1;
    let mut tab = create_new_tab(size, ModeInfo::default());
    let new_pane_id = PaneId::Terminal(2);

    tab.vertical_split(new_pane_id, None, client_id, None, None)
        .unwrap();

    tab.handle_pty_bytes(1, Vec::from("Left pane".as_bytes()))
        .unwrap();
    tab.handle_pty_bytes(2, Vec::from("Right pane".as_bytes()))
        .unwrap();

    assert_eq!(tab.get_active_pane_id(client_id), Some(new_pane_id));

    let effect = tab
        .handle_mouse_event(
            &MouseEvent::new_left_press_event(Position::new(5, 30)),
            client_id,
        )
        .unwrap();

    assert!(effect.state_changed);
    assert_eq!(tab.get_active_pane_id(client_id), Some(PaneId::Terminal(1)));
}

#[test]
fn test_left_release_after_selection_copies_to_clipboard() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = 1;
    let mut tab = create_new_tab(size, ModeInfo::default());
    let _output = Output::default();

    // Fill the pane with some text content
    tab.handle_pty_bytes(1, Vec::from("Selectable text content here".as_bytes()))
        .unwrap();

    // Start text selection with left press
    tab.handle_mouse_event(
        &MouseEvent::new_left_press_event(Position::new(1, 5)),
        client_id,
    )
    .unwrap();

    // Drag to create selection
    tab.handle_mouse_event(
        &MouseEvent::new_left_motion_event(Position::new(1, 15)),
        client_id,
    )
    .unwrap();

    // Release should trigger clipboard copy
    let release_effect = tab
        .handle_mouse_event(
            &MouseEvent::new_left_release_event(Position::new(1, 15)),
            client_id,
        )
        .unwrap();

    // Verify clipboard message was sent
    assert!(release_effect.leave_clipboard_message);
}

#[test]
fn triple_click_without_motion_requests_render() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = 1;
    let mut tab = create_new_tab(size, ModeInfo::default());
    let position = Position::new(1, 5);

    tab.handle_pty_bytes(1, Vec::from("Selectable text content here".as_bytes()))
        .unwrap();

    for _ in 0..2 {
        tab.handle_mouse_event(&MouseEvent::new_left_press_event(position), client_id)
            .unwrap();
        tab.handle_mouse_event(&MouseEvent::new_left_release_event(position), client_id)
            .unwrap();
    }

    let effect = tab
        .handle_mouse_event(&MouseEvent::new_left_press_event(position), client_id)
        .unwrap();

    assert!(effect.state_changed);
}

#[test]
fn configured_word_separators_reach_the_pane_on_double_click() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = 1;
    let mut tab = create_new_tab(size, ModeInfo::default());
    let position = Position::new(1, 6);

    tab.update_selection_options(true, ":".to_owned());
    tab.handle_pty_bytes(1, Vec::from("foo:bar baz".as_bytes()))
        .unwrap();

    tab.handle_mouse_event(&MouseEvent::new_left_press_event(position), client_id)
        .unwrap();
    tab.handle_mouse_event(&MouseEvent::new_left_release_event(position), client_id)
        .unwrap();
    tab.handle_mouse_event(&MouseEvent::new_left_press_event(position), client_id)
        .unwrap();
    tab.handle_mouse_event(&MouseEvent::new_left_release_event(position), client_id)
        .unwrap();

    let selected_text = tab
        .get_active_pane(client_id)
        .unwrap()
        .get_selected_text(client_id);
    assert_eq!(selected_text, Some("bar".to_owned()));
}

#[test]
fn test_ctrl_click_on_tiled_pane_edge_starts_resize() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = 1;
    let mut tab = create_new_tab(size, ModeInfo::default());
    let new_pane_id = PaneId::Terminal(2);
    let _output = Output::default();

    // Create a vertical split
    tab.vertical_split(new_pane_id, None, client_id, None, None)
        .unwrap();

    tab.handle_pty_bytes(1, Vec::from("Left".as_bytes()))
        .unwrap();
    tab.handle_pty_bytes(2, Vec::from("Right".as_bytes()))
        .unwrap();

    // Click on the edge between panes with Ctrl
    // For a vertical split at cols=121, the edge is around column 60-61
    let edge_position = Position::new(5, 60);
    let effect = tab
        .handle_mouse_event(
            &MouseEvent::new_left_press_with_ctrl_event(edge_position),
            client_id,
        )
        .unwrap();

    // Verify resize started
    assert!(effect.state_changed);
}

#[test]
fn test_ctrl_drag_resizes_tiled_pane_horizontally() {
    let size = Size {
        cols: 120,
        rows: 20,
    };
    let client_id = 1;
    let mut tab = create_new_tab(size, ModeInfo::default());
    let new_pane_id = PaneId::Terminal(2);
    let mut output = Output::default();

    tab.vertical_split(new_pane_id, None, client_id, None, None)
        .unwrap();

    tab.handle_pty_bytes(1, Vec::from("Left pane content".as_bytes()))
        .unwrap();
    tab.handle_pty_bytes(2, Vec::from("Right pane content".as_bytes()))
        .unwrap();

    tab.render(&mut output, None).unwrap();
    let snapshot_before = take_snapshot(
        output.serialize().unwrap().get(&client_id).unwrap().ansi(),
        size.rows,
        size.cols,
        Palette::default(),
    );

    let edge_position = Position::new(5, 60);
    tab.handle_mouse_event(
        &MouseEvent::new_left_press_with_ctrl_event(edge_position),
        client_id,
    )
    .unwrap();

    let motion_position = Position::new(5, 61);
    let motion_effect = tab
        .handle_mouse_event(
            &MouseEvent::new_left_motion_with_ctrl_event(motion_position),
            client_id,
        )
        .unwrap();

    tab.handle_mouse_event(
        &MouseEvent::new_left_release_with_ctrl_event(motion_position),
        client_id,
    )
    .unwrap();

    assert!(motion_effect.state_changed);

    let mut output = Output::default();
    tab.render(&mut output, None).unwrap();
    let snapshot_after = take_snapshot(
        output.serialize().unwrap().get(&client_id).unwrap().ansi(),
        size.rows,
        size.cols,
        Palette::default(),
    );

    assert_ne!(snapshot_before, snapshot_after);
    assert_snapshot!(format!("{}", snapshot_after));
}

#[test]
fn test_ctrl_drag_resizes_tiled_pane_vertically() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = 1;
    let mut tab = create_new_tab(size, ModeInfo::default());
    let new_pane_id = PaneId::Terminal(2);
    let mut output = Output::default();

    tab.horizontal_split(new_pane_id, None, client_id, None, None)
        .unwrap();

    tab.handle_pty_bytes(1, Vec::from("Top pane".as_bytes()))
        .unwrap();
    tab.handle_pty_bytes(2, Vec::from("Bottom pane".as_bytes()))
        .unwrap();

    tab.render(&mut output, None).unwrap();
    let snapshot_before = take_snapshot(
        output.serialize().unwrap().get(&client_id).unwrap().ansi(),
        size.rows,
        size.cols,
        Palette::default(),
    );

    let edge_position = Position::new(10, 60);
    tab.handle_mouse_event(
        &MouseEvent::new_left_press_with_ctrl_event(edge_position),
        client_id,
    )
    .unwrap();

    let motion_position = Position::new(11, 60);
    let motion_effect = tab
        .handle_mouse_event(
            &MouseEvent::new_left_motion_with_ctrl_event(motion_position),
            client_id,
        )
        .unwrap();

    tab.handle_mouse_event(
        &MouseEvent::new_left_release_with_ctrl_event(motion_position),
        client_id,
    )
    .unwrap();

    assert!(motion_effect.state_changed);

    let mut output = Output::default();
    tab.render(&mut output, None).unwrap();
    let snapshot_after = take_snapshot(
        output.serialize().unwrap().get(&client_id).unwrap().ansi(),
        size.rows,
        size.cols,
        Palette::default(),
    );

    assert_ne!(snapshot_before, snapshot_after);
    assert_snapshot!(format!("{}", snapshot_after));
}

#[test]
fn test_ctrl_drag_resizes_unfocused_tiled_pane_vertically() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = 1;
    let mut tab = create_new_tab(size, ModeInfo::default());
    let new_pane_id = PaneId::Terminal(2);
    let mut output = Output::default();

    tab.horizontal_split(new_pane_id, None, client_id, None, None)
        .unwrap();

    tab.handle_pty_bytes(1, Vec::from("Top pane".as_bytes()))
        .unwrap();
    tab.handle_pty_bytes(2, Vec::from("Bottom pane".as_bytes()))
        .unwrap();

    tab.render(&mut output, None).unwrap();
    let snapshot_before = take_snapshot(
        output.serialize().unwrap().get(&client_id).unwrap().ansi(),
        size.rows,
        size.cols,
        Palette::default(),
    );

    let edge_position = Position::new(10, 60);
    let _ = tab.focus_pane_with_id(PaneId::Terminal(1), false, false, client_id); // focus top pane
    tab.handle_mouse_event(
        &MouseEvent::new_left_press_with_ctrl_event(edge_position),
        client_id,
    )
    .unwrap();

    let motion_position = Position::new(11, 60);
    let motion_effect = tab
        .handle_mouse_event(
            &MouseEvent::new_left_motion_with_ctrl_event(motion_position),
            client_id,
        )
        .unwrap();

    tab.handle_mouse_event(
        &MouseEvent::new_left_release_with_ctrl_event(motion_position),
        client_id,
    )
    .unwrap();

    assert!(motion_effect.state_changed);

    let mut output = Output::default();
    tab.render(&mut output, None).unwrap();
    let snapshot_after = take_snapshot(
        output.serialize().unwrap().get(&client_id).unwrap().ansi(),
        size.rows,
        size.cols,
        Palette::default(),
    );
    let focused_pane = tab.get_active_pane_id(client_id).unwrap();

    assert_ne!(focused_pane, new_pane_id, "resize did not change focus");
    assert_ne!(snapshot_before, snapshot_after);
    assert_snapshot!(format!("{}", snapshot_after));
}

#[test]
fn test_ctrl_click_on_pane_body_does_not_resize_or_open_a_pane() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = 1;
    let mut tab = create_new_tab(size, ModeInfo::default());
    let new_pane_id = PaneId::Terminal(2);
    let _output = Output::default();

    // Create a vertical split
    tab.vertical_split(new_pane_id, None, client_id, None, None)
        .unwrap();

    tab.handle_pty_bytes(1, Vec::from("Left".as_bytes()))
        .unwrap();
    tab.handle_pty_bytes(2, Vec::from("Right".as_bytes()))
        .unwrap();

    // Click in the center of a pane (not on an edge)
    let center_position = Position::new(10, 30);
    let geoms_before: Vec<_> = tab
        .tiled_panes
        .get_panes()
        .map(|(_, pane)| pane.position_and_size())
        .collect();
    tab.handle_mouse_event(
        &MouseEvent::new_left_press_with_ctrl_event(center_position),
        client_id,
    )
    .unwrap();
    let effect = tab
        .handle_mouse_event(
            &MouseEvent::new_left_release_with_ctrl_event(center_position),
            client_id,
        )
        .unwrap();
    let geoms_after: Vec<_> = tab
        .tiled_panes
        .get_panes()
        .map(|(_, pane)| pane.position_and_size())
        .collect();

    assert_eq!(effect.run_actions, None);
    assert_eq!(geoms_before, geoms_after);
    // "{primary} Left" on content is unbound since DrawFloatingPane was removed, so the
    // ctrl-click leaves focus on the newly split pane
    assert_eq!(tab.get_active_pane_id(client_id), Some(PaneId::Terminal(2)));
    assert!(!tab.tab_wide_mouse_gesture_is_held());
}

#[test]
fn a_pane_border_drag_reports_a_pane_resize() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = 1;
    let mut tab = create_new_tab(size, ModeInfo::default());
    tab.vertical_split(PaneId::Terminal(2), None, client_id, None, None)
        .unwrap();

    let border_position = Position::new(5, 60);
    let press_effect = tab
        .handle_mouse_event(
            &MouseEvent::new_left_press_with_ctrl_event(border_position),
            client_id,
        )
        .unwrap();
    assert!(
        !press_effect.pane_resized,
        "taking hold of a border resizes nothing by itself"
    );

    let motion_position = Position::new(5, 70);
    let motion_effect = tab
        .handle_mouse_event(
            &MouseEvent::new_left_motion_with_ctrl_event(motion_position),
            client_id,
        )
        .unwrap();
    assert!(
        motion_effect.pane_resized,
        "dragging a border must report a pane resize"
    );

    let release_effect = tab
        .handle_mouse_event(
            &MouseEvent::new_left_release_with_ctrl_event(motion_position),
            client_id,
        )
        .unwrap();
    assert!(
        release_effect.pane_resized,
        "releasing a border that moved must report a pane resize"
    );
}

#[test]
fn alt_wheel_jumps_between_prompts_of_the_pane_below_the_cursor() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = 1;
    let mut tab = create_new_tab(size, ModeInfo::default());

    let mut content = String::new();
    for i in 0..20 {
        content.push_str(&format!(
            "\u{1b}]133;A\u{7}$ \u{1b}]133;B\u{7}cmd{i}\u{1b}]133;C\u{7}\r\nout{i}\u{1b}]133;D;0\u{7}\r\n"
        ));
    }
    tab.handle_pty_bytes(1, Vec::from(content.as_bytes()))
        .unwrap();

    let pane_is_scrolled = |tab: &Tab| {
        tab.get_pane_with_id(PaneId::Terminal(1))
            .map(|pane| pane.is_scrolled())
            .unwrap_or(false)
    };
    assert!(!pane_is_scrolled(&tab));

    tab.handle_mouse_event(
        &MouseEvent::new_alt_scroll_up_event(Position::new(10, 60)),
        client_id,
    )
    .unwrap();
    assert!(
        pane_is_scrolled(&tab),
        "alt wheel up must jump to the previous prompt"
    );

    tab.handle_mouse_event(
        &MouseEvent::new_alt_scroll_down_event(Position::new(10, 60)),
        client_id,
    )
    .unwrap();
    assert!(
        !pane_is_scrolled(&tab),
        "alt wheel down must jump back towards the bottom of the buffer"
    );
}

#[test]
fn test_scroll_wheel_up_scrolls_pane() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = 1;
    let mut tab = create_new_tab(size, ModeInfo::default());
    let mut output = Output::default();

    // Fill the pane with many lines to enable scrolling
    let mut content = String::new();
    for i in 0..50 {
        content.push_str(&format!("Line {}\r\n", i));
    }
    tab.handle_pty_bytes(1, Vec::from(content.as_bytes()))
        .unwrap();

    // Render before scroll
    tab.render(&mut output, None).unwrap();
    let snapshot_before = take_snapshot(
        output.serialize().unwrap().get(&client_id).unwrap().ansi(),
        size.rows,
        size.cols,
        Palette::default(),
    );

    // Scroll up
    let _effect = tab
        .handle_mouse_event(
            &MouseEvent::new_scroll_up_event(Position::new(10, 60)),
            client_id,
        )
        .unwrap();

    // Render after scroll
    let mut output = Output::default();
    tab.render(&mut output, None).unwrap();
    let snapshot_after = take_snapshot(
        output.serialize().unwrap().get(&client_id).unwrap().ansi(),
        size.rows,
        size.cols,
        Palette::default(),
    );

    // Snapshots should be different (viewport moved)
    assert_ne!(snapshot_before, snapshot_after);
    assert_snapshot!(format!("{}", snapshot_after));
}

#[test]
fn test_scroll_wheel_down_scrolls_pane() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = 1;
    let mut tab = create_new_tab(size, ModeInfo::default());
    let _output = Output::default();

    // Fill the pane with many lines to enable scrolling
    let mut content = String::new();
    for i in 0..50 {
        content.push_str(&format!("Line {}\r\n", i));
    }
    tab.handle_pty_bytes(1, Vec::from(content.as_bytes()))
        .unwrap();

    // First scroll up to have content above viewport
    tab.handle_mouse_event(
        &MouseEvent::new_scroll_up_event(Position::new(10, 60)),
        client_id,
    )
    .unwrap();
    tab.handle_mouse_event(
        &MouseEvent::new_scroll_up_event(Position::new(10, 60)),
        client_id,
    )
    .unwrap();
    tab.handle_mouse_event(
        &MouseEvent::new_scroll_up_event(Position::new(10, 60)),
        client_id,
    )
    .unwrap();

    // Render before scrolling down
    let mut output = Output::default();
    tab.render(&mut output, None).unwrap();
    let snapshot_before = take_snapshot(
        output.serialize().unwrap().get(&client_id).unwrap().ansi(),
        size.rows,
        size.cols,
        Palette::default(),
    );

    // Scroll down
    let _effect = tab
        .handle_mouse_event(
            &MouseEvent::new_scroll_down_event(Position::new(10, 60)),
            client_id,
        )
        .unwrap();

    // Render after scroll
    let mut output = Output::default();
    tab.render(&mut output, None).unwrap();
    let snapshot_after = take_snapshot(
        output.serialize().unwrap().get(&client_id).unwrap().ansi(),
        size.rows,
        size.cols,
        Palette::default(),
    );

    // Snapshots should be different (viewport moved)
    assert_ne!(snapshot_before, snapshot_after);
    assert_snapshot!(format!("{}", snapshot_after));
}

#[test]
fn test_scroll_on_inactive_pane_scrolls_that_pane() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = 1;
    let mut tab = create_new_tab(size, ModeInfo::default());
    let new_pane_id = PaneId::Terminal(2);
    let mut output = Output::default();

    // Create a vertical split
    tab.vertical_split(new_pane_id, None, client_id, None, None)
        .unwrap();

    // Fill both panes with scrollable content
    let mut content = String::new();
    for i in 0..50 {
        content.push_str(&format!("Left Line {}\r\n", i));
    }
    tab.handle_pty_bytes(1, Vec::from(content.as_bytes()))
        .unwrap();

    let mut content = String::new();
    for i in 0..50 {
        content.push_str(&format!("Right Line {}\r\n", i));
    }
    tab.handle_pty_bytes(2, Vec::from(content.as_bytes()))
        .unwrap();

    // Active pane is pane 2 (right), scroll on pane 1 (left)
    assert_eq!(tab.get_active_pane_id(client_id), Some(PaneId::Terminal(2)));

    // Render before scroll
    tab.render(&mut output, None).unwrap();
    let snapshot_before = take_snapshot(
        output.serialize().unwrap().get(&client_id).unwrap().ansi(),
        size.rows,
        size.cols,
        Palette::default(),
    );

    // Scroll up on the left (inactive) pane
    let _effect = tab
        .handle_mouse_event(
            &MouseEvent::new_scroll_up_event(Position::new(10, 30)),
            client_id,
        )
        .unwrap();

    // Render after scroll
    let mut output = Output::default();
    tab.render(&mut output, None).unwrap();
    let snapshot_after = take_snapshot(
        output.serialize().unwrap().get(&client_id).unwrap().ansi(),
        size.rows,
        size.cols,
        Palette::default(),
    );

    // Snapshots should be different (left pane scrolled)
    assert_ne!(snapshot_before, snapshot_after);
    assert_snapshot!(format!("{}", snapshot_after));
}

#[test]
fn test_right_click_on_active_pane_with_mouse_reporting_is_forwarded() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = 1;

    let mut pty_instruction_bus = MockPtyInstructionBus::new();
    let mut tab = create_new_tab_with_mock_pty_writer(
        size,
        ModeInfo::default(),
        pty_instruction_bus.pty_write_sender(),
    );
    pty_instruction_bus.start();

    tab.handle_pty_bytes(1, Vec::from("\u{1b}[?1002h\u{1b}[?1006h".as_bytes()))
        .unwrap();

    let effect = tab
        .handle_mouse_event(
            &MouseEvent::new_right_press_event(Position::new(5, 71)),
            client_id,
        )
        .unwrap();

    pty_instruction_bus.exit();

    assert_eq!(
        pty_instruction_bus.clone_output(),
        vec!["\u{1b}[<2;71;5M".to_string()],
    );
    assert!(effect.run_actions.is_none());
}

#[test]
fn a_press_on_a_pane_is_held_until_its_release() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = 1;
    let mut tab = create_new_tab(size, ModeInfo::default());
    assert!(!tab.tab_wide_mouse_gesture_is_held());
    tab.handle_mouse_event(
        &MouseEvent::new_left_press_event(Position::new(5, 5)),
        client_id,
    )
    .unwrap();
    assert!(tab.tab_wide_mouse_gesture_is_held());
    tab.handle_mouse_event(
        &MouseEvent::new_left_release_event(Position::new(5, 5)),
        client_id,
    )
    .unwrap();
    assert!(!tab.tab_wide_mouse_gesture_is_held());
}

#[test]
fn test_middle_click_forwards_to_active_pane() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = 1;
    let mut tab = create_new_tab(size, ModeInfo::default());
    let _output = Output::default();

    tab.handle_pty_bytes(1, Vec::from("Active pane".as_bytes()))
        .unwrap();

    // Middle click on the active pane
    let effect = tab
        .handle_mouse_event(
            &MouseEvent::new_middle_press_event(Position::new(10, 60)),
            client_id,
        )
        .unwrap();

    // Event should be forwarded (verified via MouseEffect or no error)
    assert!(effect.run_actions.is_none());
}

#[test]
fn test_left_click_on_tiled_frame_edge_starts_resize() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = 1;
    let mut tab = create_new_tab(size, ModeInfo::default());
    let new_pane_id = PaneId::Terminal(2);
    let _output = Output::default();

    // Create a vertical split
    tab.vertical_split(new_pane_id, None, client_id, None, None)
        .unwrap();

    tab.handle_pty_bytes(1, Vec::from("Left".as_bytes()))
        .unwrap();
    tab.handle_pty_bytes(2, Vec::from("Right".as_bytes()))
        .unwrap();

    // Click on the edge between panes (without Ctrl)
    let edge_position = Position::new(5, 60);
    let effect = tab
        .handle_mouse_event(&MouseEvent::new_left_press_event(edge_position), client_id)
        .unwrap();

    // Edge detection should start resize even without Ctrl for tiled panes
    assert!(effect.state_changed);
}

#[test]
fn test_ctrl_scroll_up_on_active_tiled_pane_increases_pane_size() {
    let size = Size {
        cols: 120,
        rows: 20,
    };
    let client_id = 1;
    let mut tab = create_new_tab(size, ModeInfo::default());
    let new_pane_id = PaneId::Terminal(2);
    let mut output = Output::default();

    tab.vertical_split(new_pane_id, None, client_id, None, None)
        .unwrap();

    tab.handle_pty_bytes(1, Vec::from("Left pane".as_bytes()))
        .unwrap();
    tab.handle_pty_bytes(2, Vec::from("Right pane".as_bytes()))
        .unwrap();

    tab.render(&mut output, None).unwrap();
    let snapshot_before = take_snapshot(
        output.serialize().unwrap().get(&client_id).unwrap().ansi(),
        size.rows,
        size.cols,
        Palette::default(),
    );

    let active_pane_position = Position::new(5, 70);
    let effect = tab
        .handle_mouse_event(
            &MouseEvent::new_ctrl_scroll_up_event(active_pane_position),
            client_id,
        )
        .unwrap();

    assert!(effect.state_changed);

    let mut output = Output::default();
    tab.render(&mut output, None).unwrap();
    let snapshot_after = take_snapshot(
        output.serialize().unwrap().get(&client_id).unwrap().ansi(),
        size.rows,
        size.cols,
        Palette::default(),
    );

    assert_ne!(snapshot_before, snapshot_after);
    assert_snapshot!(format!("{}", snapshot_after));
}

#[test]
fn test_ctrl_scroll_down_on_active_tiled_pane_decreases_pane_size() {
    let size = Size {
        cols: 120,
        rows: 20,
    };
    let client_id = 1;
    let mut tab = create_new_tab(size, ModeInfo::default());
    let new_pane_id = PaneId::Terminal(2);
    let mut output = Output::default();

    tab.vertical_split(new_pane_id, None, client_id, None, None)
        .unwrap();

    tab.handle_pty_bytes(1, Vec::from("Left pane".as_bytes()))
        .unwrap();
    tab.handle_pty_bytes(2, Vec::from("Right pane".as_bytes()))
        .unwrap();

    tab.render(&mut output, None).unwrap();
    let snapshot_before = take_snapshot(
        output.serialize().unwrap().get(&client_id).unwrap().ansi(),
        size.rows,
        size.cols,
        Palette::default(),
    );

    let active_pane_position = Position::new(5, 70);
    let effect = tab
        .handle_mouse_event(
            &MouseEvent::new_ctrl_scroll_down_event(active_pane_position),
            client_id,
        )
        .unwrap();

    assert!(effect.state_changed);

    let mut output = Output::default();
    tab.render(&mut output, None).unwrap();
    let snapshot_after = take_snapshot(
        output.serialize().unwrap().get(&client_id).unwrap().ansi(),
        size.rows,
        size.cols,
        Palette::default(),
    );

    assert_ne!(snapshot_before, snapshot_after);
    assert_snapshot!(format!("{}", snapshot_after));
}

#[test]
fn test_ctrl_scroll_up_on_inactive_tiled_pane_increases_active_tiled_pane_size() {
    let size = Size {
        cols: 120,
        rows: 20,
    };
    let client_id = 1;
    let mut tab = create_new_tab(size, ModeInfo::default());
    let new_pane_id = PaneId::Terminal(2);
    let mut output = Output::default();

    tab.vertical_split(new_pane_id, None, client_id, None, None)
        .unwrap();

    tab.handle_pty_bytes(1, Vec::from("Left pane".as_bytes()))
        .unwrap();
    tab.handle_pty_bytes(2, Vec::from("Right pane".as_bytes()))
        .unwrap();

    tab.render(&mut output, None).unwrap();
    let snapshot_before = take_snapshot(
        output.serialize().unwrap().get(&client_id).unwrap().ansi(),
        size.rows,
        size.cols,
        Palette::default(),
    );

    let inactive_pane_position = Position::new(5, 10);
    let effect = tab
        .handle_mouse_event(
            &MouseEvent::new_ctrl_scroll_up_event(inactive_pane_position),
            client_id,
        )
        .unwrap();

    assert!(effect.state_changed);

    let mut output = Output::default();
    tab.render(&mut output, None).unwrap();
    let snapshot_after = take_snapshot(
        output.serialize().unwrap().get(&client_id).unwrap().ansi(),
        size.rows,
        size.cols,
        Palette::default(),
    );

    assert_ne!(snapshot_before, snapshot_after);
    assert_snapshot!(format!("{}", snapshot_after));
}

#[test]
fn test_ctrl_scroll_down_on_inactive_tiled_pane_decreases_active_tiled_pane_size() {
    let size = Size {
        cols: 120,
        rows: 20,
    };
    let client_id = 1;
    let mut tab = create_new_tab(size, ModeInfo::default());
    let new_pane_id = PaneId::Terminal(2);
    let mut output = Output::default();

    tab.vertical_split(new_pane_id, None, client_id, None, None)
        .unwrap();

    tab.handle_pty_bytes(1, Vec::from("Left pane".as_bytes()))
        .unwrap();
    tab.handle_pty_bytes(2, Vec::from("Right pane".as_bytes()))
        .unwrap();

    tab.render(&mut output, None).unwrap();
    let snapshot_before = take_snapshot(
        output.serialize().unwrap().get(&client_id).unwrap().ansi(),
        size.rows,
        size.cols,
        Palette::default(),
    );

    let inactive_pane_position = Position::new(5, 10);
    let effect = tab
        .handle_mouse_event(
            &MouseEvent::new_ctrl_scroll_down_event(inactive_pane_position),
            client_id,
        )
        .unwrap();

    assert!(effect.state_changed);

    let mut output = Output::default();
    tab.render(&mut output, None).unwrap();
    let snapshot_after = take_snapshot(
        output.serialize().unwrap().get(&client_id).unwrap().ansi(),
        size.rows,
        size.cols,
        Palette::default(),
    );

    assert_ne!(snapshot_before, snapshot_after);
    assert_snapshot!(format!("{}", snapshot_after));
}

#[test]
fn test_ctrl_scroll_up_does_not_resize_pane_when_mouse_scroll_resize_disabled() {
    let size = Size {
        cols: 120,
        rows: 20,
    };
    let client_id = 1;
    let mut tab = create_new_tab(size, ModeInfo::default());
    let new_pane_id = PaneId::Terminal(2);

    tab.vertical_split(new_pane_id, None, client_id, None, None)
        .unwrap();
    tab.update_mouse_scroll_resize(false);

    let pane_geom_before = tab.get_active_pane(client_id).unwrap().position_and_size();

    let active_pane_position = Position::new(5, 70);
    let effect = tab
        .handle_mouse_event(
            &MouseEvent::new_ctrl_scroll_up_event(active_pane_position),
            client_id,
        )
        .unwrap();

    let pane_geom_after = tab.get_active_pane(client_id).unwrap().position_and_size();

    assert!(!effect.state_changed);
    assert_eq!(pane_geom_before, pane_geom_after);
}

#[test]
fn test_ctrl_scroll_down_does_not_resize_pane_when_mouse_scroll_resize_disabled() {
    let size = Size {
        cols: 120,
        rows: 20,
    };
    let client_id = 1;
    let mut tab = create_new_tab(size, ModeInfo::default());
    let new_pane_id = PaneId::Terminal(2);

    tab.vertical_split(new_pane_id, None, client_id, None, None)
        .unwrap();
    tab.update_mouse_scroll_resize(false);

    let pane_geom_before = tab.get_active_pane(client_id).unwrap().position_and_size();

    let active_pane_position = Position::new(5, 70);
    let effect = tab
        .handle_mouse_event(
            &MouseEvent::new_ctrl_scroll_down_event(active_pane_position),
            client_id,
        )
        .unwrap();

    let pane_geom_after = tab.get_active_pane(client_id).unwrap().position_and_size();

    assert!(!effect.state_changed);
    assert_eq!(pane_geom_before, pane_geom_after);
}

#[test]
fn in_place_pane_with_close_replaced_pane_false_restores_original() {
    // When an in-place pane is closed and close_replaced_pane=false (the default),
    // the pane that was replaced is restored to its original position.
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = 1;
    let mut tab = create_new_tab(size, ModeInfo::default());
    let mut output = Output::default();

    // Create a second tiled pane so closing the in-place pane doesn't leave an empty tab
    tab.new_pane(
        PaneId::Terminal(2),
        None,
        None,
        false,
        false,
        NewPanePlacement::Tiled {
            direction: None,
            borderless: None,
            border_style: None,
        },
        Some(client_id),
        None,
    )
    .unwrap();

    // Write distinguishing content to each pane
    tab.handle_pty_bytes(1, Vec::from("\n\n\nI am pane one".as_bytes()))
        .unwrap();
    tab.handle_pty_bytes(2, Vec::from("\n\n\nI am pane two".as_bytes()))
        .unwrap();

    // Open pane 3 in-place of pane 2 without closing the replaced pane (suppress it)
    tab.new_in_place_pane(
        PaneId::Terminal(3),
        None,
        None,
        Some(PaneId::Terminal(2)),
        false, // close_replaced_pane
        Some(client_id),
        None,
        None,
    )
    .unwrap();
    tab.handle_pty_bytes(3, Vec::from("\n\n\nI am the in-place pane".as_bytes()))
        .unwrap();

    // Close the in-place pane — pane 2 should be restored
    tab.close_pane(PaneId::Terminal(3), false, None);

    tab.render(&mut output, None).unwrap();
    let snapshot = take_snapshot(
        output.serialize().unwrap().get(&client_id).unwrap().ansi(),
        size.rows,
        size.cols,
        Palette::default(),
    );
    // Snapshot shows both pane 1 and the restored pane 2
    assert_snapshot!(snapshot);
}

#[test]
fn in_place_pane_with_close_replaced_pane_true_closes_original() {
    // When an in-place pane is closed and close_replaced_pane=true,
    // the replaced pane is permanently destroyed rather than restored.
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = 1;
    let mut tab = create_new_tab(size, ModeInfo::default());
    let mut output = Output::default();

    // Create a second tiled pane
    tab.new_pane(
        PaneId::Terminal(2),
        None,
        None,
        false,
        false,
        NewPanePlacement::Tiled {
            direction: None,
            borderless: None,
            border_style: None,
        },
        Some(client_id),
        None,
    )
    .unwrap();

    tab.handle_pty_bytes(1, Vec::from("\n\n\nI am pane one".as_bytes()))
        .unwrap();
    tab.handle_pty_bytes(2, Vec::from("\n\n\nI am pane two".as_bytes()))
        .unwrap();

    // Open pane 3 in-place of pane 2, closing the replaced pane permanently
    tab.new_in_place_pane(
        PaneId::Terminal(3),
        None,
        None,
        Some(PaneId::Terminal(2)),
        true, // close_replaced_pane
        Some(client_id),
        None,
        None,
    )
    .unwrap();
    tab.handle_pty_bytes(3, Vec::from("\n\n\nI am the in-place pane".as_bytes()))
        .unwrap();

    // Close the in-place pane — pane 2 should NOT be restored (it was closed)
    tab.close_pane(PaneId::Terminal(3), false, None);

    tab.render(&mut output, None).unwrap();
    let snapshot = take_snapshot(
        output.serialize().unwrap().get(&client_id).unwrap().ansi(),
        size.rows,
        size.cols,
        Palette::default(),
    );
    // Snapshot shows only pane 1 (pane 2 was permanently closed, not restored)
    assert_snapshot!(snapshot);
}

// =====================================================================
// Plugin Highlight Mouse Integration Tests
// =====================================================================

// =====================================================================
// Highlight Layer Priority Integration Tests
// =====================================================================

#[test]
fn focus_follows_mouse_disabled_does_not_change_focus() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = 1;
    let mut tab = create_new_tab(size, ModeInfo::default());
    let new_pane_id = PaneId::Terminal(2);

    tab.vertical_split(new_pane_id, None, client_id, None, None)
        .unwrap();

    // Active pane is pane 2 (right) after split
    assert_eq!(tab.get_active_pane_id(client_id), Some(PaneId::Terminal(2)));

    // focus_follows_mouse is false by default — do NOT enable it

    // Hover over the left pane (pane 1)
    let _effect = tab
        .handle_mouse_event(
            &MouseEvent::new_buttonless_motion(Position::new(10, 30)),
            client_id,
        )
        .unwrap();

    // Focus should remain on pane 2
    assert_eq!(tab.get_active_pane_id(client_id), Some(PaneId::Terminal(2)));
}

#[test]
fn focus_follows_mouse_no_op_on_active_pane() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = 1;
    let mut tab = create_new_tab(size, ModeInfo::default());
    let new_pane_id = PaneId::Terminal(2);

    tab.vertical_split(new_pane_id, None, client_id, None, None)
        .unwrap();

    // Active pane is pane 2 (right)
    assert_eq!(tab.get_active_pane_id(client_id), Some(PaneId::Terminal(2)));

    // Enable focus follows mouse
    tab.update_focus_follows_mouse(true);

    // Hover over the already-active right pane (pane 2) — column 90 is in the right half
    let _effect = tab
        .handle_mouse_event(
            &MouseEvent::new_buttonless_motion(Position::new(10, 90)),
            client_id,
        )
        .unwrap();

    // Focus should remain on pane 2
    assert_eq!(tab.get_active_pane_id(client_id), Some(PaneId::Terminal(2)));
}

#[test]
fn focus_follows_mouse_respects_live_toggle() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = 1;
    let mut tab = create_new_tab(size, ModeInfo::default());
    let new_pane_id = PaneId::Terminal(2);

    tab.vertical_split(new_pane_id, None, client_id, None, None)
        .unwrap();

    // Active pane is pane 2 (right)
    assert_eq!(tab.get_active_pane_id(client_id), Some(PaneId::Terminal(2)));

    // Enable focus follows mouse and hover left — should switch focus
    tab.update_focus_follows_mouse(true);
    tab.handle_mouse_event(
        &MouseEvent::new_buttonless_motion(Position::new(10, 30)),
        client_id,
    )
    .unwrap();
    assert_eq!(tab.get_active_pane_id(client_id), Some(PaneId::Terminal(1)));

    // Disable focus follows mouse (simulating live config reload)
    tab.update_focus_follows_mouse(false);

    // Hover back to the right pane — should NOT switch focus
    tab.handle_mouse_event(
        &MouseEvent::new_buttonless_motion(Position::new(10, 90)),
        client_id,
    )
    .unwrap();

    // Focus should remain on pane 1 (where it was left)
    assert_eq!(tab.get_active_pane_id(client_id), Some(PaneId::Terminal(1)));
}

#[test]
fn mouse_click_through_sends_click_to_newly_focused_tiled_pane() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = 1;

    let mut pty_instruction_bus = MockPtyInstructionBus::new();
    let mut tab = create_new_tab_with_mock_pty_writer(
        size,
        ModeInfo::default(),
        pty_instruction_bus.pty_write_sender(),
    );
    pty_instruction_bus.start();

    let new_pane_id = PaneId::Terminal(2);
    tab.vertical_split(new_pane_id, None, client_id, None, None)
        .unwrap();

    // Active pane is pane 2 (right) after split
    assert_eq!(tab.get_active_pane_id(client_id), Some(PaneId::Terminal(2)));

    // Enable SGR mouse mode on pane 1 (left, inactive)
    let sgr_mouse_mode = String::from("\u{1b}[?1000;1006h");
    tab.handle_pty_bytes(1, sgr_mouse_mode.as_bytes().to_vec())
        .unwrap();

    // Enable click-through
    tab.update_mouse_click_through(true);

    // Click on pane 1 (left half) — column 30 is in the left pane of a 121-col split
    let click_position = Position::new(5, 30);
    let effect = tab
        .handle_mouse_event(&MouseEvent::new_left_press_event(click_position), client_id)
        .unwrap();

    assert!(effect.state_changed);
    assert_eq!(tab.get_active_pane_id(client_id), Some(PaneId::Terminal(1)));

    pty_instruction_bus.exit();

    // Verify the SGR left-click escape sequence was sent to the terminal.
    let output = pty_instruction_bus.clone_output();
    assert!(
        !output.is_empty(),
        "Expected click to be forwarded to terminal"
    );
    // The output should contain an SGR mouse press sequence: \x1b[<0;COL;ROWM
    assert!(
        output[0].starts_with("\u{1b}[<0;"),
        "Expected SGR left-click sequence, got: {:?}",
        output[0]
    );
}

#[test]
fn mouse_click_through_disabled_does_not_send_click_to_focused_pane() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = 1;

    let mut pty_instruction_bus = MockPtyInstructionBus::new();
    let mut tab = create_new_tab_with_mock_pty_writer(
        size,
        ModeInfo::default(),
        pty_instruction_bus.pty_write_sender(),
    );
    pty_instruction_bus.start();

    let new_pane_id = PaneId::Terminal(2);
    tab.vertical_split(new_pane_id, None, client_id, None, None)
        .unwrap();

    // Enable SGR mouse mode on pane 1 (inactive)
    let sgr_mouse_mode = String::from("\u{1b}[?1000;1006h");
    tab.handle_pty_bytes(1, sgr_mouse_mode.as_bytes().to_vec())
        .unwrap();

    // mouse_click_through is false by default — do NOT enable it

    // Click on pane 1
    let effect = tab
        .handle_mouse_event(
            &MouseEvent::new_left_press_event(Position::new(5, 30)),
            client_id,
        )
        .unwrap();

    // Focus changed
    assert!(effect.state_changed);
    assert_eq!(tab.get_active_pane_id(client_id), Some(PaneId::Terminal(1)));

    pty_instruction_bus.exit();

    // No click was forwarded
    let output = pty_instruction_bus.clone_output();
    assert!(
        output.is_empty(),
        "Expected no click forwarded, got: {:?}",
        output
    );
}

#[test]
fn mouse_click_through_does_not_apply_when_focus_follows_mouse_is_enabled() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = 1;

    let mut pty_instruction_bus = MockPtyInstructionBus::new();
    let mut tab = create_new_tab_with_mock_pty_writer(
        size,
        ModeInfo::default(),
        pty_instruction_bus.pty_write_sender(),
    );
    pty_instruction_bus.start();

    let new_pane_id = PaneId::Terminal(2);
    tab.vertical_split(new_pane_id, None, client_id, None, None)
        .unwrap();
    assert_eq!(tab.get_active_pane_id(client_id), Some(PaneId::Terminal(2)));

    // Enable SGR mouse mode on pane 1
    let sgr_mouse_mode = String::from("\u{1b}[?1000;1006h");
    tab.handle_pty_bytes(1, sgr_mouse_mode.as_bytes().to_vec())
        .unwrap();

    // Enable BOTH features
    tab.update_focus_follows_mouse(true);
    tab.update_mouse_click_through(true);

    // Step 1: Hover over pane 1 — this focuses it via focus-follows-mouse
    let hover_position = Position::new(5, 30);
    tab.handle_mouse_event(
        &MouseEvent::new_buttonless_motion(hover_position),
        client_id,
    )
    .unwrap();
    assert_eq!(tab.get_active_pane_id(client_id), Some(PaneId::Terminal(1)));

    // Step 2: Click on pane 1 — now this is a click on the ACTIVE pane
    // It should go through the normal SendToTerminal path
    let click_position = Position::new(5, 30);
    tab.handle_mouse_event(&MouseEvent::new_left_press_event(click_position), client_id)
        .unwrap();

    pty_instruction_bus.exit();

    // Click was sent to terminal via the normal path (not click-through)
    let output = pty_instruction_bus.clone_output();
    assert!(
        !output.is_empty(),
        "Expected click sent to active pane terminal"
    );
}

#[test]
fn mouse_click_through_starts_selection_on_non_mouse_mode_pane() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = 1;
    let mut tab = create_new_tab(size, ModeInfo::default());
    let new_pane_id = PaneId::Terminal(2);

    tab.vertical_split(new_pane_id, None, client_id, None, None)
        .unwrap();
    assert_eq!(tab.get_active_pane_id(client_id), Some(PaneId::Terminal(2)));

    // Pane 1 is NOT in mouse mode — no SGR escape sent

    tab.update_mouse_click_through(true);

    // Click on pane 1
    let effect = tab
        .handle_mouse_event(
            &MouseEvent::new_left_press_event(Position::new(5, 30)),
            client_id,
        )
        .unwrap();

    assert!(effect.state_changed);
    assert_eq!(tab.get_active_pane_id(client_id), Some(PaneId::Terminal(1)));

    // Selection should have started
    assert_eq!(
        tab.selecting_with_mouse_in_pane,
        Some(PaneId::Terminal(1)),
        "Expected text selection to start on the newly focused pane"
    );
}

#[test]
fn mouse_click_through_respects_live_toggle() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = 1;

    let mut pty_instruction_bus = MockPtyInstructionBus::new();
    let mut tab = create_new_tab_with_mock_pty_writer(
        size,
        ModeInfo::default(),
        pty_instruction_bus.pty_write_sender(),
    );
    pty_instruction_bus.start();

    let new_pane_id = PaneId::Terminal(2);
    tab.vertical_split(new_pane_id, None, client_id, None, None)
        .unwrap();

    // Enable SGR mouse mode on pane 1
    let sgr_mouse_mode = String::from("\u{1b}[?1000;1006h");
    tab.handle_pty_bytes(1, sgr_mouse_mode.as_bytes().to_vec())
        .unwrap();

    // mouse_click_through starts disabled

    // Click pane 1 — should only focus, no forwarding
    tab.handle_mouse_event(
        &MouseEvent::new_left_press_event(Position::new(5, 30)),
        client_id,
    )
    .unwrap();
    assert_eq!(tab.get_active_pane_id(client_id), Some(PaneId::Terminal(1)));

    // Click pane 2 to refocus it
    tab.handle_mouse_event(
        &MouseEvent::new_left_press_event(Position::new(5, 90)),
        client_id,
    )
    .unwrap();
    assert_eq!(tab.get_active_pane_id(client_id), Some(PaneId::Terminal(2)));

    // Now enable click-through
    tab.update_mouse_click_through(true);

    // Click pane 1 again — this time the click should be forwarded
    tab.handle_mouse_event(
        &MouseEvent::new_left_press_event(Position::new(5, 30)),
        client_id,
    )
    .unwrap();
    assert_eq!(tab.get_active_pane_id(client_id), Some(PaneId::Terminal(1)));

    pty_instruction_bus.exit();

    // Only the LAST click (after enabling) should have produced terminal output
    let output = pty_instruction_bus.clone_output();
    assert_eq!(
        output.len(),
        1,
        "Expected exactly one forwarded click, got: {:?}",
        output
    );
    assert!(
        output[0].starts_with("\u{1b}[<0;"),
        "Expected SGR left-click sequence, got: {:?}",
        output[0]
    );
}

// ========================================================================
// OSC 99 Desktop Notification Integration Tests
// ========================================================================

#[test]
fn hidden_cursor_still_emits_cup_for_host_terminal_positioning() {
    let size = Size { cols: 80, rows: 24 };
    let client_id = 1;
    let mut tab = create_new_tab(size, ModeInfo::default());

    tab.handle_pty_bytes(1, Vec::from("\u{1b}[10;20H\u{1b}[?25l".as_bytes()))
        .unwrap();

    let mut output = Output::default();
    tab.render(&mut output, None).unwrap();
    let serialized = output.serialize().unwrap();
    let client_output = serialized.get(&client_id).unwrap().ansi();

    assert!(
        client_output.contains("\u{1b}[?25l"),
        "Expected hide-cursor sequence in output"
    );

    assert!(
        client_output.contains("\u{1b}[11;21H"),
        "Expected CUP sequence for hidden cursor positioning, got: {:?}",
        client_output
    );

    assert!(
        !client_output.contains("\u{1b}[?25h"),
        "Show-cursor sequence must not be present when app has hidden the cursor"
    );
}

#[test]
fn host_focus_events_only_reach_panes_that_asked_for_them() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let tty_stdin_bytes = Arc::new(Mutex::new(BTreeMap::new()));
    let os_api = Box::new(FakeInputOutput {
        tty_stdin_bytes: tty_stdin_bytes.clone(),
        ..Default::default()
    });
    let mut tab = create_new_tab_with_os_api(size, ModeInfo::default(), &os_api);
    let pane_id = PaneId::Terminal(1);

    tab.send_host_focus_event_to_pane(pane_id, false);
    assert!(
        tty_stdin_bytes.lock().unwrap().is_empty(),
        "a pane that did not subscribe to focus events receives nothing"
    );

    tab.handle_pty_bytes(1, Vec::from("\u{1b}[?1004h".as_bytes()))
        .unwrap();
    tab.send_host_focus_event_to_pane(pane_id, false);
    tab.send_host_focus_event_to_pane(pane_id, true);

    let written = tty_stdin_bytes
        .lock()
        .unwrap()
        .get(&1)
        .map(|bytes| String::from_utf8_lossy(bytes).to_string());
    assert_eq!(written, Some("\u{1b}[O\u{1b}[I".to_owned()));
}

fn border_style_override(all: LineStyle) -> BorderStyleOverride {
    BorderStyleOverride {
        all: Some(all),
        ..Default::default()
    }
}

fn uniform_border_style(line_style: LineStyle) -> BorderStyle {
    BorderStyle {
        top: line_style,
        right: line_style,
        bottom: line_style,
        left: line_style,
        rounded_corners: false,
    }
}

fn render_tab(tab: &mut Tab, size: Size, client_id: ClientId) -> String {
    let mut output = Output::default();
    tab.render(&mut output, None).unwrap();
    take_snapshot(
        output.serialize().unwrap().get(&client_id).unwrap().ansi(),
        size.rows,
        size.cols,
        Palette::default(),
    )
}

#[test]
fn a_per_pane_border_style_is_drawn_on_the_pane_frame() {
    let size = Size { cols: 40, rows: 10 };
    let client_id = 1;
    let mut tab = create_new_tab(size, ModeInfo::default());
    tab.set_pane_border_style(
        PaneId::Terminal(1),
        border_style_override(LineStyle::Double),
    );
    let snapshot = render_tab(&mut tab, size, client_id);
    assert!(snapshot.contains('╔'), "{}", snapshot);
    assert!(snapshot.contains('║'), "{}", snapshot);
    assert!(snapshot.contains('╝'), "{}", snapshot);
}

#[test]
fn setting_a_border_style_on_an_unknown_pane_reports_failure() {
    let size = Size { cols: 40, rows: 10 };
    let mut tab = create_new_tab(size, ModeInfo::default());
    assert!(tab.set_pane_border_style(
        PaneId::Terminal(1),
        border_style_override(LineStyle::Double)
    ));
    assert!(!tab.set_pane_border_style(
        PaneId::Terminal(99),
        border_style_override(LineStyle::Double)
    ));
}

#[test]
fn an_empty_border_style_override_restores_the_configured_default() {
    let size = Size { cols: 40, rows: 10 };
    let client_id = 1;
    let mut tab = create_new_tab(size, ModeInfo::default());
    tab.set_pane_border_style(
        PaneId::Terminal(1),
        border_style_override(LineStyle::Double),
    );
    assert!(render_tab(&mut tab, size, client_id).contains('╔'));
    tab.set_pane_border_style(PaneId::Terminal(1), BorderStyleOverride::default());
    let snapshot = render_tab(&mut tab, size, client_id);
    assert!(!snapshot.contains('╔'), "{}", snapshot);
    assert!(snapshot.contains('┌'), "{}", snapshot);
}

#[test]
fn reconfiguring_the_global_border_style_repaints_open_panes() {
    let size = Size { cols: 40, rows: 10 };
    let client_id = 1;
    let mut tab = create_new_tab(size, ModeInfo::default());
    assert!(render_tab(&mut tab, size, client_id).contains('┌'));
    let heavy = uniform_border_style(LineStyle::Heavy);
    tab.update_border_styles(heavy);
    let snapshot = render_tab(&mut tab, size, client_id);
    assert!(snapshot.contains('┏'), "{}", snapshot);
    assert!(snapshot.contains('┛'), "{}", snapshot);
}

#[test]
fn a_per_pane_border_style_wins_over_the_global_one() {
    let size = Size { cols: 40, rows: 10 };
    let client_id = 1;
    let mut tab = create_new_tab(size, ModeInfo::default());
    let heavy = uniform_border_style(LineStyle::Heavy);
    tab.update_border_styles(heavy);
    tab.set_pane_border_style(
        PaneId::Terminal(1),
        border_style_override(LineStyle::Double),
    );
    let snapshot = render_tab(&mut tab, size, client_id);
    assert!(snapshot.contains('╔'), "{}", snapshot);
    assert!(!snapshot.contains('┏'), "{}", snapshot);
}

#[test]
fn border_styles_from_a_layout_reach_the_panes() {
    let size = Size { cols: 60, rows: 20 };
    let client_id = 1;
    let layout = r#"
        layout {
            pane border_style="double"
        }
    "#;
    let mut tab = create_new_tab_with_layout(size, ModeInfo::default(), layout);
    let snapshot = render_tab(&mut tab, size, client_id);
    assert!(snapshot.contains('╔'), "{}", snapshot);
}

#[test]
fn matching_neighbours_share_a_styled_grid_line() {
    let size = Size { cols: 60, rows: 10 };
    let client_id = 1;
    let mut tab = create_new_tab(size, ModeInfo::default());
    tab.set_pane_frames(PaneFrameStyle::None);
    tab.vertical_split(PaneId::Terminal(2), None, client_id, None, None)
        .unwrap();
    tab.set_pane_border_style(
        PaneId::Terminal(1),
        border_style_override(LineStyle::Double),
    );
    tab.set_pane_border_style(
        PaneId::Terminal(2),
        border_style_override(LineStyle::Double),
    );
    let snapshot = render_tab(&mut tab, size, client_id);
    assert!(snapshot.contains('║'), "{}", snapshot);
}

#[test]
fn mismatched_neighbours_fall_back_to_the_ambient_grid_line() {
    let size = Size { cols: 60, rows: 10 };
    let client_id = 1;
    let mut tab = create_new_tab(size, ModeInfo::default());
    tab.set_pane_frames(PaneFrameStyle::None);
    tab.vertical_split(PaneId::Terminal(2), None, client_id, None, None)
        .unwrap();
    let double = uniform_border_style(LineStyle::Double);
    tab.update_border_styles(double);
    tab.set_pane_border_style(PaneId::Terminal(2), border_style_override(LineStyle::Heavy));
    let snapshot = render_tab(&mut tab, size, client_id);
    assert!(snapshot.contains('║'), "{}", snapshot);
    assert!(!snapshot.contains('┃'), "{}", snapshot);
    assert!(!snapshot.contains('│'), "{}", snapshot);
}

#[test]
fn mismatched_neighbours_fall_back_to_single_when_the_ambient_style_is_mixed() {
    let size = Size { cols: 60, rows: 10 };
    let client_id = 1;
    let mut tab = create_new_tab(size, ModeInfo::default());
    tab.set_pane_frames(PaneFrameStyle::None);
    tab.vertical_split(PaneId::Terminal(2), None, client_id, None, None)
        .unwrap();
    let mixed = BorderStyle {
        top: LineStyle::Double,
        ..Default::default()
    };
    tab.update_border_styles(mixed);
    tab.set_pane_border_style(PaneId::Terminal(2), border_style_override(LineStyle::Heavy));
    let snapshot = render_tab(&mut tab, size, client_id);
    assert!(snapshot.contains('│'), "{}", snapshot);
}

fn center_of_pane(tab: &Tab, pane_id: PaneId) -> Position {
    let pane = tab.get_pane_with_id(pane_id).unwrap();
    Position::new(
        (pane.y() + pane.rows() / 2) as i32,
        (pane.x() + pane.cols() / 2) as u16,
    )
}

#[test]
fn mouse_events_work_again_when_the_selecting_pane_is_gone() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = 1;
    let mut tab = create_new_tab(size, ModeInfo::default());
    tab.selecting_with_mouse_in_pane = Some(PaneId::Terminal(99));
    let terminal_point = center_of_pane(&tab, PaneId::Terminal(1));
    tab.handle_mouse_event(&MouseEvent::new_left_press_event(terminal_point), client_id)
        .unwrap();
    assert_eq!(tab.selecting_with_mouse_in_pane, Some(PaneId::Terminal(1)));
    tab.handle_mouse_event(
        &MouseEvent::new_left_release_event(terminal_point),
        client_id,
    )
    .unwrap();
    assert!(tab.selecting_with_mouse_in_pane.is_none());
}

#[test]
fn a_shift_click_selection_in_a_pane_with_mouse_reporting_ends_on_release() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = 1;
    let mut pty_instruction_bus = MockPtyInstructionBus::new();
    let mut tab = create_new_tab_with_mock_pty_writer(
        size,
        ModeInfo::default(),
        pty_instruction_bus.pty_write_sender(),
    );
    pty_instruction_bus.start();
    tab.handle_pty_bytes(1, Vec::from("\u{1b}[?1002h\u{1b}[?1006h".as_bytes()))
        .unwrap();
    let position = Position::new(5, 10);
    let mut shift_press = MouseEvent::new_left_press_event(position);
    shift_press.shift = true;
    let mut shift_release = MouseEvent::new_left_release_event(position);
    shift_release.shift = true;
    tab.handle_mouse_event(&shift_press, client_id).unwrap();
    assert_eq!(tab.selecting_with_mouse_in_pane, Some(PaneId::Terminal(1)));
    tab.handle_mouse_event(&shift_release, client_id).unwrap();
    assert!(
        tab.selecting_with_mouse_in_pane.is_none(),
        "releasing the button ends the selection"
    );
    tab.handle_mouse_event(&MouseEvent::new_left_press_event(position), client_id)
        .unwrap();
    tab.handle_mouse_event(&MouseEvent::new_left_release_event(position), client_id)
        .unwrap();
    pty_instruction_bus.exit();
    assert_eq!(
        pty_instruction_bus.clone_output(),
        vec!["\u{1b}[<0;10;5M".to_string(), "\u{1b}[<0;10;5m".to_string()],
        "the program gets the later plain click, and no release for the shift-click it never saw"
    );
}

fn mousebinds_from(text: &str) -> Arc<zellij_utils::input::mousebinds::Mousebinds> {
    let config = zellij_utils::input::config::Config::from_kdl(
        text,
        Some(zellij_utils::input::config::Config::from_default_assets().unwrap()),
    )
    .unwrap();
    config.mousebinds.clone()
}

fn click_with(
    tab: &mut Tab,
    event: MouseEvent,
    client_id: ClientId,
    mousebinds: &Arc<zellij_utils::input::mousebinds::Mousebinds>,
) -> super::MouseEffect {
    tab.handle_mouse_event_with_passthrough(&event, client_id, None, mousebinds.clone())
        .unwrap()
}

fn tab_with_two_tiled_panes(size: Size, client_id: ClientId) -> Tab {
    let mut tab = create_new_tab(size, ModeInfo::default());
    tab.vertical_split(PaneId::Terminal(2), None, client_id, None, None)
        .unwrap();
    let mut output = Output::default();
    tab.render(&mut output, None).unwrap();
    tab
}

#[test]
fn double_click_on_a_tiled_pane_frame_toggles_fullscreen() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = 1;
    let mut tab = tab_with_two_tiled_panes(size, client_id);
    let frame_position = Position::new(5, 60);
    for _ in 0..2 {
        tab.handle_mouse_event(&MouseEvent::new_left_press_event(frame_position), client_id)
            .unwrap();
        tab.handle_mouse_event(
            &MouseEvent::new_left_release_event(frame_position),
            client_id,
        )
        .unwrap();
    }
    assert!(tab.is_fullscreen_active());
    assert_eq!(
        tab.tiled_panes.fullscreen_pane_id(),
        Some(PaneId::Terminal(1))
    );
}

#[test]
fn clicks_far_apart_are_not_counted_as_a_double_click() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = 1;
    let mut tab = tab_with_two_tiled_panes(size, client_id);
    for position in [Position::new(5, 60), Position::new(6, 60)] {
        tab.handle_mouse_event(&MouseEvent::new_left_press_event(position), client_id)
            .unwrap();
        tab.handle_mouse_event(&MouseEvent::new_left_release_event(position), client_id)
            .unwrap();
    }
    assert!(!tab.is_fullscreen_active());
}

#[test]
fn a_rebound_ctrl_click_runs_its_new_behaviour() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = 1;
    let mut tab = tab_with_two_tiled_panes(size, client_id);
    let mousebinds = mousebinds_from(
        "mousebinds {\n    shared {\n        bind \"Ctrl Left\" on=\"content\" { ToggleFullscreen; }\n    }\n}\n",
    );
    click_with(
        &mut tab,
        MouseEvent::new_left_press_with_ctrl_event(Position::new(5, 70)),
        client_id,
        &mousebinds,
    );
    assert_eq!(
        tab.tiled_panes.fullscreen_pane_id(),
        Some(PaneId::Terminal(2))
    );
}

#[test]
fn an_ignored_scroll_leaves_the_pane_where_it_was() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = 1;
    let mut tab = create_new_tab(size, ModeInfo::default());
    for i in 0..60 {
        tab.handle_pty_bytes(1, format!("line {}\n\r", i).into_bytes())
            .unwrap();
    }
    let mousebinds = mousebinds_from(
        "mousebinds {\n    shared {\n        bind \"ScrollUp\" { Ignore; }\n    }\n}\n",
    );
    click_with(
        &mut tab,
        MouseEvent::new_scroll_up_event(Position::new(5, 10)),
        client_id,
        &mousebinds,
    );
    assert!(!tab.get_active_pane(client_id).unwrap().is_scrolled());
    tab.handle_mouse_event(
        &MouseEvent::new_scroll_up_event(Position::new(5, 10)),
        client_id,
    )
    .unwrap();
    assert!(tab.get_active_pane(client_id).unwrap().is_scrolled());
}

#[test]
fn an_action_binding_runs_once_per_press() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = 1;
    let mut tab = create_new_tab(size, ModeInfo::default());
    let mousebinds = mousebinds_from(
        "mousebinds {\n    shared {\n        bind \"Middle\" { GoToNextTab; }\n    }\n}\n",
    );
    let position = Position::new(5, 10);
    let press = click_with(
        &mut tab,
        MouseEvent::new_middle_press_event(position),
        client_id,
        &mousebinds,
    );
    assert_eq!(
        press.run_actions,
        Some(vec![zellij_utils::input::actions::Action::GoToNextTab])
    );
    let motion = click_with(
        &mut tab,
        MouseEvent::new_middle_motion_event(position),
        client_id,
        &mousebinds,
    );
    assert_eq!(motion.run_actions, None);
    let release = click_with(
        &mut tab,
        MouseEvent::new_middle_release_event(position),
        client_id,
        &mousebinds,
    );
    assert_eq!(release.run_actions, None);
}

#[test]
fn cleared_mouse_bindings_pass_everything_to_the_app() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = 1;
    let mut pty_instruction_bus = MockPtyInstructionBus::new();
    let mut tab = create_new_tab_with_mock_pty_writer(
        size,
        ModeInfo::default(),
        pty_instruction_bus.pty_write_sender(),
    );
    pty_instruction_bus.start();
    tab.handle_pty_bytes(1, Vec::from("\u{1b}[?1002h\u{1b}[?1006h".as_bytes()))
        .unwrap();
    let mousebinds = mousebinds_from("mousebinds clear-defaults=true {\n}\n");
    let position = Position::new(5, 10);
    click_with(
        &mut tab,
        MouseEvent::new_left_press_with_alt_event(position),
        client_id,
        &mousebinds,
    );
    click_with(
        &mut tab,
        MouseEvent::new_left_release_event(position),
        client_id,
        &mousebinds,
    );
    click_with(
        &mut tab,
        MouseEvent::new_scroll_up_event(position),
        client_id,
        &mousebinds,
    );
    pty_instruction_bus.exit();
    assert_eq!(
        pty_instruction_bus.clone_output(),
        vec![
            "\u{1b}[<8;10;5M".to_string(),
            "\u{1b}[<0;10;5m".to_string(),
            "\u{1b}[<64;10;5M".to_string(),
        ]
    );
}

#[test]
fn passed_wheel_events_become_arrow_keys_in_a_full_screen_app_without_mouse_reporting() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = 1;
    let mut pty_instruction_bus = MockPtyInstructionBus::new();
    let mut tab = create_new_tab_with_mock_pty_writer(
        size,
        ModeInfo::default(),
        pty_instruction_bus.pty_write_sender(),
    );
    pty_instruction_bus.start();
    tab.handle_pty_bytes(1, Vec::from("\u{1b}[?1049h".as_bytes()))
        .unwrap();
    let mousebinds = mousebinds_from(
        "mousebinds {\n    shared {\n        bind \"ScrollDown\" { PassToApp; }\n    }\n}\n",
    );
    click_with(
        &mut tab,
        MouseEvent::new_scroll_down_event(Position::new(5, 10)),
        client_id,
        &mousebinds,
    );
    pty_instruction_bus.exit();
    assert_eq!(
        pty_instruction_bus.clone_output(),
        vec!["\u{1b}[B".to_string(); 3]
    );
}

#[test]
fn a_press_passed_to_the_app_keeps_its_drag_and_release_with_the_app() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = 1;
    let mut pty_instruction_bus = MockPtyInstructionBus::new();
    let mut tab = create_new_tab_with_mock_pty_writer(
        size,
        ModeInfo::default(),
        pty_instruction_bus.pty_write_sender(),
    );
    pty_instruction_bus.start();
    tab.handle_pty_bytes(1, Vec::from("\u{1b}[?1002h\u{1b}[?1006h".as_bytes()))
        .unwrap();
    let mousebinds = mousebinds_from(
        "mousebinds {\n    shared {\n        bind \"Ctrl Left\" on=\"content\" { PassToApp; }\n    }\n}\n",
    );
    click_with(
        &mut tab,
        MouseEvent::new_left_press_with_ctrl_event(Position::new(5, 10)),
        client_id,
        &mousebinds,
    );
    click_with(
        &mut tab,
        MouseEvent::new_left_motion_with_ctrl_event(Position::new(6, 12)),
        client_id,
        &mousebinds,
    );
    click_with(
        &mut tab,
        MouseEvent::new_left_release_with_ctrl_event(Position::new(6, 12)),
        client_id,
        &mousebinds,
    );
    pty_instruction_bus.exit();
    assert_eq!(pty_instruction_bus.clone_output().len(), 3);
}

#[test]
fn a_program_with_mouse_reporting_gets_both_raw_clicks_of_a_double_click() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = 1;
    let mut pty_instruction_bus = MockPtyInstructionBus::new();
    let mut tab = create_new_tab_with_mock_pty_writer(
        size,
        ModeInfo::default(),
        pty_instruction_bus.pty_write_sender(),
    );
    pty_instruction_bus.start();
    tab.handle_pty_bytes(1, Vec::from("\u{1b}[?1000h\u{1b}[?1006h".as_bytes()))
        .unwrap();
    let position = Position::new(5, 10);
    for _ in 0..2 {
        tab.handle_mouse_event(&MouseEvent::new_left_press_event(position), client_id)
            .unwrap();
        tab.handle_mouse_event(&MouseEvent::new_left_release_event(position), client_id)
            .unwrap();
    }
    pty_instruction_bus.exit();
    assert_eq!(
        pty_instruction_bus.clone_output(),
        vec![
            "\u{1b}[<0;10;5M".to_string(),
            "\u{1b}[<0;10;5m".to_string(),
            "\u{1b}[<0;10;5M".to_string(),
            "\u{1b}[<0;10;5m".to_string(),
        ]
    );
    assert!(!tab.is_fullscreen_active());
}

#[test]
fn double_and_triple_clicks_select_a_word_and_a_line_through_the_default_bindings() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = 1;
    let mut tab = create_new_tab(size, ModeInfo::default());
    tab.handle_pty_bytes(1, Vec::from("first second third".as_bytes()))
        .unwrap();
    let position = Position::new(1, 9);
    let click = |tab: &mut Tab| {
        tab.handle_mouse_event(&MouseEvent::new_left_press_event(position), client_id)
            .unwrap();
        tab.handle_mouse_event(&MouseEvent::new_left_release_event(position), client_id)
            .unwrap();
    };
    let selected = |tab: &Tab| {
        tab.get_active_pane(client_id)
            .unwrap()
            .get_selected_text(client_id)
    };
    click(&mut tab);
    click(&mut tab);
    assert_eq!(selected(&tab), Some("second".to_owned()));
    click(&mut tab);
    assert_eq!(selected(&tab), Some("first second third".to_owned()));
}

#[test]
fn scrolling_with_app_first_off_scrolls_zellij_even_when_the_program_wants_the_mouse() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = 1;
    let mut pty_instruction_bus = MockPtyInstructionBus::new();
    let mut tab = create_new_tab_with_mock_pty_writer(
        size,
        ModeInfo::default(),
        pty_instruction_bus.pty_write_sender(),
    );
    pty_instruction_bus.start();
    for i in 0..60 {
        tab.handle_pty_bytes(1, format!("line {}\n\r", i).into_bytes())
            .unwrap();
    }
    tab.handle_pty_bytes(1, Vec::from("\u{1b}[?1000h\u{1b}[?1006h".as_bytes()))
        .unwrap();
    let mousebinds = mousebinds_from(
        "mousebinds {\n    shared {\n        bind \"ScrollUp\" app_first=false { Scroll 3; }\n    }\n}\n",
    );
    click_with(
        &mut tab,
        MouseEvent::new_scroll_up_event(Position::new(5, 10)),
        client_id,
        &mousebinds,
    );
    pty_instruction_bus.exit();
    assert!(pty_instruction_bus.clone_output().is_empty());
    assert!(tab.get_active_pane(client_id).unwrap().is_scrolled());
}

fn three_pane_tab_for_junction_drag() -> (
    Tab,
    zellij_utils::pane_size::PaneGeom,
    zellij_utils::pane_size::PaneGeom,
) {
    let size = Size {
        cols: 120,
        rows: 20,
    };
    let client_id = 1;
    let mut tab = create_new_tab(size, ModeInfo::default());
    tab.vertical_split(PaneId::Terminal(2), None, client_id, None, None)
        .unwrap();
    tab.horizontal_split(PaneId::Terminal(3), None, client_id, None, None)
        .unwrap();
    let left = tab
        .get_pane_with_id(PaneId::Terminal(1))
        .unwrap()
        .position_and_size();
    let right_top = tab
        .get_pane_with_id(PaneId::Terminal(2))
        .unwrap()
        .position_and_size();
    (tab, left, right_top)
}

fn drag_from(tab: &mut Tab, start: Position, end: Position) {
    let client_id = 1;
    tab.handle_mouse_event(&MouseEvent::new_left_press_event(start), client_id)
        .unwrap();
    tab.handle_mouse_event(&MouseEvent::new_left_motion_event(end), client_id)
        .unwrap();
    tab.handle_mouse_event(&MouseEvent::new_left_release_event(end), client_id)
        .unwrap();
}

fn assert_both_dividers_moved(
    tab: &Tab,
    left_before: zellij_utils::pane_size::PaneGeom,
    right_top_before: zellij_utils::pane_size::PaneGeom,
) {
    let left_after = tab
        .get_pane_with_id(PaneId::Terminal(1))
        .unwrap()
        .position_and_size();
    let right_top_after = tab
        .get_pane_with_id(PaneId::Terminal(2))
        .unwrap()
        .position_and_size();
    assert!(
        left_after.cols.as_usize() > left_before.cols.as_usize(),
        "the vertical divider should follow the drag: before {:?}, after {:?}",
        left_before,
        left_after
    );
    assert!(
        right_top_after.rows.as_usize() > right_top_before.rows.as_usize(),
        "the horizontal divider should follow the drag: before {:?}, after {:?}",
        right_top_before,
        right_top_after
    );
}

#[test]
fn dragging_the_junction_of_two_dividers_moves_both() {
    let (mut tab, left, right_top) = three_pane_tab_for_junction_drag();
    let junction_line = (right_top.y + right_top.rows.as_usize() - 1) as i32;
    let junction_column = (left.x + left.cols.as_usize() - 1) as u16;
    drag_from(
        &mut tab,
        Position::new(junction_line, junction_column),
        Position::new(junction_line + 2, junction_column + 3),
    );
    assert_both_dividers_moved(&tab, left, right_top);
}

#[test]
fn dragging_next_to_the_junction_of_two_dividers_moves_both() {
    let (mut tab, left, right_top) = three_pane_tab_for_junction_drag();
    let junction_line = (right_top.y + right_top.rows.as_usize() - 1) as i32;
    let next_to_junction_column = right_top.x as u16;
    drag_from(
        &mut tab,
        Position::new(junction_line, next_to_junction_column),
        Position::new(junction_line + 2, next_to_junction_column + 3),
    );
    assert_both_dividers_moved(&tab, left, right_top);
}

#[test]
fn leaving_a_tab_forgets_the_last_click_so_returning_cannot_double_click() {
    let size = Size {
        cols: 120,
        rows: 20,
    };
    let client_id = 1;
    let mut tab = create_new_tab(size, ModeInfo::default());
    let position = Position::new(5, 10);
    tab.handle_mouse_event(&MouseEvent::new_left_press_event(position), client_id)
        .unwrap();
    tab.handle_mouse_event(&MouseEvent::new_left_release_event(position), client_id)
        .unwrap();
    assert!(tab.mouse_click_tracker.contains_key(&client_id));

    let drained = tab.drain_connected_clients(Some(vec![client_id]));
    assert!(!tab.mouse_click_tracker.contains_key(&client_id));
    tab.add_multiple_clients(drained).unwrap();
    assert!(!tab.mouse_click_tracker.contains_key(&client_id));
}
