//! Per-user interface state kept beside the settings: `<config dir>/ui-state.toml`. It is not
//! settings (no project scope, no trust), so a bad file only costs the layout, never startup.

use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::layout::{Dock, InspectorLayout};

/// File name inside the global configuration directory.
pub const FILE_NAME: &str = "ui-state.toml";
const VERSION: u32 = 1;
/// A real file is a few lines; anything larger is not ours.
const MAX_BYTES: u64 = 16 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum RawDock {
    Right,
    Bottom,
}

#[derive(Serialize, Deserialize)]
struct RawInspector {
    visible: bool,
    dock: RawDock,
    right_fraction: u16,
    bottom_fraction: u16,
}

#[derive(Serialize, Deserialize)]
struct RawState {
    version: u32,
    inspector: RawInspector,
}

/// Where the state lives. Pass the directory explicitly so tests never touch the real home.
#[derive(Clone, Debug)]
pub struct UiStateStore {
    path: PathBuf,
}

/// What loading found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Loaded {
    /// The layout to use (the defaults unless the file was good).
    pub layout: InspectorLayout,
    /// A fixed message for the status row when the file existed but could not be used.
    pub warning: Option<&'static str>,
}

impl UiStateStore {
    /// The store for `<dir>/ui-state.toml`.
    #[must_use]
    pub fn new(dir: &Path) -> Self {
        Self {
            path: dir.join(FILE_NAME),
        }
    }

    /// The file this store reads and writes.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Read the saved layout. A missing file is normal; an unreadable, corrupt or
    /// unknown-version one gives the defaults and a warning. Never fails.
    #[must_use]
    pub fn load(&self) -> Loaded {
        let defaults = |warning| Loaded {
            layout: InspectorLayout::default(),
            warning,
        };
        match std::fs::metadata(&self.path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return defaults(None),
            // Not a regular file (a directory, a FIFO): opening it could block or fail.
            Ok(m) if !m.is_file() => return defaults(Some(UNREADABLE)),
            Err(_) => return defaults(Some(UNREADABLE)),
            Ok(_) => {}
        }
        let mut text = String::new();
        let read = std::fs::File::open(&self.path)
            .and_then(|f| f.take(MAX_BYTES + 1).read_to_string(&mut text));
        if read.is_err() || text.len() as u64 > MAX_BYTES {
            return defaults(Some(UNREADABLE));
        }
        let Ok(value) = text.parse::<toml::Table>() else {
            return defaults(Some(CORRUPT));
        };
        if value.get("version").and_then(toml::Value::as_integer) != Some(i64::from(VERSION)) {
            return defaults(Some(UNKNOWN_VERSION));
        }
        match RawState::deserialize(value) {
            Ok(raw) if valid(&raw.inspector) => Loaded {
                layout: InspectorLayout {
                    visible: raw.inspector.visible,
                    dock: match raw.inspector.dock {
                        RawDock::Right => Dock::Right,
                        RawDock::Bottom => Dock::Bottom,
                    },
                    right_fraction: raw.inspector.right_fraction,
                    bottom_fraction: raw.inspector.bottom_fraction,
                },
                warning: None,
            },
            _ => defaults(Some(CORRUPT)),
        }
    }

    /// Write `layout` atomically (temporary file, sync, rename), creating the directory.
    ///
    /// # Errors
    /// Returns the I/O error; the previous file is left as it was.
    pub fn save(&self, layout: &InspectorLayout) -> std::io::Result<()> {
        let raw = RawState {
            version: VERSION,
            inspector: RawInspector {
                visible: layout.visible,
                dock: match layout.dock {
                    Dock::Right => RawDock::Right,
                    Dock::Bottom => RawDock::Bottom,
                },
                right_fraction: layout.right_fraction,
                bottom_fraction: layout.bottom_fraction,
            },
        };
        let text = toml::to_string(&raw).map_err(std::io::Error::other)?;
        let dir = self
            .path
            .parent()
            .ok_or_else(|| std::io::Error::other("no parent directory"))?;
        std::fs::create_dir_all(dir)?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        file.write_all(text.as_bytes())?;
        file.as_file().sync_all()?;
        file.persist(&self.path).map_err(|e| e.error)?;
        Ok(())
    }
}

const UNREADABLE: &str = "ui-state.toml could not be read; using the default layout";
const CORRUPT: &str = "ui-state.toml is not valid; using the default layout";
const UNKNOWN_VERSION: &str = "ui-state.toml has an unknown version; using the default layout";

fn valid(inspector: &RawInspector) -> bool {
    [inspector.right_fraction, inspector.bottom_fraction]
        .iter()
        .all(|f| (1..1000).contains(f))
}
