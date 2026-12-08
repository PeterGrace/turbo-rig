use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;
use tokio::sync::mpsc as async_mpsc;

struct Release(Arc<(Mutex<bool>, Condvar)>);

impl Drop for Release {
    fn drop(&mut self) {
        let (lock, changed) = &*self.0;
        *lock.lock().unwrap() = true;
        changed.notify_all();
    }
}

pub struct ConcurrentServer {
    address: SocketAddr,
    pub arrivals: async_mpsc::UnboundedReceiver<usize>,
    release: Option<Release>,
    acceptor: Option<JoinHandle<()>>,
    stopped: Arc<std::sync::atomic::AtomicBool>,
}

impl ConcurrentServer {
    pub fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let barrier = Arc::new((Mutex::new(false), Condvar::new()));
        let stopped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_on_drop = stopped.clone();
        let release = Some(Release(barrier.clone()));
        let (sent, arrivals) = async_mpsc::unbounded_channel();
        let acceptor = thread::spawn(move || {
            let deadline = std::time::Instant::now() + Duration::from_secs(4);
            let mut workers: Vec<JoinHandle<()>> = Vec::new();
            for id in 0..2 {
                let mut socket = loop {
                    match listener.accept() {
                        Ok((socket, _)) => break socket,
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            if stopped.load(std::sync::atomic::Ordering::SeqCst)
                                || std::time::Instant::now() >= deadline
                            {
                                for worker in workers {
                                    let _ = worker.join();
                                }
                                return;
                            }
                            thread::yield_now();
                        }
                        Err(_) => return,
                    }
                };
                let sent = sent.clone();
                let barrier = barrier.clone();
                workers.push(thread::spawn(move || {
                    socket.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
                    let mut buf = [0; 4096];
                    if !matches!(socket.read(&mut buf), Ok(n) if n > 0) { return; }
                    let _ = sent.send(id);
                    if id == 0 {
                        let (lock, changed) = &*barrier;
                        let guard = lock.lock().unwrap();
                        let _ = changed.wait_timeout_while(guard, Duration::from_secs(3), |released| !*released).unwrap();
                    }
                    let body = format!("{{\"data\":[{{\"id\":\"model-{id}\"}}]}}");
                    let _ = write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                }));
            }
            for worker in workers {
                let _ = worker.join();
            }
        });
        Self {
            address,
            arrivals,
            release,
            acceptor: Some(acceptor),
            stopped: stop_on_drop,
        }
    }

    pub fn url(&self) -> String {
        format!("http://{}", self.address)
    }

    pub fn release(&mut self) {
        drop(self.release.take());
    }
}

impl Drop for ConcurrentServer {
    fn drop(&mut self) {
        self.release();
        self.stopped
            .store(true, std::sync::atomic::Ordering::SeqCst);
        if let Some(acceptor) = self.acceptor.take() {
            let _ = acceptor.join();
        }
    }
}
