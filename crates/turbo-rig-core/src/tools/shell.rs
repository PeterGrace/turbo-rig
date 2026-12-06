use std::{
    collections::BTreeMap,
    io::{self, Read},
    os::{fd::AsFd, unix::process::CommandExt},
    path::Path,
    process::{Command, Stdio},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

use rustix::{
    fs::{OFlags, fcntl_getfl, fcntl_setfl},
    process::{
        Pid, Signal, WaitId, WaitIdOptions, kill_process_group, test_kill_process_group, waitid,
    },
};
use serde_json::{Value, json};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use super::sanitize::OutputSanitizer;
use crate::{CallId, Limits, approval::ToolOutcome};

const TICK: Duration = Duration::from_millis(10);
const MAX_GRACE: Duration = Duration::from_millis(500);
const REAP_GRACE: Duration = Duration::from_millis(500);

/// Bounded sanitized incremental shell output. Updates may be dropped under backpressure;
/// the terminal result remains available through the gate or owned result store.
#[derive(Clone, Debug)]
pub struct OutputChunk {
    /// Originating call.
    pub id: CallId,
    /// True for standard error, false for standard output.
    pub stderr: bool,
    /// Sanitized visible text.
    pub text: String,
}

#[derive(Default)]
pub(super) struct Workers {
    pending: Mutex<BTreeMap<CallId, Pending>>,
    notify: Notify,
    events: Mutex<Option<tokio::sync::mpsc::Sender<OutputChunk>>>,
}

struct Pending {
    value: Option<Value>,
    thread: Option<thread::JoinHandle<()>>,
    thread_finished: bool,
    task: Option<tokio::task::JoinHandle<()>>,
    expects_thread: bool,
    discard: bool,
}

impl Workers {
    fn lock_pending(&self) -> std::sync::MutexGuard<'_, BTreeMap<CallId, Pending>> {
        self.pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn reap_finished(pending: &mut BTreeMap<CallId, Pending>) {
        pending.retain(|_, entry| {
            if !entry.expects_thread
                && entry.thread.is_none()
                && entry.task.is_none()
                && (entry.value.is_some() || entry.discard)
            {
                entry.thread_finished = true;
            }
            if entry
                .task
                .as_ref()
                .is_some_and(tokio::task::JoinHandle::is_finished)
            {
                entry.task.take();
                if entry.value.is_none() && !entry.discard {
                    entry.value = Some(json!({"error":"worker_panicked"}));
                }
                entry.thread_finished = true;
            }
            if entry
                .thread
                .as_ref()
                .is_some_and(thread::JoinHandle::is_finished)
            {
                if let Some(handle) = entry.thread.take()
                    && handle.join().is_err()
                {
                    entry.discard = false;
                    entry.value = Some(json!({"status":"worker_panicked"}));
                }
                entry.thread_finished = true;
            }
            !(entry.discard && entry.thread_finished)
        });
    }

    pub(super) fn expect_thread(&self, id: &CallId) {
        if let Some(entry) = self.lock_pending().get_mut(id) {
            entry.expects_thread = true;
            entry.thread_finished = false;
        }
    }

    fn no_thread(&self, id: &CallId) {
        if let Some(entry) = self.lock_pending().get_mut(id) {
            entry.expects_thread = false;
        }
        self.notify.notify_waiters();
    }

    fn track(&self, id: &CallId, handle: thread::JoinHandle<()>) {
        if let Some(entry) = self.lock_pending().get_mut(id) {
            entry.thread = Some(handle);
        }
        self.notify.notify_waiters();
    }

    fn discard(&self, id: &CallId) {
        let mut pending = self.lock_pending();
        if let Some(entry) = pending.get_mut(id) {
            entry.discard = true;
        }
        Self::reap_finished(&mut pending);
    }

    pub(super) fn track_task(&self, id: &CallId, task: tokio::task::JoinHandle<()>) {
        if let Some(entry) = self.lock_pending().get_mut(id) {
            entry.task = Some(task);
        }
        self.notify.notify_waiters();
    }

    pub(super) fn set_events(&self, events: tokio::sync::mpsc::Sender<OutputChunk>) {
        if let Ok(mut slot) = self.events.lock() {
            *slot = Some(events);
        }
    }
    pub(super) fn reserve(&self, id: CallId, capacity: usize) -> bool {
        let mut pending = self.lock_pending();
        Self::reap_finished(&mut pending);
        if pending.len() >= capacity || pending.contains_key(&id) {
            false
        } else {
            pending.insert(
                id,
                Pending {
                    value: None,
                    thread: None,
                    thread_finished: false,
                    task: None,
                    expects_thread: false,
                    discard: false,
                },
            );
            true
        }
    }

    pub(super) fn finish(&self, id: &CallId, value: Value) {
        if let Some(slot) = self.lock_pending().get_mut(id) {
            slot.value = Some(value);
        }
        self.notify.notify_waiters();
    }

    pub(super) fn take(&self, id: &CallId) -> Option<Value> {
        let mut pending = self.lock_pending();
        Self::reap_finished(&mut pending);
        let entry = pending.get_mut(id)?;
        let value = entry.value.take()?;
        entry.discard = true;
        if entry.thread_finished {
            pending.remove(id);
        }
        Some(value)
    }

    pub(super) async fn drain(&self, timeout: Duration) -> bool {
        tokio::time::timeout(timeout, async {
            loop {
                let notified = self.notify.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                let finished = {
                    let mut pending = self.lock_pending();
                    Self::reap_finished(&mut pending);
                    pending.values().all(|entry| entry.thread_finished)
                };
                if finished {
                    break;
                }
                tokio::select! {
                    () = &mut notified => {},
                    () = tokio::time::sleep(TICK) => {},
                }
            }
        })
        .await
        .is_ok()
    }
}

struct CompletionGuard {
    workers: Arc<Workers>,
    id: CallId,
    completed: bool,
    reservation: bool,
}

impl CompletionGuard {
    fn finish(&mut self, value: Value) {
        self.workers.finish(&self.id, value);
        self.completed = true;
    }
}

impl Drop for CompletionGuard {
    fn drop(&mut self) {
        if !self.completed {
            let mut pending = self.workers.lock_pending();
            if let Some(entry) = pending.get_mut(&self.id) {
                if self.reservation && entry.thread.is_none() {
                    entry.expects_thread = false;
                }
                entry.value = Some(json!({"status":"worker_panicked"}));
            }
            drop(pending);
            self.workers.notify.notify_waiters();
        }
    }
}

struct CancelOnDrop(CancellationToken);
impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

pub(super) async fn execute(
    workers: Arc<Workers>,
    id: CallId,
    command: String,
    cwd: &Path,
    timeout: Duration,
    limits: Limits,
    cancel: CancellationToken,
) -> ToolOutcome {
    if cancel.is_cancelled() {
        return ToolOutcome::Cancelled;
    }
    if !workers.reserve(id.clone(), limits.tool_calls_per_turn) {
        return ToolOutcome::Error;
    }
    let mut reservation = CompletionGuard {
        workers: workers.clone(),
        id: id.clone(),
        completed: false,
        reservation: true,
    };
    if cancel.is_cancelled() {
        reservation.finish(json!({"status":"cancelled"}));
        return ToolOutcome::Cancelled;
    }
    let worker_cancel = cancel.child_token();
    let guard = CancelOnDrop(worker_cancel.clone());
    let (tx, rx) = tokio::sync::oneshot::channel();
    let worker = workers.clone();
    let cwd = cwd.to_path_buf();
    let worker_id = id.clone();
    workers.expect_thread(&id);
    let started = thread::Builder::new()
        .name("turbo-rig-shell".into())
        .spawn(move || {
            let mut completion = CompletionGuard {
                workers: worker.clone(),
                id: worker_id.clone(),
                completed: false,
                reservation: false,
            };
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let events = worker.events.lock().ok().and_then(|e| e.clone());
                let result = run(
                    &command,
                    &cwd,
                    timeout,
                    &limits,
                    &worker_cancel,
                    events,
                    worker_id.clone(),
                );
                let value = result.value();
                let outcome = result.outcome(value.clone());
                completion.finish(value);
                outcome
            }))
            .unwrap_or(ToolOutcome::Uncertain);
            drop(completion);
            let _ = tx.send(outcome);
        });
    match started {
        Ok(handle) => {
            workers.track(&id, handle);
            reservation.completed = true;
        }
        Err(_) => {
            workers.no_thread(&id);
            reservation.finish(json!({"status":"worker_start_failed"}));
            return ToolOutcome::Error;
        }
    }
    let result = rx.await;
    drop(guard);
    if matches!(result, Ok(ToolOutcome::Success(_))) {
        workers.discard(&id);
    }
    result.unwrap_or(ToolOutcome::Uncertain)
}

#[derive(Clone, Copy)]
enum Status {
    Exited,
    Cancelled,
    TimedOut,
    SpawnFailed,
    IoFailed,
    WaitFailed,
    CleanupUncertain,
}
impl Status {
    fn as_str(self) -> &'static str {
        match self {
            Self::Exited => "exited",
            Self::Cancelled => "cancelled",
            Self::TimedOut => "timed_out",
            Self::SpawnFailed => "spawn_failed",
            Self::IoFailed => "io_failed",
            Self::WaitFailed => "wait_failed",
            Self::CleanupUncertain => "cleanup_uncertain",
        }
    }
}
struct ShellResult {
    status: Status,
    exit_code: Option<i32>,
    stdout: Capture,
    stderr: Capture,
    output_limit: usize,
}
impl ShellResult {
    fn value(&self) -> Value {
        let mut stdout = self.stdout.output.clone();
        let mut stderr = self.stderr.output.clone();
        let mut stdout_truncated = self.stdout.truncated;
        let mut stderr_truncated = self.stderr.truncated;
        let value = json!({"status":self.status.as_str(), "exit_code":self.exit_code,
            "stdout":stdout, "stderr":stderr,
            "stdout_truncated":stdout_truncated, "stderr_truncated":stderr_truncated});
        let length = serde_json::to_vec(&value).map_or(usize::MAX, |bytes| bytes.len());
        let mut excess = length.saturating_sub(self.output_limit);
        while excess > 0 {
            let removed = if stdout.len() >= stderr.len() && !stdout.is_empty() {
                stdout_truncated = true;
                stdout.pop()
            } else if !stderr.is_empty() {
                stderr_truncated = true;
                stderr.pop()
            } else {
                break;
            };
            if let Some(character) = removed {
                // `true` is one byte shorter than `false`, so ignoring that
                // change can only trim more than necessary.
                let encoded = match character {
                    '"' | '\\' | '\n' | '\r' | '\t' | '\u{08}' | '\u{0c}' => 2,
                    '\u{00}'..='\u{1f}' => 6,
                    _ => character.len_utf8(),
                };
                excess = excess.saturating_sub(encoded);
            }
        }
        let value = json!({"status":self.status.as_str(), "exit_code":self.exit_code,
            "stdout":stdout, "stderr":stderr,
            "stdout_truncated":stdout_truncated, "stderr_truncated":stderr_truncated});
        if serde_json::to_vec(&value).is_ok_and(|v| v.len() <= self.output_limit) {
            value
        } else {
            super::files::bounded(json!({"error":"output_too_large"}), self.output_limit)
        }
    }
    fn outcome(&self, value: Value) -> ToolOutcome {
        match self.status {
            Status::Exited => ToolOutcome::Success(value),
            Status::Cancelled => ToolOutcome::Cancelled,
            Status::TimedOut => ToolOutcome::TimedOut,
            Status::CleanupUncertain => ToolOutcome::Uncertain,
            Status::SpawnFailed | Status::IoFailed | Status::WaitFailed => ToolOutcome::Error,
        }
    }
}

struct OutputBudget {
    raw_remaining: usize,
    visible_remaining: usize,
}

struct Capture {
    sanitizer: OutputSanitizer,
    output: String,
    budget: Arc<Mutex<OutputBudget>>,
    truncated: bool,
    reads: u64,
    events: Option<tokio::sync::mpsc::Sender<OutputChunk>>,
    id: CallId,
    stderr: bool,
}
impl Capture {
    fn new(
        budget: Arc<Mutex<OutputBudget>>,
        events: Option<tokio::sync::mpsc::Sender<OutputChunk>>,
        id: CallId,
        stderr: bool,
    ) -> Self {
        Self {
            sanitizer: OutputSanitizer::default(),
            output: String::new(),
            budget,
            truncated: false,
            reads: 0,
            events,
            id,
            stderr,
        }
    }
    fn append(&mut self, text: &str) {
        let mut budget = self
            .budget
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut end = text.len().min(budget.visible_remaining);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        budget.visible_remaining -= end;
        drop(budget);
        self.output.push_str(&text[..end]);
        if end > 0
            && let Some(events) = &self.events
        {
            let _ = events.try_send(OutputChunk {
                id: self.id.clone(),
                stderr: self.stderr,
                text: text[..end].to_owned(),
            });
        }
        self.truncated |= end < text.len();
    }
    fn read(&mut self, pipe: &mut impl Read) -> io::Result<bool> {
        let mut buf = [0; 8192];
        // One bounded read per iteration prevents a busy writer starving deadlines.
        match pipe.read(&mut buf) {
            Ok(0) => Ok(false),
            Ok(n) => {
                self.reads = self.reads.saturating_add(1);
                let take = {
                    let mut budget = self
                        .budget
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    let take = n.min(budget.raw_remaining);
                    budget.raw_remaining -= take;
                    take
                };
                self.truncated |= take < n;
                let text = self.sanitizer.push(&buf[..take]);
                self.append(&text);
                Ok(true)
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) =>
            {
                Ok(true)
            }
            Err(e) => Err(e),
        }
    }
    fn finish(&mut self) {
        let text = self.sanitizer.finish();
        self.append(&text);
    }
}

fn nonblocking(fd: &impl AsFd) -> rustix::io::Result<()> {
    fcntl_setfl(fd, fcntl_getfl(fd)? | OFlags::NONBLOCK)
}

// Kernel group existence is namespace-aware. An unreaped leader keeps the
// group visible, so confirmation is intentionally conservative after reaping.
fn group_quiescent(pid: Pid) -> bool {
    matches!(test_kill_process_group(pid), Err(rustix::io::Errno::SRCH))
}

fn signalled(pid: Pid, signal: Signal) -> bool {
    match kill_process_group(pid, signal) {
        Ok(()) | Err(rustix::io::Errno::SRCH) => true,
        Err(_) => false,
    }
}

fn wait_for_owned_leader(
    timeout: Duration,
    mut check: impl FnMut() -> rustix::io::Result<bool>,
) -> bool {
    let started = Instant::now();
    loop {
        match check() {
            Ok(_) => return true,
            Err(rustix::io::Errno::CHILD) => return false,
            Err(_) if started.elapsed() >= timeout => return false,
            Err(_) => thread::park_timeout(TICK.min(timeout.saturating_sub(started.elapsed()))),
        }
    }
}

fn exited(pid: Pid) -> rustix::io::Result<bool> {
    waitid(
        WaitId::Pid(pid),
        WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT,
    )
    .map(|status| status.is_some())
}

#[cfg(test)]
type OwnershipProbe = Box<dyn FnMut(Pid, bool) -> rustix::io::Result<bool>>;

#[cfg(test)]
thread_local! {
    static OWNERSHIP_PROBE: std::cell::RefCell<Option<OwnershipProbe>> = const { std::cell::RefCell::new(None) };
}

fn confirm_leader(pid: Pid, before_kill: bool) -> bool {
    wait_for_owned_leader(REAP_GRACE, || {
        #[cfg(test)]
        if let Some(result) =
            OWNERSHIP_PROBE.with_borrow_mut(|hook| hook.as_mut().map(|hook| hook(pid, before_kill)))
        {
            return result;
        }
        let _ = before_kill;
        exited(pid)
    })
}

fn run(
    command: &str,
    cwd: &Path,
    timeout: Duration,
    limits: &Limits,
    cancel: &CancellationToken,
    events: Option<tokio::sync::mpsc::Sender<OutputChunk>>,
    id: CallId,
) -> ShellResult {
    run_after_validation(command, cwd, timeout, limits, cancel, (events, id), || {})
}

fn run_after_validation(
    command: &str,
    cwd: &Path,
    timeout: Duration,
    limits: &Limits,
    cancel: &CancellationToken,
    output: (Option<tokio::sync::mpsc::Sender<OutputChunk>>, CallId),
    after_validation: impl FnOnce(),
) -> ShellResult {
    let (events, id) = output;
    let budget = Arc::new(Mutex::new(OutputBudget {
        raw_remaining: limits.tool_output_bytes,
        visible_remaining: limits.tool_output_bytes,
    }));
    let mut result = ShellResult {
        status: Status::Cancelled,
        exit_code: None,
        output_limit: limits.tool_output_bytes,
        stdout: Capture::new(budget.clone(), events.clone(), id.clone(), false),
        stderr: Capture::new(budget, events, id, true),
    };
    if cancel.is_cancelled() {
        return result;
    }
    let Ok(bound) = super::BoundDirectory::open(cwd) else {
        result.status = Status::SpawnFailed;
        return result;
    };
    let started = Instant::now();
    after_validation();
    if cancel.is_cancelled() {
        return result;
    }
    // The descriptor stays open until spawn returns; CLOEXEC closes it after child chdir.
    let mut child = match Command::new("/bin/sh")
        .arg("-c")
        .arg(command)
        .current_dir(bound.path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
    {
        Ok(child) => child,
        Err(_) => {
            result.status = Status::SpawnFailed;
            return result;
        }
    };
    let Some(pid) = i32::try_from(child.id()).ok().and_then(Pid::from_raw) else {
        result.status = Status::CleanupUncertain;
        return result;
    };
    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();
    let pipes_ready = stdout.as_ref().is_some_and(|p| nonblocking(p).is_ok())
        && stderr.as_ref().is_some_and(|p| nonblocking(p).is_ok());
    if !pipes_ready {
        result.status = Status::IoFailed;
    } else {
        loop {
            if cancel.is_cancelled() {
                result.status = Status::Cancelled;
                break;
            }
            if started.elapsed() >= timeout {
                result.status = Status::TimedOut;
                break;
            }
            match exited(pid) {
                Ok(true) => {
                    result.status = Status::Exited;
                    break;
                }
                Err(_) => {
                    result.status = Status::WaitFailed;
                    break;
                }
                Ok(false) => {}
            }
            if !read_pipes(&mut stdout, &mut stderr, &mut result) {
                result.status = Status::IoFailed;
                break;
            }
            thread::park_timeout(TICK);
        }
    }
    // Only signal after waitid confirms that the leader is still our unreaped child.
    if !confirm_leader(pid, false) {
        result.status = Status::CleanupUncertain;
        result.stdout.truncated |= stdout.is_some();
        result.stderr.truncated |= stderr.is_some();
        result.stdout.finish();
        result.stderr.finish();
        return result;
    }
    // The leader remains unreaped through both signals, reserving its PID and PGID.
    let mut cleanup_ok = signalled(pid, Signal::TERM);
    if pipes_ready {
        for _ in 0..64 {
            let before = (result.stdout.reads, result.stderr.reads);
            if !read_pipes(&mut stdout, &mut stderr, &mut result) {
                cleanup_ok = false;
                break;
            }
            if (result.stdout.reads, result.stderr.reads) == before {
                break;
            }
        }
    }
    let grace = Instant::now();
    while grace.elapsed() < limits.shutdown_grace.min(MAX_GRACE) {
        if pipes_ready && !read_pipes(&mut stdout, &mut stderr, &mut result) {
            cleanup_ok = false;
        }
        thread::park_timeout(
            TICK.min(
                limits
                    .shutdown_grace
                    .min(MAX_GRACE)
                    .saturating_sub(grace.elapsed()),
            ),
        );
    }
    cleanup_ok &= confirm_leader(pid, true) && signalled(pid, Signal::KILL);
    let reap_start = Instant::now();
    loop {
        if pipes_ready && !read_pipes(&mut stdout, &mut stderr, &mut result) {
            cleanup_ok = false;
        }
        match exited(pid) {
            Ok(true) => {
                match child.try_wait() {
                    Ok(Some(status)) => result.exit_code = status.code(),
                    Ok(None) | Err(_) => cleanup_ok = false,
                }
                break;
            }
            Err(_) => {
                cleanup_ok = false;
                break;
            }
            Ok(false) if reap_start.elapsed() >= REAP_GRACE => {
                cleanup_ok = false;
                break;
            }
            Ok(false) => thread::park_timeout(TICK),
        }
    }
    if pipes_ready {
        for _ in 0..(limits.tool_output_bytes / 8192)
            .saturating_add(2)
            .min(1024)
        {
            let previous = (result.stdout.reads, result.stderr.reads);
            if !read_pipes(&mut stdout, &mut stderr, &mut result) {
                cleanup_ok = false;
                break;
            }
            if previous == (result.stdout.reads, result.stderr.reads) {
                break;
            }
        }
    }
    // A post-reap probe cannot signal a reused group. If a group is still
    // visible, including zombies or reuse, do not claim confirmed cleanup.
    cleanup_ok &= group_quiescent(pid);
    if !cleanup_ok {
        result.status = Status::CleanupUncertain;
    }
    if stdout.is_some() {
        result.stdout.truncated = true;
    }
    if stderr.is_some() {
        result.stderr.truncated = true;
    }
    result.stdout.finish();
    result.stderr.finish();
    result
}

fn read_pipes(
    stdout: &mut Option<impl Read>,
    stderr: &mut Option<impl Read>,
    result: &mut ShellResult,
) -> bool {
    fn one(pipe: &mut Option<impl Read>, capture: &mut Capture) -> bool {
        match pipe.as_mut().map(|pipe| capture.read(pipe)) {
            Some(Ok(false)) => {
                *pipe = None;
                true
            }
            Some(Err(_)) => {
                *pipe = None;
                false
            }
            _ => true,
        }
    }
    let out_ok = one(stdout, &mut result.stdout);
    let err_ok = one(stderr, &mut result.stderr);
    out_ok && err_ok
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[tokio::test]
    async fn drain_waits_for_thread_exit_after_result_publication() {
        let workers = Arc::new(Workers::default());
        let id = CallId("held-worker".into());
        assert!(workers.reserve(id.clone(), 1));
        workers.expect_thread(&id);
        let (published_tx, published_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let worker = workers.clone();
        let worker_id = id.clone();
        let handle = thread::spawn(move || {
            worker.finish(&worker_id, json!({"status":"done"}));
            published_tx.send(()).unwrap();
            release_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        });
        workers.track(&id, handle);
        published_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(workers.take(&id).unwrap()["status"], "done");
        let drained = workers.drain(Duration::from_millis(30)).await;
        release_tx.send(()).unwrap();
        assert!(!drained, "published result is not thread completion");
        assert!(workers.drain(Duration::from_secs(2)).await);
    }

    #[tokio::test]
    async fn panic_records_result_and_releases_worker_reservation() {
        let workers = Arc::new(Workers::default());
        let id = CallId("panic".into());
        assert!(workers.reserve(id.clone(), 1));
        workers.expect_thread(&id);
        let worker = workers.clone();
        let worker_id = id.clone();
        let handle = thread::spawn(move || {
            let _completion = CompletionGuard {
                workers: worker,
                id: worker_id,
                completed: false,
                reservation: false,
            };
            panic!("injected worker failure");
        });
        workers.track(&id, handle);
        assert!(workers.drain(Duration::from_secs(2)).await);
        assert!(!workers.reserve(CallId("blocked".into()), 1));
        assert_eq!(workers.take(&id).unwrap()["status"], "worker_panicked");
        assert!(workers.reserve(CallId("next".into()), 1));
    }

    #[tokio::test]
    async fn reservation_panic_before_spawn_remains_recoverable() {
        let workers = Arc::new(Workers::default());
        let id = CallId("reservation-panic".into());
        assert!(workers.reserve(id.clone(), 1));
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _reservation = CompletionGuard {
                workers: workers.clone(),
                id: id.clone(),
                completed: false,
                reservation: true,
            };
            workers.expect_thread(&id);
            panic!("injected reservation failure");
        }));
        assert!(result.is_err());
        assert!(workers.drain(Duration::from_secs(1)).await);
        assert_eq!(workers.take(&id).unwrap()["status"], "worker_panicked");
    }

    #[test]
    fn structural_result_fits_minimum_limit_for_all_statuses() {
        let budget = Arc::new(Mutex::new(OutputBudget {
            raw_remaining: 128,
            visible_remaining: 128,
        }));
        for status in [
            Status::Exited,
            Status::Cancelled,
            Status::TimedOut,
            Status::SpawnFailed,
            Status::IoFailed,
            Status::WaitFailed,
            Status::CleanupUncertain,
        ] {
            let mut result = ShellResult {
                status,
                exit_code: Some(i32::MIN),
                stdout: Capture::new(budget.clone(), None, CallId("out".into()), false),
                stderr: Capture::new(budget.clone(), None, CallId("err".into()), true),
                output_limit: 128,
            };
            result.stdout.output = "\\\"\n\\\"".repeat(100);
            result.stderr.output = "\u{fffd}".repeat(100);
            let value = result.value();
            assert_eq!(value["status"], status.as_str());
            assert_eq!(value["exit_code"], i32::MIN);
            assert!(value["stdout"].is_string() && value["stderr"].is_string());
            assert!(
                value["stdout_truncated"].is_boolean() && value["stderr_truncated"].is_boolean()
            );
            assert!(serde_json::to_vec(&value).unwrap().len() <= 128);
        }
    }

    #[test]
    fn failed_directory_open_retains_structured_status() {
        let result = run(
            "printf unexpected",
            Path::new("/path/that/does/not/exist"),
            Duration::from_secs(1),
            &Limits {
                tool_output_bytes: 128,
                ..Limits::default()
            },
            &CancellationToken::new(),
            None,
            CallId("failed-open".into()),
        );
        assert!(matches!(result.outcome(result.value()), ToolOutcome::Error));
        let value = result.value();
        assert_eq!(value["status"], "spawn_failed");
        assert!(serde_json::to_vec(&value).unwrap().len() <= 128);
    }

    #[test]
    fn ownership_confirmation_retries_transient_wait_failures_and_rejects_lost_child() {
        let mut attempts = 0;
        assert!(wait_for_owned_leader(Duration::from_secs(1), || {
            attempts += 1;
            if attempts == 1 {
                Err(rustix::io::Errno::INTR)
            } else {
                Ok(false)
            }
        }));
        assert_eq!(attempts, 2);
        assert!(!wait_for_owned_leader(Duration::from_secs(1), || Err(
            rustix::io::Errno::CHILD
        )));
        assert!(!wait_for_owned_leader(Duration::ZERO, || Err(
            rustix::io::Errno::IO
        )));
    }

    #[tokio::test]
    async fn persistent_ownership_errors_retain_uncertainty_and_do_not_signal_unrelated() {
        const CHILD: &str = "TURBO_RIG_OWNERSHIP_ERRORS";
        if std::env::var_os(CHILD).is_none() {
            let status = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "tools::shell::tests::persistent_ownership_errors_retain_uncertainty_and_do_not_signal_unrelated"])
                .env(CHILD, "1").status().unwrap();
            assert!(status.success());
            return;
        }
        rustix::process::set_child_subreaper(Some(rustix::process::getpid())).unwrap();
        struct Fixture {
            leader: Arc<Mutex<Option<Pid>>>,
            descendant: Arc<Mutex<Option<Pid>>>,
            unrelated: std::process::Child,
        }
        impl Drop for Fixture {
            fn drop(&mut self) {
                let leader = *self.leader.lock().unwrap();
                if let Some(pid) = leader
                    && exited(pid).is_ok()
                {
                    let _ = kill_process_group(pid, Signal::KILL);
                }
                let _ = self.unrelated.kill();
                let unrelated = Pid::from_raw(i32::try_from(self.unrelated.id()).unwrap());
                for pid in [leader, *self.descendant.lock().unwrap(), unrelated]
                    .into_iter()
                    .flatten()
                {
                    let deadline = Instant::now() + Duration::from_secs(3);
                    loop {
                        match rustix::process::waitpid(
                            Some(pid),
                            rustix::process::WaitOptions::NOHANG,
                        ) {
                            Ok(Some(_)) | Err(rustix::io::Errno::CHILD) => break,
                            _ if Instant::now() < deadline => thread::park_timeout(TICK),
                            result => panic!("fixture reap failed: {result:?}"),
                        }
                    }
                }
            }
        }
        for fail_before_kill in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let fixture = Fixture {
                leader: Arc::new(Mutex::new(None)),
                descendant: Arc::new(Mutex::new(None)),
                unrelated: Command::new("sleep")
                    .arg("30")
                    .process_group(0)
                    .spawn()
                    .unwrap(),
            };
            let leader = fixture.leader.clone();
            let descendant = fixture.descendant.clone();
            let ready = dir.path().join("owned");
            let cwd = dir.path().to_path_buf();
            let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let probes = attempts.clone();
            let workers = Arc::new(Workers::default());
            let id = CallId(format!("ownership-{fail_before_kill}"));
            assert!(workers.reserve(id.clone(), 1));
            workers.expect_thread(&id);
            let worker = workers.clone();
            let worker_id = id.clone();
            let handle = thread::spawn(move || {
                OWNERSHIP_PROBE.with_borrow_mut(|hook| {
                    *hook = Some(Box::new(move |pid, before_kill| {
                        *leader.lock().unwrap() = Some(pid);
                        let deadline = Instant::now() + Duration::from_secs(3);
                        while !ready.exists() && Instant::now() < deadline {
                            thread::park_timeout(TICK);
                        }
                        let text = std::fs::read_to_string(&ready).unwrap();
                        let ids: Vec<i32> = text
                            .split_whitespace()
                            .map(|v| v.parse().unwrap())
                            .collect();
                        *descendant.lock().unwrap() = Pid::from_raw(ids[0]);
                        if before_kill == fail_before_kill {
                            probes.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            Err(rustix::io::Errno::IO)
                        } else {
                            exited(pid)
                        }
                    }))
                });
                let mut completion = CompletionGuard {
                    workers: worker,
                    id: worker_id.clone(),
                    completed: false,
                    reservation: false,
                };
                let result = run_after_validation(
                    "trap '' TERM; sleep 30 & printf '%s\\n' $! > owned; printf captured; wait",
                    &cwd,
                    Duration::from_millis(150),
                    &Limits {
                        shutdown_grace: Duration::from_millis(20),
                        ..Limits::default()
                    },
                    &CancellationToken::new(),
                    (None, worker_id),
                    || {},
                );
                OWNERSHIP_PROBE.with_borrow_mut(|hook| *hook = None);
                let value = result.value();
                let outcome = result.outcome(value.clone());
                completion.finish(value);
                assert!(matches!(outcome, ToolOutcome::Uncertain));
            });
            workers.track(&id, handle);
            assert!(workers.drain(Duration::from_secs(8)).await);
            let value = workers.take(&id).unwrap();
            assert_eq!(value["status"], "cleanup_uncertain", "{value}");
            assert_eq!(value["stdout"], "captured");
            assert_eq!(
                value["stdout_truncated"], true,
                "unclosed pipe must not claim complete output"
            );
            assert!(attempts.load(std::sync::atomic::Ordering::Relaxed) > 1);
            for pid in [
                *fixture.leader.lock().unwrap(),
                *fixture.descendant.lock().unwrap(),
                Pid::from_raw(i32::try_from(fixture.unrelated.id()).unwrap()),
            ]
            .into_iter()
            .flatten()
            {
                let stat = std::fs::read_to_string(format!("/proc/{}/stat", pid.as_raw_nonzero()))
                    .unwrap();
                let state = stat
                    .rsplit_once(')')
                    .unwrap()
                    .1
                    .trim_start()
                    .chars()
                    .next()
                    .unwrap();
                assert!(
                    !matches!(state, 'Z' | 'X'),
                    "expected surviving fixture process: {stat}"
                );
            }
            drop(fixture);
            assert!(workers.drain(Duration::from_millis(50)).await);
            assert!(workers.take(&id).is_none());
        }
    }

    #[test]
    fn group_cleanup_requires_observed_termination() {
        if std::env::var_os("TURBO_RIG_CLEANUP_FIXTURE").is_none() {
            let status = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "tools::shell::tests::group_cleanup_requires_observed_termination",
                ])
                .env("TURBO_RIG_CLEANUP_FIXTURE", "1")
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }
        let child = Command::new("/bin/sh")
            .args(["-c", "exec sleep 30"])
            .current_dir("/")
            .process_group(0)
            .spawn()
            .unwrap();
        struct Cleanup(std::process::Child);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let mut child = Cleanup(child);
        let pid = Pid::from_raw(i32::try_from(child.0.id()).unwrap()).unwrap();
        assert!(
            !group_quiescent(pid),
            "successful signalling does not prove termination"
        );
        kill_process_group(pid, Signal::KILL).unwrap();
        child.0.wait().unwrap();
        assert!(group_quiescent(pid));
    }

    #[test]
    fn shell_rejects_replaced_directory_before_open() {
        let dir = tempfile::tempdir().unwrap();
        let approved = dir.path().join("approved");
        let outside = dir.path().join("outside");
        std::fs::create_dir(&approved).unwrap();
        std::fs::create_dir(&outside).unwrap();
        std::fs::rename(&approved, dir.path().join("moved")).unwrap();
        symlink(&outside, &approved).unwrap();
        let result = run(
            "printf secret",
            &approved,
            Duration::from_secs(5),
            &Limits::default(),
            &CancellationToken::new(),
            None,
            CallId("directory-swap-before-open".into()),
        );
        assert!(matches!(result.status, Status::SpawnFailed));
        assert!(result.stdout.output.is_empty());
    }

    #[test]
    fn shell_does_not_enter_replaced_directory_after_validation() {
        let dir = tempfile::tempdir().unwrap();
        let approved = dir.path().join("approved");
        let outside = dir.path().join("outside");
        std::fs::create_dir(&approved).unwrap();
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(approved.join("marker"), "allowed").unwrap();
        std::fs::write(outside.join("marker"), "secret").unwrap();
        let result = run_after_validation(
            "cat marker",
            &approved,
            Duration::from_secs(5),
            &Limits::default(),
            &CancellationToken::new(),
            (None, CallId("directory-swap".into())),
            || {
                std::fs::rename(&approved, dir.path().join("moved")).unwrap();
                symlink(&outside, &approved).unwrap();
            },
        );
        assert_eq!(result.value()["stdout"], "allowed");
    }
}
