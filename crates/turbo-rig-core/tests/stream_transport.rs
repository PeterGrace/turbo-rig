#[allow(dead_code)]
#[path = "support/providers.rs"]
mod support;

use std::io::{Read, Write};
use std::net::TcpListener;
use std::thread;
use std::time::Duration;

use futures::StreamExt;
use rig_core::http_client::framing::{NdjsonFramer, SseFramer};
use rig_core::streaming::{Item, StreamEvent};
use turbo_rig_core::config::Provider;
use turbo_rig_core::providers::ProviderRegistry;
use turbo_rig_core::{ModelSelection, ProviderName};

const LIMIT: usize = 2 * 1024 * 1024;

struct ChunkServer {
    address: std::net::SocketAddr,
    worker: Option<thread::JoinHandle<()>>,
}

impl ChunkServer {
    fn new(chunks: Vec<Vec<u8>>, content_type: &'static str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let worker = thread::spawn(move || {
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            let mut socket = loop {
                match listener.accept() {
                    Ok((socket, _)) => break socket,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(std::time::Instant::now() < deadline, "request not received");
                        thread::yield_now();
                    }
                    Err(e) => panic!("accept failed: {e}"),
                }
            };
            socket
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            socket
                .set_write_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut request = Vec::new();
            let mut buf = [0; 4096];
            loop {
                let n = socket.read(&mut buf).unwrap();
                if n == 0 {
                    return;
                }
                request.extend_from_slice(&buf[..n]);
                if request.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n").unwrap();
            for chunk in chunks {
                if write!(socket, "{:x}\r\n", chunk.len())
                    .and_then(|()| socket.write_all(&chunk))
                    .and_then(|()| socket.write_all(b"\r\n"))
                    .is_err()
                {
                    return;
                }
            }
            let _ = socket.write_all(b"0\r\n\r\n");
        });
        Self {
            address,
            worker: Some(worker),
        }
    }
}

impl Drop for ChunkServer {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn model(
    backend: &str,
    server: &ChunkServer,
) -> rig_core::driver::DynModel<rig_core::operation::Completion> {
    let mut config = support::snapshot();
    let name = ProviderName("local".into());
    config.settings.providers.insert(
        name.clone(),
        Provider {
            backend: backend.into(),
            endpoint: Some(format!("http://{}", server.address)),
            credential: None,
            models: vec![],
        },
    );
    ProviderRegistry::from_config(&config)
        .unwrap()
        .model(&ModelSelection {
            provider: name,
            model: "fixture".into(),
        })
        .unwrap()
}

fn chunks(bytes: &[u8], n: usize) -> Vec<Vec<u8>> {
    bytes.chunks(n).map(<[u8]>::to_vec).collect()
}

async fn events(
    model: &rig_core::driver::DynModel<rig_core::operation::Completion>,
) -> Result<(String, String, Vec<String>), String> {
    let mut stream = model.stream("hello").unwrap();
    let mut text = String::new();
    let mut arguments = String::new();
    let mut names = Vec::new();
    while let Some(item) = stream.next().await {
        match item.map_err(|e| format!("{e:?}"))? {
            Item::Event(StreamEvent::Text { text: part, .. }) => text.push_str(&part),
            Item::Event(StreamEvent::Arguments { json, .. }) => arguments.push_str(&json),
            Item::Event(StreamEvent::Start {
                name: Some(name), ..
            }) => names.push(name.to_string()),
            _ => {}
        }
    }
    stream.finish().await.map_err(|e| format!("{e:?}"))?;
    Ok((text, arguments, names))
}

#[tokio::test]
async fn sse_chunk_boundaries_preserve_text_and_tool_arguments() {
    let wire = concat!(
        "data: {\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"model\":\"fixture\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"hé\"}}]}\r\n\r\n",
        "data: {\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"model\":\"fixture\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"llo\"}}]}\n\n",
        "data: {\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"model\":\"fixture\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"type\":\"function\",\"function\":{\"name\":\"add\",\"arguments\":\"{\\\"x\\\"\"}}]}}]}\n\n",
        "data: {\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"model\":\"fixture\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\":1}\"}}]}}]}\n\n",
        "data: {\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"model\":\"fixture\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
        "data: [DONE]\n\n"
    );
    let server = ChunkServer::new(chunks(wire.as_bytes(), 1), "text/event-stream");
    let (text, args, names) = events(&model("llamacpp", &server)).await.unwrap();
    assert_eq!(text, "héllo");
    assert_eq!(args, "{\"x\":1}");
    assert_eq!(names, ["add"]);
}

#[tokio::test]
async fn ollama_chunks_preserve_text_tool_and_unterminated_final_line() {
    let wire = concat!(
        "{\"model\":\"fixture\",\"message\":{\"role\":\"assistant\",\"content\":\"hé\"},\"done\":false}\n",
        "{\"model\":\"fixture\",\"message\":{\"role\":\"assistant\",\"content\":\"llo\",\"tool_calls\":[{\"id\":\"call_1\",\"function\":{\"name\":\"add\",\"arguments\":{\"x\":1}}}]},\"done\":false}\n",
        "{\"model\":\"fixture\",\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true,\"done_reason\":\"stop\"}"
    );
    let server = ChunkServer::new(chunks(wire.as_bytes(), 3), "application/x-ndjson");
    let (text, args, names) = events(&model("ollama/native", &server)).await.unwrap();
    assert_eq!(text, "héllo");
    assert_eq!(args, "{\"x\":1}");
    assert_eq!(names, ["add"]);
}

#[tokio::test]
async fn frame_limit_accepts_exact_and_rejects_one_over_for_both_protocols() {
    for (backend, mime) in [
        ("llamacpp", "text/event-stream"),
        ("ollama/native", "application/x-ndjson"),
    ] {
        for excess in [0, 1] {
            let (prefix, suffix, end) = if backend == "llamacpp" {
                (
                    "data: {\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"model\":\"fixture\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"",
                    "\"}}]}",
                    "\n\ndata: {\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"model\":\"fixture\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
                )
            } else {
                (
                    "{\"model\":\"fixture\",\"message\":{\"role\":\"assistant\",\"content\":\"",
                    "\"},\"done\":false}",
                    "\n{\"model\":\"fixture\",\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true,\"done_reason\":\"stop\"}",
                )
            };
            let payload_len = LIMIT + excess - prefix.len() - suffix.len();
            let wire = format!("{prefix}{}{suffix}{end}", "x".repeat(payload_len));
            assert_eq!(prefix.len() + payload_len + suffix.len(), LIMIT + excess);
            let first_len = prefix.len() + payload_len + suffix.len();
            // Control the framer input boundaries directly as HTTP clients may coalesce chunks.
            if backend == "llamacpp" {
                let mut framer = SseFramer::with_limit(LIMIT);
                let mut accepted = 0;
                let mut rejected = 0;
                for piece in chunks(wire.as_bytes(), 8191) {
                    for result in framer.push(&piece) {
                        if result.is_ok() {
                            accepted += 1;
                        } else {
                            rejected += 1;
                        }
                    }
                }
                if excess == 0 {
                    assert_eq!(accepted, 3);
                    assert_eq!(rejected, 0);
                } else {
                    assert!(rejected > 0);
                }
            } else {
                let mut framer = NdjsonFramer::with_limit(LIMIT);
                let mut accepted = 0;
                let mut rejected = 0;
                for piece in chunks(wire.as_bytes(), 8191) {
                    for result in framer.push(&piece) {
                        if result.is_ok() {
                            accepted += 1;
                        } else {
                            rejected += 1;
                        }
                    }
                }
                if excess == 0 {
                    assert_eq!(accepted, 1);
                    assert_eq!(rejected, 0);
                    assert!(framer.finish().is_some());
                } else {
                    assert!(rejected > 0);
                }
            }
            let mut pieces = chunks(&wire.as_bytes()[..first_len], 8191);
            pieces.extend(chunks(&wire.as_bytes()[first_len..], 8191));
            let server = ChunkServer::new(pieces, mime);
            let outcome = events(&model(backend, &server)).await;
            if excess == 0 {
                let Ok((text, args, names)) = outcome else {
                    panic!("valid {backend} boundary frame was rejected");
                };
                assert_eq!(text.len(), payload_len);
                assert!(text.bytes().all(|b| b == b'x'));
                assert!(args.is_empty() && names.is_empty());
            } else {
                let Err(error) = outcome else {
                    panic!("oversized {backend} frame unexpectedly succeeded");
                };
                assert!(
                    error.contains("provider frame exceeds limit"),
                    "oversized frame returned an unexpected error"
                );
                assert!(error.len() < 1024, "oversized frame error was not bounded");
                assert!(!error.contains("xxxx"));
            }
        }
    }
}
