//! Retro terminal frontend for turbo-rig: state, input, layout and drawing, with no I/O of its
//! own. [`TuiApp`] consumes runtime events and terminal input and emits runtime commands;
//! [`run_loop`] wires it to a terminal and a running runtime.

mod activity;
mod app;
mod clipboard;
pub mod dialogs;
mod input;
mod layout;
mod render;
mod runner;
mod text;
mod ui_state;

pub use app::{Focus, Tab, Target, TuiApp};
pub use clipboard::{BackendOutput, Clipboard, ClipboardUnavailable, NoClipboard, osc52};
pub use input::Editor;
pub use layout::{
    Arrangement, DEFAULT_FRACTION, Dock, InspectorLayout, InspectorMode, MIN_CONV_COLS,
    MIN_CONV_ROWS, MIN_HEIGHT, MIN_INSP_COLS, MIN_INSP_ROWS, MIN_WIDTH, arrange,
};
pub use runner::{RuntimePort, run_loop};
pub use text::sanitize;
pub use ui_state::{FILE_NAME as UI_STATE_FILE, Loaded as UiStateLoaded, UiStateStore};
