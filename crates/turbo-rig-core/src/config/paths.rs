use std::path::{Path, PathBuf};

use crate::{AppError, ProjectId};

/// Canonical project identity and locations of the two settings roots.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigPaths {
    /// Canonical working project root.
    pub project_root: PathBuf,
    /// Project's `.turbo-rig` directory.
    pub project: PathBuf,
    /// Global configuration directory.
    pub global: PathBuf,
    /// Canonical project path encoded as an identity.
    pub project_id: ProjectId,
}

fn canonicalize_existing_ancestor(path: &Path) -> Result<PathBuf, AppError> {
    let mut ancestor = path;
    let mut suffix = Vec::new();
    while !ancestor.exists() {
        suffix.push(
            ancestor
                .file_name()
                .ok_or(AppError::ConfigIo("global settings path"))?
                .to_owned(),
        );
        ancestor = ancestor
            .parent()
            .ok_or(AppError::ConfigIo("global settings path"))?;
    }
    let mut result = ancestor
        .canonicalize()
        .map_err(|_| AppError::ConfigIo("global settings path"))?;
    for component in suffix.iter().rev() {
        result.push(component);
    }
    Ok(result)
}

pub(crate) fn validate_external(paths: &ConfigPaths) -> Result<(), AppError> {
    let global = canonicalize_existing_ancestor(&paths.global)?;
    if global.starts_with(&paths.project_root) {
        return Err(AppError::ConfigIo(
            "global settings directory must be outside the project",
        ));
    }
    Ok(())
}

impl ConfigPaths {
    /// Discover the nearest Git root, or use the explicit or launch directory.
    ///
    /// # Errors
    /// Returns an error if a directory cannot be resolved or has a non-UTF-8 identity.
    pub fn discover(project: Option<&Path>, global: Option<&Path>) -> Result<Self, AppError> {
        let start = match project {
            Some(path) => path.to_path_buf(),
            None => std::env::current_dir().map_err(|_| AppError::ConfigIo("current directory"))?,
        };
        let start = start
            .canonicalize()
            .map_err(|_| AppError::ConfigIo("project directory"))?;
        if !start.is_dir() {
            return Err(AppError::ConfigIo("project directory"));
        }
        let root = start
            .ancestors()
            .find(|dir| dir.join(".git").exists())
            .unwrap_or(&start)
            .to_path_buf();
        let id = root
            .to_str()
            .ok_or(AppError::ConfigIo("project path encoding"))?;
        let global = match global {
            Some(path) => path.to_path_buf(),
            None => match std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
                Some(path) if Path::new(&path).is_absolute() => {
                    PathBuf::from(path).join("turbo-rig")
                }
                _ => PathBuf::from(
                    std::env::var_os("HOME").ok_or(AppError::ConfigIo("HOME is not set"))?,
                )
                .join(".config/turbo-rig"),
            },
        };
        if !global.is_absolute()
            || global
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(AppError::ConfigIo(
                "global settings directory must be an absolute normalized path",
            ));
        }
        let resolved_global = canonicalize_existing_ancestor(&global)?;
        if resolved_global.starts_with(&root) {
            return Err(AppError::ConfigIo(
                "global settings directory must be outside the project",
            ));
        }
        Ok(Self {
            project: root.join(".turbo-rig"),
            project_root: root.clone(),
            global: resolved_global,
            project_id: ProjectId(id.to_owned()),
        })
    }
}
