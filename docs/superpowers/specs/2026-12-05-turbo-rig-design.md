# turbo-rig: native retro coding harness

Status: design approved by the user; implementation planning authorized, product implementation
not yet authorized. The user also approved native Rust tests plus property tests and OS
credential-store persistence for OAuth with a session-only fallback.

## Intent and decisions

Build an agentic coding harness with a fun Turbo Vision presentation, using Ratatui,
PeterGrace/ratatui-turbovision widgets, and Rig's library crates. It must be useful for real
repository work, not merely a chat demo with retro borders.

Confirmed requirements:

- Native harness, not a wrapper around the Rig coding-agent process.
- Configurable MCP servers in the first working release, including remote HTTPS servers.
- MCP OAuth, tested for compatibility with Telekin at `https://app.telekin.ai/mcp`.
  Telekin is a compatibility target, not a special case or a default connection made without setup.
- OAuth completion accepts the full browser redirect URL pasted into a TUI input.
  An automatic local callback listener is optional if inexpensive, not a release requirement.
- Configurable model providers backed by Rig, with a picker querying their available models.
- Approval actions: allow once, deny, always allow this tool, always allow this tool source,
  and explicitly dangerous always allow everything.
- Auto approval uses a dedicated model call with a configurable prompt.
- Global settings under `~/.config/turbo-rig/` and project settings under `./.turbo-rig/`.

The concrete design choices below were accepted with the user's approval of this document.
Execution still requires the workflow and technical prerequisite checks at the end.

## Goals, non-goals, and failure conditions

First release: one foreground coding agent per session; streamed conversation; built-in file and
shell tools; inspectable changes and tool output; cancellation; model selection; configurable MCP;
OAuth; approval modes; basic session persistence and resume.

No embedded full editor, browser UI, multi-agent orchestration, vector database, plugin ABI,
background task scheduler, or automatic Git commit/push/merge. No claim of sandbox isolation.
Supporting arbitrary Rig providers does not mean presenting every non-chat modality as a coding
model, nor does it mean every provider exposes a model-discovery API.

Failures include a static mock UI presented as working software, hardcoded provider/model or
Telekin logic, tool execution bypassing approval, silent MCP disconnection, logging credentials,
and a UI that blocks while the model, OAuth flow, or command runs.

## Approaches

1. **Selected: native library-based harness.** Rig handles model protocols and agent primitives;
   turbo-rig owns orchestration, policy, configuration, MCP lifecycle/authentication, and the TUI.
   More integration work, but exact control over approval and OAuth behavior without subprocess
   protocol constraints. The user chose this approach.
2. **Rejected: wrap the Rig coding-agent process.** Reuses an existing agent but couples approvals,
   OAuth, and custom interaction to that process's protocol or upstream changes.
3. **Rejected earlier: turbo-tui renderer.** A separate UI stack, not a Ratatui theme. The user's
   own ratatui-turbovision crate provides native Ratatui widgets and semantic styles instead.

## Grounding and dependency strategy

Inspected local Rig revision `254669c6260d3c599ab76c42b633d52f3fd2a913` identifies version 0.47.2,
Rust minimum 1.97.1, `rig-core` model listing, and the `rig-rmcp` bridge over rmcp 3.9.
The inspected widget revision is `90d0b638d893054ee641c1f08e918b939a90a4fe`: Rust minimum 1.88,
`ratatui-core` 0.1.2, with Ratatui 0.30.2/crossterm 0.29 used by its demo.
The installed Rust is 1.100.0. These are reconnaissance facts, not verified build compatibility.

Sources: Rig `Cargo.toml`, `crates/rig-core/src/client/{openai,anthropic,gemini,ollama}.rs`,
`crates/rig-core/src/model/listing.rs`, `crates/rig-rmcp/src/lib.rs`, and
`plugins/rig-mcp-client/README.md`; widget `Cargo.toml`, `README.md`, and `src/lib.rs`.
The Rig coding-agent MCP plugin documents that OAuth is unsupported; do not inherit that limit.

Use compatible released Rig crates when their APIs match; otherwise pin an explicit upstream
revision and document why. Pin the widget crate to an explicit Git revision for reproducible
builds; a developer-local path override may be used locally, never a mandatory sibling checkout.
Resolve versions and inspect OAuth SDK support before the implementation plan fixes exact APIs.
Do not fork Rig or modify the sibling repositories as part of this project.

## Workspace and runtime boundaries

- `crates/turbo-rig`: thin startup, arguments, configuration paths, logging, signals, terminal guard.
- `crates/turbo-rig-core`: reusable configuration, model registry, conversation/session state,
  built-in tools, approval engine, MCP manager, OAuth flow, and runtime orchestration.
- `crates/turbo-rig-tui`: Ratatui rendering, input, focus, menu/dialog state, hit testing.

Root Cargo workspace owns dependency versions, lints, edition, and toolchain requirements.
Use Tokio; the TUI sends typed commands and consumes bounded typed event channels. Only the UI
owns terminal drawing. Rendering performs no network, filesystem, or process waits.

Core events include text deltas, tool proposal/start/output/finish, approval requests, model/MCP
status, authentication progress, session updates, and errors. Correlation IDs connect proposals,
results, and UI decisions. Backpressure may coalesce render/text updates, never lose approvals or
terminal tool outcomes. Bound captured output and fetch detailed history on demand.

Keep the Rig-specific types at the provider/agent boundary. All built-in and MCP tool calls pass
through the same approval-enforcing wrapper before invoking their actual implementation. Verify
this against the chosen Rig execution API; no direct executor is handed to the agent alongside
its guarded version. One active turn at a time; configuration/model changes apply at turn
boundaries. Configuration changes invalidate affected pending approvals.

Cancellation stops further tool starts, interrupts the model stream, rejects pending approvals,
and terminates only owned command process groups with bounded TERM/KILL cleanup. A dispatched
remote write may already have happened: report cancellation/unknown outcome rather than promising
rollback or automatically retrying it.

## Configuration, identities, and trust

Proposed files in both settings roots:

- `config.toml`: UI preferences, provider entries, selected model, limits, and approval mode.
- `mcp.json`: named `mcpServers` entries for stdio and Streamable HTTP, enable/disable, authentication
  mode, and references to credentials. No secrets in project files.
- `permissions.toml`: user-created tool/source grants and the explicit dangerous bypass setting.
- `prompts/auto-approval.md`: optional configurable evaluator prompt.

Precedence: built-in defaults, global files, trusted project files, `TURBO_RIG_*` environment
(and explicitly loaded `.env`), then CLI flags. Document all supported environment variables in
`.env.example`. Merge named provider/server entries by name as whole entries, not field-by-field,
to avoid combining one endpoint with another entry's credential reference. Other scalar settings
use the higher-precedence value. Show effective values and their origin in Settings.

Project root is the nearest ancestor with `.git` (directory or worktree file); absent Git, use
an explicit `--project` directory or the launch directory. Do not discover configuration outside
that root. Global configuration follows `XDG_CONFIG_HOME`, defaulting to `~/.config`.

A project file cannot establish its own trust. Before applying any project configuration, show
its proposed changes for explicit approval. Record trust outside the repository, keyed by
canonical project path and a digest of relevant settings/prompt contents; changes invalidate
trust. In particular, do not auto-launch repository-defined stdio commands, redirect credentials,
load repository prompts into Auto, or adopt always-allow rules before approval.

Settings writes and persistent grants have an explicit Project/Global scope choice, defaulting
to Project. A project save invalidates trust; a separately consented approval updates its trust record. Approval
UI inputs are not agent tools; the coding agent cannot grant itself permissions by editing files.
Recheck trusted configuration before every tool-policy decision and hold changes until the
current turn is stopped or completed. Any out-of-band modification to project settings, prompts,
or permission files suspends affected project grants until the user approves the new digest;
last-known trusted values must not be mixed with new permission entries. Only an explicit UI
save/approval refreshes that digest. Legitimate persistent grants survive restarts while the
trusted digest matches. Store the trust record outside the repository. This prevents ordinary
repository edits from self-authorizing through the configuration loader, not a hostile process
with the same user's filesystem authority: unrestricted shell access can tamper with user state,
and this design does not claim resistance to that or OS confinement.

> **Corrected (issue #5).** 2026-12-05: Harness saves serialize using a bounded lock, recheck the loaded generation and current disk digest, preserve an owner-private recoverable previous version, and atomically replace one file. Non-cooperating editors do not take this lock and can race the final check and rename or replace a directory after the final identity check; this is not a filesystem compare-and-swap guarantee. The user explicitly approved this boundary. Project saves require separate explicit approval of the resulting digest; neither a save nor recovery auto-approves project configuration.

Model provider identity and tool source identity are separate. A tool identity includes source
kind, stable source ID, and tool name; source grants bind to an endpoint/launch-config fingerprint.
Changing that endpoint, launch command, or credential binding invalidates the source's grants.
Tool-specific grants also bind the reviewed schema/description fingerprint. Newly discovered tools
of an explicitly trusted source inherit its source-wide grant; show that breadth when granting it.
Untrusted MCP annotations such as read-only hints cannot grant permission.

## Models and provider picker

Use Rig's provider integrations; do not implement model HTTP protocols afresh. Initial adapter
coverage follows Rig's completion-capable integrations, with a visible supported-provider list
and explicit unsupported messages rather than silently substituting an OpenAI-compatible client.
The implementation plan must inventory supported Rig integrations and map configuration and
listing capabilities before calling coverage complete.

Configured providers have a stable name, Rig backend kind, optional base endpoint, credential
reference, and optional explicit model IDs. Query each provider independently with deadlines and
cancellation; paginate using its listing API. A failed provider must not blank healthy lists.
The picker groups/filter-searches by provider and model, supports Refresh, and labels live,
cached, and manually configured entries. Missing listing support permits explicit model IDs;
auth failures stay errors, never an unlabeled static catalog fallback.

Prefer advertised chat/completion/tool-capable models. Unknown capabilities remain visibly
unknown; permit explicit selection with a warning and surface unsupported tool-call errors.
Non-chat models are not coding choices. Selecting a different provider during a conversation
rebuilds provider requests from normalized conversation records; unsupported history content
requires an explicit new session rather than silent context loss.

The Auto evaluator has its own configured provider/model selection; it may use the same endpoint
as the coding model but runs as a separate request without tools or the full conversation.
Provider API keys are the initial model-auth route; model-provider subscription OAuth is not
implied by the separate requirement for MCP OAuth.

## MCP manager

Support configured stdio and HTTPS Streamable HTTP servers. Legacy standalone SSE transport is
out of scope initially. Entries can be added, edited, enabled, disabled, connected, disconnected,
and reauthenticated in the TUI without recompilation. Apply changes at safe turn boundaries.

Lifecycle: disabled, disconnected, connecting, authentication required, connected, or failed,
with safe error details and retry. Initialize protocol, list all tool pages, wrap tools with
source-qualified identities, and expose them to Rig. Never silently truncate, collide, or rename
identities ambiguously. Reconcile server tool-list notifications; remove lost tools from future
requests. A pending call is bound to the connection/config generation used for its approval.
Resources/prompts are not required as separate browsing interfaces in the first release; tool
support, including structured/text tool results, is required. Unsupported result content must
be reported, not silently discarded or executed.

Connection/listing calls have deadlines and bounded retries. Do not automatically replay a
possibly executed tool call after reconnect. Stdio stderr cannot corrupt the TUI and is retained
only in bounded, sanitized diagnostics. Stop only child processes owned by this harness.

## OAuth flow

Use the MCP authorization specification and SDK support where available, not Telekin-specific
endpoints. Discover protected-resource and authorization-server metadata; support a standards-
compatible public client with authorization-code PKCE S256 and random state. Allow an explicitly
configured client ID; use dynamic registration or other supported client metadata mechanisms
only where the server supports them. Unsupported registration/redirect arrangements produce an
actionable setup error, never a pasted-token or disabled-validation workaround.

Flow: select server, Sign in, open/copy authorization URL, authenticate in browser, paste full
redirect URL into the modal, validate, exchange code, save credential, reconnect/list tools.
Pasting the response completes an authorization-code exchange, not merely a settings check.

A manual redirect still needs a redirect URI accepted by the server and client registration.
Make it configurable per authentication setup: an accepted HTTPS URI or an HTTP loopback URI,
with the exact value shown before consent. Prefer a loopback URI for native public clients where
supported; without a listener the browser may show a connection error, but its address contains
the callback URL. Do not send a code to a third-party HTTPS callback merely for convenience:
that URI must belong to an explicitly trusted client setup. If Telekin needs a different
standards-compatible accepted URI or client-registration setup, accommodate it without changing
paste completion or validation. If no suitable redirect/client arrangement is available, Telekin
compatibility is a release blocker; do not silently drop either OAuth or paste support.
Check callback scheme/host/port/path against the pending flow, state, expected issuer where
supplied, code/error parameters, expiration, and single use. Bind code exchange to the originating
server, authorization server, redirect URI, and verifier. Never fetch the pasted URL.

An automatic loopback listener is optional and must use the same validation path, bind only to
loopback, and have bounded lifetime. Do not require a browser on the machine running the TUI;
copy/open URL and paste completion also support an SSH workflow.

Treat discovery as an untrusted network boundary. Validate metadata and advertised issuer;
follow only the intended authorization/token origins, bound redirects and response sizes, and
never forward existing credentials to unrelated origins. Local HTTP is limited to explicit
loopback development endpoints. TLS errors are not bypassed.

Keep tokens out of model context, session logs, project files, diagnostics, and crash output.
Retain verifier/state only while a flow is pending, clear pasted callbacks from UI/history, and
mark sensitive types for redacted Debug. Serialize refresh per credential identity, persist
rotation atomically, and ask for sign-in on revoked refresh credentials. Logout clears local
credentials and disconnects; attempt revocation only if supported and explicitly requested.

Proposed token persistence is a system credential store; without one, use session-only tokens
and say that restarting needs sign-in. Never silently fall back to plaintext project storage.
The user approved this exception to the template's secrets-only-in-`.env` policy; apply the
narrow exception in repository guidance during the first implementation task.

## Approval policy and Auto mode

All tool calls, including reads and MCP tools, enter one policy pipeline. Default is Ask; users
can choose Auto or explicitly enable dangerous bypass. A deny is for the current call, not an
unrequested permanent deny-list feature.

Order: cancellation/config identity checks, explicit dangerous bypass, matching user-created
tool/source grant, then Ask or Auto. A source-wide grant intentionally covers all that source's
tools, including future discoveries; a shell-tool grant intentionally covers arbitrary shell
commands. Warn about both in the approval dialog. Neither mode bypasses credential checks,
argument validation, process timeouts, or runtime correctness checks.

The dialog shows tool source/name, actual arguments, working directory, proposed diff when
applicable, and scope for persistent grants. Actions: Allow once, Deny, Always allow this tool,
Always allow this source, Allow everything (dangerous). Last action requires a separate explicit
confirmation; show a persistent banner while enabled and an accessible way to revoke grants.
Approvals bind to exact call ID, arguments, tool/config fingerprint, and project; changed input
requires a new decision. One action never approves other queued calls implicitly.

Auto uses one dedicated tool-less request per otherwise unapproved tool call, not merely calls
named shell. The configurable prompt receives structured, delimited data: source identity,
server-supplied description labeled untrusted, actual arguments/command, working directory,
relevant paths/diff, and the user's current task as untrusted context. Do not give it credentials,
OAuth URLs, execution capability, or entire transcripts. If safe redaction removes information
needed to judge a call, ask the user rather than guessing.

Require structured `allow`, `ask`, or `deny` plus a bounded short reason. Allow proceeds only for
the evaluated call, never creates a grant; deny returns a refusal to the coding agent; ask opens
the normal dialog. Timeouts, cancellation, malformed output, unavailable models, or uncertain
results fall back to asking, never automatic allow. Bound prompt size and duration; if the
proposal cannot fit without losing security-relevant information, ask. Display decision/reason
and record sanitized provenance, evaluator model, and prompt digest.

The model judgment is fallible and vulnerable to adversarial content. It is a convenience filter,
not proof that a command is safe. Trust granted tool implementations, but treat their descriptions
and results as untrusted input. Do not claim OS sandboxing or reliable prevention of data loss.

## Coding tools and sessions

Initial built-ins: list directory, glob, search, read file, exact-text edit/create file, and shell
command. Resolve paths against the project root; accesses outside it and symlink escapes must be
explicit in the approval presentation. Read results are bounded; binary/oversized content is
reported rather than shoved into context. Exact edits fail on missing/ambiguous matches. Write
changes atomically where feasible and emit before/after diff events.

Shell receives explicit cwd, timeout, and output bounds, runs in an owned process group, streams
sanitized output, and reports exit/timeout/cancel separately. Shell can access the host beyond the
project and is not a confinement boundary. Escape terminal control sequences from external output
before rendering. File or command failures become structured tool results the model can handle.

**Accepted T04 boundaries (2026-12-05, issue #7):** If the OS cannot confirm leader/group
ownership before TERM or KILL, stop unsafe numeric group signalling. Prominently report
`cleanup_uncertain`, retain the structured result, and drain the worker within a bound; surviving
descendants may require operator intervention. Never claim successful cleanup or automatically
replay the command. Unconditional cleanup under lost ownership is not required. Force persistent
wait errors through the real execution path at both stages with an owned descendant and an
unrelated process, verify residual state and safety, then clean only fixture-owned processes.

Search/glob ignore filtering is a convenience, not a security boundary. Matchers and digests must
use the same captured bytes; record and revalidate effective system/global/repository/worktree
Git config, global excludes, and `info/exclude` absence/presence (unsupported config fails
closed). Earlier capture-to-parse and missing-input revalidation gaps are bugs, not accepted
limits. Only the unavoidable final-validation-to-return race with noncooperating writers is
accepted; do not claim transactional ignore security.

Use Rig's streamed agent/tool loop with a configurable turn/tool budget. On context exhaustion,
stop with a recoverable error; automatic lossy compaction is out of scope. Do not resend uncertain
writes after a network retry. User text sent during an active turn is queued, not a concurrent
turn; Escape cancels and a second explicit action exits.

Store versioned normalized session records and visible events in owner-private global state,
keyed by canonical project identity, with atomic save and bounded history loading. Resume restores
conversation context and UI history, not old approvals or in-flight tool calls. Mark interrupted
calls uncertain and require a new explicit action to repeat. Session persistence excludes auth
and application credentials; user code/tool content may still be sensitive, so document local
retention, offer deletion, and do not promise perfect arbitrary-secret detection.

## Terminal interaction

Use the widget crate's actual semantic styles, menu/status bars, windows, inputs, buttons, and
hit testing. turbo-rig owns focus, events, stacking, and interaction; the widgets do not supply a
window manager or event loop. Proposed first layout (not a full editor):

```text
 Project   Session   Model   MCP   Settings   Window   Help
+ Conversation ----------------+ Changes / Tool details --------+
| streamed assistant/user text | selected diff, call or output   |
| approval events and reasons  |                                  |
+-----------------------------+----------------------------------+
| > multiline prompt                                              |
+-----------------------------------------------------------------+
 F1 Help  F2 Models  F3 MCP  F4 Permissions  Esc Cancel  [Ask/Auto/ALL]
```

Conversation is primary; the inspector (Changes and Tools tabs) is a window the user can show or
hide (F6), dock right or bottom, and resize. Menus are Project, Session, Model, MCP, Settings,
Window, Help; Window holds the inspector toggle, the dock choice, `Resize split...` (Ctrl+F5) and
`Reset split size`. What the user chose is the *preferred* layout (visible, dock, and a split
fraction per dock, default 60/40); one pure function fits it to the terminal and returns the
effective arrangement (pane rectangles, the divider and a mode: split right, split bottom, tabs or
hidden) that both drawing and hit maps use. The conversation keeps at least 40 columns or 8 rows
and the inspector at least 24 columns or 6 rows. A right dock that cannot meet both column
minimums falls back to bottom, and a bottom dock that cannot meet both row minimums falls back to
one primary pane with inspector tabs; a fallback never changes the preference, so a larger
terminal restores it. The divider resizes by mouse drag or keyboard resize mode (arrows move one
cell, Shift+arrow five, Enter keeps, Esc restores; no other input is delivered meanwhile). Hiding
discards nothing: focus leaves the inspector, Tab skips it, opening a tool event shows it again,
and the status row counts changes not yet viewed. The preference is per-user UI state in
`ui-state.toml` beside the settings (versioned, written atomically on committed changes only; a
missing, unreadable or unknown-version file gives the defaults and a status warning, never a
failed start). Support keyboard navigation, Tab/Shift-Tab focus, menu accelerators, scrollback,
and basic mouse hits.
A terminal resize updates both rendering and hit regions; too-small screens (below 60x20) show a
resize prompt.
Modals block background input. OAuth callback fields use bracketed paste and do not enter prompt
history. Settings/MCP/model dialogs must perform real operations, not placeholder actions.

Status shows active provider/model, project, connection count, session, activity, and approval
mode. Token/cost totals are shown only when reported or computable from known pricing, otherwise
unavailable; no fabricated estimates. Use a terminal restore guard on normal exit and errors.
Interactive diagnostics use tracing to a private log rather than writing over the alternate
screen; non-interactive diagnostics go to stderr.

## Verification and acceptance

No live credentials or paid inference in the default suite. Use fake provider/MCP/OAuth services,
controlled process fixtures, and TestBackend buffers. Every test has deterministic synchronization
and bounded waits. Prefer useful property tests where tooling policy permits them.

Required acceptance evidence:

1. Fresh configured launch streams a coding response; model can read, edit, and test a fixture
   repository through the same guarded executor, with real diff/output events.
2. Global/project precedence, origin display, project trust, invalidation, scope writes, and
   config errors are covered. Malicious project files cannot self-authorize execution.
3. Provider listings are paginated/cancellable, failures isolated, unsupported discovery explicit,
   and model selection reaches the selected Rig provider without hardcoding one model.
4. Configured stdio and HTTP MCP fixtures initialize, list paginated tools, dispatch through
   approvals, handle tool changes/loss, and clean up owned processes without replaying writes.
5. OAuth fixture covers success by pasted URL, state/issuer/redirect mismatch, replay, expired
   flow, denied consent, refresh rotation/concurrency, and secret-safe persistence/logging.
   User-assisted Telekin OAuth smoke test is separate and must not be claimed without evidence.
6. Approval matrix covers once/deny/tool/source/global grants, exact-call binding, revocation,
   changed source/schema/config, dangerous confirmation/banner, and Ask/Auto/bypass precedence.
7. Auto fixture tests allow/ask/deny, malformed/refused/timeout responses, oversized proposals,
   adversarial data, and absence of recursive tool execution or credential exposure.
8. Terminal buffer/input tests cover menus, model/MCP/settings/approval/OAuth modals, scrollback,
   narrow layouts, Unicode, paste, resize hit maps, sanitization, cancellation, and restore paths.
9. Resume restores model context, never executes interrupted work, and rejects unsupported or
   corrupt session versions safely. Cancel/timeout/error tests assert actual outcomes.

Before shipping: configured gates for fmt, workspace/all-target clippy with warnings as errors,
unit/integration/doc tests, rustdoc with warnings as errors, dependency policy, and release build.
Route recipes through `just` and `tools/agentic/gate.sh`; configure deadlines/resource locks.
Never report a full gate pass from a narrower check or older revision.

## Implementation prerequisites and plan boundaries

This document is design-only. No dependency install, product scaffold, branch, commit, remote
issue/PR, or CI change is authorized merely by writing it. The existing user modification to
`.agents/instructions/rust.md` must remain untouched.

Before implementation:

- Apply the approved native Rust test plus property-test policy to the literal Hegel/dylint
  template branches and relevant project-name placeholders, preserving unrelated user edits.
  Use the plan's chosen available property-test framework; do not assume Hegel installed.
  Resolve missing referenced `.claude/rules/...` guidance only where affected work requires it.
- Apply the approved narrow exception to “secrets only in `.env`” for MCP OAuth persistence in
  an OS credential store, with session-only fallback when the store is unavailable.
- Inventory released Rig provider/listing APIs and rmcp OAuth support; verify Telekin metadata and
  redirect compatibility read-only, then record exact dependencies/toolchain in the plan.
- Configure gates, dependency checks, base/reference and independent reviewer. Verify bounded
  read-only access to the actual GitHub repository before forge-dependent work.
- Obtain authorization for issue/epic creation, task worktree branches, pushes, PRs and review
  requests as needed. Split independently executable tasks into dependency-ordered issues with
  acceptance criteria; each implementation issue gets an isolated worktree and PR.

Proposed sequence for the subsequent plan: workspace/config/trust and test seams; guarded coding
runtime; model registry/picker; MCP manager; OAuth; Auto evaluator; complete terminal integration,
sessions and end-to-end checks. These are planning boundaries, not permission to defer required
first-release behavior into unspecified future work. All confirmed day-one requirements remain
in the first release's acceptance criteria.
