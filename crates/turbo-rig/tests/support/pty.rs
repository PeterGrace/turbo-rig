//! The real `turbo-rig` executable on a pseudo-terminal, with a bounded reader and no
//! unsafe code. The child is started with `setsid -w -c`, so the pty is its controlling
//! terminal (resize signals, hang-up on close). Owned children are always reaped.
#![allow(dead_code)]

use std::{
    fs::{File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use rustix::{
    event::{PollFd, PollFlags, poll},
    pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt},
    termios::{LocalModes, Winsize, tcgetattr, tcsetwinsize},
};

pub const WAIT: Duration = Duration::from_secs(20);

pub struct Pty {
    master: Option<File>,
    output: Arc<Mutex<Vec<u8>>>,
    reader: Option<JoinHandle<()>>,
    stop: Arc<AtomicBool>,
    /// Set when the reader saw end of file; `idle` counts polls that found nothing to read.
    eof: Arc<AtomicBool>,
    idle: Arc<AtomicU64>,
    child: Child,
    /// Current terminal size (columns, rows), for `screen`.
    size: Mutex<(u16, u16)>,
}

/// Remove CSI and OSC sequences so text drawn by the interface can be searched.
pub fn visible(bytes: &[u8]) -> String {
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != 0x1b {
            out.push(bytes[i]);
            i += 1;
            continue;
        }
        i += 1;
        match bytes.get(i) {
            Some(b'[') => {
                i += 1;
                while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                    i += 1;
                }
                i += 1;
            }
            Some(b']') => {
                while i < bytes.len() && bytes[i] != 0x07 {
                    if bytes[i] == 0x1b && bytes.get(i + 1) == Some(&b'\\') {
                        i += 1;
                        break;
                    }
                    i += 1;
                }
                i += 1;
            }
            Some(_) => i += 1,
            None => {}
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn winsize(cols: u16, rows: u16) -> Winsize {
    Winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    }
}

impl Pty {
    /// Run `program args` on a new pty of `cols` x `rows` with exactly `env`.
    pub fn spawn(
        program: &str,
        args: &[&str],
        env: &[(&str, String)],
        cols: u16,
        rows: u16,
        stderr: &Path,
    ) -> Self {
        let master_fd = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY | OpenptFlags::CLOEXEC)
            .expect("open a pty");
        grantpt(&master_fd).expect("grant the pty");
        unlockpt(&master_fd).expect("unlock the pty");
        let name = ptsname(&master_fd, Vec::new()).expect("pty name");
        let slave_path = PathBuf::from(name.to_str().unwrap());
        tcsetwinsize(&master_fd, winsize(cols, rows)).expect("set the size");
        let master = File::from(master_fd);
        let slave = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&slave_path)
            .expect("open the slave");
        let mut command = Command::new("setsid");
        command
            .args(["-w", "-c", program])
            .args(args)
            .env_clear()
            .stdin(Stdio::from(slave.try_clone().unwrap()))
            .stdout(Stdio::from(slave.try_clone().unwrap()))
            .stderr(Stdio::from(
                std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(stderr)
                    .unwrap(),
            ));
        drop(slave);
        for (k, v) in env {
            command.env(k, v);
        }
        let child = command.spawn().expect("start the executable under setsid");
        drop(command);
        let output = Arc::new(Mutex::new(Vec::new()));
        let sink = output.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let eof = Arc::new(AtomicBool::new(false));
        let idle = Arc::new(AtomicU64::new(0));
        let (eof_w, idle_w) = (eof.clone(), idle.clone());
        let mut source = master.try_clone().unwrap();
        // Like a real terminal, answer the cursor-position query the interface sends.
        let mut answers = master.try_clone().unwrap();
        let reader = thread::spawn(move || {
            let mut buffer = [0u8; 8192];
            // Poll with a bound so the thread (and its copies of the terminal) can be
            // dropped on demand; a hang-up closes every copy.
            while !stopped.load(Ordering::SeqCst) {
                let mut fds = [PollFd::new(&source, PollFlags::IN)];
                if poll(
                    &mut fds,
                    Some(&rustix::time::Timespec {
                        tv_sec: 0,
                        tv_nsec: 50_000_000,
                    }),
                )
                .map_or(true, |ready| ready == 0)
                {
                    idle_w.fetch_add(1, Ordering::SeqCst);
                    continue;
                }
                match source.read(&mut buffer) {
                    Ok(0) | Err(_) => {
                        eof_w.store(true, Ordering::SeqCst);
                        break;
                    }
                    Ok(n) => {
                        sink.lock().unwrap().extend_from_slice(&buffer[..n]);
                        if buffer[..n].windows(4).any(|w| w == b"\x1b[6n") {
                            let _ = answers.write_all(b"\x1b[1;1R");
                        }
                    }
                }
            }
        });
        Self {
            master: Some(master),
            output,
            reader: Some(reader),
            stop,
            eof,
            idle,
            child,
            size: Mutex::new((cols, rows)),
        }
    }

    pub fn send(&mut self, bytes: &[u8]) {
        let master = self.master.as_mut().expect("terminal still open");
        master.write_all(bytes).expect("write to the terminal");
        master.flush().ok();
    }
    pub fn type_line(&mut self, text: &str) {
        self.send(text.as_bytes());
        self.send(b"\r");
    }
    pub fn resize(&self, cols: u16, rows: u16) {
        tcsetwinsize(self.master.as_ref().unwrap(), winsize(cols, rows)).expect("resize");
        *self.size.lock().unwrap() = (cols, rows);
    }
    pub fn raw(&self) -> Vec<u8> {
        self.output.lock().unwrap().clone()
    }
    /// Wait until the program drew something after `length` bytes of output.
    pub fn wait_output_after(&self, length: usize) {
        let deadline = Instant::now() + WAIT;
        while self.output.lock().unwrap().len() <= length {
            assert!(Instant::now() < deadline, "no output after {length} bytes");
            thread::sleep(Duration::from_millis(10));
        }
    }
    pub fn text(&self) -> String {
        visible(&self.raw())
    }
    /// The rows a terminal would show now. Unlike `text`, a word redrawn only in part (the
    /// interface sends just the cells that changed) reads whole here.
    pub fn screen(&self) -> Vec<String> {
        let (cols, rows) = *self.size.lock().unwrap();
        screen(&self.raw(), cols, rows)
    }
    /// Wait until the drawn text contains `needle`.
    pub fn wait_text(&self, needle: &str) {
        let deadline = Instant::now() + WAIT;
        while !self.text().contains(needle) {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {needle:?}; screen text so far:\n{}",
                tail(&self.text())
            );
            thread::sleep(Duration::from_millis(10));
        }
    }
    /// Wait for the executable to exit; fails (and kills it) after the bound.
    pub fn wait_exit(&mut self) -> ExitStatus {
        let deadline = Instant::now() + WAIT;
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                // The output copied by the reader lags the reap. Wait until it has seen end
                // of file, or has polled twice with nothing pending after the reap (a
                // surviving descendant can keep the terminal open), so the program's
                // final restoration bytes are all in `output`.
                // (After a hang-up the reader was already stopped and joined.)
                if self.reader.is_none() {
                    return status;
                }
                let seen = self.idle.load(Ordering::SeqCst);
                while !self.eof.load(Ordering::SeqCst)
                    && self.idle.load(Ordering::SeqCst) < seen + 2
                {
                    assert!(
                        Instant::now() < deadline,
                        "the output reader did not drain within the bound"
                    );
                    thread::sleep(Duration::from_millis(5));
                }
                return status;
            }
            if Instant::now() >= deadline {
                let _ = self.child.kill();
                panic!(
                    "the executable did not exit within the bound:\n{}",
                    tail(&self.text())
                );
            }
            thread::sleep(Duration::from_millis(10));
        }
    }
    /// Whether the line discipline is back in its cooked state (as before the program ran).
    pub fn is_cooked(&self) -> bool {
        let termios = tcgetattr(self.master.as_ref().unwrap()).expect("terminal attributes");
        termios
            .local_modes
            .contains(LocalModes::ICANON | LocalModes::ECHO)
    }
    /// Hang up: close our end of the terminal while the program runs.
    pub fn hang_up(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
        self.master = None;
    }
}

/// Replay `bytes` onto a `cols` x `rows` grid: cursor positioning (`CSI row;col H`),
/// erases (`CSI J`, `CSI K`), the alternate screen, CR/LF and printed text, which is all the
/// interface's drawing uses. Other sequences (colours, modes) change no cell and are skipped. Each grapheme
/// advances by its width as ratatui measures it, as the drawing assumes.
pub fn screen(bytes: &[u8], cols: u16, rows: u16) -> Vec<String> {
    use ratatui::{buffer::Buffer, layout::Rect, style::Style};
    let area = Rect::new(0, 0, cols, rows);
    let mut grid = Buffer::empty(area);
    let (mut x, mut y) = (0u16, 0u16);
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != 0x1b {
            let end = bytes[i..]
                .iter()
                .position(|&b| b == 0x1b || b == b'\r' || b == b'\n')
                .map_or(bytes.len(), |n| i + n);
            if end > i {
                if y < rows && x < cols {
                    let text = String::from_utf8_lossy(&bytes[i..end]);
                    (x, _) = grid.set_stringn(x, y, text, usize::MAX, Style::default());
                }
                i = end;
                continue;
            }
            if bytes[i] == b'\r' {
                x = 0;
            } else {
                y = (y + 1).min(rows.saturating_sub(1));
            }
            i += 1;
            continue;
        }
        i += 1;
        match bytes.get(i) {
            Some(b'[') => {
                let start = i + 1;
                i = start;
                while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                    i += 1;
                }
                let Some(&last) = bytes.get(i) else { break };
                let params = String::from_utf8_lossy(&bytes[start..i]);
                let number = |n: usize| -> u16 {
                    params
                        .split(';')
                        .nth(n)
                        .and_then(|p| p.parse().ok())
                        .unwrap_or(0)
                };
                match last {
                    b'H' | b'f' => {
                        y = number(0).max(1) - 1;
                        x = number(1).max(1) - 1;
                    }
                    // Entering the alternate screen clears it; leaving it is shown clear too (the
                    // main screen is not kept).
                    b'h' | b'l' if params == "?1049" => grid.reset(),
                    b'J' if params.starts_with('?') => {}
                    b'J' => {
                        let at = usize::from(y) * usize::from(cols) + usize::from(x);
                        let (from, to) = match number(0) {
                            0 => (at, grid.content.len()),
                            1 => (0, at + 1),
                            _ => (0, grid.content.len()),
                        };
                        for cell in grid.content.iter_mut().take(to).skip(from) {
                            cell.reset();
                        }
                    }
                    b'K' if y < rows => {
                        let (from, to) = match number(0) {
                            0 => (x, cols),
                            1 => (0, x.saturating_add(1).min(cols)),
                            _ => (0, cols),
                        };
                        for column in from..to {
                            grid[(column, y)].reset();
                        }
                    }
                    _ => {}
                }
                i += 1;
            }
            Some(b']') => {
                while i < bytes.len() && bytes[i] != 0x07 {
                    if bytes[i] == 0x1b && bytes.get(i + 1) == Some(&b'\\') {
                        i += 1;
                        break;
                    }
                    i += 1;
                }
                i += 1;
            }
            Some(_) => i += 1,
            None => {}
        }
    }
    (0..rows)
        .map(|row| {
            (0..cols)
                .map(|column| grid[(column, row)].symbol())
                .collect::<String>()
        })
        .collect()
}

fn tail(text: &str) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let skip = text.chars().count().saturating_sub(1500);
    text.chars().skip(skip).collect()
}

impl Drop for Pty {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
        self.master = None;
        if self.child.try_wait().ok().flatten().is_none() {
            let deadline = Instant::now() + Duration::from_secs(5);
            while self.child.try_wait().ok().flatten().is_none() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(10));
            }
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

/// Everything a launch needs, in one temporary tree.
pub struct Setup {
    pub root: tempfile::TempDir,
    pub project: PathBuf,
    pub global: PathBuf,
    pub state: PathBuf,
}

impl Setup {
    pub fn new(config: &str) -> Self {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("project");
        let global = root.path().join("global");
        let state = root.path().join("state");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(&global).unwrap();
        std::fs::write(global.join("config.toml"), config).unwrap();
        Self {
            root,
            project,
            global,
            state,
        }
    }
    pub fn env(&self) -> Vec<(&'static str, String)> {
        vec![
            ("HOME", self.root.path().display().to_string()),
            ("XDG_STATE_HOME", self.state.display().to_string()),
            ("TERM", "xterm-256color".into()),
            ("PATH", std::env::var("PATH").unwrap_or_default()),
            ("LANG", "C.UTF-8".into()),
        ]
    }
    /// What the executable wrote to its standard error (kept off the terminal).
    pub fn stderr(&self) -> String {
        std::fs::read_to_string(self.root.path().join("stderr.txt")).unwrap_or_default()
    }
    pub fn launch(&self, extra: &[&str]) -> Pty {
        self.launch_sized(extra, 110, 32)
    }
    pub fn launch_sized(&self, extra: &[&str], cols: u16, rows: u16) -> Pty {
        let project = self.project.display().to_string();
        let global = self.global.display().to_string();
        let mut args = vec![
            "--project",
            project.as_str(),
            "--config-dir",
            global.as_str(),
        ];
        args.extend_from_slice(extra);
        Pty::spawn(
            env!("CARGO_BIN_EXE_turbo-rig"),
            &args,
            &self.env(),
            cols,
            rows,
            &self.root.path().join("stderr.txt"),
        )
    }
}

/// Whether the process with this id (as text) still exists.
pub fn alive(pid: &str) -> bool {
    Path::new("/proc").join(pid.trim()).exists()
        && std::fs::read_to_string(Path::new("/proc").join(pid.trim()).join("stat"))
            .map(|s| !s.contains(") Z "))
            .unwrap_or(false)
}

/// Wait up to the bound for a file to appear and return its trimmed text.
pub fn wait_file(path: &Path) -> String {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Ok(text) = std::fs::read_to_string(path)
            && !text.trim().is_empty()
        {
            return text.trim().to_owned();
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {}",
            path.display()
        );
        thread::sleep(Duration::from_millis(10));
    }
}

/// Wait for a process to be gone (reaped or zombie counts as gone).
pub fn wait_gone(pid: &str) {
    let deadline = Instant::now() + WAIT;
    while alive(pid) {
        assert!(Instant::now() < deadline, "process {pid} is still running");
        thread::sleep(Duration::from_millis(10));
    }
}
