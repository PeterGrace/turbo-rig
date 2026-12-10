# Configuration

Global files live in `$XDG_CONFIG_HOME/turbo-rig/`, or `$HOME/.config/turbo-rig/` when XDG_CONFIG_HOME is unset, empty, or relative. `--config-dir` selects an absolute global directory outside the project. The project root is the nearest ancestor containing `.git` (a directory or worktree file); without Git it is `--project` or the launch directory. Project files live in `<root>/.turbo-rig/`. Project identity is its canonical path.

Effective precedence is built-in defaults, global files, approved project files, explicit environment overrides, then CLI overrides. Each named provider or MCP server replaces the entire lower-priority entry. Snapshots expose the origin of scalar settings and named entries. `--project` and `--config-dir` choose paths; `--system-prompt-file` and `--tools` are the command-line settings overrides (see [Command-line overrides](#command-line-overrides)).

## Files

Configuration and trust inputs must be regular files; symbolic links and special files (including FIFOs and devices) are rejected, including a symlinked settings or prompts directory. Each `config.toml`, `mcp.json`, `permissions.toml`, and `trust.json` is limited to 1 MiB of actual input; the prompt is limited to 256 KiB. Oversized or unsupported inputs fail without displaying their contents.

`config.toml` accepts `approval_mode` (`ask`, `auto`, `dangerous`), `[ui]` with optional `theme` and `animation` (`false` stops the moving glyph in the status bar; default `true`), `[selected_model]` and `[auto_model]` with `provider` and `model`, `[providers.<name>]`, `[limits]`, and `[agent]` with optional `tools` (`all`, the default, or `none`; any other value is invalid configuration). Provider entries require `backend` and optionally accept `endpoint`, `credential` (an environment variable **name**, never its value), and `models` (a string array). Limits are `provider_request_seconds`, `mcp_request_seconds`, `auto_request_seconds`, `shell_seconds`, `oauth_flow_seconds`, `shutdown_grace_seconds`, `tool_output_bytes`, `file_read_bytes`, `evaluator_input_bytes`, `tool_calls_per_turn`, `control_events`, and `session_window_bytes`; all must be positive.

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

`mcp.json` has a `mcpServers` object. Each entry has `transport: "stdio"` with `command`, optional `args`, `enabled`, `auth` and `credential`; or `transport: "http"` with `url`, optional `enabled`, `auth`, `credential`, `client_id`, `redirect_uri`, and `scopes`. Credentials are environment-variable names, not secrets. `auth` is `none` (default), `bearer` (token read from the `credential` variable) or `oauth` (HTTP only). Configuration only describes servers; connecting them is covered in [the MCP reference](mcp.md).

`permissions.toml` contains `dangerous` and an optional `[[grants]]` list. Grants carry `source_kind`, `source_id`, optional `tool`, `source_fingerprint`, and optional `schema_fingerprint`. Policy enforcement is implemented separately. `prompts/auto-approval.md` holds an optional evaluator prompt; see [auto-approval.md](auto-approval.md). `prompts/system.md` holds an optional system prompt for the coding model; see [System prompt and tool set](#system-prompt-and-tool-set).

## System prompt and tool set

`prompts/system.md`, in the global directory or in `<project>/.turbo-rig/prompts/`, replaces the built-in coding-agent introduction ("You are a coding agent working in the user's project...") verbatim. It follows the same rules as the evaluator prompt: a regular file (no symlink), at most 256 KiB, UTF-8; the project file takes precedence over the global one only once the project is trusted, and it is part of the trust digest, so adding or changing it suspends project settings until they are approved again. Without the file nothing changes.

Whenever tools are offered, the tool-safety guidance (calls need approval and may be refused; do not retry a denied call; verify an uncertain outcome before repeating it) is appended to the prompt, custom or not, so a custom prompt cannot drop it. `[agent] tools = "none"` offers the model no built-in and no MCP tools at all, and then a custom prompt is sent alone. The effective values and their origins are listed in the settings dialog under "Effective now".

## Command-line overrides

These apply at the highest precedence and are not saved:

- `--system-prompt-file <PATH>` uses that file as the system prompt, with the same checks as `prompts/system.md` (the final path component may not be a symlink).
- `--tools <all|none>` sets the tool set.

```sh
turbo-rig --system-prompt-file ~/bots/companion.md --tools none
```

`--check-config` validates both flags too.

## Trust and saving

Project files and prompts are previewed but not applied until explicitly approved. The external global `trust.json` binds the canonical project path to a SHA-256 digest of all five relevant file contents, including their presence. Changing any invalidates trust and suspends all project settings and grants. A project cannot establish trust by editing its own files. This is not protection against a hostile process with the same user's filesystem access.

`ConfigSnapshot::revalidate` detects changes before a policy decision; callers must fail closed when it returns false or an error. `TrustStore::approve` checks that the requested digest still matches disk. Trust records are opened without following the final symlink and must be owner-private regular files in an owner-controlled directory outside the project.

`ConfigStore::save` takes a bounded, nonwaiting lock shared by harness writers, rechecks the current generation and disk digest, and rejects detected changes. It saves one file with a same-directory temporary file, atomic replacement and directory sync, retaining the previous bytes in an owner-private backup under the global `backups/` directory. To recover, inspect the relevant backup and explicitly copy it back to the intended settings path; project trust is not automatically refreshed. A save reported as uncertain may already have replaced the file: reload and inspect before retrying. Project saves require existing trust and invalidate it (the dialogs therefore send a project save's rows together, and approval is a separate action); a caller may approve the newly previewed digest after explicit consent. Non-cooperating editors do not take the lock and can race the final comparison and rename or replace a destination directory after the last identity check; this is not a filesystem compare-and-swap guarantee.

## Environment and diagnostics

`TURBO_RIG_APPROVAL_MODE` accepts `ask`, `auto`, or `dangerous`. Explicit environment credential names referenced in settings are consumed separately by future provider/authentication code. No `.env` file is automatically loaded, including a project `.env`; if a user chooses to load one, load it into the process environment explicitly before launch. No other `TURBO_RIG_*` values are read.

`turbo-rig --check-config [--project PATH] [--config-dir PATH]` validates locally, performs no network access, and reports errors without printing configuration values. It exits nonzero for malformed files or unapplied project configuration. Project trust is approved in the Permissions dialog (F4) and settings are edited in the settings and MCP dialogs; see [the interface reference](tui.md).
