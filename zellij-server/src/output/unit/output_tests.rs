use super::super::{
    CharacterChunk, HostKittyState, KittyImageChunk, Output, OutputBuffer, SixelImageChunk,
};
use crate::panes::kitty_graphics::parser::{
    DecodedImage, KittyAction, KittyCommandParser, KittyFormat,
};
use crate::panes::kitty_graphics::store::{InternalImageId, KittyImageStore, ScaledImageKey};
use crate::panes::kitty_graphics::KittyHostCapability;
use crate::panes::sixel::{PixelRect, SixelImageStore};
use crate::panes::terminal_character::AnsiCode;
use crate::panes::{LinkHandler, PaneId, Row, TerminalCharacter};
use crate::ClientId;
use base64::engine::general_purpose::STANDARD as BASE64_ENCODER;
use base64::engine::Engine as _;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use zellij_utils::pane_size::{Size, SizeInPixels};

/// Helper to create a simple Output instance for testing
fn create_test_output() -> Output {
    let sixel_image_store = Rc::new(RefCell::new(SixelImageStore::default()));
    let character_cell_size = Rc::new(RefCell::new(Some(SizeInPixels {
        height: 20,
        width: 10,
    })));
    let styled_underlines = true;
    let osc8_hyperlinks = true;
    Output::new(
        sixel_image_store,
        character_cell_size,
        styled_underlines,
        osc8_hyperlinks,
        Rc::new(RefCell::new(KittyImageStore::default())),
        Rc::new(RefCell::new(HashMap::new())),
        Rc::new(RefCell::new(HashMap::new())),
        Rc::new(RefCell::new(HashMap::new())),
        Rc::new(RefCell::new(HashMap::new())),
    )
}

/// Helper to create a simple CharacterChunk with text
fn create_character_chunk_from_str(text: &str, x: usize, y: usize) -> CharacterChunk {
    let terminal_chars: Vec<TerminalCharacter> =
        text.chars().map(|c| TerminalCharacter::new(c)).collect();
    CharacterChunk::new(terminal_chars, x, y)
}

/// Helper to create test clients
fn create_test_clients(count: usize) -> HashSet<ClientId> {
    (1..=count).map(|i| i as ClientId).collect()
}

#[test]
fn test_output_new() {
    let output = create_test_output();

    // Verify default state of all fields
    assert!(!output.is_dirty(), "New output should not be dirty");
    assert!(
        !output.has_rendered_assets(),
        "New output should not have rendered assets"
    );
}

#[test]
fn test_add_clients() {
    let mut output = create_test_output();
    let client_ids = create_test_clients(3);
    let link_handler = Rc::new(RefCell::new(LinkHandler::new()));

    output.add_clients(&client_ids, link_handler);

    // Verify that client_character_chunks has entries for all clients
    assert!(!output.is_dirty(), "Should not be dirty until chunks added");
}

#[test]
fn test_is_dirty_with_empty_output() {
    let output = create_test_output();
    assert!(!output.is_dirty(), "Empty output should not be dirty");
}

#[test]
fn test_is_dirty_with_character_chunks() {
    let mut output = create_test_output();
    let client_ids = create_test_clients(1);
    let link_handler = Rc::new(RefCell::new(LinkHandler::new()));
    output.add_clients(&client_ids, link_handler);

    let chunk = create_character_chunk_from_str("Hi", 0, 0);
    output
        .add_character_chunks_to_client(1, vec![chunk])
        .unwrap();

    assert!(
        output.is_dirty(),
        "Output should be dirty after adding character chunks"
    );
}

#[test]
fn test_is_dirty_with_pre_vte_instructions() {
    let mut output = create_test_output();
    let client_ids = create_test_clients(1);
    let link_handler = Rc::new(RefCell::new(LinkHandler::new()));
    output.add_clients(&client_ids, link_handler);

    output.add_pre_vte_instruction_to_multiple_clients(std::iter::once(1), "\u{1b}[?1049h");

    assert!(
        output.is_dirty(),
        "Output should be dirty after adding pre VTE instructions"
    );
}

#[test]
fn test_is_dirty_with_post_vte_instructions() {
    let mut output = create_test_output();
    let client_ids = create_test_clients(1);
    let link_handler = Rc::new(RefCell::new(LinkHandler::new()));
    output.add_clients(&client_ids, link_handler);

    output.add_post_vte_instruction_to_client(1, "\u{1b}[?25h");

    assert!(
        output.is_dirty(),
        "Output should be dirty after adding post VTE instructions"
    );
}

#[test]
fn test_is_dirty_with_sixel_chunks() {
    let mut output = create_test_output();
    let client_ids = create_test_clients(1);
    let link_handler = Rc::new(RefCell::new(LinkHandler::new()));
    output.add_clients(&client_ids, link_handler);

    let sixel_chunk = SixelImageChunk {
        cell_x: 0,
        cell_y: 0,
        sixel_image_pixel_x: 0,
        sixel_image_pixel_y: 0,
        sixel_image_pixel_width: 100,
        sixel_image_pixel_height: 100,
        sixel_image_id: 1,
    };
    output.add_sixel_image_chunks_to_multiple_clients(vec![sixel_chunk], std::iter::once(1));

    assert!(
        output.is_dirty(),
        "Output should be dirty after adding sixel chunks"
    );
}

#[test]
fn test_has_rendered_assets_empty() {
    let output = create_test_output();
    assert!(
        !output.has_rendered_assets(),
        "Empty output should not have rendered assets"
    );
}

#[test]
fn test_has_rendered_assets_only_vte_instructions() {
    let mut output = create_test_output();
    let client_ids = create_test_clients(1);
    let link_handler = Rc::new(RefCell::new(LinkHandler::new()));
    output.add_clients(&client_ids, link_handler);

    output.add_pre_vte_instruction_to_multiple_clients(std::iter::once(1), "\u{1b}[?25l");
    output.add_post_vte_instruction_to_client(1, "\u{1b}[?25h");

    assert!(
        !output.has_rendered_assets(),
        "VTE instructions alone should not count as rendered assets"
    );
}

#[test]
fn test_has_rendered_assets_with_character_chunks() {
    let mut output = create_test_output();
    let client_ids = create_test_clients(1);
    let link_handler = Rc::new(RefCell::new(LinkHandler::new()));
    output.add_clients(&client_ids, link_handler);

    let chunk = create_character_chunk_from_str("Hello", 0, 0);
    output
        .add_character_chunks_to_client(1, vec![chunk])
        .unwrap();

    assert!(
        output.has_rendered_assets(),
        "Character chunks should count as rendered assets"
    );
}

#[test]
fn test_has_rendered_assets_with_sixel_chunks() {
    let mut output = create_test_output();
    let client_ids = create_test_clients(1);
    let link_handler = Rc::new(RefCell::new(LinkHandler::new()));
    output.add_clients(&client_ids, link_handler);

    let sixel_chunk = SixelImageChunk {
        cell_x: 0,
        cell_y: 0,
        sixel_image_pixel_x: 0,
        sixel_image_pixel_y: 0,
        sixel_image_pixel_width: 100,
        sixel_image_pixel_height: 100,
        sixel_image_id: 1,
    };
    output.add_sixel_image_chunks_to_multiple_clients(vec![sixel_chunk], std::iter::once(1));

    assert!(
        output.has_rendered_assets(),
        "Sixel chunks should count as rendered assets"
    );
}

#[test]
fn test_serialize_empty() {
    let mut output = create_test_output();
    let result = output.serialize().unwrap();
    assert!(
        result.is_empty(),
        "Serializing empty output should return empty HashMap"
    );
}

#[test]
fn test_serialize_single_client_simple_text() {
    let mut output = create_test_output();
    let client_ids = create_test_clients(1);
    let link_handler = Rc::new(RefCell::new(LinkHandler::new()));
    output.add_clients(&client_ids, link_handler);

    let chunk = create_character_chunk_from_str("Hello", 5, 10);
    output
        .add_character_chunks_to_client(1, vec![chunk])
        .unwrap();

    let result = output.serialize().unwrap();
    assert_eq!(result.len(), 1, "Should have one client in result");

    let client_output = result.get(&1).unwrap().ansi();
    // Verify contains goto instruction (y+1, x+1 for 1-indexed VTE)
    assert!(
        client_output.contains("\u{1b}[11;6H"),
        "Should contain goto instruction for position (5, 10)"
    );
    // Verify contains reset styles
    assert!(
        client_output.contains("\u{1b}[m"),
        "Should contain reset styles"
    );
    // Verify contains the text
    assert!(client_output.contains("Hello"), "Should contain the text");
}

#[test]
fn test_serialize_multiple_clients() {
    let mut output = create_test_output();
    let client_ids = create_test_clients(2);
    let link_handler = Rc::new(RefCell::new(LinkHandler::new()));
    output.add_clients(&client_ids, link_handler);

    let chunk1 = create_character_chunk_from_str("Hello", 0, 0);
    output
        .add_character_chunks_to_client(1, vec![chunk1])
        .unwrap();

    let chunk2 = create_character_chunk_from_str("World", 10, 10);
    output
        .add_character_chunks_to_client(2, vec![chunk2])
        .unwrap();

    let result = output.serialize().unwrap();
    assert_eq!(result.len(), 2, "Should have two clients in result");

    let client1_output = result.get(&1).unwrap().ansi();
    assert!(
        client1_output.contains("Hello"),
        "Client 1 should contain 'Hello'"
    );

    let client2_output = result.get(&2).unwrap().ansi();
    assert!(
        client2_output.contains("World"),
        "Client 2 should contain 'World'"
    );
}

#[test]
fn test_serialize_with_pre_and_post_vte_instructions() {
    let mut output = create_test_output();
    let client_ids = create_test_clients(1);
    let link_handler = Rc::new(RefCell::new(LinkHandler::new()));
    output.add_clients(&client_ids, link_handler);

    output.add_pre_vte_instruction_to_multiple_clients(std::iter::once(1), "\u{1b}[?1049h");
    let chunk = create_character_chunk_from_str("Test", 0, 0);
    output
        .add_character_chunks_to_client(1, vec![chunk])
        .unwrap();
    output.add_post_vte_instruction_to_client(1, "\u{1b}[?25h");

    let result = output.serialize().unwrap();
    let client_output = result.get(&1).unwrap().ansi();

    // Verify correct ordering
    let pre_vte_pos = client_output.find("\u{1b}[?1049h").unwrap();
    let text_pos = client_output.find("Test").unwrap();
    let post_vte_pos = client_output.find("\u{1b}[?25h").unwrap();

    assert!(
        pre_vte_pos < text_pos && text_pos < post_vte_pos,
        "Instructions should be in correct order: pre, content, post"
    );
}

#[test]
fn test_serialize_drains_state() {
    let mut output = create_test_output();
    let client_ids = create_test_clients(1);
    let link_handler = Rc::new(RefCell::new(LinkHandler::new()));
    output.add_clients(&client_ids, link_handler);

    let chunk = create_character_chunk_from_str("Hello", 0, 0);
    output
        .add_character_chunks_to_client(1, vec![chunk])
        .unwrap();

    assert!(output.is_dirty(), "Output should be dirty before serialize");

    let result1 = output.serialize().unwrap();
    assert_eq!(result1.len(), 1, "First serialize should return data");

    assert!(
        !output.is_dirty(),
        "Output should not be dirty after serialize"
    );

    let result2 = output.serialize().unwrap();
    assert!(
        result2.is_empty(),
        "Second serialize should return empty HashMap"
    );
}

#[test]
fn test_add_character_chunks_to_multiple_clients() {
    let mut output = create_test_output();
    let client_ids = create_test_clients(3);
    let link_handler = Rc::new(RefCell::new(LinkHandler::new()));
    output.add_clients(&client_ids, link_handler);

    let chunk = create_character_chunk_from_str("Test", 0, 0);
    output
        .add_character_chunks_to_multiple_clients(vec![chunk], client_ids.iter().copied())
        .unwrap();

    let result = output.serialize().unwrap();
    assert_eq!(result.len(), 3, "Should have three clients in result");

    for client_id in 1..=3 {
        let client_output = result.get(&client_id).unwrap().ansi();
        assert!(
            client_output.contains("Test"),
            "Client {} should contain the text",
            client_id
        );
    }
}

#[test]
fn test_add_sixel_image_chunks_to_multiple_clients() {
    let mut output = create_test_output();
    let client_ids = create_test_clients(2);
    let link_handler = Rc::new(RefCell::new(LinkHandler::new()));
    output.add_clients(&client_ids, link_handler);

    let sixel_chunk = SixelImageChunk {
        cell_x: 0,
        cell_y: 0,
        sixel_image_pixel_x: 0,
        sixel_image_pixel_y: 0,
        sixel_image_pixel_width: 100,
        sixel_image_pixel_height: 100,
        sixel_image_id: 1,
    };

    output
        .add_sixel_image_chunks_to_multiple_clients(vec![sixel_chunk], client_ids.iter().copied());

    assert!(
        output.has_rendered_assets(),
        "Output should have rendered assets"
    );
}

#[test]
fn test_character_chunk_new() {
    let terminal_chars: Vec<TerminalCharacter> = vec![TerminalCharacter::new('A')];

    let chunk = CharacterChunk::new(terminal_chars, 5, 10);

    assert_eq!(chunk.x, 5, "x should be set correctly");
    assert_eq!(chunk.y, 10, "y should be set correctly");
    assert_eq!(
        chunk.terminal_characters.len(),
        1,
        "Should have one character"
    );
}

#[test]
fn test_character_chunk_width() {
    let chunk = create_character_chunk_from_str("Hello", 0, 0);
    assert_eq!(chunk.width(), 5, "Width should be 5 for 'Hello'");

    // Test with wide characters
    let terminal_chars: Vec<TerminalCharacter> = vec![
        TerminalCharacter::new('a'),
        TerminalCharacter::new('中'),
        TerminalCharacter::new('b'),
    ];
    let chunk_wide = CharacterChunk::new(terminal_chars, 0, 0);
    assert_eq!(
        chunk_wide.width(),
        4,
        "Width should be 4 (1 + 2 + 1) for mixed characters"
    );
}

#[test]
fn test_output_buffer_update_line() {
    let mut buffer = OutputBuffer::default();
    buffer.clear(); // Clear the initial "update all lines" state

    buffer.update_line(5);

    assert!(
        buffer.changed_lines.contains(&5),
        "Changed lines should contain line 5"
    );
}

#[test]
fn test_output_buffer_update_all_lines() {
    let mut buffer = OutputBuffer::default();

    assert!(
        buffer.should_update_all_lines,
        "Should update all lines by default"
    );

    buffer.clear();
    assert!(
        !buffer.should_update_all_lines,
        "Should not update all lines after clear"
    );

    buffer.update_all_lines();
    assert!(
        buffer.should_update_all_lines,
        "Should update all lines after update_all_lines"
    );
}

#[test]
fn test_output_buffer_serialize() {
    let buffer = OutputBuffer::default();

    // Create a simple viewport with Row data
    let mut columns = Vec::new();
    columns.push(TerminalCharacter::new('A'));
    let row = Row::from_columns(columns);
    let viewport = vec![row];

    let result = buffer.serialize(&viewport, true, None).unwrap();

    // Should contain the character and newlines/carriage returns
    assert!(result.contains('A'), "Serialized output should contain 'A'");
    assert!(
        result.contains("\n\r"),
        "Serialized output should contain newlines"
    );
}

#[test]
fn test_output_buffer_changed_chunks_in_viewport_when_all_dirty() {
    let buffer = OutputBuffer::default();

    let mut columns = Vec::new();
    columns.push(TerminalCharacter::new('A'));
    let row = Row::from_columns(columns);
    let viewport = vec![row];

    let chunks = buffer.changed_chunks_in_viewport(&viewport, 10, 1, 0, 0);

    assert_eq!(
        chunks.len(),
        1,
        "Should return all lines when should_update_all_lines is true"
    );
}

#[test]
fn test_output_buffer_changed_chunks_in_viewport_partial() {
    let mut buffer = OutputBuffer::default();
    buffer.clear();

    // Mark only specific lines as changed
    buffer.update_line(2);
    buffer.update_line(5);
    buffer.update_line(7);

    let rows: Vec<Row> = (0..10)
        .map(|_| {
            let mut columns = Vec::new();
            columns.push(TerminalCharacter::new('A'));
            Row::from_columns(columns)
        })
        .collect();

    let chunks = buffer.changed_chunks_in_viewport(&rows, 10, 10, 0, 0);

    assert_eq!(chunks.len(), 3, "Should return only changed lines");
    assert_eq!(chunks[0].y, 2, "First chunk should be at line 2");
    assert_eq!(chunks[1].y, 5, "Second chunk should be at line 5");
    assert_eq!(chunks[2].y, 7, "Third chunk should be at line 7");
}

type KittyTestParts = (
    Rc<RefCell<KittyImageStore>>,
    Rc<RefCell<HashMap<ClientId, KittyHostCapability>>>,
    Rc<RefCell<HashMap<ClientId, HostKittyState>>>,
    Rc<RefCell<HashMap<ClientId, bool>>>,
);

fn create_test_kitty_parts() -> KittyTestParts {
    let kitty_image_store = Rc::new(RefCell::new(KittyImageStore::default()));
    let capabilities = Rc::new(RefCell::new(HashMap::new()));
    capabilities.borrow_mut().insert(
        1,
        KittyHostCapability {
            graphics: true,
            zlib: true,
        },
    );
    let host_state = Rc::new(RefCell::new(HashMap::new()));
    (
        kitty_image_store,
        capabilities,
        host_state,
        Rc::new(RefCell::new(HashMap::new())),
    )
}

fn create_test_kitty_parts_with_local_media() -> KittyTestParts {
    let parts = create_test_kitty_parts();
    parts.3.borrow_mut().insert(1, true);
    parts
}

fn create_test_kitty_output(parts: &KittyTestParts) -> Output {
    let sixel_image_store = Rc::new(RefCell::new(SixelImageStore::default()));
    let character_cell_size = Rc::new(RefCell::new(Some(SizeInPixels {
        height: 20,
        width: 10,
    })));
    Output::new(
        sixel_image_store,
        character_cell_size,
        true,
        true,
        parts.0.clone(),
        parts.1.clone(),
        parts.3.clone(),
        parts.2.clone(),
        Rc::new(RefCell::new(HashMap::new())),
    )
}

fn store_test_kitty_image(
    kitty_image_store: &Rc<RefCell<KittyImageStore>>,
    width: u32,
    height: u32,
) -> InternalImageId {
    kitty_image_store
        .borrow_mut()
        .store_image(DecodedImage {
            bytes: vec![255u8; (width * height * 4) as usize],
            width,
            height,
            format: KittyFormat::Rgba32,
        })
        .unwrap()
}

fn store_test_kitty_image_with_bytes(
    kitty_image_store: &Rc<RefCell<KittyImageStore>>,
    width: u32,
    height: u32,
    bytes: Vec<u8>,
) -> InternalImageId {
    kitty_image_store
        .borrow_mut()
        .store_image(DecodedImage {
            bytes,
            width,
            height,
            format: KittyFormat::Rgba32,
        })
        .unwrap()
}

fn kitty_transmit_control_and_payload(output: &str) -> (String, String) {
    let mut control = String::new();
    let mut payload = String::new();
    let mut search_start = 0;
    while let Some(position) = output[search_start..].find("\u{1b}_G") {
        let start = search_start + position + 3;
        let end = start + output[start..].find("\u{1b}\\").unwrap();
        let (apc_control, apc_payload) = output[start..end]
            .split_once(';')
            .unwrap_or((&output[start..end], ""));
        if apc_control.starts_with("a=t,") {
            control = apc_control.to_owned();
            payload.push_str(apc_payload);
        } else if apc_control.starts_with("q=2,m=") {
            payload.push_str(apc_payload);
        }
        search_start = end + 2;
    }
    (control, payload)
}

fn inflate_kitty_transmit_payload(payload_b64: &str) -> Vec<u8> {
    use base64::engine::general_purpose::STANDARD;
    use base64::Engine as _;
    use std::io::Read;
    let compressed = STANDARD.decode(payload_b64).unwrap();
    let mut inflated = Vec::new();
    flate2::read::ZlibDecoder::new(&compressed[..])
        .read_to_end(&mut inflated)
        .unwrap();
    inflated
}

fn kitty_chunk(
    internal_image_id: InternalImageId,
    placement_uid: u64,
    cell_x: usize,
    cell_y: usize,
) -> KittyImageChunk {
    KittyImageChunk {
        cell_x,
        cell_y,
        internal_image_id,
        source_px_x: 0,
        source_px_y: 0,
        source_px_width: 30,
        source_px_height: 40,
        cell_offset_x: 0,
        cell_offset_y: 0,
        z_index: 0,
        scaled_image: None,
        placement_uid,
    }
}

fn run_kitty_frame(parts: &KittyTestParts, chunks: Vec<KittyImageChunk>) -> String {
    let mut output = create_test_kitty_output(parts);
    let client_ids: HashSet<ClientId> = create_test_clients(1);
    let link_handler = Rc::new(RefCell::new(LinkHandler::new()));
    output.add_clients(&client_ids, link_handler);
    output.add_kitty_image_chunks_to_multiple_clients(
        PaneId::Terminal(1),
        chunks,
        std::iter::once(1),
    );
    output
        .serialize()
        .unwrap()
        .remove(&1)
        .map(|payload| payload.ansi().to_owned())
        .unwrap_or_default()
}

fn run_kitty_frame_for_panes(
    parts: &KittyTestParts,
    chunks_by_pane: Vec<(PaneId, Vec<KittyImageChunk>)>,
    visible_panes: HashSet<PaneId>,
) -> String {
    let mut output = create_test_kitty_output(parts);
    let client_ids: HashSet<ClientId> = create_test_clients(1);
    let link_handler = Rc::new(RefCell::new(LinkHandler::new()));
    output.add_clients(&client_ids, link_handler);
    output.set_kitty_visible_panes(1, visible_panes);
    for (pane_id, chunks) in chunks_by_pane {
        output.add_kitty_image_chunks_to_multiple_clients(pane_id, chunks, std::iter::once(1));
    }
    output
        .serialize()
        .unwrap()
        .remove(&1)
        .map(|payload| payload.ansi().to_owned())
        .unwrap_or_default()
}

fn run_kitty_frame_with_host_clear(parts: &KittyTestParts, chunks: Vec<KittyImageChunk>) -> String {
    let mut output = create_test_kitty_output(parts);
    let client_ids: HashSet<ClientId> = create_test_clients(1);
    let link_handler = Rc::new(RefCell::new(LinkHandler::new()));
    output.add_clients(&client_ids, link_handler);
    output.add_pre_vte_instruction_to_multiple_clients(std::iter::once(1), "\u{1b}[m\u{1b}[2J");
    output.mark_host_display_cleared_for_clients(std::iter::once(1));
    output.add_kitty_image_chunks_to_multiple_clients(
        PaneId::Terminal(1),
        chunks,
        std::iter::once(1),
    );
    output
        .serialize()
        .unwrap()
        .remove(&1)
        .map(|payload| payload.ansi().to_owned())
        .unwrap_or_default()
}

fn run_kitty_frame_with_unmarked_clear_string(
    parts: &KittyTestParts,
    chunks: Vec<KittyImageChunk>,
) -> String {
    let mut output = create_test_kitty_output(parts);
    let client_ids: HashSet<ClientId> = create_test_clients(1);
    let link_handler = Rc::new(RefCell::new(LinkHandler::new()));
    output.add_clients(&client_ids, link_handler);
    output.add_pre_vte_instruction_to_multiple_clients(std::iter::once(1), "\u{1b}[m\u{1b}[2J");
    output.add_kitty_image_chunks_to_multiple_clients(
        PaneId::Terminal(1),
        chunks,
        std::iter::once(1),
    );
    output
        .serialize()
        .unwrap()
        .remove(&1)
        .map(|payload| payload.ansi().to_owned())
        .unwrap_or_default()
}

#[test]
fn kitty_transmit_only_once_across_frames() {
    let parts = create_test_kitty_parts();
    let internal = store_test_kitty_image(&parts.0, 30, 40);
    let frame_a = run_kitty_frame(&parts, vec![kitty_chunk(internal, 1, 0, 0)]);
    let frame_b = run_kitty_frame(&parts, vec![kitty_chunk(internal, 1, 0, 0)]);
    let combined = format!("{}{}", frame_a, frame_b);
    assert_eq!(combined.matches("\u{1b}_Ga=t").count(), 1);
    assert!(!frame_b.contains("\u{1b}_G"));
}

fn kitty_media_reference(frame: &str) -> (char, PathBuf, usize) {
    let start = frame
        .find("\u{1b}_Ga=t,q=2,f=32,t=")
        .expect("no transmission");
    let end = frame[start..].find("\u{1b}\\").unwrap() + start;
    let command = &frame[start + 3..end];
    let (control, payload) = command.split_once(';').unwrap();
    let mut medium = ' ';
    let mut size = 0usize;
    for pair in control.split(',') {
        match pair.split_once('=') {
            Some(("t", value)) => medium = value.chars().next().unwrap(),
            Some(("S", value)) => size = value.parse().unwrap(),
            _ => {},
        }
    }
    let name = String::from_utf8(BASE64_ENCODER.decode(payload).unwrap()).unwrap();
    let path = match medium {
        's' => Path::new("/dev/shm").join(name.trim_start_matches('/')),
        _ => PathBuf::from(name),
    };
    (medium, path, size)
}

#[test]
fn kitty_local_media_writes_the_pixels_to_a_file_the_client_can_read() {
    let parts = create_test_kitty_parts_with_local_media();
    let internal = store_test_kitty_image(&parts.0, 30, 40);
    let frame = run_kitty_frame(&parts, vec![kitty_chunk(internal, 1, 0, 0)]);

    assert!(!frame.contains("t=d"), "{}", frame);
    assert!(!frame.contains("m=1"), "local media is never chunked");
    let (medium, path, size) = kitty_media_reference(&frame);
    assert!(
        medium == 's' || medium == 't',
        "unexpected medium {}",
        medium
    );
    assert!(
        path.to_string_lossy().contains("tty-graphics-protocol"),
        "a client is only allowed to delete a {:?} file",
        path
    );
    assert_eq!(size, 30 * 40 * 4);

    let written = std::fs::read(&path).expect("the media file is missing");
    assert_eq!(written.len(), size);
    assert!(written.iter().all(|byte| *byte == 255));
    let _ = std::fs::remove_file(&path);
}

#[test]
fn kitty_local_media_carries_the_scaled_variant_when_the_chunk_names_one() {
    let parts = create_test_kitty_parts_with_local_media();
    let internal = store_test_kitty_image(&parts.0, 30, 40);
    let key = ScaledImageKey {
        source: PixelRect {
            x: 0,
            y: 0,
            width: 30,
            height: 40,
        },
        size: (20, 30),
    };
    parts
        .0
        .borrow_mut()
        .add_scaled_variant(internal, key, vec![7u8; 20 * 30 * 4]);
    let mut chunk = kitty_chunk(internal, 1, 0, 0);
    chunk.scaled_image = Some(key);

    let frame = run_kitty_frame(&parts, vec![chunk]);
    let (_, path, size) = kitty_media_reference(&frame);
    assert_eq!(size, 20 * 30 * 4);
    let written = std::fs::read(&path).expect("the media file is missing");
    assert!(
        written.iter().all(|byte| *byte == 7),
        "the full-size raster was written instead of the variant"
    );
    let _ = std::fs::remove_file(&path);
}

#[test]
fn kitty_local_media_files_of_a_departed_client_are_reaped() {
    let parts = create_test_kitty_parts_with_local_media();
    let internal = store_test_kitty_image(&parts.0, 4, 4);
    let frame = run_kitty_frame(&parts, vec![kitty_chunk(internal, 1, 0, 0)]);
    let (_, path, _) = kitty_media_reference(&frame);
    assert!(path.exists());

    parts.2.borrow_mut().get_mut(&1).unwrap().release_media();
    assert!(!path.exists(), "{:?} outlived the client", path);
}

#[test]
fn kitty_local_media_is_reaped_when_the_image_leaves_the_store() {
    let parts = create_test_kitty_parts_with_local_media();
    let internal = store_test_kitty_image(&parts.0, 4, 4);
    let frame = run_kitty_frame(&parts, vec![kitty_chunk(internal, 1, 0, 0)]);
    let (_, path, _) = kitty_media_reference(&frame);
    assert!(path.exists());

    parts.0.borrow_mut().free(internal);
    let frame = run_kitty_frame(&parts, vec![]);
    assert!(
        frame.contains("\u{1b}_Ga=d,q=2,d=I,"),
        "the host must be told the image is gone, got {:?}",
        frame
    );
    assert!(!path.exists(), "{:?} outlived the image it carried", path);
}

#[test]
fn kitty_local_media_is_reaped_when_the_host_display_is_cleared() {
    let parts = create_test_kitty_parts_with_local_media();
    let internal = store_test_kitty_image(&parts.0, 4, 4);
    let frame = run_kitty_frame(&parts, vec![kitty_chunk(internal, 1, 0, 0)]);
    let (_, path, _) = kitty_media_reference(&frame);
    assert!(path.exists());

    run_kitty_frame_with_host_clear(&parts, vec![kitty_chunk(internal, 1, 0, 0)]);
    assert!(
        !path.exists(),
        "{:?} outlived the display it was written for",
        path
    );
}

#[test]
fn a_client_without_local_media_still_gets_base64() {
    let parts = create_test_kitty_parts();
    let internal = store_test_kitty_image(&parts.0, 4, 4);
    let frame = run_kitty_frame(&parts, vec![kitty_chunk(internal, 1, 0, 0)]);
    assert!(frame.contains("\u{1b}_Ga=t,q=2,f=32,o=z,t=d,"), "{}", frame);
}

#[test]
fn kitty_transmit_payload_is_zlib_compressed_rgba() {
    let parts = create_test_kitty_parts();
    let internal = store_test_kitty_image(&parts.0, 30, 40);
    let output = run_kitty_frame(&parts, vec![kitty_chunk(internal, 1, 0, 0)]);
    let (control, payload) = kitty_transmit_control_and_payload(&output);
    assert!(control.starts_with("a=t,q=2,f=32,o=z,t=d,i=2000000000,s=30,v=40,m="));
    assert!(payload.len() < 30 * 40 * 4);
    assert_eq!(
        inflate_kitty_transmit_payload(&payload),
        vec![255u8; 30 * 40 * 4]
    );
}

fn decode_kitty_transmit_payload(payload_b64: &str) -> Vec<u8> {
    use base64::engine::general_purpose::STANDARD;
    use base64::Engine as _;
    STANDARD.decode(payload_b64).unwrap()
}

#[test]
fn kitty_transmit_payload_is_raw_rgba_when_host_lacks_zlib() {
    let parts = create_test_kitty_parts();
    parts.1.borrow_mut().insert(
        1,
        KittyHostCapability {
            graphics: true,
            zlib: false,
        },
    );
    let internal = store_test_kitty_image(&parts.0, 30, 40);
    let output = run_kitty_frame(&parts, vec![kitty_chunk(internal, 1, 0, 0)]);
    let (control, payload) = kitty_transmit_control_and_payload(&output);
    assert!(control.starts_with("a=t,q=2,f=32,t=d,i=2000000000,s=30,v=40,m="));
    assert!(!output.contains("o=z"));
    assert_eq!(
        decode_kitty_transmit_payload(&payload),
        vec![255u8; 30 * 40 * 4]
    );
}

#[test]
fn kitty_transmit_compression_follows_each_client_capability() {
    let parts = create_test_kitty_parts();
    parts.1.borrow_mut().insert(
        2,
        KittyHostCapability {
            graphics: true,
            zlib: false,
        },
    );
    let internal = store_test_kitty_image(&parts.0, 30, 40);
    let mut output = create_test_kitty_output(&parts);
    let client_ids: HashSet<ClientId> = create_test_clients(2);
    let link_handler = Rc::new(RefCell::new(LinkHandler::new()));
    output.add_clients(&client_ids, link_handler);
    for client_id in [1, 2] {
        output.add_kitty_image_chunks_to_multiple_clients(
            PaneId::Terminal(1),
            vec![kitty_chunk(internal, 1, 0, 0)],
            std::iter::once(client_id),
        );
    }
    let mut frames = output.serialize().unwrap();
    let compressed_frame = frames.remove(&1).unwrap();
    let raw_frame = frames.remove(&2).unwrap();

    let (compressed_control, compressed_payload) =
        kitty_transmit_control_and_payload(compressed_frame.ansi());
    assert!(compressed_control.starts_with("a=t,q=2,f=32,o=z,t=d,"));
    assert_eq!(
        inflate_kitty_transmit_payload(&compressed_payload),
        vec![255u8; 30 * 40 * 4]
    );

    let (raw_control, raw_payload) = kitty_transmit_control_and_payload(raw_frame.ansi());
    assert!(raw_control.starts_with("a=t,q=2,f=32,t=d,"));
    assert_eq!(
        decode_kitty_transmit_payload(&raw_payload),
        vec![255u8; 30 * 40 * 4]
    );
}

#[test]
fn kitty_transmit_chunks_incompressible_payload() {
    let parts = create_test_kitty_parts();
    let mut state: u32 = 0x9e37_79b9;
    let rgba: Vec<u8> = (0..64 * 64 * 4)
        .map(|_| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 24) as u8
        })
        .collect();
    let internal = store_test_kitty_image_with_bytes(&parts.0, 64, 64, rgba.clone());
    let mut chunk = kitty_chunk(internal, 1, 0, 0);
    chunk.source_px_width = 64;
    chunk.source_px_height = 64;
    let output = run_kitty_frame(&parts, vec![chunk]);
    assert!(output.contains("\u{1b}_Ga=t,q=2,f=32,o=z,t=d,i=2000000000,s=64,v=64,m=1;"));
    assert!(output.contains("\u{1b}_Gq=2,m=1;"));
    assert!(output.contains("\u{1b}_Gq=2,m=0;"));
    let (_, payload) = kitty_transmit_control_and_payload(&output);
    assert_eq!(inflate_kitty_transmit_payload(&payload), rgba);
}

#[test]
fn kitty_placement_bytes_with_negative_z() {
    let parts = create_test_kitty_parts();
    let internal = store_test_kitty_image(&parts.0, 30, 40);
    let mut chunk = kitty_chunk(internal, 1, 5, 3);
    chunk.z_index = -1;
    let output = run_kitty_frame(&parts, vec![chunk]);
    assert!(output.contains("\u{1b}_Ga=t,q=2,f=32,o=z,t=d,i=2000000000,s=30,v=40,m=0;"));
    let placement = "\u{1b}[4;6H\u{1b}[m\u{1b}_Ga=p,q=2,i=2000000000,p=1,x=0,y=0,w=30,h=40,X=0,Y=0,z=-1,C=1\u{1b}\\";
    assert!(output.contains(placement));
    let save_position = output.find("\u{1b}[s").unwrap();
    let transmit_position = output.find("\u{1b}_Ga=t").unwrap();
    let restore_position = output.rfind("\u{1b}[u").unwrap();
    assert!(save_position < transmit_position);
    assert!(transmit_position < restore_position);
}

#[test]
fn kitty_host_display_clear_forces_replacement_next_frame() {
    let parts = create_test_kitty_parts();
    let internal = store_test_kitty_image(&parts.0, 30, 40);
    let frame_1 = run_kitty_frame(&parts, vec![kitty_chunk(internal, 1, 0, 0)]);
    assert_eq!(frame_1.matches("\u{1b}_Ga=p,q=2,").count(), 1);

    let frame_2 = run_kitty_frame(&parts, vec![kitty_chunk(internal, 1, 0, 0)]);
    assert!(!frame_2.contains("\u{1b}_Ga=p,q=2,"));

    let frame_3 = run_kitty_frame_with_host_clear(&parts, vec![kitty_chunk(internal, 1, 0, 0)]);
    assert!(
        frame_3.contains("\u{1b}[2J"),
        "frame must carry the host clear"
    );
    assert_eq!(
        frame_3.matches("\u{1b}_Ga=t").count(),
        1,
        "a host display clear must force the image to be re-transmitted (host may drop image data on 2J)"
    );
    assert_eq!(
        frame_3.matches("\u{1b}_Ga=p,q=2,").count(),
        1,
        "a host display clear must force the placement to be re-emitted"
    );
    let clear_pos = frame_3.find("\u{1b}[2J").unwrap();
    let transmit_pos = frame_3.find("\u{1b}_Ga=t").unwrap();
    let place_pos = frame_3.find("\u{1b}_Ga=p,q=2,").unwrap();
    assert!(
        clear_pos < transmit_pos && transmit_pos < place_pos,
        "after a host clear the order must be 2J, then re-transmit, then re-place"
    );
}

#[test]
fn kitty_clear_string_without_explicit_mark_does_not_invalidate_host_state() {
    let parts = create_test_kitty_parts();
    let internal = store_test_kitty_image(&parts.0, 30, 40);
    let frame_1 = run_kitty_frame(&parts, vec![kitty_chunk(internal, 1, 0, 0)]);
    assert_eq!(frame_1.matches("\u{1b}_Ga=t").count(), 1);

    let frame_2 =
        run_kitty_frame_with_unmarked_clear_string(&parts, vec![kitty_chunk(internal, 1, 0, 0)]);
    assert!(
        frame_2.contains("\u{1b}[2J"),
        "frame must carry the clear string"
    );
    assert!(
        !frame_2.contains("\u{1b}_G"),
        "host state invalidation must depend on the explicit flag, not on byte sniffing"
    );
}

#[test]
fn kitty_diff_move_remove_free_retransmit() {
    let parts = create_test_kitty_parts();
    let internal = store_test_kitty_image(&parts.0, 30, 40);
    let frame_1 = run_kitty_frame(&parts, vec![kitty_chunk(internal, 1, 2, 2)]);
    assert_eq!(frame_1.matches("\u{1b}_Ga=t").count(), 1);
    assert!(frame_1.contains("\u{1b}_Ga=p,q=2,i=2000000000,p=1,"));
    let frame_2 = run_kitty_frame(&parts, vec![kitty_chunk(internal, 1, 2, 5)]);
    assert!(frame_2.contains("\u{1b}_Ga=p,q=2,i=2000000000,p=1,"));
    assert!(!frame_2.contains("a=d"));
    assert!(!frame_2.contains("\u{1b}_Ga=t"));
    let frame_3 = run_kitty_frame(&parts, vec![]);
    assert!(frame_3.contains("\u{1b}_Ga=d,q=2,d=i,i=2000000000,p=1\u{1b}\\"));
    assert!(!frame_3.contains("d=I"));
    parts.0.borrow_mut().free(internal);
    let frame_4 = run_kitty_frame(&parts, vec![]);
    assert!(frame_4.contains("\u{1b}_Ga=d,q=2,d=I,i=2000000000\u{1b}\\"));
    let new_internal = store_test_kitty_image(&parts.0, 30, 40);
    let frame_5 = run_kitty_frame(&parts, vec![kitty_chunk(new_internal, 2, 0, 0)]);
    assert!(frame_5.contains("\u{1b}_Ga=t,q=2,f=32,o=z,t=d,i=2000000001,"));
}

#[test]
fn kitty_placements_of_pane_dropped_from_visible_set_are_deleted() {
    let parts = create_test_kitty_parts();
    let internal = store_test_kitty_image(&parts.0, 30, 40);
    let both_panes_visible: HashSet<PaneId> = [PaneId::Terminal(1), PaneId::Terminal(2)]
        .into_iter()
        .collect();
    let frame_1 = run_kitty_frame_for_panes(
        &parts,
        vec![
            (PaneId::Terminal(1), vec![kitty_chunk(internal, 1, 0, 0)]),
            (PaneId::Terminal(2), vec![kitty_chunk(internal, 2, 0, 10)]),
        ],
        both_panes_visible,
    );
    assert_eq!(frame_1.matches("\u{1b}_Ga=p,q=2,").count(), 2);
    assert!(!frame_1.contains("a=d"));

    let only_second_pane_visible: HashSet<PaneId> = [PaneId::Terminal(2)].into_iter().collect();
    let frame_2 = run_kitty_frame_for_panes(
        &parts,
        vec![(PaneId::Terminal(2), vec![kitty_chunk(internal, 2, 0, 10)])],
        only_second_pane_visible,
    );
    assert_eq!(
        frame_2.matches("\u{1b}_Ga=d,q=2,d=i,").count(),
        1,
        "the placement of the pane that left the visible set must be deleted"
    );
    assert!(
        frame_2.contains("\u{1b}_Ga=d,q=2,d=i,i=2000000000,p=1\u{1b}\\"),
        "the deleted placement must be the one belonging to the invisible pane"
    );
}

#[test]
fn kitty_capability_gating_suppresses_all_apc() {
    let parts_with_false = create_test_kitty_parts();
    parts_with_false
        .1
        .borrow_mut()
        .insert(1, KittyHostCapability::default());
    let internal = store_test_kitty_image(&parts_with_false.0, 30, 40);
    let output = run_kitty_frame(&parts_with_false, vec![kitty_chunk(internal, 1, 0, 0)]);
    assert!(!output.contains("\u{1b}_G"));
    assert!(!parts_with_false.2.borrow().contains_key(&1));

    let parts_with_absent = create_test_kitty_parts();
    parts_with_absent.1.borrow_mut().clear();
    let internal = store_test_kitty_image(&parts_with_absent.0, 30, 40);
    let output = run_kitty_frame(&parts_with_absent, vec![kitty_chunk(internal, 1, 0, 0)]);
    assert!(!output.contains("\u{1b}_G"));
    assert!(!parts_with_absent.2.borrow().contains_key(&1));
}

#[test]
fn is_dirty_with_kitty_chunks_and_pending_deletes() {
    let parts = create_test_kitty_parts();
    let internal = store_test_kitty_image(&parts.0, 30, 40);
    let mut output = create_test_kitty_output(&parts);
    let client_ids = create_test_clients(1);
    let link_handler = Rc::new(RefCell::new(LinkHandler::new()));
    output.add_clients(&client_ids, link_handler);
    output.add_kitty_image_chunks_to_multiple_clients(
        PaneId::Terminal(1),
        vec![kitty_chunk(internal, 1, 0, 0)],
        std::iter::once(1),
    );
    assert!(output.is_dirty());
    assert!(output.has_rendered_assets());

    let pending_parts = create_test_kitty_parts();
    let mut transmitted = HashMap::new();
    transmitted.insert((1 as InternalImageId, None), 2_000_000_000u32);
    pending_parts.2.borrow_mut().insert(
        1,
        HostKittyState {
            transmitted,
            ..Default::default()
        },
    );
    let pending_output = create_test_kitty_output(&pending_parts);
    assert!(pending_output.is_dirty());
}

fn extract_kitty_commands(output: &str) -> Vec<Vec<u8>> {
    let bytes = output.as_bytes();
    let mut commands = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == 0x1b
            && index + 2 < bytes.len()
            && bytes[index + 1] == b'_'
            && bytes[index + 2] == b'G'
        {
            let body_start = index + 3;
            let mut end = body_start;
            while end + 1 < bytes.len() && !(bytes[end] == 0x1b && bytes[end + 1] == b'\\') {
                end += 1;
            }
            commands.push(bytes[body_start..end].to_vec());
            index = end + 2;
        } else {
            index += 1;
        }
    }
    commands
}

#[test]
fn kitty_emitted_bytes_roundtrip_through_our_parser() {
    let parts = create_test_kitty_parts();
    let internal = store_test_kitty_image(&parts.0, 40, 80);
    let mut chunk = kitty_chunk(internal, 1, 2, 3);
    chunk.source_px_x = 5;
    chunk.source_px_y = 7;
    chunk.source_px_width = 20;
    chunk.source_px_height = 40;
    chunk.cell_offset_x = 3;
    chunk.cell_offset_y = 4;
    chunk.z_index = -1;
    let output = run_kitty_frame(&parts, vec![chunk.clone()]);
    let commands = extract_kitty_commands(&output);
    assert!(
        !commands.is_empty(),
        "expected at least one emitted kitty command"
    );

    let mut parser = KittyCommandParser::new();
    let mut decoded_image: Option<(u32, u32, KittyFormat, usize)> = None;
    let mut placement: Option<crate::panes::kitty_graphics::parser::KittyCommand> = None;
    for raw in &commands {
        match parser.parse(raw) {
            Some(Ok(command)) => match command.action {
                KittyAction::Transmit => {
                    let image = command
                        .image
                        .as_ref()
                        .expect("transmit command must carry decoded image data");
                    decoded_image =
                        Some((image.width, image.height, image.format, image.bytes.len()));
                },
                KittyAction::Display => placement = Some(command),
                _ => {},
            },
            Some(Err(err)) => panic!("emitted command failed to parse: {:?}", err.code),
            None => {},
        }
    }

    let (width, height, format, byte_len) =
        decoded_image.expect("transmit round-trip produced no decoded image");
    assert_eq!((width, height), (40, 80));
    assert_eq!(format, KittyFormat::Rgba32);
    assert_eq!(byte_len, (40 * 80 * 4) as usize);

    let placement = placement.expect("no placement command round-tripped");
    assert_eq!(placement.source_x, chunk.source_px_x as u32);
    assert_eq!(placement.source_y, chunk.source_px_y as u32);
    assert_eq!(placement.source_w, chunk.source_px_width as u32);
    assert_eq!(placement.source_h, chunk.source_px_height as u32);
    assert_eq!(placement.cell_offset_x, chunk.cell_offset_x);
    assert_eq!(placement.cell_offset_y, chunk.cell_offset_y);
    assert_eq!(placement.z_index, chunk.z_index);
    assert!(placement.suppress_cursor_movement);
}

#[test]
fn kitty_host_ids_stay_within_signed_32_bit_range() {
    let parts = create_test_kitty_parts();
    for id in 0..8u64 {
        let internal = store_test_kitty_image(&parts.0, 4, 4);
        let output = run_kitty_frame(&parts, vec![kitty_chunk(internal, id, 0, 0)]);
        for command in extract_kitty_commands(&output) {
            let text = String::from_utf8(command).unwrap();
            for segment in text.split([',', ';']) {
                if let Some(value) = segment.strip_prefix("i=") {
                    let numeric: i64 = value.parse().unwrap();
                    assert!(
                        numeric <= i32::MAX as i64,
                        "host image id {} exceeds signed 32-bit range (Konsole parses with toInt)",
                        numeric
                    );
                }
                if let Some(value) = segment.strip_prefix("p=") {
                    let numeric: i64 = value.parse().unwrap();
                    assert!(
                        numeric <= i32::MAX as i64,
                        "host placement id {} exceeds signed 32-bit range",
                        numeric
                    );
                }
            }
        }
    }
}

#[test]
fn kitty_cropped_placements_preserve_pixels_after_cell_resize() {
    use crate::panes::kitty_graphics::grid_state::{KittyGrid, KittyVerticalAnchor};
    use crate::panes::kitty_graphics::parser::KittyCommand;

    let colors = [
        [255, 0, 0, 255],
        [0, 255, 0, 255],
        [0, 0, 255, 255],
        [255; 4],
    ];
    for scaled in [false, true] {
        let parts = create_test_kitty_parts();
        let cell = Rc::new(RefCell::new(Some(SizeInPixels {
            width: 10,
            height: 20,
        })));
        let mut grid = KittyGrid::new(cell.clone(), parts.0.clone());
        let image = DecodedImage {
            bytes: (0..40)
                .flat_map(|y| (0..20).flat_map(move |x| colors[y / 20 * 2 + x / 10]))
                .collect(),
            width: 20,
            height: 40,
            format: KittyFormat::Rgba32,
        };
        let image_id = grid
            .transmit(
                &KittyCommand {
                    image_id: Some(1),
                    ..Default::default()
                },
                image,
            )
            .unwrap();
        let internal = grid.pane_image_id_map()[&image_id];
        for i in 0..4 {
            let command = KittyCommand {
                image_id: Some(image_id),
                placement_id: Some(i as u32 + 1),
                source_x: (i % 2 * 10) as u32,
                source_y: (i / 2 * 20) as u32,
                source_w: 10,
                source_h: 20,
                columns: u32::from(scaled),
                rows: u32::from(scaled),
                ..Default::default()
            };
            grid.place(
                image_id,
                internal,
                &command,
                (i * 20, 0),
                cell.borrow().unwrap(),
                KittyVerticalAnchor {
                    canonical_line: 0,
                    offset_px_from_line_start: 0,
                },
            )
            .unwrap();
        }
        let mut host_images = HashMap::new();
        let mut host_placements = std::collections::BTreeMap::<u32, KittyCommand>::new();
        for size in [(10, 20), (15, 30)] {
            *cell.borrow_mut() = Some(SizeInPixels {
                width: size.0,
                height: size.1,
            });
            grid.character_cell_size_possibly_changed();
            let chunks = grid.viewport_kitty_chunks(20, 0, 50, 0, 0);
            let output = run_kitty_frame(&parts, chunks);
            let mut parser = KittyCommandParser::new();
            for raw in extract_kitty_commands(&output) {
                if let Some(command) = parser.parse(&raw) {
                    let command = command.unwrap();
                    match command.action {
                        KittyAction::Transmit => {
                            host_images.insert(command.image_id.unwrap(), command.image.unwrap());
                        },
                        KittyAction::Display => {
                            host_placements.insert(command.placement_id.unwrap(), command);
                        },
                        KittyAction::Delete => {
                            let id = command.image_id.unwrap();
                            host_images.remove(&id);
                            host_placements.retain(|_, placement| placement.image_id != Some(id));
                        },
                        _ => {},
                    }
                }
            }
            assert_eq!(host_placements.len(), 4);
            assert_eq!(host_images.len(), if scaled { 4 } else { 1 });
            for (i, command) in host_placements.values().enumerate() {
                let image = &host_images[&command.image_id.unwrap()];
                let expected_size = if scaled { size } else { (10, 20) };
                assert_eq!(
                    (command.source_w as usize, command.source_h as usize),
                    expected_size
                );
                for y in command.source_y..command.source_y + command.source_h {
                    for x in command.source_x..command.source_x + command.source_w {
                        let offset = ((y * image.width + x) * 4) as usize;
                        assert_eq!(
                            &image.bytes[offset..offset + 4],
                            &colors[i],
                            "scaled={scaled}, cell={size:?}, placement={i}"
                        );
                    }
                }
            }
            let scaled_bytes = if scaled { 4 * size.0 * size.1 * 4 } else { 0 };
            assert_eq!(parts.0.borrow().total_bytes(), 20 * 40 * 4 + scaled_bytes);
        }
    }
}

mod blink_serialization {
    use crate::panes::terminal_character::{AnsiCode, DEFAULT_STYLES, RESET_STYLES};

    fn emitted(fast: Option<AnsiCode>, slow: Option<AnsiCode>) -> String {
        format!("{}", DEFAULT_STYLES.blink_fast(fast).blink_slow(slow))
    }

    #[test]
    fn the_shared_blink_cancel_is_emitted_once_and_never_after_an_on() {
        let on = Some(AnsiCode::On);
        let reset = Some(AnsiCode::Reset);
        for (fast, slow, expected) in [
            (None, None, ""),
            (None, on, "\u{1b}[5m"),
            (None, reset, "\u{1b}[25m"),
            (on, None, "\u{1b}[6m"),
            (on, on, "\u{1b}[6m\u{1b}[5m"),
            (on, reset, "\u{1b}[25m\u{1b}[6m"),
            (reset, None, "\u{1b}[25m"),
            (reset, on, "\u{1b}[25m\u{1b}[5m"),
            (reset, reset, "\u{1b}[25m"),
        ] {
            assert_eq!(
                emitted(fast, slow),
                expected,
                "fast={:?} slow={:?}",
                fast,
                slow
            );
        }
    }

    #[test]
    fn a_fast_blink_only_style_no_longer_cancels_itself() {
        let emitted = format!("{}", RESET_STYLES.blink_fast(Some(AnsiCode::On)));
        let at = emitted.find("\u{1b}[6m").expect("the fast blink code");
        assert!(!emitted[at..].contains("\u{1b}[25m"), "{:?}", emitted);
        assert_eq!(emitted.matches("\u{1b}[25m").count(), 1, "{:?}", emitted);
    }

    #[test]
    fn a_slow_blink_only_style_emits_what_it_always_emitted() {
        let emitted = format!("{}", RESET_STYLES.blink_slow(Some(AnsiCode::On)));
        assert!(emitted.contains("\u{1b}[25m\u{1b}[5m"), "{:?}", emitted);
        assert_eq!(emitted.matches("\u{1b}[25m").count(), 1, "{:?}", emitted);
    }

    #[test]
    fn the_cancel_shared_by_bold_and_dim_reasserts_bold() {
        let emitted = format!(
            "{}",
            RESET_STYLES
                .bold(Some(AnsiCode::On))
                .dim(Some(AnsiCode::Reset))
        );
        let last_cancel = emitted.rfind("\u{1b}[22m").expect("the shared cancel");
        assert!(
            emitted[last_cancel..].contains("\u{1b}[1m"),
            "{:?}",
            emitted
        );
    }
}

const FAMILY: &str = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}";

fn cells_of(parts: &[(&str, usize)]) -> Vec<TerminalCharacter> {
    parts
        .iter()
        .map(|(text, width)| {
            TerminalCharacter::from_cluster(text, *width, Default::default()).unwrap()
        })
        .collect()
}

fn family_cells() -> Vec<TerminalCharacter> {
    cells_of(&[
        ("\u{1F468}\u{200D}", 2),
        ("\u{1F469}\u{200D}", 2),
        ("\u{1F467}", 2),
    ])
}

fn ansi_for(chunk: CharacterChunk, max_size: Option<Size>) -> String {
    super::super::serialize_chunks(vec![chunk], None, None, None, true, true, max_size, None)
        .unwrap()
}

fn grouped_chunk(cells: Vec<TerminalCharacter>, x: usize, y: usize) -> CharacterChunk {
    let mut chunk = CharacterChunk::new(cells, x, y);
    chunk.may_have_groups = true;
    chunk
}

#[test]
fn a_plain_ascii_chunk_serializes_exactly_as_before() {
    let output = ansi_for(create_character_chunk_from_str("abc", 2, 1), None);
    assert_eq!(output, "\u{1b}[2;3H\u{1b}[mabc");
}

#[test]
fn a_cell_with_combining_marks_is_written_without_erase_or_column_moves() {
    let output = ansi_for(
        CharacterChunk::new(cells_of(&[("e\u{0301}\u{0302}", 1), ("x", 1)]), 0, 0),
        None,
    );
    assert_eq!(output, "\u{1b}[1;1H\u{1b}[me\u{0301}\u{0302}x");
}

#[test]
fn a_warning_sign_with_vs16_depends_on_its_stored_width() {
    let narrow = ansi_for(
        CharacterChunk::new(cells_of(&[("\u{26A0}\u{FE0F}", 1)]), 0, 0),
        None,
    );
    assert_eq!(narrow, "\u{1b}[1;1H\u{1b}[m\u{26A0}");
    let wide = ansi_for(
        CharacterChunk::new(cells_of(&[("\u{26A0}\u{FE0F}", 2)]), 0, 0),
        None,
    );
    assert_eq!(
        wide,
        "\u{1b}[1;1H\u{1b}[m\u{1b}[2X\u{26A0}\u{FE0F}\u{1b}[3G"
    );
}

#[test]
fn a_family_group_is_erased_written_and_followed_by_a_column_move() {
    let mut cells = cells_of(&[("a", 1)]);
    cells.extend(family_cells());
    cells.extend(cells_of(&[("b", 1)]));
    let output = ansi_for(grouped_chunk(cells, 4, 0), None);
    assert_eq!(
        output,
        format!("\u{1b}[1;5H\u{1b}[ma\u{1b}[6X{}\u{1b}[12Gb", FAMILY)
    );
}

#[test]
fn skin_tone_flag_and_conjunct_groups_are_complex_units() {
    for (parts, text, columns) in [
        (
            vec![("\u{1F44D}", 2), ("\u{1F3FD}", 2)],
            "\u{1F44D}\u{1F3FD}",
            4,
        ),
        (
            vec![("\u{1F1E9}", 1), ("\u{1F1EA}", 1)],
            "\u{1F1E9}\u{1F1EA}",
            2,
        ),
        (
            vec![("\u{0915}\u{094D}", 1), ("\u{0937}", 1)],
            "\u{0915}\u{094D}\u{0937}",
            2,
        ),
    ] {
        let output = ansi_for(grouped_chunk(cells_of(&parts), 0, 0), None);
        assert_eq!(
            output,
            format!(
                "\u{1b}[1;1H\u{1b}[m\u{1b}[{}X{}\u{1b}[{}G",
                columns,
                text,
                columns + 1
            )
        );
    }
}

#[test]
fn a_row_without_the_group_flag_never_groups() {
    let output = ansi_for(CharacterChunk::new(family_cells(), 0, 0), None);
    assert!(!output.contains("\u{1b}[6X"), "output={:?}", output);
}

#[test]
fn cells_with_different_styles_are_not_grouped() {
    let mut cells = family_cells();
    cells[1]
        .styles
        .update(|styles| styles.bold = Some(crate::panes::terminal_character::AnsiCode::On));
    let output = ansi_for(grouped_chunk(cells, 0, 0), None);
    assert!(!output.contains("\u{1b}[6X"), "output={:?}", output);
}

#[test]
fn a_group_with_its_middle_overwritten_is_drawn_as_separate_units() {
    let cells = cells_of(&[("\u{1F468}\u{200D}", 2), ("x", 1), ("\u{1F467}", 2)]);
    let output = ansi_for(grouped_chunk(cells, 0, 0), None);
    assert!(!output.contains('X'), "output={:?}", output);
    assert!(output.ends_with("\u{1F468}\u{200D}x\u{1F467}"));
}

#[test]
fn a_selection_covering_a_group_keeps_it_grouped() {
    let mut chunk = grouped_chunk(family_cells(), 0, 0);
    let mut selection = crate::panes::Selection::default();
    selection.start(zellij_utils::position::Position::new(0, 0));
    selection.end(zellij_utils::position::Position::new(0, 6));
    chunk.add_selection_and_colors(
        super::super::HighlightSelection {
            selection,
            bg: Some(AnsiCode::ColorIndex(4)),
            fg: Some(AnsiCode::ColorIndex(7)),
            bold: false,
            italic: false,
            underline: false,
            layer: zellij_utils::data::HighlightLayer::ActionFeedback,
        },
        0,
        0,
    );
    let output = ansi_for(chunk, None);
    assert!(
        output.contains(&format!("\u{1b}[6X{}\u{1b}[7G", FAMILY)),
        "output={:?}",
        output
    );
}

#[test]
fn the_size_cut_off_never_cuts_a_unit() {
    let mut cells = cells_of(&[("a", 1)]);
    cells.extend(family_cells());
    let output = ansi_for(grouped_chunk(cells, 0, 0), Some(Size { rows: 5, cols: 4 }));
    assert_eq!(output, "\u{1b}[1;1H\u{1b}[ma");
}

#[test]
fn a_chunk_that_starts_mid_row_is_erased_first() {
    let mut chunk = create_character_chunk_from_str("xy", 3, 0);
    chunk.erase_first = true;
    let output = ansi_for(chunk, None);
    assert_eq!(output, "\u{1b}[1;4H\u{1b}[m\u{1b}[2Xxy");
}

#[test]
fn session_serialization_writes_full_text_without_erase_or_column_moves() {
    let mut row = Row::from_columns(family_cells());
    row.may_have_groups = true;
    let row = row.canonical();
    let output = OutputBuffer::default()
        .serialize(&[row], true, None)
        .unwrap();
    assert!(output.contains(FAMILY), "output={:?}", output);
    assert!(!output.contains("\u{1b}[6X"));
    assert!(!output.contains("G"));
}

#[test]
fn graphics_media_files_are_private_and_never_reuse_an_existing_file() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("media");
    super::super::write_private_media(&path, b"pixels").unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"pixels");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0, "mode {:o}", mode);
    }
    assert!(super::super::write_private_media(&path, b"other").is_err());
    assert_eq!(std::fs::read(&path).unwrap(), b"pixels");
}
