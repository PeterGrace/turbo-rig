# Model providers

A provider is a named instance: `backend` selects a Rig 0.47.2 integration,
`endpoint` optionally overrides its base URL, `credential` names an environment
variable (not its contents), and `models` supplies explicit IDs only when
discovery is unsupported. Names remain distinct even when backends match.
Use fully qualified selections where Rig reports a vendor ambiguity, such as
`ollama/openai` and `ollama/anthropic`. Model selections pair an alias and ID.

## Rig registry matrix

`completion` below means Rig's registered completion wire is used, not that a
remote account or model is known to support tools. `Bearer` is the Rig dialect's
API-key header; `optional bearer` allows a local server without a key. The
configured credential reference is the only environment key consulted.
`OpenAI page` means Rig sends that dialect's `/models` route and reads one page;
the SDK does not expose continuation for these wires, so completeness cannot be
promised. A compatible endpoint can reject that route: this is an error, not
permission to substitute manual IDs.

| Backend selections | Authentication | Completion | Discovery |
| --- | --- | --- | --- |
| `openai/openai` | Bearer | Rig Responses | OpenAI page |
| `azure.openai/openai` | `api-key` | Rig Azure deployment | Manual: deployment-specific, no common listing |
| `deepseek/openai`, `groq/openai`, `hyperbolic/openai`, `mira/openai`, `perplexity/openai`, `together/openai`, `huggingface/openai`, `mistral/openai`, `openrouter/openai`, `venice/openai`, `doubleword/openai`, `zai/openai`, `minimax/openai`, `moonshot/openai`, `xiaomimimo/openai`, `cohere/openai`, `opencode/openai`, `opencode-go/openai`, `xai/openai` | Bearer; OpenCode Go also sends Rig's session header | Each Rig dialect and its route | OpenAI page |
| `llamacpp/openai` | Optional bearer | Rig llama.cpp chat | OpenAI page |
| `anthropic/anthropic`, `zai/anthropic`, `minimax/anthropic`, `moonshot/anthropic`, `xiaomimimo/anthropic` | `x-api-key` | Rig Messages | Messages pages (`after_id`); remote support varies |
| `opencode/anthropic`, `opencode-go/anthropic` | `x-api-key` | Rig Messages | Manual: Rig documents no Messages listing |
| `gcp.gemini/gemini` | `x-goog-api-key` | Rig GenerateContent | Gemini pages (`pageToken`) |
| `ollama/openai` | Optional bearer | Rig Ollama-compatible `/v1/chat/completions` | Native `/api/tags` |
| `ollama/anthropic` | Optional bearer | Rig Ollama-compatible `/v1/messages` | Native `/api/tags` |
| `ollama/native` | Optional bearer | Rig native `/api/chat` | Native `/api/tags` |
| `chatgpt/openai`, `copilot/openai` | Subscription OAuth/session authentication unsupported | Unavailable | Unsupported authentication |

The Ollama endpoint is the daemon base, without `/v1`. Azure requires its own
resource endpoint; this configuration uses Rig's API-key header, not Azure bearer
tokens. `ollama/native` is a local alias for Rig's native Ollama wire, not a
`ProviderId::all()` selection.

Rig also knows `voyageai` (embedding/reranking only) and catalog-only
`aws_bedrock`, `vertexai`, `gemini-grpc`, and `candle` (companion crates); these
are not registered completion backends here. No subscription OAuth or new
provider SDK is included.

## Refresh and limits

The model picker (F2 then F2) sends `RefreshModels` for every configured alias and shows each alias's own result as a `ModelInventory` event; a provider the runtime cannot reach reports `RequestFailed` with no entries and never replaces another's list. See [the interface reference](tui.md).

Each alias refreshes independently under its configured provider deadline and
cancellation token. Refreshes for one alias are serialized; at most eight
provider requests run concurrently, and admission waits share the same deadline
and cancellation. Listing follows at most 64 cursors, rejects repeated or
missing continuation cursors and conflicting IDs, and retains at most 4096
entries from up to 2 MiB per page.
The configured registry accepts at most 64 providers and 4096 manual IDs per
provider; IDs, aliases, endpoints and cursors are limited to 1024 bytes.

A successful refresh is `Live`. On a later failure its last successful entries
remain `Cached`, with the failure status and original refresh timestamp. A
backend without discovery returns `Manual` entries and an explicit unsupported
status; missing credentials and 401/403 are failures, not manual fallback.
Responses and provider errors are not copied into inventory diagnostics. Completion
error bodies and response headers are discarded; recognized in-band errors are
blocked before Rig can log their contents. Streaming completion frames are
bounded to 2 MiB, and provider request IDs are not retained. For NDJSON,
the bound counts each line's wire bytes excluding its LF or CRLF terminator.
For SSE, Rig bounds bytes held while parsing an event: unfinished line bytes,
decoded data and its joining newline, event type, and retained event IDs. For a
single ASCII `data: ` line without event or ID fields split before its line
terminator, the largest accepted line is 2 MiB including `data: ` and the JSON,
excluding CR/LF separators; larger accumulated lines are rejected.

Known non-completion types from listings or exact Rig catalog matches are filtered;
other model types remain unknown. A single-page listing is not an allowlist:
omitted IDs may still be selected unless known to be non-completion.
Rig's listings usually do not report tool support, so `Unknown` must be shown as
a warning and does not claim a model can use tools. Gemini's Rig listing drops
`supportedGenerationMethods`, so those entries cannot be filtered by it. A
successful listing is not proof that inference, tools, or a specific model works.
