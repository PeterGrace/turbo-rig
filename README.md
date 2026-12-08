# turbo-rig

A native terminal coding harness in Rust. You describe a change; a model you choose reads and edits
the project, runs commands and calls MCP tools, and every action goes through an approval gate you
control. The interface is a retro windowed text UI drawn with `ratatui`.

Status: first release candidate. Everything below is covered by automated tests that use fake
model, MCP and OAuth services. Sign-in and tool use with Telekin, through a self-hosted
OpenAI-compatible gateway, were exercised once by hand on Linux; other services, providers,
platforms and the operating-system credential store are not verified. See
[the release evidence](docs/reference/release-evidence.md) for exactly what was and was not run.

## What it does

- Streams a model's reply and lets it use built-in tools (list, glob, search, read, edit, write
  files; run shell commands) and tools from configured MCP servers (stdio or Streamable HTTP).
- Asks before each tool call, with the exact arguments, working directory and a diff or command
  preview. You can allow once, deny, or save a tool, source or everything grant, at project or
  global scope. An optional Auto mode lets a second model screen calls (a screening aid, not a
  sandbox).
- Reads settings from global and per-project files. Project files never apply until you approve
  them, and a changed project file stops applying until you approve it again.
- Signs in to OAuth-protected MCP servers by pasted redirect address (no local web server).
- Saves each conversation privately and can resume it. Resuming never runs anything again.

## Quick start

```sh
cargo build --release            # needs a C compiler (the keyring crate is vendored)
./target/release/turbo-rig --check-config
./target/release/turbo-rig
```

Step by step, with a first configuration file: [getting started](docs/how-to/getting-started.md).

## Documentation

| Topic | Page |
| --- | --- |
| First run | [docs/how-to/getting-started.md](docs/how-to/getting-started.md) |
| Sign in to an MCP server | [docs/how-to/mcp-oauth.md](docs/how-to/mcp-oauth.md) |
| Configuration files, scopes and trust | [docs/reference/configuration.md](docs/reference/configuration.md) |
| Providers and model discovery | [docs/reference/providers.md](docs/reference/providers.md) |
| Approvals and grants | [docs/reference/approvals.md](docs/reference/approvals.md) |
| Auto approval and its limits | [docs/reference/auto-approval.md](docs/reference/auto-approval.md) |
| Built-in tools and host access | [docs/reference/tools.md](docs/reference/tools.md) |
| MCP servers | [docs/reference/mcp.md](docs/reference/mcp.md) |
| Terminal interface and keys | [docs/reference/tui.md](docs/reference/tui.md) |
| Sessions, privacy and deletion | [docs/reference/sessions.md](docs/reference/sessions.md) |
| Runtime events and commands | [docs/reference/runtime.md](docs/reference/runtime.md) |
| What was verified for this release | [docs/reference/release-evidence.md](docs/reference/release-evidence.md) |

## Safety in one paragraph

A shell command or a file edit you approve runs with your user's full access to the machine:
there is no sandbox. Approval is the control, so read the preview. Allow-everything (dangerous)
mode removes that control and shows a banner until you leave it. A terminal that closes, a
cancelled turn or an exit stops the processes turbo-rig started, but work that already reached a
remote service or a process that escaped its group cannot be taken back; such calls are reported as
uncertain and are never repeated for you.

## Development

The repository follows the workflow in [AGENTS.md](AGENTS.md); checks run through
`tools/agentic/gate.sh` (see [tools/agentic/README.md](tools/agentic/README.md)) and the `justfile`:
`just fmt lint test doc deny build-release`, or `just gate` for all of them. Default tests need
no network, secrets or keyring (the PTY tests need a Unix pseudo-terminal and `setsid`).
