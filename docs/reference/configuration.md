# Configuration

Global files live in `$XDG_CONFIG_HOME/turbo-rig/`, or `$HOME/.config/turbo-rig/` when XDG_CONFIG_HOME is unset, empty, or relative. `--config-dir` selects an absolute global directory outside the project. The project root is the nearest ancestor containing `.git` (a directory or worktree file); without Git it is `--project` or the launch directory. Project files live in `<root>/.turbo-rig/`. Project identity is its canonical path.

Effective precedence is built-in defaults, global files, approved project files, explicit environment overrides, then CLI overrides. Each named provider or MCP server replaces the entire lower-priority entry. Snapshots expose the origin of scalar settings and named entries. `--project` and `--config-dir` choose paths; this version has no command-line settings overrides.

## Files

`config.toml` accepts `approval_mode` (`ask`, `auto`, `dangerous`), `[ui]` with optional `theme`, `[selected_model]` and `[auto_model]` with `provider` and `model`, `[providers.<name>]`, and `[limits]`. Provider entries require `backend` and optionally accept `endpoint`, `credential` (an environment variable **name**, never its value), and `models` (a string array). Limits are `provider_request_seconds`, `mcp_request_seconds`, `auto_request_seconds`, `shell_seconds`, `oauth_flow_seconds`, `shutdown_grace_seconds`, `tool_output_bytes`, `file_read_bytes`, `evaluator_input_bytes`, `tool_calls_per_turn`, `control_events`, and `session_window_bytes`; all must be positive.

Example:

```toml
approval_mode = "ask"
[providers.local]
backend = "ollama"
endpoint = "http://localhost:11434"
models = ["example-model"]
[selected_model]
provider = "local"
model = "example-model"
```

`mcp.json` has a `mcpServers` object. Each entry has `transport: "stdio"` with `command`, optional `args`, `enabled`, `auth` and `credential`; or `transport: "http"` with `url`, optional `enabled`, `auth`, `credential`, `client_id`, and `redirect_uri`. Credentials are environment-variable names, not secrets. Configuration describes servers only; this task does not connect or execute them.

`permissions.toml` contains `dangerous` and an optional `[[grants]]` list. Grants carry `source_kind`, `source_id`, optional `tool`, `source_fingerprint`, and optional `schema_fingerprint`. Policy enforcement is implemented separately. `prompts/auto-approval.md` holds an optional evaluator prompt.

## Trust and saving

Project files and prompts are previewed but not applied until explicitly approved. The external global `trust.json` binds the canonical project path to a SHA-256 digest of all four relevant file contents, including their presence. Changing any invalidates trust and suspends all project settings and grants. A project cannot establish trust by editing its own files. This is not protection against a hostile process with the same user's filesystem access.

`ConfigSnapshot::revalidate` detects changes before a policy decision; callers must fail closed when it returns false or an error. `TrustStore::approve` checks that the requested digest still matches disk. `ConfigStore::save` requires the current generation and rejects observed external edits. It writes one file per save using a same-directory temporary file and atomic replacement. Project saves require existing trust and invalidate it; a caller may explicitly approve the newly previewed digest after the user consents. A lock coordinates turbo-rig writers; unrelated writers are not locked, so an external edit racing the final comparison and replacement cannot be excluded without filesystem-level compare-and-swap. This remaining race means the current save implementation does not yet satisfy the full external-race acceptance criterion.

## Environment and diagnostics

`TURBO_RIG_APPROVAL_MODE` accepts `ask`, `auto`, or `dangerous`. Explicit environment credential names referenced in settings are consumed separately by future provider/authentication code. No `.env` file is automatically loaded, including a project `.env`; if a user chooses to load one, load it into the process environment explicitly before launch. No other `TURBO_RIG_*` values are read.

`turbo-rig --check-config [--project PATH] [--config-dir PATH]` validates locally, performs no network access, and reports errors without printing configuration values. It exits nonzero for malformed files or unapplied project configuration. Trust approval UI and configuration editing UI arrive in later tasks.
