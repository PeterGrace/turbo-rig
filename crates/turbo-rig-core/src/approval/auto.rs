//! Dedicated, tool-less risk evaluation for Auto mode.
//!
//! One plain completion request per call: no `AgentBuilder`, no tools, no history, no
//! credentials. The model's reply is untrusted; every doubt becomes `Ask`. This is a
//! screening aid, not a sandbox or a safety guarantee.

use std::time::Duration;

use rig_core::{
    completion::{CompletionRequest, message::StopReason},
    driver::DynModel,
    message::Message,
    operation::Completion,
};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use super::{
    ToolProposal,
    policy::{AutoProvenance, Decision, DecisionRecord},
    prompt::{self, AutoPrompt, PromptSource, Withheld},
};
use crate::{AppError, AppFuture, Fingerprint, ModelSelection, config::Settings};

/// Evaluator settings. The selection is independent of the coding model.
#[derive(Clone, Debug)]
pub struct AutoConfig {
    /// Evaluator provider/model.
    pub selection: ModelSelection,
    /// Policy text source.
    pub prompt_source: PromptSource,
    /// Bound for the whole model request.
    pub deadline: Duration,
    /// Largest evaluator input document; a larger one asks the human.
    pub max_input_bytes: usize,
}

/// An evaluation bound to the exact proposal it judged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutoVerdict {
    /// Decision with a bounded reason and model/prompt provenance.
    pub record: DecisionRecord,
    /// Digest of the evaluated proposal; the gate applies a verdict only to that proposal.
    pub proposal_digest: Fingerprint,
}

/// Digest of everything the evaluator was asked to judge.
pub fn proposal_digest(p: &ToolProposal) -> Fingerprint {
    let bytes = serde_json::to_vec(&serde_json::json!({
        "id": p.id.0,
        "identity": p.identity,
        "arguments": p.arguments,
        "cwd": p.cwd.to_string_lossy(),
        "generation": p.config_generation,
        "preview": p.preview,
    }))
    .unwrap_or_default();
    Fingerprint(format!("{:x}", Sha256::digest(bytes)))
}

/// What the gate consults in Auto mode. [`AutoEvaluator`] is the implementation; the trait
/// lets a test supply a verdict the real evaluator never produces, such as one for another
/// proposal.
pub trait RiskEvaluator: Send + Sync {
    /// Judge one proposal; see [`AutoEvaluator::evaluate`].
    fn evaluate<'a>(
        &'a self,
        proposal: &'a ToolProposal,
        task: &'a str,
        cancel: CancellationToken,
    ) -> AppFuture<'a, AutoVerdict>;
}

impl RiskEvaluator for AutoEvaluator {
    fn evaluate<'a>(
        &'a self,
        proposal: &'a ToolProposal,
        task: &'a str,
        cancel: CancellationToken,
    ) -> AppFuture<'a, AutoVerdict> {
        AutoEvaluator::evaluate(self, proposal, task, cancel)
    }
}

/// Evaluates tool calls with a separate model request.
pub struct AutoEvaluator {
    config: AutoConfig,
    model: Option<DynModel<Completion>>,
}

impl AutoEvaluator {
    /// `model` is `None` when the configured evaluator model cannot be built; every call
    /// then asks the human.
    pub fn new(config: AutoConfig, model: Option<DynModel<Completion>>) -> Self {
        Self { config, model }
    }

    /// Build from effective settings. `None` when no evaluator model is configured.
    pub fn from_settings(
        settings: &Settings,
        resolve: impl FnOnce(&ModelSelection) -> Result<DynModel<Completion>, AppError>,
    ) -> Option<Self> {
        let selection = settings.auto_model.clone()?;
        let model = resolve(&selection).ok();
        Some(Self::new(
            AutoConfig {
                selection,
                prompt_source: PromptSource::from_setting(settings.auto_prompt.as_deref()),
                deadline: settings.limits.auto_request,
                max_input_bytes: settings.limits.evaluator_input_bytes,
            },
            model,
        ))
    }

    /// Judge one proposal. Never fails open: refusal, timeout, cancellation, an unavailable
    /// model or prompt, oversized input and any reply that is not exactly one valid verdict
    /// all return `Ask`.
    pub fn evaluate<'a>(
        &'a self,
        proposal: &'a ToolProposal,
        task: &'a str,
        cancel: CancellationToken,
    ) -> AppFuture<'a, AutoVerdict> {
        Box::pin(async move {
            let proposal_digest = proposal_digest(proposal);
            let prompt = AutoPrompt::load(&self.config.prompt_source);
            let provenance = AutoProvenance {
                model: self.config.selection.clone(),
                prompt_digest: prompt
                    .as_ref()
                    .map_or_else(|_| "unavailable".into(), |p| p.digest().to_owned()),
            };
            let record = match prompt {
                Ok(prompt) => self.run(&prompt, proposal, task, &cancel).await,
                Err(_) => ask("auto: evaluator prompt unavailable; asking"),
            };
            Ok(AutoVerdict {
                record: record.with_provenance(provenance),
                proposal_digest,
            })
        })
    }

    async fn run(
        &self,
        prompt: &AutoPrompt,
        proposal: &ToolProposal,
        task: &str,
        cancel: &CancellationToken,
    ) -> DecisionRecord {
        let Some(model) = &self.model else {
            return ask("auto: evaluator model unavailable; asking");
        };
        let rendered = match prompt::render(proposal, task, self.config.max_input_bytes) {
            Ok(rendered) => rendered,
            Err(Withheld::TooLarge) => return ask("auto: call too large to evaluate; asking"),
            Err(Withheld::PrivateKey) => {
                return ask("auto: call holds private key material; not sent; asking");
            }
        };
        let request = CompletionRequest::new(Message::user(rendered.message))
            .preamble(prompt.system())
            .max_tokens(512);
        let reply = tokio::select! { biased;
            () = cancel.cancelled() => return ask("auto: cancelled; asking"),
            r = tokio::time::timeout(self.config.deadline, model.call(request)) => r,
        };
        let response = match reply {
            Err(_) => return ask("auto: evaluator timed out; asking"),
            Ok(Err(_)) => return ask("auto: evaluator request failed; asking"),
            Ok(Ok(response)) => response,
        };
        if cancel.is_cancelled() {
            return ask("auto: cancelled; asking");
        }
        if !matches!(response.stop(), StopReason::Stop) || response.tool_calls().next().is_some() {
            return ask("auto: evaluator refused or was cut off; asking");
        }
        let Some((decision, reason)) = prompt::parse(&response.text()) else {
            return ask("auto: invalid evaluator response; asking");
        };
        if decision == Decision::Allow && rendered.redacted {
            // The model judged a view with secrets withheld; it cannot vouch for the call.
            return ask("auto: arguments were redacted; asking");
        }
        DecisionRecord::bounded(decision, &format!("auto: {reason}"))
    }
}

fn ask(reason: &'static str) -> DecisionRecord {
    DecisionRecord::new(Decision::Ask, reason)
}
