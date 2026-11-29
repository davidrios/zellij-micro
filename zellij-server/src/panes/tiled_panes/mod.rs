mod pane_resizer;
mod panes_to_hide;
mod tiled_pane_grid;

use crate::panes::kitty_graphics::KittyHostSupport;

#[cfg(test)]
#[path = "./unit/mock_pane.rs"]
mod pane_resizer_test_mock;

#[cfg(test)]
#[path = "./unit/pane_resizer_tests.rs"]
mod pane_resizer_tests;

use crate::resize_pty;
use tiled_pane_grid::{split, TiledPaneGrid, RESIZE_PERCENT};

use crate::{
    os_input_output::ServerOsApi,
    output::Output,
    panes::{ActivePanes, PaneId, ReplacePaneResult},
    tab::{pane_info_for_pane, Pane, MIN_TERMINAL_HEIGHT, MIN_TERMINAL_WIDTH},
    thread_bus::ThreadSenders,
    ui::boundaries::Boundaries,
    ui::pane_contents_and_ui::PaneContentsAndUi,
    ClientId,
};
use panes_to_hide::PanesToHide;
use zellij_utils::{
    data::{
        BorderStyle, BorderStyleOverride, Direction, InputMode, LineStyle, ModeInfo, PaneInfo,
        ResizeStrategy, Style, Styling,
    },
    errors::prelude::*,
    input::{
        command::RunCommand,
        layout::{Run, SplitDirection},
        options::PaneFrameStyle,
    },
    pane_size::{Offset, PaneGeom, Size, SizeInPixels, Viewport},
};

use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap, HashSet},
    rc::Rc,
    time::Instant,
};

fn pane_content_offset(position_and_size: &PaneGeom, viewport: &Viewport) -> (usize, usize) {
    // (columns_offset, rows_offset)
    // if the pane is not on the bottom or right edge on the screen, we need to reserve one space
    // from its content to leave room for the boundary between it and the next pane (if it doesn't
    // draw its own frame)
    let columns_offset = if position_and_size.x + position_and_size.cols.as_usize() < viewport.cols
    {
        1
    } else {
        0
    };
    let rows_offset = if position_and_size.y + position_and_size.rows.as_usize() < viewport.rows {
        1
    } else {
        0
    };
    (columns_offset, rows_offset)
}

pub struct TiledPanes {
    pub panes: BTreeMap<PaneId, Box<dyn Pane>>,
    display_area: Rc<RefCell<Size>>,
    viewport: Rc<RefCell<Viewport>>,
    connected_clients: Rc<RefCell<HashSet<ClientId>>>,
    connected_clients_in_app: Rc<RefCell<HashSet<ClientId>>>,
    client_display_slots: Rc<RefCell<HashMap<ClientId, usize>>>,
    mode_info: Rc<RefCell<HashMap<ClientId, ModeInfo>>>,
    character_cell_size: Rc<RefCell<Option<SizeInPixels>>>,
    default_mode: InputMode,
    style: Style,
    session_is_mirrored: bool,
    active_panes: ActivePanes,
    pane_frame_style: PaneFrameStyle,
    panes_to_hide: PanesToHide,
    fullscreen_is_active: Option<PaneId>,
    fullscreen_covers_ui: Rc<RefCell<bool>>,
    senders: ThreadSenders,
    window_title: Option<String>,
    client_id_to_boundaries: HashMap<ClientId, Boundaries>,
    tombstones_before_increase: Option<(PaneId, Vec<HashMap<PaneId, PaneGeom>>)>,
    tombstones_before_decrease: Option<(PaneId, Vec<HashMap<PaneId, PaneGeom>>)>,
    dimmed_clients: HashSet<ClientId>,
    panes_with_logged_render_errors: HashSet<PaneId>,
}

impl TiledPanes {
    pub fn new(
        display_area: Rc<RefCell<Size>>,
        viewport: Rc<RefCell<Viewport>>,
        connected_clients: Rc<RefCell<HashSet<ClientId>>>,
        connected_clients_in_app: Rc<RefCell<HashSet<ClientId>>>,
        client_display_slots: Rc<RefCell<HashMap<ClientId, usize>>>,
        mode_info: Rc<RefCell<HashMap<ClientId, ModeInfo>>>,
        character_cell_size: Rc<RefCell<Option<SizeInPixels>>>,
        fullscreen_covers_ui: Rc<RefCell<bool>>,
        session_is_mirrored: bool,
        pane_frame_style: PaneFrameStyle,
        default_mode: InputMode,
        style: Style,
        os_api: Box<dyn ServerOsApi>,
        senders: ThreadSenders,
    ) -> Self {
        TiledPanes {
            panes: BTreeMap::new(),
            display_area,
            viewport,
            connected_clients,
            connected_clients_in_app,
            client_display_slots,
            mode_info,
            character_cell_size,
            default_mode,
            style,
            session_is_mirrored,
            active_panes: ActivePanes::new(&os_api),
            pane_frame_style,
            panes_to_hide: PanesToHide::default(),
            fullscreen_is_active: None,
            fullscreen_covers_ui,
            senders,
            window_title: None,
            client_id_to_boundaries: HashMap::new(),
            tombstones_before_increase: None,
            tombstones_before_decrease: None,
            dimmed_clients: HashSet::new(),
            panes_with_logged_render_errors: HashSet::new(),
        }
    }
    pub fn set_client_dimmed(&mut self, client_id: ClientId, dimmed: bool) {
        if dimmed {
            self.dimmed_clients.insert(client_id);
        } else {
            self.dimmed_clients.remove(&client_id);
        }
        self.set_force_render();
    }
    pub fn add_pane_with_existing_geom(&mut self, pane_id: PaneId, mut pane: Box<dyn Pane>) {
        if self.pane_frame_style.draws_full_frames() {
            pane.set_content_offset(Offset::frame(1));
        }
        self.panes.insert(pane_id, pane);
    }
    pub fn replace_active_pane(
        &mut self,
        pane: Box<dyn Pane>,
        client_id: ClientId,
    ) -> ReplacePaneResult {
        let Some(active_pane_id) = self.active_panes.get(&client_id).copied() else {
            log::error!("No active pane to replace for client {}", client_id);
            return Err(pane);
        };
        self.replace_pane(active_pane_id, pane)
    }
    pub fn replace_pane(
        &mut self,
        pane_id: PaneId,
        mut with_pane: Box<dyn Pane>,
    ) -> ReplacePaneResult {
        let with_pane_id = with_pane.pid();
        let Some(removed_pane) = self.panes.remove(&pane_id) else {
            log::error!("Cannot replace pane {:?}: pane not found", pane_id);
            return Err(with_pane);
        };
        if self.pane_frame_style.draws_full_frames() && !with_pane.borderless() {
            with_pane.set_content_offset(Offset::frame(1));
        }
        let removed_pane_geom = removed_pane.position_and_size();
        let removed_pane_geom_override = removed_pane.geom_override();
        with_pane.set_geom(removed_pane_geom);
        match removed_pane_geom_override {
            Some(geom_override) => with_pane.set_geom_override(geom_override),
            None => with_pane.reset_size_and_position_override(),
        };
        self.panes.insert(with_pane_id, with_pane);
        // The replacement inherits the removed pane's geom_override (above);
        // if the removed pane was the fullscreen pane, retarget the fullscreen
        // bookkeeping so unset_fullscreen can later reset the override on the
        // pane that actually carries it.
        if self.fullscreen_is_active == Some(pane_id) {
            self.fullscreen_is_active = Some(with_pane_id);
        }
        self.panes_to_hide
            .replace_beneath_fullscreen(&pane_id, with_pane_id);

        self.move_clients_between_panes(pane_id, with_pane_id);
        self.active_panes.retarget_last_pane(pane_id, with_pane_id);
        self.reapply_pane_frames();
        Ok(removed_pane)
    }
    pub fn insert_pane(&mut self, pane_id: PaneId, pane: Box<dyn Pane>) -> Option<Box<dyn Pane>> {
        let should_relayout = true;
        self.add_pane(pane_id, pane, should_relayout)
    }
    pub fn set_pane_logical_position(&mut self, pane_id: PaneId, logical_position: usize) {
        if let Some(pane) = self.panes.get_mut(&pane_id) {
            let mut position_and_size = pane.position_and_size();
            position_and_size.logical_position = Some(logical_position);
            pane.set_geom(position_and_size);
        }
    }
    pub fn has_room_for_new_pane(&mut self) -> bool {
        let cursor_height_width_ratio = self.cursor_height_width_ratio();
        let pane_grid = TiledPaneGrid::new(
            &mut self.panes,
            &self.panes_to_hide,
            *self.display_area.borrow(),
            *self.viewport.borrow(),
        );
        let has_room_for_new_pane = pane_grid
            .find_room_for_new_pane(cursor_height_width_ratio)
            .is_some();
        has_room_for_new_pane || self.panes.is_empty()
    }

    pub fn assign_geom_for_pane_with_run(&mut self, run: Option<Run>) {
        // here we're removing the first pane we find with this run instruction and re-adding it so
        // that it gets a new geom similar to how it would when being added to the tab originally
        if let Some(pane_id) = self
            .panes
            .iter()
            .find_map(|(pid, p)| {
                if Run::fills_same_layout_slot(p.invoked_with(), &run) {
                    Some(pid)
                } else {
                    None
                }
            })
            .copied()
        {
            if let Some(mut pane) = self.panes.remove(&pane_id) {
                // we must strip the logical position here because it's likely a straggler from
                // this pane's previous tab and would cause chaos if considered in the new one
                let mut pane_geom = pane.position_and_size();
                pane_geom.logical_position = None;
                pane.set_geom(pane_geom);
                self.add_pane_with_existing_geom(pane.pid(), pane);
            }
        }
    }
    fn add_pane(
        &mut self,
        pane_id: PaneId,
        mut pane: Box<dyn Pane>,
        should_relayout: bool,
    ) -> Option<Box<dyn Pane>> {
        if self.panes.is_empty() {
            // the only pane fills the viewport, whatever size it had where it came from (eg. a
            // pane broken out of another tab keeps its old percentages otherwise)
            let viewport = *self.viewport.borrow();
            let mut geom = PaneGeom::from(&Size {
                rows: viewport.rows,
                cols: viewport.cols,
            });
            geom.x = viewport.x;
            geom.y = viewport.y;
            geom.logical_position = pane.position_and_size().logical_position;
            pane.set_geom(geom);
            self.panes.insert(pane_id, pane);
            return None;
        }
        let cursor_height_width_ratio = self.cursor_height_width_ratio();
        let pane_grid = TiledPaneGrid::new(
            &mut self.panes,
            &self.panes_to_hide,
            *self.display_area.borrow(),
            *self.viewport.borrow(),
        );
        let pane_id_and_split_direction =
            pane_grid.find_room_for_new_pane(cursor_height_width_ratio);
        match pane_id_and_split_direction {
            Some((pane_id_to_split, split_direction)) => {
                let Some(pane_to_split) = self.panes.get_mut(&pane_id_to_split) else {
                    log::error!("Pane to split {:?} not found", pane_id_to_split);
                    return Some(pane);
                };
                let size_of_both_panes = pane_to_split.position_and_size();
                match split(split_direction, &size_of_both_panes) {
                    Some((first_geom, second_geom)) => {
                        pane_to_split.set_geom(first_geom);
                        pane.set_geom(second_geom);
                        self.panes.insert(pane_id, pane);
                        if should_relayout {
                            self.relayout(!split_direction);
                        }
                        None
                    },
                    None => {
                        log::error!("Failed to split pane {:?}", pane_id_to_split);
                        Some(pane)
                    },
                }
            },
            None => {
                log::error!("No room to add pane {:?}", pane_id);
                Some(pane)
            },
        }
    }
    pub fn non_selectable_pane_geoms_inside_viewport(&self) -> Vec<Viewport> {
        self.panes
            .values()
            .filter_map(|p| {
                let geom = p.position_and_size();
                // a borderless plugin pane is part of the ui (eg. the tab-bar or the status-bar)
                // and so is offset out of the viewport just like a non-selectable pane - we cannot
                // rely on selectability alone here, because a plugin only reports it once it has
                // loaded, and until then we'd be calculating (and sending to the pty) wrong sizes
                // for the other panes in this tab
                let is_ui_pane = !p.selectable();
                if is_ui_pane && is_inside_viewport(&self.viewport.borrow(), p) {
                    Some(geom.into())
                } else {
                    None
                }
            })
            .collect()
    }
    pub fn first_selectable_pane_id(&self) -> Option<PaneId> {
        self.panes
            .iter()
            .filter(|(_id, pane)| pane.selectable())
            .map(|(id, _)| id.to_owned())
            .next()
    }
    pub fn pane_ids(&self) -> impl Iterator<Item = &PaneId> {
        self.panes.keys()
    }
    pub fn rendered_pane_ids(&self) -> Vec<PaneId> {
        self.panes
            .iter()
            .filter(|(pane_id, _)| !self.panes_to_hide.contains(pane_id))
            .map(|(pane_id, _pane)| *pane_id)
            .collect()
    }
    pub fn resize_pty_all_panes(&mut self) -> Result<()> {
        for pane in self.panes.values_mut() {
            resize_pty!(pane, self.os_api, self.senders, self.character_cell_size)
                .with_context(|| format!("failed to resize PTY in pane {:?}", pane.pid()))
                .non_fatal();
        }
        Ok(())
    }
    pub fn relayout(&mut self, direction: SplitDirection) {
        let mut pane_grid = TiledPaneGrid::new(
            &mut self.panes,
            &self.panes_to_hide,
            *self.display_area.borrow(),
            *self.viewport.borrow(),
        );
        match direction {
            SplitDirection::Horizontal => {
                pane_grid.layout(direction, (*self.display_area.borrow()).cols)
            },
            SplitDirection::Vertical => {
                pane_grid.layout(direction, (*self.display_area.borrow()).rows)
            },
        }
        .or_else(|e| Err(anyError::msg(e)))
        .with_context(|| format!("{:?} relayout of tab failed", direction))
        .non_fatal();

        self.set_pane_frames(self.pane_frame_style);
    }
    pub fn reapply_pane_frames(&mut self) {
        // same as set_pane_frames except it reapplies the current situation
        self.set_pane_frames(self.pane_frame_style);
    }
    pub fn set_pane_frames(&mut self, pane_frame_style: PaneFrameStyle) {
        self.pane_frame_style = pane_frame_style;
        let draws_full_frames = pane_frame_style.draws_full_frames();
        let draws_titles = pane_frame_style.draws_titles();
        let single_selectable_tiled_pane = self
            .panes
            .values()
            .filter(|p| p.selectable() && !p.borderless())
            .count()
            == 1;
        let viewport = *self.viewport.borrow();
        let no_ui_fullscreen_pane_id = if *self.fullscreen_covers_ui.borrow() {
            self.fullscreen_is_active
        } else {
            None
        };
        for pane in self.panes.values_mut() {
            if no_ui_fullscreen_pane_id == Some(pane.pid()) {
                pane.set_frame(false);
                pane.set_content_offset(Offset::default());
                resize_pty!(pane, self.os_api, self.senders, self.character_cell_size).non_fatal();
                continue;
            }
            if !pane.borderless() {
                pane.set_frame(draws_full_frames);
            }

            let pane_viewport = &viewport;

            if draws_full_frames && !pane.borderless() {
                pane.set_content_offset(Offset::frame(1));
            } else if draws_full_frames && pane.borderless() {
                pane.set_content_offset(Offset::default());
            } else if !is_inside_viewport(pane_viewport, pane) {
                pane.set_content_offset(Offset::default());
            } else {
                let position_and_size = pane.current_geom();
                let (pane_columns_offset, pane_rows_offset) =
                    pane_content_offset(&position_and_size, pane_viewport);
                let reserve_title_row =
                    draws_titles && !pane.borderless() && !single_selectable_tiled_pane;
                if reserve_title_row {
                    pane.set_content_offset(Offset::shift_right_top_and_bottom(
                        pane_columns_offset,
                        1,
                        pane_rows_offset,
                    ));
                } else {
                    pane.set_content_offset(Offset::shift(pane_rows_offset, pane_columns_offset));
                }
            }

            resize_pty!(pane, self.os_api, self.senders, self.character_cell_size).non_fatal();
        }
        self.reset_boundaries();
    }
    pub fn can_split_pane_horizontally(&mut self, client_id: ClientId) -> bool {
        match self.active_panes.get(&client_id).copied() {
            Some(active_pane_id) => self.can_split_pane_id_horizontally(active_pane_id),
            None => false,
        }
    }
    pub fn can_split_pane_id_horizontally(&mut self, active_pane_id: PaneId) -> bool {
        if let Some(active_pane) = self.panes.get_mut(&active_pane_id) {
            let full_pane_size = active_pane.position_and_size();

            if full_pane_size.rows.as_usize() < MIN_TERMINAL_HEIGHT * 2 {
                return false;
            } else {
                return split(SplitDirection::Horizontal, &full_pane_size).is_some();
            }
        }
        false
    }
    pub fn can_split_pane_vertically(&mut self, client_id: ClientId) -> bool {
        match self.active_panes.get(&client_id).copied() {
            Some(active_pane_id) => self.can_split_pane_id_vertically(active_pane_id),
            None => false,
        }
    }
    pub fn can_split_pane_id_vertically(&mut self, active_pane_id: PaneId) -> bool {
        if let Some(active_pane) = self.panes.get_mut(&active_pane_id) {
            let full_pane_size = active_pane.position_and_size();

            if full_pane_size.cols.as_usize() < MIN_TERMINAL_WIDTH * 2 {
                return false;
            }
            return split(SplitDirection::Vertical, &full_pane_size).is_some();
        }
        false
    }
    pub fn split_pane_horizontally(
        &mut self,
        pid: PaneId,
        new_pane: Box<dyn Pane>,
        client_id: ClientId,
    ) -> Option<Box<dyn Pane>> {
        let Some(active_pane_id) = self.active_panes.get(&client_id).copied() else {
            log::error!("No active pane to split for client {}", client_id);
            return Some(new_pane);
        };
        self.split_pane_id_horizontally(pid, new_pane, active_pane_id)
    }
    pub fn split_pane_id_horizontally(
        &mut self,
        pid: PaneId,
        mut new_pane: Box<dyn Pane>,
        active_pane_id: PaneId,
    ) -> Option<Box<dyn Pane>> {
        let Some(full_pane_size) = self
            .panes
            .get(&active_pane_id)
            .map(|p| p.position_and_size())
        else {
            log::error!("Pane to split {:?} not found", active_pane_id);
            return Some(new_pane);
        };
        let Some(active_pane) = self.panes.get_mut(&active_pane_id) else {
            log::error!("Pane to split {:?} not found", active_pane_id);
            return Some(new_pane);
        };
        if let Some((top_winsize, bottom_winsize)) =
            split(SplitDirection::Horizontal, &full_pane_size)
        {
            active_pane.set_geom(top_winsize);

            new_pane.set_geom(bottom_winsize);
            self.panes.insert(pid, new_pane);
            self.relayout(SplitDirection::Vertical);
            None
        } else {
            log::error!("Failed to split pane {:?}", active_pane_id);
            Some(new_pane)
        }
    }
    pub fn split_pane_vertically(
        &mut self,
        pid: PaneId,
        new_pane: Box<dyn Pane>,
        client_id: ClientId,
    ) -> Option<Box<dyn Pane>> {
        let Some(active_pane_id) = self.active_panes.get(&client_id).copied() else {
            log::error!("No active pane to split for client {}", client_id);
            return Some(new_pane);
        };
        self.split_pane_id_vertically(pid, new_pane, active_pane_id)
    }
    pub fn split_pane_id_vertically(
        &mut self,
        pid: PaneId,
        mut new_pane: Box<dyn Pane>,
        active_pane_id: PaneId,
    ) -> Option<Box<dyn Pane>> {
        let Some(full_pane_size) = self
            .panes
            .get(&active_pane_id)
            .map(|p| p.position_and_size())
        else {
            log::error!("Pane to split {:?} not found", active_pane_id);
            return Some(new_pane);
        };
        let Some(active_pane) = self.panes.get_mut(&active_pane_id) else {
            log::error!("Pane to split {:?} not found", active_pane_id);
            return Some(new_pane);
        };
        if let Some((left_winsize, right_winsize)) =
            split(SplitDirection::Vertical, &full_pane_size)
        {
            active_pane.set_geom(left_winsize);

            new_pane.set_geom(right_winsize);
            self.panes.insert(pid, new_pane);
            self.relayout(SplitDirection::Horizontal);
            None
        } else {
            log::error!("Failed to split pane {:?}", active_pane_id);
            Some(new_pane)
        }
    }
    pub fn focus_pane_for_all_clients(&mut self, pane_id: PaneId) {
        let connected_clients: Vec<ClientId> =
            self.connected_clients.borrow().iter().copied().collect();
        for client_id in connected_clients {
            self.focus_pane(pane_id, client_id);
        }
        self.set_force_render();
        self.reapply_pane_frames();
    }
    pub fn reapply_pane_focus(&mut self) {
        let connected_clients: Vec<ClientId> =
            self.connected_clients.borrow().iter().copied().collect();
        for client_id in connected_clients {
            match &self.active_panes.get(&client_id).copied() {
                Some(pane_id) => {
                    self.active_panes
                        .insert(client_id, *pane_id, &mut self.panes);
                    self.set_pane_active_at(*pane_id);
                },
                None => {
                    if let Some(first_pane_id) = self.first_selectable_pane_id() {
                        let pane_id = first_pane_id;
                        self.active_panes
                            .insert(client_id, pane_id, &mut self.panes);
                        self.set_pane_active_at(pane_id);
                    }
                },
            }
        }
        self.set_force_render();
        self.reapply_pane_frames();
    }
    pub fn focus_pane(&mut self, pane_id: PaneId, client_id: ClientId) {
        let pane_is_selectable = self
            .panes
            .get(&pane_id)
            .map(|p| p.selectable())
            .unwrap_or(false);
        if !pane_is_selectable {
            log::error!("Cannot focus pane {:?} as it is not selectable!", pane_id);
            return;
        }
        if let Some(focused_pane) = self.active_panes.get(&client_id).copied() {
            if pane_id != focused_pane {
                self.active_panes.set_last_pane(client_id, focused_pane);
            }
        }
        if self.panes_to_hide.contains(&pane_id) {
            // this means there is a fullscreen pane that is not the current pane, let's unset it
            // before changing focus
            self.unset_fullscreen();
        }
        self.active_panes
            .insert(client_id, pane_id, &mut self.panes);
        if self.session_is_mirrored {
            // move all clients
            let connected_clients: Vec<ClientId> =
                self.connected_clients.borrow().iter().copied().collect();
            for client_id in connected_clients {
                self.active_panes
                    .insert(client_id, pane_id, &mut self.panes);
            }
        }
        self.reset_boundaries();
    }
    pub fn focus_pane_if_exists(&mut self, pane_id: PaneId, client_id: ClientId) -> Result<()> {
        if self.panes.get(&pane_id).is_some() {
            self.focus_pane(pane_id, client_id);
            Ok(())
        } else {
            Err(anyhow!("Pane not found"))
        }
    }
    pub fn focus_pane_if_client_not_focused(&mut self, pane_id: PaneId, client_id: ClientId) {
        match self.active_panes.get(&client_id) {
            Some(already_focused_pane_id) => self.focus_pane(*already_focused_pane_id, client_id),
            None => self.focus_pane(pane_id, client_id),
        }
    }
    pub fn clear_active_panes(&mut self) {
        self.active_panes.clear(&mut self.panes);
        self.reset_boundaries();
    }
    pub fn first_active_pane_id(&self) -> Option<PaneId> {
        self.connected_clients
            .borrow()
            .iter()
            .next()
            .and_then(|first_client_id| self.active_panes.get(first_client_id).copied())
    }
    pub fn focused_pane_id(&self, client_id: ClientId) -> Option<PaneId> {
        self.active_panes.get(&client_id).copied()
    }
    #[allow(clippy::borrowed_box)]
    pub fn get_pane(&self, pane_id: PaneId) -> Option<&Box<dyn Pane>> {
        self.panes.get(&pane_id)
    }
    pub fn get_pane_mut(&mut self, pane_id: PaneId) -> Option<&mut Box<dyn Pane>> {
        self.panes.get_mut(&pane_id)
    }
    pub fn get_active_pane_id(&self, client_id: ClientId) -> Option<PaneId> {
        self.active_panes.get(&client_id).copied()
    }
    pub fn get_last_pane_id(&self, client_id: ClientId) -> Option<PaneId> {
        self.active_panes.get_last(&client_id).copied()
    }
    pub fn panes_contain(&self, pane_id: &PaneId) -> bool {
        self.panes.contains_key(pane_id)
    }
    pub fn set_force_render(&mut self) {
        for pane in self.panes.values_mut() {
            pane.set_should_render(true);
            pane.set_should_render_boundaries(true);
            pane.render_full_viewport();
        }
        self.reset_boundaries();
    }
    pub fn has_active_panes(&self) -> bool {
        !self.active_panes.is_empty()
    }
    pub fn render(
        &mut self,
        output: &mut Output,
        client_id_override: Option<ClientId>,
    ) -> Result<()> {
        let err_context = || "failed to render tiled panes";

        let mut connected_clients: HashSet<ClientId> =
            { self.connected_clients.borrow().iter().copied().collect() };

        // If we have a client_id_override (rendering for one specific client), add it temporarily
        if let Some(override_id) = client_id_override {
            connected_clients.insert(override_id);
        }

        let connected_clients: Vec<ClientId> = connected_clients.into_iter().collect();
        let multiple_users_exist_in_session = { self.connected_clients_in_app.borrow().len() > 1 };
        let mut client_id_to_boundaries: HashMap<ClientId, Boundaries> = HashMap::new();
        let fallback_line_style = self
            .style
            .border_style
            .uniform_style()
            .unwrap_or(LineStyle::Single);
        let active_panes: HashMap<ClientId, PaneId> = self
            .active_panes
            .iter()
            .filter(|(client_id, _pane_id)| connected_clients.contains(client_id))
            .map(|(client_id, pane_id)| (*client_id, *pane_id))
            .collect();
        let content_pane_count = self
            .panes
            .iter()
            .filter(|(_, p)| p.selectable() && !p.borderless())
            .count();
        let omit_pane_title = self.pane_frame_style.draws_titles() && content_pane_count == 1;
        macro_rules! log_render_error {
            ($logged:expr, $failed:ident, $pane_id:expr, $err_context:expr, $result:expr) => {
                if let Err(e) = $result {
                    if !$logged.contains(&$pane_id) && !$failed.contains(&$pane_id) {
                        Err::<(), _>(e).with_context($err_context).non_fatal();
                    }
                    $failed.insert($pane_id);
                }
            };
        }
        let mut panes_that_failed_to_render: HashSet<PaneId> = HashSet::new();
        for (kind, pane) in self.panes.iter_mut() {
            match kind {
                PaneId::Terminal(_) => {
                    output.add_pane_contents(
                        &connected_clients,
                        pane.pid(),
                        pane.pane_contents(None, false, None),
                    );
                    if output.collect_ansi_pane_contents {
                        output.add_pane_contents_with_ansi(
                            &connected_clients,
                            pane.pid(),
                            pane.pane_contents_with_ansi(None, false, None),
                        );
                    }
                },
            }

            if !self.panes_to_hide.contains(&pane.pid()) {
                let pane_is_no_ui_fullscreen = *self.fullscreen_covers_ui.borrow()
                    && self.fullscreen_is_active == Some(pane.pid());
                let should_draw_pane_frames =
                    self.pane_frame_style.draws_full_frames() && !pane_is_no_ui_fullscreen;
                let pane_is_selectable = pane.selectable();
                let mut pane_contents_and_ui = PaneContentsAndUi::new(
                    pane,
                    output,
                    self.style,
                    &active_panes,
                    multiple_users_exist_in_session,
                    should_draw_pane_frames,
                    omit_pane_title,
                    self.dimmed_clients.clone(),
                    &self.client_display_slots.borrow(),
                );
                for client_id in &connected_clients {
                    let client_mode = self
                        .mode_info
                        .borrow()
                        .get(client_id)
                        .map(|mode_info| mode_info.mode)
                        .unwrap_or(self.default_mode);
                    let err_context =
                        || format!("failed to render tiled panes for client {client_id}");
                    if pane_is_no_ui_fullscreen {
                    } else if self.pane_frame_style.draws_full_frames() {
                        log_render_error!(
                            self.panes_with_logged_render_errors,
                            panes_that_failed_to_render,
                            *kind,
                            err_context,
                            pane_contents_and_ui.render_pane_frame(
                                *client_id,
                                client_mode,
                                self.session_is_mirrored,
                                pane_is_selectable,
                            )
                        );
                    } else if self.pane_frame_style.draws_titles() {
                        log_render_error!(
                            self.panes_with_logged_render_errors,
                            panes_that_failed_to_render,
                            *kind,
                            err_context,
                            pane_contents_and_ui.render_pane_frame(
                                *client_id,
                                client_mode,
                                self.session_is_mirrored,
                                pane_is_selectable,
                            )
                        );
                        let boundaries =
                            client_id_to_boundaries
                                .entry(*client_id)
                                .or_insert_with(|| {
                                    Boundaries::new(*self.viewport.borrow(), fallback_line_style)
                                });
                        pane_contents_and_ui.render_pane_boundaries(
                            *client_id,
                            client_mode,
                            boundaries,
                            self.session_is_mirrored,
                        );
                    } else {
                        let boundaries =
                            client_id_to_boundaries
                                .entry(*client_id)
                                .or_insert_with(|| {
                                    Boundaries::new(*self.viewport.borrow(), fallback_line_style)
                                });
                        pane_contents_and_ui.render_pane_boundaries(
                            *client_id,
                            client_mode,
                            boundaries,
                            self.session_is_mirrored,
                        );
                    }
                    pane_contents_and_ui.render_terminal_title_if_needed(
                        *client_id,
                        client_mode,
                        &mut self.window_title,
                    );
                }
                {
                    let PaneId::Terminal(..) = kind;
                    log_render_error!(
                        self.panes_with_logged_render_errors,
                        panes_that_failed_to_render,
                        *kind,
                        err_context,
                        pane_contents_and_ui.render_pane_contents_to_multiple_clients(
                            connected_clients.iter().copied(),
                        )
                    );
                }
                for client_id in &connected_clients {
                    log_render_error!(
                        self.panes_with_logged_render_errors,
                        panes_that_failed_to_render,
                        *kind,
                        err_context,
                        pane_contents_and_ui.render_fake_cursor_if_needed(*client_id)
                    );
                }
            }
        }
        self.panes_with_logged_render_errors = panes_that_failed_to_render;
        // render boundaries if needed
        for (client_id, boundaries) in client_id_to_boundaries {
            let mut boundaries_to_render = match boundaries
                .render(self.client_id_to_boundaries.get(&client_id))
                .with_context(err_context)
            {
                Ok(boundaries_to_render) => boundaries_to_render,
                Err(e) => {
                    Err::<(), _>(e).non_fatal();
                    continue;
                },
            };
            self.client_id_to_boundaries.insert(client_id, boundaries);
            if self.dimmed_clients.contains(&client_id) {
                crate::ui::pane_contents_and_ui::dim_character_chunks(&mut boundaries_to_render);
            }
            output
                .add_character_chunks_to_client(client_id, boundaries_to_render)
                .with_context(err_context)
                .non_fatal();
        }
        Ok(())
    }
    pub fn get_panes(&self) -> impl Iterator<Item = (&PaneId, &Box<dyn Pane>)> {
        self.panes.iter()
    }
    pub fn set_geom_for_pane_with_run(
        &mut self,
        run: Option<Run>,
        geom: PaneGeom,
        should_be_borderless: Option<bool>,
        border_style: Option<BorderStyleOverride>,
    ) {
        match self
            .panes
            .iter_mut()
            .find(|(_, p)| Run::fills_same_layout_slot(p.invoked_with(), &run))
        {
            Some((_, pane)) => {
                pane.set_geom(geom);
                if let Some(border_style) = border_style {
                    pane.set_border_style_override(border_style);
                }

                if let Some(should_be_borderless) = should_be_borderless {
                    pane.set_borderless(should_be_borderless);
                    if should_be_borderless {
                        pane.set_content_offset(Offset::default());
                    } else {
                        pane.set_content_offset(Offset::frame(1));
                    }
                } else if self.pane_frame_style.draws_full_frames() {
                    pane.set_content_offset(Offset::frame(1));
                }
            },
            None => {
                log::error!("Failed to find pane with run: {:?}", run);
            },
        }
    }
    fn display_area_changed(&self, new_screen_size: Size) -> bool {
        let display_area = self.display_area.borrow();
        new_screen_size.rows != display_area.rows || new_screen_size.cols != display_area.cols
    }

    pub fn resize(&mut self, new_screen_size: Size) {
        {
            if self.display_area_changed(new_screen_size) {
                self.clear_tombstones();
            }
            let mut display_area = self.display_area.borrow_mut();
            let mut viewport = self.viewport.borrow_mut();
            let Size { rows, cols } = new_screen_size;
            let mut pane_grid = TiledPaneGrid::new(
                &mut self.panes,
                &self.panes_to_hide,
                *display_area,
                *viewport,
            );

            let resize_horizontally = |pane_grid: &mut TiledPaneGrid,
                                       display_area: &mut Size,
                                       viewport: &mut Viewport,
                                       cols: usize|
             -> bool {
                match pane_grid.layout(SplitDirection::Horizontal, cols) {
                    Ok(_) => {
                        let column_difference = cols as isize - display_area.cols as isize;
                        viewport.cols = (viewport.cols as isize + column_difference) as usize;
                        display_area.cols = cols;
                        true
                    },
                    Err(e) => match e.downcast_ref::<ZellijError>() {
                        Some(ZellijError::PaneSizeUnchanged) => true,
                        _ => false,
                    },
                }
            };

            let resize_vertically = |pane_grid: &mut TiledPaneGrid,
                                     display_area: &mut Size,
                                     viewport: &mut Viewport,
                                     rows: usize|
             -> bool {
                match pane_grid.layout(SplitDirection::Vertical, rows) {
                    Ok(_) => {
                        let row_difference = rows as isize - display_area.rows as isize;
                        viewport.rows = (viewport.rows as isize + row_difference) as usize;
                        display_area.rows = rows;
                        true
                    },
                    Err(e) => match e.downcast_ref::<ZellijError>() {
                        Some(ZellijError::PaneSizeUnchanged) => true,
                        _ => false,
                    },
                }
            };

            let successfully_resized_horizontally =
                resize_horizontally(&mut pane_grid, &mut display_area, &mut viewport, cols);
            if successfully_resized_horizontally {
                resize_vertically(&mut pane_grid, &mut display_area, &mut viewport, rows);
            } else {
                log::warn!("Failed to resize horizontally, attempting to first resize vertically");
                let successfully_resized_vertically =
                    resize_vertically(&mut pane_grid, &mut display_area, &mut viewport, rows);
                if successfully_resized_vertically {
                    resize_horizontally(&mut pane_grid, &mut display_area, &mut viewport, cols);
                } else {
                    log::error!("Failed to resize vertically, will not attempt again.");
                }
            }
            display_area.rows = rows;
            display_area.cols = cols;
        }
        self.set_pane_frames(self.pane_frame_style);
    }

    pub fn resize_active_pane(
        &mut self,
        client_id: ClientId,
        strategy: &ResizeStrategy,
    ) -> Result<()> {
        if let Some(active_pane_id) = self.get_active_pane_id(client_id) {
            self.resize_pane_with_id(*strategy, active_pane_id, None)?;
        }

        Ok(())
    }
    fn clear_tombstones(&mut self) {
        self.tombstones_before_increase = None;
        self.tombstones_before_decrease = None;
    }
    pub fn resize_pane_with_id(
        &mut self,
        strategy: ResizeStrategy,
        pane_id: PaneId,
        resize_percent: Option<(f64, f64)>,
    ) -> Result<bool> {
        let err_context = || format!("failed to resize pand with id: {:?}", pane_id);

        let mut pane_grid = TiledPaneGrid::new(
            &mut self.panes,
            &self.panes_to_hide,
            *self.display_area.borrow(),
            *self.viewport.borrow(),
        );

        let mut pane_size_changed = false;
        match pane_grid
            .change_pane_size(
                &pane_id,
                &strategy,
                resize_percent.unwrap_or((RESIZE_PERCENT, RESIZE_PERCENT)),
            )
            .with_context(err_context)
        {
            Ok(changed) => {
                pane_size_changed = changed;
            },
            Err(err) => match err.downcast_ref::<ZellijError>() {
                Some(ZellijError::PaneSizeUnchanged) => {
                    // try once more with double the resize percent, but let's keep it at that
                    match pane_grid
                        .change_pane_size(
                            &pane_id,
                            &strategy,
                            (RESIZE_PERCENT * 2.0, RESIZE_PERCENT * 2.0),
                        )
                        .with_context(err_context)
                    {
                        Ok(_) => {},
                        Err(err) => match err.downcast_ref::<ZellijError>() {
                            Some(ZellijError::PaneSizeUnchanged) => Err::<(), _>(err).non_fatal(),
                            _ => {
                                return Err(err);
                            },
                        },
                    }
                },
                _ => {
                    return Err(err);
                },
            },
        }

        for pane in self.panes.values_mut() {
            // TODO: only for the panes whose width/height actually changed
            resize_pty!(pane, self.os_api, self.senders, self.character_cell_size).non_fatal();
        }
        self.reset_boundaries();
        Ok(pane_size_changed)
    }

    pub fn pane_edge_can_move(&mut self, pane_id: PaneId, direction: Direction) -> bool {
        let pane_grid = TiledPaneGrid::new(
            &mut self.panes,
            &self.panes_to_hide,
            *self.display_area.borrow(),
            *self.viewport.borrow(),
        );
        pane_grid.edge_can_move(&pane_id, direction)
    }

    pub fn resize_pane_with_strategies(
        &mut self,
        pane_id: PaneId,
        strategies: &[ResizeStrategy],
        change_by: (f64, f64),
    ) -> Result<()> {
        let err_context = || format!("failed to resize pane {:?} with strategies", pane_id);

        let mut pane_grid = TiledPaneGrid::new(
            &mut self.panes,
            &self.panes_to_hide,
            *self.display_area.borrow(),
            *self.viewport.borrow(),
        );

        for strategy in strategies {
            let _ = pane_grid
                .change_pane_size(&pane_id, strategy, change_by)
                .with_context(err_context);
        }

        for pane in self.panes.values_mut() {
            resize_pty!(pane, self.os_api, self.senders, self.character_cell_size).non_fatal();
        }
        self.reset_boundaries();
        Ok(())
    }

    pub fn focus_next_pane(&mut self, client_id: ClientId) {
        let Some(active_pane_id) = self.get_active_pane_id(client_id) else {
            return;
        };
        let next_active_pane_id = {
            let pane_grid = TiledPaneGrid::new(
                &mut self.panes,
                &self.panes_to_hide,
                *self.display_area.borrow(),
                *self.viewport.borrow(),
            );
            pane_grid.next_selectable_pane_id(&active_pane_id)
        };
        let Some(next_active_pane_id) = next_active_pane_id else {
            return;
        };

        if active_pane_id != next_active_pane_id {
            self.active_panes.set_last_pane(client_id, active_pane_id);
        }
        self.active_panes
            .insert(client_id, next_active_pane_id, &mut self.panes);
        self.set_pane_active_at(next_active_pane_id);
        self.reset_boundaries();
    }
    pub fn focus_previous_pane(&mut self, client_id: ClientId) {
        let Some(active_pane_id) = self.get_active_pane_id(client_id) else {
            return;
        };
        let next_active_pane_id = {
            let pane_grid = TiledPaneGrid::new(
                &mut self.panes,
                &self.panes_to_hide,
                *self.display_area.borrow(),
                *self.viewport.borrow(),
            );
            pane_grid.previous_selectable_pane_id(&active_pane_id)
        };
        let Some(next_active_pane_id) = next_active_pane_id else {
            return;
        };

        if active_pane_id != next_active_pane_id {
            self.active_panes.set_last_pane(client_id, active_pane_id);
        }
        self.active_panes
            .insert(client_id, next_active_pane_id, &mut self.panes);
        self.set_pane_active_at(next_active_pane_id);
        self.reset_boundaries();
    }
    pub fn focus_last_pane(&mut self, client_id: ClientId) {
        let Some(last_pane_id) = self.get_last_pane_id(client_id) else {
            self.focus_previous_pane(client_id);
            return;
        };

        let Some(previously_active_pane_id) = self.active_panes.get(&client_id).copied() else {
            return;
        };
        if !self.panes.contains_key(&last_pane_id) || last_pane_id == previously_active_pane_id {
            self.focus_previous_pane(client_id);
            return;
        }

        if let Some(previously_active_pane) = self.panes.get_mut(&previously_active_pane_id) {
            previously_active_pane.set_should_render(true);
            previously_active_pane.render_full_viewport();
        }

        let Some(next_active_pane) = self.panes.get_mut(&last_pane_id) else {
            return;
        };
        next_active_pane.set_should_render(true);
        // we render the full viewport to remove any ui elements that might have been
        // there before (eg. another user's cursor)
        next_active_pane.render_full_viewport();

        self.focus_pane(last_pane_id, client_id);
        self.set_pane_active_at(last_pane_id);
    }
    fn set_pane_active_at(&mut self, pane_id: PaneId) {
        if let Some(pane) = self.get_pane_mut(pane_id) {
            pane.set_active_at(Instant::now());
        }
    }
    pub fn cursor_height_width_ratio(&self) -> Option<usize> {
        let character_cell_size = self.character_cell_size.borrow();
        character_cell_size.map(|size_in_pixels| {
            (size_in_pixels.height as f64 / size_in_pixels.width as f64).round() as usize
        })
    }
    pub fn focus_pane_on_edge(&mut self, direction: Direction, client_id: ClientId) {
        let pane_grid = TiledPaneGrid::new(
            &mut self.panes,
            &self.panes_to_hide,
            *self.display_area.borrow(),
            *self.viewport.borrow(),
        );
        let Some(next_index) = pane_grid.pane_id_on_edge(direction) else {
            return;
        };
        if let Some(previously_active_pane) = self
            .active_panes
            .get(&client_id)
            .copied()
            .and_then(|active_pane_id| self.panes.get_mut(&active_pane_id))
        {
            previously_active_pane.set_should_render(true);
            previously_active_pane.render_full_viewport();
        }
        if let Some(next_active_pane) = self.panes.get_mut(&next_index) {
            next_active_pane.set_should_render(true);
            next_active_pane.render_full_viewport();
        }

        self.focus_pane(next_index, client_id);
        self.set_pane_active_at(next_index);
    }
    pub fn move_focus_left(&mut self, client_id: ClientId) -> bool {
        match self.get_active_pane_id(client_id) {
            Some(active_pane_id) => {
                let pane_grid = TiledPaneGrid::new(
                    &mut self.panes,
                    &self.panes_to_hide,
                    *self.display_area.borrow(),
                    *self.viewport.borrow(),
                );
                let next_index = pane_grid.next_selectable_pane_id_to_the_left(&active_pane_id);
                match next_index {
                    Some(p) => {
                        if let Some(previously_active_pane) = self.panes.get_mut(&active_pane_id) {
                            previously_active_pane.set_should_render(true);
                            previously_active_pane.render_full_viewport();
                        }

                        if let Some(next_active_pane) = self.panes.get_mut(&p) {
                            next_active_pane.set_should_render(true);
                            next_active_pane.render_full_viewport();
                        }

                        self.focus_pane(p, client_id);
                        self.set_pane_active_at(p);

                        true
                    },
                    None => false,
                }
            },
            None => false,
        }
    }
    pub fn move_focus_down(&mut self, client_id: ClientId) -> bool {
        match self.get_active_pane_id(client_id) {
            Some(active_pane_id) => {
                let pane_grid = TiledPaneGrid::new(
                    &mut self.panes,
                    &self.panes_to_hide,
                    *self.display_area.borrow(),
                    *self.viewport.borrow(),
                );
                let next_index = pane_grid.next_selectable_pane_id_below(&active_pane_id);
                match next_index {
                    Some(p) => {
                        if let Some(previously_active_pane) = self.panes.get_mut(&active_pane_id) {
                            previously_active_pane.set_should_render(true);
                            previously_active_pane.render_full_viewport();
                        }

                        if let Some(next_active_pane) = self.panes.get_mut(&p) {
                            next_active_pane.set_should_render(true);
                            next_active_pane.render_full_viewport();
                        }

                        self.focus_pane(p, client_id);
                        self.set_pane_active_at(p);

                        true
                    },
                    None => false,
                }
            },
            None => false,
        }
    }
    pub fn move_focus_up(&mut self, client_id: ClientId) -> bool {
        match self.get_active_pane_id(client_id) {
            Some(active_pane_id) => {
                let pane_grid = TiledPaneGrid::new(
                    &mut self.panes,
                    &self.panes_to_hide,
                    *self.display_area.borrow(),
                    *self.viewport.borrow(),
                );
                let next_index = pane_grid.next_selectable_pane_id_above(&active_pane_id);
                match next_index {
                    Some(p) => {
                        if let Some(previously_active_pane) = self.panes.get_mut(&active_pane_id) {
                            previously_active_pane.set_should_render(true);
                            previously_active_pane.render_full_viewport();
                        }

                        if let Some(next_active_pane) = self.panes.get_mut(&p) {
                            next_active_pane.set_should_render(true);
                            next_active_pane.render_full_viewport();
                        }

                        self.focus_pane(p, client_id);
                        self.set_pane_active_at(p);

                        true
                    },
                    None => false,
                }
            },
            None => false,
        }
    }
    pub fn move_focus_right(&mut self, client_id: ClientId) -> bool {
        match self.get_active_pane_id(client_id) {
            Some(active_pane_id) => {
                let pane_grid = TiledPaneGrid::new(
                    &mut self.panes,
                    &self.panes_to_hide,
                    *self.display_area.borrow(),
                    *self.viewport.borrow(),
                );
                let next_index = pane_grid.next_selectable_pane_id_to_the_right(&active_pane_id);
                match next_index {
                    Some(p) => {
                        if let Some(previously_active_pane) = self.panes.get_mut(&active_pane_id) {
                            previously_active_pane.set_should_render(true);
                            previously_active_pane.render_full_viewport();
                        }

                        if let Some(next_active_pane) = self.panes.get_mut(&p) {
                            next_active_pane.set_should_render(true);
                            next_active_pane.render_full_viewport();
                        }

                        self.focus_pane(p, client_id);
                        self.set_pane_active_at(p);

                        true
                    },
                    None => false,
                }
            },
            None => false,
        }
    }
    pub fn move_active_pane(&mut self, search_backwards: bool, client_id: ClientId) {
        if let Some(active_pane_id) = self.get_active_pane_id(client_id) {
            self.move_pane(search_backwards, active_pane_id)
        }
    }
    pub fn move_pane(&mut self, search_backwards: bool, pane_id: PaneId) {
        let new_position_id = {
            let pane_grid = TiledPaneGrid::new(
                &mut self.panes,
                &self.panes_to_hide,
                *self.display_area.borrow(),
                *self.viewport.borrow(),
            );
            if search_backwards {
                pane_grid.previous_selectable_pane_id(&pane_id)
            } else {
                pane_grid.next_selectable_pane_id(&pane_id)
            }
        };
        let Some(new_position_id) = new_position_id else {
            return;
        };
        if !self.panes.contains_key(&new_position_id) {
            return;
        }

        self.swap_pane_positions(pane_id, new_position_id);
    }
    fn swap_pane_positions(&mut self, pane_id: PaneId, other_pane_id: PaneId) {
        let Some((prev_geom, prev_geom_override)) = self
            .panes
            .get(&pane_id)
            .map(|p| (p.position_and_size(), p.geom_override()))
        else {
            log::error!("Cannot move pane {:?}: pane not found", pane_id);
            return;
        };
        let Some((next_geom, next_geom_override)) = self
            .panes
            .get(&other_pane_id)
            .map(|p| (p.position_and_size(), p.geom_override()))
        else {
            log::error!("Cannot move pane {:?}: pane not found", other_pane_id);
            return;
        };
        if let Some(new_position) = self.panes.get_mut(&other_pane_id) {
            new_position.set_geom(prev_geom);
            if let Some(geom) = prev_geom_override {
                new_position.set_geom_override(geom);
            }
            resize_pty!(
                new_position,
                self.os_api,
                self.senders,
                self.character_cell_size
            )
            .non_fatal();
            new_position.set_should_render(true);
        }
        if let Some(current_position) = self.panes.get_mut(&pane_id) {
            current_position.set_geom(next_geom);
            if let Some(geom) = next_geom_override {
                current_position.set_geom_override(geom);
            }
            resize_pty!(
                current_position,
                self.os_api,
                self.senders,
                self.character_cell_size
            )
            .non_fatal();
            current_position.set_should_render(true);
        }
        self.reapply_pane_focus();
        self.set_pane_frames(self.pane_frame_style);
    }
    pub fn move_active_pane_down(&mut self, client_id: ClientId) {
        if let Some(active_pane_id) = self.get_active_pane_id(client_id) {
            self.move_pane_down(active_pane_id);
        }
    }
    pub fn move_pane_down(&mut self, pane_id: PaneId) {
        let pane_grid = TiledPaneGrid::new(
            &mut self.panes,
            &self.panes_to_hide,
            *self.display_area.borrow(),
            *self.viewport.borrow(),
        );
        let next_index = pane_grid.next_selectable_pane_id_below(&pane_id);
        if let Some(p) = next_index {
            self.swap_pane_positions(pane_id, p);
        }
    }
    pub fn move_active_pane_left(&mut self, client_id: ClientId) {
        if let Some(active_pane_id) = self.get_active_pane_id(client_id) {
            self.move_pane_left(active_pane_id);
        }
    }
    pub fn move_pane_left(&mut self, pane_id: PaneId) {
        let pane_grid = TiledPaneGrid::new(
            &mut self.panes,
            &self.panes_to_hide,
            *self.display_area.borrow(),
            *self.viewport.borrow(),
        );
        let next_index = pane_grid.next_selectable_pane_id_to_the_left(&pane_id);
        if let Some(p) = next_index {
            self.swap_pane_positions(pane_id, p);
        }
    }
    pub fn move_active_pane_right(&mut self, client_id: ClientId) {
        if let Some(active_pane_id) = self.get_active_pane_id(client_id) {
            self.move_pane_right(active_pane_id);
        }
    }
    pub fn move_pane_right(&mut self, pane_id: PaneId) {
        let pane_grid = TiledPaneGrid::new(
            &mut self.panes,
            &self.panes_to_hide,
            *self.display_area.borrow(),
            *self.viewport.borrow(),
        );
        let next_index = pane_grid.next_selectable_pane_id_to_the_right(&pane_id);
        if let Some(p) = next_index {
            self.swap_pane_positions(pane_id, p);
        }
    }
    pub fn move_active_pane_up(&mut self, client_id: ClientId) {
        if let Some(active_pane_id) = self.get_active_pane_id(client_id) {
            self.move_pane_up(active_pane_id);
        }
    }
    pub fn move_pane_up(&mut self, pane_id: PaneId) {
        let pane_grid = TiledPaneGrid::new(
            &mut self.panes,
            &self.panes_to_hide,
            *self.display_area.borrow(),
            *self.viewport.borrow(),
        );
        let next_index = pane_grid.next_selectable_pane_id_above(&pane_id);
        if let Some(p) = next_index {
            self.swap_pane_positions(pane_id, p);
        }
    }
    pub fn move_clients_out_of_pane(&mut self, pane_id: PaneId) {
        let active_panes: Vec<(ClientId, PaneId)> = self
            .active_panes
            .iter()
            .map(|(cid, pid)| (*cid, *pid))
            .collect();
        let clients_need_to_be_moved = active_panes.iter().any(|(_c_id, p_id)| *p_id == pane_id);
        if !clients_need_to_be_moved {
            return;
        }

        // find the most recently active pane
        let mut next_active_pane_candidates: Vec<(&PaneId, &Box<dyn Pane>)> = self
            .panes
            .iter()
            .filter(|(p_id, p)| !self.panes_to_hide.contains(p_id) && p.selectable())
            .collect();
        next_active_pane_candidates.sort_by(|(_pane_id_a, pane_a), (_pane_id_b, pane_b)| {
            pane_a.active_at().cmp(&pane_b.active_at())
        });
        let next_active_pane_id = next_active_pane_candidates
            .last()
            .map(|(pane_id, _pane)| **pane_id);
        let last_active_pane_id = next_active_pane_candidates
            .iter()
            .rev()
            .nth(1)
            .map(|(pane_id, _pane)| **pane_id);

        match next_active_pane_id {
            Some(next_active_pane_id) => {
                for (client_id, active_pane_id) in active_panes {
                    if active_pane_id == pane_id {
                        self.active_panes
                            .insert(client_id, next_active_pane_id, &mut self.panes);
                        if let Some(last_active_pane_id) = last_active_pane_id {
                            self.active_panes
                                .set_last_pane(client_id, last_active_pane_id);
                        }
                    }
                }
            },
            None => self.active_panes.clear(&mut self.panes),
        }
    }
    pub fn extract_pane(&mut self, pane_id: PaneId) -> Option<Box<dyn Pane>> {
        self.reset_boundaries();
        self.panes_to_hide.forget(&pane_id);
        self.panes.remove(&pane_id)
    }
    pub fn remove_pane(&mut self, pane_id: PaneId) -> Option<Box<dyn Pane>> {
        let closed_logical_position = self
            .panes
            .get(&pane_id)
            .and_then(|pane| pane.position_and_size().logical_position);
        self.panes_to_hide.forget(&pane_id);
        let mut pane_grid = TiledPaneGrid::new(
            &mut self.panes,
            &self.panes_to_hide,
            *self.display_area.borrow(),
            *self.viewport.borrow(),
        );
        let closed_pane = if pane_grid.fill_space_over_pane(pane_id) {
            // successfully filled space over pane
            let closed_pane = self.panes.remove(&pane_id);
            self.move_clients_out_of_pane(pane_id);
            self.set_pane_frames(self.pane_frame_style);
            closed_pane
        } else {
            let closed_pane = self.panes.remove(&pane_id);
            if closed_pane
                .as_ref()
                .map(|p| p.selectable())
                .unwrap_or(false)
            {
                // this is a bit of a roundabout way to say: this is the last pane and so the tab
                // should be destroyed
                self.active_panes.clear(&mut self.panes);
            }
            closed_pane
        };
        if let Some(closed_logical_position) = closed_logical_position {
            for pane in self.panes.values_mut() {
                let mut geom = pane.position_and_size();
                if geom
                    .logical_position
                    .is_some_and(|position| position > closed_logical_position)
                {
                    geom.logical_position = geom.logical_position.map(|position| position - 1);
                    pane.set_geom(geom);
                }
            }
        }
        closed_pane
    }
    pub fn hold_pane(
        &mut self,
        pane_id: PaneId,
        exit_status: Option<i32>,
        is_first_run: bool,
        run_command: RunCommand,
    ) {
        self.panes
            .get_mut(&pane_id)
            .map(|p| p.hold(exit_status, is_first_run, run_command));
    }
    pub fn panes_to_hide_contains(&self, pane_id: PaneId) -> bool {
        self.panes_to_hide.contains(&pane_id)
    }
    pub fn fullscreen_is_active(&self) -> bool {
        self.fullscreen_is_active.is_some()
    }
    pub fn fullscreen_pane_id(&self) -> Option<PaneId> {
        self.fullscreen_is_active
    }
    pub fn fullscreen_covers_ui(&self) -> bool {
        *self.fullscreen_covers_ui.borrow()
    }
    pub fn unset_fullscreen(&mut self) {
        if let Some(fullscreen_pane_id) = self.fullscreen_is_active {
            for pane_id in self.panes_to_hide.unset_fullscreen() {
                if let Some(pane) = self.get_pane_mut(pane_id) {
                    pane.set_should_render(true);
                    pane.set_should_render_boundaries(true);
                }
            }
            let viewport = *self.viewport.borrow();
            for pane in self.panes.values_mut() {
                if !is_inside_viewport(&viewport, pane) {
                    pane.reset_size_and_position_override();
                }
            }
            if let Some(fullscreen_pane) = self.get_pane_mut(fullscreen_pane_id) {
                fullscreen_pane.reset_size_and_position_override();
            }
            *self.fullscreen_covers_ui.borrow_mut() = false;
            self.rerun_layout_solver_and_rerender();
            self.fullscreen_is_active = None;
        }
    }
    pub fn toggle_active_pane_fullscreen(&mut self, client_id: ClientId) {
        if let Some(active_pane_id) = self.get_active_pane_id(client_id) {
            self.toggle_pane_fullscreen(active_pane_id);
        }
    }

    pub fn toggle_active_pane_no_ui_fullscreen(&mut self, client_id: ClientId) {
        if let Some(active_pane_id) = self.get_active_pane_id(client_id) {
            self.toggle_pane_no_ui_fullscreen(active_pane_id);
        }
    }

    pub fn toggle_pane_fullscreen(&mut self, pane_id: PaneId) {
        if self.fullscreen_is_active.is_some() {
            let was_no_ui = *self.fullscreen_covers_ui.borrow();
            self.unset_fullscreen();
            if was_no_ui {
                self.set_fullscreen(pane_id, false);
            }
        } else {
            self.set_fullscreen(pane_id, false);
        }
    }

    pub fn toggle_pane_no_ui_fullscreen(&mut self, pane_id: PaneId) {
        if self.fullscreen_is_active.is_some() {
            let was_no_ui = *self.fullscreen_covers_ui.borrow();
            self.unset_fullscreen();
            if !was_no_ui {
                self.set_fullscreen(pane_id, true);
            }
        } else {
            self.set_fullscreen(pane_id, true);
        }
    }

    fn set_fullscreen(&mut self, pane_id: PaneId, covers_ui: bool) {
        let covered = self.panes_covered_by_fullscreen(pane_id, covers_ui);
        if covered.is_empty() && !covers_ui {
            return;
        }
        self.panes_to_hide.set_fullscreen(covered);
        if covers_ui {
            self.expand_pane_over_whole_display(pane_id);
        } else {
            self.pin_panes_outside_viewport_in_place();
            self.expand_pane_over_whole_viewport(pane_id);
        }
        self.focus_pane_for_all_clients(pane_id);
        self.fullscreen_is_active = Some(pane_id);
        *self.fullscreen_covers_ui.borrow_mut() = covers_ui;
        self.rerun_layout_solver_and_rerender();
    }

    fn panes_covered_by_fullscreen(
        &self,
        fullscreen_pane_id: PaneId,
        covers_ui: bool,
    ) -> HashSet<PaneId> {
        let viewport = *self.viewport.borrow();
        self.panes
            .iter()
            .filter(|(id, pane)| {
                **id != fullscreen_pane_id && (covers_ui || is_inside_viewport(&viewport, pane))
            })
            .map(|(id, _)| *id)
            .collect()
    }

    fn pin_panes_outside_viewport_in_place(&mut self) {
        let viewport = *self.viewport.borrow();
        for pane in self.panes.values_mut() {
            if !is_inside_viewport(&viewport, pane) {
                pane.set_geom_override(pane.position_and_size());
            }
        }
    }

    fn expand_pane_over_whole_display(&mut self, pane_id: PaneId) {
        let display_area = { *self.display_area.borrow() };
        self.expand_pane_over_area(pane_id, 0, 0, display_area.rows, display_area.cols);
    }

    fn expand_pane_over_whole_viewport(&mut self, pane_id: PaneId) {
        let viewport = { *self.viewport.borrow() };
        self.expand_pane_over_area(
            pane_id,
            viewport.x,
            viewport.y,
            viewport.rows,
            viewport.cols,
        );
    }

    fn expand_pane_over_area(
        &mut self,
        pane_id: PaneId,
        x: usize,
        y: usize,
        rows: usize,
        cols: usize,
    ) {
        if let Some(pane) = self.get_pane_mut(pane_id) {
            let mut expanded_geom = PaneGeom {
                x,
                y,
                ..Default::default()
            };
            expanded_geom.rows.set_inner(rows);
            expanded_geom.cols.set_inner(cols);
            pane.set_geom_override(expanded_geom);
        }
    }

    fn rerun_layout_solver_and_rerender(&mut self) {
        self.set_force_render();
        let display_area = *self.display_area.borrow();
        self.resize(display_area);
    }

    pub(crate) fn reenter_active_pane_fullscreen(&mut self, client_id: ClientId, covers_ui: bool) {
        if covers_ui {
            self.toggle_active_pane_no_ui_fullscreen(client_id);
        } else {
            self.toggle_active_pane_fullscreen(client_id);
        }
    }

    pub fn focus_pane_left_fullscreen(&mut self, client_id: ClientId) -> bool {
        let covers_ui = *self.fullscreen_covers_ui.borrow();
        self.unset_fullscreen();
        let ret = self.move_focus_left(client_id);
        self.reenter_active_pane_fullscreen(client_id, covers_ui);
        return ret;
    }

    pub fn focus_pane_right_fullscreen(&mut self, client_id: ClientId) -> bool {
        let covers_ui = *self.fullscreen_covers_ui.borrow();
        self.unset_fullscreen();
        let ret = self.move_focus_right(client_id);
        self.reenter_active_pane_fullscreen(client_id, covers_ui);
        return ret;
    }

    pub fn focus_pane_up_fullscreen(&mut self, client_id: ClientId) -> bool {
        let covers_ui = *self.fullscreen_covers_ui.borrow();
        self.unset_fullscreen();
        let ret = self.move_focus_up(client_id);
        self.reenter_active_pane_fullscreen(client_id, covers_ui);
        return ret;
    }

    pub fn focus_pane_down_fullscreen(&mut self, client_id: ClientId) -> bool {
        let covers_ui = *self.fullscreen_covers_ui.borrow();
        self.unset_fullscreen();
        let ret = self.move_focus_down(client_id);
        self.reenter_active_pane_fullscreen(client_id, covers_ui);
        return ret;
    }

    pub fn switch_next_pane_fullscreen(&mut self, client_id: ClientId) {
        let covers_ui = *self.fullscreen_covers_ui.borrow();
        self.unset_fullscreen();
        self.focus_next_pane(client_id);
        self.reenter_active_pane_fullscreen(client_id, covers_ui);
    }

    pub fn switch_prev_pane_fullscreen(&mut self, client_id: ClientId) {
        let covers_ui = *self.fullscreen_covers_ui.borrow();
        self.unset_fullscreen();
        self.focus_previous_pane(client_id);
        self.reenter_active_pane_fullscreen(client_id, covers_ui);
    }

    pub fn switch_last_pane_fullscreen(&mut self, client_id: ClientId) {
        let covers_ui = *self.fullscreen_covers_ui.borrow();
        self.unset_fullscreen();
        self.focus_last_pane(client_id);
        self.reenter_active_pane_fullscreen(client_id, covers_ui);
    }

    pub fn panes_to_hide_count(&self) -> usize {
        self.panes_to_hide.len()
    }
    pub fn visible_panes_count(&self) -> usize {
        self.panes.len().saturating_sub(self.panes_to_hide.len())
    }
    pub fn unfocus_all_panes(&mut self) {
        let connected_clients = self.connected_clients.borrow().clone();
        self.active_panes
            .unfocus_all_panes(&mut self.panes, &connected_clients);
    }
    pub fn focus_all_panes(&mut self) {
        let connected_clients = self.connected_clients.borrow().clone();
        self.active_panes
            .focus_all_panes(&mut self.panes, &connected_clients);
    }
    pub fn drain(&mut self) -> BTreeMap<PaneId, Box<dyn Pane>> {
        self.unset_fullscreen();
        match self.panes.iter().next().map(|(pid, _p)| *pid) {
            Some(first_pid) => self.panes.split_off(&first_pid),
            None => BTreeMap::new(),
        }
    }
    pub fn active_panes(&self) -> ActivePanes {
        self.active_panes.clone()
    }
    pub fn move_client_focus_to_existing_panes(&mut self) {
        let existing_pane_ids: Vec<PaneId> = self.panes.keys().copied().collect();
        let nonexisting_panes_that_are_focused = self
            .active_panes
            .values()
            .filter(|pane_id| !existing_pane_ids.contains(pane_id))
            .copied()
            .collect::<Vec<_>>();
        for pane_id in nonexisting_panes_that_are_focused {
            self.move_clients_out_of_pane(pane_id);
        }
    }
    pub fn move_clients_between_panes(&mut self, from_pane_id: PaneId, to_pane_id: PaneId) {
        let clients_in_pane: Vec<ClientId> = self
            .active_panes
            .iter()
            .filter(|(_cid, pid)| **pid == from_pane_id)
            .map(|(cid, _pid)| *cid)
            .collect();
        for client_id in clients_in_pane {
            self.active_panes.remove(&client_id, &mut self.panes);
            self.active_panes
                .insert(client_id, to_pane_id, &mut self.panes);
        }
    }
    fn reset_boundaries(&mut self) {
        self.client_id_to_boundaries.clear();
    }
    pub fn pane_info(&self) -> Vec<PaneInfo> {
        let mut pane_infos = vec![];
        for (pane_id, pane) in self.panes.iter() {
            let mut pane_info_for_pane = pane_info_for_pane(pane_id, pane);
            let is_focused = self.active_panes.pane_id_is_focused(pane_id);
            pane_info_for_pane.is_suppressed = false;
            pane_info_for_pane.is_collapsed = false;
            pane_info_for_pane.is_focused = is_focused;
            pane_info_for_pane.is_fullscreen = is_focused && self.fullscreen_is_active();
            pane_infos.push(pane_info_for_pane);
        }
        pane_infos
    }

    pub fn pane_id_is_focused(&self, pane_id: &PaneId) -> bool {
        self.active_panes.pane_id_is_focused(pane_id)
    }

    pub fn update_pane_themes(&mut self, theme: Styling) {
        self.style.colors = theme;
        for pane in self.panes.values_mut() {
            pane.update_theme(theme);
        }
    }
    pub fn update_pane_arrow_fonts(&mut self, should_support_arrow_fonts: bool) {
        for pane in self.panes.values_mut() {
            pane.update_arrow_fonts(should_support_arrow_fonts);
        }
    }
    pub fn update_pane_kitty_host_support(&mut self, supported: KittyHostSupport) {
        for pane in self.panes.values_mut() {
            pane.update_kitty_host_support(supported);
        }
    }
    pub fn update_pane_sixel_host_support(&mut self, supported: bool) {
        for pane in self.panes.values_mut() {
            pane.update_sixel_host_support(supported);
        }
    }
    pub fn update_pane_rounded_corners(&mut self, rounded_corners: bool) {
        self.style.rounded_corners = rounded_corners;
        for pane in self.panes.values_mut() {
            pane.update_rounded_corners(rounded_corners);
        }
    }
    pub fn update_border_styles(&mut self, border_style: BorderStyle) {
        self.style.border_style = border_style;
        for pane in self.panes.values_mut() {
            pane.invalidate_frame_cache();
        }
    }
    pub fn next_selectable_pane_id_above(&mut self, pane_id: &PaneId) -> Option<PaneId> {
        let pane_grid = TiledPaneGrid::new(
            &mut self.panes,
            &self.panes_to_hide,
            *self.display_area.borrow(),
            *self.viewport.borrow(),
        );
        pane_grid.next_selectable_pane_id_above(&pane_id)
    }
    pub fn next_selectable_pane_id_below(&mut self, pane_id: &PaneId) -> Option<PaneId> {
        let pane_grid = TiledPaneGrid::new(
            &mut self.panes,
            &self.panes_to_hide,
            *self.display_area.borrow(),
            *self.viewport.borrow(),
        );
        pane_grid.next_selectable_pane_id_below(&pane_id)
    }
    pub fn next_selectable_pane_id_to_the_left(&mut self, pane_id: &PaneId) -> Option<PaneId> {
        let pane_grid = TiledPaneGrid::new(
            &mut self.panes,
            &self.panes_to_hide,
            *self.display_area.borrow(),
            *self.viewport.borrow(),
        );
        pane_grid.next_selectable_pane_id_to_the_left(&pane_id)
    }
    pub fn next_selectable_pane_id_to_the_right(&mut self, pane_id: &PaneId) -> Option<PaneId> {
        let pane_grid = TiledPaneGrid::new(
            &mut self.panes,
            &self.panes_to_hide,
            *self.display_area.borrow(),
            *self.viewport.borrow(),
        );
        pane_grid.next_selectable_pane_id_to_the_right(&pane_id)
    }
}

#[allow(clippy::borrowed_box)]
pub fn is_inside_viewport(viewport: &Viewport, pane: &Box<dyn Pane>) -> bool {
    let pane_position_and_size = pane.current_geom();
    pane_position_and_size.y >= viewport.y
        && pane_position_and_size.y + pane_position_and_size.rows.as_usize()
            <= viewport.y + viewport.rows
}
