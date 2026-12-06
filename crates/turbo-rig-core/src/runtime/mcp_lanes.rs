//! MCP lifecycle work runs beside the actor, but per server in command order: each
//! operation starts only once the server's earlier ones ended, and a disconnect cancels
//! every connect queued before it, so the user's later disconnect always wins.

use std::{collections::BTreeMap, future::Future};

use tokio::{sync::oneshot, task::JoinHandle};
use tokio_util::sync::CancellationToken;

use crate::ServerId;

struct Lane {
    /// Ends when the server's latest queued operation ends.
    tail: Option<oneshot::Receiver<()>>,
    /// Parent of every connect queued since the latest disconnect.
    connects: CancellationToken,
    /// Sequence number of the latest disconnect; a connect sent before it never runs.
    floor: u64,
}

pub(super) struct McpLanes {
    stop: CancellationToken,
    lanes: BTreeMap<ServerId, Lane>,
    tasks: Vec<JoinHandle<()>>,
}

impl McpLanes {
    pub(super) fn new(stop: CancellationToken) -> Self {
        Self {
            stop,
            lanes: BTreeMap::new(),
            tasks: Vec::new(),
        }
    }

    fn lane(&mut self, server: &ServerId) -> &mut Lane {
        let stop = &self.stop;
        self.lanes.entry(server.clone()).or_insert_with(|| Lane {
            tail: None,
            connects: stop.child_token(),
            floor: 0,
        })
    }

    /// Token for a connect sent at `seq`, or `None` when a later disconnect overtook it.
    pub(super) fn connect_token(
        &mut self,
        server: &ServerId,
        seq: u64,
    ) -> Option<CancellationToken> {
        let lane = self.lane(server);
        (seq >= lane.floor).then(|| lane.connects.child_token())
    }

    /// Record a disconnect sent at `seq`: every connect queued for the server is cancelled.
    pub(super) fn disconnect(&mut self, server: &ServerId, seq: u64) {
        let stop = self.stop.clone();
        let lane = self.lane(server);
        lane.floor = lane.floor.max(seq);
        lane.connects.cancel();
        lane.connects = stop.child_token();
    }

    /// Run `work` once the server's earlier operations ended (or were aborted).
    pub(super) fn enqueue(
        &mut self,
        server: &ServerId,
        work: impl Future<Output = ()> + Send + 'static,
    ) {
        let (done, tail) = oneshot::channel::<()>();
        let earlier = self.lane(server).tail.replace(tail);
        self.tasks.retain(|task| !task.is_finished());
        self.tasks.push(tokio::spawn(async move {
            let _done = done;
            if let Some(earlier) = earlier {
                let _ = earlier.await;
            }
            work.await;
        }));
    }

    /// Forget servers no longer configured.
    pub(super) fn retain(&mut self, configured: &[ServerId]) {
        self.lanes.retain(|id, _| configured.contains(id));
    }

    pub(super) fn abort_all(&mut self) {
        for task in self.tasks.drain(..) {
            task.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    fn id(name: &str) -> ServerId {
        ServerId(name.into())
    }

    /// A connect paused before it runs; a disconnect processed meanwhile must run after it
    /// and find it cancelled, while another server's work is not held up.
    #[tokio::test]
    async fn a_later_disconnect_runs_after_and_cancels_an_earlier_connect() {
        let mut lanes = McpLanes::new(CancellationToken::new());
        let log = Arc::new(Mutex::new(Vec::new()));
        let alpha = id("alpha");

        let (release, paused) = oneshot::channel::<()>();
        let token = lanes.connect_token(&alpha, 1).unwrap();
        let l = log.clone();
        lanes.enqueue(&alpha, async move {
            let _ = paused.await;
            let what = if token.is_cancelled() {
                "connect cancelled"
            } else {
                "connect ran"
            };
            l.lock().unwrap().push(what);
        });

        lanes.disconnect(&alpha, 2);
        let (finished, disconnected) = oneshot::channel();
        let l = log.clone();
        lanes.enqueue(&alpha, async move {
            l.lock().unwrap().push("disconnect");
            let _ = finished.send(());
        });

        // Single-threaded: the beta task was spawned last, so once it ran the alpha
        // disconnect has been polled too, and must still be waiting.
        let (beta_done, beta) = oneshot::channel();
        lanes.enqueue(&id("beta"), async move {
            let _ = beta_done.send(());
        });
        beta.await.unwrap();
        assert!(log.lock().unwrap().is_empty(), "{:?}", log.lock().unwrap());

        release.send(()).unwrap();
        disconnected.await.unwrap();
        assert_eq!(
            *log.lock().unwrap(),
            vec!["connect cancelled", "disconnect"]
        );
        // A connect sent before the disconnect never runs; a later one does.
        assert!(lanes.connect_token(&alpha, 1).is_none());
        assert!(
            lanes
                .connect_token(&alpha, 3)
                .is_some_and(|t| !t.is_cancelled())
        );
    }

    #[tokio::test]
    async fn an_aborted_operation_releases_the_next() {
        let mut lanes = McpLanes::new(CancellationToken::new());
        let alpha = id("alpha");
        lanes.enqueue(&alpha, std::future::pending());
        let (tx, rx) = oneshot::channel();
        lanes.enqueue(&alpha, async move {
            let _ = tx.send(());
        });
        lanes.tasks[0].abort();
        tokio::time::timeout(std::time::Duration::from_secs(10), rx)
            .await
            .expect("the next operation never ran")
            .unwrap();
    }
}
