# Terminal interface reference

`turbo-rig` (the binary) enters the alternate screen, builds a `TuiApp` from the effective settings and runs `turbo_rig_tui::run_loop` against the runtime. Starting without a terminal on stdin and stdout fails with a clear message and no network access.

## Sign-in dialog

Opened by an auth-only event (`TuiApp::auth_event`, fed from `RuntimeHandle::take_auth_events`), it shows the consent address and takes the pasted redirect URL into its own hidden buffer (never the prompt editor, so it cannot reach prompt history): Enter submits as `CompleteSignIn` and clears the buffer, Ctrl-U clears, Esc cancels (`CancelSignIn`). A rejected paste shows the fixed reason and accepts a new one. See [how to sign in](../how-to/mcp-oauth.md).

## Structure

| Piece | Where |
| --- | --- |
| State, input handling, modal stack, hit map | `turbo-rig-tui/src/app.rs` |
| Pure layout (`compute`) | `layout.rs` |
| Drawing with `ratatui-turbovision` windows, menus, buttons and status bar | `render.rs` |
| Approval dialog and dangerous-mode confirmation | `dialogs/approval.rs` |
| Prompt editor (grapheme aware, bounded) | `input.rs` |
| Text sanitising, width, wrapping | `text.rs` |
| Async loop over a `RuntimePort` (`RuntimeHandle` implements it) | `runner.rs` |
| Terminal guard, panic hook, `run_tui` | `turbo-rig/src/terminal.rs` |
| Private log file (0600) | `turbo-rig/src/logging.rs` |

`TuiApp::handle` returns `RuntimeCommand`s and never blocks. `TuiApp::update` applies a `RuntimeEvent`. `ApprovalRequested` carries only a call id, so the loop fetches the proposal with `RuntimeHandle::proposal` and calls `set_proposal`; a failed fetch denies the call.

## Layout

At least 100 columns: conversation (3/5) and inspector (2/5) side by side. Narrower: one pane with a tab row (`Alt+1` Conversation, `Alt+2` Changes, `Alt+3` Tools). Below 60x20 only a resize prompt is shown. Below the panes: prompt, status row (model, scope, MCP, turn, state, tokens) and a key-hint row with `[Ask]` or `[ALL]`. Dangerous mode adds a banner.

## Keys

| Key | Action |
| --- | --- |
| Enter / Alt+Enter, Ctrl+J | Send / new line |
| Esc | Cancel the running turn (never exits) |
| Ctrl+Q, Ctrl+C | Exit (shuts the runtime down) |
| F1, F2, F10, Alt+P/S/M/C/H | Help, Model menu, menu bar, menus |
| Tab, Shift+Tab | Move focus |
| PageUp/PageDown, wheel | Scroll the focused pane |

Menus: Project (Reload settings), Session (New session, Cancel turn, then Resume and Delete entries for up to six other saved sessions of this project, titled by their first message, then Exit), Model (configured models), Help (Keys). MCP lists, for each server configured for OAuth, `Sign in: <server>` when no credentials are stored (or the stored ones were rejected) and `Sign out: <server>` when they are, from configuration and stored state rather than failures seen this run (otherwise a disabled "No server needs sign-in"); Settings is a disabled entry that says it is not available yet; only actions with working commands are bound.

## Resumed sessions

Resume clears the view and rebuilds it from the saved transcript (display only: restored tool entries have no approval or output stream). Interrupted calls are shown as uncertain with a warning that they were not run again. A failed resume says why and keeps the current conversation. See [sessions](sessions.md).

## Approval dialog

Shows the exact proposal: source, tool, canonical path, an outside-project warning, and the diff or command. Five actions: Allow once (`o`), Deny (`d`), Always allow tool (`t`), Always allow source (`s`), Allow everything (`e`). `p` and `g` choose Project or Global scope (default Project; a project grant suspends project trust and denies the current call, as the dialog states). Initial focus is Deny, so a stray Enter denies. Allow everything opens a second Confirm modal that defaults to Cancel; only `y` or Enter on its Confirm button sends the command, with `confirmation: true`. Key release and repeat events never act in modals. While a modal is open nothing reaches the prompt or the menu bar except exit. `ApprovalAttemptRejected` and `Ask` decisions do not dismiss the dialog; the terminal `ApprovalDecision`, a finished turn, or a missing proposal does.

## Safety properties

- All external text (model output, tool output, paths, diffs) is sanitised: C0, C1, DEL, bidi and invisible format characters are removed, tabs expanded. Joiners emoji need are kept. Text never passes through the widget crate's `~` mnemonic markup.
- Retention is bounded: 2000 entries, 1 MiB total, 64 KiB per entry, 512 tools, 64 KiB output per tool, 64 pending approvals (more are denied), 64 KiB prompt.
- Below the minimum size every dialog is hidden, so none accepts input (keys, paste, mouse); only exit (Ctrl+Q/Ctrl+C) and Esc (cancel the turn) work, and the dialogs are untouched when the terminal grows again.
- A Cancel invalidates `Submit`s still buffered in the frontend before it (the runtime numbers a command when its `send` is first polled, so a buffered one would otherwise start a turn after the Cancel). Proposal fetch tasks are reaped as they finish; one that panics denies its call. Model choices come from `ModelsChanged`, so Reload settings and New session refresh the Model menu.
- The loop never awaits a send inline: two pump tasks mirror the runtime's urgent and ordered lanes, so events keep draining and Cancel and approvals stay live when the ordered lane stalls. Drawing is throttled to about 30 frames per second.
- The terminal guard restores the screen on normal exit, error, panic unwind and a failed or partial enter. Tracing goes to `<config dir>/logs/turbo-rig.log`, never to the terminal.

## Known gaps

No in-app way to leave dangerous mode (edit the settings, then Project > Reload settings). MCP and Settings dialogs, F3 and F4 arrive with the T11 dialogs.
