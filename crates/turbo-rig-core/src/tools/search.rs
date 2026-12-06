use super::files;
use crate::Limits;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    io::Read,
    os::{
        fd::{AsFd, OwnedFd},
        unix::ffi::OsStrExt,
    },
    path::Path,
};
use tokio_util::sync::CancellationToken;

fn fits(key: &str, entries: &[Value], limit: usize) -> bool {
    serde_json::to_vec(&json!({key: entries, "truncated": true})).is_ok_and(|v| v.len() <= limit)
}

#[cfg(test)]
type CaptureHook = Box<dyn FnMut(&std::ffi::OsStr)>;

#[cfg(test)]
thread_local! {
    static AFTER_CAPTURE: std::cell::RefCell<Option<CaptureHook>> = const { std::cell::RefCell::new(None) };
}

struct InputSnapshot {
    parent: OwnedFd,
    name: std::ffi::OsString,
    text: Option<sha2::digest::Output<sha2::Sha256>>,
}

impl InputSnapshot {
    fn capture(
        parent: impl AsFd,
        name: &std::ffi::OsStr,
        limit: usize,
    ) -> Result<(Self, Option<String>), ()> {
        let name_str = name.to_str().ok_or(())?;
        let text = optional_file(&parent, name_str)?
            .map(|file| read_open_file(file, limit))
            .transpose()?;
        let digest = text.as_ref().map(|text| Sha256::digest(text.as_bytes()));
        #[cfg(test)]
        AFTER_CAPTURE.with_borrow_mut(|hook| {
            if let Some(hook) = hook
                && text.is_some()
            {
                hook(name);
            }
        });
        let parent = open_relative_directory(parent, Path::new("."))?;
        Ok((
            Self {
                parent,
                name: name.to_os_string(),
                text: digest,
            },
            text,
        ))
    }

    fn unchanged(&self, limit: usize) -> bool {
        let Some(name) = self.name.to_str() else {
            return false;
        };
        match optional_file(&self.parent, name) {
            Ok(file) => file
                .map(|file| read_open_file(file, limit).map(|text| Sha256::digest(text.as_bytes())))
                .transpose()
                .is_ok_and(|text| text == self.text),
            Err(()) => false,
        }
    }
}

struct PathInput {
    path: std::path::PathBuf,
    snapshot: Option<InputSnapshot>,
}

impl PathInput {
    fn capture(path: &Path, limit: usize) -> Result<(Self, Option<String>), ()> {
        let parent = path.parent().ok_or(())?;
        let name = path.file_name().ok_or(())?;
        let (snapshot, text) = match open_directory_path(parent) {
            Ok(dir) => {
                let (snapshot, text) = InputSnapshot::capture(dir, name, limit)?;
                (Some(snapshot), text)
            }
            Err(rustix::io::Errno::NOENT) => (None, None),
            Err(_) => return Err(()),
        };
        Ok((
            Self {
                path: path.to_path_buf(),
                snapshot,
            },
            text,
        ))
    }

    fn unchanged(&self, limit: usize) -> bool {
        let Ok((current, _)) = Self::capture(&self.path, limit) else {
            return false;
        };
        match (&self.snapshot, current.snapshot) {
            (Some(old), Some(new)) => {
                fd_identity(&old.parent).ok() == fd_identity(&new.parent).ok()
                    && old.text == new.text
            }
            (None, None) => true,
            _ => false,
        }
    }
}

struct IgnoreRules {
    info_dirs: Vec<(OwnedFd, Option<FileIdentity>)>,
    inputs: Vec<InputSnapshot>,
    ignores: Vec<ignore::gitignore::Gitignore>,
    gitignores: Vec<ignore::gitignore::Gitignore>,
    excludes: Vec<ignore::gitignore::Gitignore>,
    global: ignore::gitignore::Gitignore,
}

fn read_open_file(fd: OwnedFd, limit: usize) -> Result<String, ()> {
    let file = std::fs::File::from(fd);
    if !file.metadata().map_err(|_| ())?.is_file() {
        return Err(());
    }
    let mut bytes = Vec::new();
    file.take(limit.saturating_add(1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| ())?;
    if bytes.len() > limit || bytes.contains(&0) {
        return Err(());
    }
    String::from_utf8(bytes).map_err(|_| ())
}

fn open_child(parent: impl AsFd, name: &std::ffi::OsStr, directory: bool) -> Result<OwnedFd, ()> {
    use rustix::fs::{Mode, OFlags, openat};
    let mut flags = OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    if directory {
        flags |= OFlags::DIRECTORY;
    }
    openat(parent, Path::new(name), flags, Mode::empty()).map_err(|_| ())
}

fn parse_ignore_text(text: &str, match_root: &Path) -> Result<ignore::gitignore::Gitignore, ()> {
    let mut builder = ignore::gitignore::GitignoreBuilder::new(match_root);
    for (index, line) in text.lines().enumerate() {
        let line = if index == 0 {
            line.trim_start_matches('\u{feff}')
        } else {
            line
        };
        builder.add_line(None, line).map_err(|_| ())?;
    }
    builder.build().map_err(|_| ())
}

struct GitMetadata {
    git: OwnedFd,
    common: OwnedFd,
}

#[derive(PartialEq)]
struct RepoConfigSnapshot {
    text: Option<String>,
    worktree_present: bool,
}

fn repo_config_snapshot(git: &GitMetadata, limit: usize) -> Result<RepoConfigSnapshot, ()> {
    Ok(RepoConfigSnapshot {
        text: optional_file(&git.common, "config")?
            .map(|file| read_open_file(file, limit))
            .transpose()?,
        worktree_present: optional_file(&git.git, "config.worktree")?.is_some(),
    })
}

type FileIdentity = (u64, u64);
type RepositoryIdentity = (FileIdentity, FileIdentity);

fn fd_identity(fd: impl AsFd) -> Result<FileIdentity, ()> {
    let stat = rustix::fs::fstat(fd).map_err(|_| ())?;
    Ok((stat.st_dev, stat.st_ino))
}

fn metadata_identity(git: &GitMetadata) -> Result<RepositoryIdentity, ()> {
    Ok((fd_identity(&git.git)?, fd_identity(&git.common)?))
}

fn optional_file(parent: impl AsFd, name: &str) -> Result<Option<OwnedFd>, ()> {
    use rustix::fs::{Mode, OFlags, openat};
    match openat(
        parent,
        name,
        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => Ok(Some(fd)),
        Err(rustix::io::Errno::NOENT) => Ok(None),
        Err(_) => Err(()),
    }
}

fn optional_directory(parent: impl AsFd, name: &str) -> Result<Option<OwnedFd>, ()> {
    use rustix::fs::{Mode, OFlags, openat};
    match openat(
        parent,
        name,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => Ok(Some(fd)),
        Err(rustix::io::Errno::NOENT) => Ok(None),
        Err(_) => Err(()),
    }
}

// Resolve gitdir/commondir relative to the already-open directory, never through symlinks.
fn open_relative_directory(base: impl AsFd, path: &Path) -> Result<OwnedFd, ()> {
    use rustix::fs::{Mode, OFlags, openat};
    use std::path::Component;
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut fd = if path.is_absolute() {
        openat(rustix::fs::CWD, "/", flags, Mode::empty()).map_err(|_| ())?
    } else {
        openat(base, ".", flags, Mode::empty()).map_err(|_| ())?
    };
    for part in path.components() {
        let name = match part {
            Component::RootDir | Component::CurDir => continue,
            Component::ParentDir => std::ffi::OsStr::new(".."),
            Component::Normal(name) => name,
            Component::Prefix(_) => return Err(()),
        };
        let before =
            rustix::fs::statat(&fd, Path::new(name), rustix::fs::AtFlags::SYMLINK_NOFOLLOW)
                .map_err(|_| ())?;
        let next = openat(&fd, Path::new(name), flags, Mode::empty()).map_err(|_| ())?;
        let after = rustix::fs::fstat(&next).map_err(|_| ())?;
        if before.st_dev != after.st_dev || before.st_ino != after.st_ino {
            return Err(());
        }
        fd = next;
    }
    Ok(fd)
}

fn git_metadata(dir: impl AsFd, limit: usize) -> Result<Option<GitMetadata>, ()> {
    use rustix::fs::{AtFlags, FileType, statat};
    let stat = match statat(&dir, ".git", AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => stat,
        Err(rustix::io::Errno::NOENT) => return Ok(None),
        Err(_) => return Err(()),
    };
    let git = match FileType::from_raw_mode(stat.st_mode) {
        FileType::Directory => open_child(&dir, std::ffi::OsStr::new(".git"), true)?,
        FileType::RegularFile => {
            let marker = open_child(&dir, std::ffi::OsStr::new(".git"), false)?;
            let opened = rustix::fs::fstat(&marker).map_err(|_| ())?;
            if opened.st_dev != stat.st_dev || opened.st_ino != stat.st_ino {
                return Err(());
            }
            let text = read_open_file(marker, limit)?;
            let target = text
                .strip_prefix("gitdir: ")
                .ok_or(())?
                .trim_end_matches(['\n', '\r']);
            if target.is_empty() || target.contains(['\n', '\r']) {
                return Err(());
            }
            open_relative_directory(&dir, Path::new(target))?
        }
        _ => return Err(()),
    };
    if FileType::from_raw_mode(stat.st_mode) == FileType::Directory {
        let opened = rustix::fs::fstat(&git).map_err(|_| ())?;
        if opened.st_dev != stat.st_dev || opened.st_ino != stat.st_ino {
            return Err(());
        }
    }
    let common = if let Some(file) = optional_file(&git, "commondir")? {
        let text = read_open_file(file, limit)?;
        let target = text.trim_end_matches(['\n', '\r']);
        if target.is_empty() || target.contains(['\n', '\r']) {
            return Err(());
        }
        open_relative_directory(&git, Path::new(target))?
    } else {
        git.try_clone().map_err(|_| ())?
    };
    Ok(Some(GitMetadata { git, common }))
}

fn read_repo_config(snapshot: &RepoConfigSnapshot, value: &mut Option<String>) -> Result<(), ()> {
    let mut local = None;
    if let Some(text) = &snapshot.text {
        config_excludes(text, &mut local)?;
    }
    if let Some(local) = local {
        if !Path::new(&local).is_absolute() && !local.starts_with("~/") {
            return Err(());
        }
        *value = Some(local);
    }
    // Worktree config is only meaningful with an extension flag; reject it until
    // that precedence is supported instead of silently ignoring an override.
    if snapshot.worktree_present {
        return Err(());
    }
    Ok(())
}

impl IgnoreRules {
    fn push(
        &mut self,
        dir: impl AsFd,
        path: &Path,
        limit: usize,
        git: Option<&GitMetadata>,
    ) -> Result<(), ()> {
        if self.inputs.len().saturating_add(3) > limit.min(1024) {
            return Err(());
        }
        let (snapshot, text) =
            InputSnapshot::capture(&dir, std::ffi::OsStr::new(".ignore"), limit)?;
        self.inputs.push(snapshot);
        if let Some(text) = text {
            self.ignores.push(parse_ignore_text(&text, path)?);
        }
        let (snapshot, text) =
            InputSnapshot::capture(&dir, std::ffi::OsStr::new(".gitignore"), limit)?;
        self.inputs.push(snapshot);
        if let Some(text) = text {
            self.gitignores.push(parse_ignore_text(&text, path)?);
        }
        if let Some(git) = git {
            let info = optional_directory(&git.common, "info")?;
            self.info_dirs.push((
                git.common.try_clone().map_err(|_| ())?,
                info.as_ref().map(fd_identity).transpose()?,
            ));
            if let Some(info) = info {
                let (snapshot, text) =
                    InputSnapshot::capture(&info, std::ffi::OsStr::new("exclude"), limit)?;
                self.inputs.push(snapshot);
                if let Some(text) = text {
                    self.excludes.push(parse_ignore_text(&text, path)?);
                }
            }
        }
        Ok(())
    }

    fn ignored(&self, path: &Path, directory: bool) -> bool {
        if path
            .file_name()
            .is_some_and(|name| name.as_bytes().starts_with(b"."))
        {
            return true;
        }
        let matched = self
            .ignores
            .iter()
            .rev()
            .chain(self.gitignores.iter().rev())
            .chain(self.excludes.iter().rev())
            .chain(std::iter::once(&self.global))
            .map(|rule| rule.matched(path, directory))
            .find(|m| !m.is_none());
        match matched {
            Some(m) => m.is_ignore(),
            None => false,
        }
    }
}

fn open_directory_path(path: &Path) -> Result<OwnedFd, rustix::io::Errno> {
    use rustix::fs::{CWD, Mode, OFlags, openat};
    use std::path::Component;
    if !path.is_absolute() {
        return Err(rustix::io::Errno::INVAL);
    }
    let mut fd = openat(
        CWD,
        "/",
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    for component in path.components() {
        match component {
            Component::RootDir => {}
            Component::Normal(name) => {
                let before = rustix::fs::statat(
                    &fd,
                    Path::new(name),
                    rustix::fs::AtFlags::SYMLINK_NOFOLLOW,
                )?;
                let next = openat(
                    &fd,
                    Path::new(name),
                    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                    Mode::empty(),
                )?;
                let after = rustix::fs::fstat(&next)?;
                if before.st_dev != after.st_dev || before.st_ino != after.st_ino {
                    return Err(rustix::io::Errno::STALE);
                }
                fd = next;
            }
            _ => return Err(rustix::io::Errno::INVAL),
        }
    }
    Ok(fd)
}

fn git_boolean(value: &std::ffi::OsStr) -> Result<bool, ()> {
    let value = value.to_str().ok_or(())?;
    if value.is_empty()
        || ["false", "no", "off"]
            .iter()
            .any(|word| value.eq_ignore_ascii_case(word))
    {
        return Ok(false);
    }
    if ["true", "yes", "on"]
        .iter()
        .any(|word| value.eq_ignore_ascii_case(word))
    {
        return Ok(true);
    }
    // Git's numeric booleans use base-zero signed integers with optional units.
    let value = value.trim_start_matches([' ', '\t', '\n', '\r', '\u{b}', '\u{c}']);
    let (value, scale) = match value.as_bytes().last() {
        Some(b'k' | b'K') => (&value[..value.len() - 1], 1_i64 << 10),
        Some(b'm' | b'M') => (&value[..value.len() - 1], 1_i64 << 20),
        Some(b'g' | b'G') => (&value[..value.len() - 1], 1_i64 << 30),
        _ => (value, 1),
    };
    let sign = if value.starts_with('-') { -1 } else { 1 };
    let digits = value
        .strip_prefix('-')
        .or_else(|| value.strip_prefix('+'))
        .unwrap_or(value);
    let (digits, radix) = if let Some(digits) = digits
        .strip_prefix("0x")
        .or_else(|| digits.strip_prefix("0X"))
    {
        (digits, 16)
    } else if let Some(digits) = digits
        .strip_prefix("0b")
        .or_else(|| digits.strip_prefix("0B"))
    {
        (digits, 2)
    } else if digits.len() > 1 && digits.starts_with('0') {
        (digits, 8)
    } else {
        (digits, 10)
    };
    if digits.starts_with(['+', '-']) {
        return Err(());
    }
    // Fixed signed-i32 contract, including MIN; older Git rejected its magnitude.
    let number = i64::from_str_radix(digits, radix)
        .map_err(|_| ())?
        .checked_mul(scale)
        .and_then(|number| number.checked_mul(sign))
        .ok_or(())?;
    Ok(i32::try_from(number).map_err(|_| ())? != 0)
}

fn config_excludes(text: &str, value: &mut Option<String>) -> Result<(), ()> {
    let mut core = false;
    let mut continuation = false;
    let mut section_seen = false;
    for line in text.lines() {
        let line = line.trim();
        if continuation {
            continuation = line.ends_with('\\');
            continue;
        }
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(line) = line.strip_prefix('[') {
            let (section, trailing) = line.split_once(']').ok_or(())?;
            if !trailing.trim().is_empty() && !trailing.trim_start().starts_with(['#', ';']) {
                return Err(());
            }
            let section = section.trim();
            let name = section.split([' ', '\t', '.']).next().ok_or(())?;
            if name.eq_ignore_ascii_case("include")
                || name.eq_ignore_ascii_case("includeif")
                || name.eq_ignore_ascii_case("extensions")
            {
                return Err(());
            }
            core = section.eq_ignore_ascii_case("core");
            section_seen = true;
            continue;
        }
        if !section_seen {
            return Err(());
        }
        if line.ends_with('\\') {
            if core {
                return Err(());
            }
            continuation = true;
            continue;
        }
        let (name, raw) = line
            .split_once('=')
            .map_or((line, None), |(k, v)| (k.trim(), Some(v.trim())));
        if core
            && !name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        {
            return Err(());
        }
        if core && name.eq_ignore_ascii_case("excludesfile") {
            let raw = raw.ok_or(())?;
            let raw = if let Some(quoted) = raw.strip_prefix('"') {
                quoted.strip_suffix('"').ok_or(())?
            } else {
                raw
            };
            if raw.is_empty() || raw.contains(['"', '\\', '#', ';']) {
                return Err(());
            }
            *value = Some(raw.to_owned());
        }
    }
    if continuation { Err(()) } else { Ok(()) }
}

fn read_config(
    path: &Path,
    cwd: &Path,
    limit: usize,
    value: &mut Option<String>,
    snapshots: &mut Vec<PathInput>,
) -> Result<(), ()> {
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    };
    let (snapshot, text) = PathInput::capture(&path, limit)?;
    snapshots.push(snapshot);
    if let Some(text) = text {
        config_excludes(&text, value)?;
    }
    Ok(())
}

struct SearchState<'a> {
    root: &'a Path,
    limits: &'a Limits,
    cancel: &'a CancellationToken,
    after_enumeration: &'a mut dyn FnMut(&Path),
    repository: Option<RepositoryIdentity>,
    repository_dir: Option<FileIdentity>,
    glob: Option<&'a globset::GlobMatcher>,
    regex: Option<&'a regex::Regex>,
    key: &'a str,
    paths: Vec<Value>,
    visited: usize,
    truncated: bool,
}

impl SearchState<'_> {
    fn walk(&mut self, dir: impl AsFd, relative: &Path, rules: &mut IgnoreRules) -> Result<(), ()> {
        use rustix::fs::{AtFlags, Dir, FileType, statat};
        if self.cancel.is_cancelled() {
            return Err(());
        }
        if relative.components().count() > 128 {
            self.truncated = true;
            return Ok(());
        }
        let git = git_metadata(&dir, self.limits.file_read_bytes)?;
        let is_repo_dir = self.repository_dir == Some(fd_identity(&dir)?);
        if is_repo_dir != git.is_some() {
            return Err(());
        }
        if let Some(git) = &git
            && self.repository != Some(metadata_identity(git)?)
        {
            return Err(());
        }
        let sizes = (
            rules.ignores.len(),
            rules.gitignores.len(),
            rules.excludes.len(),
        );
        rules.push(
            &dir,
            &self.root.join(relative),
            self.limits.file_read_bytes,
            git.as_ref(),
        )?;
        let mut entries = BTreeSet::new();
        let mut scanned = 0usize;
        let mut directory_truncated = false;
        self.visited = self.visited.saturating_add(1);
        if self.visited > self.limits.tool_output_bytes {
            self.truncated = true;
            return Ok(());
        }
        for entry in Dir::read_from(&dir).map_err(|_| ())? {
            if self.cancel.is_cancelled() {
                return Err(());
            }
            let entry = entry.map_err(|_| ())?;
            let name = std::ffi::OsStr::from_bytes(entry.file_name().to_bytes());
            if name == "." || name == ".." {
                continue;
            }
            scanned = scanned.saturating_add(1);
            if scanned > self.limits.tool_output_bytes.saturating_mul(16).max(1024) {
                return Err(());
            }
            entries.insert((name.to_os_string(), entry.ino()));
            if entries.len() > self.limits.tool_output_bytes.min(4096) {
                entries.pop_last();
                directory_truncated = true;
            }
        }
        (self.after_enumeration)(relative);
        for (name, inode) in entries {
            if self.cancel.is_cancelled() {
                return Err(());
            }
            self.visited += 1;
            if self.visited > self.limits.tool_output_bytes {
                self.truncated = true;
                break;
            }
            let stat = statat(&dir, Path::new(&name), AtFlags::SYMLINK_NOFOLLOW).map_err(|_| ())?;
            if stat.st_ino != inode {
                return Err(());
            }
            let kind = FileType::from_raw_mode(stat.st_mode);
            let is_dir = kind == FileType::Directory;
            let rel = relative.join(&name);
            if rules.ignored(&self.root.join(&rel), is_dir) {
                continue;
            }
            if kind != FileType::Directory && kind != FileType::RegularFile {
                continue;
            }
            let fd = open_child(&dir, &name, is_dir)?;
            let metadata = rustix::fs::fstat(&fd).map_err(|_| ())?;
            if metadata.st_dev != stat.st_dev
                || metadata.st_ino != stat.st_ino
                || FileType::from_raw_mode(metadata.st_mode) != kind
            {
                return Err(());
            }
            if is_dir {
                self.walk(&fd, &rel, rules)?;
                if self.truncated {
                    break;
                }
            } else if let Some(glob) = self.glob {
                if glob.is_match(&rel) {
                    self.paths
                        .push(json!(files::display(&rel.to_string_lossy())));
                }
                if !fits(self.key, &self.paths, self.limits.tool_output_bytes) {
                    self.paths.pop();
                    self.truncated = true;
                    break;
                }
            } else if let Some(regex) = self.regex
                && let Ok(text) = read_open_file(fd, self.limits.file_read_bytes)
            {
                let display = files::display(&rel.to_string_lossy());
                for (index, line) in text.lines().enumerate() {
                    if regex.is_match(line) {
                        self.paths.push(
                            json!({"path":display,"line":index+1,"text":files::display(line)}),
                        );
                        if !fits(self.key, &self.paths, self.limits.tool_output_bytes) {
                            self.paths.pop();
                            self.truncated = true;
                            break;
                        }
                    }
                }
                if self.truncated {
                    break;
                }
            }
        }
        self.truncated |= directory_truncated;
        rules.ignores.truncate(sizes.0);
        rules.gitignores.truncate(sizes.1);
        rules.excludes.truncate(sizes.2);
        Ok(())
    }
}

pub(super) fn execute(
    root: &Path,
    name: &str,
    args: &Value,
    limits: &Limits,
    cancel: &CancellationToken,
    approved: &str,
) -> Value {
    execute_after_validation(root, name, args, limits, cancel, approved, || {})
}

fn execute_after_validation(
    root: &Path,
    name: &str,
    args: &Value,
    limits: &Limits,
    cancel: &CancellationToken,
    approved: &str,
    after_validation: impl FnOnce(),
) -> Value {
    execute_with_hooks(
        root,
        name,
        args,
        limits,
        cancel,
        approved,
        after_validation,
        &mut |_| {},
    )
}

#[allow(clippy::too_many_arguments)]
fn execute_with_hooks(
    root: &Path,
    name: &str,
    args: &Value,
    limits: &Limits,
    cancel: &CancellationToken,
    approved: &str,
    after_validation: impl FnOnce(),
    after_enumeration: &mut dyn FnMut(&Path),
) -> Value {
    let limit = limits.tool_output_bytes;
    if name == "list_directory" {
        let path = args["path"].as_str().unwrap_or(".");
        let Ok(dir) = files::target(root, path, false) else {
            return files::bounded(json!({"error":"invalid_path"}), limit);
        };
        let Ok(bound) = super::BoundDirectory::open(&dir) else {
            return files::bounded(json!({"error":"path_changed"}), limit);
        };
        if files::preview(root, name, args, limits).ok().as_deref() != Some(approved) {
            return files::bounded(json!({"error":"path_changed"}), limit);
        }
        after_validation();
        let Ok(entries) = std::fs::read_dir(bound.path()) else {
            return files::bounded(json!({"error":"read_directory_failed"}), limit);
        };
        // Keep the lexicographically first bounded set, regardless of directory iteration order.
        let mut names = BTreeSet::new();
        let mut total = 0usize;
        let mut truncated = false;
        let mut visited = 0usize;
        for entry in entries {
            visited += 1;
            if cancel.is_cancelled() {
                return files::bounded(json!({"error":"cancelled"}), limit);
            }
            if visited > limit.saturating_mul(16).max(1024) {
                return files::bounded(json!({"error":"directory_too_large"}), limit);
            }
            let Ok(entry) = entry else {
                return files::bounded(json!({"error":"read_directory_failed"}), limit);
            };
            let name = entry.file_name();
            total = total.saturating_add(name.len().saturating_add(1));
            names.insert(name);
            while total > limit && !names.is_empty() {
                let last = names.pop_last().expect("nonempty set");
                total = total.saturating_sub(last.len().saturating_add(1));
                truncated = true;
            }
        }
        let mut output = Vec::new();
        for name in names {
            let name = files::display(&name.to_string_lossy());
            output.push(json!(name));
            if !fits("entries", &output, limit) {
                output.pop();
                truncated = true;
                break;
            }
        }
        return files::bounded(json!({"entries":output,"truncated":truncated}), limit);
    }
    let pattern = args["pattern"].as_str().unwrap_or("");
    let glob = if name == "glob" {
        match globset::Glob::new(pattern) {
            Ok(g) => Some(g.compile_matcher()),
            Err(_) => return files::bounded(json!({"error":"invalid_pattern"}), limit),
        }
    } else {
        None
    };
    let regex = if name == "search" {
        match regex::Regex::new(pattern) {
            Ok(r) => Some(r),
            Err(_) => return files::bounded(json!({"error":"invalid_pattern"}), limit),
        }
    } else {
        None
    };
    let key = if name == "glob" { "paths" } else { "matches" };
    let Ok(bound_root) = open_directory_path(root) else {
        return files::bounded(json!({"error":"path_changed"}), limit);
    };
    let Ok(no_follow_root) = bound_root.try_clone() else {
        return files::bounded(json!({"error":"path_changed"}), limit);
    };
    let root_metadata_before = match git_metadata(&bound_root, limits.file_read_bytes) {
        Ok(Some(git)) => match metadata_identity(&git) {
            Ok(id) => Some(id),
            Err(()) => return files::bounded(json!({"error":"path_changed"}), limit),
        },
        Ok(None) => None,
        Err(()) => return files::bounded(json!({"error":"path_changed"}), limit),
    };
    after_validation();
    let root_metadata_after = match git_metadata(&bound_root, limits.file_read_bytes) {
        Ok(Some(git)) => match metadata_identity(&git) {
            Ok(id) => Some(id),
            Err(()) => return files::bounded(json!({"error":"path_changed"}), limit),
        },
        Ok(None) => None,
        Err(()) => return files::bounded(json!({"error":"path_changed"}), limit),
    };
    if root_metadata_before != root_metadata_after {
        return files::bounded(json!({"error":"path_changed"}), limit);
    }
    let global_root = match std::env::current_dir() {
        Ok(path) => path,
        Err(_) => return files::bounded(json!({"error":"path_changed"}), limit),
    };
    let home = std::env::var_os("HOME")
        .filter(|value| !value.is_empty())
        .map(std::path::PathBuf::from);
    let xdg = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|value| !value.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| home.as_ref().map(|path| path.join(".config")));
    let mut global_config = None;
    let mut global_inputs = Vec::new();
    // Reject includes and unfamiliar syntax rather than silently losing ignore rules.
    let no_system = match std::env::var_os("GIT_CONFIG_NOSYSTEM")
        .as_deref()
        .map(git_boolean)
        .transpose()
    {
        Ok(value) => value.unwrap_or(false),
        Err(()) => return files::bounded(json!({"error":"path_changed"}), limit),
    };
    let system = if no_system {
        None
    } else {
        Some(
            std::env::var_os("GIT_CONFIG_SYSTEM")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| "/etc/gitconfig".into()),
        )
    };
    let configs: Vec<_> = if let Some(global) = std::env::var_os("GIT_CONFIG_GLOBAL") {
        [system, Some(global.into())]
            .into_iter()
            .flatten()
            .collect()
    } else {
        [
            system,
            xdg.as_ref().map(|path| path.join("git/config")),
            home.as_ref().map(|path| path.join(".gitconfig")),
        ]
        .into_iter()
        .flatten()
        .collect()
    };
    if xdg.as_ref().is_some_and(|path| !path.is_absolute())
        || (home.is_none() && std::env::var_os("GIT_CONFIG_GLOBAL").is_none())
        || std::env::var_os("GIT_CONFIG_COUNT").is_some()
        || std::env::var_os("GIT_CONFIG_PARAMETERS").is_some()
        || std::env::var_os("GIT_DIR").is_some()
        || std::env::var_os("GIT_COMMON_DIR").is_some()
        || std::env::var_os("GIT_WORK_TREE").is_some()
        || configs.iter().any(|path| {
            read_config(
                path,
                &global_root,
                limits.file_read_bytes,
                &mut global_config,
                &mut global_inputs,
            )
            .is_err()
        })
    {
        return files::bounded(json!({"error":"path_changed"}), limit);
    }
    // Discover the nearest repository from the pinned search root. Local config
    // has higher precedence than system and global config.
    let mut repository = None;
    let mut repository_path = None;
    let mut probe_path = root;
    let mut repository_dir = None;
    let mut repository_metadata = None;
    let mut repository_config = None;
    let mut ancestors = Vec::new();
    let mut probe = match bound_root.try_clone() {
        Ok(fd) => fd,
        Err(_) => return files::bounded(json!({"error":"path_changed"}), limit),
    };
    loop {
        match git_metadata(&probe, limits.file_read_bytes) {
            Ok(Some(git)) => {
                let Ok(identity) = metadata_identity(&git) else {
                    return files::bounded(json!({"error":"path_changed"}), limit);
                };
                let Ok(config) = repo_config_snapshot(&git, limits.file_read_bytes) else {
                    return files::bounded(json!({"error":"path_changed"}), limit);
                };
                if read_repo_config(&config, &mut global_config).is_err() {
                    return files::bounded(json!({"error":"path_changed"}), limit);
                }
                repository_config = Some(config);
                let Ok(copy) = probe.try_clone() else {
                    return files::bounded(json!({"error":"path_changed"}), limit);
                };
                ancestors.push((copy, Some(identity)));
                repository = Some(identity);
                repository_path = Some(probe_path);
                repository_dir = fd_identity(&probe).ok();
                repository_metadata = Some(git);
                break;
            }
            Ok(None) => {
                let Ok(copy) = probe.try_clone() else {
                    return files::bounded(json!({"error":"path_changed"}), limit);
                };
                ancestors.push((copy, None));
            }
            Err(()) => return files::bounded(json!({"error":"path_changed"}), limit),
        }
        let Ok(parent) = open_relative_directory(&probe, Path::new("..")) else {
            return files::bounded(json!({"error":"path_changed"}), limit);
        };
        let (Ok(a), Ok(b)) = (rustix::fs::fstat(&probe), rustix::fs::fstat(&parent)) else {
            return files::bounded(json!({"error":"path_changed"}), limit);
        };
        if a.st_dev == b.st_dev && a.st_ino == b.st_ino {
            break;
        }
        let Some(parent_path) = probe_path.parent() else {
            return files::bounded(json!({"error":"path_changed"}), limit);
        };
        probe_path = parent_path;
        probe = parent;
    }
    let global_path = match global_config {
        Some(value) if value == "~" => home.clone(),
        Some(value) if value.starts_with("~/") => home.as_ref().map(|path| path.join(&value[2..])),
        Some(value) if value.starts_with('~') => {
            return files::bounded(json!({"error":"path_changed"}), limit);
        }
        Some(value) => Some(std::path::PathBuf::from(value)),
        None => xdg.map(|path| path.join("git/ignore")),
    };
    if global_path.is_none() && home.is_none() {
        return files::bounded(json!({"error":"path_changed"}), limit);
    }
    let global = if let Some(path) = global_path {
        let path = if path.is_absolute() {
            path
        } else {
            global_root.join(path)
        };
        match PathInput::capture(&path, limits.file_read_bytes) {
            Ok((snapshot, text)) => {
                global_inputs.push(snapshot);
                match text
                    .map(|text| parse_ignore_text(&text, repository_path.unwrap_or(root)))
                    .transpose()
                {
                    Ok(Some(rule)) => rule,
                    Ok(None) => ignore::gitignore::Gitignore::empty(),
                    Err(()) => return files::bounded(json!({"error":"path_changed"}), limit),
                }
            }
            Err(()) => return files::bounded(json!({"error":"path_changed"}), limit),
        }
    } else {
        ignore::gitignore::Gitignore::empty()
    };
    let mut rules = IgnoreRules {
        info_dirs: Vec::new(),
        inputs: Vec::new(),
        ignores: Vec::new(),
        gitignores: Vec::new(),
        excludes: Vec::new(),
        global,
    };
    let mut fd = no_follow_root;
    let mut parent_path = root;
    loop {
        if cancel.is_cancelled() {
            return files::bounded(json!({"error":"cancelled"}), limit);
        }
        let Ok(next) = rustix::fs::openat(
            &fd,
            "..",
            rustix::fs::OFlags::RDONLY
                | rustix::fs::OFlags::DIRECTORY
                | rustix::fs::OFlags::NOFOLLOW
                | rustix::fs::OFlags::CLOEXEC,
            rustix::fs::Mode::empty(),
        ) else {
            return files::bounded(json!({"error":"path_changed"}), limit);
        };
        let (Ok(current), Ok(parent)) = (rustix::fs::fstat(&fd), rustix::fs::fstat(&next)) else {
            return files::bounded(json!({"error":"path_changed"}), limit);
        };
        if current.st_dev == parent.st_dev && current.st_ino == parent.st_ino {
            break;
        }
        let Some(path) = parent_path.parent() else {
            return files::bounded(json!({"error":"path_changed"}), limit);
        };
        let identity = match fd_identity(&next) {
            Ok(identity) => identity,
            Err(()) => return files::bounded(json!({"error":"path_changed"}), limit),
        };
        let git = match git_metadata(&next, limits.file_read_bytes) {
            Ok(git) => git,
            Err(()) => return files::bounded(json!({"error":"path_changed"}), limit),
        };
        let relevant = if Some(identity) == repository_dir {
            if git.as_ref().and_then(|g| metadata_identity(g).ok()) != repository {
                return files::bounded(json!({"error":"path_changed"}), limit);
            }
            repository_metadata.as_ref()
        } else {
            None
        };
        if rules
            .push(&next, path, limits.file_read_bytes, relevant)
            .is_err()
        {
            return files::bounded(json!({"error":"path_changed"}), limit);
        }
        parent_path = path;
        fd = next;
    }
    rules.ignores.reverse();
    rules.gitignores.reverse();
    rules.excludes.reverse();
    let mut state = SearchState {
        root,
        limits,
        cancel,
        after_enumeration,
        repository,
        repository_dir,
        glob: glob.as_ref(),
        regex: regex.as_ref(),
        key,
        paths: Vec::new(),
        visited: 0,
        truncated: false,
    };
    if state.walk(&bound_root, Path::new(""), &mut rules).is_err()
        || rules.info_dirs.iter().any(|(common, expected)| {
            !optional_directory(common, "info")
                .and_then(|dir| dir.as_ref().map(fd_identity).transpose())
                .is_ok_and(|current| current == *expected)
        })
        || global_inputs
            .iter()
            .any(|input| !input.unchanged(limits.file_read_bytes))
        || rules
            .inputs
            .iter()
            .any(|input| !input.unchanged(limits.file_read_bytes))
        || ancestors.iter().any(
            |(fd, expected)| match git_metadata(fd, limits.file_read_bytes) {
                Ok(Some(git)) => metadata_identity(&git).ok() != *expected,
                Ok(None) => expected.is_some(),
                Err(()) => true,
            },
        )
        || match (&repository_metadata, &repository_config) {
            (Some(git), Some(config)) => {
                repo_config_snapshot(git, limits.file_read_bytes)
                    .ok()
                    .as_ref()
                    != Some(config)
            }
            (None, None) => false,
            _ => true,
        }
    {
        return files::bounded(
            json!({"error": if cancel.is_cancelled() { "cancelled" } else { "path_changed" }}),
            limit,
        );
    }
    files::bounded(json!({key:state.paths,"truncated":state.truncated}), limit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn nosystem_numeric_contract_has_signed_32_bit_bounds() {
        for value in [
            "2147483647",
            "-2147483647",
            "-2147483648",
            "-2097152k",
            "-2048M",
            "-2g",
            "-0x80000000",
            "-020000000000",
            "-0b10000000000000000000000000000000",
        ] {
            assert_eq!(
                git_boolean(std::ffi::OsStr::new(value)),
                Ok(true),
                "{value}"
            );
        }
        for value in [
            "2147483648",
            "-2147483649",
            "2097152k",
            "-2097153k",
            "2048m",
            "-2049m",
            "2g",
            "-3g",
            "0x80000000",
            "-0x80000001",
            "-020000000001",
            "-0b10000000000000000000000000000001",
            "9223372036854775807g",
            "-9223372036854775808g",
        ] {
            assert!(git_boolean(std::ffi::OsStr::new(value)).is_err(), "{value}");
        }
    }

    #[test]
    fn nosystem_boolean_matches_git_and_revalidates_system_inputs() {
        const CHILD: &str = "TURBO_RIG_NOSYSTEM_BOOLEAN";
        if std::env::var_os(CHILD).is_none() {
            let mut failures = Vec::new();
            for (value, expected) in [
                ("", Some(false)),
                ("false", Some(false)),
                ("FALSE", Some(false)),
                ("no", Some(false)),
                ("No", Some(false)),
                ("off", Some(false)),
                ("OFF", Some(false)),
                ("0", Some(false)),
                ("00", Some(false)),
                ("-0", Some(false)),
                ("+0", Some(false)),
                ("true", Some(true)),
                ("TRUE", Some(true)),
                ("yes", Some(true)),
                ("on", Some(true)),
                ("1", Some(true)),
                ("2", Some(true)),
                ("-1", Some(true)),
                ("+1", Some(true)),
                ("01", Some(true)),
                ("0x0", Some(false)),
                ("0x1", Some(true)),
                ("1k", Some(true)),
                (" 0", Some(false)),
                ("0 ", None),
                ("invalid", None),
                ("2147483648", None),
                ("-2147483648", Some(true)),
                ("08", None),
                ("1M", Some(true)),
                ("-2g", Some(true)),
                ("-2147483647", Some(true)),
                ("0x+1", None),
                ("0x-1", None),
                ("+-1", None),
                ("0x", None),
                ("-0x0", Some(false)),
                ("0K", Some(false)),
                ("-0M", Some(false)),
                ("2g", None),
                ("0b0", Some(false)),
                ("0B0", Some(false)),
                ("-0b0", Some(false)),
                ("+0b0", Some(false)),
                ("0b1", Some(true)),
                ("0B1", Some(true)),
                ("-0b1", Some(true)),
                ("0b1k", Some(true)),
                ("0b2", None),
                ("0b", None),
                ("0b-1", None),
                ("0b+1", None),
                ("0b1111111111111111111111111111111", Some(true)),
                ("0b10000000000000000000000000000000", None),
                ("0b10g", None),
            ] {
                let dir = tempfile::tempdir().unwrap();
                std::fs::write(dir.path().join("global"), "").unwrap();
                let output = std::process::Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", "tools::search::tests::nosystem_boolean_matches_git_and_revalidates_system_inputs", "--nocapture"])
                    .env(CHILD, dir.path()).env("HOME", dir.path()).env("XDG_CONFIG_HOME", dir.path())
                    .env("GIT_CONFIG_NOSYSTEM", value)
                    .env("TURBO_RIG_NOSYSTEM_EXPECTED", match expected { Some(true) => "true", Some(false) => "false", None => "invalid" })
                    .env("GIT_CONFIG_SYSTEM", dir.path().join("system"))
                    .env("GIT_CONFIG_GLOBAL", dir.path().join("global"))
                    .env_remove("GIT_CONFIG_COUNT").env_remove("GIT_CONFIG_PARAMETERS")
                    .env_remove("GIT_DIR").env_remove("GIT_COMMON_DIR").env_remove("GIT_WORK_TREE")
                    .output().unwrap();
                if !output.status.success() {
                    failures.push(format!(
                        "{value:?}: {}{}",
                        String::from_utf8_lossy(&output.stdout),
                        String::from_utf8_lossy(&output.stderr)
                    ));
                }
            }
            assert!(failures.is_empty(), "{}", failures.join("\n"));
            return;
        }
        let base = std::path::PathBuf::from(std::env::var_os(CHILD).unwrap());
        let root = base.join("root");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("private.txt"), "needle").unwrap();
        let excludes = base.join("excludes");
        std::fs::write(&excludes, "private.txt\n").unwrap();
        let config = format!("[core]\n excludesFile = {}\n", excludes.display());
        std::fs::write(base.join("system"), &config).unwrap();
        let expected = match std::env::var("TURBO_RIG_NOSYSTEM_EXPECTED")
            .unwrap()
            .as_str()
        {
            "true" => Some(true),
            "false" => Some(false),
            "invalid" => None,
            other => panic!("invalid fixture expectation: {other}"),
        };
        let value = std::env::var("GIT_CONFIG_NOSYSTEM").unwrap();
        // Native Git versions disagree at numeric bounds and libc-dependent bases.
        // The explicit table governs all cases; only common cases use Git as oracle.
        if matches!(
            value.as_str(),
            "" | "false"
                | "FALSE"
                | "no"
                | "No"
                | "off"
                | "OFF"
                | "0"
                | "true"
                | "TRUE"
                | "yes"
                | "on"
                | "1"
                | "-1"
                | "invalid"
        ) {
            let git = std::process::Command::new("git")
                .args(["config", "--get", "core.excludesFile"])
                .current_dir(&root)
                .output()
                .unwrap();
            assert_eq!(
                git.status.code(),
                Some(match expected {
                    Some(false) => 0,
                    Some(true) => 1,
                    None => 128,
                }),
                "Git disagrees for {value:?}: {}",
                String::from_utf8_lossy(&git.stderr)
            );
        }
        let enabled = expected.map(|no_system| !no_system);
        for name in ["search", "glob"] {
            std::fs::write(base.join("system"), &config).unwrap();
            let args = json!({"pattern":if name == "search" { "needle" } else { "*" }});
            let result = execute_with_hooks(
                &root,
                name,
                &args,
                &Limits::default(),
                &CancellationToken::new(),
                "",
                || {},
                &mut |_| {},
            );
            let key = if name == "search" { "matches" } else { "paths" };
            match enabled {
                None => assert_eq!(result["error"], "path_changed", "{name}: {result}"),
                Some(enabled) => assert_eq!(
                    result[key]
                        .as_array()
                        .unwrap_or_else(|| panic!("{name}: {result}"))
                        .is_empty(),
                    enabled,
                    "{name}: {result}"
                ),
            }
            if enabled == Some(true) {
                let mut change = |relative: &Path| {
                    if relative == Path::new("") {
                        std::fs::write(base.join("system"), "[include]\n path = changed\n")
                            .unwrap();
                    }
                };
                let result = execute_with_hooks(
                    &root,
                    name,
                    &args,
                    &Limits::default(),
                    &CancellationToken::new(),
                    "",
                    || {},
                    &mut change,
                );
                assert_eq!(
                    result["error"], "path_changed",
                    "system input must remain snapshotted for {name}: {result}"
                );
            }
        }
    }

    #[test]
    fn captured_ignore_bytes_are_used_even_if_file_changes_before_parse() {
        for name in ["search", "glob"] {
            for filename in [".gitignore", ".ignore"] {
                let dir = tempfile::tempdir().unwrap();
                let root = dir.path();
                std::fs::write(root.join("private.txt"), "needle").unwrap();
                let target = root.join(filename);
                std::fs::write(&target, "private.txt\n").unwrap();
                let change = target.clone();
                AFTER_CAPTURE.with_borrow_mut(|hook| {
                    *hook = Some(Box::new(move |captured| {
                        if captured == filename {
                            std::fs::write(&change, "").unwrap();
                        }
                    }))
                });
                let mut restore = |relative: &Path| {
                    if relative == Path::new("") {
                        AFTER_CAPTURE.with_borrow_mut(|hook| *hook = None);
                        std::fs::write(&target, "private.txt\n").unwrap();
                    }
                };
                let result = execute_with_hooks(
                    root,
                    name,
                    &json!({"pattern":if name == "search" {"needle"} else {"*"}}),
                    &Limits::default(),
                    &CancellationToken::new(),
                    "",
                    || {},
                    &mut restore,
                );
                AFTER_CAPTURE.with_borrow_mut(|hook| *hook = None);
                let key = if name == "search" { "matches" } else { "paths" };
                assert_eq!(result[key], json!([]), "{name} {filename}: {result}");
            }
        }
    }

    #[test]
    fn external_input_changes_are_revalidated() {
        const CHILD: &str = "TURBO_RIG_INPUT_RACE";
        if std::env::var_os(CHILD).is_none() {
            for override_global in [false, true] {
                let dir = tempfile::tempdir().unwrap();
                let mut child = std::process::Command::new(std::env::current_exe().unwrap());
                child
                    .args([
                        "--exact",
                        "tools::search::tests::external_input_changes_are_revalidated",
                    ])
                    .env(CHILD, dir.path())
                    .env("HOME", dir.path().join("home"))
                    .env("XDG_CONFIG_HOME", dir.path().join("xdg"))
                    .env("GIT_CONFIG_SYSTEM", dir.path().join("system/config"))
                    .env_remove("GIT_CONFIG_NOSYSTEM");
                if override_global {
                    child.env("GIT_CONFIG_GLOBAL", dir.path().join("global/config"));
                } else {
                    child.env_remove("GIT_CONFIG_GLOBAL");
                }
                assert!(child.status().unwrap().success());
            }
            return;
        }
        let base = std::path::PathBuf::from(std::env::var_os(CHILD).unwrap());
        let mut inputs = vec!["system/config", "xdg/git/ignore", "root/.git/info/exclude"];
        if std::env::var_os("GIT_CONFIG_GLOBAL").is_some() {
            inputs.push("global/config");
        } else {
            inputs.extend(["xdg/git/config", "home/.gitconfig"]);
        }
        for name in ["search", "glob"] {
            for input in &inputs {
                for present in [false, true] {
                    let root = base.join("root");
                    std::fs::create_dir_all(root.join(".git")).unwrap();
                    std::fs::write(root.join("visible.txt"), "needle").unwrap();
                    let target = base.join(input);
                    if present {
                        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
                        std::fs::write(&target, "").unwrap();
                    }
                    let mut changed = false;
                    let mut hook = |relative: &Path| {
                        if relative == Path::new("") && !changed {
                            if present {
                                std::fs::rename(target.parent().unwrap(), base.join("old-parent"))
                                    .unwrap();
                            }
                            std::fs::create_dir_all(target.parent().unwrap()).unwrap();
                            std::fs::write(
                                &target,
                                if input.ends_with("config") {
                                    "[include]\n path = hidden\n"
                                } else {
                                    "visible.txt\n"
                                },
                            )
                            .unwrap();
                            changed = true;
                        }
                    };
                    let result = execute_with_hooks(
                        &root,
                        name,
                        &json!({"pattern":if name == "search" {"needle"} else {"*"}}),
                        &Limits::default(),
                        &CancellationToken::new(),
                        "",
                        || {},
                        &mut hook,
                    );
                    assert!(changed);
                    assert_eq!(
                        result["error"], "path_changed",
                        "{name} {input} present={present}: {result}"
                    );
                    std::fs::remove_dir_all(target.parent().unwrap()).unwrap();
                    if present {
                        std::fs::remove_dir_all(base.join("old-parent")).unwrap();
                    }
                }
            }
        }
    }

    #[test]
    fn missing_repository_inputs_are_revalidated() {
        for name in ["search", "glob"] {
            for input in ["config", "config.worktree", "info/exclude"] {
                let dir = tempfile::tempdir().unwrap();
                let root = dir.path();
                std::fs::create_dir_all(root.join(".git/info")).unwrap();
                std::fs::write(root.join("visible.txt"), "needle").unwrap();
                let mut created = false;
                let mut hook = |relative: &Path| {
                    if relative == Path::new("") && !created {
                        std::fs::write(root.join(".git").join(input), "new input\n").unwrap();
                        created = true;
                    }
                };
                let result = execute_with_hooks(
                    root,
                    name,
                    &json!({"pattern": if name == "search" { "needle" } else { "*" }}),
                    &Limits::default(),
                    &CancellationToken::new(),
                    "",
                    || {},
                    &mut hook,
                );
                assert!(created);
                assert_eq!(result["error"], "path_changed", "{name} {input}: {result}");
            }
        }
    }

    #[test]
    fn repository_created_in_ancestor_during_walk_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("root");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("visible.txt"), "needle").unwrap();
        for name in ["search", "glob"] {
            let mut changed = false;
            let mut hook = |relative: &Path| {
                if relative == Path::new("") && !changed {
                    std::fs::create_dir(dir.path().join(".git")).unwrap();
                    changed = true;
                }
            };
            let result = execute_with_hooks(
                &root,
                name,
                &json!({"pattern":if name == "search" {"needle"} else {"*"}}),
                &Limits::default(),
                &CancellationToken::new(),
                "",
                || {},
                &mut hook,
            );
            assert_eq!(result["error"], "path_changed", "{name}: {result}");
            std::fs::rename(
                dir.path().join(".git"),
                dir.path().join(format!(".old-{name}")),
            )
            .unwrap();
        }
    }

    #[test]
    fn ignore_file_changed_during_walk_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("visible.txt"), "needle").unwrap();
        for name in ["search", "glob"] {
            std::fs::write(root.join(".gitignore"), "nothing\n").unwrap();
            let mut changed = false;
            let mut hook = |relative: &Path| {
                if relative == Path::new("") && !changed {
                    std::fs::write(root.join(".gitignore"), "visible.txt\n").unwrap();
                    changed = true;
                }
            };
            let result = execute_with_hooks(
                root,
                name,
                &json!({"pattern":if name == "search" {"needle"} else {"*"}}),
                &Limits::default(),
                &CancellationToken::new(),
                "",
                || {},
                &mut hook,
            );
            assert_eq!(result["error"], "path_changed", "{name}: {result}");
        }
    }

    #[test]
    fn local_config_changed_during_walk_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join(".git")).unwrap();
        std::fs::write(root.join("visible.txt"), "needle").unwrap();
        for name in ["search", "glob"] {
            std::fs::write(root.join(".git/config"), "[core]\n bare = false\n").unwrap();
            let mut changed = false;
            let mut hook = |relative: &Path| {
                if relative == Path::new("") && !changed {
                    std::fs::write(root.join(".git/config"), "[include]\n path = hidden\n")
                        .unwrap();
                    changed = true;
                }
            };
            let result = execute_with_hooks(
                root,
                name,
                &json!({"pattern":if name == "search" {"needle"} else {"*"}}),
                &Limits::default(),
                &CancellationToken::new(),
                "",
                || {},
                &mut hook,
            );
            assert_eq!(result["error"], "path_changed", "{name}: {result}");
        }
    }

    #[test]
    fn nested_gitdir_sharing_common_directory_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let common = root.join(".git");
        let alternate = root.join(".alternate-git");
        let nested = root.join("nested");
        std::fs::create_dir(&common).unwrap();
        std::fs::create_dir(&alternate).unwrap();
        std::fs::create_dir(&nested).unwrap();
        std::fs::write(alternate.join("commondir"), common.to_str().unwrap()).unwrap();
        std::fs::write(
            alternate.join("config.worktree"),
            "[include]\n path = ignored\n",
        )
        .unwrap();
        std::fs::write(
            nested.join(".git"),
            format!("gitdir: {}\n", alternate.display()),
        )
        .unwrap();
        std::fs::write(nested.join("private.txt"), "needle").unwrap();
        for name in ["search", "glob"] {
            let result = execute(
                root,
                name,
                &json!({"pattern": if name == "search" {"needle"} else {"*"}}),
                &Limits::default(),
                &CancellationToken::new(),
                "",
            );
            assert_eq!(result["error"], "path_changed", "{name}: {result}");
        }
    }

    #[test]
    fn repository_metadata_changed_after_discovery_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join(".git")).unwrap();
        std::fs::write(root.join("visible.txt"), "needle").unwrap();
        for name in ["search", "glob"] {
            let replacement = root.join(".replacement");
            std::fs::create_dir(&replacement).unwrap();
            let result = execute_after_validation(
                root,
                name,
                &json!({"pattern": if name == "search" {"needle"} else {"*"}}),
                &Limits::default(),
                &CancellationToken::new(),
                "",
                || {
                    std::fs::rename(root.join(".git"), root.join(".original-git")).unwrap();
                    std::fs::rename(&replacement, root.join(".git")).unwrap();
                },
            );
            assert_eq!(result["error"], "path_changed", "{name}: {result}");
            std::fs::rename(root.join(".git"), root.join(format!(".unused-new-{name}"))).unwrap();
            std::fs::rename(root.join(".original-git"), root.join(".git")).unwrap();
        }
    }

    #[test]
    fn repository_metadata_replacement_fails_closed_for_both_tools() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join(".git")).unwrap();
        std::fs::write(
            root.join(".git/config"),
            "[core]\n repositoryformatversion = 0\n",
        )
        .unwrap();
        std::fs::write(root.join("visible.txt"), "needle").unwrap();
        std::fs::write(root.join(".gitignore"), "original-git/\n").unwrap();
        for name in ["search", "glob"] {
            let replacement = root.join("replacement");
            std::fs::create_dir(&replacement).unwrap();
            std::fs::write(
                replacement.join("config"),
                "[core]\n repositoryformatversion = 0\n",
            )
            .unwrap();
            let mut swapped = false;
            let mut hook = |relative: &Path| {
                if relative == Path::new("") && !swapped {
                    std::fs::rename(root.join(".git"), root.join("original-git")).unwrap();
                    std::fs::rename(&replacement, root.join(".git")).unwrap();
                    swapped = true;
                }
            };
            let result = execute_with_hooks(
                root,
                name,
                &json!({"pattern": if name == "search" {"needle"} else {"*"}}),
                &Limits::default(),
                &CancellationToken::new(),
                "",
                || {},
                &mut hook,
            );
            assert_eq!(result["error"], "path_changed", "{name}: {result}");
            std::fs::rename(root.join(".git"), &replacement).unwrap();
            std::fs::rename(root.join("original-git"), root.join(".git")).unwrap();
            std::fs::rename(replacement, root.join(format!(".unused-{name}"))).unwrap();
        }
    }

    #[test]
    fn search_does_not_read_replaced_root() {
        use std::sync::mpsc;
        use std::time::Duration;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("root");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("visible"), "needle original").unwrap();
        let replacement = dir.path().join("replacement");
        std::fs::create_dir(&replacement).unwrap();
        std::fs::write(replacement.join("visible"), "needle secret").unwrap();
        let (ready_tx, ready_rx) = mpsc::sync_channel(0);
        let (resume_tx, resume_rx) = mpsc::sync_channel(0);
        let worker_root = root.clone();
        let worker = std::thread::spawn(move || {
            execute_after_validation(
                &worker_root,
                "search",
                &json!({"pattern":"needle"}),
                &Limits::default(),
                &CancellationToken::new(),
                "",
                || {
                    ready_tx.send(()).unwrap();
                    resume_rx.recv_timeout(Duration::from_secs(5)).unwrap();
                },
            )
        });
        ready_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        std::fs::rename(&root, dir.path().join("moved")).unwrap();
        std::fs::rename(&replacement, &root).unwrap();
        resume_tx.send(()).unwrap();
        let result = worker.join().unwrap();
        assert_eq!(result["matches"][0]["text"], "needle original", "{result}");
        assert!(!result.to_string().contains("secret"), "{result}");
    }

    #[test]
    fn search_rejects_intermediate_replacement_after_enumeration() {
        use std::sync::mpsc;
        use std::time::Duration;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("root");
        let original = root.join("folder");
        let replacement = root.join("replacement");
        std::fs::create_dir_all(&original).unwrap();
        std::fs::create_dir(&replacement).unwrap();
        std::fs::write(original.join("visible"), "needle original").unwrap();
        std::fs::write(replacement.join("visible"), "needle secret").unwrap();
        let (ready_tx, ready_rx) = mpsc::sync_channel(0);
        let (resume_tx, resume_rx) = mpsc::sync_channel(0);
        let worker_root = root.clone();
        let worker = std::thread::spawn(move || {
            let mut hook = |relative: &Path| {
                if relative == Path::new("") {
                    ready_tx.send(()).unwrap();
                    resume_rx.recv_timeout(Duration::from_secs(5)).unwrap();
                }
            };
            execute_with_hooks(
                &worker_root,
                "search",
                &json!({"pattern":"needle"}),
                &Limits::default(),
                &CancellationToken::new(),
                "",
                || {},
                &mut hook,
            )
        });
        ready_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        std::fs::rename(&original, root.join("moved")).unwrap();
        std::fs::rename(&replacement, &original).unwrap();
        resume_tx.send(()).unwrap();
        let result = worker.join().unwrap();
        assert_eq!(result["error"], "path_changed", "{result}");
        assert!(!result.to_string().contains("secret"));
    }

    #[test]
    fn search_rejects_replaced_file_after_enumeration() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let target = root.join("visible");
        std::fs::write(&target, "needle original").unwrap();
        let replacement = root.join("replacement");
        std::fs::write(&replacement, "needle secret").unwrap();
        let mut swapped = false;
        let mut hook = |relative: &Path| {
            if relative == Path::new("") && !swapped {
                std::fs::rename(&target, root.join("moved")).unwrap();
                std::fs::rename(&replacement, &target).unwrap();
                swapped = true;
            }
        };
        let result = execute_with_hooks(
            root,
            "search",
            &json!({"pattern":"needle"}),
            &Limits::default(),
            &CancellationToken::new(),
            "",
            || {},
            &mut hook,
        );
        assert_eq!(result["error"], "path_changed", "{result}");
        assert!(!result.to_string().contains("secret"));
    }

    #[test]
    fn search_rejects_symlinked_ignore_file() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("root");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(dir.path().join("external"), "ignored\n").unwrap();
        symlink(dir.path().join("external"), root.join(".gitignore")).unwrap();
        std::fs::write(root.join("visible"), "needle").unwrap();
        let result = execute(
            &root,
            "search",
            &json!({"pattern":"needle"}),
            &Limits::default(),
            &CancellationToken::new(),
            "",
        );
        assert_eq!(result["error"], "path_changed", "{result}");
    }

    #[test]
    fn listing_rejects_retargeted_path_before_open() {
        let dir = tempfile::tempdir().unwrap();
        let approved = dir.path().join("approved");
        let outside = dir.path().join("outside");
        let link = dir.path().join("link");
        std::fs::create_dir(&approved).unwrap();
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("secret"), "").unwrap();
        symlink(&approved, &link).unwrap();
        let args = json!({"path":"link"});
        let limits = Limits::default();
        let preview = files::preview(dir.path(), "list_directory", &args, &limits).unwrap();
        std::fs::remove_file(&link).unwrap();
        symlink(&outside, &link).unwrap();
        let result = execute(
            dir.path(),
            "list_directory",
            &args,
            &limits,
            &CancellationToken::new(),
            &preview,
        );
        assert_eq!(result["error"], "path_changed");
    }

    #[test]
    fn listing_does_not_follow_replaced_directory_after_validation() {
        let dir = tempfile::tempdir().unwrap();
        let approved = dir.path().join("approved");
        let outside = dir.path().join("outside");
        std::fs::create_dir(&approved).unwrap();
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(approved.join("allowed"), "").unwrap();
        std::fs::write(outside.join("secret"), "").unwrap();
        let args = json!({"path":"approved"});
        let limits = Limits::default();
        let approved_preview =
            files::preview(dir.path(), "list_directory", &args, &limits).unwrap();
        let result = execute_after_validation(
            dir.path(),
            "list_directory",
            &args,
            &limits,
            &CancellationToken::new(),
            &approved_preview,
            || {
                std::fs::rename(&approved, dir.path().join("moved")).unwrap();
                symlink(&outside, &approved).unwrap();
            },
        );
        assert_eq!(result["entries"], json!(["allowed"]), "{result}");
    }
}
