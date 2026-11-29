use zellij_utils::errors::prelude::*;

use crate::resize_pty;
use crate::tab::{get_next_terminal_position, HoldForCommand, Pane};

use crate::{
    panes::kitty_graphics::KittyImageStore,
    panes::sixel::SixelImageStore,
    panes::TiledPanes,
    panes::{LinkHandler, PaneId, TerminalPane},
    pty::PtyInstruction,
    thread_bus::ThreadSenders,
    ClientId, NotificationEnd,
};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;
use zellij_utils::{
    data::{Palette, Style},
    input::layout::{Run, TiledPaneLayout},
    input::options::PaneFrameStyle,
    pane_size::{PaneGeom, Size, SizeInPixels, Viewport},
};

pub struct LayoutApplier<'a> {
    viewport: Rc<RefCell<Viewport>>, // includes all non-UI panes
    senders: ThreadSenders,
    sixel_image_store: Rc<RefCell<SixelImageStore>>,
    kitty_image_store: Rc<RefCell<KittyImageStore>>,
    link_handler: Rc<RefCell<LinkHandler>>,
    terminal_emulator_colors: Rc<RefCell<Palette>>,
    terminal_emulator_color_codes: Rc<RefCell<HashMap<usize, String>>>,
    character_cell_size: Rc<RefCell<Option<SizeInPixels>>>,
    style: Style,
    display_area: Rc<RefCell<Size>>, // includes all panes (including eg. the status bar and tab bar in the default layout)
    tiled_panes: &'a mut TiledPanes,
    pane_frame_style: PaneFrameStyle,
    focus_pane_id: &'a mut Option<PaneId>,
    debug: bool,
    arrow_fonts: bool,
    styled_underlines: bool,
    osc8_hyperlinks: bool,
    explicitly_disable_kitty_keyboard_protocol: bool,
    grapheme_clusters: bool,
    blocking_terminal: Option<(u32, NotificationEnd)>,
}

impl<'a> LayoutApplier<'a> {
    pub fn new(
        viewport: &Rc<RefCell<Viewport>>,
        senders: &ThreadSenders,
        sixel_image_store: &Rc<RefCell<SixelImageStore>>,
        kitty_image_store: &Rc<RefCell<KittyImageStore>>,
        link_handler: &Rc<RefCell<LinkHandler>>,
        terminal_emulator_colors: &Rc<RefCell<Palette>>,
        terminal_emulator_color_codes: &Rc<RefCell<HashMap<usize, String>>>,
        character_cell_size: &Rc<RefCell<Option<SizeInPixels>>>,
        style: &Style,
        display_area: &Rc<RefCell<Size>>, // includes all panes (including eg. the status bar and tab bar in the default layout)
        tiled_panes: &'a mut TiledPanes,
        pane_frame_style: PaneFrameStyle,
        focus_pane_id: &'a mut Option<PaneId>,
        debug: bool,
        arrow_fonts: bool,
        styled_underlines: bool,
        osc8_hyperlinks: bool,
        explicitly_disable_kitty_keyboard_protocol: bool,
        blocking_terminal: Option<(u32, NotificationEnd)>,
    ) -> Self {
        let viewport = viewport.clone();
        let senders = senders.clone();
        let sixel_image_store = sixel_image_store.clone();
        let kitty_image_store = kitty_image_store.clone();
        let link_handler = link_handler.clone();
        let terminal_emulator_colors = terminal_emulator_colors.clone();
        let terminal_emulator_color_codes = terminal_emulator_color_codes.clone();
        let character_cell_size = character_cell_size.clone();
        let style = style.clone();
        let display_area = display_area.clone();
        LayoutApplier {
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
            tiled_panes,
            pane_frame_style,
            focus_pane_id,
            debug,
            arrow_fonts,
            styled_underlines,
            osc8_hyperlinks,
            explicitly_disable_kitty_keyboard_protocol,
            grapheme_clusters: false,
            blocking_terminal,
        }
    }
    pub fn with_grapheme_clusters(mut self, grapheme_clusters: bool) -> Self {
        self.grapheme_clusters = grapheme_clusters;
        self
    }
    pub fn apply_layout(
        &mut self,
        layout: TiledPaneLayout,
        new_terminal_ids: Vec<(u32, HoldForCommand)>,
        client_id: ClientId,
    ) -> Result<()> {
        let result = self.apply_tiled_panes_layout(layout, new_terminal_ids.clone(), client_id);
        if result.is_err() {
            let unused_terminal_ids: Vec<(u32, HoldForCommand)> = new_terminal_ids
                .into_iter()
                .filter(|(pid, _)| !self.tiled_panes.panes_contain(&PaneId::Terminal(*pid)))
                .collect();
            self.close_unused_terminal_ids(&unused_terminal_ids);
        }
        result
    }
    pub fn override_layout(
        &mut self,
        tiled_panes_layout: TiledPaneLayout,
        new_terminal_ids: Vec<(u32, HoldForCommand)>,
        retain_existing_terminal_panes: bool,
        client_id: ClientId,
    ) -> Result<()> {
        self.override_tiled_panes_layout_for_existing_panes(
            &tiled_panes_layout,
            new_terminal_ids,
            retain_existing_terminal_panes,
            client_id,
        )
    }
    pub fn override_tiled_panes_layout_for_existing_panes(
        &mut self,
        tiled_panes_layout: &TiledPaneLayout,
        mut new_terminal_ids: Vec<(u32, HoldForCommand)>,
        retain_existing_terminal_panes: bool,
        client_id: ClientId,
    ) -> Result<()> {
        let positions_in_layout = self.flatten_layout(tiled_panes_layout, false)?;

        let mut existing_tab_state = ExistingTabState::new(self.tiled_panes.drain());

        let mut pane_applier = PaneApplier::new(
            &mut self.tiled_panes,
            &self.senders,
            &self.character_cell_size,
        );
        let mut positions_left_without_exact_matches = vec![];

        // look for exact matches (eg. panes that expect a specific command to run in them)
        let mut last_logical_position = None;
        for (layout, position_and_size) in positions_in_layout {
            match existing_tab_state.find_and_extract_exact_pane_with_same_run(&layout.run) {
                Some(pane) => {
                    last_logical_position = position_and_size.logical_position;
                    pane_applier.apply_position_and_size_to_tiled_pane(
                        pane,
                        position_and_size,
                        layout,
                    );
                },
                None => {
                    last_logical_position = position_and_size.logical_position;
                    positions_left_without_exact_matches.push((layout, position_and_size));
                },
            }
        }

        let remaining_pane_ids: Vec<PaneId> = existing_tab_state.pane_ids();
        self.close_non_retained_panes(
            &mut existing_tab_state,
            &remaining_pane_ids,
            retain_existing_terminal_panes,
        );

        let position_result = self.position_new_panes(
            &mut new_terminal_ids,
            &mut positions_left_without_exact_matches,
        );

        // we do this because we have to add the remaining tiled pane ids ONLY AFTER positioning
        // the new panes, otherwise the layout might get borked
        let mut pane_applier = PaneApplier::new(
            &mut self.tiled_panes,
            &self.senders,
            &self.character_cell_size,
        );
        let remaining_pane_ids: Vec<PaneId> = existing_tab_state.pane_ids();
        pane_applier.handle_remaining_tiled_pane_ids(
            remaining_pane_ids,
            existing_tab_state,
            last_logical_position,
        );
        let focus_pane_id = match position_result {
            Ok(result) => result,
            Err(e) => {
                self.close_unused_terminal_ids(&new_terminal_ids);
                self.tiled_panes.move_client_focus_to_existing_panes();
                return Err(e);
            },
        };
        pane_applier.finalize_tiled_state();
        self.close_unused_terminal_ids(&new_terminal_ids);

        if let Some(pane_id) = focus_pane_id {
            *self.focus_pane_id = Some(pane_id);
            self.tiled_panes.focus_pane(pane_id, client_id);
        }

        // in case focused panes were closed by the override
        self.tiled_panes.move_client_focus_to_existing_panes();

        LayoutApplier::offset_viewport(
            self.viewport.clone(),
            self.display_area.clone(),
            self.tiled_panes,
            self.pane_frame_style,
        );
        Ok(())
    }
    fn close_non_retained_panes(
        &self,
        existing_tab_state: &mut ExistingTabState,
        remaining_pane_ids: &[PaneId],
        retain_existing_terminal_panes: bool,
    ) {
        for pane_id in remaining_pane_ids {
            if retain_existing_terminal_panes && matches!(pane_id, PaneId::Terminal(_)) {
                continue;
            }
            existing_tab_state.remove_pane(pane_id);
            match pane_id {
                PaneId::Terminal(_) => {
                    let _ = self
                        .senders
                        .send_to_pty(PtyInstruction::ClosePane(*pane_id, None));
                },
            }
        }
    }
    fn flatten_layout(
        &self,
        layout: &TiledPaneLayout,
        has_existing_panes: bool,
    ) -> Result<Vec<(TiledPaneLayout, PaneGeom)>> {
        let free_space = self.total_space_for_tiled_panes();
        let tiled_panes_count = if has_existing_panes {
            Some(self.tiled_panes.visible_panes_count())
        } else {
            None
        };
        let focus_layout_if_not_focused = if has_existing_panes { false } else { true };
        let mut positions_in_layout = layout
            .position_panes_in_space(
                &free_space,
                tiled_panes_count,
                false,
                focus_layout_if_not_focused,
            )
            .or_else(|_e| {
                // in the error branch, we try to recover by positioning the panes in the space but
                // ignoring the percentage sizes (passing true as the third argument), this is a hack
                // around some issues with the constraint system that should be addressed in a systemic
                // manner
                layout.position_panes_in_space(
                    &free_space,
                    tiled_panes_count,
                    true,
                    focus_layout_if_not_focused,
                )
            })
            .map_err(|e| anyhow!(e))?;
        let mut logical_position = 0;
        for (_layout, position_and_size) in positions_in_layout.iter_mut() {
            position_and_size.logical_position = Some(logical_position);
            logical_position += 1;
        }
        Ok(positions_in_layout)
    }
    fn apply_tiled_panes_layout(
        &mut self,
        layout: TiledPaneLayout,
        mut new_terminal_ids: Vec<(u32, HoldForCommand)>,
        client_id: ClientId,
    ) -> Result<()> {
        let err_context = || format!("failed to apply tiled panes layout");
        let mut positions_in_layout = self.flatten_layout(&layout, false)?;
        let run_instructions_without_a_location = self.position_run_instructions_to_ignore(
            &layout.run_instructions_to_ignore,
            &mut positions_in_layout,
        );
        let focus_pane_id =
            self.position_new_panes(&mut new_terminal_ids, &mut positions_in_layout)?;
        self.handle_run_instructions_without_a_location(
            run_instructions_without_a_location,
            &mut new_terminal_ids,
        );

        self.adjust_viewport().with_context(err_context)?;
        self.set_focused_tiled_pane(focus_pane_id, client_id);
        Ok(())
    }
    fn position_run_instructions_to_ignore(
        &mut self,
        run_instructions_to_ignore: &Vec<Option<Run>>,
        positions_in_layout: &mut Vec<(TiledPaneLayout, PaneGeom)>,
    ) -> Vec<Option<Run>> {
        // here we try to find rooms for the panes that are already running (represented by
        // run_instructions_to_ignore), we try to either find an explicit position (the new
        // layout has a pane with the exact run instruction) or an otherwise free position
        // (the new layout has a pane with None as its run instruction, eg. just `pane` in the
        // layout)
        let mut run_instructions_without_a_location = vec![];
        for run_instruction in run_instructions_to_ignore.clone().drain(..) {
            if self
                .place_running_pane_in_exact_match_location(&run_instruction, positions_in_layout)
            {
                // found exact match
            } else if self
                .place_running_pane_in_empty_location(&run_instruction, positions_in_layout)
            {
                // found empty location
            } else {
                // no room! we'll add it below after we place everything else
                run_instructions_without_a_location.push(run_instruction);
            }
        }
        run_instructions_without_a_location
    }
    fn position_new_panes(
        &mut self,
        new_terminal_ids: &mut Vec<(u32, HoldForCommand)>,
        positions_in_layout: &mut Vec<(TiledPaneLayout, PaneGeom)>,
    ) -> Result<Option<PaneId>> {
        // returns: optional pane id to focus
        // here we open new panes for each run instruction in the layout with the details
        // we got from the pty thread
        let mut focus_pane_id: Option<PaneId> = None;
        let mut set_focus_pane_id = |layout: &TiledPaneLayout, pane_id: PaneId| {
            if layout.focus.unwrap_or(false) && focus_pane_id.is_none() {
                focus_pane_id = Some(pane_id);
            }
        };
        for (layout, position_and_size) in positions_in_layout {
            if !new_terminal_ids.is_empty() {
                // there are still panes left to fill, use the pids we received in this method
                let (pid, hold_for_command) = new_terminal_ids.remove(0);
                self.new_terminal_pane(pid, &hold_for_command, &position_and_size, &layout)?;
                set_focus_pane_id(&layout, PaneId::Terminal(pid));
            }
        }
        Ok(focus_pane_id)
    }
    fn handle_run_instructions_without_a_location(
        &mut self,
        run_instructions_without_a_location: Vec<Option<Run>>,
        new_terminal_ids: &mut Vec<(u32, HoldForCommand)>,
    ) {
        for run_instruction in run_instructions_without_a_location {
            self.tiled_panes
                .assign_geom_for_pane_with_run(run_instruction);
        }
        for (unused_pid, _) in new_terminal_ids {
            let _ = self
                .senders
                .send_to_pty(PtyInstruction::ClosePaneThatWasNotCreated(
                    PaneId::Terminal(*unused_pid),
                    None,
                ));
        }
    }
    fn new_terminal_pane(
        &mut self,
        pid: u32,
        hold_for_command: &HoldForCommand,
        position_and_size: &PaneGeom,
        layout: &TiledPaneLayout,
    ) -> Result<()> {
        let next_terminal_position = get_next_terminal_position(&self.tiled_panes);
        let initial_title = match &layout.run {
            Some(Run::Command(run_command)) => Some(run_command.to_string()),
            _ => None,
        };

        // Check if this terminal should receive the blocking completion_tx
        let notification_end = if let Some((blocking_pid, _)) = &self.blocking_terminal {
            if *blocking_pid == pid {
                self.blocking_terminal.take().map(|(_, tx)| tx)
            } else {
                None
            }
        } else {
            None
        };

        let mut new_pane = TerminalPane::new(
            pid,
            *position_and_size,
            self.style,
            next_terminal_position,
            layout.name.clone().unwrap_or_default(),
            self.link_handler.clone(),
            self.character_cell_size.clone(),
            self.sixel_image_store.clone(),
            self.kitty_image_store.clone(),
            self.terminal_emulator_colors.clone(),
            self.terminal_emulator_color_codes.clone(),
            initial_title,
            layout.run.clone(),
            self.debug,
            self.arrow_fonts,
            self.styled_underlines,
            self.osc8_hyperlinks,
            self.explicitly_disable_kitty_keyboard_protocol,
            notification_end,
        )
        .with_grapheme_clusters(self.grapheme_clusters);
        if let Some(pane_initial_contents) = &layout.pane_initial_contents {
            new_pane.handle_pty_bytes(pane_initial_contents.as_bytes().into());
            new_pane.handle_pty_bytes("\n\r".as_bytes().into());
        }
        new_pane.set_borderless(layout.borderless.unwrap_or(false));
        new_pane.set_border_style_override(layout.border_style.unwrap_or_default());
        if let Some(exclude_from_sync) = layout.exclude_from_sync {
            new_pane.set_exclude_from_sync(exclude_from_sync);
        }
        if layout.default_fg.is_some() || layout.default_bg.is_some() {
            new_pane.set_pane_default_colors(layout.default_fg.clone(), layout.default_bg.clone());
        }
        if let Some(held_command) = hold_for_command {
            new_pane.hold(None, true, held_command.clone());
        }
        self.tiled_panes
            .add_pane_with_existing_geom(PaneId::Terminal(pid), Box::new(new_pane));
        Ok(())
    }
    fn place_running_pane_in_exact_match_location(
        &mut self,
        run_instruction: &Option<Run>,
        positions_in_layout: &mut Vec<(TiledPaneLayout, PaneGeom)>,
    ) -> bool {
        let mut found_exact_match = false;

        if let Some(position) = positions_in_layout
            .iter()
            .position(|(layout, _position_and_size)| &layout.run == run_instruction)
        {
            let (layout, position_and_size) = positions_in_layout.remove(position);
            self.tiled_panes.set_geom_for_pane_with_run(
                layout.run,
                position_and_size,
                layout.borderless,
                layout.border_style,
            );
            found_exact_match = true;
        }
        found_exact_match
    }
    fn place_running_pane_in_empty_location(
        &mut self,
        run_instruction: &Option<Run>,
        positions_in_layout: &mut Vec<(TiledPaneLayout, PaneGeom)>,
    ) -> bool {
        let mut found_empty_location = false;
        if let Some(position) = positions_in_layout
            .iter()
            .position(|(layout, _position_and_size)| layout.run.is_none())
        {
            let (layout, position_and_size) = positions_in_layout.remove(position);
            self.tiled_panes.set_geom_for_pane_with_run(
                run_instruction.clone(),
                position_and_size,
                layout.borderless,
                layout.border_style,
            );
            found_empty_location = true;
        }
        found_empty_location
    }
    fn close_unused_terminal_ids(&self, unused_terminal_ids: &[(u32, HoldForCommand)]) {
        for (unused_pid, _) in unused_terminal_ids {
            log::error!("No pane in layout for terminal {}, closing it", unused_pid);
            let _ = self
                .senders
                .send_to_pty(PtyInstruction::ClosePaneThatWasNotCreated(
                    PaneId::Terminal(*unused_pid),
                    None,
                ));
        }
    }
    fn resize_whole_tab(&mut self, new_screen_size: Size) -> Result<()> {
        self.tiled_panes.resize(new_screen_size);
        Ok(())
    }
    pub fn offset_viewport(
        viewport: Rc<RefCell<Viewport>>,
        display_area: Rc<RefCell<Size>>,
        tiled_panes: &mut TiledPanes,
        pane_frame_style: PaneFrameStyle,
    ) {
        {
            // reset viewport before reapplying offset
            let mut viewport = viewport.borrow_mut();
            *viewport = (*display_area.borrow()).into();
        }
        let ui_pane_geoms = tiled_panes.non_selectable_pane_geoms_inside_viewport();
        {
            let mut viewport = viewport.borrow_mut();
            for geom in &ui_pane_geoms {
                let row_strips = ui_pane_geoms.iter().map(|g| ((g.y, g.rows), (g.x, g.cols)));
                if let Some(remaining_rows) = LayoutApplier::shrink_by_edge_strip(
                    (viewport.y, viewport.rows),
                    (viewport.x, viewport.cols),
                    (geom.y, geom.rows),
                    row_strips,
                ) {
                    (viewport.y, viewport.rows) = remaining_rows;
                }
                let col_strips = ui_pane_geoms.iter().map(|g| ((g.x, g.cols), (g.y, g.rows)));
                if let Some(remaining_cols) = LayoutApplier::shrink_by_edge_strip(
                    (viewport.x, viewport.cols),
                    (viewport.y, viewport.rows),
                    (geom.x, geom.cols),
                    col_strips,
                ) {
                    (viewport.x, viewport.cols) = remaining_cols;
                }
            }
        }
        tiled_panes.set_pane_frames(pane_frame_style);
    }
    fn shrink_by_edge_strip(
        (start, len): (usize, usize),
        (cross_start, cross_len): (usize, usize),
        (strip_start, strip_len): (usize, usize),
        geoms: impl Iterator<Item = ((usize, usize), (usize, usize))>,
    ) -> Option<(usize, usize)> {
        let is_at_start = strip_start == start;
        let is_at_end = strip_start + strip_len == start + len;
        if strip_len == 0 || strip_len >= len || !(is_at_start || is_at_end) {
            return None;
        }
        let mut cross_spans: Vec<(usize, usize)> = geoms
            .filter(|(span, _)| *span == (strip_start, strip_len))
            .map(|(_, cross_span)| cross_span)
            .collect();
        cross_spans.sort_unstable();
        let mut covered_until = cross_start;
        for (cross_span_start, cross_span_len) in cross_spans {
            if cross_span_start > covered_until {
                break;
            }
            covered_until = covered_until.max(cross_span_start + cross_span_len);
        }
        if covered_until < cross_start + cross_len {
            return None;
        }
        let remaining_start = if is_at_start {
            start + strip_len
        } else {
            start
        };
        Some((remaining_start, len - strip_len))
    }
    fn adjust_viewport(&mut self) -> Result<()> {
        // here we offset the viewport after applying a tiled panes layout
        // from borderless panes that are on the edges of the
        // screen, this is so that when we don't have pane boundaries (eg. when they were
        // disabled by the user) boundaries won't be drawn around these panes
        // geometrically, we can only do this with panes that are on the edges of the
        // screen - so it's mostly a best-effort thing
        let err_context = "failed to adjust viewport";

        let display_area = {
            let display_area = self.display_area.borrow();
            *display_area
        };
        self.resize_whole_tab(display_area).context(err_context)?;
        LayoutApplier::offset_viewport(
            self.viewport.clone(),
            self.display_area.clone(),
            self.tiled_panes,
            self.pane_frame_style,
        );
        Ok(())
    }
    fn set_focused_tiled_pane(&mut self, focus_pane_id: Option<PaneId>, client_id: ClientId) {
        if let Some(pane_id) = focus_pane_id {
            *self.focus_pane_id = Some(pane_id);
            self.tiled_panes.focus_pane(pane_id, client_id);
        } else {
            let next_selectable_pane_id = self.tiled_panes.first_selectable_pane_id();
            match next_selectable_pane_id {
                Some(active_pane_id) => {
                    self.tiled_panes.focus_pane(active_pane_id, client_id);
                },
                None => {
                    self.tiled_panes.clear_active_panes();
                },
            }
        }
    }
    fn total_space_for_tiled_panes(&self) -> PaneGeom {
        // for tiled panes we need to take the display area rather than the viewport because the
        // viewport can potentially also be changed
        let (display_area_cols, display_area_rows) = {
            let display_area = self.display_area.borrow();
            (display_area.cols, display_area.rows)
        };

        let mut free_space = PaneGeom::default();
        free_space.cols.set_inner(display_area_cols);
        free_space.rows.set_inner(display_area_rows);
        free_space
    }
}

struct ExistingTabState {
    existing_panes: BTreeMap<PaneId, Box<dyn Pane>>,
}

impl ExistingTabState {
    pub fn new(existing_panes: BTreeMap<PaneId, Box<dyn Pane>>) -> Self {
        ExistingTabState { existing_panes }
    }
    pub fn find_and_extract_exact_pane_with_same_run(
        &mut self,
        run: &Option<Run>,
    ) -> Option<Box<dyn Pane>> {
        let candidates = self.pane_candidates();
        let pane_id = candidates.iter().find_map(|(_pid, p)| {
            if Run::fills_same_layout_slot(p.invoked_with(), run) {
                Some(p.pid())
            } else {
                None
            }
        });
        pane_id.and_then(|p| self.existing_panes.remove(&p))
    }
    pub fn pane_ids(&self) -> Vec<PaneId> {
        self.existing_panes.keys().copied().collect()
    }
    pub fn remove_pane(&mut self, pane_id: &PaneId) -> Option<Box<dyn Pane>> {
        self.existing_panes.remove(pane_id)
    }
    fn pane_candidates(&self) -> Vec<(&PaneId, &Box<dyn Pane>)> {
        let mut candidates: Vec<_> = self.existing_panes.iter().collect();
        candidates.sort_by(|(a_id, a), (b_id, b)| {
            let a_logical_position = a.position_and_size().logical_position;
            let b_logical_position = b.position_and_size().logical_position;
            if a_logical_position != b_logical_position {
                a_logical_position.cmp(&b_logical_position)
            } else {
                a_id.cmp(&b_id)
            }
        });
        candidates
    }
}

struct PaneApplier<'a> {
    new_focused_pane_id: Option<PaneId>,
    tiled_panes: &'a mut TiledPanes,
    senders: ThreadSenders,
    character_cell_size: Rc<RefCell<Option<SizeInPixels>>>,
}

impl<'a> PaneApplier<'a> {
    pub fn new(
        tiled_panes: &'a mut TiledPanes,
        senders: &ThreadSenders,
        character_cell_size: &Rc<RefCell<Option<SizeInPixels>>>,
    ) -> Self {
        PaneApplier {
            new_focused_pane_id: None,
            tiled_panes,
            senders: senders.clone(),
            character_cell_size: character_cell_size.clone(),
        }
    }
    pub fn apply_position_and_size_to_tiled_pane(
        &mut self,
        mut pane: Box<dyn Pane>,
        position_and_size: PaneGeom,
        layout: TiledPaneLayout,
    ) {
        self.apply_layout_properties_to_pane(&mut pane, &layout, Some(position_and_size));
        if layout.focus.unwrap_or(false) {
            self.new_focused_pane_id = Some(pane.pid());
        }
        let _ = resize_pty!(pane, self.os_api, self.senders, self.character_cell_size);
        self.tiled_panes
            .add_pane_with_existing_geom(pane.pid(), pane);
    }

    pub fn handle_remaining_tiled_pane_ids(
        &mut self,
        remaining_pane_ids: Vec<PaneId>,
        mut existing_tab_state: ExistingTabState,
        mut last_logical_position: Option<usize>,
    ) {
        for pane_id in remaining_pane_ids {
            if let Some(pane) = existing_tab_state.remove_pane(&pane_id) {
                if let Some(unplaced_pane) = self.tiled_panes.insert_pane(pane.pid(), pane) {
                    log::error!("No room for pane {:?} in layout, closing it", pane_id);
                    let _ = self
                        .senders
                        .send_to_pty(PtyInstruction::ClosePane(unplaced_pane.pid(), None));
                    continue;
                }
                if let Some(l) = last_logical_position.take() {
                    self.tiled_panes.set_pane_logical_position(pane_id, l);
                    last_logical_position = Some(l + 1);
                }
            }
        }
    }
    pub fn finalize_tiled_state(&mut self) {
        // do some housekeeping to apply various layout properties to panes
        if let Some(pane_id) = self.new_focused_pane_id {
            self.tiled_panes.focus_pane_for_all_clients(pane_id);
        }
        self.tiled_panes.reapply_pane_focus();
    }
    fn apply_layout_properties_to_pane(
        &self,
        pane: &mut Box<dyn Pane>,
        layout: &TiledPaneLayout,
        position_and_size: Option<PaneGeom>,
    ) {
        if let Some(position_and_size) = position_and_size {
            pane.set_geom(position_and_size);
        }
        if let Some(should_be_borderless) = layout.borderless {
            pane.set_borderless(should_be_borderless);
        }
        if let Some(border_style) = layout.border_style {
            pane.set_border_style_override(border_style);
        }
        if let Some(pane_title) = layout.name.as_ref() {
            pane.set_title(pane_title.into());
        }
    }
}
