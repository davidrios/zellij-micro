pub mod alacritty_functions;
pub mod cluster_table;
pub mod grapheme_join;
pub mod grid;
pub mod hyperlink_tracker;
pub mod kitty_graphics;
pub mod link_handler;
pub mod selection;
pub mod sixel;
pub mod terminal_character;

mod active_panes;
mod search;
pub mod terminal_pane;
mod tiled_panes;

pub use active_panes::*;
pub use alacritty_functions::*;
pub use grid::*;
pub use kitty_graphics::*;
pub use link_handler::*;
pub use selection::Selection;
pub use sixel::*;
pub(crate) use terminal_character::*;
pub use terminal_pane::*;
pub use tiled_panes::*;

pub type ReplacePaneResult = Result<Box<dyn crate::tab::Pane>, Box<dyn crate::tab::Pane>>;
