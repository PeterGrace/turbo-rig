# Get started with turbo-rig

This walks from a fresh build to a first approved edit. Nothing here needs a hosted account if you
use a local model server.

## Build and check

```sh
cargo build --release
./target/release/turbo-rig --version
```

The build needs a C compiler. It needs no network at run time other than the model and MCP
services you configure.

## Write a global configuration

Global files live in `$XDG_CONFIG_HOME/turbo-rig/` (default `~/.config/turbo-rig/`). Create
`config.toml`:

```toml
approval_mode = "ask"

[providers.local]
backend = "ollama/native"
endpoint = "http://127.0.0.1:11434"

[selected_model]
provider = "local"
model = "your-model-name"
```

`backend` picks the integration. Which backends can list their models, and which need you to
name them under `models = [...]`, is in [providers](../reference/providers.md); a backend with no
listing says so in the model picker. A key for a hosted provider is given as the **name** of an
environment variable (`credential = "EXAMPLE_API_KEY"`) and read from the environment; it is never
written to a settings file, and a project `.env` file is never loaded for you.

Check it without touching the network:

```sh
turbo-rig --check-config
```

## Start in a project

```sh
cd path/to/your/project
turbo-rig
```

The project root is the nearest ancestor with `.git` (else the launch directory). Settings you put
in `<root>/.turbo-rig/` are shown but **not applied** until you approve them: press `F4`, then
`a`, review the preview and confirm. Editing those files later suspends them again. A project can
never approve itself.

## Your first turn

1. Type a request and press `Enter` (`Alt+Enter` adds a line). Pasted text has control characters
   neutralised before it is sent.
2. When the model wants to run a tool a dialog shows the source, tool, working directory and the
   exact arguments or diff. `o` allows this call once, `d` denies it (the default focus, so a stray
   `Enter` denies). `t` and `s` save a tool or source grant; `p` and `g` first choose Project or
   Global scope. In a project whose settings you have not approved (every fresh repository) the
   scope starts as Global, so `t`, `s` and `e` work at once and save to your global settings. A
   project can never approve itself: choosing Project there is refused with a message saying
   Project scope needs approved project settings, and the call stays waiting so you can press `g`
   or `o`. Once the project's settings are approved the scope starts as Project, and a Project
   grant suspends project trust and denies the current call, as the dialog says.
3. `Esc` cancels the running turn. It never exits. `Ctrl+Q` exits and stops everything turbo-rig
   started.

Keys, menus and dialogs are listed in the [interface reference](../reference/tui.md). `F2` `F2`
opens the live model picker, `F3` the MCP manager and `F4` permissions.

## Add an MCP server

In `mcp.json` next to `config.toml`:

```json
{ "mcpServers": { "files": { "transport": "stdio", "command": "example-mcp-server", "args": ["--root", "."] } } }
```

A server that needs OAuth is signed in to by pasted address: see
[sign in to an MCP server](mcp-oauth.md). Its saved sign-in lives in the operating-system
credential store; if there is none, the sign-in stays in memory for that run and the interface says
so. There is never a plaintext fallback. Sign-in and tool use with Telekin were exercised once by
hand on Linux (see [release evidence](../reference/release-evidence.md)); other services are not
verified.

## Auto approval and dangerous mode

Press `F4` then `m` for Auto: a second model you name under `[auto_model]` allows, denies or passes
each call to you. Treat it as a screening aid. It can be wrong or be manipulated by the text it
reads, and what it allows runs with your full access. Read [auto approval](../reference/auto-approval.md).

Allow-everything (`e`, then `y`) skips approval for every later call until you turn it off, and
shows `DANGEROUS MODE`. Leave it in the permissions dialog (`F4`, `l`).

## Host access, cancellation and uncertain results

The shell tool and the file tools act as your user. There is no sandbox, and paths outside the
project are allowed after you approve them (the dialog warns). Shell commands run in their own
process group with a time limit (`shell_seconds`, and a per-call `timeout_ms`); on timeout, cancel,
exit or a closed terminal that group is stopped. A process that deliberately escapes its group is
not stopped.

When a call may have taken effect but its result is not known (you cancelled after a request left
the machine, the terminal closed, the process was stopped), the result is **uncertain**. The model
is told so and is told not to repeat it blindly; turbo-rig never repeats it for you.

## Sessions

Each turn is saved under `$XDG_STATE_HOME/turbo-rig/` (default `~/.local/state/turbo-rig/`), owner
only. List and resume:

```sh
turbo-rig --list-sessions
turbo-rig --resume <id>
```

A resumed session restores what was said and what tools returned. It restores no permissions and
runs nothing; calls that had no recorded result come back as uncertain and a cut-off turn is
noted. Delete one session from the Session menu, or remove the state directory to delete all. Saved
sessions can contain your code and prompts; secrets are scrubbed on a best-effort basis only. See
[sessions](../reference/sessions.md).

## When something goes wrong

- Diagnostics go to a private log in the global directory, never over the screen.
- If the terminal is left odd after a crash, run `reset`. Normal exit, cancel, errors and a panic
  restore it; a closed terminal shuts the runtime down and stops what it started.
- Not saved? A failed session save keeps the previous copy and the conversation goes on.
