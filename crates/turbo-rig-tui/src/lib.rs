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

pub use app::{Focus, Tab, Target, TuiApp};
pub use clipboard::{BackendOutput, Clipboard, ClipboardUnavailable, NoClipboard, osc52};
pub use input::Editor;
pub use layout::{MIN_HEIGHT, MIN_WIDTH, WIDE_FROM};
pub use runner::{RuntimePort, run_loop};
pub use text::sanitize;
