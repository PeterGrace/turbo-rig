//! A fake Ollama daemon on loopback: `GET /api/tags` and a scripted, streamed
//! `POST /api/chat`. Every request is recorded so tests can assert which model and which
//! messages reached the provider. No credentials, no real network.
#![allow(dead_code)]

use std::{
    collections::{HashMap, VecDeque},
    io::{Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use serde_json::{Value, json};

/// One reply of the daemon to a chat request.
#[derive(Clone, Debug)]
pub enum Reply {
    Text(String),
    /// Tool calls as `(name, arguments)`, with optional leading text.
    Tools(Vec<(String, Value)>),
    /// Close the connection without a single byte (a model error).
    Drop,
    /// Send the text, then keep the stream open until the daemon is dropped.
    PartialThenHold(String),
}

/// A request as the daemon saw it.
#[derive(Clone, Debug)]
pub struct Recorded {
    pub method: String,
    pub path: String,
    pub body: Value,
}

impl Recorded {
    pub fn model(&self) -> Option<&str> {
        self.body.get("model").and_then(Value::as_str)
    }
    /// Roles of the messages in this chat request, in order.
    pub fn roles(&self) -> Vec<String> {
        self.body["messages"]
            .as_array()
            .map(|m| {
                m.iter()
                    .filter_map(|m| m["role"].as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    }
    /// The concatenated message text of the request (for substring assertions).
    pub fn text(&self) -> String {
        self.body["messages"]
            .as_array()
            .map(|m| {
                m.iter()
                    .filter_map(|m| m["content"].as_str())
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default()
    }
}

#[derive(Default)]
struct State {
    /// Replies per model, consumed one per chat request.
    scripts: HashMap<String, VecDeque<Reply>>,
    requests: Vec<Recorded>,
    models: Vec<String>,
}

pub struct FakeOllama {
    pub address: SocketAddr,
    state: Arc<Mutex<State>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

fn read_request(stream: &mut TcpStream) -> Option<Recorded> {
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    let mut data = Vec::new();
    let mut buffer = [0u8; 8192];
    let (head_end, length) = loop {
        let n = stream.read(&mut buffer).ok()?;
        if n == 0 {
            return None;
        }
        data.extend_from_slice(&buffer[..n]);
        if let Some(end) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&data[..end]).into_owned();
            let length = head
                .lines()
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.eq_ignore_ascii_case("content-length")
                        .then(|| v.trim().parse::<usize>().ok())
                        .flatten()
                })
                .unwrap_or(0);
            break (end + 4, length);
        }
        if data.len() > 1 << 20 {
            return None;
        }
    };
    while data.len() < head_end + length {
        let n = stream.read(&mut buffer).ok()?;
        if n == 0 {
            return None;
        }
        data.extend_from_slice(&buffer[..n]);
    }
    let head = String::from_utf8_lossy(&data[..head_end]).into_owned();
    let mut first = head.lines().next()?.split_whitespace();
    let method = first.next()?.to_owned();
    let path = first.next()?.to_owned();
    let body = serde_json::from_slice(&data[head_end..head_end + length]).unwrap_or(Value::Null);
    Some(Recorded { method, path, body })
}

fn chunk(model: &str, content: &str, calls: &[(String, Value)], done: bool) -> String {
    let mut message = json!({"role": "assistant", "content": content});
    if !calls.is_empty() {
        message["tool_calls"] = calls
            .iter()
            .enumerate()
            .map(|(i, (name, args))| {
                json!({"id": format!("call_{i}"), "function": {"name": name, "arguments": args}})
            })
            .collect();
    }
    let mut line = json!({"model": model, "message": message, "done": done});
    if done {
        line["done_reason"] = json!("stop");
    }
    format!("{line}\n")
}

fn serve(mut stream: TcpStream, state: Arc<Mutex<State>>, stop: Arc<AtomicBool>) {
    let Some(request) = read_request(&mut stream) else {
        return;
    };
    let model = request.model().unwrap_or("").to_owned();
    let path = request.path.clone();
    // A non-streaming request (the Auto evaluator's) wants one JSON object, not frames.
    let streaming = request.body["stream"] != json!(false);
    state.lock().unwrap().requests.push(request);
    if path.starts_with("/api/tags") {
        let models: Vec<Value> = state
            .lock()
            .unwrap()
            .models
            .iter()
            .map(|m| json!({"name": m, "model": m}))
            .collect();
        let body = json!({"models": models}).to_string();
        let _ = write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        return;
    }
    let reply = state
        .lock()
        .unwrap()
        .scripts
        .get_mut(&model)
        .and_then(VecDeque::pop_front);
    let Some(reply) = reply else {
        let _ = stream.write_all(
            b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        );
        return;
    };
    if !streaming {
        let (content, calls) = match &reply {
            Reply::Text(t) | Reply::PartialThenHold(t) => (t.clone(), Vec::new()),
            Reply::Tools(calls) => (String::new(), calls.clone()),
            Reply::Drop => return,
        };
        let body = chunk(&model, &content, &calls, true);
        let _ = write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        return;
    }
    let head = "HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nConnection: close\r\n\r\n";
    match reply {
        Reply::Drop => {}
        Reply::Text(text) => {
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(chunk(&model, &text, &[], false).as_bytes());
            let _ = stream.write_all(chunk(&model, "", &[], true).as_bytes());
        }
        Reply::Tools(calls) => {
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(chunk(&model, "", &calls, false).as_bytes());
            let _ = stream.write_all(chunk(&model, "", &[], true).as_bytes());
        }
        Reply::PartialThenHold(text) => {
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(chunk(&model, &text, &[], false).as_bytes());
            let _ = stream.flush();
            while !stop.load(Ordering::SeqCst) {
                thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

impl FakeOllama {
    pub fn start(models: &[&str]) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let state = Arc::new(Mutex::new(State {
            models: models.iter().map(|m| (*m).to_owned()).collect(),
            ..State::default()
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let (s, t) = (state.clone(), stop.clone());
        let thread = thread::spawn(move || {
            let mut workers = Vec::new();
            while !t.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        stream.set_nonblocking(false).ok();
                        let (s, t) = (s.clone(), t.clone());
                        workers.push(thread::spawn(move || serve(stream, s, t)));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
            for w in workers {
                let _ = w.join();
            }
        });
        Self {
            address,
            state,
            stop,
            thread: Some(thread),
        }
    }

    pub fn url(&self) -> String {
        format!("http://{}", self.address)
    }

    /// Queue replies for `model`, one consumed per chat request.
    pub fn script(&self, model: &str, replies: impl IntoIterator<Item = Reply>) {
        self.state
            .lock()
            .unwrap()
            .scripts
            .entry(model.to_owned())
            .or_default()
            .extend(replies);
    }

    pub fn requests(&self) -> Vec<Recorded> {
        self.state.lock().unwrap().requests.clone()
    }

    pub fn chats(&self, model: &str) -> Vec<Recorded> {
        self.requests()
            .into_iter()
            .filter(|r| r.path.starts_with("/api/chat") && r.model() == Some(model))
            .collect()
    }

    pub fn tag_requests(&self) -> usize {
        self.requests()
            .iter()
            .filter(|r| r.path.starts_with("/api/tags"))
            .count()
    }

    pub fn unconsumed(&self, model: &str) -> usize {
        self.state
            .lock()
            .unwrap()
            .scripts
            .get(model)
            .map_or(0, VecDeque::len)
    }

    /// Wait until `count` chat requests for `model` arrived.
    pub fn wait_chats(&self, model: &str, count: usize) -> Vec<Recorded> {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let chats = self.chats(model);
            if chats.len() >= count {
                return chats;
            }
            assert!(
                Instant::now() < deadline,
                "only {} of {count} chat requests for {model}",
                chats.len()
            );
            thread::sleep(Duration::from_millis(5));
        }
    }
}

impl Drop for FakeOllama {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
