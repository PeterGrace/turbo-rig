use super::sanitize::OutputSanitizer;
use crate::{AppError, Limits};
use rustix::fs::{Mode, OFlags, openat};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
};
use tokio_util::sync::CancellationToken;

pub(super) fn target(root: &Path, path: &str, create: bool) -> Result<PathBuf, AppError> {
    if path.is_empty() {
        return Err(AppError::InvalidProposal);
    }
    let joined = root.join(path);
    if create && !joined.exists() {
        let parent = joined
            .parent()
            .ok_or(AppError::InvalidProposal)?
            .canonicalize()
            .map_err(|_| AppError::InvalidProposal)?;
        let leaf = joined.file_name().ok_or(AppError::InvalidProposal)?;
        Ok(parent.join(leaf))
    } else {
        joined.canonicalize().map_err(|_| AppError::InvalidProposal)
    }
}

fn read_at(dir: impl std::os::fd::AsFd, path: &Path, limit: usize) -> Result<String, &'static str> {
    let fd = openat(
        dir,
        path,
        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|_| "open_failed")?;
    let file = std::fs::File::from(fd);
    if !file.metadata().map_err(|_| "metadata_failed")?.is_file() {
        return Err("not_regular_file");
    }
    let mut bytes = Vec::new();
    file.take(limit.saturating_add(1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| "read_failed")?;
    if bytes.len() > limit {
        return Err("file_too_large");
    }
    if bytes.contains(&0) {
        return Err("binary_file");
    }
    String::from_utf8(bytes).map_err(|_| "invalid_utf8")
}

pub(super) fn display(text: &str) -> String {
    let mut sanitizer = OutputSanitizer::default();
    let mut out = sanitizer.push(text.as_bytes());
    out.push_str(&sanitizer.finish());
    out
}

pub(super) fn bounded(value: Value, limit: usize) -> Value {
    if serde_json::to_vec(&value).is_ok_and(|v| v.len() <= limit) {
        return value;
    }
    let error = json!({"error":"output_too_large"});
    if serde_json::to_vec(&error).is_ok_and(|v| v.len() <= limit) {
        error
    } else if limit >= 4 {
        Value::Null
    } else {
        json!(0)
    }
}

fn before(
    parent: &super::BoundDirectory,
    path: &Path,
    name: &str,
    limit: usize,
) -> Result<Option<String>, &'static str> {
    match read_at(&parent.file, path, limit) {
        Ok(text) => Ok(Some(text)),
        Err("open_failed")
            if name == "write_file"
                && rustix::fs::statat(
                    &parent.file,
                    path,
                    rustix::fs::AtFlags::SYMLINK_NOFOLLOW,
                )
                .is_err_and(|e| e == rustix::io::Errno::NOENT) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

fn after(
    name: &str,
    args: &Value,
    old: Option<&str>,
    limit: usize,
) -> Result<String, &'static str> {
    let text = if name == "edit_file" {
        let before = old.ok_or("open_failed")?;
        let needle = args
            .get("old_text")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or("invalid_arguments")?;
        let replacement = args
            .get("new_text")
            .and_then(Value::as_str)
            .ok_or("invalid_arguments")?;
        let first = before.find(needle).ok_or("non_unique_match")?;
        let next = first
            + before[first..]
                .chars()
                .next()
                .ok_or("non_unique_match")?
                .len_utf8();
        if before[next..].contains(needle) {
            return Err("non_unique_match");
        }
        if before
            .len()
            .saturating_sub(needle.len())
            .saturating_add(replacement.len())
            > limit
        {
            return Err("file_too_large");
        }
        before.replacen(needle, replacement, 1)
    } else {
        if old.is_some() && args.get("overwrite").and_then(Value::as_bool) != Some(true) {
            return Err("would_overwrite");
        }
        let content = args
            .get("content")
            .and_then(Value::as_str)
            .ok_or("invalid_arguments")?;
        if content.len() > limit {
            return Err("file_too_large");
        }
        content.to_owned()
    };
    if text.len() > limit {
        return Err("file_too_large");
    }
    Ok(text)
}

fn excerpt(text: &str, limit: usize) -> String {
    let safe = display(text);
    let mut end = safe.len().min(limit);
    while !safe.is_char_boundary(end) {
        end -= 1;
    }
    if end == safe.len() {
        safe
    } else {
        format!("{}…", &safe[..end])
    }
}

fn diff(before: &str, after: &str) -> String {
    let mut prefix = 0;
    for ((i, a), (_, b)) in before.char_indices().zip(after.char_indices()) {
        if a != b {
            break;
        }
        prefix = i + a.len_utf8();
    }
    let left = &before[prefix..];
    let right = &after[prefix..];
    let mut suffix = 0;
    for (a, b) in left.chars().rev().zip(right.chars().rev()) {
        if a != b {
            break;
        }
        suffix += a.len_utf8();
    }
    format!(
        "change at byte {prefix}:\n- {}\n+ {}",
        excerpt(&left[..left.len() - suffix], 256),
        excerpt(&right[..right.len() - suffix], 256)
    )
}

pub(super) fn preview(
    root: &Path,
    name: &str,
    args: &Value,
    limits: &Limits,
) -> Result<String, AppError> {
    let path = args
        .get("path")
        .and_then(Value::as_str)
        .ok_or(AppError::InvalidProposal)?;
    let target = target(root, path, name == "write_file")?;
    if name != "edit_file" && name != "write_file" {
        return preview_bound(root, name, args, limits, &target, None);
    }
    let parent_path = target.parent().ok_or(AppError::InvalidProposal)?;
    let parent = super::BoundDirectory::open(parent_path)?;
    let preview = preview_bound(root, name, args, limits, &target, Some(&parent))?;
    if target != self::target(root, path, name == "write_file")?
        || !parent_matches(&parent, parent_path)
    {
        return Err(AppError::InvalidProposal);
    }
    Ok(preview)
}

fn path_preview(root: &Path, target: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    format!(
        "canonical path: {}\npath sha256: {:x}\noutside project: {}",
        display(&target.to_string_lossy()),
        Sha256::digest(target.as_os_str().as_bytes()),
        !target.starts_with(root)
    )
}

fn preview_bound(
    root: &Path,
    name: &str,
    args: &Value,
    limits: &Limits,
    target: &Path,
    parent: Option<&super::BoundDirectory>,
) -> Result<String, AppError> {
    let mut result = path_preview(root, target);
    if name == "edit_file" || name == "write_file" {
        let leaf = Path::new(target.file_name().ok_or(AppError::InvalidProposal)?);
        match before(
            parent.ok_or(AppError::InvalidProposal)?,
            leaf,
            name,
            limits.file_read_bytes,
        ) {
            Ok(old) => {
                result.push_str(&format!(
                    "\nbefore sha256: {}",
                    old.as_deref().map_or_else(
                        || "absent".to_owned(),
                        |s| format!("{:x}", Sha256::digest(s.as_bytes()))
                    )
                ));
                match after(name, args, old.as_deref(), limits.file_read_bytes) {
                    Ok(new) => result.push_str(&format!(
                        "\nafter sha256: {:x}\n{}",
                        Sha256::digest(new.as_bytes()),
                        if name == "edit_file" {
                            format!(
                                "exact replacement:\n- {}\n+ {}",
                                excerpt(args["old_text"].as_str().unwrap_or(""), 256),
                                excerpt(args["new_text"].as_str().unwrap_or(""), 256)
                            )
                        } else {
                            diff(old.as_deref().unwrap_or(""), &new)
                        }
                    )),
                    Err(error) => result.push_str(&format!("\noperation error: {error}")),
                }
            }
            Err(error) => result.push_str(&format!("\nread error: {error}")),
        }
    }
    if result.len() > limits.evaluator_input_bytes {
        return Err(AppError::InvalidProposal);
    }
    Ok(result)
}

fn parent_matches(parent: &super::BoundDirectory, path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;

    let Ok(current) = super::BoundDirectory::open(path) else {
        return false;
    };
    match (parent.file.metadata(), current.file.metadata()) {
        (Ok(bound), Ok(named)) => bound.dev() == named.dev() && bound.ino() == named.ino(),
        _ => false,
    }
}

pub(super) fn execute(
    root: &Path,
    name: &str,
    args: &Value,
    limits: &Limits,
    approved: &str,
    cancel: &CancellationToken,
) -> Value {
    execute_with_hooks(
        root,
        name,
        args,
        limits,
        approved,
        cancel,
        (
            || {},
            |tmp: tempfile::NamedTempFile, target: &Path, absent| {
                if absent {
                    tmp.persist_noclobber(target)
                } else {
                    tmp.persist(target)
                }
            },
        ),
    )
}

fn execute_with_hooks(
    root: &Path,
    name: &str,
    args: &Value,
    limits: &Limits,
    approved: &str,
    cancel: &CancellationToken,
    hooks: (
        impl FnOnce(),
        impl FnOnce(
            tempfile::NamedTempFile,
            &Path,
            bool,
        ) -> Result<std::fs::File, tempfile::PersistError>,
    ),
) -> Value {
    let (after_validation, persist) = hooks;
    let Some(path) = args.get("path").and_then(Value::as_str) else {
        return bounded(json!({"error":"invalid_path"}), limits.tool_output_bytes);
    };
    let Ok(target) = target(root, path, name == "write_file") else {
        return bounded(json!({"error":"path_changed"}), limits.tool_output_bytes);
    };
    let (Some(parent_path), Some(leaf)) = (target.parent(), target.file_name()) else {
        return bounded(json!({"error":"invalid_path"}), limits.tool_output_bytes);
    };
    let Ok(parent) = super::BoundDirectory::open(parent_path) else {
        return bounded(json!({"error":"path_changed"}), limits.tool_output_bytes);
    };
    let leaf = Path::new(leaf);
    if preview_bound(root, name, args, limits, &target, Some(&parent))
        .ok()
        .as_deref()
        != Some(approved)
        || target != self::target(root, path, name == "write_file").unwrap_or_default()
    {
        return bounded(
            json!({"error":"path_or_content_changed"}),
            limits.tool_output_bytes,
        );
    }
    after_validation();
    if !parent_matches(&parent, parent_path) {
        return bounded(json!({"error":"path_changed"}), limits.tool_output_bytes);
    }
    if name == "read_file" {
        return match read_at(&parent.file, leaf, limits.file_read_bytes) {
            Ok(text) => {
                let safe = display(&text);
                let mut value = json!({"text":safe,"truncated":false});
                if serde_json::to_vec(&value).is_ok_and(|v| v.len() <= limits.tool_output_bytes) {
                    return value;
                }
                let mut chars: Vec<char> = safe.chars().collect();
                let mut lo = 0;
                let mut hi = chars.len();
                while lo < hi {
                    let mid = (lo + hi).div_ceil(2);
                    let candidate: String = chars[..mid].iter().collect();
                    if serde_json::to_vec(&json!({"text":candidate,"truncated":true}))
                        .is_ok_and(|v| v.len() <= limits.tool_output_bytes)
                    {
                        lo = mid;
                    } else {
                        hi = mid - 1;
                    }
                }
                chars.truncate(lo);
                value = json!({"text":chars.into_iter().collect::<String>(),"truncated":true});
                bounded(value, limits.tool_output_bytes)
            }
            Err(error) => bounded(json!({"error":error}), limits.tool_output_bytes),
        };
    }
    let old = match before(&parent, leaf, name, limits.file_read_bytes) {
        Ok(old) => old,
        Err(error) => return bounded(json!({"error":error}), limits.tool_output_bytes),
    };
    let new = match after(name, args, old.as_deref(), limits.file_read_bytes) {
        Ok(new) => new,
        Err(error) => return bounded(json!({"error":error}), limits.tool_output_bytes),
    };
    // Recomputed output must derive from the snapshot approved for this operation.
    let old_digest = old.as_deref().map_or_else(
        || "absent".to_owned(),
        |text| format!("{:x}", Sha256::digest(text.as_bytes())),
    );
    let digest_lines = format!(
        "\nbefore sha256: {old_digest}\nafter sha256: {:x}\n",
        Sha256::digest(new.as_bytes())
    );
    let header = path_preview(root, &target);
    if !approved
        .strip_prefix(&header)
        .is_some_and(|tail| tail.starts_with(&digest_lines))
    {
        return bounded(json!({"error":"content_changed"}), limits.tool_output_bytes);
    }
    let result = json!({"before":old.as_deref().map(display),"after":display(&new)});
    let result = if serde_json::to_vec(&result).is_ok_and(|v| v.len() <= limits.tool_output_bytes) {
        result
    } else {
        return bounded(
            json!({"error":"output_too_large"}),
            limits.tool_output_bytes,
        );
    };
    if cancel.is_cancelled() {
        return bounded(json!({"error":"cancelled"}), limits.tool_output_bytes);
    }
    let pinned_target = parent.path().join(leaf);
    let Ok(mut tmp) = tempfile::NamedTempFile::new_in(parent.path()) else {
        return bounded(
            json!({"error":"create_temp_failed"}),
            limits.tool_output_bytes,
        );
    };
    if let Ok(fd) = openat(
        &parent.file,
        leaf,
        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    ) && let Ok(meta) = std::fs::File::from(fd).metadata()
        && tmp.as_file().set_permissions(meta.permissions()).is_err()
    {
        return bounded(
            json!({"error":"permissions_failed"}),
            limits.tool_output_bytes,
        );
    }
    if tmp
        .write_all(new.as_bytes())
        .and_then(|()| tmp.as_file().sync_all())
        .is_err()
    {
        return bounded(json!({"error":"write_failed"}), limits.tool_output_bytes);
    }
    let current = before(&parent, leaf, name, limits.file_read_bytes);
    if current.as_ref().ok() != Some(&old)
        || preview_bound(root, name, args, limits, &target, Some(&parent))
            .ok()
            .as_deref()
            != Some(approved)
        || target != self::target(root, path, name == "write_file").unwrap_or_default()
        || !parent_matches(&parent, parent_path)
    {
        return bounded(json!({"error":"content_changed"}), limits.tool_output_bytes);
    }
    if cancel.is_cancelled() {
        return bounded(json!({"error":"cancelled"}), limits.tool_output_bytes);
    }
    // A noncooperating same-user writer can still race this last check and rename.
    let persisted = persist(tmp, &pinned_target, old.is_none());
    if persisted.is_err() {
        return bounded(json!({"error":"rename_failed"}), limits.tool_output_bytes);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaced_parent_cannot_redirect_read_or_write() {
        use std::os::unix::fs::symlink;

        for name in ["read_file", "edit_file", "write_file"] {
            let dir = tempfile::tempdir().unwrap();
            let parent = dir.path().join("parent");
            let moved = dir.path().join("moved");
            let outside = dir.path().join("outside");
            std::fs::create_dir(&parent).unwrap();
            std::fs::create_dir(&outside).unwrap();
            std::fs::write(parent.join("file"), "before").unwrap();
            std::fs::write(outside.join("file"), "secret").unwrap();
            let args = match name {
                "read_file" => json!({"path":"parent/file"}),
                "edit_file" => json!({"path":"parent/file","old_text":"before","new_text":"after"}),
                _ => json!({"path":"parent/file","content":"after","overwrite":true}),
            };
            let limits = Limits::default();
            let approved = preview(dir.path(), name, &args, &limits).unwrap();
            let result = execute_with_hooks(
                dir.path(),
                name,
                &args,
                &limits,
                &approved,
                &CancellationToken::new(),
                (
                    || {
                        std::fs::rename(&parent, &moved).unwrap();
                        symlink(&outside, &parent).unwrap();
                    },
                    |tmp, target, absent| {
                        if absent {
                            tmp.persist_noclobber(target)
                        } else {
                            tmp.persist(target)
                        }
                    },
                ),
            );
            assert_ne!(result["text"], "secret", "{name}: {result}");
            assert!(result.get("error").is_some(), "{name}: {result}");
            assert_eq!(std::fs::read(outside.join("file")).unwrap(), b"secret");
            assert_eq!(std::fs::read(moved.join("file")).unwrap(), b"before");
        }
    }

    #[test]
    fn swapped_parent_before_rename_cannot_redirect_mutation() {
        use std::os::unix::fs::symlink;

        for name in ["edit_file", "write_file", "create"] {
            let dir = tempfile::tempdir().unwrap();
            let parent = dir.path().join("parent");
            let moved = dir.path().join("moved");
            let outside = dir.path().join("outside");
            std::fs::create_dir(&parent).unwrap();
            std::fs::create_dir(&outside).unwrap();
            if name != "create" {
                std::fs::write(parent.join("file"), "before").unwrap();
            }
            std::fs::write(outside.join("file"), "secret").unwrap();
            let operation = if name == "edit_file" {
                name
            } else {
                "write_file"
            };
            let args = if name == "edit_file" {
                json!({"path":"parent/file","old_text":"before","new_text":"after"})
            } else {
                json!({"path":"parent/file","content":"after","overwrite":true})
            };
            let limits = Limits::default();
            let approved = preview(dir.path(), operation, &args, &limits).unwrap();
            let result = execute_with_hooks(
                dir.path(),
                operation,
                &args,
                &limits,
                &approved,
                &CancellationToken::new(),
                (
                    || {},
                    |tmp, target, absent| {
                        std::fs::rename(&parent, &moved).unwrap();
                        symlink(&outside, &parent).unwrap();
                        if absent {
                            tmp.persist_noclobber(target)
                        } else {
                            tmp.persist(target)
                        }
                    },
                ),
            );
            assert_eq!(result["after"], "after", "{name}: {result}");
            assert_eq!(std::fs::read(outside.join("file")).unwrap(), b"secret");
            assert_eq!(std::fs::read(moved.join("file")).unwrap(), b"after");
        }
    }

    #[test]
    fn reverted_unapproved_snapshot_is_never_written() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file");
        std::fs::write(&path, "before").unwrap();
        let args = json!({"path":"file","content":"after","overwrite":true});
        let limits = Limits::default();
        let approved = preview(dir.path(), "write_file", &args, &limits).unwrap();
        let changed = path.clone();
        let original = path.clone();
        let result = execute_with_hooks(
            dir.path(),
            "write_file",
            &args,
            &limits,
            &approved,
            &CancellationToken::new(),
            (
                move || std::fs::write(&changed, "unapproved").unwrap(),
                move |tmp, target, absent| {
                    std::fs::write(&original, "before").unwrap();
                    if absent {
                        tmp.persist_noclobber(target)
                    } else {
                        tmp.persist(target)
                    }
                },
            ),
        );
        assert_eq!(result["error"], "content_changed");
        assert_eq!(std::fs::read(&path).unwrap(), b"unapproved");
    }

    #[test]
    fn final_leaf_symlink_is_not_followed() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file");
        let outside = dir.path().join("outside");
        std::fs::write(&path, "before").unwrap();
        std::fs::write(&outside, "secret").unwrap();
        let args = json!({"path":"file"});
        let limits = Limits::default();
        let approved = preview(dir.path(), "read_file", &args, &limits).unwrap();
        let result = execute_with_hooks(
            dir.path(),
            "read_file",
            &args,
            &limits,
            &approved,
            &CancellationToken::new(),
            (
                || {
                    std::fs::remove_file(&path).unwrap();
                    symlink(&outside, &path).unwrap();
                },
                |tmp, target, absent| {
                    if absent {
                        tmp.persist_noclobber(target)
                    } else {
                        tmp.persist(target)
                    }
                },
            ),
        );
        assert_eq!(result["error"], "open_failed");
        assert_eq!(std::fs::read(outside).unwrap(), b"secret");
    }

    #[test]
    fn injected_rename_failure_preserves_original() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file");
        std::fs::write(&path, "before").unwrap();
        let args = json!({"path":"file","content":"after","overwrite":true});
        let limits = Limits::default();
        let approved = preview(dir.path(), "write_file", &args, &limits).unwrap();
        let result = execute_with_hooks(
            dir.path(),
            "write_file",
            &args,
            &limits,
            &approved,
            &CancellationToken::new(),
            (
                || {},
                |tmp, _, _| {
                    Err(tempfile::PersistError {
                        error: std::io::Error::other("injected rename failure"),
                        file: tmp,
                    })
                },
            ),
        );
        assert_eq!(result["error"], "rename_failed");
        assert_eq!(std::fs::read(&path).unwrap(), b"before");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn cancellation_before_mutation_preserves_original() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file");
        std::fs::write(&path, "before").unwrap();
        let args = json!({"path":"file","content":"after","overwrite":true});
        let limits = Limits::default();
        let approved = preview(dir.path(), "write_file", &args, &limits).unwrap();
        let cancel = CancellationToken::new();
        cancel.cancel();
        assert_eq!(
            execute(dir.path(), "write_file", &args, &limits, &approved, &cancel)["error"],
            "cancelled"
        );
        assert_eq!(std::fs::read(path).unwrap(), b"before");
    }
}
