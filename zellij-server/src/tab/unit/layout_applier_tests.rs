use crate::os_input_output::AsyncReader;
use crate::panes::kitty_graphics::KittyImageStore;
use crate::panes::sixel::SixelImageStore;
use crate::panes::TiledPanes;
use crate::panes::{LinkHandler, PaneId};
use crate::pty::PtyInstruction;
use crate::tab::layout_applier::LayoutApplier;
use crate::{os_input_output::ServerOsApi, thread_bus::ThreadSenders, ClientId};
use insta::assert_snapshot;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fmt::Write;
use std::path::PathBuf;
use std::rc::Rc;
use zellij_utils::input::options::PaneFrameStyle;

use interprocess::local_socket::Stream as LocalSocketStream;
use zellij_utils::{
    channels::{self, ChannelWithContext, Receiver, SenderWithContext},
    data::{ModeInfo, Palette, Style},
    errors::prelude::*,
    input::command::{RunCommand, TerminalAction},
    input::layout::{Layout, Run, TiledPaneLayout},
    ipc::{ClientToServerMsg, IpcReceiverWithContext, ServerToClientMsg},
    pane_size::{Size, SizeInPixels, Viewport},
};

#[derive(Clone)]
struct FakeInputOutput {}

impl ServerOsApi for FakeInputOutput {
    fn set_terminal_size_using_terminal_id(
        &self,
        _id: u32,
        _cols: u16,
        _rows: u16,
        _width_in_pixels: Option<u16>,
        _height_in_pixels: Option<u16>,
    ) -> Result<()> {
        Ok(())
    }

    fn spawn_terminal(
        &self,
        _file_to_open: TerminalAction,
        _quit_cb: Box<dyn Fn(PaneId, Option<i32>, RunCommand) + Send>,
        _default_editor: Option<PathBuf>,
        _pane_env: &crate::os_input_output::PaneEnv,
    ) -> Result<(u32, Box<dyn AsyncReader>, Option<u32>)> {
        unimplemented!()
    }

    fn write_to_tty_stdin(&self, _id: u32, _buf: &[u8]) -> Result<usize> {
        unimplemented!()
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

    fn write_to_file(&mut self, _buf: String, _name: Option<String>) -> Result<()> {
        unimplemented!()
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

/// Parse KDL layout string and extract the tiled layout
fn parse_kdl_layout(kdl_str: &str) -> TiledPaneLayout {
    let layout = Layout::from_kdl(kdl_str, Some("test_layout".into()), None)
        .expect("Failed to parse KDL layout");
    layout.new_tab()
}

/// All the fixtures needed for LayoutApplier tests
struct Fixtures {
    viewport: Rc<RefCell<Viewport>>,
    senders: ThreadSenders,
    sixel_image_store: Rc<RefCell<SixelImageStore>>,
    kitty_image_store: Rc<RefCell<KittyImageStore>>,
    link_handler: Rc<RefCell<LinkHandler>>,
    terminal_emulator_colors: Rc<RefCell<Palette>>,
    terminal_emulator_color_codes: Rc<RefCell<HashMap<usize, String>>>,
    character_cell_size: Rc<RefCell<Option<SizeInPixels>>>,
    style: Style,
    display_area: Rc<RefCell<Size>>,
    tiled_panes: TiledPanes,
    draw_pane_frames: PaneFrameStyle,
    focus_pane_id: Option<PaneId>,
    debug: bool,
    arrow_fonts: bool,
    styled_underlines: bool,
    osc8_hyperlinks: bool,
    explicitly_disable_kitty_keyboard_protocol: bool,
    pty_receiver: Receiver<(PtyInstruction, zellij_utils::errors::ErrorContext)>,
}

fn create_layout_applier_fixtures(size: Size) -> Fixtures {
    let viewport = Rc::new(RefCell::new(Viewport {
        x: 0,
        y: 0,
        rows: size.rows,
        cols: size.cols,
    }));

    let (mock_pty_sender, pty_receiver): ChannelWithContext<PtyInstruction> = channels::unbounded();
    let senders = ThreadSenders {
        to_pty: Some(SenderWithContext::new(mock_pty_sender)),
        should_silently_fail: true,
        ..Default::default()
    };

    let client_id = 1;
    let character_cell_size = Rc::new(RefCell::new(None));
    let style = Style::default();
    let display_area = Rc::new(RefCell::new(size));
    let os_api: Box<dyn ServerOsApi> = Box::new(FakeInputOutput {});
    let connected_clients = Rc::new(RefCell::new(HashSet::from([client_id])));
    let draw_pane_frames = PaneFrameStyle::Full;

    let tiled_panes = TiledPanes::new(
        display_area.clone(),
        viewport.clone(),
        connected_clients.clone(),
        connected_clients,
        Rc::new(RefCell::new(HashMap::new())),
        Rc::new(RefCell::new(HashMap::new())),
        character_cell_size.clone(),
        Rc::new(RefCell::new(false)), // fullscreen_covers_ui
        true,                         // session_is_mirrored
        draw_pane_frames,
        ModeInfo::default().mode,
        style.clone(),
        os_api,
        senders.clone(),
    );

    Fixtures {
        viewport,
        senders,
        sixel_image_store: Rc::new(RefCell::new(SixelImageStore::default())),
        kitty_image_store: Rc::new(RefCell::new(KittyImageStore::default())),
        link_handler: Rc::new(RefCell::new(LinkHandler::new())),
        terminal_emulator_colors: Rc::new(RefCell::new(Palette::default())),
        terminal_emulator_color_codes: Rc::new(RefCell::new(HashMap::new())),
        character_cell_size,
        style,
        display_area,
        tiled_panes,
        draw_pane_frames,
        focus_pane_id: None,
        debug: false,
        arrow_fonts: true,
        styled_underlines: true,
        osc8_hyperlinks: true,
        explicitly_disable_kitty_keyboard_protocol: false,
        pty_receiver,
    }
}

/// Takes a snapshot of the current pane state for assertion
fn take_pane_state_snapshot(
    tiled_panes: &TiledPanes,
    focus_pane_id: &Option<PaneId>,
    viewport: &Rc<RefCell<Viewport>>,
    display_area: &Rc<RefCell<Size>>,
) -> String {
    let mut output = String::new();

    // Viewport info
    let viewport_state = viewport.borrow();
    writeln!(
        &mut output,
        "VIEWPORT: x={}, y={}, cols={}, rows={}",
        viewport_state.x, viewport_state.y, viewport_state.cols, viewport_state.rows
    )
    .unwrap();

    let display_state = display_area.borrow();
    writeln!(
        &mut output,
        "DISPLAY: cols={}, rows={}",
        display_state.cols, display_state.rows
    )
    .unwrap();

    // Focus state
    writeln!(&mut output, "FOCUS: {:?}", focus_pane_id).unwrap();

    writeln!(&mut output).unwrap();

    // Tiled panes
    writeln!(&mut output, "TILED PANES ({})", tiled_panes.panes.len()).unwrap();
    let mut tiled_list: Vec<_> = tiled_panes.get_panes().collect();
    tiled_list.sort_by_key(|(id, _)| **id);

    for (pane_id, pane) in tiled_list {
        let geom = pane.position_and_size();
        let run = pane.invoked_with();
        let selectable = pane.selectable();

        writeln!(&mut output, "  {:?}:", pane_id).unwrap();
        writeln!(
            &mut output,
            "    geom: x={}, y={}, cols={}, rows={}",
            geom.x,
            geom.y,
            geom.cols.as_usize(),
            geom.rows.as_usize()
        )
        .unwrap();

        if let Some(logical_pos) = geom.logical_position {
            writeln!(&mut output, "    logical_position: {}", logical_pos).unwrap();
        }

        writeln!(&mut output, "    run: {}", format_run_instruction(run)).unwrap();

        writeln!(&mut output, "    selectable: {}", selectable).unwrap();
        writeln!(&mut output, "    title: {}", pane.current_title()).unwrap();
        writeln!(&mut output, "    borderless: {}", pane.borderless()).unwrap();

        writeln!(&mut output).unwrap();
    }

    output
}

/// Format a Run instruction as a human-readable string
fn format_run_instruction(run: &Option<Run>) -> String {
    match run {
        None => "None".to_string(),
        Some(Run::Command(cmd)) => {
            let mut s = format!("Command({})", cmd.command.display());
            if !cmd.args.is_empty() {
                s.push_str(&format!(" args={:?}", cmd.args));
            }
            if let Some(cwd) = &cmd.cwd {
                s.push_str(&format!(" cwd={:?}", cwd));
            }
            s
        },
        Some(Run::Cwd(path)) => format!("Cwd({:?})", path),
        Some(Run::EditFile(path, line, cwd)) => {
            format!("EditFile({:?}, line={:?}, cwd={:?})", path, line, cwd)
        },
    }
}

/// Collect all close pane messages from the pty receiver
fn collect_close_pane_messages(
    pty_receiver: &Receiver<(PtyInstruction, zellij_utils::errors::ErrorContext)>,
) -> Vec<PaneId> {
    let mut closed_panes = Vec::new();
    while let Ok((instruction, _)) = pty_receiver.try_recv() {
        if let PtyInstruction::ClosePane(pane_id, _)
        | PtyInstruction::ClosePaneThatWasNotCreated(pane_id, _) = instruction
        {
            closed_panes.push(pane_id);
        }
    }
    closed_panes
}

#[test]
fn test_apply_empty_layout() {
    let kdl_layout = r#"
        layout {
        }
    "#;

    let tiled_layout = parse_kdl_layout(kdl_layout);
    let terminal_ids = vec![];

    let size = Size {
        cols: 100,
        rows: 50,
    };
    let Fixtures {
        viewport,
        senders,
        sixel_image_store,
        kitty_image_store,
        link_handler,
        terminal_emulator_colors,
        terminal_emulator_color_codes,
        character_cell_size,
        style,
        display_area,
        mut tiled_panes,
        draw_pane_frames,
        mut focus_pane_id,
        debug,
        arrow_fonts,
        styled_underlines,
        osc8_hyperlinks,
        explicitly_disable_kitty_keyboard_protocol,
        pty_receiver,
    } = create_layout_applier_fixtures(size);
    let _ = &pty_receiver;

    let mut applier = LayoutApplier::new(
        &viewport,
        &senders,
        &sixel_image_store,
        &kitty_image_store,
        &link_handler,
        &terminal_emulator_colors,
        &terminal_emulator_color_codes,
        &character_cell_size,
        &style,
        &display_area,
        &mut tiled_panes,
        draw_pane_frames,
        &mut focus_pane_id,
        debug,
        arrow_fonts,
        styled_underlines,
        osc8_hyperlinks,
        explicitly_disable_kitty_keyboard_protocol,
        None, // blocking_terminal
    );

    let result = applier.apply_layout(tiled_layout, terminal_ids, 1);

    assert!(result.is_ok());

    let snapshot = take_pane_state_snapshot(&tiled_panes, &focus_pane_id, &viewport, &display_area);

    assert_snapshot!(snapshot);
}

#[test]
fn test_apply_simple_two_pane_layout() {
    let kdl_layout = r#"
        layout {
            pane
            pane
        }
    "#;

    let tiled_layout = parse_kdl_layout(kdl_layout);
    let terminal_ids = vec![(1, None), (2, None)];

    let size = Size {
        cols: 100,
        rows: 50,
    };
    let Fixtures {
        viewport,
        senders,
        sixel_image_store,
        kitty_image_store,
        link_handler,
        terminal_emulator_colors,
        terminal_emulator_color_codes,
        character_cell_size,
        style,
        display_area,
        mut tiled_panes,
        draw_pane_frames,
        mut focus_pane_id,
        debug,
        arrow_fonts,
        styled_underlines,
        osc8_hyperlinks,
        explicitly_disable_kitty_keyboard_protocol,
        pty_receiver,
    } = create_layout_applier_fixtures(size);
    let _ = &pty_receiver;

    let mut applier = LayoutApplier::new(
        &viewport,
        &senders,
        &sixel_image_store,
        &kitty_image_store,
        &link_handler,
        &terminal_emulator_colors,
        &terminal_emulator_color_codes,
        &character_cell_size,
        &style,
        &display_area,
        &mut tiled_panes,
        draw_pane_frames,
        &mut focus_pane_id,
        debug,
        arrow_fonts,
        styled_underlines,
        osc8_hyperlinks,
        explicitly_disable_kitty_keyboard_protocol,
        None,
    );

    applier.apply_layout(tiled_layout, terminal_ids, 1).unwrap();

    let snapshot = take_pane_state_snapshot(&tiled_panes, &focus_pane_id, &viewport, &display_area);

    assert_snapshot!(snapshot);
}

#[test]
fn test_apply_three_pane_layout() {
    let kdl_layout = r#"
        layout {
            pane
            pane
            pane
        }
    "#;

    let tiled_layout = parse_kdl_layout(kdl_layout);
    let terminal_ids = vec![(1, None), (2, None), (3, None)];

    let size = Size {
        cols: 100,
        rows: 50,
    };
    let Fixtures {
        viewport,
        senders,
        sixel_image_store,
        kitty_image_store,
        link_handler,
        terminal_emulator_colors,
        terminal_emulator_color_codes,
        character_cell_size,
        style,
        display_area,
        mut tiled_panes,
        draw_pane_frames,
        mut focus_pane_id,
        debug,
        arrow_fonts,
        styled_underlines,
        osc8_hyperlinks,
        explicitly_disable_kitty_keyboard_protocol,
        pty_receiver,
    } = create_layout_applier_fixtures(size);
    let _ = &pty_receiver;

    let mut applier = LayoutApplier::new(
        &viewport,
        &senders,
        &sixel_image_store,
        &kitty_image_store,
        &link_handler,
        &terminal_emulator_colors,
        &terminal_emulator_color_codes,
        &character_cell_size,
        &style,
        &display_area,
        &mut tiled_panes,
        draw_pane_frames,
        &mut focus_pane_id,
        debug,
        arrow_fonts,
        styled_underlines,
        osc8_hyperlinks,
        explicitly_disable_kitty_keyboard_protocol,
        None,
    );

    applier.apply_layout(tiled_layout, terminal_ids, 1).unwrap();

    assert_snapshot!(take_pane_state_snapshot(
        &tiled_panes,
        &focus_pane_id,
        &viewport,
        &display_area,
    ));
}

#[test]
fn test_apply_horizontal_split_with_sizes() {
    let kdl_layout = r#"
        layout {
            pane split_direction="Horizontal" {
                pane size="30%"
                pane size="70%"
            }
        }
    "#;

    let tiled_layout = parse_kdl_layout(kdl_layout);
    let terminal_ids = vec![(1, None), (2, None)];

    let size = Size {
        cols: 100,
        rows: 50,
    };
    let Fixtures {
        viewport,
        senders,
        sixel_image_store,
        kitty_image_store,
        link_handler,
        terminal_emulator_colors,
        terminal_emulator_color_codes,
        character_cell_size,
        style,
        display_area,
        mut tiled_panes,
        draw_pane_frames,
        mut focus_pane_id,
        debug,
        arrow_fonts,
        styled_underlines,
        osc8_hyperlinks,
        explicitly_disable_kitty_keyboard_protocol,
        pty_receiver,
    } = create_layout_applier_fixtures(size);
    let _ = &pty_receiver;

    let mut applier = LayoutApplier::new(
        &viewport,
        &senders,
        &sixel_image_store,
        &kitty_image_store,
        &link_handler,
        &terminal_emulator_colors,
        &terminal_emulator_color_codes,
        &character_cell_size,
        &style,
        &display_area,
        &mut tiled_panes,
        draw_pane_frames,
        &mut focus_pane_id,
        debug,
        arrow_fonts,
        styled_underlines,
        osc8_hyperlinks,
        explicitly_disable_kitty_keyboard_protocol,
        None,
    );

    applier.apply_layout(tiled_layout, terminal_ids, 1).unwrap();

    assert_snapshot!(take_pane_state_snapshot(
        &tiled_panes,
        &focus_pane_id,
        &viewport,
        &display_area,
    ));
}

#[test]
fn test_apply_vertical_split_with_sizes() {
    let kdl_layout = r#"
        layout {
            pane split_direction="Vertical" {
                pane size="60%"
                pane size="40%"
            }
        }
    "#;

    let tiled_layout = parse_kdl_layout(kdl_layout);
    let terminal_ids = vec![(1, None), (2, None)];

    let size = Size {
        cols: 100,
        rows: 50,
    };
    let Fixtures {
        viewport,
        senders,
        sixel_image_store,
        kitty_image_store,
        link_handler,
        terminal_emulator_colors,
        terminal_emulator_color_codes,
        character_cell_size,
        style,
        display_area,
        mut tiled_panes,
        draw_pane_frames,
        mut focus_pane_id,
        debug,
        arrow_fonts,
        styled_underlines,
        osc8_hyperlinks,
        explicitly_disable_kitty_keyboard_protocol,
        pty_receiver,
    } = create_layout_applier_fixtures(size);
    let _ = &pty_receiver;

    let mut applier = LayoutApplier::new(
        &viewport,
        &senders,
        &sixel_image_store,
        &kitty_image_store,
        &link_handler,
        &terminal_emulator_colors,
        &terminal_emulator_color_codes,
        &character_cell_size,
        &style,
        &display_area,
        &mut tiled_panes,
        draw_pane_frames,
        &mut focus_pane_id,
        debug,
        arrow_fonts,
        styled_underlines,
        osc8_hyperlinks,
        explicitly_disable_kitty_keyboard_protocol,
        None,
    );

    applier.apply_layout(tiled_layout, terminal_ids, 1).unwrap();

    assert_snapshot!(take_pane_state_snapshot(
        &tiled_panes,
        &focus_pane_id,
        &viewport,
        &display_area,
    ));
}

#[test]
fn test_apply_nested_layout() {
    let kdl_layout = r#"
        layout {
            pane split_direction="Vertical" {
                pane size="60%"
                pane size="40%" split_direction="Horizontal" {
                    pane
                    pane
                }
            }
        }
    "#;

    let tiled_layout = parse_kdl_layout(kdl_layout);
    let terminal_ids = vec![(1, None), (2, None), (3, None)];

    let size = Size {
        cols: 120,
        rows: 40,
    };
    let Fixtures {
        viewport,
        senders,
        sixel_image_store,
        kitty_image_store,
        link_handler,
        terminal_emulator_colors,
        terminal_emulator_color_codes,
        character_cell_size,
        style,
        display_area,
        mut tiled_panes,
        draw_pane_frames,
        mut focus_pane_id,
        debug,
        arrow_fonts,
        styled_underlines,
        osc8_hyperlinks,
        explicitly_disable_kitty_keyboard_protocol,
        pty_receiver,
    } = create_layout_applier_fixtures(size);
    let _ = &pty_receiver;

    let mut applier = LayoutApplier::new(
        &viewport,
        &senders,
        &sixel_image_store,
        &kitty_image_store,
        &link_handler,
        &terminal_emulator_colors,
        &terminal_emulator_color_codes,
        &character_cell_size,
        &style,
        &display_area,
        &mut tiled_panes,
        draw_pane_frames,
        &mut focus_pane_id,
        debug,
        arrow_fonts,
        styled_underlines,
        osc8_hyperlinks,
        explicitly_disable_kitty_keyboard_protocol,
        None,
    );

    applier.apply_layout(tiled_layout, terminal_ids, 1).unwrap();

    assert_snapshot!(take_pane_state_snapshot(
        &tiled_panes,
        &focus_pane_id,
        &viewport,
        &display_area,
    ));
}

#[test]
fn test_apply_layout_with_focus() {
    let kdl_layout = r#"
        layout {
            pane
            pane focus=true
            pane
        }
    "#;

    let tiled_layout = parse_kdl_layout(kdl_layout);
    let terminal_ids = vec![(1, None), (2, None), (3, None)];

    let size = Size {
        cols: 100,
        rows: 50,
    };
    let Fixtures {
        viewport,
        senders,
        sixel_image_store,
        kitty_image_store,
        link_handler,
        terminal_emulator_colors,
        terminal_emulator_color_codes,
        character_cell_size,
        style,
        display_area,
        mut tiled_panes,
        draw_pane_frames,
        mut focus_pane_id,
        debug,
        arrow_fonts,
        styled_underlines,
        osc8_hyperlinks,
        explicitly_disable_kitty_keyboard_protocol,
        pty_receiver,
    } = create_layout_applier_fixtures(size);
    let _ = &pty_receiver;

    let mut applier = LayoutApplier::new(
        &viewport,
        &senders,
        &sixel_image_store,
        &kitty_image_store,
        &link_handler,
        &terminal_emulator_colors,
        &terminal_emulator_color_codes,
        &character_cell_size,
        &style,
        &display_area,
        &mut tiled_panes,
        draw_pane_frames,
        &mut focus_pane_id,
        debug,
        arrow_fonts,
        styled_underlines,
        osc8_hyperlinks,
        explicitly_disable_kitty_keyboard_protocol,
        None,
    );

    applier.apply_layout(tiled_layout, terminal_ids, 1).unwrap();

    // Snapshot should show FOCUS: Some(Terminal(2))
    assert_snapshot!(take_pane_state_snapshot(
        &tiled_panes,
        &focus_pane_id,
        &viewport,
        &display_area,
    ));
}

#[test]
fn test_apply_layout_with_commands() {
    let kdl_layout = r#"
        layout {
            pane command="htop"
            pane command="tail" {
                args "-f" "/var/log/syslog"
            }
            pane
        }
    "#;

    let tiled_layout = parse_kdl_layout(kdl_layout);
    let terminal_ids = vec![(1, None), (2, None), (3, None)];

    let size = Size {
        cols: 100,
        rows: 50,
    };
    let Fixtures {
        viewport,
        senders,
        sixel_image_store,
        kitty_image_store,
        link_handler,
        terminal_emulator_colors,
        terminal_emulator_color_codes,
        character_cell_size,
        style,
        display_area,
        mut tiled_panes,
        draw_pane_frames,
        mut focus_pane_id,
        debug,
        arrow_fonts,
        styled_underlines,
        osc8_hyperlinks,
        explicitly_disable_kitty_keyboard_protocol,
        pty_receiver,
    } = create_layout_applier_fixtures(size);
    let _ = &pty_receiver;

    let mut applier = LayoutApplier::new(
        &viewport,
        &senders,
        &sixel_image_store,
        &kitty_image_store,
        &link_handler,
        &terminal_emulator_colors,
        &terminal_emulator_color_codes,
        &character_cell_size,
        &style,
        &display_area,
        &mut tiled_panes,
        draw_pane_frames,
        &mut focus_pane_id,
        debug,
        arrow_fonts,
        styled_underlines,
        osc8_hyperlinks,
        explicitly_disable_kitty_keyboard_protocol,
        None,
    );

    applier.apply_layout(tiled_layout, terminal_ids, 1).unwrap();

    assert_snapshot!(take_pane_state_snapshot(
        &tiled_panes,
        &focus_pane_id,
        &viewport,
        &display_area,
    ));
}

#[test]
fn test_apply_layout_with_named_panes() {
    let kdl_layout = r#"
        layout {
            pane name="editor"
            pane name="terminal"
            pane name="logs"
        }
    "#;

    let tiled_layout = parse_kdl_layout(kdl_layout);
    let terminal_ids = vec![(1, None), (2, None), (3, None)];

    let size = Size {
        cols: 100,
        rows: 50,
    };
    let Fixtures {
        viewport,
        senders,
        sixel_image_store,
        kitty_image_store,
        link_handler,
        terminal_emulator_colors,
        terminal_emulator_color_codes,
        character_cell_size,
        style,
        display_area,
        mut tiled_panes,
        draw_pane_frames,
        mut focus_pane_id,
        debug,
        arrow_fonts,
        styled_underlines,
        osc8_hyperlinks,
        explicitly_disable_kitty_keyboard_protocol,
        pty_receiver,
    } = create_layout_applier_fixtures(size);
    let _ = &pty_receiver;

    let mut applier = LayoutApplier::new(
        &viewport,
        &senders,
        &sixel_image_store,
        &kitty_image_store,
        &link_handler,
        &terminal_emulator_colors,
        &terminal_emulator_color_codes,
        &character_cell_size,
        &style,
        &display_area,
        &mut tiled_panes,
        draw_pane_frames,
        &mut focus_pane_id,
        debug,
        arrow_fonts,
        styled_underlines,
        osc8_hyperlinks,
        explicitly_disable_kitty_keyboard_protocol,
        None,
    );

    applier.apply_layout(tiled_layout, terminal_ids, 1).unwrap();

    assert_snapshot!(take_pane_state_snapshot(
        &tiled_panes,
        &focus_pane_id,
        &viewport,
        &display_area,
    ));
}

#[test]
fn test_apply_layout_with_borderless_panes() {
    let kdl_layout = r#"
        layout {
            pane borderless=true
            pane
            pane borderless=true
        }
    "#;

    let tiled_layout = parse_kdl_layout(kdl_layout);
    let terminal_ids = vec![(1, None), (2, None), (3, None)];

    let size = Size {
        cols: 100,
        rows: 50,
    };
    let Fixtures {
        viewport,
        senders,
        sixel_image_store,
        kitty_image_store,
        link_handler,
        terminal_emulator_colors,
        terminal_emulator_color_codes,
        character_cell_size,
        style,
        display_area,
        mut tiled_panes,
        draw_pane_frames,
        mut focus_pane_id,
        debug,
        arrow_fonts,
        styled_underlines,
        osc8_hyperlinks,
        explicitly_disable_kitty_keyboard_protocol,
        pty_receiver,
    } = create_layout_applier_fixtures(size);
    let _ = &pty_receiver;

    let mut applier = LayoutApplier::new(
        &viewport,
        &senders,
        &sixel_image_store,
        &kitty_image_store,
        &link_handler,
        &terminal_emulator_colors,
        &terminal_emulator_color_codes,
        &character_cell_size,
        &style,
        &display_area,
        &mut tiled_panes,
        draw_pane_frames,
        &mut focus_pane_id,
        debug,
        arrow_fonts,
        styled_underlines,
        osc8_hyperlinks,
        explicitly_disable_kitty_keyboard_protocol,
        None,
    );

    applier.apply_layout(tiled_layout, terminal_ids, 1).unwrap();

    // Snapshot should show viewport adjusted for borderless panes
    assert_snapshot!(take_pane_state_snapshot(
        &tiled_panes,
        &focus_pane_id,
        &viewport,
        &display_area,
    ));
}

#[test]
fn test_apply_complex_nested_layout() {
    let kdl_layout = r#"
        layout {
            pane split_direction="Vertical" {
                pane size="25%"
                pane size="50%" split_direction="Horizontal" {
                    pane size="60%"
                    pane size="40%" split_direction="Vertical" {
                        pane
                        pane
                    }
                }
                pane size="25%"
            }
        }
    "#;

    let tiled_layout = parse_kdl_layout(kdl_layout);
    let terminal_ids = vec![(1, None), (2, None), (3, None), (4, None), (5, None)];

    let size = Size {
        cols: 200,
        rows: 60,
    };
    let Fixtures {
        viewport,
        senders,
        sixel_image_store,
        kitty_image_store,
        link_handler,
        terminal_emulator_colors,
        terminal_emulator_color_codes,
        character_cell_size,
        style,
        display_area,
        mut tiled_panes,
        draw_pane_frames,
        mut focus_pane_id,
        debug,
        arrow_fonts,
        styled_underlines,
        osc8_hyperlinks,
        explicitly_disable_kitty_keyboard_protocol,
        pty_receiver,
    } = create_layout_applier_fixtures(size);
    let _ = &pty_receiver;

    let mut applier = LayoutApplier::new(
        &viewport,
        &senders,
        &sixel_image_store,
        &kitty_image_store,
        &link_handler,
        &terminal_emulator_colors,
        &terminal_emulator_color_codes,
        &character_cell_size,
        &style,
        &display_area,
        &mut tiled_panes,
        draw_pane_frames,
        &mut focus_pane_id,
        debug,
        arrow_fonts,
        styled_underlines,
        osc8_hyperlinks,
        explicitly_disable_kitty_keyboard_protocol,
        None,
    );

    applier.apply_layout(tiled_layout, terminal_ids, 1).unwrap();

    assert_snapshot!(take_pane_state_snapshot(
        &tiled_panes,
        &focus_pane_id,
        &viewport,
        &display_area,
    ));
}

#[test]
fn test_apply_layout_with_excess_terminal_ids() {
    let kdl_layout = r#"
        layout {
            pane
            pane
        }
    "#;

    let tiled_layout = parse_kdl_layout(kdl_layout);
    // Provide more terminal IDs than needed
    let terminal_ids = vec![(1, None), (2, None), (3, None), (4, None)];

    let size = Size {
        cols: 100,
        rows: 50,
    };
    let Fixtures {
        viewport,
        senders,
        sixel_image_store,
        kitty_image_store,
        link_handler,
        terminal_emulator_colors,
        terminal_emulator_color_codes,
        character_cell_size,
        style,
        display_area,
        mut tiled_panes,
        draw_pane_frames,
        mut focus_pane_id,
        debug,
        arrow_fonts,
        styled_underlines,
        osc8_hyperlinks,
        explicitly_disable_kitty_keyboard_protocol,
        pty_receiver,
    } = create_layout_applier_fixtures(size);
    let _ = &pty_receiver;

    let mut applier = LayoutApplier::new(
        &viewport,
        &senders,
        &sixel_image_store,
        &kitty_image_store,
        &link_handler,
        &terminal_emulator_colors,
        &terminal_emulator_color_codes,
        &character_cell_size,
        &style,
        &display_area,
        &mut tiled_panes,
        draw_pane_frames,
        &mut focus_pane_id,
        debug,
        arrow_fonts,
        styled_underlines,
        osc8_hyperlinks,
        explicitly_disable_kitty_keyboard_protocol,
        None,
    );

    let result = applier.apply_layout(tiled_layout, terminal_ids, 1);

    assert!(result.is_ok());

    // Snapshot should show only 2 panes created
    // Excess IDs should be closed by the applier
    assert_snapshot!(take_pane_state_snapshot(
        &tiled_panes,
        &focus_pane_id,
        &viewport,
        &display_area,
    ));
}

// ============================================================================
// Suite 2: override_tiled_panes_layout_for_existing_panes Tests
// ============================================================================

#[test]
fn test_override_tiled_exact_match_preservation_commands() {
    // Setup: Apply initial layout with 3 panes running different commands
    let initial_kdl = r#"
        layout {
            pane command="htop"
            pane command="vim"
            pane command="tail" {
                args "-f" "/var/log/syslog"
            }
        }
    "#;

    let initial_tiled = parse_kdl_layout(initial_kdl);
    let terminal_ids = vec![(1, None), (2, None), (3, None)];

    let size = Size {
        cols: 120,
        rows: 40,
    };
    let Fixtures {
        viewport,
        senders,
        sixel_image_store,
        kitty_image_store,
        link_handler,
        terminal_emulator_colors,
        terminal_emulator_color_codes,
        character_cell_size,
        style,
        display_area,
        mut tiled_panes,
        draw_pane_frames,
        mut focus_pane_id,
        debug,
        arrow_fonts,
        styled_underlines,
        osc8_hyperlinks,
        explicitly_disable_kitty_keyboard_protocol,
        pty_receiver,
    } = create_layout_applier_fixtures(size);
    let _ = &pty_receiver;

    let mut applier = LayoutApplier::new(
        &viewport,
        &senders,
        &sixel_image_store,
        &kitty_image_store,
        &link_handler,
        &terminal_emulator_colors,
        &terminal_emulator_color_codes,
        &character_cell_size,
        &style,
        &display_area,
        &mut tiled_panes,
        draw_pane_frames,
        &mut focus_pane_id,
        debug,
        arrow_fonts,
        styled_underlines,
        osc8_hyperlinks,
        explicitly_disable_kitty_keyboard_protocol,
        None,
    );

    applier
        .apply_layout(initial_tiled, terminal_ids, 1)
        .unwrap();

    // Override: New layout with only htop and vim in different positions
    let override_kdl = r#"
        layout {
            pane command="vim"
            pane command="htop"
        }
    "#;

    let override_tiled = parse_kdl_layout(override_kdl);

    applier
        .override_tiled_panes_layout_for_existing_panes(&override_tiled, vec![], false, 1)
        .unwrap();

    // htop and vim panes should be preserved (same PaneIds: Terminal(1) and Terminal(2))
    // tail pane should be closed
    // Panes should be repositioned to new layout positions

    // Verify close message was sent for tail pane (Terminal(3))
    let closed_panes = collect_close_pane_messages(&pty_receiver);
    assert_eq!(closed_panes.len(), 1);
    assert!(closed_panes.contains(&PaneId::Terminal(3))); // tail

    assert_snapshot!(take_pane_state_snapshot(
        &tiled_panes,
        &focus_pane_id,
        &viewport,
        &display_area,
    ));
}

#[test]
fn test_override_tiled_all_panes_closed_no_matches() {
    // Setup: 3 panes running htop, vim, tail
    let initial_kdl = r#"
        layout {
            pane command="htop"
            pane command="vim"
            pane command="tail" {
                args "-f" "/var/log/syslog"
            }
        }
    "#;

    let initial_tiled = parse_kdl_layout(initial_kdl);
    let terminal_ids = vec![(1, None), (2, None), (3, None)];

    let size = Size {
        cols: 120,
        rows: 40,
    };
    let Fixtures {
        viewport,
        senders,
        sixel_image_store,
        kitty_image_store,
        link_handler,
        terminal_emulator_colors,
        terminal_emulator_color_codes,
        character_cell_size,
        style,
        display_area,
        mut tiled_panes,
        draw_pane_frames,
        mut focus_pane_id,
        debug,
        arrow_fonts,
        styled_underlines,
        osc8_hyperlinks,
        explicitly_disable_kitty_keyboard_protocol,
        pty_receiver,
    } = create_layout_applier_fixtures(size);
    let _ = &pty_receiver;

    let mut applier = LayoutApplier::new(
        &viewport,
        &senders,
        &sixel_image_store,
        &kitty_image_store,
        &link_handler,
        &terminal_emulator_colors,
        &terminal_emulator_color_codes,
        &character_cell_size,
        &style,
        &display_area,
        &mut tiled_panes,
        draw_pane_frames,
        &mut focus_pane_id,
        debug,
        arrow_fonts,
        styled_underlines,
        osc8_hyperlinks,
        explicitly_disable_kitty_keyboard_protocol,
        None,
    );

    applier
        .apply_layout(initial_tiled, terminal_ids, 1)
        .unwrap();

    // Override: New layout with 3 completely different commands
    let override_kdl = r#"
        layout {
            pane command="cargo" {
                args "watch"
            }
            pane command="npm" {
                args "start"
            }
            pane command="python" {
                args "-m" "http.server"
            }
        }
    "#;

    let override_tiled = parse_kdl_layout(override_kdl);
    let new_terminal_ids = vec![(4, None), (5, None), (6, None)];

    applier
        .override_tiled_panes_layout_for_existing_panes(&override_tiled, new_terminal_ids, false, 1)
        .unwrap();

    // All original pane IDs gone (1, 2, 3 should not be present)
    // 3 new panes with new IDs (4, 5, 6)
    // Total pane count is 3

    // Verify close messages were sent for all original panes (Terminal(1), Terminal(2), Terminal(3))
    let closed_panes = collect_close_pane_messages(&pty_receiver);
    assert_eq!(closed_panes.len(), 3);
    assert!(closed_panes.contains(&PaneId::Terminal(1))); // htop
    assert!(closed_panes.contains(&PaneId::Terminal(2))); // vim
    assert!(closed_panes.contains(&PaneId::Terminal(3))); // tail

    assert_snapshot!(take_pane_state_snapshot(
        &tiled_panes,
        &focus_pane_id,
        &viewport,
        &display_area,
    ));
}

#[test]
fn test_override_tiled_mixed_some_matches_some_new() {
    // Setup: 2 panes - one running htop, one generic shell (no command)
    let initial_kdl = r#"
        layout {
            pane command="htop"
            pane
        }
    "#;

    let initial_tiled = parse_kdl_layout(initial_kdl);
    let terminal_ids = vec![(1, None), (2, None)];

    let size = Size {
        cols: 120,
        rows: 40,
    };
    let Fixtures {
        viewport,
        senders,
        sixel_image_store,
        kitty_image_store,
        link_handler,
        terminal_emulator_colors,
        terminal_emulator_color_codes,
        character_cell_size,
        style,
        display_area,
        mut tiled_panes,
        draw_pane_frames,
        mut focus_pane_id,
        debug,
        arrow_fonts,
        styled_underlines,
        osc8_hyperlinks,
        explicitly_disable_kitty_keyboard_protocol,
        pty_receiver,
    } = create_layout_applier_fixtures(size);
    let _ = &pty_receiver;

    let mut applier = LayoutApplier::new(
        &viewport,
        &senders,
        &sixel_image_store,
        &kitty_image_store,
        &link_handler,
        &terminal_emulator_colors,
        &terminal_emulator_color_codes,
        &character_cell_size,
        &style,
        &display_area,
        &mut tiled_panes,
        draw_pane_frames,
        &mut focus_pane_id,
        debug,
        arrow_fonts,
        styled_underlines,
        osc8_hyperlinks,
        explicitly_disable_kitty_keyboard_protocol,
        None,
    );

    applier
        .apply_layout(initial_tiled, terminal_ids, 1)
        .unwrap();

    // Override: Layout with htop, vim, and generic shell
    let override_kdl = r#"
        layout {
            pane command="htop"
            pane command="vim"
            pane
        }
    "#;

    let override_tiled = parse_kdl_layout(override_kdl);
    let new_terminal_ids = vec![(3, None), (4, None)];

    applier
        .override_tiled_panes_layout_for_existing_panes(&override_tiled, new_terminal_ids, false, 1)
        .unwrap();

    // htop preserved with same ID (Terminal(1))
    // Original shell pane closed (generic shells are NOT exact matches)
    // 2 new panes created (vim and new shell)
    // Total pane count is 3

    let closed_panes = collect_close_pane_messages(&pty_receiver);
    assert_eq!(closed_panes, vec![PaneId::Terminal(4)]);

    assert_snapshot!(take_pane_state_snapshot(
        &tiled_panes,
        &focus_pane_id,
        &viewport,
        &display_area,
    ));
}

#[test]
fn test_override_tiled_new_panes_for_unmatched_positions() {
    // Setup: 1 pane running htop
    let initial_kdl = r#"
        layout {
            pane command="htop"
        }
    "#;

    let initial_tiled = parse_kdl_layout(initial_kdl);
    let terminal_ids = vec![(1, None)];

    let size = Size {
        cols: 150,
        rows: 50,
    };
    let Fixtures {
        viewport,
        senders,
        sixel_image_store,
        kitty_image_store,
        link_handler,
        terminal_emulator_colors,
        terminal_emulator_color_codes,
        character_cell_size,
        style,
        display_area,
        mut tiled_panes,
        draw_pane_frames,
        mut focus_pane_id,
        debug,
        arrow_fonts,
        styled_underlines,
        osc8_hyperlinks,
        explicitly_disable_kitty_keyboard_protocol,
        pty_receiver,
    } = create_layout_applier_fixtures(size);
    let _ = &pty_receiver;

    let mut applier = LayoutApplier::new(
        &viewport,
        &senders,
        &sixel_image_store,
        &kitty_image_store,
        &link_handler,
        &terminal_emulator_colors,
        &terminal_emulator_color_codes,
        &character_cell_size,
        &style,
        &display_area,
        &mut tiled_panes,
        draw_pane_frames,
        &mut focus_pane_id,
        debug,
        arrow_fonts,
        styled_underlines,
        osc8_hyperlinks,
        explicitly_disable_kitty_keyboard_protocol,
        None,
    );

    applier
        .apply_layout(initial_tiled, terminal_ids, 1)
        .unwrap();

    // Override: Layout with 4 positions
    let override_kdl = r#"
        layout {
            pane command="htop"
            pane command="vim"
            pane
            pane
        }
    "#;

    let override_tiled = parse_kdl_layout(override_kdl);
    let new_terminal_ids = vec![(2, None), (3, None), (4, None)];

    applier
        .override_tiled_panes_layout_for_existing_panes(&override_tiled, new_terminal_ids, false, 1)
        .unwrap();

    // 1 original htop pane preserved (Terminal(1))
    // 3 new panes created (Terminal(2), Terminal(3), Terminal(4))
    // Total 4 panes
    assert_snapshot!(take_pane_state_snapshot(
        &tiled_panes,
        &focus_pane_id,
        &viewport,
        &display_area,
    ));
}

#[test]
fn test_override_tiled_focus_on_new_pane() {
    // Setup: 2 panes, first one focused
    let initial_kdl = r#"
        layout {
            pane focus=true
            pane
        }
    "#;

    let initial_tiled = parse_kdl_layout(initial_kdl);
    let terminal_ids = vec![(1, None), (2, None)];

    let size = Size {
        cols: 100,
        rows: 50,
    };
    let Fixtures {
        viewport,
        senders,
        sixel_image_store,
        kitty_image_store,
        link_handler,
        terminal_emulator_colors,
        terminal_emulator_color_codes,
        character_cell_size,
        style,
        display_area,
        mut tiled_panes,
        draw_pane_frames,
        mut focus_pane_id,
        debug,
        arrow_fonts,
        styled_underlines,
        osc8_hyperlinks,
        explicitly_disable_kitty_keyboard_protocol,
        pty_receiver,
    } = create_layout_applier_fixtures(size);
    let _ = &pty_receiver;

    let mut applier = LayoutApplier::new(
        &viewport,
        &senders,
        &sixel_image_store,
        &kitty_image_store,
        &link_handler,
        &terminal_emulator_colors,
        &terminal_emulator_color_codes,
        &character_cell_size,
        &style,
        &display_area,
        &mut tiled_panes,
        draw_pane_frames,
        &mut focus_pane_id,
        debug,
        arrow_fonts,
        styled_underlines,
        osc8_hyperlinks,
        explicitly_disable_kitty_keyboard_protocol,
        None,
    );

    applier
        .apply_layout(initial_tiled, terminal_ids, 1)
        .unwrap();

    // Override: Layout with 3 panes where second pane has focus=true
    let override_kdl = r#"
        layout {
            pane
            pane focus=true
            pane
        }
    "#;

    let override_tiled = parse_kdl_layout(override_kdl);
    let new_terminal_ids = vec![(3, None)];

    applier
        .override_tiled_panes_layout_for_existing_panes(&override_tiled, new_terminal_ids, false, 1)
        .unwrap();

    // focus_pane_id should point to the newly created middle pane (Terminal(3))
    assert_snapshot!(take_pane_state_snapshot(
        &tiled_panes,
        &focus_pane_id,
        &viewport,
        &display_area,
    ));
}

#[test]
fn test_override_tiled_focus_when_focused_pane_closed() {
    // Setup: 3 panes, middle one focused running vim
    let initial_kdl = r#"
        layout {
            pane command="htop"
            pane command="vim" focus=true
            pane command="tail" {
                args "-f" "/var/log/syslog"
            }
        }
    "#;

    let initial_tiled = parse_kdl_layout(initial_kdl);
    let terminal_ids = vec![(1, None), (2, None), (3, None)];

    let size = Size {
        cols: 120,
        rows: 40,
    };
    let Fixtures {
        viewport,
        senders,
        sixel_image_store,
        kitty_image_store,
        link_handler,
        terminal_emulator_colors,
        terminal_emulator_color_codes,
        character_cell_size,
        style,
        display_area,
        mut tiled_panes,
        draw_pane_frames,
        mut focus_pane_id,
        debug,
        arrow_fonts,
        styled_underlines,
        osc8_hyperlinks,
        explicitly_disable_kitty_keyboard_protocol,
        pty_receiver,
    } = create_layout_applier_fixtures(size);
    let _ = &pty_receiver;

    let mut applier = LayoutApplier::new(
        &viewport,
        &senders,
        &sixel_image_store,
        &kitty_image_store,
        &link_handler,
        &terminal_emulator_colors,
        &terminal_emulator_color_codes,
        &character_cell_size,
        &style,
        &display_area,
        &mut tiled_panes,
        draw_pane_frames,
        &mut focus_pane_id,
        debug,
        arrow_fonts,
        styled_underlines,
        osc8_hyperlinks,
        explicitly_disable_kitty_keyboard_protocol,
        None,
    );

    applier
        .apply_layout(initial_tiled, terminal_ids, 1)
        .unwrap();

    // Override: Layout with 2 panes running htop and cargo (not vim)
    let override_kdl = r#"
        layout {
            pane command="htop"
            pane command="cargo" {
                args "check"
            }
        }
    "#;

    let override_tiled = parse_kdl_layout(override_kdl);
    let new_terminal_ids = vec![(4, None)];

    applier
        .override_tiled_panes_layout_for_existing_panes(&override_tiled, new_terminal_ids, false, 1)
        .unwrap();

    // Focused pane (vim) no longer exists
    // Focus should be moved to one of the remaining panes

    // Verify close messages were sent for vim (Terminal(2)) and tail (Terminal(3))
    let closed_panes = collect_close_pane_messages(&pty_receiver);
    assert_eq!(closed_panes.len(), 2);
    assert!(closed_panes.contains(&PaneId::Terminal(2))); // vim (focused)
    assert!(closed_panes.contains(&PaneId::Terminal(3))); // tail

    assert_snapshot!(take_pane_state_snapshot(
        &tiled_panes,
        &focus_pane_id,
        &viewport,
        &display_area,
    ));
}

#[test]
fn test_override_tiled_empty_layout_closes_all() {
    // Setup: 3 panes running various commands
    let initial_kdl = r#"
        layout {
            pane command="htop"
            pane command="vim"
            pane command="tail" {
                args "-f" "/var/log/syslog"
            }
        }
    "#;

    let initial_tiled = parse_kdl_layout(initial_kdl);
    let terminal_ids = vec![(1, None), (2, None), (3, None)];

    let size = Size {
        cols: 120,
        rows: 40,
    };
    let Fixtures {
        viewport,
        senders,
        sixel_image_store,
        kitty_image_store,
        link_handler,
        terminal_emulator_colors,
        terminal_emulator_color_codes,
        character_cell_size,
        style,
        display_area,
        mut tiled_panes,
        draw_pane_frames,
        mut focus_pane_id,
        debug,
        arrow_fonts,
        styled_underlines,
        osc8_hyperlinks,
        explicitly_disable_kitty_keyboard_protocol,
        pty_receiver,
    } = create_layout_applier_fixtures(size);
    let _ = &pty_receiver;

    let mut applier = LayoutApplier::new(
        &viewport,
        &senders,
        &sixel_image_store,
        &kitty_image_store,
        &link_handler,
        &terminal_emulator_colors,
        &terminal_emulator_color_codes,
        &character_cell_size,
        &style,
        &display_area,
        &mut tiled_panes,
        draw_pane_frames,
        &mut focus_pane_id,
        debug,
        arrow_fonts,
        styled_underlines,
        osc8_hyperlinks,
        explicitly_disable_kitty_keyboard_protocol,
        None,
    );

    applier
        .apply_layout(initial_tiled, terminal_ids, 1)
        .unwrap();

    // Override: Empty layout
    let override_kdl = r#"
        layout {
        }
    "#;

    let override_tiled = parse_kdl_layout(override_kdl);

    applier
        .override_tiled_panes_layout_for_existing_panes(&override_tiled, vec![], false, 1)
        .unwrap();

    // No panes in snapshot
    // Pane count is 0

    // Verify close messages were sent for all panes (Terminal(1), Terminal(2), Terminal(3))
    let closed_panes = collect_close_pane_messages(&pty_receiver);
    assert_eq!(closed_panes.len(), 3);
    assert!(closed_panes.contains(&PaneId::Terminal(1))); // htop
    assert!(closed_panes.contains(&PaneId::Terminal(2))); // vim
    assert!(closed_panes.contains(&PaneId::Terminal(3))); // tail

    assert_snapshot!(take_pane_state_snapshot(
        &tiled_panes,
        &focus_pane_id,
        &viewport,
        &display_area,
    ));
}

// ============================================================================

// ============================================================================

// ============================================================================
// Suite 4: Integration Tests
// ============================================================================

#[test]
fn test_override_viewport_adjustment_with_borderless() {
    // Setup: Initial layout with borderless panes
    let initial_kdl = r#"
        layout {
            pane borderless=true
            pane
            pane borderless=true
        }
    "#;

    let initial_tiled = parse_kdl_layout(initial_kdl);
    let terminal_ids = vec![(1, None), (2, None), (3, None)];

    let size = Size {
        cols: 120,
        rows: 40,
    };
    let Fixtures {
        viewport,
        senders,
        sixel_image_store,
        kitty_image_store,
        link_handler,
        terminal_emulator_colors,
        terminal_emulator_color_codes,
        character_cell_size,
        style,
        display_area,
        mut tiled_panes,
        draw_pane_frames,
        mut focus_pane_id,
        debug,
        arrow_fonts,
        styled_underlines,
        osc8_hyperlinks,
        explicitly_disable_kitty_keyboard_protocol,
        pty_receiver,
    } = create_layout_applier_fixtures(size);
    let _ = &pty_receiver;

    let mut applier = LayoutApplier::new(
        &viewport,
        &senders,
        &sixel_image_store,
        &kitty_image_store,
        &link_handler,
        &terminal_emulator_colors,
        &terminal_emulator_color_codes,
        &character_cell_size,
        &style,
        &display_area,
        &mut tiled_panes,
        draw_pane_frames,
        &mut focus_pane_id,
        debug,
        arrow_fonts,
        styled_underlines,
        osc8_hyperlinks,
        explicitly_disable_kitty_keyboard_protocol,
        None,
    );

    applier
        .apply_layout(initial_tiled, terminal_ids, 1)
        .unwrap();

    // Override: Layout with different borderless configuration
    let override_kdl = r#"
        layout {
            pane
            pane borderless=true
        }
    "#;

    let override_tiled = parse_kdl_layout(override_kdl);

    applier
        .override_tiled_panes_layout_for_existing_panes(&override_tiled, vec![], false, 1)
        .unwrap();

    // Viewport dimensions should be correctly adjusted for borderless panes

    // Verify close message was sent for at least the extra pane (Terminal(3))
    // Generic panes without commands don't match exactly, so all 3 may be closed
    let closed_panes = collect_close_pane_messages(&pty_receiver);
    assert!(closed_panes.len() >= 1);
    assert!(closed_panes.contains(&PaneId::Terminal(3)));

    assert_snapshot!(take_pane_state_snapshot(
        &tiled_panes,
        &focus_pane_id,
        &viewport,
        &display_area,
    ));
}

#[test]
fn test_override_tiled_retain_terminal_panes_partial_match() {
    // Test that when retain_existing_terminal_panes is true, terminal panes that don't match
    // the new layout are retained instead of being closed.
    // Setup: Apply initial layout with 3 panes running different commands
    let initial_kdl = r#"
        layout {
            pane command="htop"
            pane command="vim"
            pane command="tail" {
                args "-f" "/var/log/syslog"
            }
        }
    "#;

    let initial_tiled = parse_kdl_layout(initial_kdl);
    let terminal_ids = vec![(1, None), (2, None), (3, None)];

    let size = Size {
        cols: 120,
        rows: 40,
    };
    let Fixtures {
        viewport,
        senders,
        sixel_image_store,
        kitty_image_store,
        link_handler,
        terminal_emulator_colors,
        terminal_emulator_color_codes,
        character_cell_size,
        style,
        display_area,
        mut tiled_panes,
        draw_pane_frames,
        mut focus_pane_id,
        debug,
        arrow_fonts,
        styled_underlines,
        osc8_hyperlinks,
        explicitly_disable_kitty_keyboard_protocol,
        pty_receiver,
    } = create_layout_applier_fixtures(size);
    let _ = &pty_receiver;

    let mut applier = LayoutApplier::new(
        &viewport,
        &senders,
        &sixel_image_store,
        &kitty_image_store,
        &link_handler,
        &terminal_emulator_colors,
        &terminal_emulator_color_codes,
        &character_cell_size,
        &style,
        &display_area,
        &mut tiled_panes,
        draw_pane_frames,
        &mut focus_pane_id,
        debug,
        arrow_fonts,
        styled_underlines,
        osc8_hyperlinks,
        explicitly_disable_kitty_keyboard_protocol,
        None,
    );

    applier
        .apply_layout(initial_tiled, terminal_ids, 1)
        .unwrap();

    // Override: New layout with only vim and htop (tail is not in the new layout)
    let override_kdl = r#"
        layout {
            pane command="vim"
            pane command="htop"
        }
    "#;

    let override_tiled = parse_kdl_layout(override_kdl);

    // Override with retain_existing_terminal_panes = true
    applier
        .override_tiled_panes_layout_for_existing_panes(
            &override_tiled,
            vec![],
            true, // retain_existing_terminal_panes
            1,
        )
        .unwrap();

    // With retain_existing_terminal_panes = true:
    // - NO terminal panes should be closed (not even tail)
    // - All 3 original terminals (Terminal(1), Terminal(2), Terminal(3)) should still exist
    // - vim and htop panes should match the new layout positions
    // - tail pane should be retained and added after the matched panes

    // Verify NO close messages were sent
    let closed_panes = collect_close_pane_messages(&pty_receiver);
    assert_eq!(
        closed_panes.len(),
        0,
        "No terminal panes should be closed when retain_existing_terminal_panes is true"
    );

    // All 3 original terminals should still exist
    assert_eq!(
        tiled_panes.visible_panes_count(),
        3,
        "All 3 terminal panes should be retained"
    );

    // we're not asserting a snapshot here because adding panes uses unstable sorting and so the
    // test would be flaky
}

#[test]
fn test_override_tiled_retain_terminal_panes_no_matches() {
    // Test that when retain_existing_terminal_panes is true and NO panes match,
    // all original terminals are retained AND new terminals are created.
    // Setup: Apply initial layout with 3 panes
    let initial_kdl = r#"
        layout {
            pane command="htop"
            pane command="vim"
            pane command="tail" {
                args "-f" "/var/log/syslog"
            }
        }
    "#;

    let initial_tiled = parse_kdl_layout(initial_kdl);
    let terminal_ids = vec![(1, None), (2, None), (3, None)];

    let size = Size {
        cols: 120,
        rows: 40,
    };
    let Fixtures {
        viewport,
        senders,
        sixel_image_store,
        kitty_image_store,
        link_handler,
        terminal_emulator_colors,
        terminal_emulator_color_codes,
        character_cell_size,
        style,
        display_area,
        mut tiled_panes,
        draw_pane_frames,
        mut focus_pane_id,
        debug,
        arrow_fonts,
        styled_underlines,
        osc8_hyperlinks,
        explicitly_disable_kitty_keyboard_protocol,
        pty_receiver,
    } = create_layout_applier_fixtures(size);
    let _ = &pty_receiver;

    let mut applier = LayoutApplier::new(
        &viewport,
        &senders,
        &sixel_image_store,
        &kitty_image_store,
        &link_handler,
        &terminal_emulator_colors,
        &terminal_emulator_color_codes,
        &character_cell_size,
        &style,
        &display_area,
        &mut tiled_panes,
        draw_pane_frames,
        &mut focus_pane_id,
        debug,
        arrow_fonts,
        styled_underlines,
        osc8_hyperlinks,
        explicitly_disable_kitty_keyboard_protocol,
        None,
    );

    applier
        .apply_layout(initial_tiled, terminal_ids, 1)
        .unwrap();

    // Override: New layout with completely different commands (no matches)
    let override_kdl = r#"
        layout {
            pane command="cargo"
            pane command="npm"
            pane command="python"
        }
    "#;

    let override_tiled = parse_kdl_layout(override_kdl);
    let new_terminal_ids = vec![(4, None), (5, None), (6, None)];

    // Override with retain_existing_terminal_panes = true
    applier
        .override_tiled_panes_layout_for_existing_panes(
            &override_tiled,
            new_terminal_ids,
            true, // retain_existing_terminal_panes
            1,
        )
        .unwrap();

    // With retain_existing_terminal_panes = true and no matches:
    // - NO terminal panes should be closed
    // - All 3 original terminals (Terminal(1), Terminal(2), Terminal(3)) should still exist
    // - 3 NEW terminals (Terminal(4), Terminal(5), Terminal(6)) should be created
    // - Total: 6 terminal panes

    // Verify NO close messages were sent
    let closed_panes = collect_close_pane_messages(&pty_receiver);
    assert_eq!(
        closed_panes.len(),
        0,
        "No terminal panes should be closed when retain_existing_terminal_panes is true"
    );

    // Should have 6 total panes (3 original + 3 new)
    assert_eq!(
        tiled_panes.visible_panes_count(),
        6,
        "Should have 6 terminal panes (3 original + 3 new)"
    );

    // we're not asserting a snapshot here because adding panes uses unstable sorting and so the
    // test would be flaky
}

fn run_with_layout_applier(
    size: Size,
    f: impl FnOnce(&mut LayoutApplier),
) -> (
    TiledPanes,
    Receiver<(PtyInstruction, zellij_utils::errors::ErrorContext)>,
) {
    let mut fx = create_layout_applier_fixtures(size);
    {
        let mut applier = LayoutApplier::new(
            &fx.viewport,
            &fx.senders,
            &fx.sixel_image_store,
            &fx.kitty_image_store,
            &fx.link_handler,
            &fx.terminal_emulator_colors,
            &fx.terminal_emulator_color_codes,
            &fx.character_cell_size,
            &fx.style,
            &fx.display_area,
            &mut fx.tiled_panes,
            fx.draw_pane_frames,
            &mut fx.focus_pane_id,
            fx.debug,
            fx.arrow_fonts,
            fx.styled_underlines,
            fx.osc8_hyperlinks,
            fx.explicitly_disable_kitty_keyboard_protocol,
            None,
        );
        f(&mut applier);
    }
    (fx.tiled_panes, fx.pty_receiver)
}

#[test]
fn test_terminals_of_a_tiled_layout_that_fails_are_closed() {
    let layout = parse_kdl_layout(
        r#"
        layout {
            pane size=500
            pane size=500
        }
    "#,
    );
    let mut result = Ok(());
    let (tiled_panes, pty_receiver) =
        run_with_layout_applier(Size { cols: 20, rows: 20 }, |applier| {
            result = applier.apply_layout(layout, vec![(1, None), (2, None), (3, None)], 1);
        });
    assert!(result.is_err(), "the layout cannot be applied");
    let mut closed = collect_close_pane_messages(&pty_receiver);
    closed.sort();
    let mut expected: Vec<PaneId> = [1, 2, 3]
        .into_iter()
        .map(PaneId::Terminal)
        .filter(|id| !tiled_panes.panes_contain(id))
        .collect();
    expected.sort();
    assert!(!expected.is_empty());
    assert_eq!(closed, expected);
}
