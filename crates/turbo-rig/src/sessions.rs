//! Where saved sessions live, and the rule that they never live inside the project.

use std::path::Path;

use turbo_rig_core::sessions::SessionStore;

/// A store at `root`, or `None` when `root` (or what it resolves to through symlinks) is
/// inside `project_root` or either cannot be resolved. The store re-checks before every
/// operation, so a link created later is refused as well.
#[must_use]
pub fn store_outside(root: &Path, project_root: &Path) -> Option<SessionStore> {
    let project = turbo_rig_core::sessions::resolve_path(project_root)?;
    let real = turbo_rig_core::sessions::resolve_path(root)?;
    if real.starts_with(&project) {
        return None;
    }
    Some(SessionStore::new(root).forbidding(&project))
}
