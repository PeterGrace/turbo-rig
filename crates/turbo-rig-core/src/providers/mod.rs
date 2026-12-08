//! Configured Rig providers and bounded, independent model discovery.

mod transport;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use rig_core::catalog::Catalog;
use rig_core::driver::{DynModel, Model};
use rig_core::error::ProviderError;
use rig_core::http_client::DynHttpClient;
use rig_core::model::ModelInfo;
use rig_core::operation::{Completion, ModelPage};
use rig_core::providers::registry::{Format, ProviderConfig, ProviderId};
use rig_core::providers::{anthropic, gemini, ollama, openai};
use tokio_util::sync::CancellationToken;

use crate::config::ConfigSnapshot;
use crate::{AppError, AppFuture, ModelSelection, ProviderName};
use transport::{CompletionFormat, CompletionTransport, ListingTransport};

const MAX_PROVIDERS: usize = 64;
const MAX_MODELS: usize = 4096;
const MAX_PAGES: usize = 64;
const MAX_FIELD: usize = 1024;

/// Discovery mechanism supported by a configured Rig backend.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiscoveryStrategy {
    /// Cursor-paged native Messages listing.
    Anthropic,
    /// Cursor-paged native Gemini listing.
    Gemini,
    /// Native Ollama tags listing.
    Ollama,
    /// Rig's single-page OpenAI-family listing wire.
    OpenAi,
    /// No supported discovery; configured model IDs are explicit manual entries.
    Manual,
    /// Subscription authentication is not supported.
    UnsupportedAuth,
}

/// Registry strategy for one Rig selection.
pub fn strategy(id: ProviderId) -> DiscoveryStrategy {
    match id.vendor() {
        "chatgpt" | "copilot" => DiscoveryStrategy::UnsupportedAuth,
        "ollama" => DiscoveryStrategy::Ollama,
        "azure.openai" => DiscoveryStrategy::Manual,
        "opencode" | "opencode-go" if id.format() == Some(Format::Anthropic) => {
            DiscoveryStrategy::Manual
        }
        _ => match id.format() {
            Some(Format::Anthropic) => DiscoveryStrategy::Anthropic,
            Some(Format::Gemini) => DiscoveryStrategy::Gemini,
            Some(Format::OpenAi) => DiscoveryStrategy::OpenAi,
            None => DiscoveryStrategy::Manual,
        },
    }
}

/// Origin of the displayed inventory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InventoryOrigin {
    /// Successfully fetched from the provider.
    Live,
    /// Previous successful fetch retained after a failed refresh.
    Cached,
    /// Explicit configured IDs where discovery is unsupported.
    Manual,
}

/// Capability known from provider metadata or not established.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Capability {
    /// The provider explicitly reports support.
    Supported,
    /// The provider explicitly reports lack of support.
    Unsupported,
    /// The provider did not provide reliable capability metadata.
    Unknown,
}

/// A selectable model and its known capability facts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelEntry {
    /// Provider-specific identifier.
    pub id: String,
    /// Completion capability.
    pub completion: Capability,
    /// Tool-call capability; unknown must be presented as a warning.
    pub tools: Capability,
}

/// Redacted discovery status, never a provider response body.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InventoryStatus {
    /// Listing succeeded.
    Ready,
    /// Discovery is unavailable; only explicit manual IDs are shown.
    DiscoveryUnsupported,
    /// This provider requires unsupported subscription authentication.
    UnsupportedAuth,
    /// The configured credential reference did not resolve.
    MissingCredential,
    /// Provider rejected the configured credential.
    AuthenticationFailed,
    /// The provider request failed.
    RequestFailed,
    /// The operation was cancelled.
    Cancelled,
    /// The provider deadline expired.
    TimedOut,
    /// Listing violated a pagination, uniqueness, or size bound.
    InvalidInventory,
}

/// One provider's current or last successfully fetched inventory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelInventory {
    /// Configured provider alias.
    pub provider: ProviderName,
    /// Selectable models.
    pub entries: Vec<ModelEntry>,
    /// Source of entries.
    pub origin: InventoryOrigin,
    /// Refresh result.
    pub status: InventoryStatus,
    /// Successful fetch time, if any.
    pub refreshed_at: Option<SystemTime>,
}

struct Instance {
    id: ProviderId,
    config: Option<ProviderConfig>,
    ollama: Option<ollama::OllamaConfig>,
    strategy: DiscoveryStrategy,
    missing: bool,
    secret: Option<rig_core::wire::Secret>,
    native_ollama: bool,
    manual: Vec<ModelEntry>,
    cache: Mutex<Option<CachedInventory>>,
    refresh: tokio::sync::Mutex<()>,
}

struct Fetched {
    entries: Vec<ModelEntry>,
    excluded: BTreeSet<String>,
}

struct CachedInventory {
    inventory: ModelInventory,
    excluded: BTreeSet<String>,
}

/// Independent configured provider aliases.
pub struct ProviderRegistry {
    providers: BTreeMap<ProviderName, Instance>,
    timeout: Duration,
    transport: rig_reqwest::ReqwestClient,
    listing_http: DynHttpClient,
    anthropic_http: DynHttpClient,
    admission: tokio::sync::Semaphore,
}

fn valid_field(value: &str) -> bool {
    !value.is_empty() && value.len() <= MAX_FIELD && !value.chars().any(char::is_control)
}

impl ProviderRegistry {
    /// Construct configured provider instances, resolving only explicitly named environment keys.
    ///
    /// # Errors
    /// Returns an error for invalid or unsupported configuration structure.
    pub fn from_config(config: &ConfigSnapshot) -> Result<Self, AppError> {
        Self::from_config_with_credentials(config, |name| std::env::var(name).ok())
    }

    /// Resolve credentials through an injected boundary without modifying process environment.
    ///
    /// # Errors
    /// Returns an error for invalid provider configuration.
    pub fn from_config_with_credentials(
        config: &ConfigSnapshot,
        resolve: impl Fn(&str) -> Option<String>,
    ) -> Result<Self, AppError> {
        let timeout = config.settings.limits.clone().validated()?.provider_request;
        if config.settings.providers.len() > MAX_PROVIDERS {
            return Err(AppError::InvalidConfig("providers"));
        }
        let mut providers = BTreeMap::new();
        for (name, provider) in &config.settings.providers {
            if !valid_field(&name.0)
                || !valid_field(&provider.backend)
                || provider.models.len() > MAX_MODELS
            {
                return Err(AppError::InvalidConfig("providers"));
            }
            if provider.endpoint.as_ref().is_some_and(|endpoint| {
                !valid_field(endpoint)
                    || !(endpoint.starts_with("https://") || endpoint.starts_with("http://"))
                    || endpoint.contains('@')
                    || endpoint.contains('?')
                    || endpoint.contains('#')
            }) || provider
                .credential
                .as_ref()
                .is_some_and(|key| !valid_field(key) || key.contains('='))
            {
                return Err(AppError::InvalidConfig("providers"));
            }
            if provider.endpoint.is_none() && provider.backend.starts_with("azure.openai") {
                return Err(AppError::InvalidConfig("providers"));
            }
            let id = if provider.backend == "ollama/native" {
                ProviderId::resolve("ollama/openai")
            } else {
                ProviderId::resolve(&provider.backend)
            }
            .map_err(|_| AppError::InvalidConfig("providers"))?;
            let strategy = strategy(id);
            if strategy == DiscoveryStrategy::UnsupportedAuth {
                providers.insert(
                    name.clone(),
                    Instance {
                        id,
                        config: None,
                        ollama: None,
                        strategy,
                        missing: false,
                        secret: None,
                        native_ollama: false,
                        manual: Vec::new(),
                        cache: Mutex::new(None),
                        refresh: tokio::sync::Mutex::new(()),
                    },
                );
                continue;
            }
            let key = provider
                .credential
                .as_deref()
                .and_then(&resolve)
                .filter(|key| !key.is_empty());
            if key
                .as_ref()
                .is_some_and(|value| value.len() > 8192 || value.chars().any(char::is_control))
            {
                return Err(AppError::InvalidConfig("providers"));
            }
            let missing =
                (id.requires_credential() || provider.credential.is_some()) && key.is_none();
            if key.as_ref().is_some_and(|secret| {
                name.0.contains(secret)
                    || provider.models.iter().any(|model| model.contains(secret))
                    || provider
                        .endpoint
                        .as_ref()
                        .is_some_and(|endpoint| endpoint.contains(secret))
            }) {
                return Err(AppError::InvalidConfig("providers"));
            }
            let mut rig = id
                .config(key.clone().unwrap_or_default())
                .ok_or(AppError::InvalidConfig("providers"))?;
            if let Some(endpoint) = &provider.endpoint {
                let base = if id.vendor() == "ollama" && id.format() == Some(Format::OpenAi) {
                    format!("{}/v1", endpoint.trim_end_matches('/'))
                } else {
                    endpoint.clone()
                };
                rig = rig.with_base_url(base);
            }
            let secret = key.as_deref().map(rig_core::wire::Secret::from);
            let ollama = if strategy == DiscoveryStrategy::Ollama {
                let mut native = ollama::OllamaConfig::new().with_api_key(key.unwrap_or_default());
                if let Some(endpoint) = &provider.endpoint {
                    native = native.with_base_url(endpoint);
                }
                Some(native)
            } else {
                None
            };
            let mut ids = BTreeSet::new();
            let mut manual = Vec::new();
            for model in &provider.models {
                if !valid_field(model) || !ids.insert(model.clone()) {
                    return Err(AppError::InvalidConfig("providers"));
                }
                manual.push(ModelEntry {
                    id: model.clone(),
                    completion: Capability::Unknown,
                    tools: Capability::Unknown,
                });
            }
            providers.insert(
                name.clone(),
                Instance {
                    id,
                    config: Some(rig),
                    ollama,
                    strategy,
                    missing,
                    secret,
                    native_ollama: provider.backend == "ollama/native",
                    manual,
                    cache: Mutex::new(None),
                    refresh: tokio::sync::Mutex::new(()),
                },
            );
        }
        let transport = rig_reqwest::ReqwestClient::default();
        Ok(Self {
            providers,
            timeout,
            transport: transport.clone(),
            listing_http: DynHttpClient::new(ListingTransport::new(transport.clone(), false)),
            anthropic_http: DynHttpClient::new(ListingTransport::new(transport, true)),
            admission: tokio::sync::Semaphore::new(8),
        })
    }

    /// Route a model to its exact configured provider alias.
    ///
    /// # Errors
    /// Returns an error when the alias, credential, authentication, or model ID is unavailable.
    pub fn model(&self, selection: &ModelSelection) -> Result<DynModel<Completion>, AppError> {
        let instance = self
            .providers
            .get(&selection.provider)
            .ok_or(AppError::ProviderUnavailable)?;
        if instance.missing
            || instance.strategy == DiscoveryStrategy::UnsupportedAuth
            || !valid_field(&selection.model)
            || instance
                .secret
                .as_ref()
                .is_some_and(|secret| selection.model.contains(secret.expose()))
        {
            return Err(AppError::ProviderUnavailable);
        }
        if instance.strategy == DiscoveryStrategy::Manual
            && !instance
                .manual
                .iter()
                .any(|entry| entry.id == selection.model)
        {
            return Err(AppError::ProviderUnavailable);
        }
        if known_noncompletion(instance.id, &selection.model)
            || instance
                .cache
                .lock()
                .map_err(|_| AppError::ProviderUnavailable)?
                .as_ref()
                .is_some_and(|cache| cache.excluded.contains(&selection.model))
        {
            return Err(AppError::ProviderUnavailable);
        }
        let format = if instance.native_ollama {
            CompletionFormat::Ollama
        } else {
            match instance.id.format() {
                Some(Format::Anthropic) => CompletionFormat::Anthropic,
                Some(Format::Gemini) => CompletionFormat::Gemini,
                _ => CompletionFormat::OpenAi,
            }
        };
        let http = DynHttpClient::new(CompletionTransport {
            client: self.transport.clone(),
            format,
        });
        let facts = Catalog::builtin().facts(instance.id, &selection.model);
        if instance.native_ollama {
            let config = instance
                .ollama
                .clone()
                .ok_or(AppError::ProviderUnavailable)?;
            return Ok(Model::new(
                ollama::Chat::new(config, &selection.model).with_facts(facts),
                http.clone(),
            )
            .erase());
        }
        let config = instance
            .config
            .as_ref()
            .ok_or(AppError::ProviderUnavailable)?;
        Ok(config.completion_model(&selection.model, http, facts))
    }

    /// Refresh one provider, preserving its last successful list on failures.
    pub fn list<'a>(
        &'a self,
        provider: &'a ProviderName,
        cancel: CancellationToken,
    ) -> AppFuture<'a, ModelInventory> {
        Box::pin(async move {
            let instance = self
                .providers
                .get(provider)
                .ok_or(AppError::ProviderUnavailable)?;
            let empty = |origin, status| ModelInventory {
                provider: provider.clone(),
                entries: Vec::new(),
                origin,
                status,
                refreshed_at: None,
            };
            if instance.strategy == DiscoveryStrategy::UnsupportedAuth {
                return Ok(empty(
                    InventoryOrigin::Manual,
                    InventoryStatus::UnsupportedAuth,
                ));
            }
            if instance.missing {
                return Ok(empty(
                    InventoryOrigin::Live,
                    InventoryStatus::MissingCredential,
                ));
            }
            if instance.strategy == DiscoveryStrategy::Manual {
                return Ok(ModelInventory {
                    entries: instance.manual.clone(),
                    ..empty(
                        InventoryOrigin::Manual,
                        InventoryStatus::DiscoveryUnsupported,
                    )
                });
            }
            let result = tokio::select! {
                biased;
                () = cancel.cancelled() => Err(InventoryStatus::Cancelled),
                value = tokio::time::timeout(self.timeout, async {
                    let _refresh = instance.refresh.lock().await;
                    let _permit = self.admission.acquire().await.map_err(|_| InventoryStatus::RequestFailed)?;
                    let fetched = self.fetch(instance).await?;
                    let inventory = ModelInventory {
                        provider: provider.clone(),
                        entries: fetched.entries,
                        origin: InventoryOrigin::Live,
                        status: InventoryStatus::Ready,
                        refreshed_at: Some(SystemTime::now()),
                    };
                    *instance.cache.lock().map_err(|_| InventoryStatus::RequestFailed)? = Some(CachedInventory { inventory: inventory.clone(), excluded: fetched.excluded });
                    Ok(inventory)
                }) => match value {
                    Ok(value) => value,
                    Err(_) => Err(InventoryStatus::TimedOut),
                },
            };
            match result {
                Ok(inventory) => Ok(inventory),
                Err(status) => {
                    let cached = instance
                        .cache
                        .lock()
                        .map_err(|_| AppError::ProviderUnavailable)?
                        .as_ref()
                        .map(|cache| cache.inventory.clone());
                    Ok(match cached {
                        Some(inventory) => ModelInventory {
                            origin: InventoryOrigin::Cached,
                            status,
                            ..inventory
                        },
                        None => empty(InventoryOrigin::Live, status),
                    })
                }
            }
        })
    }

    async fn fetch(&self, instance: &Instance) -> Result<Fetched, InventoryStatus> {
        let config = instance
            .config
            .as_ref()
            .ok_or(InventoryStatus::RequestFailed)?;
        let mut cursor = None;
        let mut cursors = BTreeSet::new();
        let mut models = BTreeMap::<String, ModelInfo>::new();
        for _ in 0..MAX_PAGES {
            let page: Result<ModelPage, ProviderError> = match (instance.strategy, config) {
                (DiscoveryStrategy::Anthropic, ProviderConfig::Anthropic(config)) => {
                    Model::new(
                        anthropic::Models {
                            provider: config.clone(),
                        },
                        self.anthropic_http.clone(),
                    )
                    .call(cursor.clone())
                    .await
                }
                (DiscoveryStrategy::Gemini, ProviderConfig::Gemini(config)) => {
                    Model::new(
                        gemini::Models::new(config.clone()),
                        self.listing_http.clone(),
                    )
                    .call(cursor.clone())
                    .await
                }
                (DiscoveryStrategy::Ollama, _) => {
                    Model::new(
                        ollama::Models {
                            provider: instance
                                .ollama
                                .clone()
                                .ok_or(InventoryStatus::RequestFailed)?,
                        },
                        self.listing_http.clone(),
                    )
                    .call(cursor.clone())
                    .await
                }
                (DiscoveryStrategy::OpenAi, ProviderConfig::OpenAi(config)) => {
                    Model::new(
                        openai::wire::Models::new(config.clone()),
                        self.listing_http.clone(),
                    )
                    .call(cursor.clone())
                    .await
                }
                _ => return Err(InventoryStatus::RequestFailed),
            };
            let page = page.map_err(classify_error)?;
            for model in page.models {
                if !valid_field(&model.id)
                    || instance
                        .secret
                        .as_ref()
                        .is_some_and(|secret| model.id.contains(secret.expose()))
                {
                    return Err(InventoryStatus::InvalidInventory);
                }
                if let Some(existing) = models.get(&model.id) {
                    if existing != &model {
                        return Err(InventoryStatus::InvalidInventory);
                    }
                } else {
                    if models.len() >= MAX_MODELS {
                        return Err(InventoryStatus::InvalidInventory);
                    }
                    models.insert(model.id.clone(), model);
                }
            }
            match page.next {
                None => {
                    let mut entries = Vec::new();
                    let mut excluded = BTreeSet::new();
                    for model in models.into_values() {
                        if known_noncompletion(instance.id, &model.id)
                            || is_noncompletion(model.r#type.as_deref())
                        {
                            excluded.insert(model.id);
                        } else if let Some(entry) = to_entry(model) {
                            entries.push(entry);
                        }
                    }
                    return Ok(Fetched { entries, excluded });
                }
                Some(next) if valid_field(&next) && cursors.insert(next.clone()) => {
                    cursor = Some(next)
                }
                Some(_) => return Err(InventoryStatus::InvalidInventory),
            }
        }
        Err(InventoryStatus::InvalidInventory)
    }
}

fn classify_error(error: ProviderError) -> InventoryStatus {
    let status = match error {
        ProviderError::InvalidAuthentication(_) => return InventoryStatus::AuthenticationFailed,
        ProviderError::ProviderResponse(response) => response.status.map(|status| status.as_u16()),
        ProviderError::Http(error) if transport::is_invalid_continuation(&error) => {
            return InventoryStatus::InvalidInventory;
        }
        ProviderError::Http(error) => error.non_success_status().map(|status| status.as_u16()),
        _ => None,
    };
    if matches!(status, Some(401 | 403)) {
        InventoryStatus::AuthenticationFailed
    } else {
        InventoryStatus::RequestFailed
    }
}

fn is_noncompletion(kind: Option<&str>) -> bool {
    matches!(
        kind,
        Some("embedding" | "image" | "audio" | "speech" | "moderation" | "rerank")
    )
}

fn known_noncompletion(id: ProviderId, model: &str) -> bool {
    Catalog::builtin()
        .get_exact(id, model)
        .is_some_and(|spec| is_noncompletion(spec.details.kind.as_deref()))
}

fn to_entry(model: ModelInfo) -> Option<ModelEntry> {
    let completion = match model.r#type.as_deref() {
        Some("embedding" | "image" | "audio" | "speech" | "moderation" | "rerank") => return None,
        Some("chat" | "completion") => Capability::Supported,
        _ => Capability::Unknown,
    };
    let tools = match model.supports_tool_calls {
        Some(true) => Capability::Supported,
        Some(false) => Capability::Unsupported,
        None => Capability::Unknown,
    };
    Some(ModelEntry {
        id: model.id,
        completion,
        tools,
    })
}
