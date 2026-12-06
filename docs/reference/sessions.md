# Sessions reference

Conversations are saved after each turn so a restart can resume the context. Resume restores what was said and what tools returned. It never restores permission and never runs anything.

## Where and what

Files live under `$XDG_STATE_HOME/turbo-rig/` (default `~/.local/state/turbo-rig/`), in `projects/<project id>/<session>.session`, one directory per canonical project. Directories are 0700 and files 0600, owned by the current user. A file that is group or world accessible, owned by someone else, a symlink, a FIFO, or has more than one hard link is refused (`Insecure`), as is a directory with loose permissions. If the state directory, after resolving symlinks (through its longest existing ancestor), would be inside the project, persistence is switched off, and the store re-checks before every operation so a link made later is refused too (a repository must never hold conversations).

A file is a one-line header (magic, schema version, project, session, payload length and SHA-256) followed by a JSON payload: normalized history (user text, assistant text, tool calls, tool results with their status), the transcript events shown to the user, the selected model, a save sequence number and per-turn markers (`Completed`, `Interrupted`, `UnsupportedContent`). Unknown fields are rejected, so approvals, grants, tokens or any other payload cannot ride along.

The digest detects damage and partial writes. It is not authentication: someone who can write the file can recompute it. What protects a resume from a hand-edited file is structural validation (every result has a call, ids match the header, sizes are bounded) and that approvals never come from a session file.

## What is never written

Approval grants, pending approvals, OAuth state, tokens, authorization URLs and pasted redirect URLs are not part of the schema. Conversation text, tool arguments and tool output pass through the same redaction as the approval dialog (the denylist scrubber for token-shaped strings and private-key blocks, which replaces a match or withholds the whole value) before they reach disk. The denylist cannot recognise every secret: a password pasted in prose is saved. Sessions hold the user's code and tool output and should be treated as sensitive as the repository itself.

## Writing

Saves are atomic: a temp file in the same directory, `fsync`, rename, directory `fsync`. A turn saves at its start (marked `Interrupted`, so a crash mid-turn is recorded) and again when it ends. A failed save leaves the previous good copy, emits one `Error` event and is retried at the next turn. If the final directory sync fails, the outcome is `SaveUncertain` and is reported as such. A per-session `flock` (`<id>.lock`) allows one process to hold a session; a second gets `Locked`. A sequence number detects a stale writer (`Conflict`); that session then stops saving rather than overwrite newer work.

## Resuming

Resume is explicit: `turbo-rig --resume <id>` or Session > Resume in the menu. `turbo-rig --list-sessions` prints id, turn count and title for the current project.

- Loading takes the claim first and reads the snapshot under it, so a save by another process that finished just before cannot be resumed over.
- The history is checked against the window of the settings that will be in force after resume (a window shrunk since startup counts).
- The settings are loaded and the window checked before a new approval gate is built, so a refused resume announces nothing and leaves the current session, gate and sign-ins as they were.
- A file for another project is `NotFound` or `ProjectMismatch`; a damaged or oversized file is `Corrupt` or `TooLarge`; a newer schema is `UnsupportedVersion`. The running session is unchanged and the user is told to start a new one.
- Every tool call with no recorded result becomes a result with status `Uncertain`, and the model is told it may or may not have run and must not be assumed to have. If the last record was a user message with no reply, a note says the turn was cut off. Nothing is re-executed.
- Approvals come from configuration and policy as in a fresh start; a call that was approved before is asked again.
- If the restored history no longer fits the model window it is refused (`ExceedsWindow`), never truncated.
- Call ids continue after the highest saved number, so a new call never reuses a saved identity.
- A session with an `UnsupportedContent` turn (the model produced content history cannot represent) resumes still needing a new session: `NewSessionRequired` follows `SessionResumed`, and a submission gets `NewSessionRequired` again with no model call until Session > New session. A build without this marker reads such a file as `Corrupt`, so it is refused rather than made continuable.

## Retention and deletion

Nothing is deleted automatically. Session > Delete removes one session (its small empty `.lock` and `.save` coordination files stay, because unlinking a lock file that another process has open would let two of them hold the same session) (the active session cannot be deleted); removing the state directory removes them all. Loads are bounded (32 MiB by default) and listing reads headers only, at most 1000 entries scanned and 100 shown.
