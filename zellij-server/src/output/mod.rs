use base64::engine::general_purpose::STANDARD as BASE64_ENCODER;
use base64::engine::Engine as _;

use crate::panes::Row;

use crate::panes::Selection;
use crate::{
    panes::kitty_graphics::{
        store::{InternalImageId, KittyImageStore, ScaledImageKey},
        KittyHostCapability,
    },
    panes::sixel::SixelImageStore,
    panes::terminal_character::{AnsiCode, CharacterStyles},
    panes::{
        grapheme_join, LinkHandler, PaneId, TerminalCharacter, DEFAULT_STYLES,
        EMPTY_TERMINAL_CHARACTER,
    },
    ClientId,
};
use std::cell::RefCell;
use std::fmt::Write;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    str,
};
use zellij_utils::data::{HighlightLayer, PaneContents, PaneRenderReport};
use zellij_utils::errors::prelude::*;
use zellij_utils::pane_size::Size;
use zellij_utils::pane_size::SizeInPixels;

const KITTY_MEDIA_PREFIX: &str = "zellij-tty-graphics-protocol";
const SHM_DIR: &str = "/dev/shm";
const MAX_TRACKED_MEDIA_FILES: usize = 512;
static NEXT_MEDIA_FILE: AtomicU64 = AtomicU64::new(0);

fn vte_goto_instruction(x_coords: usize, y_coords: usize, vte_output: &mut String) -> Result<()> {
    write!(
        vte_output,
        "\u{1b}[{};{}H\u{1b}[m",
        y_coords + 1, // + 1 because VTE is 1 indexed
        x_coords + 1,
    )
    .with_context(|| {
        format!(
            "failed to execute VTE instruction to go to ({}, {})",
            x_coords, y_coords
        )
    })
}

/// A selection region with associated styling for highlights and text selection.
#[derive(Debug, Clone, Copy)]
pub struct HighlightSelection {
    pub selection: Selection,
    pub bg: Option<AnsiCode>,
    pub fg: Option<AnsiCode>,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub layer: HighlightLayer,
}

fn adjust_styles_for_possible_selection(
    chunk_selection_and_colors: &[HighlightSelection],
    character_styles: CharacterStyles,
    chunk_y: usize,
    chunk_width: usize,
) -> CharacterStyles {
    chunk_selection_and_colors
        .iter()
        .find(|hs| hs.selection.contains(chunk_y, chunk_width))
        .map(|hs| {
            let mut styles = character_styles;
            if let Some(bg) = hs.bg {
                styles = styles.background(Some(bg));
            }
            if let Some(fg) = hs.fg {
                styles = styles.foreground(Some(fg));
            }
            if hs.bold {
                styles = styles.bold(Some(AnsiCode::On));
            }
            if hs.italic {
                styles = styles.italic(Some(AnsiCode::On));
            }
            if hs.underline {
                styles = styles.underline(Some(AnsiCode::Underline(None)));
            }
            styles
        })
        .unwrap_or(character_styles)
}

fn adjust_styles_for_custom_bg_fg(
    character_styles: CharacterStyles,
    pane_default_fg: Option<AnsiCode>,
    pane_default_bg: Option<AnsiCode>,
) -> CharacterStyles {
    let mut character_styles = character_styles;
    if character_styles.foreground.is_none() || character_styles.foreground == Some(AnsiCode::Reset)
    {
        if let Some(fg) = pane_default_fg {
            character_styles.foreground = Some(fg);
        }
    }
    if character_styles.background.is_none() || character_styles.background == Some(AnsiCode::Reset)
    {
        if let Some(bg) = pane_default_bg {
            character_styles.background = Some(bg);
        }
    }
    character_styles
}

fn write_changed_styles(
    character_styles: &mut CharacterStyles,
    current_character_styles: CharacterStyles,
    chunk_changed_colors: Option<[Option<AnsiCode>; 256]>,
    link_handler: Option<&std::cell::Ref<LinkHandler>>,
    osc8_hyperlinks: bool,
    vte_output: &mut String,
) -> Result<()> {
    let err_context = "failed to format changed styles to VTE string";

    if let Some(new_styles) =
        character_styles.update_and_return_diff(&current_character_styles, chunk_changed_colors)
    {
        if osc8_hyperlinks {
            if let Some(osc8_link) =
                link_handler.and_then(|l_h| l_h.output_osc8(new_styles.link_anchor))
            {
                write!(vte_output, "{}{}", new_styles, osc8_link).context(err_context)?;
            } else {
                write!(vte_output, "{}", new_styles).context(err_context)?;
            }
        } else {
            write!(vte_output, "{}", new_styles).context(err_context)?;
        }
    }
    Ok(())
}

fn serialize_chunks_with_newlines(
    character_chunks: Vec<CharacterChunk>,
    chunk_starts_a_line: &[bool],
    _sixel_chunks: Option<&Vec<SixelImageChunk>>, // TODO: fix this sometime
    link_handler: Option<&mut Rc<RefCell<LinkHandler>>>,
    styled_underlines: bool,
    osc8_hyperlinks: bool,
    max_size: Option<Size>,
) -> Result<String> {
    let err_context = || "failed to serialize input chunks".to_string();

    let mut vte_output = String::new();
    let link_handler = link_handler.map(|l_h| l_h.borrow());
    for (chunk_index, character_chunk) in character_chunks.into_iter().enumerate() {
        // Skip chunks that are completely outside the size bounds
        if let Some(size) = max_size {
            if character_chunk.y >= size.rows {
                continue; // Chunk is below visible area
            }
            if character_chunk.x >= size.cols {
                continue; // Chunk starts outside visible area
            }
        }

        let chunk_changed_colors = character_chunk.changed_colors();
        let pane_default_fg = character_chunk.pane_default_fg;
        let pane_default_bg = character_chunk.pane_default_bg;
        let mut character_styles = DEFAULT_STYLES.enable_styled_underlines(styled_underlines);
        if chunk_starts_a_line
            .get(chunk_index)
            .copied()
            .unwrap_or(true)
        {
            vte_output.push_str("\n\r");
        }
        let mut chunk_width = character_chunk.x;
        for t_character in character_chunk.terminal_characters.iter() {
            // Stop rendering if the next character would exceed max_size.cols
            if let Some(size) = max_size {
                if chunk_width + t_character.width() > size.cols {
                    break; // Stop rendering this chunk
                }
            }

            let current_character_styles = adjust_styles_for_custom_bg_fg(
                adjust_styles_for_possible_selection(
                    character_chunk.selection_and_colors(),
                    *t_character.styles,
                    character_chunk.y,
                    chunk_width,
                ),
                pane_default_fg,
                pane_default_bg,
            );
            write_changed_styles(
                &mut character_styles,
                current_character_styles,
                chunk_changed_colors,
                link_handler.as_ref(),
                osc8_hyperlinks,
                &mut vte_output,
            )
            .with_context(err_context)?;
            chunk_width += t_character.width();
            t_character.push_text_to(&mut vte_output);
        }
    }
    Ok(vte_output)
}
fn write_private_media(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    if let Err(e) = std::io::Write::write_all(&mut file, bytes) {
        drop(file);
        let _ = fs::remove_file(path);
        return Err(e);
    }
    Ok(())
}

/// The shared-memory folder, on systems that have one. On Windows "/dev/shm" would name a folder
/// on the current drive.
fn shm_dir() -> Option<&'static Path> {
    let shm = Path::new(SHM_DIR);
    (cfg!(unix) && shm.is_dir()).then_some(shm)
}

fn push_decimal(out: &mut String, value: usize) {
    let mut digits = [0u8; 20];
    let mut at = digits.len();
    let mut rest = value;
    loop {
        at -= 1;
        digits[at] = b'0' + (rest % 10) as u8;
        rest /= 10;
        if rest == 0 {
            break;
        }
    }
    for digit in &digits[at..] {
        out.push(*digit as char);
    }
}

// Writes one unit (a cell, or a group of cells forming one cluster) to a host terminal.
//
// We know how many columns the unit occupies in our grid (`unit_columns`), but not how many
// the host terminal will use to draw its text: hosts disagree on emoji sequences, flags,
// skin tones, VS16 and combining marks, and a host without mode 2027 may draw a family emoji
// six columns wide where our grid has two. If the host's idea of the width differs from ours,
// its cursor ends up somewhere else and everything after the unit on that row is shifted.
//
// So for units where that can happen (`prepared.complex`, decided in `prepare_unit`):
//   ESC[nX        erase our n columns first, so nothing old is left showing in them even if
//                 the host draws the text narrower than we think
//   <text>        draw the cluster, at whatever width the host chooses
//   ESC[<col>G    move the cursor to the column right after the unit by absolute position,
//                 so the rest of the row lands where our grid says regardless of how far
//                 the host's cursor actually moved
// Plain text, where every width agrees, is written as is so ordinary output costs nothing
// extra.
fn write_unit_text(
    vte_output: &mut String,
    unit: &[TerminalCharacter],
    unit_columns: usize,
    column: usize,
) -> std::fmt::Result {
    let prepared = grapheme_join::prepare_unit(unit, unit_columns);
    if prepared.complex {
        vte_output.push_str("\u{1b}[");
        push_decimal(vte_output, unit_columns);
        vte_output.push('X');
        vte_output.push_str(&prepared.text);
        vte_output.push_str("\u{1b}[");
        push_decimal(vte_output, column + unit_columns + 1);
        vte_output.push('G');
        Ok(())
    } else {
        vte_output.push_str(&prepared.text);
        Ok(())
    }
}

fn serialize_chunks(
    character_chunks: Vec<CharacterChunk>,
    sixel_chunks: Option<&Vec<SixelImageChunk>>,
    link_handler: Option<&mut Rc<RefCell<LinkHandler>>>,
    sixel_image_store: Option<&mut SixelImageStore>,
    styled_underlines: bool,
    osc8_hyperlinks: bool,
    max_size: Option<Size>,
    kitty_input: Option<KittyFrameInput>,
) -> Result<String> {
    let err_context = || "failed to serialize input chunks".to_string();

    let mut vte_output = String::new();
    let mut sixel_vte: Option<String> = None;
    let link_handler = link_handler.map(|l_h| l_h.borrow());
    for character_chunk in character_chunks {
        // Skip chunks that are completely outside the size bounds
        if let Some(size) = max_size {
            if character_chunk.y >= size.rows {
                continue; // Chunk is below visible area
            }
            if character_chunk.x >= size.cols {
                continue; // Chunk starts outside visible area
            }
        }

        let chunk_changed_colors = character_chunk.changed_colors();
        let pane_default_fg = character_chunk.pane_default_fg;
        let pane_default_bg = character_chunk.pane_default_bg;
        let mut character_styles = DEFAULT_STYLES.enable_styled_underlines(styled_underlines);
        vte_goto_instruction(character_chunk.x, character_chunk.y, &mut vte_output)
            .with_context(err_context)?;
        // A chunk marked `erase_first` starts in the middle of a row where a floating pane cut
        // off its left part (see `remove_covered_parts`). The host may still show part of a
        // wide character or cluster that straddled the cut, and writing into the middle of
        // a wide glyph is handled differently by different terminals. Erasing the chunk's
        // columns before drawing makes sure no half glyph is left behind.
        if character_chunk.erase_first {
            let mut erase_width = character_chunk.width();
            if let Some(size) = max_size {
                erase_width = erase_width.min(size.cols.saturating_sub(character_chunk.x));
            }
            if erase_width > 0 {
                write!(vte_output, "\u{1b}[{}X", erase_width).with_context(err_context)?;
            }
        }
        let cells = &character_chunk.terminal_characters;
        if !character_chunk.may_have_groups {
            let mut chunk_width = character_chunk.x;
            for t_character in cells.iter() {
                if let Some(size) = max_size {
                    if chunk_width + t_character.width() > size.cols {
                        break;
                    }
                }
                let current_character_styles = adjust_styles_for_custom_bg_fg(
                    adjust_styles_for_possible_selection(
                        character_chunk.selection_and_colors(),
                        *t_character.styles,
                        character_chunk.y,
                        chunk_width,
                    ),
                    pane_default_fg,
                    pane_default_bg,
                );
                write_changed_styles(
                    &mut character_styles,
                    current_character_styles,
                    chunk_changed_colors,
                    link_handler.as_ref(),
                    osc8_hyperlinks,
                    &mut vte_output,
                )
                .with_context(err_context)?;
                if t_character.has_attached() {
                    write_unit_text(
                        &mut vte_output,
                        std::slice::from_ref(t_character),
                        t_character.width(),
                        chunk_width,
                    )
                    .with_context(err_context)?;
                } else {
                    vte_output.push(t_character.character);
                }
                chunk_width += t_character.width();
            }
            continue;
        }
        let styles_at = |cell: &TerminalCharacter, column: usize| {
            adjust_styles_for_custom_bg_fg(
                adjust_styles_for_possible_selection(
                    character_chunk.selection_and_colors(),
                    *cell.styles,
                    character_chunk.y,
                    column,
                ),
                pane_default_fg,
                pane_default_bg,
            )
        };
        let column_starts: Vec<usize> = cells
            .iter()
            .scan(character_chunk.x, |column, cell| {
                let start = *column;
                *column += cell.width();
                Some(start)
            })
            .collect();
        let mut chunk_width = character_chunk.x;
        let mut index = 0;
        while index < cells.len() {
            let t_character = &cells[index];
            let unit_end = grapheme_join::group_end(cells, index, |previous, next| {
                styles_at(&cells[previous], column_starts[previous])
                    == styles_at(&cells[next], column_starts[next])
            });
            let unit = &cells[index..unit_end];
            let unit_columns: usize = unit.iter().map(|c| c.width()).sum();
            if let Some(size) = max_size {
                if chunk_width + unit_columns > size.cols {
                    break;
                }
            }
            let current_character_styles = styles_at(t_character, chunk_width);
            write_changed_styles(
                &mut character_styles,
                current_character_styles,
                chunk_changed_colors,
                link_handler.as_ref(),
                osc8_hyperlinks,
                &mut vte_output,
            )
            .with_context(err_context)?;
            if unit_end == index + 1 && !t_character.has_attached() {
                vte_output.push(t_character.character);
            } else {
                write_unit_text(&mut vte_output, unit, unit_columns, chunk_width)
                    .with_context(err_context)?;
            }
            chunk_width += unit_columns;
            index = unit_end;
        }
    }
    if let Some(sixel_image_store) = sixel_image_store {
        if let Some(sixel_chunks) = sixel_chunks {
            for sixel_chunk in sixel_chunks {
                // Skip sixel chunks that are completely outside the size bounds
                if let Some(size) = max_size {
                    if sixel_chunk.cell_y >= size.rows {
                        continue; // Sixel chunk is below visible area
                    }
                    if sixel_chunk.cell_x >= size.cols {
                        continue; // Sixel chunk starts outside visible area
                    }
                }

                let serialized_sixel_image = sixel_image_store.serialize_image(
                    sixel_chunk.sixel_image_id,
                    sixel_chunk.sixel_image_pixel_x,
                    sixel_chunk.sixel_image_pixel_y,
                    sixel_chunk.sixel_image_pixel_width,
                    sixel_chunk.sixel_image_pixel_height,
                );
                if let Some(serialized_sixel_image) = serialized_sixel_image {
                    let sixel_vte = sixel_vte.get_or_insert_with(String::new);
                    vte_goto_instruction(sixel_chunk.cell_x, sixel_chunk.cell_y, sixel_vte)
                        .with_context(err_context)?;
                    sixel_vte.push_str(&serialized_sixel_image);
                }
            }
        }
    }
    if let Some(ref sixel_vte) = sixel_vte {
        // we do this at the end because of the implied z-index,
        // images should be above text unless the text was explicitly inserted after them (the
        // latter being a case we handle in our own internal state and not in the output)
        let save_cursor_position = "\u{1b}[s";
        let restore_cursor_position = "\u{1b}[u";
        vte_output.push_str(save_cursor_position);
        vte_output.push_str(sixel_vte);
        vte_output.push_str(restore_cursor_position);
    }
    if let Some(kitty_input) = kitty_input {
        let kitty_vte = serialize_kitty_frame(kitty_input).with_context(err_context)?;
        if !kitty_vte.is_empty() {
            vte_output.push_str("\u{1b}[s");
            vte_output.push_str(&kitty_vte);
            vte_output.push_str("\u{1b}[u");
        }
    }
    Ok(vte_output)
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct KittyChunkKey {
    pub pane_id: PaneId,
    pub placement_uid: u64,
    pub sub_index: u32,
}

#[derive(Debug, Clone)]
pub struct HostPlacementRecord {
    pub host_image_id: u32,
    pub host_placement_id: u32,
    pub image_key: (InternalImageId, Option<ScaledImageKey>),
    pub geometry: KittyImageChunk,
}

#[derive(Debug, Clone)]
pub struct HostKittyState {
    pub transmitted: HashMap<(InternalImageId, Option<ScaledImageKey>), u32>,
    pub live_placements: HashMap<KittyChunkKey, HostPlacementRecord>,
    media_files: BTreeSet<PathBuf>,
    media_by_image: HashMap<(InternalImageId, Option<ScaledImageKey>), PathBuf>,
    next_host_image_id: u32,
    next_host_placement_id: u32,
}

impl Default for HostKittyState {
    fn default() -> Self {
        HostKittyState {
            transmitted: HashMap::new(),
            live_placements: HashMap::new(),
            media_files: BTreeSet::new(),
            media_by_image: HashMap::new(),
            next_host_image_id: 2_000_000_000,
            next_host_placement_id: 1,
        }
    }
}

impl HostKittyState {
    pub fn release_media(&mut self) {
        self.media_by_image.clear();
        for path in std::mem::take(&mut self.media_files) {
            let _ = fs::remove_file(path);
        }
    }

    fn track_media(&mut self, path: PathBuf) {
        self.media_files.insert(path);
        if self.media_files.len() > MAX_TRACKED_MEDIA_FILES {
            self.media_files.retain(|path| path.exists());
        }
    }

    fn track_media_for_image(
        &mut self,
        image_key: (InternalImageId, Option<ScaledImageKey>),
        path: PathBuf,
    ) {
        self.media_by_image.insert(image_key, path.clone());
        self.track_media(path);
    }

    fn release_media_for_image(&mut self, image_key: &(InternalImageId, Option<ScaledImageKey>)) {
        if let Some(path) = self.media_by_image.remove(image_key) {
            let _ = fs::remove_file(&path);
            self.media_files.remove(&path);
        }
    }
}

pub struct KittyFrameInput<'a> {
    pub chunks_by_pane: HashMap<PaneId, Vec<KittyImageChunk>>,
    pub rendered_panes: HashSet<PaneId>,
    pub visible_panes: Option<&'a HashSet<PaneId>>,
    pub kitty_image_store: &'a mut KittyImageStore,
    pub host_state: &'a mut HostKittyState,
    pub host_display_cleared: bool,
    pub compressed: bool,
    pub local_media: bool,
}

fn pane_sort_key(pane_id: PaneId) -> (u8, u32) {
    match pane_id {
        PaneId::Terminal(id) => (0, id),
    }
}

fn emit_kitty_transmit(
    out: &mut String,
    host_image_id: u32,
    width: usize,
    height: usize,
    b64: &str,
    compressed: bool,
) -> Result<()> {
    let err_context = "failed to serialize kitty transmit";
    let compression = if compressed { "o=z," } else { "" };
    let mut parts: Vec<&str> = vec![];
    let mut index = 0;
    while index < b64.len() {
        let end = std::cmp::min(index + 4096, b64.len());
        parts.push(&b64[index..end]);
        index = end;
    }
    if parts.is_empty() {
        parts.push("");
    }
    let last = parts.len() - 1;
    for (part_index, part) in parts.iter().enumerate() {
        if part_index == 0 {
            write!(
                out,
                "\u{1b}_Ga=t,q=2,f=32,{}t=d,i={},s={},v={},m={};{}\u{1b}\\",
                compression,
                host_image_id,
                width,
                height,
                if last == 0 { 0 } else { 1 },
                part
            )
            .context(err_context)?;
        } else {
            write!(
                out,
                "\u{1b}_Gq=2,m={};{}\u{1b}\\",
                if part_index == last { 0 } else { 1 },
                part
            )
            .context(err_context)?;
        }
    }
    Ok(())
}

fn kitty_media_target() -> (u8, String, PathBuf) {
    let serial = NEXT_MEDIA_FILE.fetch_add(1, Ordering::Relaxed);
    let file_name = format!("{}-{}-{}", KITTY_MEDIA_PREFIX, std::process::id(), serial);
    if let Some(shm) = shm_dir() {
        let path = shm.join(&file_name);
        return (b's', format!("/{}", file_name), path);
    }
    let path = std::env::temp_dir().join(&file_name);
    let name = path.to_string_lossy().into_owned();
    (b't', name, path)
}

fn emit_kitty_local_media(
    out: &mut String,
    host_image_id: u32,
    width: usize,
    height: usize,
    rgba: &[u8],
    image_key: (InternalImageId, Option<ScaledImageKey>),
    host_state: &mut HostKittyState,
) -> Result<bool> {
    let (medium, name, path) = kitty_media_target();
    if let Err(e) = write_private_media(&path, rgba) {
        log::warn!(
            "failed to write kitty media to {:?}, falling back to base64: {}",
            path,
            e
        );
        return Ok(false);
    }
    host_state.track_media_for_image(image_key, path);
    write!(
        out,
        "\u{1b}_Ga=t,q=2,f=32,t={},i={},s={},v={},S={},m=0;{}\u{1b}\\",
        medium as char,
        host_image_id,
        width,
        height,
        rgba.len(),
        BASE64_ENCODER.encode(name.as_bytes()),
    )
    .context("failed to serialize kitty local media transmit")?;
    Ok(true)
}

fn serialize_kitty_frame(kitty_input: KittyFrameInput) -> Result<String> {
    let err_context = "failed to serialize kitty frame";
    let KittyFrameInput {
        mut chunks_by_pane,
        rendered_panes,
        visible_panes,
        kitty_image_store,
        host_state,
        host_display_cleared,
        compressed,
        local_media,
    } = kitty_input;
    let mut out = String::new();
    if host_display_cleared {
        host_state.live_placements.clear();
        for image_key in host_state.transmitted.keys().copied().collect::<Vec<_>>() {
            host_state.release_media_for_image(&image_key);
        }
        host_state.transmitted.clear();
    }
    let mut freed: Vec<((InternalImageId, Option<ScaledImageKey>), u32)> = host_state
        .transmitted
        .iter()
        .filter(|(image_key, _)| match image_key.1 {
            Some(key) => kitty_image_store.scaled_variant(image_key.0, key).is_none(),
            None => kitty_image_store.get(image_key.0).is_none(),
        })
        .map(|(image_key, host_id)| (*image_key, *host_id))
        .collect();
    freed.sort_by_key(|(_, host_id)| *host_id);
    for (image_key, host_id) in freed {
        write!(out, "\u{1b}_Ga=d,q=2,d=I,i={}\u{1b}\\", host_id).context(err_context)?;
        host_state.transmitted.remove(&image_key);
        host_state.release_media_for_image(&image_key);
        host_state
            .live_placements
            .retain(|_, record| record.image_key != image_key);
    }
    if let Some(visible_panes) = visible_panes {
        let mut to_delete: Vec<(KittyChunkKey, u32, u32)> = host_state
            .live_placements
            .iter()
            .filter(|(key, _)| !visible_panes.contains(&key.pane_id))
            .map(|(key, record)| (key.clone(), record.host_image_id, record.host_placement_id))
            .collect();
        to_delete.sort_by_key(|(key, _, _)| {
            (pane_sort_key(key.pane_id), key.placement_uid, key.sub_index)
        });
        for (key, host_image_id, host_placement_id) in to_delete {
            write!(
                out,
                "\u{1b}_Ga=d,q=2,d=i,i={},p={}\u{1b}\\",
                host_image_id, host_placement_id
            )
            .context(err_context)?;
            host_state.live_placements.remove(&key);
        }
    }
    let mut rendered: Vec<PaneId> = rendered_panes.into_iter().collect();
    rendered.sort_by_key(|pane_id| pane_sort_key(*pane_id));
    for pane_id in rendered {
        let chunks = chunks_by_pane.remove(&pane_id).unwrap_or_default();
        let mut by_uid: BTreeMap<u64, Vec<KittyImageChunk>> = BTreeMap::new();
        for chunk in chunks {
            by_uid.entry(chunk.placement_uid).or_default().push(chunk);
        }
        let mut current: BTreeMap<KittyChunkKey, KittyImageChunk> = BTreeMap::new();
        for (placement_uid, mut group) in by_uid {
            group.sort_by_key(|chunk| (chunk.cell_y, chunk.cell_x));
            for (sub_index, chunk) in group.into_iter().enumerate() {
                current.insert(
                    KittyChunkKey {
                        pane_id,
                        placement_uid,
                        sub_index: sub_index as u32,
                    },
                    chunk,
                );
            }
        }
        let mut stale: Vec<(KittyChunkKey, u32, u32)> = host_state
            .live_placements
            .iter()
            .filter(|(key, _)| key.pane_id == pane_id && !current.contains_key(key))
            .map(|(key, record)| (key.clone(), record.host_image_id, record.host_placement_id))
            .collect();
        stale.sort_by_key(|(key, _, _)| (key.placement_uid, key.sub_index));
        for (key, host_image_id, host_placement_id) in stale {
            write!(
                out,
                "\u{1b}_Ga=d,q=2,d=i,i={},p={}\u{1b}\\",
                host_image_id, host_placement_id
            )
            .context(err_context)?;
            host_state.live_placements.remove(&key);
        }
        for (key, chunk) in current {
            let variant = chunk.scaled_image;
            let image_key = (chunk.internal_image_id, variant);
            let host_image_id = match host_state.transmitted.get(&image_key) {
                Some(host_image_id) => *host_image_id,
                None => {
                    let raster_dims = match variant {
                        Some(key) => {
                            match kitty_image_store.scaled_variant(chunk.internal_image_id, key) {
                                Some(_) => Some(key.size),
                                None => None,
                            }
                        },
                        None => kitty_image_store
                            .get(chunk.internal_image_id)
                            .map(|image| (image.width as usize, image.height as usize)),
                    };
                    let (width, height) = match raster_dims {
                        Some(dims) => dims,
                        None => continue,
                    };
                    let host_image_id = host_state.next_host_image_id;
                    let mut emitted = false;
                    if local_media {
                        let rgba = match variant {
                            Some(cells) => {
                                kitty_image_store.scaled_variant(chunk.internal_image_id, cells)
                            },
                            None => kitty_image_store
                                .get(chunk.internal_image_id)
                                .map(|image| image.rgba.as_slice()),
                        };
                        if let Some(rgba) = rgba {
                            emitted = emit_kitty_local_media(
                                &mut out,
                                host_image_id,
                                width,
                                height,
                                rgba,
                                image_key,
                                host_state,
                            )?;
                        }
                    }
                    if !emitted {
                        let b64 = match kitty_image_store.base64_for(
                            chunk.internal_image_id,
                            variant,
                            compressed,
                        ) {
                            Some(b64) => b64,
                            None => continue,
                        };
                        emit_kitty_transmit(
                            &mut out,
                            host_image_id,
                            width,
                            height,
                            &b64,
                            compressed,
                        )?;
                    }
                    host_state.next_host_image_id += 1;
                    host_state.transmitted.insert(image_key, host_image_id);
                    host_image_id
                },
            };
            let existing = host_state.live_placements.get(&key).map(|record| {
                (
                    record.host_placement_id,
                    record.geometry,
                    record.host_image_id,
                )
            });
            let host_placement_id = match existing {
                Some((_, geometry, existing_host_image_id))
                    if geometry == chunk && existing_host_image_id == host_image_id =>
                {
                    continue;
                },
                Some((host_placement_id, _, _)) => host_placement_id,
                None => {
                    let host_placement_id = host_state.next_host_placement_id;
                    host_state.next_host_placement_id += 1;
                    host_placement_id
                },
            };
            vte_goto_instruction(chunk.cell_x, chunk.cell_y, &mut out).context(err_context)?;
            write!(
                out,
                "\u{1b}_Ga=p,q=2,i={},p={},x={},y={},w={},h={},X={},Y={},z={},C=1\u{1b}\\",
                host_image_id,
                host_placement_id,
                chunk.source_px_x,
                chunk.source_px_y,
                chunk.source_px_width,
                chunk.source_px_height,
                chunk.cell_offset_x,
                chunk.cell_offset_y,
                chunk.z_index
            )
            .context(err_context)?;
            host_state.live_placements.insert(
                key,
                HostPlacementRecord {
                    host_image_id,
                    host_placement_id,
                    image_key,
                    geometry: chunk,
                },
            );
        }
    }
    Ok(out)
}

#[derive(Clone, Debug, PartialEq)]
pub enum RenderPayload {
    Ansi(String),
}

impl RenderPayload {
    pub fn ansi(&self) -> &str {
        match self {
            RenderPayload::Ansi(content) => content,
        }
    }

    pub fn is_empty(&self) -> bool {
        match self {
            RenderPayload::Ansi(content) => content.is_empty(),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Output {
    pre_vte_instructions: HashMap<ClientId, Vec<String>>,
    post_vte_instructions: HashMap<ClientId, Vec<String>>,
    client_character_chunks: HashMap<ClientId, Vec<CharacterChunk>>,
    sixel_chunks: HashMap<ClientId, Vec<SixelImageChunk>>,
    client_kitty_chunks: HashMap<ClientId, HashMap<PaneId, Vec<KittyImageChunk>>>,
    client_rendered_kitty_panes: HashMap<ClientId, HashSet<PaneId>>,
    client_kitty_visible_panes: HashMap<ClientId, HashSet<PaneId>>,
    clients_with_cleared_host_display: HashSet<ClientId>,
    link_handler: Option<Rc<RefCell<LinkHandler>>>,
    sixel_image_store: Rc<RefCell<SixelImageStore>>,
    kitty_image_store: Rc<RefCell<KittyImageStore>>,
    kitty_host_capabilities: Rc<RefCell<HashMap<ClientId, KittyHostCapability>>>,
    kitty_local_media: Rc<RefCell<HashMap<ClientId, bool>>>,
    kitty_host_state: Rc<RefCell<HashMap<ClientId, HostKittyState>>>,
    sixel_host_capabilities: Rc<RefCell<HashMap<ClientId, bool>>>,
    character_cell_size: Rc<RefCell<Option<SizeInPixels>>>,
    styled_underlines: bool,
    osc8_hyperlinks: bool,
    pane_render_report: PaneRenderReport,
    pub(crate) synchronized_render_deadline: Option<std::time::Instant>,
    pub collect_ansi_pane_contents: bool,
    cursor_coordinates: Option<(usize, usize)>,
}

impl Output {
    pub fn new(
        sixel_image_store: Rc<RefCell<SixelImageStore>>,
        character_cell_size: Rc<RefCell<Option<SizeInPixels>>>,
        styled_underlines: bool,
        osc8_hyperlinks: bool,
        kitty_image_store: Rc<RefCell<KittyImageStore>>,
        kitty_host_capabilities: Rc<RefCell<HashMap<ClientId, KittyHostCapability>>>,
        kitty_local_media: Rc<RefCell<HashMap<ClientId, bool>>>,
        kitty_host_state: Rc<RefCell<HashMap<ClientId, HostKittyState>>>,
        sixel_host_capabilities: Rc<RefCell<HashMap<ClientId, bool>>>,
    ) -> Self {
        Output {
            sixel_image_store,
            character_cell_size,
            styled_underlines,
            osc8_hyperlinks,
            kitty_image_store,
            kitty_host_capabilities,
            kitty_local_media,
            kitty_host_state,
            sixel_host_capabilities,
            ..Default::default()
        }
    }

    pub fn add_clients(
        &mut self,
        client_ids: &HashSet<ClientId>,
        link_handler: Rc<RefCell<LinkHandler>>,
    ) {
        self.link_handler = Some(link_handler);
        for client_id in client_ids {
            self.client_character_chunks.insert(*client_id, vec![]);
        }
    }
    pub fn link_handler(&self) -> Option<Rc<RefCell<LinkHandler>>> {
        self.link_handler.clone()
    }
    pub fn add_character_chunks_to_client(
        &mut self,
        client_id: ClientId,
        mut character_chunks: Vec<CharacterChunk>,
    ) -> Result<()> {
        if let Some(client_character_chunks) = self.client_character_chunks.get_mut(&client_id) {
            client_character_chunks.append(&mut character_chunks);
        }
        Ok(())
    }
    pub fn add_character_chunks_to_multiple_clients(
        &mut self,
        character_chunks: Vec<CharacterChunk>,
        client_ids: impl Iterator<Item = ClientId>,
    ) -> Result<()> {
        for client_id in client_ids {
            self.add_character_chunks_to_client(client_id, character_chunks.clone())
                .context("failed to add character chunks for multiple clients")?;
            // TODO: forgo clone by adding an all_clients thing?
        }
        Ok(())
    }
    pub fn add_post_vte_instruction_to_multiple_clients(
        &mut self,
        client_ids: impl Iterator<Item = ClientId>,
        vte_instruction: &str,
    ) {
        for client_id in client_ids {
            let entry = self
                .post_vte_instructions
                .entry(client_id)
                .or_insert_with(Vec::new);
            entry.push(String::from(vte_instruction));
        }
    }
    pub fn add_pre_vte_instruction_to_multiple_clients(
        &mut self,
        client_ids: impl Iterator<Item = ClientId>,
        vte_instruction: &str,
    ) {
        for client_id in client_ids {
            let entry = self
                .pre_vte_instructions
                .entry(client_id)
                .or_insert_with(Vec::new);
            entry.push(String::from(vte_instruction));
        }
    }
    pub fn mark_host_display_cleared_for_clients(
        &mut self,
        client_ids: impl Iterator<Item = ClientId>,
    ) {
        for client_id in client_ids {
            self.clients_with_cleared_host_display.insert(client_id);
        }
    }
    pub fn add_post_vte_instruction_to_client(
        &mut self,
        client_id: ClientId,
        vte_instruction: &str,
    ) {
        let entry = self
            .post_vte_instructions
            .entry(client_id)
            .or_insert_with(Vec::new);
        entry.push(String::from(vte_instruction));
    }
    pub fn add_sixel_image_chunks_to_multiple_clients(
        &mut self,
        sixel_image_chunks: Vec<SixelImageChunk>,
        client_ids: impl Iterator<Item = ClientId>,
    ) {
        if self.character_cell_size.borrow().is_some() {
            let sixel_chunks = sixel_image_chunks;
            for client_id in client_ids {
                let mut client_sixel_chunks = sixel_chunks.clone();
                let entry = self.sixel_chunks.entry(client_id).or_insert_with(Vec::new);
                entry.append(&mut client_sixel_chunks);
            }
        }
    }
    pub fn add_kitty_image_chunks_to_multiple_clients(
        &mut self,
        pane_id: PaneId,
        kitty_image_chunks: Vec<KittyImageChunk>,
        client_ids: impl Iterator<Item = ClientId>,
    ) {
        let kitty_chunks = kitty_image_chunks;
        for client_id in client_ids {
            self.client_rendered_kitty_panes
                .entry(client_id)
                .or_insert_with(HashSet::new)
                .insert(pane_id);
            let mut client_kitty_chunks = kitty_chunks.clone();
            self.client_kitty_chunks
                .entry(client_id)
                .or_insert_with(HashMap::new)
                .entry(pane_id)
                .or_insert_with(Vec::new)
                .append(&mut client_kitty_chunks);
        }
    }
    pub fn set_kitty_visible_panes(&mut self, client_id: ClientId, pane_ids: HashSet<PaneId>) {
        self.client_kitty_visible_panes.insert(client_id, pane_ids);
    }
    pub fn serialize(&mut self) -> Result<HashMap<ClientId, RenderPayload>> {
        let err_context = || "failed to serialize output to clients".to_string();

        let mut serialized_render_instructions = HashMap::new();

        for (client_id, client_character_chunks) in self.client_character_chunks.drain() {
            let mut client_serialized_render_instructions = String::new();

            // append pre-vte instructions for this client
            let host_display_cleared = self.clients_with_cleared_host_display.remove(&client_id);
            let pre_vte_instructions_for_client = self
                .pre_vte_instructions
                .remove(&client_id)
                .unwrap_or_default();
            for vte_instruction in &pre_vte_instructions_for_client {
                client_serialized_render_instructions.push_str(vte_instruction);
            }

            let kitty_chunks_by_pane = self.client_kitty_chunks.remove(&client_id);
            let kitty_rendered_panes = self.client_rendered_kitty_panes.remove(&client_id);
            let kitty_visible_panes = self.client_kitty_visible_panes.remove(&client_id);
            let client_kitty_capability = self
                .kitty_host_capabilities
                .borrow()
                .get(&client_id)
                .copied()
                .unwrap_or_default();
            let client_host_is_kitty_capable = client_kitty_capability.graphics;
            let client_host_is_sixel_capable = self
                .sixel_host_capabilities
                .borrow()
                .get(&client_id)
                .copied()
                .unwrap_or(false);
            let client_reads_local_media = self
                .kitty_local_media
                .borrow()
                .get(&client_id)
                .copied()
                .unwrap_or(false);
            let mut kitty_image_store;
            let mut kitty_host_state_map;
            let kitty_input = if client_host_is_kitty_capable {
                kitty_image_store = self.kitty_image_store.borrow_mut();
                kitty_host_state_map = self.kitty_host_state.borrow_mut();
                Some(KittyFrameInput {
                    chunks_by_pane: kitty_chunks_by_pane.unwrap_or_default(),
                    rendered_panes: kitty_rendered_panes.unwrap_or_default(),
                    visible_panes: kitty_visible_panes.as_ref(),
                    kitty_image_store: &mut *kitty_image_store,
                    host_state: kitty_host_state_map.entry(client_id).or_default(),
                    host_display_cleared,
                    compressed: client_kitty_capability.zlib,
                    local_media: client_reads_local_media,
                })
            } else {
                None
            };

            // append the actual vte
            let sixel_chunks_for_client = if client_host_is_sixel_capable {
                self.sixel_chunks.get(&client_id)
            } else {
                None
            };

            client_serialized_render_instructions.push_str(
                &serialize_chunks(
                    client_character_chunks,
                    sixel_chunks_for_client,
                    self.link_handler.as_mut(),
                    Some(&mut self.sixel_image_store.borrow_mut()),
                    self.styled_underlines,
                    self.osc8_hyperlinks,
                    None, // No size constraints for regular rendering
                    kitty_input,
                )
                .with_context(err_context)?,
            ); // TODO: less allocations?

            // append post-vte instructions for this client
            if let Some(post_vte_instructions_for_client) =
                self.post_vte_instructions.remove(&client_id)
            {
                for vte_instruction in post_vte_instructions_for_client {
                    client_serialized_render_instructions.push_str(&vte_instruction);
                }
            }
            serialized_render_instructions.insert(
                client_id,
                RenderPayload::Ansi(client_serialized_render_instructions),
            );
        }
        Ok(serialized_render_instructions)
    }

    pub fn is_dirty(&self) -> bool {
        !self.pre_vte_instructions.is_empty()
            || !self.post_vte_instructions.is_empty()
            || self.client_character_chunks.values().any(|c| !c.is_empty())
            || self.sixel_chunks.values().any(|c| !c.is_empty())
            || self
                .client_kitty_chunks
                .values()
                .any(|chunks_by_pane| chunks_by_pane.values().any(|c| !c.is_empty()))
            || self.has_pending_kitty_host_deletes()
    }
    pub fn has_pending_kitty_host_deletes(&self) -> bool {
        let kitty_image_store = self.kitty_image_store.borrow();
        self.kitty_host_state.borrow().values().any(|host_state| {
            host_state
                .transmitted
                .keys()
                .any(|(internal_id, _)| kitty_image_store.get(*internal_id).is_none())
        })
    }
    pub fn has_rendered_assets(&self) -> bool {
        // pre_vte and post_vte are not considered rendered assets as they should not be visible
        self.client_character_chunks.values().any(|c| !c.is_empty())
            || self.sixel_chunks.values().any(|c| !c.is_empty())
            || self
                .client_kitty_chunks
                .values()
                .any(|chunks_by_pane| chunks_by_pane.values().any(|c| !c.is_empty()))
    }
    pub fn cursor_is_visible(&mut self, cursor_x: usize, cursor_y: usize) -> bool {
        self.cursor_coordinates = Some((cursor_x, cursor_y));
        true
    }
    pub fn add_pane_contents(
        &mut self,
        client_ids: &[ClientId],
        pane_id: PaneId,
        pane_contents: PaneContents,
    ) {
        self.pane_render_report
            .add_pane_contents(client_ids, pane_id.into(), pane_contents);
    }
    pub fn add_pane_contents_with_ansi(
        &mut self,
        client_ids: &[ClientId],
        pane_id: PaneId,
        pane_contents: PaneContents,
    ) {
        self.pane_render_report.add_pane_contents_with_ansi(
            client_ids,
            pane_id.into(),
            pane_contents,
        );
    }
}

// this struct represents the geometry of a group of floating panes
// we use it to filter out CharacterChunks who are behind these geometries
// and so would not be visible. If a chunk is partially covered, it is adjusted
// to include only the non-covered parts
#[derive(Debug, Clone, Default)]
pub struct CharacterChunk {
    pub terminal_characters: Vec<TerminalCharacter>,
    pub x: usize,
    pub y: usize,
    pub may_have_groups: bool,
    // Erase the chunk's columns on the host before drawing it; set when a floating pane cut
    // the chunk so that it starts mid-row (see `serialize_chunks`).
    pub erase_first: bool,
    pub changed_colors: Option<[Option<AnsiCode>; 256]>,
    pub pane_default_fg: Option<AnsiCode>,
    pub pane_default_bg: Option<AnsiCode>,
    selection_and_colors: Vec<HighlightSelection>,
}

pub use crate::panes::kitty_graphics::grid_state::KittyImageChunk;

#[derive(Debug, Clone, Copy, Default)]
pub struct SixelImageChunk {
    pub cell_x: usize,
    pub cell_y: usize,
    pub sixel_image_pixel_x: usize,
    pub sixel_image_pixel_y: usize,
    pub sixel_image_pixel_width: usize,
    pub sixel_image_pixel_height: usize,
    pub sixel_image_id: usize,
}

impl CharacterChunk {
    pub fn new(terminal_characters: Vec<TerminalCharacter>, x: usize, y: usize) -> Self {
        CharacterChunk {
            terminal_characters,
            x,
            y,
            ..Default::default()
        }
    }
    pub fn add_selection_and_colors(
        &mut self,
        highlight: HighlightSelection,
        offset_x: usize,
        offset_y: usize,
    ) {
        self.selection_and_colors.push(HighlightSelection {
            selection: highlight.selection.offset(offset_x, offset_y),
            ..highlight
        });
    }
    pub fn selection_and_colors(&self) -> &[HighlightSelection] {
        &self.selection_and_colors
    }
    pub fn add_changed_colors(&mut self, changed_colors: Option<[Option<AnsiCode>; 256]>) {
        self.changed_colors = changed_colors;
    }
    pub fn add_pane_defaults(&mut self, fg: Option<AnsiCode>, bg: Option<AnsiCode>) {
        self.pane_default_fg = fg;
        self.pane_default_bg = bg;
    }
    pub fn changed_colors(&self) -> Option<[Option<AnsiCode>; 256]> {
        self.changed_colors
    }
    pub fn width(&self) -> usize {
        let mut width = 0;
        for t_character in &self.terminal_characters {
            width += t_character.width()
        }
        width
    }
}

#[derive(Clone, Debug)]
pub struct OutputBuffer {
    pub changed_lines: HashSet<usize>, // line index
    pub should_update_all_lines: bool,
    styled_underlines: bool,
    last_changed_line: Option<usize>,
    shifted_up: usize,
}

impl Default for OutputBuffer {
    fn default() -> Self {
        OutputBuffer {
            changed_lines: HashSet::new(),
            should_update_all_lines: true, // first time we should do a full render
            styled_underlines: true,
            last_changed_line: None,
            shifted_up: 0,
        }
    }
}

impl OutputBuffer {
    pub fn update_line(&mut self, line_index: usize) {
        let line_index = line_index + self.shifted_up;
        if self.should_update_all_lines || self.last_changed_line == Some(line_index) {
            return;
        }
        self.changed_lines.insert(line_index);
        self.last_changed_line = Some(line_index);
    }
    pub fn update_lines(&mut self, start: usize, end: usize) {
        if !self.should_update_all_lines {
            for idx in start..=end {
                self.changed_lines.insert(idx + self.shifted_up);
            }
            self.last_changed_line = None;
        }
    }
    pub fn note_scroll_up(&mut self, viewport_height: usize) {
        if self.should_update_all_lines {
            return;
        }
        if self.shifted_up + 1 >= viewport_height {
            self.update_all_lines();
            return;
        }
        self.shifted_up += 1;
        self.changed_lines
            .insert(viewport_height - 1 + self.shifted_up);
        self.last_changed_line = None;
    }
    pub fn renders_all_lines(&self) -> bool {
        self.should_update_all_lines || self.shifted_up > 0
    }
    pub fn changed_viewport_lines(&self, viewport_height: usize) -> Vec<usize> {
        if self.renders_all_lines() {
            return (0..viewport_height).collect();
        }
        self.changed_lines
            .iter()
            .filter(|line| **line < viewport_height)
            .copied()
            .collect()
    }
    pub fn update_all_lines(&mut self) {
        self.clear();
        self.should_update_all_lines = true;
    }
    pub fn clear(&mut self) {
        self.changed_lines.clear();
        self.should_update_all_lines = false;
        self.last_changed_line = None;
        self.shifted_up = 0;
    }
    pub fn serialize(
        &self,
        viewport: &[Row],
        osc8_hyperlinks: bool,
        max_size: Option<Size>,
    ) -> Result<String> {
        let mut chunks = Vec::new();
        let mut chunk_starts_a_line = Vec::new();
        for (line_index, line) in viewport.iter().enumerate() {
            let terminal_characters =
                self.extract_line_from_viewport(line_index, viewport, line.width());

            let x = 0;
            let y = line_index;
            let mut chunk = CharacterChunk::new(terminal_characters, x, y);
            chunk.may_have_groups = line.may_have_groups;
            chunks.push(chunk);
            chunk_starts_a_line.push(line.is_canonical || line_index == 0);
        }
        serialize_chunks_with_newlines(
            chunks,
            &chunk_starts_a_line,
            None,
            None,
            self.styled_underlines,
            osc8_hyperlinks,
            max_size,
        )
    }
    pub fn changed_chunks_in_viewport(
        &self,
        viewport: &[Row],
        viewport_width: usize,
        viewport_height: usize,
        x_offset: usize,
        y_offset: usize,
    ) -> Vec<CharacterChunk> {
        let row_chunk = |line_index: usize| {
            let terminal_characters =
                self.extract_line_from_viewport(line_index, viewport, viewport_width);
            let mut chunk =
                CharacterChunk::new(terminal_characters, x_offset, line_index + y_offset);
            chunk.may_have_groups = viewport
                .get(line_index)
                .map(|row| row.may_have_groups)
                .unwrap_or(false);
            chunk
        };
        if self.should_update_all_lines {
            (0..viewport_height).map(row_chunk).collect()
        } else if self.shifted_up > 0 {
            (0..viewport_height).map(row_chunk).collect()
        } else {
            let mut line_changes = self.changed_viewport_lines(viewport_height);
            line_changes.sort_unstable();
            line_changes.into_iter().map(row_chunk).collect()
        }
    }
    fn extract_characters_from_row(
        &self,
        row: &Row,
        viewport_width: usize,
    ) -> Vec<TerminalCharacter> {
        let mut terminal_characters: Vec<TerminalCharacter> = row.columns.iter().cloned().collect();
        // pad row
        let row_width = row.width();
        if row_width < viewport_width {
            let mut pad_character = EMPTY_TERMINAL_CHARACTER;
            if let Some(bg_color) = row.bg_color {
                pad_character
                    .styles
                    .update(|styles| styles.background = Some(bg_color));
            }
            let mut padding = vec![pad_character; viewport_width - row_width];
            terminal_characters.append(&mut padding);
        } else if row_width > viewport_width {
            let mut kept_width = 0;
            let mut truncate_position = 0;
            for character in &terminal_characters {
                if kept_width + character.width() > viewport_width {
                    break;
                }
                kept_width += character.width();
                truncate_position += 1;
            }
            terminal_characters.truncate(truncate_position);
            for _ in kept_width..viewport_width {
                terminal_characters.push(EMPTY_TERMINAL_CHARACTER);
            }
        }
        terminal_characters
    }
    fn extract_line_from_viewport(
        &self,
        line_index: usize,
        viewport: &[Row],
        viewport_width: usize,
    ) -> Vec<TerminalCharacter> {
        match viewport.get(line_index) {
            // TODO: iterator?
            Some(row) => self.extract_characters_from_row(row, viewport_width),
            None => {
                vec![EMPTY_TERMINAL_CHARACTER; viewport_width]
            },
        }
    }
    pub fn changed_rects_in_viewport(&self, viewport_height: usize) -> HashMap<usize, usize> {
        // group the changed lines into "changed_rects", which indicate where the line starts (the
        // hashmap key) and how many lines are in there (its value)
        let mut changed_rects: HashMap<usize, usize> = HashMap::new(); // <start_line_index, line_count>
        let mut last_changed_line_index: Option<usize> = None;
        let mut changed_line_count = 0;
        let mut add_changed_line = |line_index| match last_changed_line_index.as_mut() {
            Some(changed_line_index) => {
                if *changed_line_index + changed_line_count == line_index {
                    changed_line_count += 1
                } else {
                    changed_rects.insert(*changed_line_index, changed_line_count);
                    last_changed_line_index = Some(line_index);
                    changed_line_count = 1;
                }
            },
            None => {
                last_changed_line_index = Some(line_index);
                changed_line_count = 1;
            },
        };

        // TODO: move this whole thing to output_buffer
        let mut lines = self.changed_viewport_lines(viewport_height);
        lines.sort_unstable();
        for line_index in lines {
            add_changed_line(line_index);
        }
        if let Some(changed_line_index) = last_changed_line_index {
            changed_rects.insert(changed_line_index, changed_line_count);
        }
        changed_rects
    }
}

#[cfg(test)]
mod unit;
