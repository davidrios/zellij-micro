use std::collections::HashSet;

use crate::panes::PaneId;

/// The tiled panes that are left out of the layout and not rendered: the panes beneath a
/// fullscreen pane, until fullscreen is unset.
#[derive(Debug, Default)]
pub struct PanesToHide {
    beneath_fullscreen: HashSet<PaneId>,
}

impl PanesToHide {
    pub fn contains(&self, pane_id: &PaneId) -> bool {
        self.beneath_fullscreen.contains(pane_id)
    }
    pub fn len(&self) -> usize {
        self.beneath_fullscreen.len()
    }
    pub fn set_fullscreen(&mut self, beneath: HashSet<PaneId>) {
        self.beneath_fullscreen = beneath;
    }
    /// Returns the panes that were beneath the fullscreen pane, so they can be rendered again.
    pub fn unset_fullscreen(&mut self) -> HashSet<PaneId> {
        std::mem::take(&mut self.beneath_fullscreen)
    }
    pub fn replace_beneath_fullscreen(&mut self, pane_id: &PaneId, with_pane_id: PaneId) {
        if self.beneath_fullscreen.remove(pane_id) {
            self.beneath_fullscreen.insert(with_pane_id);
        }
    }
    /// Drop every trace of a pane that is leaving, so that a pane id that is handed out again
    /// does not arrive already hidden.
    pub fn forget(&mut self, pane_id: &PaneId) {
        self.beneath_fullscreen.remove(pane_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panes_beneath_fullscreen_are_hidden_until_it_is_unset() {
        let mut panes_to_hide = PanesToHide::default();
        panes_to_hide.set_fullscreen(HashSet::from([PaneId::Terminal(2), PaneId::Terminal(3)]));
        assert!(!panes_to_hide.contains(&PaneId::Terminal(1)));
        assert!(panes_to_hide.contains(&PaneId::Terminal(2)));
        assert_eq!(panes_to_hide.len(), 2);
        let beneath = panes_to_hide.unset_fullscreen();
        assert_eq!(beneath.len(), 2);
        assert_eq!(panes_to_hide.len(), 0);
    }

    #[test]
    fn forgotten_pane_is_no_longer_hidden() {
        let mut panes_to_hide = PanesToHide::default();
        panes_to_hide.set_fullscreen(HashSet::from([PaneId::Terminal(2)]));
        panes_to_hide.forget(&PaneId::Terminal(2));
        assert_eq!(panes_to_hide.len(), 0);
    }
}
