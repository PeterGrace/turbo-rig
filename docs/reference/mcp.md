# MCP reference

`turbo_rig_core::mcp` connects the MCP servers listed in `mcp.json` and exposes their tools to the runtime. Nothing here is hardcoded: servers, endpoints and credentials come from configuration (see [configuration](configuration.md)).

## Servers

`McpManager::new(&ConfigSnapshot, Events)` reads the effective servers (global, plus project entries only when the project is trusted). It starts nothing. An invalid entry does not stop the others; it appears as `Failed` with kind `InvalidConfig`.

| Rule | Detail |
| --- | --- |
| Server ID | 1 to 32 characters of `A-Za-z0-9_-`, no `__`, no trailing `_`. The ID is the stable identity used by grants. |
| Transports | `stdio` (child process) and `http` (Streamable HTTP). Legacy standalone SSE is not supported: an entry with another `transport` fails configuration loading. |
| HTTP URL | `https`, or `http` only for loopback hosts. No user info, query or fragment. |
| `auth` | `none` (default); `bearer` (token from the environment variable named by `credential`); `oauth` (HTTP only). |
| `enabled` | A disabled server is `Disabled` and refuses `connect`. |

`oauth` signs in through `auth::OAuthService` (see [how to sign in](../how-to/mcp-oauth.md)). Without a stored sign-in the server is `AuthenticationRequired`, which is a state to act on, not a failure to retry. `EnvCredentials` is the default source for `bearer`. OAuth servers also accept `client_id`, `redirect_uri` (default `http://127.0.0.1:47683/callback`) and `scopes`; these and the URL are part of the credential binding and the grant fingerprint.

## OAuth

- Discovery uses the SDK's address-filtering client (no redirects, no private or link-local issuers). The issuer must be discovered (not guessed), have an issuer identifier, use HTTPS (loopback HTTP only for a loopback server) and advertise PKCE `S256`.
- `OAuthService::begin` returns `PendingSignIn { id, authorization_url: SensitiveUrl, expires_at, redirect_origin_summary }`; `complete(flow, SensitiveUrl)` validates the pasted redirect (exact scheme, host, port and path; `state`; at most one each of `code`, `state`, `iss`, `error`, `error_description`, `error_uri`; no fragment or userinfo) and then exchanges the code once. The pasted URL is never fetched. A completed, denied, expired or replayed flow cannot be used again; a rejected paste leaves it open for up to five tries.
- `SensitiveUrl` has redacted `Debug` and `Display` and no serde. Errors are `OAuthError { kind, fixed message }` and never echo a URL, code or server text. The consent URL and results travel on the auth-only channel (`RuntimeHandle::take_auth_events`, `AuthEvent`), not in `RuntimeEvent`, history or logs.
- Credentials are stored per binding (server, resource URL, client, redirect, scopes) in the OS keyring through `CredentialVault`. If the store fails or times out the vault keeps them in memory (`StoreMode::SessionOnly`, shown once); there is no file backend. Keyring access runs on blocking threads under a deadline.
- Each request takes the current access token (`AccessTokens`), so a refresh needs no reconnect. A stale token is refreshed under an in-process mutex and then a bounded cross-process `flock` (file named by a hash of the binding): the latest stored value is reread under the lock, so a second process uses the first one's rotated tokens instead of refreshing again. A 401 refreshes once and retries that request once; a refresh token the issuer rejects removes the credentials and the server asks for sign-in again.

Runtime commands: `BeginSignIn`, `CompleteSignIn`, `CancelSignIn` and `SignOut` (disconnect, then clear credentials); they run in the server's lane, ordered with connect and disconnect.

## Status

`ServerStatus { state, generation, error, tools, rejected_tools }`. States: `Disabled`, `Disconnected`, `Connecting`, `AuthenticationRequired`, `Connected`, `Failed`. `generation` increases with every connect attempt, so a stale status can be told apart. After construction (which reports invalid entries once, best effort), `McpStatus` events of one server are sent one at a time, each carrying the state read when it is sent, so they arrive in order and the last one delivered matches `McpManager::status` (which stays authoritative when a full queue made delivery give up). `error` carries a kind and a fixed message only; remote text, endpoints and tokens are never included. `Failed` kinds: `InvalidConfig`, `Launch`, `Transport`, `Handshake`, `Timeout`, `Cancelled`, `Listing`, `ConnectionLost`, `Authentication`.

There are no automatic retries: connect and listing are bounded by `mcp_request_seconds`, and a retry is an explicit `Connect`.

## Tools

`model_name(server, tool)` is `mcp__<server>__<tool>`, at most 64 characters, with tool characters `A-Za-z0-9_-`. A tool whose name does not fit is refused and counted in `rejected_tools`; names are never truncated. The mapping is injective, and `parse_model_name` reverses it. The same tool name on two servers stays two tools.

Listing is bounded (64 pages, 512 tools) and fails closed: a repeated cursor, duplicate names, too many tools or a timeout leaves the server `Failed` with no tools registered. A tool whose schema exceeds 128 KiB is refused alone (counted in `rejected_tools`). `tools/list_changed` re-lists; new or changed tools register again (which invalidates their pending approvals), removed tools unregister, unchanged tools are untouched.

## Guarded execution

Every tool is registered with the shared `GuardedExecutor` as `SourceKind::Mcp` with the server ID as source and the tool name as name. The source fingerprint covers transport, ID, endpoint or launch command and credential reference (not the generation, so grants survive reconnects); the schema fingerprint covers name, description and schemas. The model-facing handle can only submit a `ToolProposal` to `GuardedExecutor::execute`; the backend runs after approval and never otherwise.

After dispatch, a request is never replayed. A JSON-RPC error or `isError` result is `Error`. A closed transport, a deadline (`mcp_request_seconds`), a cancel or a disconnect after the request was sent is `Uncertain`. The serialized result (envelope and notes included) is cut to `tool_output_bytes` plus a fixed 128-byte marker allowance, with `truncated: true` when anything was dropped; text and structured content are sanitized, and non-text content is replaced by a note that it is not shown.

## Processes and diagnostics

A stdio child starts with a cleared environment (only `PATH`, `HOME`, `LANG`, `TMPDIR`, `SYSTEMROOT` and the credential variable), in its own process group. Stdout carries the protocol (lines that are not JSON are skipped); stderr is kept as a bounded ring of 32 lines of at most 512 bytes (longer lines are cut as they are read), with control characters removed but no other redaction (`McpManager::diagnostics`), never sent as events. A server whose handshake failed gets a short wait before TERM and then the same grace. Disconnect and shutdown wait one grace for a voluntary exit (observed without reaping the leader), then always send TERM to the whole process group, wait up to one grace while the leader or any other group member is still running (so a TERM handler can finish), send KILL, and only then reap the leader. A descendant that ignores TERM, or that outlives a server that exited by itself, is therefore still killed; a group is never signalled after its leader was reaped.

## Managing servers in the interface

F3 opens the MCP manager: add, edit, enable or disable, delete, connect, disconnect, reconnect, and sign in or out. Add, edit, enable/disable and delete are `SaveSettings` (delete sets `SettingsPatch::removed_servers`, after a `DisconnectMcp`); the list changes when the runtime reloads, not when the key is pressed. Credential fields take only an environment variable name. A new or edited entry takes effect through the reload that follows the save; enabled servers reconnect then. See [the interface reference](tui.md) and [signing in](../how-to/mcp-oauth.md).

## Runtime commands

`ConnectMcp`, `DisconnectMcp` and `ReloadMcp`; see [runtime](runtime.md). The runtime runs lifecycle work per server in command order: an operation starts only after that server's earlier ones ended, a `DisconnectMcp` cancels every connect queued before it, and a connect (including a reload's or an auto-connect's) sent before a `DisconnectMcp` that overtook it on the urgent lane never runs, so the user's later disconnect wins. Disconnect unregisters tools first, so pending calls wake before the transport closes.
