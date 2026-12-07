//! What a running turn is waiting on, with the time in that phase and an animated glyph.
//!
//! The phase is derived from the runtime's lossless events (`TurnStarted`, `ToolProposed`,
//! `ToolStarted`, `ToolFinished`, `ApprovalRequested`, `TurnFinished`), so nothing here adds
//! an event the runtime could block on or drop. Time never comes from a system clock: the
//! loop (or a test) feeds a monotonic offset through [`TuiApp::set_now`].

use std::time::Duration;

use turbo_rig_core::CallId;

use crate::app::TuiApp;

/// Glyph cycle: `.` `o` `O` `o`, then around again.
const FRAMES: [char; 4] = ['.', 'o', 'O', 'o'];
const FRAME_MS: u128 = 250;
/// Columns of a tool name shown; the longest row (glyph, phase, name, `2m05s`, `(+99 queued)`)
/// then fits the 60-column minimum with the rest of the status row.
const MAX_NAME: usize = 24;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Phase {
    /// A submission is queued and its turn has not started.
    Starting,
    /// The request is with the model and nothing has come back.
    Model,
    /// The model's reply is streaming in.
    Replying,
    /// A tool call is waiting for the user.
    Approval,
    /// A tool call is being checked by the gate (policy or the Auto model).
    Gate,
    /// A tool is running.
    Tool(CallId),
}

/// Monotonic offset last supplied, and when the current phase began on that clock.
#[derive(Debug, Default)]
pub(crate) struct Activity {
    now: Duration,
    since: Duration,
    phase: Option<Phase>,
}

impl TuiApp {
    fn phase(&self) -> Option<Phase> {
        if !self.approvals.is_empty() {
            return Some(Phase::Approval);
        }
        if self.turn_active {
            if let Some(tool) = self.tools.iter().rev().find(|t| t.status.is_none()) {
                return Some(if tool.started {
                    Phase::Tool(tool.call.clone())
                } else {
                    Phase::Gate
                });
            }
            return Some(if self.streaming.is_some() {
                Phase::Replying
            } else {
                Phase::Model
            });
        }
        (self.queued > 0).then_some(Phase::Starting)
    }

    /// Restart the phase clock when the phase changed.
    pub(crate) fn sync_activity(&mut self) {
        let phase = self.phase();
        if phase != self.activity.phase {
            self.activity.since = self.activity.now;
            self.activity.phase = phase;
        }
    }

    fn animated(&self) -> bool {
        self.turn_active && self.snapshot.settings.ui.animation.unwrap_or(true)
    }

    /// Advance the clock to `now` (a monotonic offset; earlier values are ignored). Returns
    /// true when the status text changed, so the caller redraws only then.
    pub fn set_now(&mut self, now: Duration) -> bool {
        let before = self.activity_text();
        self.activity.now = self.activity.now.max(now);
        self.sync_activity();
        before != self.activity_text()
    }

    /// The clock value at which the status text next changes (the next glyph step or the
    /// next whole second of the phase), or `None` when idle: then nothing needs a timer.
    #[must_use]
    pub fn next_wakeup(&self) -> Option<Duration> {
        self.activity.phase.as_ref()?;
        let (now, since) = (self.activity.now, self.activity.since);
        // Whole seconds of the phase, at full precision: `since` may fall between milliseconds.
        let elapsed = now.saturating_sub(since);
        let mut next = since + Duration::from_secs(elapsed.as_secs() + 1);
        if self.animated() {
            let step = u64::try_from(now.as_millis() / FRAME_MS + 1).unwrap_or(u64::MAX);
            next = next.min(Duration::from_millis(step.saturating_mul(250)));
        }
        Some(next)
    }

    /// The status-bar activity: `idle`, or glyph, phase and elapsed time.
    #[must_use]
    pub(crate) fn activity_text(&self) -> String {
        let Some(phase) = &self.activity.phase else {
            return "idle".to_string();
        };
        let label = match phase {
            Phase::Starting => "Starting".to_string(),
            Phase::Model => "Waiting for model".to_string(),
            Phase::Replying => "Model replying".to_string(),
            Phase::Approval => "Waiting for your approval".to_string(),
            Phase::Gate => "Checking approval".to_string(),
            Phase::Tool(call) => {
                let name = self.tools.iter().rev().find(|t| &t.call == call);
                // Cut the name, never the phase word or the seconds after it.
                let name = crate::text::clip(name.map_or("tool", |t| t.name.as_str()), MAX_NAME);
                format!("Running {name}")
            }
        };
        let secs = self
            .activity
            .now
            .saturating_sub(self.activity.since)
            .as_secs();
        let elapsed = if secs < 60 {
            format!("{secs}s")
        } else {
            format!("{}m{:02}s", secs / 60, secs % 60)
        };
        let glyph = if self.animated() {
            let step = usize::try_from(self.activity.now.as_millis() / FRAME_MS).unwrap_or(0);
            format!("{} ", FRAMES[step % FRAMES.len()])
        } else {
            String::new()
        };
        let queued = if self.turn_active && self.queued > 0 {
            format!(" (+{} queued)", self.queued)
        } else {
            String::new()
        };
        format!("{glyph}{label}… {elapsed}{queued}")
    }
}
