//! The system clipboard, through `arboard` (Wayland data-control, X11, macOS, Windows).

use turbo_rig_tui::{Clipboard, ClipboardUnavailable};

/// Opens the system clipboard on first use and keeps it for the life of the process: on X11 and
/// Wayland the selection is served by the process that set it, so dropping the handle would
/// lose the text.
#[derive(Default)]
pub struct NativeClipboard {
    handle: Option<arboard::Clipboard>,
}

impl Clipboard for NativeClipboard {
    fn set_text(&mut self, text: &str) -> Result<(), ClipboardUnavailable> {
        if self.handle.is_none() {
            self.handle = Some(arboard::Clipboard::new().map_err(|_| ClipboardUnavailable)?);
        }
        self.handle
            .as_mut()
            .ok_or(ClipboardUnavailable)?
            .set_text(text)
            .map_err(|_| ClipboardUnavailable)
    }
}
