# Terminal interface reference

`turbo-rig` (the binary) enters the alternate screen, builds a `TuiApp` from the effective settings and runs `turbo_rig_tui::run_loop` against the runtime. Starting without a terminal on stdin and stdout fails with a clear message and no network access.

## Sign-in dialog

Opened by an auth-only event (`TuiApp::auth_event`, fed from `RuntimeHandle::take_auth_events`), it shows the consent address and takes the pasted redirect URL into its own hidden buffer (never the prompt editor, so it cannot reach prompt history): Enter submits as `CompleteSignIn` and clears the buffer, Ctrl-U clears, Esc cancels (`CancelSignIn`). While nothing is pasted, `c` copies the exact consent address (only that) and `v` shows it alone, unwrapped and borderless, for a Shift+drag selection (Up/Down, PgUp/PgDn, Home and End scroll an address taller than the screen, with an `Address: lines X-Y of N` line; Esc or `q` returns and Esc there does not cancel). `c` offers the address to the `Clipboard` seam (`TuiApp::with_clipboard`; the binary supplies `arboard`, the default is none) and always queues an OSC 52 sequence (`ESC ] 52 ; c ; <base64> BEL`, refused if the address has a control character) that `run_loop` writes through the backend (`BackendOutput`). The status reads "Copied to clipboard." only when the native copy succeeded; otherwise "Sent to the terminal clipboard (OSC 52); if nothing was copied, your terminal may not support it." The dialog always keeps its controls, status, paste count and error rows on screen; an address too long for the remaining rows ends with `... (v shows all, c copies it)`. A rejected paste shows the fixed reason and accepts a new one. See [how to sign in](../how-to/mcp-oauth.md).

## Structure

| Piece | Where |
| --- | --- |
| State, input handling, modal stack, hit map | `turbo-rig-tui/src/app.rs` |
| Pure layout (`compute`, `arrange`, `InspectorLayout`) | `layout.rs` |
| Inspector layout persistence (`UiStateStore`) | `ui_state.rs` |
| Drawing with `ratatui-turbovision` windows, menus, buttons and status bar | `render.rs` |
| Approval dialog and dangerous-mode confirmation | `dialogs/approval.rs` |
| Management dialogs: model picker, MCP manager, settings, permissions, and their shared sheet and field form | `dialogs/{models,mcp,settings,permissions,form}.rs`, `dialogs/mod.rs` |
| Prompt editor (grapheme aware, bounded) | `input.rs` |
| Text sanitising, width, wrapping | `text.rs` |
| Async loop over a `RuntimePort` (`RuntimeHandle` implements it) | `runner.rs` |
| Terminal guard, panic hook, `run_tui` | `turbo-rig/src/terminal.rs` |
| Private log file (0600) | `turbo-rig/src/logging.rs` |

`TuiApp::handle` returns `RuntimeCommand`s and never blocks. `TuiApp::update` applies a `RuntimeEvent`. `ApprovalRequested` carries only a call id, so the loop fetches the proposal with `RuntimeHandle::proposal` and calls `set_proposal`; a failed fetch denies the call.

## Layout

Below the menu bar the body holds the conversation and, unless hidden, the inspector; below it are the prompt, the status row (model, project, MCP, turn, activity, tokens; see Status bar below) and a key-hint row with `[Ask]` or `[ALL]`. Those rows always span the full width. Dangerous mode adds a banner. Below 60x20 only a resize prompt is shown.

What you choose is the *preferred* layout: shown or hidden, docked right or bottom, and one split fraction per dock (default 60/40, conversation first). `layout::arrange` fits it to the body and returns the effective arrangement (pane rectangles, divider, mode); drawing and the mouse hit map both use that one result.

| Fits | Mode |
| --- | --- |
| Right dock and body at least 64 columns (40 + 24) and 8 rows | side by side, vertical divider |
| otherwise, body at least 14 rows (8 + 6) and 40 columns | inspector under the conversation, horizontal divider |
| otherwise | one pane with a tab row (`Alt+1` Conversation, `Alt+2` Changes, `Alt+3` Tools) |

A bottom preference skips the first row: if it does not fit, the screen uses tabs. The conversation never gets fewer than 40 columns or 8 rows, nor the inspector fewer than 24 columns or 6 rows; a split is clamped to that. A fallback never changes the preference, so enlarging the terminal restores it. (This replaces the old fixed 100-column threshold: side by side now starts at 64 columns.)

### Window menu

`Alt+W` (between Settings and Help):

| Item | Key | Meaning |
| --- | --- | --- |
| `√ Changes / Tool details` | F6 | Show or hide the inspector; the check is shown while visible |
| `• Dock right` / `○ Dock bottom` | | Radio pair: vertical or horizontal split |
| `Resize split...` | Ctrl+F5 | Keyboard resize; disabled while the inspector is hidden or in tab mode |
| `Reset split size` | | 60/40 for the dock in use |

### Resizing

- Mouse: the two border lines the panes share are the divider. Press on it, drag (the split follows live) and release to keep the size.
- Keyboard: `Ctrl+F5` or Window > Resize split enters resize mode. Arrow keys along the split (Left/Right docked right, Up/Down docked bottom) move the divider one cell, Shift+arrow five. Enter keeps the change, Esc restores the size from before. The status row lists these keys and no other input is delivered (typing, focus, menus, mouse and paste are ignored; Ctrl+Q still exits). An approval or sign-in dialog arriving ends the mode and restores the size, as does a terminal resize that removes the split.
- Each dock keeps its own fraction, so switching dock restores that dock's last size.

### Hiding

Hiding discards no tool event or change; showing it again restores the tab and selection. Focus leaves a hidden inspector for the conversation and Tab / Shift+Tab skip it. Opening a tool call from the conversation (click its `[tool]` row) or choosing Alt+2 / Alt+3 shows it again. While hidden, the status row shows `Δ n` for changes (diff previews) not yet viewed; it clears when the inspector is shown.

### `ui-state.toml`

The preference lives in `<config dir>/ui-state.toml` (default `~/.config/turbo-rig/`; the `--config-dir` option and `XDG_CONFIG_HOME` apply as for the settings). It is per-user interface state, separate from settings and not subject to project trust.

```toml
version = 1
[inspector]
visible = true
dock = "right"          # or "bottom"
right_fraction = 600    # conversation share of the width, in thousandths
bottom_fraction = 600   # conversation share of the height
```

It is written atomically (temporary file, sync, rename) only when a change is committed: toggle, dock, reset, Enter in resize mode, or releasing a drag, and only if it differs from what was saved. A missing file means the defaults (visible, dock right, 60/40). An unreadable, corrupt, oversized (over 16 KiB), out-of-range or unknown-version file also gives the defaults, plus a fixed warning in the status row; it never blocks startup and is replaced only by the next committed change. A failed write shows `layout not saved: <reason>` and the change still applies for the session.

## Status bar

The activity field says what the running turn waits on and for how long in that phase, with a glyph that steps `.` `o` `O` `o` four times a second while a turn is active:

| Phase | Text |
|-------|------|
| Submission queued, turn not started | `Starting… 0s` |
| Request with the model | `o Waiting for model… 45s` |
| Model text streaming in | `o Model replying… 3s` |
| Tool call in the gate (policy or the Auto model) | `o Checking approval… 2s` |
| Tool call waits for you | `o Waiting for your approval… 7s` |
| Tool running | `o Running shell… 12s` (the tool's model-visible name) |
| No turn | `idle` |

When the row is too narrow, the `tokens` field is dropped first and then the model and project text is cut with `…`, so the phase and seconds stay visible; a tool name is shown at most 24 columns wide, cut with `…`. Seconds restart at each phase change and show as `2m05s` from one minute. `(+N queued)` follows when submissions wait behind the turn. The glyph and text vanish at `TurnFinished` (completed, failed or cancelled), so after Esc the row reads `idle` once the runtime reports the cancel.

The phase is derived from existing runtime events, so there is no activity event to drop or block on. Under event backpressure the row lags the runtime, never leads it. Time is a monotonic offset the loop feeds to `TuiApp::set_now`; `TuiApp::next_wakeup` says when the text next changes (the next glyph step or whole second). `run_loop` sleeps until then, so an idle interface has no timer and no frame tick, and a running one redraws only when the status text changed (the terminal then writes only the changed cells). Set `[ui] animation = false` to stop the glyph; the phase text and seconds remain, updating once a second. See [configuration](configuration.md).

## Inspector and Tool details

The inspector has two tabs, Changes (proposed and applied diffs) and Tool details. Each tool call is one row: `<marker> <glyph> <tool> <call id> - <status>`.

| Part | Meaning |
| --- | --- |
| `▸` / `▾` | Collapsed / selected and expanded (approval decision and output shown below it) |
| `✓` | ok |
| `✗` | error, denied or timed out |
| `?` | UNCERTAIN: may have run |
| `-` | cancelled or not run |
| `…` / `.` | running / waiting |

Status never depends on colour alone: the glyph and the status word are always drawn. While calls exist and none is selected, a dim line reads `Click a call or use ↑/↓ to see its details`. The first call is selected on arrival and later calls keep that selection (a new call is selected only if eviction cleared it), so the hint shows only after the selection has been cleared; the `▸` markers are what show the other rows can be opened.

Keyboard: Tab / Shift+Tab focus the inspector (or click it, or a row), Left/Right switch Changes and Tool details, Up/Down select a call, PageUp/PageDown/Home/End scroll. Clicking a row selects it.

Text colours are chosen against the background they are drawn on (editor, panel or dialog), not a fixed pairing: the first colour of each kind's preference list with a WCAG contrast ratio of at least 4.5:1 (relative luminance from the RGB values) is used, else the highest-contrast one. On the default theme's cyan panel and grey dialogs the status colours therefore fall back to blue, or black (bold for errors); the glyph and word carry the meaning.

## Keys

| Key | Action |
| --- | --- |
| Enter / Alt+Enter, Ctrl+J | Send / new line |
| Esc | Cancel the running turn (never exits) |
| Ctrl+Q, Ctrl+C | Exit (shuts the runtime down) |
| F1, F2, F3, F4, F10, Alt+P/S/M/C/T/W/H | Help, Model menu (F2 again: model picker), MCP manager, Permissions, menu bar, menus (W is Window) |
| F6 | Show or hide the inspector |
| Ctrl+F5 | Resize the split with the keyboard |
| Tab, Shift+Tab | Move focus (skips a hidden inspector) |
| PageUp/PageDown, wheel | Scroll the focused pane |

Menus: Project (Reload settings), Session (New session, Cancel turn, then Resume and Delete entries for up to six other saved sessions of this project, titled by their first message, then Exit), Model (configured models), Window (inspector toggle, dock, resize, reset; see Layout), Help (Keys). MCP lists, for each server configured for OAuth, `Sign in: <server>` when no credentials are stored (or the stored ones were rejected) and `Sign out: <server>` when they are, from configuration and stored state rather than failures seen this run (otherwise a disabled "No server needs sign-in"); `Manage servers...` (F3) is always its last entry. Model ends with `Browse models...` (F2 again opens it too). Settings has `Edit settings...` and `Permissions...` (F4). Only actions with working commands are bound.

## Management dialogs

All four share one sheet (a window with scrolling rows, a footer, wrapped buttons and hit regions) and one rule: a dialog only builds `RuntimeCommand`s; what happened is learned from the runtime's `SettingsResult { action, outcome }`. A save shows `Saved to <scope>.` only on `Ok`; an `Err` shows `Not saved: <fixed reason>` and keeps the user's edits. While a change is outstanding the dialog accepts no second change, and a multi-step change (settings file then Auto prompt; leaving dangerous mode is `SetMode` then `RevokeGrant`) sends each next command only after the previous one succeeded, naming the generation it produced; a failure drops the rest. After each result the loop fetches the runtime's `ConfigSnapshot` (`RuntimePort::settings`, then `TuiApp::set_snapshot`) so the effective values and origins shown are the runtime's, not a guess.

| Dialog | Open | Keys |
| --- | --- | --- |
| Models | F2 then F2, or Model > Browse models | type filters (provider/model), Up/Down, Enter uses the model for this session (`SelectModel`), Ctrl+R refreshes every provider (`RefreshModels`), Esc |
| MCP servers | F3, MCP > Manage servers | a add, e or Enter edit, t enable/disable, x delete (asks, `y` confirms; disconnects first), c connect, d disconnect, r reconnect, i sign in, o sign out |
| Settings | Settings > Edit settings | form: coding model, Auto model, Auto prompt (Ctrl+J newline), theme, four timeouts, and "Save to" Global or Project; Enter or Ctrl+S saves; Esc asks before discarding edits |
| Permissions | F4, Settings > Permissions | m toggles Ask/Auto (Global), Up/Down + x revoke a grant (asks), l leaves dangerous mode, a approves the project's waiting settings, or an empty untrusted project (asks) |

The picker lists each provider as its own group with its listing status (`live, N models`, or `FAILED: <reason>`, `showing the cached list`, `listing not supported`), labels entries `[live]`, `[cached]` or `[manual]`, warns `tools: unknown` or `NO tool support`, and hides models that cannot complete (a configured model the provider lists as unable to complete is not re-added as manual). A provider whose listing failed never hides another's models, and a configured model the provider did not list stays selectable as manual.

Settings rows show the effective value and its origin (`default`, `global file`, `project file`, `environment`, `command line`). Only rows changed from the shown value are sent. Project scope refuses to combine the Auto prompt with other rows in one save (each project save suspends trust). A save to Project of an untrusted project is refused by the runtime; approval is a separate action in Permissions, which previews the waiting project settings and sends `ApproveProject` with the digest it previewed. Grants are listed with breadth warnings (`WIDE`) for source-wide grants and for built-in shell and file-changing tools. The mode is always saved to Global. If the mode comes from the environment, the dialog says so and does not send a command.

The project preview shows everything the approved files would apply, nothing clipped: theme, model choices, approval mode, providers (backend, endpoint, credential variable, models), limits, every MCP server (stdio command and each argument on its own rows, HTTP URL and OAuth fields, enabled or not), grants with their breadth warnings and fingerprints, and each line of a replacement Auto prompt. Every value is quoted and escaped so it reads back to exactly one string: `\"` and `\\`, `\n` `\t` `\r`, a space as `␣`, and any other non-ASCII or hidden character (controls, ESC, bidi overrides, zero-width, homoglyph letters) as `\u{hex}`. Long values continue on indented rows of at most 52 cells, so no row wraps at any allowed size and each is a cursor stop: Up/Down, PageUp/PageDown and the mouse wheel reach all of it before approving. A preview over 128 KiB says so and `a` refuses; trim the files and reload. `y` sends the digest that was previewed when `a` was pressed; if the files changed meanwhile it refuses and asks to read the new preview. A settings snapshot older than the generation already seen is ignored. The Theme row cannot be cleared (the save contract only sets values). When both the approval mode and the dangerous flag come from the project's files, `l` refuses and explains: each project write suspends trust, so the second cannot be saved and approving afterwards would re-arm what is left; remove both from the files, then approve.

A change that cannot be handed to the runtime (full queue, stopped runtime) releases the dialog (the failure reaches the loop with an awaited send, so a busy internal queue cannot drop it) with `Not saved: ... could not be sent`, keeps the edits and drops any waiting second step, so the user can retry or close. Stdio arguments are edited as a JSON list of strings (`["--root", "a b"]`) so spaces and empty arguments survive an edit. A project with no settings files is still untrusted: Permissions shows `PROJECT NOT APPROVED` and `a` approves it as it is (the same confirmed `ApproveProject`), which is the way to a first Project save.

MCP forms accept a credential only as the NAME of an environment variable (`A-Z`, digits, `_`); anything else is refused and wiped from the screen. Names, URLs and commands are checked before anything is sent. Editing keeps fields the form does not show (OAuth client id, redirect URI, scopes). Sign-in and sign-out reuse `BeginSignIn`, `SignOut` and the existing sign-in dialog; no auth-only value passes through these dialogs or `RuntimeEvent`.

## Resumed sessions

Resume clears the view and rebuilds it from the saved transcript (display only: restored tool entries have no approval or output stream). Interrupted calls are shown as uncertain with a warning that they were not run again. A failed resume says why and keeps the current conversation. See [sessions](sessions.md).

## Approval dialog

Shows the exact proposal: source, tool, canonical path, an outside-project warning, and the diff or command. Five actions: Allow once (`o`), Deny (`d`), Always allow tool (`t`), Always allow source (`s`), Allow everything (`e`). `p` and `g` choose Project or Global scope. The default is Global while the project is untrusted (its settings were never approved, as in any fresh repository) and Project once it is trusted, so a persistent grant works without pressing `g` first. A project grant suspends project trust and denies the current call, as the dialog states; in an untrusted project the dialog says Project scope will be refused because it needs approved project settings. The scope is chosen when the dialog opens, and Project stays selectable. A refused grant keeps the call pending and the dialog open, with a fixed message in the log: untrusted project (use Global `g`), confirmation missing, settings changed on disk (reload), save failed, save uncertain (reload and inspect), approval service busy, or the call was stale or already resolved. No message includes paths or arguments. Initial focus is Deny, so a stray Enter denies. Allow everything opens a second Confirm modal that defaults to Cancel; only `y` or Enter on its Confirm button sends the command, with `confirmation: true`. Key release and repeat events never act in modals. While a modal is open nothing reaches the prompt or the menu bar except exit. Source, tool and cwd lead the scrolling details and are never cut; hidden characters in them are shown as `\u{hex}` and in the arguments as JSON `\uXXXX` escapes, so what is shown is what runs. An allowing action (`o`, `t`, `s`, `e`, Enter or a click on them) resolves only when the details are drawn and can be scrolled through: the dialog keeps at least 4 rows for source, tool, cwd, arguments and preview, and cuts the Auto reason (marked `[reason cut]`, widths measured in display columns so wide characters count double) before the details lose rows. When the details still do not fit, for example at 60x20 with an outside-project warning and a long reason, the status says `Too small: Deny only.`, allowing does nothing, Up/Down still scroll the details, and enlarging the terminal restores the actions. Deny and Esc always work. The dangerous confirmation likewise refuses `y` and Confirm if its message does not fit. Arguments larger than 128 KiB are not shown and the call can only be denied (the allowing keys and buttons do nothing; the status says `Arguments too large: Deny only.`). A diff preview over 32 KiB is cut with a note; the arguments above it are complete. When Auto declined to decide, the dialog adds `Auto passed this to you. Its stated reason (model output, not verified): "..."`, sanitized and cut to 160 characters (an `Ask` record with provenance; reasons from other sources are not shown). `ApprovalAttemptRejected` and `Ask` decisions do not dismiss the dialog; the terminal `ApprovalDecision`, a finished turn, or a missing proposal does.

## Safety properties

- All external text (model output, tool output, paths, diffs) is sanitised: C0, C1, DEL, bidi and invisible format characters are removed, tabs expanded. Joiners emoji need are kept. Text never passes through the widget crate's `~` mnemonic markup.
- An approval preview (the tool approval dialog, the project trust preview) renders everything it authorizes: nothing is clipped, hidden characters are escaped rather than removed, and what cannot be shown in full cannot be approved.
- Retention is bounded: 2000 entries, 1 MiB total, 64 KiB per entry, 512 tools, 64 KiB output per tool, 64 pending approvals (more are denied), 64 KiB prompt.
- The management dialogs, like every dialog, are hidden below the minimum size and ignore keys, paste and mouse then.
- Below the minimum size every dialog is hidden, so none accepts input (keys, paste, mouse); only exit (Ctrl+Q/Ctrl+C) and Esc (cancel the turn) work, and the dialogs are untouched when the terminal grows again.
- A Cancel invalidates `Submit`s still buffered in the frontend before it (the runtime numbers a command when its `send` is first polled, so a buffered one would otherwise start a turn after the Cancel). Proposal fetch tasks are reaped as they finish; one that panics denies its call. Model choices come from `ModelsChanged`, so Reload settings and New session refresh the Model menu.
- The loop never awaits a send inline: two pump tasks mirror the runtime's urgent and ordered lanes, so events keep draining and Cancel and approvals stay live when the ordered lane stalls. Drawing is throttled to about 30 frames per second.
- The terminal guard restores the screen on normal exit, error, panic unwind and a failed or partial enter. Tracing goes to `<config dir>/logs/turbo-rig.log`, never to the terminal.

## Known gaps

The settings dialog edits the common rows only (providers, other limits and the permission files are edited in the files, then Project > Reload settings). A key-hint bar shows F1-F4 and Esc/Ctrl+Q; F10 and Alt+letter open the menus.
